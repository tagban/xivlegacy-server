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

use crate::database::Database;
use crate::runtime::actor_registry::ActorRegistry;
use crate::runtime::quest_apply::{actor_param, apply_send_game_message};
use crate::trade::{InviteRefusal, Offer};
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
const LOG_SYSTEM: u8 = 0x20;

/// Meteor `TradeRelationGroup` and its `variableCommand`.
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
    player: u32,
    target: &str,
) {
    let target = target.trim();
    let other = match target.parse::<u32>() {
        Ok(id) => Some(id),
        Err(_) => db.character_id_by_name(target).await.ok().flatten(),
    };
    let (Some(other), Some(me)) = (other, registry.get(player).await) else {
        tell(registry, world, player, MSG_TARGET_UNABLE, None).await;
        return;
    };
    // Online, a player, and in the same zone.
    let reachable = match registry.get(other).await {
        Some(h) => h.session_id != 0 && h.zone_id == me.zone_id,
        None => false,
    };
    if !reachable && other != player {
        tell(registry, world, player, MSG_TOO_FAR, None).await;
        return;
    }
    let made = world.trades.lock().ok().map(|mut t| t.invite(player, other));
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
    player: u32,
    accept: bool,
) {
    let opened = if accept {
        world
            .trades
            .lock()
            .ok()
            .and_then(|mut t| t.accept_invite(player).map(|t| (t.inviter, t.invitee)))
    } else {
        None
    };
    if let Some((inviter, invitee)) = opened {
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
    let ended = world.trades.lock().ok().and_then(|mut t| t.end(player));
    let Some(t) = ended else {
        return;
    };
    send_group(registry, world, db, t.id, t.inviter, t.invitee, false).await;
    for p in [t.inviter, t.invitee] {
        let text = if Some(p) == canceller {
            MSG_YOU_CANCEL
        } else {
            MSG_CANCELED
        };
        tell(registry, world, p, text, None).await;
    }
    tracing::info!(inviter = t.inviter, invitee = t.invitee, ?canceller, "trade: ended");
}

/// Put an offer in a trade slot, from the owner's bag as the DB has it.
pub async fn offer(
    world: &WorldManager,
    db: &Database,
    player: u32,
    trade_slot: u8,
    item_package: u16,
    item_slot: u16,
    quantity: i32,
) {
    let rows = db
        .get_item_package(player, u32::from(item_package))
        .await
        .unwrap_or_default();
    let Some(row) = rows.iter().find(|r| r.slot == item_slot) else {
        tracing::warn!(player, item_package, item_slot, "trade: offer of an empty slot");
        return;
    };
    let offer = Offer {
        server_item_id: row.unique_id,
        item_id: row.item_id,
        quality: row.quality,
        quantity: quantity.min(row.quantity),
        item_package,
        slot: item_slot,
    };
    let r = world
        .trades
        .lock()
        .ok()
        .map(|mut t| t.set_offer(player, usize::from(trade_slot), offer.clone()));
    tracing::info!(player, trade_slot, ?offer, result = ?r, "trade: offer");
}

pub fn clear(world: &WorldManager, player: u32, trade_slot: Option<u8>) {
    let r = world
        .trades
        .lock()
        .ok()
        .map(|mut t| t.clear_offer(player, trade_slot.map(usize::from)));
    tracing::info!(player, ?trade_slot, result = ?r, "trade: clear");
}

pub fn poll_sent(world: &WorldManager, player: u32, revision: u64) {
    if let Ok(mut t) = world.trades.lock() {
        t.poll_sent(player, revision);
    }
}

pub fn ok(world: &WorldManager, player: u32) -> crate::trade::AcceptOutcome {
    let r = world
        .trades
        .lock()
        .ok()
        .map(|mut t| t.accept(player))
        .unwrap_or(crate::trade::AcceptOutcome::NoTrade);
    tracing::info!(player, outcome = ?r, "trade: OK");
    r
}

pub fn re_edit(world: &WorldManager, player: u32) {
    if let Ok(mut t) = world.trades.lock() {
        t.unaccept(player);
    }
    tracing::info!(player, "trade: re-edit");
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
        vec![crate::linkshells::relation_work(actor_id, inv, TRADE_COMMAND)],
    )
    .await;
    true
}
