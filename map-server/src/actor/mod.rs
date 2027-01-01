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

//! Actor hierarchy.
//!
//! The C# source uses `Actor ← Chara ← Player | Npc | BattleNpc` inheritance.
//! Rust doesn't inherit, so we model the shared fields as a `BaseActor`
//! struct that specialized kinds compose. Specialized behavior (inventory
//! math, AI, battle helpers) lives in separate modules (`inventory`, `ai`,
//! `battle`) that Phase 4 stubs out as they bottom out in the deep C# logic
//! we haven't ported yet.

#![allow(dead_code)]

pub mod aetheryte;
pub mod chara;
pub mod event_conditions;
pub mod gc;
pub mod gear_rule;
pub mod job;
pub use job::job_of_class;
pub mod inn;
pub mod modifier;
pub mod player;
pub mod quest;

#[allow(unused_imports)]
pub use modifier::{Modifier, ModifierMap};

use common::Vector3;

pub const INVALID_ACTORID: u32 = 0xC0000000;

// 1.x wire values (pmeteor `SetActorStatePacket.cs`): PASSIVE=0, DEAD=1,
// ACTIVE=2. These were previously swapped (ACTIVE=1/DEAD=2), which made
// `ChangeState(2)` (intended ACTIVE — e.g. content allies standing into combat
// stance in `SimpleContent30010.lua`) read internally as DEAD, gating the
// freshly-spawned tutorial allies as dead, and also broadcast the wrong wire
// byte (2 = client-ACTIVE) for genuinely dead actors. All Rust callers use the
// symbolic names, so they re-bind consistently. (Garlemald-Server #28.)
pub const MAIN_STATE_PASSIVE: u16 = 0x00;
pub const MAIN_STATE_DEAD: u16 = 0x01;
pub const MAIN_STATE_ACTIVE: u16 = 0x02;
/// Retail 1.x mounted state — client flips its own animation and
/// speed rigs on seeing this. `PopulaceChocoboLender.lua` sets it via
/// `player:ChangeState(15)`.
pub const MAIN_STATE_MOUNTED: u16 = 0x0F;

#[derive(Debug, Clone, Default)]
pub struct BaseActor {
    pub actor_id: u32,
    pub actor_name: String,
    /// Seed `uniqueId` from `server_eventnpc_spawn_locations`
    /// ("baderon", "aergwynt", …) — distinct from the generated
    /// `actor_name` ("pplStd_…@…"). The unique-script resolver
    /// (`unique/<zone>/<class>/<uniqueId>.lua`) keys on THIS, so the
    /// event dispatcher needs it registry-reachable; resolving with
    /// `actor_name` never matched a unique override and every named
    /// populace NPC fell through to the base class script
    /// (Garlemald-Server #46, round 5 — Baderon default talk). Empty
    /// for players and for NPCs spawned without a seed uniqueId.
    pub unique_id: String,
    pub display_name_id: u32,
    pub custom_display_name: String,
    pub current_main_state: u16,

    pub position_x: f32,
    pub position_y: f32,
    pub position_z: f32,
    pub rotation: f32,

    pub old_position_x: f32,
    pub old_position_y: f32,
    pub old_position_z: f32,
    pub old_rotation: f32,

    pub move_state: u16,
    pub old_move_state: u16,

    pub zone_id: u32,
    pub zone_id2: u32,
    pub private_area: String,
    pub private_area_type: u32,

    pub is_zoning: bool,
    pub spawned_first_time: bool,
    pub class_path: String,
    pub class_name: String,
    pub is_at_spawn: bool,
    /// Parsed event conditions (talk / notice / emote / push). NPC-only;
    /// players leave this empty. Populated in `Npc::new` from
    /// `ActorClass::event_conditions`. Consumed by `push_npc_spawn` to
    /// fan the matching `SetTalkEventCondition` / `SetNoticeEventCondition`
    /// / `SetEmoteEventCondition` / push-variant packets so the client
    /// lights up each condition's trigger before the `ScriptBind`.
    pub event_conditions: event_conditions::EventConditionList,
    /// MapObj background-geometry binding (`server_eventnpc_mapobj`,
    /// Meteor `Npc.MapObjLayoutId`/`MapObjInstanceId`). When both are
    /// non-zero the spawn bundle sends `SetActorBGProperties` INSTEAD
    /// of an appearance packet, binding the actor to a layout object —
    /// the mesh + collision baked into the zone (closed doors, gates).
    pub mapobj_layout_id: u32,
    pub mapobj_instance_id: u32,
    /// Quests a seeded NPC belongs to (`SpawnLocation::quest_gates`); who
    /// is sent it is `crate::quest_cast`'s call. Empty = everyone.
    pub spawn_quest_ids: Vec<u32>,
}

impl BaseActor {
    pub fn new(actor_id: u32) -> Self {
        Self {
            actor_id,
            display_name_id: 0xFFFFFFFF,
            current_main_state: MAIN_STATE_PASSIVE,
            is_at_spawn: true,
            ..Default::default()
        }
    }

    pub fn position(&self) -> Vector3 {
        Vector3::new(self.position_x, self.position_y, self.position_z)
    }

