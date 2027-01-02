// XIVLegacy Server — FINAL FANTASY XIV v1.23b server (lobby/world/map)
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Wanted listings (#914, stage 2: the client's bazaar kind 20) as plans,
//! like [`crate::bazaar_plan`]: a player asks for an item (what they point
//! at in their own bag, at that quality, in a count) and offers gil or an
//! item for it. Another player fills it from their bag and gets the reward.
//!
//! A listing is a `characters_bazaar_wanted` row. The wanted item is never
//! a real row, and neither is a gil reward: the client is sent them as
//! wire-only rows in the asker's bag 7, made here at send time
//! ([`layout`]), with ids from a range no server item id reaches
//! ([`is_wire_id`]). Nothing else in the server reads that range, so no
//! item path can turn one into something real. An item reward is a real
//! row in bag 7 with a dealing row of kind 20, held there like a listing
//! for sale.
//!
//! Slots: the real rows keep their packed slots 0..r; the wire rows follow
//! them, listing by listing, oldest first, and every send works them out
//! again. A row leaving moves the wire rows down with the rest, and a
//! reward's pointer (`dealingAttached1`, package << 16 | slot) is written
//! at send time from the same layout, so it always names its own wanted
//! row. The client holds 10 rows in bag 7: the wire rows count.
//!
//! Gil: a gil reward leaves the asker's gil when they list ([`GIL_HOLD`])
//! and sits in the listing until a take-down gives it back
//! ([`GIL_RELEASE`]) or a fill pays it to the filler ([`GIL_PAYOUT`]).
//! The client's fill window (the bazaar edit window, mode 6) shows no
//! charge, so the filler pays none.

use std::collections::HashSet;

use crate::bazaar_plan::{BazaarRefusal, Packages, RewardRef, Write, pack, place_into_bag};
use crate::data::InventoryItem;
use crate::inventory::{CAP_BAZAAR, PKG_BAZAAR, PKG_NORMAL};
use crate::trade::GIL_ITEM_ID;
use crate::trade_swap::CatalogInfo;

/// The client's wanted kind: an item sought for gil or an item.
pub const MODE_WANTED: u8 = 20;

/// Wire-only row ids: `WIRE_BASE + 2 * listing id` (the reward, for a gil
/// reward) and `+ 1` (the wanted item). Below 2^53, so a number in any
/// Lua keeps them exact; far above any `server_items` id.
pub const WIRE_BASE: u64 = 1 << 52;
const WIRE_END: u64 = 1 << 53;

/// Gil log reasons. Carried gil plus the gil held in open listings stays
/// the same through a hold, a release and a payout.
pub const GIL_HOLD: &str = "bazaar wanted hold";
pub const GIL_RELEASE: &str = "bazaar wanted release";
pub const GIL_PAYOUT: &str = "bazaar wanted payout";

/// One wanted listing, as `characters_bazaar_wanted` has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    pub id: u64,
    pub item_id: u32,
    pub quality: u8,
    pub quantity: i32,
    /// Held gil: the reward of a gil-reward listing (0 for an item reward).
    pub reward_gil: i64,
    /// An item reward: its row in the asker's bag 7.
    pub reward_row: Option<u64>,
}

impl Wanted {
    pub fn reward_wire_id(&self) -> u64 {
        WIRE_BASE + self.id * 2
    }

    pub fn wanted_wire_id(&self) -> u64 {
        WIRE_BASE + self.id * 2 + 1
    }

    /// Wire-only rows the listing takes in bag 7.
    fn wire_rows(&self) -> usize {
        if self.reward_row.is_some() { 1 } else { 2 }
    }
}

/// Whether `sid` is a wire-only row's id (never a real row).
pub fn is_wire_id(sid: u64) -> bool {
    (WIRE_BASE..WIRE_END).contains(&sid)
}

/// Bag 7 rows the client is sent for `real` real rows and `wanted`.
pub fn rows_used(real: usize, wanted: &[Wanted]) -> usize {
    real + wanted.iter().map(Wanted::wire_rows).sum::<usize>()
}

/// Where one listing's two rows sit on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    pub reward_sid: u64,
    pub reward_slot: u16,
    pub wanted_sid: u64,
    pub wanted_slot: u16,
}

/// Each listing's place, by index into `wanted`: after the real rows, in
/// order. A listing whose item reward row is missing is left out (never
/// the case after a committed change: both go in one transaction).
pub fn placements(real: &[InventoryItem], wanted: &[Wanted]) -> Vec<(usize, Placed)> {
    let mut next = real.len() as u16;
    let mut out = Vec::new();
    for (i, w) in wanted.iter().enumerate() {
        match w.reward_row {
            Some(sid) => {
                let Some(r) = real.iter().find(|r| r.unique_id == sid) else {
                    continue;
                };
                out.push((
                    i,
                    Placed {
                        reward_sid: sid,
                        reward_slot: r.slot,
                        wanted_sid: w.wanted_wire_id(),
                        wanted_slot: next,
                    },
                ));
                next += 1;
            }
            None => {
                out.push((
                    i,
                    Placed {
                        reward_sid: w.reward_wire_id(),
                        reward_slot: next,
                        wanted_sid: w.wanted_wire_id(),
                        wanted_slot: next + 1,
                    },
                ));
                next += 2;
            }
        }
    }
    out
}

