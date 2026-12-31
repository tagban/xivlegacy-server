// XIVLegacy Server — FINAL FANTASY XIV v1.23b server (lobby/world/map)
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Player trading (#914): the trade commands' server side. The state is
//! `crate::trade::TradeManager` on the world; the client texts are its own
//! (25037-25104, see the issue).

use crate::data::InventoryItem;
use crate::database::{Database, TradeFailure};
use crate::inventory::{CAP_NORMAL, CAP_TRADE, PKG_CURRENCY_CRYSTALS, PKG_NORMAL, PKG_TRADE};
use crate::runtime::actor_registry::ActorRegistry;
use crate::runtime::quest_apply::{actor_param, apply_send_game_message, apply_send_message};
use crate::trade::{AcceptOutcome, GIL_ITEM_ID, InviteRefusal, Offer, TRADE_SLOTS};
use crate::trade_swap::SwapRefusal;
use crate::world_manager::WorldManager;

const MSG_INVITED: u32 = 25037;
const MSG_REQUEST_FAILS: u32 = 25038;
const MSG_CANCELED: u32 = 25040;
const MSG_YOU_CANCEL: u32 = 25041;
const MSG_YOURSELF: u32 = 25043;
const MSG_TARGET_UNABLE: u32 = 25044;
const MSG_ONE_AT_A_TIME: u32 = 25045;
const MSG_YOU_REQUEST: u32 = 25101;
const MSG_TOO_FAR: u32 = 25042;
const MSG_COMPLETE: u32 = 25039;
/// "You are unable to trade <item> to <player>."
const MSG_UNABLE_TO_TRADE: u32 = 25046;
/// "Unable to complete transaction."
const MSG_UNABLE: u32 = 25099;
/// "Transaction failed. <player>'s inventory is either full or he can only
/// hold one of the selected items." (to the giver)
const MSG_THEIR_BAG: u32 = 25100;
/// "Unable to complete transaction. You can only hold one of the selected
/// items."
const MSG_ONLY_ONE: u32 = 25103;
/// "Unable to complete transaction. You cannot receive the incoming
/// payment."
const MSG_CANT_RECEIVE_GIL: u32 = 25104;
const LOG_SYSTEM: u8 = 0x20;

/// The Lua engine, when the server runs one (tests may not).
type Lua<'a> = Option<&'a std::sync::Arc<crate::lua::LuaEngine>>;

/// Meteor `TradeRelationGroup` and its `variableCommand`.
///
/// The trade window opens through a relation group, like a linkpearl
/// offer. The group (type 50002, id from `group_id`) goes to both players;
/// each client then sends `/_init` for it, and `answer_relation_created`
/// replies with two work values on that group, under the `/_init` tag:
/// - `work._globalTemp.host` (kind 8): the inviter's actor id in the high
///   32 bits, 0xC17909 in the low ones (as `linkshells::relation_work`);
/// - `work._globalTemp.variableCommand` (kind 4): 30001, the trade command.
///
/// Without that answer the confirm window never lights. A bazaar or any
/// other two-player window built on a relation group will likely need the
/// same exchange with its own group type and command.
const GROUP_TYPE_TRADE: u32 = 50_002;
const TRADE_COMMAND: u32 = 30_001;

/// The trade's relation group id (the invite-relation id range).
fn group_id(trade_id: u64) -> u64 {
    0x8000_5452_0000_0000 | (trade_id & 0xFFFF_FFFF)
}

/// Show (or with `create` false, delete) the trade's relation group on
/// both clients; the client's confirm window answers through
/// ConfirmTradeCommand.
async fn send_group(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    trade_id: u64,
    inviter: u32,
    invitee: u32,
    create: bool,
) {
    let inv = crate::linkshells::Invite {
        inviter,
        linkshell: 0,
        relation: group_id(trade_id),
    };
    if create {
        crate::linkshells::send_relation_of_type(
            world,
            registry,
            db,
            inv,
            invitee,
            TRADE_COMMAND,
            GROUP_TYPE_TRADE,
        )
        .await;
    } else {
        crate::linkshells::delete_relation(world, registry, inv, invitee).await;
    }
}

async fn tell(
    registry: &ActorRegistry,
    world: &WorldManager,
    to: u32,
    text: u32,
    about: Option<u32>,
) {
    let params: Vec<i64> = about.map(actor_param).into_iter().collect();
    apply_send_game_message(
        to,
        crate::packets::send::WORLD_MASTER_ACTOR_ID,
        text,
        LOG_SYSTEM,
        &params,
        registry,
        world,
    )
    .await;
}

/// TradeOfferCommand: `player` asks `target` (a name or actor id).
pub async fn invite(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Lua<'_>,
    player: u32,
    target: &str,
) {
    if !crate::gameplay::current().player_trade {
        // `[economy] player_trade = false`.
        tell(registry, world, player, MSG_REQUEST_FAILS, None).await;
        return;
    }
    let target = target.trim();
    let other = match target.parse::<u32>() {
        Ok(id) => Some(id),
        Err(_) => db.character_id_by_name(target).await.ok().flatten(),
    };
    let (Some(other), Some(_)) = (other, registry.get(player).await) else {
        tell(registry, world, player, MSG_TARGET_UNABLE, None).await;
        return;
    };
    // Online, together, in range, alive, and not in another event.
    if other != player
        && let Err(why) = pair_check(registry, world, lua, player, other, false).await
    {
        tracing::info!(
            inviter = player,
            invitee = other,
            ?why,
            "trade: invite refused"
        );
        tell(
            registry,
            world,
            player,
            pair_problem_text(why).unwrap_or(MSG_TARGET_UNABLE),
            None,
        )
        .await;
        return;
    }
    let made = world
        .trades
        .lock()
        .ok()
        .map(|mut t| t.invite(player, other));
    match made {
        Some(Ok(trade_id)) => {
            send_group(registry, world, db, trade_id, player, other, true).await;
            tell(registry, world, player, MSG_YOU_REQUEST, Some(other)).await;
            tell(registry, world, other, MSG_INVITED, Some(player)).await;
            tracing::info!(inviter = player, invitee = other, trade_id, "trade: invite");
        }
        Some(Err(why)) => {
            let text = match why {
                InviteRefusal::Yourself => MSG_YOURSELF,
                InviteRefusal::InviterBusy => MSG_ONE_AT_A_TIME,
                InviteRefusal::InviteeBusy => MSG_TARGET_UNABLE,
            };
            tell(registry, world, player, text, Some(other)).await;
        }
        None => tracing::warn!(player, "trade: manager lock poisoned"),
    }
}

/// ConfirmTradeCommand: the invitee accepts (window opens for both) or
/// refuses.
pub async fn answer(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Lua<'_>,
    player: u32,
    accept: bool,
) {
    let opened = if accept {
        world.trades.lock().ok().and_then(|mut t| {
            t.accept_invite(player)
                .map(|t| (t.id, t.inviter, t.invitee))
        })
    } else {
        None
    };
    if let Some((id, inviter, invitee)) = opened {
        // Still together, in range and free when the answer comes.
        if let Err(why) = pair_check(registry, world, lua, inviter, invitee, false).await {
            tracing::info!(
                inviter,
                invitee,
                ?why,
                "trade: accepted but the two can't trade"
            );
            finish(
                registry,
                world,
                db,
                id,
                Finish::Apart(pair_problem_text(why)),
            )
            .await;
            return;
        }
        tracing::info!(inviter, invitee, "trade: window opens");
        let Some(exec) = crate::command_actors::actor_id_of("TradeExecuteCommand") else {
            tracing::warn!("trade: TradeExecuteCommand has no script; ending the trade");
            end(registry, world, db, player, None).await;
            return;
        };
        // Meteor: KickEventSpecial(TradeExecuteCommand, 0, "commandContent",
        // nil, nil, nil, 16, nil, nil, nil, nil, nil)
        use crate::lua::command::LuaCommandArg as A;
        let args = [
            A::Nil,
            A::Nil,
            A::Nil,
            A::Int(16),
            A::Nil,
            A::Nil,
            A::Nil,
            A::Nil,
            A::Nil,
        ];
        for p in [inviter, invitee] {
            crate::runtime::quest_apply::apply_kick_event(
                p,
                exec,
                "commandContent",
                &args,
                registry,
                world,
            )
            .await;
        }
        return;
    }
    // Refused, or nothing to accept.
    let ended = world.trades.lock().ok().and_then(|mut t| t.end(player));
    if let Some(t) = ended {
        send_group(registry, world, db, t.id, t.inviter, t.invitee, false).await;
        tell(registry, world, t.inviter, MSG_REQUEST_FAILS, None).await;
        tracing::info!(inviter = t.inviter, invitee = t.invitee, "trade: refused");
    }
}

/// End `player`'s trade: `canceller` gets 25041 and the other 25040 (no
/// canceller: both get 25040).
pub async fn end(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    player: u32,
    canceller: Option<u32>,
) {
    // A player's own cancel (or the cancel their client sends on a zone
    // change) waits out the swap: it has the bags locked and will end the
    // trade itself. A logout (no canceller) still drops it; the swap then
    // finds its trade gone and ends nothing else.
    let ended = world.trades.lock().ok().and_then(|mut t| {
        if canceller.is_some() {
            let ended = t.cancel(player);
            if ended.is_none() && t.is_swapping(player) {
                tracing::info!(player, "trade: cancel during the swap ignored");
            }
            ended
        } else {
            t.end(player)
        }
    });
    let Some(t) = ended else {
        return;
    };
    send_group(registry, world, db, t.id, t.inviter, t.invitee, false).await;
    for p in [t.inviter, t.invitee] {
        if t.open {
            let cleared = t.offers_of(p);
            send_offer_packets(
                registry,
                world,
                db,
                p,
                t.partner_of(p),
                &Default::default(),
                &cleared,
            )
            .await;
        }
        let text = if Some(p) == canceller {
            MSG_YOU_CANCEL
        } else {
            MSG_CANCELED
        };
        tell(registry, world, p, text, None).await;
    }
    tracing::info!(
        inviter = t.inviter,
        invitee = t.invitee,
        ?canceller,
        "trade: ended"
    );
}

// ---------------------------------------------------------------------------
// Offers
// ---------------------------------------------------------------------------

/// The item table the client's trade window returns with an offer (op 3
/// item, op 4 gil): the owner actor, package and slot in server numbering.
/// The window's other two returns (package and slot) count from 1 and are
/// not used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemRef {
    pub owner_actor: Option<u32>,
    pub item_package: Option<u16>,
    pub item_slot: Option<u16>,
}

