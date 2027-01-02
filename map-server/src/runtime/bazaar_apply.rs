//! Player bazaars (#914, stage 1: gil-price listings): the client-facing
//! side. The rules and the transaction are in [`crate::bazaar_plan`] and
//! `Database::bazaar_*`.
//!
//! A listing is a row in the seller's bag 7 (`PKG_BAZAAR`, 10 slots) with
//! a `server_items_dealing` row holding its kind and price. The client
//! commands: `BazaarDealCommand` lists (or re-prices), `BazaarUndealCommand`
//! takes down, `BazaarTradeCommand` buys, `BazaarCheckCommand` opens the
//! browse window (`processChackBazaar`), which then asks for the seller's
//! bag 7 itself (0x0131, answered by [`show`]).
//!
//! Wanted listings (stage 2, kind 20; [`crate::bazaar_wanted`]): the same
//! `BazaarDealCommand` lists one ([`seek`]), `BazaarUndealCommand` takes it
//! down, and `BazaarTradeCommand` with an item from the bag fills it
//! ([`fill`]). Bag 7 always goes out through `Database::bazaar_wire_rows`,
//! which adds their wire-only rows.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use crate::bazaar_plan::{
    BazaarRefusal, BuyRequest, ListRequest, MODE_SET, MODE_SINGLE, MODE_UNIT,
};
use crate::bazaar_wanted::{FillRequest, MODE_WANTED, SeekRequest, SeekReward};
use crate::data::InventoryItem;
use crate::database::{BazaarDone, Database};
use crate::inventory::{CAP_BAZAAR, PKG_BAZAAR, PKG_CURRENCY_CRYSTALS, PKG_NORMAL};
use crate::runtime::actor_registry::ActorRegistry;
use crate::runtime::quest_apply::{apply_send_game_message, apply_send_message};
use crate::world_manager::WorldManager;

/// "Your bazaar is either full or already contains that unique item."
const MSG_BAZAAR_FULL: u32 = 25107;
/// "Unable to complete transaction."
const MSG_UNABLE: u32 = 25111;
/// "You are unable to remove the item from your bazaar. You cannot hold
/// any more items."
const MSG_CANT_TAKE_DOWN: u32 = 25112;
/// The filler of a wanted listing: their bag has no room for the reward.
const MSG_FILL_BAG_FULL: u32 = 25108;
/// The filler of a wanted listing: the gil reward would pass their cap.
const MSG_FILL_GIL_CAP: u32 = 25104;
/// The filler of a wanted listing: they already hold the Unique reward.
const MSG_FILL_UNIQUE: u32 = 25103;
/// A wanted listing that offers the same kind of item it seeks.
const MSG_SAME_ITEM: u32 = 25113;
/// Not enough gil (Meteor's BazaarTradeCommand).
const MSG_NOT_ENOUGH_GIL: u32 = 40252;
const LOG_SYSTEM: u8 = 0x20;
/// The line every bazaar command gives while bazaars are off, and for the
/// seek kinds 30 and 40. The same text as `BAZAAR_NOT_AVAILABLE` in
/// scripts/lua/global.lua.
pub const NOT_YET: &str = "The bazaar isn't available yet.";
/// A wanted listing's take-down past the gil cap.
const TAKE_DOWN_GIL_CAP: &str =
    "You can't take this listing down: its gil would put you over the gil limit.";
/// A fill with another item, quality or count than sought.
const NOT_WANTED: &str =
    "That isn't what this listing seeks. The item, its quality and the count must all match.";
/// The asker can't hold the item.
const ASKER_BAG_FULL: &str = "That player can't hold any more items.";
/// A Unique item can't be sought.
const UNIQUE_WANTED: &str = "A unique item can't be sought in a bazaar.";

/// Players whose bazaar has listings (the seller flag), kept as they log
/// in, list, take down and sell.
static SELLERS: Mutex<Option<HashSet<u32>>> = Mutex::new(None);

/// Per viewer: the seller whose bazaar they were last sent, and each
/// row's (kind, price, wanted listing id) as sent. A buy is checked
/// against what the buyer was shown: the client's buy names the price but
/// not the kind. A fill names the wanted listing the filler was shown.
type Seen = HashMap<u32, (u32, HashMap<u64, (u8, u32, u64)>)>;
static SEEN: Mutex<Option<Seen>> = Mutex::new(None);

pub fn set_selling(player: u32, on: bool) {
    let mut g = SELLERS.lock().unwrap_or_else(|e| e.into_inner());
    let set = g.get_or_insert_with(HashSet::new);
    if on {
        set.insert(player);
    } else {
        set.remove(&player);
    }
}

pub fn is_selling(player: u32) -> bool {
    SELLERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|s| s.contains(&player))
}

fn remember_seen(viewer: u32, seller: u32, rows: &[InventoryItem]) {
    let mut g = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(HashMap::new).insert(
        viewer,
        (
            seller,
            rows.iter()
                .map(|r| {
                    (
                        r.unique_id,
                        (r.tag.bazaar_mode, r.tag.bazaar_price, r.tag.bazaar_listing),
                    )
                })
                .collect(),
        ),
    );
}