/// A reward's pointer at its wanted row (`dealingAttached1`).
fn attached(slot: u16) -> u32 {
    (u32::from(PKG_BAZAAR) << 16) | u32::from(slot)
}

fn wire_row(unique_id: u64, item_id: u32, quantity: i32, quality: u8, slot: u16) -> InventoryItem {
    InventoryItem {
        unique_id,
        item_id,
        quantity,
        quality,
        slot,
        link_slot: 0xFFFF,
        item_package: PKG_BAZAAR,
        tag: Default::default(),
    }
}

/// Bag 7 as the client is sent it: the real rows, then each listing's
/// wire-only rows, in slot order, every reward pointing at its wanted row.
pub fn layout(real: &[InventoryItem], wanted: &[Wanted]) -> Vec<InventoryItem> {
    let mut out = real.to_vec();
    for (i, p) in placements(real, wanted) {
        let w = &wanted[i];
        if w.reward_row.is_some() {
            if let Some(r) = out.iter_mut().find(|r| r.unique_id == p.reward_sid) {
                r.tag.bazaar_attached = attached(p.wanted_slot);
                r.tag.bazaar_listing = w.id;
            }
        } else {
            let mut r = wire_row(
                p.reward_sid,
                GIL_ITEM_ID,
                i32::try_from(w.reward_gil).unwrap_or(i32::MAX),
                1,
                p.reward_slot,
            );
            r.tag.bazaar_mode = MODE_WANTED;
            r.tag.bazaar_attached = attached(p.wanted_slot);
            r.tag.bazaar_listing = w.id;
            out.push(r);
        }
        let mut s = wire_row(
            p.wanted_sid,
            w.item_id,
            w.quantity,
            w.quality,
            p.wanted_slot,
        );
        s.tag.bazaar_wanted = true;
        s.tag.bazaar_listing = w.id;
        out.push(s);
    }
    out.sort_by_key(|r| r.slot);
    out
}

/// The listing the client named by a row of it (the reward or the wanted
/// row), id and slot as it was shown them.
pub fn find_listing(p: &Packages, sid: u64, slot: u16) -> Option<(&Wanted, Placed)> {
    placements(&p.bazaar, &p.wanted)
        .into_iter()
        .find(|(_, pl)| {
            (pl.reward_sid == sid && pl.reward_slot == slot)
                || (pl.wanted_sid == sid && pl.wanted_slot == slot)
        })
        .map(|(i, pl)| (&p.wanted[i], pl))
}

/// Whether `sid` names part of one of `p`'s wanted listings.
pub fn names_listing(p: &Packages, sid: u64) -> bool {
    is_wire_id(sid) || p.wanted.iter().any(|w| w.reward_row == Some(sid))
}

/// What the asker's client asked (`BazaarDealCommand`, kind 20).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeekRequest {
    /// The bag row they pointed at: the item and quality sought.
    pub wanted_sid: u64,
    pub wanted_slot: u16,
    /// How many are sought.
    pub quantity: i32,
    pub reward: SeekReward,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekReward {
    Gil(i64),
    /// Part or all of a bag row.
    Item {
        sid: u64,
        slot: u16,
        quantity: i32,
    },
}

