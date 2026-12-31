// XIVLegacy Server — FINAL FANTASY XIV v1.23b server (lobby/world/map)
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Dungeon boss chests. When a boss of a dungeon copy
//! (`dungeon_fight::BOSS_ROOMS`) falls, a treasure chest appears in its
//! room. The first player to open it rolls the chest's loot: each item
//! goes to a random player of the copy, and quest items go to every
//! player of the copy who is on the quest and doesn't hold one yet
//! (the client's `RaidDungeonTreasureBox:processOpenDzemaelEpicQuestType`).
//!
//! The 1.23b client names no chest actor class for dungeons
//! (`RaidDungeonTreasureBox` and `InstanceRaidTreasureBox` have no
//! `gamedata_actor_class` row), so the chest is the guildleve bonus
//! chest (`GuildleveBonusTreasureBox`, class 1200161), which has the
//! chest model and a talk event. Its `onEventStarted`
//! (`scripts/lua/base/chara/npc/object/GuildleveBonusTreasureBox.lua`)
//! calls `player:OpenDungeonChest(npc, DungeonChestLoot(...))` with the
//! chest's list from `scripts/lua/dungeon_chests.lua`.
//!
//! The client's chest script reads drop sheets that only ever lived on the
//! retail server, and no archived source lists what the 1.0 dungeon chests
//! held, so the lists there are picked by rule (see that file).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use crate::database::Database;
use crate::lua::LuaEngine;
use crate::runtime::actor_registry::ActorRegistry;
use crate::runtime::dungeon_fight::BossRoom;
use crate::world_manager::WorldManager;

/// `GuildleveBonusTreasureBox`: the chest model with a talk event.
pub const CHEST_CLASS_ID: u32 = 1_200_161;

/// Gil's item id: a chest entry of it pays gil.
const GIL: u32 = 1_000_001;

/// The chest's name over its head.
pub const CHEST_NAME: &str = "Treasure Chest";

/// `gamedata_actor_class.propertyFlags` of the talkable objects.
pub const CHEST_PROPERTY_FLAGS: u32 = 19;

/// One item a chest can give.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChestItem {
    pub item_id: u32,
    pub quantity: i32,
    /// Given only to players on this quest who don't hold the item yet
    /// (one each); `None` = one roll for a random player of the copy.
    pub quest_id: Option<u32>,
}

/// A chest's loot list from `dungeon_chests.lua`: entries
/// `{ item_id, count = n, quest = id }`. Entries without a positive item id
/// are skipped.
pub fn loot_from_lua(table: &mlua::Table) -> Vec<ChestItem> {
    table
        .sequence_values::<mlua::Table>()
        .filter_map(Result::ok)
        .filter_map(|e| {
            let item_id: u32 = e.get(1).ok()?;
            if item_id == 0 {
                return None;
            }
            let quantity = e.get::<Option<i32>>("count").ok().flatten().unwrap_or(1);
            let quest_id = e.get::<Option<u32>>("quest").ok().flatten();
            Some(ChestItem {
                item_id,
                quantity: quantity.max(1),
                quest_id,
            })
        })
        .collect()
}

/// The chest's unique id in a copy (one per boss).
pub fn unique_id(boss_bnpc_id: u32) -> String {
    format!("dungeon_chest_{boss_bnpc_id}")
}

/// The chest's actor id in a copy: the content `SpawnActor` formula
/// (the unique id's hash plus the copy's slot).
pub fn actor_id(zone_id: u32, slot: u32, boss_bnpc_id: u32) -> u32 {
    let suffix = common::utils::murmur_hash2(&unique_id(boss_bnpc_id), 0) & 0xFFF;
    let actor_number = crate::content_instance::spawn_actor_number(slot, 0x60000 | suffix);
    (4u32 << 28) | (zone_id << 19) | ((actor_number + 5) & 0x7FFFF)
}

#[derive(Debug, Clone)]
struct Chest {
    zone_id: u32,
    instance_id: u32,
    boss_bnpc_id: u32,
    opened: bool,
}

fn chests() -> &'static Mutex<HashMap<u32, Chest>> {
    static C: OnceLock<Mutex<HashMap<u32, Chest>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Forget a finished copy's chests.
