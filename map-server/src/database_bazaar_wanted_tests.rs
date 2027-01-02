// Wanted listings in the database (#914 stage 2). Included into a child of
// `database::bazaar::tests`, for its helpers.

use super::*;
use crate::bazaar_wanted::{
    FillRequest, GIL_HOLD, GIL_PAYOUT, GIL_RELEASE, MODE_WANTED, SeekRequest, SeekReward, WIRE_BASE,
    is_wire_id,
};

/// Stacks to 99.
const FLAX: u32 = 90_948_010;
/// Only the failed-fill test uses E: the commit hook is global.
const E: u32 = 948_005;

async fn open_w() -> Database {
    let db = open().await;
    exec(
        &db,
        format!(
            "INSERT INTO gamedata_items (catalogID, maxStack, isRare, isExclusive) VALUES \
             ({FLAX}, 99, 0, 0)"
        ),
    )
    .await;
    db
}

async fn first(db: &Database, owner: u32, p: u16, item_id: u32) -> InventoryItem {
    pkg(db, owner, p)
        .await
        .into_iter()
        .find(|r| r.item_id == item_id)
        .unwrap_or_else(|| panic!("{owner} has no {item_id} in {p}"))
}

async fn wire(db: &Database, owner: u32) -> Vec<InventoryItem> {
    db.bazaar_wire_rows(owner).await.expect("wire rows")
}

/// Gil held in `owner`'s open wanted listings.
async fn held(db: &Database, owner: u32) -> i64 {
    db.conn_for_test()
        .call_db(move |c| {
            c.query_row(
                "SELECT COALESCE(SUM(rewardGil), 0) FROM characters_bazaar_wanted \
                 WHERE characterId = :o",
                named_params! { ":o": owner },
                |r| r.get::<_, i64>(0),
            )
        })
        .await
        .unwrap()
}

/// Carried plus held gil of `owners`.
async fn all_gil(db: &Database, owners: &[u32]) -> i64 {
    let mut g = 0;
    for &o in owners {
        g += gil(db, o).await + held(db, o).await;
    }
    g
}

async fn gil_log(db: &Database, owner: u32) -> Vec<String> {
    db.conn_for_test()
        .call_db(move |c| {
            let mut s = c.prepare(
                "SELECT CONCAT(reason, ':', delta) FROM log_gil WHERE characterId = :o ORDER BY id",
            )?;
            s.query_map(named_params! { ":o": owner }, |r| r.get::<_, String>(0))?
                .collect::<common::sql::Result<Vec<_>>>()
        })
        .await
        .unwrap()
}

async fn seek_gil(db: &Database, owner: u32, want: &InventoryItem, q: i32, g: i64) -> Outcome {
    db.bazaar_seek(
        owner,
        SeekRequest {
            wanted_sid: want.unique_id,
            wanted_slot: want.slot,
            quantity: q,
            reward: SeekReward::Gil(g),
        },
    )
    .await
    .expect("db")
}

async fn seek_item(
    db: &Database,
    owner: u32,
    want: &InventoryItem,
    q: i32,
    reward: &InventoryItem,
    n: i32,
) -> Outcome {
    db.bazaar_seek(
        owner,
        SeekRequest {
            wanted_sid: want.unique_id,
            wanted_slot: want.slot,
            quantity: q,
            reward: SeekReward::Item {
                sid: reward.unique_id,
                slot: reward.slot,
                quantity: n,
            },
        },
    )
    .await
    .expect("db")
}

/// The reward rows of `rows` (they carry a pointer).
fn rewards(rows: &[InventoryItem]) -> Vec<InventoryItem> {
    rows.iter()
        .filter(|r| r.tag.bazaar_attached != 0)
        .cloned()
        .collect()
}

/// The wanted row a reward points at.
fn target<'a>(rows: &'a [InventoryItem], reward: &InventoryItem) -> &'a InventoryItem {
    let slot = (reward.tag.bazaar_attached & 0xFFFF) as u16;
    assert_eq!(reward.tag.bazaar_attached >> 16, 7);
    rows.iter()
        .find(|r| r.slot == slot)
        .expect("the pointer names a row")
}

