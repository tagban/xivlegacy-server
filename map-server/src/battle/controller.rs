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

//! AI / input controllers. Ported from
//! `Actors/Chara/Ai/Controllers/Controller.cs` + `PlayerController.cs`
//! + `BattleNpcController.cs` + `PetController.cs` + `AllyController.cs`.
//!
//! The C# hierarchy has one abstract base and four concrete subclasses
//! that override `Update`, `Engage`, `Cast`, `Ability`, etc. In Rust we
//! fold that into a single `Controller` struct tagged by `ControllerKind`,
//! with the kind-specific AI state carried on `owner_state`.
//!
//! `tick` returns a `ControllerDecision` that the `AIContainer` acts on;
//! the controller itself is pure bookkeeping — it never mutates the owner
//! directly, never sends packets, never rolls random numbers.

#![allow(dead_code)]

use common::Vector3;

use super::command::BattleCommand;
use super::target_find::{ActorArena, ActorView};

/// Who's driving this controller.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ControllerKind {
    #[default]
    Player,
    BattleNpc,
    Ally,
    Pet,
}

/// Aggro detection bitfield. Matches the C# `DetectionType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DetectionType(pub u32);

impl DetectionType {
    // Bit layout MUST match the canonical Meteor C# `DetectionType` enum
    // (`Map Server/Actors/Chara/Npc/BattleNpc.cs:39`) byte-for-byte —
    // it's the wire encoding for `server_battlenpc_genus.detection` and
    // crosses through `BattleNpcSpawn.detection: u32` from the DB into
    // the controller's tick path. Off-by-one bits silently mis-read
    // aggro rules in the genus table.
    pub const NONE: Self = Self(0x00);
    pub const SIGHT: Self = Self(0x01);
    pub const SCENT: Self = Self(0x02);
    pub const SOUND: Self = Self(0x04);
    pub const LOW_HP: Self = Self(0x08);
    pub const IGNORE_LEVEL_DIFFERENCE: Self = Self(0x10);
    pub const MAGIC: Self = Self(0x20);

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

impl std::ops::BitOr for DetectionType {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// Shared fields carried by every controller kind.
#[derive(Debug, Clone)]
pub struct Controller {
    pub owner_actor_id: u32,
    pub kind: ControllerKind,
    pub last_update_ms: u64,
    pub last_combat_tick_ms: u64,
    pub can_update: bool,
    pub auto_attack_enabled: bool,
    pub casting_enabled: bool,
    pub weapon_skill_enabled: bool,

    /// BattleNpc-only fields (zero for players).
    pub battle: BattleNpcControllerState,

    /// Pet-only: master actor id. 0 = no master.
    pub pet_master_actor_id: u32,
}

/// State specific to BattleNpcController / AllyController.
#[derive(Debug, Clone, Default)]
pub struct BattleNpcControllerState {
    pub detection_type: DetectionType,
    /// Pool `linkType` (#795): 0 = fights alone; otherwise an idle
    /// monster joins a nearby one of the same link group that is
    /// fighting a player or ally ([`MOB_LINK_RANGE`]).
    pub link_type: u32,
    pub sight_range: f32,
    pub sound_range: f32,
    pub level: i16,
    pub neutral: bool,
    pub is_moving_to_spawn: bool,
    pub spawn_position: Vector3,
    pub roam_delay_seconds: u32,
    pub last_action_time_ms: u64,
    pub last_spell_cast_time_ms: u64,
    pub last_skill_time_ms: u64,
    pub deaggro_time_ms: u64,
    pub neutral_time_ms: u64,
    pub wait_time_ms: u64,
    pub battle_start_time_ms: u64,
    pub first_spell: bool,
    pub last_roam_update_ms: u64,
    /// Content-group member ids, populated by AllyController before each
    /// `tick`. Empty for plain BattleNpcs.
    pub content_group_ids: Vec<u32>,
    /// Caster archetype (#28 S2.1) — pool `currentJob` ∈ {22 THM, 23 CNJ}.
    /// Casters stand back at `standback_range` instead of closing to
    /// melee, and the spawner disables their auto-attack.
    pub is_caster: bool,
    /// Stand-off ring for casters. 15.0 keeps Papalymo inside thunder's
    /// 20 y range with margin (LSB default standback is 20; tuned down
    /// for the SEQ_005 arena). LSB: mob_controller.cpp::CanMoveForward
    /// (STANDBACK shape re-derived, GPL-3 — no verbatim copy).
    pub standback_range: f32,
    /// Earliest `now_ms` the next `Cast` decision may fire. Re-armed by
    /// `AIContainer::apply_decision` to `now + cast_time + recast_time`
    /// after a successful `internal_cast`.
    pub next_cast_ms: u64,
    /// Pre-resolved spell for the caster loop (#28 S2.4). Resolved from
    /// `catalogs.battle_commands` at spawn time (the sync decision path
    /// has no catalog access) — same gamedata→battle conversion the
    /// plan routes through `apply_decision`.
    pub spell: Option<BattleCommand>,
    /// TP moves this monster may use: its pool's skill list filtered to
    /// its level at spawn (`Catalogs::monster_commands`).
    pub skills: Vec<BattleCommand>,
    /// A move the `usemove` GM command (or a script's `UseMonsterMove`)
    /// queued: used once on the next combat tick whatever the TP, gap or
    /// reach. The container clears it when the move readies (not when it is
    /// picked), so a move or cast already in flight delays it rather than
    /// dropping it.
    pub forced_skill: Option<BattleCommand>,
    /// The forced move wasn't on `skills`: it went on only to be used, and
    /// comes off again once it readies, so the monster doesn't keep it.
    pub forced_added: bool,
    /// Spells from the pool's spell list, same level filter. A caster
    /// picks one per cast; empty keeps the single `spell`.
    pub spells: Vec<BattleCommand>,
    /// Earliest `now_ms` the next TP move may start.
    pub next_skill_ms: u64,
    /// xorshift state for move and spell picks; seeded from the actor id
    /// on first use so each monster rolls its own sequence.
    pub rng: u64,
    /// A healer ally's cure (the opening fights' Papalymo, Y'shtola and
    /// Niellefresne): cast on the player, a fellow ally or itself when
    /// HP falls below [`ALLY_HEAL_BELOW_HPP`]. Resolved at spawn
    /// (`runtime::bnpc_spawn`); the ticker's ally support pass reads it.
    pub heal_spell: Option<BattleCommand>,
    /// Earliest `now_ms` the next cure may start ([`ALLY_HEAL_GAP_MS`]
    /// after the last one began).
    pub next_heal_ms: u64,
    /// An ally's role (#334, `battle::ally_ai`): tank, healer, damage or
    /// escort charge. Set at spawn; `Damage` for monsters.
    pub ally_role: super::ally_ai::AllyRole,
    /// A tank ally's enmity move (Flash, Provoke, Taunt), used by the
    /// ticker's ally support pass on foes that are on the player.
    pub enmity_move: Option<BattleCommand>,
    /// Earliest `now_ms` the enmity move may be used again (its recast).
    pub next_enmity_ms: u64,
    /// A healer ally's buffs (Protect, Stoneskin) by level.
    pub buff_spells: Vec<BattleCommand>,
    /// Earliest `now_ms` the next buff may start ([`ALLY_BUFF_GAP_MS`]).
    pub next_buff_ms: u64,
    /// A healer ally's Raise, from level 18.
    pub raise_spell: Option<BattleCommand>,
    /// Earliest `now_ms` the next raise may start ([`ALLY_RAISE_GAP_MS`]).
    pub next_raise_ms: u64,
}

impl Controller {
    pub fn new(kind: ControllerKind, owner_actor_id: u32) -> Self {
        Self {
            owner_actor_id,
            kind,
            last_update_ms: 0,
            last_combat_tick_ms: 0,
            can_update: true,
            auto_attack_enabled: true,
            casting_enabled: true,
            weapon_skill_enabled: true,
            battle: BattleNpcControllerState {
                first_spell: true,
                sight_range: 20.0,
                sound_range: 10.0,
                roam_delay_seconds: 5,
                standback_range: 15.0,
                ..Default::default()
            },
            pet_master_actor_id: 0,
        }
    }