/// The (kind, price) `viewer` was last shown for `server_item_id` in
/// `seller`'s bazaar.
fn seen(viewer: u32, seller: u32, server_item_id: u64) -> Option<(u8, u32)> {
    seen_row(viewer, seller, server_item_id).map(|(m, p, _)| (m, p))
}

/// The wanted listing `viewer` was last shown at row `server_item_id` of
/// `asker`'s bazaar.
fn seen_listing(viewer: u32, asker: u32, server_item_id: u64) -> Option<u64> {
    seen_row(viewer, asker, server_item_id)
        .map(|(_, _, l)| l)
        .filter(|&l| l != 0)
}

fn seen_row(viewer: u32, seller: u32, server_item_id: u64) -> Option<(u8, u32, u64)> {
    let g = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let (s, rows) = g.as_ref()?.get(&viewer)?;
    if *s != seller {
        return None;
    }
    rows.get(&server_item_id).copied()
}

/// The seller flag property (`charaWork.eventTemp.bazaarRetail`, as
/// Meteor's `CheckBazaarFlags`): the money-bag mark on the nameplate.
/// None while bazaars are switched off.
pub fn flag_packets(seller: u32, on: bool) -> Vec<common::subpacket::SubPacket> {
    if !crate::gameplay::current().player_bazaar {
        return Vec::new();
    }
    let mut b =
        crate::packets::send::actor::ActorPropertyPacketBuilder::new(seller, "charaWork/bazaar");
    b.add_byte("charaWork.eventTemp.bazaarRetail", u8::from(on));
    b.done()
}

/// How far apart a buyer and a seller can be to browse and buy, in
/// yalms (3D). Our choice: no 1.0 source gives one. It is well inside the
/// distance at which players are spawned for each other
/// ([`crate::zone::area::BROADCAST_RADIUS`]), so a seller in range is
/// always an actor the buyer's client has.
pub const BAZAAR_RANGE: f32 = 15.0;
const _: () = assert!(BAZAAR_RANGE <= crate::zone::area::BROADCAST_RADIUS);

/// Why a seller's bazaar can't be browsed or bought from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unavailable {
    Offline,
    /// Another zone, private area or copy.
    Apart,
    TooFar,
    Yourself,
}

/// The rules for browsing and buying: the seller online, in the viewer's
/// zone, private area and copy, and within [`BAZAAR_RANGE`]. A seller busy
/// in a menu or a cutscene is not refused.
pub(crate) fn browse_ok(
    viewer: &crate::runtime::trade_apply::Spot,
    seller: &crate::runtime::trade_apply::Spot,
) -> Result<(), Unavailable> {
    if viewer.actor == seller.actor {
        return Err(Unavailable::Yourself);
    }
    if !seller.online || !viewer.online {
        return Err(Unavailable::Offline);
    }
    if viewer.zone != seller.zone
        || viewer.area != seller.area
        || viewer.instance != seller.instance
    {
        return Err(Unavailable::Apart);
    }
    let (a, b) = (viewer.pos, seller.pos);
    let d = ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2) + (a.2 - b.2).powi(2)).sqrt();
    if d > BAZAAR_RANGE {
        return Err(Unavailable::TooFar);
    }
    Ok(())
}

async fn reachable(
    registry: &ActorRegistry,
    world: &WorldManager,
    viewer: u32,
    seller: u32,
) -> Result<(), Unavailable> {
    use crate::runtime::trade_apply::spot;
    let v = spot(registry, world, None, viewer).await;
    let s = spot(registry, world, None, seller).await;
    browse_ok(&v, &s)
}

/// Whether `seller` is still spawned in `viewer`'s client.
async fn spawned_for(
    registry: &ActorRegistry,
    world: &WorldManager,
    viewer: u32,
    seller: u32,
) -> bool {
    let Some(h) = registry.get(viewer).await else {
        return false;
    };
    world
        .session(h.session_id)
        .await
        .is_some_and(|s| s.known_players.contains(&seller))
}

/// `BazaarCheckCommand`, before its script opens the browse window: the
/// target must be a seller who can be browsed now. If not, 25111 and no
/// window, so the client never waits on listings that won't come.
/// Returns whether the script should go on.
pub async fn check(registry: &ActorRegistry, world: &WorldManager, viewer: u32) -> bool {
    if !crate::gameplay::current().player_bazaar {
        // The script gives the "not yet" line.
        return true;
    }
    let target = match registry.get(viewer).await {
        Some(h) => h.character.read().await.chara.current_target,
        None => return false,
    };
    match reachable(registry, world, viewer, target).await {
        Ok(()) => true,
        Err(why) => {
            tracing::info!(viewer, target, ?why, "bazaar: browse refused");
            tell(registry, world, viewer, MSG_UNABLE).await;
            false
        }
    }
}

