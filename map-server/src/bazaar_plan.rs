// XIVLegacy Server — FINAL FANTASY XIV v1.23b server (lobby/world/map)
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Player bazaars as plans (#914, stage 1: gil-price listings): from the
//! packages as the DB has them (read under lock in `Database::bazaar_*`)
//! and what the client asked, either every write the change needs or why
//! it can't happen. Pure, so the rules are tested without a database.
//!
//! A listing is a row in the seller's bag 7 (`PKG_BAZAAR`, 10 slots) with
//! a `server_items_dealing` row holding the client's bazaar kind and the
//! price. The kinds are the client's own: 11 a single item, 12 sold one by
//! one at a unit price, 13 sold as a set at a total price. A row in bag 7
//! always has a price; a row back in a bag never has one.
//!
//! The buyer pays the listed total; the seller gets the total less
//! `floor(total * tax / 100)`, worked out once on the total, in i64.
//!
//! Wanted listings (stage 2, kind 20) are planned in
//! [`crate::bazaar_wanted`] with the same writes.

use crate::data::InventoryItem;
use crate::inventory::CAP_BAZAAR;
use crate::runtime::quest_apply::realign_after_remove;
use crate::trade::GIL_ITEM_ID;
use crate::trade_swap::CatalogInfo;

/// The client's bazaar kinds that sell for gil.
pub const MODE_SINGLE: u8 = 11;
pub const MODE_UNIT: u8 = 12;
pub const MODE_SET: u8 = 13;

/// `server_items_dealing` values for a gil listing (Meteor `SetSelling`):
/// dealing mode 2 (priced) and tag 201 (0xC9, dealing).
pub const DEALING_MODE_PRICED: i64 = 2;
pub const DEALING_TAG: i64 = 0xC9;

/// Why a bazaar change can't happen. Nothing was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BazaarRefusal {
    /// The named row isn't where the client said, or isn't what it said
    /// (another item, fewer than asked, not listed, another kind or price):
    /// the window is out of date.
    Gone,
    /// A kind this path doesn't take (a wanted listing's reward through
    /// the gil-listing path, or the seek kinds 30/40), or a quantity the
    /// kind doesn't allow.
    BadRequest,
    /// A price of 0 or less, or a total past the gil cap.
    BadPrice,
    /// `isExclusive`.
    Untradable,
    /// Equipped by these classes.
    Equipped(Vec<u8>),
    /// Part of a stack that has a modifiers row: the row can't be split.
    SplitWithModifiers,
    /// The seller's bazaar holds 10 listings.
    BazaarFull,
    /// The bag that would take the item has no room.
    BagFull,
    /// The buyer already holds this Unique item (bag, bazaar or gear).
    Unique,
    /// Buying from your own bazaar.
    OwnBazaar,
    /// The buyer has less gil than the total.
    NotEnoughGil,
    /// The seller's gil would pass the cap.
    SellerGilCap,
    /// Filling a wanted listing with another item, another quality or
    /// another quantity than it seeks.
    NotWanted,
    /// Taking a gil-reward listing down would put the asker's gil past the
    /// cap.
    TakeDownGilCap,
    /// Filling a gil-reward listing would put the filler's gil past the cap.
    FillerGilCap,
    /// The asker's bag has no room for the item they asked for.
    AskerBagFull,
    /// A Unique item can't be sought: the asker holds the one they point
    /// at.
    UniqueWanted,
    /// A wanted listing can't offer the same kind of item it seeks (1.0's
    /// rule: the catalog id, whatever the quality).
    SameItem,
}

/// One write, applied in order by the database layer. Every write names
/// the owner and package its row must be in, and fails the transaction if
/// the row isn't there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Write {
    /// Move a row's link to another owner, package and slot.
    Relink {
        server_item_id: u64,
        from_owner: u32,
        from_pkg: u16,
        to_owner: u32,
        to_pkg: u16,
        slot: u16,
    },
    /// Change a row's quantity by `delta`; it must stay above 0.
    AddQuantity {
        server_item_id: u64,
        owner: u32,
        pkg: u16,
        delta: i32,
    },
    /// A new row. `dealing`: list it at (kind, price).
    NewRow {
        owner: u32,
        pkg: u16,
        slot: u16,
        item_id: u32,
        quality: u8,
        quantity: i32,
        dealing: Option<(u8, u32)>,
    },
    /// Delete a row (link, dealing and the item).
    DeleteRow {
        server_item_id: u64,
        owner: u32,
        pkg: u16,
    },
    /// Move a row to another slot in the same package (packing).
    SetSlot {
        server_item_id: u64,
        owner: u32,
        pkg: u16,
        slot: u16,
    },
    /// List a row at (kind, price), or change its kind and price.
    SetDealing {
        server_item_id: u64,
        mode: u8,
        price: u32,
    },
    /// A row leaves the bazaar: no price.
    ClearDealing { server_item_id: u64 },
    /// Add `delta` to `owner`'s gil (a new row at `new_slot` if they have
    /// none); the balance after must be 0..=cap.
    Gil {
        owner: u32,
        row: Option<u64>,
        new_slot: u16,
        delta: i64,
        reason: &'static str,
    },
    /// An item log line: `quantity` of `item_id` in (+) or out (-).
    LogItem {
        owner: u32,
        item_id: u32,
        server_item_id: u64,
        quantity: i32,
        pkg: u16,
        reason: &'static str,
    },
    /// A new wanted listing (`characters_bazaar_wanted`).
    NewWanted {
        owner: u32,
        item_id: u32,
        quality: u8,
        quantity: i32,
        reward_gil: i64,
        reward: RewardRef,
    },
    /// A wanted listing leaves; it must be `owner`'s.
    DeleteWanted { id: u64, owner: u32 },
}