    pub fn is_auto_attack_enabled(&self) -> bool {
        self.auto_attack_enabled
    }
    pub fn set_auto_attack_enabled(&mut self, v: bool) {
        self.auto_attack_enabled = v;
    }
    pub fn is_casting_enabled(&self) -> bool {
        self.casting_enabled
    }
    pub fn set_casting_enabled(&mut self, v: bool) {
        self.casting_enabled = v;
    }
    pub fn is_weapon_skill_enabled(&self) -> bool {
        self.weapon_skill_enabled
    }
    pub fn set_weapon_skill_enabled(&mut self, v: bool) {
        self.weapon_skill_enabled = v;
    }
}

/// A view of the owner for controller queries. Tied to `ActorView` but
/// adds the engagement state.
#[derive(Debug, Clone, Copy)]
pub struct ControllerOwnerView {
    pub actor: ActorView,
    pub is_engaged: bool,
    pub is_spawned: bool,
    pub is_following_path: bool,
    pub at_path_end: bool,
    pub most_hated_actor_id: Option<u32>,
    pub current_target_actor_id: Option<u32>,
    pub has_prevent_movement: bool,
    /// Asleep, stunned or petrified: no auto-attack swings.
    pub has_prevent_attack: bool,
    /// Every active status's flags OR'd together (`StatusEffectFlags`
    /// bits): Silence's PREVENT_SPELL stops a cast in progress.
    pub status_flags: u32,
    pub max_hp: i16,
    pub current_hp: i16,
    /// Current target's HPP 0..100, or None if no target.
    pub target_hpp: Option<u8>,
    /// Does the target have a visible Stealth mod > 0.
    pub target_has_stealth: bool,
    /// Within the leash of its spawn point (`LEASH_DISTANCE`); always
    /// true for an actor with no spawn point.
    pub is_close_to_spawn: bool,
    /// Where the actor spawned, if it has a spawn point: a monster that
    /// leaves combat walks back here.
    pub spawn_position: Option<Vector3>,
    /// Does the current target belong to a hate entry whose owner hates it back?
    pub target_is_locked: bool,
    /// Milliseconds between auto-attack swings for the owner. Read from
    /// `Character::get_attack_delay_ms`; defaults to 2500 ms when no weapon
    /// delay is set.
    pub attack_delay_ms: u32,
    /// Auto-attack reach in yalms. Read from `Character::get_attack_range`
    /// (default 3.0). Drives both the melee stop ring (#28 S2.2) and the
    /// swing range gate (#28 S2.3).
    pub attack_range: f32,
    /// The owner's own body radius (`battle::body_size`, 0 for players).
    pub body_radius: f32,
    /// Body radius of `current_target_actor_id` (0 when none). In 1.0
    /// reach ran edge to edge (#506), so a melee swing lands when the gap
    /// between the two bodies is within `attack_range`.
    pub target_body_radius: f32,
    /// Current TP (0..3000). A monster readies a TP move at 1000.
    pub tp: u16,
}

/// What the controller wants the AIContainer to do this tick. Emitted by
/// `tick()`.
#[derive(Debug, Clone, PartialEq)]
pub enum ControllerDecision {
    /// No action needed — idle tick.
    Idle,
    /// Start combat with the given target.
    Engage { target_actor_id: u32 },
    /// Drop aggro + path back to spawn.
    Disengage,
    /// Walk toward this position (used for both combat pursuit + roaming).
    /// In combat the position is the stop-ring point on the owner→target
    /// line, never the target itself — the ticker's step integrator can
    /// walk all the way to it without overshooting.
    MoveTo { position: Vector3 },
    /// Stop pathing and face this position (the current target).
    FaceTarget { position: Vector3 },
    /// Start roaming — path to a random point near spawn.
    Roam,
    /// Caster loop (#28 S2.4) — begin casting the pre-resolved
    /// `battle.spell` at the target. The AIContainer's Cast arm runs
    /// `internal_cast` + re-arms `battle.next_cast_ms`.
    Cast { target_actor_id: u32 },
    /// Use TP move `battle.skills[skill_index]` on `target_actor_id`
    /// (the monster itself for a move centered on it).
    UseSkill {
        target_actor_id: u32,
        skill_index: usize,
    },
    /// Change the locked target, no engage.
    ChangeTarget { target_actor_id: Option<u32> },
    /// Fire a Lua combat-tick hook. The container dispatches by name.
    LuaCombatTick { target_actor_id: Option<u32> },
}

// ---------------------------------------------------------------------------
// Main tick dispatch.
// ---------------------------------------------------------------------------

/// 3-second combat-tick cadence, matching the C# `DoCombatTick` guard.
pub const COMBAT_TICK_INTERVAL_MS: u64 = 3_000;
/// Default roaming delay when the mob mod isn't set.
pub const DEFAULT_ROAM_DELAY_MS: u64 = 5_000;
/// How far (yalms, ground plane) a monster follows a fight away from its
/// spawn point before it gives up and walks home.
pub const LEASH_DISTANCE: f32 = 50.0;
/// Aggro scan radius.
pub const AGGRO_SCAN_RADIUS: f32 = 50.0;
/// How many levels above a monster a target can be before the monster
/// stops noticing it (unless `IgnoreLevelDifference` is set).
pub const AGGRO_LEVEL_CAP: i16 = 10;
/// TP a monster needs before it readies a TP move.
pub const MONSTER_SKILL_TP: u16 = 1000;

/// A bomb only Self-destructs once it is down to this share of its HP
/// (percent). Until then it uses its other moves (#769).
pub const SELF_DESTRUCT_HPP: i32 = 25;

/// Whether a monster at `hp` of `max_hp` may pick this move on its own:
/// Self-destruct is a last resort for a hurt bomb, every other move is
/// open at any HP. A move a GM forces (`!usemove`) skips this.
pub(crate) fn move_open_at_hp(command: &BattleCommand, hp: i16, max_hp: i16) -> bool {
    if !crate::runtime::dispatcher::self_destructs(command) {
        return true;
    }
    max_hp > 0 && i32::from(hp) * 100 <= i32::from(max_hp) * SELF_DESTRUCT_HPP
}
/// How far past its stop ring a target may stand before a melee
/// monster steps after it (yalms).
pub const CHASE_SLACK: f32 = 0.1;
/// Least time between two TP moves from one monster. Retail 1.23b
/// captures (#835): 8 level 30 leve monsters used about 12 moves in 65
/// swings, roughly one per 5 swings, mostly at 1,600-2,800 TP. 20 s is
/// about 5 swings at the usual 4.2 s delay, and with 300 TP a swing the
/// monster holds about that much TP when the gap ends.
pub const MONSTER_SKILL_GAP_MS: u64 = 20_000;
/// A healer ally cures someone whose HP is below this percentage.
pub const ALLY_HEAL_BELOW_HPP: u8 = 60;
/// Least time between two cures from one healer ally.
pub const ALLY_HEAL_GAP_MS: u64 = 10_000;
/// Cure, the level-1 CNJ spell healer allies cast
/// (`server_battle_commands` 27346).
pub const ALLY_HEAL_SPELL_ID: u16 = 27346;

pub use super::ally_ai::ally_is_healer;
/// Least time between two buffs from one healer ally.
pub const ALLY_BUFF_GAP_MS: u64 = 6_000;
/// Least time between two enmity moves from one tank ally. Like a
/// monster's TP moves ([`MONSTER_SKILL_GAP_MS`]), an NPC helper runs on
/// its own clock: the move's player recast (Provoke's 30 s) is the cap,
/// this the usual gap, so one tank can keep a pack off the player.
pub const ALLY_ENMITY_GAP_MS: u64 = 6_000;
/// How far an idle ally looks for a foe fighting its side.
pub const ALLY_ASSIST_RANGE: f32 = 30.0;
/// Least time between two raises from one healer ally (Raise's own
/// 300 s recast is for players; a duty would be over by then).
pub const ALLY_RAISE_GAP_MS: u64 = 30_000;

/// Someone a healer ally might cure, as the ticker sees them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HealCandidate {
    pub actor_id: u32,
    pub hp: i16,
    pub max_hp: i16,
    /// Ground-plane distance from the healer.
    pub distance: f32,
}

/// Who a healer ally cures: the alive candidate in `range` with the
/// lowest HP percentage below [`ALLY_HEAL_BELOW_HPP`], if any.
pub fn pick_heal_target(candidates: &[HealCandidate], range: f32) -> Option<u32> {
    candidates
        .iter()
        .filter(|c| c.hp > 0 && c.max_hp > 0 && c.distance <= range)
        .map(|c| (c.actor_id, i32::from(c.hp) * 100 / i32::from(c.max_hp)))
        .filter(|(_, hpp)| *hpp < i32::from(ALLY_HEAL_BELOW_HPP))
        .min_by_key(|(id, hpp)| (*hpp, *id))
        .map(|(id, _)| id)
}

/// How near (yalms, flat distance) a linked monster must be to one of
/// its group that is fighting before it joins (#795).
pub const MOB_LINK_RANGE: f32 = 12.0;

/// Maximum detection distance regardless of detection type.
pub const MAX_DETECT_DISTANCE: f32 = 20.0;
/// Max vertical gap for detection.
pub const MAX_DETECT_Y_DIFF: f32 = 8.0;

impl Controller {
    /// Main update entry point. Returns a decision for the AIContainer to
    /// act on. The controller caches `last_update_ms` + `last_combat_tick_ms`
    /// so repeated same-ms calls don't re-fire Lua hooks.
    pub fn tick(
        &mut self,
        now_ms: u64,
        owner: ControllerOwnerView,
        arena: &dyn ActorArena,
    ) -> ControllerDecision {
        if !self.can_update {
            return ControllerDecision::Idle;
        }
        self.last_update_ms = now_ms;

        match self.kind {
            ControllerKind::Player => ControllerDecision::Idle,
            ControllerKind::Pet => ControllerDecision::Idle,
            ControllerKind::BattleNpc | ControllerKind::Ally => {
                self.tick_battle_npc(now_ms, owner, arena)
            }
        }
    }