/// List a wanted listing. `reward_cat`, `reward_equipped`: the item
/// reward's catalog row and the classes that have it equipped (unused for
/// gil).
pub fn plan_seek(
    p: &Packages,
    req: &SeekRequest,
    wanted_cat: CatalogInfo,
    reward_cat: CatalogInfo,
    reward_equipped: &[u8],
    gil_cap: i64,
) -> Result<Vec<Write>, BazaarRefusal> {
    let want = p
        .bag
        .iter()
        .find(|r| r.unique_id == req.wanted_sid && r.slot == req.wanted_slot)
        .ok_or(BazaarRefusal::Gone)?;
    if want.item_id == GIL_ITEM_ID
        || req.quantity < 1
        || i64::from(req.quantity) > wanted_cat.max_stack
    {
        return Err(BazaarRefusal::BadRequest);
    }
    if wanted_cat.exclusive {
        return Err(BazaarRefusal::Untradable);
    }
    if wanted_cat.unique {
        return Err(BazaarRefusal::UniqueWanted);
    }
    // Either reward takes two rows: the gil and the wanted row, or the item
    // (a real row) and the wanted row.
    if p.rows_used() + 2 > usize::from(CAP_BAZAAR) {
        return Err(BazaarRefusal::BazaarFull);
    }
    let (item_id, quality, quantity) = (want.item_id, want.quality, req.quantity);
    let mut writes = Vec::new();
    match req.reward {
        SeekReward::Gil(g) => {
            if g <= 0 || g > gil_cap {
                return Err(BazaarRefusal::BadPrice);
            }
            if p.gil() < g {
                return Err(BazaarRefusal::NotEnoughGil);
            }
            writes.push(Write::Gil {
                owner: p.owner,
                row: p.gil_row(),
                new_slot: 0,
                delta: -g,
                reason: GIL_HOLD,
            });
            writes.push(Write::NewWanted {
                owner: p.owner,
                item_id,
                quality,
                quantity,
                reward_gil: g,
                reward: RewardRef::None,
            });
        }
        SeekReward::Item {
            sid,
            slot,
            quantity: n,
        } => {
            let row = p
                .bag
                .iter()
                .find(|r| r.unique_id == sid && r.slot == slot)
                .ok_or(BazaarRefusal::Gone)?;
            if n < 1 || row.quantity < n {
                return Err(BazaarRefusal::Gone);
            }
            if row.item_id == GIL_ITEM_ID {
                return Err(BazaarRefusal::BadRequest);
            }
            if row.item_id == item_id {
                return Err(BazaarRefusal::SameItem);
            }
            if reward_cat.exclusive {
                return Err(BazaarRefusal::Untradable);
            }
            if !reward_equipped.is_empty() {
                return Err(BazaarRefusal::Equipped(reward_equipped.to_vec()));
            }
            let whole = row.quantity == n;
            if !whole && row.tag.stored {
                return Err(BazaarRefusal::SplitWithModifiers);
            }
            let slot7 = p.bazaar.len() as u16;
            if whole {
                writes.push(Write::Relink {
                    server_item_id: row.unique_id,
                    from_owner: p.owner,
                    from_pkg: PKG_NORMAL,
                    to_owner: p.owner,
                    to_pkg: PKG_BAZAAR,
                    slot: slot7,
                });
                writes.push(Write::SetDealing {
                    server_item_id: row.unique_id,
                    mode: MODE_WANTED,
                    price: 0,
                });
                writes.extend(pack(&p.bag, row.unique_id, p.owner, PKG_NORMAL));
            } else {
                writes.push(Write::AddQuantity {
                    server_item_id: row.unique_id,
                    owner: p.owner,
                    pkg: PKG_NORMAL,
                    delta: -n,
                });
                writes.push(Write::NewRow {
                    owner: p.owner,
                    pkg: PKG_BAZAAR,
                    slot: slot7,
                    item_id: row.item_id,
                    quality: row.quality,
                    quantity: n,
                    dealing: Some((MODE_WANTED, 0)),
                });
            }
            writes.push(Write::NewWanted {
                owner: p.owner,
                item_id,
                quality,
                quantity,
                reward_gil: 0,
                reward: if whole {
                    RewardRef::Row(row.unique_id)
                } else {
                    RewardRef::LastNewRow
                },
            });
        }
    }
    Ok(writes)
}

/// Take a wanted listing down: held gil back to the asker, or the item
/// reward back into their bag. Refused, with nothing moved, if the gil
/// would put them past the cap or the bag has no room.
pub fn plan_unseek(
    p: &Packages,
    sid: u64,
    slot: u16,
    reward_cat: CatalogInfo,
    bag_slots: u16,
    gil_cap: i64,
) -> Result<Vec<Write>, BazaarRefusal> {
    let (w, _) = find_listing(p, sid, slot).ok_or(BazaarRefusal::Gone)?;
    let mut writes = Vec::new();
    match w.reward_row {
        Some(rsid) => {
            let row = p
                .bazaar
                .iter()
                .find(|r| r.unique_id == rsid)
                .ok_or(BazaarRefusal::Gone)?;
            writes.push(Write::ClearDealing {
                server_item_id: rsid,
            });
            writes.extend(place_into_bag(
                &p.bag,
                p.owner,
                row.item_id,
                row.quality,
                row.quantity,
                row.tag.stored,
                reward_cat.max_stack,
                bag_slots,
                Some((rsid, p.owner, PKG_BAZAAR)),
            )?);
            writes.extend(pack(&p.bazaar, rsid, p.owner, PKG_BAZAAR));
        }
        None => {
            if p.gil() + w.reward_gil > gil_cap {
                return Err(BazaarRefusal::TakeDownGilCap);
            }
            writes.push(Write::Gil {
                owner: p.owner,
                row: p.gil_row(),
                new_slot: p.free_currency_slot(),
                delta: w.reward_gil,
                reason: GIL_RELEASE,
            });
        }
    }
    writes.push(Write::DeleteWanted {
        id: w.id,
        owner: p.owner,
    });
    Ok(writes)
}

/// What the filler's client asked (`BazaarTradeCommand` with an item): the
/// listing by its reward row as shown, the filler's bag slot, and the
/// count the window showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FillRequest {
    /// The listing the filler was shown (`ItemTag::bazaar_listing` as
    /// sent): a listing never changes once made, so this pins the
    /// reward and the count they saw.
    pub listing: u64,
    pub reward_sid: u64,
    pub reward_slot: u16,
    pub give_slot: u16,
    pub quantity: i32,
}

/// A planned fill, for the caller's messages and logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FillPlan {
    pub writes: Vec<Write>,
    pub listing: Wanted,
    /// The item reward: (catalog id, quantity).
    pub reward_item: Option<(u32, i32)>,
}

/// `rows` after `removed` leaves and the rest pack down.
fn after_remove(rows: &[InventoryItem], removed: u64) -> Vec<InventoryItem> {
    let mut live: Vec<InventoryItem> = rows
        .iter()
        .filter(|r| r.unique_id != removed)
        .cloned()
        .collect();
    live.sort_by_key(|r| r.slot);
    for (i, r) in live.iter_mut().enumerate() {
        r.slot = i as u16;
    }
    live
}