/// The item reward of a new wanted listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewardRef {
    /// A gil reward.
    None,
    /// This row (moved whole into bag 7).
    Row(u64),
    /// The row the last `NewRow` of this change made (part of a stack).
    LastNewRow,
}

/// One player's packages, read under lock.
#[derive(Debug, Clone, Default)]
pub struct Packages {
    pub owner: u32,
    /// Bag (package 0).
    pub bag: Vec<InventoryItem>,
    /// Bazaar (package 7).
    pub bazaar: Vec<InventoryItem>,
    /// Currency (package 99).
    pub currency: Vec<InventoryItem>,
    /// Wanted listings, oldest first.
    pub wanted: Vec<crate::bazaar_wanted::Wanted>,
}

impl Packages {
    pub fn gil(&self) -> i64 {
        self.currency
            .iter()
            .filter(|r| r.item_id == GIL_ITEM_ID)
            .map(|r| i64::from(r.quantity))
            .sum()
    }

    /// Bag 7 rows the client is sent: the real rows and every wanted
    /// listing's wire-only rows. At most [`CAP_BAZAAR`].
    pub fn rows_used(&self) -> usize {
        crate::bazaar_wanted::rows_used(self.bazaar.len(), &self.wanted)
    }

    pub(crate) fn gil_row(&self) -> Option<u64> {
        self.currency
            .iter()
            .find(|r| r.item_id == GIL_ITEM_ID)
            .map(|r| r.unique_id)
    }

    pub(crate) fn free_currency_slot(&self) -> u16 {
        let mut used: Vec<u16> = self.currency.iter().map(|r| r.slot).collect();
        used.sort_unstable();
        (0u16..)
            .find(|s| used.binary_search(s).is_err())
            .unwrap_or(0)
    }
}

/// What the seller's client asked to list (`BazaarDealCommand`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListRequest {
    /// The bag row (server item id), as the client named it.
    pub server_item_id: u64,
    /// The bag slot the client showed it at.
    pub slot: u16,
    pub mode: u8,
    /// How many of the stack go up.
    pub quantity: i32,
    /// The unit price (kind 12) or the whole listing's price (11, 13).
    pub price: i64,
}

/// What the buyer's client asked (`BazaarTradeCommand`): the listing by
/// server item id, with the kind, price and quantity the buyer saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuyRequest {
    pub server_item_id: u64,
    /// The bazaar slot the client showed it at.
    pub slot: u16,
    pub mode: u8,
    /// The unit price (kind 12) or the listing's price (11, 13).
    pub price: i64,
    /// How many: all of a set or single, 1.. of a unit listing.
    pub quantity: i32,
}

/// A planned buy, for the caller's messages and logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuyPlan {
    pub writes: Vec<Write>,
    pub item_id: u32,
    pub quantity: i32,
    pub total: i64,
    pub tax: i64,
}

/// The total a buy costs: the listing's price, or the unit price times
/// the quantity for a unit listing. None past i64 (refused as BadPrice).
pub fn buy_total(mode: u8, price: i64, quantity: i32) -> Option<i64> {
    if mode == MODE_UNIT {
        price.checked_mul(i64::from(quantity))
    } else {
        Some(price)
    }
}

/// The seller's tax on a sale of `total`: `floor(total * percent / 100)`.
pub fn tax_on(total: i64, percent: u8) -> i64 {
    if total <= 0 {
        return 0;
    }
    (i128::from(total) * i128::from(percent) / 100) as i64
}