/// Why an offer's item reference didn't resolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OfferProblem {
    /// The table names another actor (or none).
    NotYours,
    /// Not the bag (0) or the gil row of the currency package (99), or no
    /// row at that slot now.
    NoSuchRow,
    /// 0 or less, or more than the row holds.
    BadQuantity,
}

/// The one place an offer's item reference turns into an [`Offer`]:
/// `rows` are the sender's rows of that package as the DB has them now.
/// The table's actor must be the sender, and the item is taken by what
/// is at that server slot now (its server item id), never by anything
/// else the client sent.
pub(crate) fn resolve_offer(
    sender: u32,
    item: ItemRef,
    quantity: i32,
    rows: &[InventoryItem],
) -> Result<Offer, OfferProblem> {
    if item.owner_actor != Some(sender) {
        return Err(OfferProblem::NotYours);
    }
    let (Some(pkg), Some(slot)) = (item.item_package, item.item_slot) else {
        return Err(OfferProblem::NoSuchRow);
    };
    let row = rows
        .iter()
        .find(|r| r.slot == slot && r.item_package == pkg)
        .ok_or(OfferProblem::NoSuchRow)?;
    let allowed = match pkg {
        PKG_NORMAL => row.item_id != GIL_ITEM_ID,
        PKG_CURRENCY_CRYSTALS => row.item_id == GIL_ITEM_ID,
        _ => false,
    };
    if !allowed {
        return Err(OfferProblem::NoSuchRow);
    }
    if quantity <= 0 || quantity > row.quantity {
        return Err(OfferProblem::BadQuantity);
    }
    Ok(Offer {
        server_item_id: row.unique_id,
        item_id: row.item_id,
        quality: row.quality,
        quantity,
        item_package: pkg,
        slot,
    })
}

