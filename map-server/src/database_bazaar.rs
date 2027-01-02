// XIVLegacy Server — FINAL FANTASY XIV v1.23b server (lobby/world/map)
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Player bazaars in the database (#914): listing, taking down and buying,
//! each in one transaction. Every player the change touches has their bag,
//! bazaar and currency rows locked (`FOR UPDATE`, lower character id
//! first, so two changes can't deadlock) before anything is read; the
//! change is planned from those rows by [`crate::bazaar_plan`], and every
//! write checks the row it changes. The dealing row (the price) is written
//! and removed in the same transaction as the move.
//!
//! Wanted listings (stage 2) are `characters_bazaar_wanted` rows, locked
//! with the packages and planned by [`crate::bazaar_wanted`].

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use common::activity;
use common::db::ConnCallExt;
use common::sql::{OptionalExtension, named_params};

use super::{Database, read_package_rows};
use crate::bazaar_plan::{
    BazaarRefusal, BuyPlan, BuyRequest, DEALING_MODE_PRICED, DEALING_TAG, ListRequest, Packages,
    RewardRef, Write, plan_buy, plan_list, plan_unlist,
};
use crate::bazaar_wanted::{
    FillPlan, FillRequest, SeekRequest, SeekReward, Wanted, names_listing, plan_fill, plan_seek,
    plan_unseek,
};
use crate::inventory::{PKG_BAZAAR, PKG_CURRENCY_CRYSTALS, PKG_NORMAL};
use crate::trade::GIL_ITEM_ID;
use crate::trade_swap::CatalogInfo;

/// A bazaar change that went through: the package lengths before it, per
/// player (so the caller can clear slots past the new ends).
#[derive(Debug, Clone, Default)]
pub struct BazaarDone {
    /// (owner, bag length, bag 7 rows as the client has them) before the
    /// change.
    pub before: Vec<(u32, usize, usize)>,
    /// For a buy: what was bought.
    pub buy: Option<BuyPlan>,
    /// For a fill of a wanted listing: what changed hands.
    pub fill: Option<FillPlan>,
}

type Outcome = std::result::Result<BazaarDone, BazaarRefusal>;

/// Test hook: fail after the writes, before the commit, for this owner
/// (the buyer, on a buy). Process-wide, and tests run in parallel: the
/// owner id must belong to the one test that sets it.
#[cfg(test)]
pub(crate) static BAZAAR_FAIL_BEFORE_COMMIT: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);

fn lock_packages(c: &common::sql::Conn, owner: u32) -> common::sql::Result<Packages> {
    Ok(Packages {
        owner,
        bag: read_package_rows(c, owner, u32::from(PKG_NORMAL), true)?,
        bazaar: read_package_rows(c, owner, u32::from(PKG_BAZAAR), true)?,
        currency: read_package_rows(c, owner, u32::from(PKG_CURRENCY_CRYSTALS), true)?,
        wanted: read_wanted(c, owner, true)?,
    })
}

/// `owner`'s wanted listings, oldest first (locked with `lock`).
fn read_wanted(c: &common::sql::Conn, owner: u32, lock: bool) -> common::sql::Result<Vec<Wanted>> {
    let lock = if lock { " FOR UPDATE" } else { "" };
    let mut stmt = c.prepare(&format!(
        r"SELECT id, itemId, quality, quantity, rewardGil, rewardServerItemId
          FROM characters_bazaar_wanted WHERE characterId = :c ORDER BY id{lock}"
    ))?;
    stmt.query_map(named_params! { ":c": owner }, |r| {
        Ok(Wanted {
            id: r.get::<_, i64>(0)? as u64,
            item_id: r.get::<_, i64>(1)? as u32,
            quality: r.get::<_, i64>(2)? as u8,
            quantity: r.get::<_, i64>(3)? as i32,
            reward_gil: r.get::<_, i64>(4)?,
            reward_row: r.get::<_, Option<i64>>(5)?.map(|v| v as u64),
        })
    })?
    .collect()
}

fn catalog(c: &common::sql::Conn, item_id: u32) -> common::sql::Result<CatalogInfo> {
    Ok(c.query_row(
        r"SELECT GREATEST(maxStack, 1), isRare, isExclusive
          FROM gamedata_items WHERE catalogID = :i",
        named_params! { ":i": item_id },
        |r| {
            Ok(CatalogInfo {
                max_stack: r.get::<_, i64>(0)?,
                unique: r.get::<_, i64>(1)? != 0,
                exclusive: r.get::<_, i64>(2)? != 0,
            })
        },
    )
    .optional()?
    // An id with no catalog row: a plain stack of 1.
    .unwrap_or(CatalogInfo {
        max_stack: 1,
        unique: false,
        exclusive: false,
    }))
}

fn gil_cap(c: &common::sql::Conn) -> common::sql::Result<i64> {
    Ok(catalog(c, GIL_ITEM_ID)?.max_stack.max(999_999_999))
}

fn equipped_classes(c: &common::sql::Conn, owner: u32, sid: u64) -> common::sql::Result<Vec<u8>> {
    let mut stmt = c.prepare(
        r"SELECT DISTINCT classId FROM characters_inventory_equipment
          WHERE characterId = :c AND itemId = :i ORDER BY classId",
    )?;
    Ok(stmt
        .query_map(named_params! { ":c": owner, ":i": sid as i64 }, |r| {
            r.get::<_, i64>(0)
        })?
        .collect::<common::sql::Result<Vec<_>>>()?
        .into_iter()
        .map(|v| v as u8)
        .collect())
}

/// Every catalog id `owner` holds in any package (bag, bazaar, key items,
/// currency...): what a Unique check counts as held.
fn holds(c: &common::sql::Conn, owner: u32) -> common::sql::Result<HashSet<u32>> {
    let mut stmt = c.prepare(
        r"SELECT DISTINCT si.itemId FROM characters_inventory ci
          INNER JOIN server_items si ON si.id = ci.serverItemId
          WHERE ci.characterId = :c",
    )?;
    Ok(stmt
        .query_map(named_params! { ":c": owner }, |r| r.get::<_, i64>(0))?
        .collect::<common::sql::Result<Vec<_>>>()?
        .into_iter()
        .map(|v| v as u32)
        .collect())
}