    pub fn set_position(&mut self, pos: Vector3, rotation: f32) {
        self.old_position_x = self.position_x;
        self.old_position_y = self.position_y;
        self.old_position_z = self.position_z;
        self.old_rotation = self.rotation;
        self.position_x = pos.x;
        self.position_y = pos.y;
        self.position_z = pos.z;
        self.rotation = rotation;
    }

    pub fn display_name(&self) -> &str {
        if !self.custom_display_name.is_empty() {
            &self.custom_display_name
        } else {
            &self.actor_name
        }
    }

    pub fn is_facing(&self, target: &BaseActor, half_angle_deg: f32) -> bool {
        let half_angle_rad = half_angle_deg.to_radians();
        let angle_to = common::Vector3::angle_xz(
            self.position_x,
            self.position_z,
            target.position_x,
            target.position_z,
        );
        let diff = (angle_to - self.rotation).rem_euclid(std::f32::consts::TAU);
        diff.min(std::f32::consts::TAU - diff) <= half_angle_rad
    }
}

// ---------------------------------------------------------------------------
// Character — base for both Player and Npc. Adds combat/stat state.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct CharaState {
    pub is_static: bool,
    pub is_moving_to_spawn: bool,
    pub is_auto_attack_enabled: bool,

    pub model_id: u32,
    /// 28-slot appearance/equipment id table sent to the client via
    /// `SetActorAppearancePacket` (opcode 0x00D6). Indices mirror the C#
    /// `SetActorAppearancePacket` constants — SIZE=0, COLORINFO=1,
    /// FACEINFO=2, HIGHLIGHT_HAIR=3, VOICE=4, weapons 5..11, gear 12..27.
    pub appearance_ids: [u32; 28],
    /// Gamedata actor-class id — used by `Npc::CreateScriptBindPacket`
    /// as the 7th LuaParam on the wire (Meteor
    /// `Actors/Chara/Npc/Npc.cs:197`). Zero for Players.
    pub actor_class_id: u32,
    /// Bit field mirroring `actorClass.propertyFlags` (Meteor
    /// `Actors/Chara/Npc/Npc.cs:98`). Each set bit becomes a
    /// `charaWork.property[i] = 1` entry in `GetInitPackets()`,
    /// which the 1.x client reads to flip per-actor capabilities
    /// such as nameplate visibility, collision, and targetability.
    /// Zero for Players (Player.cs hardcodes its own bit set).
    pub property_flags: u32,
    /// `npcWork.pushCommand` / `pushCommandSub` / `pushCommandPriority`
    /// from `gamedata_actor_pushcommand` (Meteor `NpcWork`). The client
    /// shows this command when the player walks into the actor's push
    /// circle (Mine at a mining point, for one). `(0, 0, 0)` = none.
    pub push_command: (u16, i32, u8),
    /// `playerWork.*` profile fields emitted in the `/_init` property dump
    /// mirrored from C# `Player.GetInitPackets()`. These exist on
    /// CharaState so the zone-in bundle can read them without a second DB
    /// round-trip; only populated for players, zero for NPCs.
    pub tribe: u8,
    pub guardian: u8,
    pub birthday_day: u8,
    pub birthday_month: u8,
    pub initial_town: u8,
    pub rest_bonus_exp_rate: i32,
    /// Accumulated play time in seconds (`characters.playTime`),
    /// hydrated at session-begin — same CharaState-vs-PlayerState split
    /// as the GC / homepoint fields (see `gc_current`): the registry
    /// only carries `Character`, and `build_player_snapshot_for_login`
    /// reads from here. Without the mirror the login snapshot hardcoded
    /// `play_time: 0`, so `player.lua::onLogin`'s
    /// `GetPlayTime(false) == 0` first-login branch re-ran EVERY login
    /// — repeating "PlayTime == 0, new player!" and re-granting the
    /// initClassItems/initRaceItems starter kit each time.
    /// (Garlemald-Server #46.)
    pub play_time: u32,
    /// Gil on hand (the `1_000_001` stack in the currency package),
    /// mirrored from the DB at session-begin, refreshed on every inbound
    /// EventStart and after `AddGil`, so `player:GetCurrentGil()` in NPC
    /// scripts (chocobo rental's 800-gil check, shops) sees the real total
    /// instead of the snapshot's former hardcoded 0.
    pub gil: i32,
    /// UNIX timestamp (seconds) of the last `rest_bonus_exp_rate`
    /// increment from the inn auto-accrual tick. `0` means "no
    /// accrual window open" — the next inn-zone tick will set this
    /// without granting points; subsequent ticks measure elapsed
    /// time from here. Reset to `0` whenever the player leaves an
    /// `is_inn` zone so a fresh entry restarts the accrual clock
    /// instead of back-dating rested points.
    pub last_rest_accrual_utc: u32,
    /// UNIX timestamp (seconds) of the most recent death. `0` means
    /// "alive" / "never died" — `apply_die` stamps the current tick
    /// time, the ticker's NPC respawn pass reads it to decide when
    /// to bring a BattleNpc back. Cleared by `apply_revive`.
    pub time_of_death_utc: u32,
    /// Opt-out of the ticker's default BNpc respawn pass. Set at spawn
    /// for content-area NPCs (SEQ_005 tutorial roster): they are
    /// one-shots, and a wolf respawning at full HP mid-tutorial would
    /// keep the all-wolves-dead gate from ever firing. (#28 S0.5.)
    pub respawn_disabled: bool,
    // Mount / chocobo state — the runtime-mutable slice of
    // `PlayerState.has_chocobo` / `chocobo_appearance` /
    // `chocobo_name` / `mount_state` / `rental_expire_time` /
    // `rental_min_left`. Lives on CharaState so the processor can
    // mutate it via the registry's `Arc<RwLock<Character>>` — the
    // matching PlayerState fields stay as the login DTO shape and
    // are copied into CharaState when the player loads.
    pub has_chocobo: bool,
    /// Owns a goobbue mount; sent at zone-in so the icon offers it (#988).
    pub has_goobbue: bool,
    pub mount_state: u8,
    pub chocobo_appearance: u8,
    pub chocobo_name: String,
    pub rental_expire_time: u32,
    pub rental_min_left: u8,
    // Grand Company state — runtime-mutable slice of
    // `PlayerState.gc_current` / `gc_rank_limsa` / `gc_rank_gridania`
    // / `gc_rank_uldah`. Same CharaState-vs-PlayerState split as the
    // chocobo fields (see above): CharaState for processor mutation
    // via the registry, PlayerState for the login DTO shape.
    //
    // `gc_current`: 0 = not enlisted, 1 = Maelstrom (Limsa), 2 =
    // Order of the Twin Adder (Gridania), 3 = Immortal Flames
    // (Ul'dah). The `rank_<city>` fields use the 1.x rank codes
    // from `gcseals.lua::rankSealCap` — 127 means "Recruit" (the
    // pre-rank-11 state every fresh character starts in for every
    // GC), 11 = Private Third Class, 100 = Champion, 111 = GC
    // leader (Chief Admiral / Elder Seedseer / General).
    pub gc_current: u8,
    pub gc_rank_limsa: u8,
    pub gc_rank_gridania: u8,
    pub gc_rank_uldah: u8,
    // Home-point + inn-room — runtime-mutable slice of
    // `PlayerState.homepoint` / `homepoint_inn`. Same CharaState ↔
    // PlayerState split as the chocobo + GC fields above (see comment
    // on `gc_current`): CharaState for processor mutation via the
    // registry (read by the home-point-revive dispatcher,
    // mutated by `LuaCommand::SetHomePoint`), PlayerState for the
    // login DTO shape.
    //
    // `homepoint`: aetheryte id (1280001..=1280125; the city CAPs and
    // their child outposts). 0 = "no home set" — `apply_home_point_revive`
    // refuses to warp in that state. `homepoint_inn`: 0 = no inn set,
    // 1 = Limsa, 2 = Gridania, 3 = Ul'dah, used by the `/return`
    // confirm dialog to choose between the homepoint aetheryte and the
    // city inn room.
    pub homepoint: u32,
    pub homepoint_inn: u8,
    /// Equipped hotbar (current class's commands, slot-keyed by
    /// `hotbar_slot` 0..29). Mirrored from `LoadedPlayer.hotbar` at
    /// session-begin into CharaState — same registry-reachability
    /// motivation as `homepoint` / `gc_current` / `mount_state`
    /// above. The `LuaCommand::EquipAbility` / `UnequipAbility` /
    /// `SwapAbilities` apply paths mutate this vec in-place + persist
    /// to DB; the `PlayerSnapshot::hotbar` field reads from here at
    /// snapshot build time, so `FindFirstCommandSlotById` and the
    /// `charaWork.command[N]` accessor see the live equipped state.
    pub hotbar: Vec<crate::gamedata::HotbarEntry>,
    /// Owned NPC linkshells (`characters_npclinkshell`), hydrated at
    /// session-begin so the zone-in bundle can re-emit the
    /// `playerWork.npcLinkshellChat{Calling,Extra}[N]` pearl-state
    /// properties on login — without this the flashing-pearl cue for a
    /// pending NPC-linkshell message is lost across a relog (the
    /// `SetNpcLs` delta only fires live). (Garlemald-Server #46.)
    pub npc_linkshells: Vec<crate::gamedata::NpcLinkshellEntry>,
    /// Regional/local levequest journal slots
    /// (`characters_quest_guildleve_*`), hydrated at session-begin so the
    /// zone-in `/_init` bundle re-emits `work.guildleveId[N]` (regional) /
    /// `playerWork.questGuildleve[N]` (local). Without this the leve pane
    /// is empty on relog. Registry-reachable copy — same CharaState-vs-
    /// PlayerState split as `npc_linkshells` above. (Kodama parity.)
    pub guildleves_local: Vec<crate::gamedata::GuildleveLocalEntry>,
    pub guildleves_regional: Vec<crate::gamedata::GuildleveRegionalEntry>,
    /// Faction credits (`characters_faction_credit`), by faction: Broken
    /// Blade, Azeyma's Shields, Horn and Hand.
    pub faction_credits: [u16; 3],
    /// Anima (`characters_anima`, crate::runtime::anima): the amount when
    /// `anima_stamp` (unix seconds) was last brought up to date. Read it
    /// through [`CharaState::anima_now`], which adds what has come back.
    pub anima: u8,
    pub anima_stamp: i64,
    /// Leve allowances (`characters_leve_allowances`,
    /// crate::leve::allowance): the count when `leve_allowance_stamp`
    /// (unix seconds) was last brought up to date. Read it through
    /// [`CharaState::leve_allowances_now`], which adds the refills since.
    pub leve_allowances: u16,
    pub leve_allowance_stamp: i64,
    /// Point Allotment (`characters_bonus_points`,
    /// crate::runtime::bonus_points): points put into STR, VIT, DEX, INT,
    /// MND and PIE, by class id.
    pub bonus_points: std::collections::HashMap<u8, [u16; 6]>,
    /// Equipped title (`characters.currentTitle`), hydrated at
    /// session-begin so the zone-in bundle emits `SetPlayerTitle`. The
    /// authoritative runtime copy; `PlayerState.current_title` stays as
    /// the login-DTO shape (same split as the GC / homepoint fields).
    pub current_title: u32,
    /// Attuned aetherytes (`characters_aetherytes`, migration 068),
    /// hydrated at session-begin — same registry-reachability
    /// motivation as `homepoint` / `npc_linkshells` above. Keyed by
    /// aetheryte actor class id (128xxxx, the `characters.homepoint`
    /// namespace). Mutated by the `UnlockAetheryte` apply arm
    /// (first-touch attunement, Garlemald-Server #46 round 5) and by
    /// `SetHomePoint` (setting home implies attunement — the pre-068
    /// in-memory behaviour of `Player::set_home_point`). Read by
    /// `PlayerSnapshot::unlocked_aetherytes`, which feeds the
    /// `HasAetheryteNodeUnlocked` gates in AetheryteParent.lua /
    /// TeleportCommand.lua.
    pub unlocked_aetherytes: std::collections::HashSet<u32>,
    /// "Standard NPC" / Path Companion scratchpad — set by C#
    /// `Player.SetSNpc(nickname, actorClassId, classType)` in the
    /// man200 MSQ branch. Persisted to migration-051 columns
    /// (snpc_nickname / snpc_skin / snpc_personality /
    /// snpc_coordinate). Read by the project-meteor-inherited
    /// `GetSNpc{Nickname,Skin,Personality,Coordinate}` Lua bindings;
    /// see `feedback_meteor_decomp_authoritative_for_engine_bindings.md`
    /// — these aren't real engine bindings (engine has only
    /// `getCutSceneReplaySnpc*` on a different code path), but
    /// project-meteor invented them as server-side conveniences and
    /// garlemald inherited them.
    pub snpc_nickname: String,
    pub snpc_skin: u8,
    pub snpc_personality: u8,
    pub snpc_coordinate: i16,
    /// Set when `player.lua:onBeginLogin` invokes `player:SetLoginDirector(...)`.
    /// Non-zero → the ScriptBind LuaParam layout switches to the
    /// "tutorial with init director" variant C# `Player.CreateScriptBindPacket`
    /// uses when `loginInitDirector != null`, and the zone-in bundle emits
    /// the director's 7-packet spawn sequence so the `Actor(…)` reference
    /// resolves on the client side.
    pub login_director_actor_id: u32,
    /// The duty (content area) the player is in, e.g. `"Mnk0j601"`: set
    /// when `CreateContentArea` opens it (owner and party members), cleared
    /// when the player's copy is torn down. Empty outside a duty. Lua reads
    /// it with `player:GetContentAreaName()`; several job quests share one
    /// client director, so the director needs it to know whose duty it is.
    pub content_area_name: String,
    pub animation_id: u32,
    pub current_target: u32,
    pub current_locked_target: u32,
    pub current_actor_icon: u32,
    pub current_job: u16,
    pub new_main_state: u16,

    /// The `server_battlenpc_spawn_locations` row a battle NPC came from
    /// (0 for every other actor), so a GM's `setpos` knows what to save.
    pub bnpc_id: u32,
    /// A battle NPC's drop list (`crate::drops::list_id`: its group's, else
    /// its class's); 0 for every other actor.
    pub drop_list_id: u32,
    /// A battle NPC's own element for its shards and crystals (0: the
    /// weather's or region's at the kill; `crate::drops::crystal_element`).
    pub crystal_element: u8,
    pub spawn_x: f32,
    pub spawn_y: f32,
    pub spawn_z: f32,

    pub hp: i16,
    /// The `MinimumHpLock` floor stopped a lethal blow since the lock was
    /// last lifted. A duty's end heals such a player to full.
    pub hp_pinned: bool,
    pub max_hp: i16,
    pub mp: i16,
    pub max_mp: i16,
    pub tp: u16,

    pub class: i16,
    pub level: i16,
    pub extra_int: i32,
    pub extra_uint: u32,
    pub extra_float: f32,

    /// Modifier map (stat bonuses, statuses, trait-derived buffs). Matches
    /// the C# `Dictionary<uint, double>` on Character.
    pub mods: ModifierMap,
    /// Indexed by the `STAT_*` constants from scripts/global.lua.
    pub stats: [i16; chara::STAT_COUNT],
}