    fn tick_battle_npc(
        &mut self,
        now_ms: u64,
        owner: ControllerOwnerView,
        arena: &dyn ActorArena,
    ) -> ControllerDecision {
        if !owner.actor.is_alive {
            return ControllerDecision::Idle;
        }
        // Asleep, stunned or petrified: no moves, casts or new engages
        // until the status wears off (Bind alone only stops movement).
        if owner.has_prevent_attack && owner.has_prevent_movement {
            return ControllerDecision::Idle;
        }

        // Engaged → combat tick. Not engaged → retaliate, try aggro, else roam.
        if owner.is_engaged {
            self.do_combat_tick(now_ms, owner, arena)
        } else if let Some(hated) = owner.most_hated_actor_id {
            // Retaliate. A mob that has accumulated hate (because it took
            // damage — `resolve_auto_attack` calls `update_hate` on the
            // defender) engages its attacker even when it would not have
            // aggroed via sight/sound/scent, and even when it is `neutral`.
            // C#: a struck BattleNpc enters combat on its first hate entry.
            // This is what makes the tutorial wolves (and any struck mob)
            // fight back; without it a neutral / out-of-detection mob would
            // soak hits without ever swinging.
            ControllerDecision::Engage {
                target_actor_id: hated,
            }
        } else if let Some(target_id) = self.try_aggro(now_ms, owner, arena) {
            ControllerDecision::Engage {
                target_actor_id: target_id,
            }
        } else if self.battle.is_moving_to_spawn || self.battle.roam_delay_seconds > 0 {
            self.do_roam_tick(now_ms, owner)
        } else {
            ControllerDecision::Idle
        }
    }

    /// Port of `TryAggro` + `CanAggroTarget` + `CanDetectTarget`.
    fn try_aggro(
        &mut self,
        now_ms: u64,
        owner: ControllerOwnerView,
        arena: &dyn ActorArena,
    ) -> Option<u32> {
        if now_ms < self.battle.neutral_time_ms || self.battle.is_moving_to_spawn {
            return None;
        }
        if self.battle.neutral {
            return None;
        }
        // For AllyController: restrict to content group members.
        let is_ally = self.kind == ControllerKind::Ally;
        for candidate in arena.actors_around(owner.actor.actor_id, AGGRO_SCAN_RADIUS) {
            if candidate.actor_id == owner.actor.actor_id {
                continue;
            }
            if candidate.allegiance == owner.actor.allegiance {
                continue;
            }
            // Townsfolk and other event NPCs are no one's quarry: a monster
            // that spawns among them (an Atomos camp's voidsent, a GM event)
            // would otherwise cut them down.
            if candidate.is_static {
                continue;
            }
            if !candidate.is_alive {
                continue;
            }
            // Monster Mode's Gestation: monsters leave a transformed
            // player alone until attacked (retaliation still works).
            if candidate.is_player
                && crate::runtime::monster_mode::ignored_by_monsters(candidate.actor_id)
            {
                continue;
            }
            if is_ally && !self.battle.content_group_ids.contains(&candidate.actor_id) {
                // Allies only aggro into content group fights.
                continue;
            }
            if !self.can_aggro(owner, candidate) {
                continue;
            }
            if !self.can_detect(owner, candidate) {
                continue;
            }
            return Some(candidate.actor_id);
        }
        None
    }