/// `filler` fills `asker`'s listing: the sought item, at the same quality
/// and count, from the filler's bag into the asker's; the reward to the
/// filler. `filler_equipped`: the classes that have the filler's row
/// equipped. `filler_holds`: every catalog id the filler holds (Unique).
#[allow(clippy::too_many_arguments)]
pub fn plan_fill(
    filler: &Packages,
    asker: &Packages,
    req: &FillRequest,
    wanted_cat: CatalogInfo,
    reward_cat: CatalogInfo,
    filler_equipped: &[u8],
    filler_holds: &HashSet<u32>,
    gil_cap: i64,
    bag_slots: u16,
) -> Result<FillPlan, BazaarRefusal> {
    if filler.owner == asker.owner {
        return Err(BazaarRefusal::OwnBazaar);
    }
    let (w, _) = find_listing(asker, req.reward_sid, req.reward_slot).ok_or(BazaarRefusal::Gone)?;
    if w.id != req.listing || req.quantity != w.quantity {
        return Err(BazaarRefusal::Gone);
    }
    let give = filler
        .bag
        .iter()
        .find(|r| r.slot == req.give_slot)
        .ok_or(BazaarRefusal::Gone)?;
    // Exact match: the item, the quality, and at least the count.
    if give.item_id != w.item_id || give.quality != w.quality || give.quantity < w.quantity {
        return Err(BazaarRefusal::NotWanted);
    }
    if wanted_cat.exclusive {
        return Err(BazaarRefusal::Untradable);
    }
    if wanted_cat.unique {
        return Err(BazaarRefusal::UniqueWanted);
    }
    if !filler_equipped.is_empty() {
        return Err(BazaarRefusal::Equipped(filler_equipped.to_vec()));
    }
    let q = w.quantity;
    let whole = give.quantity == q;
    if !whole && give.tag.stored {
        return Err(BazaarRefusal::SplitWithModifiers);
    }

    // The sought item, filler -> asker.
    let mut writes = Vec::new();
    if !whole {
        writes.push(Write::AddQuantity {
            server_item_id: give.unique_id,
            owner: filler.owner,
            pkg: PKG_NORMAL,
            delta: -q,
        });
    }
    writes.extend(
        place_into_bag(
            &asker.bag,
            asker.owner,
            w.item_id,
            w.quality,
            q,
            give.tag.stored,
            wanted_cat.max_stack,
            bag_slots,
            whole.then_some((give.unique_id, filler.owner, PKG_NORMAL)),
        )
        .map_err(|e| {
            if e == BazaarRefusal::BagFull {
                BazaarRefusal::AskerBagFull
            } else {
                e
            }
        })?,
    );
    let filler_bag = if whole {
        writes.extend(pack(&filler.bag, give.unique_id, filler.owner, PKG_NORMAL));
        after_remove(&filler.bag, give.unique_id)
    } else {
        let mut b = filler.bag.clone();
        if let Some(r) = b.iter_mut().find(|r| r.unique_id == give.unique_id) {
            r.quantity -= q;
        }
        b
    };
    writes.push(Write::LogItem {
        owner: filler.owner,
        item_id: w.item_id,
        server_item_id: give.unique_id,
        quantity: -q,
        pkg: PKG_NORMAL,
        reason: "bazaar wanted fill",
    });
    writes.push(Write::LogItem {
        owner: asker.owner,
        item_id: w.item_id,
        server_item_id: give.unique_id,
        quantity: q,
        pkg: PKG_NORMAL,
        reason: "bazaar wanted got",
    });

    // The reward, asker -> filler.
    let mut reward_item = None;
    match w.reward_row {
        Some(rsid) => {
            let r = asker
                .bazaar
                .iter()
                .find(|r| r.unique_id == rsid)
                .ok_or(BazaarRefusal::Gone)?;
            if reward_cat.exclusive {
                return Err(BazaarRefusal::Untradable);
            }
            if reward_cat.unique && filler_holds.contains(&r.item_id) {
                return Err(BazaarRefusal::Unique);
            }
            writes.push(Write::ClearDealing {
                server_item_id: rsid,
            });
            writes.extend(place_into_bag(
                &filler_bag,
                filler.owner,
                r.item_id,
                r.quality,
                r.quantity,
                r.tag.stored,
                reward_cat.max_stack,
                bag_slots,
                Some((rsid, asker.owner, PKG_BAZAAR)),
            )?);
            writes.extend(pack(&asker.bazaar, rsid, asker.owner, PKG_BAZAAR));
            writes.push(Write::LogItem {
                owner: asker.owner,
                item_id: r.item_id,
                server_item_id: rsid,
                quantity: -r.quantity,
                pkg: PKG_BAZAAR,
                reason: "bazaar wanted reward",
            });
            writes.push(Write::LogItem {
                owner: filler.owner,
                item_id: r.item_id,
                server_item_id: rsid,
                quantity: r.quantity,
                pkg: PKG_NORMAL,
                reason: "bazaar wanted reward",
            });
            reward_item = Some((r.item_id, r.quantity));
        }
        None => {
            if filler.gil() + w.reward_gil > gil_cap {
                return Err(BazaarRefusal::FillerGilCap);
            }
            writes.push(Write::Gil {
                owner: filler.owner,
                row: filler.gil_row(),
                new_slot: filler.free_currency_slot(),
                delta: w.reward_gil,
                reason: GIL_PAYOUT,
            });
        }
    }
    writes.push(Write::DeleteWanted {
        id: w.id,
        owner: asker.owner,
    });
    Ok(FillPlan {
        writes,
        listing: w.clone(),
        reward_item,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bazaar_plan::{MODE_SET, plan_buy, plan_list, plan_unlist};

    const A: u32 = 1;
    const B: u32 = 2;
    const FLAX: u32 = 10_005_204;
    const ORE: u32 = 10_001_001;
    const EARRING: u32 = 9_030_032;
    const CAP: i64 = 999_999_999;

    fn cat(max_stack: i64) -> CatalogInfo {
        CatalogInfo {
            max_stack,
            unique: false,
            exclusive: false,
        }
    }

    fn row(id: u64, item_id: u32, quantity: i32, slot: u16, pkg: u16) -> InventoryItem {
        InventoryItem {
            unique_id: id,
            item_id,
            quantity,
            quality: 1,
            slot,
            link_slot: 0xFFFF,
            item_package: pkg,
            tag: Default::default(),
        }
    }

    fn listed(id: u64, item_id: u32, slot: u16, mode: u8, price: u32) -> InventoryItem {
        let mut r = row(id, item_id, 1, slot, 7);
        r.tag.bazaar_mode = mode;
        r.tag.bazaar_price = price;
        r
    }

    fn gil_row(id: u64, amount: i32) -> InventoryItem {
        row(id, GIL_ITEM_ID, amount, 0, 99)
    }

    fn gil_wanted(id: u64, gil: i64) -> Wanted {
        Wanted {
            id,
            item_id: FLAX,
            quality: 1,
            quantity: 3,
            reward_gil: gil,
            reward_row: None,
        }
    }

    fn asker() -> Packages {
        Packages {
            owner: A,
            bag: vec![row(10, FLAX, 5, 0, 0), row(11, EARRING, 1, 1, 0)],
            bazaar: vec![listed(20, ORE, 0, MODE_SET, 300)],
            currency: vec![gil_row(90, 1000)],
            wanted: vec![],
        }
    }

    fn filler() -> Packages {
        Packages {
            owner: B,
            bag: vec![row(30, ORE, 2, 0, 0), row(31, FLAX, 4, 1, 0)],
            bazaar: vec![],
            currency: vec![gil_row(91, 50)],
            wanted: vec![],
        }
    }

    fn gil_delta(w: &[Write], owner: u32) -> i64 {
        w.iter()
            .map(|w| match w {
                Write::Gil {
                    owner: o, delta, ..
                } if *o == owner => *delta,
                _ => 0,
            })
            .sum()
    }

    /// The pointer a reward carries names a row with the wanted item.
    fn pointers_hold(rows: &[InventoryItem], wanted: &[Wanted]) {
        let by_slot = |s: u16| rows.iter().find(|r| r.slot == s);
        for r in rows.iter().filter(|r| r.tag.bazaar_attached != 0) {
            let a = r.tag.bazaar_attached;
            assert_eq!(a >> 16, u32::from(PKG_BAZAAR));
            let target = by_slot((a & 0xFFFF) as u16).expect("pointer names a row");
            assert!(target.tag.bazaar_wanted, "pointer names a wanted row");
            let w = wanted
                .iter()
                .find(|w| w.wanted_wire_id() == target.unique_id)
                .expect("a listing's row");
            assert!(
                r.unique_id == w.reward_wire_id() || Some(r.unique_id) == w.reward_row,
                "the reward points at its own listing"
            );
        }
        let mut slots: Vec<u16> = rows.iter().map(|r| r.slot).collect();
        slots.sort_unstable();
        assert!(slots.iter().enumerate().all(|(i, s)| *s == i as u16));
    }

    #[test]
    fn wire_ids_are_never_server_ids_and_stay_exact_as_lua_numbers() {
        let w = gil_wanted(7, 10);
        assert!(is_wire_id(w.reward_wire_id()) && is_wire_id(w.wanted_wire_id()));
        assert_ne!(w.reward_wire_id(), w.wanted_wire_id());
        for sid in [0u64, 1, 284, 9_999_999, (1 << 52) - 1, 1 << 53] {
            assert!(!is_wire_id(sid), "{sid}");
        }
        // Exact as an f64 (a Lua 5.1 number).
        let f = w.wanted_wire_id() as f64;
        assert_eq!(f as u64, w.wanted_wire_id());
    }

    #[test]
    fn wire_rows_follow_the_real_rows_and_point_at_their_own_wanted_row() {
        let mut p = asker();
        // real 0, a gil listing, an item listing (its reward is real row 1)
        p.bazaar.push({
            let mut r = row(21, EARRING, 1, 1, 7);
            r.tag.bazaar_mode = MODE_WANTED;
            r
        });
        p.wanted = vec![
            gil_wanted(1, 200),
            Wanted {
                reward_row: Some(21),
                reward_gil: 0,
                ..gil_wanted(2, 0)
            },
        ];
        let rows = layout(&p.bazaar, &p.wanted);
        assert_eq!(rows.len(), 5);
        assert_eq!(p.rows_used(), 5);
        // gil reward at 2, its wanted row at 3; the earring's wanted row at 4
        assert_eq!(rows[2].item_id, GIL_ITEM_ID);
        assert_eq!(rows[2].quantity, 200);
        assert_eq!(rows[2].tag.bazaar_mode, MODE_WANTED);
        assert_eq!(rows[3].item_id, FLAX);
        assert_eq!(rows[1].tag.bazaar_attached, (7 << 16) | 4);
        pointers_hold(&rows, &p.wanted);
        // the sale listing carries no pointer
        assert_eq!(rows[0].tag.bazaar_attached, 0);
    }

    #[test]
    fn seeking_for_gil_holds_the_gil_and_takes_two_rows() {
        let p = asker();
        let req = SeekRequest {
            wanted_sid: 10,
            wanted_slot: 0,
            quantity: 3,
            reward: SeekReward::Gil(200),
        };
        let w = plan_seek(&p, &req, cat(99), cat(1), &[], CAP).unwrap();
        assert_eq!(gil_delta(&w, A), -200);
        assert!(w.iter().any(|w| matches!(
            w,
            Write::NewWanted {
                item_id: FLAX,
                quality: 1,
                quantity: 3,
                reward_gil: 200,
                reward: RewardRef::None,
                ..
            }
        )));
        // the Flax pointed at stays in the bag
        assert!(!w.iter().any(|w| matches!(
            w,
            Write::Relink {
                server_item_id: 10,
                ..
            } | Write::AddQuantity {
                server_item_id: 10,
                ..
            }
        )));
        // more gil than held
        let rich = SeekRequest {
            reward: SeekReward::Gil(1001),
            ..req
        };
        assert_eq!(
            plan_seek(&p, &rich, cat(99), cat(1), &[], CAP),
            Err(BazaarRefusal::NotEnoughGil)
        );
    }

    #[test]
    fn seeking_for_an_item_moves_the_reward_into_bag_7() {
        let p = asker();
        let req = SeekRequest {
            wanted_sid: 10,
            wanted_slot: 0,
            quantity: 2,
            reward: SeekReward::Item {
                sid: 11,
                slot: 1,
                quantity: 1,
            },
        };
        let w = plan_seek(&p, &req, cat(99), cat(1), &[], CAP).unwrap();
        assert!(w.contains(&Write::Relink {
            server_item_id: 11,
            from_owner: A,
            from_pkg: 0,
            to_owner: A,
            to_pkg: 7,
            slot: 1,
        }));
        assert!(w.contains(&Write::SetDealing {
            server_item_id: 11,
            mode: MODE_WANTED,
            price: 0,
        }));
        assert!(w.iter().any(|w| matches!(
            w,
            Write::NewWanted {
                reward: RewardRef::Row(11),
                reward_gil: 0,
                ..
            }
        )));
        assert_eq!(gil_delta(&w, A), 0);
        // equipped reward
        assert_eq!(
            plan_seek(&p, &req, cat(99), cat(1), &[3], CAP),
            Err(BazaarRefusal::Equipped(vec![3]))
        );
    }

    /// 1.0's rule: the offered and sought items can't be the same kind of
    /// item, whatever their quality.
    #[test]
    fn a_seek_cant_offer_the_item_it_seeks() {
        let mut p = asker();
        p.bag.push(row(12, FLAX, 3, 2, 2));
        let req = SeekRequest {
            wanted_sid: 10,
            wanted_slot: 0,
            quantity: 2,
            reward: SeekReward::Item {
                sid: 12,
                slot: 2,
                quantity: 1,
            },
        };
        assert_eq!(
            plan_seek(&p, &req, cat(99), cat(99), &[], CAP),
            Err(BazaarRefusal::SameItem)
        );
    }

    #[test]
    fn a_seek_is_refused_for_a_full_bazaar_counting_wire_rows() {
        let mut p = asker();
        // 1 real + 4 gil listings = 9 rows: no room for two more
        p.wanted = (1..=4).map(|i| gil_wanted(i, 1)).collect();
        assert_eq!(p.rows_used(), 9);
        let req = SeekRequest {
            wanted_sid: 10,
            wanted_slot: 0,
            quantity: 1,
            reward: SeekReward::Gil(1),
        };
        assert_eq!(
            plan_seek(&p, &req, cat(99), cat(1), &[], CAP),
            Err(BazaarRefusal::BazaarFull)
        );
        // and a sale listing at 10 rows
        p.wanted.push(Wanted {
            reward_row: Some(20),
            ..gil_wanted(5, 0)
        });
        assert_eq!(p.rows_used(), 10);
        let sale = crate::bazaar_plan::ListRequest {
            server_item_id: 10,
            slot: 0,
            mode: MODE_SET,
            quantity: 1,
            price: 10,
        };
        assert_eq!(
            plan_list(&p, &sale, cat(99), &[], CAP),
            Err(BazaarRefusal::BazaarFull)
        );
    }

    #[test]
    fn a_seek_refuses_unique_untradable_and_bad_counts() {
        let p = asker();
        let req = SeekRequest {
            wanted_sid: 10,
            wanted_slot: 0,
            quantity: 3,
            reward: SeekReward::Gil(5),
        };
        let mut c = cat(99);
        c.unique = true;
        assert_eq!(
            plan_seek(&p, &req, c, cat(1), &[], CAP),
            Err(BazaarRefusal::UniqueWanted)
        );
        c = cat(99);
        c.exclusive = true;
        assert_eq!(
            plan_seek(&p, &req, c, cat(1), &[], CAP),
            Err(BazaarRefusal::Untradable)
        );
        for q in [0, -1, 100] {
            let r = SeekRequest { quantity: q, ..req };
            assert_eq!(
                plan_seek(&p, &r, cat(99), cat(1), &[], CAP),
                Err(BazaarRefusal::BadRequest),
                "{q}"
            );
        }
        let stale = SeekRequest {
            wanted_slot: 1,
            ..req
        };
        assert_eq!(
            plan_seek(&p, &stale, cat(99), cat(1), &[], CAP),
            Err(BazaarRefusal::Gone)
        );
    }

    #[test]
    fn taking_a_gil_listing_down_past_the_cap_is_refused() {
        let mut p = asker();
        p.wanted = vec![gil_wanted(1, 500)];
        let pl = placements(&p.bazaar, &p.wanted)[0].1;
        assert_eq!(
            plan_unseek(&p, pl.reward_sid, pl.reward_slot, cat(1), 200, 1400),
            Err(BazaarRefusal::TakeDownGilCap)
        );
        let w = plan_unseek(&p, pl.reward_sid, pl.reward_slot, cat(1), 200, 1500).unwrap();
        assert_eq!(gil_delta(&w, A), 500);
        assert!(w.contains(&Write::DeleteWanted { id: 1, owner: A }));
        // named by its wanted row works too
        assert!(plan_unseek(&p, pl.wanted_sid, pl.wanted_slot, cat(1), 200, CAP).is_ok());
        // a stale slot is refused
        assert_eq!(
            plan_unseek(&p, pl.reward_sid, pl.reward_slot + 1, cat(1), 200, CAP),
            Err(BazaarRefusal::Gone)
        );
    }

    #[test]
    fn a_reward_row_never_goes_through_the_sale_paths() {
        let mut p = asker();
        let mut r = row(21, EARRING, 1, 1, 7);
        r.tag.bazaar_mode = MODE_WANTED;
        p.bazaar.push(r);
        p.wanted = vec![Wanted {
            reward_row: Some(21),
            ..gil_wanted(1, 0)
        }];
        assert_eq!(
            plan_unlist(&p, 21, 1, cat(1), 200),
            Err(BazaarRefusal::BadRequest)
        );
        let reprice = crate::bazaar_plan::ListRequest {
            server_item_id: 21,
            slot: 1,
            mode: MODE_SET,
            quantity: 1,
            price: 5,
        };
        assert_eq!(
            plan_list(&p, &reprice, cat(1), &[], CAP),
            Err(BazaarRefusal::BadRequest)
        );
        let buy = crate::bazaar_plan::BuyRequest {
            server_item_id: 21,
            slot: 1,
            mode: MODE_WANTED,
            price: 0,
            quantity: 1,
        };
        assert!(plan_buy(&filler(), &p, &buy, cat(1), &HashSet::new(), 5, CAP, 200).is_err());
    }

    #[test]
    fn a_fill_needs_the_exact_item_quality_and_count() {
        let mut a = asker();
        a.wanted = vec![gil_wanted(1, 200)];
        let pl = placements(&a.bazaar, &a.wanted)[0].1;
        let f = filler();
        let req = FillRequest {
            listing: 1,
            reward_sid: pl.reward_sid,
            reward_slot: pl.reward_slot,
            give_slot: 1,
            quantity: 3,
        };
        let plan = plan_fill(
            &f,
            &a,
            &req,
            cat(99),
            cat(1),
            &[],
            &HashSet::new(),
            CAP,
            200,
        )
        .unwrap();
        // no charge: the filler gets all of it
        assert_eq!(gil_delta(&plan.writes, B), 200);
        assert_eq!(gil_delta(&plan.writes, A), 0);
        assert!(plan.writes.iter().any(|w| matches!(
            w,
            Write::Gil {
                reason: GIL_PAYOUT,
                ..
            }
        )));
        // 3 of the filler's 4 flax: a split; the asker's 5 flax take all 3
        assert!(plan.writes.contains(&Write::AddQuantity {
            server_item_id: 31,
            owner: B,
            pkg: 0,
            delta: -3,
        }));
        assert!(plan.writes.contains(&Write::AddQuantity {
            server_item_id: 10,
            owner: A,
            pkg: 0,
            delta: 3,
        }));
        // another quality
        let mut hq = f.clone();
        hq.bag[1].quality = 2;
        assert_eq!(
            plan_fill(
                &hq,
                &a,
                &req,
                cat(99),
                cat(1),
                &[],
                &HashSet::new(),
                CAP,
                200
            ),
            Err(BazaarRefusal::NotWanted)
        );
        // another item
        let wrong = FillRequest {
            give_slot: 0,
            ..req
        };
        assert_eq!(
            plan_fill(
                &f,
                &a,
                &wrong,
                cat(99),
                cat(1),
                &[],
                &HashSet::new(),
                CAP,
                200
            ),
            Err(BazaarRefusal::NotWanted)
        );
        // too few
        let mut few = f.clone();
        few.bag[1].quantity = 2;
        assert_eq!(
            plan_fill(
                &few,
                &a,
                &req,
                cat(99),
                cat(1),
                &[],
                &HashSet::new(),
                CAP,
                200
            ),
            Err(BazaarRefusal::NotWanted)
        );
        // another listing than shown, in the same rows
        let relisted = FillRequest { listing: 2, ..req };
        assert_eq!(
            plan_fill(
                &f,
                &a,
                &relisted,
                cat(99),
                cat(1),
                &[],
                &HashSet::new(),
                CAP,
                200
            ),
            Err(BazaarRefusal::Gone)
        );
        // another count than shown
        let stale = FillRequest { quantity: 2, ..req };
        assert_eq!(
            plan_fill(
                &f,
                &a,
                &stale,
                cat(99),
                cat(1),
                &[],
                &HashSet::new(),
                CAP,
                200
            ),
            Err(BazaarRefusal::Gone)
        );
        // your own listing
        assert_eq!(
            plan_fill(
                &a,
                &a,
                &req,
                cat(99),
                cat(1),
                &[],
                &HashSet::new(),
                CAP,
                200
            ),
            Err(BazaarRefusal::OwnBazaar)
        );
        // the filler's gil would pass the cap
        assert_eq!(
            plan_fill(
                &f,
                &a,
                &req,
                cat(99),
                cat(1),
                &[],
                &HashSet::new(),
                249,
                200
            ),
            Err(BazaarRefusal::FillerGilCap)
        );
    }

    #[test]
    fn a_fill_is_refused_when_the_asker_has_no_room() {
        let mut a = asker();
        a.wanted = vec![Wanted {
            item_id: ORE,
            quantity: 2,
            ..gil_wanted(1, 10)
        }];
        let pl = placements(&a.bazaar, &a.wanted)[0].1;
        let req = FillRequest {
            listing: 1,
            reward_sid: pl.reward_sid,
            reward_slot: pl.reward_slot,
            give_slot: 0,
            quantity: 2,
        };
        // bag of 2 slots, both used, no ore to top up
        assert_eq!(
            plan_fill(
                &filler(),
                &a,
                &req,
                cat(99),
                cat(1),
                &[],
                &HashSet::new(),
                CAP,
                2
            ),
            Err(BazaarRefusal::AskerBagFull)
        );
    }

    #[test]
    fn an_item_fill_swaps_the_two_items() {
        let mut a = asker();
        let mut r = row(21, EARRING, 1, 1, 7);
        r.tag.bazaar_mode = MODE_WANTED;
        a.bazaar.push(r);
        a.bag.remove(1);
        a.wanted = vec![Wanted {
            item_id: ORE,
            quantity: 2,
            reward_row: Some(21),
            ..gil_wanted(1, 0)
        }];
        let pl = placements(&a.bazaar, &a.wanted)[0].1;
        assert_eq!((pl.reward_sid, pl.reward_slot), (21, 1));
        let req = FillRequest {
            listing: 1,
            reward_sid: 21,
            reward_slot: 1,
            give_slot: 0,
            quantity: 2,
        };
        let f = filler();
        let plan = plan_fill(
            &f,
            &a,
            &req,
            cat(99),
            cat(1),
            &[],
            &HashSet::new(),
            CAP,
            200,
        )
        .unwrap();
        // the ore moves whole into the asker's bag (slot 1), the filler's
        // flax packs down to 0, the earring lands after it (slot 1)
        assert!(plan.writes.contains(&Write::Relink {
            server_item_id: 30,
            from_owner: B,
            from_pkg: 0,
            to_owner: A,
            to_pkg: 0,
            slot: 1,
        }));
        assert!(plan.writes.contains(&Write::SetSlot {
            server_item_id: 31,
            owner: B,
            pkg: 0,
            slot: 0,
        }));
        assert!(plan.writes.contains(&Write::Relink {
            server_item_id: 21,
            from_owner: A,
            from_pkg: 7,
            to_owner: B,
            to_pkg: 0,
            slot: 1,
        }));
        assert!(
            plan.writes
                .contains(&Write::ClearDealing { server_item_id: 21 })
        );
        assert_eq!(plan.reward_item, Some((EARRING, 1)));
        assert_eq!(gil_delta(&plan.writes, A) + gil_delta(&plan.writes, B), 0);
        // a Unique reward the filler holds
        let mut u = cat(1);
        u.unique = true;
        assert_eq!(
            plan_fill(
                &f,
                &a,
                &req,
                cat(99),
                u,
                &[],
                &HashSet::from([EARRING]),
                CAP,
                200
            ),
            Err(BazaarRefusal::Unique)
        );
    }
}