/// Every row has its own slot 0..n, at most 10, and every reward points
/// at a wanted row.
fn well_formed(rows: &[InventoryItem]) {
    assert!(packed(rows), "{rows:?}");
    assert!(rows.len() <= 10);
    for r in rewards(rows) {
        assert!(target(rows, &r).tag.bazaar_wanted, "{rows:?}");
    }
}

async fn fill(
    db: &Database,
    filler: u32,
    asker: u32,
    reward: &InventoryItem,
    give: &InventoryItem,
    q: i32,
) -> Outcome {
    db.bazaar_fill(
        filler,
        asker,
        FillRequest {
            listing: reward.tag.bazaar_listing,
            reward_sid: reward.unique_id,
            reward_slot: reward.slot,
            give_slot: give.slot,
            quantity: q,
        },
    )
    .await
    .expect("db")
}

/// List real + wanted + real, take the first down, sell the last: every
/// listing still shows, points at its own row and pays its own item.
#[tokio::test]
async fn real_wanted_real_keep_their_own_rows_through_a_take_down_and_a_sale() {
    let db = open_w().await;
    db.add_harvest_item(A, ORE, 5, 1).await.unwrap();
    db.add_harvest_item(A, HELM, 1, 1).await.unwrap();
    db.add_harvest_item(A, FLAX, 1, 1).await.unwrap();
    give_gil(&db, A, 1000).await;
    give_gil(&db, B, 1000).await;
    db.add_harvest_item(C, FLAX, 3, 1).await.unwrap();

    let ore = first(&db, A, 0, ORE).await;
    list(&db, A, &ore, MODE_SET, 5, 100).await.unwrap();
    let flax = first(&db, A, 0, FLAX).await;
    seek_gil(&db, A, &flax, 3, 200).await.unwrap();
    let helm = first(&db, A, 0, HELM).await;
    list(&db, A, &helm, MODE_SINGLE, 1, 50).await.unwrap();

    // ore 0, helm 1 (real), gil 2 -> flax 3 (wire)
    let rows = wire(&db, A).await;
    well_formed(&rows);
    let ids: Vec<u32> = rows.iter().map(|r| r.item_id).collect();
    assert_eq!(ids, vec![ORE, HELM, GIL_ITEM_ID, FLAX]);
    assert_eq!(target(&rows, &rows[2]).item_id, FLAX);
    assert!(is_wire_id(rows[2].unique_id) && is_wire_id(rows[3].unique_id));
    assert_eq!((rows[2].quantity, rows[3].quantity), (200, 3));
    // The Flax pointed at stays in A's bag; only the gil left.
    assert_eq!(first(&db, A, 0, FLAX).await.quantity, 1);
    assert_eq!(gil(&db, A).await, 800);

    // Take the first down.
    let ore_l = rows[0].clone();
    db.bazaar_unlist(A, ore_l.unique_id, ore_l.slot)
        .await
        .unwrap()
        .unwrap();
    let rows = wire(&db, A).await;
    well_formed(&rows);
    let ids: Vec<u32> = rows.iter().map(|r| r.item_id).collect();
    assert_eq!(ids, vec![HELM, GIL_ITEM_ID, FLAX]);
    assert_eq!(rows[1].tag.bazaar_attached, (7 << 16) | 2);

    // Sell the last real listing.
    let helm_l = rows[0].clone();
    db.bazaar_buy(B, A, buy_req(&helm_l, 1))
        .await
        .unwrap()
        .unwrap();
    assert!(pkg(&db, B, 0).await.iter().any(|r| r.item_id == HELM));
    let rows = wire(&db, A).await;
    well_formed(&rows);
    let ids: Vec<u32> = rows.iter().map(|r| r.item_id).collect();
    assert_eq!(ids, vec![GIL_ITEM_ID, FLAX]);

    // Fill the wanted listing as it is now shown.
    let reward = rows[0].clone();
    let give = first(&db, C, 0, FLAX).await;
    let done = fill(&db, C, A, &reward, &give, 3).await.unwrap();
    assert_eq!(done.fill.unwrap().listing.reward_gil, 200);
    assert_eq!(gil(&db, C).await, 200, "no charge on a fill");
    assert_eq!(first(&db, A, 0, FLAX).await.quantity, 4);
    assert!(pkg(&db, C, 0).await.is_empty());
    assert!(wire(&db, A).await.is_empty());
    assert!(!db.bazaar_is_selling(A).await.unwrap());
}