/// Send `seller`'s bazaar (bag 7) to `viewer`'s client, as the seller's
/// package, so the client's bazaar window has the listings to draw
/// (the answer to 0x0131). A seller who can't be browsed now (offline,
/// elsewhere, out of range), or whose listings can't be read, is sent as
/// an empty bazaar, which ends the window's "Loading...": but only while
/// the seller is still spawned in the viewer's client, never as a package
/// for an actor the client doesn't have.
pub async fn show(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    viewer: u32,
    seller: u32,
) {
    use crate::packets::send::actor_inventory as inv;
    if !crate::gameplay::current().player_bazaar {
        return;
    }
    let rows: Vec<InventoryItem> = match reachable(registry, world, viewer, seller).await {
        Ok(()) => match db.bazaar_wire_rows(seller).await {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(viewer, seller, error = %e, "bazaar: couldn't read the listings");
                Vec::new()
            }
        },
        Err(why) => {
            tracing::info!(
                viewer,
                seller,
                ?why,
                "bazaar: seller can't be browsed; sent empty"
            );
            Vec::new()
        }
    };
    remember_seen(viewer, seller, &rows);
    if !spawned_for(registry, world, viewer, seller).await {
        tracing::info!(
            viewer,
            seller,
            "bazaar: seller not spawned for the viewer; nothing sent"
        );
        return;
    }
    let mut subs = vec![
        inv::build_inventory_begin_change(seller, true),
        inv::build_inventory_set_begin(seller, CAP_BAZAAR, PKG_BAZAAR),
    ];
    subs.extend(
        rows.iter()
            .map(|r| inv::build_inventory_list_x01(seller, r)),
    );
    // The viewer's window keeps rows it was sent before: after a sale or a
    // take-down the list is shorter, so clear every slot past it.
    for slot in rows.len()..usize::from(CAP_BAZAAR) {
        subs.push(inv::build_inventory_remove_x01(seller, slot as u16));
    }
    subs.push(inv::build_inventory_set_end(seller));
    subs.push(inv::build_inventory_end_change(seller));
    tracing::info!(
        viewer,
        seller,
        listings = rows.len(),
        "bazaar: listings sent"
    );
    send_to(registry, world, viewer, subs).await;
}

/// Re-read whether `seller` has listings, and send the flag to them and
/// everyone near when it changed.
async fn update_flag(registry: &ActorRegistry, world: &WorldManager, db: &Database, seller: u32) {
    if !crate::gameplay::current().player_bazaar {
        return;
    }
    let on = match db.bazaar_is_selling(seller).await {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(seller, error = %e, "bazaar: couldn't read the listings for the flag");
            return;
        }
    };
    if on == is_selling(seller) {
        return;
    }
    set_selling(seller, on);
    for sub in flag_packets(seller, on) {
        let bytes = sub.to_bytes();
        crate::runtime::dispatcher::send_to_self_if_player(registry, world, seller, bytes.clone())
            .await;
        crate::runtime::dispatcher::broadcast_to_neighbours(world, registry, seller, bytes).await;
    }
    tracing::info!(seller, on, "bazaar: flag sent");
}

/// What `BazaarDealCommand` passed, unchecked.
#[derive(Debug, Clone, Copy, Default)]
pub struct DealArgs {
    pub server_item_id: Option<i64>,
    pub item_package: Option<i64>,
    pub slot: Option<i64>,
    pub mode: Option<i64>,
    pub quantity: Option<i64>,
    pub price: Option<i64>,
}

/// What `BazaarTradeCommand` passed, unchecked.
#[derive(Debug, Clone, Copy, Default)]
pub struct BuyArgs {
    pub seller: Option<i64>,
    pub server_item_id: Option<i64>,
    pub slot: Option<i64>,
    pub price: Option<i64>,
    pub quantity: Option<i64>,
}

/// The list request from the client's values, or None for anything that
/// isn't a stage 1 gil listing from the bag or the bazaar.
pub fn list_request(a: &DealArgs) -> Option<ListRequest> {
    let mode = u8::try_from(a.mode?).ok()?;
    if !matches!(mode, MODE_SINGLE | MODE_UNIT | MODE_SET) {
        return None;
    }
    let pkg = a.item_package?;
    if pkg != i64::from(PKG_NORMAL) && pkg != i64::from(PKG_BAZAAR) {
        return None;
    }
    Some(ListRequest {
        server_item_id: u64::try_from(a.server_item_id?).ok()?,
        slot: u16::try_from(a.slot?).ok()?,
        mode,
        quantity: i32::try_from(a.quantity?).ok()?,
        price: a.price?,
    })
}

/// List, or re-price a listing.
pub async fn deal(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    player: u32,
    a: DealArgs,
) {
    if !crate::gameplay::current().player_bazaar {
        say(registry, world, player, NOT_YET).await;
        return;
    }
    let Some(req) = list_request(&a) else {
        // The seek kinds 30/40, or something else: not yet.
        tracing::info!(player, ?a, "bazaar: listing kind not supported yet");
        say(registry, world, player, NOT_YET).await;
        return;
    };
    match db.bazaar_list(player, req).await {
        Ok(Ok(done)) => {
            tracing::info!(player, ?req, "bazaar: listed");
            resend(registry, world, db, &done, true, false).await;
            update_flag(registry, world, db, player).await;
        }
        Ok(Err(why)) => {
            tracing::info!(player, ?req, ?why, "bazaar: listing refused");
            let text = match why {
                BazaarRefusal::BazaarFull => MSG_BAZAAR_FULL,
                BazaarRefusal::Equipped(classes) => {
                    let line = crate::runtime::quest_apply::equipped_by_message(&classes, "sold");
                    say(registry, world, player, &line).await;
                    return;
                }
                _ => MSG_UNABLE,
            };
            tell(registry, world, player, text).await;
        }
        Err(e) => {
            tracing::error!(player, ?req, error = %e, "bazaar: listing failed");
            tell(registry, world, player, MSG_UNABLE).await;
            resend_owner(registry, world, db, player, true, false).await;
        }
    }
}