pub fn release_instance(instance_id: u32) {
    chests()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|_, c| c.instance_id != instance_id);
}

/// A boss of a copy fell: put its chest in the middle of its room.
/// Players in range get it through the normal actor streaming.
pub async fn spawn(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    room: &BossRoom,
    instance_id: u32,
    slot: u32,
) {
    let zone_id = room.zone_id;
    let actor_id = actor_id(zone_id, slot, room.bnpc_id);
    if registry.get(actor_id).await.is_some() {
        tracing::warn!(
            zone = zone_id,
            boss = room.name,
            actor_id = format!("0x{actor_id:08X}"),
            "dungeon chest: actor id already taken, no chest",
        );
        return;
    }
    let mut class = match db.load_actor_class(CHEST_CLASS_ID).await {
        Ok(Some(c)) => c,
        other => {
            tracing::warn!(?other, "dungeon chest: chest actor class missing");
            return;
        }
    };
    // The class row has property flags 0, which the client won't let a
    // player target; talkable objects (task boards, item storage) use 19.
    class.property_flags = CHEST_PROPERTY_FLAGS;
    let (x, y, z) = room.centre;
    let mut npc = crate::npc::npc::Npc::new(
        actor_id & 0x7FFFF,
        &class,
        unique_id(room.bnpc_id),
        zone_id,
        x,
        y,
        z,
        0.0,
        0,
        0,
        // The class's name id shows as a blank "[en]" in the client.
        Some(CHEST_NAME.to_string()),
    );
    if let Ok(Some(app)) = db.load_npc_appearance(CHEST_CLASS_ID).await {
        let (model_id, slots) = app.pack();
        npc.character.chara.model_id = model_id;
        npc.character.chara.appearance_ids = slots;
    }
    npc.generate_actor_name(actor_id & 0x7FFFF);
    let Some(zone_arc) = world.zone(zone_id).await else {
        return;
    };
    {
        let mut zone = zone_arc.write().await;
        let mut ob = crate::zone::outbox::AreaOutbox::new();
        let pos = common::Vector3::new(x, y, z);
        zone.core.add_actor(
            crate::zone::area::StoredActor {
                actor_id,
                kind: crate::zone::area::ActorKind::Npc,
                position: pos,
                grid: (0, 0),
                is_alive: true,
            },
            &mut ob,
        );
        zone.core.set_instance(actor_id, instance_id);
        zone.core.update_actor_position(actor_id, pos, &mut ob);
    }
    registry
        .insert(crate::runtime::actor_registry::ActorHandle::new(
            actor_id,
            crate::runtime::actor_registry::ActorKindTag::Npc,
            zone_id,
            0,
            npc.character.clone(),
        ))
        .await;
    // The copy's teardown despawns what the owner's content recorded.
    for mut snap in world.all_sessions().await {
        if let Some(active) = snap.active_content_script.as_mut()
            && active.parent_zone_id == zone_id
            && active.instance_id == instance_id
            && !active.party_member
        {
            if !active.spawned_actor_ids.contains(&actor_id) {
                active.spawned_actor_ids.push(actor_id);
                world.upsert_session(snap).await;
            }
            break;
        }
    }
    chests().lock().unwrap_or_else(|e| e.into_inner()).insert(
        actor_id,
        Chest {
            zone_id,
            instance_id,
            boss_bnpc_id: room.bnpc_id,
            opened: false,
        },
    );
    tracing::info!(
        zone = zone_id,
        instance = instance_id,
        boss = room.name,
        actor_id = format!("0x{actor_id:08X}"),
        "dungeon chest appeared",
    );
}

/// Who gets what from one chest: `(player, item)` pairs, and the items
/// nobody could take. `on_quest` lists, per quest item, the players who
/// are on its quest and don't hold it; `holds` says a player already has
/// a Unique item (#941), and they aren't in the roll for it; `pick`
/// chooses an index below its argument (random in play). An item every
/// player already holds is left out.
pub fn share_loot(
    loot: &[ChestItem],
    players: &[u32],
    on_quest: impl Fn(&ChestItem) -> Vec<u32>,
    holds: impl Fn(u32, &ChestItem) -> bool,
    mut pick: impl FnMut(usize) -> usize,
) -> (Vec<(u32, ChestItem)>, Vec<ChestItem>) {
    let mut out = Vec::new();
    let mut left = Vec::new();
    for item in loot {
        if item.quest_id.is_some() {
            for p in on_quest(item) {
                out.push((p, *item));
            }
            continue;
        }
        if players.is_empty() {
            continue;
        }
        let can: Vec<u32> = players
            .iter()
            .copied()
            .filter(|&p| !holds(p, item))
            .collect();
        if can.is_empty() {
            left.push(*item);
        } else {
            out.push((can[pick(can.len()) % can.len()], *item));
        }
    }
    (out, left)
}