    fn can_aggro(&self, owner: ControllerOwnerView, target: ActorView) -> bool {
        if self.battle.neutral || self.battle.detection_type == DetectionType::NONE {
            return false;
        }
        if !target.is_alive {
            return false;
        }
        // Level gap, unless IgnoreLevelDifference is set: a monster leaves
        // alone a target more than AGGRO_LEVEL_CAP levels above it. A
        // stronger monster still notices weaker players. Skipped when the
        // target's level isn't known (0).
        if !self
            .battle
            .detection_type
            .contains(DetectionType::IGNORE_LEVEL_DIFFERENCE)
        {
            let target_level = owner_target_level(target);
            if target_level > 0 && target_level - self.battle.level > AGGRO_LEVEL_CAP {
                return false;
            }
        }
        // Only aggro when spawn state is "active".
        owner.is_spawned && !owner.is_engaged
    }

    fn can_detect(&self, owner: ControllerOwnerView, target: ActorView) -> bool {
        let dx = target.position.x - owner.actor.position.x;
        let dz = target.position.z - owner.actor.position.z;
        let dist = (dx * dx + dz * dz).sqrt();
        let y_diff = (target.position.y - owner.actor.position.y).abs();
        if y_diff > MAX_DETECT_Y_DIFF {
            return false;
        }
        if dist > MAX_DETECT_DISTANCE {
            return false;
        }

        let detect_type = self.battle.detection_type;
        let has_stealth = self.target_view_has_stealth(target);
        let is_facing =
            Self::is_facing(owner.actor.position, owner.actor.rotation, target.position);

        if detect_type.contains(DetectionType::SIGHT)
            && !has_stealth
            && is_facing
            && dist <= self.battle.sight_range
        {
            return true;
        }
        if detect_type.contains(DetectionType::SOUND)
            && !has_stealth
            && dist <= self.battle.sound_range
        {
            return true;
        }
        // SCENT is proximity-based like SOUND (no facing requirement). The
        // SEQ_005 tutorial wolves detect by SCENT; without this arm they never
        // aggro. Uses the sound range as the scent radius. (Garlemald-Server #28.)
        if detect_type.contains(DetectionType::SCENT)
            && !has_stealth
            && dist <= self.battle.sound_range
        {
            return true;
        }
        if detect_type.contains(DetectionType::LOW_HP) {
            // We don't know target HPP from ActorView, so reject; callers
            // that want LowHP aggro pre-filter the candidate list.
            return false;
        }
        false
    }

    fn target_view_has_stealth(&self, _target: ActorView) -> bool {
        // The underlying Character carries the Stealth mod, but ActorView
        // is intentionally narrow. Callers that need Stealth-aware
        // detection extend ActorView with a custom arena adapter.
        false
    }

    fn is_facing(origin: Vector3, rotation: f32, target: Vector3) -> bool {
        let dx = target.x - origin.x;
        let dz = target.z - origin.z;
        let angle_to = dx.atan2(dz);
        let diff = (angle_to - rotation).rem_euclid(std::f32::consts::TAU);
        let gap = diff.min(std::f32::consts::TAU - diff);
        gap <= (std::f32::consts::PI / 2.0)
    }

    fn do_combat_tick(
        &mut self,
        now_ms: u64,
        owner: ControllerOwnerView,
        arena: &dyn ActorArena,
    ) -> ControllerDecision {
        // Deaggro when the target is gone or we've roamed too far from spawn.
        if self.should_deaggro(owner) {
            return ControllerDecision::Disengage;
        }

        // Drive hate → retarget focus if needed.
        if owner.most_hated_actor_id != owner.current_target_actor_id {
            return ControllerDecision::ChangeTarget {
                target_actor_id: owner.most_hated_actor_id,
            };
        }

        // Pursuit / cast / facing — decided EVERY tick, not 3 s-gated
        // (#28 S2.2; pmeteor gates Move inside its 3 s combat tick which
        // is why its mobs visibly stutter — copy the geometry, not the
        // cadence). Geometry from pmeteor `BattleNpcController.cs:245-301`
        // + `PathFind.StepTo`; LSB: mob_controller.cpp::Move (shape
        // re-derived, GPL-3 — no verbatim copy).
        if let Some(target_id) = owner.current_target_actor_id
            && let Some(target) = arena.get(target_id)
        {
            let dx = target.position.x - owner.actor.position.x;
            let dz = target.position.z - owner.actor.position.z;
            let center_dist = (dx * dx + dz * dz).sqrt();
            // Reach runs from body edge to body edge (#506): a big
            // monster stops short with its front at the player, not its
            // center, and its moves reach from its edge.
            let dist = crate::battle::body_size::edge_gap(
                center_dist,
                owner.body_radius,
                owner.target_body_radius,
            );

            // TP move: at 1000 TP, a random move from the monster's
            // list that reaches the target. Rides ahead of the cast and
            // movement decisions, like LSB mob_controller.cpp TryTpMove.
            if let Some(d) = self.pick_skill(now_ms, owner, target_id, dist) {
                return d;
            }

            // Caster spell decision rides ahead of movement so an
            // in-range caster never takes a step the tick it casts.
            // LSB: mob_controller.cpp::DoCombatTick (cast before Move).
            if self.battle.is_caster
                && self.casting_enabled
                && now_ms >= self.battle.next_cast_ms
                && let Some(spell_target) = self.pick_spell(owner.actor.actor_id, target_id, dist)
            {
                return ControllerDecision::Cast {
                    target_actor_id: spell_target,
                };
            }

            // Stop ring: melee closes to attack_range - 0.2 (pmeteor
            // constant); casters park at their standback ring.
            let stop = if self.battle.is_caster {
                self.battle.standback_range
            } else {
                owner.attack_range - 0.2
            };
            // A little slack past the ring: a step shorter than float
            // precision never lands, and chasing it every tick left the
            // monster running in place, never facing or swinging.
            if dist > stop + CHASE_SLACK && !owner.has_prevent_movement {
                // Destination = the stop-ring point on the owner→target
                // line, so the step integrator can never overshoot.
                let t = (dist - stop) / center_dist;
                return ControllerDecision::MoveTo {
                    position: Vector3::new(
                        owner.actor.position.x + dx * t,
                        owner.actor.position.y + (target.position.y - owner.actor.position.y) * t,
                        owner.actor.position.z + dz * t,
                    ),
                };
            }

            // In range. Fire the 3 s Lua combat-tick hook when due,
            // otherwise just keep facing the target (rotation only —
            // folded into the ticker's step application).
            if now_ms.saturating_sub(self.last_combat_tick_ms) >= COMBAT_TICK_INTERVAL_MS {
                self.last_combat_tick_ms = now_ms;
                return ControllerDecision::LuaCombatTick {
                    target_actor_id: Some(target_id),
                };
            }
            return ControllerDecision::FaceTarget {
                position: target.position,
            };
        }

        // Target not resolvable in the arena — keep the legacy 3 s Lua
        // hook cadence so scripted AI still ticks.
        if let Some(target_id) = owner.current_target_actor_id
            && now_ms.saturating_sub(self.last_combat_tick_ms) >= COMBAT_TICK_INTERVAL_MS
        {
            self.last_combat_tick_ms = now_ms;
            return ControllerDecision::LuaCombatTick {
                target_actor_id: Some(target_id),
            };
        }
        ControllerDecision::Idle
    }

    fn next_random(&mut self) -> u64 {
        if self.battle.rng == 0 {
            self.battle.rng = u64::from(self.owner_actor_id) | 0x9E37_79B9_0000_0000;
        }
        let mut x = self.battle.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.battle.rng = x;
        x
    }