/// The writes that put `quantity` of an item into `bag` (top-ups of the
/// same item and quality first, when neither side has a modifiers row,
/// then the rest in a new slot at the end). `src`: the row the item comes
/// from, when it leaves its package whole (it moves in, or is deleted if
/// the top-ups used it up); None makes a new row for the rest.
#[allow(clippy::too_many_arguments)]
pub(crate) fn place_into_bag(
    bag: &[InventoryItem],
    owner: u32,
    item_id: u32,
    quality: u8,
    quantity: i32,
    src_has_modifiers: bool,
    max_stack: i64,
    bag_slots: u16,
    src: Option<(u64, u32, u16)>,
) -> Result<Vec<Write>, BazaarRefusal> {
    let mut writes = Vec::new();
    let mut left = quantity;
    if !src_has_modifiers && max_stack > 1 {
        for r in bag {
            if left == 0 {
                break;
            }
            if r.item_id != item_id || r.quality != quality || r.tag.stored {
                continue;
            }
            let room = (max_stack - i64::from(r.quantity)).clamp(0, i64::from(i32::MAX)) as i32;
            let add = room.min(left);
            if add > 0 {
                writes.push(Write::AddQuantity {
                    server_item_id: r.unique_id,
                    owner,
                    pkg: crate::inventory::PKG_NORMAL,
                    delta: add,
                });
                left -= add;
            }
        }
    }
    if left > 0 {
        // Bags are kept packed: the next slot is the length. Over the limit
        // only counts if this adds a row (a host may have lowered
        // `bag_slots` under a bag that's already larger).
        if bag.len() >= usize::from(bag_slots) {
            return Err(BazaarRefusal::BagFull);
        }
        let slot = bag.len() as u16;
        match src {
            Some((sid, from_owner, from_pkg)) => {
                writes.push(Write::Relink {
                    server_item_id: sid,
                    from_owner,
                    from_pkg,
                    to_owner: owner,
                    to_pkg: crate::inventory::PKG_NORMAL,
                    slot,
                });
                if left != quantity {
                    writes.push(Write::AddQuantity {
                        server_item_id: sid,
                        owner,
                        pkg: crate::inventory::PKG_NORMAL,
                        delta: left - quantity,
                    });
                }
            }
            None => writes.push(Write::NewRow {
                owner,
                pkg: crate::inventory::PKG_NORMAL,
                slot,
                item_id,
                quality,
                quantity: left,
                dealing: None,
            }),
        }
    } else if let Some((sid, from_owner, from_pkg)) = src {
        writes.push(Write::DeleteRow {
            server_item_id: sid,
            owner: from_owner,
            pkg: from_pkg,
        });
    }
    Ok(writes)
}

/// Close the hole a row leaves in `rows` (owner's package `pkg`).
pub(crate) fn pack(rows: &[InventoryItem], removed: u64, owner: u32, pkg: u16) -> Vec<Write> {
    realign_after_remove(rows, &[], &[removed])
        .moved
        .iter()
        .map(|r| Write::SetSlot {
            server_item_id: r.unique_id,
            owner,
            pkg,
            slot: r.slot,
        })
        .collect()
}

/// List part or all of a bag row, or change a listing's kind and price
/// when the row named is already in the bazaar. `equipped`: the classes
/// that have the row equipped.
pub fn plan_list(
    p: &Packages,
    req: &ListRequest,
    cat: CatalogInfo,
    equipped: &[u8],
    gil_cap: i64,
) -> Result<Vec<Write>, BazaarRefusal> {
    if !matches!(req.mode, MODE_SINGLE | MODE_UNIT | MODE_SET) {
        return Err(BazaarRefusal::BadRequest);
    }
    if req.quantity < 1 || (req.mode == MODE_SINGLE && req.quantity != 1) {
        return Err(BazaarRefusal::BadRequest);
    }
    let total = buy_total(req.mode, req.price, req.quantity);
    if req.price <= 0 || req.price > gil_cap || total.is_none_or(|t| t > gil_cap) {
        return Err(BazaarRefusal::BadPrice);
    }
    let price = req.price as u32;

    // Already listed: a new kind and price for the whole listing.
    if let Some(row) = p.bazaar.iter().find(|r| r.unique_id == req.server_item_id) {
        // A wanted listing's reward isn't for sale.
        if row.tag.bazaar_mode == crate::bazaar_wanted::MODE_WANTED {
            return Err(BazaarRefusal::BadRequest);
        }
        if row.slot != req.slot || row.quantity != req.quantity {
            return Err(BazaarRefusal::Gone);
        }
        return Ok(vec![Write::SetDealing {
            server_item_id: row.unique_id,
            mode: req.mode,
            price,
        }]);
    }

    let row = p
        .bag
        .iter()
        .find(|r| r.unique_id == req.server_item_id && r.slot == req.slot)
        .ok_or(BazaarRefusal::Gone)?;
    if row.quantity < req.quantity {
        return Err(BazaarRefusal::Gone);
    }
    if cat.exclusive {
        return Err(BazaarRefusal::Untradable);
    }
    if !equipped.is_empty() {
        return Err(BazaarRefusal::Equipped(equipped.to_vec()));
    }
    let whole = row.quantity == req.quantity;
    if !whole && row.tag.stored {
        return Err(BazaarRefusal::SplitWithModifiers);
    }
    // Wanted listings' wire-only rows count: the client holds 10 rows.
    if p.rows_used() >= usize::from(CAP_BAZAAR) {
        return Err(BazaarRefusal::BazaarFull);
    }
    let slot = p.bazaar.len() as u16;
    let pkg7 = crate::inventory::PKG_BAZAAR;
    let pkg0 = crate::inventory::PKG_NORMAL;
    let mut writes = Vec::new();
    if whole {
        writes.push(Write::Relink {
            server_item_id: row.unique_id,
            from_owner: p.owner,
            from_pkg: pkg0,
            to_owner: p.owner,
            to_pkg: pkg7,
            slot,
        });
        writes.push(Write::SetDealing {
            server_item_id: row.unique_id,
            mode: req.mode,
            price,
        });
        writes.extend(pack(&p.bag, row.unique_id, p.owner, pkg0));
    } else {
        writes.push(Write::AddQuantity {
            server_item_id: row.unique_id,
            owner: p.owner,
            pkg: pkg0,
            delta: -req.quantity,
        });
        writes.push(Write::NewRow {
            owner: p.owner,
            pkg: pkg7,
            slot,
            item_id: row.item_id,
            quality: row.quality,
            quantity: req.quantity,
            dealing: Some((req.mode, price)),
        });
    }
    Ok(writes)
}