/// A chest whose only item is one the opener already holds (a Unique
/// item, not gil or a quest item) stays closed for them (#941, our
/// choice): another player of the copy can open it.
pub fn stays_closed_for_opener(
    loot: &[ChestItem],
    opener_holds: impl Fn(&ChestItem) -> bool,
) -> Option<ChestItem> {
    match loot {
        [only] if only.item_id != GIL && only.quest_id.is_none() && opener_holds(only) => {
            Some(*only)
        }
        _ => None,
    }
}

/// `player:OpenDungeonChest(npc, loot)`: open the chest, hand out `loot`
/// (its `dungeon_chests.lua` list) to the copy's players, and take the
/// chest away.
pub async fn open(
    player_id: u32,
    chest_actor_id: u32,
    loot: &[ChestItem],
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    let chest = {
        let mut map = chests().lock().unwrap_or_else(|e| e.into_inner());
        match map.get_mut(&chest_actor_id) {
            Some(c) if !c.opened => {
                c.opened = true;
                c.clone()
            }
            _ => return,
        }
    };
    let players =
        crate::runtime::dungeon_fight::players_in_copy(world, chest.zone_id, chest.instance_id)
            .await;
    // Who already holds each (Unique) item, for the roll and the
    // only-item rule (#941).
    let mut holders: HashMap<u32, Vec<u32>> = HashMap::new();
    for item in loot {
        if item.item_id == GIL || holders.contains_key(&item.item_id) {
            continue;
        }
        let mut list = Vec::new();
        for &p in players.iter().chain(std::iter::once(&player_id)) {
            if !list.contains(&p) && crate::runtime::unique_items::held(db, p, item.item_id).await {
                list.push(p);
            }
        }
        holders.insert(item.item_id, list);
    }
    let holds = |p: u32, i: &ChestItem| holders.get(&i.item_id).is_some_and(|l| l.contains(&p));
    if let Some(only) = stays_closed_for_opener(loot, |i| holds(player_id, i)) {
        if let Some(c) = chests()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&chest_actor_id)
        {
            c.opened = false;
        }
        tracing::info!(
            player = player_id,
            item = only.item_id,
            "dungeon chest: opener holds its only item; stays closed",
        );
        crate::runtime::unique_items::tell_only_one(player_id, only.item_id, registry, Some(world))
            .await;
        return;
    }
    let opener = match registry.get(player_id).await {
        Some(h) => h.character.read().await.base.display_name().to_string(),
        None => String::new(),
    };
    // Quest items: who is on the quest and doesn't hold the item yet.
    let mut eligible: HashMap<u32, Vec<u32>> = HashMap::new();
    for item in loot {
        let Some(quest) = item.quest_id else {
            continue;
        };
        let mut list = Vec::new();
        for &p in &players {
            let on_quest = match registry.get(p).await {
                Some(h) => h
                    .character
                    .read()
                    .await
                    .quest_journal
                    .slots
                    .iter()
                    .flatten()
                    .any(|q| q.quest_id() == quest),
                None => false,
            };
            let holds = db
                .item_count(p, crate::inventory::PKG_NORMAL, item.item_id)
                .await
                .unwrap_or(0)
                > 0;
            if on_quest && !holds && !crate::runtime::unique_items::held(db, p, item.item_id).await
            {
                list.push(p);
            }
        }
        eligible.insert(item.item_id, list);
    }
    let (shares, left) = share_loot(
        loot,
        &players,
        |i| eligible.get(&i.item_id).cloned().unwrap_or_default(),
        holds,
        |n| rand::random_range(0..n),
    );
    for item in &left {
        tracing::info!(
            player = player_id,
            item = item.item_id,
            "dungeon chest: everyone holds it; left out"
        );
        crate::runtime::unique_items::tell_only_one(player_id, item.item_id, registry, Some(world))
            .await;
    }
    let mut lines = vec![format!("{opener} opens the treasure chest.")];
    for (p, item) in &shares {
        if item.item_id == GIL {
            // gil goes to the currency bag, at the host's gil rate
            let gil = crate::gameplay::current()
                .gil_reward(i64::from(item.quantity))
                .clamp(0, i64::from(i32::MAX)) as i32;
            crate::runtime::quest_apply::apply_add_gil(*p, gil, registry, Some(world), db).await;
        } else {
            crate::runtime::quest_apply::apply_add_item(
                *p,
                crate::inventory::PKG_NORMAL,
                item.item_id,
                item.quantity,
                registry,
                Some(world),
                db,
            )
            .await;
        }
        let who = match registry.get(*p).await {
            Some(h) => h.character.read().await.base.display_name().to_string(),
            None => continue,
        };
        let name = lua
            .and_then(|l| {
                l.catalogs()
                    .items
                    .read()
                    .ok()
                    .and_then(|m| m.get(&item.item_id).map(|d| d.name.clone()))
            })
            .unwrap_or_else(|| format!("item {}", item.item_id));
        lines.push(format!("{who} obtains {name}."));
    }
    if shares.is_empty() {
        lines.push("The treasure chest is empty.".to_string());
    }
    for &p in &players {
        for line in &lines {
            crate::runtime::quest_apply::apply_send_message(p, 0x20, "", line, registry, world)
                .await;
        }
    }
    tracing::info!(
        zone = chest.zone_id,
        instance = chest.instance_id,
        boss_bnpc = chest.boss_bnpc_id,
        opener = player_id,
        ?shares,
        "dungeon chest opened",
    );
    crate::runtime::quest_apply::apply_despawn_actor(
        chest.zone_id,
        chest_actor_id,
        registry,
        world,
    )
    .await;
    chests()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&chest_actor_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Enchiridion, for "A Relic Reborn" (Etc106): the one item the 1.23b
    /// client's chest script names (`processOpenDzemaelEpicQuestType`,
    /// quest 110868, item 10011244). Batraal's chest holds it.
    const ENCHIRIDION: ChestItem = ChestItem {
        item_id: 10_011_244,
        quantity: 1,
        quest_id: Some(110_868),
    };

    const GIL_BAG: ChestItem = ChestItem {
        item_id: 1,
        quantity: 1,
        quest_id: None,
    };

    #[test]
    fn plain_items_go_to_the_picked_player() {
        let (got, left) = share_loot(&[GIL_BAG], &[10, 20, 30], |_| vec![], |_, _| false, |_| 2);
        assert_eq!(got, vec![(30, GIL_BAG)]);
        assert!(left.is_empty());
    }

    #[test]
    fn quest_items_go_to_everyone_on_the_quest() {
        let (got, _) = share_loot(
            &[ENCHIRIDION],
            &[10, 20, 30],
            |_| vec![10, 30],
            |_, _| false,
            |_| 0,
        );
        assert_eq!(got, vec![(10, ENCHIRIDION), (30, ENCHIRIDION)]);
    }

    const LEGGINGS: ChestItem = ChestItem {
        item_id: 8_081_117,
        quantity: 1,
        quest_id: None,
    };
    const BRACERS: ChestItem = ChestItem {
        item_id: 8_070_719,
        quantity: 1,
        quest_id: None,
    };

    /// #941: a Unique item goes only to a player who doesn't hold it; one
    /// that everyone holds is left out.
    #[test]
    fn a_unique_item_skips_players_who_hold_it() {
        // 10 and 30 hold the leggings: the roll is 20's alone.
        let holds = |p: u32, i: &ChestItem| i.item_id == LEGGINGS.item_id && p != 20;
        for pick in 0..3 {
            let (got, left) = share_loot(
                &[LEGGINGS, BRACERS],
                &[10, 20, 30],
                |_| vec![],
                holds,
                |n| pick % n,
            );
            assert_eq!(got[0], (20, LEGGINGS));
            assert_eq!(got[1].1, BRACERS);
            assert!(left.is_empty());
        }
        // Everyone holds the leggings: left out, the bracers still go.
        let (got, left) = share_loot(
            &[LEGGINGS, BRACERS],
            &[10, 20, 30],
            |_| vec![],
            |_, i| i.item_id == LEGGINGS.item_id,
            |_| 1,
        );
        assert_eq!(got, vec![(20, BRACERS)]);
        assert_eq!(left, vec![LEGGINGS]);
    }

    /// #941: a chest whose only item the opener holds stays closed for
    /// them; with more than one item, or gil, or a quest item, it opens.
    #[test]
    fn a_chest_stays_closed_for_an_opener_who_holds_its_only_item() {
        assert_eq!(
            stays_closed_for_opener(&[LEGGINGS], |_| true),
            Some(LEGGINGS)
        );
        assert_eq!(stays_closed_for_opener(&[LEGGINGS], |_| false), None);
        assert_eq!(
            stays_closed_for_opener(&[LEGGINGS, BRACERS], |_| true),
            None
        );
        let gil = ChestItem {
            item_id: GIL,
            quantity: 500,
            quest_id: None,
        };
        assert_eq!(stays_closed_for_opener(&[gil], |_| true), None);
        assert_eq!(stays_closed_for_opener(&[ENCHIRIDION], |_| true), None);
        assert_eq!(stays_closed_for_opener(&[], |_| true), None);
    }

    #[test]
    fn an_empty_copy_gets_nothing() {
        let (got, left) = share_loot(&[GIL_BAG], &[], |_| vec![], |_, _| false, |_| 0);
        assert!(got.is_empty() && left.is_empty());
    }

    fn chest_table() -> mlua::Lua {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/lua");
        let lua = mlua::Lua::new();
        lua.load(std::fs::read_to_string(root.join("dungeon_chests.lua")).unwrap())
            .exec()
            .unwrap();
        lua
    }

    fn loot(lua: &mlua::Lua, bnpc: u32) -> Vec<ChestItem> {
        let f: mlua::Function = lua.globals().get("DungeonChestLoot").unwrap();
        let t: mlua::Table = f.call(format!("dungeon_chest_{bnpc}")).unwrap();
        loot_from_lua(&t)
    }

    #[test]
    fn batraal_holds_the_enchiridion() {
        let lua = chest_table();
        assert!(loot(&lua, 2000).contains(&ENCHIRIDION));
    }

    #[test]
    fn every_boss_chest_holds_two_pieces_of_gear() {
        let lua = chest_table();
        let items = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../common/sql/data/gamedata_items.sql"),
        )
        .unwrap();
        for room in crate::runtime::dungeon_fight::BOSS_ROOMS {
            for i in loot(&lua, room.bnpc_id) {
                assert!(
                    items.contains(&format!("\n({}, ", i.item_id)),
                    "{}: item {} is not in gamedata_items",
                    room.name,
                    i.item_id
                );
            }
            let gear = loot(&lua, room.bnpc_id)
                .into_iter()
                .filter(|i| i.quest_id.is_none())
                .count();
            assert!(gear >= 2, "{} has {gear} pieces", room.name);
        }
        assert!(loot(&lua, 1).is_empty());
        let f: mlua::Function = lua.globals().get("DungeonChestLoot").unwrap();
        let t: mlua::Table = f.call("not_a_chest").unwrap();
        assert!(loot_from_lua(&t).is_empty());
    }

    #[test]
    fn loot_entries_read_count_and_quest() {
        let lua = mlua::Lua::new();
        let t: mlua::Table = lua
            .load("return { { 5 }, { 6, count = 3 }, { 7, quest = 9 }, { 0 }, {} }")
            .eval()
            .unwrap();
        assert_eq!(
            loot_from_lua(&t),
            vec![
                ChestItem {
                    item_id: 5,
                    quantity: 1,
                    quest_id: None
                },
                ChestItem {
                    item_id: 6,
                    quantity: 3,
                    quest_id: None
                },
                ChestItem {
                    item_id: 7,
                    quantity: 1,
                    quest_id: Some(9)
                },
            ]
        );
    }

    #[test]
    fn chest_ids_differ_per_boss_and_copy() {
        let a = actor_id(231, 0, 2000);
        assert_ne!(a, actor_id(231, 0, 2001));
        assert_ne!(a, actor_id(231, 1, 2000));
    }
}