    /// TP move decision: `UseSkill` when the monster has the TP, its
    /// gap has passed, nothing stops it, and some move reaches.
    fn pick_skill(
        &mut self,
        now_ms: u64,
        owner: ControllerOwnerView,
        target_id: u32,
        dist: f32,
    ) -> Option<ControllerDecision> {
        let owner_id = owner.actor.actor_id;
        // Peek, don't take: the container clears it once the move readies,
        // so a forced move that lands while another move or cast is in
        // flight waits for it instead of being dropped.
        if let Some(cmd) = self.battle.forced_skill.clone() {
            let skill_index = match self.battle.skills.iter().position(|s| s.id == cmd.id) {
                Some(i) => i,
                None => {
                    self.battle.skills.push(cmd);
                    self.battle.forced_added = true;
                    self.battle.skills.len() - 1
                }
            };
            self.battle.next_skill_ms = now_ms + MONSTER_SKILL_GAP_MS;
            return Some(ControllerDecision::UseSkill {
                target_actor_id: command_target(
                    &self.battle.skills[skill_index],
                    owner_id,
                    target_id,
                ),
                skill_index,
            });
        }
        if !self.weapon_skill_enabled
            || self.battle.skills.is_empty()
            || owner.tp < MONSTER_SKILL_TP
            || now_ms < self.battle.next_skill_ms
            || owner.has_prevent_attack
            || crate::status::StatusEffectFlags::from(owner.status_flags)
                .intersects(crate::status::StatusEffectFlags::PREVENT_WEAPON_SKILL)
        {
            return None;
        }
        let reach = owner.attack_range;
        let usable: Vec<usize> = (0..self.battle.skills.len())
            .filter(|&i| command_reaches(&self.battle.skills[i], dist, reach))
            .filter(|&i| move_open_at_hp(&self.battle.skills[i], owner.current_hp, owner.max_hp))
            .collect();
        if usable.is_empty() {
            return None;
        }
        let skill_index = usable[(self.next_random() % usable.len() as u64) as usize];
        self.battle.next_skill_ms = now_ms + MONSTER_SKILL_GAP_MS;
        Some(ControllerDecision::UseSkill {
            target_actor_id: command_target(&self.battle.skills[skill_index], owner_id, target_id),
            skill_index,
        })
    }

    /// Caster spell choice: a random spell from the list that reaches
    /// (stored in `battle.spell` for the Cast arm), else the single
    /// pre-resolved spell. Returns the cast's target.
    fn pick_spell(&mut self, owner_id: u32, target_id: u32, dist: f32) -> Option<u32> {
        if !self.battle.spells.is_empty() {
            let usable: Vec<usize> = (0..self.battle.spells.len())
                .filter(|&i| command_reaches(&self.battle.spells[i], dist, 0.0))
                .collect();
            if !usable.is_empty() {
                let i = usable[(self.next_random() % usable.len() as u64) as usize];
                let spell = self.battle.spells[i].clone();
                let target = command_target(&spell, owner_id, target_id);
                self.battle.spell = Some(spell);
                return Some(target);
            }
        }
        self.battle
            .spell
            .as_ref()
            .filter(|s| dist <= s.range)
            .map(|s| command_target(s, owner_id, target_id))
    }

    fn should_deaggro(&self, owner: ControllerOwnerView) -> bool {
        if owner.most_hated_actor_id.is_none() {
            return true;
        }
        // Allies and duty actors follow the fight; only open-world
        // monsters are leashed to their spawn point.
        !owner.is_close_to_spawn
            && self.kind == ControllerKind::BattleNpc
            && self.battle.content_group_ids.is_empty()
    }