/// Carried plus held gil stays the same through a hold, a release and a
/// payout, and each has its own log reason.
#[tokio::test]
async fn gil_adds_up_while_a_listing_is_open() {
    let db = open_w().await;
    db.add_harvest_item(A, FLAX, 1, 1).await.unwrap();
    db.add_harvest_item(B, FLAX, 5, 1).await.unwrap();
    give_gil(&db, A, 1000).await;
    let owners = [A, B];
    let start = all_gil(&db, &owners).await;

    let flax = first(&db, A, 0, FLAX).await;
    seek_gil(&db, A, &flax, 2, 300).await.unwrap();
    assert_eq!((gil(&db, A).await, held(&db, A).await), (700, 300));
    assert_eq!(all_gil(&db, &owners).await, start);

    let r = rewards(&wire(&db, A).await)[0].clone();
    db.bazaar_unlist(A, r.unique_id, r.slot)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((gil(&db, A).await, held(&db, A).await), (1000, 0));
    assert_eq!(all_gil(&db, &owners).await, start);

    seek_gil(&db, A, &flax, 2, 450).await.unwrap();
    assert_eq!(all_gil(&db, &owners).await, start);
    let r = rewards(&wire(&db, A).await)[0].clone();
    let give = first(&db, B, 0, FLAX).await;
    fill(&db, B, A, &r, &give, 2).await.unwrap();
    assert_eq!((gil(&db, A).await, held(&db, A).await), (550, 0));
    assert_eq!(gil(&db, B).await, 450);
    assert_eq!(all_gil(&db, &owners).await, start);

    assert_eq!(
        gil_log(&db, A).await,
        vec![
            format!("{GIL_HOLD}:-300"),
            format!("{GIL_RELEASE}:300"),
            format!("{GIL_HOLD}:-450"),
        ]
    );
    assert_eq!(gil_log(&db, B).await, vec![format!("{GIL_PAYOUT}:450")]);
}

/// An item reward waits in bag 7 as a real row and changes hands on a
/// fill; part of a stack splits off and comes back on a take-down.
#[tokio::test]
async fn an_item_reward_is_held_in_bag_7_until_filled_or_taken_down() {
    let db = open_w().await;
    db.add_harvest_item(A, FLAX, 1, 1).await.unwrap();
    db.add_harvest_item(A, HELM, 1, 1).await.unwrap();
    db.add_harvest_item(A, ORE, 6, 1).await.unwrap();
    db.add_harvest_item(B, FLAX, 2, 1).await.unwrap();
    let before_ore = totals(&db, &[A, B], ORE).await.0;

    // The helm for 2 Flax; 4 of the ore for 1 Flax.
    let flax = first(&db, A, 0, FLAX).await;
    let helm = first(&db, A, 0, HELM).await;
    seek_item(&db, A, &flax, 2, &helm, 1).await.unwrap();
    let flax = first(&db, A, 0, FLAX).await;
    let ore = first(&db, A, 0, ORE).await;
    seek_item(&db, A, &flax, 1, &ore, 4).await.unwrap();
    assert_eq!(first(&db, A, 0, ORE).await.quantity, 2);

    let rows = wire(&db, A).await;
    well_formed(&rows);
    // helm 0, ore 1 (real, kind 20), flax 2, flax 3 (wire)
    let ids: Vec<u32> = rows.iter().map(|r| r.item_id).collect();
    assert_eq!(ids, vec![HELM, ORE, FLAX, FLAX]);
    assert!(rows[..2].iter().all(|r| r.tag.bazaar_mode == MODE_WANTED));
    assert_eq!(target(&rows, &rows[0]).quantity, 2);
    assert_eq!(target(&rows, &rows[1]).quantity, 1);
    // Held, for a Unique check: the rewards are still A's.
    let mut listed = db.listed_item_ids(A).await.unwrap();
    listed.sort_unstable();
    assert_eq!(listed, vec![ORE, HELM]);

    // B fills the helm listing.
    let give = first(&db, B, 0, FLAX).await;
    let done = fill(&db, B, A, &rows[0], &give, 2).await.unwrap();
    assert_eq!(done.fill.unwrap().reward_item, Some((HELM, 1)));
    let b = pkg(&db, B, 0).await;
    assert!(
        b.iter()
            .any(|r| r.item_id == HELM && r.tag.bazaar_mode == 0)
    );
    assert!(!b.iter().any(|r| r.item_id == FLAX));
    assert_eq!(first(&db, A, 0, FLAX).await.quantity, 3);
    // No dealing row outside bag 7.
    assert!(dealing_rows(&db).await.iter().all(|(_, p)| *p == 7));

    // A takes the ore listing down: the 4 top the 2 back up.
    let rows = wire(&db, A).await;
    well_formed(&rows);
    assert_eq!(rows.len(), 2);
    db.bazaar_unlist(A, rows[0].unique_id, rows[0].slot)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first(&db, A, 0, ORE).await.quantity, 6);
    assert!(wire(&db, A).await.is_empty());
    assert_eq!(totals(&db, &[A, B], ORE).await.0, before_ore);
    assert!(dealing_rows(&db).await.is_empty());
}