// `[i16; 36]` is past the stdlib auto-derived `Default` window.
#[allow(clippy::derivable_impls)]
impl Default for CharaState {
    fn default() -> Self {
        Self {
            is_static: false,
            is_moving_to_spawn: false,
            is_auto_attack_enabled: false,
            model_id: 0,
            appearance_ids: [0u32; 28],
            actor_class_id: 0,
            property_flags: 0,
            push_command: (0, 0, 0),
            tribe: 0,
            guardian: 0,
            birthday_day: 0,
            birthday_month: 0,
            initial_town: 0,
            rest_bonus_exp_rate: 0,
            play_time: 0,
            gil: 0,
            last_rest_accrual_utc: 0,
            time_of_death_utc: 0,
            respawn_disabled: false,
            has_chocobo: false,
            has_goobbue: false,
            mount_state: 0,
            chocobo_appearance: 0,
            chocobo_name: String::new(),
            rental_expire_time: 0,
            rental_min_left: 0,
            gc_current: 0,
            gc_rank_limsa: 127,
            gc_rank_gridania: 127,
            gc_rank_uldah: 127,
            homepoint: 0,
            homepoint_inn: 0,
            hotbar: Vec::new(),
            npc_linkshells: Vec::new(),
            guildleves_local: Vec::new(),
            guildleves_regional: Vec::new(),
            faction_credits: [0; 3],
            anima: crate::runtime::anima::RETAIL_MAX,
            anima_stamp: 0,
            leve_allowances: crate::leve::allowance::RETAIL_CAP,
            bonus_points: std::collections::HashMap::new(),
            leve_allowance_stamp: 0,
            current_title: 0,
            unlocked_aetherytes: std::collections::HashSet::new(),
            snpc_nickname: String::new(),
            snpc_skin: 0,
            snpc_personality: 0,
            snpc_coordinate: 0,
            login_director_actor_id: 0,
            content_area_name: String::new(),
            animation_id: 0,
            current_target: 0,
            current_locked_target: 0,
            current_actor_icon: 0,
            current_job: 0,
            new_main_state: 0,
            bnpc_id: 0,
            drop_list_id: 0,
            crystal_element: 0,
            spawn_x: 0.0,
            spawn_y: 0.0,
            spawn_z: 0.0,
            hp: 0,
            hp_pinned: false,
            max_hp: 0,
            mp: 0,
            max_mp: 0,
            tp: 0,
            class: 0,
            level: 0,
            extra_int: 0,
            extra_uint: 0,
            extra_float: 0.0,
            mods: ModifierMap::default(),
            stats: [0; chara::STAT_COUNT],
        }
    }
}