/// Take a listing down: back into the bag, no price.
pub fn plan_unlist(
    p: &Packages,
    server_item_id: u64,
    slot: u16,
    cat: CatalogInfo,
    bag_slots: u16,
) -> Result<Vec<Write>, BazaarRefusal> {
    let row = p
        .bazaar
        .iter()
        .find(|r| r.unique_id == server_item_id && r.slot == slot)
        .ok_or(BazaarRefusal::Gone)?;
    // A wanted listing's reward comes down with its listing
    // (`bazaar_wanted::plan_unseek`), never alone.
    if row.tag.bazaar_mode == crate::bazaar_wanted::MODE_WANTED {
        return Err(BazaarRefusal::BadRequest);
    }
    let pkg7 = crate::inventory::PKG_BAZAAR;
    let mut writes = vec![Write::ClearDealing {
        server_item_id: row.unique_id,
    }];
    writes.extend(place_into_bag(
        &p.bag,
        p.owner,
        row.item_id,
        row.quality,
        row.quantity,
        row.tag.stored,
        cat.max_stack,
        bag_slots,
        Some((row.unique_id, p.owner, pkg7)),
    )?);
    writes.extend(pack(&p.bazaar, row.unique_id, p.owner, pkg7));
    Ok(writes)
}

/// Buy from `seller`'s bazaar. `holds`: every catalog id the buyer holds
/// anywhere (bag, bazaar, key items, gear rows).
#[allow(clippy::too_many_arguments)]
pub fn plan_buy(
    buyer: &Packages,
    seller: &Packages,
    req: &BuyRequest,
    cat: CatalogInfo,
    buyer_holds: &std::collections::HashSet<u32>,
    tax_percent: u8,
    gil_cap: i64,
    bag_slots: u16,
) -> Result<BuyPlan, BazaarRefusal> {
    if buyer.owner == seller.owner {
        return Err(BazaarRefusal::OwnBazaar);
    }
    if req.price <= 0 {
        return Err(BazaarRefusal::BadPrice);
    }
    let row = seller
        .bazaar
        .iter()
        .find(|r| r.unique_id == req.server_item_id && r.slot == req.slot)
        .ok_or(BazaarRefusal::Gone)?;
    // The listing must be what the buyer saw.
    if row.tag.bazaar_mode != req.mode || i64::from(row.tag.bazaar_price) != req.price {
        return Err(BazaarRefusal::Gone);
    }
    let all = match req.mode {
        MODE_SINGLE | MODE_SET => true,
        MODE_UNIT => false,
        _ => return Err(BazaarRefusal::BadRequest),
    };
    if req.quantity < 1 || req.quantity > row.quantity || (all && req.quantity != row.quantity) {
        return Err(BazaarRefusal::Gone);
    }
    let total = buy_total(req.mode, req.price, req.quantity)
        .filter(|t| *t <= gil_cap)
        .ok_or(BazaarRefusal::BadPrice)?;
    let tax = tax_on(total, tax_percent);
    if cat.exclusive {
        return Err(BazaarRefusal::Untradable);
    }
    if cat.unique && buyer_holds.contains(&row.item_id) {
        return Err(BazaarRefusal::Unique);
    }
    if buyer.gil() < total {
        return Err(BazaarRefusal::NotEnoughGil);
    }
    // The seller is paid the total and then taxed (two log lines), so
    // their gil passes through `gil + total`: that, not the net, must fit
    // under the cap. Our choice: a seller within the tax of the cap is
    // refused rather than paid in one net write.
    if seller.gil() + total > gil_cap {
        return Err(BazaarRefusal::SellerGilCap);
    }
    let whole = req.quantity == row.quantity;
    if !whole && row.tag.stored {
        return Err(BazaarRefusal::SplitWithModifiers);
    }
    let pkg7 = crate::inventory::PKG_BAZAAR;
    let mut writes = Vec::new();
    if whole {
        writes.push(Write::ClearDealing {
            server_item_id: row.unique_id,
        });
    } else {
        writes.push(Write::AddQuantity {
            server_item_id: row.unique_id,
            owner: seller.owner,
            pkg: pkg7,
            delta: -req.quantity,
        });
    }
    writes.extend(place_into_bag(
        &buyer.bag,
        buyer.owner,
        row.item_id,
        row.quality,
        req.quantity,
        row.tag.stored,
        cat.max_stack,
        bag_slots,
        whole.then_some((row.unique_id, seller.owner, pkg7)),
    )?);
    if whole {
        writes.extend(pack(&seller.bazaar, row.unique_id, seller.owner, pkg7));
    }
    writes.push(Write::LogItem {
        owner: seller.owner,
        item_id: row.item_id,
        server_item_id: row.unique_id,
        quantity: -req.quantity,
        pkg: pkg7,
        reason: "bazaar sale",
    });
    writes.push(Write::LogItem {
        owner: buyer.owner,
        item_id: row.item_id,
        server_item_id: row.unique_id,
        quantity: req.quantity,
        pkg: crate::inventory::PKG_NORMAL,
        reason: "bazaar buy",
    });
    writes.push(Write::Gil {
        owner: buyer.owner,
        row: buyer.gil_row(),
        new_slot: 0,
        delta: -total,
        reason: "bazaar buy",
    });
    writes.push(Write::Gil {
        owner: seller.owner,
        row: seller.gil_row(),
        new_slot: seller.free_currency_slot(),
        delta: total,
        reason: "bazaar sale",
    });
    writes.push(Write::Gil {
        owner: seller.owner,
        row: seller.gil_row(),
        new_slot: seller.free_currency_slot(),
        delta: -tax,
        reason: "bazaar tax",
    });
    Ok(BuyPlan {
        writes,
        item_id: row.item_id,
        quantity: req.quantity,
        total,
        tax,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const A: u32 = 1;
    const B: u32 = 2;
    const FLAX: u32 = 10_005_204;
    const SWORD: u32 = 4_020_001;
    const RING: u32 = 8_030_001;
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

    fn listed(
        id: u64,
        item_id: u32,
        quantity: i32,
        slot: u16,
        mode: u8,
        price: u32,
    ) -> InventoryItem {
        let mut r = row(id, item_id, quantity, slot, 7);
        r.tag.bazaar_mode = mode;
        r.tag.bazaar_price = price;
        r
    }

    fn gil(id: u64, amount: i32) -> InventoryItem {
        row(id, GIL_ITEM_ID, amount, 0, 99)
    }

    fn seller() -> Packages {
        Packages {
            owner: A,
            bag: vec![row(10, FLAX, 5, 0, 0), row(11, SWORD, 1, 1, 0)],
            bazaar: vec![
                listed(20, FLAX, 3, 0, MODE_SET, 300),
                listed(21, FLAX, 4, 1, MODE_UNIT, 50),
            ],
            currency: vec![gil(90, 1000)],
            wanted: vec![],
        }
    }

    fn buyer() -> Packages {
        Packages {
            owner: B,
            bag: vec![row(30, FLAX, 98, 0, 0)],
            bazaar: vec![],
            currency: vec![gil(91, 10_000)],
            wanted: vec![],
        }
    }

    fn buy(mode: u8, sid: u64, slot: u16, price: i64, quantity: i32) -> BuyRequest {
        BuyRequest {
            server_item_id: sid,
            slot,
            mode,
            price,
            quantity,
        }
    }

    fn gil_deltas(w: &[Write], owner: u32) -> i64 {
        w.iter()
            .filter_map(|w| match w {
                Write::Gil {
                    owner: o, delta, ..
                } if *o == owner => Some(*delta),
                _ => None,
            })
            .sum()
    }

    #[test]
    fn listing_a_whole_row_moves_it_and_packs_the_bag() {
        let req = ListRequest {
            server_item_id: 10,
            slot: 0,
            mode: MODE_SET,
            quantity: 5,
            price: 400,
        };
        let mut p = seller();
        p.bazaar.clear();
        let w = plan_list(&p, &req, cat(99), &[], CAP).unwrap();
        assert_eq!(
            w,
            vec![
                Write::Relink {
                    server_item_id: 10,
                    from_owner: A,
                    from_pkg: 0,
                    to_owner: A,
                    to_pkg: 7,
                    slot: 0
                },
                Write::SetDealing {
                    server_item_id: 10,
                    mode: MODE_SET,
                    price: 400
                },
                Write::SetSlot {
                    server_item_id: 11,
                    owner: A,
                    pkg: 0,
                    slot: 0
                },
            ]
        );
    }

    #[test]
    fn listing_part_of_a_stack_makes_a_priced_row() {
        let req = ListRequest {
            server_item_id: 10,
            slot: 0,
            mode: MODE_UNIT,
            quantity: 2,
            price: 75,
        };
        let w = plan_list(&seller(), &req, cat(99), &[], CAP).unwrap();
        assert_eq!(
            w,
            vec![
                Write::AddQuantity {
                    server_item_id: 10,
                    owner: A,
                    pkg: 0,
                    delta: -2
                },
                Write::NewRow {
                    owner: A,
                    pkg: 7,
                    slot: 2,
                    item_id: FLAX,
                    quality: 1,
                    quantity: 2,
                    dealing: Some((MODE_UNIT, 75))
                },
            ]
        );
    }

    #[test]
    fn listing_refusals() {
        let ok = ListRequest {
            server_item_id: 10,
            slot: 0,
            mode: MODE_SET,
            quantity: 2,
            price: 100,
        };
        let p = seller();
        let r = |req: ListRequest| plan_list(&p, &req, cat(99), &[], CAP).unwrap_err();
        assert_eq!(r(ListRequest { mode: 20, ..ok }), BazaarRefusal::BadRequest);
        assert_eq!(r(ListRequest { mode: 30, ..ok }), BazaarRefusal::BadRequest);
        assert_eq!(r(ListRequest { mode: 40, ..ok }), BazaarRefusal::BadRequest);
        assert_eq!(
            r(ListRequest {
                mode: MODE_SINGLE,
                ..ok
            }),
            BazaarRefusal::BadRequest
        );
        assert_eq!(
            r(ListRequest { quantity: 0, ..ok }),
            BazaarRefusal::BadRequest
        );
        assert_eq!(r(ListRequest { price: 0, ..ok }), BazaarRefusal::BadPrice);
        assert_eq!(r(ListRequest { price: -5, ..ok }), BazaarRefusal::BadPrice);
        assert_eq!(
            r(ListRequest {
                price: CAP + 1,
                ..ok
            }),
            BazaarRefusal::BadPrice
        );
        // a unit price whose total passes the cap
        assert_eq!(
            r(ListRequest {
                mode: MODE_UNIT,
                price: CAP / 2 + 1,
                ..ok
            }),
            BazaarRefusal::BadPrice
        );
        assert_eq!(r(ListRequest { quantity: 6, ..ok }), BazaarRefusal::Gone);
        assert_eq!(r(ListRequest { slot: 1, ..ok }), BazaarRefusal::Gone);
        assert_eq!(
            r(ListRequest {
                server_item_id: 999,
                ..ok
            }),
            BazaarRefusal::Gone
        );
        let excl = CatalogInfo {
            exclusive: true,
            ..cat(99)
        };
        assert_eq!(
            plan_list(&p, &ok, excl, &[], CAP).unwrap_err(),
            BazaarRefusal::Untradable
        );
        assert_eq!(
            plan_list(&p, &ok, cat(99), &[3], CAP).unwrap_err(),
            BazaarRefusal::Equipped(vec![3])
        );
        let mut m = seller();
        m.bag[0].tag.stored = true;
        assert_eq!(
            plan_list(&m, &ok, cat(99), &[], CAP).unwrap_err(),
            BazaarRefusal::SplitWithModifiers
        );
        let mut full = seller();
        full.bazaar = (0..10)
            .map(|i| listed(100 + i, FLAX, 1, i as u16, MODE_SINGLE, 5))
            .collect();
        assert_eq!(
            plan_list(&full, &ok, cat(99), &[], CAP).unwrap_err(),
            BazaarRefusal::BazaarFull
        );
    }

    #[test]
    fn worn_out_condition_still_lists() {
        // A stored durability of 0 (no wear exists yet, #913) refuses nothing.
        let mut p = seller();
        p.bag[1].tag.stored = true;
        p.bag[1].tag.durability = 0;
        let req = ListRequest {
            server_item_id: 11,
            slot: 1,
            mode: MODE_SINGLE,
            quantity: 1,
            price: 900,
        };
        assert!(plan_list(&p, &req, cat(1), &[], CAP).is_ok());
    }

    #[test]
    fn repricing_a_listing_changes_only_its_dealing() {
        let req = ListRequest {
            server_item_id: 21,
            slot: 1,
            mode: MODE_SET,
            quantity: 4,
            price: 180,
        };
        let w = plan_list(&seller(), &req, cat(99), &[], CAP).unwrap();
        assert_eq!(
            w,
            vec![Write::SetDealing {
                server_item_id: 21,
                mode: MODE_SET,
                price: 180
            }]
        );
    }

    #[test]
    fn taking_down_tops_up_then_moves_the_rest_and_packs() {
        let mut p = seller();
        p.bag[0].quantity = 97;
        let w = plan_unlist(&p, 20, 0, cat(99), 200).unwrap();
        assert_eq!(
            w,
            vec![
                Write::ClearDealing { server_item_id: 20 },
                Write::AddQuantity {
                    server_item_id: 10,
                    owner: A,
                    pkg: 0,
                    delta: 2
                },
                Write::Relink {
                    server_item_id: 20,
                    from_owner: A,
                    from_pkg: 7,
                    to_owner: A,
                    to_pkg: 0,
                    slot: 2
                },
                Write::AddQuantity {
                    server_item_id: 20,
                    owner: A,
                    pkg: 0,
                    delta: -2
                },
                Write::SetSlot {
                    server_item_id: 21,
                    owner: A,
                    pkg: 7,
                    slot: 0
                },
            ]
        );
        // a full bag refuses
        let mut full = seller();
        full.bag = (0..200)
            .map(|i| row(500 + i, SWORD, 1, i as u16, 0))
            .collect();
        assert_eq!(
            plan_unlist(&full, 20, 0, cat(99), 200).unwrap_err(),
            BazaarRefusal::BagFull
        );
        // unless top-ups take it all
        full.bag[0] = row(500, FLAX, 10, 0, 0);
        let w = plan_unlist(&full, 20, 0, cat(99), 200).unwrap();
        assert!(w.contains(&Write::DeleteRow {
            server_item_id: 20,
            owner: A,
            pkg: 7
        }));
    }

    #[test]
    fn buying_a_set_pays_the_total_and_taxes_the_seller() {
        let plan = plan_buy(
            &buyer(),
            &seller(),
            &buy(MODE_SET, 20, 0, 300, 3),
            cat(99),
            &HashSet::new(),
            5,
            CAP,
            200,
        )
        .unwrap();
        assert_eq!((plan.total, plan.tax), (300, 15));
        assert_eq!(gil_deltas(&plan.writes, B), -300);
        assert_eq!(gil_deltas(&plan.writes, A), 285);
        // 98 + 3 Flax: one tops up the buyer's stack, two move in
        assert!(plan.writes.contains(&Write::AddQuantity {
            server_item_id: 30,
            owner: B,
            pkg: 0,
            delta: 1
        }));
        assert!(plan.writes.contains(&Write::Relink {
            server_item_id: 20,
            from_owner: A,
            from_pkg: 7,
            to_owner: B,
            to_pkg: 0,
            slot: 1
        }));
        assert!(
            plan.writes
                .contains(&Write::ClearDealing { server_item_id: 20 })
        );
    }

    #[test]
    fn buying_part_of_a_unit_listing() {
        let plan = plan_buy(
            &buyer(),
            &seller(),
            &buy(MODE_UNIT, 21, 1, 50, 3),
            cat(99),
            &HashSet::new(),
            5,
            CAP,
            200,
        )
        .unwrap();
        // 150 total, tax floor(7.5) = 7
        assert_eq!((plan.total, plan.tax), (150, 7));
        assert_eq!(gil_deltas(&plan.writes, A), 143);
        assert!(plan.writes.contains(&Write::AddQuantity {
            server_item_id: 21,
            owner: A,
            pkg: 7,
            delta: -3
        }));
        // the listing keeps its price: no ClearDealing
        assert!(
            !plan
                .writes
                .iter()
                .any(|w| matches!(w, Write::ClearDealing { .. }))
        );
    }

    #[test]
    fn buy_refusals() {
        let b = buyer();
        let s = seller();
        let none = HashSet::new();
        let r = |p: &Packages, q: &Packages, req: BuyRequest, c: CatalogInfo, h: &HashSet<u32>| {
            plan_buy(p, q, &req, c, h, 5, CAP, 200).unwrap_err()
        };
        let set = buy(MODE_SET, 20, 0, 300, 3);
        assert_eq!(r(&s, &s, set, cat(99), &none), BazaarRefusal::OwnBazaar);
        assert_eq!(
            r(&b, &s, BuyRequest { price: 0, ..set }, cat(99), &none),
            BazaarRefusal::BadPrice
        );
        assert_eq!(
            r(&b, &s, BuyRequest { price: -1, ..set }, cat(99), &none),
            BazaarRefusal::BadPrice
        );
        // re-priced or another kind since the buyer looked
        assert_eq!(
            r(&b, &s, BuyRequest { price: 250, ..set }, cat(99), &none),
            BazaarRefusal::Gone
        );
        assert_eq!(
            r(
                &b,
                &s,
                BuyRequest {
                    mode: MODE_UNIT,
                    ..set
                },
                cat(99),
                &none
            ),
            BazaarRefusal::Gone
        );
        // part of a set
        assert_eq!(
            r(&b, &s, BuyRequest { quantity: 2, ..set }, cat(99), &none),
            BazaarRefusal::Gone
        );
        // more than listed
        assert_eq!(
            r(&b, &s, buy(MODE_UNIT, 21, 1, 50, 5), cat(99), &none),
            BazaarRefusal::Gone
        );
        // gone (taken down or sold)
        assert_eq!(
            r(&b, &s, buy(MODE_SET, 99, 0, 300, 3), cat(99), &none),
            BazaarRefusal::Gone
        );
        // overflowing total
        let mut huge = seller();
        huge.bazaar[1].tag.bazaar_price = u32::MAX;
        huge.bazaar[1].quantity = i32::MAX;
        assert_eq!(
            r(
                &b,
                &huge,
                buy(MODE_UNIT, 21, 1, i64::from(u32::MAX), i32::MAX),
                cat(99),
                &none
            ),
            BazaarRefusal::BadPrice
        );
        let mut poor = buyer();
        poor.currency = vec![gil(91, 299)];
        assert_eq!(
            r(&poor, &s, set, cat(99), &none),
            BazaarRefusal::NotEnoughGil
        );
        poor.currency.clear();
        assert_eq!(
            r(&poor, &s, set, cat(99), &none),
            BazaarRefusal::NotEnoughGil
        );
        let mut rich = seller();
        rich.currency = vec![gil(90, (CAP - 284) as i32)];
        assert_eq!(
            r(&b, &rich, set, cat(99), &none),
            BazaarRefusal::SellerGilCap
        );
        // Gil + net fits (285 of room) but gil + total (300) doesn't: the
        // write would pass through the cap, so it's refused too.
        rich.currency = vec![gil(90, (CAP - 299) as i32)];
        assert_eq!(
            r(&b, &rich, set, cat(99), &none),
            BazaarRefusal::SellerGilCap
        );
        // Room for the whole total is fine.
        rich.currency = vec![gil(90, (CAP - 300) as i32)];
        assert!(plan_buy(&b, &rich, &set, cat(99), &none, 5, CAP, 200).is_ok());
        let uniq = CatalogInfo {
            unique: true,
            ..cat(99)
        };
        assert_eq!(
            r(&b, &s, set, uniq, &HashSet::from([FLAX])),
            BazaarRefusal::Unique
        );
        let mut full = buyer();
        full.bag = (0..200)
            .map(|i| row(500 + i, RING, 1, i as u16, 0))
            .collect();
        assert_eq!(r(&full, &s, set, cat(99), &none), BazaarRefusal::BagFull);
        let mut m = seller();
        m.bazaar[1].tag.stored = true;
        assert_eq!(
            r(&b, &m, buy(MODE_UNIT, 21, 1, 50, 1), cat(99), &none),
            BazaarRefusal::SplitWithModifiers
        );
    }

    #[test]
    fn a_seller_without_a_gil_row_gets_one() {
        let mut s = seller();
        s.currency.clear();
        let plan = plan_buy(
            &buyer(),
            &s,
            &buy(MODE_SET, 20, 0, 300, 3),
            cat(99),
            &HashSet::new(),
            5,
            CAP,
            200,
        )
        .unwrap();
        assert!(plan.writes.contains(&Write::Gil {
            owner: A,
            row: None,
            new_slot: 0,
            delta: 300,
            reason: "bazaar sale"
        }));
    }

    #[test]
    fn tax_rounds_down_and_never_goes_negative() {
        assert_eq!(tax_on(300, 5), 15);
        assert_eq!(tax_on(19, 5), 0);
        assert_eq!(tax_on(20, 5), 1);
        assert_eq!(tax_on(0, 5), 0);
        assert_eq!(tax_on(-10, 5), 0);
        assert_eq!(tax_on(CAP, 100), CAP);
        assert_eq!(tax_on(CAP, 0), 0);
    }
}