/// Put an offer in a trade slot (op 3 item, op 4 gil). Checked here
/// against the bag as it is now, and again inside the swap.
#[allow(clippy::too_many_arguments)]
pub async fn offer(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    player: u32,
    trade_slot: u8,
    item: ItemRef,
    quantity: i32,
) {
    let Some(partner) = partner_of(world, player) else {
        return;
    };
    let rows = match item.item_package {
        Some(pkg) => db
            .get_item_package(player, u32::from(pkg))
            .await
            .unwrap_or_default(),
        None => Vec::new(),
    };
    let offer = match resolve_offer(player, item, quantity, &rows) {
        Ok(o) => o,
        Err(why) => {
            tracing::warn!(
                player,
                trade_slot,
                ?item,
                quantity,
                ?why,
                "trade: offer refused"
            );
            show_offers(registry, world, db, player, &[]).await;
            return;
        }
    };
    if offer.item_id != GIL_ITEM_ID {
        let refuse = |why: &'static str| {
            tracing::info!(player, ?offer, why, "trade: offer refused");
        };
        if crate::packets::send::actor_inventory::is_exclusive_item(offer.item_id) {
            refuse("untradable");
            tell_params(
                registry,
                world,
                player,
                MSG_UNABLE_TO_TRADE,
                &[i64::from(offer.item_id), actor_param(partner)],
            )
            .await;
            show_offers(registry, world, db, player, &[]).await;
            return;
        }
        match db
            .classes_equipping_item(player, offer.server_item_id)
            .await
        {
            Ok(classes) if classes.is_empty() => {}
            Ok(classes) => {
                refuse("equipped");
                let text = crate::runtime::quest_apply::equipped_by_message(&classes, "traded");
                apply_send_message(player, LOG_SYSTEM, "", &text, registry, world).await;
                show_offers(registry, world, db, player, &[]).await;
                return;
            }
            Err(_) => {
                refuse("equipped check failed");
                show_offers(registry, world, db, player, &[]).await;
                return;
            }
        }
        let row_quantity = rows
            .iter()
            .find(|r| r.unique_id == offer.server_item_id)
            .map(|r| r.quantity)
            .unwrap_or(0);
        if offer.quantity < row_quantity
            && db
                .item_has_modifiers(offer.server_item_id)
                .await
                .unwrap_or(true)
        {
            refuse("part of a stack with a modifiers row");
            tell_params(
                registry,
                world,
                player,
                MSG_UNABLE_TO_TRADE,
                &[i64::from(offer.item_id), actor_param(partner)],
            )
            .await;
            show_offers(registry, world, db, player, &[]).await;
            return;
        }
    }
    let r = world
        .trades
        .lock()
        .ok()
        .map(|mut t| t.set_offer(player, usize::from(trade_slot), offer.clone()));
    tracing::info!(player, trade_slot, ?offer, result = ?r, "trade: offer");
    let cleared: Vec<Offer> = match r {
        Some(Ok((_, old))) => old.into_iter().collect(),
        _ => Vec::new(),
    };
    show_offers(registry, world, db, player, &cleared).await;
}

/// Clear one trade slot (op 1) or all of them (op 2).
pub async fn clear(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    player: u32,
    trade_slot: Option<u8>,
) {
    let r = world
        .trades
        .lock()
        .ok()
        .map(|mut t| t.clear_offer(player, trade_slot.map(usize::from)));
    tracing::info!(player, ?trade_slot, result = ?r, "trade: clear");
    let cleared = match r {
        Some(Ok((_, removed))) => removed,
        _ => Vec::new(),
    };
    show_offers(registry, world, db, player, &cleared).await;
}

// ---------------------------------------------------------------------------
// Showing the offers (the trade package, 0xFD)
// ---------------------------------------------------------------------------

/// Send `owner`'s offers to both windows, as Meteor's
/// `SendTradePackets`: to the owner, the trade package as links into its
/// own bag (and the offered rows again with their trade quantity); to the
/// partner, the same items as rows of the owner's trade package.
/// `cleared` are offers just taken out: their rows go out again with no
/// trade quantity.
async fn show_offers(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    owner: u32,
    cleared: &[Offer],
) {
    let (slots, partner) = match world.trades.lock() {
        Ok(t) => match t.trade_of(owner) {
            Some(tr) => (tr.slots_of(owner), tr.partner_of(owner)),
            None => (Default::default(), None),
        },
        Err(_) => return,
    };
    send_offer_packets(registry, world, db, owner, partner, &slots, cleared).await;
}

/// Read the rows behind the offers (bag and currency) as the DB has them.
async fn offered_rows(
    db: &Database,
    owner: u32,
    offers: impl Iterator<Item = Offer>,
) -> Vec<(Offer, InventoryItem)> {
    let bag = db
        .get_item_package(owner, u32::from(PKG_NORMAL))
        .await
        .unwrap_or_default();
    let currency = db
        .get_item_package(owner, u32::from(PKG_CURRENCY_CRYSTALS))
        .await
        .unwrap_or_default();
    offers
        .filter_map(|o| {
            bag.iter()
                .chain(currency.iter())
                .find(|r| r.unique_id == o.server_item_id)
                .cloned()
                .map(|r| (o, r))
        })
        .collect()
}