/// Apply `writes` in order. `balances`: each touched player's gil before.
fn apply(
    c: &common::sql::Conn,
    writes: &[Write],
    mut balances: HashMap<u32, i64>,
    gil_cap: i64,
) -> common::sql::Result<()> {
    let changed = || common::sql::Error::Other("bazaar: a row changed under the lock".into());
    let one = |n: usize| if n == 1 { Ok(()) } else { Err(changed()) };
    // A gil row made by an earlier write of this change.
    let mut new_gil_rows: HashMap<u32, u64> = HashMap::new();
    // The row the last NewRow made (a wanted listing's split reward).
    let mut last_new_row: Option<u64> = None;
    for w in writes {
        match w {
            Write::Relink {
                server_item_id,
                from_owner,
                from_pkg,
                to_owner,
                to_pkg,
                slot,
            } => one(c.execute(
                "UPDATE characters_inventory SET characterId = :to, itemPackage = :tp, slot = :s \
                 WHERE serverItemId = :id AND characterId = :fo AND itemPackage = :fp",
                named_params! {
                    ":to": *to_owner,
                    ":tp": *to_pkg,
                    ":s": *slot,
                    ":id": *server_item_id as i64,
                    ":fo": *from_owner,
                    ":fp": *from_pkg,
                },
            )?)?,
            Write::AddQuantity {
                server_item_id,
                owner,
                pkg,
                delta,
            } => one(c.execute(
                "UPDATE server_items SET quantity = quantity + :d \
                 WHERE id = :id AND quantity + :d > 0 AND EXISTS \
                 (SELECT 1 FROM characters_inventory ci WHERE ci.serverItemId = :id \
                  AND ci.characterId = :o AND ci.itemPackage = :p)",
                named_params! {
                    ":d": *delta,
                    ":id": *server_item_id as i64,
                    ":o": *owner,
                    ":p": *pkg,
                },
            )?)?,
            Write::NewRow {
                owner,
                pkg,
                slot,
                item_id,
                quality,
                quantity,
                dealing,
            } => {
                c.execute(
                    "INSERT INTO server_items (itemId, quantity, quality) VALUES (:i, :q, :ql)",
                    named_params! { ":i": *item_id, ":q": *quantity, ":ql": *quality },
                )?;
                let sid = c.last_insert_rowid();
                c.execute(
                    "INSERT INTO characters_inventory (characterId, serverItemId, itemPackage, slot) \
                     VALUES (:o, :id, :p, :s)",
                    named_params! { ":o": *owner, ":id": sid, ":p": *pkg, ":s": *slot },
                )?;
                if let Some((mode, price)) = dealing {
                    set_dealing(c, sid as u64, *mode, *price)?;
                }
                last_new_row = Some(sid as u64);
            }
            Write::DeleteRow {
                server_item_id,
                owner,
                pkg,
            } => {
                one(c.execute(
                    "DELETE FROM characters_inventory \
                     WHERE serverItemId = :id AND characterId = :o AND itemPackage = :p",
                    named_params! { ":id": *server_item_id as i64, ":o": *owner, ":p": *pkg },
                )?)?;
                for t in [
                    "server_items",
                    "server_items_modifiers",
                    "server_items_dealing",
                ] {
                    c.execute(
                        &format!("DELETE FROM {t} WHERE id = :id"),
                        named_params! { ":id": *server_item_id as i64 },
                    )?;
                }
            }
            Write::SetSlot {
                server_item_id,
                owner,
                pkg,
                slot,
            } => one(c.execute(
                "UPDATE characters_inventory SET slot = :s \
                 WHERE serverItemId = :id AND characterId = :o AND itemPackage = :p",
                named_params! {
                    ":s": *slot,
                    ":id": *server_item_id as i64,
                    ":o": *owner,
                    ":p": *pkg,
                },
            )?)?,
            Write::SetDealing {
                server_item_id,
                mode,
                price,
            } => set_dealing(c, *server_item_id, *mode, *price)?,
            Write::ClearDealing { server_item_id } => one(c.execute(
                "DELETE FROM server_items_dealing WHERE id = :id",
                named_params! { ":id": *server_item_id as i64 },
            )?)?,
            Write::Gil {
                owner,
                row,
                new_slot,
                delta,
                reason,
            } => {
                if *delta == 0 {
                    continue;
                }
                match row.or_else(|| new_gil_rows.get(owner).copied()) {
                    Some(sid) => one(c.execute(
                        "UPDATE server_items SET quantity = quantity + :d \
                         WHERE id = :id AND quantity + :d >= 0 AND quantity + :d <= :cap \
                         AND EXISTS (SELECT 1 FROM characters_inventory ci \
                         WHERE ci.serverItemId = :id AND ci.characterId = :o \
                         AND ci.itemPackage = :p)",
                        named_params! {
                            ":d": *delta,
                            ":id": sid as i64,
                            ":cap": gil_cap,
                            ":o": *owner,
                            ":p": PKG_CURRENCY_CRYSTALS,
                        },
                    )?)?,
                    None => {
                        if *delta < 0 || *delta > gil_cap {
                            return Err(changed());
                        }
                        c.execute(
                            "INSERT INTO server_items (itemId, quantity, quality) VALUES (:i, :q, 1)",
                            named_params! { ":i": GIL_ITEM_ID, ":q": *delta },
                        )?;
                        let sid = c.last_insert_rowid();
                        c.execute(
                            "INSERT INTO characters_inventory \
                             (characterId, serverItemId, itemPackage, slot) \
                             VALUES (:o, :id, :p, :s)",
                            named_params! {
                                ":o": *owner,
                                ":id": sid,
                                ":p": PKG_CURRENCY_CRYSTALS,
                                ":s": *new_slot,
                            },
                        )?;
                        new_gil_rows.insert(*owner, sid as u64);
                    }
                }
                let balance = balances.entry(*owner).or_default();
                *balance += *delta;
                activity::gil_checked(c, *owner, *delta, *balance, reason)?;
            }
            Write::LogItem {
                owner,
                item_id,
                server_item_id,
                quantity,
                pkg,
                reason,
            } => activity::item_checked(
                c,
                *owner,
                *item_id,
                *server_item_id,
                i64::from(*quantity),
                *pkg,
                reason,
            )?,
            Write::NewWanted {
                owner,
                item_id,
                quality,
                quantity,
                reward_gil,
                reward,
            } => {
                let reward_row = match reward {
                    RewardRef::None => None,
                    RewardRef::Row(sid) => Some(*sid),
                    RewardRef::LastNewRow => Some(last_new_row.ok_or_else(changed)?),
                };
                c.execute(
                    "INSERT INTO characters_bazaar_wanted \
                     (characterId, itemId, quality, quantity, rewardGil, rewardServerItemId, createdAt) \
                     VALUES (:o, :i, :ql, :q, :g, :r, :t)",
                    named_params! {
                        ":o": *owner,
                        ":i": *item_id,
                        ":ql": *quality,
                        ":q": *quantity,
                        ":g": *reward_gil,
                        ":r": reward_row.map(|v| v as i64),
                        ":t": common::utils::unix_timestamp() as i64,
                    },
                )?;
            }
            Write::DeleteWanted { id, owner } => one(c.execute(
                "DELETE FROM characters_bazaar_wanted WHERE id = :id AND characterId = :o",
                named_params! { ":id": *id as i64, ":o": *owner },
            )?)?,
        }
    }
    Ok(())
}