    fn do_roam_tick(&mut self, now_ms: u64, _owner: ControllerOwnerView) -> ControllerDecision {
        if now_ms < self.battle.wait_time_ms {
            return ControllerDecision::Idle;
        }
        self.battle.neutral_time_ms = now_ms + 5_000;
        self.battle.wait_time_ms =
            now_ms + (self.battle.roam_delay_seconds as u64 * 1000).max(DEFAULT_ROAM_DELAY_MS);
        ControllerDecision::Roam
    }
}

/// Who a monster aims `cmd` at: itself for a move or spell centered on
/// or cast on the user (caster-centered AoE, buffs), else its target.
/// Same rule as the battle audit's recipient.
pub fn command_target(cmd: &BattleCommand, owner_id: u32, target_id: u32) -> u32 {
    use crate::battle::target_find::ValidTarget as V;
    let mt = cmd.main_target;
    if mt.intersects(V::SELF_ONLY) || (!mt.intersects(V::ENEMY) && mt.intersects(V::SELF)) {
        owner_id
    } else {
        target_id
    }
}

/// Does `cmd` reach a target `dist` yalms away? A move on the user
/// reaches as far as its area radius; anything else its range (at
/// least the user's swing reach `min_reach`).
pub fn command_reaches(cmd: &BattleCommand, dist: f32, min_reach: f32) -> bool {
    use crate::battle::target_find::ValidTarget as V;
    let mt = cmd.main_target;
    let on_self =
        mt.intersects(V::SELF_ONLY) || (!mt.intersects(V::ENEMY) && mt.intersects(V::SELF));
    if on_self {
        let enemy_area = cmd.valid_target.intersects(V::ENEMY);
        // Buffs on itself always "reach"; areas need the target inside.
        !enemy_area || dist <= cmd.aoe_range.max(min_reach)
    } else {
        dist <= cmd.range.max(min_reach)
    }
}

fn owner_target_level(target: ActorView) -> i16 {
    // The ticker's arena fills `level` in from the live character; 0 when
    // the view came from somewhere that doesn't know it.
    target.level
}

// ---------------------------------------------------------------------------
// Legacy zero-sized wrappers — retained for Phase D naming parity. The
// real struct is `Controller` above; these just tag intent.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct PlayerController;
#[derive(Debug, Clone, Default)]
pub struct BattleNpcController;
#[derive(Debug, Clone, Default)]
pub struct AllyController;
#[derive(Debug, Clone, Default)]
pub struct PetController;

impl PlayerController {
    pub fn new_for(owner_actor_id: u32) -> Controller {
        Controller::new(ControllerKind::Player, owner_actor_id)
    }
}
impl BattleNpcController {
    pub fn new_for(owner_actor_id: u32) -> Controller {
        Controller::new(ControllerKind::BattleNpc, owner_actor_id)
    }
}
impl AllyController {
    pub fn new_for(owner_actor_id: u32) -> Controller {
        Controller::new(ControllerKind::Ally, owner_actor_id)
    }
}
impl PetController {
    pub fn new_for(owner_actor_id: u32) -> Controller {
        Controller::new(ControllerKind::Pet, owner_actor_id)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn view(id: u32, x: f32, z: f32, allegiance: u32, alive: bool) -> ActorView {
        ActorView {
            actor_id: id,
            position: Vector3::new(x, 0.0, z),
            rotation: 0.0,
            is_alive: alive,
            is_static: false,
            allegiance,
            party_id: 0,
            zone_id: 1,
            is_updates_locked: false,
            is_player: allegiance == 1,
            is_battle_npc: allegiance != 1,
            level: 0,
        }
    }

    fn owner_view(
        alive: bool,
        engaged: bool,
        most_hated: Option<u32>,
        current: Option<u32>,
    ) -> ControllerOwnerView {
        ControllerOwnerView {
            actor: view(1, 0.0, 0.0, 2, alive),
            is_engaged: engaged,
            is_spawned: true,
            is_following_path: false,
            at_path_end: true,
            most_hated_actor_id: most_hated,
            current_target_actor_id: current,
            has_prevent_movement: false,
            has_prevent_attack: false,
            status_flags: 0,
            max_hp: 1000,
            current_hp: 1000,
            target_hpp: Some(100),
            target_has_stealth: false,
            is_close_to_spawn: true,
            spawn_position: None,
            target_is_locked: false,
            attack_delay_ms: 2500,
            attack_range: 3.0,
            body_radius: 0.0,
            target_body_radius: 0.0,
            tp: 0,
        }
    }

    fn arena_with(actors: &[ActorView]) -> HashMap<u32, ActorView> {
        actors.iter().map(|a| (a.actor_id, *a)).collect()
    }

    #[test]
    fn healers_are_the_opening_healers_and_conjurers() {
        let healer = "/Chara/Npc/Monster/Fighter/FighterAllyOpeningHealer";
        assert!(ally_is_healer(healer, 22), "Papalymo: THM, healer class");
        assert!(ally_is_healer(healer, 23), "Y'shtola / Niellefresne");
        assert!(ally_is_healer("/Chara/Npc/Monster/Fighter/Fighter", 23));
        assert!(!ally_is_healer(
            "/Chara/Npc/Monster/Fighter/FighterAllyOpeningAttacker",
            2
        ));
        assert!(!ally_is_healer("/Chara/Npc/Monster/Fighter/Fighter", 22));
    }

    #[test]
    fn heal_target_is_the_lowest_hurt_one_in_range() {
        let c = |actor_id, hp, max_hp, distance| HealCandidate {
            actor_id,
            hp,
            max_hp,
            distance,
        };
        // Nobody under 60%: no cure.
        assert_eq!(
            pick_heal_target(&[c(1, 70, 100, 5.0), c(2, 600, 1000, 0.0)], 20.0),
            None
        );
        // The player at 59% is cured.
        assert_eq!(
            pick_heal_target(&[c(1, 59, 100, 5.0), c(2, 900, 1000, 0.0)], 20.0),
            Some(1)
        );
        // The healer itself, lower than the player, comes first.
        assert_eq!(
            pick_heal_target(&[c(1, 50, 100, 5.0), c(2, 300, 1000, 0.0)], 20.0),
            Some(2)
        );
        // Out of range or KO'd: skipped.
        assert_eq!(
            pick_heal_target(&[c(1, 10, 100, 25.0), c(3, 0, 100, 1.0)], 20.0),
            None
        );
    }

    #[test]
    fn player_controller_is_idle_each_tick() {
        let mut c = PlayerController::new_for(1);
        let arena = arena_with(&[view(1, 0.0, 0.0, 1, true)]);
        let out = c.tick(1_000, owner_view(true, false, None, None), &arena);
        assert_eq!(out, ControllerDecision::Idle);
    }

    #[test]
    fn battle_npc_engages_most_hated_target() {
        let mut c = BattleNpcController::new_for(1);
        c.battle.detection_type = DetectionType::SIGHT;
        c.battle.sight_range = 50.0;
        let player = view(10, 3.0, 0.0, 1, true);
        let owner_actor = view(1, 0.0, 0.0, 2, true);
        let arena = arena_with(&[owner_actor, player]);
        let out = c.tick(1_000, owner_view(true, false, None, None), &arena);
        match out {
            ControllerDecision::Engage { target_actor_id } => assert_eq!(target_actor_id, 10),
            other => panic!("unexpected: {:?}", other),
        }
    }

    /// #809: the level-gap rule reads the target's real level. Before,
    /// every target counted as level 1, so no sight/sound monster above
    /// level 11 ever noticed anyone (the Darkhold escorts at 52).
    #[test]
    fn aggro_level_gap_uses_the_target_level() {
        let engages = |mob_level: i16, player_level: i16| {
            let mut c = BattleNpcController::new_for(1);
            c.battle.detection_type = DetectionType::SIGHT;
            c.battle.sight_range = 20.0;
            c.battle.level = mob_level;
            let mut player = view(10, 0.0, 3.0, 1, true);
            player.level = player_level;
            let arena = arena_with(&[view(1, 0.0, 0.0, 2, true), player]);
            matches!(
                c.tick(1_000, owner_view(true, false, None, None), &arena),
                ControllerDecision::Engage {
                    target_actor_id: 10
                }
            )
        };
        assert!(
            engages(52, 50),
            "a level 52 escort notices a level 50 player"
        );
        assert!(
            engages(52, 1),
            "a stronger monster still notices a weak player"
        );
        assert!(engages(40, 50), "10 levels above is still noticed");
        assert!(
            !engages(20, 50),
            "a monster far below the player leaves it alone"
        );
        assert!(engages(20, 0), "an unknown level skips the rule");
    }

    #[test]
    fn battle_npc_never_aggroes_townsfolk() {
        let mut c = BattleNpcController::new_for(1);
        c.battle.detection_type = DetectionType::SOUND | DetectionType::IGNORE_LEVEL_DIFFERENCE;
        c.battle.sound_range = 50.0;
        let mut townsperson = view(10, 2.0, 0.0, 0, true);
        townsperson.is_static = true;
        townsperson.is_battle_npc = false;
        let owner_actor = view(1, 0.0, 0.0, 2, true);
        let arena = arena_with(&[owner_actor, townsperson]);
        let out = c.tick(1_000, owner_view(true, false, None, None), &arena);
        assert!(
            !matches!(out, ControllerDecision::Engage { .. }),
            "townsfolk are left alone: {out:?}"
        );
        // a player beside them is fair game
        let mut c = BattleNpcController::new_for(1);
        c.battle.detection_type = DetectionType::SOUND | DetectionType::IGNORE_LEVEL_DIFFERENCE;
        c.battle.sound_range = 50.0;
        let player = view(11, 4.0, 0.0, 1, true);
        let arena = arena_with(&[owner_actor, townsperson, player]);
        match c.tick(1_000, owner_view(true, false, None, None), &arena) {
            ControllerDecision::Engage { target_actor_id } => assert_eq!(target_actor_id, 11),
            other => panic!("unexpected: {:?}", other),
        }
    }

    #[test]
    fn battle_npc_retaliates_on_hate_when_not_engaged() {
        // A neutral mob with NONE detection still fights back once it has
        // taken damage (a hate entry exists) even though `try_aggro` would
        // never fire for it.
        let mut c = BattleNpcController::new_for(1);
        c.battle.neutral = true;
        c.battle.detection_type = DetectionType::NONE;
        let arena = arena_with(&[view(1, 0.0, 0.0, 2, true)]);
        let out = c.tick(
            1_000,
            owner_view(true, /* engaged */ false, Some(10), None),
            &arena,
        );
        match out {
            ControllerDecision::Engage { target_actor_id } => assert_eq!(target_actor_id, 10),
            other => panic!("unexpected: {:?}", other),
        }
    }

    #[test]
    fn battle_npc_retargets_on_hate_change() {
        let mut c = BattleNpcController::new_for(1);
        let arena = arena_with(&[view(1, 0.0, 0.0, 2, true)]);
        let out = c.tick(
            1_000,
            owner_view(true, /* engaged */ true, Some(20), Some(10)),
            &arena,
        );
        assert_eq!(
            out,
            ControllerDecision::ChangeTarget {
                target_actor_id: Some(20)
            }
        );
    }

    #[test]
    fn battle_npc_disengages_on_no_hate() {
        let mut c = BattleNpcController::new_for(1);
        let arena = arena_with(&[view(1, 0.0, 0.0, 2, true)]);
        let out = c.tick(1_000, owner_view(true, true, None, Some(10)), &arena);
        assert_eq!(out, ControllerDecision::Disengage);
    }

    #[test]
    fn battle_npc_disengages_if_roamed_too_far() {
        let mut c = BattleNpcController::new_for(1);
        let arena = arena_with(&[view(1, 0.0, 0.0, 2, true)]);
        let mut v = owner_view(true, true, Some(20), Some(20));
        v.is_close_to_spawn = false;
        let out = c.tick(1_000, v, &arena);
        assert_eq!(out, ControllerDecision::Disengage);
    }

    #[test]
    fn pet_controller_is_idle() {
        let mut c = PetController::new_for(1);
        let arena = arena_with(&[view(1, 0.0, 0.0, 2, true)]);
        let out = c.tick(1_000, owner_view(true, false, None, None), &arena);
        assert_eq!(out, ControllerDecision::Idle);
    }

    /// #28 S2.2 — engaged melee pursues to the stop ring: the MoveTo
    /// destination is the `attack_range - 0.2` point on the owner→target
    /// line, decided every tick (not 3 s-gated).
    #[test]
    fn s2_2_engaged_melee_pursues_to_stop_ring() {
        let mut c = BattleNpcController::new_for(1);
        let arena = arena_with(&[view(1, 0.0, 0.0, 2, true), view(10, 9.0, 0.0, 1, true)]);
        let v = owner_view(true, true, Some(10), Some(10));
        // First tick (well inside the 3 s window) must already move.
        let out = c.tick(100, v, &arena);
        match out {
            ControllerDecision::MoveTo { position } => {
                // Ring at attack_range 3.0 - 0.2 = 2.8 from the target →
                // destination 9.0 - 2.8 = 6.2 along the line.
                assert!((position.x - 6.2).abs() < 1e-3, "got x={}", position.x);
                assert!(position.z.abs() < 1e-3);
            }
            other => panic!("expected MoveTo, got {other:?}"),
        }
        // Second tick 100 ms later: still moving (per-tick decision).
        assert!(matches!(
            c.tick(200, v, &arena),
            ControllerDecision::MoveTo { .. }
        ));
    }

    /// #506: a big monster stops with its edge, not its center, at the
    /// ring: a Goobbue (1.5 yalm body) chasing a player 9 yalms off stops
    /// 2.8 + 1.5 = 4.3 from the player's center.
    #[test]
    fn big_monster_stop_ring_counts_its_body() {
        let mut c = BattleNpcController::new_for(1);
        let arena = arena_with(&[view(1, 0.0, 0.0, 2, true), view(10, 9.0, 0.0, 1, true)]);
        let mut v = owner_view(true, true, Some(10), Some(10));
        v.body_radius = 1.5;
        match c.tick(100, v, &arena) {
            ControllerDecision::MoveTo { position } => {
                assert!((position.x - 4.7).abs() < 1e-3, "got x={}", position.x);
            }
            other => panic!("expected MoveTo, got {other:?}"),
        }
        // Already at 4.0 from the player: in reach, no step.
        let arena = arena_with(&[view(1, 0.0, 0.0, 2, true), view(10, 4.0, 0.0, 1, true)]);
        assert!(matches!(
            c.tick(200, v, &arena),
            ControllerDecision::FaceTarget { .. }
        ));
    }

    /// #28 S2.2 — in range: rotation-only FaceTarget between the 3 s Lua
    /// combat ticks.
    #[test]
    fn s2_2_engaged_melee_in_range_faces_target() {
        let mut c = BattleNpcController::new_for(1);
        let arena = arena_with(&[view(1, 0.0, 0.0, 2, true), view(10, 2.0, 0.0, 1, true)]);
        let v = owner_view(true, true, Some(10), Some(10));
        let out = c.tick(100, v, &arena);
        match out {
            ControllerDecision::FaceTarget { position } => {
                assert_eq!(position.x, 2.0);
            }
            other => panic!("expected FaceTarget, got {other:?}"),
        }
        // The 3 s Lua hook still fires when due.
        assert!(matches!(
            c.tick(3_100, v, &arena),
            ControllerDecision::LuaCombatTick { .. }
        ));
    }

    /// A target just past the stop ring (the player stepped back a hair)
    /// gets faced, not chased: the step would be too short to land.
    #[test]
    fn target_a_hair_past_the_ring_is_faced_not_chased() {
        let mut c = BattleNpcController::new_for(1);
        // attack_range 3.0 -> stop ring 2.8
        let arena = arena_with(&[view(1, 0.0, 0.0, 2, true), view(10, 2.8001, 0.0, 1, true)]);
        let v = owner_view(true, true, Some(10), Some(10));
        assert!(matches!(
            c.tick(100, v, &arena),
            ControllerDecision::FaceTarget { .. }
        ));
        let far = arena_with(&[view(1, 0.0, 0.0, 2, true), view(10, 3.5, 0.0, 1, true)]);
        assert!(matches!(
            c.tick(200, v, &far),
            ControllerDecision::MoveTo { .. }
        ));
    }

    /// A queued `usemove` fires on the next combat tick even at 0 TP and
    /// out of reach, joins the monster's list, and is used only once
    /// (the container clears it when the move readies).
    #[test]
    fn forced_move_fires_once_without_tp() {
        let mut c = BattleNpcController::new_for(1);
        c.battle.skills = vec![monster_move(23012, false, 5.0, 0.0)];
        c.battle.forced_skill = Some(monster_move(23285, true, 0.0, 15.0));
        // 0 TP (owner_view's default)
        let arena = arena_with(&[view(1, 0.0, 0.0, 2, true), view(10, 2.0, 0.0, 1, true)]);
        let v = owner_view(true, true, Some(10), Some(10));
        assert_eq!(
            c.tick(100, v, &arena),
            ControllerDecision::UseSkill {
                target_actor_id: 1,
                skill_index: 1
            }
        );
        // Still queued until the container readies it; picking it again
        // doesn't add a second copy to the list.
        assert!(c.battle.forced_skill.is_some());
        assert_eq!(c.battle.skills.len(), 2);
        c.battle.forced_skill = None; // what the container does on ready
        assert!(!matches!(
            c.tick(200, v, &arena),
            ControllerDecision::UseSkill { .. }
        ));
    }

    /// #28 S2.4 — caster decision order: cast is checked before movement
    /// (LSB DoCombatTick order), so an in-spell-range caster casts
    /// instead of stepping; once the recast clock is armed it stands
    /// back to the 15 y ring / faces the target.
    #[test]
    fn s2_4_caster_casts_before_moving_then_stands_back() {
        let mut c = BattleNpcController::new_for(1);
        c.battle.is_caster = true;
        let mut spell = BattleCommand::new(27313, "thunder");
        spell.range = 20.0;
        c.battle.spell = Some(spell);
        // 18 y out: beyond the 15 y standback ring but inside spell range
        // → Cast wins over MoveTo.
        let arena = arena_with(&[view(1, 0.0, 0.0, 3, true), view(10, 18.0, 0.0, 2, true)]);
        let v = owner_view(true, true, Some(10), Some(10));
        assert_eq!(
            c.tick(100, v, &arena),
            ControllerDecision::Cast {
                target_actor_id: 10
            }
        );
        // Recast armed → movement decision resumes: close to the 15 y ring.
        c.battle.next_cast_ms = u64::MAX;
        match c.tick(200, v, &arena) {
            ControllerDecision::MoveTo { position } => {
                assert!((position.x - 3.0).abs() < 1e-3, "got x={}", position.x);
            }
            other => panic!("expected MoveTo, got {other:?}"),
        }
        // Inside the ring with recast pending → face only.
        let arena_close = arena_with(&[view(1, 0.0, 0.0, 3, true), view(10, 10.0, 0.0, 2, true)]);
        assert!(matches!(
            c.tick(300, v, &arena_close),
            ControllerDecision::FaceTarget { .. }
        ));
    }

    fn monster_move(id: u16, on_self: bool, range: f32, aoe_range: f32) -> BattleCommand {
        use crate::battle::target_find::ValidTarget as V;
        let mut cmd = BattleCommand::new(id, "move");
        cmd.main_target = if on_self { V(31) } else { V(768) };
        cmd.valid_target = V(17152);
        cmd.range = range;
        cmd.aoe_range = aoe_range;
        cmd
    }

    #[test]
    fn monster_uses_a_move_at_1000_tp_then_waits_its_gap() {
        let mut c = Controller::new(ControllerKind::BattleNpc, 1);
        c.battle.skills = vec![monster_move(23012, false, 5.0, 0.0)];
        let target = view(10, 2.0, 0.0, 1, true);
        let arena = arena_with(&[target]);
        let mut o = owner_view(true, true, Some(10), Some(10));
        o.tp = 999;
        assert!(!matches!(
            c.tick(100, o, &arena),
            ControllerDecision::UseSkill { .. }
        ));
        o.tp = 1000;
        assert_eq!(
            c.tick(200, o, &arena),
            ControllerDecision::UseSkill {
                target_actor_id: 10,
                skill_index: 0
            }
        );
        assert!(!matches!(
            c.tick(300, o, &arena),
            ControllerDecision::UseSkill { .. }
        ));
        assert!(matches!(
            c.tick(200 + MONSTER_SKILL_GAP_MS, o, &arena),
            ControllerDecision::UseSkill { .. }
        ));
    }

    #[test]
    fn bomb_self_destructs_only_when_low() {
        let mut c = Controller::new(ControllerKind::BattleNpc, 1);
        let mut blast = monster_move(23033, false, 5.0, 0.0);
        blast.name = "self_destruct".into();
        c.battle.skills = vec![blast];
        let arena = arena_with(&[view(10, 2.0, 0.0, 1, true)]);
        let mut o = owner_view(true, true, Some(10), Some(10));
        o.tp = 1000;
        assert!(!matches!(
            c.tick(100, o, &arena),
            ControllerDecision::UseSkill { .. }
        ));
        o.current_hp = o.max_hp / 4;
        assert!(matches!(
            c.tick(200, o, &arena),
            ControllerDecision::UseSkill { .. }
        ));
    }

    #[test]
    fn a_full_hp_bomb_picks_its_other_move() {
        let mut c = Controller::new(ControllerKind::BattleNpc, 1);
        let mut blast = monster_move(23033, false, 5.0, 0.0);
        blast.name = "self_destruct".into();
        c.battle.skills = vec![blast, monster_move(23034, false, 5.0, 0.0)];
        let arena = arena_with(&[view(10, 2.0, 0.0, 1, true)]);
        let mut o = owner_view(true, true, Some(10), Some(10));
        o.tp = 1000;
        for k in 0..20u64 {
            c.battle.next_skill_ms = 0;
            assert_eq!(
                c.tick(100 + k, o, &arena),
                ControllerDecision::UseSkill {
                    target_actor_id: 10,
                    skill_index: 1
                }
            );
        }
    }

    #[test]
    fn monster_move_reach_and_target() {
        let single = monster_move(1, false, 5.0, 0.0);
        let area = monster_move(2, true, 0.0, 6.0);
        assert!(command_reaches(&single, 4.0, 3.0));
        assert!(!command_reaches(&single, 6.0, 3.0));
        assert!(command_reaches(&area, 5.5, 3.0));
        assert!(!command_reaches(&area, 7.0, 3.0));
        assert_eq!(command_target(&single, 2, 1), 1);
        assert_eq!(command_target(&area, 2, 1), 2);
        // Out of reach: no move, the monster walks in instead.
        let mut c = Controller::new(ControllerKind::BattleNpc, 1);
        c.battle.skills = vec![single];
        let arena = arena_with(&[view(10, 8.0, 0.0, 1, true)]);
        let mut o = owner_view(true, true, Some(10), Some(10));
        o.tp = 3000;
        assert!(matches!(
            c.tick(100, o, &arena),
            ControllerDecision::MoveTo { .. }
        ));
    }

    #[test]
    fn caster_picks_spells_from_its_list() {
        let mut c = Controller::new(ControllerKind::BattleNpc, 1);
        c.battle.is_caster = true;
        let mut fire = monster_move(23508, false, 20.0, 0.0);
        fire.name = "fire_ii".into();
        let mut skin = monster_move(23517, false, 0.0, 0.0);
        skin.main_target = crate::battle::target_find::ValidTarget(1);
        skin.valid_target = crate::battle::target_find::ValidTarget(1);
        c.battle.spells = vec![fire, skin];
        let arena = arena_with(&[view(10, 10.0, 0.0, 1, true)]);
        let o = owner_view(true, true, Some(10), Some(10));
        let mut seen = std::collections::HashSet::new();
        for i in 0..40u64 {
            c.battle.next_cast_ms = 0;
            if let ControllerDecision::Cast { target_actor_id } = c.tick(i * 100, o, &arena) {
                let id = c.battle.spell.as_ref().unwrap().id;
                // Stoneskin II goes on the caster, Fire II on the foe.
                assert_eq!(target_actor_id, if id == 23517 { 1 } else { 10 });
                seen.insert(id);
            }
        }
        assert_eq!(seen.len(), 2, "both spells get picked: {seen:?}");
    }

    #[test]
    fn combat_tick_fires_lua_hook_every_3s() {
        let mut c = BattleNpcController::new_for(1);
        let arena = arena_with(&[view(1, 0.0, 0.0, 2, true)]);
        let v = owner_view(true, true, Some(10), Some(10));
        // First tick at t=3000 — exactly past the cadence window.
        let t1 = c.tick(3_000, v, &arena);
        assert!(matches!(t1, ControllerDecision::LuaCombatTick { .. }));
        // A second tick within the 3s window should be idle.
        let t2 = c.tick(3_500, v, &arena);
        assert_eq!(t2, ControllerDecision::Idle);
        // After the window elapses the hook fires again.
        let t3 = c.tick(6_500, v, &arena);
        assert!(matches!(t3, ControllerDecision::LuaCombatTick { .. }));
    }
}