async fn send_offer_packets(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    owner: u32,
    partner: Option<u32>,
    slots: &[Option<Offer>; TRADE_SLOTS],
    cleared: &[Offer],
) {
    use crate::packets::send::actor_inventory as inv;
    let offered = offered_rows(db, owner, slots.iter().flatten().cloned()).await;
    let cleared_rows = offered_rows(db, owner, cleared.iter().cloned()).await;
    // The owner's bag and currency rows, with the offered quantity on the
    // ones in the window and none on the ones just taken out.
    let mut own: Vec<common::subpacket::SubPacket> = Vec::new();
    for pkg in [PKG_NORMAL, PKG_CURRENCY_CRYSTALS] {
        let mut rows: Vec<InventoryItem> = Vec::new();
        for (o, r) in &cleared_rows {
            if r.item_package == pkg && !offered.iter().any(|(_, x)| x.unique_id == r.unique_id) {
                let mut r = r.clone();
                r.tag.trade_quantity = 0;
                let _ = o;
                rows.push(r);
            }
        }
        for (o, r) in &offered {
            if r.item_package == pkg {
                let mut r = r.clone();
                r.tag.trade_quantity = o.quantity;
                rows.push(r);
            }
        }
        if rows.is_empty() {
            continue;
        }
        own.push(inv::build_inventory_begin_change(owner, false));
        own.push(inv::build_inventory_set_begin(
            owner,
            crate::inventory::default_capacity(pkg),
            pkg,
        ));
        own.extend(rows.iter().map(|r| inv::build_inventory_list_x01(owner, r)));
        own.push(inv::build_inventory_set_end(owner));
        own.push(inv::build_inventory_end_change(owner));
    }
    // The owner's trade package: links into the bag, by trade slot.
    own.push(inv::build_inventory_begin_change(owner, true));
    own.push(inv::build_inventory_set_begin(owner, CAP_TRADE, PKG_TRADE));
    // An empty slot goes out as a remove, as Meteor's
    // `SendSingleLinkedItemPacket`; leaving it out kept the old item drawn.
    for (i, slot) in slots.iter().enumerate() {
        let row = slot.as_ref().and_then(|o| {
            offered
                .iter()
                .find(|(x, _)| x.server_item_id == o.server_item_id)
        });
        own.push(match row {
            Some((_, r)) => inv::build_linked_item_list_x01(owner, i as u16, Some(r)),
            None => inv::build_inventory_remove_x01(owner, i as u16),
        });
    }
    own.push(inv::build_inventory_set_end(owner));
    own.push(inv::build_inventory_end_change(owner));
    send_to(registry, world, owner, own).await;

    // The partner sees the owner's trade package as rows of its own.
    let Some(partner) = partner else { return };
    let mut items: Vec<InventoryItem> = Vec::new();
    for (i, slot) in slots.iter().enumerate() {
        let Some(o) = slot else { continue };
        if let Some((_, r)) = offered
            .iter()
            .find(|(x, _)| x.server_item_id == o.server_item_id)
        {
            let mut r = r.clone();
            r.link_slot = i as u16;
            r.tag.trade_quantity = o.quantity;
            items.push(r);
        }
    }
    let mut theirs = vec![
        inv::build_inventory_begin_change(owner, true),
        inv::build_inventory_set_begin(owner, CAP_TRADE, PKG_TRADE),
    ];
    // Item rows only, as Meteor's `SendUpdateAsItemPackage`: a modifier
    // frame (0x018F-0x0191) for the owner's trade package crashed the
    // partner's client (null read in the window's item code).
    theirs.extend(
        items
            .iter()
            .map(|r| inv::build_inventory_list_x01(owner, r)),
    );
    for i in 0..slots.len() {
        if !items.iter().any(|r| usize::from(r.link_slot) == i) {
            theirs.push(inv::build_inventory_remove_x01(owner, i as u16));
        }
    }
    theirs.push(inv::build_inventory_set_end(owner));
    theirs.push(inv::build_inventory_end_change(owner));
    send_to(registry, world, partner, theirs).await;
}

/// Send subpackets to `to`'s client, target-stamped.
async fn send_to(
    registry: &ActorRegistry,
    world: &WorldManager,
    to: u32,
    subs: Vec<common::subpacket::SubPacket>,
) {
    let Some(h) = registry.get(to).await else {
        return;
    };
    if h.session_id == 0 {
        return;
    }
    let Some(client) = world.client(h.session_id).await else {
        return;
    };
    for mut sub in subs {
        sub.set_target_id(h.session_id);
        client.send_bytes(sub.to_bytes()).await;
    }
}

// ---------------------------------------------------------------------------
// Polls, OK, re-edit
// ---------------------------------------------------------------------------

fn partner_of(world: &WorldManager, player: u32) -> Option<u32> {
    world
        .trades
        .lock()
        .ok()
        .and_then(|t| t.trade_of(player).and_then(|t| t.partner_of(player)))
}

/// A window poll went out at `revision`. Each poll also checks that the
/// two can still trade (online, together, in range, alive): if not, the
/// trade ends and both windows close.
pub async fn poll_sent(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Lua<'_>,
    player: u32,
    revision: u64,
) {
    let Some((id, partner)) = world.trades.lock().ok().and_then(|mut t| {
        t.poll_sent(player, revision);
        let tr = t.trade_of(player)?;
        // The swap re-checks the pair itself; a poll mid-swap leaves it be.
        (!tr.swapping).then(|| Some((tr.id, tr.partner_of(player)?)))?
    }) else {
        return;
    };
    if let Err(why) = pair_check(registry, world, lua, player, partner, true).await {
        tracing::info!(player, partner, ?why, "trade: the two can't trade any more");
        let text = pair_problem_text(why);
        finish(registry, world, db, id, Finish::Apart(text)).await;
    }
}