/// What `BazaarDealCommand` passed for a wanted listing (kind 20),
/// unchecked.
#[derive(Debug, Clone, Copy, Default)]
pub struct SeekArgs {
    pub mode: Option<i64>,
    pub wanted_sid: Option<i64>,
    pub wanted_package: Option<i64>,
    pub wanted_slot: Option<i64>,
    pub wanted_quantity: Option<i64>,
    /// An item reward; None for gil.
    pub reward_sid: Option<i64>,
    pub reward_package: Option<i64>,
    pub reward_slot: Option<i64>,
    pub reward_quantity: Option<i64>,
    /// A gil reward.
    pub reward_gil: Option<i64>,
}

/// The wanted listing from the client's values: the item sought and an
/// item reward both from the bag. None for anything else.
pub fn seek_request(a: &SeekArgs) -> Option<SeekRequest> {
    if a.mode? != i64::from(MODE_WANTED) || a.wanted_package? != i64::from(PKG_NORMAL) {
        return None;
    }
    let reward = match (a.reward_sid, a.reward_gil) {
        (None, Some(g)) => SeekReward::Gil(g),
        (Some(sid), None) => {
            if a.reward_package? != i64::from(PKG_NORMAL) {
                return None;
            }
            SeekReward::Item {
                sid: u64::try_from(sid).ok()?,
                slot: u16::try_from(a.reward_slot?).ok()?,
                quantity: i32::try_from(a.reward_quantity?).ok()?,
            }
        }
        _ => return None,
    };
    Some(SeekRequest {
        wanted_sid: u64::try_from(a.wanted_sid?).ok()?,
        wanted_slot: u16::try_from(a.wanted_slot?).ok()?,
        quantity: i32::try_from(a.wanted_quantity?).ok()?,
        reward,
    })
}

/// The line for a refusal, as a client text id or our own text.
enum Line {
    Text(u32),
    Say(String),
}

fn refusal_line(why: &BazaarRefusal, verb: &str) -> Line {
    match why {
        BazaarRefusal::BazaarFull => Line::Text(MSG_BAZAAR_FULL),
        BazaarRefusal::BagFull => Line::Text(MSG_CANT_TAKE_DOWN),
        BazaarRefusal::NotEnoughGil => Line::Text(MSG_NOT_ENOUGH_GIL),
        BazaarRefusal::Equipped(classes) => Line::Say(
            crate::runtime::quest_apply::equipped_by_message(classes, verb),
        ),
        BazaarRefusal::TakeDownGilCap => Line::Say(TAKE_DOWN_GIL_CAP.into()),
        BazaarRefusal::SameItem => Line::Text(MSG_SAME_ITEM),
        BazaarRefusal::NotWanted => Line::Say(NOT_WANTED.into()),
        BazaarRefusal::AskerBagFull => Line::Say(ASKER_BAG_FULL.into()),
        BazaarRefusal::UniqueWanted => Line::Say(UNIQUE_WANTED.into()),
        _ => Line::Text(MSG_UNABLE),
    }
}

/// A refusal as the filler of a wanted listing hears it: the client has
/// its own texts for the filler's full bag, gil cap and Unique reward.
fn fill_refusal_line(why: &BazaarRefusal) -> Line {
    match why {
        BazaarRefusal::BagFull => Line::Text(MSG_FILL_BAG_FULL),
        BazaarRefusal::FillerGilCap => Line::Text(MSG_FILL_GIL_CAP),
        BazaarRefusal::Unique => Line::Text(MSG_FILL_UNIQUE),
        other => refusal_line(other, "given"),
    }
}

async fn tell_line(registry: &ActorRegistry, world: &WorldManager, to: u32, line: Line) {
    match line {
        Line::Text(t) => tell(registry, world, to, t).await,
        Line::Say(s) => say(registry, world, to, &s).await,
    }
}

async fn refuse(
    registry: &ActorRegistry,
    world: &WorldManager,
    to: u32,
    why: &BazaarRefusal,
    verb: &str,
) {
    match refusal_line(why, verb) {
        Line::Text(t) => tell(registry, world, to, t).await,
        Line::Say(s) => say(registry, world, to, &s).await,
    }
}

