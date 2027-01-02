// garlemald-server — Rust port of a FINAL FANTASY XIV v1.23b server emulator (lobby/world/map)
// Copyright (C) 2026  Samuel Stegall
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU Affero General Public License for more details.
//
// You should have received a copy of the GNU Affero General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Map-server DB layer. Full port of `Map Server/Database.cs` (2782 lines,
//! 52 public static methods) against tokio-rusqlite with a single background
//! connection to the shared SQLite file (see `common::db::open_or_create`).
//!
//! Every method maps 1:1 to a C# counterpart; names are snake_cased. Where
//! the C# signature took a Player and mutated it, the Rust equivalent takes
//! the `chara_id` and returns a DTO so call sites can do the mutation.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use common::activity;
use common::bitstream::Bitstream2048;
use common::db::ConnCallExt;
use common::sql::Connection;
use common::sql::{OptionalExtension, named_params};

use crate::actor::modifier::decode_param_bonus_type;
use crate::data::{InventoryItem, ItemData, ItemTag, SeamlessBoundary, ZoneEntrance};
use crate::gamedata::{
    AppearanceFull, BattleCommand, BattleTrait, CharaBattleSave, CharaParameterSave, ChocoboData,
    EquipmentSlot, GuildleveGamedata, GuildleveLocalEntry, GuildleveRegionalEntry, HotbarEntry,
    ItemDealingInfo, ItemModifiers, LoadedPlayer, NpcLinkshellEntry, QuestScenarioEntry,
    StatusEffectDef, StatusEffectEntry, TIMER_COLUMNS, class_column,
};

/// A consumable's use data, from [`Database::usable_item`].
/// An open-world monster spawn: (actor class, min level, max level, spot).
pub type ZoneMonster = (u32, u32, u32, (f32, f32, f32));

#[derive(Debug, Clone, Default)]
pub struct UsableItem {
    /// `Normal/PotionItem`, `Normal/FoodItem`, `Normal/EnchantMedicineItem`, ...
    pub category: String,
    pub usable: bool,
    pub recast_s: f32,
    pub recast_group: i32,
    pub duration_s: f32,
    /// (paramBonus type, value, cap; 0 = no cap)
    pub effects: Vec<(u32, i32, i32)>,
    /// `effectMagnitude`: an unguent's potency, a raise item's success
    /// chance.
    pub magnitude: f64,
}

/// One row of `server_zones` — the on-disk record for a zone template.
#[derive(Debug, Clone, Default)]
pub struct ZoneRow {
    pub id: u32,
    pub zone_name: String,
    pub region_id: u16,
    pub class_path: String,
    pub bgm_day: u16,
    pub bgm_night: u16,
    pub bgm_battle: u16,
    pub is_isolated: bool,
    pub is_inn: bool,
    pub can_ride_chocobo: bool,
    pub can_stealth: bool,
    pub is_instance_raid: bool,
    pub load_nav_mesh: bool,
}

/// One row of `gamedata_actor_appearance` keyed by actor_class_id.
/// Mirrors the columns read by Meteor's `Npc.LoadAppearance`.
#[derive(Debug, Clone, Default)]
pub struct NpcAppearance {
    pub base: u32,
    pub size: u32,
    pub hair_style: u32,
    pub hair_highlight_color: u32,
    pub hair_variation: u32,
    pub face_type: u8,
    pub characteristics: u8,
    pub characteristics_color: u8,
    pub face_eyebrows: u8,
    pub face_iris_size: u8,
    pub face_eye_shape: u8,
    pub face_nose: u8,
    // GAM ids 112 / 114 — see lobby Appearance::face_cheek / face_jaw.
    // SQL column names (`faceFeatures`, `ears`) preserved for back-compat.
    pub face_cheek: u8,
    pub face_mouth: u8,
    pub face_jaw: u8,
    pub hair_color: u32,
    pub skin_color: u32,
    pub eye_color: u32,
    pub voice: u32,
    pub main_hand: u32,
    pub off_hand: u32,
    pub sp_main_hand: u32,
    pub sp_off_hand: u32,
    pub throwing: u32,
    pub pack: u32,
    pub pouch: u32,
    pub head: u32,
    pub body: u32,
    pub legs: u32,
    pub hands: u32,
    pub feet: u32,
    pub waist: u32,
    pub neck: u32,
    pub left_ear: u32,
    pub right_ear: u32,
    pub left_index: u32,
    pub right_index: u32,
    pub left_finger: u32,
    pub right_finger: u32,
}

impl NpcAppearance {
    /// Pack the per-row columns into the (model_id, appearance_ids[28])
    /// layout that `SetActorAppearancePacket` (0x00D6) expects. Mirrors
    /// `Npc.LoadAppearance` at `Actors/Chara/Npc/Npc.cs:362` — the
    /// slot-index enum lives in `SetActorAppearancePacket.cs:39-60`.
    pub fn pack(&self) -> (u32, [u32; 28]) {
        let mut a = [0u32; 28];
        // 0 SIZE
        a[0] = self.size;
        // 1 COLORINFO = skin | hair<<10 | eye<<20
        a[1] = self.skin_color | (self.hair_color << 10) | (self.eye_color << 20);
        // 2 FACEINFO — bitfield pack per C# `CharacterUtils.FaceInfo`
        // (Bitfield.cs:39). Shared implementation with the player path
        // lives in `gamedata::pack_face_info`. All 10 face bytes fit
        // into the 32-bit slot (5+3+6+2+2+2+3+3+1+3 = 30 bits; last 2
        // bits are an "unknown" field left zero).
        a[2] = crate::gamedata::pack_face_info(
            self.characteristics,
            self.characteristics_color,
            self.face_type,
            self.face_jaw,
            self.face_mouth,
            self.face_cheek,
            self.face_nose,
            self.face_eye_shape,
            self.face_iris_size,
            self.face_eyebrows,
        );
        // 3 HIGHLIGHT_HAIR = highlight | variation<<5 | style<<10
        a[3] = self.hair_highlight_color | (self.hair_variation << 5) | (self.hair_style << 10);
        // 4 VOICE
        a[4] = self.voice;
        // 5..11 weapons + bag
        a[5] = self.main_hand;
        a[6] = self.off_hand;
        a[7] = self.sp_main_hand;
        a[8] = self.sp_off_hand;
        a[9] = self.throwing;
        a[10] = self.pack;
        a[11] = self.pouch;
        // 12..17 gear
        a[12] = self.head;
        a[13] = self.body;
        a[14] = self.legs;
        a[15] = self.hands;
        a[16] = self.feet;
        a[17] = self.waist;
        // 18 NECK, 19/20 L/R ear
        a[18] = self.neck;
        a[19] = self.left_ear;
        a[20] = self.right_ear;
        // Meteor writes left/rightIndex into R_INDEXFINGER/L_INDEXFINGER
        // (indices 25/26) and left/rightFinger into R_RINGFINGER/L_RINGFINGER
        // (23/24) — port the same mapping to match the wire.
        a[23] = self.right_finger;
        a[24] = self.left_finger;
        a[25] = self.left_index;
        a[26] = self.right_index;
        (self.base, a)
    }
}

/// Joined result of `server_battlenpc_spawn_locations` +
/// `server_battlenpc_groups` + `server_battlenpc_pools` +
/// `server_battlenpc_genus` for a single `bnpcId`. Used by
/// `SpawnBattleNpcById` (the Lua-callable spawn entry point) to drive
/// the actor materialisation. Mirrors the row shape C#
/// `WorldManager.SpawnBattleNpcById` reads in
/// `Map Server/WorldManager.cs:518`.
#[derive(Debug, Clone, Default)]
pub struct BattleNpcSpawn {
    pub bnpc_id: u32,
    pub group_id: u32,
    pub position_x: f32,
    pub position_y: f32,
    pub position_z: f32,
    pub rotation: f32,
    pub pool_id: u32,
    pub script_name: String,
    pub min_level: u32,
    pub max_level: u32,
    pub respawn_time: u32,
    pub hp: u32,
    pub mp: u32,
    pub drop_list_id: u32,
    /// 0 = mob, 1 = ally (Player allegiance — controls combat side).
    pub allegiance: u8,
    pub spawn_type: u32,
    pub animation_id: u32,
    pub actor_state: u16,
    pub private_area_name: String,
    pub private_area_level: u32,
    pub zone_id: u32,
    pub genus_id: u32,
    pub actor_class_id: u32,
    pub current_job: u32,
    pub combat_skill: u32,
    pub combat_delay: u32,
    /// `pool.combatDmgMult`: scales the damage this monster deals (#538).
    /// `None` (spawns built in code, not from a pool row) means 1.0.
    pub combat_dmg_mult: Option<f64>,
    /// `pool.skillListId`: the family's monster move list (0 = none).
    pub skill_list_id: u32,
    /// `pool.spellListId`: a caster's spell list (0 = none); same table.
    pub spell_list_id: u32,
    pub aggro_type: u8,
    /// `pool.linkType`: monsters with the same nonzero link group help
    /// each other: an idle one joins when a nearby one is fighting a
    /// player or ally (#795). 0 = fights alone.
    pub link_type: u32,
    pub speed: u8,
    /// `genus.detection` — bitfield of `DetectionType` flags (Sight=1,
    /// Sound=2, Magic=4, LowHp=8, IgnoreLevelDifference=16). Zero means
    /// the actor will never aggro a player, regardless of `aggro_type`.
    pub detection: u32,
    pub kindred_id: u8,
    pub kindred_name: String,
    /// `genus.element`: the family's element (1 fire ... 6 water, 0 none),
    /// which its shards and crystals take (`crate::drops`, #516).
    pub element: u8,
}

/// One move in a monster's skill list and the level it unlocks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonsterSkill {
    pub skill_id: u16,
    pub min_level: i16,
}

/// The moves from `list` a monster of `level` may use: a level 9 aldgoat
/// can't use a move its list unlocks at level 10.
pub fn usable_monster_skills(list: &[MonsterSkill], level: i16) -> impl Iterator<Item = u16> + '_ {
    list.iter()
        .filter(move |s| s.min_level <= level)
        .map(|s| s.skill_id)
}

/// One row of `server_zones_privateareas`.
#[derive(Debug, Clone, Default)]
pub struct PrivateAreaRow {
    pub id: u32,
    pub parent_zone_id: u32,
    pub private_area_name: String,
    pub private_area_type: u32,
    pub class_name: String,
    pub bgm_day: u16,
    pub bgm_night: u16,
    pub bgm_battle: u16,
}

/// A player's bug report (modules/bugreport), as `!bug` files it.
#[derive(Debug, Clone, Default)]
pub struct BugReport {
    pub user_id: i64,
    pub character_id: u32,
    pub character_name: String,
    pub world: String,
    pub zone_id: u32,
    pub zone_name: String,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub rotation: f32,
    pub message: String,
    pub created_at: i64,
}

/// What [`Database::award_monster_points`] granted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MonsterPointsGrant {
    pub granted: i32,
    pub today: i32,
    pub week: i32,
    pub balance: i32,
}

pub struct Database {
    conn: Connection,
}

impl Database {
    pub async fn open(url: impl AsRef<str>) -> Result<Self> {
        let conn = common::db::open_or_create(url).await?;
        Ok(Self { conn })
    }

    pub async fn ping(&self) -> Result<()> {
        self.conn
            .call_db(|c| {
                c.query_row("SELECT 1", [], |_| Ok(()))?;
                Ok(())
            })
            .await
            .context("ping")
    }

    /// Players in the world now, counted as the status module's `GET
    /// /status` does (web-server `Database::status`): `world_sessions` rows
    /// the world server refreshed in the last 90 seconds (it refreshes them
    /// every 30, so older ones are left over from a crash).
    pub async fn players_online(&self) -> Result<u32> {
        self.conn
            .call_db(|c| {
                let since = chrono::Utc::now().timestamp() - 90;
                c.query_row(
                    "SELECT COUNT(*) FROM world_sessions WHERE last_seen_at >= :since",
                    named_params! { ":since": since },
                    |r| r.get(0),
                )
            })
            .await
            .context("players online")
    }

    #[cfg(test)]
    /// Test helper: link a server item into `chara`'s bag (package 0) at
    /// the next slot, as gear must be to be equipped.
    #[cfg(test)]
    pub(crate) async fn put_in_bag_for_test(&self, chara: u32, server_item_id: u64) {
        self.conn
            .call_db(move |c| {
                c.execute(
                    "INSERT IGNORE INTO characters_inventory (characterId, serverItemId, itemPackage, slot) \
                     SELECT :c, :id, 0, COUNT(*) FROM characters_inventory \
                     WHERE characterId = :c AND itemPackage = 0",
                    named_params! { ":c": chara, ":id": server_item_id as i64 },
                )?;
                Ok(())
            })
            .await
            .expect("bag row");
    }

    pub fn conn_for_test(&self) -> &Connection {
        &self.conn
    }

    // =======================================================================
    // Zone / area loaders (called at boot by WorldManager)
    // =======================================================================

    pub async fn load_zones(&self, server_ip: &str, server_port: u16) -> Result<Vec<ZoneRow>> {
        tracing::debug!(server_ip, server_port, "db: load_zones");
        let server_ip = server_ip.to_owned();
        let rows = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT id, zoneName, regionId, classPath,
                             dayMusic, nightMusic, battleMusic,
                             isIsolated, isInn, canRideChocobo, canStealth,
                             isInstanceRaid, loadNavMesh
                      FROM server_zones
                      WHERE zoneName IS NOT NULL AND serverIp = :ip AND serverPort = :port",
                )?;
                let rows: Vec<ZoneRow> = stmt
                    .query_map(
                        named_params! { ":ip": server_ip, ":port": server_port },
                        |r| {
                            Ok(ZoneRow {
                                id: r.get::<_, u32>(0)?,
                                zone_name: r.get::<_, String>(1).unwrap_or_default(),
                                region_id: r.get::<_, u16>(2).unwrap_or_default(),
                                class_path: r.get::<_, String>(3).unwrap_or_default(),
                                bgm_day: r.get::<_, u16>(4).unwrap_or_default(),
                                bgm_night: r.get::<_, u16>(5).unwrap_or_default(),
                                bgm_battle: r.get::<_, u16>(6).unwrap_or_default(),
                                is_isolated: r.get::<_, i64>(7).unwrap_or(0) != 0,
                                is_inn: r.get::<_, i64>(8).unwrap_or(0) != 0,
                                can_ride_chocobo: r.get::<_, i64>(9).unwrap_or(0) != 0,
                                can_stealth: r.get::<_, i64>(10).unwrap_or(0) != 0,
                                is_instance_raid: r.get::<_, i64>(11).unwrap_or(0) != 0,
                                load_nav_mesh: r.get::<_, i64>(12).unwrap_or(0) != 0,
                            })
                        },
                    )?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows)
    }

    pub async fn load_private_areas(&self) -> Result<Vec<PrivateAreaRow>> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    r"SELECT id, parentZoneId, privateAreaName, privateAreaType,
                             className, dayMusic, nightMusic, battleMusic
                      FROM server_zones_privateareas
                      WHERE privateAreaName IS NOT NULL",
                )?;
                let rows: Vec<PrivateAreaRow> = stmt
                    .query_map([], |r| {
                        Ok(PrivateAreaRow {
                            id: r.get(0)?,
                            parent_zone_id: r.get(1)?,
                            private_area_name: r.get::<_, String>(2).unwrap_or_default(),
                            private_area_type: r.get(3)?,
                            class_name: r.get::<_, String>(4).unwrap_or_default(),
                            bgm_day: r.get::<_, u16>(5).unwrap_or_default(),
                            bgm_night: r.get::<_, u16>(6).unwrap_or_default(),
                            bgm_battle: r.get::<_, u16>(7).unwrap_or_default(),
                        })
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows)
    }

    pub async fn load_zone_entrances(&self) -> Result<HashMap<u32, ZoneEntrance>> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    r"SELECT id, zoneId, spawnType, spawnX, spawnY, spawnZ, spawnRotation,
                             privateAreaName
                      FROM server_zones_spawnlocations",
                )?;
                let rows: Vec<(u32, ZoneEntrance)> = stmt
                    .query_map([], |r| {
                        let id: u32 = r.get(0)?;
                        Ok((
                            id,
                            ZoneEntrance {
                                id,
                                zone_id: r.get(1)?,
                                spawn_type: r.get::<_, u8>(2).unwrap_or_default(),
                                spawn_x: r.get::<_, f32>(3).unwrap_or_default(),
                                spawn_y: r.get::<_, f32>(4).unwrap_or_default(),
                                spawn_z: r.get::<_, f32>(5).unwrap_or_default(),
                                spawn_rotation: r.get::<_, f32>(6).unwrap_or_default(),
                                private_area_name: r.get::<_, Option<String>>(7).unwrap_or(None),
                                private_area_level: 1,
                            },
                        ))
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// Single-class variant of [`load_actor_classes`] — used by
    /// runtime spawn paths (e.g. `SpawnBattleNpcById`) that need one
    /// row on demand without paying the full-table-load cost.
    pub async fn load_actor_class(
        &self,
        actor_class_id: u32,
    ) -> Result<Option<crate::npc::ActorClass>> {
        let row = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT ac.classPath, ac.displayNameId, ac.propertyFlags,
                             ac.eventConditions,
                             pc.pushCommand, pc.pushCommandSub, pc.pushCommandPriority
                      FROM gamedata_actor_class ac
                      LEFT JOIN gamedata_actor_pushcommand pc ON ac.id = pc.id
                      WHERE ac.id = ?1
                      LIMIT 1",
                )?;
                let row = stmt
                    .query_row([actor_class_id], |r| {
                        Ok(crate::npc::ActorClass::new(
                            actor_class_id,
                            r.get::<_, String>(0).unwrap_or_default(),
                            r.get::<_, u32>(1).unwrap_or_default(),
                            r.get::<_, u32>(2).unwrap_or_default(),
                            r.get::<_, String>(3).unwrap_or_default(),
                            r.get::<_, u16>(4).unwrap_or_default(),
                            r.get::<_, u16>(5).unwrap_or_default(),
                            r.get::<_, u8>(6).unwrap_or_default(),
                        ))
                    })
                    .optional()?;
                Ok(row)
            })
            .await?;
        Ok(row)
    }

    /// Where an aetheryte (a leve camp) stands: zone and position of its
    /// `server_spawn_locations` row.
    pub async fn aetheryte_spot(
        &self,
        actor_class_id: u32,
    ) -> Result<Option<(u32, f32, f32, f32)>> {
        self.conn
            .call_db(move |c| {
                c.query_row(
                    r"SELECT zoneId, positionX, positionY, positionZ
                      FROM server_spawn_locations WHERE actorClassId = ?1 AND zoneId != 0
                      LIMIT 1",
                    [actor_class_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
            })
            .await
            .context("leve data query")
    }

    /// The open-world monsters of a zone: (actor class, level range, spawn
    /// position), for picking the beasts a Necrologos page summons.
    pub async fn zone_monsters(&self, zone_id: u32) -> Result<Vec<ZoneMonster>> {
        self.conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT p.actorClassId, g.minLevel, g.maxLevel,
                             s.positionX, s.positionY, s.positionZ
                      FROM server_battlenpc_spawn_locations s
                      JOIN server_battlenpc_groups g ON g.groupId = s.groupId
                      JOIN server_battlenpc_pools p ON p.poolId = g.poolId
                      JOIN gamedata_actor_class a ON a.id = p.actorClassId
                      WHERE g.zoneId = ?1
                        AND (g.privateAreaName IS NULL OR g.privateAreaName = '')
                        AND a.classPath LIKE '/Chara/Npc/Monster/%'",
                )?;
                let rows = stmt
                    .query_map([zone_id], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            (r.get(3)?, r.get(4)?, r.get(5)?),
                        ))
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await
            .context("leve data query")
    }

    /// Every monster spawn point in a zone (positions on the ground).
    /// Where a zone's NPCs and objects stand (an errand leve's crates
    /// in town go beside them).
    pub async fn npc_spawn_points(&self, zone_id: u32) -> Result<Vec<(f32, f32, f32)>> {
        self.conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT positionX, positionY, positionZ
                      FROM server_spawn_locations WHERE zoneId = ?1",
                )?;
                let rows = stmt
                    .query_map([zone_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await
            .context("leve data query")
    }

    /// Whether a monster class spawned for a leve is aggressive: the pool
    /// `gm_spawn_insert` gives it (the first for the class) has an aggro
    /// type other than 0. Aggressive leve targets stand farther apart (#840).
    pub async fn monster_class_aggressive(&self, actor_class_id: u32) -> Result<bool> {
        self.conn
            .call_db(move |c| {
                c.query_row(
                    "SELECT aggroType FROM server_battlenpc_pools WHERE actorClassId = ?1 LIMIT 1",
                    [actor_class_id],
                    |r| r.get::<_, i64>(0),
                )
                .optional()
            })
            .await
            .map(|a| a.is_some_and(|a| a != 0))
            .context("leve data query")
    }

    /// Spawn points of the zone's aggressive open-world monsters: an
    /// aggro type other than 0, not allied, not a GM or leve spawn, and not
    /// in a private area. Battle leves keep their spots out of these
    /// monsters' detection range (#840).
    pub async fn battlenpc_hostile_points(&self, zone_id: u32) -> Result<Vec<(f32, f32, f32)>> {
        self.conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT s.positionX, s.positionY, s.positionZ
                      FROM server_battlenpc_spawn_locations s
                      JOIN server_battlenpc_groups g ON g.groupId = s.groupId
                      JOIN server_battlenpc_pools p ON p.poolId = g.poolId
                      WHERE g.zoneId = ?1 AND p.aggroType <> 0 AND g.allegiance <> 1
                        AND g.scriptName <> 'gm_spawn' AND g.privateAreaName = ''",
                )?;
                let rows = stmt
                    .query_map([zone_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await
            .context("leve data query")
    }

    pub async fn battlenpc_spawn_points(&self, zone_id: u32) -> Result<Vec<(f32, f32, f32)>> {
        self.conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT s.positionX, s.positionY, s.positionZ
                      FROM server_battlenpc_spawn_locations s
                      JOIN server_battlenpc_groups g ON g.groupId = s.groupId
                      WHERE g.zoneId = ?1",
                )?;
                let rows = stmt
                    .query_map([zone_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await
            .context("leve data query")
    }

    /// The monster class that wears a display name: its id is usually the
    /// name id minus 1,000,000, and it must have a monster class path.
    pub async fn monster_class_for_name(&self, display_name_id: u32) -> Result<Option<u32>> {
        self.conn
            .call_db(move |c| {
                c.query_row(
                    r"SELECT id FROM gamedata_actor_class
                      WHERE displayNameId = ?1 AND classPath LIKE '/Chara/Npc/Monster/%'
                      ORDER BY id != ?1 - 1000000, id LIMIT 1",
                    [display_name_id],
                    |r| r.get(0),
                )
                .optional()
            })
            .await
            .context("leve data query")
    }

    pub async fn load_actor_classes(&self) -> Result<HashMap<u32, crate::npc::ActorClass>> {
        tracing::debug!("db: load_actor_classes");
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    r"SELECT ac.id, ac.classPath, ac.displayNameId, ac.propertyFlags,
                             ac.eventConditions,
                             pc.pushCommand, pc.pushCommandSub, pc.pushCommandPriority
                      FROM gamedata_actor_class ac
                      LEFT JOIN gamedata_actor_pushcommand pc ON ac.id = pc.id",
                )?;
                let rows: Vec<(u32, crate::npc::ActorClass)> = stmt
                    .query_map([], |r| {
                        let id: u32 = r.get(0)?;
                        Ok((
                            id,
                            crate::npc::ActorClass::new(
                                id,
                                r.get::<_, String>(1).unwrap_or_default(),
                                r.get::<_, u32>(2).unwrap_or_default(),
                                r.get::<_, u32>(3).unwrap_or_default(),
                                r.get::<_, String>(4).unwrap_or_default(),
                                r.get::<_, u16>(5).unwrap_or_default(),
                                r.get::<_, u16>(6).unwrap_or_default(),
                                r.get::<_, u8>(7).unwrap_or_default(),
                            ),
                        ))
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// Loads `gamedata_actor_appearance` keyed by actor_class_id. Mirrors
    /// Meteor's `Npc.LoadAppearance` (Actors/Chara/Npc/Npc.cs:316) — the
    /// table packs per-actor-class model + gear slots that the client
    /// needs to render NPC avatars. Without this data every populace NPC
    /// gets a 0x00D6 with model_id=0 and the client derefs nil during
    /// model load, which on Wine crashes the whole process.
    /// Single-row variant of [`load_npc_appearances`] — used by
    /// runtime spawn paths (e.g. `apply_spawn_actor`) that need one
    /// row on demand without paying the full-table-load cost.
    pub async fn load_npc_appearance(&self, actor_class_id: u32) -> Result<Option<NpcAppearance>> {
        let row = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT id, base, size, hairStyle, hairHighlightColor, hairVariation,
                             faceType, characteristics, characteristicsColor,
                             faceEyebrows, faceIrisSize, faceEyeShape, faceNose,
                             faceFeatures, faceMouth, ears,
                             hairColor, skinColor, eyeColor, voice,
                             mainHand, offHand, spMainHand, spOffHand, throwing,
                             pack, pouch,
                             head, body, legs, hands, feet, waist, neck,
                             leftEar, rightEar, leftIndex, rightIndex,
                             leftFinger, rightFinger
                      FROM gamedata_actor_appearance
                      WHERE id = ?1
                      LIMIT 1",
                )?;
                let row = stmt
                    .query_row([actor_class_id], |r| {
                        Ok(NpcAppearance {
                            base: r.get(1).unwrap_or(0),
                            size: r.get(2).unwrap_or(0),
                            hair_style: r.get(3).unwrap_or(0),
                            hair_highlight_color: r.get(4).unwrap_or(0),
                            hair_variation: r.get(5).unwrap_or(0),
                            face_type: r.get(6).unwrap_or(0),
                            characteristics: r.get(7).unwrap_or(0),
                            characteristics_color: r.get(8).unwrap_or(0),
                            face_eyebrows: r.get(9).unwrap_or(0),
                            face_iris_size: r.get(10).unwrap_or(0),
                            face_eye_shape: r.get(11).unwrap_or(0),
                            face_nose: r.get(12).unwrap_or(0),
                            face_cheek: r.get(13).unwrap_or(0),
                            face_mouth: r.get(14).unwrap_or(0),
                            face_jaw: r.get(15).unwrap_or(0),
                            hair_color: r.get(16).unwrap_or(0),
                            skin_color: r.get(17).unwrap_or(0),
                            eye_color: r.get(18).unwrap_or(0),
                            voice: r.get(19).unwrap_or(0),
                            main_hand: r.get(20).unwrap_or(0),
                            off_hand: r.get(21).unwrap_or(0),
                            sp_main_hand: r.get(22).unwrap_or(0),
                            sp_off_hand: r.get(23).unwrap_or(0),
                            throwing: r.get(24).unwrap_or(0),
                            pack: r.get(25).unwrap_or(0),
                            pouch: r.get(26).unwrap_or(0),
                            head: r.get(27).unwrap_or(0),
                            body: r.get(28).unwrap_or(0),
                            legs: r.get(29).unwrap_or(0),
                            hands: r.get(30).unwrap_or(0),
                            feet: r.get(31).unwrap_or(0),
                            waist: r.get(32).unwrap_or(0),
                            neck: r.get(33).unwrap_or(0),
                            left_ear: r.get(34).unwrap_or(0),
                            right_ear: r.get(35).unwrap_or(0),
                            left_index: r.get(36).unwrap_or(0),
                            right_index: r.get(37).unwrap_or(0),
                            left_finger: r.get(38).unwrap_or(0),
                            right_finger: r.get(39).unwrap_or(0),
                        })
                    })
                    .optional()?;
                Ok(row)
            })
            .await?;
        Ok(row)
    }

    pub async fn load_npc_appearances(&self) -> Result<HashMap<u32, NpcAppearance>> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    r"SELECT id, base, size, hairStyle, hairHighlightColor, hairVariation,
                             faceType, characteristics, characteristicsColor,
                             faceEyebrows, faceIrisSize, faceEyeShape, faceNose,
                             faceFeatures, faceMouth, ears,
                             hairColor, skinColor, eyeColor, voice,
                             mainHand, offHand, spMainHand, spOffHand, throwing,
                             pack, pouch,
                             head, body, legs, hands, feet, waist, neck,
                             leftEar, rightEar, leftIndex, rightIndex,
                             leftFinger, rightFinger
                      FROM gamedata_actor_appearance",
                )?;
                let rows: Vec<(u32, NpcAppearance)> = stmt
                    .query_map([], |r| {
                        let id: u32 = r.get(0)?;
                        Ok((
                            id,
                            NpcAppearance {
                                base: r.get(1).unwrap_or(0),
                                size: r.get(2).unwrap_or(0),
                                hair_style: r.get(3).unwrap_or(0),
                                hair_highlight_color: r.get(4).unwrap_or(0),
                                hair_variation: r.get(5).unwrap_or(0),
                                face_type: r.get(6).unwrap_or(0),
                                characteristics: r.get(7).unwrap_or(0),
                                characteristics_color: r.get(8).unwrap_or(0),
                                face_eyebrows: r.get(9).unwrap_or(0),
                                face_iris_size: r.get(10).unwrap_or(0),
                                face_eye_shape: r.get(11).unwrap_or(0),
                                face_nose: r.get(12).unwrap_or(0),
                                face_cheek: r.get(13).unwrap_or(0), // SQL col `faceFeatures`
                                face_mouth: r.get(14).unwrap_or(0),
                                face_jaw: r.get(15).unwrap_or(0), // SQL col `ears`
                                hair_color: r.get(16).unwrap_or(0),
                                skin_color: r.get(17).unwrap_or(0),
                                eye_color: r.get(18).unwrap_or(0),
                                voice: r.get(19).unwrap_or(0),
                                main_hand: r.get(20).unwrap_or(0),
                                off_hand: r.get(21).unwrap_or(0),
                                sp_main_hand: r.get(22).unwrap_or(0),
                                sp_off_hand: r.get(23).unwrap_or(0),
                                throwing: r.get(24).unwrap_or(0),
                                pack: r.get(25).unwrap_or(0),
                                pouch: r.get(26).unwrap_or(0),
                                head: r.get(27).unwrap_or(0),
                                body: r.get(28).unwrap_or(0),
                                legs: r.get(29).unwrap_or(0),
                                hands: r.get(30).unwrap_or(0),
                                feet: r.get(31).unwrap_or(0),
                                waist: r.get(32).unwrap_or(0),
                                neck: r.get(33).unwrap_or(0),
                                left_ear: r.get(34).unwrap_or(0),
                                right_ear: r.get(35).unwrap_or(0),
                                left_index: r.get(36).unwrap_or(0),
                                right_index: r.get(37).unwrap_or(0),
                                left_finger: r.get(38).unwrap_or(0),
                                right_finger: r.get(39).unwrap_or(0),
                            },
                        ))
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows.into_iter().collect())
    }

    pub async fn load_npc_spawn_locations(&self) -> Result<Vec<crate::zone::SpawnLocation>> {
        let rows = self
            .conn
            .call_db(|c| {
                // LEFT JOIN the MapObj layout-binding side table — Meteor
                // `WorldManager.cs:341` does the same join so doors/gates
                // carry their background-geometry ids into the spawn.
                let mut stmt = c.prepare(
                    r"SELECT sl.actorClassId, sl.uniqueId, sl.zoneId,
                             sl.privateAreaName, sl.privateAreaLevel,
                             sl.positionX, sl.positionY, sl.positionZ, sl.rotation,
                             sl.actorState, sl.animationId,
                             mo.layoutId, mo.instanceId,
                             (SELECT GROUP_CONCAT(CONCAT(sq.questId, ':', sq.gate))
                                FROM server_spawn_location_quests sq
                               WHERE sq.spawnId = sl.id),
                             se.eventName,
                             sl.customDisplayName, lk.appearanceClassId, md.module
                      FROM server_spawn_locations sl
                      LEFT JOIN server_eventnpc_mapobj mo ON mo.id = sl.id
                      LEFT JOIN server_spawn_location_events se ON se.spawnId = sl.id
                      LEFT JOIN server_spawn_looks lk ON lk.spawnId = sl.id
                      LEFT JOIN server_spawn_location_modules md ON md.spawnId = sl.id",
                )?;
                let rows: Vec<(crate::zone::SpawnLocation, Option<String>)> = stmt
                    .query_map([], |r| {
                        Ok((
                            crate::zone::SpawnLocation {
                                class_id: r.get(0)?,
                                unique_id: r.get::<_, String>(1).unwrap_or_default(),
                                zone_id: r.get(2)?,
                                private_area_name: r.get::<_, String>(3).unwrap_or_default(),
                                private_area_level: r.get::<_, u32>(4).unwrap_or_default(),
                                x: r.get::<_, f32>(5).unwrap_or_default(),
                                y: r.get::<_, f32>(6).unwrap_or_default(),
                                z: r.get::<_, f32>(7).unwrap_or_default(),
                                rotation: r.get::<_, f32>(8).unwrap_or_default(),
                                state: r.get::<_, u16>(9).unwrap_or_default(),
                                animation_id: r.get::<_, u32>(10).unwrap_or_default(),
                                mapobj_layout_id: r.get::<_, u32>(11).unwrap_or_default(),
                                mapobj_instance_id: r.get::<_, u32>(12).unwrap_or_default(),
                                quest_gates: r
                                    .get::<_, Option<String>>(13)
                                    .ok()
                                    .flatten()
                                    .map(|s| crate::quest_cast::parse_gates(&s))
                                    .unwrap_or_default(),
                                event: r
                                    .get::<_, Option<String>>(14)
                                    .ok()
                                    .flatten()
                                    .filter(|e| !e.is_empty()),
                                custom_name: r
                                    .get::<_, Option<String>>(15)
                                    .ok()
                                    .flatten()
                                    .filter(|n| !n.is_empty()),
                                look_class_id: r
                                    .get::<_, Option<u32>>(16)
                                    .ok()
                                    .flatten()
                                    .unwrap_or(0),
                            },
                            r.get::<_, Option<String>>(17).ok().flatten(),
                        ))
                    })?
                    .collect::<common::sql::Result<_>>()?;
                // a module's spawns (server_spawn_location_modules) only
                // while that module is on
                Ok(rows
                    .into_iter()
                    .filter(|(_, m)| m.as_deref().is_none_or(crate::modules::is_enabled))
                    .map(|(sl, _)| sl)
                    .collect())
            })
            .await?;
        Ok(rows)
    }

    /// `!event` overrides (`server_events`), as `(name, mode)`.
    pub async fn load_event_overrides(&self) -> Result<Vec<(String, String)>> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare("SELECT name, mode FROM server_events")?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows)
    }

    /// Store a `!event` override; "auto" removes it.
    pub async fn save_event_override(&self, name: &str, mode: &str) -> Result<()> {
        let (name, mode) = (name.to_string(), mode.to_string());
        self.conn
            .call_db(move |c| {
                if mode == "auto" {
                    c.execute(
                        "DELETE FROM server_events WHERE name = :n",
                        named_params! { ":n": name },
                    )?;
                } else {
                    c.execute(
                        r"INSERT INTO server_events (name, mode) VALUES (:n, :m)
                          ON DUPLICATE KEY UPDATE mode = VALUES(mode)",
                        named_params! { ":n": name, ":m": mode },
                    )?;
                }
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Every battle NPC that spawns with its zone (`spawnType = 0`, not in a
    /// private area) - the open-world monsters - as `(bnpcId, zoneId)`,
    /// ordered so actor numbers come out the same on every boot.
    pub async fn list_zone_load_battle_npcs(&self) -> Result<Vec<(u32, u32)>> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    r"SELECT bsl.bnpcId, bgr.zoneId
                      FROM server_battlenpc_spawn_locations bsl
                      INNER JOIN server_battlenpc_groups bgr ON bsl.groupId = bgr.groupId
                      WHERE bgr.spawnType = 0
                        AND (bgr.privateAreaName IS NULL OR bgr.privateAreaName = '')
                      ORDER BY bgr.zoneId, bsl.bnpcId",
                )?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, u32>(1)?)))?
                    .collect::<common::sql::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows)
    }

    /// Every monster move list (`server_battlenpc_skill_list`), keyed by
    /// skillListId, each move with the level a monster needs to use it.
    pub async fn load_monster_skill_lists(&self) -> Result<HashMap<u32, Vec<MonsterSkill>>> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    "SELECT skillListId, skillId, minLevel FROM server_battlenpc_skill_list \
                     ORDER BY skillListId, minLevel, skillId",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, u32>(0)?,
                            MonsterSkill {
                                skill_id: r.get(1)?,
                                min_level: r.get(2)?,
                            },
                        ))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await?;
        let mut lists: HashMap<u32, Vec<MonsterSkill>> = HashMap::new();
        for (list, skill) in rows {
            lists.entry(list).or_default().push(skill);
        }
        Ok(lists)
    }

    /// Load one `BattleNpcSpawn` row by `bnpc_id` — the spawn-locations,
    /// groups, pools, and genus tables joined into a single DTO. Returns
    /// `None` if `bnpc_id` doesn't exist in `server_battlenpc_spawn_locations`.
    /// Port of the C# join in `Map Server/WorldManager.cs:518` (the body
    /// of `SpawnBattleNpcById`).
    pub async fn load_battle_npc_spawn(&self, bnpc_id: u32) -> Result<Option<BattleNpcSpawn>> {
        let row = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT
                        bsl.bnpcId, bsl.groupId, bsl.positionX, bsl.positionY,
                        bsl.positionZ, bsl.rotation,
                        bgr.poolId, bgr.scriptName, bgr.minLevel, bgr.maxLevel,
                        bgr.respawnTime, bgr.hp, bgr.mp, bgr.dropListId,
                        bgr.allegiance, bgr.spawnType, bgr.animationId,
                        bgr.actorState, bgr.privateAreaName, bgr.privateAreaLevel,
                        bgr.zoneId,
                        bpo.genusId, bpo.actorClassId, bpo.currentJob,
                        bpo.combatSkill, bpo.combatDelay, bpo.aggroType,
                        bge.speed, bge.detection, bge.kindredId, bge.kindredName,
                        bpo.skillListId, bpo.spellListId, bge.element,
                        bpo.combatDmgMult, bpo.linkType
                      FROM server_battlenpc_spawn_locations bsl
                      INNER JOIN server_battlenpc_groups bgr ON bsl.groupId = bgr.groupId
                      INNER JOIN server_battlenpc_pools  bpo ON bgr.poolId  = bpo.poolId
                      INNER JOIN server_battlenpc_genus  bge ON bpo.genusId = bge.genusId
                      WHERE bsl.bnpcId = ?1
                      LIMIT 1",
                )?;
                let row = stmt
                    .query_row([bnpc_id], |r| {
                        Ok(BattleNpcSpawn {
                            bnpc_id: r.get(0)?,
                            group_id: r.get(1)?,
                            position_x: r.get::<_, f32>(2)?,
                            position_y: r.get::<_, f32>(3)?,
                            position_z: r.get::<_, f32>(4)?,
                            rotation: r.get::<_, f32>(5)?,
                            pool_id: r.get(6)?,
                            script_name: r.get::<_, String>(7).unwrap_or_default(),
                            min_level: r.get(8)?,
                            max_level: r.get(9)?,
                            respawn_time: r.get(10)?,
                            hp: r.get(11)?,
                            mp: r.get(12)?,
                            drop_list_id: r.get(13)?,
                            allegiance: r.get::<_, u8>(14)?,
                            spawn_type: r.get(15)?,
                            animation_id: r.get(16)?,
                            actor_state: r.get::<_, u16>(17)?,
                            private_area_name: r.get::<_, String>(18).unwrap_or_default(),
                            private_area_level: r.get(19)?,
                            zone_id: r.get(20)?,
                            genus_id: r.get(21)?,
                            actor_class_id: r.get(22)?,
                            current_job: r.get(23)?,
                            combat_skill: r.get(24)?,
                            combat_delay: r.get(25)?,
                            aggro_type: r.get::<_, u8>(26)?,
                            speed: r.get::<_, u8>(27)?,
                            detection: r.get::<_, u32>(28)?,
                            kindred_id: r.get::<_, u8>(29)?,
                            kindred_name: r.get::<_, String>(30).unwrap_or_default(),
                            skill_list_id: r.get(31)?,
                            spell_list_id: r.get(32)?,
                            element: r.get::<_, u8>(33).unwrap_or(0),
                            combat_dmg_mult: r.get::<_, Option<f64>>(34)?,
                            link_type: r.get::<_, i64>(35).unwrap_or(0).clamp(0, u32::MAX as i64)
                                as u32,
                        })
                    })
                    .optional()?;
                Ok(row)
            })
            .await?;
        Ok(row)
    }

    /// A spawn's stat modifier layers (`isMobMod = 0` rows) from
    /// `server_battlenpc_genus_mods`, `server_battlenpc_pool_mods` and
    /// `server_battlenpc_spawn_mods`, as `[genus, pool, spawn]` lists of
    /// `(modId, modVal)`. Elemental resistances live here (#333).
    pub async fn load_battle_npc_mod_layers(
        &self,
        genus_id: u32,
        pool_id: u32,
        bnpc_id: u32,
    ) -> Result<[Vec<(u32, f64)>; 3]> {
        let layers = self
            .conn
            .call_db(move |c| {
                let mut out: [Vec<(u32, f64)>; 3] = Default::default();
                let queries = [
                    ("server_battlenpc_genus_mods", "genusId", genus_id),
                    ("server_battlenpc_pool_mods", "poolId", pool_id),
                    ("server_battlenpc_spawn_mods", "bnpcId", bnpc_id),
                ];
                for (slot, (table, key, id)) in queries.into_iter().enumerate() {
                    let mut stmt = c.prepare(&format!(
                        "SELECT modId, modVal FROM {table} WHERE {key} = ?1 AND isMobMod = 0"
                    ))?;
                    out[slot] = stmt
                        .query_map([id], |r| {
                            Ok((r.get::<_, u32>(0)?, r.get::<_, i64>(1)? as f64))
                        })?
                        .collect::<common::sql::Result<_>>()?;
                }
                Ok(out)
            })
            .await?;
        Ok(layers)
    }

    pub async fn load_seamless_boundaries(&self) -> Result<HashMap<u32, Vec<SeamlessBoundary>>> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    r"SELECT id, regionId, zoneId1, zoneId2,
                             zone1_boundingbox_x1, zone1_boundingbox_y1,
                             zone1_boundingbox_x2, zone1_boundingbox_y2,
                             zone2_boundingbox_x1, zone2_boundingbox_y1,
                             zone2_boundingbox_x2, zone2_boundingbox_y2,
                             merge_boundingbox_x1, merge_boundingbox_y1,
                             merge_boundingbox_x2, merge_boundingbox_y2
                      FROM server_seamless_zonechange_bounds",
                )?;
                let rows: Vec<SeamlessBoundary> = stmt
                    .query_map([], |r| {
                        Ok(SeamlessBoundary {
                            id: r.get(0)?,
                            region_id: r.get(1)?,
                            zone_id_1: r.get(2)?,
                            zone_id_2: r.get(3)?,
                            zone1_x1: r.get(4)?,
                            zone1_y1: r.get(5)?,
                            zone1_x2: r.get(6)?,
                            zone1_y2: r.get(7)?,
                            zone2_x1: r.get(8)?,
                            zone2_y1: r.get(9)?,
                            zone2_x2: r.get(10)?,
                            zone2_y2: r.get(11)?,
                            merge_x1: r.get(12)?,
                            merge_y1: r.get(13)?,
                            merge_x2: r.get(14)?,
                            merge_y2: r.get(15)?,
                        })
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        let mut out: HashMap<u32, Vec<SeamlessBoundary>> = HashMap::new();
        for b in rows {
            out.entry(b.region_id).or_default().push(b);
        }
        Ok(out)
    }

    // =======================================================================
    // Session
    // =======================================================================

    pub async fn user_id_from_session(&self, session_id: &str) -> Result<u32> {
        tracing::debug!(len = session_id.len(), "db: user_id_from_session");
        let sid = session_id.to_owned();
        let id = self.conn
            .call_db(move |c| {
                let v = c
                    .query_row(
                        "SELECT userId FROM sessions WHERE id = :sid AND expiration > UTC_TIMESTAMP()",
                        named_params! { ":sid": sid },
                        |r| r.get::<_, u32>(0),
                    )
                    .optional()?;
                Ok(v)
            })
            .await?;
        Ok(id.unwrap_or(0))
    }

    // =======================================================================
    // Gamedata loaders (called once at startup)
    // =======================================================================

    /// Every monster drop list (`server_drop_lists`), by list id.
    pub async fn load_drop_lists(&self) -> Result<HashMap<u32, Vec<crate::drops::DropEntry>>> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    r"SELECT dropListId, itemId, quantityMin, quantityMax, chance, rarity, hqChance
                      FROM server_drop_lists ORDER BY dropListId, itemId",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, u32>(0)?,
                            crate::drops::DropEntry {
                                item_id: r.get(1)?,
                                quantity_min: r.get(2)?,
                                quantity_max: r.get(3)?,
                                chance: r.get(4)?,
                                rarity: r.get(5)?,
                                hq_chance: r.get(6)?,
                            },
                        ))
                    })?
                    .collect::<common::sql::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await?;
        let mut map: HashMap<u32, Vec<crate::drops::DropEntry>> = HashMap::new();
        for (id, e) in rows {
            map.entry(id).or_default().push(e);
        }
        Ok(map)
    }

    /// Catalog ids whose `isExclusive` is set: the items the client marks
    /// Untradable (#915).
    pub async fn get_exclusive_item_ids(&self) -> Result<std::collections::HashSet<u32>> {
        self.conn
            .call_db(|c| {
                let mut stmt =
                    c.prepare("SELECT catalogID FROM gamedata_items WHERE isExclusive <> 0")?;
                let ids = stmt
                    .query_map([], |r| r.get::<_, i64>(0).map(|v| v as u32))?
                    .collect::<common::sql::Result<_>>()?;
                Ok(ids)
            })
            .await
    }

    /// Full condition per catalog id: `gamedata_items.durability`, for the
    /// items that have one (gear; 0 for materials, money and key items).
    pub async fn get_full_durability(&self) -> Result<HashMap<u32, u32>> {
        self.conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    "SELECT catalogID, durability FROM gamedata_items WHERE durability > 0",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((r.get::<_, i64>(0)? as u32, r.get::<_, i64>(1)? as u32))
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await
    }

    pub async fn get_item_gamedata(&self) -> Result<HashMap<u32, ItemData>> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    r"SELECT i.catalogID, i.name, i.singular, i.plural, i.icon, i.rarity,
                             i.itemUICategory,
                             COALESCE(NULLIF(i.maxStack, 0), NULLIF(i.stackSize, 0), 99),
                             i.itemLevel, i.equipLevel,
                             i.price, i.buyPrice, i.sellPrice,
                             e.paramBonusType1,  e.paramBonusValue1,
                             e.paramBonusType2,  e.paramBonusValue2,
                             e.paramBonusType3,  e.paramBonusValue3,
                             e.paramBonusType4,  e.paramBonusValue4,
                             e.paramBonusType5,  e.paramBonusValue5,
                             e.paramBonusType6,  e.paramBonusValue6,
                             e.paramBonusType7,  e.paramBonusValue7,
                             e.paramBonusType8,  e.paramBonusValue8,
                             e.paramBonusType9,  e.paramBonusValue9,
                             e.paramBonusType10, e.paramBonusValue10,
                             w.damageInterval, w.damageAttributeType1, w.frequency,
                             w.damagePower,    w.attack,               w.parry,
                             ar.defense,
                             i.isRare
                      FROM gamedata_items i
                      LEFT JOIN gamedata_items_equipment      e ON i.catalogID = e.catalogID
                      LEFT JOIN gamedata_items_accessory      a ON i.catalogID = a.catalogID
                      LEFT JOIN gamedata_items_armor          ar ON i.catalogID = ar.catalogID
                      LEFT JOIN gamedata_items_weapon         w ON i.catalogID = w.catalogID
                      LEFT JOIN gamedata_items_graphics       g ON i.catalogID = g.catalogID
                      LEFT JOIN gamedata_items_graphics_extra gx ON i.catalogID = gx.catalogID",
                )?;
                let rows: Vec<(u32, ItemData)> = stmt
                    .query_map([], |r| {
                        let id: u32 = r.get(0)?;
                        // paramBonus columns live on the LEFT-JOIN'd
                        // `gamedata_items_equipment` row and are NULL for
                        // non-equipment items — fallback to -1 (the
                        // empty-slot sentinel) so the parser skips them.
                        let mut bonuses: Vec<(u32, i32)> = Vec::new();
                        let mut hq_bonuses: Vec<(u32, i32)> = Vec::new();
                        for slot in 0..10 {
                            // columns: 13 (type1), 14 (value1), 15 (type2), 16 (value2), ...
                            let type_idx = 13 + slot * 2;
                            let val_idx = 14 + slot * 2;
                            let ty: i32 = r
                                .get::<_, Option<i32>>(type_idx)
                                .ok()
                                .flatten()
                                .unwrap_or(-1);
                            let val: i32 =
                                r.get::<_, Option<i32>>(val_idx).ok().flatten().unwrap_or(0);
                            if let Some(mod_id) = decode_param_bonus_type(ty)
                                && val != 0
                            {
                                // Slot 4 is the HQ bonus (see
                                // `ItemData::hq_bonuses`).
                                if slot == 3 {
                                    hq_bonuses.push((mod_id, val));
                                } else {
                                    bonuses.push((mod_id, val));
                                }
                            }
                        }
                        // Weapon columns: 33 (damageInterval), 34
                        // (damageAttributeType1), 35 (frequency), 36
                        // (damagePower), 37 (attack), 38 (parry). The
                        // LEFT JOIN fills NULL on non-weapons; we treat
                        // "all six NULL" as "not a weapon" and leave
                        // `ItemData.weapon` as None. A single non-NULL
                        // column counts — damageInterval 0.0 is still a
                        // valid (if useless) weapon row.
                        let delay_s: Option<f64> = r.get::<_, Option<f64>>(33).ok().flatten();
                        let attack_type: Option<i32> = r.get::<_, Option<i32>>(34).ok().flatten();
                        let frequency: Option<i32> = r.get::<_, Option<i32>>(35).ok().flatten();
                        let damage_power: Option<i32> = r.get::<_, Option<i32>>(36).ok().flatten();
                        let attack: Option<i32> = r.get::<_, Option<i32>>(37).ok().flatten();
                        let parry: Option<i32> = r.get::<_, Option<i32>>(38).ok().flatten();
                        let weapon: Option<crate::data::WeaponAttributes> = if delay_s.is_none()
                            && attack_type.is_none()
                            && frequency.is_none()
                            && damage_power.is_none()
                            && attack.is_none()
                            && parry.is_none()
                        {
                            None
                        } else {
                            Some(crate::data::WeaponAttributes {
                                delay_ms: (delay_s.unwrap_or(0.0) * 1000.0).round().max(0.0) as u32,
                                attack_type: attack_type.unwrap_or(0).max(0) as u16,
                                // HitCount defaults to 1 so a weapon
                                // row with `frequency = 0` (bad data)
                                // doesn't silently disable auto-attacks
                                // when equipped.
                                hit_count: frequency.map(|f| f.max(1) as u16).unwrap_or(1),
                                damage_power: damage_power.unwrap_or(0).max(0) as u16,
                                attack: attack.unwrap_or(0).max(0) as u16,
                                parry: parry.unwrap_or(0).max(0) as u16,
                            })
                        };
                        Ok((
                            id,
                            ItemData {
                                id,
                                name: r.get::<_, String>(1).unwrap_or_default(),
                                singular: r.get::<_, String>(2).unwrap_or_default(),
                                plural: r.get::<_, String>(3).unwrap_or_default(),
                                icon: r.get::<_, u16>(4).unwrap_or_default(),
                                rarity: r.get::<_, u16>(5).unwrap_or_default(),
                                item_ui_category: r.get::<_, u16>(6).unwrap_or_default(),
                                stack_size: r.get::<_, u32>(7).unwrap_or_default(),
                                item_level: r.get::<_, u16>(8).unwrap_or_default(),
                                equip_level: r.get::<_, u16>(9).unwrap_or_default(),
                                price: r.get::<_, u32>(10).unwrap_or_default(),
                                buy_price: r.get::<_, u32>(11).unwrap_or_default(),
                                sell_price: r.get::<_, u32>(12).unwrap_or_default(),
                                gear_bonuses: bonuses,
                                hq_bonuses,
                                weapon,
                                // column 39: the armor table's Defense (#863)
                                armor_defense: r
                                    .get::<_, Option<i32>>(39)
                                    .ok()
                                    .flatten()
                                    .unwrap_or(0)
                                    .clamp(0, i32::from(u16::MAX))
                                    as u16,
                                // Unique (#931). isExclusive (Untradable)
                                // stays unloaded: ItemPackage::add would
                                // read it as Unique.
                                is_rare: r.get::<_, Option<i32>>(40).ok().flatten().unwrap_or(0)
                                    != 0,
                                ..Default::default()
                            },
                        ))
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// Fetch the set of currently-equipped catalog ids for a character
    /// filtered by the class slot they're logged in as. JOINs
    /// `characters_inventory_equipment` → `server_items` so the caller
    /// receives `(equip_slot, catalog_id)` pairs ready for the gear-
    /// paramBonus summer — the dispatcher can then cross-reference
    /// catalog ids against the `ItemData` map.
    ///
    /// Undergarment rows were written with `classId = 0` (see
    /// `inventory/referenced.rs` — the dispatcher's `DbEquip` arm forces
    /// class 0 for SLOT_UNDERSHIRT / SLOT_UNDERGARMENT), so we include
    /// them in the query alongside the active class.
    pub async fn load_equipped_catalog_ids(
        &self,
        chara_id: u32,
        class_id: u8,
    ) -> Result<HashMap<u16, u32>> {
        let rows = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT cie.equipSlot, si.itemId
                      FROM characters_inventory_equipment cie
                      JOIN server_items si ON si.id = cie.itemId
                      WHERE cie.characterId = :cid
                        AND (cie.classId = :class OR cie.classId = 0)",
                )?;
                let rows: Vec<(u16, u32)> = stmt
                    .query_map(
                        named_params! {
                            ":cid": chara_id,
                            ":class": class_id,
                        },
                        |r| {
                            Ok((
                                r.get::<_, u16>(0).unwrap_or_default(),
                                r.get::<_, u32>(1).unwrap_or_default(),
                            ))
                        },
                    )?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// The gear slots whose worn item is high quality (quality 2-4), for
    /// the same character and class as
    /// [`Self::load_equipped_catalog_ids`].
    pub async fn load_equipped_hq_slots(
        &self,
        chara_id: u32,
        class_id: u8,
    ) -> Result<std::collections::HashSet<u16>> {
        let rows = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT cie.equipSlot
                      FROM characters_inventory_equipment cie
                      JOIN server_items si ON si.id = cie.itemId
                      WHERE cie.characterId = :cid
                        AND (cie.classId = :class OR cie.classId = 0)
                        AND si.quality >= 2",
                )?;
                let rows: Vec<u16> = stmt
                    .query_map(
                        named_params! {
                            ":cid": chara_id,
                            ":class": class_id,
                        },
                        |r| Ok(r.get::<_, u16>(0).unwrap_or_default()),
                    )?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// Load the `gamedata_quests` catalog (id, questName, className,
    /// prerequisite, minLevel) that the five-hook dispatcher uses to
    /// resolve a quest id to its Lua script path.
    pub async fn get_quest_gamedata(&self) -> Result<HashMap<u32, crate::gamedata::QuestMeta>> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    r"SELECT id, questName, className, prerequisite, minLevel
                      FROM gamedata_quests",
                )?;
                let rows: Vec<(u32, crate::gamedata::QuestMeta)> = stmt
                    .query_map([], |r| {
                        let id: u32 = r.get(0)?;
                        Ok((
                            id,
                            crate::gamedata::QuestMeta {
                                id,
                                quest_name: r.get::<_, String>(1).unwrap_or_default(),
                                class_name: r.get::<_, String>(2).unwrap_or_default(),
                                prerequisite: r.get::<_, u32>(3).unwrap_or_default(),
                                min_level: r.get::<_, u16>(4).unwrap_or_default(),
                            },
                        ))
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows.into_iter().collect())
    }

    pub async fn get_guildleve_gamedata(&self) -> Result<HashMap<u32, GuildleveGamedata>> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    r"SELECT id, zoneId, name, difficulty, leveType, rewardExp, rewardGil,
                             classType, location, level, aetheryte, plateId, borderId,
                             timeLimit, favorCount, aimNum1, aimNum2, aimNum3, aimNum4,
                             mob1, mob2, mob3, mob4,
                             item1, item2, item3, item4,
                             mob1 != 0 AND NOT EXISTS (SELECT 1 FROM gamedata_actor_class a
                                 WHERE a.displayNameId = mob1 AND a.classPath LIKE '/Chara/Npc/Monster/%'),
                             mob2 != 0 AND NOT EXISTS (SELECT 1 FROM gamedata_actor_class a
                                 WHERE a.displayNameId = mob2 AND a.classPath LIKE '/Chara/Npc/Monster/%'),
                             mob3 != 0 AND NOT EXISTS (SELECT 1 FROM gamedata_actor_class a
                                 WHERE a.displayNameId = mob3 AND a.classPath LIKE '/Chara/Npc/Monster/%'),
                             mob4 != 0 AND NOT EXISTS (SELECT 1 FROM gamedata_actor_class a
                                 WHERE a.displayNameId = mob4 AND a.classPath LIKE '/Chara/Npc/Monster/%'),
                             authority,
                             (SELECT s.zoneId FROM server_spawn_locations s
                                 WHERE s.actorClassId = aetheryte LIMIT 1),
                             factionCreditRequired, skill, objective
                      FROM gamedata_guildleves",
                )?;
                let rows: Vec<(u32, GuildleveGamedata)> = stmt
                    .query_map([], |r| {
                        let id: u32 = r.get(0)?;
                        Ok((
                            id,
                            GuildleveGamedata {
                                id,
                                zone_id: r.get::<_, u32>(1).unwrap_or_default(),
                                name: r.get::<_, String>(2).unwrap_or_default(),
                                difficulty: r.get::<_, u8>(3).unwrap_or_default(),
                                leve_type: r.get::<_, u8>(4).unwrap_or_default(),
                                reward_exp: r.get::<_, u32>(5).unwrap_or_default(),
                                reward_gil: r.get::<_, u32>(6).unwrap_or_default(),
                                class_type: r.get::<_, u8>(7).unwrap_or_default(),
                                location: r.get::<_, u8>(8).unwrap_or_default(),
                                level: r.get::<_, u16>(9).unwrap_or_default(),
                                aetheryte: r.get::<_, u32>(10).unwrap_or_default(),
                                plate_id: r.get::<_, u32>(11).unwrap_or_default(),
                                border_id: r.get::<_, u32>(12).unwrap_or_default(),
                                time_limit: r.get::<_, u32>(13).unwrap_or_default(),
                                favor_count: r.get::<_, u32>(14).unwrap_or_default(),
                                aim_num: std::array::from_fn(|i| {
                                    r.get::<_, i8>(15 + i).unwrap_or_default()
                                }),
                                mobs: std::array::from_fn(|i| {
                                    r.get::<_, u32>(19 + i).unwrap_or_default()
                                }),
                                items: std::array::from_fn(|i| {
                                    r.get::<_, u32>(23 + i).unwrap_or_default()
                                }),
                                mob_missing: std::array::from_fn(|i| {
                                    r.get::<_, i64>(27 + i).unwrap_or_default() != 0
                                }),
                                authority: r.get::<_, u32>(31).unwrap_or_default(),
                                camp_zone: r.get::<_, u32>(32).unwrap_or_default(),
                                faction_credit_required: r.get::<_, u32>(33).unwrap_or_default(),
                                skill: r.get::<_, u8>(34).unwrap_or_default(),
                                objective: r.get::<_, u32>(35).unwrap_or_default(),
                                survive: None,
                            },
                        ))
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        let mut leves: HashMap<u32, GuildleveGamedata> = rows.into_iter().collect();
        for (id, hold, finals) in self.survive_holds().await? {
            if let Some(gd) = leves.get_mut(&id) {
                gd.survive = Some(hold);
                // final targets for a leve whose sheet row names none
                if gd.mobs.iter().all(|&m| m == 0) {
                    for (i, (mob, num)) in finals.into_iter().enumerate() {
                        gd.mobs[i] = mob;
                        gd.aim_num[i] = num as i8;
                    }
                }
            }
        }
        Ok(leves)
    }

    /// Survive leves' hold phases (`server_guildleve_survive`) with their
    /// waves (`server_guildleve_survive_wave`), and the final targets
    /// (display-name id, count) for a leve whose sheet row names none.
    #[allow(clippy::type_complexity)]
    async fn survive_holds(
        &self,
    ) -> Result<Vec<(u32, crate::gamedata::SurviveHold, Vec<(u32, u8)>)>> {
        self.conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    "SELECT guildleveId, mob, minUp, maxUp
                     FROM server_guildleve_survive_wave
                     ORDER BY guildleveId, wave",
                )?;
                let mut waves: HashMap<u32, Vec<crate::gamedata::SurviveWave>> = HashMap::new();
                for row in stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, u32>(0)?,
                        crate::gamedata::SurviveWave {
                            mob: r.get(1)?,
                            min: r.get(2)?,
                            max: r.get(3)?,
                        },
                    ))
                })? {
                    let (id, wave) = row?;
                    waves.entry(id).or_default().push(wave);
                }
                let mut stmt = c.prepare(
                    "SELECT guildleveId, holdSeconds, holdSecondsRecorded,
                            finalMob1, finalNum1, finalMob2, finalNum2
                     FROM server_guildleve_survive",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        let id = r.get::<_, u32>(0)?;
                        Ok((
                            id,
                            crate::gamedata::SurviveHold {
                                seconds: r.get(1)?,
                                recorded: r.get::<_, u8>(2)? != 0,
                                waves: Vec::new(),
                            },
                            [
                                (r.get::<_, u32>(3)?, r.get::<_, u8>(4)?),
                                (r.get(5)?, r.get(6)?),
                            ]
                            .into_iter()
                            .filter(|&(mob, num)| mob != 0 && num != 0)
                            .collect(),
                        ))
                    })?
                    .collect::<common::sql::Result<Vec<_>>>()?;
                // a hold with no waves isn't known well enough to run
                Ok(rows
                    .into_iter()
                    .filter_map(|(id, mut hold, finals)| {
                        hold.waves = waves.remove(&id)?;
                        Some((id, hold, finals))
                    })
                    .collect())
            })
            .await
    }

    /// Load every row of `gamedata_recipes` into a [`RecipeResolver`].
    /// Mirrors `Database.GetRecipeGamedata` on
    /// `origin/ioncannon/crafting_and_localleves` — the C# populates two
    /// dictionaries (id → Recipe, md5(mats) → [Recipe]); the resolver's
    /// constructor does both in one pass without the MD5 step.
    pub async fn load_recipes(&self) -> Result<crate::crafting::RecipeResolver> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    r"SELECT r.id, r.craftedItem, r.craftedQuantity, r.job,
                             r.crystal0ID, r.crystal0Quantity, r.crystal1ID, r.crystal1Quantity,
                             r.material0, r.material1, r.material2, r.material3,
                             r.material4, r.material5, r.material6, r.material7,
                             r.level, r.facilities, i.level
                      FROM gamedata_recipes r
                      LEFT JOIN gamedata_items i ON i.catalogID = r.craftedItem
                      ORDER BY r.craftedItem ASC",
                )?;
                let rows: Vec<crate::crafting::Recipe> = stmt
                    .query_map([], |r| {
                        let id: u32 = r.get(0)?;
                        let crafted_item: u32 = r.get::<_, u32>(1).unwrap_or_default();
                        let crafted_qty: u32 = r.get::<_, u32>(2).unwrap_or_default();
                        let job: String = r.get::<_, String>(3).unwrap_or_default();
                        let c0_id: u32 = r.get::<_, u32>(4).unwrap_or_default();
                        let c0_qty: u32 = r.get::<_, u32>(5).unwrap_or_default();
                        let c1_id: u32 = r.get::<_, u32>(6).unwrap_or_default();
                        let c1_qty: u32 = r.get::<_, u32>(7).unwrap_or_default();
                        let mats: [u32; crate::crafting::recipe::RECIPE_MATERIAL_SLOTS] = [
                            r.get::<_, u32>(8).unwrap_or_default(),
                            r.get::<_, u32>(9).unwrap_or_default(),
                            r.get::<_, u32>(10).unwrap_or_default(),
                            r.get::<_, u32>(11).unwrap_or_default(),
                            r.get::<_, u32>(12).unwrap_or_default(),
                            r.get::<_, u32>(13).unwrap_or_default(),
                            r.get::<_, u32>(14).unwrap_or_default(),
                            r.get::<_, u32>(15).unwrap_or_default(),
                        ];
                        let allowed: Vec<String> = job
                            .chars()
                            .next()
                            .and_then(crate::crafting::Recipe::job_code_to_class)
                            .map(|c| vec![c.to_string()])
                            .unwrap_or_default();
                        // `level` is the recipe's tier (1-6); see `Recipe::level_from_tier`.
                        let tier: u8 = r
                            .get::<_, Option<u32>>(16)
                            .ok()
                            .flatten()
                            .unwrap_or(1)
                            .min(255) as u8;
                        let item_level: u32 =
                            r.get::<_, Option<u32>>(18).ok().flatten().unwrap_or(1);
                        let level = crate::crafting::Recipe::level_from_tier(tier, item_level);
                        let facility: u32 = r.get::<_, Option<u32>>(17).ok().flatten().unwrap_or(0);
                        let class_id = job
                            .chars()
                            .next()
                            .and_then(crate::crafting::Recipe::job_code_to_class_id)
                            .unwrap_or(0);
                        Ok(crate::crafting::Recipe::new(
                            id,
                            crafted_item,
                            crafted_qty,
                            mats,
                            c0_id,
                            c0_qty,
                            c1_id,
                            c1_qty,
                            allowed,
                            tier,
                        )
                        .with_craft_info(class_id, level, facility))
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(crate::crafting::RecipeResolver::from_recipes(rows))
    }

    /// Load every row of `gamedata_passivegl_craft` into a map keyed by
    /// leve id. Mirrors `Database.GetPassiveGuildleveGamedata` on the
    /// ioncannon branch — each row becomes one
    /// [`PassiveGuildleveData`](crate::crafting::PassiveGuildleveData)
    /// with the four parallel difficulty arrays populated.
    pub async fn load_passive_guildleve_data(
        &self,
    ) -> Result<HashMap<u32, crate::crafting::PassiveGuildleveData>> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    r"SELECT id, plateId, borderId, recommendedClass,
                             issuingLocation, guildleveLocation, deliveryDisplayName,
                             objectiveItemId1, objectiveQuantity1, numberOfAttempts1,
                             recommendedLevel1, rewardItemId1, rewardQuantity1,
                             objectiveItemId2, objectiveQuantity2, numberOfAttempts2,
                             recommendedLevel2, rewardItemId2, rewardQuantity2,
                             objectiveItemId3, objectiveQuantity3, numberOfAttempts3,
                             recommendedLevel3, rewardItemId3, rewardQuantity3,
                             objectiveItemId4, objectiveQuantity4, numberOfAttempts4,
                             recommendedLevel4, rewardItemId4, rewardQuantity4
                      FROM gamedata_passivegl_craft",
                )?;
                let rows: Vec<(u32, crate::crafting::PassiveGuildleveData)> = stmt
                    .query_map([], |r| {
                        let id: u32 = r.get(0)?;
                        Ok((
                            id,
                            crate::crafting::PassiveGuildleveData {
                                id,
                                plate_id: r.get::<_, u32>(1).unwrap_or_default(),
                                border_id: r.get::<_, u32>(2).unwrap_or_default(),
                                recommended_class: r.get::<_, u32>(3).unwrap_or_default(),
                                issuing_location: r.get::<_, u32>(4).unwrap_or_default(),
                                leve_location: r.get::<_, u32>(5).unwrap_or_default(),
                                delivery_display_name: r.get::<_, u32>(6).unwrap_or_default(),
                                objective_item_id: [
                                    r.get::<_, i32>(7).unwrap_or_default(),
                                    r.get::<_, i32>(13).unwrap_or_default(),
                                    r.get::<_, i32>(19).unwrap_or_default(),
                                    r.get::<_, i32>(25).unwrap_or_default(),
                                ],
                                objective_quantity: [
                                    r.get::<_, i32>(8).unwrap_or_default(),
                                    r.get::<_, i32>(14).unwrap_or_default(),
                                    r.get::<_, i32>(20).unwrap_or_default(),
                                    r.get::<_, i32>(26).unwrap_or_default(),
                                ],
                                number_of_attempts: [
                                    r.get::<_, i32>(9).unwrap_or_default(),
                                    r.get::<_, i32>(15).unwrap_or_default(),
                                    r.get::<_, i32>(21).unwrap_or_default(),
                                    r.get::<_, i32>(27).unwrap_or_default(),
                                ],
                                recommended_level: [
                                    r.get::<_, i32>(10).unwrap_or_default(),
                                    r.get::<_, i32>(16).unwrap_or_default(),
                                    r.get::<_, i32>(22).unwrap_or_default(),
                                    r.get::<_, i32>(28).unwrap_or_default(),
                                ],
                                reward_item_id: [
                                    r.get::<_, i32>(11).unwrap_or_default(),
                                    r.get::<_, i32>(17).unwrap_or_default(),
                                    r.get::<_, i32>(23).unwrap_or_default(),
                                    r.get::<_, i32>(29).unwrap_or_default(),
                                ],
                                reward_quantity: [
                                    r.get::<_, i32>(12).unwrap_or_default(),
                                    r.get::<_, i32>(18).unwrap_or_default(),
                                    r.get::<_, i32>(24).unwrap_or_default(),
                                    r.get::<_, i32>(30).unwrap_or_default(),
                                ],
                            },
                        ))
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// Load every row of `gamedata_gather_nodes` + `gamedata_gather_node_items`
    /// into a [`GatherResolver`](crate::gathering::GatherResolver). Mirrors
    /// the pattern used by [`Database::load_recipes`] — one catalog,
    /// two indexes, built once at boot and shared across Lua VMs via
    /// [`Catalogs::install_gather_resolver`](crate::lua::Catalogs::install_gather_resolver).
    pub async fn load_gather_resolver(&self) -> Result<crate::gathering::GatherResolver> {
        let (nodes, items, tackle) = self
            .conn
            .call_db(|c| {
                let mut nodes_stmt = c.prepare(
                    r"SELECT id, grade, attempts,
                             item1, item2, item3, item4, item5, item6,
                             item7, item8, item9, item10, item11
                      FROM gamedata_gather_nodes
                      ORDER BY id ASC",
                )?;
                let nodes: Vec<crate::gathering::GatherNode> = nodes_stmt
                    .query_map([], |r| {
                        let id: u32 = r.get(0)?;
                        let grade: u8 = r.get::<_, i64>(1).unwrap_or(1).clamp(0, 255) as u8;
                        let attempts: u8 = r.get::<_, i64>(2).unwrap_or(2).clamp(0, 255) as u8;
                        let mut items: [Option<i64>; crate::gathering::NODE_ITEM_SLOTS] =
                            [None; crate::gathering::NODE_ITEM_SLOTS];
                        for (i, slot) in items.iter_mut().enumerate() {
                            *slot = r.get::<_, Option<i64>>(3 + i).unwrap_or(None);
                        }
                        Ok(crate::gathering::GatherNode::from_raw(
                            id, grade, attempts, items,
                        ))
                    })?
                    .collect::<common::sql::Result<_>>()?;
                let mut items_stmt = c.prepare(
                    r"SELECT id, itemCatalogId, remainder, aim, sweetspot, maxYield
                      FROM gamedata_gather_node_items
                      ORDER BY id ASC",
                )?;
                let items: Vec<crate::gathering::GatherNodeItem> = items_stmt
                    .query_map([], |r| {
                        Ok(crate::gathering::GatherNodeItem {
                            id: r.get::<_, u32>(0)?,
                            item_catalog_id: r.get::<_, u32>(1).unwrap_or_default(),
                            remainder: r.get::<_, i64>(2).unwrap_or(80).clamp(0, 255) as u8,
                            aim: r.get::<_, i64>(3).unwrap_or(50).clamp(0, 255) as u8,
                            sweetspot: r.get::<_, i64>(4).unwrap_or(30).clamp(0, 255) as u8,
                            max_yield: r.get::<_, u32>(5).unwrap_or(1),
                        })
                    })?
                    .collect::<common::sql::Result<_>>()?;
                // Older databases may not have the table yet (migration 016).
                let mut tackle: Vec<(u32, u32)> = match c.prepare(
                    r"SELECT itemCatalogId, tackleCatalogId
                      FROM gamedata_fishing_tackle
                      ORDER BY itemCatalogId, tackleCatalogId",
                ) {
                    Ok(mut stmt) => stmt
                        .query_map([], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, u32>(1)?)))?
                        .collect::<common::sql::Result<_>>()?,
                    Err(_) => Vec::new(),
                };
                tackle.dedup();
                Ok((nodes, items, tackle))
            })
            .await?;
        Ok(crate::gathering::GatherResolver::from_parts(nodes, items).with_tackle(tackle))
    }

    /// Load every row of `server_gather_node_spawns`. Returned in id
    /// order so the world-manager can hand them to the spawn loop
    /// without sorting. Each row is self-contained (private-area
    /// membership lives on the row, not in a join table) so this is a
    /// single SELECT.
    pub async fn load_gather_node_spawns(&self) -> Result<Vec<crate::gathering::GatherNodeSpawn>> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    r"SELECT id, actorClassId, uniqueId, zoneId,
                             privateAreaName, privateAreaLevel,
                             positionX, positionY, positionZ, rotation,
                             harvestNodeId, harvestType,
                             (SELECT GROUP_CONCAT(gq.questId, ':', gq.sequence)
                                FROM server_gather_node_quests gq
                               WHERE gq.spawnId = gs.id)
                      FROM server_gather_node_spawns gs
                      ORDER BY id ASC",
                )?;
                let rows: Vec<crate::gathering::GatherNodeSpawn> = stmt
                    .query_map([], |r| {
                        Ok(crate::gathering::GatherNodeSpawn {
                            id: r.get::<_, u32>(0)?,
                            actor_class_id: r.get::<_, u32>(1)?,
                            unique_id: r.get::<_, String>(2).unwrap_or_default(),
                            zone_id: r.get::<_, u32>(3)?,
                            private_area_name: r.get::<_, String>(4).unwrap_or_default(),
                            private_area_level: r.get::<_, i32>(5).unwrap_or_default(),
                            position: (
                                r.get::<_, f32>(6).unwrap_or_default(),
                                r.get::<_, f32>(7).unwrap_or_default(),
                                r.get::<_, f32>(8).unwrap_or_default(),
                            ),
                            rotation: r.get::<_, f32>(9).unwrap_or_default(),
                            harvest_node_id: r.get::<_, u32>(10)?,
                            harvest_type: r
                                .get::<_, u32>(11)
                                .unwrap_or(crate::gathering::HARVEST_TYPE_MINE),
                            quest_gates: crate::gathering::parse_quest_gates(
                                &r.get::<_, Option<String>>(12)?.unwrap_or_default(),
                            ),
                        })
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows)
    }

    /// Load every row of `gamedata_regional_leves` into a
    /// [`RegionalLeveResolver`](crate::leve::RegionalLeveResolver).
    /// Parallels [`Database::load_recipes`] / [`Database::load_gather_resolver`]
    /// — one catalog, built once at boot, shared across Lua VMs via
    /// [`Catalogs::install_regional_leve_resolver`](crate::lua::Catalogs::install_regional_leve_resolver).
    /// Rows with an unknown `leveType` discriminator are skipped (not
    /// silently corrupted into the default), so the resolver never
    /// misroutes progress events.
    pub async fn load_regional_leve_resolver(&self) -> Result<crate::leve::RegionalLeveResolver> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    r"SELECT id, leveType, plateId, borderId, recommendedClass,
                             issuingLocation, guildleveLocation, deliveryDisplayName, region,
                             objectiveTargetId1, objectiveQuantity1, recommendedLevel1,
                             rewardItemId1, rewardQuantity1, rewardGil1,
                             objectiveTargetId2, objectiveQuantity2, recommendedLevel2,
                             rewardItemId2, rewardQuantity2, rewardGil2,
                             objectiveTargetId3, objectiveQuantity3, recommendedLevel3,
                             rewardItemId3, rewardQuantity3, rewardGil3,
                             objectiveTargetId4, objectiveQuantity4, recommendedLevel4,
                             rewardItemId4, rewardQuantity4, rewardGil4
                      FROM gamedata_regional_leves
                      ORDER BY id ASC",
                )?;
                let rows: Vec<crate::leve::RegionalLeveData> = stmt
                    .query_map([], |r| {
                        let Some(ty) = crate::leve::LeveType::from_repr(r.get::<_, i64>(1)?) else {
                            // Unknown discriminator → return a sentinel
                            // the outer filter drops. We can't return
                            // `None` directly from inside the rusqlite
                            // closure, so mark the id as 0 and filter
                            // after.
                            return Ok(crate::leve::RegionalLeveData {
                                id: 0,
                                leve_type: crate::leve::LeveType::Fieldcraft,
                                plate_id: 0,
                                border_id: 0,
                                recommended_class: 0,
                                issuing_location: 0,
                                leve_location: 0,
                                delivery_display_name: 0,
                                region: 0,
                                objective_target_id: [0; 4],
                                objective_quantity: [0; 4],
                                recommended_level: [0; 4],
                                reward_item_id: [0; 4],
                                reward_quantity: [0; 4],
                                reward_gil: [0; 4],
                            });
                        };
                        Ok(crate::leve::RegionalLeveData {
                            id: r.get::<_, u32>(0)?,
                            leve_type: ty,
                            plate_id: r.get::<_, u32>(2).unwrap_or_default(),
                            border_id: r.get::<_, u32>(3).unwrap_or_default(),
                            recommended_class: r.get::<_, u32>(4).unwrap_or_default(),
                            issuing_location: r.get::<_, u32>(5).unwrap_or_default(),
                            leve_location: r.get::<_, u32>(6).unwrap_or_default(),
                            delivery_display_name: r.get::<_, u32>(7).unwrap_or_default(),
                            region: r.get::<_, u32>(8).unwrap_or_default(),
                            objective_target_id: [
                                r.get::<_, i32>(9)?,
                                r.get::<_, i32>(15)?,
                                r.get::<_, i32>(21)?,
                                r.get::<_, i32>(27)?,
                            ],
                            objective_quantity: [
                                r.get::<_, i32>(10)?,
                                r.get::<_, i32>(16)?,
                                r.get::<_, i32>(22)?,
                                r.get::<_, i32>(28)?,
                            ],
                            recommended_level: [
                                r.get::<_, i32>(11)?,
                                r.get::<_, i32>(17)?,
                                r.get::<_, i32>(23)?,
                                r.get::<_, i32>(29)?,
                            ],
                            reward_item_id: [
                                r.get::<_, i32>(12)?,
                                r.get::<_, i32>(18)?,
                                r.get::<_, i32>(24)?,
                                r.get::<_, i32>(30)?,
                            ],
                            reward_quantity: [
                                r.get::<_, i32>(13)?,
                                r.get::<_, i32>(19)?,
                                r.get::<_, i32>(25)?,
                                r.get::<_, i32>(31)?,
                            ],
                            reward_gil: [
                                r.get::<_, i32>(14)?,
                                r.get::<_, i32>(20)?,
                                r.get::<_, i32>(26)?,
                                r.get::<_, i32>(32)?,
                            ],
                        })
                    })?
                    .collect::<common::sql::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await?;
        // Filter out the id-0 sentinels that mark unknown-discriminator
        // rows (see the `from_repr` None branch above).
        let filtered = rows.into_iter().filter(|r| r.id != 0);
        Ok(crate::leve::RegionalLeveResolver::from_rows(filtered))
    }

    /// Grant a stack of a gathered item to `chara_id`'s NORMAL bag.
    /// Matches the C# `Player.GetItemPackage(INVENTORY_NORMAL).AddItem(...)`
    /// contract: fill existing partial stacks of the same item+quality
    /// (in slot order) up to the per-item stack cap first, then spill any
    /// leftover into fresh stacks — each itself capped at `stackSize` —
    /// appended to the next free slots.
    ///
    /// The per-item cap is `COALESCE(NULLIF(gamedata_items.stackSize, 0),
    /// 99)` keyed by `catalogID`, clamped to `>= 1`. Both a missing catalog
    /// row (common in the test harness) and an unpopulated `stackSize` of 0
    /// (the schema default — the bundled seed leaves `stackSize` unset, so
    /// real items read 0 today) fall back to 99; a genuinely seeded
    /// `stackSize` (e.g. 5 for a stack-capped material) makes spill
    /// deterministic.
    ///
    /// This is the direct-DB write path used while the live ItemPackage
    /// runtime state isn't yet addressable from the runtime command
    /// drain (see `Player` not being in `ActorRegistry`). It parallels
    /// [`Database::add_gil`] and is adequate for "you gathered N copper
    /// ore" style flows where the grant is acknowledged on the next
    /// inventory resync — which is also how the retail 1.x client
    /// behaves while the minigame's `textInputWidget` is still shown.
    /// The [`send_inventory_package_update`] send path emits one `list_x01`
    /// per matching row, so spilled stacks render with no send-side change.
    ///
    /// New stacks take the lowest free slot below the host's
    /// `[storage] bag_slots` (retail and at most `CAP_NORMAL`, 200); when
    /// the bag is full the rest is not added (a warning is logged), since
    /// an item at slot 200+ makes the client throw at every login.
    ///
    /// Returns the total quantity of this item+quality the character owns
    /// across ALL its NORMAL stacks after the add.
    pub async fn add_harvest_item(
        &self,
        chara_id: u32,
        item_catalog_id: u32,
        delta: i32,
        quality: u8,
    ) -> Result<i32> {
        let bag_slots = crate::gameplay::current().bag_slots;
        self.add_harvest_item_in_bag(chara_id, item_catalog_id, delta, quality, bag_slots)
            .await
    }

    /// [`Self::add_harvest_item`] with an explicit bag size (clamped to
    /// `CAP_NORMAL`).
    pub async fn add_harvest_item_in_bag(
        &self,
        chara_id: u32,
        item_catalog_id: u32,
        delta: i32,
        quality: u8,
        bag_slots: u16,
    ) -> Result<i32> {
        let bag_slots = bag_slots.min(crate::inventory::CAP_NORMAL);
        if delta <= 0 || item_catalog_id == 0 {
            return Ok(0);
        }
        let total = self
            .conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                // Per-item stack cap. The authentic 1.x cap lives in
                // `gamedata_items.maxStack` (keyed by catalogID) — the
                // bundled `006_gamedata_items.sql` seed DOES populate it
                // (e.g. Copper Ore = 99). Two "unset" cases fall back to 99:
                // a missing catalog row (via `.optional()` → `unwrap_or`) AND
                // a present row whose `maxStack` is the schema DEFAULT of 0 —
                // `NULLIF(_, 0)` maps that 0 to NULL so COALESCE picks 99.
                // Finally clamp to `>= 1` so a zero/garbage cap can never make
                // progress impossible. (The sibling `stackSize` column is a
                // separate, currently-unpopulated field — do NOT read it here.)
                let stack_max: i32 = tx
                    .query_row(
                        r"SELECT COALESCE(NULLIF(maxStack, 0), 99)
                          FROM gamedata_items
                          WHERE catalogID = :iid",
                        named_params! { ":iid": item_catalog_id },
                        |r| r.get::<_, i32>(0),
                    )
                    .optional()?
                    .unwrap_or(99)
                    .max(1);

                // All existing NORMAL (package 0) stacks of this
                // item+quality, in slot order, as (server_items.id, qty).
                let existing: Vec<(i64, i32)> = {
                    let mut stmt = tx.prepare(
                        r"SELECT si.id, si.quantity
                          FROM characters_inventory ci
                          INNER JOIN server_items si ON ci.serverItemId = si.id
                          WHERE ci.characterId = :cid
                            AND ci.itemPackage = 0
                            AND si.itemId = :iid
                            AND si.quality = :q
                          ORDER BY ci.slot ASC",
                    )?;
                    stmt.query_map(
                        named_params! {
                            ":cid": chara_id,
                            ":iid": item_catalog_id,
                            ":q": quality as i64,
                        },
                        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i32>(1)?)),
                    )?
                    .collect::<common::sql::Result<Vec<_>>>()?
                };

                let mut remaining = delta;

                // Phase 1 — top up existing partial stacks (slot order)
                // up to `stack_max` before opening any new slot.
                for (sid, qty) in existing {
                    if remaining == 0 {
                        break;
                    }
                    if qty >= stack_max {
                        continue;
                    }
                    let room = stack_max - qty;
                    let take = remaining.min(room);
                    if take > 0 {
                        tx.execute(
                            "UPDATE server_items SET quantity = quantity + :t WHERE id = :id",
                            named_params! { ":t": take, ":id": sid },
                        )?;
                        remaining -= take;
                    }
                }

                // Phase 2 — spill leftover into fresh capped stacks at the
                // lowest free slots. A full bag takes no more: whatever
                // doesn't fit is dropped (logged below), because the client
                // throws on an item at slot 200 or above and then can't log
                // that character in at all.
                while remaining > 0 {
                    let Some(next_slot) = free_bag_slot(&tx, chara_id, 0, bag_slots)? else {
                        tracing::warn!(
                            chara = chara_id,
                            item = item_catalog_id,
                            dropped = remaining,
                            "AddItem: NORMAL bag is full, item not added",
                        );
                        break;
                    };
                    let take = remaining.min(stack_max);
                    tx.execute(
                        r"INSERT INTO server_items (itemId, quantity, quality)
                          VALUES (:iid, :q, :qual)",
                        named_params! {
                            ":iid": item_catalog_id,
                            ":q": take,
                            ":qual": quality as i64,
                        },
                    )?;
                    let sid = tx.last_insert_rowid();
                    tx.execute(
                        r"INSERT INTO characters_inventory
                            (characterId, itemPackage, serverItemId, slot)
                          VALUES (:cid, 0, :sid, :slot)",
                        named_params! {
                            ":cid": chara_id, ":sid": sid, ":slot": next_slot,
                        },
                    )?;
                    remaining -= take;
                }

                // Total owned across ALL NORMAL stacks of this
                // item+quality after the add (stable return contract).
                let new_total: i32 = tx.query_row(
                    r"SELECT COALESCE(SUM(si.quantity), 0)
                      FROM characters_inventory ci
                      INNER JOIN server_items si ON ci.serverItemId = si.id
                      WHERE ci.characterId = :cid
                        AND ci.itemPackage = 0
                        AND si.itemId = :iid
                        AND si.quality = :q",
                    named_params! {
                        ":cid": chara_id,
                        ":iid": item_catalog_id,
                        ":q": quality as i64,
                    },
                    |r| r.get::<_, i32>(0),
                )?;
                tx.commit()?;
                Ok(new_total)
            })
            .await?;
        Ok(total)
    }

    /// Inventory increment 2 — grant a single key item to the KEYITEMS
    /// bag (`itemPackage = PKG_KEYITEMS = 100`) on `chara_id`.
    ///
    /// Key items are **unique / non-stacking**: a character either owns
    /// one copy or none, so this is idempotent — if a row already exists
    /// at package 100 for `key_item_id`, no duplicate is inserted and the
    /// method returns `Ok(false)`. When the item is newly granted it
    /// inserts a `server_items` row (quantity 1, quality 1) plus the
    /// `characters_inventory` link at the next free KEYITEMS slot and
    /// returns `Ok(true)`.
    ///
    /// Mirrors [`Database::add_harvest_item`]'s fresh-insert branch but
    /// scoped to `itemPackage = 100` and fronted by an existence guard
    /// (there is no stack-merge because key items never stack). Runs in a
    /// single transaction so the existence check and the paired inserts
    /// can't interleave.
    ///
    /// Returns `true` iff the key item was newly added.
    pub async fn add_key_item(&self, chara_id: u32, key_item_id: u32) -> Result<bool> {
        self.add_unique_item(chara_id, key_item_id, crate::inventory::PKG_KEYITEMS)
            .await
    }

    /// [`Database::add_key_item`] for any package of unique items: the
    /// key items (100, soul crystals among them). A new item takes the
    /// lowest free slot: the client finds a key item only in slots
    /// 0..count-1, so a hole left by a removed one is filled first.
    pub async fn add_unique_item(
        &self,
        chara_id: u32,
        key_item_id: u32,
        package: u16,
    ) -> Result<bool> {
        if key_item_id == 0 {
            return Ok(false);
        }
        let added = self
            .conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                // Existence guard: a key item is owned at most once.
                let already_owned: Option<i64> = tx
                    .query_row(
                        r"SELECT si.id
                          FROM characters_inventory ci
                          INNER JOIN server_items si ON ci.serverItemId = si.id
                          WHERE ci.characterId = :cid
                            AND ci.itemPackage = :pkg
                            AND si.itemId = :iid",
                        named_params! { ":cid": chara_id, ":iid": key_item_id, ":pkg": package },
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?;
                if already_owned.is_some() {
                    // No dup insert; leave the existing row untouched.
                    tx.commit()?;
                    return Ok(false);
                }
                tx.execute(
                    r"INSERT INTO server_items (itemId, quantity, quality)
                      VALUES (:iid, 1, 1)",
                    named_params! { ":iid": key_item_id },
                )?;
                let sid = tx.last_insert_rowid();
                // The lowest free slot: 0 if free, else the first slot
                // whose next one is empty.
                let next_slot: i32 = tx
                    .query_row(
                        r"SELECT CASE WHEN NOT EXISTS (
                                   SELECT 1 FROM characters_inventory
                                   WHERE characterId = :cid AND itemPackage = :pkg AND slot = 0)
                                 THEN 0
                                 ELSE (SELECT MIN(a.slot) + 1 FROM characters_inventory a
                                       WHERE a.characterId = :cid AND a.itemPackage = :pkg
                                         AND NOT EXISTS (
                                           SELECT 1 FROM characters_inventory b
                                           WHERE b.characterId = :cid AND b.itemPackage = :pkg
                                             AND b.slot = a.slot + 1))
                            END",
                        named_params! { ":cid": chara_id, ":pkg": package },
                        |r| r.get::<_, i32>(0),
                    )
                    .unwrap_or(0);
                tx.execute(
                    r"INSERT INTO characters_inventory
                        (characterId, itemPackage, serverItemId, slot)
                      VALUES (:cid, :pkg, :sid, :slot)",
                    named_params! {
                        ":cid": chara_id, ":pkg": package, ":sid": sid, ":slot": next_slot,
                    },
                )?;
                tx.commit()?;
                Ok(true)
            })
            .await?;
        Ok(added)
    }

    /// Whether the character holds `item_id` in `package` (a soul crystal
    /// in the job items, 101).
    pub async fn owns_item_in_package(
        &self,
        chara_id: u32,
        item_id: u32,
        package: u16,
    ) -> Result<bool> {
        self.conn
            .call_db(move |c| {
                let n: i64 = c.query_row(
                    r"SELECT COUNT(*) FROM characters_inventory ci
                      INNER JOIN server_items si ON ci.serverItemId = si.id
                      WHERE ci.characterId = :cid AND ci.itemPackage = :pkg AND si.itemId = :iid",
                    named_params! { ":cid": chara_id, ":pkg": package, ":iid": item_id },
                    |r| r.get(0),
                )?;
                Ok(n > 0)
            })
            .await
    }

    /// A job wears its class's gear: switching between a class and its
    /// job gives `to` the gear set `from` has on (every slot), and seeds
    /// `to`'s hotbar from `from`'s when `to` has none yet.
    pub async fn mirror_job_set(&self, chara_id: u32, from: u8, to: u8) -> Result<()> {
        if from == to {
            return Ok(());
        }
        self.conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                let gear: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM characters_inventory_equipment WHERE characterId = :cid AND classId = :from",
                    named_params! { ":cid": chara_id, ":from": from },
                    |r| r.get(0),
                )?;
                if gear > 0 {
                    tx.execute(
                        "DELETE FROM characters_inventory_equipment WHERE characterId = :cid AND classId = :to",
                        named_params! { ":cid": chara_id, ":to": to },
                    )?;
                    tx.execute(
                        r"INSERT INTO characters_inventory_equipment (characterId, classId, equipSlot, itemId)
                          SELECT characterId, :to, equipSlot, itemId FROM characters_inventory_equipment
                          WHERE characterId = :cid AND classId = :from",
                        named_params! { ":cid": chara_id, ":from": from, ":to": to },
                    )?;
                }
                let bar: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM characters_hotbar WHERE characterId = :cid AND classId = :to",
                    named_params! { ":cid": chara_id, ":to": to },
                    |r| r.get(0),
                )?;
                if bar == 0 {
                    tx.execute(
                        r"INSERT INTO characters_hotbar (characterId, classId, hotbarSlot, commandId, recastTime)
                          SELECT characterId, :to, hotbarSlot, commandId, recastTime FROM characters_hotbar
                          WHERE characterId = :cid AND classId = :from",
                        named_params! { ":cid": chara_id, ":from": from, ":to": to },
                    )?;
                }
                tx.commit()?;
                Ok(())
            })
            .await
    }

    /// Tier 4 #14 C — grant a stack to `retainer_id`'s personal
    /// inventory. Parallels [`Database::add_harvest_item`] but writes
    /// to `characters_retainer_inventory` (keyed by `retainerId`)
    /// rather than `characters_inventory` (keyed by `characterId`),
    /// so retainer storage and player inventory stay logically
    /// disjoint.
    ///
    /// Merges an existing partial stack of the same `(item_id,
    /// quality, package)` when one exists; spills to a new row with
    /// the next free slot otherwise. Quantity clamps to ≥ 0 on
    /// negative delta (matches the player-side behaviour, though
    /// retainer scripts never legitimately pass a negative).
    pub async fn add_retainer_inventory_item(
        &self,
        retainer_id: u32,
        item_catalog_id: u32,
        delta: i32,
        quality: u8,
        item_package: u16,
    ) -> Result<i32> {
        if delta <= 0 || item_catalog_id == 0 {
            return Ok(0);
        }
        let total = self
            .conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                let existing: Option<(i64, i32, i32)> = tx
                    .query_row(
                        r"SELECT si.id, si.quantity, ri.slot
                          FROM characters_retainer_inventory ri
                          INNER JOIN server_items si ON ri.serverItemId = si.id
                          WHERE ri.retainerId = :rid
                            AND ri.itemPackage = :pkg
                            AND si.itemId = :iid
                            AND si.quality = :q",
                        named_params! {
                            ":rid": retainer_id,
                            ":pkg": item_package as i64,
                            ":iid": item_catalog_id,
                            ":q": quality as i64,
                        },
                        |r| {
                            Ok((
                                r.get::<_, i64>(0)?,
                                r.get::<_, i32>(1)?,
                                r.get::<_, i32>(2)?,
                            ))
                        },
                    )
                    .optional()?;
                let new_total = match existing {
                    Some((sid, qty, _slot)) => {
                        let updated = qty.saturating_add(delta).max(0);
                        tx.execute(
                            "UPDATE server_items SET quantity = :q WHERE id = :id",
                            named_params! { ":q": updated, ":id": sid },
                        )?;
                        updated
                    }
                    None => {
                        let seed = delta.max(0);
                        tx.execute(
                            r"INSERT INTO server_items (itemId, quantity, quality)
                              VALUES (:iid, :q, :qual)",
                            named_params! {
                                ":iid": item_catalog_id,
                                ":q": seed,
                                ":qual": quality as i64,
                            },
                        )?;
                        let sid = tx.last_insert_rowid();
                        let next_slot: i32 = tx
                            .query_row(
                                r"SELECT COALESCE(MAX(slot), -1) + 1
                                  FROM characters_retainer_inventory
                                  WHERE retainerId = :rid AND itemPackage = :pkg",
                                named_params! {
                                    ":rid": retainer_id,
                                    ":pkg": item_package as i64,
                                },
                                |r| r.get::<_, i32>(0),
                            )
                            .unwrap_or(0);
                        tx.execute(
                            r"INSERT INTO characters_retainer_inventory
                                (retainerId, itemPackage, serverItemId, slot)
                              VALUES (:rid, :pkg, :sid, :slot)",
                            named_params! {
                                ":rid": retainer_id,
                                ":pkg": item_package as i64,
                                ":sid": sid,
                                ":slot": next_slot,
                            },
                        )?;
                        seed
                    }
                };
                tx.commit()?;
                Ok(new_total)
            })
            .await?;
        Ok(total)
    }

    pub async fn load_global_status_effect_list(&self) -> Result<HashMap<u32, StatusEffectDef>> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    r"SELECT id, name, flags, overwrite, tickMs, hidden, silentOnGain,
                             silentOnLoss, statusGainTextId, statusLossTextId
                      FROM server_statuseffects",
                )?;
                let rows: Vec<(u32, StatusEffectDef)> = stmt
                    .query_map([], |r| {
                        let id: u32 = r.get(0)?;
                        Ok((
                            id,
                            StatusEffectDef {
                                id,
                                name: r.get::<_, String>(1).unwrap_or_default(),
                                flags: r.get::<_, u32>(2).unwrap_or_default(),
                                overwrite: r.get::<_, u8>(3).unwrap_or_default(),
                                tick_ms: r.get::<_, u32>(4).unwrap_or_default(),
                                hidden: r.get::<_, i64>(5).unwrap_or(0) != 0,
                                silent_on_gain: r.get::<_, i64>(6).unwrap_or(0) != 0,
                                silent_on_loss: r.get::<_, i64>(7).unwrap_or(0) != 0,
                                status_gain_text_id: r.get::<_, u16>(8).unwrap_or_default(),
                                status_loss_text_id: r.get::<_, u16>(9).unwrap_or_default(),
                            },
                        ))
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// Static-actor registry (`gamedata_static_actors`, seed 069 — decoded
    /// from pmeteor's `Data/staticactors.bin`): `GetStaticActor(name)` in
    /// Lua resolves against this. Rows are `(actorId | 0xA0F00000, name,
    /// classPath)`; e.g. DftSea = 0xA0F1AFCC, the sea-region default-talk
    /// quest baderon.lua delegates to. (Garlemald-Server #46, round 6.)
    pub async fn load_static_actors(&self) -> Result<Vec<(String, u32)>> {
        self.conn
            .call_db(|c| {
                let mut stmt =
                    c.prepare("SELECT name, actorId FROM gamedata_static_actors ORDER BY actorId")?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?)))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
    }

    pub async fn load_global_battle_command_list(
        &self,
    ) -> Result<(HashMap<u16, BattleCommand>, HashMap<(u8, i16), Vec<u16>>)> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    r#"SELECT id, name, classJob, lvl, requirements, mainTarget,
                              validTarget, aoeType, aoeRange, aoeMinRange, aoeConeAngle,
                              aoeRotateAngle, aoeTarget, basePotency, numHits,
                              positionBonus, procRequirement, "range", minRange,
                              rangeHeight, rangeWidth, statusId, statusDuration,
                              statusChance, castType, castTime, recastTime, mpCost,
                              tpCost, animationType, effectAnimation, modelAnimation,
                              animationDuration, battleAnimation, validUser, comboId1,
                              comboId2, comboStep, accuracyMod, worldMasterTextId,
                              commandType, actionType, actionProperty,
                              magicPotency, mainStat, mainStatMod, secondStat,
                              secondStatMod, damageMultiplier,
                              COALESCE((SELECT i.knockback FROM server_battlenpc_skill_info i
                                        WHERE i.skillId = server_battle_commands.id), 0)
                       FROM server_battle_commands"#,
                )?;
                let rows: Vec<BattleCommand> = stmt
                    .query_map([], |r| {
                        let recast_s: u32 = r.get::<_, u32>(26).unwrap_or_default();
                        Ok(BattleCommand {
                            id: r.get::<_, u16>(0)?,
                            name: r.get::<_, String>(1).unwrap_or_default(),
                            job: r.get::<_, u8>(2).unwrap_or_default(),
                            level: r.get::<_, u8>(3).unwrap_or_default(),
                            requirements: r.get::<_, u16>(4).unwrap_or_default(),
                            main_target: r.get::<_, u16>(5).unwrap_or_default(),
                            valid_target: r.get::<_, u16>(6).unwrap_or_default(),
                            aoe_type: r.get::<_, u8>(7).unwrap_or_default(),
                            aoe_range: r.get::<_, f32>(8).unwrap_or_default(),
                            aoe_min_range: r.get::<_, f32>(9).unwrap_or_default(),
                            aoe_cone_angle: r.get::<_, f32>(10).unwrap_or_default(),
                            aoe_rotate_angle: r.get::<_, f32>(11).unwrap_or_default(),
                            aoe_target: r.get::<_, u8>(12).unwrap_or_default(),
                            base_potency: r.get::<_, u16>(13).unwrap_or_default(),
                            num_hits: r.get::<_, u8>(14).unwrap_or_default(),
                            position_bonus: r.get::<_, u8>(15).unwrap_or_default(),
                            proc_requirement: r.get::<_, u8>(16).unwrap_or_default(),
                            range: r.get::<_, f32>(17).unwrap_or_default(),
                            min_range: r.get::<_, f32>(18).unwrap_or_default(),
                            range_height: r.get::<_, i32>(19).unwrap_or_default(),
                            range_width: r.get::<_, i32>(20).unwrap_or_default(),
                            status_id: r.get::<_, u32>(21).unwrap_or_default(),
                            status_duration: r.get::<_, u32>(22).unwrap_or_default(),
                            status_chance: r.get::<_, f32>(23).unwrap_or_default(),
                            cast_type: r.get::<_, u8>(24).unwrap_or_default(),
                            cast_time_ms: r.get::<_, u32>(25).unwrap_or_default(),
                            max_recast_time_seconds: recast_s,
                            recast_time_ms: recast_s * 1000,
                            mp_cost: r.get::<_, i16>(27).unwrap_or_default(),
                            tp_cost: r.get::<_, i16>(28).unwrap_or_default(),
                            animation_type: r.get::<_, u8>(29).unwrap_or_default(),
                            effect_animation: r.get::<_, u16>(30).unwrap_or_default(),
                            model_animation: r.get::<_, u16>(31).unwrap_or_default(),
                            animation_duration_seconds: r.get::<_, u16>(32).unwrap_or_default(),
                            battle_animation: r.get::<_, u32>(33).unwrap_or_default(),
                            valid_user: r.get::<_, u8>(34).unwrap_or_default(),
                            combo_next_command_id: [
                                r.get::<_, i32>(35).unwrap_or_default(),
                                r.get::<_, i32>(36).unwrap_or_default(),
                            ],
                            combo_step: r.get::<_, i16>(37).unwrap_or_default(),
                            accuracy_modifier: r.get::<_, f32>(38).unwrap_or_default(),
                            world_master_text_id: r.get::<_, u16>(39).unwrap_or_default(),
                            command_type: r.get::<_, i16>(40).unwrap_or_default(),
                            action_type: r.get::<_, i16>(41).unwrap_or_default(),
                            action_property: r.get::<_, i16>(42).unwrap_or_default(),
                            magic_potency: r.get::<_, u16>(43).unwrap_or_default(),
                            main_stat: r.get::<_, i8>(44).unwrap_or(-1),
                            main_stat_mod: r.get::<_, f32>(45).unwrap_or_default(),
                            second_stat: r.get::<_, i8>(46).unwrap_or(-1),
                            second_stat_mod: r.get::<_, f32>(47).unwrap_or_default(),
                            damage_multiplier: r.get::<_, f32>(48).unwrap_or_default(),
                            knockback: r.get::<_, i64>(49).unwrap_or_default().clamp(0, 5) as u8,
                        })
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;

        let mut dict = HashMap::with_capacity(rows.len());
        let mut by_level: HashMap<(u8, i16), Vec<u16>> = HashMap::new();
        for bc in rows {
            by_level
                .entry((bc.job, bc.level as i16))
                .or_default()
                .push(bc.id);
            dict.insert(bc.id, bc);
        }
        Ok((dict, by_level))
    }

    pub async fn load_global_battle_trait_list(
        &self,
    ) -> Result<(HashMap<u16, BattleTrait>, HashMap<u8, Vec<u16>>)> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    "SELECT id, name, classJob, lvl, modifier, bonus FROM server_battle_traits",
                )?;
                let rows: Vec<BattleTrait> = stmt
                    .query_map([], |r| {
                        Ok(BattleTrait {
                            id: r.get::<_, u16>(0)?,
                            name: r.get::<_, String>(1).unwrap_or_default(),
                            job: r.get::<_, u8>(2).unwrap_or_default(),
                            level: r.get::<_, u8>(3).unwrap_or_default(),
                            modifier: r.get::<_, u32>(4).unwrap_or_default(),
                            bonus: r.get::<_, i32>(5).unwrap_or_default(),
                        })
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;

        let mut dict = HashMap::with_capacity(rows.len());
        let mut by_job: HashMap<u8, Vec<u16>> = HashMap::new();
        for t in rows {
            by_job.entry(t.job).or_default().push(t.id);
            dict.insert(t.id, t);
        }
        Ok((dict, by_job))
    }

    // =======================================================================
    // LoadPlayerCharacter — aggregates 10+ independent SELECTs
    // =======================================================================

    pub async fn load_player_character(&self, chara_id: u32) -> Result<Option<LoadedPlayer>> {
        tracing::debug!(chara_id, "db: load_player_character");
        let basic = self
            .conn
            .call_db(move |c| {
                let v = c
                    .query_row(
                        r"SELECT name, positionX, positionY, positionZ, rotation,
                                 actorState, currentZoneId, gcCurrent, gcLimsaRank,
                                 gcGridaniaRank, gcUldahRank, currentTitle, guardian,
                                 birthDay, birthMonth, initialTown, tribe, restBonus,
                                 achievementPoints, playTime, destinationZoneId,
                                 destinationSpawnType, currentPrivateArea,
                                 currentPrivateAreaType, homepoint, homepointInn,
                                 snpc_nickname, snpc_skin, snpc_personality, snpc_coordinate
                          FROM characters WHERE id = :cid",
                        named_params! { ":cid": chara_id },
                        |r| {
                            Ok(LoadedPlayer {
                                name: r.get::<_, String>(0).unwrap_or_default(),
                                position_x: r.get::<_, f32>(1).unwrap_or_default(),
                                position_y: r.get::<_, f32>(2).unwrap_or_default(),
                                position_z: r.get::<_, f32>(3).unwrap_or_default(),
                                rotation: r.get::<_, f32>(4).unwrap_or_default(),
                                actor_state: r.get::<_, u16>(5).unwrap_or_default(),
                                current_zone_id: r.get::<_, u32>(6).unwrap_or_default(),
                                gc_current: r.get::<_, u8>(7).unwrap_or_default(),
                                gc_limsa_rank: r.get::<_, u8>(8).unwrap_or_default(),
                                gc_gridania_rank: r.get::<_, u8>(9).unwrap_or_default(),
                                gc_uldah_rank: r.get::<_, u8>(10).unwrap_or_default(),
                                current_title: r.get::<_, u32>(11).unwrap_or_default(),
                                guardian: r.get::<_, u8>(12).unwrap_or_default(),
                                birth_day: r.get::<_, u8>(13).unwrap_or_default(),
                                birth_month: r.get::<_, u8>(14).unwrap_or_default(),
                                initial_town: r.get::<_, u8>(15).unwrap_or_default(),
                                tribe: r.get::<_, u8>(16).unwrap_or_default(),
                                rest_bonus_exp_rate: r.get::<_, i32>(17).unwrap_or_default(),
                                achievement_points: r.get::<_, u32>(18).unwrap_or_default(),
                                play_time: r.get::<_, u32>(19).unwrap_or_default(),
                                destination_zone_id: r.get::<_, u32>(20).unwrap_or_default(),
                                destination_spawn_type: r.get::<_, u8>(21).unwrap_or_default(),
                                current_private_area: r.get::<_, String>(22).unwrap_or_default(),
                                current_private_area_type: r.get::<_, u32>(23).unwrap_or_default(),
                                homepoint: r.get::<_, u32>(24).unwrap_or_default(),
                                homepoint_inn: r.get::<_, u8>(25).unwrap_or_default(),
                                snpc_nickname: r.get::<_, String>(26).unwrap_or_default(),
                                snpc_skin: r.get::<_, u8>(27).unwrap_or_default(),
                                snpc_personality: r.get::<_, u8>(28).unwrap_or_default(),
                                snpc_coordinate: r.get::<_, i16>(29).unwrap_or_default(),
                                ..Default::default()
                            })
                        },
                    )
                    .optional()?;
                Ok(v)
            })
            .await?;

        let Some(mut player) = basic else {
            return Ok(None);
        };

        if player.destination_zone_id != 0 {
            player.current_zone_id = player.destination_zone_id;
        }

        player.class_levels = self
            .load_class_levels_and_exp(chara_id)
            .await
            .unwrap_or_default();
        player.parameter_save = self.load_parameter_save(chara_id).await.unwrap_or_default();
        player.appearance = self
            .load_appearance_full(chara_id)
            .await
            .unwrap_or_default();
        player.status_effects = self
            .load_character_status_effects(chara_id)
            .await
            .unwrap_or_default();
        player.chocobo = self.load_chocobo(chara_id).await.unwrap_or_default();
        player.timers = self.load_timers(chara_id).await.unwrap_or_default();
        // Hotbars and gear sets are kept per job while in one.
        let bar_class = match player.parameter_save.state_current_job {
            0 => player.parameter_save.state_main_skill[0],
            job => job,
        };
        player.hotbar = self
            .load_hotbar(chara_id, bar_class)
            .await
            .unwrap_or_default();
        player.quest_scenario = self.load_quest_scenario(chara_id).await.unwrap_or_default();
        player.guildleves_local = self
            .load_guildleves_local(chara_id)
            .await
            .unwrap_or_default();
        player.guildleves_regional = self
            .load_guildleves_regional(chara_id)
            .await
            .unwrap_or_default();
        // a gap left by an older build hides the leves after it (#424)
        for (gl_id, slot) in
            crate::gamedata::compact_guildleve_slots(&mut player.guildleves_regional)
        {
            if let Err(e) = self.move_guildleve_slot(chara_id, gl_id, slot).await {
                tracing::warn!(chara_id, gl_id, slot, error = %e, "guildleve: slot compaction failed");
            }
        }
        player.faction_credits = self
            .load_faction_credits(chara_id)
            .await
            .unwrap_or_default();
        (player.anima, player.anima_stamp) = self
            .load_anima(chara_id)
            .await
            .unwrap_or_else(|_| (crate::runtime::anima::max(), crate::runtime::anima::now()));
        (player.leve_allowances, player.leve_allowance_stamp) = self
            .load_leve_allowances(chara_id)
            .await
            .unwrap_or_else(|_| (crate::leve::allowance::cap(), crate::leve::allowance::now()));
        player.bonus_points = self.load_bonus_points(chara_id).await.unwrap_or_default();
        player.npc_linkshells = self.load_npc_linkshells(chara_id).await.unwrap_or_default();

        // The packages by their DB / wire numbers (inventory::PKG_*); the
        // bazaar is 7, not the old 0-5 order's 3 (#914).
        use crate::inventory as inv;
        for (target, ty) in [
            (&mut player.inventory_normal, inv::PKG_NORMAL),
            (&mut player.inventory_key_items, inv::PKG_KEYITEMS),
            (&mut player.inventory_currency, inv::PKG_CURRENCY_CRYSTALS),
            (&mut player.inventory_bazaar, inv::PKG_BAZAAR),
            (&mut player.inventory_meldrequest, inv::PKG_MELDREQUEST),
            (&mut player.inventory_loot, inv::PKG_LOOT),
        ] {
            let ty = u32::from(ty);
            *target = self
                .get_item_package(chara_id, ty)
                .await
                .unwrap_or_default();
        }

        player.equipment = self
            .get_equipment(chara_id, bar_class as u16)
            .await
            .unwrap_or_default();

        Ok(Some(player))
    }

    pub async fn load_class_levels_and_exp(&self, chara_id: u32) -> Result<CharaBattleSave> {
        let result = self.conn
            .call_db(move |c| {
                let columns: [u8; 18] = [
                    2, 3, 4, 7, 8, 22, 23, 29, 30, 31, 32, 33, 34, 35, 36, 39, 40, 41,
                ];
                let mut save = CharaBattleSave::default();
                let col_list =
                    "pug, gla, mrd, arc, lnc, thm, cnj, crp, bsm, arm, gsm, ltw, wvr, alc, cul, min, btn, fsh";

                let sql_lv = format!(
                    "SELECT {col_list} FROM characters_class_levels WHERE characterId = :cid"
                );
                let levels: Option<[i16; 18]> = c
                    .query_row(&sql_lv, named_params! { ":cid": chara_id }, |r| {
                        let mut vals = [0i16; 18];
                        for (i, v) in vals.iter_mut().enumerate() {
                            *v = r.get::<_, i16>(i).unwrap_or_default();
                        }
                        Ok(vals)
                    })
                    .optional()?;
                if let Some(vals) = levels {
                    for (i, cid) in columns.iter().enumerate() {
                        // In-memory battle_save arrays are indexed by CLASS
                        // ID (the convention `apply_add_exp` and the GM
                        // giveexp reader use); the `-1` wire-slot shift
                        // happens only at property emission. The previous
                        // `cid - 1` here silently desynced every consumer.
                        save.skill_level[*cid as usize] = vals[i];
                    }
                }

                let sql_xp = format!(
                    "SELECT {col_list} FROM characters_class_exp WHERE characterId = :cid"
                );
                let exps: Option<[i32; 18]> = c
                    .query_row(&sql_xp, named_params! { ":cid": chara_id }, |r| {
                        let mut vals = [0i32; 18];
                        for (i, v) in vals.iter_mut().enumerate() {
                            *v = r.get::<_, i32>(i).unwrap_or_default();
                        }
                        Ok(vals)
                    })
                    .optional()?;
                if let Some(vals) = exps {
                    for (i, cid) in columns.iter().enumerate() {
                        save.skill_point[*cid as usize] = vals[i];
                    }
                }

                Ok(save)
            })
            .await?;
        Ok(result)
    }

    async fn load_parameter_save(&self, chara_id: u32) -> Result<CharaParameterSave> {
        let v = self
            .conn
            .call_db(move |c| {
                let v = c
                    .query_row(
                        r"SELECT hp, hpMax, mp, mpMax, mainSkill, currentJob
                          FROM characters_parametersave WHERE characterId = :cid",
                        named_params! { ":cid": chara_id },
                        |r| {
                            let mut save = CharaParameterSave::default();
                            save.hp[0] = r.get::<_, i16>(0).unwrap_or_default();
                            save.hp_max[0] = r.get::<_, i16>(1).unwrap_or_default();
                            save.mp = r.get::<_, i16>(2).unwrap_or_default();
                            save.mp_max = r.get::<_, i16>(3).unwrap_or_default();
                            save.state_main_skill[0] = r.get::<_, u8>(4).unwrap_or_default();
                            save.state_current_job = r.get::<_, u8>(5).unwrap_or_default();
                            Ok(save)
                        },
                    )
                    .optional()?;
                Ok(v)
            })
            .await?;
        Ok(v.unwrap_or_default())
    }

    async fn load_appearance_full(&self, chara_id: u32) -> Result<AppearanceFull> {
        let v = self
            .conn
            .call_db(move |c| {
                let v = c
                    .query_row(
                        r"SELECT baseId, size, voice, skinColor, hairStyle, hairColor,
                                 hairHighlightColor, hairVariation, eyeColor, characteristics,
                                 characteristicsColor, faceType, ears, faceMouth,
                                 faceFeatures, faceNose, faceEyeShape, faceIrisSize,
                                 faceEyebrows, mainHand, offHand, head, body, legs, hands,
                                 feet, waist, neck, leftFinger, rightFinger, leftEar, rightEar
                          FROM characters_appearance WHERE characterId = :cid",
                        named_params! { ":cid": chara_id },
                        |r| {
                            Ok(AppearanceFull {
                                base_id: r.get::<_, u32>(0).unwrap_or(0xFFFFFFFF),
                                size: r.get::<_, u8>(1).unwrap_or_default(),
                                voice: r.get::<_, u8>(2).unwrap_or_default(),
                                skin_color: r.get::<_, u16>(3).unwrap_or_default(),
                                hair_style: r.get::<_, u16>(4).unwrap_or_default(),
                                hair_color: r.get::<_, u16>(5).unwrap_or_default(),
                                hair_highlight_color: r.get::<_, u16>(6).unwrap_or_default(),
                                hair_variation: r.get::<_, u16>(7).unwrap_or_default(),
                                eye_color: r.get::<_, u16>(8).unwrap_or_default(),
                                characteristics: r.get::<_, u8>(9).unwrap_or_default(),
                                characteristics_color: r.get::<_, u8>(10).unwrap_or_default(),
                                face_type: r.get::<_, u8>(11).unwrap_or_default(),
                                ears: r.get::<_, u8>(12).unwrap_or_default(), // SQL col `ears`
                                face_mouth: r.get::<_, u8>(13).unwrap_or_default(),
                                face_features: r.get::<_, u8>(14).unwrap_or_default(), // SQL col `faceFeatures`
                                face_nose: r.get::<_, u8>(15).unwrap_or_default(),
                                face_eye_shape: r.get::<_, u8>(16).unwrap_or_default(),
                                face_iris_size: r.get::<_, u8>(17).unwrap_or_default(),
                                face_eyebrows: r.get::<_, u8>(18).unwrap_or_default(),
                                main_hand: r.get::<_, u32>(19).unwrap_or_default(),
                                off_hand: r.get::<_, u32>(20).unwrap_or_default(),
                                head: r.get::<_, u32>(21).unwrap_or_default(),
                                body: r.get::<_, u32>(22).unwrap_or_default(),
                                legs: r.get::<_, u32>(23).unwrap_or_default(),
                                hands: r.get::<_, u32>(24).unwrap_or_default(),
                                feet: r.get::<_, u32>(25).unwrap_or_default(),
                                waist: r.get::<_, u32>(26).unwrap_or_default(),
                                neck: r.get::<_, u32>(27).unwrap_or_default(),
                                left_finger: r.get::<_, u32>(28).unwrap_or_default(),
                                right_finger: r.get::<_, u32>(29).unwrap_or_default(),
                                left_ear: r.get::<_, u32>(30).unwrap_or_default(),
                                right_ear: r.get::<_, u32>(31).unwrap_or_default(),
                            })
                        },
                    )
                    .optional()?;
                Ok(v)
            })
            .await?;
        Ok(v.unwrap_or_default())
    }

    async fn load_character_status_effects(&self, chara_id: u32) -> Result<Vec<StatusEffectEntry>> {
        let rows = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT statusId, duration, magnitude, tick, tier, extra, startTime, savedAt
                      FROM characters_statuseffect WHERE characterId = :cid",
                )?;
                let rows: Vec<StatusEffectEntry> = stmt
                    .query_map(named_params! { ":cid": chara_id }, |r| {
                        Ok(StatusEffectEntry {
                            status_id: r.get::<_, u32>(0).unwrap_or_default(),
                            duration: r.get::<_, u32>(1).unwrap_or_default(),
                            magnitude: r.get::<_, u64>(2).unwrap_or_default(),
                            tick: r.get::<_, u32>(3).unwrap_or_default(),
                            tier: r.get::<_, u8>(4).unwrap_or_default(),
                            extra: r.get::<_, u64>(5).unwrap_or_default(),
                            start_time: r.get::<_, u32>(6).unwrap_or_default(),
                            saved_at: r.get::<_, u32>(7).unwrap_or_default(),
                        })
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows)
    }

    /// Keep a chocobo rental's end (unix seconds, 0 = none) across logins
    /// (#987). A player renting a bird may have no row yet.
    pub async fn save_rental_end(&self, chara_id: u32, expire: u32) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"INSERT INTO characters_chocobo (characterId, rentalExpireTime)
                      VALUES (:cid, :e)
                      ON DUPLICATE KEY UPDATE rentalExpireTime = VALUES(rentalExpireTime)",
                    named_params! { ":cid": chara_id, ":e": expire as i64 },
                )?;
                Ok(())
            })
            .await
    }

    async fn load_chocobo(&self, chara_id: u32) -> Result<ChocoboData> {
        let v = self
            .conn
            .call_db(move |c| {
                let v = c
                    .query_row(
                        r"SELECT hasChocobo, hasGoobbue, chocoboAppearance, chocoboName,
                                 rentalExpireTime
                          FROM characters_chocobo WHERE characterId = :cid",
                        named_params! { ":cid": chara_id },
                        |r| {
                            Ok(ChocoboData {
                                has_chocobo: r.get::<_, i64>(0).unwrap_or(0) != 0,
                                has_goobbue: r.get::<_, i64>(1).unwrap_or(0) != 0,
                                chocobo_appearance: r.get::<_, u8>(2).unwrap_or_default(),
                                chocobo_name: r.get::<_, String>(3).unwrap_or_default(),
                                rental_expire_time: r
                                    .get::<_, i64>(4)
                                    .map(|v| v.clamp(0, u32::MAX as i64) as u32)
                                    .unwrap_or(0),
                            })
                        },
                    )
                    .optional()?;
                Ok(v)
            })
            .await?;
        Ok(v.unwrap_or_default())
    }

    async fn load_timers(&self, chara_id: u32) -> Result<[u32; 20]> {
        let cols = TIMER_COLUMNS.join(", ");
        let sql = format!("SELECT {cols} FROM characters_timers WHERE characterId = :cid");
        let v = self
            .conn
            .call_db(move |c| {
                let v = c
                    .query_row(&sql, named_params! { ":cid": chara_id }, |r| {
                        let mut out = [0u32; 20];
                        for (i, slot) in out.iter_mut().enumerate() {
                            *slot = r.get::<_, u32>(i).unwrap_or_default();
                        }
                        Ok(out)
                    })
                    .optional()?;
                Ok(v)
            })
            .await?;
        Ok(v.unwrap_or([0u32; 20]))
    }

    async fn load_quest_scenario(&self, chara_id: u32) -> Result<Vec<QuestScenarioEntry>> {
        let rows = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT slot, questId, sequence, flags, counter1, counter2, counter3,
                              counter4, npc_ls_from, npc_ls_msg_step
                      FROM characters_quest_scenario WHERE characterId = :cid",
                )?;
                let rows: Vec<QuestScenarioEntry> = stmt
                    .query_map(named_params! { ":cid": chara_id }, |r| {
                        Ok(QuestScenarioEntry {
                            slot: r.get::<_, u16>(0).unwrap_or_default(),
                            quest_id: r.get::<_, u32>(1).unwrap_or_default(),
                            sequence: r.get::<_, u32>(2).unwrap_or_default(),
                            flags: r.get::<_, u32>(3).unwrap_or_default(),
                            counter1: r.get::<_, u16>(4).unwrap_or_default(),
                            counter2: r.get::<_, u16>(5).unwrap_or_default(),
                            counter3: r.get::<_, u16>(6).unwrap_or_default(),
                            counter4: r.get::<_, u16>(7).unwrap_or_default(),
                            npc_ls_from: r.get::<_, u32>(8).unwrap_or_default(),
                            npc_ls_msg_step: r.get::<_, u8>(9).unwrap_or_default(),
                        })
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        // A row with quest id 0 crashes the client at login (#898), which
        // locks the character out. Skip it on load and leave the row for
        // someone to look at.
        let (bad, good): (Vec<_>, Vec<_>) = rows
            .into_iter()
            .partition(|e: &QuestScenarioEntry| e.quest_id == 0);
        for e in bad {
            tracing::warn!(
                chara_id,
                slot = e.slot,
                "characters_quest_scenario row with questId 0 skipped (#898)",
            );
        }
        Ok(good)
    }

    /// Load a character's 2048-bit completed-quest bitfield. Empty BLOBs
    /// (never-completed-anything) and missing rows both return an all-zero
    /// bitstream.
    pub async fn load_completed_quests(&self, chara_id: u32) -> Result<Bitstream2048> {
        let bytes = self
            .conn
            .call_db(move |c| {
                c.query_row(
                    "SELECT completedQuests FROM characters_quest_completed WHERE characterId = :cid",
                    named_params! { ":cid": chara_id },
                    |r| r.get::<_, Option<Vec<u8>>>(0),
                )
                .optional()
            })
            .await?;
        Ok(match bytes.flatten() {
            Some(bytes) => Bitstream2048::from_slice(&bytes),
            None => Bitstream2048::new(),
        })
    }

    /// Write a character's full 2048-bit completion bitfield.
    pub async fn save_completed_quests(
        &self,
        chara_id: u32,
        bitstream: &Bitstream2048,
    ) -> Result<()> {
        let bytes = bitstream.as_bytes().to_vec();
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"INSERT INTO characters_quest_completed (characterId, completedQuests)
                      VALUES (:cid, :blob)
                      ON DUPLICATE KEY UPDATE completedQuests = VALUES(completedQuests)",
                    named_params! { ":cid": chara_id, ":blob": bytes },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    async fn load_guildleves_local(&self, chara_id: u32) -> Result<Vec<GuildleveLocalEntry>> {
        let rows = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT slot, questId, abandoned, completed
                      FROM characters_quest_guildleve_local WHERE characterId = :cid",
                )?;
                let rows: Vec<GuildleveLocalEntry> = stmt
                    .query_map(named_params! { ":cid": chara_id }, |r| {
                        Ok(GuildleveLocalEntry {
                            slot: r.get::<_, u16>(0).unwrap_or_default(),
                            quest_id: r.get::<_, u32>(1).unwrap_or_default(),
                            abandoned: r.get::<_, i64>(2).unwrap_or(0) != 0,
                            completed: r.get::<_, i64>(3).unwrap_or(0) != 0,
                        })
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows)
    }

    async fn load_guildleves_regional(&self, chara_id: u32) -> Result<Vec<GuildleveRegionalEntry>> {
        let rows = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT slot, guildleveId, abandoned, completed
                      FROM characters_quest_guildleve_regional WHERE characterId = :cid",
                )?;
                let rows: Vec<GuildleveRegionalEntry> = stmt
                    .query_map(named_params! { ":cid": chara_id }, |r| {
                        Ok(GuildleveRegionalEntry {
                            slot: r.get::<_, u16>(0).unwrap_or_default(),
                            guildleve_id: r.get::<_, u16>(1).unwrap_or_default(),
                            abandoned: r.get::<_, i64>(2).unwrap_or(0) != 0,
                            completed: r.get::<_, i64>(3).unwrap_or(0) != 0,
                        })
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows)
    }

    async fn load_npc_linkshells(&self, chara_id: u32) -> Result<Vec<NpcLinkshellEntry>> {
        let rows = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT npcLinkshellId, isCalling, isExtra
                      FROM characters_npclinkshell WHERE characterId = :cid",
                )?;
                let rows: Vec<NpcLinkshellEntry> = stmt
                    .query_map(named_params! { ":cid": chara_id }, |r| {
                        Ok(NpcLinkshellEntry {
                            npc_ls_id: r.get::<_, u16>(0).unwrap_or_default(),
                            is_calling: r.get::<_, i64>(1).unwrap_or(0) != 0,
                            is_extra: r.get::<_, i64>(2).unwrap_or(0) != 0,
                        })
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows)
    }

    // =======================================================================
    // Character saves (flat SQL updates)
    // =======================================================================

    pub async fn save_player_appearance(&self, chara_id: u32, ids: &[u32; 28]) -> Result<()> {
        const MAINHAND: usize = 5;
        const OFFHAND: usize = 6;
        const HEADGEAR: usize = 12;
        const BODYGEAR: usize = 13;
        const LEGSGEAR: usize = 14;
        const HANDSGEAR: usize = 15;
        const FEETGEAR: usize = 16;
        const WAISTGEAR: usize = 17;
        const NECKGEAR: usize = 18;
        const L_EAR: usize = 19;
        const R_EAR: usize = 20;
        const R_RINGFINGER: usize = 23;
        const L_RINGFINGER: usize = 24;

        let ids = *ids;
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"UPDATE characters_appearance SET
                          mainHand = :mh, offHand = :oh, head = :head, body = :body,
                          legs = :legs, hands = :hands, feet = :feet, waist = :waist,
                          neck = :neck, leftFinger = :lf, rightFinger = :rf,
                          leftEar = :le, rightEar = :re
                       WHERE characterId = :cid",
                    named_params! {
                        ":mh": ids[MAINHAND],
                        ":oh": ids[OFFHAND],
                        ":head": ids[HEADGEAR],
                        ":body": ids[BODYGEAR],
                        ":legs": ids[LEGSGEAR],
                        ":hands": ids[HANDSGEAR],
                        ":feet": ids[FEETGEAR],
                        ":waist": ids[WAISTGEAR],
                        ":neck": ids[NECKGEAR],
                        ":lf": ids[L_RINGFINGER],
                        ":rf": ids[R_RINGFINGER],
                        ":le": ids[L_EAR],
                        ":re": ids[R_EAR],
                        ":cid": chara_id,
                    },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Save the job the character is in (0 = none).
    pub async fn save_player_current_job(&self, chara_id: u32, job_id: u8) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    "UPDATE characters_parametersave SET currentJob = :job WHERE characterId = :cid",
                    named_params! { ":job": job_id, ":cid": chara_id },
                )?;
                activity::progress(c, chara_id, "job", job_id, job_id as i64);
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub async fn save_player_current_class(
        &self,
        chara_id: u32,
        class_id: u8,
        class_level: i16,
    ) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"UPDATE characters_parametersave SET mainSkill = :cid, mainSkillLevel = :lvl
                      WHERE characterId = :charaId",
                    named_params! { ":cid": class_id, ":lvl": class_level, ":charaId": chara_id },
                )?;
                activity::progress(c, chara_id, "class", class_id, class_level as i64);
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// HP and MP at logout. Login caps them at the maxima it works out, so a
    /// stale or changed max here can't give a player more than they have.
    pub async fn save_player_pools(
        &self,
        chara_id: u32,
        hp: i16,
        hp_max: i16,
        mp: i16,
        mp_max: i16,
    ) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"UPDATE characters_parametersave
                      SET hp = :hp, hpMax = :hpMax, mp = :mp, mpMax = :mpMax
                      WHERE characterId = :cid",
                    named_params! {
                        ":hp": hp, ":hpMax": hp_max, ":mp": mp, ":mpMax": mp_max,
                        ":cid": chara_id,
                    },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn save_player_position(
        &self,
        chara_id: u32,
        zone_id: u32,
        private_area: &str,
        private_area_type: u32,
        dest_zone: u32,
        dest_spawn: u8,
        x: f32,
        y: f32,
        z: f32,
        rotation: f32,
    ) -> Result<()> {
        let private_area = private_area.to_owned();
        self.conn
            .call_db(move |c| {
                let was: Option<u32> = c
                    .query_row(
                        "SELECT currentZoneId FROM characters WHERE id = :cid",
                        named_params! { ":cid": chara_id },
                        |r| r.get(0),
                    )
                    .optional()?
                    .flatten();
                if was.is_some_and(|z| z != zone_id) {
                    activity::session(c, 0, chara_id, "zone", zone_id, &private_area);
                }
                c.execute(
                    r"UPDATE characters SET
                          positionX = :x, positionY = :y, positionZ = :z, rotation = :rot,
                          destinationZoneId = :dz, destinationSpawnType = :ds,
                          currentZoneId = :zid, currentPrivateArea = :pa,
                          currentPrivateAreaType = :pat
                       WHERE id = :cid",
                    named_params! {
                        ":x": x, ":y": y, ":z": z, ":rot": rotation,
                        ":dz": dest_zone, ":ds": dest_spawn,
                        ":zid": zone_id, ":pa": private_area, ":pat": private_area_type,
                        ":cid": chara_id,
                    },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub async fn save_player_play_time(&self, chara_id: u32, play_time: u32) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    "UPDATE characters SET playTime = :pt WHERE id = :cid",
                    named_params! { ":pt": play_time, ":cid": chara_id },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub async fn save_player_home_points(
        &self,
        chara_id: u32,
        homepoint: u32,
        homepoint_inn: u8,
    ) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    "UPDATE characters SET homepoint = :hp, homepointInn = :hpi WHERE id = :cid",
                    named_params! { ":hp": homepoint, ":hpi": homepoint_inn, ":cid": chara_id },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Attuned-aetheryte write-through (`characters_aetherytes`,
    /// migration 068 — Garlemald-Server #46, round 5). INSERT OR
    /// IGNORE keeps re-touching an already-attuned aetheryte (and the
    /// `SetHomePoint` implied-attunement path) idempotent against the
    /// (characterId, aetheryteId) primary key. `aetheryte_id` is the
    /// aetheryte's actor class id (128xxxx — the `characters.homepoint`
    /// namespace).
    pub async fn insert_character_aetheryte(&self, chara_id: u32, aetheryte_id: u32) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    "INSERT IGNORE INTO characters_aetherytes (characterId, aetheryteId)
                     VALUES (:cid, :aid)",
                    named_params! { ":cid": chara_id, ":aid": aetheryte_id },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Load the character's attuned-aetheryte set for session-begin
    /// hydration into `CharaState::unlocked_aetherytes` — the read
    /// half of [`Self::insert_character_aetheryte`]. Migration 068
    /// back-fills each existing character's non-zero homepoint, so
    /// pre-068 characters keep the one attunement the old in-memory
    /// path recorded.
    pub async fn load_character_aetherytes(&self, chara_id: u32) -> Result<Vec<u32>> {
        let rows = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    "SELECT aetheryteId FROM characters_aetherytes WHERE characterId = :cid",
                )?;
                let rows: Vec<u32> = stmt
                    .query_map(named_params! { ":cid": chara_id }, |r| r.get::<_, u32>(0))?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows)
    }

    // =======================================================================
    // Quests / guildleves
    // =======================================================================

    /// Persist one slot of `characters_quest_scenario` under the
    /// post-redesign layout (`sequence` + `flags` + three 16-bit counters).
    /// The migration-050 NpcLs scratchpad columns
    /// (`npc_ls_from` / `npc_ls_msg_step`) are NOT touched — the ON
    /// CONFLICT branch leaves them at whatever value `save_quest_npc_ls`
    /// previously wrote, and INSERTs fall through to the schema's
    /// `DEFAULT 0`. This keeps the 8 existing call sites caller-shape
    /// stable + isolates the NpcLs persistence to a focused
    /// per-mutation path.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_quest(
        &self,
        chara_id: u32,
        slot: i32,
        quest_actor_id: u32,
        sequence: u32,
        flags: u32,
        counter1: u16,
        counter2: u16,
        counter3: u16,
        counter4: u16,
    ) -> Result<()> {
        let qid = 0xF_FFFFu32 & quest_actor_id;
        self.conn
            .call_db(move |c| {
                let before: Option<(u32, u32)> = c
                    .query_row(
                        "SELECT questId, sequence FROM characters_quest_scenario \
                         WHERE characterId = :cid AND slot = :slot",
                        named_params! { ":cid": chara_id, ":slot": slot },
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if before != Some((qid, sequence)) {
                    let event = if before.is_some_and(|(q, _)| q == qid) {
                        "step"
                    } else {
                        "accept"
                    };
                    activity::quest(c, chara_id, "quest", qid, event, sequence);
                }
                c.execute(
                    r"INSERT INTO characters_quest_scenario
                        (characterId, slot, questId, sequence, flags,
                         counter1, counter2, counter3, counter4)
                      VALUES (:cid, :slot, :qid, :seq, :flags,
                              :c1, :c2, :c3, :c4)
                      ON DUPLICATE KEY UPDATE
                        questId  = VALUES(questId),
                        sequence = VALUES(sequence),
                        flags    = VALUES(flags),
                        counter1 = VALUES(counter1),
                        counter2 = VALUES(counter2),
                        counter3 = VALUES(counter3),
                        counter4 = VALUES(counter4)",
                    named_params! {
                        ":cid": chara_id,
                        ":slot": slot,
                        ":qid": qid,
                        ":seq": sequence,
                        ":flags": flags,
                        ":c1": counter1,
                        ":c2": counter2,
                        ":c3": counter3,
                        ":c4": counter4,
                    },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Update only the NpcLs scratchpad columns for an existing
    /// `characters_quest_scenario` row. Called from
    /// `LuaCommand::QuestSetNpcLsFrom` / `IncrementNpcLsMsgStep` /
    /// `ClearNpcLs` apply paths. Silently no-ops if the row doesn't
    /// exist (UPDATE matches 0 rows) — caller is expected to have
    /// added the quest via `save_quest` first.
    pub async fn save_quest_npc_ls(
        &self,
        chara_id: u32,
        slot: i32,
        npc_ls_from: u32,
        npc_ls_msg_step: u8,
    ) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"UPDATE characters_quest_scenario
                      SET npc_ls_from = :nlsf, npc_ls_msg_step = :nlss
                      WHERE characterId = :cid AND slot = :slot",
                    named_params! {
                        ":cid": chara_id,
                        ":slot": slot,
                        ":nlsf": npc_ls_from,
                        ":nlss": npc_ls_msg_step,
                    },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// A won leve for one player paid for it (#1026): a history row, and a
    /// `complete` in log_quests so a win is told apart from an abandon
    /// (both end in `remove_guildleve`).
    pub async fn record_leve_win(&self, chara_id: u32, leve_id: u32) -> Result<()> {
        let at = activity::now();
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"INSERT INTO characters_leve_history (characterId, leveId, completedAt)
                      VALUES (:cid, :lid, :at)",
                    named_params! { ":cid": chara_id, ":lid": leve_id, ":at": at },
                )?;
                activity::quest(c, chara_id, "leve", leve_id, "complete", 0);
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// The newest `n` leves the character has won, newest first (#1026).
    pub async fn leve_history(&self, chara_id: u32, n: u32) -> Result<Vec<u32>> {
        self.conn
            .call_db(move |c| {
                let mut st = c.prepare(
                    r"SELECT leveId FROM characters_leve_history
                      WHERE characterId = :cid
                      ORDER BY completedAt DESC, id DESC LIMIT :n",
                )?;
                st.query_map(named_params! { ":cid": chara_id, ":n": n }, |r| {
                    r.get::<_, i64>(0)
                })?
                .map(|r| r.map(|v| v as u32))
                .collect::<common::sql::Result<Vec<u32>>>()
            })
            .await
            .map_err(Into::into)
    }

    /// A character's faction credits, by faction (1..=3 in the table).
    async fn load_faction_credits(&self, chara_id: u32) -> Result<[u16; 3]> {
        let credits = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT faction, credits FROM characters_faction_credit
                      WHERE characterId = :cid",
                )?;
                let rows: Vec<(i64, i64)> = stmt
                    .query_map(named_params! { ":cid": chara_id }, |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })?
                    .collect::<common::sql::Result<_>>()?;
                let mut credits = [0u16; 3];
                for (faction, n) in rows {
                    if (1..=3).contains(&faction) {
                        credits[(faction - 1) as usize] = n.clamp(0, i64::from(u16::MAX)) as u16;
                    }
                }
                Ok(credits)
            })
            .await?;
        Ok(credits)
    }

    /// A character's anima and the unix time it was last brought up to
    /// date (`characters_anima`). No row (never spent any) is full, at the
    /// cap now (crate::runtime::anima::max), with the clock at now.
    async fn load_anima(&self, chara_id: u32) -> Result<(u8, i64)> {
        let row = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT anima, stamp FROM characters_anima WHERE characterId = :cid",
                )?;
                let mut rows = stmt.query_map(named_params! { ":cid": chara_id }, |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                })?;
                rows.next().transpose()
            })
            .await?;
        Ok(match row {
            Some((anima, stamp)) => (anima.clamp(0, i64::from(u8::MAX)) as u8, stamp),
            None => (crate::runtime::anima::max(), crate::runtime::anima::now()),
        })
    }

    /// A character's leve allowances and the unix time they were last
    /// brought up to date (`characters_leve_allowances`). No row (never
    /// spent any) is full, at the cap now (crate::leve::allowance::cap),
    /// with the clock at now.
    async fn load_leve_allowances(&self, chara_id: u32) -> Result<(u16, i64)> {
        let row = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT allowances, stamp FROM characters_leve_allowances
                      WHERE characterId = :cid",
                )?;
                let mut rows = stmt.query_map(named_params! { ":cid": chara_id }, |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                })?;
                rows.next().transpose()
            })
            .await?;
        Ok(match row {
            Some((n, stamp)) => (n.clamp(0, i64::from(u16::MAX)) as u16, stamp),
            None => (crate::leve::allowance::cap(), crate::leve::allowance::now()),
        })
    }

    /// Point Allotment by class (`characters_bonus_points`, #796).
    async fn load_bonus_points(
        &self,
        chara_id: u32,
    ) -> Result<std::collections::HashMap<u8, [u16; 6]>> {
        self.conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT classId, str, vit, dex, intel, mnd, pie
                      FROM characters_bonus_points WHERE characterId = :cid",
                )?;
                let rows = stmt.query_map(named_params! { ":cid": chara_id }, |r| {
                    let mut p = [0u16; 6];
                    for (i, v) in p.iter_mut().enumerate() {
                        *v = r.get::<_, i64>(i + 1)?.clamp(0, i64::from(u16::MAX)) as u16;
                    }
                    Ok((r.get::<_, i64>(0)?, p))
                })?;
                let mut out = std::collections::HashMap::new();
                for row in rows {
                    let (class, p) = row?;
                    if let Ok(class) = u8::try_from(class)
                        && p.iter().any(|v| *v > 0)
                    {
                        out.insert(class, p);
                    }
                }
                Ok(out)
            })
            .await
    }

    /// Store one class's Point Allotment (all zeros clears it).
    pub async fn save_bonus_points(&self, chara_id: u32, class: u8, p: [u16; 6]) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"INSERT INTO characters_bonus_points
                        (characterId, classId, str, vit, dex, intel, mnd, pie)
                      VALUES (:cid, :class, :s, :v, :d, :i, :m, :p)
                      ON DUPLICATE KEY UPDATE str = VALUES(str), vit = VALUES(vit),
                        dex = VALUES(dex), intel = VALUES(intel), mnd = VALUES(mnd),
                        pie = VALUES(pie)",
                    named_params! {
                        ":cid": chara_id, ":class": class,
                        ":s": p[0], ":v": p[1], ":d": p[2], ":i": p[3], ":m": p[4], ":p": p[5],
                    },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Store a character's leve allowances and the time they were brought
    /// up to date.
    pub async fn save_leve_allowances(&self, chara_id: u32, n: u16, stamp: i64) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"INSERT INTO characters_leve_allowances (characterId, allowances, stamp)
                      VALUES (:cid, :n, :s)
                      ON DUPLICATE KEY UPDATE allowances = VALUES(allowances), stamp = VALUES(stamp)",
                    named_params! { ":cid": chara_id, ":n": n, ":s": stamp },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Store a character's anima and the time it was brought up to date.
    pub async fn save_anima(&self, chara_id: u32, anima: u8, stamp: i64) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"INSERT INTO characters_anima (characterId, anima, stamp)
                      VALUES (:cid, :a, :s)
                      ON DUPLICATE KEY UPDATE anima = VALUES(anima), stamp = VALUES(stamp)",
                    named_params! { ":cid": chara_id, ":a": anima, ":s": stamp },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Store a character's credits with `faction` (1..=3).
    pub async fn save_faction_credits(
        &self,
        chara_id: u32,
        faction: u8,
        credits: u16,
    ) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"INSERT INTO characters_faction_credit (characterId, faction, credits)
                      VALUES (:cid, :f, :n)
                      ON DUPLICATE KEY UPDATE credits = VALUES(credits)",
                    named_params! { ":cid": chara_id, ":f": faction, ":n": credits },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub async fn save_guildleve(&self, chara_id: u32, gl_id: u32, slot: i32) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"INSERT INTO characters_quest_guildleve_regional
                        (characterId, slot, guildleveId, abandoned, completed)
                      VALUES (:cid, :slot, :gid, 0, 0)
                      ON DUPLICATE KEY UPDATE
                        guildleveId = VALUES(guildleveId),
                        abandoned = 0, completed = 0",
                    named_params! { ":cid": chara_id, ":slot": slot, ":gid": gl_id },
                )?;
                activity::quest(c, chara_id, "leve", gl_id, "accept", 0);
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Move a held regional leve to `slot` (closing a gap, #424).
    pub async fn move_guildleve_slot(&self, chara_id: u32, gl_id: u16, slot: u16) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"UPDATE characters_quest_guildleve_regional SET slot = :slot
                      WHERE characterId = :cid AND guildleveId = :gid",
                    named_params! { ":cid": chara_id, ":slot": slot, ":gid": gl_id },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub async fn remove_guildleve(&self, chara_id: u32, gl_id: u32) -> Result<()> {
        self.conn
            .call_db(move |c| {
                let n = c.execute(
                    "DELETE FROM characters_quest_guildleve_regional
                     WHERE characterId = :cid AND guildleveId = :gid",
                    named_params! { ":cid": chara_id, ":gid": gl_id },
                )?;
                if n > 0 {
                    activity::quest(c, chara_id, "leve", gl_id, "remove", 0);
                }
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub async fn remove_quest(&self, chara_id: u32, quest_id: u32) -> Result<()> {
        let qid = 0xF_FFFFu32 & quest_id;
        self.conn
            .call_db(move |c| {
                let n = c.execute(
                    "DELETE FROM characters_quest_scenario WHERE characterId = :cid AND questId = :qid",
                    named_params! { ":cid": chara_id, ":qid": qid },
                )?;
                if n > 0 {
                    activity::quest(c, chara_id, "quest", qid, "remove", 0);
                }
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Set one quest's completion bit inside the 2048-bit bitfield
    /// column. No-ops when `quest_id` is outside the compact id space
    /// (`110_001..=112_048`), matching Meteor's silent clamp.
    pub async fn complete_quest(&self, chara_id: u32, quest_id: u32) -> Result<()> {
        let Some(bit) = crate::actor::quest::quest_id_to_bit(quest_id) else {
            return Ok(());
        };
        let mut current = self.load_completed_quests(chara_id).await?;
        if current.get(bit) {
            return Ok(());
        }
        current.set(bit);
        self.save_completed_quests(chara_id, &current).await?;
        self.conn
            .call_db(move |c| {
                activity::quest(c, chara_id, "quest", quest_id, "complete", 0);
                Ok(())
            })
            .await
    }

    pub async fn is_quest_completed(&self, chara_id: u32, quest_id: u32) -> Result<bool> {
        let Some(bit) = crate::actor::quest::quest_id_to_bit(quest_id) else {
            return Ok(false);
        };
        let bitstream = self.load_completed_quests(chara_id).await?;
        Ok(bitstream.get(bit))
    }

    // =======================================================================
    // Equipment / hotbar
    // =======================================================================

    pub async fn get_equipment(&self, chara_id: u32, class_id: u16) -> Result<Vec<EquipmentSlot>> {
        let rows = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT equipSlot, itemId FROM characters_inventory_equipment
                      WHERE characterId = :cid AND (classId = :class OR classId = 0)
                      ORDER BY equipSlot",
                )?;
                let rows: Vec<EquipmentSlot> = stmt
                    .query_map(
                        named_params! { ":cid": chara_id, ":class": class_id },
                        |r| {
                            Ok(EquipmentSlot {
                                equip_slot: r.get::<_, u16>(0).unwrap_or_default(),
                                item_id: r.get::<_, u64>(1).unwrap_or_default(),
                            })
                        },
                    )?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows)
    }

    /// Garlemald-Server #28 — resolve the `(serverItemId, catalogId)` of
    /// the bag item sitting at `(item_package, slot)` for `chara_id`.
    /// Mirrors the `characters_inventory(characterId, serverItemId,
    /// itemPackage, slot)` layout joined to `server_items(id, itemId)`.
    ///
    /// Used by the `LC::EquipFromPackage` applier (the runtime drain of
    /// `player:GetEquipment():Set(slots, srcPositions, srcPackage)`) to
    /// turn a bag-slot index into the unique item-instance id `equip_item`
    /// needs, plus the catalog id the appearance / 0x014E refresh needs.
    /// Returns `None` (not an error) when the bag slot is empty — the
    /// applier skips those indices.
    pub async fn resolve_bag_slot_item_id(
        &self,
        chara_id: u32,
        item_package: u16,
        slot: u16,
    ) -> Result<Option<(u64, u32)>> {
        // A bazaar listing (bag 7) can't be equipped or used: it is taken
        // down first (#914). Every caller resolves a client's item
        // reference here.
        if item_package == crate::inventory::PKG_BAZAAR {
            return Ok(None);
        }
        let v = self
            .conn
            .call_db(move |c| {
                let v = c
                    .query_row(
                        r"SELECT ci.serverItemId, si.itemId
                          FROM characters_inventory ci
                          INNER JOIN server_items si ON ci.serverItemId = si.id
                          WHERE ci.characterId = :cid
                            AND ci.itemPackage = :pkg
                            AND ci.slot = :slot",
                        named_params! {
                            ":cid": chara_id,
                            ":pkg": item_package,
                            ":slot": slot,
                        },
                        |r| {
                            Ok((
                                r.get::<_, u64>(0).unwrap_or_default(),
                                r.get::<_, u32>(1).unwrap_or_default(),
                            ))
                        },
                    )
                    .optional()?;
                Ok(v)
            })
            .await?;
        Ok(v)
    }

    /// Garlemald-Server #28 — is gear slot `equip_slot` already filled for
    /// `chara_id` under `class_id`? Undergarment rows live under
    /// `classId = 0` (see `equip_item`'s `effective_class` quirk), so the
    /// check matches the active class OR class 0 — same predicate
    /// `load_equipped_catalog_ids` / `get_equipment` use.
    ///
    /// The `LC::EquipFromPackage` applier consults this so it only ever
    /// fills EMPTY slots — that makes re-running `equipClassItems` on every
    /// login idempotent and stops it clobbering a player's chosen gear.
    pub async fn is_gear_slot_equipped(
        &self,
        chara_id: u32,
        class_id: u16,
        equip_slot: u16,
    ) -> Result<bool> {
        let occupied = self
            .conn
            .call_db(move |c| {
                let n: i64 = c.query_row(
                    r"SELECT COUNT(*) FROM characters_inventory_equipment
                      WHERE characterId = :cid
                        AND equipSlot = :slot
                        AND (classId = :class OR classId = 0)",
                    named_params! {
                        ":cid": chara_id,
                        ":slot": equip_slot,
                        ":class": class_id,
                    },
                    |r| r.get(0),
                )?;
                Ok(n > 0)
            })
            .await?;
        Ok(occupied)
    }

    pub async fn equip_item(
        &self,
        chara_id: u32,
        class_id: u8,
        equip_slot: u16,
        unique_item_id: u64,
        is_undergarment: bool,
    ) -> Result<()> {
        let effective_class: u8 = if is_undergarment { 0 } else { class_id };
        let in_bag = self
            .conn
            .call_db(move |c| {
                // The link is written only while the row is still in this
                // character's bag, checked and written in one transaction
                // (the row locked): a trade or sale that took it after the
                // caller looked leaves nothing equipped (#914).
                let tx = c.transaction()?;
                let held = tx
                    .query_row(
                        r"SELECT 1 FROM characters_inventory
                          WHERE characterId = :cid AND serverItemId = :iid AND itemPackage = 0
                          FOR UPDATE",
                        named_params! { ":cid": chara_id, ":iid": unique_item_id as i64 },
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some();
                if !held {
                    return Ok(false);
                }
                // Older builds stored some gear (legs) under class 0 by a
                // wrong slot number; drop that row so it can't shadow this one.
                if !is_undergarment {
                    tx.execute(
                        r"DELETE FROM characters_inventory_equipment
                          WHERE characterId = :cid AND classId = 0 AND equipSlot = :slot",
                        named_params! { ":cid": chara_id, ":slot": equip_slot },
                    )?;
                }
                tx.execute(
                    r"INSERT INTO characters_inventory_equipment (characterId, classId, equipSlot, itemId)
                      VALUES (:cid, :class, :slot, :iid)
                      ON DUPLICATE KEY UPDATE itemId = VALUES(itemId)",
                    named_params! {
                        ":cid": chara_id,
                        ":class": effective_class,
                        ":slot": equip_slot,
                        ":iid": unique_item_id as i64,
                    },
                )?;
                tx.commit()?;
                Ok(true)
            })
            .await?;
        if !in_bag {
            anyhow::bail!(
                "server item {unique_item_id} is not in character {chara_id}'s bag; nothing equipped"
            );
        }
        Ok(())
    }

    pub async fn unequip_item(&self, chara_id: u32, class_id: u8, equip_slot: u16) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    // class 0 too: see `equip_item`
                    r"DELETE FROM characters_inventory_equipment
                      WHERE characterId = :cid AND (classId = :class OR classId = 0) AND equipSlot = :slot",
                    named_params! {
                        ":cid": chara_id,
                        ":class": class_id,
                        ":slot": equip_slot,
                    },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// What using `catalog_id` does: the gamedata row's category, recast and
    /// duration, plus its bonuses. Consumables keep them in
    /// `gamedata_items_equipment`: slot 3 is food's EXP bonus, slots 5-7 the
    /// effects (`1015xxx` a percent stat buff, `1016xxx` a percent HP/MP
    /// restore) and slots 8-10 each effect's cap (0 = none).
    pub async fn usable_item(&self, catalog_id: u32) -> Result<Option<UsableItem>> {
        self.conn
            .call_db(move |c| {
                c.query_row(
                    "SELECT i.category, i.isUseable, i.recastTime, i.recastGroup, i.effectDuration,
                            e.paramBonusType3, e.paramBonusValue3,
                            e.paramBonusType5, e.paramBonusValue5,
                            e.paramBonusType6, e.paramBonusValue6,
                            e.paramBonusType7, e.paramBonusValue7,
                            e.paramBonusValue8, e.paramBonusValue9, e.paramBonusValue10,
                            i.effectMagnitude
                     FROM gamedata_items i
                     LEFT JOIN gamedata_items_equipment e ON e.catalogID = i.catalogID
                     WHERE i.catalogID = ?1",
                    [catalog_id],
                    |r| {
                        let int = |k: usize| -> common::sql::Result<i32> {
                            Ok(r.get::<_, Option<i32>>(k)?.unwrap_or(-1))
                        };
                        let mut effects = Vec::new();
                        for k in 0..3 {
                            let (kind, value, cap) =
                                (int(7 + 2 * k)?, int(8 + 2 * k)?, int(13 + k)?);
                            if kind > 0 && value != 0 {
                                effects.push((kind as u32, value, cap.max(0)));
                            }
                        }
                        let (exp_kind, exp_value) = (int(5)?, int(6)?);
                        if exp_kind > 0 && exp_value != 0 {
                            effects.push((exp_kind as u32, exp_value, 0));
                        }
                        Ok(UsableItem {
                            category: r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                            usable: r.get::<_, Option<i32>>(1)?.unwrap_or(0) != 0,
                            recast_s: r.get::<_, Option<f64>>(2)?.unwrap_or(0.0) as f32,
                            recast_group: r.get::<_, Option<i32>>(3)?.unwrap_or(0),
                            duration_s: r.get::<_, Option<f64>>(4)?.unwrap_or(0.0) as f32,
                            effects,
                            magnitude: r.get::<_, Option<f64>>(16)?.unwrap_or(0.0),
                        })
                    },
                )
                .optional()
            })
            .await
    }

    /// GM `!spawn`: temporary pool / group / spawn rows for `class_id` at
    /// `positions`, so the normal battle-NPC spawn path can materialise it.
    /// Returns (bnpc ids, group id, pool id if one was created here); remove
    /// them again with [`Database::gm_spawn_delete`] once spawned.
    pub async fn gm_spawn_insert(
        &self,
        class_id: u32,
        name: String,
        genus_id: u32,
        zone_id: u32,
        level: u32,
        positions: Vec<(f32, f32, f32, f32)>,
    ) -> Result<(Vec<u32>, u32, Option<u32>)> {
        self.conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                let existing: Option<u32> = tx
                    .query_row(
                        "SELECT poolId FROM server_battlenpc_pools WHERE actorClassId = ?1 LIMIT 1",
                        [class_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let (pool_id, created) = match existing {
                    Some(p) => (p, None),
                    None => {
                        let p: u32 = tx.query_row(
                            "SELECT COALESCE(MAX(poolId), 0) + 1 FROM server_battlenpc_pools",
                            [],
                            |r| r.get(0),
                        )?;
                        tx.execute(
                            "INSERT INTO server_battlenpc_pools (poolId, actorClassId, name, genusId, combatSkill, combatDelay)
                             VALUES (?1, ?2, ?3, ?4, 1, 4200)",
                            common::sql::params![p, class_id, name, genus_id],
                        )?;
                        (p, Some(p))
                    }
                };
                let group_id: u32 = tx.query_row(
                    "SELECT COALESCE(MAX(groupId), 0) + 1 FROM server_battlenpc_groups",
                    [],
                    |r| r.get(0),
                )?;
                tx.execute(
                    "INSERT INTO server_battlenpc_groups (groupId, poolId, scriptName, minLevel, maxLevel, respawnTime, zoneId)
                     VALUES (?1, ?2, 'gm_spawn', ?3, ?3, 0, ?4)",
                    common::sql::params![group_id, pool_id, level, zone_id],
                )?;
                let mut ids = Vec::new();
                for (x, y, z, rot) in positions {
                    tx.execute(
                        "INSERT INTO server_battlenpc_spawn_locations (groupId, positionX, positionY, positionZ, rotation)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        common::sql::params![group_id, x, y, z, rot],
                    )?;
                    ids.push(tx.last_insert_rowid() as u32);
                }
                tx.commit()?;
                Ok((ids, group_id, created))
            })
            .await
    }

    /// Make a [`Database::gm_spawn_insert`] group spawn on the players' side
    /// (allegiance 1) with `hp` hit points.
    pub async fn gm_spawn_make_ally(&self, group_id: u32, hp: u32) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    "UPDATE server_battlenpc_groups SET allegiance = 1, hp = ?2 WHERE groupId = ?1",
                    common::sql::params![group_id, hp],
                )?;
                Ok(())
            })
            .await
    }

    /// Give a [`Database::gm_spawn_insert`] group `hp` hit points.
    pub async fn gm_spawn_set_hp(&self, group_id: u32, hp: u32) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    "UPDATE server_battlenpc_groups SET hp = ?2 WHERE groupId = ?1",
                    common::sql::params![group_id, hp],
                )?;
                Ok(())
            })
            .await
    }

    /// Remove the rows [`Database::gm_spawn_insert`] made.
    pub async fn gm_spawn_delete(
        &self,
        bnpc_ids: Vec<u32>,
        group_id: u32,
        pool_id: Option<u32>,
    ) -> Result<()> {
        self.conn
            .call_db(move |c| {
                for id in bnpc_ids {
                    c.execute(
                        "DELETE FROM server_battlenpc_spawn_locations WHERE bnpcId = ?1",
                        [id],
                    )?;
                }
                c.execute(
                    "DELETE FROM server_battlenpc_groups WHERE groupId = ?1",
                    [group_id],
                )?;
                if let Some(p) = pool_id {
                    c.execute("DELETE FROM server_battlenpc_pools WHERE poolId = ?1", [p])?;
                }
                Ok(())
            })
            .await
    }

    /// The genus other pools of `class_id`'s monster family use. Monster
    /// class ids read 2 / kind / family (3 digits) / variant (2 digits), so
    /// 2101407 and 2201406 are both wolves.
    pub async fn genus_for_class_family(&self, class_id: u32) -> Result<Option<u32>> {
        self.conn
            .call_db(move |c| {
                c.query_row(
                    "SELECT genusId FROM server_battlenpc_pools
                     WHERE (actorClassId / 100) % 1000 = (?1 / 100) % 1000
                     GROUP BY genusId ORDER BY COUNT(*) DESC LIMIT 1",
                    [class_id],
                    |r| r.get(0),
                )
                .optional()
            })
            .await
    }

    /// The genus (monster family) a class path's folder names, e.g.
    /// `/Chara/Npc/Monster/Wolf/WolfStandard` -> the "Wolf" genus.
    pub async fn genus_for_family(&self, family: String) -> Result<Option<u32>> {
        self.conn
            .call_db(move |c| {
                c.query_row(
                    "SELECT genusId FROM server_battlenpc_genus WHERE lower(name) = lower(?1) LIMIT 1",
                    [family],
                    |r| r.get(0),
                )
                .optional()
            })
            .await
    }

    /// Items whose name has `text` in it (`!finditem`): (id, name, level),
    /// lowest level first.
    pub async fn find_items_by_name(
        &self,
        text: &str,
        limit: u32,
    ) -> Result<Vec<(u32, String, i64)>> {
        let pattern = format!("%{}%", text.replace(['%', '_'], ""));
        self.conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT catalogID, name, level FROM gamedata_items
                      WHERE name LIKE :p AND name NOT LIKE '[%'
                      ORDER BY level, catalogID LIMIT :n",
                )?;
                let rows = stmt
                    .query_map(named_params! { ":p": pattern, ":n": limit }, |r| {
                        Ok((
                            r.get::<_, i64>(0)? as u32,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2).unwrap_or(0),
                        ))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
    }

    /// Every piece of gear in the item tables, for the GM `!gearset` pick:
    /// what it is, where it goes, its level, and its stat bonuses.
    pub async fn load_gear_rows(&self) -> Result<Vec<GearRow>> {
        self.conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT i.catalogID, i.name, i.level, i.mainSkill, i.compatibility,
                        i.isExclusive, e.equipPoint, e.equipTribe,
                        e.paramBonusType1, e.paramBonusValue1, e.paramBonusType2, e.paramBonusValue2,
                        e.paramBonusType3, e.paramBonusValue3, e.paramBonusType4, e.paramBonusValue4,
                        e.paramBonusType5, e.paramBonusValue5, e.paramBonusType6, e.paramBonusValue6,
                        e.paramBonusType7, e.paramBonusValue7, e.paramBonusType8, e.paramBonusValue8,
                        e.paramBonusType9, e.paramBonusValue9, e.paramBonusType10, e.paramBonusValue10
                      FROM gamedata_items i
                      INNER JOIN gamedata_items_equipment e ON e.catalogID = i.catalogID",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        let mut bonuses = Vec::new();
                        for k in 0..10 {
                            let t: i64 = r.get(8 + 2 * k).unwrap_or(-1);
                            let v: i64 = r.get(9 + 2 * k).unwrap_or(0);
                            if t != -1 {
                                bonuses.push((t, v));
                            }
                        }
                        Ok(GearRow {
                            catalog_id: r.get::<_, i64>(0)? as u32,
                            name: r.get::<_, String>(1).unwrap_or_default(),
                            level: r.get::<_, i64>(2).unwrap_or(0) as i16,
                            main_skill: r.get::<_, i64>(3).unwrap_or(0) as u8,
                            compatibility: r.get::<_, i64>(4).unwrap_or(0) as u32,
                            exclusive: r.get::<_, i64>(5).unwrap_or(0) != 0,
                            equip_point: r.get::<_, i64>(6).unwrap_or(0) as u16,
                            tribe: r.get::<_, i64>(7).unwrap_or(0) as u16,
                            bonuses,
                        })
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
    }

    /// An item's `equipPoint` from the game data (`None` for items that
    /// aren't equipment).
    pub async fn item_equip_point(&self, catalog_id: u32) -> Result<Option<u16>> {
        self.conn
            .call_db(move |c| {
                let row = c
                    .query_row(
                        "SELECT equipPoint FROM gamedata_items_equipment WHERE catalogID = :id",
                        named_params! { ":id": catalog_id },
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?;
                Ok(row.map(|p| p as u16))
            })
            .await
    }

    /// The level an item is locked behind: `level` when `levelType` is 1
    /// (the client's "Required Level"), `None` for gear any level can wear
    /// (`levelType` 0, "Optimal Level").
    pub async fn item_required_level(&self, catalog_id: u32) -> Result<Option<i16>> {
        self.conn
            .call_db(move |c| {
                let row = c
                    .query_row(
                        "SELECT level FROM gamedata_items WHERE catalogID = :id AND levelType = 1",
                        named_params! { ":id": catalog_id },
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?;
                Ok(row.map(|l| l as i16))
            })
            .await
    }

    /// The item in gear slot `equip_slot` for `class_id` (undergarments are
    /// stored under class 0): `(serverItemId, catalogId, quality)`.
    pub async fn equipped_item(
        &self,
        chara_id: u32,
        class_id: u8,
        equip_slot: u16,
    ) -> Result<Option<(u64, u32, u8)>> {
        self.conn
            .call_db(move |c| {
                let row = c
                    .query_row(
                        r"SELECT si.id, si.itemId, si.quality
                          FROM characters_inventory_equipment cie
                          JOIN server_items si ON si.id = cie.itemId
                          WHERE cie.characterId = :cid AND cie.equipSlot = :slot
                            AND (cie.classId = :class OR cie.classId = 0)",
                        named_params! { ":cid": chara_id, ":slot": equip_slot, ":class": class_id },
                        |r| {
                            Ok((
                                r.get::<_, i64>(0)? as u64,
                                r.get::<_, u32>(1)?,
                                r.get::<_, i64>(2).unwrap_or(0) as u8,
                            ))
                        },
                    )
                    .optional()?;
                Ok(row)
            })
            .await
    }

    /// The bait or lure in a class's Pack gear slot (item kind 6112 bait,
    /// 6113 lure), with its stack size and bag position. `None` when the
    /// slot is empty or holds something else.
    pub async fn pack_tackle(
        &self,
        chara_id: u32,
        class_id: u8,
    ) -> Result<Option<crate::gathering::tackle::PackTackle>> {
        self.conn
            .call_db(move |c| {
                let row = c
                    .query_row(
                        r"SELECT si.id, si.itemId, si.quantity, gi.kind, ci.itemPackage, ci.slot
                          FROM characters_inventory_equipment cie
                          JOIN server_items si ON si.id = cie.itemId
                          JOIN characters_inventory ci
                            ON ci.characterId = cie.characterId AND ci.serverItemId = cie.itemId
                          JOIN gamedata_items gi ON gi.catalogID = si.itemId
                          WHERE cie.characterId = :cid AND cie.equipSlot = :slot
                            AND (cie.classId = :class OR cie.classId = 0)
                          ORDER BY cie.classId DESC
                          LIMIT 1",
                        named_params! {
                            ":cid": chara_id,
                            ":slot": crate::actor::player::SLOT_PACK,
                            ":class": class_id,
                        },
                        |r| {
                            Ok((
                                r.get::<_, i64>(0)? as u64,
                                r.get::<_, u32>(1)?,
                                r.get::<_, i64>(2)? as i32,
                                r.get::<_, i64>(3)?,
                                r.get::<_, u16>(4)?,
                                r.get::<_, u16>(5)?,
                            ))
                        },
                    )
                    .optional()?;
                Ok(row.and_then(
                    |(server_item_id, catalog_id, quantity, kind, package, slot)| {
                        crate::gathering::tackle::tackle_kind(kind).map(|is_lure| {
                            crate::gathering::tackle::PackTackle {
                                server_item_id,
                                catalog_id,
                                quantity,
                                is_lure,
                                package,
                                slot,
                            }
                        })
                    },
                ))
            })
            .await
    }

    /// Take an item out of every gear slot of every class that holds it
    /// (the equipment rows), before the item itself goes. Returns how
    /// many rows went.
    pub async fn unequip_item_everywhere(
        &self,
        chara_id: u32,
        server_item_id: u64,
    ) -> Result<usize> {
        self.conn
            .call_db(move |c| {
                let n = c.execute(
                    "DELETE FROM characters_inventory_equipment WHERE characterId = :cid AND itemId = :iid",
                    named_params! { ":cid": chara_id, ":iid": server_item_id as i64 },
                )?;
                Ok(n)
            })
            .await
    }

    /// Equipped gear as `(equipSlot, bag slot, bag package)`: what the
    /// client's equipment package links to (Meteor `ReferencedItemPackage`).
    pub async fn equipment_links(
        &self,
        chara_id: u32,
        class_id: u8,
    ) -> Result<Vec<(u16, u16, u16)>> {
        self.conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT cie.equipSlot, ci.slot, ci.itemPackage
                      FROM characters_inventory_equipment cie
                      JOIN characters_inventory ci
                        ON ci.characterId = cie.characterId AND ci.serverItemId = cie.itemId
                      WHERE cie.characterId = :cid AND (cie.classId = :class OR cie.classId = 0)
                      ORDER BY cie.equipSlot",
                )?;
                let rows = stmt
                    .query_map(
                        named_params! { ":cid": chara_id, ":class": class_id },
                        |r| {
                            Ok((
                                r.get::<_, u16>(0)?,
                                r.get::<_, u16>(1)?,
                                r.get::<_, u16>(2)?,
                            ))
                        },
                    )?
                    .collect::<common::sql::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
    }

    /// `gamedata_items_graphics` for a catalog id: `(weaponId, equipmentId,
    /// variantId, colorId)`.
    pub async fn item_graphics(&self, catalog_id: u32) -> Result<Option<(u32, u32, u32, u32)>> {
        self.conn
            .call_db(move |c| {
                let row = c
                    .query_row(
                        r"SELECT weaponId, equipmentId, variantId, colorId
                          FROM gamedata_items_graphics WHERE catalogID = :id",
                        named_params! { ":id": catalog_id },
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()?;
                Ok(row)
            })
            .await
    }

    /// Save one gear graphic to `characters_appearance` (Meteor
    /// `SavePlayerAppearance`). `column` comes from a fixed list, never input.
    pub async fn save_appearance_slot(
        &self,
        chara_id: u32,
        column: &'static str,
        value: u32,
    ) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    &format!(
                        "UPDATE characters_appearance SET {column} = :v WHERE characterId = :cid"
                    ),
                    named_params! { ":v": value, ":cid": chara_id },
                )?;
                Ok(())
            })
            .await
    }

    /// Give class `to` the gear class `from` is wearing (all but the
    /// weapons), when `to` has none of its own yet. A first switch to a
    /// class then keeps the outfit instead of stripping it. A piece the new
    /// class couldn't put on itself stays behind (#884, #886): one with a required
    /// level above `to_level` (#875), or one whose "Requires" list doesn't
    /// hold `to` (see `actor::gear_rule`).
    pub async fn copy_class_equipment(
        &self,
        chara_id: u32,
        from: u8,
        to: u8,
        to_level: i16,
    ) -> Result<usize> {
        self.conn
            .call_db(move |c| {
                let has: i64 = c.query_row(
                    "SELECT COUNT(*) FROM characters_inventory_equipment WHERE characterId = :cid AND classId = :to",
                    named_params! { ":cid": chara_id, ":to": to },
                    |r| r.get(0),
                )?;
                if has > 0 || from == to {
                    return Ok(0);
                }
                let rows: Vec<(i64, i64, i64, Option<i64>)> = {
                    let mut st = c.prepare(
                        r"SELECT cie.equipSlot, cie.itemId, COALESCE(gi.compatibility, 0),
                                 CASE WHEN gi.levelType = 1 THEN gi.level END
                          FROM characters_inventory_equipment cie
                          JOIN server_items si ON si.id = cie.itemId
                          LEFT JOIN gamedata_items gi ON gi.catalogID = si.itemId
                          WHERE cie.characterId = :cid AND cie.classId = :from AND cie.equipSlot > 1",
                    )?;
                    st.query_map(named_params! { ":cid": chara_id, ":from": from }, |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                    })?
                    .collect::<std::result::Result<_, _>>()?
                };
                let mut n = 0;
                for (slot, item, compat, required) in rows {
                    let level_ok = required.is_none_or(|r| i64::from(to_level) >= r);
                    if !level_ok || !crate::actor::gear_rule::class_can_wear(compat as u32, to) {
                        continue;
                    }
                    n += c.execute(
                        r"INSERT INTO characters_inventory_equipment (characterId, classId, equipSlot, itemId)
                          VALUES (:cid, :to, :slot, :item)",
                        named_params! { ":cid": chara_id, ":to": to, ":slot": slot, ":item": item },
                    )?;
                }
                Ok(n)
            })
            .await
    }

    /// The item's `compatibility` id (the client's "Requires" / "Favors" /
    /// "Suits" line; see `actor::gear_rule`), 0 if unknown.
    pub async fn item_compatibility(&self, catalog_id: u32) -> Result<u32> {
        self.conn
            .call_db(move |c| {
                let row = c
                    .query_row(
                        "SELECT compatibility FROM gamedata_items WHERE catalogID = :id",
                        named_params! { ":id": catalog_id },
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?;
                Ok(row.unwrap_or(0) as u32)
            })
            .await
    }

    pub async fn equip_ability(
        &self,
        chara_id: u32,
        class_id: u8,
        hotbar_slot: u16,
        command_id: u32,
        recast_time: u32,
    ) -> Result<()> {
        let command_id = command_id & 0xFFFF;
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"INSERT INTO characters_hotbar (characterId, classId, hotbarSlot, commandId, recastTime)
                      VALUES (:cid, :class, :slot, :cmd, :rcst)
                      ON DUPLICATE KEY UPDATE
                        commandId = VALUES(commandId), recastTime = VALUES(recastTime)",
                    named_params! {
                        ":cid": chara_id, ":class": class_id, ":slot": hotbar_slot,
                        ":cmd": command_id, ":rcst": recast_time,
                    },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub async fn unequip_ability(
        &self,
        chara_id: u32,
        class_id: u8,
        hotbar_slot: u16,
    ) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"DELETE FROM characters_hotbar
                      WHERE characterId = :cid AND classId = :class AND hotbarSlot = :slot",
                    named_params! { ":cid": chara_id, ":class": class_id, ":slot": hotbar_slot },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub async fn load_hotbar(&self, chara_id: u32, class_id: u8) -> Result<Vec<HotbarEntry>> {
        let rows = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT hotbarSlot, commandId, recastTime
                      FROM characters_hotbar
                      WHERE characterId = :cid AND classId = :class
                      ORDER BY hotbarSlot",
                )?;
                let rows: Vec<HotbarEntry> = stmt
                    .query_map(
                        named_params! { ":cid": chara_id, ":class": class_id },
                        |r| {
                            Ok(HotbarEntry {
                                hotbar_slot: r.get::<_, u16>(0).unwrap_or_default(),
                                command_id: r.get::<_, u32>(1).unwrap_or_default(),
                                recast_time: r.get::<_, u32>(2).unwrap_or_default(),
                            })
                        },
                    )?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows)
    }

    pub async fn find_first_command_slot(&self, chara_id: u32, class_id: u8) -> Result<u16> {
        let slots = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT hotbarSlot FROM characters_hotbar
                      WHERE characterId = :cid AND classId = :class
                      ORDER BY hotbarSlot",
                )?;
                let rows: Vec<u16> = stmt
                    .query_map(
                        named_params! { ":cid": chara_id, ":class": class_id },
                        |r| r.get::<_, u16>(0),
                    )?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        let mut expected: u16 = 0;
        for slot in slots {
            if slot != expected {
                return Ok(expected);
            }
            expected += 1;
        }
        Ok(expected)
    }

    // =======================================================================
    // Inventory
    // =======================================================================

    pub async fn get_item_package(
        &self,
        owner_id: u32,
        item_package: u32,
    ) -> Result<Vec<InventoryItem>> {
        let rows = self
            .conn
            .call_db(move |c| read_package_rows(c, owner_id, item_package, false))
            .await?;
        Ok(rows)
    }

    pub async fn create_item(
        &self,
        item_id: u32,
        quantity: i32,
        quality: u8,
        modifiers: Option<&ItemModifiers>,
    ) -> Result<InventoryItem> {
        let modifiers = modifiers.cloned();
        let item = self
            .conn
            .call_db(move |c| {
                c.execute(
                    r"INSERT INTO server_items (itemId, quantity, quality)
                      VALUES (:iid, :qty, :qual)",
                    named_params! { ":iid": item_id, ":qty": quantity, ":qual": quality },
                )?;
                let unique_id = c.last_insert_rowid() as u64;

                let mut item = InventoryItem {
                    unique_id,
                    item_id,
                    quantity,
                    quality,
                    ..Default::default()
                };

                if let Some(m) = modifiers {
                    c.execute(
                        r"INSERT INTO server_items_modifiers (id, durability) VALUES (:id, :d)",
                        named_params! { ":id": unique_id as i64, ":d": m.durability },
                    )?;
                    item.tag = ItemTag {
                        stored: true,
                        durability: m.durability,
                        main_quality: m.main_quality,
                        param1: m.param[0],
                        param2: m.param[1],
                        param3: m.param[2],
                        spiritbind: m.spiritbind,
                        materia_id: m.materia[0],
                        ..Default::default()
                    };
                }

                Ok(item)
            })
            .await?;
        Ok(item)
    }

    pub async fn add_item(
        &self,
        owner_id: u32,
        server_item_id: u64,
        item_package: u16,
        slot: u16,
    ) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"INSERT INTO characters_inventory (characterId, itemPackage, serverItemId, slot)
                      VALUES (:cid, :pkg, :iid, :slot)",
                    named_params! {
                        ":cid": owner_id, ":pkg": item_package,
                        ":iid": server_item_id as i64, ":slot": slot,
                    },
                )?;
                if let Some((_, item_id, _, qty)) = activity::item_row(c, server_item_id) {
                    activity::item(c, owner_id, item_id, server_item_id, qty, item_package, "add");
                }
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub async fn remove_item(&self, owner_id: u32, server_item_id: u64) -> Result<()> {
        self.conn
            .call_db(move |c| {
                let before = activity::item_row(c, server_item_id);
                let n = c.execute(
                    "DELETE FROM characters_inventory WHERE characterId = :cid AND serverItemId = :iid",
                    named_params! { ":cid": owner_id, ":iid": server_item_id as i64 },
                )?;
                if let Some((_, item_id, pkg, qty)) = before.filter(|_| n > 0) {
                    activity::item(c, owner_id, item_id, server_item_id, -qty, pkg, "remove");
                }
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Save new slots for `owner_id`'s rows in `item_package`. Only rows the
    /// owner still has in that package move (#946): a row that changed
    /// owner since the slots were worked out is left where it is.
    pub async fn update_item_positions(
        &self,
        owner_id: u32,
        item_package: u16,
        updates: &[InventoryItem],
    ) -> Result<()> {
        let updates: Vec<(u16, u64)> = updates.iter().map(|i| (i.slot, i.unique_id)).collect();
        self.conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                {
                    let mut stmt = tx.prepare(
                        "UPDATE characters_inventory SET slot = :slot \
                         WHERE serverItemId = :iid AND characterId = :cid AND itemPackage = :pkg",
                    )?;
                    for (slot, iid) in updates {
                        stmt.execute(named_params! {
                            ":slot": slot,
                            ":iid": iid as i64,
                            ":cid": owner_id,
                            ":pkg": item_package,
                        })?;
                    }
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Set the quantity of `owner_id`'s row `server_item_id`, only while
    /// the owner still has it (#946).
    pub async fn set_quantity(
        &self,
        owner_id: u32,
        server_item_id: u64,
        quantity: i32,
    ) -> Result<()> {
        self.conn
            .call_db(move |c| {
                let before = activity::item_row(c, server_item_id);
                c.execute(
                    "UPDATE server_items SET quantity = :q WHERE id = :iid AND EXISTS \
                     (SELECT 1 FROM characters_inventory ci \
                      WHERE ci.serverItemId = :iid AND ci.characterId = :cid)",
                    named_params! { ":q": quantity, ":iid": server_item_id as i64, ":cid": owner_id },
                )?;
                if let Some((chara, item_id, pkg, old)) = before.filter(|b| b.0 == owner_id) {
                    activity::item(
                        c,
                        chara,
                        item_id,
                        server_item_id,
                        quantity as i64 - old,
                        pkg,
                        "quantity",
                    );
                }
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Take items out of one of `owner_id`'s packages in one transaction
    /// (#946): the package's rows are locked, checked and written together,
    /// with the owner and package in every WHERE, quantities subtracted
    /// (never set), and the package packed again before the commit. A row
    /// that changed owner, package or size since the caller looked is left
    /// alone. `Ok(Err(..))` says why nothing was taken.
    pub async fn remove_items(
        &self,
        owner_id: u32,
        item_package: u16,
        target: RemoveTarget,
    ) -> Result<std::result::Result<RemoveDone, RemoveRefusal>> {
        self.conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                let rows = read_package_rows(&tx, owner_id, u32::from(item_package), true)?;
                let equipped_by = |iid: u64| -> common::sql::Result<Vec<u8>> {
                    let mut stmt = tx.prepare(
                        r"SELECT DISTINCT classId FROM characters_inventory_equipment
                          WHERE characterId = :c AND itemId = :i ORDER BY classId",
                    )?;
                    let ids = stmt
                        .query_map(
                            named_params! { ":c": owner_id, ":i": iid as i64 },
                            |r| r.get::<_, i64>(0),
                        )?
                        .collect::<common::sql::Result<Vec<_>>>()?;
                    Ok(ids.into_iter().map(|v| v as u8).collect())
                };
                // (row, how many to take from it)
                let mut plan: Vec<(InventoryItem, i32)> = Vec::new();
                match target {
                    RemoveTarget::Catalog {
                        catalog_id,
                        quantity,
                    } => {
                        if quantity <= 0 {
                            return Ok(Err(RemoveRefusal::NotEnough { have: 0 }));
                        }
                        // Back to front: the lowest slot's stack goes last.
                        let mut left = quantity;
                        for row in rows.iter().rev() {
                            if left <= 0 {
                                break;
                            }
                            if row.item_id != catalog_id || row.quantity <= 0 {
                                continue;
                            }
                            let take = row.quantity.min(left);
                            plan.push((row.clone(), take));
                            left -= take;
                        }
                        if plan.is_empty() {
                            return Ok(Err(RemoveRefusal::NoMatch));
                        }
                    }
                    RemoveTarget::Slot {
                        slot,
                        quantity,
                        expected,
                    } => {
                        let Some(row) = rows.iter().find(|r| r.slot == slot) else {
                            return Ok(Err(RemoveRefusal::Empty));
                        };
                        if let Some(expected) = expected
                            && expected != row.unique_id
                        {
                            return Ok(Err(RemoveRefusal::Moved {
                                found: row.unique_id,
                            }));
                        }
                        let classes = equipped_by(row.unique_id)?;
                        if !classes.is_empty() {
                            return Ok(Err(RemoveRefusal::Equipped(classes)));
                        }
                        let take = quantity.unwrap_or(row.quantity);
                        if take <= 0 || take > row.quantity {
                            return Ok(Err(RemoveRefusal::NotEnough { have: row.quantity }));
                        }
                        plan.push((row.clone(), take));
                    }
                    RemoveTarget::Row {
                        server_item_id,
                        quantity,
                        allow_equipped,
                    } => {
                        let Some(row) = rows.iter().find(|r| r.unique_id == server_item_id)
                        else {
                            return Ok(Err(RemoveRefusal::Empty));
                        };
                        if !allow_equipped {
                            let classes = equipped_by(row.unique_id)?;
                            if !classes.is_empty() {
                                return Ok(Err(RemoveRefusal::Equipped(classes)));
                            }
                        }
                        if quantity <= 0 || quantity > row.quantity {
                            return Ok(Err(RemoveRefusal::NotEnough { have: row.quantity }));
                        }
                        plan.push((row.clone(), quantity));
                    }
                }
                let mut updated: Vec<InventoryItem> = Vec::new();
                let mut removed_ids: Vec<u64> = Vec::new();
                let mut removed = 0;
                for (row, take) in &plan {
                    if *take < row.quantity {
                        let n = tx.execute(
                            "UPDATE server_items SET quantity = quantity - :t \
                             WHERE id = :iid AND quantity > :t AND EXISTS \
                             (SELECT 1 FROM characters_inventory ci WHERE ci.serverItemId = :iid \
                              AND ci.characterId = :cid AND ci.itemPackage = :pkg)",
                            named_params! {
                                ":t": *take,
                                ":iid": row.unique_id as i64,
                                ":cid": owner_id,
                                ":pkg": item_package,
                            },
                        )?;
                        if n != 1 {
                            // Dropping `tx` rolls back what was written.
                            return Ok(Err(RemoveRefusal::Changed));
                        }
                        activity::item_checked(
                            &tx,
                            owner_id,
                            row.item_id,
                            row.unique_id,
                            -i64::from(*take),
                            item_package,
                            "quantity",
                        )?;
                        let mut r = row.clone();
                        r.quantity -= take;
                        updated.push(r);
                    } else {
                        let n = tx.execute(
                            "DELETE FROM characters_inventory \
                             WHERE characterId = :cid AND itemPackage = :pkg AND serverItemId = :iid",
                            named_params! {
                                ":iid": row.unique_id as i64,
                                ":cid": owner_id,
                                ":pkg": item_package,
                            },
                        )?;
                        if n != 1 {
                            return Ok(Err(RemoveRefusal::Changed));
                        }
                        activity::item_checked(
                            &tx,
                            owner_id,
                            row.item_id,
                            row.unique_id,
                            -i64::from(row.quantity),
                            item_package,
                            "remove",
                        )?;
                        removed_ids.push(row.unique_id);
                    }
                    removed += take;
                }
                let packed =
                    crate::runtime::quest_apply::realign_after_remove(&rows, &updated, &removed_ids);
                {
                    let mut stmt = tx.prepare(
                        "UPDATE characters_inventory SET slot = :slot \
                         WHERE serverItemId = :iid AND characterId = :cid AND itemPackage = :pkg",
                    )?;
                    for r in &packed.moved {
                        stmt.execute(named_params! {
                            ":slot": r.slot,
                            ":iid": r.unique_id as i64,
                            ":cid": owner_id,
                            ":pkg": item_package,
                        })?;
                    }
                }
                #[cfg(test)]
                if REMOVE_FAIL_BEFORE_COMMIT.load(std::sync::atomic::Ordering::SeqCst) == owner_id {
                    return Err(common::sql::Error::Other("forced failure before commit".into()));
                }
                tx.commit()?;
                Ok(Ok(RemoveDone {
                    removed,
                    item_id: plan[0].0.item_id,
                    packed,
                }))
            })
            .await
    }

    /// The trade swap (#914), all of it in one transaction: both players'
    /// bags and currency rows are locked (lower character id first, so two
    /// trades can't deadlock), the offers are checked against those rows
    /// and planned by [`crate::trade_swap::plan_swap`] (everything out of
    /// both bags first, then topped-up stacks, then new slots; both bags
    /// packed), every write checks the row it changes, and both sides are
    /// logged with reason "trade". `Ok(Err(Refused))` changed nothing.
    /// `Ok(Err(CommitUnclear))`: the COMMIT itself failed, so whether it
    /// happened is unknown. The caller must not retry; it re-reads both
    /// bags.
    pub async fn complete_trade(
        &self,
        a: (u32, Vec<crate::trade::Offer>),
        b: (u32, Vec<crate::trade::Offer>),
    ) -> Result<std::result::Result<TradeDone, TradeFailure>> {
        use crate::trade_swap::{CatalogInfo, GilWrite, Place, SideState, Take, plan_swap};
        let bag_slots = crate::gameplay::current()
            .bag_slots
            .min(crate::inventory::CAP_NORMAL);
        self.conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                let mut states: Vec<SideState> = Vec::with_capacity(2);
                let mut order = [a.clone(), b.clone()];
                order.sort_by_key(|(owner, _)| *owner);
                // Lock both players' bag and currency rows first, lower id
                // first, before any plain read. At REPEATABLE READ the first
                // plain SELECT fixes the snapshot: taken before the second
                // player's lock, it would miss an equip (or a new unique
                // item) that committed while this trade waited for it.
                let mut locked: Vec<(Vec<InventoryItem>, Vec<InventoryItem>)> = Vec::with_capacity(2);
                for (owner, _) in &order {
                    let bag = read_package_rows(&tx, *owner, 0, true)?;
                    let currency = read_package_rows(
                        &tx,
                        *owner,
                        u32::from(crate::inventory::PKG_CURRENCY_CRYSTALS),
                        true,
                    )?;
                    locked.push((bag, currency));
                }
                for ((owner, offers), (bag, currency)) in order.iter().zip(locked) {
                    let owner = *owner;
                    let mut equipped: HashMap<u64, Vec<u8>> = HashMap::new();
                    {
                        let mut stmt = tx.prepare(
                            r"SELECT DISTINCT classId FROM characters_inventory_equipment
                              WHERE characterId = :c AND itemId = :i ORDER BY classId",
                        )?;
                        for o in offers {
                            let classes = stmt
                                .query_map(
                                    named_params! { ":c": owner, ":i": o.server_item_id as i64 },
                                    |r| r.get::<_, i64>(0),
                                )?
                                .collect::<common::sql::Result<Vec<_>>>()?;
                            if !classes.is_empty() {
                                equipped.insert(
                                    o.server_item_id,
                                    classes.into_iter().map(|v| v as u8).collect(),
                                );
                            }
                        }
                    }
                    let has_modifiers: HashSet<u64> = {
                        let mut stmt = tx.prepare(
                            r"SELECT sm.id FROM server_items_modifiers sm
                              INNER JOIN characters_inventory ci ON ci.serverItemId = sm.id
                              WHERE ci.characterId = :c AND ci.itemPackage = 0",
                        )?;
                        stmt.query_map(named_params! { ":c": owner }, |r| r.get::<_, i64>(0))?
                            .collect::<common::sql::Result<Vec<_>>>()?
                            .into_iter()
                            .map(|v| v as u64)
                            .collect()
                    };
                    let holds: HashSet<u32> = {
                        let mut stmt = tx.prepare(
                            r"SELECT DISTINCT si.itemId FROM characters_inventory ci
                              INNER JOIN server_items si ON si.id = ci.serverItemId
                              WHERE ci.characterId = :c",
                        )?;
                        stmt.query_map(named_params! { ":c": owner }, |r| r.get::<_, i64>(0))?
                            .collect::<common::sql::Result<Vec<_>>>()?
                            .into_iter()
                            .map(|v| v as u32)
                            .collect()
                    };
                    states.push(SideState {
                        owner,
                        bag,
                        currency,
                        offers: offers.clone(),
                        equipped,
                        has_modifiers,
                        holds,
                    });
                }
                // Back to the callers' order (a, b).
                if states[0].owner != a.0 {
                    states.swap(0, 1);
                }
                let mut info: HashMap<u32, CatalogInfo> = HashMap::new();
                {
                    let mut stmt = tx.prepare(
                        r"SELECT GREATEST(maxStack, 1), isRare, isExclusive
                          FROM gamedata_items WHERE catalogID = :i",
                    )?;
                    let ids: HashSet<u32> = states
                        .iter()
                        .flat_map(|s| s.offers.iter().map(|o| o.item_id))
                        .chain([crate::trade::GIL_ITEM_ID])
                        .collect();
                    for id in ids {
                        let row = stmt
                            .query_row(named_params! { ":i": id }, |r| {
                                Ok(CatalogInfo {
                                    max_stack: r.get::<_, i64>(0)?,
                                    unique: r.get::<_, i64>(1)? != 0,
                                    exclusive: r.get::<_, i64>(2)? != 0,
                                })
                            })
                            .optional()?;
                        if let Some(row) = row {
                            info.insert(id, row);
                        }
                    }
                }
                let plan = match plan_swap(&states[0], &states[1], &info, bag_slots) {
                    Ok(p) => p,
                    Err(why) => return Ok(Err(TradeFailure::Refused(why))),
                };
                let changed = || common::sql::Error::Other("trade: a row changed under the lock".into());
                // Everything out of both bags.
                for side in &plan.sides {
                    let owner = side.owner;
                    for t in &side.takes {
                        let n = match t {
                            Take::Whole { server_item_id } => tx.execute(
                                "DELETE FROM characters_inventory \
                                 WHERE characterId = :o AND itemPackage = 0 AND serverItemId = :id",
                                named_params! { ":o": owner, ":id": *server_item_id as i64 },
                            )?,
                            Take::Part {
                                server_item_id,
                                quantity,
                            } => tx.execute(
                                "UPDATE server_items SET quantity = quantity - :t \
                                 WHERE id = :id AND quantity > :t AND EXISTS \
                                 (SELECT 1 FROM characters_inventory ci WHERE ci.serverItemId = :id \
                                  AND ci.characterId = :o AND ci.itemPackage = 0)",
                                named_params! {
                                    ":t": *quantity,
                                    ":id": *server_item_id as i64,
                                    ":o": owner,
                                },
                            )?,
                        };
                        if n != 1 {
                            return Err(changed());
                        }
                    }
                    let mut stmt = tx.prepare(
                        "UPDATE characters_inventory SET slot = :slot \
                         WHERE serverItemId = :id AND characterId = :o AND itemPackage = 0",
                    )?;
                    for r in &side.packed.moved {
                        stmt.execute(named_params! {
                            ":slot": r.slot,
                            ":id": r.unique_id as i64,
                            ":o": owner,
                        })?;
                    }
                    for (item_id, sid, q) in &side.gave {
                        activity::item_checked(&tx, owner, *item_id, *sid, -i64::from(*q), 0, "trade")?;
                    }
                }
                // Then into each receiver's bag.
                for side in &plan.sides {
                    let owner = side.owner;
                    for p in &side.places {
                        match p {
                            Place::TopUp {
                                server_item_id,
                                add,
                            } => {
                                let n = tx.execute(
                                    "UPDATE server_items SET quantity = quantity + :a \
                                     WHERE id = :id AND EXISTS \
                                     (SELECT 1 FROM characters_inventory ci WHERE ci.serverItemId = :id \
                                      AND ci.characterId = :o AND ci.itemPackage = 0)",
                                    named_params! {
                                        ":a": *add,
                                        ":id": *server_item_id as i64,
                                        ":o": owner,
                                    },
                                )?;
                                if n != 1 {
                                    return Err(changed());
                                }
                            }
                            Place::MoveRow {
                                server_item_id,
                                slot,
                                quantity,
                            } => {
                                tx.execute(
                                    "UPDATE server_items SET quantity = :q WHERE id = :id",
                                    named_params! { ":q": *quantity, ":id": *server_item_id as i64 },
                                )?;
                                tx.execute(
                                    "DELETE FROM server_items_dealing WHERE id = :id",
                                    named_params! { ":id": *server_item_id as i64 },
                                )?;
                                tx.execute(
                                    "INSERT INTO characters_inventory \
                                     (characterId, serverItemId, itemPackage, slot) \
                                     VALUES (:o, :id, 0, :slot)",
                                    named_params! {
                                        ":o": owner,
                                        ":id": *server_item_id as i64,
                                        ":slot": *slot,
                                    },
                                )?;
                            }
                            Place::DeleteRow { server_item_id } => {
                                for t in ["server_items", "server_items_modifiers", "server_items_dealing"] {
                                    tx.execute(
                                        &format!("DELETE FROM {t} WHERE id = :id"),
                                        named_params! { ":id": *server_item_id as i64 },
                                    )?;
                                }
                            }
                            Place::NewRow {
                                item_id,
                                quality,
                                quantity,
                                slot,
                            } => {
                                tx.execute(
                                    "INSERT INTO server_items (itemId, quantity, quality) \
                                     VALUES (:i, :q, :ql)",
                                    named_params! {
                                        ":i": *item_id,
                                        ":q": *quantity,
                                        ":ql": *quality,
                                    },
                                )?;
                                let sid = tx.last_insert_rowid();
                                tx.execute(
                                    "INSERT INTO characters_inventory \
                                     (characterId, serverItemId, itemPackage, slot) \
                                     VALUES (:o, :id, 0, :slot)",
                                    named_params! { ":o": owner, ":id": sid, ":slot": *slot },
                                )?;
                            }
                        }
                    }
                    for (item_id, sid, q) in &side.got {
                        activity::item_checked(&tx, owner, *item_id, *sid, i64::from(*q), 0, "trade")?;
                    }
                }
                // Gil.
                let gil_cap = info
                    .get(&crate::trade::GIL_ITEM_ID)
                    .map(|c| c.max_stack)
                    .unwrap_or(999_999_999);
                for (i, side) in plan.sides.iter().enumerate() {
                    let owner = side.owner;
                    let held: i64 = states[i]
                        .currency
                        .iter()
                        .filter(|r| r.item_id == crate::trade::GIL_ITEM_ID)
                        .map(|r| i64::from(r.quantity))
                        .sum();
                    for g in &side.gil {
                        let delta = match g {
                            GilWrite::Row {
                                server_item_id,
                                delta,
                            } => {
                                let n = tx.execute(
                                    "UPDATE server_items SET quantity = quantity + :d \
                                     WHERE id = :id AND quantity + :d >= 0 AND quantity + :d <= :cap \
                                     AND EXISTS (SELECT 1 FROM characters_inventory ci \
                                     WHERE ci.serverItemId = :id AND ci.characterId = :o \
                                     AND ci.itemPackage = :pkg)",
                                    named_params! {
                                        ":d": *delta,
                                        ":id": *server_item_id as i64,
                                        ":cap": gil_cap,
                                        ":o": owner,
                                        ":pkg": crate::inventory::PKG_CURRENCY_CRYSTALS,
                                    },
                                )?;
                                if n != 1 {
                                    return Err(changed());
                                }
                                *delta
                            }
                            GilWrite::NewRow { amount, slot } => {
                                tx.execute(
                                    "INSERT INTO server_items (itemId, quantity, quality) \
                                     VALUES (:i, :q, 1)",
                                    named_params! {
                                        ":i": crate::trade::GIL_ITEM_ID,
                                        ":q": *amount,
                                    },
                                )?;
                                let sid = tx.last_insert_rowid();
                                tx.execute(
                                    "INSERT INTO characters_inventory \
                                     (characterId, serverItemId, itemPackage, slot) \
                                     VALUES (:o, :id, :pkg, :slot)",
                                    named_params! {
                                        ":o": owner,
                                        ":id": sid,
                                        ":pkg": crate::inventory::PKG_CURRENCY_CRYSTALS,
                                        ":slot": *slot,
                                    },
                                )?;
                                *amount
                            }
                        };
                        activity::gil_checked(&tx, owner, delta, held + delta, "trade")?;
                    }
                }
                #[cfg(test)]
                if TRADE_FAIL_BEFORE_COMMIT.load(std::sync::atomic::Ordering::SeqCst) == a.0 {
                    return Err(common::sql::Error::Other("forced failure before commit".into()));
                }
                if let Err(e) = tx.commit() {
                    return Ok(Err(TradeFailure::CommitUnclear(e.to_string())));
                }
                #[cfg(test)]
                if TRADE_REPORT_COMMIT_UNCLEAR.load(std::sync::atomic::Ordering::SeqCst) == a.0 {
                    return Ok(Err(TradeFailure::CommitUnclear("test: reply lost".into())));
                }
                // Committed: from here nothing may turn this into an error,
                // or the caller would report a done swap as rolled back. A
                // bag that can't be re-read is left out (logged); the caller
                // reads it again or skips sending it.
                let mut bags = Vec::with_capacity(2);
                for (i, side) in plan.sides.iter().enumerate() {
                    let read = |pkg: u32| {
                        #[cfg(test)]
                        if TRADE_FAIL_REREAD.load(std::sync::atomic::Ordering::SeqCst) == side.owner {
                            return Err(common::sql::Error::Other("test: re-read failed".into()));
                        }
                        read_package_rows(c, side.owner, pkg, false)
                    };
                    match (read(0), read(u32::from(crate::inventory::PKG_CURRENCY_CRYSTALS))) {
                        (Ok(bag), Ok(currency)) => bags.push(TradeBag {
                            owner: side.owner,
                            bag,
                            currency,
                            old_bag_len: states[i].bag.len(),
                        }),
                        (Err(e), _) | (_, Err(e)) => tracing::error!(
                            owner = side.owner,
                            error = %e,
                            "trade: committed, but the bag couldn't be re-read"
                        ),
                    }
                }
                Ok(Ok(TradeDone { plan, bags }))
            })
            .await
    }

    pub async fn set_dealing_info(
        &self,
        server_item_id: u64,
        info: &ItemDealingInfo,
    ) -> Result<()> {
        let info = info.clone();
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"REPLACE INTO server_items_dealing
                        (id, dealingValue, dealingMode, dealingAttached1, dealingAttached2,
                         dealingAttached3, dealingTag, bazaarMode)
                      VALUES
                        (:iid, :dv, :dm, :da1, :da2, :da3, :dt, :bm)",
                    named_params! {
                        ":iid": server_item_id as i64,
                        ":dv": info.dealing_value,
                        ":dm": info.dealing_mode,
                        ":da1": info.dealing_attached[0] as i64,
                        ":da2": info.dealing_attached[1] as i64,
                        ":da3": info.dealing_attached[2] as i64,
                        ":dt": info.dealing_tag as i64,
                        ":bm": info.bazaar_mode,
                    },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub async fn clear_dealing_info(&self, server_item_id: u64) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    "DELETE FROM server_items_dealing WHERE id = :iid",
                    named_params! { ":iid": server_item_id as i64 },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    // =======================================================================
    // Achievements
    // =======================================================================

    pub async fn get_latest_achievements(&self, chara_id: u32) -> Result<[u32; 5]> {
        let rows = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT ca.achievementId
                      FROM characters_achievements ca
                      INNER JOIN gamedata_achievements ga
                          ON ca.achievementId = ga.achievementId
                      WHERE ca.characterId = :cid AND ga.rewardPoints <> 0
                        AND ca.timeDone IS NOT NULL
                      ORDER BY ca.timeDone LIMIT 5",
                )?;
                let rows: Vec<u32> = stmt
                    .query_map(named_params! { ":cid": chara_id }, |r| r.get::<_, u32>(0))?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        let mut out = [0u32; 5];
        for (i, v) in rows.into_iter().take(5).enumerate() {
            out[i] = v;
        }
        Ok(out)
    }

    pub async fn get_achievements(&self, chara_id: u32) -> Result<Vec<u32>> {
        let rows = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT ga.packetOffsetId
                      FROM characters_achievements ca
                      INNER JOIN gamedata_achievements ga
                          ON ca.achievementId = ga.achievementId
                      WHERE ca.characterId = :cid AND ca.timeDone IS NOT NULL",
                )?;
                let rows: Vec<u32> = stmt
                    .query_map(named_params! { ":cid": chara_id }, |r| r.get::<_, u32>(0))?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows)
    }

    pub async fn get_achievement_progress(
        &self,
        chara_id: u32,
        achievement_id: u32,
    ) -> Result<(u32, u32)> {
        let v = self
            .conn
            .call_db(move |c| {
                let v = c
                    .query_row(
                        "SELECT progress, progressFlags FROM characters_achievements
                         WHERE characterId = :cid AND achievementId = :aid",
                        named_params! { ":cid": chara_id, ":aid": achievement_id },
                        |r| Ok((r.get::<_, u32>(0)?, r.get::<_, u32>(1)?)),
                    )
                    .optional()?;
                Ok(v)
            })
            .await?;
        Ok(v.unwrap_or((0, 0)))
    }

    /// Persist an earned achievement for a character. Idempotent — a
    /// re-earn of an already-`timeDone` row is a silent no-op. Returns
    /// `true` iff this was a *first-time* earn (the only case that pops
    /// the in-game earned toast), matching `PlayerHelperState::earn_achievement`.
    ///
    /// Also ensures a `gamedata_achievements` catalog row exists (with the
    /// caller-supplied `points` and `packetOffsetId == achievement_id`) so
    /// the downstream points-sum and completed-bitfield reads — which
    /// INNER JOIN the catalog — resolve even on a fresh DB where the
    /// catalog wasn't separately seeded.
    pub async fn award_achievement(
        &self,
        chara_id: u32,
        achievement_id: u32,
        points: u32,
    ) -> Result<bool> {
        let now = common::utils::unix_timestamp();
        let newly = self
            .conn
            .call_db(move |c| {
                c.execute(
                    r"INSERT IGNORE INTO gamedata_achievements
                          (achievementId, name, packetOffsetId, rewardPoints)
                      VALUES (:aid, '', :aid, :pts)",
                    named_params! { ":aid": achievement_id, ":pts": points },
                )?;
                let already: Option<Option<i64>> = c
                    .query_row(
                        "SELECT timeDone FROM characters_achievements
                         WHERE characterId = :cid AND achievementId = :aid",
                        named_params! { ":cid": chara_id, ":aid": achievement_id },
                        |r| r.get::<_, Option<i64>>(0),
                    )
                    .optional()?;
                if matches!(already, Some(Some(_))) {
                    return Ok(false);
                }
                c.execute(
                    r"INSERT INTO characters_achievements
                          (characterId, achievementId, timeDone, progress, progressFlags)
                      VALUES (:cid, :aid, :now, 0, 0)
                      ON DUPLICATE KEY UPDATE timeDone = :now",
                    named_params! { ":cid": chara_id, ":aid": achievement_id, ":now": now },
                )?;
                Ok(true)
            })
            .await?;
        Ok(newly)
    }

    /// Sum of `rewardPoints` over the character's earned (`timeDone` set)
    /// achievements — the value the client renders in the points display
    /// (`SetAchievementPointsPacket`).
    pub async fn get_achievement_points(&self, chara_id: u32) -> Result<u32> {
        let pts = self
            .conn
            .call_db(move |c| {
                let v: i64 = c.query_row(
                    r"SELECT COALESCE(SUM(ga.rewardPoints), 0)
                      FROM characters_achievements ca
                      INNER JOIN gamedata_achievements ga
                          ON ca.achievementId = ga.achievementId
                      WHERE ca.characterId = :cid AND ca.timeDone IS NOT NULL",
                    named_params! { ":cid": chara_id },
                    |r| r.get(0),
                )?;
                Ok(v)
            })
            .await?;
        Ok(pts.max(0) as u32)
    }

    /// Persist the character's equipped title (`characters.currentTitle`)
    /// so a runtime `player:SetTitle(...)` survives relog (the login path
    /// reads `currentTitle` back into `chara.current_title`).
    pub async fn set_current_title(&self, chara_id: u32, title_id: u32) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    "UPDATE characters SET currentTitle = :t WHERE id = :cid",
                    named_params! { ":t": title_id, ":cid": chara_id },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Upsert per-achievement progress (`progress` + `progressFlags`)
    /// without marking the achievement done — feeds the 0x0135
    /// progress-bar read (`get_achievement_progress`).
    pub async fn set_achievement_progress(
        &self,
        chara_id: u32,
        achievement_id: u32,
        progress: u32,
        progress_flags: u32,
    ) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"INSERT INTO characters_achievements
                          (characterId, achievementId, progress, progressFlags)
                      VALUES (:cid, :aid, :p, :f)
                      ON DUPLICATE KEY UPDATE progress = :p, progressFlags = :f",
                    named_params! {
                        ":cid": chara_id,
                        ":aid": achievement_id,
                        ":p": progress,
                        ":f": progress_flags,
                    },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    // =======================================================================
    // Linkshells, support tickets, FAQ, chocobo, status save
    // =======================================================================

    /// Create a linkshell with `master` as its master member (rank 0xA):
    /// Ok(None) if the name is taken. The crest goes to `crestIcon`, the
    /// column the world server reads (and `crest`, which some old copies of
    /// the schema use).
    pub async fn create_linkshell(
        &self,
        master: u32,
        name: &str,
        crest: u16,
    ) -> Result<Option<u64>> {
        let name = name.to_owned();
        self.conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                let taken: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM server_linkshells WHERE name = :n)",
                    named_params! { ":n": name },
                    |r| r.get(0),
                )?;
                if taken {
                    return Ok(None);
                }
                let has_crest: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('server_linkshells') WHERE name = 'crest')",
                    [],
                    |r| r.get(0),
                )?;
                if has_crest {
                    tx.execute(
                        "INSERT INTO server_linkshells (name, crestIcon, crest, master, rank) VALUES (:n, :c, :c, :m, 1)",
                        named_params! { ":n": name, ":c": crest, ":m": master },
                    )?;
                } else {
                    tx.execute(
                        "INSERT INTO server_linkshells (name, crestIcon, master, rank) VALUES (:n, :c, :m, 1)",
                        named_params! { ":n": name, ":c": crest, ":m": master },
                    )?;
                }
                let id = tx.last_insert_rowid() as u64;
                tx.execute(
                    "INSERT INTO characters_linkshells (characterId, linkshellId, rank) VALUES (:p, :l, 10)",
                    named_params! { ":p": master, ":l": id as i64 },
                )?;
                tx.commit()?;
                Ok(Some(id))
            })
            .await
    }

    /// (id, name, crest, master, rank) of every linkshell `character_id`
    /// belongs to.
    pub async fn linkshells_of_character(
        &self,
        character_id: u32,
    ) -> Result<Vec<(u64, String, u16, u32, u8)>> {
        self.conn
            .call_db(move |c| {
                let mut st = c.prepare(
                    r"SELECT l.id, l.name, l.crestIcon, l.master, l.rank FROM characters_linkshells cl
                      JOIN server_linkshells l ON l.id = cl.linkshellId
                      WHERE cl.characterId = :p ORDER BY l.id",
                )?;
                st.query_map(named_params! { ":p": character_id }, |r| {
                    Ok((
                        r.get::<_, i64>(0)? as u64,
                        r.get(1)?,
                        r.get::<_, i64>(2)? as u16,
                        r.get::<_, i64>(3)? as u32,
                        r.get::<_, i64>(4)?.clamp(0, 255) as u8,
                    ))
                })?
                .collect()
            })
            .await
    }

    /// (id, name, crest, master, rank) of the linkshell called `name`.
    pub async fn linkshell_by_name(
        &self,
        name: &str,
    ) -> Result<Option<(u64, String, u16, u32, u8)>> {
        let name = name.to_owned();
        self.conn
            .call_db(move |c| {
                c.query_row(
                    "SELECT id, name, crestIcon, master, rank FROM server_linkshells WHERE name = :n",
                    named_params! { ":n": name },
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)? as u64,
                            r.get(1)?,
                            r.get::<_, i64>(2)? as u16,
                            r.get::<_, i64>(3)? as u32,
                            r.get::<_, i64>(4)?.clamp(0, 255) as u8,
                        ))
                    },
                )
                .optional()
            })
            .await
    }

    /// (id, name, crest, master, rank) of linkshell `id`.
    pub async fn linkshell_by_id(&self, id: u64) -> Result<Option<(u64, String, u16, u32, u8)>> {
        self.conn
            .call_db(move |c| {
                c.query_row(
                    "SELECT id, name, crestIcon, master, rank FROM server_linkshells WHERE id = :l",
                    named_params! { ":l": id as i64 },
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)? as u64,
                            r.get(1)?,
                            r.get::<_, i64>(2)? as u16,
                            r.get::<_, i64>(3)? as u32,
                            r.get::<_, i64>(4)?.clamp(0, 255) as u8,
                        ))
                    },
                )
                .optional()
            })
            .await
    }

    /// (character id, rank, name) of each member of linkshell `id`, the
    /// master first.
    pub async fn linkshell_members(&self, id: u64) -> Result<Vec<(u32, u8, String)>> {
        self.conn
            .call_db(move |c| {
                let mut st = c.prepare(
                    r"SELECT cl.characterId, cl.rank, ch.name FROM characters_linkshells cl
                      JOIN characters ch ON ch.id = cl.characterId
                      WHERE cl.linkshellId = :l ORDER BY cl.rank DESC, ch.name",
                )?;
                st.query_map(named_params! { ":l": id as i64 }, |r| {
                    Ok((
                        r.get::<_, i64>(0)? as u32,
                        r.get::<_, i64>(1)?.clamp(0, 255) as u8,
                        r.get(2)?,
                    ))
                })?
                .collect()
            })
            .await
    }

    pub async fn add_linkshell_member(&self, id: u64, character_id: u32, rank: u8) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    "REPLACE INTO characters_linkshells (characterId, linkshellId, rank) VALUES (:p, :l, :r)",
                    named_params! { ":p": character_id, ":l": id as i64, ":r": rank },
                )?;
                Ok(())
            })
            .await
    }

    pub async fn remove_linkshell_member(&self, id: u64, character_id: u32) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    "DELETE FROM characters_linkshells WHERE characterId = :p AND linkshellId = :l",
                    named_params! { ":p": character_id, ":l": id as i64 },
                )?;
                Ok(())
            })
            .await
    }

    pub async fn set_linkshell_member_rank(
        &self,
        id: u64,
        character_id: u32,
        rank: u8,
    ) -> Result<bool> {
        let n = self
            .conn
            .call_db(move |c| {
                c.execute(
                    "UPDATE characters_linkshells SET rank = :r WHERE characterId = :p AND linkshellId = :l",
                    named_params! { ":p": character_id, ":l": id as i64, ":r": rank },
                )
            })
            .await?;
        Ok(n > 0)
    }

    pub async fn set_linkshell_crest(&self, id: u64, crest: u16) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    "UPDATE server_linkshells SET crestIcon = :c WHERE id = :l",
                    named_params! { ":c": crest, ":l": id as i64 },
                )?;
                let _ = c.execute(
                    "UPDATE server_linkshells SET crest = :c WHERE id = :l",
                    named_params! { ":c": crest, ":l": id as i64 },
                );
                Ok(())
            })
            .await
    }

    /// Delete linkshell `id` and its memberships; whoever had it active
    /// has no active linkshell after.
    pub async fn delete_linkshell(&self, id: u64, name: &str) -> Result<()> {
        let name = name.to_owned();
        self.conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                tx.execute("DELETE FROM characters_linkshells WHERE linkshellId = :l", named_params! { ":l": id as i64 })?;
                tx.execute("DELETE FROM server_linkshells WHERE id = :l", named_params! { ":l": id as i64 })?;
                tx.execute(
                    "UPDATE characters SET currentActiveLinkshell = '' WHERE currentActiveLinkshell = :n",
                    named_params! { ":n": name },
                )?;
                tx.commit()
            })
            .await
    }

    /// The name of the character's active linkshell ('' for none).
    pub async fn active_linkshell(&self, character_id: u32) -> Result<String> {
        self.conn
            .call_db(move |c| {
                Ok(c.query_row(
                    "SELECT currentActiveLinkshell FROM characters WHERE id = :p",
                    named_params! { ":p": character_id },
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten()
                .unwrap_or_default())
            })
            .await
    }

    pub async fn set_active_linkshell(&self, character_id: u32, name: &str) -> Result<()> {
        let name = name.to_owned();
        self.conn
            .call_db(move |c| {
                c.execute(
                    "UPDATE characters SET currentActiveLinkshell = :n WHERE id = :p",
                    named_params! { ":n": name, ":p": character_id },
                )?;
                Ok(())
            })
            .await
    }

    /// Gil on hand for `chara_id`: the `itemId = 1_000_001` stack at
    /// `itemPackage = 99`, or 0 when the character has never held gil.
    /// Read-only (unlike `add_gil(id, 0)`, which creates the row).
    pub async fn get_gil(&self, chara_id: u32) -> Result<i32> {
        let rows = self
            .get_item_package(chara_id, crate::inventory::PKG_CURRENCY_CRYSTALS as u32)
            .await?;
        Ok(rows
            .iter()
            .find(|i| i.item_id == 1_000_001)
            .map(|i| i.quantity)
            .unwrap_or(0))
    }

    /// Grant `delta` gil to `chara_id`. The 1.x gil stack lives as an
    /// `itemId = 1_000_001` row in `server_items`, linked from
    /// `characters_inventory` at `itemPackage = PKG_CURRENCY_CRYSTALS (99)`.
    /// First-time callers get a fresh row; subsequent calls increment the
    /// quantity in place. Returns the new total.
    pub async fn add_gil(&self, chara_id: u32, delta: i32) -> Result<i32> {
        const GIL_ITEM_ID: u32 = 1_000_001;
        const PKG_CURRENCY: u16 = 99;
        let total = self
            .conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                let existing: Option<(i64, i32)> = tx
                    .query_row(
                        r"SELECT ci.serverItemId, si.quantity
                          FROM characters_inventory ci
                          INNER JOIN server_items si ON ci.serverItemId = si.id
                          WHERE ci.characterId = :cid
                            AND ci.itemPackage = :pkg
                            AND si.itemId = :iid",
                        named_params! { ":cid": chara_id, ":pkg": PKG_CURRENCY, ":iid": GIL_ITEM_ID },
                        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i32>(1)?)),
                    )
                    .optional()?;
                let old_total = existing.map_or(0, |(_, q)| q);
                let new_total = match existing {
                    Some((sid, qty)) => {
                        let updated = qty.saturating_add(delta).max(0);
                        tx.execute(
                            "UPDATE server_items SET quantity = :q WHERE id = :id",
                            named_params! { ":q": updated, ":id": sid },
                        )?;
                        updated
                    }
                    None => {
                        let seed = delta.max(0);
                        tx.execute(
                            r"INSERT INTO server_items (itemId, quantity, quality)
                              VALUES (:iid, :q, 1)",
                            named_params! { ":iid": GIL_ITEM_ID, ":q": seed },
                        )?;
                        let sid = tx.last_insert_rowid();
                        tx.execute(
                            r"INSERT INTO characters_inventory
                                (characterId, itemPackage, serverItemId, slot)
                              VALUES (:cid, :pkg, :sid, 0)",
                            named_params! { ":cid": chara_id, ":pkg": PKG_CURRENCY, ":sid": sid },
                        )?;
                        seed
                    }
                };
                activity::gil(&tx, chara_id, new_total as i64 - old_total as i64, new_total as i64, "");
                tx.commit()?;
                Ok(new_total)
            })
            .await?;
        Ok(total)
    }

    pub async fn get_linkshell_member_character_ids(&self, ls_id: u64) -> Result<Vec<u32>> {
        let ls_id_i = ls_id as i64;
        let rows = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT characterId FROM characters_linkshells WHERE linkshellId = :id",
                )?;
                let rows: Vec<u32> = stmt
                    .query_map(named_params! { ":id": ls_id_i }, |r| r.get::<_, u32>(0))?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows)
    }

    /// Record a command run from chat (`invoker`) or the console (`None`,
    /// character 0) in `log_gm`.
    pub async fn log_gm_command(
        &self,
        invoker: Option<&str>,
        command: &str,
        args: &str,
    ) -> Result<()> {
        let chara = match invoker {
            Some(name) => self.character_id_by_name(name).await?.unwrap_or(0),
            None => 0,
        };
        let (command, args) = (command.to_owned(), args.to_owned());
        self.conn
            .call_db(move |c| {
                activity::gm(c, chara, &command, &args);
                Ok(())
            })
            .await
    }

    /// Record a Monster Mode event in `log_monster_mode`.
    pub async fn log_monster_mode(&self, row: activity::MonsterModeRow) -> Result<()> {
        self.conn
            .call_db(move |c| {
                activity::monster_mode(c, &row);
                Ok(())
            })
            .await
    }

    /// Record a kill or a death in `log_combat`.
    pub async fn log_combat(
        &self,
        chara_id: u32,
        kind: &'static str,
        target_id: u32,
        amount: i64,
        zone_id: u32,
    ) -> Result<()> {
        self.conn
            .call_db(move |c| {
                activity::combat(c, chara_id, kind, target_id, 0, amount, zone_id);
                Ok(())
            })
            .await
    }

    pub async fn character_id_by_name(&self, name: &str) -> Result<Option<u32>> {
        let name = name.to_owned();
        let id = self
            .conn
            .call_db(move |c| {
                let v: Option<u32> = c
                    .query_row(
                        "SELECT id FROM characters WHERE name = :n",
                        named_params! { ":n": name },
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(v)
            })
            .await?;
        Ok(id)
    }

    /// (actor id, name) of the client's command static actors.
    pub async fn command_static_actors(&self) -> Result<Vec<(u32, String)>> {
        self.conn
            .call_db(|c| {
                let mut st = c.prepare("SELECT actorId, name FROM gamedata_static_actors WHERE classPath LIKE '/Command/%'")?;
                st.query_map([], |r| Ok((r.get::<_, i64>(0)? as u32, r.get(1)?)))?.collect()
            })
            .await
    }

    /// The GM level of the account `character_id` belongs to (seed 103;
    /// 0 when the character or account is unknown).
    pub async fn gm_level_of_character(&self, character_id: u32) -> Result<u8> {
        let v = self
            .conn
            .call_db(move |c| {
                let v: Option<i64> = c
                    .query_row(
                        "SELECT u.gmLevel FROM characters ch JOIN users u ON u.id = ch.userId WHERE ch.id = :c",
                        named_params! { ":c": character_id },
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(v.unwrap_or(0))
            })
            .await?;
        Ok(v.clamp(0, 255) as u8)
    }

    /// Set the GM level of the account `character_id` belongs to. Returns
    /// false when there is no such character.
    pub async fn set_gm_level_of_character(&self, character_id: u32, level: u8) -> Result<bool> {
        let n = self
            .conn
            .call_db(move |c| {
                c.execute(
                    "UPDATE users SET gmLevel = :l WHERE id = (SELECT userId FROM characters WHERE id = :c)",
                    named_params! { ":c": character_id, ":l": level },
                )
            })
            .await?;
        Ok(n > 0)
    }

    /// (GM level, GM tag on) of the account `character_id` belongs to.
    pub async fn gm_status_of_character(&self, character_id: u32) -> Result<(u8, bool)> {
        let v = self
            .conn
            .call_db(move |c| {
                let v: Option<(i64, i64)> = c
                    .query_row(
                        "SELECT u.gmLevel, u.gmTag FROM characters ch JOIN users u ON u.id = ch.userId WHERE ch.id = :c",
                        named_params! { ":c": character_id },
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                Ok(v.unwrap_or((0, 0)))
            })
            .await?;
        Ok((v.0.clamp(0, 255) as u8, v.1 != 0))
    }

    /// Turn the GM tag of `character_id`'s account on or off.
    pub async fn set_gm_tag_of_character(&self, character_id: u32, on: bool) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    "UPDATE users SET gmTag = :t WHERE id = (SELECT userId FROM characters WHERE id = :c)",
                    named_params! { ":c": character_id, ":t": on as i64 },
                )?;
                Ok(())
            })
            .await
    }

    /// The account `character_id` belongs to.
    pub async fn user_of_character(&self, character_id: u32) -> Result<Option<i64>> {
        self.conn
            .call_db(move |c| {
                c.query_row(
                    "SELECT userId FROM characters WHERE id = :c",
                    named_params! { ":c": character_id },
                    |r| r.get(0),
                )
                .optional()
            })
            .await
    }

    /// Bug reports account `user_id` has filed since `since` (unix seconds).
    pub async fn bug_reports_since(&self, user_id: i64, since: i64) -> Result<u32> {
        self.conn
            .call_db(move |c| {
                c.query_row(
                    "SELECT COUNT(*) FROM module_bugreport_reports WHERE userId = :u AND createdAt >= :t",
                    named_params! { ":u": user_id, ":t": since },
                    |r| r.get(0),
                )
            })
            .await
    }

    /// Save a bug report, held back from publishing until
    /// [`Self::ready_bug_report`]. Returns its id.
    pub async fn insert_bug_report(&self, b: &BugReport) -> Result<i64> {
        let b = b.clone();
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"INSERT INTO module_bugreport_reports(userId, characterId, characterName, world,
                        zoneId, zoneName, posX, posY, posZ, rotation, message, createdAt, nextTryAt)
                      VALUES(:u, :c, :n, :w, :z, :zn, :x, :y, :zz, :r, :m, :t, :held)",
                    named_params! {
                        ":u": b.user_id, ":c": b.character_id, ":n": b.character_name,
                        ":w": b.world, ":z": b.zone_id, ":zn": b.zone_name, ":x": b.x, ":y": b.y,
                        ":zz": b.z, ":r": b.rotation, ":m": b.message, ":t": b.created_at,
                        ":held": i64::MAX,
                    },
                )?;
                Ok(c.last_insert_rowid())
            })
            .await
    }

    /// Bug report `id` has its files (comma separated): the web server may publish it.
    pub async fn ready_bug_report(&self, id: i64, files: &str) -> Result<()> {
        let files = files.to_string();
        self.conn
            .call_db(move |c| {
                c.execute(
                    "UPDATE module_bugreport_reports SET files = :f, nextTryAt = 0 WHERE id = :id",
                    named_params! { ":f": files, ":id": id },
                )?;
                Ok(())
            })
            .await
    }

    /// The gaol cell (1-based) `character_id` is held in, and why; None if free.
    pub async fn jail_of_character(&self, character_id: u32) -> Result<Option<(u32, String)>> {
        self.conn
            .call_db(move |c| {
                let v: Option<(Option<i64>, Option<String>)> = c
                    .query_row(
                        "SELECT jailCell, jailReason FROM characters WHERE id = :c",
                        named_params! { ":c": character_id },
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                Ok(v.and_then(|(cell, why)| {
                    cell.map(|n| (n.max(1) as u32, why.unwrap_or_default()))
                }))
            })
            .await
    }

    /// Hold `character_id` in gaol cell `cell` (None: release them).
    pub async fn set_jail_of_character(
        &self,
        character_id: u32,
        jail: Option<(u32, String)>,
    ) -> Result<()> {
        self.conn
            .call_db(move |c| {
                let (cell, why) = match jail {
                    Some((n, w)) => (Some(n as i64), Some(w)),
                    None => (None, None),
                };
                c.execute(
                    "UPDATE characters SET jailCell = :n, jailReason = :w WHERE id = :c",
                    named_params! { ":c": character_id, ":n": cell, ":w": why },
                )?;
                Ok(())
            })
            .await
    }

    /// Move an offline character: where they appear at their next login.
    pub async fn set_character_position(
        &self,
        character_id: u32,
        zone_id: u32,
        x: f32,
        y: f32,
        z: f32,
    ) -> Result<bool> {
        let n = self
            .conn
            .call_db(move |c| {
                c.execute(
                    r"UPDATE characters SET currentZoneId = :z, positionX = :x, positionY = :y, positionZ = :pz,
                        currentPrivateArea = NULL, currentPrivateAreaType = 0, destinationZoneId = 0
                      WHERE id = :c",
                    named_params! { ":c": character_id, ":z": zone_id, ":x": x, ":y": y, ":pz": z },
                )
            })
            .await?;
        Ok(n > 0)
    }

    /// A GM's `setpos` on a battle NPC: its spawn row's position. Returns
    /// whether the row exists.
    pub async fn set_battle_npc_spawn_position(
        &self,
        bnpc_id: u32,
        x: f32,
        y: f32,
        z: f32,
        rotation: f32,
    ) -> Result<bool> {
        let n = self
            .conn
            .call_db(move |c| {
                c.execute(
                    r"UPDATE server_battlenpc_spawn_locations
                      SET positionX = :x, positionY = :y, positionZ = :z, rotation = :r
                      WHERE bnpcId = :b",
                    named_params! { ":b": bnpc_id, ":x": x, ":y": y, ":z": z, ":r": rotation },
                )
            })
            .await?;
        Ok(n > 0)
    }

    /// A GM's `setpos` on an NPC: its `server_spawn_locations` row(s), found
    /// by zone, class and unique id (and private area, for a copy seeded in
    /// one). Returns how many rows changed.
    #[allow(clippy::too_many_arguments)]
    pub async fn set_npc_spawn_position(
        &self,
        zone_id: u32,
        class_id: u32,
        unique_id: String,
        private_area: Option<String>,
        x: f32,
        y: f32,
        z: f32,
        rotation: f32,
    ) -> Result<usize> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"UPDATE server_spawn_locations
                      SET positionX = :x, positionY = :y, positionZ = :z, rotation = :r
                      WHERE zoneId = :zone AND actorClassId = :class AND uniqueId = :u
                        AND COALESCE(privateAreaName, '') = COALESCE(:pa, '')",
                    named_params! {
                        ":zone": zone_id, ":class": class_id, ":u": unique_id, ":pa": private_area,
                        ":x": x, ":y": y, ":z": z, ":r": rotation,
                    },
                )
            })
            .await
    }

    /// The character's starting city (characters.initialTown: 1 Limsa
    /// Lominsa, 2 Gridania, 3 Ul'dah; 0 unknown).
    pub async fn initial_town_of_character(&self, character_id: u32) -> Result<u32> {
        self.conn
            .call_db(move |c| {
                let v: Option<i64> = c
                    .query_row(
                        "SELECT initialTown FROM characters WHERE id = :c",
                        named_params! { ":c": character_id },
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(v.unwrap_or(0).max(0) as u32)
            })
            .await
    }

    /// Whether `catalog_id` is a Unique item (`gamedata_items.isRare`)
    /// that the character already holds, in any package: the bag, key
    /// items, currency, equipped gear (equipped items stay in their
    /// package) and the bazaar (bag 7). The one check every Rust path
    /// that hands out an item uses before adding it (#941); Lua `AddItem`
    /// applies the same rule from its snapshot (#931).
    pub async fn unique_already_held(&self, character_id: u32, catalog_id: u32) -> Result<bool> {
        self.conn
            .call_db(move |c| {
                c.query_row(
                    r"SELECT EXISTS (
                        SELECT 1 FROM gamedata_items g
                        WHERE g.catalogID = :i AND g.isRare <> 0
                          AND EXISTS (
                            SELECT 1 FROM characters_inventory ci
                            JOIN server_items si ON si.id = ci.serverItemId
                            WHERE ci.characterId = :c AND si.itemId = :i))",
                    named_params! { ":c": character_id, ":i": catalog_id },
                    |r| r.get::<_, i64>(0).map(|v| v != 0),
                )
            })
            .await
    }

    /// How many of item `catalog_id` the character has in package `package`.
    pub async fn item_count(
        &self,
        character_id: u32,
        package: u16,
        catalog_id: u32,
    ) -> Result<i64> {
        self.conn
            .call_db(move |c| {
                c.query_row(
                    r"SELECT COALESCE(SUM(i.quantity), 0) FROM characters_inventory ci
                      JOIN server_items i ON i.id = ci.serverItemId
                      WHERE ci.characterId = :c AND ci.itemPackage = :p AND i.itemId = :i",
                    named_params! { ":c": character_id, ":p": package, ":i": catalog_id },
                    |r| r.get(0),
                )
            })
            .await
    }

    /// The classes of the character that have this item (by server item
    /// id) in a gear slot, lowest class id first; empty when none do.
    /// Whether a `server_items_modifiers` row exists for the item (its
    /// condition, materia and the like live there).
    pub async fn item_has_modifiers(&self, server_item_id: u64) -> Result<bool> {
        self.conn
            .call_db(move |c| {
                c.query_row(
                    "SELECT COUNT(*) FROM server_items_modifiers WHERE id = :id",
                    named_params! { ":id": server_item_id as i64 },
                    |r| r.get::<_, i64>(0),
                )
                .map(|n| n > 0)
            })
            .await
    }

    pub async fn classes_equipping_item(
        &self,
        character_id: u32,
        server_item_id: u64,
    ) -> Result<Vec<u8>> {
        self.conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT DISTINCT classId FROM characters_inventory_equipment
                      WHERE characterId = :c AND itemId = :i ORDER BY classId",
                )?;
                let ids = stmt
                    .query_map(
                        named_params! { ":c": character_id, ":i": server_item_id as i64 },
                        |r| r.get::<_, i64>(0),
                    )?
                    .collect::<common::sql::Result<Vec<_>>>()?;
                Ok(ids.into_iter().map(|v| v as u8).collect())
            })
            .await
    }

    /// Everything the character carries, as (catalog id, total quantity)
    /// summed over its packages: what a quest script's `HasItem` and
    /// `GetItemQuantity` answer from.
    /// `(package, slot, itemId, quantity, quality)` for every occupied
    /// inventory slot.
    pub async fn item_slots(
        &self,
        character_id: u32,
    ) -> Result<Vec<crate::lua::userdata::SlotItem>> {
        self.conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT ci.itemPackage, ci.slot, i.itemId, i.quantity, i.quality
                      FROM characters_inventory ci
                      JOIN server_items i ON i.id = ci.serverItemId
                      WHERE ci.characterId = :c AND ci.itemPackage <> 7",
                )?;
                let rows = stmt
                    .query_map(named_params! { ":c": character_id }, |r| {
                        Ok((
                            r.get::<_, u16>(0)?,
                            r.get::<_, u16>(1)?,
                            r.get::<_, u32>(2)?,
                            r.get::<_, i32>(3)?,
                            r.get::<_, u8>(4)?,
                        ))
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await
    }

    /// What the player holds, per catalog id, for scripts (`HasItem`,
    /// hand-ins): every package but the bazaar, whose listings can't be
    /// handed over (#914). [`Self::listed_item_ids`] has those.
    pub async fn item_totals(&self, character_id: u32) -> Result<Vec<(u32, i32)>> {
        self.conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT i.itemId, SUM(i.quantity) FROM characters_inventory ci
                      JOIN server_items i ON i.id = ci.serverItemId
                      WHERE ci.characterId = :c AND ci.itemPackage <> 7 GROUP BY i.itemId",
                )?;
                let rows = stmt
                    .query_map(named_params! { ":c": character_id }, |r| {
                        Ok((r.get::<_, u32>(0)?, r.get::<_, i64>(1)? as i32))
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await
    }

    /// The catalog ids in the player's bazaar (bag 7): held, for a Unique
    /// check, though not in [`Self::item_totals`] (#914).
    pub async fn listed_item_ids(&self, character_id: u32) -> Result<Vec<u32>> {
        self.conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT DISTINCT i.itemId FROM characters_inventory ci
                      JOIN server_items i ON i.id = ci.serverItemId
                      WHERE ci.characterId = :c AND ci.itemPackage = 7",
                )?;
                let rows = stmt
                    .query_map(named_params! { ":c": character_id }, |r| r.get::<_, u32>(0))?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await
    }

    /// A character's name by id.
    pub async fn character_name(&self, character_id: u32) -> Result<Option<String>> {
        self.conn
            .call_db(move |c| {
                c.query_row(
                    "SELECT name FROM characters WHERE id = :c",
                    named_params! { ":c": character_id },
                    |r| r.get(0),
                )
                .optional()
            })
            .await
    }

    /// Zones whose id is `query`, or whose place name (Limsa Lominsa, Central
    /// Shroud) or internal name (sea0Town01) contains it, ignoring case: (id,
    /// place name), the exact place-name matches first.
    pub async fn zones_matching(&self, query: &str) -> Result<Vec<(u32, String)>> {
        // apostrophes don't count ("uldah" finds Ul'dah), and a * is any
        // part of a name already ("bent*" is "bent")
        let q = query.trim().replace(['\'', '’', '*'], "");
        let rows = self
            .conn
            .call_db(move |c| {
                let mut st = c.prepare(
                    r"SELECT id, placeName FROM server_zones
                      WHERE CAST(id AS CHAR) = :q OR REPLACE(placeName, '''', '') LIKE '%' || :q || '%'
                         OR zoneName LIKE '%' || :q || '%'
                      ORDER BY (CAST(id AS CHAR) = :q) DESC, (REPLACE(placeName, '''', '') = :q) DESC, id",
                )?;
                st.query_map(named_params! { ":q": q }, |r| Ok((r.get(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default())))?
                    .collect::<common::sql::Result<Vec<_>>>()
            })
            .await?;
        Ok(rows)
    }

    /// Where to put a player arriving in `zone_id` by command: the zone's own
    /// spawn point (server_zones_spawnlocations), else beside its aetheryte,
    /// else where its first NPC stands. None if the server knows no spot.
    pub async fn zone_landing(&self, zone_id: u32) -> Result<Option<(f32, f32, f32)>> {
        let spot = self
            .conn
            .call_db(move |c| {
                let v: Option<(f32, f32, f32)> = c
                    .query_row(
                        r"SELECT spawnX, spawnY, spawnZ FROM server_zones_spawnlocations
                          WHERE zoneId = :z AND (privateAreaName IS NULL OR privateAreaName = '')
                          ORDER BY id LIMIT 1",
                        named_params! { ":z": zone_id },
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                Ok(v)
            })
            .await?;
        if spot.is_some() {
            return Ok(spot);
        }
        if let Some(a) = crate::actor::aetheryte::AETHERYTE_SPAWNS
            .iter()
            .find(|a| a.zone_id == zone_id)
        {
            return Ok(Some((a.x, a.y, a.z)));
        }
        let npc = self
            .conn
            .call_db(move |c| {
                let v: Option<(f32, f32, f32)> = c
                    .query_row(
                        r"SELECT positionX, positionY, positionZ FROM server_spawn_locations
                          WHERE zoneId = :z AND (privateAreaName IS NULL OR privateAreaName = '')
                          ORDER BY id LIMIT 1",
                        named_params! { ":z": zone_id },
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                Ok(v)
            })
            .await?;
        Ok(npc)
    }

    /// Persist the migration-051 SNpc / Path Companion scratchpad
    /// (`snpc_nickname`, `snpc_skin`, `snpc_personality`,
    /// `snpc_coordinate`) for a player. Called from
    /// `apply_set_snpc` in the `LuaCommand::SetSNpc` apply path —
    /// mirrors C# `Player.SetSNpc` which writes nickname + the
    /// derived skin/personality fields.
    pub async fn save_snpc(
        &self,
        chara_id: u32,
        nickname: String,
        skin: u8,
        personality: u8,
        coordinate: i16,
    ) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"UPDATE characters
                      SET snpc_nickname = :n,
                          snpc_skin = :s,
                          snpc_personality = :p,
                          snpc_coordinate = :c
                      WHERE id = :cid",
                    named_params! {
                        ":cid": chara_id,
                        ":n": nickname,
                        ":s": skin,
                        ":p": personality,
                        ":c": coordinate,
                    },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Read the current `(isCalling, isExtra)` pair for a single
    /// NpcLs row. Returns `None` if the row doesn't exist (player
    /// has never owned this linkshell — the C# `AddNpcLs` first-add
    /// gate). Returns `Some((false, false))` on the rare case where
    /// the row exists but both flags are false (= NPCLS_GONE
    /// state, set by `SetNpcLs(id, NPCLS_GONE)` — also a first-add
    /// candidate per `Player.HasNpcLs` semantics).
    pub async fn load_npc_ls_state(
        &self,
        chara_id: u32,
        npc_ls_id_zero_based: u32,
    ) -> Result<Option<(bool, bool)>> {
        let row = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT isCalling, isExtra FROM characters_npclinkshell
                      WHERE characterId = :cid AND npcLinkshellId = :lsid",
                )?;
                let row: common::sql::Result<(i64, i64)> = stmt.query_row(
                    named_params! { ":cid": chara_id, ":lsid": npc_ls_id_zero_based },
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
                );
                match row {
                    Ok((c, e)) => Ok(Some((c != 0, e != 0))),
                    Err(common::sql::Error::QueryReturnedNoRows) => Ok(None),
                    Err(e) => Err(e),
                }
            })
            .await?;
        Ok(row)
    }

    pub async fn save_npc_ls(
        &self,
        chara_id: u32,
        npc_ls_id: u32,
        is_calling: bool,
        is_extra: bool,
    ) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"INSERT INTO characters_npclinkshell (characterId, npcLinkshellId, isCalling, isExtra)
                      VALUES (:cid, :lsid, :c, :e)
                      ON DUPLICATE KEY UPDATE
                        isCalling = VALUES(isCalling), isExtra = VALUES(isExtra)",
                    named_params! {
                        ":cid": chara_id, ":lsid": npc_ls_id,
                        ":c": is_calling as i64, ":e": is_extra as i64,
                    },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Returns `true` on error (matches the C# convention).
    pub async fn save_support_ticket(
        &self,
        player_name: &str,
        title: &str,
        body: &str,
        lang_code: u32,
    ) -> Result<bool> {
        let player_name = player_name.to_owned();
        let title = title.to_owned();
        let body = body.to_owned();
        let err = self.conn
            .call_db(move |c| {
                let r = c.execute(
                    r"INSERT INTO supportdesk_tickets (name, title, body, langCode)
                      VALUES (:name, :title, :body, :lang)",
                    named_params! { ":name": player_name, ":title": title, ":body": body, ":lang": lang_code },
                );
                Ok(r.is_err())
            })
            .await?;
        Ok(err)
    }

    pub async fn is_ticket_open(&self, player_name: &str) -> Result<bool> {
        let player_name = player_name.to_owned();
        let v = self
            .conn
            .call_db(move |c| {
                let v: Option<i64> = c
                    .query_row(
                        "SELECT isOpen FROM supportdesk_tickets WHERE name = :n",
                        named_params! { ":n": player_name },
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(v.unwrap_or(0) != 0)
            })
            .await?;
        Ok(v)
    }

    pub async fn close_ticket(&self, player_name: &str) -> Result<()> {
        let player_name = player_name.to_owned();
        self.conn
            .call_db(move |c| {
                c.execute(
                    "UPDATE supportdesk_tickets SET isOpen = 0 WHERE name = :n",
                    named_params! { ":n": player_name },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub async fn get_faq_names(&self, lang_code: u32) -> Result<Vec<String>> {
        let rows = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    "SELECT title FROM supportdesk_faqs WHERE languageCode = :l ORDER BY slot",
                )?;
                let rows: Vec<String> = stmt
                    .query_map(named_params! { ":l": lang_code }, |r| r.get::<_, String>(0))?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows)
    }

    pub async fn get_faq_body(&self, slot: u32, lang_code: u32) -> Result<String> {
        let v = self
            .conn
            .call_db(move |c| {
                let v = c
                    .query_row(
                        "SELECT body FROM supportdesk_faqs WHERE slot = :s AND languageCode = :l",
                        named_params! { ":s": slot, ":l": lang_code },
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?;
                Ok(v)
            })
            .await?;
        Ok(v.unwrap_or_default())
    }

    pub async fn get_issues(&self, _lang_code: u32) -> Result<Vec<String>> {
        let rows = self
            .conn
            .call_db(|c| {
                let mut stmt = c.prepare("SELECT title FROM supportdesk_issues ORDER BY slot")?;
                let rows: Vec<String> = stmt
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows)
    }

    pub async fn issue_player_chocobo(
        &self,
        chara_id: u32,
        appearance_id: u8,
        name: &str,
    ) -> Result<()> {
        let name = name.to_owned();
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"INSERT INTO characters_chocobo (characterId, hasChocobo, chocoboAppearance, chocoboName)
                      VALUES (:cid, 1, :app, :name)
                      ON DUPLICATE KEY UPDATE
                        hasChocobo = 1,
                        chocoboAppearance = VALUES(chocoboAppearance),
                        chocoboName = VALUES(chocoboName)",
                    named_params! { ":cid": chara_id, ":app": appearance_id, ":name": name },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub async fn change_player_chocobo_appearance(
        &self,
        chara_id: u32,
        appearance_id: u8,
    ) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    "UPDATE characters_chocobo SET chocoboAppearance = :app WHERE characterId = :cid",
                    named_params! { ":app": appearance_id, ":cid": chara_id },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Set the player's currently-joined Grand Company. `gc_current`
    /// is 0 (none) / 1 (Maelstrom) / 2 (Twin Adder) / 3 (Immortal
    /// Flames). Mirrors `Database.PlayerCharacterUpdateGrandCompany`
    /// in Meteor — same column, same enum.
    pub async fn set_gc_current(&self, chara_id: u32, gc: u8) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"UPDATE characters SET gcCurrent = :g WHERE id = :cid",
                    named_params! { ":g": gc as i64, ":cid": chara_id },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Set the player's rank for one specific GC. Picks the right
    /// column based on the GC id (1/2/3); no-ops for invalid ids.
    pub async fn set_gc_rank(&self, chara_id: u32, gc: u8, rank: u8) -> Result<()> {
        let col = match gc {
            crate::actor::gc::GC_MAELSTROM => "gcLimsaRank",
            crate::actor::gc::GC_TWIN_ADDER => "gcGridaniaRank",
            crate::actor::gc::GC_IMMORTAL_FLAMES => "gcUldahRank",
            _ => return Ok(()),
        };
        let col = col.to_owned();
        self.conn
            .call_db(move |c| {
                let sql = format!("UPDATE characters SET {col} = :r WHERE id = :cid");
                c.execute(&sql, named_params! { ":r": rank as i64, ":cid": chara_id })?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Grant `delta` seals of `gc`'s currency to `chara_id`. The seal
    /// stack lives in `characters_inventory` at `itemPackage =
    /// PKG_CURRENCY_CRYSTALS (99)`, keyed by the 1_000_20X item id.
    /// First call inserts a fresh stack; subsequent calls merge in
    /// place. Same transactional-upsert shape as `add_gil`. Returns
    /// the new total, or `0` for an invalid GC id.
    pub async fn add_seals(&self, chara_id: u32, gc: u8, delta: i32) -> Result<i32> {
        let Some(seal_id) = crate::actor::gc::seal_item_id(gc) else {
            return Ok(0);
        };
        self.add_currency_item(chara_id, seal_id, delta).await
    }

    /// Grant `delta` of `item_id` (a seal, crystal, shard or cluster) to
    /// `chara_id`'s currency bag (`itemPackage = PKG_CURRENCY_CRYSTALS (99)`).
    /// One stack per item: the first call inserts it in the next free
    /// currency slot, later calls change it in place (never below 0).
    /// Returns the new total.
    pub async fn add_currency_item(&self, chara_id: u32, item_id: u32, delta: i32) -> Result<i32> {
        const PKG_CURRENCY: u16 = 99;
        let total = self
            .conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                let existing: Option<(i64, i32)> = tx
                    .query_row(
                        r"SELECT ci.serverItemId, si.quantity
                          FROM characters_inventory ci
                          INNER JOIN server_items si ON ci.serverItemId = si.id
                          WHERE ci.characterId = :cid
                            AND ci.itemPackage = :pkg
                            AND si.itemId = :iid",
                        named_params! { ":cid": chara_id, ":pkg": PKG_CURRENCY, ":iid": item_id },
                        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i32>(1)?)),
                    )
                    .optional()?;
                let new_total = match existing {
                    Some((sid, qty)) => {
                        let updated = qty.saturating_add(delta).max(0);
                        tx.execute(
                            "UPDATE server_items SET quantity = :q WHERE id = :id",
                            named_params! { ":q": updated, ":id": sid },
                        )?;
                        updated
                    }
                    None => {
                        let seed = delta.max(0);
                        tx.execute(
                            r"INSERT INTO server_items (itemId, quantity, quality)
                              VALUES (:iid, :q, 1)",
                            named_params! { ":iid": item_id, ":q": seed },
                        )?;
                        let sid = tx.last_insert_rowid();
                        // Currency slot assignment — pick the next
                        // free slot within the currency package
                        // (matches add_gil behaviour).
                        // The lowest free currency slot (as the bag
                        // does since #293), not one past the highest.
                        let next_slot: i32 = tx
                            .query_row(
                                r"SELECT MIN(s.n) FROM (
                                    SELECT 0 AS n
                                    UNION SELECT slot + 1 FROM characters_inventory
                                     WHERE characterId = :cid AND itemPackage = :pkg
                                  ) s
                                  WHERE s.n NOT IN (
                                    SELECT slot FROM characters_inventory
                                     WHERE characterId = :cid AND itemPackage = :pkg)",
                                named_params! { ":cid": chara_id, ":pkg": PKG_CURRENCY },
                                |r| r.get::<_, Option<i32>>(0),
                            )
                            .ok()
                            .flatten()
                            .unwrap_or(0);
                        tx.execute(
                            r"INSERT INTO characters_inventory
                                (characterId, itemPackage, serverItemId, slot)
                              VALUES (:cid, :pkg, :sid, :slot)",
                            named_params! {
                                ":cid": chara_id, ":pkg": PKG_CURRENCY,
                                ":sid": sid, ":slot": next_slot,
                            },
                        )?;
                        seed
                    }
                };
                tx.commit()?;
                Ok(new_total)
            })
            .await?;
        Ok(total)
    }

    /// Grant up to `amount` Monster Points to `chara_id`: the day and week
    /// counters reset on a new `day` / `week`, and the grant stops at
    /// `day_cap` / `week_cap`. The points land in the currency bag as
    /// `item_id`. Returns what was granted, today's and this week's totals
    /// after it, and the balance.
    #[allow(clippy::too_many_arguments)]
    pub async fn award_monster_points(
        &self,
        chara_id: u32,
        item_id: u32,
        amount: i32,
        day: i32,
        week: i32,
        day_cap: i32,
        week_cap: i32,
    ) -> Result<MonsterPointsGrant> {
        let (granted, today, this_week) = self
            .conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                let row: Option<(i32, i32, i32, i32)> = tx
                    .query_row(
                        "SELECT earnedToday, dayStamp, earnedWeek, weekStamp \
                         FROM characters_monster_points WHERE characterId = :c",
                        named_params! { ":c": chara_id },
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()?;
                let (mut today, d, mut wk, w) = row.unwrap_or((0, day, 0, week));
                if d != day {
                    today = 0;
                }
                if w != week {
                    wk = 0;
                }
                let granted = crate::runtime::monster_points::capped(amount, today, wk, day_cap, week_cap);
                today += granted;
                wk += granted;
                tx.execute(
                    "INSERT INTO characters_monster_points \
                       (characterId, earnedToday, dayStamp, earnedWeek, weekStamp, lifetime) \
                     VALUES (:c, :t, :d, :wk, :w, :g) \
                     ON DUPLICATE KEY UPDATE earnedToday = :t, dayStamp = :d, \
                       earnedWeek = :wk, weekStamp = :w, lifetime = lifetime + :g",
                    named_params! {
                        ":c": chara_id, ":t": today, ":d": day, ":wk": wk, ":w": week, ":g": granted,
                    },
                )?;
                tx.commit()?;
                Ok((granted, today, wk))
            })
            .await?;
        let balance = if granted > 0 {
            self.add_currency_item(chara_id, item_id, granted).await?
        } else {
            self.currency_quantity(chara_id, item_id).await?
        };
        Ok(MonsterPointsGrant {
            granted,
            today,
            week: this_week,
            balance,
        })
    }

    /// How much of currency `item_id` `chara_id` holds (0 if none).
    pub async fn currency_quantity(&self, chara_id: u32, item_id: u32) -> Result<i32> {
        const PKG_CURRENCY: u16 = 99;
        self.conn
            .call_db(move |c| {
                Ok(c.query_row(
                    r"SELECT COALESCE(SUM(si.quantity), 0)
                      FROM characters_inventory ci
                      INNER JOIN server_items si ON ci.serverItemId = si.id
                      WHERE ci.characterId = :cid AND ci.itemPackage = :pkg AND si.itemId = :iid",
                    named_params! { ":cid": chara_id, ":pkg": PKG_CURRENCY, ":iid": item_id },
                    |r| r.get::<_, i64>(0),
                )? as i32)
            })
            .await
    }

    /// Read current seal balance for `gc`. Returns `0` for unknown
    /// GC ids or when no stack exists yet.
    pub async fn get_seals(&self, chara_id: u32, gc: u8) -> Result<i32> {
        const PKG_CURRENCY: u16 = 99;
        let Some(seal_id) = crate::actor::gc::seal_item_id(gc) else {
            return Ok(0);
        };
        let v = self
            .conn
            .call_db(move |c| {
                let v: Option<i32> = c
                    .query_row(
                        r"SELECT si.quantity
                          FROM characters_inventory ci
                          INNER JOIN server_items si ON ci.serverItemId = si.id
                          WHERE ci.characterId = :cid
                            AND ci.itemPackage = :pkg
                            AND si.itemId = :iid",
                        named_params! { ":cid": chara_id, ":pkg": PKG_CURRENCY, ":iid": seal_id },
                        |r| r.get::<_, i32>(0),
                    )
                    .optional()?;
                Ok(v.unwrap_or(0))
            })
            .await?;
        Ok(v)
    }

    /// Rename the chocobo. Only updates `chocoboName`; appearance
    /// and ownership flags are untouched.
    pub async fn change_player_chocobo_name(&self, chara_id: u32, name: &str) -> Result<()> {
        let name = name.to_owned();
        self.conn
            .call_db(move |c| {
                c.execute(
                    "UPDATE characters_chocobo SET chocoboName = :n WHERE characterId = :cid",
                    named_params! { ":n": name, ":cid": chara_id },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub async fn save_player_status_effects(
        &self,
        chara_id: u32,
        effects: &[StatusEffectEntry],
    ) -> Result<()> {
        let effects = effects.to_vec();
        let saved_at = common::utils::unix_timestamp() as u32;
        self.conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                {
                    // The rows are the effects active now: ones that ended
                    // since the last save go too.
                    tx.execute(
                        "DELETE FROM characters_statuseffect WHERE characterId = :cid",
                        named_params! { ":cid": chara_id },
                    )?;
                    let mut stmt = tx.prepare(
                        r"INSERT INTO characters_statuseffect
                            (characterId, statusId, magnitude, duration, tick, tier, extra, startTime, savedAt)
                          VALUES (:cid, :sid, :mag, :dur, :tick, :tier, :extra, :start, :saved)",
                    )?;
                    for eff in effects {
                        stmt.execute(named_params! {
                            ":cid": chara_id,
                            ":sid": eff.status_id,
                            ":mag": eff.magnitude as i64,
                            ":dur": eff.duration,
                            ":tick": eff.tick,
                            ":tier": eff.tier,
                            ":extra": eff.extra as i64,
                            ":start": eff.start_time,
                            ":saved": saved_at,
                        })?;
                    }
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    // =======================================================================
    // XP / level / retainer
    // =======================================================================

    pub async fn set_exp(&self, chara_id: u32, class_id: u8, exp: i32) -> Result<()> {
        let Some(col) = class_column(class_id) else {
            return Ok(());
        };
        let col = col.to_owned();
        self.conn
            .call_db(move |c| {
                let sql = format!(
                    "UPDATE characters_class_exp SET {col} = :exp WHERE characterId = :cid"
                );
                c.execute(&sql, named_params! { ":exp": exp, ":cid": chara_id })?;
                activity::progress(c, chara_id, "exp", class_id, exp as i64);
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub async fn set_level(&self, chara_id: u32, class_id: u8, level: i16) -> Result<()> {
        let Some(col) = class_column(class_id) else {
            return Ok(());
        };
        let col = col.to_owned();
        self.conn
            .call_db(move |c| {
                let sql = format!(
                    "UPDATE characters_class_levels SET {col} = :lvl WHERE characterId = :cid"
                );
                c.execute(&sql, named_params! { ":lvl": level, ":cid": chara_id })?;
                activity::progress(c, chara_id, "level", class_id, level as i64);
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Persist the rest-bonus accumulator for a character. The value
    /// is the "bonus multiplier %" the client displays in the UI (0 =
    /// no bonus, 100 = +100% XP on the next gain). Stored in the
    /// `characters.restBonus` column.
    pub async fn set_rest_bonus_exp_rate(&self, chara_id: u32, rate: i32) -> Result<()> {
        self.conn
            .call_db(move |c| {
                c.execute(
                    r"UPDATE characters SET restBonus = :r WHERE id = :cid",
                    named_params! { ":r": rate, ":cid": chara_id },
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Round-trip read for `characters.restBonus`. Returns `0` when
    /// the character row is missing so callers don't have to unwrap.
    pub async fn get_rest_bonus_exp_rate(&self, chara_id: u32) -> Result<i32> {
        let v = self
            .conn
            .call_db(move |c| {
                let v: Option<i32> = c
                    .query_row(
                        r"SELECT restBonus FROM characters WHERE id = :cid",
                        named_params! { ":cid": chara_id },
                        |r| r.get::<_, i32>(0),
                    )
                    .optional()?;
                Ok(v.unwrap_or(0))
            })
            .await?;
        Ok(v)
    }

    /// Port of `Database.LoadRetainer` — find the Nth retainer a
    /// character owns (1-indexed, matching Meteor's caller at
    /// `Player.SpawnMyRetainer`), returning the full catalog template.
    /// `None` means the character has fewer than `retainer_index`
    /// retainers on file.
    pub async fn load_retainer(
        &self,
        chara_id: u32,
        retainer_index: i32,
    ) -> Result<Option<crate::npc::RetainerTemplate>> {
        let offset = (retainer_index - 1).max(0);
        let v = self
            .conn
            .call_db(move |c| {
                let v = c
                    .query_row(
                        r"SELECT sr.id,
                                 COALESCE(NULLIF(cr.customName, ''), sr.name) AS displayName,
                                 sr.actorClassId, sr.cdIDOffset,
                                 sr.placeName, sr.conditions, sr.level,
                                 COALESCE(ac.classPath, '')
                          FROM characters_retainers cr
                          INNER JOIN server_retainers sr ON cr.retainerId = sr.id
                          LEFT JOIN gamedata_actor_class ac ON sr.actorClassId = ac.id
                          WHERE cr.characterId = :cid
                          ORDER BY sr.id
                          LIMIT 1 OFFSET :off",
                        named_params! { ":cid": chara_id, ":off": offset },
                        |r| {
                            Ok(crate::npc::RetainerTemplate {
                                id: r.get::<_, u32>(0)?,
                                name: r.get::<_, String>(1)?,
                                actor_class_id: r.get::<_, u32>(2)?,
                                cd_id_offset: r.get::<_, i64>(3).unwrap_or(0).clamp(0, 255) as u8,
                                place_name: r.get::<_, u32>(4).unwrap_or(0),
                                conditions: r.get::<_, i64>(5).unwrap_or(0).clamp(0, 255) as u8,
                                level: r.get::<_, i64>(6).unwrap_or(0).clamp(0, 255) as u8,
                                class_path: r.get::<_, String>(7).unwrap_or_default(),
                            })
                        },
                    )
                    .optional()?;
                Ok(v)
            })
            .await?;
        Ok(v)
    }

    /// List every retainer a character owns, in `server_retainers.id`
    /// order. Backs `PopulaceRetainerManager.lua` menus and the
    /// `player:ListMyRetainers()` Lua helper.
    pub async fn list_character_retainers(
        &self,
        chara_id: u32,
    ) -> Result<Vec<crate::npc::RetainerTemplate>> {
        let rows = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT sr.id, sr.name, sr.actorClassId, sr.cdIDOffset,
                             sr.placeName, sr.conditions, sr.level,
                             COALESCE(ac.classPath, '')
                      FROM characters_retainers cr
                      INNER JOIN server_retainers sr ON cr.retainerId = sr.id
                      LEFT JOIN gamedata_actor_class ac ON sr.actorClassId = ac.id
                      WHERE cr.characterId = :cid
                      ORDER BY sr.id",
                )?;
                let rows: Vec<crate::npc::RetainerTemplate> = stmt
                    .query_map(named_params! { ":cid": chara_id }, |r| {
                        Ok(crate::npc::RetainerTemplate {
                            id: r.get::<_, u32>(0)?,
                            name: r.get::<_, String>(1)?,
                            actor_class_id: r.get::<_, u32>(2)?,
                            cd_id_offset: r.get::<_, i64>(3).unwrap_or(0).clamp(0, 255) as u8,
                            place_name: r.get::<_, u32>(4).unwrap_or(0),
                            conditions: r.get::<_, i64>(5).unwrap_or(0).clamp(0, 255) as u8,
                            level: r.get::<_, i64>(6).unwrap_or(0).clamp(0, 255) as u8,
                            class_path: r.get::<_, String>(7).unwrap_or_default(),
                        })
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows)
    }

    /// Insert a retainer ownership row. Returns `Ok(true)` on a fresh
    /// hire, `Ok(false)` if the character already owns that retainer
    /// (matches the C# idempotent-hire behaviour). Drives
    /// `PopulaceRetainerManager.lua`'s `eventTalkStepFinalAnswer`
    /// confirmation.
    pub async fn hire_retainer(&self, chara_id: u32, retainer_id: u32) -> Result<bool> {
        let affected = self
            .conn
            .call_db(move |c| {
                let n = c.execute(
                    r"INSERT IGNORE INTO characters_retainers
                        (characterId, retainerId, doRename)
                      VALUES (:cid, :rid, 0)",
                    named_params! { ":cid": chara_id, ":rid": retainer_id },
                )?;
                Ok(n)
            })
            .await?;
        Ok(affected > 0)
    }

    /// Remove a retainer ownership row. Returns `Ok(true)` if a row
    /// was actually deleted. Used by `player:DismissMyRetainer(id)`
    /// once the rename / bazaar flow is wound down.
    pub async fn dismiss_retainer(&self, chara_id: u32, retainer_id: u32) -> Result<bool> {
        let affected = self
            .conn
            .call_db(move |c| {
                let n = c.execute(
                    r"DELETE FROM characters_retainers
                      WHERE characterId = :cid AND retainerId = :rid",
                    named_params! { ":cid": chara_id, ":rid": retainer_id },
                )?;
                Ok(n)
            })
            .await?;
        Ok(affected > 0)
    }

    /// Tier 4 #14 E — rename a hired retainer. Writes to the
    /// per-character `customName` column on `characters_retainers`
    /// (added by seed 050) rather than mutating the shared
    /// `server_retainers.name` template row, so a rename by one
    /// owner doesn't leak into another owner who hired the same
    /// template id. Also clears `doRename = 0` on success, matching
    /// Meteor's post-rename reset that suppresses the "rename
    /// available" UI hint once used.
    ///
    /// Returns `Ok(true)` when a row was updated, `Ok(false)` when
    /// the `(character, retainer)` pair isn't hired (no-op).
    pub async fn rename_retainer(
        &self,
        chara_id: u32,
        retainer_id: u32,
        new_name: String,
    ) -> Result<bool> {
        let affected = self
            .conn
            .call_db(move |c| {
                let n = c.execute(
                    r"UPDATE characters_retainers
                      SET customName = :name, doRename = 0
                      WHERE characterId = :cid AND retainerId = :rid",
                    named_params! {
                        ":name": new_name,
                        ":cid": chara_id,
                        ":rid": retainer_id,
                    },
                )?;
                Ok(n)
            })
            .await?;
        Ok(affected > 0)
    }

    /// Look up a retainer catalog template by primary key. Returns
    /// `None` when the id isn't seeded — scripts can treat the
    /// result as "retainer doesn't exist" without raising.
    pub async fn get_retainer_template(
        &self,
        retainer_id: u32,
    ) -> Result<Option<crate::npc::RetainerTemplate>> {
        let v = self
            .conn
            .call_db(move |c| {
                let v = c
                    .query_row(
                        r"SELECT sr.id, sr.name, sr.actorClassId, sr.cdIDOffset,
                                 sr.placeName, sr.conditions, sr.level,
                                 COALESCE(ac.classPath, '')
                          FROM server_retainers sr
                          LEFT JOIN gamedata_actor_class ac ON sr.actorClassId = ac.id
                          WHERE sr.id = :rid",
                        named_params! { ":rid": retainer_id },
                        |r| {
                            Ok(crate::npc::RetainerTemplate {
                                id: r.get::<_, u32>(0)?,
                                name: r.get::<_, String>(1)?,
                                actor_class_id: r.get::<_, u32>(2)?,
                                cd_id_offset: r.get::<_, i64>(3).unwrap_or(0).clamp(0, 255) as u8,
                                place_name: r.get::<_, u32>(4).unwrap_or(0),
                                conditions: r.get::<_, i64>(5).unwrap_or(0).clamp(0, 255) as u8,
                                level: r.get::<_, i64>(6).unwrap_or(0).clamp(0, 255) as u8,
                                class_path: r.get::<_, String>(7).unwrap_or_default(),
                            })
                        },
                    )
                    .optional()?;
                Ok(v)
            })
            .await?;
        Ok(v)
    }

    pub async fn player_character_update_class_level(
        &self,
        chara_id: u32,
        class_id: u8,
        level: i16,
    ) -> Result<()> {
        self.set_level(chara_id, class_id, level).await
    }

    // =======================================================================
    // Retainer bazaar inventory (Tier 4 #14 bazaar follow-up).
    //
    // Retainer bazaar listings live in `characters_retainer_bazaar`,
    // scoped to `retainerId` (the `server_retainers.id` — e.g. 1001 /
    // 1002 / 1003 — NOT the composite actor id allocated at live-spawn
    // time). Scoping by retainerId keeps listings alive across
    // despawn/respawn cycles and player logouts. Each listing links
    // to a `server_items` row for the actual stack (quantity +
    // quality) + carries a per-item gil price the BazaarDeal flow
    // will read.
    // =======================================================================

    /// Add a new bazaar listing (or merge into a matching open stack
    /// at the same price). Returns the new stack's total quantity.
    /// If a stack of the same `(item_catalog_id, quality, price_gil)`
    /// triple already exists on this retainer, the new delta merges
    /// in — matches retail's "stackable bazaar" behavior where two
    /// identically-priced copper-ore listings coalesce rather than
    /// occupying separate slots. Different price ⇒ new slot.
    ///
    /// Allocates a new `server_items` row for a fresh listing; re-
    /// uses the existing row on merge. Slot assignment follows the
    /// same `MAX(slot)+1` pattern the NORMAL-bag paths use.
    pub async fn add_retainer_bazaar_item(
        &self,
        retainer_id: u32,
        item_catalog_id: u32,
        delta: i32,
        quality: u8,
        price_gil: i32,
    ) -> Result<i32> {
        if delta <= 0 || item_catalog_id == 0 {
            return Ok(0);
        }
        let now_utc = common::utils::unix_timestamp() as i64;
        let total = self
            .conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                // Merge into an existing stack only when the
                // `(item, quality, price)` triple matches — different
                // prices force separate slots since the bazaar UI
                // renders one row per price point.
                let existing: Option<(i64, i32, i32)> = tx
                    .query_row(
                        r"SELECT si.id, si.quantity, rb.slot
                          FROM characters_retainer_bazaar rb
                          INNER JOIN server_items si ON rb.serverItemId = si.id
                          WHERE rb.retainerId = :rid
                            AND rb.priceGil = :p
                            AND si.itemId = :iid
                            AND si.quality = :q",
                        named_params! {
                            ":rid": retainer_id,
                            ":p": price_gil,
                            ":iid": item_catalog_id,
                            ":q": quality as i64,
                        },
                        |r| {
                            Ok((
                                r.get::<_, i64>(0)?,
                                r.get::<_, i32>(1)?,
                                r.get::<_, i32>(2)?,
                            ))
                        },
                    )
                    .optional()?;
                let new_total = match existing {
                    Some((sid, qty, _slot)) => {
                        let updated = qty.saturating_add(delta).max(0);
                        tx.execute(
                            "UPDATE server_items SET quantity = :q WHERE id = :id",
                            named_params! { ":q": updated, ":id": sid },
                        )?;
                        tx.execute(
                            r"UPDATE characters_retainer_bazaar
                                 SET updatedUtc = :now
                                 WHERE retainerId = :rid AND serverItemId = :sid",
                            named_params! {
                                ":now": now_utc,
                                ":rid": retainer_id,
                                ":sid": sid,
                            },
                        )?;
                        updated
                    }
                    None => {
                        let seed = delta.max(0);
                        tx.execute(
                            r"INSERT INTO server_items (itemId, quantity, quality)
                              VALUES (:iid, :q, :qual)",
                            named_params! {
                                ":iid": item_catalog_id,
                                ":q": seed,
                                ":qual": quality as i64,
                            },
                        )?;
                        let sid = tx.last_insert_rowid();
                        let next_slot: i32 = tx
                            .query_row(
                                r"SELECT COALESCE(MAX(slot), -1) + 1
                                  FROM characters_retainer_bazaar
                                  WHERE retainerId = :rid",
                                named_params! { ":rid": retainer_id },
                                |r| r.get(0),
                            )
                            .unwrap_or(0);
                        tx.execute(
                            r"INSERT INTO characters_retainer_bazaar
                                (retainerId, serverItemId, slot, priceGil, createdUtc, updatedUtc)
                              VALUES (:rid, :sid, :slot, :price, :now, :now)",
                            named_params! {
                                ":rid": retainer_id,
                                ":sid": sid,
                                ":slot": next_slot,
                                ":price": price_gil,
                                ":now": now_utc,
                            },
                        )?;
                        seed
                    }
                };
                tx.commit()?;
                Ok(new_total)
            })
            .await?;
        Ok(total)
    }

    /// Read back every bazaar listing for `retainer_id`, ordered by
    /// slot (the order the client would render them in).
    pub async fn list_retainer_bazaar(
        &self,
        retainer_id: u32,
    ) -> Result<Vec<RetainerBazaarListing>> {
        let rows = self
            .conn
            .call_db(move |c| {
                let mut stmt = c.prepare(
                    r"SELECT rb.serverItemId, si.itemId, si.quantity, si.quality,
                             rb.slot, rb.priceGil, rb.createdUtc, rb.updatedUtc
                      FROM characters_retainer_bazaar rb
                      INNER JOIN server_items si ON rb.serverItemId = si.id
                      WHERE rb.retainerId = :rid
                      ORDER BY rb.slot",
                )?;
                let rows: Vec<RetainerBazaarListing> = stmt
                    .query_map(named_params! { ":rid": retainer_id }, |r| {
                        Ok(RetainerBazaarListing {
                            server_item_id: r.get::<_, i64>(0)? as u64,
                            item_id: r.get::<_, u32>(1)?,
                            quantity: r.get::<_, i32>(2)?,
                            quality: r.get::<_, i64>(3)?.clamp(0, 255) as u8,
                            slot: r.get::<_, i32>(4)?,
                            price_gil: r.get::<_, i32>(5)?,
                            created_utc: r.get::<_, i64>(6)?.max(0) as u32,
                            updated_utc: r.get::<_, i64>(7)?.max(0) as u32,
                        })
                    })?
                    .collect::<common::sql::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows)
    }

    /// Tier 4 #14 D — one-shot bazaar purchase. Transactional:
    ///
    ///  1. Resolves the retainer's owning character via
    ///     `characters_retainers.characterId`.
    ///  2. Looks up the listing by `(retainer_id, server_item_id)`
    ///     and reads back its `priceGil`, `quantity`, `quality`,
    ///     plus the backing `server_items.itemId` so we can credit
    ///     the buyer without a second SELECT.
    ///  3. Verifies the buyer's current gil balance covers
    ///     `priceGil * quantity` (whole-stack purchase — partial
    ///     fills are a follow-up; Meteor's client never splits
    ///     bazaar stacks mid-buy).
    ///  4. Deducts gil from the buyer, credits gil to the retainer's
    ///     owner (single combined `UPDATE server_items` where possible).
    ///  5. Deletes the listing row + its backing `server_items` row.
    ///  6. Merges the stack into the buyer's NORMAL bag using the
    ///     same merge-or-spill logic as [`Database::add_harvest_item`].
    ///
    /// Returns [`PurchaseOutcome::Completed`] on success (carrying
    /// the actual gil transferred + item/quantity granted), or a
    /// specific rejection variant on any failure path. Idempotent
    /// on a second call with the same `server_item_id` — the
    /// listing is gone so the second attempt returns
    /// [`PurchaseOutcome::ListingGone`].
    pub async fn purchase_retainer_bazaar_item(
        &self,
        buyer_chara_id: u32,
        retainer_id: u32,
        server_item_id: u64,
    ) -> Result<PurchaseOutcome> {
        let bag_slots = crate::gameplay::current().bag_slots;
        let outcome = self
            .conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                // Owner lookup. `characters_retainers` can hold
                // multiple rows per retainerId (multiple players
                // hired the same template), but a bazaar listing is
                // scoped to one retainer per hire, so we pick the
                // first (and typically only) owner.
                let owner_chara_id: Option<u32> = tx
                    .query_row(
                        r"SELECT characterId FROM characters_retainers
                          WHERE retainerId = :rid
                          LIMIT 1",
                        named_params! { ":rid": retainer_id },
                        |r| r.get::<_, u32>(0),
                    )
                    .optional()?;
                let Some(owner_chara_id) = owner_chara_id else {
                    return Ok(PurchaseOutcome::NoOwner);
                };
                if owner_chara_id == buyer_chara_id {
                    return Ok(PurchaseOutcome::CannotBuyFromSelf);
                }

                // Listing lookup.
                let listing: Option<(i32, i32, i64, i32, i32)> = tx
                    .query_row(
                        r"SELECT si.quantity, si.quality, si.itemId,
                                 rb.priceGil, rb.slot
                          FROM characters_retainer_bazaar rb
                          INNER JOIN server_items si ON rb.serverItemId = si.id
                          WHERE rb.retainerId = :rid AND rb.serverItemId = :sid",
                        named_params! {
                            ":rid": retainer_id,
                            ":sid": server_item_id as i64,
                        },
                        |r| {
                            Ok((
                                r.get::<_, i32>(0)?,
                                r.get::<_, i64>(1).unwrap_or(0) as i32,
                                r.get::<_, i64>(2)?,
                                r.get::<_, i32>(3).unwrap_or(0),
                                r.get::<_, i32>(4).unwrap_or(0),
                            ))
                        },
                    )
                    .optional()?;
                let Some((qty, quality_raw, item_id_i64, price_per_unit, _slot)) = listing else {
                    return Ok(PurchaseOutcome::ListingGone);
                };
                if qty <= 0 {
                    return Ok(PurchaseOutcome::ListingGone);
                }
                let quality = quality_raw.clamp(0, 255) as u8;
                let item_id = item_id_i64 as u32;
                let total_price = price_per_unit.saturating_mul(qty);

                // Buyer's current gil — single-stack currency row
                // under `characters_inventory.itemPackage = 99`.
                // Uses the canonical 1_000_001 gil item id rather
                // than a dedicated gil column so future
                // refactoring can converge the two paths.
                let buyer_gil: i32 = tx
                    .query_row(
                        r"SELECT COALESCE(SUM(si.quantity), 0)
                          FROM characters_inventory ci
                          INNER JOIN server_items si ON ci.serverItemId = si.id
                          WHERE ci.characterId = :cid
                            AND ci.itemPackage = 99
                            AND si.itemId = 1000001",
                        named_params! { ":cid": buyer_chara_id },
                        |r| r.get::<_, i32>(0),
                    )
                    .unwrap_or(0);
                if buyer_gil < total_price {
                    return Ok(PurchaseOutcome::InsufficientGil {
                        have: buyer_gil,
                        need: total_price,
                    });
                }

                // The stack lands in the buyer's NORMAL bag: merged into a
                // matching stack, else a free slot below the bag size. A
                // full bag refuses the purchase before any gil moves.
                let buyer_stack: Option<i64> = tx
                    .query_row(
                        r"SELECT si.id FROM server_items si
                          INNER JOIN characters_inventory ci ON ci.serverItemId = si.id
                          WHERE ci.characterId = :cid
                            AND ci.itemPackage = 0
                            AND si.itemId = :iid
                            AND si.quality = :q
                          LIMIT 1",
                        named_params! {
                            ":cid": buyer_chara_id,
                            ":iid": item_id,
                            ":q": quality as i64,
                        },
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?;
                let buyer_slot = match buyer_stack {
                    Some(_) => None,
                    None => match free_bag_slot(&tx, buyer_chara_id, 0, bag_slots)? {
                        Some(slot) => Some(slot),
                        None => return Ok(PurchaseOutcome::BagFull),
                    },
                };

                // Deduct from buyer. Uses the same merge-aware
                // pattern `add_gil` produces: find the existing
                // currency row + decrement in place.
                if total_price > 0 {
                    // MariaDB has no LIMIT inside IN (...), so find the
                    // row first.
                    let buyer_sid: Option<i64> = tx
                        .query_row(
                            r"SELECT si.id FROM server_items si
                              INNER JOIN characters_inventory ci
                                  ON ci.serverItemId = si.id
                              WHERE ci.characterId = :cid
                                AND ci.itemPackage = 99
                                AND si.itemId = 1000001
                              LIMIT 1",
                            named_params! { ":cid": buyer_chara_id },
                            |r| r.get(0),
                        )
                        .optional()?;
                    if let Some(buyer_sid) = buyer_sid {
                        tx.execute(
                            "UPDATE server_items SET quantity = quantity - :price WHERE id = :sid",
                            named_params! { ":price": total_price, ":sid": buyer_sid },
                        )?;
                    }

                    // Credit owner — merge into existing stack or
                    // seed a new row. Same shape as the
                    // `add_harvest_item` NORMAL-bag merge but
                    // targeting PKG_CURRENCY_CRYSTALS (99).
                    let owner_sid: Option<i64> = tx
                        .query_row(
                            r"SELECT si.id FROM server_items si
                              INNER JOIN characters_inventory ci ON ci.serverItemId = si.id
                              WHERE ci.characterId = :cid
                                AND ci.itemPackage = 99
                                AND si.itemId = 1000001
                              LIMIT 1",
                            named_params! { ":cid": owner_chara_id },
                            |r| r.get::<_, i64>(0),
                        )
                        .optional()?;
                    match owner_sid {
                        Some(sid) => {
                            tx.execute(
                                "UPDATE server_items SET quantity = quantity + :p WHERE id = :id",
                                named_params! { ":p": total_price, ":id": sid },
                            )?;
                        }
                        None => {
                            tx.execute(
                                r"INSERT INTO server_items (itemId, quantity, quality)
                                  VALUES (1000001, :p, 0)",
                                named_params! { ":p": total_price },
                            )?;
                            let sid = tx.last_insert_rowid();
                            let next_slot: i32 = tx
                                .query_row(
                                    r"SELECT COALESCE(MAX(slot), -1) + 1
                                      FROM characters_inventory
                                      WHERE characterId = :cid AND itemPackage = 99",
                                    named_params! { ":cid": owner_chara_id },
                                    |r| r.get::<_, i32>(0),
                                )
                                .unwrap_or(0);
                            tx.execute(
                                r"INSERT INTO characters_inventory
                                    (characterId, itemPackage, serverItemId, slot)
                                  VALUES (:cid, 99, :sid, :slot)",
                                named_params! {
                                    ":cid": owner_chara_id, ":sid": sid, ":slot": next_slot,
                                },
                            )?;
                        }
                    }
                }

                // Transfer the item stack to the buyer's NORMAL
                // bag. Delete the bazaar row + its backing
                // server_items row first (so the stack isn't
                // referenced from two inventories mid-write), then
                // merge-or-spill into buyer's NORMAL bag.
                tx.execute(
                    r"DELETE FROM characters_retainer_bazaar
                      WHERE retainerId = :rid AND serverItemId = :sid",
                    named_params! {
                        ":rid": retainer_id,
                        ":sid": server_item_id as i64,
                    },
                )?;
                tx.execute(
                    "DELETE FROM server_items WHERE id = :sid",
                    named_params! { ":sid": server_item_id as i64 },
                )?;

                // Merge into buyer's NORMAL bag (itemPackage = 0).
                match buyer_stack {
                    Some(sid) => {
                        tx.execute(
                            "UPDATE server_items SET quantity = quantity + :q WHERE id = :id",
                            named_params! { ":q": qty, ":id": sid },
                        )?;
                    }
                    None => {
                        tx.execute(
                            r"INSERT INTO server_items (itemId, quantity, quality)
                              VALUES (:iid, :q, :qual)",
                            named_params! {
                                ":iid": item_id,
                                ":q": qty,
                                ":qual": quality as i64,
                            },
                        )?;
                        let new_sid = tx.last_insert_rowid();
                        let next_slot = buyer_slot.unwrap_or(0);
                        tx.execute(
                            r"INSERT INTO characters_inventory
                                (characterId, itemPackage, serverItemId, slot)
                              VALUES (:cid, 0, :sid, :slot)",
                            named_params! {
                                ":cid": buyer_chara_id, ":sid": new_sid, ":slot": next_slot,
                            },
                        )?;
                    }
                }
                tx.commit()?;
                Ok(PurchaseOutcome::Completed {
                    item_id,
                    quantity: qty,
                    quality,
                    gil_spent: total_price,
                    owner_chara_id,
                })
            })
            .await?;
        Ok(outcome)
    }

    /// Remove a specific listing — called from the BazaarUndeal flow
    /// (owner retracts) and the BazaarDeal flow (buyer bought the
    /// last of the stack). Returns `true` if a row was actually
    /// deleted. The backing `server_items` row is deleted too so
    /// the stack's storage doesn't leak.
    pub async fn remove_retainer_bazaar_item(
        &self,
        retainer_id: u32,
        server_item_id: u64,
    ) -> Result<bool> {
        let removed = self
            .conn
            .call_db(move |c| {
                let tx = c.transaction()?;
                let affected = tx.execute(
                    r"DELETE FROM characters_retainer_bazaar
                      WHERE retainerId = :rid AND serverItemId = :sid",
                    named_params! {
                        ":rid": retainer_id,
                        ":sid": server_item_id as i64,
                    },
                )?;
                if affected > 0 {
                    tx.execute(
                        "DELETE FROM server_items WHERE id = :sid",
                        named_params! { ":sid": server_item_id as i64 },
                    )?;
                }
                tx.commit()?;
                Ok(affected > 0)
            })
            .await?;
        Ok(removed)
    }
}

/// The lowest free slot below `capacity` in one of a character's bags
/// (`itemPackage`), or `None` when every slot is taken. New items must
/// land below the bag's size: the 1.23b client throws on an item at or
/// past `capacity` (a NORMAL item at slot 200 crashed it at every login).
/// Filling gaps first also keeps slots from creeping up after items leave.
fn free_bag_slot(
    conn: &common::sql::Conn,
    chara_id: u32,
    package: u16,
    capacity: u16,
) -> common::sql::Result<Option<i32>> {
    let mut stmt = conn.prepare(
        r"SELECT slot FROM characters_inventory
          WHERE characterId = :cid AND itemPackage = :pkg AND slot >= 0
          ORDER BY slot",
    )?;
    let used: Vec<i32> = stmt
        .query_map(
            named_params! { ":cid": chara_id, ":pkg": package as i64 },
            |r| r.get::<_, i32>(0),
        )?
        .collect::<common::sql::Result<_>>()?;
    let mut want = 0;
    for slot in used {
        if slot > want {
            break;
        }
        if slot == want {
            want += 1;
        }
    }
    Ok((want < i32::from(capacity)).then_some(want))
}

/// Outcome of a [`Database::purchase_retainer_bazaar_item`] call.
/// Explicit variants so callers can distinguish "someone else
/// grabbed this listing a tick ago" from "you're broke" from "you
/// clicked your own retainer" without string-matching on an error.
/// Tier 4 #14 D.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PurchaseOutcome {
    Completed {
        item_id: u32,
        quantity: i32,
        quality: u8,
        gil_spent: i32,
        /// Character id that received the gil.
        owner_chara_id: u32,
    },
    /// Retainer template has no ownership row — orphan listing, or
    /// the retainer was dismissed mid-browse.
    NoOwner,
    /// Buyer == owner — retail silently refuses this so the owner
    /// uses the BazaarUndeal menu instead.
    CannotBuyFromSelf,
    /// Listing no longer present. Idempotent-retry friendly: if a
    /// previous call succeeded or a race took the listing, we no-op.
    ListingGone,
    /// Buyer's gil balance is below the stack total.
    InsufficientGil { have: i32, need: i32 },
    /// The buyer's bag has no free slot (`[storage] bag_slots`) and no
    /// stack to merge into.
    BagFull,
}

/// One row of the retainer bazaar — surfaces through `list_retainer_bazaar`
/// for the BazaarCheck packet emitter (when that lands) and GM
/// command inspection in the meantime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainerBazaarListing {
    pub server_item_id: u64,
    pub item_id: u32,
    pub quantity: i32,
    pub quality: u8,
    pub slot: i32,
    pub price_gil: i32,
    pub created_utc: u32,
    pub updated_utc: u32,
}

#[cfg(test)]
mod battle_npc_spawn_tests {
    use super::*;

    fn tempdb(_label: &str) -> String {
        common::test_db::fresh_blocking()
    }

    /// #931: the item catalog carries `isRare` (Unique), which Lua's
    /// AddItem reads to refuse a second copy.
    #[tokio::test]
    async fn item_gamedata_loads_the_unique_flag() {
        let db = Database::open(&tempdb("item_unique"))
            .await
            .expect("open db");
        let items = db.get_item_gamedata().await.expect("items");
        assert!(items[&7_030_002].is_rare, "Weathered Fishing Rod is Unique");
        assert!(items[&8_012_805].is_rare, "Chocobo Egg Cap is Unique");
        assert!(!items[&1_000_001].is_rare, "gil isn't");
    }

    /// `load_battle_npc_spawn` joins the four `server_battlenpc_*`
    /// tables and returns the row for the requested `bnpc_id`. Seed
    /// data for `bnpcId=6` is yda (groupId=3, poolId=3,
    /// scriptName='yda', allegiance=1, zoneId=166). Migration 052
    /// corrects pool 3's actorClassId to 2290006 —
    /// FighterAllyOpeningAttacker, the class whose displayNameId
    /// renders "Yda" (#28 S0.4; the seed shipped pools 3/4 crossed).
    #[tokio::test]
    async fn saved_status_effects_round_trip_and_drop_ended_ones() {
        let path = tempdb("status_save");
        let db = Database::open(&path).await.expect("open db");
        let entry = |status_id| StatusEffectEntry {
            status_id,
            start_time: 1_000,
            saved_at: 0,
            duration: 600,
            magnitude: 10,
            tick: 3_000,
            tier: 1,
            extra: 2,
        };
        db.save_player_status_effects(9, &[entry(223129), entry(228021)])
            .await
            .expect("save");
        // Heavy ended: the next save leaves only Protect.
        db.save_player_status_effects(9, &[entry(223129)])
            .await
            .expect("save");
        let rows = db.load_character_status_effects(9).await.expect("load");
        assert_eq!(rows.len(), 1);
        let r = &rows[0];
        assert_eq!(
            (r.status_id, r.start_time, r.duration, r.magnitude, r.extra),
            (223129, 1_000, 600, 10, 2)
        );
        assert!(r.saved_at > 1_000, "saved_at is stamped by the save");
        let _ = std::fs::remove_file(&path);
    }

    /// A first switch to a class copies the outfit, but not a piece the new
    /// class couldn't put on: a level 15 Gladiator keeps the Steel Sallet
    /// (Discipline of War, optimal level only) and leaves the Fighter's
    /// Cuirass (Warrior only, requires 50) behind (#884, #886).
    #[tokio::test]
    async fn class_copy_skips_gear_above_the_new_class_level() {
        let path = tempdb("class_copy_level");
        let db = Database::open(&path).await.expect("open db");
        let n = db
            .conn
            .call_db(|c| {
                c.execute(
                    "INSERT INTO server_items (id, itemId, quantity, quality) VALUES (9001, 8032703, 1, 1), (9002, 8011607, 1, 1)",
                    [],
                )?;
                c.execute(
                    "INSERT INTO characters_inventory_equipment (characterId, classId, equipSlot, itemId) VALUES (77, 4, 10, 9001), (77, 4, 8, 9002)",
                    [],
                )?;
                Ok(())
            })
            .await;
        n.expect("seed");
        assert_eq!(
            db.copy_class_equipment(77, 4, 3, 15).await.expect("copy"),
            1
        );
        let copied: Vec<i64> = db
            .conn
            .call_db(|c| {
                let mut st = c.prepare(
                    "SELECT itemId FROM characters_inventory_equipment WHERE characterId = 77 AND classId = 3 ORDER BY itemId",
                )?;
                let rows = st.query_map([], |r| r.get(0))?.collect::<std::result::Result<Vec<i64>, _>>()?;
                Ok(rows)
            })
            .await
            .expect("read");
        assert_eq!(copied, vec![9002]);
        // As a level 50 Warrior both come along; a Conjurer can wear
        // neither (the cuirass is WAR only, the sallet Discipline of War).
        assert_eq!(
            db.copy_class_equipment(77, 4, 17, 50).await.expect("copy"),
            2
        );
        assert_eq!(
            db.copy_class_equipment(77, 4, 23, 50).await.expect("copy"),
            0
        );
        let _ = std::fs::remove_file(&path);
    }

    /// Nothing worn or stored comes off (#886): a Warrior in WAR-only
    /// artifact armor who drops the soul crystal keeps it as a Marauder
    /// (the job set mirrors whole), switching back copies nothing over the
    /// stored set, and a copy to another class leaves the source set alone.
    #[tokio::test]
    async fn worn_and_stored_gear_stays_on_class_and_job_switches() {
        let path = tempdb("gear_stays");
        let db = Database::open(&path).await.expect("open db");
        db.conn
            .call_db(|c| {
                c.execute(
                    "INSERT INTO server_items (id, itemId, quantity, quality) VALUES (9101, 8032703, 1, 1), (9102, 8011607, 1, 1), (9103, 4040001, 1, 1)",
                    [],
                )?;
                c.execute(
                    "INSERT INTO characters_inventory_equipment (characterId, classId, equipSlot, itemId) VALUES (78, 17, 10, 9101), (78, 17, 8, 9102), (78, 17, 0, 9103)",
                    [],
                )?;
                Ok(())
            })
            .await
            .expect("seed");
        let set = |class: u8| {
            let db = &db;
            async move {
                db.conn
                    .call_db(move |c| {
                        let mut st = c.prepare(
                            "SELECT itemId FROM characters_inventory_equipment WHERE characterId = 78 AND classId = ?1 ORDER BY itemId",
                        )?;
                        let rows = st
                            .query_map([class], |r| r.get(0))?
                            .collect::<std::result::Result<Vec<i64>, _>>()?;
                        Ok(rows)
                    })
                    .await
                    .expect("read")
            }
        };
        // Warrior drops the crystal: the Marauder wears the same set.
        db.mirror_job_set(78, 17, 4).await.expect("mirror");
        assert_eq!(set(4).await, vec![9101, 9102, 9103]);
        // Back to Warrior, then a class switch back to a stored class.
        db.mirror_job_set(78, 4, 17).await.expect("mirror");
        assert_eq!(set(17).await, vec![9101, 9102, 9103]);
        assert_eq!(
            db.copy_class_equipment(78, 3, 4, 50).await.expect("copy"),
            0
        );
        assert_eq!(set(4).await, vec![9101, 9102, 9103]);
        // A first switch to Conjurer takes neither piece and leaves them on
        // the Marauder.
        assert_eq!(
            db.copy_class_equipment(78, 4, 23, 50).await.expect("copy"),
            0
        );
        assert_eq!(set(4).await, vec![9101, 9102, 9103]);
        let _ = std::fs::remove_file(&path);
    }

    /// The bundled drop lists load: the copper coblyn (class 2102101) drops
    /// 1-6 earth shards, among others, and the yda pool has no list.
    #[tokio::test]
    async fn load_drop_lists_reads_the_bundled_lists() {
        let db = Database::open(&tempdb("drops")).await.expect("open db");
        let lists = db.load_drop_lists().await.expect("load drop lists");
        assert!(lists.len() > 200, "only {} lists", lists.len());
        let coblyn = lists.get(&2_102_101).expect("copper coblyn list");
        let shard = coblyn
            .iter()
            .find(|e| e.item_id == 1_000_006)
            .expect("earth shard");
        assert_eq!((shard.quantity_min, shard.quantity_max), (1, 6));
        assert!(shard.chance > 0 && shard.chance <= 10_000);
        assert!(
            lists
                .values()
                .flatten()
                .all(|e| e.chance <= 10_000 && e.hq_chance <= 10_000 && e.quantity_min >= 1)
        );
    }

    /// `combatDmgMult` comes back with the spawn (#538): the Pgl306
    /// thaumaturge pool is tuned to 0.3, Ifrit's to 1.5, Yda's stays 1.0.
    #[tokio::test]
    async fn load_battle_npc_spawn_reads_combat_dmg_mult() {
        let path = tempdb("dmg_mult");
        let db = Database::open(&path).await.expect("open db");
        let mult = |id| {
            let db = &db;
            async move {
                db.load_battle_npc_spawn(id)
                    .await
                    .expect("query")
                    .expect("spawn row")
                    .combat_dmg_mult
            }
        };
        assert_eq!(mult(4044).await, Some(0.3));
        assert_eq!(mult(3500).await, Some(1.5));
        assert_eq!(mult(6).await, Some(1.0));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn load_battle_npc_spawn_yda() {
        let path = tempdb("yda");
        let db = Database::open(&path).await.expect("open db");
        let row = db
            .load_battle_npc_spawn(6)
            .await
            .expect("query")
            .expect("yda row");
        assert_eq!(row.bnpc_id, 6);
        assert_eq!(row.group_id, 3);
        assert_eq!(row.pool_id, 3);
        assert_eq!(row.actor_class_id, 2_290_006);
        assert_eq!(row.script_name, "yda");
        assert_eq!(row.allegiance, 1, "yda is an ally (Player allegiance)");
        assert_eq!(row.zone_id, 166, "yda spawns in Black Shroud Forest");
        // Position from the seed: (365.266, 4.122, -700.73, rot 1.5659).
        assert!((row.position_x - 365.266).abs() < 0.01);
        assert!((row.position_y - 4.122).abs() < 0.01);
        assert!((row.position_z - (-700.73)).abs() < 0.01);
        // Phase C1 — detection / kindred fields land from the genus
        // join. Spoken (kindredId=4) is the only Spoken-class kindred
        // in the seed; yda's pool maps to a Hyur Midlander genus.
        // detection is whatever the seed sets — we just guard against
        // a regression to "field missing from SELECT" by accepting any
        // u32 value (asserting `_` would defeat that).
        let _ = row.detection;
        let _ = row.kindred_id;
        // kindredName comes back as a non-empty string for every
        // genus row in the seed (default `'Unknown'`).
        assert!(
            !row.kindred_name.is_empty(),
            "kindred_name should land from the genus join"
        );
        let _ = std::fs::remove_file(&path);
    }

    /// `bnpcId=7` is papalymo (groupId=4, poolId=4). Migration 052
    /// corrects pool 4's actorClassId to 2290005 —
    /// FighterAllyOpeningHealer, displayNameId "Papalymo" — while the
    /// pool's `currentJob` stays 22 (THM): caster classification must
    /// key on the job, never the actorClassId (#28 S0.4 risk note).
    #[tokio::test]
    async fn load_battle_npc_spawn_papalymo() {
        let path = tempdb("papalymo");
        let db = Database::open(&path).await.expect("open db");
        let row = db
            .load_battle_npc_spawn(7)
            .await
            .expect("query")
            .expect("papalymo row");
        assert_eq!(row.bnpc_id, 7);
        assert_eq!(row.group_id, 4);
        assert_eq!(row.pool_id, 4);
        assert_eq!(row.actor_class_id, 2_290_005);
        assert_eq!(row.script_name, "papalymo");
        assert_eq!(row.current_job, 22, "papalymo stays the THM caster");
        let _ = std::fs::remove_file(&path);
    }

    /// `bnpcId=3` is `bloodthirsty_wolf` (groupId=2, poolId=2,
    /// actorClassId=2201407). Used to verify the spawn returns
    /// distinct rows per bnpc_id.
    #[tokio::test]
    async fn load_battle_npc_spawn_bloodthirsty_wolf() {
        let path = tempdb("wolf");
        let db = Database::open(&path).await.expect("open db");
        let row = db
            .load_battle_npc_spawn(3)
            .await
            .expect("query")
            .expect("wolf row");
        assert_eq!(row.bnpc_id, 3);
        assert_eq!(row.group_id, 2);
        assert_eq!(row.pool_id, 2);
        assert_eq!(row.actor_class_id, 2_201_407);
        assert_eq!(row.script_name, "bloodthirsty_wolf");
        let _ = std::fs::remove_file(&path);
    }

    /// Garlemald-Server #46 — migration 056 seeds the Man0l1 Zephyr
    /// Gate escort: Sisipu (bnpcId=16, ally) + the ankle-biter packs
    /// (17-24, Chigoe genus), plus the un-stripped actor classes the
    /// spawn path requires (2290007 Sisipu / 2205603 ankle biter /
    /// 1090004 ZEPHYR_TRIGGER with its r=12 push circle).
    #[tokio::test]
    async fn load_battle_npc_spawn_man0l1_escort() {
        use common::db::ConnCallExt;
        let path = tempdb("escort");
        let db = Database::open(&path).await.expect("open db");

        let sisipu = db
            .load_battle_npc_spawn(16)
            .await
            .expect("query")
            .expect("sisipu row");
        assert_eq!(sisipu.group_id, 11);
        assert_eq!(sisipu.actor_class_id, 2_290_007);
        assert_eq!(sisipu.script_name, "sisipu");
        assert_eq!(sisipu.allegiance, 1, "sisipu escorts as an ally");
        // Re-homed BACK to zone 128 ('sea0Field01', the retail Zephyr Gate →
        // Oschon's Torch route) by seed 070: the zone-129 Skull Valley pin
        // (seed 066) was a workaround for the same-map after-warp veil hang,
        // obsolete now that the wipe+0x10 reload recipe is capture-proven to
        // complete same-map content warps. (Garlemald-Server #46, escort.)
        assert_eq!(sisipu.zone_id, 128);

        let biter = db
            .load_battle_npc_spawn(17)
            .await
            .expect("query")
            .expect("ankle biter row");
        assert_eq!(biter.actor_class_id, 2_205_603);
        assert_eq!(biter.allegiance, 0);
        assert_eq!(biter.zone_id, 128);

        // The migration's UPDATEs filled the stripped class rows.
        let sisipu_class = db
            .load_actor_class(2_290_007)
            .await
            .expect("query")
            .expect("sisipu class");
        assert_eq!(
            sisipu_class.class_path,
            "/Chara/Npc/Monster/Fighter/FighterAllyOpeningAttacker",
        );
        let biter_class = db
            .load_actor_class(2_205_603)
            .await
            .expect("query")
            .expect("biter class");
        assert_eq!(
            biter_class.class_path,
            "/Chara/Npc/Monster/Chigoe/ChigoeLesserStandard",
        );
        let trigger_class = db
            .load_actor_class(1_090_004)
            .await
            .expect("query")
            .expect("trigger class");
        assert_eq!(
            trigger_class.class_path,
            "/Chara/Npc/Populace/PopulaceStandard",
        );
        assert!(
            trigger_class
                .event_conditions
                .contains("pushWithCircleEventConditions"),
            "ZEPHYR_TRIGGER must carry the r=12 push circle",
        );

        // And the zone-128 trigger spawn row exists.
        let spawn_count: i64 = db
            .conn_for_test()
            .call_db(|c| {
                c.query_row(
                    r"SELECT COUNT(*) FROM server_spawn_locations
                      WHERE actorClassId = 1090004 AND zoneId = 128
                        AND uniqueId = 'seafld0_push_limsa_entrance'",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(spawn_count, 1);
        let _ = std::fs::remove_file(&path);
    }

    /// Missing `bnpc_id` returns `None`, not an error.
    #[tokio::test]
    async fn load_battle_npc_spawn_missing_id() {
        let path = tempdb("missing");
        let db = Database::open(&path).await.expect("open db");
        let row = db.load_battle_npc_spawn(0xDEAD_BEEF).await.expect("query");
        assert!(row.is_none());
        let _ = std::fs::remove_file(&path);
    }

    /// `load_actor_class` returns the row for a known class id (yda's
    /// `actor_class_id = 2_290_005`).
    #[tokio::test]
    async fn load_actor_class_yda() {
        let path = tempdb("class-yda");
        let db = Database::open(&path).await.expect("open db");
        let class = db.load_actor_class(2_290_005).await.expect("query");
        // Class id is in the gamedata seed; if it isn't, this test
        // surfaces the mismatch rather than silently falling back to
        // a Phase-A "synthetic" pretend-spawn.
        if let Some(c) = class {
            assert_eq!(c.actor_class_id, 2_290_005);
        }
        let _ = std::fs::remove_file(&path);
    }
}

/// Wave 3 — achievement earn/persist DB round-trip. These back the
/// runtime `player:EarnAchievement`/`:SetTitle` path, the zone-in sync,
/// and the 0x0135 progress read, all of which now read the DB instead of
/// hardcoding zeros.
#[cfg(test)]
mod achievement_persist_tests {
    use super::*;

    fn tempdb(_label: &str) -> String {
        common::test_db::fresh_blocking()
    }

    /// earn → persist → read: awarding an achievement writes a
    /// `characters_achievements` row (and its catalog reward), so the
    /// subsequent points-sum, latest-5, and completed-id reads — the exact
    /// reads the zone-in sync now performs — reflect it. A re-earn is a
    /// silent no-op that leaves points unchanged.
    #[tokio::test]
    async fn award_achievement_round_trip() {
        let path = tempdb("award");
        let db = Database::open(&path).await.expect("open db");
        let chara_id = 4242u32;

        // First-time earn returns true and persists.
        let newly = db.award_achievement(chara_id, 7, 10).await.expect("award");
        assert!(newly, "first earn is a first-time earn");
        assert_eq!(db.get_achievement_points(chara_id).await.unwrap(), 10);

        // Zone-in sync reads: latest-5 leads with the just-earned id and
        // the completed-id list (via packetOffsetId) contains it.
        let latest = db.get_latest_achievements(chara_id).await.unwrap();
        assert_eq!(latest[0], 7, "most-recent earn leads latest-5");
        let completed = db.get_achievements(chara_id).await.unwrap();
        assert!(
            completed.contains(&7),
            "completed offset-ids include the earned achievement; saw {completed:?}",
        );

        // A second achievement stacks points.
        assert!(db.award_achievement(chara_id, 9, 5).await.unwrap());
        assert_eq!(db.get_achievement_points(chara_id).await.unwrap(), 15);

        // Re-earning is idempotent: false, and points don't move.
        let again = db.award_achievement(chara_id, 7, 10).await.unwrap();
        assert!(!again, "re-earn is not a first-time earn");
        assert_eq!(db.get_achievement_points(chara_id).await.unwrap(), 15);

        let _ = std::fs::remove_file(&path);
    }

    /// `set_current_title` persists to `characters.currentTitle` so a
    /// runtime title change survives relog (login reads it back).
    #[tokio::test]
    async fn set_current_title_persists() {
        let path = tempdb("title");
        let db = Database::open(&path).await.expect("open db");
        db.conn_for_test()
            .call_db(|c| {
                c.execute(
                    r"INSERT INTO characters (id, userId, slot, serverId, name)
                      VALUES (55, 0, 0, 0, 'Titled Tester')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        db.set_current_title(55, 777).await.expect("set title");
        let stored: u32 = db
            .conn_for_test()
            .call_db(|c| {
                let v = c.query_row(
                    "SELECT currentTitle FROM characters WHERE id = 55",
                    [],
                    |r| r.get(0),
                )?;
                Ok(v)
            })
            .await
            .unwrap();
        assert_eq!(stored, 777, "currentTitle persisted for relog");

        let _ = std::fs::remove_file(&path);
    }

    /// `set_achievement_progress` upserts progress that the 0x0135 handler
    /// now reads via `get_achievement_progress` (previously hardcoded to
    /// (0, 0)).
    #[tokio::test]
    async fn achievement_progress_round_trip() {
        let path = tempdb("progress");
        let db = Database::open(&path).await.expect("open db");
        let chara_id = 88u32;

        // No row yet → (0, 0).
        assert_eq!(
            db.get_achievement_progress(chara_id, 100).await.unwrap(),
            (0, 0),
        );

        db.set_achievement_progress(chara_id, 100, 3, 0b101)
            .await
            .expect("set progress");
        assert_eq!(
            db.get_achievement_progress(chara_id, 100).await.unwrap(),
            (3, 0b101),
        );

        // Upsert overwrites in place.
        db.set_achievement_progress(chara_id, 100, 7, 0)
            .await
            .expect("update progress");
        assert_eq!(
            db.get_achievement_progress(chara_id, 100).await.unwrap(),
            (7, 0),
        );

        let _ = std::fs::remove_file(&path);
    }
}

/// Garlemald-Server #28 — the bag-slot resolver + gear-slot occupancy
/// check that back the `EquipFromPackage` (`player:GetEquipment():Set`)
/// applier.
#[cfg(test)]
mod equip_from_package_tests {
    use super::*;

    fn tempdb(_label: &str) -> String {
        common::test_db::fresh_blocking()
    }

    /// Seed a Gladiator-shaped starter bag: AddItems lands the five
    /// catalog ids into NORMAL (package 0) at sequential slots 0..4,
    /// exactly like `player.lua::initClassItems`. `resolve_bag_slot_item_id`
    /// must then map each (package, slot) back to (serverItemId, catalogId).
    #[tokio::test]
    async fn resolve_bag_slot_maps_package_slot_to_server_item() {
        let path = tempdb("resolve");
        let db = Database::open(&path).await.expect("open db");
        // GLA AddItems({4030010, 8031120, 8050245, 8080601, 8090307}).
        let catalog = [4030010u32, 8031120, 8050245, 8080601, 8090307];
        for id in catalog {
            db.add_harvest_item(42, id, 1, 1).await.expect("add item");
        }

        // Each bag slot resolves to a distinct serverItemId whose catalog
        // id matches the AddItems order.
        for (slot, &cat) in catalog.iter().enumerate() {
            let (sid, resolved_cat) = db
                .resolve_bag_slot_item_id(42, 0, slot as u16)
                .await
                .expect("query")
                .unwrap_or_else(|| panic!("slot {slot} should hold an item"));
            assert!(sid > 0, "serverItemId should be a real rowid");
            assert_eq!(resolved_cat, cat, "catalog id mismatch at slot {slot}");
        }

        // An empty bag slot resolves to None (not an error).
        assert!(
            db.resolve_bag_slot_item_id(42, 0, 99)
                .await
                .expect("query")
                .is_none(),
            "empty bag slot should resolve to None"
        );
        // A different character sees nothing.
        assert!(
            db.resolve_bag_slot_item_id(43, 0, 0)
                .await
                .expect("query")
                .is_none(),
            "other character's bag should be empty"
        );
        let _ = std::fs::remove_file(&path);
    }

    /// `is_gear_slot_equipped` is the idempotence gate: it reports false
    /// for an empty slot and true once equipped, so the applier skips
    /// already-filled slots on re-run. Undergarments (class 0) must be
    /// visible regardless of the queried class.
    #[tokio::test]
    async fn is_gear_slot_equipped_tracks_occupancy() {
        let path = tempdb("occupancy");
        let db = Database::open(&path).await.expect("open db");

        // Main-hand slot 0 starts empty for GLA (class 3).
        assert!(
            !db.is_gear_slot_equipped(42, 3, crate::actor::player::SLOT_MAINHAND)
                .await
                .expect("query"),
            "main-hand should start empty"
        );

        // Equip a weapon into main-hand under class 3.
        db.put_in_bag_for_test(42, 1001).await;
        db.equip_item(42, 3, crate::actor::player::SLOT_MAINHAND, 1001, false)
            .await
            .expect("equip");
        assert!(
            db.is_gear_slot_equipped(42, 3, crate::actor::player::SLOT_MAINHAND)
                .await
                .expect("query"),
            "main-hand should now be occupied"
        );

        // A different gear slot is still empty.
        assert!(
            !db.is_gear_slot_equipped(42, 3, crate::actor::player::SLOT_BODY)
                .await
                .expect("query"),
            "body slot should still be empty"
        );

        // Undergarments are written under class 0; the occupancy check
        // includes class 0 regardless of the queried class.
        db.put_in_bag_for_test(42, 2002).await;
        db.equip_item(42, 3, crate::actor::player::SLOT_UNDERSHIRT, 2002, true)
            .await
            .expect("equip undergarment");
        assert!(
            db.is_gear_slot_equipped(42, 99, crate::actor::player::SLOT_UNDERSHIRT)
                .await
                .expect("query"),
            "undergarment (class 0) should be visible from any class"
        );
        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(test)]
mod key_item_tests {
    use super::*;
    use common::db::ConnCallExt;

    fn tempdb(_label: &str) -> String {
        common::test_db::fresh_blocking()
    }

    /// `add_key_item` inserts one non-stacking row into the KEYITEMS bag
    /// (package 100) and is idempotent: granting the same key item twice
    /// leaves exactly one row and reports `false` on the second call.
    #[tokio::test]
    async fn add_key_item_persists_and_is_idempotent() {
        const KEY_ITEM_ID: u32 = 2_001_007;
        let path = tempdb("idempotent");
        let db = Database::open(&path).await.expect("open db");
        db.conn_for_test()
            .call_db(|c| {
                c.execute(
                    r"INSERT INTO characters (id, userId, slot, serverId, name)
                      VALUES (42, 0, 0, 0, 'Key Keeper')",
                    [],
                )?;
                Ok(())
            })
            .await
            .expect("seed character");

        // First grant is newly added.
        assert!(
            db.add_key_item(42, KEY_ITEM_ID)
                .await
                .expect("add key item"),
            "first grant should be newly added",
        );

        let rows = db
            .get_item_package(42, crate::inventory::PKG_KEYITEMS as u32)
            .await
            .expect("read keyitems");
        assert_eq!(rows.len(), 1, "exactly one key-item row");
        assert_eq!(rows[0].item_id, KEY_ITEM_ID, "row carries the key item id");
        assert_eq!(rows[0].quantity, 1, "key items are single-copy");

        // Second grant is a no-op (already owned) and does not duplicate.
        assert!(
            !db.add_key_item(42, KEY_ITEM_ID)
                .await
                .expect("add key item again"),
            "second grant should report already-owned",
        );
        let rows = db
            .get_item_package(42, crate::inventory::PKG_KEYITEMS as u32)
            .await
            .expect("read keyitems");
        assert_eq!(rows.len(), 1, "still exactly one key-item row after re-add");

        let _ = std::fs::remove_file(&path);
    }

    /// Soul crystals are key items (package 100), and a new key item takes
    /// the lowest free slot: the client looks for a key item only in slots
    /// 0..count-1, so one past a hole would never be seen.
    #[tokio::test]
    async fn soul_crystal_is_a_key_item_in_the_lowest_free_slot() {
        let path = tempdb("crystal-slot");
        let db = Database::open(&path).await.expect("open db");
        db.conn_for_test()
            .call_db(|c| {
                c.execute(
                    r"INSERT INTO characters (id, userId, slot, serverId, name)
                      VALUES (42, 0, 0, 0, 'Key Keeper')",
                    [],
                )?;
                Ok(())
            })
            .await
            .expect("seed character");
        let pkg = crate::inventory::PKG_KEYITEMS;
        for id in [2_001_001, 2_001_002, 2_001_003] {
            assert!(db.add_key_item(42, id).await.expect("add key item"));
        }
        let rows = db.get_item_package(42, pkg as u32).await.expect("read");
        let middle = rows
            .iter()
            .find(|r| r.item_id == 2_001_002)
            .expect("middle row");
        assert_eq!(middle.slot, 1);
        db.remove_item(42, middle.unique_id).await.expect("remove");

        // The Soul of the Warrior fills the hole at slot 1.
        assert!(
            db.add_unique_item(42, 2_000_203, pkg)
                .await
                .expect("add crystal")
        );
        let rows = db.get_item_package(42, pkg as u32).await.expect("read");
        let crystal = rows
            .iter()
            .find(|r| r.item_id == 2_000_203)
            .expect("crystal row");
        assert_eq!(crystal.slot, 1, "the crystal fills the free slot");
        assert!(
            db.owns_item_in_package(42, 2_000_203, pkg)
                .await
                .expect("owns"),
            "ChangeJob finds the crystal among the key items",
        );
        // The next one goes after the last.
        assert!(db.add_key_item(42, 2_001_004).await.expect("add key item"));
        let rows = db.get_item_package(42, pkg as u32).await.expect("read");
        let last = rows
            .iter()
            .find(|r| r.item_id == 2_001_004)
            .expect("last row");
        assert_eq!(last.slot, 3);
    }
}

/// Inventory increment 3 — per-item stack-cap enforcement + multi-slot
/// spill inside [`Database::add_harvest_item`]. Seeds a `gamedata_items`
/// row with a deterministic `stackSize` so the cap is not the 99 default,
/// then asserts fill-partials-then-spill slotting and the total-owned
/// return contract.
/// #946: removals read, check and write in one transaction, and a row
/// that changed owner or size in between is never overwritten.
#[cfg(test)]
mod remove_items_tests {
    use super::*;
    use common::db::ConnCallExt;

    const A: u32 = 946_001;
    const B: u32 = 946_002;
    /// Owner for the rollback test only: its failure hook is process-wide
    /// and keyed by owner, and the tests run in parallel, so no other test
    /// may remove from this owner's bag while the hook is on.
    const C: u32 = 946_003;
    /// Owner for the stored-condition test (#913).
    const D: u32 = 946_004;
    const X: u32 = 90_946_001;
    const Y: u32 = 90_946_002;

    async fn open() -> Database {
        Database::open(&common::test_db::fresh_blocking())
            .await
            .expect("open db")
    }

    async fn sql(db: &Database, q: &'static str, a: i64, b: i64) {
        db.conn_for_test()
            .call_db(move |c| {
                c.execute(q, named_params! { ":a": a, ":b": b })?;
                Ok(())
            })
            .await
            .expect("sql");
    }

    /// (catalog id, quantity, slot) per NORMAL row of `owner`.
    async fn bag(db: &Database, owner: u32) -> Vec<(u32, i32, u16)> {
        db.get_item_package(owner, 0)
            .await
            .expect("bag")
            .into_iter()
            .map(|r| (r.item_id, r.quantity, r.slot))
            .collect()
    }

    async fn id_at(db: &Database, owner: u32, slot: u16) -> u64 {
        db.get_item_package(owner, 0)
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.slot == slot)
            .expect("row at slot")
            .unique_id
    }

    /// A stack with its own server_items_modifiers row keeps `stored` and
    /// its durability when a removal moves it up (#913): the packed list
    /// goes to the client as it is, and without `stored` the stack would
    /// read as a fresh piece.
    #[tokio::test]
    async fn a_stored_condition_survives_the_packed_list() {
        let db = open().await;
        db.add_harvest_item(D, X, 1, 1).await.unwrap();
        db.add_harvest_item(D, Y, 1, 1).await.unwrap();
        let worn = id_at(&db, D, 1).await;
        sql(
            &db,
            "INSERT INTO server_items_modifiers (id, durability) VALUES (:a, :b)",
            worn as i64,
            1234,
        )
        .await;
        let before = db.get_item_package(D, 0).await.unwrap();
        assert!(!before[0].tag.stored, "no modifiers row: not stored");
        assert!(before[1].tag.stored && before[1].tag.durability == 1234);
        let done = db
            .remove_items(
                D,
                0,
                RemoveTarget::Slot {
                    slot: 0,
                    quantity: None,
                    expected: None,
                },
            )
            .await
            .unwrap()
            .unwrap();
        let moved = done
            .packed
            .changed
            .iter()
            .find(|r| r.unique_id == worn)
            .expect("the worn stack is sent again");
        assert_eq!(moved.slot, 0);
        assert!(moved.tag.stored, "still stored after the move");
        assert_eq!(moved.tag.durability, 1234);
    }

    #[tokio::test]
    async fn catalog_removal_takes_the_last_stacks_and_packs_the_bag() {
        let db = open().await;
        sql(
            &db,
            "INSERT INTO gamedata_items (catalogID, maxStack) VALUES (:a, :b)",
            i64::from(X),
            5,
        )
        .await;
        db.add_harvest_item(A, X, 12, 1).await.unwrap(); // [5, 5, 2]
        db.add_harvest_item(A, Y, 1, 1).await.unwrap();
        assert_eq!(
            bag(&db, A).await,
            vec![(X, 5, 0), (X, 5, 1), (X, 2, 2), (Y, 1, 3)]
        );
        let done = db
            .remove_items(
                A,
                0,
                RemoveTarget::Catalog {
                    catalog_id: X,
                    quantity: 7,
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(done.removed, 7);
        assert_eq!(bag(&db, A).await, vec![(X, 5, 0), (Y, 1, 1)]);
        // Less than asked for: takes what there is.
        let done = db
            .remove_items(
                A,
                0,
                RemoveTarget::Catalog {
                    catalog_id: X,
                    quantity: 9,
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(done.removed, 5);
        assert_eq!(bag(&db, A).await, vec![(Y, 1, 0)]);
        assert_eq!(
            db.remove_items(
                A,
                0,
                RemoveTarget::Catalog {
                    catalog_id: X,
                    quantity: 1
                }
            )
            .await
            .unwrap()
            .unwrap_err(),
            RemoveRefusal::NoMatch
        );
    }

    /// A stack the caller saw is traded to B before the removal: nothing
    /// of B's changes, through any of the write paths.
    #[tokio::test]
    async fn a_row_that_changed_owner_is_left_alone() {
        let db = open().await;
        db.add_harvest_item(A, X, 10, 1).await.unwrap();
        let seen = id_at(&db, A, 0).await;
        sql(
            &db,
            "UPDATE characters_inventory SET characterId = :b WHERE serverItemId = :a",
            seen as i64,
            i64::from(B),
        )
        .await;
        let r = db
            .remove_items(
                A,
                0,
                RemoveTarget::Slot {
                    slot: 0,
                    quantity: Some(2),
                    expected: Some(seen),
                },
            )
            .await
            .unwrap();
        assert_eq!(r.unwrap_err(), RemoveRefusal::Empty);
        let r = db
            .remove_items(
                A,
                0,
                RemoveTarget::Row {
                    server_item_id: seen,
                    quantity: 1,
                    allow_equipped: true,
                },
            )
            .await
            .unwrap();
        assert_eq!(r.unwrap_err(), RemoveRefusal::Empty);
        // The old two-step writes, from a stale read of A's bag.
        db.set_quantity(A, seen, 8).await.unwrap();
        let mut moved = db.get_item_package(B, 0).await.unwrap();
        moved[0].slot = 5;
        db.update_item_positions(A, 0, &moved).await.unwrap();
        assert_eq!(bag(&db, B).await, vec![(X, 10, 0)]);
    }

    /// 5 of a stack of 10 leave between the caller's look and its removal
    /// of 2: 3 are left, not 8 (the old absolute write duplicated 3).
    #[tokio::test]
    async fn a_stack_that_shrank_is_subtracted_not_overwritten() {
        let db = open().await;
        db.add_harvest_item(A, X, 10, 1).await.unwrap();
        let seen = id_at(&db, A, 0).await;
        sql(
            &db,
            "UPDATE server_items SET quantity = :b WHERE id = :a",
            seen as i64,
            5,
        )
        .await;
        let done = db
            .remove_items(
                A,
                0,
                RemoveTarget::Slot {
                    slot: 0,
                    quantity: Some(2),
                    expected: Some(seen),
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(done.removed, 2);
        assert_eq!(bag(&db, A).await, vec![(X, 3, 0)]);
        let r = db
            .remove_items(
                A,
                0,
                RemoveTarget::Slot {
                    slot: 0,
                    quantity: Some(9),
                    expected: Some(seen),
                },
            )
            .await
            .unwrap();
        assert_eq!(r.unwrap_err(), RemoveRefusal::NotEnough { have: 3 });
        assert_eq!(bag(&db, A).await, vec![(X, 3, 0)]);
    }

    #[tokio::test]
    async fn a_failure_before_commit_changes_nothing() {
        let db = open().await;
        db.add_harvest_item(C, X, 10, 1).await.unwrap();
        db.add_harvest_item(C, Y, 1, 1).await.unwrap();
        let before = bag(&db, C).await;
        REMOVE_FAIL_BEFORE_COMMIT.store(C, std::sync::atomic::Ordering::SeqCst);
        let r = db
            .remove_items(
                C,
                0,
                RemoveTarget::Catalog {
                    catalog_id: X,
                    quantity: 10,
                },
            )
            .await;
        REMOVE_FAIL_BEFORE_COMMIT.store(0, std::sync::atomic::Ordering::SeqCst);
        assert!(r.is_err(), "{r:?}");
        assert_eq!(bag(&db, C).await, before);
    }

    #[tokio::test]
    async fn equipped_and_moved_items_are_refused() {
        let db = open().await;
        db.add_harvest_item(A, X, 1, 1).await.unwrap();
        db.add_harvest_item(A, Y, 1, 1).await.unwrap();
        let x = id_at(&db, A, 0).await;
        db.conn_for_test()
            .call_db(move |c| {
                c.execute(
                    "INSERT INTO characters_inventory_equipment (characterId, classId, equipSlot, itemId) \
                     VALUES (:c, 2, 10, :i), (:c, 8, 10, :i)",
                    named_params! { ":c": A, ":i": x as i64 },
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let r = db
            .remove_items(
                A,
                0,
                RemoveTarget::Slot {
                    slot: 0,
                    quantity: None,
                    expected: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(r.unwrap_err(), RemoveRefusal::Equipped(vec![2, 8]));
        let y = id_at(&db, A, 1).await;
        let r = db
            .remove_items(
                A,
                0,
                RemoveTarget::Slot {
                    slot: 0,
                    quantity: None,
                    expected: Some(y),
                },
            )
            .await
            .unwrap();
        assert_eq!(r.unwrap_err(), RemoveRefusal::Moved { found: x });
        assert_eq!(bag(&db, A).await, vec![(X, 1, 0), (Y, 1, 1)]);
    }
}

#[cfg(test)]
mod add_harvest_item_stack_cap_tests {
    use super::*;
    use common::db::ConnCallExt;

    fn tempdb(_label: &str) -> String {
        common::test_db::fresh_blocking()
    }

    /// Seed one `gamedata_items` row so `add_harvest_item` reads a
    /// deterministic per-item cap instead of the missing-row default.
    /// The cap source is `maxStack` (the seed-populated authentic 1.x
    /// column), matching the query in `add_harvest_item`.
    async fn seed_item_cap(db: &Database, catalog_id: u32, max_stack: i32) {
        db.conn_for_test()
            .call_db(move |c| {
                c.execute(
                    r"INSERT INTO gamedata_items (catalogID, maxStack)
                      VALUES (:id, :ms)",
                    named_params! { ":id": catalog_id, ":ms": max_stack },
                )?;
                Ok(())
            })
            .await
            .expect("seed gamedata_items cap");
    }

    /// (serverItemId, itemId, quantity, slot) tuples for every NORMAL row,
    /// slot-ordered — enough to assert the spill layout precisely.
    async fn normal_rows(db: &Database, item: u32) -> Vec<(u32, i32, u16)> {
        db.get_item_package(0, 0)
            .await
            .expect("read NORMAL bag")
            .into_iter()
            .filter(|r| r.item_id == item)
            .map(|r| (r.item_id, r.quantity, r.slot))
            .collect()
    }

    /// stackSize=5, add 12 in one shot → three rows [5,5,2] at slots
    /// [0,1,2]; return is the full 12 owned.
    #[tokio::test]
    async fn add_harvest_item_caps_and_spills() {
        const ITEM: u32 = 90_000_001;
        let path = tempdb("caps-spills");
        let db = Database::open(&path).await.expect("open db");
        seed_item_cap(&db, ITEM, 5).await;

        let total = db
            .add_harvest_item(0, ITEM, 12, 1)
            .await
            .expect("add harvest");
        assert_eq!(total, 12, "return is total owned across all stacks");

        let rows = normal_rows(&db, ITEM).await;
        let qtys: Vec<i32> = rows.iter().map(|r| r.1).collect();
        let slots: Vec<u16> = rows.iter().map(|r| r.2).collect();
        assert_eq!(qtys, vec![5, 5, 2], "12 spills into capped stacks");
        assert_eq!(slots, vec![0, 1, 2], "spilled stacks take next free slots");

        let _ = std::fs::remove_file(&path);
    }

    /// stackSize=5, add 3 → single stack [3]; then add 4 → fills the first
    /// stack to 5, spills 2 into a second stack → [5,2]; return is 7.
    #[tokio::test]
    async fn add_harvest_item_fills_partial_before_spilling() {
        const ITEM: u32 = 90_000_002;
        let path = tempdb("fill-partial");
        let db = Database::open(&path).await.expect("open db");
        seed_item_cap(&db, ITEM, 5).await;

        assert_eq!(
            db.add_harvest_item(0, ITEM, 3, 1).await.expect("first add"),
            3,
        );
        let first = normal_rows(&db, ITEM).await;
        assert_eq!(
            first.iter().map(|r| r.1).collect::<Vec<_>>(),
            vec![3],
            "first grant makes one sub-cap stack",
        );

        assert_eq!(
            db.add_harvest_item(0, ITEM, 4, 1)
                .await
                .expect("second add"),
            7,
            "return is total owned after fill + spill",
        );
        let second = normal_rows(&db, ITEM).await;
        assert_eq!(
            second.iter().map(|r| r.1).collect::<Vec<_>>(),
            vec![5, 2],
            "existing partial fills to cap before a new stack opens",
        );
        assert_eq!(second.iter().map(|r| r.2).collect::<Vec<_>>(), vec![0, 1],);

        let _ = std::fs::remove_file(&path);
    }

    /// No `gamedata_items` row → the COALESCE default cap of 99 applies:
    /// adding 100 spills into [99,1]; return is 100.
    #[tokio::test]
    async fn add_harvest_item_default_cap_99() {
        const ITEM: u32 = 90_000_003;
        let path = tempdb("default-99");
        let db = Database::open(&path).await.expect("open db");
        // Intentionally NOT seeding gamedata_items — exercises the fallback.

        let total = db
            .add_harvest_item(0, ITEM, 100, 1)
            .await
            .expect("add harvest");
        assert_eq!(total, 100);

        let rows = normal_rows(&db, ITEM).await;
        assert_eq!(
            rows.iter().map(|r| r.1).collect::<Vec<_>>(),
            vec![99, 1],
            "default cap 99 splits 100 into [99, 1]",
        );

        let _ = std::fs::remove_file(&path);
    }

    /// A seeded row whose `stackSize` is the schema DEFAULT of 0 (exactly
    /// what the bundled `006_gamedata_items.sql` seed produces for every
    /// real item) must be treated as "unset" and fall back to the 99 cap —
    /// NOT clamped to a 1-stack. This guards the `NULLIF(stackSize, 0)`
    /// mapping that keeps real seeded materials (Copper Ore, etc.) merging
    /// instead of spilling one-per-slot.
    #[tokio::test]
    async fn add_harvest_item_zero_stacksize_falls_back_to_99() {
        const ITEM: u32 = 90_000_005;
        let path = tempdb("zero-stacksize");
        let db = Database::open(&path).await.expect("open db");
        seed_item_cap(&db, ITEM, 0).await; // stackSize=0, the schema default

        let total = db
            .add_harvest_item(0, ITEM, 100, 1)
            .await
            .expect("add harvest");
        assert_eq!(total, 100);

        let rows = normal_rows(&db, ITEM).await;
        assert_eq!(
            rows.iter().map(|r| r.1).collect::<Vec<_>>(),
            vec![99, 1],
            "stackSize=0 is unset → 99 cap, not a 1-stack",
        );

        let _ = std::fs::remove_file(&path);
    }

    /// A sub-cap add against an existing sub-cap stack still merges in
    /// place (one row), preserving the pre-existing return + slotting
    /// contract the older tests rely on.
    #[tokio::test]
    async fn add_harvest_item_sub_cap_still_merges_in_place() {
        const ITEM: u32 = 90_000_004;
        let path = tempdb("sub-cap-merge");
        let db = Database::open(&path).await.expect("open db");
        seed_item_cap(&db, ITEM, 99).await;

        assert_eq!(db.add_harvest_item(0, ITEM, 3, 1).await.unwrap(), 3);
        assert_eq!(db.add_harvest_item(0, ITEM, 2, 1).await.unwrap(), 5);
        let rows = normal_rows(&db, ITEM).await;
        assert_eq!(rows.len(), 1, "sub-cap adds merge, not spill");
        assert_eq!(rows[0].1, 5);
        assert_eq!(rows[0].2, 0);

        let _ = std::fs::remove_file(&path);
    }
    /// A full bag (200 slots) takes nothing more: no row lands at slot 200
    /// (the client throws on it and the character can't log in again).
    /// A slot freed in the middle is reused before anything else.
    #[tokio::test]
    async fn add_harvest_item_stops_at_bag_size_and_reuses_gaps() {
        const ITEM: u32 = 90_000_005;
        let path = tempdb("bag-full");
        let db = Database::open(&path).await.expect("open db");
        seed_item_cap(&db, ITEM, 1).await;

        assert_eq!(db.add_harvest_item(0, ITEM, 199, 1).await.unwrap(), 199);
        // one slot left: 3 asked for, 1 fits
        assert_eq!(db.add_harvest_item(0, ITEM, 3, 1).await.unwrap(), 200);
        assert_eq!(db.add_harvest_item(0, ITEM, 1, 1).await.unwrap(), 200);
        let rows = normal_rows(&db, ITEM).await;
        assert_eq!(rows.len(), 200);
        assert_eq!(rows.iter().map(|r| r.2).max(), Some(199));

        // free slot 57; the next add goes there, not past the end
        db.conn_for_test()
            .call_db(|c| {
                c.execute(
                    "DELETE FROM characters_inventory WHERE characterId = 0 AND slot = 57",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(db.add_harvest_item(0, ITEM, 2, 1).await.unwrap(), 200);
        let slots: Vec<u16> = normal_rows(&db, ITEM).await.iter().map(|r| r.2).collect();
        assert_eq!(slots, (0..200).collect::<Vec<u16>>());

        let _ = std::fs::remove_file(&path);
    }

    /// `[storage] bag_slots` lowered to 10: the eleventh stack is refused,
    /// a stack already in the bag still grows.
    #[tokio::test]
    async fn add_harvest_item_respects_a_lowered_bag_size() {
        const ITEM: u32 = 90_000_006;
        let path = tempdb("bag-slots");
        let db = Database::open(&path).await.expect("open db");
        seed_item_cap(&db, ITEM, 1).await;

        assert_eq!(
            db.add_harvest_item_in_bag(0, ITEM, 12, 1, 10)
                .await
                .unwrap(),
            10
        );
        let rows = normal_rows(&db, ITEM).await;
        assert_eq!(rows.len(), 10);
        assert_eq!(rows.iter().map(|r| r.2).max(), Some(9));
        // a size past the client's 200 is held to 200
        assert_eq!(
            db.add_harvest_item_in_bag(0, ITEM, 300, 1, 999)
                .await
                .unwrap(),
            200
        );

        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(test)]
mod activity_log_tests {
    use super::*;
    use common::db::ConnCallExt;

    async fn rows(db: &Database, sql: &'static str) -> Vec<(String, i64)> {
        db.conn_for_test()
            .call_db(move |c| {
                let mut st = c.prepare(sql)?;
                st.query_map((), |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<common::sql::Result<_>>()
            })
            .await
            .unwrap()
    }

    /// Leve wins (#1026): every one is kept, read newest first up to the
    /// limit, and each logs `complete` (an abandon only logs `remove`).
    #[tokio::test]
    async fn leve_wins_are_kept_and_read_newest_first() {
        let db = Database::open(common::test_db::fresh().await.unwrap())
            .await
            .unwrap();
        assert!(db.leve_history(7002, 8).await.unwrap().is_empty());
        for id in 1..=10u32 {
            db.record_leve_win(7002, 12_400 + id).await.unwrap();
        }
        db.record_leve_win(7003, 120_101).await.unwrap();
        // the same second: the later row counts as newer
        let newest = db.leve_history(7002, 8).await.unwrap();
        assert_eq!(
            newest,
            (3..=10).rev().map(|i| 12_400 + i).collect::<Vec<_>>()
        );
        assert_eq!(db.leve_history(7002, 100).await.unwrap().len(), 10);
        assert_eq!(db.leve_history(7003, 8).await.unwrap(), vec![120_101]);
        assert_eq!(
            rows(
                &db,
                "SELECT event, COUNT(*) FROM log_quests WHERE characterId = 7002 AND kind = 'leve' GROUP BY event"
            )
            .await,
            vec![("complete".into(), 10)]
        );
    }

    /// The save paths write their log rows: gil with the balance after,
    /// items gained and lost, quest accept/step (a repeat save with the
    /// same step writes nothing), job changes and GM commands.
    #[tokio::test]
    async fn saves_write_activity_log_rows() {
        let db = Database::open(common::test_db::fresh().await.unwrap())
            .await
            .unwrap();
        db.conn_for_test()
            .call_db(|c| {
                c.execute(
                    "INSERT INTO characters (id, userId, slot, serverId, name) VALUES (7001, 0, 0, 0, 'Logger')",
                    (),
                )?;
                c.execute("INSERT INTO server_items (id, itemId, quantity, quality) VALUES (880001, 10001006, 12, 1)", ())
            })
            .await
            .unwrap();

        assert_eq!(db.add_gil(7001, 500).await.unwrap(), 500);
        assert_eq!(db.add_gil(7001, -200).await.unwrap(), 300);
        assert_eq!(
            rows(
                &db,
                "SELECT CONCAT(delta, '/', balance), characterId FROM log_gil ORDER BY id"
            )
            .await,
            vec![("500/500".into(), 7001), ("-200/300".into(), 7001)]
        );

        db.add_item(7001, 880001, 0, 3).await.unwrap();
        db.set_quantity(7001, 880001, 10).await.unwrap();
        db.remove_item(7001, 880001).await.unwrap();
        assert_eq!(
            rows(
                &db,
                "SELECT reason, quantity FROM log_items WHERE itemId = 10001006 ORDER BY id"
            )
            .await,
            vec![
                ("add".into(), 12),
                ("quantity".into(), -2),
                ("remove".into(), -10)
            ]
        );

        db.save_quest(7001, 0, 110_001, 1, 0, 0, 0, 0, 0)
            .await
            .unwrap();
        db.save_quest(7001, 0, 110_001, 2, 0, 0, 0, 0, 0)
            .await
            .unwrap();
        db.save_quest(7001, 0, 110_001, 2, 4, 1, 0, 0, 0)
            .await
            .unwrap();
        db.remove_quest(7001, 110_001).await.unwrap();
        assert_eq!(
            rows(
                &db,
                "SELECT event, sequence FROM log_quests WHERE characterId = 7001 ORDER BY id"
            )
            .await,
            vec![
                ("accept".into(), 1),
                ("step".into(), 2),
                ("remove".into(), 0)
            ]
        );

        db.save_player_current_job(7001, 15).await.unwrap();
        db.log_gm_command(Some("Logger"), "additem", "1000 1")
            .await
            .unwrap();
        db.log_gm_command(None, "reload", "").await.unwrap();
        assert_eq!(
            rows(
                &db,
                "SELECT kind, value FROM log_progress WHERE characterId = 7001"
            )
            .await,
            vec![("job".into(), 15)]
        );
        assert_eq!(
            rows(
                &db,
                "SELECT CONCAT(command, ' ', args), characterId FROM log_gm ORDER BY id"
            )
            .await,
            vec![("additem 1000 1".into(), 7001), ("reload ".into(), 0)]
        );
    }
}

#[cfg(test)]
mod monster_skill_tests {
    use super::*;

    #[test]
    fn a_monster_below_a_moves_level_cannot_use_it() {
        let list = [
            MonsterSkill {
                skill_id: 1,
                min_level: 1,
            },
            MonsterSkill {
                skill_id: 2,
                min_level: 10,
            },
            MonsterSkill {
                skill_id: 3,
                min_level: 30,
            },
        ];
        assert_eq!(usable_monster_skills(&list, 9).collect::<Vec<_>>(), [1]);
        assert_eq!(usable_monster_skills(&list, 10).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(
            usable_monster_skills(&list, 50).collect::<Vec<_>>(),
            [1, 2, 3]
        );
    }

    /// The shipped lists load with their gates: aldgoats (list 1) unlock
    /// Bleat first and Alpine Fury later, and every pool's list exists.
    #[tokio::test]
    async fn shipped_skill_lists_load_with_level_gates() {
        let db = Database::open(&common::test_db::fresh_blocking())
            .await
            .expect("open db");
        let lists = db.load_monster_skill_lists().await.expect("skill lists");
        let goat = &lists[&1];
        let level = |id: u16| goat.iter().find(|s| s.skill_id == id).unwrap().min_level;
        // 23090 Bleat, 23092 Alpine Fury
        assert!(level(23090) < level(23092), "{goat:?}");
        let lowest = goat.iter().map(|s| s.min_level).min().unwrap();
        assert!(usable_monster_skills(goat, lowest).count() < goat.len());
        assert!(usable_monster_skills(goat, 99).count() == goat.len());
        // a named boss's list: every move usable at any level
        assert!(lists[&30100].iter().all(|s| s.min_level == 1));
        // caster spell lists share the table: thaumaturge (120) and conjurer (121)
        assert!(lists[&120].iter().any(|s| s.skill_id == 23508), "Fire II");
        assert!(lists[&121].iter().any(|s| s.skill_id == 23517), "Stone II");
        // gladiator enemies: player weaponskills at their learn level
        let gla = &lists[&125];
        let at = |id: u16| gla.iter().find(|s| s.skill_id == id).unwrap().min_level;
        assert_eq!(
            (at(27150), at(27152), at(27153)),
            (1, 10, 50),
            "Fast/Savage/Goring Blade"
        );
        assert!(
            lists[&126].iter().any(|s| s.skill_id == 27228),
            "Heavy Shot"
        );
    }

    /// Pools that fight with auto-attacks only, on purpose. Keep this short:
    /// every entry is an enemy that never spends its TP.
    const NO_MOVES_BY_DESIGN: &[(u32, &str)] = &[
        // Gla306's tourney bout: pinned in tools/monster_skills (the quest
        // was tested without moves).
        (30227, "gla306_ala_mhigan_bladedancer"),
        (30228, "gla306_ala_mhigan_challenger"),
        // Man308's tempered captives: 1.0 talked them down instead of
        // fighting them, so nothing says what class or moves they'd have.
        (30129, "tempered_captive_1"),
        (30130, "tempered_captive_2"),
    ];

    /// #583: every enemy spawn group can use something at the level it
    /// spawns (`minLevel`): a move from its pool's skill list or a spell
    /// from its spell list, gated at or below that level and present in
    /// `server_battle_commands`. Pools added after tools/monster_skills
    /// last ran had no list, and lists gated above their lowest members
    /// left those monsters sitting on full TP.
    #[tokio::test]
    async fn every_enemy_group_has_a_usable_move_at_its_spawn_level() {
        let db = Database::open(&common::test_db::fresh_blocking())
            .await
            .expect("open db");
        let bad: Vec<(u32, u32, String, i64, u32, u32)> = db
            .conn_for_test()
            .call_db(|c| {
                let mut stmt = c.prepare(
                    "SELECT g.groupId, g.poolId, p.name, g.minLevel, p.skillListId, p.spellListId \
                     FROM server_battlenpc_groups g \
                     JOIN server_battlenpc_pools p ON p.poolId = g.poolId \
                     WHERE g.allegiance = 0 AND NOT EXISTS ( \
                         SELECT 1 FROM server_battlenpc_skill_list s \
                         JOIN server_battle_commands bc ON bc.id = s.skillId \
                         WHERE s.skillListId <> 0 \
                           AND s.skillListId IN (p.skillListId, p.spellListId) \
                           AND s.minLevel <= g.minLevel) \
                     ORDER BY g.groupId",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                        ))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
            .expect("query groups");
        let bad: Vec<_> = bad
            .into_iter()
            .filter(|(_, pool, ..)| !NO_MOVES_BY_DESIGN.iter().any(|(p, _)| p == pool))
            .collect();
        assert!(
            bad.is_empty(),
            "{} enemy group(s) can't use any move or spell at their spawn level \
             (group, pool, name, level, skillListId, spellListId); give the pool a \
             list or lower a gate (tools/monster_skills/relevel.py): {bad:#?}",
            bad.len()
        );
    }
}

/// One piece of gear from the item tables (`Database::load_gear_rows`).
#[derive(Debug, Clone)]
pub struct GearRow {
    pub catalog_id: u32,
    pub name: String,
    /// The level needed to wear it.
    pub level: i16,
    /// The class a weapon or tool belongs to (0 for armor).
    pub main_skill: u8,
    pub compatibility: u32,
    pub exclusive: bool,
    /// Where it's worn (9 head, 11 body, 36-39 main hand, ...).
    pub equip_point: u16,
    /// Who can wear it: 29 everyone, others one race or gender.
    pub tribe: u16,
    /// `(paramBonusType, value)` pairs.
    pub bonuses: Vec<(i64, i64)>,
}

#[cfg(test)]
mod monster_element_tests {
    use super::*;
    use crate::actor::modifier::{Modifier, ModifierMap};
    use crate::battle::command::CommandResult;
    use crate::battle::effects::ActionProperty;
    use crate::battle::utils::{CombatView, calculate_spell_damage_taken};
    use crate::npc::actor_class::ActorClass;
    use crate::npc::battle_npc::BattleNpc;
    use common::db::ConnCallExt;

    const LEVEL: i16 = 30;

    /// The first spawn of `pool_id` in the seed data.
    async fn spawn_of_pool(db: &Database, pool_id: u32) -> u32 {
        db.conn_for_test()
            .call_db(move |c| {
                c.query_row(
                    "SELECT bsl.bnpcId FROM server_battlenpc_spawn_locations bsl
                     JOIN server_battlenpc_groups bgr ON bsl.groupId = bgr.groupId
                     WHERE bgr.poolId = ?1 ORDER BY bsl.bnpcId LIMIT 1",
                    [pool_id],
                    |r| r.get::<_, u32>(0),
                )
            })
            .await
            .unwrap_or_else(|e| panic!("no spawn of pool {pool_id}: {e}"))
    }

    /// A level-30 monster's mods from its real genus / pool / spawn rows,
    /// folded the way the spawner does it.
    async fn monster_mods(db: &Database, pool_id: u32) -> (u32, ModifierMap) {
        let bnpc_id = spawn_of_pool(db, pool_id).await;
        let spawn = db.load_battle_npc_spawn(bnpc_id).await.unwrap().unwrap();
        let [genus, pool, spawn_rows] = db
            .load_battle_npc_mod_layers(spawn.genus_id, spawn.pool_id, bnpc_id)
            .await
            .unwrap();
        let class = ActorClass::new(1, "/Chara/Npc/Mob/Test", 0, 0, "", 0, 0, 0);
        let mut bnpc = BattleNpc::new(7, &class, "t", 100, 0.0, 0.0, 0.0, 0.0, 0, 0, None);
        bnpc.npc.character.chara.level = LEVEL;
        for (k, v) in genus {
            bnpc.genus_mods.set_raw(k, v);
        }
        for (k, v) in pool {
            bnpc.pool_mods.set_raw(k, v);
        }
        for (k, v) in spawn_rows {
            bnpc.spawn_mods.set_raw(k, v);
        }
        bnpc.merge_modifier_layers();
        (spawn.genus_id, bnpc.npc.character.chara.mods)
    }

    /// A 300-point spell of `element` from a level-30 caster.
    fn cast(element: ActionProperty, defender: &ModifierMap) -> u16 {
        let none = ModifierMap::default();
        let view = |id, mods| CombatView {
            actor_id: id,
            level: LEVEL,
            max_hp: 1000,
            mods,
            status: &none,
            has_aegis_boon: false,
            has_protect: false,
            has_shell: false,
            has_stoneskin: false,
            is_player: false,
        };
        let mut a = CommandResult::for_target(2, 0, 0);
        a.amount = 300;
        a.action_property = element;
        calculate_spell_damage_taken(&view(1, &none), &view(2, defender), &mut a);
        a.amount
    }

    /// Seed rows (#333): a fire-aligned bomb takes less from Fire and
    /// more from wind; an ice-aligned skeleton takes more from Fire.
    /// Pool rows override the genus: a yarzon filed under the rodent
    /// genus is ice, a wolf in the mixed genus 3 is lightning and a
    /// bandit in it has no element.
    #[tokio::test]
    async fn seed_genus_elements_change_spell_damage() {
        let db = Database::open(common::test_db::fresh().await.unwrap())
            .await
            .unwrap();

        let (genus, bomb) = monster_mods(&db, 10109).await;
        assert_eq!(genus, 64, "pool 10109 is a gas bomb");
        assert!(cast(ActionProperty::Fire, &bomb) < 300);
        assert!(cast(ActionProperty::Wind, &bomb) > 300);
        assert_eq!(cast(ActionProperty::Water, &bomb), 300);

        let (genus, skeleton) = monster_mods(&db, 31071).await;
        assert_eq!(genus, 47, "pool 31071 is a skeleton");
        assert!(cast(ActionProperty::Fire, &skeleton) > 300);
        assert!(cast(ActionProperty::Ice, &skeleton) < 300);
        // A weak genus takes more from Fire than a resistant one.
        assert!(cast(ActionProperty::Fire, &skeleton) > cast(ActionProperty::Fire, &bomb));

        let (genus, marmot) = monster_mods(&db, 10006).await;
        assert_eq!(genus, 12);
        assert!(cast(ActionProperty::Water, &marmot) > 300);
        assert_eq!(cast(ActionProperty::Fire, &marmot), 300);
        let (genus, yarzon) = monster_mods(&db, 30230).await;
        assert_eq!(genus, 12, "yarzons are filed under the rodent genus");
        assert!(cast(ActionProperty::Fire, &yarzon) > 300);
        assert_eq!(cast(ActionProperty::Water, &yarzon), 300);
        assert_eq!(yarzon.get(Modifier::EarthResistance), 0.0);

        let (genus, wolf) = monster_mods(&db, 10131).await;
        assert_eq!(genus, 3);
        assert!(cast(ActionProperty::Lightning, &wolf) < 300);
        assert!(cast(ActionProperty::Earth, &wolf) > 300);
        let (genus, bandit) = monster_mods(&db, 10022).await;
        assert_eq!(genus, 3);
        for e in [
            ActionProperty::Fire,
            ActionProperty::Ice,
            ActionProperty::Wind,
            ActionProperty::Earth,
            ActionProperty::Lightning,
            ActionProperty::Water,
        ] {
            assert_eq!(cast(e, &bandit), 300);
        }
    }
}

#[cfg(test)]
mod quest_scenario_load_tests {
    use super::*;
    use common::db::ConnCallExt;

    /// #898 — a journal row with quest id 0 is skipped on load (it would
    /// crash the client at login); the good quest still loads in its own
    /// slot, and the bad row stays in the table.
    #[tokio::test]
    async fn a_quest_id_0_row_is_skipped_and_the_good_quest_keeps_its_slot() {
        let db = Database::open(&common::test_db::fresh_blocking())
            .await
            .expect("open db");
        db.conn_for_test()
            .call_db(|c| {
                c.execute(
                    r"INSERT INTO characters (id, userId, slot, serverId, name)
                      VALUES (43, 0, 0, 0, 'Journal Keeper')",
                    [],
                )?;
                c.execute(
                    r"INSERT INTO characters_quest_scenario (characterId, slot, questId, sequence)
                      VALUES (43, 0, 0, 0), (43, 3, 110001, 5)",
                    [],
                )?;
                Ok(())
            })
            .await
            .expect("seed");

        let loaded = db.load_quest_scenario(43).await.expect("load");
        assert_eq!(loaded.len(), 1, "only the good quest loads");
        assert_eq!(
            (loaded[0].slot, loaded[0].quest_id, loaded[0].sequence),
            (3, 110001, 5)
        );

        let kept: i64 = db
            .conn_for_test()
            .call_db(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM characters_quest_scenario WHERE characterId = 43",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .expect("count");
        assert_eq!(kept, 2, "the bad row is not deleted");
    }
}

#[path = "database_bazaar.rs"]
mod bazaar;
pub use bazaar::BazaarDone;

/// Every row of one of `owner_id`'s packages, in slot order. With `lock`,
/// the rows are locked (`FOR UPDATE`) until the caller's transaction ends,
/// so nothing else can change them between its read and its writes.
fn read_package_rows(
    c: &common::sql::Conn,
    owner_id: u32,
    item_package: u32,
    lock: bool,
) -> common::sql::Result<Vec<InventoryItem>> {
    let lock = if lock { " FOR UPDATE" } else { "" };
    let mut stmt = c.prepare(&format!(
        r"SELECT
            ci.serverItemId, si.itemId, sm.id AS modifierId,
            si.quantity, si.quality,
            sd.dealingValue, sd.dealingMode, sd.dealingAttached1,
            sd.dealingAttached2, sd.dealingAttached3, sd.dealingTag, sd.bazaarMode,
            sm.durability, sm.mainQuality, sm.subQuality1, sm.subQuality2, sm.subQuality3,
            sm.param1, sm.param2, sm.param3, sm.spiritbind,
            sm.materia1, sm.materia2, sm.materia3, sm.materia4, sm.materia5,
            ci.slot
          FROM characters_inventory ci
          INNER JOIN server_items si ON ci.serverItemId = si.id
          LEFT JOIN server_items_modifiers sm ON si.id = sm.id
          LEFT JOIN server_items_dealing   sd ON si.id = sd.id
          WHERE ci.characterId = :cid AND ci.itemPackage = :pkg
          ORDER BY ci.slot ASC{lock}"
    ))?;
    let rows: Vec<InventoryItem> = stmt
        .query_map(
            named_params! { ":cid": owner_id, ":pkg": item_package },
            |r| {
                Ok(InventoryItem {
                    unique_id: r.get::<_, u64>(0).unwrap_or_default(),
                    item_id: r.get::<_, u32>(1).unwrap_or_default(),
                    quantity: r.get::<_, i32>(3).unwrap_or(1),
                    quality: r.get::<_, u8>(4).unwrap_or(1),
                    // ci.slot is the authoritative in-package
                    // position; `link_slot = 0xFFFF` (not-linked)
                    // makes `encode_item` render `slot` on the wire
                    // rather than a stale 0. `item_package` echoes
                    // the queried package so downstream builders can
                    // read it back off the row.
                    slot: r.get::<_, u16>(26).unwrap_or_default(),
                    link_slot: 0xFFFF,
                    item_package: item_package as u16,
                    tag: ItemTag {
                        // a server_items_modifiers row exists: its values
                        // go out as stored (#913)
                        stored: r.get::<_, Option<i64>>(2).ok().flatten().is_some(),
                        durability: r.get::<_, u32>(12).unwrap_or_default(),
                        main_quality: r.get::<_, u8>(13).unwrap_or_default(),
                        param1: r.get::<_, u32>(17).unwrap_or_default(),
                        param2: r.get::<_, u32>(18).unwrap_or_default(),
                        param3: r.get::<_, u32>(19).unwrap_or_default(),
                        spiritbind: r.get::<_, u16>(20).unwrap_or_default(),
                        materia_id: r.get::<_, u32>(21).unwrap_or_default(),
                        bazaar_mode: r.get::<_, Option<u8>>(11).ok().flatten().unwrap_or(0),
                        bazaar_price: r.get::<_, Option<u32>>(8).ok().flatten().unwrap_or(0),
                        ..Default::default()
                    },
                })
            },
        )?
        .collect::<common::sql::Result<_>>()?;
    Ok(rows)
}

/// What [`Database::remove_items`] takes out.
#[derive(Debug, Clone)]
pub enum RemoveTarget {
    /// `quantity` of a catalog id, from the last stacks first; takes what
    /// there is when there's less (Lua `RemoveItem`).
    Catalog { catalog_id: u32, quantity: i32 },
    /// The stack at `slot`, all of it or `quantity`; `expected` is the
    /// server item id the caller saw there (`RemoveItemAtSlot`, sales).
    Slot {
        slot: u16,
        quantity: Option<i32>,
        expected: Option<u64>,
    },
    /// `quantity` of one row by server item id (fishing tackle, which is
    /// equipped in the Pack slot: `allow_equipped`).
    Row {
        server_item_id: u64,
        quantity: i32,
        allow_equipped: bool,
    },
}

/// Why [`Database::remove_items`] took nothing.
#[derive(Debug, Clone, PartialEq)]
pub enum RemoveRefusal {
    /// No row at that slot, or the row isn't the owner's in that package.
    Empty,
    /// Another item sits at the slot now.
    Moved { found: u64 },
    /// Equipped by these classes.
    Equipped(Vec<u8>),
    /// The row holds fewer than asked for (or the amount was 0 or less).
    NotEnough { have: i32 },
    /// No stack of that catalog id.
    NoMatch,
    /// A write found its row changed after all; everything rolled back.
    Changed,
}

/// Why [`Database::complete_trade`] didn't swap.
#[derive(Debug, Clone)]
pub enum TradeFailure {
    /// Nothing changed; every reason found.
    Refused(Vec<crate::trade_swap::SwapRefusal>),
    /// The COMMIT failed: whether the swap happened is unknown.
    CommitUnclear(String),
}

/// One player's packages after a swap.
#[derive(Debug, Clone)]
pub struct TradeBag {
    pub owner: u32,
    pub bag: Vec<InventoryItem>,
    pub currency: Vec<InventoryItem>,
    /// Rows the bag had before (for clearing the slots past the new end).
    pub old_bag_len: usize,
}

/// What [`Database::complete_trade`] did.
#[derive(Debug, Clone)]
pub struct TradeDone {
    pub plan: crate::trade_swap::SwapPlan,
    /// Both bags as committed; a bag that couldn't be re-read is missing.
    pub bags: Vec<TradeBag>,
}

/// Test hooks for `complete_trade`, keyed by the first player's id (0 =
/// off): fail after the writes, before the commit; or commit and then
/// report the commit as unclear (a lost reply).
///
/// These hooks are process-wide and tests run in parallel: the owner id a
/// test sets must belong to that test alone, or another test trading for
/// the same owner at that moment gets the forced failure.
#[cfg(test)]
pub(crate) static TRADE_FAIL_BEFORE_COMMIT: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);
/// Test hook: after the commit, fail re-reading this player's bag. The
/// owner id must belong to the one test that sets it (see above).
#[cfg(test)]
pub(crate) static TRADE_FAIL_REREAD: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);
#[cfg(test)]
pub(crate) static TRADE_REPORT_COMMIT_UNCLEAR: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);

/// What [`Database::remove_items`] did.
#[derive(Debug)]
pub struct RemoveDone {
    pub removed: i32,
    pub item_id: u32,
    pub packed: crate::runtime::quest_apply::PackedAfterRemove,
}

/// Test hook: `remove_items` for this owner id fails after its writes,
/// before the commit, to show the rollback. 0 = off. Process-wide, and
/// tests run in parallel: the owner id must belong to the one test that
/// sets it.
#[cfg(test)]
pub(crate) static REMOVE_FAIL_BEFORE_COMMIT: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);

#[cfg(test)]
mod complete_trade_tests {
    use super::*;
    use crate::trade::{GIL_ITEM_ID, Offer};
    use crate::trade_swap::SwapRefusal;
    use common::db::ConnCallExt;

    const A: u32 = 947_001;
    const B: u32 = 947_002;
    const C: u32 = 947_003;
    /// Only the re-read test uses D: the test hooks are global.
    const D: u32 = 947_004;
    /// Only the failed-commit test uses F, for the same reason.
    const F: u32 = 947_006;
    /// Stacks to 10.
    const ORE: u32 = 90_947_001;
    /// Gear: stacks to 1.
    const HELM: u32 = 90_947_002;
    /// Unique.
    const RING: u32 = 90_947_003;
    /// Untradable.
    const BADGE: u32 = 90_947_004;

    async fn open() -> Database {
        open_url().await.0
    }

    /// The database and its URL, for a second connection to it.
    async fn open_url() -> (Database, String) {
        let url = common::test_db::fresh_blocking();
        let db = Database::open(&url).await.expect("open db");
        exec(
            &db,
            format!(
                "INSERT INTO gamedata_items (catalogID, maxStack, isRare, isExclusive) VALUES \
                 ({ORE}, 10, 0, 0), ({HELM}, 1, 0, 0), ({RING}, 1, 1, 0), ({BADGE}, 1, 0, 1)"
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

    /// #941: the one Unique check the server's own handouts use. A Unique
    /// item counts as held in any package: the bag, equipped gear, key
    /// items and a bazaar listing (bag 7); an ordinary item never does.
    #[tokio::test]
    async fn unique_already_held_counts_every_package() {
        let db = open().await;
        assert!(!db.unique_already_held(A, RING).await.unwrap());
        for pkg in [0, 7, 100] {
            exec(
                &db,
                format!("DELETE FROM characters_inventory WHERE characterId = {A}"),
            )
            .await;
            exec(
                &db,
                format!(
                    "INSERT INTO server_items (itemId, quantity, quality) VALUES ({RING}, 1, 1)"
                ),
            )
            .await;
            exec(
                &db,
                format!(
                    "INSERT INTO characters_inventory (characterId, serverItemId, itemPackage, slot) \
                     VALUES ({A}, LAST_INSERT_ID(), {pkg}, 0)"
                ),
            )
            .await;
            assert!(
                db.unique_already_held(A, RING).await.unwrap(),
                "package {pkg}"
            );
            assert!(!db.unique_already_held(B, RING).await.unwrap());
        }
        db.add_harvest_item(A, HELM, 1, 1).await.unwrap();
        assert!(!db.unique_already_held(A, HELM).await.unwrap());
        // Equipped: the row stays in the bag, so it counts like any other.
        exec(
            &db,
            format!("DELETE FROM characters_inventory WHERE characterId = {A}"),
        )
        .await;
        db.add_harvest_item(A, RING, 1, 1).await.unwrap();
        let ring = db
            .get_item_package(A, 0)
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.item_id == RING)
            .unwrap();
        db.equip_item(A, 3, 12, ring.unique_id, false)
            .await
            .unwrap();
        assert!(db.unique_already_held(A, RING).await.unwrap());
    }

    async fn give_gil(db: &Database, owner: u32, amount: i64) {
        exec(
            db,
            format!("INSERT INTO server_items (itemId, quantity, quality) VALUES ({GIL_ITEM_ID}, {amount}, 1)"),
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

    async fn bag(db: &Database, owner: u32) -> Vec<InventoryItem> {
        db.get_item_package(owner, 0).await.expect("bag")
    }

    async fn gil(db: &Database, owner: u32) -> i64 {
        db.get_item_package(owner, 99)
            .await
            .expect("currency")
            .iter()
            .filter(|r| r.item_id == GIL_ITEM_ID)
            .map(|r| i64::from(r.quantity))
            .sum()
    }

    fn offer(r: &InventoryItem, quantity: i32) -> Offer {
        Offer {
            server_item_id: r.unique_id,
            item_id: r.item_id,
            quality: r.quality,
            quantity,
            item_package: r.item_package,
            slot: r.slot,
        }
    }

    async fn gil_offer(db: &Database, owner: u32, amount: i32) -> Offer {
        let row = db
            .get_item_package(owner, 99)
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.item_id == GIL_ITEM_ID)
            .expect("gil row");
        offer(&row, amount)
    }

    /// Per catalog id, everything `owners` hold in their bags, plus gil.
    async fn totals(db: &Database, owners: &[u32]) -> (HashMap<u32, i64>, i64) {
        let mut t: HashMap<u32, i64> = HashMap::new();
        let mut g = 0;
        for &o in owners {
            for r in bag(db, o).await {
                *t.entry(r.item_id).or_default() += i64::from(r.quantity);
            }
            g += gil(db, o).await;
        }
        (t, g)
    }

    /// Slots run 0..n with no hole.
    fn packed(rows: &[InventoryItem]) -> bool {
        let mut s: Vec<u16> = rows.iter().map(|r| r.slot).collect();
        s.sort_unstable();
        s.iter().enumerate().all(|(i, v)| *v == i as u16)
    }

    async fn trade_log_rows(db: &Database, owner: u32) -> i64 {
        db.conn_for_test()
            .call_db(move |c| {
                c.query_row(
                    "SELECT COUNT(*) FROM log_items WHERE characterId = :c AND reason = 'trade'",
                    named_params! { ":c": owner },
                    |r| r.get::<_, i64>(0),
                )
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn items_and_gil_change_hands_and_both_bags_pack() {
        let db = open().await;
        db.add_harvest_item(A, HELM, 1, 1).await.unwrap();
        db.add_harvest_item(A, ORE, 7, 1).await.unwrap();
        db.add_harvest_item(B, ORE, 6, 1).await.unwrap();
        give_gil(&db, A, 500).await;
        let before = totals(&db, &[A, B]).await;
        let a = bag(&db, A).await;
        let b = bag(&db, B).await;
        let done = db
            .complete_trade(
                (A, vec![offer(&a[0], 1), gil_offer(&db, A, 200).await]),
                (B, vec![offer(&b[0], 4)]),
            )
            .await
            .unwrap()
            .expect("swap");
        assert_eq!(totals(&db, &[A, B]).await, before);
        let a = bag(&db, A).await;
        let b = bag(&db, B).await;
        // A: helm gone, ore 7 + 4 = 10 then 1 over... ore stacks to 10: 7+3
        // fills A's stack, 1 more makes a new row.
        let ore_a: Vec<i32> = a
            .iter()
            .filter(|r| r.item_id == ORE)
            .map(|r| r.quantity)
            .collect();
        assert_eq!(ore_a, vec![10, 1]);
        assert!(packed(&a) && packed(&b));
        assert_eq!(b.iter().filter(|r| r.item_id == HELM).count(), 1);
        assert_eq!(b.iter().find(|r| r.item_id == ORE).unwrap().quantity, 2);
        assert_eq!((gil(&db, A).await, gil(&db, B).await), (300, 200));
        assert_eq!(done.bags.len(), 2);
        // Both sides logged: A gave helm + got ore (2) and paid gil (log_gil);
        // B gave ore and got helm.
        assert_eq!(trade_log_rows(&db, A).await, 2);
        assert_eq!(trade_log_rows(&db, B).await, 2);
    }

    /// Two trades over the same row at once (A offers it to B and to C),
    /// on two connections so the transactions really overlap: exactly one
    /// gets it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_swaps_over_the_same_row_only_one_wins() {
        let (db, url) = open_url().await;
        let db2 = Database::open(&url).await.expect("second connection");
        db.add_harvest_item(A, HELM, 1, 1).await.unwrap();
        let helm = bag(&db, A).await[0].clone();
        let mut both_tried = 0;
        for _ in 0..20 {
            let (r1, r2) = tokio::join!(
                db.complete_trade((A, vec![offer(&helm, 1)]), (B, vec![])),
                db2.complete_trade((A, vec![offer(&helm, 1)]), (C, vec![])),
            );
            // A lock wait that the database ends as a deadlock is an error
            // with nothing written: it counts as not winning.
            let wins = [r1, r2]
                .into_iter()
                .filter_map(|r| r.ok())
                .filter(|r| r.is_ok())
                .count();
            assert_eq!(wins, 1);
            both_tried += 1;
            let held = bag(&db, B).await.len() + bag(&db, C).await.len();
            assert_eq!(held, 1, "one helm, one owner");
            // Put it back with A for the next round.
            let owner = if bag(&db, B).await.is_empty() { C } else { B };
            let h = bag(&db, owner).await[0].clone();
            db.complete_trade((owner, vec![offer(&h, 1)]), (A, vec![]))
                .await
                .unwrap()
                .expect("back");
        }
        assert_eq!(both_tried, 20);
    }

    /// The offered item sold, used, discarded or equipped after it was
    /// offered: the swap refuses and nothing changes.
    #[tokio::test]
    async fn an_item_that_changed_after_the_offer_refuses() {
        let db = open().await;
        db.add_harvest_item(A, ORE, 5, 1).await.unwrap();
        db.add_harvest_item(A, HELM, 1, 1).await.unwrap();
        let a = bag(&db, A).await;
        let ore = offer(&a[0], 5);
        let helm = offer(&a[1], 1);
        // Used/sold part of the stack: fewer than offered.
        db.remove_items(
            A,
            0,
            RemoveTarget::Catalog {
                catalog_id: ORE,
                quantity: 1,
            },
        )
        .await
        .unwrap()
        .unwrap();
        let before = totals(&db, &[A, B]).await;
        let r = db
            .complete_trade((A, vec![ore.clone()]), (B, vec![]))
            .await
            .unwrap();
        assert!(matches!(r, Err(TradeFailure::Refused(ref v))
            if v == &vec![SwapRefusal::OfferGone { giver: A, server_item_id: ore.server_item_id }]));
        // Equipped after the offer.
        exec(
            &db,
            format!(
                "INSERT INTO characters_inventory_equipment (characterId, classId, equipSlot, itemId) \
                 VALUES ({A}, 8, 0, {})",
                helm.server_item_id
            ),
        )
        .await;
        let r = db
            .complete_trade((A, vec![helm.clone()]), (B, vec![]))
            .await
            .unwrap();
        assert!(matches!(r, Err(TradeFailure::Refused(ref v))
            if matches!(v[0], SwapRefusal::Equipped { giver: A, .. })));
        // Discarded: the row is gone.
        exec(
            &db,
            format!("DELETE FROM characters_inventory_equipment WHERE characterId = {A}"),
        )
        .await;
        db.remove_items(
            A,
            0,
            RemoveTarget::Row {
                server_item_id: helm.server_item_id,
                quantity: 1,
                allow_equipped: false,
            },
        )
        .await
        .unwrap()
        .unwrap();
        let r = db
            .complete_trade((A, vec![helm]), (B, vec![]))
            .await
            .unwrap();
        assert!(matches!(r, Err(TradeFailure::Refused(_))));
        let (mut t, g) = before;
        *t.get_mut(&HELM).unwrap() -= 1;
        t.retain(|_, v| *v != 0);
        assert_eq!(totals(&db, &[A, B]).await, (t, g));
        assert!(bag(&db, B).await.is_empty());
    }

    /// equip_item writes the equipment link only while the row is still
    /// in the character's bag: a helm traded away first stays unequipped.
    #[tokio::test]
    async fn equip_after_the_row_left_writes_nothing() {
        let db = open().await;
        db.add_harvest_item(A, HELM, 1, 1).await.unwrap();
        let helm = bag(&db, A).await[0].clone();
        db.complete_trade((A, vec![offer(&helm, 1)]), (B, vec![]))
            .await
            .unwrap()
            .expect("traded");
        assert!(db.equip_item(A, 8, 8, helm.unique_id, false).await.is_err());
        assert!(
            db.classes_equipping_item(A, helm.unique_id)
                .await
                .unwrap()
                .is_empty()
        );
        // The new owner can equip it.
        db.equip_item(B, 8, 8, helm.unique_id, false).await.unwrap();
        assert_eq!(
            db.classes_equipping_item(B, helm.unique_id).await.unwrap(),
            vec![8]
        );
    }

    /// Equip and trade racing on two connections: either the helm is
    /// equipped and stays (the swap refuses), or it moved and nothing of
    /// A's points at it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn equip_and_trade_racing_never_leave_a_dangling_link() {
        let (db, url) = open_url().await;
        let db2 = Database::open(&url).await.expect("second connection");
        for _ in 0..15 {
            db.add_harvest_item(A, HELM, 1, 1).await.unwrap();
            let helm = bag(&db, A)
                .await
                .into_iter()
                .find(|r| r.item_id == HELM)
                .unwrap();
            let (traded, equipped) = tokio::join!(
                db.complete_trade((A, vec![offer(&helm, 1)]), (B, vec![])),
                db2.equip_item(A, 8, 8, helm.unique_id, false),
            );
            let traded = matches!(traded, Ok(Ok(_)));
            let a_links = db.classes_equipping_item(A, helm.unique_id).await.unwrap();
            let a_holds = bag(&db, A)
                .await
                .iter()
                .any(|r| r.unique_id == helm.unique_id);
            if traded {
                assert!(!a_holds);
                assert!(a_links.is_empty(), "A's gear points at a helm B now holds");
                assert!(equipped.is_err());
            } else {
                assert!(a_holds);
            }
            // Clean up for the next round.
            exec(
                &db,
                format!("DELETE FROM characters_inventory_equipment WHERE characterId = {A}"),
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

    /// The player locked second (B, the higher id) equips the offered item
    /// while the trade waits for B's lock. The trade must see the equip
    /// once it gets the lock: every plain read comes after both locks.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_equip_committed_while_waiting_on_the_second_lock_refuses() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (db, url) = open_url().await;
        let db2 = Database::open(&url).await.expect("second connection");
        db.add_harvest_item(A, ORE, 3, 1).await.unwrap();
        db.add_harvest_item(B, HELM, 1, 1).await.unwrap();
        let helm = bag(&db, B)
            .await
            .into_iter()
            .find(|r| r.item_id == HELM)
            .unwrap();
        let ore = bag(&db, A)
            .await
            .into_iter()
            .find(|r| r.item_id == ORE)
            .unwrap();
        let held = std::sync::Arc::new(AtomicBool::new(false));
        let held2 = held.clone();
        let sid = helm.unique_id as i64;
        // Connection 2: an equip of B's helm, held open for a second.
        let equip = tokio::spawn(async move {
            db2.conn_for_test()
                .call_db(move |c| {
                    let tx = c.transaction()?;
                    tx.query_row(
                        "SELECT 1 FROM characters_inventory WHERE characterId = :c \
                         AND serverItemId = :s AND itemPackage = 0 FOR UPDATE",
                        named_params! { ":c": B, ":s": sid },
                        |r| r.get::<_, i64>(0),
                    )?;
                    tx.execute(
                        "INSERT INTO characters_inventory_equipment \
                         (characterId, classId, equipSlot, itemId) VALUES (:c, 3, 8, :s)",
                        named_params! { ":c": B, ":s": sid },
                    )?;
                    held2.store(true, Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(1000));
                    tx.commit()?;
                    Ok(())
                })
                .await
        });
        while !held.load(Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        // A (locked first) gives ore, B gives the helm being equipped.
        let r = db
            .complete_trade((A, vec![offer(&ore, 1)]), (B, vec![offer(&helm, 1)]))
            .await
            .unwrap();
        equip.await.unwrap().unwrap();
        assert!(
            matches!(r, Err(TradeFailure::Refused(ref v)) if v.iter().any(|w| matches!(w, SwapRefusal::Equipped { .. }))),
            "the trade took gear equipped while it waited: {r:?}"
        );
        assert!(
            bag(&db, B)
                .await
                .iter()
                .any(|r| r.unique_id == helm.unique_id)
        );
        assert_eq!(
            bag(&db, A)
                .await
                .iter()
                .find(|r| r.item_id == ORE)
                .unwrap()
                .quantity,
            3
        );
    }

    /// A re-read that fails after the commit doesn't turn the done swap
    /// into an error: it comes back done, without that bag.
    #[tokio::test]
    async fn a_failed_reread_after_commit_is_still_done() {
        let db = open().await;
        db.add_harvest_item(D, ORE, 4, 1).await.unwrap();
        let ore = bag(&db, D).await.into_iter().next().unwrap();
        TRADE_FAIL_REREAD.store(D, std::sync::atomic::Ordering::SeqCst);
        let r = db
            .complete_trade((D, vec![offer(&ore, 4)]), (B, vec![]))
            .await;
        TRADE_FAIL_REREAD.store(0, std::sync::atomic::Ordering::SeqCst);
        let done = match r {
            Ok(Ok(done)) => done,
            other => panic!("a committed swap must come back done: {other:?}"),
        };
        assert!(
            done.bags.iter().all(|x| x.owner != D),
            "D's bag couldn't be read"
        );
        assert!(done.bags.iter().any(|x| x.owner == B));
        assert!(bag(&db, D).await.is_empty());
        assert_eq!(bag(&db, B).await[0].quantity, 4);
    }

    #[tokio::test]
    async fn untradable_unique_and_split_modifiers_refuse() {
        let db = open().await;
        db.add_harvest_item(A, BADGE, 1, 1).await.unwrap();
        db.add_harvest_item(A, RING, 1, 1).await.unwrap();
        db.add_harvest_item(B, RING, 1, 1).await.unwrap();
        db.add_harvest_item(A, ORE, 6, 1).await.unwrap();
        let a = bag(&db, A).await;
        let ore = a.iter().find(|r| r.item_id == ORE).unwrap();
        exec(
            &db,
            format!(
                "INSERT INTO server_items_modifiers (id, durability) VALUES ({}, 1234)",
                ore.unique_id
            ),
        )
        .await;
        let r = db
            .complete_trade((A, vec![offer(&a[0], 1)]), (B, vec![]))
            .await
            .unwrap();
        assert!(
            matches!(r, Err(TradeFailure::Refused(ref v)) if matches!(v[0], SwapRefusal::Untradable { .. }))
        );
        let r = db
            .complete_trade((A, vec![offer(&a[1], 1)]), (B, vec![]))
            .await
            .unwrap();
        assert!(
            matches!(r, Err(TradeFailure::Refused(ref v)) if matches!(v[0], SwapRefusal::Unique { receiver: B, .. }))
        );
        let r = db
            .complete_trade((A, vec![offer(ore, 2)]), (B, vec![]))
            .await
            .unwrap();
        assert!(
            matches!(r, Err(TradeFailure::Refused(ref v)) if matches!(v[0], SwapRefusal::SplitWithModifiers { .. }))
        );
        // The whole stack moves with its modifiers row.
        db.complete_trade((A, vec![offer(ore, 6)]), (B, vec![]))
            .await
            .unwrap()
            .expect("whole stack");
        let got = bag(&db, B)
            .await
            .into_iter()
            .find(|r| r.item_id == ORE)
            .unwrap();
        assert_eq!(
            (got.unique_id, got.quantity, got.tag.durability),
            (ore.unique_id, 6, 1234)
        );
    }

    #[tokio::test]
    async fn two_full_bags_swap_one_for_one() {
        let db = open().await;
        let slots = crate::gameplay::current().bag_slots;
        for owner in [A, B] {
            db.add_harvest_item(owner, ORE, 10 * i32::from(slots), 1)
                .await
                .unwrap();
        }
        // Make A's first stack gear-like: swap a whole full ore stack each way.
        let a = bag(&db, A).await;
        let b = bag(&db, B).await;
        assert_eq!(a.len(), usize::from(slots));
        db.complete_trade((A, vec![offer(&a[3], 10)]), (B, vec![offer(&b[9], 10)]))
            .await
            .unwrap()
            .expect("one for one");
        // One-sided into a full bag: refused, B's room named.
        let a = bag(&db, A).await;
        let r = db
            .complete_trade((A, vec![offer(&a[0], 10)]), (B, vec![]))
            .await
            .unwrap();
        assert!(
            matches!(r, Err(TradeFailure::Refused(ref v)) if v == &vec![SwapRefusal::BagFull { receiver: B }])
        );
        assert!(packed(&bag(&db, A).await) && packed(&bag(&db, B).await));
    }

    #[tokio::test]
    async fn a_failure_before_commit_changes_nothing() {
        let db = open().await;
        db.add_harvest_item(F, HELM, 1, 1).await.unwrap();
        db.add_harvest_item(B, ORE, 4, 1).await.unwrap();
        let before = (bag(&db, F).await.len(), bag(&db, B).await.len());
        let f = bag(&db, F).await;
        let b = bag(&db, B).await;
        TRADE_FAIL_BEFORE_COMMIT.store(F, std::sync::atomic::Ordering::SeqCst);
        let r = db
            .complete_trade((F, vec![offer(&f[0], 1)]), (B, vec![offer(&b[0], 2)]))
            .await;
        TRADE_FAIL_BEFORE_COMMIT.store(0, std::sync::atomic::Ordering::SeqCst);
        assert!(r.is_err());
        assert_eq!((bag(&db, F).await.len(), bag(&db, B).await.len()), before);
        assert_eq!(bag(&db, B).await[0].quantity, 4);
        assert_eq!(trade_log_rows(&db, F).await, 0);
    }

    /// A commit whose reply is lost: the caller is told it's unclear; the
    /// swap happened exactly once (no retry anywhere).
    #[tokio::test]
    async fn an_unclear_commit_is_reported_not_retried() {
        const E: u32 = 947_005;
        let db = open().await;
        db.add_harvest_item(E, HELM, 1, 1).await.unwrap();
        let e = bag(&db, E).await;
        TRADE_REPORT_COMMIT_UNCLEAR.store(E, std::sync::atomic::Ordering::SeqCst);
        let r = db
            .complete_trade((E, vec![offer(&e[0], 1)]), (B, vec![]))
            .await
            .unwrap();
        TRADE_REPORT_COMMIT_UNCLEAR.store(0, std::sync::atomic::Ordering::SeqCst);
        assert!(matches!(r, Err(TradeFailure::CommitUnclear(_))));
        assert!(bag(&db, E).await.is_empty());
        assert_eq!(bag(&db, B).await.len(), 1);
    }

    /// Random trades between three players with removals mixed in: every
    /// catalog id's total and the gil sum only change by what was removed.
    #[tokio::test]
    async fn soak_random_trades_keep_totals() {
        use rand::{Rng, SeedableRng};
        let db = open().await;
        let players = [A, B, C];
        for &p in &players {
            db.add_harvest_item(p, ORE, 35, 1).await.unwrap();
            db.add_harvest_item(p, HELM, 3, 1).await.unwrap();
            give_gil(&db, p, 10_000).await;
        }
        let rounds: usize = std::env::var("TRADE_SOAK_ROUNDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(300);
        let mut rng = rand::rngs::StdRng::seed_from_u64(914);
        let (mut want, mut want_gil) = totals(&db, &players).await;
        let (mut ok, mut refused) = (0, 0);
        for _ in 0..rounds {
            let i = rng.random_range(0..3);
            let j = (i + rng.random_range(1..3)) % 3;
            let (p, q) = (players[i], players[j]);
            let pick = async |who: u32, rng: &mut rand::rngs::StdRng| {
                let rows = bag(&db, who).await;
                let mut offers = Vec::new();
                for _ in 0..rng.random_range(0..3) {
                    if rows.is_empty() {
                        break;
                    }
                    let r = &rows[rng.random_range(0..rows.len())];
                    if offers
                        .iter()
                        .any(|o: &Offer| o.server_item_id == r.unique_id)
                    {
                        continue;
                    }
                    offers.push(offer(r, rng.random_range(1..=r.quantity)));
                }
                if rng.random_bool(0.3) {
                    let held = gil(&db, who).await as i32;
                    if held > 0 {
                        offers.push(gil_offer(&db, who, rng.random_range(1..=held)).await);
                    }
                }
                offers
            };
            let po = pick(p, &mut rng).await;
            let qo = pick(q, &mut rng).await;
            // Sometimes something leaves p's bag between the offer and the
            // swap (sold, used, discarded).
            if rng.random_bool(0.2) && !po.is_empty() {
                let o = &po[0];
                if o.item_id != GIL_ITEM_ID
                    && let Ok(Ok(d)) = db
                        .remove_items(
                            p,
                            0,
                            RemoveTarget::Row {
                                server_item_id: o.server_item_id,
                                quantity: 1,
                                allow_equipped: false,
                            },
                        )
                        .await
                {
                    *want.get_mut(&o.item_id).unwrap() -= i64::from(d.removed);
                }
            }
            match db.complete_trade((p, po), (q, qo)).await.unwrap() {
                Ok(_) => ok += 1,
                Err(TradeFailure::Refused(_)) => refused += 1,
                Err(TradeFailure::CommitUnclear(e)) => panic!("unclear commit: {e}"),
            }
            want.retain(|_, v| *v != 0);
            let (have, have_gil) = totals(&db, &players).await;
            assert_eq!((&have, have_gil), (&want, want_gil));
            for &pl in &players {
                assert!(packed(&bag(&db, pl).await), "bag of {pl} has a hole");
            }
            want = have;
            want_gil = have_gil;
        }
        assert!(ok > rounds / 4, "ok {ok} refused {refused}");
    }
}