/// OK pressed. It counts only when the window was current
/// (`window_current`, from the script) and the server agrees (the last two
/// polls sent at the current revision). When both have accepted, the swap
/// runs.
pub async fn ok(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Lua<'_>,
    player: u32,
    window_current: bool,
) {
    let outcome = if window_current {
        world
            .trades
            .lock()
            .ok()
            .map(|mut t| t.accept(player))
            .unwrap_or(AcceptOutcome::NoTrade)
    } else {
        AcceptOutcome::Stale
    };
    tracing::info!(player, window_current, ?outcome, "trade: OK");
    match outcome {
        AcceptOutcome::Stale => {
            // The window reverts to editing on its next poll; say why.
            apply_send_message(player, LOG_SYSTEM, "", OK_TOO_EARLY, registry, world).await;
        }
        AcceptOutcome::Both => swap(registry, world, db, lua, player).await,
        AcceptOutcome::Waiting | AcceptOutcome::NoTrade => {}
    }
}

pub fn re_edit(world: &WorldManager, player: u32) {
    if let Ok(mut t) = world.trades.lock() {
        t.unaccept(player);
    }
    tracing::info!(player, "trade: re-edit");
}

/// Our own line (no client text says it): an OK pressed while the offers
/// were changing doesn't count.
const OK_TOO_EARLY: &str = "The trade changed as you accepted, so your acceptance didn't count. Check it and press Accept again.";

// ---------------------------------------------------------------------------
// Can the two trade?
// ---------------------------------------------------------------------------

/// How far apart two players can trade, in yalms (3D). Our choice: the
/// 1.23b client sets no limit of its own. It sent the trade request at
/// every distance tried, up to 27.6 yalms, and it freezes both players
/// while the window is open. The server has no talk range to borrow, so
/// 6 yalms keeps a trade to players standing together.
pub const TRADE_RANGE: f32 = 6.0;

/// Where a player is, for [`pair_ok`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Spot {
    pub actor: u32,
    pub online: bool,
    pub zone: u32,
    pub area: Option<(String, u32)>,
    pub instance: u32,
    pub pos: (f32, f32, f32),
    pub dead: bool,
    /// The event the player has open (0 = none).
    pub event_owner: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PairProblem {
    Offline(u32),
    /// Another zone, private area or copy.
    Apart,
    TooFar,
    Dead(u32),
    /// In another event (a cutscene, a menu).
    Busy(u32),
}

/// The rules for two players trading: both online, in the same zone,
/// private area and copy, within [`TRADE_RANGE`], alive, and with no
/// event open but the ones in `allowed_events`.
pub(crate) fn pair_ok(a: &Spot, b: &Spot, allowed_events: &[u32]) -> Result<(), PairProblem> {
    for s in [a, b] {
        if !s.online {
            return Err(PairProblem::Offline(s.actor));
        }
    }
    if a.zone != b.zone || a.area != b.area || a.instance != b.instance {
        return Err(PairProblem::Apart);
    }
    let d =
        ((a.pos.0 - b.pos.0).powi(2) + (a.pos.1 - b.pos.1).powi(2) + (a.pos.2 - b.pos.2).powi(2))
            .sqrt();
    if d > TRADE_RANGE {
        return Err(PairProblem::TooFar);
    }
    for s in [a, b] {
        if s.dead {
            return Err(PairProblem::Dead(s.actor));
        }
        if s.event_owner != 0 && !allowed_events.contains(&s.event_owner) {
            return Err(PairProblem::Busy(s.actor));
        }
    }
    Ok(())
}

/// The line for a pair that can't trade: 25042 for distance or being
/// apart, 25044 for a busy or dead player, none for one who went offline
/// (the other then gets 25040).
fn pair_problem_text(why: PairProblem) -> Option<u32> {
    match why {
        PairProblem::Offline(_) => None,
        PairProblem::Apart | PairProblem::TooFar => Some(MSG_TOO_FAR),
        PairProblem::Busy(_) | PairProblem::Dead(_) => Some(MSG_TARGET_UNABLE),
    }
}

/// Where `actor` is now (zone, private area, copy, position), for the
/// trade and bazaar checks. `lua` is only needed for `event_owner`.
pub(crate) async fn spot(
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Lua<'_>,
    actor: u32,
) -> Spot {
    let mut s = Spot {
        actor,
        online: false,
        zone: 0,
        area: None,
        instance: 0,
        pos: (0.0, 0.0, 0.0),
        dead: false,
        event_owner: 0,
    };
    let Some(h) = registry.get(actor).await else {
        return s;
    };
    if h.session_id == 0 {
        return s;
    }
    let Some(session) = world.session(h.session_id).await else {
        return s;
    };
    s.online = true;
    s.zone = session.current_zone_id;
    s.area = session
        .current_private_area_name
        .clone()
        .map(|n| (n, session.current_private_area_level));
    // The content copy the player is in (0 = the open zone).
    if let Some(zone) = world.zone(session.current_zone_id).await {
        s.instance = zone.read().await.core.instance_of(actor);
    }
    let c = h.character.read().await;
    s.pos = (c.base.position_x, c.base.position_y, c.base.position_z);
    s.dead = c.is_dead();
    // A talk, menu or command waiting on this player's answer: the
    // coroutine parked on their event channel. `current_event_owner` is not
    // used: it is never cleared when an event ends, so it would keep a
    // player "busy" after any command.
    s.event_owner = lua
        .and_then(|l| {
            l.scheduler()
                .lock()
                .ok()
                .and_then(|sch| sch.parked_event_owner_exact(actor))
        })
        .unwrap_or(0);
    s
}

/// [`pair_ok`] for two live players. With `in_window`, both may have the
/// trade window's event open; otherwise only the inviter's trade request
/// command (`TradeOfferCommand`) and the invitee's answer.
async fn pair_check(
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Lua<'_>,
    a: u32,
    b: u32,
    in_window: bool,
) -> Result<(), PairProblem> {
    let allowed: Vec<u32> = if in_window {
        ["TradeExecuteCommand"]
            .iter()
            .filter_map(|n| crate::command_actors::actor_id_of(n))
            .collect()
    } else {
        ["TradeOfferCommand", "ConfirmTradeCommand"]
            .iter()
            .filter_map(|n| crate::command_actors::actor_id_of(n))
            .collect()
    };
    let (sa, sb) = (
        spot(registry, world, lua, a).await,
        spot(registry, world, lua, b).await,
    );
    pair_ok(&sa, &sb, &allowed)
}

