// XIVLegacy Server — FINAL FANTASY XIV v1.23b server (lobby/world/map)
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The trade swap as a plan (#914): from both bags as the DB has them
//! (read under lock in `Database::complete_trade`) and both offer lists,
//! either every write the swap needs or every reason it can't happen.
//!
//! Pure, so the rules are tested without a database. Order:
//! 1. every offer checked against its owner's bag (still there, same item
//!    and quality, enough of it, tradable, not equipped by any class, not a
//!    part of a stack that carries a modifiers row);
//! 2. everything offered taken out of both bags, and both bags packed
//!    again (`realign_after_remove`);
//! 3. only then each receiver's incoming placed: stacks of the same item
//!    and quality topped up first, the rest in new slots at the end, the
//!    bag's room counted after step 2;
//! 4. gil, in i64, capped by gil's own `maxStack` (999,999,999).

use std::collections::{HashMap, HashSet};

use crate::data::InventoryItem;
use crate::runtime::quest_apply::{PackedAfterRemove, realign_after_remove};
use crate::trade::{GIL_ITEM_ID, Offer};

/// What the swap needs to know about one catalog id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogInfo {
    /// `gamedata_items.maxStack` (at least 1).
    pub max_stack: i64,
    /// `isRare`: a player holds one at most.
    pub unique: bool,
    /// `isExclusive`: the client's "Untradable".
    pub exclusive: bool,
}

/// One player's half, as read inside the transaction.
#[derive(Debug, Clone, Default)]
pub struct SideState {
    pub owner: u32,
    /// The normal bag (package 0), every row.
    pub bag: Vec<InventoryItem>,
    /// The currency package (99), every row.
    pub currency: Vec<InventoryItem>,
    /// What this player offers.
    pub offers: Vec<Offer>,
    /// Server item id -> classes that have it equipped.
    pub equipped: HashMap<u64, Vec<u8>>,
    /// Server item ids that have a `server_items_modifiers` row.
    pub has_modifiers: HashSet<u64>,
    /// Catalog ids this player holds in any package (for Unique).
    pub holds: HashSet<u32>,
}

/// Why a swap can't happen. The giver's problems name the giver; room,
/// Unique and gil-cap problems name the receiver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwapRefusal {
    /// The offered row is no longer in the giver's bag as offered (gone,
    /// another item or quality, or fewer than offered).
    OfferGone { giver: u32, server_item_id: u64 },
    /// `isExclusive`.
    Untradable { giver: u32, item_id: u32 },
    /// Equipped by these classes.
    Equipped {
        giver: u32,
        item_id: u32,
        classes: Vec<u8>,
    },
    /// Part of a stack that has a modifiers row: the row can't be split.
    SplitWithModifiers { giver: u32, item_id: u32 },
    /// The receiver's bag can't take what comes in.
    BagFull { receiver: u32 },
    /// The receiver would hold two of a Unique item.
    Unique { receiver: u32, item_id: u32 },
    /// The receiver's gil would pass the cap.
    GilOverflow { receiver: u32 },
}

/// A giver's row leaving.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Take {
    /// The whole row leaves the giver's bag (its `characters_inventory`
    /// link is deleted; the `server_items` row travels or is merged).
    Whole { server_item_id: u64 },
    /// `quantity` is subtracted from the giver's row, which stays.
    Part { server_item_id: u64, quantity: i32 },
}

/// Where an incoming stack lands in the receiver's bag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// Add to one of the receiver's own stacks.
    TopUp { server_item_id: u64, add: i32 },
    /// The giver's whole row moves in at `slot`, holding `quantity` (what
    /// the top-ups left of it).
    MoveRow {
        server_item_id: u64,
        slot: u16,
        quantity: i32,
    },
    /// The giver's whole row was used up by top-ups: delete it.
    DeleteRow { server_item_id: u64 },
    /// A new row of `quantity` at `slot` (what's left of a part offer).
    NewRow {
        item_id: u32,
        quality: u8,
        quantity: i32,
        slot: u16,
    },
}

/// One side's gil change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GilWrite {
    /// Add `delta` (negative to pay) to an existing gil row.
    Row { server_item_id: u64, delta: i64 },
    /// The receiver has no gil row: a new one at currency `slot`.
    NewRow { amount: i64, slot: u16 },
}