fn set_dealing(c: &common::sql::Conn, sid: u64, mode: u8, price: u32) -> common::sql::Result<()> {
    c.execute(
        r"REPLACE INTO server_items_dealing
            (id, dealingValue, dealingMode, dealingAttached1, dealingAttached2,
             dealingAttached3, dealingTag, bazaarMode)
          VALUES (:id, 0, :dm, 0, :price, 0, :tag, :mode)",
        named_params! {
            ":id": sid as i64,
            ":dm": DEALING_MODE_PRICED,
            ":price": i64::from(price),
            ":tag": DEALING_TAG,
            ":mode": mode,
        },
    )?;
    Ok(())
}

fn commit(tx: common::sql::Transaction<'_>, owner: u32) -> common::sql::Result<()> {
    #[cfg(test)]
    if BAZAAR_FAIL_BEFORE_COMMIT.load(std::sync::atomic::Ordering::SeqCst) == owner {
        return Err(common::sql::Error::Other(
            "test: forced failure before commit".into(),
        ));
    }
    let _ = owner;
    tx.commit()
}

impl Database {
    /// List part or all of a bag row in `owner`'s bazaar, or change a
    /// listing's kind and price (#914). `Ok(Err(_))` changed nothing.
    pub async fn bazaar_list(&self, owner: u32, req: ListRequest) -> Result<Outcome> {
        let out = self
            .conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                let p = lock_packages(&tx, owner)?;
                let item_id = p
                    .bag
                    .iter()
                    .chain(&p.bazaar)
                    .find(|r| r.unique_id == req.server_item_id)
                    .map(|r| r.item_id);
                let Some(item_id) = item_id else {
                    return Ok(Err(BazaarRefusal::Gone));
                };
                let cat = catalog(&tx, item_id)?;
                let equipped = equipped_classes(&tx, owner, req.server_item_id)?;
                let cap = gil_cap(&tx)?;
                let writes = match plan_list(&p, &req, cat, &equipped, cap) {
                    Ok(w) => w,
                    Err(why) => return Ok(Err(why)),
                };
                apply(&tx, &writes, HashMap::from([(owner, p.gil())]), cap)?;
                commit(tx, owner)?;
                Ok(Ok(BazaarDone {
                    before: vec![(owner, p.bag.len(), p.rows_used())],
                    ..Default::default()
                }))
            })
            .await?;
        Ok(out)
    }

    /// Take a listing down, back into the bag (#914).
    pub async fn bazaar_unlist(
        &self,
        owner: u32,
        server_item_id: u64,
        slot: u16,
    ) -> Result<Outcome> {
        let bag_slots = crate::gameplay::current()
            .bag_slots
            .min(crate::inventory::CAP_NORMAL);
        let out = self
            .conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                let p = lock_packages(&tx, owner)?;
                let cap = gil_cap(&tx)?;
                let writes = if names_listing(&p, server_item_id) {
                    // A wanted listing, named by its reward or wanted row.
                    let reward_item = crate::bazaar_wanted::find_listing(&p, server_item_id, slot)
                        .and_then(|(w, _)| w.reward_row)
                        .and_then(|sid| p.bazaar.iter().find(|r| r.unique_id == sid))
                        .map(|r| r.item_id);
                    let cat = match reward_item {
                        Some(i) => catalog(&tx, i)?,
                        None => catalog(&tx, GIL_ITEM_ID)?,
                    };
                    match plan_unseek(&p, server_item_id, slot, cat, bag_slots, cap) {
                        Ok(w) => w,
                        Err(why) => return Ok(Err(why)),
                    }
                } else {
                    let Some(item_id) = p
                        .bazaar
                        .iter()
                        .find(|r| r.unique_id == server_item_id)
                        .map(|r| r.item_id)
                    else {
                        return Ok(Err(BazaarRefusal::Gone));
                    };
                    let cat = catalog(&tx, item_id)?;
                    match plan_unlist(&p, server_item_id, slot, cat, bag_slots) {
                        Ok(w) => w,
                        Err(why) => return Ok(Err(why)),
                    }
                };
                apply(&tx, &writes, HashMap::from([(owner, p.gil())]), cap)?;
                commit(tx, owner)?;
                Ok(Ok(BazaarDone {
                    before: vec![(owner, p.bag.len(), p.rows_used())],
                    ..Default::default()
                }))
            })
            .await?;
        Ok(out)
    }

    /// `buyer` buys from `seller`'s bazaar (#914): the listing named by
    /// server item id, at the kind, price and quantity the buyer saw. The
    /// buyer pays the total; the seller gets it less the tax.
    pub async fn bazaar_buy(&self, buyer: u32, seller: u32, req: BuyRequest) -> Result<Outcome> {
        let g = crate::gameplay::current();
        let bag_slots = g.bag_slots.min(crate::inventory::CAP_NORMAL);
        let tax_percent = g.bazaar_tax_percent;
        let out = self
            .conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                // Lower id first; the same id twice is refused by the plan.
                let (first, second) = if buyer <= seller {
                    (buyer, seller)
                } else {
                    (seller, buyer)
                };
                let pf = lock_packages(&tx, first)?;
                let ps = if second == first {
                    pf.clone()
                } else {
                    lock_packages(&tx, second)?
                };
                let (b, s) = if first == buyer { (pf, ps) } else { (ps, pf) };
                let Some(item_id) = s
                    .bazaar
                    .iter()
                    .find(|r| r.unique_id == req.server_item_id)
                    .map(|r| r.item_id)
                else {
                    return Ok(Err(if buyer == seller {
                        BazaarRefusal::OwnBazaar
                    } else {
                        BazaarRefusal::Gone
                    }));
                };
                let cat = catalog(&tx, item_id)?;
                let held = holds(&tx, buyer)?;
                let cap = gil_cap(&tx)?;
                let plan = match plan_buy(&b, &s, &req, cat, &held, tax_percent, cap, bag_slots) {
                    Ok(p) => p,
                    Err(why) => return Ok(Err(why)),
                };
                apply(
                    &tx,
                    &plan.writes,
                    HashMap::from([(buyer, b.gil()), (seller, s.gil())]),
                    cap,
                )?;
                commit(tx, buyer)?;
                Ok(Ok(BazaarDone {
                    before: vec![
                        (buyer, b.bag.len(), b.rows_used()),
                        (seller, s.bag.len(), s.rows_used()),
                    ],
                    buy: Some(plan),
                    fill: None,
                }))
            })
            .await?;
        Ok(out)
    }

    /// Whether `owner` has anything listed, for sale or wanted (the
    /// seller flag).
    pub async fn bazaar_is_selling(&self, owner: u32) -> Result<bool> {
        Ok(self
            .bazaar_wire_rows(owner)
            .await?
            .iter()
            .any(|r| r.tag.bazaar_mode != 0 || r.tag.bazaar_wanted))
    }

    /// `owner`'s bag 7 as the client is sent it: the real rows and every
    /// wanted listing's wire-only rows ([`crate::bazaar_wanted::layout`]).
    pub async fn bazaar_wire_rows(&self, owner: u32) -> Result<Vec<crate::data::InventoryItem>> {
        let out = self
            .conn
            .call_db(move |c| {
                let real = read_package_rows(c, owner, u32::from(PKG_BAZAAR), false)?;
                let wanted = read_wanted(c, owner, false)?;
                Ok(crate::bazaar_wanted::layout(&real, &wanted))
            })
            .await?;
        Ok(out)
    }

    /// List a wanted listing in `owner`'s bazaar (#914 stage 2).
    pub async fn bazaar_seek(&self, owner: u32, req: SeekRequest) -> Result<Outcome> {
        let out = self
            .conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                let p = lock_packages(&tx, owner)?;
                let Some(want) = p.bag.iter().find(|r| r.unique_id == req.wanted_sid) else {
                    return Ok(Err(BazaarRefusal::Gone));
                };
                let wanted_cat = catalog(&tx, want.item_id)?;
                let (reward_cat, equipped) = match req.reward {
                    SeekReward::Gil(_) => (catalog(&tx, GIL_ITEM_ID)?, Vec::new()),
                    SeekReward::Item { sid, .. } => {
                        let Some(r) = p.bag.iter().find(|r| r.unique_id == sid) else {
                            return Ok(Err(BazaarRefusal::Gone));
                        };
                        (catalog(&tx, r.item_id)?, equipped_classes(&tx, owner, sid)?)
                    }
                };
                let cap = gil_cap(&tx)?;
                let writes = match plan_seek(&p, &req, wanted_cat, reward_cat, &equipped, cap) {
                    Ok(w) => w,
                    Err(why) => return Ok(Err(why)),
                };
                apply(&tx, &writes, HashMap::from([(owner, p.gil())]), cap)?;
                commit(tx, owner)?;
                Ok(Ok(BazaarDone {
                    before: vec![(owner, p.bag.len(), p.rows_used())],
                    ..Default::default()
                }))
            })
            .await?;
        Ok(out)
    }

    /// `filler` fills `asker`'s wanted listing (#914 stage 2): the item
    /// sought from the filler's bag slot, the reward to the filler, in one
    /// transaction.
    pub async fn bazaar_fill(&self, filler: u32, asker: u32, req: FillRequest) -> Result<Outcome> {
        let bag_slots = crate::gameplay::current()
            .bag_slots
            .min(crate::inventory::CAP_NORMAL);
        let out = self
            .conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                let (first, second) = if filler <= asker {
                    (filler, asker)
                } else {
                    (asker, filler)
                };
                let pf = lock_packages(&tx, first)?;
                let ps = if second == first {
                    pf.clone()
                } else {
                    lock_packages(&tx, second)?
                };
                let (f, a) = if first == filler { (pf, ps) } else { (ps, pf) };
                if filler == asker {
                    return Ok(Err(BazaarRefusal::OwnBazaar));
                }
                let Some((w, _)) =
                    crate::bazaar_wanted::find_listing(&a, req.reward_sid, req.reward_slot)
                else {
                    return Ok(Err(BazaarRefusal::Gone));
                };
                let wanted_cat = catalog(&tx, w.item_id)?;
                let reward_cat = match w
                    .reward_row
                    .and_then(|sid| a.bazaar.iter().find(|r| r.unique_id == sid))
                {
                    Some(r) => catalog(&tx, r.item_id)?,
                    None => catalog(&tx, GIL_ITEM_ID)?,
                };
                let equipped = match f.bag.iter().find(|r| r.slot == req.give_slot) {
                    Some(r) => equipped_classes(&tx, filler, r.unique_id)?,
                    None => Vec::new(),
                };
                let held = holds(&tx, filler)?;
                let cap = gil_cap(&tx)?;
                let plan = match plan_fill(
                    &f, &a, &req, wanted_cat, reward_cat, &equipped, &held, cap, bag_slots,
                ) {
                    Ok(p) => p,
                    Err(why) => return Ok(Err(why)),
                };
                apply(
                    &tx,
                    &plan.writes,
                    HashMap::from([(filler, f.gil()), (asker, a.gil())]),
                    cap,
                )?;
                commit(tx, filler)?;
                Ok(Ok(BazaarDone {
                    before: vec![
                        (filler, f.bag.len(), f.rows_used()),
                        (asker, a.bag.len(), a.rows_used()),
                    ],
                    buy: None,
                    fill: Some(plan),
                }))
            })
            .await?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bazaar_plan::{MODE_SET, MODE_SINGLE, MODE_UNIT};
    use crate::data::InventoryItem;

    const A: u32 = 948_001;
    const B: u32 = 948_002;
    const C: u32 = 948_003;
    /// Only the failed-commit test uses D: the hook is global.
    const D: u32 = 948_004;
    /// Stacks to 10.
    const ORE: u32 = 90_948_001;
    /// Gear: stacks to 1.
    const HELM: u32 = 90_948_002;
    /// Unique.
    const RING: u32 = 90_948_003;

    async fn open() -> Database {
        open_url().await.0
    }

    async fn open_url() -> (Database, String) {
        let url = common::test_db::fresh_blocking();
        let db = Database::open(&url).await.expect("open db");
        exec(
            &db,
            format!(
                "INSERT INTO gamedata_items (catalogID, maxStack, isRare, isExclusive) VALUES \
                 ({ORE}, 10, 0, 0), ({HELM}, 1, 0, 0), ({RING}, 1, 1, 0)"
            ),
        )
        .await;
        (db, url)
    }

    async fn exec(db: &Database, q: String) {
        db.conn_for_test()
            .call_db(move |c| {
                c.execute(&q, named_params! {})?;
                Ok(())
            })
            .await
            .expect("sql");
    }

    async fn give_gil(db: &Database, owner: u32, amount: i64) {
        exec(
            db,
            format!(
                "INSERT INTO server_items (itemId, quantity, quality) VALUES ({GIL_ITEM_ID}, {amount}, 1)"
            ),
        )
        .await;
        exec(
            db,
            format!(
                "INSERT INTO characters_inventory (characterId, serverItemId, itemPackage, slot) \
                 VALUES ({owner}, LAST_INSERT_ID(), 99, 0)"
            ),
        )
        .await;
    }

    async fn pkg(db: &Database, owner: u32, p: u16) -> Vec<InventoryItem> {
        db.get_item_package(owner, u32::from(p))
            .await
            .expect("package")
    }

    async fn gil(db: &Database, owner: u32) -> i64 {
        pkg(db, owner, 99)
            .await
            .iter()
            .filter(|r| r.item_id == GIL_ITEM_ID)
            .map(|r| i64::from(r.quantity))
            .sum()
    }

    /// Items of `item_id` in `owners`' bags and bazaars, and their gil.
    async fn totals(db: &Database, owners: &[u32], item_id: u32) -> (i64, i64) {
        let (mut items, mut g) = (0, 0);
        for &o in owners {
            for p in [0, 7] {
                items += pkg(db, o, p)
                    .await
                    .iter()
                    .filter(|r| r.item_id == item_id)
                    .map(|r| i64::from(r.quantity))
                    .sum::<i64>();
            }
            g += gil(db, o).await;
        }
        (items, g)
    }

    async fn dealing_rows(db: &Database) -> Vec<(i64, i64)> {
        db.conn_for_test()
            .call_db(|c| {
                let mut s = c.prepare(
                    "SELECT sd.id, COALESCE(ci.itemPackage, -1) FROM server_items_dealing sd \
                     LEFT JOIN characters_inventory ci ON ci.serverItemId = sd.id ORDER BY sd.id",
                )?;
                s.query_map(named_params! {}, |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                })?
                .collect::<common::sql::Result<Vec<_>>>()
            })
            .await
            .unwrap()
    }

    /// Slots run 0..n with no hole.
    fn packed(rows: &[InventoryItem]) -> bool {
        let mut s: Vec<u16> = rows.iter().map(|r| r.slot).collect();
        s.sort_unstable();
        s.iter().enumerate().all(|(i, v)| *v == i as u16)
    }

    async fn list(
        db: &Database,
        owner: u32,
        r: &InventoryItem,
        mode: u8,
        quantity: i32,
        price: i64,
    ) -> Outcome {
        db.bazaar_list(
            owner,
            ListRequest {
                server_item_id: r.unique_id,
                slot: r.slot,
                mode,
                quantity,
                price,
            },
        )
        .await
        .expect("db")
    }

    fn buy_req(r: &InventoryItem, quantity: i32) -> BuyRequest {
        BuyRequest {
            server_item_id: r.unique_id,
            slot: r.slot,
            mode: r.tag.bazaar_mode,
            price: i64::from(r.tag.bazaar_price),
            quantity,
        }
    }

    #[tokio::test]
    async fn list_buy_and_take_down_keep_every_total() {
        let db = open().await;
        db.add_harvest_item(A, HELM, 1, 1).await.unwrap();
        db.add_harvest_item(A, ORE, 7, 1).await.unwrap();
        give_gil(&db, A, 100).await;
        give_gil(&db, B, 5000).await;
        let before = totals(&db, &[A, B], ORE).await;

        // Part of the stack, sold one by one at 40.
        let ore = pkg(&db, A, 0)
            .await
            .into_iter()
            .find(|r| r.item_id == ORE)
            .unwrap();
        list(&db, A, &ore, MODE_UNIT, 5, 40).await.unwrap();
        // The helm whole, as a single item.
        let helm = pkg(&db, A, 0)
            .await
            .into_iter()
            .find(|r| r.item_id == HELM)
            .unwrap();
        list(&db, A, &helm, MODE_SINGLE, 1, 900).await.unwrap();

        let bag = pkg(&db, A, 0).await;
        let baz = pkg(&db, A, 7).await;
        assert_eq!(bag.len(), 1, "the helm left, 2 ore stay");
        assert_eq!(bag[0].quantity, 2);
        assert!(packed(&bag) && packed(&baz));
        assert_eq!(baz.len(), 2);
        assert!(
            baz.iter()
                .all(|r| r.tag.bazaar_mode != 0 && r.tag.bazaar_price > 0)
        );
        assert!(bag.iter().all(|r| r.tag.bazaar_mode == 0));
        assert_eq!(
            dealing_rows(&db)
                .await
                .iter()
                .filter(|(_, p)| *p == 7)
                .count(),
            2
        );

        // B buys 3 of the 5 ore: 120 gil, tax floor(6) = 6.
        let listing = baz.iter().find(|r| r.item_id == ORE).unwrap().clone();
        let done = db
            .bazaar_buy(B, A, buy_req(&listing, 3))
            .await
            .unwrap()
            .unwrap();
        let plan = done.buy.unwrap();
        assert_eq!((plan.total, plan.tax), (120, 6));
        assert_eq!(gil(&db, A).await, 100 + 114);
        assert_eq!(gil(&db, B).await, 5000 - 120);
        let b_ore: i32 = pkg(&db, B, 0)
            .await
            .iter()
            .filter(|r| r.item_id == ORE)
            .map(|r| r.quantity)
            .sum();
        assert_eq!(b_ore, 3);
        // the rest of the listing keeps its price
        let left = pkg(&db, A, 7)
            .await
            .into_iter()
            .find(|r| r.item_id == ORE)
            .unwrap();
        assert_eq!((left.quantity, left.tag.bazaar_price), (2, 40));

        // Totals: items unchanged, gil short by exactly the tax.
        let after = totals(&db, &[A, B], ORE).await;
        assert_eq!(after.0, before.0);
        assert_eq!(after.1, before.1 - 6);

        // Take the helm down: back in the bag with no price, bazaar packed.
        let helm = pkg(&db, A, 7)
            .await
            .into_iter()
            .find(|r| r.item_id == HELM)
            .unwrap();
        db.bazaar_unlist(A, helm.unique_id, helm.slot)
            .await
            .unwrap()
            .unwrap();
        let bag = pkg(&db, A, 0).await;
        let baz = pkg(&db, A, 7).await;
        assert!(
            bag.iter()
                .any(|r| r.item_id == HELM && r.tag.bazaar_mode == 0)
        );
        assert!(packed(&bag) && packed(&baz));
        assert_eq!(baz.len(), 1);
        // No dealing row is left on a row outside the bazaar.
        assert!(dealing_rows(&db).await.iter().all(|(_, p)| *p == 7));

        // Log lines: one gil line each for buy, sale and tax.
        let reasons: Vec<String> = db
            .conn_for_test()
            .call_db(move |c| {
                let mut s = c.prepare(
                    "SELECT CONCAT(reason, ':', delta) FROM log_gil \
                     WHERE characterId IN (:a, :b) ORDER BY id",
                )?;
                s.query_map(named_params! { ":a": A, ":b": B }, |r| {
                    r.get::<_, String>(0)
                })?
                .collect::<common::sql::Result<Vec<_>>>()
            })
            .await
            .unwrap();
        assert_eq!(
            reasons,
            vec!["bazaar buy:-120", "bazaar sale:120", "bazaar tax:-6"]
        );
    }

    #[tokio::test]
    async fn buying_the_last_of_a_listing_clears_its_price_and_packs() {
        let db = open().await;
        db.add_harvest_item(A, ORE, 4, 1).await.unwrap();
        db.add_harvest_item(A, HELM, 1, 1).await.unwrap();
        give_gil(&db, B, 5000).await;
        let ore = pkg(&db, A, 0)
            .await
            .into_iter()
            .find(|r| r.item_id == ORE)
            .unwrap();
        list(&db, A, &ore, MODE_SET, 4, 200).await.unwrap();
        let helm = pkg(&db, A, 0)
            .await
            .into_iter()
            .find(|r| r.item_id == HELM)
            .unwrap();
        list(&db, A, &helm, MODE_SINGLE, 1, 50).await.unwrap();
        let set = pkg(&db, A, 7)
            .await
            .into_iter()
            .find(|r| r.item_id == ORE)
            .unwrap();
        db.bazaar_buy(B, A, buy_req(&set, 4))
            .await
            .unwrap()
            .unwrap();
        let baz = pkg(&db, A, 7).await;
        assert_eq!(baz.len(), 1);
        assert!(packed(&baz));
        let b = pkg(&db, B, 0).await;
        assert!(
            b.iter()
                .any(|r| r.item_id == ORE && r.quantity == 4 && r.tag.bazaar_mode == 0)
        );
        assert!(dealing_rows(&db).await.iter().all(|(_, p)| *p == 7));
        // A had no gil row: the sale made one.
        assert_eq!(gil(&db, A).await, 190);
    }

    #[tokio::test]
    async fn refusals_change_nothing() {
        let db = open().await;
        db.add_harvest_item(A, ORE, 4, 1).await.unwrap();
        db.add_harvest_item(A, RING, 1, 1).await.unwrap();
        db.add_harvest_item(B, RING, 1, 1).await.unwrap();
        give_gil(&db, B, 100).await;
        let ore = pkg(&db, A, 0)
            .await
            .into_iter()
            .find(|r| r.item_id == ORE)
            .unwrap();
        list(&db, A, &ore, MODE_SET, 4, 200).await.unwrap();
        let ring = pkg(&db, A, 0)
            .await
            .into_iter()
            .find(|r| r.item_id == RING)
            .unwrap();
        list(&db, A, &ring, MODE_SINGLE, 1, 10).await.unwrap();
        let snapshot = (
            pkg(&db, A, 7).await.len(),
            gil(&db, B).await,
            pkg(&db, B, 0).await.len(),
        );
        let set = pkg(&db, A, 7)
            .await
            .into_iter()
            .find(|r| r.item_id == ORE)
            .unwrap();
        let ring_l = pkg(&db, A, 7)
            .await
            .into_iter()
            .find(|r| r.item_id == RING)
            .unwrap();
        // not enough gil
        assert_eq!(
            db.bazaar_buy(B, A, buy_req(&set, 4))
                .await
                .unwrap()
                .unwrap_err(),
            BazaarRefusal::NotEnoughGil
        );
        // B already holds the Unique ring
        assert_eq!(
            db.bazaar_buy(B, A, buy_req(&ring_l, 1))
                .await
                .unwrap()
                .unwrap_err(),
            BazaarRefusal::Unique
        );
        // from yourself
        assert_eq!(
            db.bazaar_buy(A, A, buy_req(&set, 4))
                .await
                .unwrap()
                .unwrap_err(),
            BazaarRefusal::OwnBazaar
        );
        assert_eq!(
            (
                pkg(&db, A, 7).await.len(),
                gil(&db, B).await,
                pkg(&db, B, 0).await.len()
            ),
            snapshot
        );
    }

    /// Equip and list racing on two connections: either the helm is
    /// listed and nothing of A's gear points at it (the equip refused), or
    /// it stayed in the bag (the listing refused or the equip won).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn equip_and_list_racing_never_leave_a_listed_item_equipped() {
        let (db, url) = open_url().await;
        let db2 = Database::open(&url).await.expect("second connection");
        for _ in 0..15 {
            db.add_harvest_item(A, HELM, 1, 1).await.unwrap();
            let helm = pkg(&db, A, 0)
                .await
                .into_iter()
                .find(|r| r.item_id == HELM)
                .unwrap();
            let (listed, equipped) = tokio::join!(
                db.bazaar_list(
                    A,
                    ListRequest {
                        server_item_id: helm.unique_id,
                        slot: helm.slot,
                        mode: MODE_SINGLE,
                        quantity: 1,
                        price: 10,
                    },
                ),
                db2.equip_item(A, 8, 8, helm.unique_id, false),
            );
            let listed = matches!(listed, Ok(Ok(_)));
            let links = db.classes_equipping_item(A, helm.unique_id).await.unwrap();
            let in_bazaar = pkg(&db, A, 7)
                .await
                .iter()
                .any(|r| r.unique_id == helm.unique_id);
            assert_eq!(listed, in_bazaar);
            if listed {
                assert!(links.is_empty(), "a listed helm is equipped: {equipped:?}");
            } else {
                assert!(
                    pkg(&db, A, 0)
                        .await
                        .iter()
                        .any(|r| r.unique_id == helm.unique_id)
                );
            }
            exec(
                &db,
                format!("DELETE FROM characters_inventory_equipment WHERE characterId = {A}"),
            )
            .await;
            exec(
                &db,
                format!(
                    "DELETE FROM server_items_dealing WHERE id = {}",
                    helm.unique_id
                ),
            )
            .await;
            exec(
                &db,
                format!(
                    "DELETE FROM characters_inventory WHERE serverItemId = {}",
                    helm.unique_id
                ),
            )
            .await;
        }
    }

    /// A seller whose gil plus the net fits under the cap but plus the
    /// total doesn't is refused cleanly (SellerGilCap), not by a failed
    /// write; one more gil of room and the sale goes through.
    #[tokio::test]
    async fn a_seller_near_the_gil_cap_is_refused_before_any_write() {
        const CAP: i64 = 999_999_999;
        for (room, sells) in [(97, false), (100, true)] {
            let db = open().await;
            db.add_harvest_item(A, HELM, 1, 1).await.unwrap();
            // Total 100, tax 5, net 95: gil + net fits, gil + total doesn't
            // when room is 97.
            give_gil(&db, A, CAP - room).await;
            give_gil(&db, B, 1000).await;
            let helm = pkg(&db, A, 0).await[0].clone();
            list(&db, A, &helm, MODE_SINGLE, 1, 100).await.unwrap();
            let listed = pkg(&db, A, 7).await[0].clone();
            let got = db
                .bazaar_buy(B, A, buy_req(&listed, 1))
                .await
                .expect("no db error");
            if sells {
                got.unwrap();
                assert_eq!(gil(&db, A).await, CAP - room + 95);
                assert_eq!(gil(&db, B).await, 900);
            } else {
                assert_eq!(got.unwrap_err(), BazaarRefusal::SellerGilCap);
                assert_eq!(gil(&db, A).await, CAP - room);
                assert_eq!(gil(&db, B).await, 1000);
                assert_eq!(pkg(&db, A, 7).await.len(), 1);
                assert!(pkg(&db, B, 0).await.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn a_unique_item_in_the_bazaar_counts_as_held() {
        let db = open().await;
        // B lists its ring; then A's ring can't be bought by B.
        db.add_harvest_item(A, RING, 1, 1).await.unwrap();
        db.add_harvest_item(B, RING, 1, 1).await.unwrap();
        give_gil(&db, B, 100).await;
        let b_ring = pkg(&db, B, 0).await[0].clone();
        list(&db, B, &b_ring, MODE_SINGLE, 1, 10).await.unwrap();
        assert!(pkg(&db, B, 0).await.is_empty());
        let a_ring = pkg(&db, A, 0).await[0].clone();
        list(&db, A, &a_ring, MODE_SINGLE, 1, 10).await.unwrap();
        let l = pkg(&db, A, 7).await[0].clone();
        assert_eq!(
            db.bazaar_buy(B, A, buy_req(&l, 1))
                .await
                .unwrap()
                .unwrap_err(),
            BazaarRefusal::Unique
        );
    }

    #[tokio::test]
    async fn a_full_bag_refuses_a_buy_and_a_take_down() {
        let db = open().await;
        db.add_harvest_item(A, HELM, 1, 1).await.unwrap();
        give_gil(&db, B, 1000).await;
        let helm = pkg(&db, A, 0).await[0].clone();
        list(&db, A, &helm, MODE_SINGLE, 1, 10).await.unwrap();
        let bag_slots = crate::gameplay::current()
            .bag_slots
            .min(crate::inventory::CAP_NORMAL);
        for _ in 0..bag_slots {
            db.add_harvest_item(B, HELM, 1, 1).await.unwrap();
        }
        let l = pkg(&db, A, 7).await[0].clone();
        assert_eq!(
            db.bazaar_buy(B, A, buy_req(&l, 1))
                .await
                .unwrap()
                .unwrap_err(),
            BazaarRefusal::BagFull
        );
        assert_eq!(gil(&db, B).await, 1000);
        for _ in 0..bag_slots {
            db.add_harvest_item(A, HELM, 1, 1).await.unwrap();
        }
        assert_eq!(
            db.bazaar_unlist(A, l.unique_id, l.slot)
                .await
                .unwrap()
                .unwrap_err(),
            BazaarRefusal::BagFull
        );
        assert_eq!(pkg(&db, A, 7).await.len(), 1);
    }

    #[tokio::test]
    async fn a_buy_against_a_reprice_or_take_down_is_refused() {
        let db = open().await;
        db.add_harvest_item(A, ORE, 6, 1).await.unwrap();
        give_gil(&db, B, 5000).await;
        let ore = pkg(&db, A, 0).await[0].clone();
        list(&db, A, &ore, MODE_UNIT, 6, 30).await.unwrap();
        let seen = pkg(&db, A, 7).await[0].clone();
        // Re-priced to 45 after B looked.
        list(&db, A, &seen, MODE_UNIT, 6, 45).await.unwrap();
        assert_eq!(pkg(&db, A, 7).await[0].tag.bazaar_price, 45);
        assert_eq!(
            db.bazaar_buy(B, A, buy_req(&seen, 2))
                .await
                .unwrap()
                .unwrap_err(),
            BazaarRefusal::Gone
        );
        // Taken down.
        db.bazaar_unlist(A, seen.unique_id, seen.slot)
            .await
            .unwrap()
            .unwrap();
        let mut now = seen.clone();
        now.tag.bazaar_price = 45;
        assert_eq!(
            db.bazaar_buy(B, A, buy_req(&now, 2))
                .await
                .unwrap()
                .unwrap_err(),
            BazaarRefusal::Gone
        );
        assert_eq!(gil(&db, B).await, 5000);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_buyers_at_once_sell_it_once() {
        let db = std::sync::Arc::new(open().await);
        db.add_harvest_item(A, HELM, 1, 1).await.unwrap();
        give_gil(&db, B, 1000).await;
        give_gil(&db, C, 1000).await;
        let helm = pkg(&db, A, 0).await[0].clone();
        list(&db, A, &helm, MODE_SINGLE, 1, 300).await.unwrap();
        let l = pkg(&db, A, 7).await[0].clone();
        let (d1, d2) = (db.clone(), db.clone());
        let (l1, l2) = (l.clone(), l.clone());
        let (r1, r2) = tokio::join!(
            tokio::spawn(async move { d1.bazaar_buy(B, A, buy_req(&l1, 1)).await }),
            tokio::spawn(async move { d2.bazaar_buy(C, A, buy_req(&l2, 1)).await }),
        );
        let ok = [r1.unwrap().unwrap(), r2.unwrap().unwrap()]
            .iter()
            .filter(|r| r.is_ok())
            .count();
        assert_eq!(ok, 1, "exactly one buyer gets it");
        assert_eq!(gil(&db, B).await + gil(&db, C).await, 1700);
        assert_eq!(gil(&db, A).await, 285);
        let held = pkg(&db, B, 0).await.len() + pkg(&db, C, 0).await.len();
        assert_eq!(held, 1);
        assert!(pkg(&db, A, 7).await.is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn many_unit_buys_at_once_never_oversell() {
        let db = std::sync::Arc::new(open().await);
        db.add_harvest_item(A, ORE, 5, 1).await.unwrap();
        give_gil(&db, B, 10_000).await;
        give_gil(&db, C, 10_000).await;
        let ore = pkg(&db, A, 0).await[0].clone();
        list(&db, A, &ore, MODE_UNIT, 5, 20).await.unwrap();
        let l = pkg(&db, A, 7).await[0].clone();
        let mut tasks = Vec::new();
        for i in 0..6 {
            let d = db.clone();
            let l = l.clone();
            let who = if i % 2 == 0 { B } else { C };
            tasks.push(tokio::spawn(async move {
                d.bazaar_buy(who, A, buy_req(&l, 2)).await
            }));
        }
        let mut sold = 0;
        for t in tasks {
            if t.await.unwrap().unwrap().is_ok() {
                sold += 2;
            }
        }
        // 5 listed, 2 at a time: two buys go through, then 1 is left.
        assert_eq!(sold, 4);
        let left: i32 = pkg(&db, A, 7).await.iter().map(|r| r.quantity).sum();
        assert_eq!(left, 1);
        let (items, g) = totals(&db, &[A, B, C], ORE).await;
        assert_eq!(items, 5);
        // 80 gil paid, tax floor(40 * 5%) = 2 per buy.
        assert_eq!(g, 20_000 - 4);
    }

    #[tokio::test]
    async fn a_failed_commit_changes_nothing() {
        let db = open().await;
        db.add_harvest_item(A, ORE, 3, 1).await.unwrap();
        give_gil(&db, D, 1000).await;
        let ore = pkg(&db, A, 0).await[0].clone();
        list(&db, A, &ore, MODE_SET, 3, 90).await.unwrap();
        let l = pkg(&db, A, 7).await[0].clone();
        BAZAAR_FAIL_BEFORE_COMMIT.store(D, std::sync::atomic::Ordering::SeqCst);
        let r = db.bazaar_buy(D, A, buy_req(&l, 3)).await;
        BAZAAR_FAIL_BEFORE_COMMIT.store(0, std::sync::atomic::Ordering::SeqCst);
        assert!(r.is_err());
        assert_eq!(gil(&db, D).await, 1000);
        assert_eq!(pkg(&db, A, 7).await.len(), 1);
        assert!(pkg(&db, D, 0).await.is_empty());
    }

    /// A listing is out of reach of every other path that takes a client's
    /// item reference (#914): equip and item use resolve it to nothing,
    /// a discard or sale by slot removes nothing, and quest counts
    /// (`HasItem`, hand-ins) don't see it; a Unique check still does.
    #[tokio::test]
    async fn a_listing_is_out_of_reach_of_other_item_paths() {
        let db = open().await;
        db.add_harvest_item(A, ORE, 5, 1).await.unwrap();
        db.add_harvest_item(A, HELM, 1, 1).await.unwrap();
        let ore = pkg(&db, A, 0)
            .await
            .into_iter()
            .find(|r| r.item_id == ORE)
            .unwrap();
        list(&db, A, &ore, MODE_UNIT, 2, 10).await.unwrap();
        let helm = pkg(&db, A, 0)
            .await
            .into_iter()
            .find(|r| r.item_id == HELM)
            .unwrap();
        list(&db, A, &helm, MODE_SINGLE, 1, 10).await.unwrap();
        let listed = pkg(&db, A, 7).await;
        assert_eq!(listed.len(), 2);
        // Equip / item use: the client's reference {itemPackage = 7, slot}.
        for r in &listed {
            assert_eq!(
                db.resolve_bag_slot_item_id(A, 7, r.slot).await.unwrap(),
                None
            );
        }
        // Discard / sale by slot from bag 7: nothing removed.
        let registry = crate::runtime::actor_registry::ActorRegistry::new();
        for r in &listed {
            let n = crate::runtime::quest_apply::apply_remove_item_at_slot(
                A,
                7,
                r.slot,
                None,
                Some(r.unique_id),
                &registry,
                None,
                &db,
            )
            .await;
            assert_eq!(n, 0);
        }
        assert_eq!(pkg(&db, A, 7).await.len(), 2);
        // Quest counts: the 3 ore left in the bag, no helm.
        let totals = db.item_totals(A).await.unwrap();
        assert_eq!(
            totals.iter().find(|(id, _)| *id == ORE).map(|t| t.1),
            Some(3)
        );
        assert!(!totals.iter().any(|(id, _)| *id == HELM));
        assert!(db.item_slots(A).await.unwrap().iter().all(|s| s.0 != 7));
        // Held, for a Unique check.
        let mut held = db.listed_item_ids(A).await.unwrap();
        held.sort_unstable();
        assert_eq!(held, vec![ORE, HELM]);
    }

    /// Wanted listings (#914 stage 2).
    mod wanted {
        include!("database_bazaar_wanted_tests.rs");
    }

    #[tokio::test]
    async fn a_relog_brings_listings_back_from_bag_7() {
        let db = open().await;
        db.add_harvest_item(A, ORE, 3, 1).await.unwrap();
        let ore = pkg(&db, A, 0).await[0].clone();
        list(&db, A, &ore, MODE_SET, 3, 90).await.unwrap();
        // The login load reads the bazaar from package 7.
        let rows = db.get_item_package(A, 7).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (rows[0].tag.bazaar_mode, rows[0].tag.bazaar_price),
            (MODE_SET, 90)
        );
        assert!(db.bazaar_is_selling(A).await.unwrap());
        assert!(!db.bazaar_is_selling(B).await.unwrap());
    }
}