#[tokio::test]
async fn wanted_refusals_change_nothing() {
    let db = open_w().await;
    db.add_harvest_item(A, FLAX, 1, 1).await.unwrap();
    db.add_harvest_item(B, FLAX, 5, 2).await.unwrap();
    db.add_harvest_item(A, RING, 1, 1).await.unwrap();
    give_gil(&db, A, 1000).await;
    let flax = first(&db, A, 0, FLAX).await;
    seek_gil(&db, A, &flax, 2, 500).await.unwrap();
    let r = rewards(&wire(&db, A).await)[0].clone();
    async fn snapshot(db: &Database) -> (usize, i64, i64, i32, i64, usize) {
        (
            pkg(db, A, 0).await.len(),
            gil(db, A).await,
            held(db, A).await,
            pkg(db, B, 0).await[0].quantity,
            gil(db, B).await,
            wire(db, A).await.len(),
        )
    }
    let before = snapshot(&db).await;

    // B's Flax is another quality (2).
    let give = first(&db, B, 0, FLAX).await;
    assert_eq!(
        fill(&db, B, A, &r, &give, 2).await.unwrap_err(),
        BazaarRefusal::NotWanted
    );
    // A count other than the one shown.
    assert_eq!(
        fill(&db, B, A, &r, &give, 3).await.unwrap_err(),
        BazaarRefusal::Gone
    );
    // Your own listing.
    let mine = first(&db, A, 0, FLAX).await;
    assert_eq!(
        fill(&db, A, A, &r, &mine, 2).await.unwrap_err(),
        BazaarRefusal::OwnBazaar
    );
    // A Unique item can't be sought.
    let ring = first(&db, A, 0, RING).await;
    assert_eq!(
        seek_gil(&db, A, &ring, 1, 10).await.unwrap_err(),
        BazaarRefusal::UniqueWanted
    );
    // More gil than A carries.
    assert_eq!(
        seek_gil(&db, A, &mine, 1, 501).await.unwrap_err(),
        BazaarRefusal::NotEnoughGil
    );
    assert_eq!(snapshot(&db).await, before);

    // Take-down past the gil cap: refused, nothing lost or clipped.
    exec(
        &db,
        format!(
            "UPDATE server_items SET quantity = 999999800 WHERE itemId = {GIL_ITEM_ID} \
             AND id IN (SELECT serverItemId FROM characters_inventory WHERE characterId = {A})"
        ),
    )
    .await;
    assert_eq!(
        db.bazaar_unlist(A, r.unique_id, r.slot)
            .await
            .unwrap()
            .unwrap_err(),
        BazaarRefusal::TakeDownGilCap
    );
    assert_eq!((gil(&db, A).await, held(&db, A).await), (999_999_800, 500));
    assert_eq!(wire(&db, A).await.len(), 2);
}