impl CharaState {
    /// The class or job whose action bar is the live one: the job while
    /// on a job, else the class. `characters_hotbar` rows are keyed by it.
    pub fn bar_owner(&self) -> u8 {
        if self.current_job != 0 {
            self.current_job as u8
        } else {
            self.class.max(0) as u8
        }
    }

    /// The anima held now: the stored amount plus what has come back since
    /// `anima_stamp` (crate::runtime::anima::held; full with anima off).
    pub fn anima_now(&self) -> u8 {
        crate::runtime::anima::held(self.anima, self.anima_stamp, crate::runtime::anima::now()).0
    }

    /// The leve allowances held now: the stored count plus the refills
    /// since `leve_allowance_stamp` (crate::leve::allowance::held).
    /// Point Allotment for the current class (STR VIT DEX INT MND PIE).
    pub fn current_bonus_points(&self) -> [u16; 6] {
        self.bonus_points
            .get(&(self.class.clamp(0, 255) as u8))
            .copied()
            .unwrap_or_default()
    }

    pub fn leve_allowances_now(&self) -> u16 {
        crate::leve::allowance::held(
            self.leve_allowances,
            self.leve_allowance_stamp,
            crate::leve::allowance::now(),
        )
        .0
    }

    pub fn is_dead(&self) -> bool {
        self.hp <= 0
    }