// ---------------------------------------------------------------------------
// The swap
// ---------------------------------------------------------------------------

/// Both accepted: re-check the pair, then swap in one transaction.
async fn swap(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Lua<'_>,
    player: u32,
) {
    let snapshot = world.trades.lock().ok().and_then(|t| {
        t.trade_of(player).map(|tr| {
            (
                tr.id,
                tr.inviter,
                tr.offers_of(tr.inviter),
                tr.invitee,
                tr.offers_of(tr.invitee),
            )
        })
    });
    let Some((id, a, oa, b, ob)) = snapshot else {
        return;
    };
    if let Err(why) = pair_check(registry, world, lua, a, b, true).await {
        tracing::info!(
            a,
            b,
            ?why,
            "trade: refused at the swap, the two can't trade"
        );
        let text = pair_problem_text(why);
        finish(registry, world, db, id, Finish::Apart(text)).await;
        return;
    }
    let result = db.complete_trade((a, oa.clone()), (b, ob.clone())).await;
    match result {
        Ok(Ok(done)) => {
            tracing::info!(
                a,
                b,
                a_gave = ?oa,
                b_gave = ?ob,
                "trade: complete",
            );
            finish(registry, world, db, id, Finish::Done).await;
            for owner in [a, b] {
                match done.bags.iter().find(|x| x.owner == owner) {
                    Some(bag) => send_bags(registry, world, bag).await,
                    None => send_bag_reread(registry, world, db, owner).await,
                }
            }
        }
        Ok(Err(TradeFailure::Refused(why))) => {
            tracing::info!(a, b, ?why, a_offers = ?oa, b_offers = ?ob, "trade: swap refused, nothing moved");
            if let Ok(mut t) = world.trades.lock() {
                t.swap_refused(id);
            }
            for (me, other) in [(a, b), (b, a)] {
                match refusal_line(me, other, &why) {
                    Line::Game(text, params) => {
                        tell_params(registry, world, me, text, &params).await
                    }
                    Line::Text(text) => {
                        apply_send_message(me, LOG_SYSTEM, "", &text, registry, world).await
                    }
                }
            }
        }
        Ok(Err(TradeFailure::CommitUnclear(e))) => {
            // Never retried: whether it happened is read back from the DB.
            tracing::error!(
                a,
                b,
                a_offers = ?oa,
                b_offers = ?ob,
                error = %e,
                "trade: the commit's outcome is unknown; both bags re-read and sent",
            );
            finish(registry, world, db, id, Finish::Unclear).await;
            for owner in [a, b] {
                send_bag_reread(registry, world, db, owner).await;
            }
        }
        Err(e) => {
            // Rolled back: nothing changed. The trade stays open.
            tracing::warn!(a, b, error = %e, "trade: swap failed and rolled back");
            if let Ok(mut t) = world.trades.lock() {
                t.swap_refused(id);
            }
            for p in [a, b] {
                tell(registry, world, p, MSG_UNABLE, None).await;
            }
        }
    }
}

/// Read a player's bag and currency again and send them. If either read
/// fails, nothing is sent (an empty bag would show the player losing
/// everything); the error is logged and the next login shows the truth.
async fn send_bag_reread(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    owner: u32,
) {
    let bag = db.get_item_package(owner, u32::from(PKG_NORMAL)).await;
    let currency = db
        .get_item_package(owner, u32::from(PKG_CURRENCY_CRYSTALS))
        .await;
    match (bag, currency) {
        (Ok(bag), Ok(currency)) => {
            let bag = crate::database::TradeBag {
                owner,
                bag,
                currency,
                old_bag_len: usize::from(CAP_NORMAL),
            };
            send_bags(registry, world, &bag).await;
        }
        (Err(e), _) | (_, Err(e)) => {
            tracing::error!(owner, error = %e, "trade: couldn't re-read the bag; not sent");
        }
    }
}

/// Send a player's bag and currency after a swap: every row, and the slots
/// past the new end cleared.
async fn send_bags(
    registry: &ActorRegistry,
    world: &WorldManager,
    bag: &crate::database::TradeBag,
) {
    use crate::packets::send::actor_inventory as inv;
    let owner = bag.owner;
    let mut subs = Vec::new();
    for (pkg, rows, old_len) in [
        (PKG_NORMAL, &bag.bag, bag.old_bag_len),
        (PKG_CURRENCY_CRYSTALS, &bag.currency, 0),
    ] {
        subs.push(inv::build_inventory_begin_change(owner, false));
        subs.push(inv::build_inventory_set_begin(
            owner,
            crate::inventory::default_capacity(pkg),
            pkg,
        ));
        subs.extend(rows.iter().map(|r| inv::build_inventory_list_x01(owner, r)));
        for slot in rows.len()..old_len {
            subs.push(inv::build_inventory_remove_x01(owner, slot as u16));
        }
        subs.push(inv::build_inventory_set_end(owner));
        subs.push(inv::build_inventory_end_change(owner));
    }
    send_to(registry, world, owner, subs).await;
}

/// One line to one player about a refused swap.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Line {
    Game(u32, Vec<i64>),
    Text(String),
}