/// Wire-only rows count toward the 10 rows of bag 7, for wanted and sale
/// listings alike.
#[tokio::test]
async fn wire_rows_count_toward_a_full_bazaar() {
    let db = open_w().await;
    db.add_harvest_item(A, FLAX, 1, 1).await.unwrap();
    db.add_harvest_item(A, ORE, 10, 1).await.unwrap();
    give_gil(&db, A, 1000).await;
    let flax = first(&db, A, 0, FLAX).await;
    for _ in 0..4 {
        seek_gil(&db, A, &flax, 1, 10).await.unwrap();
    }
    // 8 rows: one sale listing fits, then no more of either.
    let ore = first(&db, A, 0, ORE).await;
    list(&db, A, &ore, MODE_UNIT, 1, 5).await.unwrap();
    assert_eq!(wire(&db, A).await.len(), 9);
    assert_eq!(
        seek_gil(&db, A, &flax, 1, 10).await.unwrap_err(),
        BazaarRefusal::BazaarFull
    );
    let rows = wire(&db, A).await;
    well_formed(&rows);
    assert_eq!(rows.len(), 9);
    let ore = first(&db, A, 0, ORE).await;
    list(&db, A, &ore, MODE_UNIT, 1, 5).await.unwrap();
    let ore = first(&db, A, 0, ORE).await;
    assert_eq!(
        list(&db, A, &ore, MODE_UNIT, 1, 5).await.unwrap_err(),
        BazaarRefusal::BazaarFull
    );
    well_formed(&wire(&db, A).await);
}