    pub fn is_alive(&self) -> bool {
        self.hp > 0
    }

    pub fn hpp(&self) -> u8 {
        if self.max_hp == 0 {
            0
        } else {
            ((self.hp as i32 * 100) / self.max_hp as i32).clamp(0, 100) as u8
        }
    }

    pub fn mpp(&self) -> u8 {
        if self.max_mp == 0 {
            0
        } else {
            ((self.mp as i32 * 100) / self.max_mp as i32).clamp(0, 100) as u8
        }
    }

    pub fn tpp(&self) -> u8 {
        ((self.tp as u32).min(3000) * 100 / 3000) as u8
    }
}

/// Stat bonuses from food or medicine, applied by the stat recalc while
/// `status_id` is on the character.
#[derive(Debug, Clone, Default)]
pub struct FoodBuff {
    pub status_id: u32,
    /// (modifier id, percent, cap; 0 = no cap)
    pub bonuses: Vec<(u32, i32, i32)>,
    /// (modifier id, flat amount): `15xxx` paramBonus types on food.
    pub flat: Vec<(u32, i32)>,
}

#[derive(Debug, Clone, Default)]
pub struct Character {
    pub base: BaseActor,
    pub chara: CharaState,
    /// Status-effect bookkeeping (effect map + the client-visible
    /// `charaWork.status[20]` / `charaWork.statusShownTime[20]` arrays).
    pub status_effects: crate::status::StatusEffectContainer,
    /// Top-level AI / state-machine orchestrator. Populated for actors
    /// that actually fight; stubbed for the static/NPC cases.
    pub ai_container: crate::battle::AIContainer,
    /// Enmity tracker — populated for BattleNpcs; empty for Players.
    pub hate: crate::battle::HateContainer,
    /// Transient battle state (cast-gauge speed, timing flags).
    pub battle_temp: crate::battle::BattleTemp,
    /// Persistent battle state — skill levels + physical level.
    pub battle_save: crate::battle::BattleSave,
    /// Where the client is in the `charaWork/exp` exchange (class levels
    /// and caps, one page per request): the next page and when the last one
    /// went out. See `PacketProcessor::send_class_levels`.
    pub class_levels_page: Option<(usize, std::time::Instant)>,
    /// Currently-running scripted event (matches the C#
    /// `currentEventOwner` / `currentEventName` / `currentEventType`
    /// fields on `PlayerWork`). Kept on Character so NPCs can also
    /// drive kicks, though in practice only Player rows populate it.
    pub event_session: crate::event::EventSession,
    /// Active-quest slots + the 2048-bit completion bitfield. Lives on
    /// `Character` (rather than `Player::helpers`) so the packet
    /// processor can mutate it through `ActorRegistry::get(id)` without
    /// needing full `Player`-struct access — Meteor's equivalent sits
    /// directly on the C# Player, and a parallel `QuestJournalRegistry`
    /// would just double the write-path bookkeeping. Only Players ever
    /// populate it; NPCs/BattleNpcs carry the default empty journal.
    pub quest_journal: crate::actor::quest::QuestJournal,
    /// Quests this player can take, by the class id of the NPC who offers
    /// them: `(quest id, the giver's marker)`. Players only; see
    /// `processor/quest_offers.rs`.
    pub quest_offers: std::collections::HashMap<u32, (u32, crate::actor::quest::QuestEnpc)>,
    /// The level `quest_offers` was built at. A level-up anywhere (a kill,
    /// a quest reward, a GM grant) leaves it behind, and the next position
    /// update rebuilds the offers so a level-gated quest shows up.
    pub quest_offers_level: Option<i16>,
    /// The journal changed on a path that can't reach the processor (a
    /// runtime drain's accept, completion or drop); the processor rebuilds
    /// the offers after the packet that drained it.
    pub quest_offers_stale: bool,
    /// The quests in `quest_offers` that are story quests
    /// (`quest::is_story_quest`), for `offer_shows_at`.
    pub quest_offers_story: std::collections::HashSet<u32>,
    /// Offers the player turned down, by the class id of the NPC who made
    /// them. Each talk after a refusal shows that NPC's next quest; once
    /// every quest there is refused the list starts over. Kept in memory
    /// only (`processor/quest_offers.rs`, `pick_offer`).
    pub quest_offers_refused: std::collections::HashMap<u32, std::collections::HashSet<u32>>,
    /// The quest each NPC's last offer talk showed, to tell a refusal (the
    /// same quest still on offer at the next talk) from an acceptance.
    pub quest_offer_last_shown: std::collections::HashMap<u32, u32>,
    /// The food or medicine buff riding the Well Fed status
    /// (`processor/items.rs`); the stat recalc applies it while it lasts.
    /// One per buff status (Well Fed, Medicated, Bloodwall...).
    pub food: Vec<FoodBuff>,
    /// Net modifier change each active status effect's `onGain` made,
    /// by effect id (`status/script.rs`). Taken back off when it goes.
    pub status_mods: std::collections::HashMap<u32, Vec<(u32, f64)>>,
    /// Movement-speed multiplier the client last got in a 0x00D0 (1.0 =
    /// the default bands every zone-in sends; 0 while bound).
    pub speed_sent: f32,
    /// When a knockback's sped-up run ends (`server_now_ms`): the ticker
    /// sends the usual speed again (`speed_sent`). 0 = none pending.
    pub knockback_speed_until_ms: u64,
    /// A hostile hotbar action pressed in passive mode drew the weapon and
    /// started auto-attack; until this time (`server_now_ms`) the client's
    /// "auto-attack off" 0x00CD, which it sends as it leaves targeting
    /// after that press, is not a request to stop swinging. 0 = none.
    pub keep_attack_until_ms: u64,
    /// A dragoon's Jump or Elusive Jump ("Evades physical attacks", client
    /// text): physical attacks on them miss until this server time (ms).
    pub jump_air_until_ms: u64,
    /// The commands that continue the player's combo
    /// (`playerWork.comboNextCommandId`), 0 when no combo is going.
    pub combo_next: [i32; 2],
    /// The traits the player has (their class's or job's, up to their
    /// level), by id; set by the stat recalc.
    pub traits: Vec<u32>,
    /// The modifier changes those traits made, taken off before the next
    /// recalc puts them back.
    pub trait_mods: Vec<(u32, f64)>,
    /// What the player's gear added to their modifiers at the last
    /// recalc (the stat rebuild clears the mods themselves).
    pub gear_mods: Vec<(u32, f64)>,
    /// Equip slot → catalog id of what the player wears, as of the last
    /// gear stat pass (command scripts' `HasItemEquippedInSlot`).
    pub equipped_by_slot: std::collections::HashMap<u16, u32>,
    /// What food and medicine added at the last recalc, taken off before
    /// the next one (EXP, Evasion and the like aren't zeroed by the rebuild).
    pub food_mods: Vec<(u32, f64)>,
}