/// The line `me` gets when a swap with `other` is refused: one line per
/// press, about `me`'s own side when there is a problem on it (what they
/// offered, or what they can't receive), else about the other's.
pub(crate) fn refusal_line(me: u32, other: u32, why: &[SwapRefusal]) -> Line {
    use SwapRefusal as R;
    // 1. Something I offered.
    for r in why {
        match r {
            R::Equipped { giver, classes, .. } if *giver == me => {
                return Line::Text(crate::runtime::quest_apply::equipped_by_message(
                    classes, "traded",
                ));
            }
            R::Untradable { giver, item_id } | R::SplitWithModifiers { giver, item_id }
                if *giver == me =>
            {
                return Line::Game(
                    MSG_UNABLE_TO_TRADE,
                    vec![i64::from(*item_id), actor_param(other)],
                );
            }
            R::OfferGone { giver, .. } if *giver == me => {
                return Line::Game(MSG_UNABLE, vec![]);
            }
            _ => {}
        }
    }
    // 2. Something I can't receive.
    for r in why {
        match r {
            R::Unique { receiver, .. } if *receiver == me => {
                return Line::Game(MSG_ONLY_ONE, vec![]);
            }
            R::GilOverflow { receiver } if *receiver == me => {
                return Line::Game(MSG_CANT_RECEIVE_GIL, vec![]);
            }
            R::BagFull { receiver } if *receiver == me => {
                return Line::Game(MSG_UNABLE, vec![]);
            }
            _ => {}
        }
    }
    // 3. The other can't receive what I give.
    for r in why {
        match r {
            R::BagFull { receiver } | R::Unique { receiver, .. } if *receiver == other => {
                return Line::Game(MSG_THEIR_BAG, vec![actor_param(other)]);
            }
            _ => {}
        }
    }
    // 4. Anything else on the other's side.
    Line::Game(MSG_UNABLE, vec![])
}

// ---------------------------------------------------------------------------
// Ending
// ---------------------------------------------------------------------------

/// How a trade ends, for its messages.
#[derive(Debug, Clone, Copy)]
enum Finish {
    /// Swapped: 25039 to both.
    Done,
    /// The two can't trade any more: `Some(text)` to both, or with `None`
    /// 25040 to whoever is still there.
    Apart(Option<u32>),
    /// The commit's outcome is unknown: 25099 to both.
    Unclear,
}

/// End trade `trade_id` without anyone cancelling: the group goes, both
/// trade packages are emptied (the windows close on their next poll).
async fn finish(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    trade_id: u64,
    how: Finish,
) {
    let ended = world
        .trades
        .lock()
        .ok()
        .and_then(|mut t| t.end_id(trade_id));
    let Some(t) = ended else {
        return;
    };
    send_group(registry, world, db, t.id, t.inviter, t.invitee, false).await;
    for p in [t.inviter, t.invitee] {
        let partner = t.partner_of(p);
        let cleared = t.offers_of(p);
        send_offer_packets(
            registry,
            world,
            db,
            p,
            partner,
            &Default::default(),
            &cleared,
        )
        .await;
        let text = match how {
            Finish::Done => Some(MSG_COMPLETE),
            Finish::Apart(Some(text)) => Some(text),
            Finish::Apart(None) => Some(MSG_CANCELED),
            Finish::Unclear => Some(MSG_UNABLE),
        };
        if let Some(text) = text {
            tell(registry, world, p, text, None).await;
        }
    }
    tracing::info!(
        inviter = t.inviter,
        invitee = t.invitee,
        ?how,
        "trade: ended"
    );
}

async fn tell_params(
    registry: &ActorRegistry,
    world: &WorldManager,
    to: u32,
    text: u32,
    params: &[i64],
) {
    apply_send_game_message(
        to,
        crate::packets::send::WORLD_MASTER_ACTOR_ID,
        text,
        LOG_SYSTEM,
        params,
        registry,
        world,
    )
    .await;
}