/// One player's writes.
#[derive(Debug, Clone, Default)]
pub struct SidePlan {
    pub owner: u32,
    pub takes: Vec<Take>,
    /// The giver's bag packed again after the takes.
    pub packed: PackedAfterRemove,
    pub places: Vec<Place>,
    pub gil: Vec<GilWrite>,
    /// For the logs: (item id, server item id, quantity) given and got.
    pub gave: Vec<(u32, u64, i32)>,
    pub got: Vec<(u32, u64, i32)>,
    pub gil_given: i64,
}

#[derive(Debug, Clone, Default)]
pub struct SwapPlan {
    pub sides: [SidePlan; 2],
}

/// Plan the swap between `a` and `b`. `info` must hold every offered
/// catalog id and gil; a missing id counts as a plain stack of 1.
pub fn plan_swap(
    a: &SideState,
    b: &SideState,
    info: &HashMap<u32, CatalogInfo>,
    bag_slots: u16,
) -> Result<SwapPlan, Vec<SwapRefusal>> {
    let cat = |id: u32| {
        info.get(&id).copied().unwrap_or(CatalogInfo {
            max_stack: 1,
            unique: false,
            exclusive: false,
        })
    };
    let mut refusals = Vec::new();
    let sides = [a, b];

    // 1. Each offer against its owner's bag.
    for s in sides {
        let mut offered: HashMap<u64, i64> = HashMap::new();
        for o in &s.offers {
            *offered.entry(o.server_item_id).or_default() += i64::from(o.quantity);
        }
        for o in &s.offers {
            let pool = if o.item_id == GIL_ITEM_ID {
                &s.currency
            } else {
                &s.bag
            };
            let row = pool.iter().find(|r| r.unique_id == o.server_item_id);
            let ok = row.is_some_and(|r| {
                r.item_id == o.item_id
                    && r.quality == o.quality
                    && o.quantity > 0
                    && offered[&o.server_item_id] <= i64::from(r.quantity)
            });
            if !ok {
                refusals.push(SwapRefusal::OfferGone {
                    giver: s.owner,
                    server_item_id: o.server_item_id,
                });
                continue;
            }
            let row = row.unwrap();
            if o.item_id == GIL_ITEM_ID {
                continue;
            }
            let c = cat(o.item_id);
            if c.exclusive {
                refusals.push(SwapRefusal::Untradable {
                    giver: s.owner,
                    item_id: o.item_id,
                });
            }
            if let Some(classes) = s.equipped.get(&o.server_item_id).filter(|c| !c.is_empty()) {
                refusals.push(SwapRefusal::Equipped {
                    giver: s.owner,
                    item_id: o.item_id,
                    classes: classes.clone(),
                });
            }
            if o.quantity < row.quantity && s.has_modifiers.contains(&o.server_item_id) {
                refusals.push(SwapRefusal::SplitWithModifiers {
                    giver: s.owner,
                    item_id: o.item_id,
                });
            }
        }
    }
    if !refusals.is_empty() {
        return Err(refusals);
    }

    // 2. Everything out of both bags first.
    let mut plans: [SidePlan; 2] = Default::default();
    let mut after: [Vec<InventoryItem>; 2] = Default::default();
    for (i, s) in sides.iter().enumerate() {
        let p = &mut plans[i];
        p.owner = s.owner;
        let mut updated: Vec<InventoryItem> = Vec::new();
        let mut removed: Vec<u64> = Vec::new();
        for o in s.offers.iter().filter(|o| o.item_id != GIL_ITEM_ID) {
            let row = s
                .bag
                .iter()
                .find(|r| r.unique_id == o.server_item_id)
                .unwrap();
            if o.quantity == row.quantity {
                p.takes.push(Take::Whole {
                    server_item_id: row.unique_id,
                });
                removed.push(row.unique_id);
            } else {
                p.takes.push(Take::Part {
                    server_item_id: row.unique_id,
                    quantity: o.quantity,
                });
                let mut r = row.clone();
                r.quantity -= o.quantity;
                updated.push(r);
            }
            p.gave.push((o.item_id, o.server_item_id, o.quantity));
        }
        p.packed = realign_after_remove(&s.bag, &updated, &removed);
        // The bag as it stands after the takes, packed.
        let mut bag: Vec<InventoryItem> = s
            .bag
            .iter()
            .filter(|r| !removed.contains(&r.unique_id))
            .map(|r| {
                let mut r = updated
                    .iter()
                    .find(|u| u.unique_id == r.unique_id)
                    .cloned()
                    .unwrap_or_else(|| r.clone());
                if let Some(m) = p.packed.moved.iter().find(|m| m.unique_id == r.unique_id) {
                    r.slot = m.slot;
                }
                r
            })
            .collect();
        bag.sort_by_key(|r| r.slot);
        after[i] = bag;
    }

    // 3. Place each side's incoming in the other's bag.
    for (i, receiver) in sides.iter().enumerate() {
        let giver = sides[1 - i];
        let bag = &mut after[i];
        let mut next_slot = bag.len() as u16;
        let mut incoming_unique: HashSet<u32> = HashSet::new();
        // Unique: what the receiver still holds after giving whole rows away.
        let giving_whole: HashSet<u32> = receiver
            .offers
            .iter()
            .filter(|o| {
                receiver
                    .bag
                    .iter()
                    .any(|r| r.unique_id == o.server_item_id && r.quantity == o.quantity)
            })
            .map(|o| o.item_id)
            .collect();
        let mut places = Vec::new();
        for o in giver.offers.iter().filter(|o| o.item_id != GIL_ITEM_ID) {
            let c = cat(o.item_id);
            if c.unique {
                let held =
                    receiver.holds.contains(&o.item_id) && !giving_whole.contains(&o.item_id);
                if held || !incoming_unique.insert(o.item_id) {
                    refusals.push(SwapRefusal::Unique {
                        receiver: receiver.owner,
                        item_id: o.item_id,
                    });
                    continue;
                }
            }
            let src = giver
                .bag
                .iter()
                .find(|r| r.unique_id == o.server_item_id)
                .unwrap();
            let whole = o.quantity == src.quantity;
            let keeps_modifiers = giver.has_modifiers.contains(&o.server_item_id);
            let mut left = i64::from(o.quantity);
            // Top up the receiver's stacks of the same item and quality, in
            // slot order. A row with modifiers never merges.
            if c.max_stack > 1 && !keeps_modifiers {
                for r in bag.iter_mut() {
                    if left == 0 {
                        break;
                    }
                    // unique_id 0: a row this swap creates; it has no id
                    // to top up until the insert.
                    if r.unique_id == 0
                        || r.item_id != o.item_id
                        || r.quality != o.quality
                        || receiver.has_modifiers.contains(&r.unique_id)
                        || giver.has_modifiers.contains(&r.unique_id)
                    {
                        continue;
                    }
                    let room = c.max_stack - i64::from(r.quantity);
                    if room <= 0 {
                        continue;
                    }
                    let add = room.min(left);
                    r.quantity += add as i32;
                    left -= add;
                    places.push(Place::TopUp {
                        server_item_id: r.unique_id,
                        add: add as i32,
                    });
                }
            }
            if left > 0 {
                let slot = next_slot;
                next_slot += 1;
                let mut row = src.clone();
                row.slot = slot;
                row.quantity = left as i32;
                if whole {
                    places.push(Place::MoveRow {
                        server_item_id: src.unique_id,
                        slot,
                        quantity: left as i32,
                    });
                } else {
                    places.push(Place::NewRow {
                        item_id: o.item_id,
                        quality: o.quality,
                        quantity: left as i32,
                        slot,
                    });
                    row.unique_id = 0;
                }
                bag.push(row);
            } else if whole {
                places.push(Place::DeleteRow {
                    server_item_id: src.unique_id,
                });
            }
            plans[i].got.push((o.item_id, o.server_item_id, o.quantity));
        }
        // Over the limit only counts if this trade grew the bag: a host
        // may have lowered `bag_slots` under bags that are already larger.
        if bag.len() > usize::from(bag_slots) && bag.len() > receiver.bag.len() {
            refusals.push(SwapRefusal::BagFull {
                receiver: receiver.owner,
            });
        }
        plans[i].places = places;
    }

    // 4. Gil both ways, in i64.
    let gil_cap = cat(GIL_ITEM_ID).max_stack.max(1);
    let gil_row = |s: &SideState| {
        s.currency
            .iter()
            .find(|r| r.item_id == GIL_ITEM_ID)
            .cloned()
    };
    let gives: [i64; 2] = [0, 1].map(|i| {
        sides[i]
            .offers
            .iter()
            .filter(|o| o.item_id == GIL_ITEM_ID)
            .map(|o| i64::from(o.quantity))
            .sum()
    });
    for i in 0..2 {
        let receiver = sides[i];
        let got = gives[1 - i];
        let gave = gives[i];
        let held = gil_row(receiver)
            .map(|r| i64::from(r.quantity))
            .unwrap_or(0);
        if got > 0 && held - gave + got > gil_cap {
            refusals.push(SwapRefusal::GilOverflow {
                receiver: receiver.owner,
            });
            continue;
        }
        let delta = got - gave;
        plans[i].gil_given = gave;
        if delta == 0 {
            continue;
        }
        match gil_row(receiver) {
            Some(r) => plans[i].gil.push(GilWrite::Row {
                server_item_id: r.unique_id,
                delta,
            }),
            None => {
                // Only a receiver can lack the row (a giver's offer needs it).
                let mut used: Vec<u16> = receiver.currency.iter().map(|r| r.slot).collect();
                used.sort_unstable();
                let slot = (0u16..)
                    .find(|s| used.binary_search(s).is_err())
                    .unwrap_or(0);
                plans[i].gil.push(GilWrite::NewRow {
                    amount: delta,
                    slot,
                });
            }
        }
    }

    if refusals.is_empty() {
        Ok(SwapPlan { sides: plans })
    } else {
        Err(refusals)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: u32 = 1;
    const B: u32 = 2;
    const POTION: u32 = 3_020_001;
    const SWORD: u32 = 4_020_001;
    const RING: u32 = 8_030_001;
    const BADGE: u32 = 9_999_001;

    fn info() -> HashMap<u32, CatalogInfo> {
        let c = |max_stack, unique, exclusive| CatalogInfo {
            max_stack,
            unique,
            exclusive,
        };
        HashMap::from([
            (POTION, c(99, false, false)),
            (SWORD, c(1, false, false)),
            (RING, c(1, true, false)),
            (BADGE, c(1, false, true)),
            (GIL_ITEM_ID, c(999_999_999, false, false)),
        ])
    }

    fn row(id: u64, item_id: u32, quantity: i32, slot: u16) -> InventoryItem {
        InventoryItem {
            unique_id: id,
            item_id,
            quantity,
            quality: 1,
            slot,
            link_slot: 0xFFFF,
            ..Default::default()
        }
    }

    fn offer(r: &InventoryItem, quantity: i32) -> Offer {
        Offer {
            server_item_id: r.unique_id,
            item_id: r.item_id,
            quality: r.quality,
            quantity,
            item_package: if r.item_id == GIL_ITEM_ID { 99 } else { 0 },
            slot: r.slot,
        }
    }

    fn side(owner: u32, bag: Vec<InventoryItem>, gil: i32) -> SideState {
        SideState {
            owner,
            currency: vec![row(u64::from(owner) * 1000, GIL_ITEM_ID, gil, 0)],
            holds: bag.iter().map(|r| r.item_id).collect(),
            bag,
            ..Default::default()
        }
    }

    #[test]
    fn whole_rows_swap_and_both_bags_pack() {
        let mut a = side(A, vec![row(10, SWORD, 1, 0), row(11, POTION, 5, 1)], 100);
        let mut b = side(B, vec![row(20, POTION, 98, 0)], 0);
        a.offers = vec![offer(&a.bag[0], 1)];
        b.offers = vec![offer(&b.bag[0], 98)];
        let p = plan_swap(&a, &b, &info(), 200).unwrap();
        // A: sword leaves, potion moves up to slot 0, then B's 98 potions top
        // A's 5 up to 99 and the remaining 4 keep B's row at slot 1.
        assert_eq!(p.sides[0].takes, vec![Take::Whole { server_item_id: 10 }]);
        assert_eq!(p.sides[0].packed.moved.len(), 1);
        assert_eq!(
            p.sides[0].places,
            vec![
                Place::TopUp {
                    server_item_id: 11,
                    add: 94
                },
                Place::MoveRow {
                    server_item_id: 20,
                    slot: 1,
                    quantity: 4
                },
            ]
        );
        assert_eq!(
            p.sides[1].places,
            vec![Place::MoveRow {
                server_item_id: 10,
                slot: 0,
                quantity: 1
            }]
        );
    }

    /// A row with modifiers that moves in from the giver is never topped
    /// up by a second offer of the same item.
    #[test]
    fn a_moved_in_row_with_modifiers_is_not_topped_up() {
        let mut a = side(A, vec![row(10, POTION, 5, 0), row(11, POTION, 3, 1)], 0);
        a.has_modifiers.insert(10);
        let b = side(B, vec![], 0);
        a.offers = vec![offer(&a.bag[0], 5), offer(&a.bag[1], 3)];
        let p = plan_swap(&a, &b, &info(), 200).unwrap();
        assert_eq!(
            p.sides[1].places,
            vec![
                Place::MoveRow {
                    server_item_id: 10,
                    slot: 0,
                    quantity: 5
                },
                Place::MoveRow {
                    server_item_id: 11,
                    slot: 1,
                    quantity: 3
                },
            ]
        );
    }

    /// A bag already over a lowered limit may still trade, as long as the
    /// trade doesn't make it larger.
    #[test]
    fn a_bag_over_a_lowered_limit_refuses_only_growth() {
        let full = || {
            vec![
                row(20, SWORD, 1, 0),
                row(21, SWORD, 1, 1),
                row(22, SWORD, 1, 2),
            ]
        };
        // Gil only.
        let mut a = side(A, vec![row(10, SWORD, 1, 0)], 100);
        let b = side(B, full(), 0);
        a.offers = vec![offer(&a.currency[0], 50)];
        assert!(plan_swap(&a, &b, &info(), 2).is_ok());
        // One row each way: B stays at 3.
        let mut b = side(B, full(), 0);
        a.offers = vec![offer(&a.bag[0], 1)];
        b.offers = vec![offer(&b.bag[0], 1)];
        assert!(plan_swap(&a, &b, &info(), 2).is_ok());
        // One row in, none out: B grows to 4.
        let b = side(B, full(), 0);
        assert_eq!(
            plan_swap(&a, &b, &info(), 2).unwrap_err(),
            vec![SwapRefusal::BagFull { receiver: B }]
        );
    }

    #[test]
    fn a_whole_stack_used_up_by_top_ups_is_deleted() {
        let mut a = side(A, vec![row(10, POTION, 3, 0)], 0);
        let b = side(B, vec![row(20, POTION, 50, 0)], 0);
        a.offers = vec![offer(&a.bag[0], 3)];
        let p = plan_swap(&a, &b, &info(), 200).unwrap();
        assert_eq!(
            p.sides[1].places,
            vec![
                Place::TopUp {
                    server_item_id: 20,
                    add: 3
                },
                Place::DeleteRow { server_item_id: 10 },
            ]
        );
    }

    #[test]
    fn part_of_a_stack_makes_a_new_row_when_nothing_to_top_up() {
        let mut a = side(A, vec![row(10, POTION, 10, 0)], 0);
        let b = side(B, vec![], 0);
        a.offers = vec![offer(&a.bag[0], 4)];
        let p = plan_swap(&a, &b, &info(), 200).unwrap();
        assert_eq!(
            p.sides[0].takes,
            vec![Take::Part {
                server_item_id: 10,
                quantity: 4
            }]
        );
        assert_eq!(
            p.sides[1].places,
            vec![Place::NewRow {
                item_id: POTION,
                quality: 1,
                quantity: 4,
                slot: 0
            }]
        );
    }

    #[test]
    fn room_is_counted_after_everything_leaves() {
        // B's bag is full (3 of 3), but B gives one row away: one comes in.
        let mut a = side(A, vec![row(10, SWORD, 1, 0)], 0);
        let mut b = side(
            B,
            vec![
                row(20, SWORD, 1, 0),
                row(21, SWORD, 1, 1),
                row(22, SWORD, 1, 2),
            ],
            0,
        );
        a.offers = vec![offer(&a.bag[0], 1)];
        b.offers = vec![offer(&b.bag[1], 1)];
        assert!(plan_swap(&a, &b, &info(), 3).is_ok());
        // Without B's row going, it doesn't fit.
        b.offers.clear();
        assert_eq!(
            plan_swap(&a, &b, &info(), 3).unwrap_err(),
            vec![SwapRefusal::BagFull { receiver: B }]
        );
    }

    #[test]
    fn two_full_bags_swapping_one_for_one_fit() {
        let full = |owner: u32| {
            (0..200u16)
                .map(|s| row(u64::from(owner) * 1000 + u64::from(s) + 1, SWORD, 1, s))
                .collect::<Vec<_>>()
        };
        let mut a = side(A, full(A), 0);
        let mut b = side(B, full(B), 0);
        a.offers = vec![offer(&a.bag[5], 1), offer(&a.bag[7], 1)];
        b.offers = vec![offer(&b.bag[0], 1), offer(&b.bag[199], 1)];
        assert!(plan_swap(&a, &b, &info(), 200).is_ok());
        b.offers.pop();
        assert_eq!(
            plan_swap(&a, &b, &info(), 200).unwrap_err(),
            vec![SwapRefusal::BagFull { receiver: B }]
        );
    }

    #[test]
    fn giver_problems_are_named() {
        let mut a = side(
            A,
            vec![
                row(10, BADGE, 1, 0),
                row(11, SWORD, 1, 1),
                row(12, POTION, 9, 2),
            ],
            0,
        );
        a.equipped.insert(11, vec![8, 3]);
        a.has_modifiers.insert(12);
        a.offers = vec![
            offer(&a.bag[0], 1),
            offer(&a.bag[1], 1),
            offer(&a.bag[2], 4),
        ];
        let b = side(B, vec![], 0);
        let r = plan_swap(&a, &b, &info(), 200).unwrap_err();
        assert_eq!(
            r,
            vec![
                SwapRefusal::Untradable {
                    giver: A,
                    item_id: BADGE
                },
                SwapRefusal::Equipped {
                    giver: A,
                    item_id: SWORD,
                    classes: vec![8, 3]
                },
                SwapRefusal::SplitWithModifiers {
                    giver: A,
                    item_id: POTION
                },
            ]
        );
        // The whole stack with modifiers moves as it is.
        a.offers = vec![offer(&a.bag[2], 9)];
        let p = plan_swap(&a, &b, &info(), 200).unwrap();
        assert_eq!(
            p.sides[1].places,
            vec![Place::MoveRow {
                server_item_id: 12,
                slot: 0,
                quantity: 9
            }]
        );
    }

    #[test]
    fn an_offer_no_longer_in_the_bag_refuses() {
        let mut a = side(A, vec![row(10, POTION, 3, 0)], 0);
        let b = side(B, vec![], 0);
        a.offers = vec![offer(&a.bag[0], 4)];
        assert_eq!(
            plan_swap(&a, &b, &info(), 200).unwrap_err(),
            vec![SwapRefusal::OfferGone {
                giver: A,
                server_item_id: 10
            }]
        );
        // Another quality now.
        let mut o = offer(&a.bag[0], 1);
        o.quality = 2;
        a.offers = vec![o];
        assert!(plan_swap(&a, &b, &info(), 200).is_err());
        // The same row twice for more than it holds.
        a.offers = vec![offer(&a.bag[0], 2), offer(&a.bag[0], 2)];
        assert!(plan_swap(&a, &b, &info(), 200).is_err());
    }

    #[test]
    fn unique_refuses_a_second_copy() {
        let mut a = side(A, vec![row(10, RING, 1, 0)], 0);
        let mut b = side(B, vec![row(20, RING, 1, 0)], 0);
        a.offers = vec![offer(&a.bag[0], 1)];
        assert_eq!(
            plan_swap(&a, &b, &info(), 200).unwrap_err(),
            vec![SwapRefusal::Unique {
                receiver: B,
                item_id: RING
            }]
        );
        // B gives theirs away in the same trade: fine.
        b.offers = vec![offer(&b.bag[0], 1)];
        assert!(plan_swap(&a, &b, &info(), 200).is_ok());
    }

    #[test]
    fn gil_both_ways_and_the_cap() {
        let mut a = side(A, vec![], 1_000);
        let mut b = side(B, vec![], 999_998_000);
        a.offers = vec![offer(&a.currency[0], 1_000)];
        let p = plan_swap(&a, &b, &info(), 200).unwrap();
        assert_eq!(
            p.sides[1].gil,
            vec![GilWrite::Row {
                server_item_id: 2000,
                delta: 1_000
            }]
        );
        assert_eq!(
            p.sides[0].gil,
            vec![GilWrite::Row {
                server_item_id: 1000,
                delta: -1_000
            }]
        );
        a.offers = vec![offer(&a.currency[0], 1_000)];
        b.currency[0].quantity = 999_999_001;
        assert_eq!(
            plan_swap(&a, &b, &info(), 200).unwrap_err(),
            vec![SwapRefusal::GilOverflow { receiver: B }]
        );
        // B paying out in the same trade makes room: counted in i64.
        b.offers = vec![offer(&b.currency[0], 2_000)];
        assert!(plan_swap(&a, &b, &info(), 200).is_ok());
        // No gil row yet: a new one in the first free currency slot.
        b.currency = vec![row(7, 1_000_003, 5, 0)];
        b.offers.clear();
        let p = plan_swap(&a, &b, &info(), 200).unwrap();
        assert_eq!(
            p.sides[1].gil,
            vec![GilWrite::NewRow {
                amount: 1_000,
                slot: 1
            }]
        );
    }
}