impl Character {
    /// Whether the quest offered at this NPC shows (marker, talk) over the
    /// taken quests that use it: always when none do, otherwise as
    /// `quest::offer_beats_claims` says.
    pub fn offer_shows_at(&self, actor_class_id: u32) -> bool {
        let Some((offer, _)) = self.quest_offers.get(&actor_class_id) else {
            return false;
        };
        let claims = self.quest_journal.claims_at(actor_class_id);
        claims.is_empty()
            || crate::actor::quest::offer_beats_claims(
                self.quest_offers_story.contains(offer),
                &claims,
            )
    }

    /// What the player's client shows at an NPC: the quest on offer there
    /// when it goes ahead of the taken quests (`offer_shows_at`, #725),
    /// otherwise the taken quests' merged state (#716).
    pub fn npc_marker(&self, actor_class_id: u32) -> Option<crate::actor::quest::QuestEnpc> {
        if self.offer_shows_at(actor_class_id) {
            return self
                .quest_offers
                .get(&actor_class_id)
                .map(|(_, enpc)| *enpc);
        }
        self.quest_journal.merged_enpc(actor_class_id)
    }

    /// Classes of the NPCs the player's quests answer for: the givers of
    /// quests on offer and the NPCs taken quests have marked.
    pub fn quest_npc_classes(&self) -> Vec<u32> {
        let mut classes: Vec<u32> = self.quest_offers.keys().copied().collect();
        for q in self.quest_journal.slots.iter().flatten() {
            classes.extend(q.state.current.keys().copied());
        }
        classes.sort_unstable();
        classes.dedup();
        classes
    }