/// List a wanted listing (kind 20).
pub async fn seek(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    player: u32,
    a: SeekArgs,
) {
    if !crate::gameplay::current().player_bazaar {
        say(registry, world, player, NOT_YET).await;
        return;
    }
    let Some(req) = seek_request(&a) else {
        tracing::info!(player, ?a, "bazaar: wanted listing with bad values");
        tell(registry, world, player, MSG_UNABLE).await;
        return;
    };
    match db.bazaar_seek(player, req).await {
        Ok(Ok(done)) => {
            tracing::info!(player, ?req, "bazaar: wanted listed");
            resend(registry, world, db, &done, true, true).await;
            update_flag(registry, world, db, player).await;
        }
        Ok(Err(why)) => {
            tracing::info!(player, ?req, ?why, "bazaar: wanted listing refused");
            refuse(registry, world, player, &why, "offered").await;
        }
        Err(e) => {
            tracing::error!(player, ?req, error = %e, "bazaar: wanted listing failed");
            tell(registry, world, player, MSG_UNABLE).await;
            resend_owner(registry, world, db, player, true, true).await;
        }
    }
}

/// What `BazaarTradeCommand` passed when the buyer gives an item (filling
/// a wanted listing), unchecked.
#[derive(Debug, Clone, Copy, Default)]
pub struct FillArgs {
    pub asker: Option<i64>,
    pub reward_sid: Option<i64>,
    pub reward_slot: Option<i64>,
    pub give_package: Option<i64>,
    pub give_slot: Option<i64>,
    pub quantity: Option<i64>,
}

/// Why a fill's arguments name no listing the filler can fill.
#[derive(Debug, PartialEq, Eq)]
enum FillParse {
    Missing,
    /// The filler was never sent this listing (by this asker).
    NeverShown(u32),
}

/// The fill `player`'s client asked for, naming the listing they were
/// shown at that row.
fn fill_request(player: u32, a: &FillArgs) -> Result<(u32, FillRequest), FillParse> {
    let parsed = (|| {
        if a.give_package? != i64::from(PKG_NORMAL) {
            return None;
        }
        Some((
            u32::try_from(a.asker?).ok()?,
            u64::try_from(a.reward_sid?).ok()?,
            u16::try_from(a.reward_slot?).ok()?,
            u16::try_from(a.give_slot?).ok()?,
            i32::try_from(a.quantity?).ok()?,
        ))
    })();
    let (asker, reward_sid, reward_slot, give_slot, quantity) = parsed.ok_or(FillParse::Missing)?;
    let listing = seen_listing(player, asker, reward_sid).ok_or(FillParse::NeverShown(asker))?;
    Ok((
        asker,
        FillRequest {
            listing,
            reward_sid,
            reward_slot,
            give_slot,
            quantity,
        },
    ))
}

/// Fill another player's wanted listing from the bag.
pub async fn fill(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    player: u32,
    a: FillArgs,
) {
    if !crate::gameplay::current().player_bazaar {
        say(registry, world, player, NOT_YET).await;
        return;
    }
    let (asker, req) = match fill_request(player, &a) {
        Ok(v) => v,
        Err(FillParse::Missing) => {
            tracing::info!(player, ?a, "bazaar: fill with missing values");
            tell(registry, world, player, MSG_UNABLE).await;
            return;
        }
        Err(FillParse::NeverShown(asker)) => {
            tracing::info!(player, asker, ?a, "bazaar: fill of a listing never shown");
            refuse(registry, world, player, &BazaarRefusal::Gone, "given").await;
            show(registry, world, db, player, asker).await;
            return;
        }
    };
    if let Err(why) = reachable(registry, world, player, asker).await {
        tracing::info!(
            player,
            asker,
            ?why,
            "bazaar: fill for a player who can't be browsed"
        );
        tell(registry, world, player, MSG_UNABLE).await;
        show(registry, world, db, player, asker).await;
        return;
    }
    match db.bazaar_fill(player, asker, req).await {
        Ok(Ok(done)) => {
            if let Some(p) = &done.fill {
                tracing::info!(
                    filler = player,
                    asker,
                    listing = p.listing.id,
                    item = p.listing.item_id,
                    quantity = p.listing.quantity,
                    reward_gil = p.listing.reward_gil,
                    reward_item = ?p.reward_item,
                    "bazaar: wanted filled"
                );
            }
            resend(registry, world, db, &done, true, true).await;
            show(registry, world, db, player, asker).await;
            update_flag(registry, world, db, asker).await;
        }
        Ok(Err(why)) => {
            tracing::info!(filler = player, asker, ?req, ?why, "bazaar: fill refused");
            tell_line(registry, world, player, fill_refusal_line(&why)).await;
            show(registry, world, db, player, asker).await;
        }
        Err(e) => {
            tracing::error!(filler = player, asker, ?req, error = %e, "bazaar: fill failed");
            tell(registry, world, player, MSG_UNABLE).await;
            resend_owner(registry, world, db, player, true, true).await;
            resend_owner(registry, world, db, asker, true, true).await;
            show(registry, world, db, player, asker).await;
        }
    }
}

/// Take a listing down. Works while bazaars are off, so nothing stays
/// stuck in bag 7.
pub async fn undeal(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    player: u32,
    server_item_id: Option<i64>,
    slot: Option<i64>,
) {
    let (Some(sid), Some(slot)) = (
        server_item_id.and_then(|v| u64::try_from(v).ok()),
        slot.and_then(|v| u16::try_from(v).ok()),
    ) else {
        tell(registry, world, player, MSG_UNABLE).await;
        return;
    };
    match db.bazaar_unlist(player, sid, slot).await {
        Ok(Ok(done)) => {
            tracing::info!(player, sid, "bazaar: taken down");
            // Currency too: a wanted listing's held gil comes back.
            resend(registry, world, db, &done, true, true).await;
            update_flag(registry, world, db, player).await;
        }
        Ok(Err(why)) => {
            tracing::info!(player, sid, ?why, "bazaar: take-down refused");
            refuse(registry, world, player, &why, "taken down").await;
        }
        Err(e) => {
            tracing::error!(player, sid, error = %e, "bazaar: take-down failed");
            tell(registry, world, player, MSG_UNABLE).await;
            resend_owner(registry, world, db, player, true, false).await;
        }
    }
}