/// No item path turns a wire-only row into something real: there is no
/// row to find, and the sale paths refuse the ids.
#[tokio::test]
async fn wire_rows_are_out_of_reach_of_every_item_path() {
    let db = open_w().await;
    db.add_harvest_item(A, FLAX, 1, 1).await.unwrap();
    db.add_harvest_item(A, HELM, 1, 1).await.unwrap();
    give_gil(&db, A, 1000).await;
    give_gil(&db, B, 1000).await;
    let flax = first(&db, A, 0, FLAX).await;
    seek_gil(&db, A, &flax, 3, 100).await.unwrap();
    let rows = wire(&db, A).await;
    assert_eq!(rows.len(), 2);
    async fn inventory_rows(db: &Database) -> (i64, i64) {
        db.conn_for_test()
            .call_db(|c| {
                c.query_row(
                    "SELECT COUNT(*), COALESCE(MAX(id), 0) FROM server_items",
                    named_params! {},
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
                )
            })
            .await
            .unwrap()
    }
    let (count, max) = inventory_rows(&db).await;
    assert!((max as u64) < WIRE_BASE);

    let registry = crate::runtime::actor_registry::ActorRegistry::new();
    for r in &rows {
        assert!(is_wire_id(r.unique_id));
        // Equip / use by {itemPackage = 7, slot}.
        assert_eq!(
            db.resolve_bag_slot_item_id(A, 7, r.slot).await.unwrap(),
            None
        );
        // Discard / NPC sale by slot and id.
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
        // Listed for sale, bought, or taken down as a sale listing.
        assert!(list(&db, A, r, MODE_SINGLE, 1, 10).await.is_err());
        assert!(
            db.bazaar_buy(B, A, buy_req(r, r.quantity.max(1)))
                .await
                .unwrap()
                .is_err()
        );
    }
    // Quest counts and Unique checks see only real rows.
    let t = db.item_totals(A).await.unwrap();
    assert_eq!(t.iter().find(|(id, _)| *id == FLAX).map(|t| t.1), Some(1));
    assert!(db.listed_item_ids(A).await.unwrap().is_empty());
    assert_eq!(inventory_rows(&db).await, (count, max));
    assert_eq!(gil(&db, B).await, 1000);
    // Only the listing's own take-down moves it.
    assert_eq!(held(&db, A).await, 100);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_fillers_at_once_fill_it_once() {
    let db = std::sync::Arc::new(open_w().await);
    db.add_harvest_item(A, FLAX, 1, 1).await.unwrap();
    db.add_harvest_item(B, FLAX, 2, 1).await.unwrap();
    db.add_harvest_item(C, FLAX, 2, 1).await.unwrap();
    give_gil(&db, A, 1000).await;
    let flax = first(&db, A, 0, FLAX).await;
    seek_gil(&db, A, &flax, 2, 600).await.unwrap();
    let r = rewards(&wire(&db, A).await)[0].clone();
    let (gb, gc) = (first(&db, B, 0, FLAX).await, first(&db, C, 0, FLAX).await);
    let (d1, d2) = (db.clone(), db.clone());
    let (r1, r2) = (r.clone(), r.clone());
    let (o1, o2) = tokio::join!(
        tokio::spawn(async move { fill(&d1, B, A, &r1, &gb, 2).await }),
        tokio::spawn(async move { fill(&d2, C, A, &r2, &gc, 2).await }),
    );
    let ok = [o1.unwrap(), o2.unwrap()]
        .iter()
        .filter(|o| o.is_ok())
        .count();
    assert_eq!(ok, 1);
    assert_eq!(gil(&db, B).await + gil(&db, C).await, 600);
    assert_eq!(first(&db, A, 0, FLAX).await.quantity, 3);
    assert_eq!(all_gil(&db, &[A, B, C]).await, 1000);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fill_and_a_take_down_at_once_do_one_of_them() {
    let db = std::sync::Arc::new(open_w().await);
    db.add_harvest_item(A, FLAX, 1, 1).await.unwrap();
    db.add_harvest_item(B, FLAX, 2, 1).await.unwrap();
    give_gil(&db, A, 1000).await;
    let flax = first(&db, A, 0, FLAX).await;
    seek_gil(&db, A, &flax, 2, 600).await.unwrap();
    let r = rewards(&wire(&db, A).await)[0].clone();
    let give = first(&db, B, 0, FLAX).await;
    let (d1, d2) = (db.clone(), db.clone());
    let (r1, r2) = (r.clone(), r.clone());
    let (o1, o2) = tokio::join!(
        tokio::spawn(async move { fill(&d1, B, A, &r1, &give, 2).await }),
        tokio::spawn(async move { d2.bazaar_unlist(A, r2.unique_id, r2.slot).await.unwrap() }),
    );
    let (filled, down) = (o1.unwrap().is_ok(), o2.unwrap().is_ok());
    assert!(filled ^ down, "exactly one: filled {filled}, down {down}");
    assert_eq!(all_gil(&db, &[A, B]).await, 1000);
    assert_eq!(held(&db, A).await, 0);
    let a_flax = first(&db, A, 0, FLAX).await.quantity;
    assert_eq!(a_flax, if filled { 3 } else { 1 });
}

#[tokio::test]
async fn a_failed_fill_commit_changes_nothing() {
    let db = open_w().await;
    db.add_harvest_item(A, FLAX, 1, 1).await.unwrap();
    db.add_harvest_item(E, FLAX, 2, 1).await.unwrap();
    give_gil(&db, A, 1000).await;
    let flax = first(&db, A, 0, FLAX).await;
    seek_gil(&db, A, &flax, 2, 300).await.unwrap();
    let r = rewards(&wire(&db, A).await)[0].clone();
    let give = first(&db, E, 0, FLAX).await;
    BAZAAR_FAIL_BEFORE_COMMIT.store(E, std::sync::atomic::Ordering::SeqCst);
    let out = db
        .bazaar_fill(
            E,
            A,
            FillRequest {
                listing: r.tag.bazaar_listing,
                reward_sid: r.unique_id,
                reward_slot: r.slot,
                give_slot: give.slot,
                quantity: 2,
            },
        )
        .await;
    BAZAAR_FAIL_BEFORE_COMMIT.store(0, std::sync::atomic::Ordering::SeqCst);
    assert!(out.is_err());
    assert_eq!(first(&db, E, 0, FLAX).await.quantity, 2);
    assert_eq!(gil(&db, E).await, 0);
    assert_eq!(held(&db, A).await, 300);
    assert_eq!(wire(&db, A).await.len(), 2);
}

/// After a relog (or a zone change) the wanted rows are sent again, and
/// the seller flag is on for a bazaar with only a wanted listing.
#[tokio::test]
async fn a_relog_sends_the_wanted_rows_again() {
    let db = open_w().await;
    db.add_harvest_item(A, FLAX, 1, 1).await.unwrap();
    give_gil(&db, A, 100).await;
    let flax = first(&db, A, 0, FLAX).await;
    seek_gil(&db, A, &flax, 1, 40).await.unwrap();
    assert!(pkg(&db, A, 7).await.is_empty(), "no real row");
    let rows = wire(&db, A).await;
    assert_eq!(rows.len(), 2);
    well_formed(&rows);
    assert!(db.bazaar_is_selling(A).await.unwrap());
}

/// A filler is never given less than they were shown. The asker takes a
/// 99-stack listing down, cuts the stack to 1 and lists the same row again
/// for the same item and count, in the same slot: the filler's window
/// still says 99, so their fill is refused with nothing moved.
#[tokio::test]
async fn a_relisted_reward_is_not_the_listing_the_filler_was_shown() {
    let db = open_w().await;
    db.add_harvest_item(A, HELM, 1, 1).await.unwrap();
    db.add_harvest_item(A, FLAX, 99, 1).await.unwrap();
    db.add_harvest_item(B, HELM, 1, 1).await.unwrap();

    let helm = first(&db, A, 0, HELM).await;
    let flax = first(&db, A, 0, FLAX).await;
    seek_item(&db, A, &helm, 1, &flax, 99).await.unwrap();
    // What B's window shows.
    let shown = rewards(&wire(&db, A).await)[0].clone();
    assert_eq!((shown.item_id, shown.quantity), (FLAX, 99));
    assert_ne!(shown.tag.bazaar_listing, 0);

    db.bazaar_unlist(A, shown.unique_id, shown.slot)
        .await
        .unwrap()
        .unwrap();
    let flax = first(&db, A, 0, FLAX).await;
    assert_eq!(flax.unique_id, shown.unique_id, "the stack keeps its row");
    exec(
        &db,
        format!(
            "UPDATE server_items SET quantity = 1 WHERE id = {}",
            flax.unique_id
        ),
    )
    .await;
    let flax = first(&db, A, 0, FLAX).await;
    seek_item(&db, A, &helm, 1, &flax, 1).await.unwrap();
    let now = rewards(&wire(&db, A).await)[0].clone();
    assert_eq!(
        (now.unique_id, now.slot, now.quantity),
        (shown.unique_id, shown.slot, 1),
        "the same row, in the same slot"
    );

    let give = first(&db, B, 0, HELM).await;
    assert_eq!(
        fill(&db, B, A, &shown, &give, 1).await.unwrap_err(),
        BazaarRefusal::Gone
    );
    assert!(pkg(&db, B, 0).await.iter().any(|r| r.item_id == HELM));
    assert!(!pkg(&db, B, 0).await.iter().any(|r| r.item_id == FLAX));
    assert_eq!(first(&db, A, 7, FLAX).await.quantity, 1);
    assert_eq!(first(&db, A, 0, HELM).await.quantity, 1);

    // Sent the new listing, B can fill it.
    fill(&db, B, A, &now, &give, 1).await.unwrap();
    assert_eq!(first(&db, B, 0, FLAX).await.quantity, 1);
}

/// Offered and sought can't be the same kind of item: another quality of
/// it is refused too, and nothing moves.
#[tokio::test]
async fn a_seek_offering_the_sought_item_is_refused() {
    let db = open_w().await;
    db.add_harvest_item(A, FLAX, 5, 1).await.unwrap();
    db.add_harvest_item(A, FLAX, 3, 2).await.unwrap();
    let bag = pkg(&db, A, 0).await;
    let nq = bag.iter().find(|r| r.quality == 1).unwrap().clone();
    let hq = bag.iter().find(|r| r.quality == 2).unwrap().clone();
    assert_eq!(
        seek_item(&db, A, &nq, 2, &hq, 1).await.unwrap_err(),
        BazaarRefusal::SameItem
    );
    assert_eq!(
        seek_item(&db, A, &nq, 2, &nq, 1).await.unwrap_err(),
        BazaarRefusal::SameItem
    );
    assert_eq!(pkg(&db, A, 0).await.len(), 2);
    assert!(pkg(&db, A, 7).await.is_empty());
    assert!(wire(&db, A).await.is_empty());
}