    pub fn new(actor_id: u32) -> Self {
        Self {
            base: BaseActor::new(actor_id),
            chara: CharaState {
                is_auto_attack_enabled: true,
                ..Default::default()
            },
            status_effects: crate::status::StatusEffectContainer::new(actor_id),
            ai_container: crate::battle::AIContainer::new(actor_id, None, None),
            hate: crate::battle::HateContainer::new(actor_id),
            battle_temp: crate::battle::BattleTemp::default(),
            battle_save: crate::battle::BattleSave::default(),
            class_levels_page: None,
            event_session: crate::event::EventSession::default(),
            quest_journal: crate::actor::quest::QuestJournal::default(),
            quest_offers: Default::default(),
            quest_offers_level: None,
            quest_offers_stale: false,
            quest_offers_story: Default::default(),
            quest_offers_refused: Default::default(),
            quest_offer_last_shown: Default::default(),
            food: Vec::new(),
            status_mods: Default::default(),
            speed_sent: 1.0,
            knockback_speed_until_ms: 0,
            keep_attack_until_ms: 0,
            jump_air_until_ms: 0,
            combo_next: [0, 0],
            traits: Vec::new(),
            trait_mods: Vec::new(),
            gear_mods: Vec::new(),
            equipped_by_slot: std::collections::HashMap::new(),
            food_mods: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Player — owned by a logged-in human session.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct PlayerState {
    pub current_event_owner: u32,
    pub current_event_name: String,
    pub current_event_type: u8,

    pub destination_zone: u32,
    pub destination_spawn_type: u16,

    pub current_title: u32,
    pub play_time: u32,
    pub last_play_time_update: u32,

    pub is_gm: bool,
    pub is_zone_changing: bool,

    pub gc_current: u8,
    pub gc_rank_limsa: u8,
    pub gc_rank_gridania: u8,
    pub gc_rank_uldah: u8,

    pub has_chocobo: bool,
    pub has_goobbue: bool,
    pub chocobo_name: String,
    pub mount_state: u8,
    pub chocobo_appearance: u8,
    pub rental_expire_time: u32,
    pub rental_min_left: u8,

    pub achievement_points: u32,
    pub homepoint: u32,
    pub homepoint_inn: u8,
    pub current_ls_plate: u32,
    pub repair_type: u8,
    pub sent_retainer_spawn: bool,
    pub rest_bonus_exp_rate: i32,
    /// Max class level across all jobs; refreshed when the DB save loads or
    /// a level changes. Mirrors the C# `GetHighestLevel()` scan result.
    pub highest_level_cache: i32,
}

#[derive(Debug, Clone, Default)]
pub struct Player {
    pub character: Character,
    pub player: PlayerState,
    pub helpers: player::PlayerHelperState,
    /// Every item bag the player owns. Keyed by the `PKG_*` code so lookups
    /// match `Player.GetItemPackage(code)` from C#. Populated on login by
    /// `Database::load_player_character` + the game loop.
    pub item_packages: std::collections::HashMap<u16, crate::inventory::ItemPackage>,
    /// Equipment view (ReferencedItemPackage wrapping the NORMAL bag).
    pub equipment: Option<crate::inventory::ReferencedItemPackage>,
}

impl Player {
    pub fn new(actor_id: u32) -> Self {
        let mut me = Self {
            character: Character::new(actor_id),
            player: PlayerState {
                is_zone_changing: true,
                ..Default::default()
            },
            helpers: player::PlayerHelperState::default(),
            item_packages: std::collections::HashMap::new(),
            equipment: None,
        };
        me.install_default_packages();
        me
    }

    fn install_default_packages(&mut self) {
        use crate::inventory::{
            ItemPackage, PKG_BAZAAR, PKG_CURRENCY_CRYSTALS, PKG_EQUIPMENT, PKG_KEYITEMS, PKG_LOOT,
            PKG_MELDREQUEST, PKG_NORMAL, PKG_TRADE, ReferencedItemPackage, default_capacity,
        };
        let aid = self.character.base.actor_id;
        for code in [
            PKG_NORMAL,
            PKG_LOOT,
            PKG_MELDREQUEST,
            PKG_BAZAAR,
            PKG_CURRENCY_CRYSTALS,
            PKG_KEYITEMS,
            PKG_TRADE,
        ] {
            self.item_packages
                .insert(code, ItemPackage::new(aid, default_capacity(code), code));
        }
        self.equipment = Some(ReferencedItemPackage::new(
            aid,
            default_capacity(PKG_EQUIPMENT),
            PKG_EQUIPMENT,
        ));
    }

    /// Convenience: short-hand for `player.item_packages.get(&code)`.
    pub fn get_item_package(&self, code: u16) -> Option<&crate::inventory::ItemPackage> {
        self.item_packages.get(&code)
    }

    pub fn get_item_package_mut(
        &mut self,
        code: u16,
    ) -> Option<&mut crate::inventory::ItemPackage> {
        self.item_packages.get_mut(&code)
    }
}

// ---------------------------------------------------------------------------
// NPC variants. `Npc` is a decorative/talking NPC; `BattleNpc` has AI.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Npc {
    pub character: Character,
    pub actor_class_id: u32,
}

impl Npc {
    pub fn new(actor_id: u32, actor_class_id: u32) -> Self {
        Self {
            character: Character::new(actor_id),
            actor_class_id,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct BattleNpc {
    pub character: Character,
    pub actor_class_id: u32,
    pub spawn_type: u8,
    pub level: u8,
    pub respawn_time: u32,
    pub despawn_time: u32,
    /// Behaviour controller id; wired up to the AI controller in the full
    /// port. Phase 4 leaves this as an opaque identifier.
    pub controller_id: u32,
}

impl BattleNpc {
    pub fn new(actor_id: u32, actor_class_id: u32) -> Self {
        Self {
            character: Character::new(actor_id),
            actor_class_id,
            ..Default::default()
        }
    }
}

/// Canonical list of static world/command/debug/event actors, corresponding
/// to StaticActors.cs. These are spawned once per zone server and assigned
/// fixed actor ids.
pub mod r#static {
    pub const WORLD_MANAGER_ACTOR_ID: u32 = 0x4000_0001;
    pub const DEBUG_ACTOR_ID: u32 = 0x4000_0002;
    pub const LOG_MANAGER_ACTOR_ID: u32 = 0x4000_0003;
    pub const CHAT_MANAGER_ACTOR_ID: u32 = 0x4000_0004;
    pub const ITEM_PACKAGE_ACTOR_ID: u32 = 0x4000_0005;
    pub const SCHEDULER_ACTOR_ID: u32 = 0x4000_0006;
    pub const DIRECTOR_ACTOR_ID: u32 = 0x4000_0007;
    pub const PARTY_ACTOR_ID: u32 = 0x4000_0008;
    pub const LAYOUT_ACTOR_ID: u32 = 0x4000_0009;
    pub const EVENT_ACTOR_ID: u32 = 0x4000_000A;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hpp_math_is_clamped() {
        let mut state = CharaState {
            hp: 50,
            max_hp: 100,
            ..Default::default()
        };
        assert_eq!(state.hpp(), 50);
        state.hp = 200;
        assert_eq!(state.hpp(), 100);
        state.hp = -10;
        assert_eq!(state.hpp(), 0);
    }

    #[test]
    fn npc_marker_shows_a_story_offer_over_a_story_quests_follow_line() {
        use crate::actor::quest::{Quest, QuestEnpc, quest_actor_id};
        const AUBREY: u32 = 1_500_198;
        let mut c = Character::new(1);
        // Gcu105 at SEQ_000 leaves Aubrey with no flag (#725).
        let mut gcu105 = Quest::new(quest_actor_id(111_831), "gcu105");
        let follow = QuestEnpc::new(AUBREY, 0, true, true, false, false);
        gcu105.state.add_enpc(follow);
        c.quest_journal.add(gcu105);
        assert_eq!(c.npc_marker(AUBREY), Some(follow));
        // Gcu702 on offer there goes ahead of it.
        let offer = QuestEnpc::new(AUBREY, 2, true, true, false, false);
        c.quest_offers.insert(AUBREY, (111_834, offer));
        c.quest_offers_story.insert(111_834);
        assert_eq!(c.npc_marker(AUBREY), Some(offer));
        // A side offer doesn't.
        c.quest_offers_story.clear();
        assert_eq!(c.npc_marker(AUBREY), Some(follow));
    }

    #[test]
    fn set_position_preserves_old_values() {
        let mut actor = BaseActor::new(1);
        actor.position_x = 10.0;
        actor.set_position(Vector3::new(20.0, 0.0, 0.0), 0.5);
        assert_eq!(actor.old_position_x, 10.0);
        assert_eq!(actor.position_x, 20.0);
    }
}