/// Buy from a bazaar: the listing by server item id, at the kind and price
/// the buyer was shown and the quantity they picked.
pub async fn buy(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    player: u32,
    a: BuyArgs,
) {
    if !crate::gameplay::current().player_bazaar {
        say(registry, world, player, NOT_YET).await;
        return;
    }
    let parsed = (|| {
        Some((
            u32::try_from(a.seller?).ok()?,
            u64::try_from(a.server_item_id?).ok()?,
            u16::try_from(a.slot?).ok()?,
            a.price?,
            i32::try_from(a.quantity?).ok()?,
        ))
    })();
    let Some((seller, sid, slot, price, quantity)) = parsed else {
        tracing::info!(player, ?a, "bazaar: buy with missing values");
        tell(registry, world, player, MSG_UNABLE).await;
        return;
    };
    // The kind the buyer was shown; the price must be the one shown too.
    let Some((mode, shown_price)) = seen(player, seller, sid) else {
        tracing::info!(player, seller, sid, "bazaar: buy of a listing never shown");
        tell(registry, world, player, MSG_UNABLE).await;
        return;
    };
    if i64::from(shown_price) != price {
        tracing::info!(
            player,
            seller,
            sid,
            price,
            shown_price,
            "bazaar: buy at another price"
        );
        tell(registry, world, player, MSG_UNABLE).await;
        show(registry, world, db, player, seller).await;
        return;
    }
    if let Err(why) = reachable(registry, world, player, seller).await {
        tracing::info!(
            player,
            seller,
            ?why,
            "bazaar: buy from a seller who can't be browsed"
        );
        tell(registry, world, player, MSG_UNABLE).await;
        show(registry, world, db, player, seller).await;
        return;
    }
    let req = BuyRequest {
        server_item_id: sid,
        slot,
        mode,
        price,
        quantity,
    };
    match db.bazaar_buy(player, seller, req).await {
        Ok(Ok(done)) => {
            if let Some(p) = &done.buy {
                tracing::info!(
                    buyer = player,
                    seller,
                    sid,
                    item = p.item_id,
                    quantity = p.quantity,
                    total = p.total,
                    tax = p.tax,
                    "bazaar: sold"
                );
            }
            resend(registry, world, db, &done, true, true).await;
            show(registry, world, db, player, seller).await;
            update_flag(registry, world, db, seller).await;
        }
        Ok(Err(why)) => {
            tracing::info!(buyer = player, seller, ?req, ?why, "bazaar: buy refused");
            let text = match why {
                BazaarRefusal::NotEnoughGil => MSG_NOT_ENOUGH_GIL,
                _ => MSG_UNABLE,
            };
            tell(registry, world, player, text).await;
            show(registry, world, db, player, seller).await;
        }
        Err(e) => {
            tracing::error!(buyer = player, seller, ?req, error = %e, "bazaar: buy failed");
            tell(registry, world, player, MSG_UNABLE).await;
            resend_owner(registry, world, db, player, true, true).await;
            resend_owner(registry, world, db, seller, true, true).await;
            show(registry, world, db, player, seller).await;
        }
    }
}

async fn online(registry: &ActorRegistry, id: u32) -> bool {
    registry.get(id).await.is_some_and(|h| h.session_id != 0)
}

/// Send each touched player their packages again, every row, with the
/// slots past the new ends cleared.
async fn resend(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    done: &BazaarDone,
    bazaar: bool,
    currency: bool,
) {
    for &(owner, bag_len, bazaar_len) in &done.before {
        send_packages(
            registry,
            world,
            db,
            owner,
            bag_len,
            bazaar.then_some(bazaar_len),
            currency,
        )
        .await;
    }
}

async fn resend_owner(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    owner: u32,
    bazaar: bool,
    currency: bool,
) {
    send_packages(
        registry,
        world,
        db,
        owner,
        usize::from(crate::inventory::CAP_NORMAL),
        bazaar.then_some(usize::from(CAP_BAZAAR)),
        currency,
    )
    .await;
}