/// The client created the trade's relation group (`/_init`): answer with
/// who offers and the trade command, which lights its confirm window.
/// False when `gid` isn't `actor`'s trade.
pub async fn answer_relation_created(
    world: &WorldManager,
    actor_id: u32,
    session_id: u32,
    gid: u64,
) -> bool {
    let inviter = world.trades.lock().ok().and_then(|t| {
        t.trade_of(actor_id)
            .filter(|t| group_id(t.id) == gid)
            .map(|t| t.inviter)
    });
    let Some(inviter) = inviter else {
        return false;
    };
    let inv = crate::linkshells::Invite {
        inviter,
        linkshell: 0,
        relation: gid,
    };
    crate::linkshells::send(
        world,
        session_id,
        vec![crate::linkshells::relation_work(
            actor_id,
            inv,
            TRADE_COMMAND,
        )],
    )
    .await;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: u32 = 1;
    const YOU: u32 = 2;

    fn row(id: u64, item_id: u32, quantity: i32, pkg: u16, slot: u16) -> InventoryItem {
        InventoryItem {
            unique_id: id,
            item_id,
            quantity,
            quality: 1,
            slot,
            link_slot: 0xFFFF,
            item_package: pkg,
            ..Default::default()
        }
    }

    fn table(owner: u32, pkg: u16, slot: u16) -> ItemRef {
        ItemRef {
            owner_actor: Some(owner),
            item_package: Some(pkg),
            item_slot: Some(slot),
        }
    }

    #[test]
    fn an_offer_takes_what_is_at_the_server_slot_now() {
        let bag = vec![row(10, 4_020_001, 1, 0, 0), row(11, 3_020_001, 5, 0, 1)];
        let o = resolve_offer(ME, table(ME, 0, 1), 3, &bag).unwrap();
        assert_eq!(
            (o.server_item_id, o.item_id, o.quantity, o.slot),
            (11, 3_020_001, 3, 1)
        );
    }

    /// The window's other returns count from 1: a slot read that way would
    /// be off by one. Only the table's server slot is used.
    #[test]
    fn a_slot_off_by_one_takes_a_different_row_or_none() {
        let bag = vec![row(10, 4_020_001, 1, 0, 0), row(11, 3_020_001, 5, 0, 1)];
        // Server slot 0 is the sword: the 1-based "1" would have been it.
        assert_eq!(
            resolve_offer(ME, table(ME, 0, 0), 1, &bag)
                .unwrap()
                .server_item_id,
            10
        );
        // One past the end: nothing there.
        assert_eq!(
            resolve_offer(ME, table(ME, 0, 2), 1, &bag),
            Err(OfferProblem::NoSuchRow)
        );
        // Package 1 (the client's 1-based bag) isn't a package we take.
        assert_eq!(
            resolve_offer(ME, table(ME, 1, 0), 1, &bag),
            Err(OfferProblem::NoSuchRow)
        );
    }

    /// A bazaar listing (bag 7) can't be offered in a trade (#914): it is
    /// taken down first.
    #[test]
    fn a_bazaar_listing_is_not_offered() {
        let listed = vec![row(20, 3_020_001, 5, 7, 0)];
        assert_eq!(
            resolve_offer(ME, table(ME, 7, 0), 1, &listed),
            Err(OfferProblem::NoSuchRow)
        );
    }

    #[test]
    fn another_players_item_table_is_refused() {
        let bag = vec![row(10, 4_020_001, 1, 0, 0)];
        assert_eq!(
            resolve_offer(ME, table(YOU, 0, 0), 1, &bag),
            Err(OfferProblem::NotYours)
        );
        let none = ItemRef {
            owner_actor: None,
            item_package: Some(0),
            item_slot: Some(0),
        };
        assert_eq!(
            resolve_offer(ME, none, 1, &bag),
            Err(OfferProblem::NotYours)
        );
    }

    #[test]
    fn quantity_and_gil_rules() {
        let bag = vec![row(11, 3_020_001, 5, 0, 0)];
        assert_eq!(
            resolve_offer(ME, table(ME, 0, 0), 0, &bag),
            Err(OfferProblem::BadQuantity)
        );
        assert_eq!(
            resolve_offer(ME, table(ME, 0, 0), 6, &bag),
            Err(OfferProblem::BadQuantity)
        );
        let cur = vec![
            row(8, 1_000_003, 30, 99, 0),
            row(9, GIL_ITEM_ID, 500, 99, 1),
        ];
        // Gil from the currency package...
        assert_eq!(
            resolve_offer(ME, table(ME, 99, 1), 500, &cur)
                .unwrap()
                .server_item_id,
            9
        );
        // ...but no other currency.
        assert_eq!(
            resolve_offer(ME, table(ME, 99, 0), 1, &cur),
            Err(OfferProblem::NoSuchRow)
        );
    }

    fn spot(actor: u32, x: f32) -> Spot {
        Spot {
            actor,
            online: true,
            zone: 230,
            area: None,
            instance: 0,
            pos: (x, 0.0, 0.0),
            dead: false,
            event_owner: 0,
        }
    }

    #[test]
    fn the_pair_rules() {
        let (a, b) = (spot(ME, 0.0), spot(YOU, 3.0));
        assert_eq!(pair_ok(&a, &b, &[]), Ok(()));
        let far = spot(YOU, TRADE_RANGE + 0.5);
        assert_eq!(pair_ok(&a, &far, &[]), Err(PairProblem::TooFar));
        let mut c = b.clone();
        c.online = false;
        assert_eq!(pair_ok(&a, &c, &[]), Err(PairProblem::Offline(YOU)));
        let mut c = b.clone();
        c.area = Some(("PrivateAreaMasterPast".into(), 1));
        assert_eq!(pair_ok(&a, &c, &[]), Err(PairProblem::Apart));
        let mut c = b.clone();
        c.instance = 4;
        assert_eq!(pair_ok(&a, &c, &[]), Err(PairProblem::Apart));
        let mut c = b.clone();
        c.zone = 133;
        assert_eq!(pair_ok(&a, &c, &[]), Err(PairProblem::Apart));
        let mut c = b.clone();
        c.dead = true;
        assert_eq!(pair_ok(&a, &c, &[]), Err(PairProblem::Dead(YOU)));
        let mut c = b.clone();
        c.event_owner = 0xA0F0_0001;
        assert_eq!(pair_ok(&a, &c, &[]), Err(PairProblem::Busy(YOU)));
        assert_eq!(pair_ok(&a, &c, &[0xA0F0_0001]), Ok(()));
    }

    #[test]
    fn one_line_each_about_their_own_side_first() {
        use SwapRefusal as R;
        // Both bags full: each hears about their own bag.
        let both = [R::BagFull { receiver: ME }, R::BagFull { receiver: YOU }];
        assert_eq!(refusal_line(ME, YOU, &both), Line::Game(MSG_UNABLE, vec![]));
        assert_eq!(refusal_line(YOU, ME, &both), Line::Game(MSG_UNABLE, vec![]));
        // Only YOU is full: ME (the giver) hears 25100 naming YOU.
        let one = [R::BagFull { receiver: YOU }];
        assert_eq!(
            refusal_line(ME, YOU, &one),
            Line::Game(MSG_THEIR_BAG, vec![actor_param(YOU)])
        );
        assert_eq!(refusal_line(YOU, ME, &one), Line::Game(MSG_UNABLE, vec![]));
        // Unique on the receiver's side; gil cap.
        let u = [R::Unique {
            receiver: YOU,
            item_id: 7,
        }];
        assert_eq!(refusal_line(YOU, ME, &u), Line::Game(MSG_ONLY_ONE, vec![]));
        let g = [R::GilOverflow { receiver: ME }];
        assert_eq!(
            refusal_line(ME, YOU, &g),
            Line::Game(MSG_CANT_RECEIVE_GIL, vec![])
        );
        // What ME offered beats the rest.
        let mixed = [
            R::BagFull { receiver: ME },
            R::Untradable {
                giver: ME,
                item_id: 9,
            },
        ];
        assert_eq!(
            refusal_line(ME, YOU, &mixed),
            Line::Game(MSG_UNABLE_TO_TRADE, vec![9, actor_param(YOU)])
        );
        let eq = [R::Equipped {
            giver: ME,
            item_id: 9,
            classes: vec![8],
        }];
        assert!(matches!(refusal_line(ME, YOU, &eq), Line::Text(t) if t.contains("equipped")));
    }
}