async fn send_packages(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    owner: u32,
    bag_len: usize,
    bazaar_len: Option<usize>,
    currency: bool,
) {
    use crate::packets::send::actor_inventory as inv;
    if !online(registry, owner).await {
        return;
    }
    let mut wanted = vec![(PKG_NORMAL, bag_len)];
    if let Some(n) = bazaar_len {
        wanted.push((PKG_BAZAAR, n));
    }
    if currency {
        wanted.push((PKG_CURRENCY_CRYSTALS, 0));
    }
    let mut subs = Vec::new();
    for (pkg, old_len) in wanted {
        let rows = if pkg == PKG_BAZAAR {
            db.bazaar_wire_rows(owner).await
        } else {
            db.get_item_package(owner, u32::from(pkg)).await
        };
        let rows = match rows {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(owner, pkg, error = %e, "bazaar: couldn't re-read a package; not sent");
                continue;
            }
        };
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

async fn tell(registry: &ActorRegistry, world: &WorldManager, to: u32, text: u32) {
    apply_send_game_message(
        to,
        crate::packets::send::WORLD_MASTER_ACTOR_ID,
        text,
        LOG_SYSTEM,
        &[],
        registry,
        world,
    )
    .await;
}

async fn say(registry: &ActorRegistry, world: &WorldManager, to: u32, text: &str) {
    apply_send_message(to, LOG_SYSTEM, "", text, registry, world).await;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn at(actor: u32, x: f32) -> crate::runtime::trade_apply::Spot {
        crate::runtime::trade_apply::Spot {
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

    /// Browse and buy only from a seller online, in the same zone, private
    /// area and copy, and within range; a seller in a menu is fine.
    #[test]
    fn a_seller_is_browsed_only_together_and_in_range() {
        let me = at(1, 0.0);
        assert_eq!(browse_ok(&me, &at(2, BAZAAR_RANGE)), Ok(()));
        let busy = crate::runtime::trade_apply::Spot {
            event_owner: 0xA0F0_0001,
            ..at(2, 1.0)
        };
        assert_eq!(browse_ok(&me, &busy), Ok(()));
        assert_eq!(
            browse_ok(&me, &at(2, BAZAAR_RANGE + 0.5)),
            Err(Unavailable::TooFar)
        );
        let offline = crate::runtime::trade_apply::Spot {
            online: false,
            ..at(2, 1.0)
        };
        assert_eq!(browse_ok(&me, &offline), Err(Unavailable::Offline));
        for apart in [
            crate::runtime::trade_apply::Spot {
                zone: 133,
                ..at(2, 1.0)
            },
            crate::runtime::trade_apply::Spot {
                area: Some(("PrivateAreaMasterPast".into(), 1)),
                ..at(2, 1.0)
            },
            crate::runtime::trade_apply::Spot {
                instance: 4,
                ..at(2, 1.0)
            },
        ] {
            assert_eq!(browse_ok(&me, &apart), Err(Unavailable::Apart));
        }
        assert_eq!(browse_ok(&me, &at(1, 0.0)), Err(Unavailable::Yourself));
    }

    fn deal(mode: i64, pkg: i64) -> DealArgs {
        DealArgs {
            server_item_id: Some(284),
            item_package: Some(pkg),
            slot: Some(7),
            mode: Some(mode),
            quantity: Some(1),
            price: Some(1234),
        }
    }

    #[test]
    fn only_gil_listings_from_the_bag_or_bazaar_are_stage_one() {
        assert!(list_request(&deal(11, 0)).is_some());
        assert!(list_request(&deal(12, 0)).is_some());
        assert!(list_request(&deal(13, 7)).is_some());
        // seek kinds
        for m in [20, 30, 40, 0, 255, -1] {
            assert!(list_request(&deal(m, 0)).is_none(), "{m}");
        }
        // other packages: key items, currency, loot...
        for p in [99, 100, 4, 5, -1] {
            assert!(list_request(&deal(11, p)).is_none(), "{p}");
        }
        let mut nil = deal(11, 0);
        nil.server_item_id = None;
        assert!(list_request(&nil).is_none());
        nil = deal(11, 0);
        nil.server_item_id = Some(-3);
        assert!(list_request(&nil).is_none());
    }

    #[test]
    fn a_buy_uses_the_kind_and_price_last_shown_to_that_buyer() {
        let mut row = InventoryItem {
            unique_id: 486,
            ..Default::default()
        };
        row.tag.bazaar_mode = MODE_SET;
        row.tag.bazaar_price = 300;
        remember_seen(9_001, 2, std::slice::from_ref(&row));
        assert_eq!(seen(9_001, 2, 486), Some((MODE_SET, 300)));
        assert_eq!(seen(9_001, 3, 486), None, "another seller");
        assert_eq!(seen(9_002, 2, 486), None, "another viewer");
        // a later look replaces it
        row.tag.bazaar_mode = MODE_UNIT;
        remember_seen(9_001, 2, &[row]);
        assert_eq!(seen(9_001, 2, 486), Some((MODE_UNIT, 300)));
    }

    fn seek_args(reward_sid: Option<i64>, reward_gil: Option<i64>) -> SeekArgs {
        SeekArgs {
            mode: Some(20),
            wanted_sid: Some(331),
            wanted_package: Some(0),
            wanted_slot: Some(48),
            wanted_quantity: Some(3),
            reward_sid,
            reward_package: Some(0),
            reward_slot: Some(7),
            reward_quantity: Some(1),
            reward_gil,
        }
    }

    #[test]
    fn a_wanted_listing_is_kind_20_from_the_bag_with_gil_or_an_item() {
        assert_eq!(
            seek_request(&seek_args(None, Some(200))).map(|r| r.reward),
            Some(SeekReward::Gil(200))
        );
        assert_eq!(
            seek_request(&seek_args(Some(284), None)).map(|r| r.reward),
            Some(SeekReward::Item {
                sid: 284,
                slot: 7,
                quantity: 1
            })
        );
        // both, neither, another kind, another package
        assert!(seek_request(&seek_args(Some(284), Some(200))).is_none());
        assert!(seek_request(&seek_args(None, None)).is_none());
        for m in [11, 30, 40] {
            let a = SeekArgs {
                mode: Some(m),
                ..seek_args(None, Some(1))
            };
            assert!(seek_request(&a).is_none(), "{m}");
        }
        let key_item = SeekArgs {
            wanted_package: Some(100),
            ..seek_args(None, Some(1))
        };
        assert!(seek_request(&key_item).is_none());
        let reward_from_gear = SeekArgs {
            reward_package: Some(7),
            ..seek_args(Some(284), None)
        };
        assert!(seek_request(&reward_from_gear).is_none());
    }

    /// Every refusal the player can cause gets a line that says why.
    #[test]
    fn wanted_refusals_say_why() {
        for (why, text) in [
            (BazaarRefusal::TakeDownGilCap, TAKE_DOWN_GIL_CAP),
            (BazaarRefusal::NotWanted, NOT_WANTED),
            (BazaarRefusal::AskerBagFull, ASKER_BAG_FULL),
            (BazaarRefusal::UniqueWanted, UNIQUE_WANTED),
        ] {
            assert!(
                matches!(refusal_line(&why, "x"), Line::Say(s) if s == text),
                "{why:?}"
            );
        }
        assert!(matches!(
            refusal_line(&BazaarRefusal::BazaarFull, "x"),
            Line::Text(MSG_BAZAAR_FULL)
        ));
        assert!(matches!(
            refusal_line(&BazaarRefusal::NotEnoughGil, "x"),
            Line::Text(MSG_NOT_ENOUGH_GIL)
        ));
        assert!(matches!(
            refusal_line(&BazaarRefusal::SameItem, "x"),
            Line::Text(MSG_SAME_ITEM)
        ));
        // the filler hears the client's own fill texts
        for (why, id) in [
            (BazaarRefusal::BagFull, MSG_FILL_BAG_FULL),
            (BazaarRefusal::FillerGilCap, MSG_FILL_GIL_CAP),
            (BazaarRefusal::Unique, MSG_FILL_UNIQUE),
        ] {
            assert!(
                matches!(fill_refusal_line(&why), Line::Text(t) if t == id),
                "{why:?}"
            );
        }
        // a take-down keeps its own bag-full text
        assert!(matches!(
            refusal_line(&BazaarRefusal::BagFull, "x"),
            Line::Text(MSG_CANT_TAKE_DOWN)
        ));
        assert!(matches!(
            fill_refusal_line(&BazaarRefusal::AskerBagFull),
            Line::Say(s) if s == ASKER_BAG_FULL
        ));
    }

    fn fill_args(asker: u32, reward_sid: u64) -> FillArgs {
        FillArgs {
            asker: Some(i64::from(asker)),
            reward_sid: Some(reward_sid as i64),
            reward_slot: Some(0),
            give_package: Some(0),
            give_slot: Some(3),
            quantity: Some(2),
        }
    }

    /// A fill names the listing its filler was last sent at that row; a
    /// filler who was never sent the bazaar has none to name.
    #[test]
    fn a_fill_names_the_listing_the_filler_was_shown() {
        let w = crate::bazaar_wanted::Wanted {
            id: 41,
            item_id: 7,
            quality: 1,
            quantity: 2,
            reward_gil: 50,
            reward_row: None,
        };
        let rows = crate::bazaar_wanted::layout(&[], std::slice::from_ref(&w));
        let sid = w.reward_wire_id();
        assert_eq!(
            fill_request(9_101, &fill_args(3, sid)),
            Err(FillParse::NeverShown(3)),
            "never sent"
        );
        remember_seen(9_101, 3, &rows);
        let (asker, req) = fill_request(9_101, &fill_args(3, sid)).unwrap();
        assert_eq!((asker, req.listing, req.reward_sid), (3, 41, sid));
        // another viewer, or another asker than the one sent
        assert_eq!(
            fill_request(9_102, &fill_args(3, sid)),
            Err(FillParse::NeverShown(3))
        );
        assert_eq!(
            fill_request(9_101, &fill_args(4, sid)),
            Err(FillParse::NeverShown(4))
        );
        // a sale row carries no listing
        let mut sale = rows[0].clone();
        sale.unique_id = 486;
        sale.tag.bazaar_listing = 0;
        remember_seen(9_101, 3, &[sale]);
        assert_eq!(
            fill_request(9_101, &fill_args(3, 486)),
            Err(FillParse::NeverShown(3))
        );
        let missing = FillArgs {
            quantity: None,
            ..fill_args(3, sid)
        };
        assert_eq!(fill_request(9_101, &missing), Err(FillParse::Missing));
    }

    #[test]
    fn the_seller_set_follows_set_selling() {
        set_selling(9_101, true);
        assert!(is_selling(9_101));
        set_selling(9_101, false);
        assert!(!is_selling(9_101));
    }
}
