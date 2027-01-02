// XIVLegacy Server — FINAL FANTASY XIV v1.23b server (lobby/world/map)
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Battle leves (the regional guildleves in `gamedata_guildleves`, ids
//! 1001+ and 10801+).
//!
//! Meteor never got these past a scripted demo (its director faked the
//! kill counter on a timer), so this is native:
//!
//! * the levemete offers a camp's leves ([`offers`]); taking one puts it
//!   in a free `work.guildleveId[slot]` ([`add`]);
//! * starting it at the camp ([`start`]) spawns a guildleve director actor
//!   (the client's leve tracker reads its `guildleveWork`) and the leve's
//!   targets at monster spawn points near the camp;
//! * kills of those targets advance the objectives ([`on_death`]); when
//!   all are met the leve completes and pays gil;
//! * [`tick`] ends leves whose time ran out or whose owner left, and
//!   takes the director down a little after the leve ended.
//!
//! The leve's targets are `mob1..4` (display-name ids) with `aimNum1..4`
//! of each to defeat. A target with no count (a Detect leve's decoys)
//! spawns a couple of extras that don't count. Gathering leves count each
//! defeated target as one item.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use common::luaparam::LuaParam;
use common::subpacket::SubPacket;

use crate::database::Database;
use crate::gamedata::{GuildleveGamedata, GuildleveRegionalEntry};
use crate::lua::LuaEngine;
use crate::packets::send::actor::ActorPropertyPacketBuilder;
use crate::runtime::actor_registry::ActorRegistry;
use crate::world_manager::WorldManager;

mod errand;
pub mod journal;
mod placement;
pub use errand::{is_crate, on_crate};

const WORLD_MASTER: u32 = 0x5FF8_0001;
const LOG_SYSTEM: u8 = 0x20;
/// "You have started the leve..."
const TEXT_STARTED: u16 = 50036;
/// The leve name + difficulty banner.
const TEXT_BEGIN: u16 = 50022;
/// "Time limit: N minutes."
const TEXT_TIME_LIMIT: u16 = 50026;
/// "<leve> complete!"
const TEXT_COMPLETE: u16 = 50023;
/// "You have abandoned <leve>."
const TEXT_ABANDON: u16 = 50147;
const MUSIC_VICTORY: u16 = 81;
/// The `init` values a guildleve director script returns after its class
/// path: director kind 0x4E25, the leve id, then the aetheryte-location
/// slot and an unused marker (Meteor's scripts all pass 6, 0, 0, 0).
const DIRECTOR_KIND: i32 = 0x4E25;
/// Regional guildleve slots (`work.guildleveId[16]`).
const SLOTS: u16 = 16;
/// How many of one target are up at a time; more respawn as they fall.
const MAX_UP: usize = 8;
/// Extras of a target that doesn't count (decoys).
const EXTRAS: usize = 2;
/// Targets stand at least this far from the camp.
const MIN_CAMP_DISTANCE: f32 = 30.0;
/// Spawn points more than this far above or below the camp (yalms) are
/// left out of a leve's ground spots: around Camp Bentbranch the nearest
/// spawn points include ledges at y 13.5 and y 27 over a camp at y 4,
/// which a player at the camp can't reach or hit (#420).
const MAX_SPOT_RISE: f32 = 4.0;
/// Keep every spawn point when fewer than this many are at the camp's
/// height (a camp on a slope, or a zone with few spawn points).
const MIN_LEVEL_SPOTS: usize = 6;
/// Ground spots farther than this from the leve center (yalms) are left
/// out, so every target stands where the player fights. With few spawn
/// points near a camp the targets share spots instead (#441).
const MAX_SPOT_RANGE: f32 = 50.0;
/// Party members this close to the leader (yalms) join the leve they
/// start at the camp.
const PARTY_JOIN_RANGE: f32 = 50.0;
/// The director stays this long after the leve ended, so the tracker can
/// show the result.
const LINGER_MS: u64 = 15_000;
/// A levemete's leve set changes every 36 hours, as in 1.0.
const ROTATION_SECS: u64 = 36 * 3600;
/// Leve sets show 8 cards.
const CARDS: usize = 8;
/// "My Very First Adventure" and the other class tutorials. They aren't on
/// the camp cards: the levemete's Tutorial menu offers them (10801 Limsa
/// Lominsa, 12401 Gridania, 11601 Ul'dah; 10802 is a copy of 10801, and
/// 11602/12402 name a camp and a monster the data doesn't have). They run
/// as sweeps on the client's PrivateGLBattleTutorial director, with the
/// tutorial's hints in the log.
const TUTORIALS: [u32; 6] = [10801, 10802, 11601, 11602, 12401, 12402];
/// Tutorial hints (worldMaster texts): what regional leves are, the
/// minimap, "your target is nearby", the target count, and experience.
const TEXT_TUTORIAL_INTRO: u16 = 50101;
const TEXT_TUTORIAL_MINIMAP: u16 = 50102;
const TEXT_TUTORIAL_NEARBY: u16 = 50105;
const TEXT_TUTORIAL_COUNT: u16 = 50107;
const TEXT_TUTORIAL_EXP: u16 = 50110;
/// How close a target is when the tutorial says it is nearby.
const TUTORIAL_NEAR: f32 = 25.0;

/// Survive leves run only when their hold phase is known (a
/// `server_guildleve_survive` row); the others aren't offered.
fn plate_supported(gd: &GuildleveGamedata) -> bool {
    gd.plate_id != PLATE_SURVIVE || gd.survive.is_some()
}

/// Necrologos leves (PrivateGLBattleOrbNormal): gather the torn pages of the
/// Necrologos, each summoning a beast that must be put down, then destroy
/// the tome. Objectives 1-3 are pages (`item1..3`, `aimNum1..3`); the fourth
/// line is the tome (`item4`), cleared when every page is in.
const PLATE_NECROLOGOS: u32 = 20023;
/// Survive leves (PrivateGLBattleSurviveNormal, "Defend the area"): a
/// player reaching the leve spot starts the hold, a countdown on the
/// tracker's fifth line during which the hold monster keeps attacking;
/// when it runs out the leve's own targets appear, and killing them wins.
/// Everyone on it falling, or the leve's time running out, fails it.
const PLATE_SURVIVE: u32 = 20027;
/// How close a player comes to the spot to start the hold, and how far
/// around it the hold monsters appear.
const HOLD_NOTICE: f32 = 25.0;
const HOLD_RING: f32 = 8.0;
/// A hold's waves (#821): the next group comes this long after the last
/// one is down, and a group's members join this far apart, so their
/// attacks and TP moves don't all land in the same second. The 1.0 guides
/// say only that the groups "appear several times"; these gaps are ours.
const HOLD_WAVE_GAP_MS: u64 = 20_000;
const HOLD_JOIN_MS: u64 = 4_000;
/// The pause between waves for one person on the leve (#821): a soloist
/// gets HP back only from the out-of-combat regen in this gap (about 20%
/// of max HP in 60 s). 20 s and 45 s lost too often in play tests of 10906
/// and 10908 at level 40; 60 s won. Our choice, not retail's.
const SOLO_HOLD_WAVE_GAP_MS: u64 = 60_000;

/// The pause before the next hold wave for `people` on the leve.
fn hold_wave_gap_ms(people: usize) -> u64 {
    if people <= 1 {
        SOLO_HOLD_WAVE_GAP_MS
    } else {
        HOLD_WAVE_GAP_MS
    }
}
/// Grand Company "Epic" leves (PrivateGLBattleSweepEpic): the targets hide
/// among the local wildlife, and the tracker says "Use the /poke emote to
/// find enemies carrying luminous crystals". Each target starts as a
/// disguise, a local beast; poking one shows the target in its place.
/// Other local beasts stand among them and poking those does nothing.
const PLATE_DISGUISED: u32 = 20049;
/// The /poke emote's animation (EmoteStandardCommand.lua).
const POKE_ANIM: u32 = 28;
/// "Veracity" regional leves ("Uncover and eliminate the target enemies",
/// the client's PrivateGLBattleDetectNormal): each target hides as the
/// sheet's second monster (`mob2`, e.g. a raging ram for the imp in
/// 10866) among plain ones; striking the one hiding a target turns it
/// into the target. Source: the 1.0 plate description on the Final
/// Fantasy wiki's Guildleves page ("by just attacking - if it's the
/// target, it will disappear and turn into the real monster").
const PLATE_VERACITY: u32 = 20028;
/// Grand Company rescue leves: a missing person is found under attack and
/// must be kept alive (the client's CompanyleveRescueNormal, whose tracker
/// is one bar, `work.npcHP` 0-100). The sheet's one "target" is the person
/// to rescue: they stand at the leve spot on the players' side, local
/// beasts set on them, and the leve is won when the beasts are dead and
/// lost when the person falls.
const PLATE_RESCUE: u32 = 20051;
/// The person to rescue's hit points (the most an actor holds), and how
/// many beasts set on them (this plus the difficulty).
const RESCUEE_HP: u32 = 30_000;
const RESCUE_ATTACKERS: usize = 2;
/// How far around the person the beasts stand, and how close a player
/// comes before they set on the person (the person is found under attack).
const RESCUE_RING: f32 = 5.0;
const RESCUE_NOTICE: f32 = 25.0;
const RESCUE_CLASS: &str = "CompanyleveRescueNormal";
const PLATE_GATHER: u32 = 20025;
/// Chase leves ("Pursue and defeat the target enemies") run their
/// objectives as stages: the first group, then a bigger one further out
/// (the sheet's counts grow stage by stage, often of the same monster).
const PLATE_CHASE: u32 = 20022;
/// How far (yalms) a Chase leve's next group is from the last one.
const STAGE_STEP: f32 = 40.0;

/// Fieldcraft leves (Disciples of the Land, `class_type` 2): the leve
/// marks gathering points near its camp, one at a time on the map, and
/// working the marked point counts. "Locate promising points" leves
/// (objectives 11011/11013/11014) count each point worked; "procure"
/// leves (objective 11021) count the items gathered there. 1.0 showed
/// leve-only sparkling points inside a circle; these use the zone's own
/// points of the class's kind (the nearest [`FIELD_POINTS`] to the camp).
const OBJECTIVE_PROCURE: u32 = 11021;
const FIELD_POINTS: usize = 3;

/// The harvest command (22002 Mine, 22003 Log, 22004 Fish) a fieldcraft
/// leve's points take, or `None` for any other leve.
pub fn field_harvest_type(gd: &GuildleveGamedata) -> Option<u32> {
    if gd.class_type != 2 {
        return None;
    }
    match gd.skill {
        39 => Some(crate::gathering::HARVEST_TYPE_MINE),
        40 => Some(crate::gathering::HARVEST_TYPE_LOG),
        41 => Some(crate::gathering::HARVEST_TYPE_FISH),
        _ => None,
    }
}

/// A running fieldcraft leve's points: (unique id, position), nearest to
/// the camp first, and the one marked now.
#[derive(Debug, Clone)]
struct FieldRun {
    points: Vec<(String, (f32, f32, f32))>,
    current: usize,
    procure: bool,
}

/// An objective whose item is carried by monsters of the area: a Necrologos
/// page, or a Gather leve's item when the sheet names no monster for it.
fn carried_by_local_beasts(gd: &GuildleveGamedata, i: usize) -> bool {
    match gd.plate_id {
        PLATE_NECROLOGOS => is_page(gd, i),
        PLATE_GATHER => gd.aim_num[i] > 0 && gd.items[i] != 0 && target_of(gd, i) == 0,
        _ => false,
    }
}

/// A Necrologos leve's page objectives: those with a count and a page item.
fn is_page(gd: &GuildleveGamedata, i: usize) -> bool {
    i < 3 && gd.aim_num[i] > 0 && gd.items[i] != 0
}

/// A battle leve this runtime can run: has at least one target to defeat,
/// and every target it counts has a monster to spawn.
pub fn is_supported(gd: &GuildleveGamedata) -> bool {
    if gd.class_type == 4 {
        return errand::supported(gd);
    }
    if gd.class_type == 2 {
        return field_harvest_type(gd).is_some() && gd.aim_num.iter().any(|&a| a > 0);
    }
    if gd.plate_id == PLATE_NECROLOGOS {
        // a page's beast is the leve's own mob when it names one, else a
        // monster of the area
        return gd.class_type == 1
            && (0..3).any(|i| is_page(gd, i))
            && (0..3).all(|i| !is_page(gd, i) || gd.mobs[i] == 0 || !gd.mob_missing[i]);
    }
    let counted = |i: usize| gd.aim_num[i] > 0 && target_of(gd, i) != 0;
    // a horde Survive leve has no targets: the hold is the task
    let hold_only = gd.plate_id == PLATE_SURVIVE && gd.survive.is_some();
    // a named target with no monster model of its own (a faction leve's
    // wanted NM, a band of footpads) runs with a stand-in ([`stand_in`])
    gd.class_type == 1
        && plate_supported(gd)
        && (hold_only || (0..4).any(|i| counted(i) || carried_by_local_beasts(gd, i)))
}

/// The monster class a target with no model of its own appears as: the
/// leve's other targets' or decoys' class (the NM's own band), else a
/// beast of the area near the leve's level.
fn stand_in(classes: &[u32; 4], decoys: &[u32], local: &[u32]) -> u32 {
    classes
        .iter()
        .chain(decoys)
        .chain(local)
        .copied()
        .find(|&c| c != 0)
        .unwrap_or(0)
}

/// The regional leves a camp's levemete hands out (`10801..`). The rows
/// below are faction leves (`1001..1120`, Operation/Wanted: they need
/// faction credit and come from the faction menus) and the ones above are
/// Grand Company leves (`20901..`, from the company's leve officers).
pub fn is_regional(gl_id: u32) -> bool {
    (10_801..20_000).contains(&gl_id)
}

/// The display-name id objective `i` counts: its own mob, or for a single
/// objective whose mob slot is empty, the first one.
fn target_of(gd: &GuildleveGamedata, i: usize) -> u32 {
    if gd.mobs[i] != 0 {
        gd.mobs[i]
    } else if i == 0 {
        0
    } else {
        gd.mobs[0]
    }
}

/// The director script (and client class) for a leve's plate.
fn director_class(gd: &GuildleveGamedata) -> &'static str {
    if gd.class_type == 4 {
        // an errand's tracker: the harvest director's lines read the
        // leve sheet's objective text and counts
        return "PrivateGLHarvestItemGet";
    }
    crate::director::guildleve::guildleve_script_for_plate(gd.id, gd.plate_id)
        .map(|p| p.trim_start_matches("Guildleve/"))
        .unwrap_or("PrivateGLBattleSweepNormal")
}

/// The Grand Company a GC leve belongs to (1 Maelstrom, 2 Twin Adder,
/// 3 Immortal Flames), from its authority: 40065 leves start at Limsa
/// Lominsa's camps, 40066 at Gridania's, 40067 at Ul'dah's.
pub fn company_of(gd: &GuildleveGamedata) -> Option<u8> {
    match gd.authority {
        40065 => Some(1),
        40066 => Some(2),
        40067 => Some(3),
        _ => None,
    }
}

/// The leve a Grand Company officer of company `gc` standing in zone
/// `zone` offers ("the mission currently available"): one of that
/// company's GC leves (ids 20901 and up) whose camp is in the officer's
/// zone and that can run, changing every [`ROTATION_SECS`].
pub fn company_offer(
    catalog: &HashMap<u32, GuildleveGamedata>,
    gc: u8,
    zone: u32,
    now_secs: u64,
) -> Option<u32> {
    let mut ids: Vec<u32> = catalog
        .values()
        .filter(|g| {
            g.id >= 20_901 && company_of(g) == Some(gc) && g.camp_zone == zone && is_supported(g)
        })
        .map(|g| g.id)
        .collect();
    ids.sort_unstable();
    if ids.is_empty() {
        return None;
    }
    Some(ids[(now_secs / ROTATION_SECS) as usize % ids.len()])
}

/// Up to 8 leves for a camp's leve set: the camp's regional battle leves
/// at its base level (the lowest one it has; in 1.23b each camp's regional
/// leves share one level, and the star menu raises it), rotated every 36
/// hours when it has more than 8.
pub fn offers(
    catalog: &HashMap<u32, GuildleveGamedata>,
    aetheryte: u32,
    now_secs: u64,
) -> Vec<u32> {
    // Unused leve rows are copies of each other (same data, new id; the
    // client titles them "x"); real leves are unique.
    let key = |g: &GuildleveGamedata| {
        (
            g.class_type,
            g.location,
            g.level,
            g.aetheryte,
            g.plate_id,
            g.border_id,
            g.time_limit,
            g.favor_count,
            g.aim_num,
            g.mobs,
        )
    };
    let mut copies: HashMap<_, usize> = HashMap::new();
    for g in catalog.values().filter(|g| g.aetheryte == aetheryte) {
        *copies.entry(key(g)).or_default() += 1;
    }
    let mine: Vec<&GuildleveGamedata> = catalog
        .values()
        .filter(|g| {
            g.aetheryte == aetheryte
                && g.level > 0
                && is_regional(g.id)
                && !TUTORIALS.contains(&g.id)
                && is_supported(g)
        })
        .filter(|g| copies.get(&key(g)) == Some(&1))
        .collect();
    let Some(base) = mine.iter().map(|g| g.level).min() else {
        return Vec::new();
    };
    let mut ids: Vec<u32> = mine
        .iter()
        .filter(|g| g.level == base)
        .map(|g| g.id)
        .collect();
    ids.sort_unstable();
    if ids.len() <= CARDS {
        return ids;
    }
    let start = ((now_secs / ROTATION_SECS) as usize * CARDS) % ids.len();
    (0..CARDS).map(|k| ids[(start + k) % ids.len()]).collect()
}

/// The fieldcraft leves a city's levemete lists for gathering class
/// `skill` (location 1 Limsa Lominsa, 2 Gridania, 3 Ul'dah): up to
/// [`CARDS`], those nearest the player's `level` in that class, then
/// lowest level first; only those whose camp zone has live gathering
/// points of the class's kind (`points`: (zone, harvest type)).
pub fn field_offers(
    catalog: &HashMap<u32, GuildleveGamedata>,
    location: u8,
    skill: u8,
    level: u16,
    points: &std::collections::HashSet<(u32, u32)>,
) -> Vec<u32> {
    let mut ids: Vec<(u16, u16, u32)> = catalog
        .values()
        .filter(|g| g.location == location && g.skill == skill && is_supported(g))
        .filter(|g| field_harvest_type(g).is_some_and(|t| points.contains(&(g.camp_zone, t))))
        .map(|g| (g.level.abs_diff(level), g.level, g.id))
        .collect();
    ids.sort_unstable();
    let mut out: Vec<(u16, u32)> = ids
        .into_iter()
        .take(CARDS)
        .map(|(_, l, id)| (l, id))
        .collect();
    out.sort_unstable();
    out.into_iter().map(|(_, id)| id).collect()
}

#[derive(Debug, Clone, PartialEq)]
enum Phase {
    Running {
        deadline_ms: u64,
    },
    /// Ended; the director goes away at `remove_at_ms`.
    Ended {
        remove_at_ms: u64,
    },
}

#[derive(Debug, Clone)]
struct Leve {
    /// Who runs it: the player who started it, or the party member it
    /// passed to when they left.
    owner: u32,
    /// Who holds the leve card (the starter); it leaves their slots when
    /// the leve ends.
    holder: u32,
    /// Party members on the leve with the owner: they see the tracker and
    /// share the reward.
    members: Vec<u32>,
    guildleve_id: u32,
    difficulty: u8,
    zone_id: u32,
    director_id: u32,
    monster_level: u32,
    aim: [i8; 4],
    now: [i8; 4],
    /// Display-name id each objective counts.
    targets: [u32; 4],
    /// Monster class spawned for each objective.
    classes: [u32; 4],
    /// Live spawned actors and the objective they count for.
    spawned: HashMap<u32, Option<usize>>,
    /// Ground spots the targets use.
    spots: Vec<(f32, f32, f32)>,
    next_spot: usize,
    /// The spot each living target stands on (an index into `spots`), so
    /// one that comes in after a kill takes a free spot.
    spot_of: HashMap<u32, usize>,
    reward_gil: i32,
    phase: Phase,
    /// Director class (`/Director/Guildleve/<class>`), for spawning it
    /// again for a member who comes back.
    class: &'static str,
    /// `guildleveWork.startTime` and the target marker, for the same.
    start_secs: u32,
    marker: (f32, f32, f32),
    /// A Necrologos leve: objective 4 is the tome, done when the pages are.
    necrologos: bool,
    /// Objectives run one at a time (Chase).
    staged: bool,
    /// Disguised targets (PLATE_DISGUISED): the beasts hiding one, their
    /// objective, and the local beast classes a lost disguise comes back as.
    disguises: HashMap<u32, usize>,
    disguise_classes: Vec<u32>,
    /// Disguises come off when struck (PLATE_VERACITY), not on /poke.
    reveal_on_hit: bool,
    /// The camp and every monster spawn point of the zone, for placing a
    /// staged leve's next group.
    camp: (f32, f32, f32),
    points: Vec<(f32, f32, f32)>,
    /// Spawn points of the zone's aggressive open-world monsters: leve
    /// spots keep out of their detection range (#840).
    hostile: Vec<(f32, f32, f32)>,
    /// Members who dropped off (left the zone, logged out); they rejoin
    /// when they are back in the zone and still in the party.
    dropped: Vec<u32>,
    /// When each dropped member was first seen back.
    back_since: HashMap<u32, u64>,
    /// A class tutorial, and whether it has said a target is nearby.
    tutorial: bool,
    told_nearby: bool,
    /// A rescue (PLATE_RESCUE): the person to keep alive, and their health
    /// bar (percent) as last sent.
    rescuee: Option<u32>,
    npc_hp: u8,
    /// The beasts that set on the person once a player comes near.
    ambush: Vec<u32>,
    /// A Survive leve's hold ([`PLATE_SURVIVE`]): its data and monster
    /// class; `holding` until the targets appear; when it ends (0 until a
    /// player reaches the spot) and when it began, in seconds from the
    /// leve's start (the tracker's countdown counts from there).
    hold: Option<crate::gamedata::SurviveHold>,
    /// The monster class of each of the hold's waves, and where the waves
    /// stand.
    hold_classes: Vec<u32>,
    hold_waves: HoldWaves,
    holding: bool,
    hold_end_ms: u64,
    hold_offset: u16,
    /// The faction sponsoring this regional leve and the credits it gives
    /// on completion ([`crate::leve::faction::completion_credits`]).
    sponsor: Option<(u8, i32)>,
    /// A fieldcraft leve's gathering points.
    field: Option<FieldRun>,
    /// A Horn and Hand errand ([`errand`]).
    errand: Option<errand::ErrandRun>,
}

static ACTIVE: Mutex<Vec<Leve>> = Mutex::new(Vec::new());
static NEXT_DIRECTOR: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x6_0000);

fn with_active<R>(f: impl FnOnce(&mut Vec<Leve>) -> R) -> R {
    f(&mut ACTIVE.lock().unwrap())
}

impl Leve {
    /// The owner, then the members.
    fn participants(&self) -> Vec<u32> {
        std::iter::once(self.owner)
            .chain(self.members.iter().copied())
            .collect()
    }

    fn has(&self, player_id: u32) -> bool {
        self.owner == player_id || self.members.contains(&player_id)
    }
}

/// The leve `player_id` is running, their own or their party's: (leve id,
/// difficulty).
pub fn current(player_id: u32) -> Option<(u32, u8)> {
    with_active(|a| {
        a.iter()
            .find(|l| l.has(player_id) && matches!(l.phase, Phase::Running { .. }))
            .map(|l| (l.guildleve_id, l.difficulty))
    })
}

/// Where the battle leve `player_id` is running (their own or their
/// party's) started: its zone and camp aetheryte spot. Return goes there
/// during a regional leve (1.18a), not to the home point (#806).
pub fn camp(player_id: u32) -> Option<(u32, (f32, f32, f32))> {
    with_active(|a| {
        a.iter()
            .find(|l| l.has(player_id) && matches!(l.phase, Phase::Running { .. }))
            .map(|l| (l.zone_id, l.camp))
    })
}

/// Live gathering points of `harvest_type` in `zone_id`, nearest to the
/// camp first: the [`FIELD_POINTS`] a fieldcraft leve marks.
async fn field_points(
    zone_id: u32,
    harvest_type: u32,
    camp: (f32, f32, f32),
    db: &Database,
    world: &WorldManager,
) -> Vec<(String, (f32, f32, f32))> {
    let rows = db.load_gather_node_spawns().await.unwrap_or_default();
    let mut points = Vec::new();
    for r in rows {
        if r.zone_id != zone_id
            || r.harvest_type != harvest_type
            || !r.quest_gates.is_empty()
            || !r.private_area_name.is_empty()
            || world
                .gather_node_actor_id(zone_id, &r.unique_id)
                .await
                .is_none()
        {
            continue;
        }
        points.push((r.unique_id, r.position));
    }
    let d = |p: &(f32, f32, f32)| (p.0 - camp.0).powi(2) + (p.2 - camp.2).powi(2);
    points.sort_by(|a, b| d(&a.1).total_cmp(&d(&b.1)));
    points.truncate(FIELD_POINTS);
    points
}

/// Whether gathering point `(zone_id, unique_id)` is the one `player_id`'s
/// fieldcraft leve marks now (DummyCommand.lua: such a point doesn't rest
/// afterwards, and the visit counts).
pub fn is_field_point(player_id: u32, zone_id: u32, unique_id: &str) -> bool {
    with_active(|a| {
        a.iter().any(|l| {
            matches!(l.phase, Phase::Running { .. })
                && l.has(player_id)
                && l.zone_id == zone_id
                && l.field
                    .as_ref()
                    .is_some_and(|f| f.points.get(f.current).is_some_and(|p| p.0 == unique_id))
        })
    })
}

/// A player finished working gathering point `(zone_id, unique_id)` and
/// got `gained` items there. When it is their fieldcraft leve's marked
/// point, the leve counts it (one point, or the items for a procure leve)
/// and marks the next point; the last one needed completes the leve.
#[allow(clippy::too_many_arguments)]
pub async fn on_gather(
    player_id: u32,
    zone_id: u32,
    unique_id: &str,
    gained: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    now_ms: u64,
) {
    let found = with_active(|a| {
        let l = a.iter_mut().find(|l| {
            matches!(l.phase, Phase::Running { .. })
                && l.has(player_id)
                && l.zone_id == zone_id
                && l.field
                    .as_ref()
                    .is_some_and(|f| f.points.get(f.current).is_some_and(|p| p.0 == unique_id))
        })?;
        let f = l.field.as_mut()?;
        let add = if f.procure { gained } else { 1 };
        if let Some(i) = (0..4).find(|&i| l.aim[i] > 0 && l.now[i] < l.aim[i]) {
            let room = (l.aim[i] - l.now[i]) as u32;
            l.now[i] += add.min(room) as i8;
        }
        f.current = (f.current + 1) % f.points.len();
        l.marker = f.points[f.current].1;
        let done = (0..4).all(|i| l.now[i] >= l.aim[i]);
        Some((l.clone(), done))
    });
    let Some((leve, done)) = found else {
        return;
    };
    tracing::info!(
        player = player_id,
        gl_id = leve.guildleve_id,
        point = unique_id,
        gained,
        now = ?leve.now,
        aim = ?leve.aim,
        "fieldcraft leve point worked"
    );
    if done {
        complete(leve.owner, registry, world, db, now_ms).await;
    } else {
        send_all(registry, world, &leve.participants(), tracker_state(&leve)).await;
    }
}

/// A running leve as a GM sweep (`!leve go`, `!leve status`) sees it.
#[derive(Debug, Clone)]
pub struct SweepView {
    pub guildleve_id: u32,
    pub zone_id: u32,
    pub aim: [i8; 4],
    pub now: [i8; 4],
    /// Live targets that count for an objective.
    pub targets: Vec<u32>,
    /// Live monsters that don't count (decoys, a Survive hold's attackers).
    pub others: Vec<u32>,
    /// Beasts hiding a target (poke them).
    pub disguises: Vec<u32>,
    /// The leve's marker (the spot to reach for a Survive hold) and the
    /// person a rescue protects.
    pub marker: (f32, f32, f32),
    pub rescuee: Option<u32>,
    /// A Survive hold is running or waiting for a player at the spot.
    pub holding: bool,
    /// An errand's crates still to open, and the beast to follow.
    pub crates: Vec<u32>,
    pub guide: Option<u32>,
}

/// The running leve `player_id` is on, for the GM sweep commands.
pub fn sweep_view(player_id: u32) -> Option<SweepView> {
    with_active(|a| {
        let l = a
            .iter()
            .find(|l| l.has(player_id) && matches!(l.phase, Phase::Running { .. }))?;
        let mut targets: Vec<u32> = l
            .spawned
            .iter()
            .filter(|(id, i)| i.is_some() && !l.disguises.contains_key(id))
            .map(|(id, _)| *id)
            .collect();
        let mut others: Vec<u32> = l
            .spawned
            .iter()
            .filter(|(id, i)| i.is_none() && !l.disguises.contains_key(id))
            .map(|(id, _)| *id)
            .collect();
        let mut disguises: Vec<u32> = l.disguises.keys().copied().collect();
        targets.sort_unstable();
        others.sort_unstable();
        disguises.sort_unstable();
        Some(SweepView {
            guildleve_id: l.guildleve_id,
            zone_id: l.zone_id,
            aim: l.aim,
            now: l.now,
            targets,
            others,
            disguises,
            marker: l.marker,
            rescuee: l.rescuee,
            holding: l.holding,
            crates: l
                .errand
                .as_ref()
                .map(|e| e.crates.clone())
                .unwrap_or_default(),
            guide: l.errand.as_ref().and_then(|e| e.guide),
        })
    })
}

/// Poke every beast hiding a target of `player_id`'s leve, as the
/// `/poke` emote on each would (GM sweep: `!leve poke`). Returns how many.
pub async fn poke_all(
    player_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Option<&Arc<LuaEngine>>,
) -> usize {
    let hidden = sweep_view(player_id)
        .map(|v| v.disguises)
        .unwrap_or_default();
    for &d in &hidden {
        on_emote(player_id, d, POKE_ANIM, registry, world, db, lua).await;
    }
    hidden.len()
}

/// Send each of `players` the same packets.
async fn send_all(
    registry: &ActorRegistry,
    world: &WorldManager,
    players: &[u32],
    subs: Vec<SubPacket>,
) {
    for &p in players {
        send(registry, world, p, subs.clone()).await;
    }
}

/// Is `player_id` online, in `zone_id`, with a live connection?
async fn in_zone(
    registry: &ActorRegistry,
    world: &WorldManager,
    player_id: u32,
    zone_id: u32,
) -> bool {
    match registry.get(player_id).await {
        Some(h) => h.zone_id == zone_id && world.client(h.session_id).await.is_some(),
        None => false,
    }
}

/// The party members who join a leve `leader` starts: online, in the same
/// zone, within [`PARTY_JOIN_RANGE`] of the leader and not on a leve of
/// their own.
async fn party_joiners(
    leader: u32,
    zone_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
) -> Vec<u32> {
    let Some(lh) = registry.get(leader).await else {
        return Vec::new();
    };
    let at = {
        let c = lh.character.read().await;
        (c.base.position_x, c.base.position_z)
    };
    let mut out = Vec::new();
    for m in crate::parties::others(leader) {
        let Some(h) = registry.get(m).await else {
            continue;
        };
        if !h.is_player() || !in_zone(registry, world, m, zone_id).await || current(m).is_some() {
            continue;
        }
        let near = {
            let c = h.character.read().await;
            ((c.base.position_x - at.0).powi(2) + (c.base.position_z - at.1).powi(2)).sqrt()
                <= PARTY_JOIN_RANGE
        };
        if near {
            out.push(m);
        }
    }
    out
}

async fn send(
    registry: &ActorRegistry,
    world: &WorldManager,
    player_id: u32,
    subs: Vec<SubPacket>,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let Some(client) = world.client(handle.session_id).await else {
        return;
    };
    for mut sub in subs {
        sub.set_target_id(handle.session_id);
        client.send_bytes(sub.to_bytes()).await;
    }
}

async fn message(
    registry: &ActorRegistry,
    world: &WorldManager,
    player_id: u32,
    text_id: u16,
    params: &[LuaParam],
) {
    let sub = if params.is_empty() {
        crate::packets::send::build_game_message_actor1(
            WORLD_MASTER,
            player_id,
            WORLD_MASTER,
            text_id,
            LOG_SYSTEM,
        )
    } else {
        crate::packets::send::build_game_message_actor1_with_params(
            WORLD_MASTER,
            player_id,
            WORLD_MASTER,
            text_id,
            LOG_SYSTEM,
            params,
        )
    };
    send(registry, world, player_id, vec![sub]).await;
}

async fn music(registry: &ActorRegistry, world: &WorldManager, player_id: u32, id: u16) {
    let sub = crate::packets::send::misc::build_set_music(player_id, id, 0);
    send(registry, world, player_id, vec![sub]).await;
}

async fn say(registry: &ActorRegistry, world: &WorldManager, player_id: u32, text: &str) {
    crate::runtime::quest_apply::apply_send_message(
        player_id, LOG_SYSTEM, "", text, registry, world,
    )
    .await;
}

pub(crate) fn gamedata(lua: Option<&Arc<LuaEngine>>, gl_id: u32) -> Option<GuildleveGamedata> {
    lua?.catalogs()
        .guildleves
        .read()
        .ok()
        .and_then(|m| m.get(&gl_id).cloned())
}

/// Put `gl_id` in a free regional leve slot. With `spend`, taking it costs
/// one leve allowance (crate::leve::allowance), and at 0 it is refused with
/// a message; GM grants pass false. False when the player already holds it,
/// every slot is taken or no allowance is left.
pub async fn add(
    player_id: u32,
    gl_id: u32,
    spend: bool,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
) -> bool {
    let Some(handle) = registry.get(player_id).await else {
        return false;
    };
    let mut out_of_allowances = false;
    let (slot, allowances) = {
        let mut c = handle.character.write().await;
        let already = c
            .chara
            .guildleves_regional
            .iter()
            .any(|e| u32::from(e.guildleve_id) == gl_id);
        let slot = (!already)
            .then(|| {
                let held = &c.chara.guildleves_regional;
                (0..SLOTS).find(|s| !held.iter().any(|e| e.slot == *s && e.guildleve_id != 0))
            })
            .flatten();
        // the allowance is only spent once the leve has a slot
        let allowances = match slot {
            Some(_) if spend => {
                let taken =
                    crate::leve::allowance::take_one(&mut c.chara, crate::leve::allowance::now());
                out_of_allowances = taken.is_none();
                taken
            }
            _ => None,
        };
        let slot = slot.filter(|_| !out_of_allowances);
        if let Some(slot) = slot {
            let held = &mut c.chara.guildleves_regional;
            held.retain(|e| e.slot != slot);
            held.push(GuildleveRegionalEntry {
                slot,
                guildleve_id: gl_id as u16,
                abandoned: false,
                completed: false,
            });
        }
        (slot, allowances)
    };
    if out_of_allowances {
        say(
            registry,
            world,
            player_id,
            crate::leve::allowance::NONE_LEFT,
        )
        .await;
        tracing::info!(
            player = player_id,
            gl_id,
            "guildleve refused: no leve allowances"
        );
        return false;
    }
    let Some(slot) = slot else {
        return false;
    };
    if let Some(left) = allowances {
        crate::leve::allowance::save(player_id, left, db).await;
        tracing::info!(
            player = player_id,
            gl_id,
            left = left.0,
            "leve allowance spent"
        );
    }
    if let Err(e) = db.save_guildleve(player_id, gl_id, i32::from(slot)).await {
        tracing::warn!(player = player_id, gl_id, error = %e, "guildleve: save failed");
    }
    send_slot(registry, world, player_id, slot, gl_id as u16).await;
    tracing::info!(player = player_id, gl_id, slot, "guildleve taken");
    true
}

async fn send_slot(
    registry: &ActorRegistry,
    world: &WorldManager,
    player_id: u32,
    slot: u16,
    id: u16,
) {
    let mut b = ActorPropertyPacketBuilder::new(player_id, "work/guildleve");
    b.add_short(&format!("work.guildleveId[{slot}]"), id);
    send(registry, world, player_id, b.done()).await;
}

/// Take `gl_id` out of the player's leve slots.
async fn remove(
    player_id: u32,
    gl_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    // The leves after the freed slot move down one: the journal lists the
    // slots only up to the first empty one (#424).
    let (moved, freed) = {
        let mut c = handle.character.write().await;
        let held = &mut c.chara.guildleves_regional;
        let Some(top) = held
            .iter()
            .any(|e| u32::from(e.guildleve_id) == gl_id)
            .then(|| held.iter().map(|e| e.slot).max().unwrap_or(0))
        else {
            return;
        };
        held.retain(|e| u32::from(e.guildleve_id) != gl_id);
        let moved = crate::gamedata::compact_guildleve_slots(held);
        (moved, (held.len() as u16)..=top)
    };
    if let Err(e) = db.remove_guildleve(player_id, gl_id).await {
        tracing::warn!(player = player_id, gl_id, error = %e, "guildleve: remove failed");
    }
    for &(id, slot) in &moved {
        if let Err(e) = db.move_guildleve_slot(player_id, id, slot).await {
            tracing::warn!(player = player_id, gl_id = id, slot, error = %e, "guildleve: slot move failed");
        }
        send_slot(registry, world, player_id, slot, id).await;
    }
    for slot in freed {
        send_slot(registry, world, player_id, slot, 0).await;
    }
}

fn director_packets(
    leve: &Leve,
    target: &str,
    add: impl FnOnce(&mut ActorPropertyPacketBuilder),
) -> Vec<SubPacket> {
    let mut b = ActorPropertyPacketBuilder::new(leve.director_id, target);
    add(&mut b);
    let _ = leve;
    b.done()
}

/// Gil for completing a leve. The 1.23b data carries no reward amounts, so
/// this is an approximation scaled by level and difficulty.
pub fn reward_gil(level: u16, difficulty: u8) -> i32 {
    let base = 100 + 40 * i32::from(level.max(1));
    base * (4 + i32::from(difficulty.clamp(1, 5))) / 5
}

/// Start the leve `gl_id` the player holds, at `difficulty` (1..=5 stars).
#[allow(clippy::too_many_arguments)]
pub async fn start(
    player_id: u32,
    gl_id: u32,
    difficulty: u8,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Option<&Arc<LuaEngine>>,
    now_ms: u64,
) {
    let Some(gd) = gamedata(lua, gl_id) else {
        tracing::warn!(player = player_id, gl_id, "guildleve: no gamedata");
        return;
    };
    if current(player_id).is_some() {
        say(
            registry,
            world,
            player_id,
            "You are already on a levequest.",
        )
        .await;
        return;
    }
    if !is_supported(&gd) {
        say(
            registry,
            world,
            player_id,
            "This levequest isn't available yet.",
        )
        .await;
        return;
    }
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let zone_id = handle.zone_id;
    let held = {
        let c = handle.character.read().await;
        c.chara
            .guildleves_regional
            .iter()
            .any(|e| u32::from(e.guildleve_id) == gl_id)
    };
    if !held {
        tracing::warn!(
            player = player_id,
            gl_id,
            "guildleve: start without holding it"
        );
        return;
    }
    let difficulty = difficulty.clamp(1, 5);

    // Ground spots: the monster spawn point nearest the camp (but not on
    // top of it), then the spawn points around that one.
    let camp = match db.aetheryte_spot(gd.aetheryte).await {
        Ok(Some((z, x, y, zz))) if z == zone_id => (x, y, zz),
        _ => {
            let c = handle.character.read().await;
            (c.base.position_x, c.base.position_y, c.base.position_z)
        }
    };
    let all_points = db.battlenpc_spawn_points(zone_id).await.unwrap_or_default();
    let points = at_camp_height(all_points.clone(), camp);
    // Clear of the zone's aggressive open-world monsters (#840): the spawn
    // point nearest the camp that none of them would notice a player at,
    // else clear ground moved off the nearest one.
    let hostile = db
        .battlenpc_hostile_points(zone_id)
        .await
        .unwrap_or_default();
    let floors_at = zone_floors(world, zone_id).await;
    let (center, center_from) = placement::pick_center(
        center_points(&all_points, &points, camp, &floors_at),
        camp,
        MIN_CAMP_DISTANCE,
        &hostile,
        &floors_at,
    );
    if center_from != placement::CenterFrom::SpawnPoint {
        tracing::info!(
            gl_id,
            zone = zone_id,
            ?center,
            ?center_from,
            "guildleve: no spawn point clear of aggressive monsters for the center"
        );
    }
    let spots = leve_spots(
        gl_id,
        center,
        &points,
        camp,
        &hostile,
        MAX_UP,
        placement::TARGET_SPACING,
        &floors_at,
    )
    .spots;

    let field = match field_harvest_type(&gd) {
        Some(harvest_type) => {
            let points = field_points(zone_id, harvest_type, camp, db, world).await;
            if points.is_empty() {
                tracing::info!(
                    player = player_id,
                    gl_id = gd.id,
                    zone = zone_id,
                    "fieldcraft leve has no gathering points"
                );
                say(
                    registry,
                    world,
                    player_id,
                    "There are no gathering points for this levequest here yet.",
                )
                .await;
                return;
            }
            Some(FieldRun {
                points,
                current: 0,
                procure: gd.objective == OBJECTIVE_PROCURE,
            })
        }
        None => None,
    };
    let center = field.as_ref().map_or(center, |f| f.points[0].1);

    let necrologos = gd.plate_id == PLATE_NECROLOGOS;
    let mut classes = [0u32; 4];
    let mut targets = [0u32; 4];
    let errand_kind = errand::errand_kind(&gd);
    if field.is_some() || errand_kind.is_some() {
        // gathering points or an errand, no monsters to defeat
    } else if necrologos || (0..4).any(|i| carried_by_local_beasts(&gd, i)) {
        // each page's beast: the leve's own mob, or a monster of the area
        // around the leve spot near its level (a different one per page)
        let monsters = db.zone_monsters(zone_id).await.unwrap_or_default();
        let local = pick_beasts(&monsters, center, u32::from(gd.level), 3);
        for i in (0..4)
            .filter(|&i| carried_by_local_beasts(&gd, i) || (!necrologos && gd.aim_num[i] > 0))
        {
            targets[i] = if necrologos {
                gd.mobs[i]
            } else {
                target_of(&gd, i)
            };
            classes[i] = if targets[i] != 0 {
                db.monster_class_for_name(targets[i])
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or(0)
            } else {
                local.get(i % local.len().max(1)).copied().unwrap_or(0)
            };
        }
    } else if errand_kind.is_none() {
        for i in 0..4 {
            if gd.aim_num[i] <= 0 {
                continue;
            }
            targets[i] = target_of(&gd, i);
            classes[i] = db
                .monster_class_for_name(targets[i])
                .await
                .ok()
                .flatten()
                .unwrap_or(0);
        }
        if (0..4).any(|i| gd.aim_num[i] > 0 && classes[i] == 0) {
            let mut decoys = Vec::new();
            for &m in gd.mobs.iter().filter(|&&m| m != 0) {
                if let Ok(Some(c)) = db.monster_class_for_name(m).await {
                    decoys.push(c);
                }
            }
            let monsters = db.zone_monsters(zone_id).await.unwrap_or_default();
            let local = pick_beasts(&monsters, center, u32::from(gd.level), 1);
            let found = classes;
            for i in (0..4).filter(|&i| gd.aim_num[i] > 0 && found[i] == 0) {
                classes[i] = stand_in(&found, &decoys, &local);
                tracing::info!(
                    gl_id,
                    target = targets[i],
                    stand_in = classes[i],
                    "guildleve: target has no monster model; a stand-in appears"
                );
            }
        }
    }
    let director_id = (6 << 28)
        | (zone_id << 19)
        | (NEXT_DIRECTOR.fetch_add(1, std::sync::atomic::Ordering::Relaxed) & 0x7_FFFF);
    let time_limit_ms = u64::from(gd.time_limit.max(1)) * 60_000;
    let members = party_joiners(player_id, zone_id, registry, world).await;
    let start_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or_default();
    let mut leve = Leve {
        owner: player_id,
        holder: player_id,
        members,
        guildleve_id: gl_id,
        difficulty,
        zone_id,
        director_id,
        // the client's difficulty menu: each star past the first is enemy level +3
        monster_level: monster_level_at(u32::from(gd.level.max(1)), difficulty),
        aim: if let Some(kind) = errand_kind {
            errand::aim(&gd, kind)
        } else if necrologos {
            // the pages, then the tome (one, destroyed when they're in)
            std::array::from_fn(|i| match i {
                3 => 1,
                _ if is_page(&gd, i) => gd.aim_num[i],
                _ => 0,
            })
        } else {
            gd.aim_num.map(|a| a.max(0))
        },
        now: [0; 4],
        targets,
        classes,
        spawned: HashMap::new(),
        spots,
        next_spot: 0,
        spot_of: HashMap::new(),
        reward_gil: reward_gil(gd.level, difficulty),
        phase: Phase::Running {
            deadline_ms: now_ms + time_limit_ms,
        },
        class: director_class(&gd),
        start_secs,
        marker: center,
        necrologos,
        staged: gd.plate_id == PLATE_CHASE,
        disguises: HashMap::new(),
        disguise_classes: Vec::new(),
        reveal_on_hit: gd.plate_id == PLATE_VERACITY,
        camp,
        points: points.clone(),
        hostile,
        dropped: Vec::new(),
        back_since: HashMap::new(),
        tutorial: TUTORIALS.contains(&gl_id),
        told_nearby: false,
        rescuee: None,
        npc_hp: 100,
        ambush: Vec::new(),
        hold: None,
        hold_classes: Vec::new(),
        hold_waves: HoldWaves::default(),
        holding: false,
        hold_end_ms: 0,
        hold_offset: 0,
        sponsor: crate::leve::faction::completion_credits(&gd),
        field,
        errand: None,
    };
    if let Some(hold) = gd.survive.clone().filter(|_| gd.plate_id == PLATE_SURVIVE) {
        for wave in &hold.waves {
            let class = db
                .monster_class_for_name(wave.mob)
                .await
                .ok()
                .flatten()
                .unwrap_or(0);
            leve.hold_classes.push(class);
        }
        if leve.hold_classes.is_empty() || leve.hold_classes.contains(&0) {
            say(
                registry,
                world,
                player_id,
                "This levequest's targets couldn't be found.",
            )
            .await;
            return;
        }
        leve.hold = Some(hold);
        leve.holding = true;
    }
    for i in 0..4 {
        if leve.field.is_none()
            && errand_kind.is_none()
            && leve.aim[i] > 0
            && classes[i] == 0
            && !(necrologos && i == 3)
        {
            tracing::warn!(
                gl_id,
                target = targets[i],
                "guildleve: no monster class for target; objective dropped"
            );
            leve.aim[i] = 0;
        }
    }
    // (a horde Survive leve has no targets: its hold is the task)
    if let Some(kind) = errand_kind
        && !errand::setup(&mut leve, &gd, kind, &points, registry, world, db, lua).await
    {
        say(
            registry,
            world,
            player_id,
            "There is no place for this levequest here yet.",
        )
        .await;
        return;
    }
    if leve.hold.is_none()
        && leve.field.is_none()
        && errand_kind.is_none()
        && leve
            .aim
            .iter()
            .zip(leve.classes)
            .all(|(a, c)| *a == 0 || c == 0)
    {
        say(
            registry,
            world,
            player_id,
            "This levequest's targets couldn't be found.",
        )
        .await;
        return;
    }

    // Director actor first: the tracker and the start texts point at it.
    let Some(spawn) = director_spawn(&leve, world).await else {
        return;
    };
    // Everyone on it gets the director, the start texts and the tracker:
    // the leader and the party members who came along.
    let everyone = leve.participants();
    send_all(registry, world, &everyone, spawn).await;
    let anim =
        crate::director::guildleve::guildleve_start_animation(gd.border_id, gd.plate_id, false);
    let tune = crate::director::guildleve::GuildleveLocationMusic::pick(u32::from(gd.location));
    for &p in &everyone {
        message(
            registry,
            world,
            p,
            TEXT_STARTED,
            &[LuaParam::Int32(gl_id as i32), LuaParam::Actor(player_id)],
        )
        .await;
        let anim_sub = crate::packets::send::actor::build_play_animation_on_actor(p, anim);
        send(registry, world, p, vec![anim_sub]).await;
        if let Some(m) = tune {
            music(registry, world, p, m).await;
        }
        message(
            registry,
            world,
            p,
            TEXT_BEGIN,
            &[
                LuaParam::Int32(gl_id as i32),
                LuaParam::Int32(i32::from(difficulty)),
            ],
        )
        .await;
        message(
            registry,
            world,
            p,
            TEXT_TIME_LIMIT,
            &[LuaParam::Int32(gd.time_limit as i32)],
        )
        .await;
        if leve.tutorial {
            message(registry, world, p, TEXT_TUTORIAL_INTRO, &[]).await;
            message(registry, world, p, TEXT_TUTORIAL_MINIMAP, &[]).await;
        }
    }

    send_all(registry, world, &everyone, tracker_state(&leve)).await;

    if gd.plate_id == PLATE_RESCUE {
        start_rescue(&mut leve, &gd, center, registry, world, db, lua).await;
        log_start(&leve, center);
        with_active(|a| a.push(leve));
        return;
    }
    if leve.field.is_some() || leve.errand.is_some() {
        let center = leve.marker;
        log_start(&leve, center);
        with_active(|a| a.push(leve));
        return;
    }
    if leve.holding {
        // the targets wait for the hold to end
        log_start(&leve, center);
        with_active(|a| a.push(leve));
        return;
    }

    // Targets: up to MAX_UP of each objective, plus decoys for mobs that
    // don't count. Disguised targets start as local beasts, with as many
    // plain ones among them.
    if gd.plate_id == PLATE_DISGUISED {
        let monsters = db.zone_monsters(zone_id).await.unwrap_or_default();
        leve.disguise_classes = pick_beasts(&monsters, center, u32::from(gd.level), 3);
    }
    if let Some(mob) = veracity_disguise(gd.plate_id, &gd.mobs)
        && let Ok(Some(class_id)) = db.monster_class_for_name(mob).await
    {
        leve.disguise_classes = vec![class_id];
    }
    // (class, objective it counts for, objective it hides)
    let mut wave: Vec<(u32, Option<usize>, Option<usize>)> = Vec::new();
    let first_stage = stage(&leve.aim, &leve.now);
    for i in 0..4 {
        if leve.classes[i] == 0 || (leve.staged && first_stage != Some(i)) {
            continue;
        }
        for k in 0..(leve.aim[i] as usize).min(MAX_UP) {
            if leve.disguise_classes.is_empty() {
                wave.push((leve.classes[i], Some(i), None));
            } else {
                // a plain beast and one hiding the target, in turn
                let n = leve.disguise_classes.len();
                let (hide, plain) = (
                    leve.disguise_classes[k % n],
                    leve.disguise_classes[(k + 1) % n],
                );
                if k % 2 == 0 {
                    wave.push((hide, None, Some(i)));
                    wave.push((plain, None, None));
                } else {
                    wave.push((plain, None, None));
                    wave.push((hide, None, Some(i)));
                }
            }
        }
    }
    for (j, &mob) in gd.mobs.iter().enumerate() {
        if mob == 0 || leve.targets.contains(&mob) || gd.mobs[..j].contains(&mob) {
            continue;
        }
        if let Ok(Some(class_id)) = db.monster_class_for_name(mob).await {
            for _ in 0..EXTRAS {
                wave.push((class_id, None, None));
            }
        }
    }
    // one spot each, spaced so they can be pulled one at a time (#836):
    // past sight range when any of them is aggressive (#840)
    let mut widest = placement::TARGET_SPACING;
    for &(class_id, _, _) in &wave {
        if db.monster_class_aggressive(class_id).await.unwrap_or(false) {
            widest = placement::SIGHT_SPACING;
            break;
        }
    }
    let mut spots = leve_spots(
        leve.guildleve_id,
        center,
        &leve.points,
        leve.camp,
        &leve.hostile,
        wave.len(),
        widest,
        &floors_at,
    );
    if leve.disguise_classes.is_empty()
        && let Some(up) = solo_up(&leve, center, spots.spacing, wave.len(), &floors_at)
    {
        wave = solo_wave(wave, up);
        spots = leve_spots(
            leve.guildleve_id,
            center,
            &leve.points,
            leve.camp,
            &leve.hostile,
            wave.len(),
            widest,
            &floors_at,
        );
    }
    leve.spots = spots.spots;
    leve.next_spot = 0;
    for (class_id, objective, hides) in wave {
        if let Some(actor_id) =
            spawn_one(&mut leve, class_id, None, None, registry, world, db, lua).await
        {
            leve.spawned.insert(actor_id, objective);
            if let Some(i) = hides {
                leve.disguises.insert(actor_id, i);
            }
        }
    }
    log_start(&leve, center);
    with_active(|a| a.push(leve));
}

fn log_start(leve: &Leve, center: (f32, f32, f32)) {
    tracing::info!(
        player = leve.owner,
        gl_id = leve.guildleve_id,
        difficulty = leve.difficulty,
        zone_id = leve.zone_id,
        director = format!("0x{:08X}", leve.director_id),
        party = ?leve.members,
        targets = leve.spawned.len(),
        actors = ?leve
            .spawned
            .keys()
            .map(|a| format!("0x{a:08X}"))
            .collect::<Vec<_>>(),
        center = ?center,
        disguises = ?leve
            .disguises
            .keys()
            .map(|a| format!("0x{a:08X}"))
            .collect::<Vec<_>>(),
        rescuee = ?leve.rescuee.map(|a| format!("0x{a:08X}")),
        "battle leve started"
    );
}

/// The guildleve director actor's spawn packets.
async fn director_spawn(leve: &Leve, world: &WorldManager) -> Option<Vec<SubPacket>> {
    let (zone_name, zone_actor) = {
        let z = world.zone(leve.zone_id).await?;
        let z = z.read().await;
        (z.core.zone_name.clone(), z.core.actor_id)
    };
    let class_path = format!("/Director/Guildleve/{}", leve.class);
    Some(crate::world_manager::build_director_spawn_subpackets_with(
        leve.director_id,
        zone_actor,
        &class_path,
        leve.class,
        &zone_name,
        &[
            LuaParam::Int32(DIRECTOR_KIND),
            LuaParam::Int32(leve.guildleve_id as i32),
            LuaParam::Int32(6),
            LuaParam::Int32(0),
            LuaParam::Int32(0),
            LuaParam::Int32(0),
        ],
    ))
}

/// The tracker's state: start time (the client counts the timer down from
/// it), objectives with what's done so far, and the target marker.
fn tracker_state(leve: &Leve) -> Vec<SubPacket> {
    let mut subs = director_packets(leve, "guildleveWork/start", |b| {
        b.add_int("guildleveWork.startTime", leve.start_secs);
    });
    subs.extend(director_packets(leve, "guildleveWork/infoVariable", |b| {
        for i in 0..4 {
            if leve.class == RESCUE_CLASS {
                // one line, the person's health bar (work.npcHP)
                if i == 0 {
                    b.add_byte("guildleveWork.uiState[0]", 1);
                }
            } else if leve.aim[i] != 0 {
                b.add_byte(&format!("guildleveWork.aimNum[{i}]"), leve.aim[i] as u8);
                b.add_byte(
                    &format!("guildleveWork.uiState[{i}]"),
                    if leve.holding {
                        0
                    } else {
                        ui_state(leve.staged, &leve.aim, &leve.now, i)
                    },
                );
                if leve.now[i] != 0 {
                    b.add_byte(&format!("guildleveWork.aimNumNow[{i}]"), leve.now[i] as u8);
                }
            }
        }
    }));
    // Hunt and Detect trackers have a fifth line (an item or a count of
    // targets found) read from `work.searchNumber` / `work.detectNumber`;
    // the client hides it at -1. Nothing here fills it, so hide it rather
    // than show an empty "[en] 0".
    if let Some(field) = extra_line_field(leve.class) {
        subs.extend(director_packets(leve, "work/info", |b| {
            b.add_byte(field, (-1i8) as u8);
        }));
    }
    if let Some((done, max)) = round_line(leve.class, &leve.aim, &leve.now) {
        subs.extend(director_packets(leve, "work/info", |b| {
            b.add_byte("work.roundNumber", done);
            b.add_byte("work.roundNumberMax", max);
        }));
    }
    if leve.class == RESCUE_CLASS {
        subs.extend(npc_hp_packets(leve, leve.npc_hp));
    }
    if leve.hold.is_some() {
        subs.extend(survive_packets(leve));
    }
    subs.extend(director_packets(leve, "guildleveWork/marker", |b| {
        b.add_float("guildleveWork.markerX[0]", leve.marker.0);
        b.add_float("guildleveWork.markerY[0]", leve.marker.1);
        b.add_float("guildleveWork.markerZ[0]", leve.marker.2);
    }));
    subs
}

/// The Survive director's countdown line: the hold's length, frozen
/// (`surviveStop`) until a player reaches the spot, counting from
/// `surviveStartTime` (seconds after the leve's start); 0 once it's over.
fn survive_packets(leve: &Leve) -> Vec<SubPacket> {
    let seconds = leve.hold.as_ref().map_or(0, |h| h.seconds);
    director_packets(leve, "work/info", |b| {
        b.add_byte(
            "work.surviveStop",
            u8::from(leve.holding && leve.hold_end_ms == 0),
        );
        b.add_short(
            "work.surviveTime",
            if leve.holding {
                seconds.min(u32::from(u16::MAX)) as u16
            } else {
                0
            },
        );
        b.add_short("work.surviveStartTime", leve.hold_offset);
    })
}

/// A Survive leve's second: the hold starts when a player reaches the
/// spot; while it lasts the hold monsters are kept up and set on the
/// players; when it ends they go and the targets appear.
async fn hold_tick(
    leve: &Leve,
    now_ms: u64,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Option<&Arc<LuaEngine>>,
) {
    let Some(hold) = leve.hold.clone() else {
        return;
    };
    let mut leve = leve.clone();
    let mut new: Vec<(u32, Option<usize>)> = Vec::new();
    if leve.hold_end_ms == 0 {
        let mut arrived = false;
        for p in leve.participants() {
            if let Some(q) = position(registry, p).await
                && ((q.0 - leve.marker.0).powi(2) + (q.2 - leve.marker.2).powi(2)).sqrt()
                    <= HOLD_NOTICE
            {
                arrived = true;
            }
        }
        if !arrived {
            return;
        }
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as u32)
            .unwrap_or_default();
        leve.hold_end_ms = now_ms + u64::from(hold.seconds) * 1000;
        // the first wave comes at once
        leve.hold_waves.due_ms = Some(now_ms);
        leve.hold_offset = now_secs
            .saturating_sub(leve.start_secs)
            .min(u32::from(u16::MAX)) as u16;
        send_all(
            registry,
            world,
            &leve.participants(),
            survive_packets(&leve),
        )
        .await;
        tracing::info!(
            gl_id = leve.guildleve_id,
            seconds = hold.seconds,
            recorded = hold.recorded,
            "battle leve hold started"
        );
    }
    if now_ms < leve.hold_end_ms {
        // the waves: a group at a time, its members a few seconds apart
        let alive = leve.spawned.values().filter(|o| o.is_none()).count();
        let people = leve.participants().len();
        let (waves, join) = hold_step(leve.hold_waves, alive, now_ms, people, &hold.waves);
        leve.hold_waves = waves;
        if let Some(w) = join {
            let at = placement::ring_spot(leve.marker, HOLD_RING, leve.next_spot, &leve.hostile);
            leve.next_spot += 1;
            let class_id = leve.hold_classes[w];
            if let Some(actor_id) = spawn_one(
                &mut leve,
                class_id,
                Some(at),
                None,
                registry,
                world,
                db,
                lua,
            )
            .await
            {
                leve.spawned.insert(actor_id, None);
                new.push((actor_id, None));
            }
        }
        set_on(&leve, leve.owner, registry).await;
        store_hold(&leve, &new, &[]);
        return;
    }
    // the hold is over: its monsters go, the targets come
    let gone: Vec<u32> = leve
        .spawned
        .iter()
        .filter(|(_, o)| o.is_none())
        .map(|(id, _)| *id)
        .collect();
    for &actor_id in &gone {
        crate::runtime::quest_apply::apply_despawn_actor(leve.zone_id, actor_id, registry, world)
            .await;
    }
    leve.spawned.retain(|_, o| o.is_some());
    leve.holding = false;
    for i in 0..4 {
        if leve.classes[i] == 0 {
            continue;
        }
        for k in 0..(leve.aim[i] as usize).min(MAX_UP) {
            let angle = (k + 4 * i) as f32 * 1.3;
            let at = (
                leve.marker.0 + 4.0 * angle.sin(),
                leve.marker.1,
                leve.marker.2 + 4.0 * angle.cos(),
            );
            let class_id = leve.classes[i];
            if let Some(actor_id) = spawn_one(
                &mut leve,
                class_id,
                Some(at),
                None,
                registry,
                world,
                db,
                lua,
            )
            .await
            {
                leve.spawned.insert(actor_id, Some(i));
                new.push((actor_id, Some(i)));
            }
        }
    }
    send_all(registry, world, &leve.participants(), tracker_state(&leve)).await;
    set_on(&leve, leve.owner, registry).await;
    store_hold(&leve, &new, &gone);
    if leve.classes.iter().all(|&c| c == 0) {
        // a horde leve: holding the area was the whole task
        tracing::info!(
            gl_id = leve.guildleve_id,
            "battle leve hold over: no targets, won"
        );
        complete(leve.owner, registry, world, db, now_ms).await;
        return;
    }
    tracing::info!(
        gl_id = leve.guildleve_id,
        targets = ?leve
            .spawned
            .keys()
            .map(|a| format!("0x{a:08X}"))
            .collect::<Vec<_>>(),
        "battle leve hold over"
    );
}

/// Write a hold's progress back to the running leve: its timing, the
/// actors it spawned and the ones it took away.
/// Where a Survive hold's waves stand: how many have started, how many of
/// the current one are still to join and when the next joins, and when the
/// next wave comes (`None` while one is still up).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct HoldWaves {
    started: usize,
    pending: u8,
    next_ms: u64,
    due_ms: Option<u64>,
}

/// How many of a wave come for `people` on the leve: one at a time for
/// one person, the group's middle size for two, the largest for three or
/// more. Two face at most 3 at once (#821; the scaling is ours, the 1.0
/// guides give the party-sized groups).
fn wave_size(wave: crate::gamedata::SurviveWave, people: usize) -> u8 {
    let lo = wave.min.max(1);
    let hi = wave.max.max(lo);
    match people {
        0 | 1 => 1,
        2 => (lo + hi).div_ceil(2).min(3),
        _ => hi,
    }
}

/// A Survive hold's next second: whether a monster joins (the index of
/// its wave) and where the waves stand after. A wave's members join
/// [`HOLD_JOIN_MS`] apart; the next wave, the waves in turn, comes
/// [`hold_wave_gap_ms`] after the last of the one before is down.
fn hold_step(
    mut w: HoldWaves,
    alive: usize,
    now_ms: u64,
    people: usize,
    waves: &[crate::gamedata::SurviveWave],
) -> (HoldWaves, Option<usize>) {
    if waves.is_empty() {
        return (w, None);
    }
    let current = w.started.saturating_sub(1) % waves.len();
    if w.pending > 0 {
        if now_ms < w.next_ms {
            return (w, None);
        }
        w.pending -= 1;
        w.next_ms = now_ms + HOLD_JOIN_MS;
        return (w, Some(current));
    }
    if alive > 0 {
        return (w, None);
    }
    match w.due_ms {
        None => {
            w.due_ms = Some(now_ms + hold_wave_gap_ms(people));
            (w, None)
        }
        Some(due) if now_ms >= due => {
            let next = w.started % waves.len();
            w.started += 1;
            w.due_ms = None;
            w.pending = wave_size(waves[next], people) - 1;
            w.next_ms = now_ms + HOLD_JOIN_MS;
            (w, Some(next))
        }
        Some(_) => (w, None),
    }
}

fn store_hold(leve: &Leve, new: &[(u32, Option<usize>)], gone: &[u32]) {
    with_active(|a| {
        if let Some(l) = a.iter_mut().find(|l| l.director_id == leve.director_id) {
            l.holding = leve.holding;
            l.hold_end_ms = leve.hold_end_ms;
            l.hold_offset = leve.hold_offset;
            l.hold_waves = leve.hold_waves;
            l.next_spot = leve.next_spot;
            for id in gone {
                l.spawned.remove(id);
            }
            for (id, o) in new {
                l.spawned.insert(*id, *o);
            }
        }
    });
}

/// Everyone on a leve is down.
async fn all_down(leve: &Leve, registry: &ActorRegistry) -> bool {
    for p in leve.participants() {
        if let Some(h) = registry.get(p).await {
            let c = h.character.read().await;
            if c.chara.hp > 0 && c.base.current_main_state != crate::actor::MAIN_STATE_DEAD {
                return false;
            }
        }
    }
    true
}

/// A tutorial says "your target is nearby" the first time a player of it
/// comes within [`TUTORIAL_NEAR`] of a target.
async fn tell_nearby(leve: &Leve, registry: &ActorRegistry, world: &WorldManager) {
    let mut targets = Vec::new();
    for &actor_id in leve.spawned.keys() {
        if let Some(h) = registry.get(actor_id).await {
            let c = h.character.read().await;
            targets.push((c.base.position_x, c.base.position_z));
        }
    }
    let mut near = Vec::new();
    for p in leve.participants() {
        let Some(h) = registry.get(p).await else {
            continue;
        };
        let (x, z) = {
            let c = h.character.read().await;
            (c.base.position_x, c.base.position_z)
        };
        if targets
            .iter()
            .any(|t| ((t.0 - x).powi(2) + (t.1 - z).powi(2)).sqrt() <= TUTORIAL_NEAR)
        {
            near.push(p);
        }
    }
    if near.is_empty() {
        return;
    }
    with_active(|a| {
        if let Some(l) = a.iter_mut().find(|l| l.director_id == leve.director_id) {
            l.told_nearby = true;
        }
    });
    for p in leve.participants() {
        message(registry, world, p, TEXT_TUTORIAL_NEARBY, &[]).await;
    }
}

/// The rescue director's health bar for the person to rescue (percent).
fn npc_hp_packets(leve: &Leve, pct: u8) -> Vec<SubPacket> {
    director_packets(leve, "work/info", |b| {
        b.add_byte("work.npcHP", pct);
    })
}

/// A rescue's spawns: the person to rescue at the leve spot, on the
/// players' side, and the local beasts that set on them when a player
/// arrives ([`ambush`]). The beasts are the objective; the person counts
/// for nothing.
async fn start_rescue(
    leve: &mut Leve,
    gd: &GuildleveGamedata,
    center: (f32, f32, f32),
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Option<&Arc<LuaEngine>>,
) {
    let person = leve.classes[0];
    leve.rescuee = spawn_one(
        leve,
        person,
        Some(center),
        Some(RESCUEE_HP),
        registry,
        world,
        db,
        lua,
    )
    .await;
    if let Some(person) = leve.rescuee
        && let Some(h) = registry.get(person).await
    {
        // they don't fight: the player has to put the beasts down
        let mut c = h.character.write().await;
        if let Some(ctrl) = c.ai_container.controller.as_mut() {
            ctrl.auto_attack_enabled = false;
            ctrl.casting_enabled = false;
            ctrl.weapon_skill_enabled = false;
            ctrl.battle.neutral = true;
            ctrl.battle.skills.clear();
            ctrl.battle.spells.clear();
        }
    }
    let monsters = db.zone_monsters(leve.zone_id).await.unwrap_or_default();
    let beasts = pick_beasts(&monsters, center, u32::from(gd.level), 2);
    let n = if beasts.is_empty() {
        0
    } else {
        RESCUE_ATTACKERS + usize::from(leve.difficulty)
    };
    leve.aim = [n as i8, 0, 0, 0];
    leve.classes = [beasts.first().copied().unwrap_or(0), 0, 0, 0];
    leve.ambush = (0..n).map(|k| beasts[k % beasts.len()]).collect();
}

/// The beasts appear around the person and set on them.
async fn ambush(
    leve: &Leve,
    person: u32,
    at: (f32, f32, f32),
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Option<&Arc<LuaEngine>>,
) {
    let mut leve = leve.clone();
    let n = leve.ambush.len();
    let mut up = Vec::new();
    for (k, class_id) in std::mem::take(&mut leve.ambush).into_iter().enumerate() {
        let angle = k as f32 * std::f32::consts::TAU / n as f32;
        let spot = (
            at.0 + RESCUE_RING * angle.sin(),
            at.1,
            at.2 + RESCUE_RING * angle.cos(),
        );
        if let Some(actor_id) = spawn_one(
            &mut leve,
            class_id,
            Some(spot),
            None,
            registry,
            world,
            db,
            lua,
        )
        .await
        {
            leve.spawned.insert(actor_id, Some(0));
            up.push(actor_id);
        }
    }
    with_active(|a| {
        if let Some(l) = a.iter_mut().find(|l| l.director_id == leve.director_id) {
            l.ambush.clear();
            l.next_spot = leve.next_spot;
            for &actor_id in &up {
                l.spawned.insert(actor_id, Some(0));
            }
        }
    });
    tracing::info!(
        gl_id = leve.guildleve_id,
        person = format!("0x{person:08X}"),
        beasts = ?up.iter().map(|a| format!("0x{a:08X}")).collect::<Vec<_>>(),
        "battle leve rescue ambush"
    );
    set_on(&leve, person, registry).await;
}

/// The beasts of the leve that aren't fighting set on `person`.
async fn set_on(leve: &Leve, person: u32, registry: &ActorRegistry) {
    for &actor_id in leve.spawned.keys() {
        if let Some(h) = registry.get(actor_id).await {
            let mut c = h.character.write().await;
            if !c.ai_container.is_engaged() && c.hate.most_hated().is_none() {
                c.hate.update_hate(person, 1);
            }
        }
    }
}

/// An idle leve target with a leve member within `NOTICE_RANGE` on the
/// ground plane goes for them: a target on a rise or ledge the player
/// can't climb comes down to the fight instead of waiting out the timer
/// (#420). One a leve member is attacking goes for them from as far as
/// `PULL_RANGE`: a target on a rise the player can only get 20-odd
/// yalms from never came within the notice range (#775).
async fn close_in(leve: &Leve, here: &[u32], registry: &ActorRegistry) {
    let mut people = Vec::new();
    for &p in here {
        if let Some(h) = registry.get(p).await {
            let c = h.character.read().await;
            if c.chara.hp > 0 {
                // the target of the member's Attack state, if they're fighting
                let attacking = c
                    .ai_container
                    .state_stack()
                    .iter()
                    .rev()
                    .find(|s| s.kind == crate::battle::state::BattleStateKind::Attack)
                    .map(|s| s.target_actor_id)
                    .filter(|id| *id != 0);
                people.push((p, c.base.position_x, c.base.position_z, attacking));
            }
        }
    }
    if people.is_empty() {
        return;
    }
    // counted targets only: a Detect leve's decoys stay put
    for (&actor_id, _) in leve.spawned.iter().filter(|(_, line)| line.is_some()) {
        let Some(h) = registry.get(actor_id).await else {
            continue;
        };
        let mut c = h.character.write().await;
        if c.chara.hp <= 0 || c.ai_container.is_engaged() || c.hate.most_hated().is_some() {
            continue;
        }
        let (x, z) = (c.base.position_x, c.base.position_z);
        if let Some(&(p, _, _, _)) = people
            .iter()
            .filter(|(_, px, pz, attacking)| {
                goes_for((x, z), (*px, *pz), *attacking == Some(actor_id))
            })
            .min_by(|a, b| {
                let d = |q: &(u32, f32, f32, Option<u32>)| (q.1 - x).powi(2) + (q.2 - z).powi(2);
                d(a).total_cmp(&d(b))
            })
        {
            c.hate.update_hate(p, 1);
        }
    }
}

/// How near (yalms, ground plane) a leve member comes before an idle
/// target goes for them.
const NOTICE_RANGE: f32 = 12.0;

fn noticed(beast: (f32, f32), person: (f32, f32)) -> bool {
    ((beast.0 - person.0).powi(2) + (beast.1 - person.1).powi(2)).sqrt() <= NOTICE_RANGE
}

/// How far (yalms, ground plane) a leve target a member is attacking
/// comes from to fight them: the leve's own range (`MAX_SPOT_RANGE`).
const PULL_RANGE: f32 = MAX_SPOT_RANGE;

/// Whether an idle target goes for a person: they're within the notice
/// range, or they're attacking it from within `PULL_RANGE`.
fn goes_for(beast: (f32, f32), person: (f32, f32), attacked_by_them: bool) -> bool {
    noticed(beast, person)
        || (attacked_by_them
            && ((beast.0 - person.0).powi(2) + (beast.1 - person.1).powi(2)).sqrt() <= PULL_RANGE)
}

/// A rescue's second: the beasts appear when a player comes near the
/// person; then the person's health bar follows their HP, and when they
/// fall the leve fails, else the idle beasts go for them again.
async fn rescue_tick(
    leve: &Leve,
    person: u32,
    now_ms: u64,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Option<&Arc<LuaEngine>>,
) {
    if !leve.ambush.is_empty() {
        // waiting for a player to find them
        let Some(at) = position(registry, person).await else {
            return;
        };
        for p in leve.participants() {
            if let Some(q) = position(registry, p).await
                && ((q.0 - at.0).powi(2) + (q.2 - at.2).powi(2)).sqrt() <= RESCUE_NOTICE
            {
                ambush(leve, person, at, registry, world, db, lua).await;
                break;
            }
        }
        return;
    }
    let pct = match registry.get(person).await {
        Some(h) => {
            let c = h.character.read().await;
            npc_hp_percent(
                c.chara.hp,
                c.chara.max_hp,
                c.base.current_main_state == crate::actor::MAIN_STATE_DEAD,
            )
        }
        None => 0,
    };
    if pct != leve.npc_hp {
        with_active(|a| {
            if let Some(l) = a.iter_mut().find(|l| l.director_id == leve.director_id) {
                l.npc_hp = pct;
            }
        });
        send_all(
            registry,
            world,
            &leve.participants(),
            npc_hp_packets(leve, pct),
        )
        .await;
    }
    if pct > 0 {
        set_on(leve, person, registry).await;
        return;
    }
    let here = present(leve, registry, world).await;
    if let Some(ended) = finish(leve.owner, now_ms) {
        wrap_up(&ended, registry, world, db).await;
        for &p in &here {
            say(
                registry,
                world,
                p,
                "The one you came to rescue has fallen. The levequest has failed.",
            )
            .await;
        }
        tracing::info!(
            player = leve.owner,
            gl_id = leve.guildleve_id,
            "battle leve failed: the rescuee fell"
        );
    }
}

async fn position(registry: &ActorRegistry, actor_id: u32) -> Option<(f32, f32, f32)> {
    let h = registry.get(actor_id).await?;
    let c = h.character.read().await;
    Some((c.base.position_x, c.base.position_y, c.base.position_z))
}

/// Health as the rescue bar shows it: 0 only when down, else at least 1.
fn npc_hp_percent(hp: i16, max_hp: i16, dead: bool) -> u8 {
    if dead || hp <= 0 {
        return 0;
    }
    let max = i32::from(max_hp.max(1));
    ((i32::from(hp) * 100 + max - 1) / max).clamp(1, 100) as u8
}

/// Up to `n` different monster classes for a Necrologos leve's pages: the
/// area's monsters whose level range is closest to the leve's, nearest the
/// leve spot first. `monsters` is (class, min level, max level, spawn spot).
fn pick_beasts(
    monsters: &[crate::database::ZoneMonster],
    center: (f32, f32, f32),
    level: u32,
    n: usize,
) -> Vec<u32> {
    let gap = |lo: u32, hi: u32| {
        if level < lo {
            lo - level
        } else {
            level.saturating_sub(hi)
        }
    };
    let mut best: HashMap<u32, (u32, f32)> = HashMap::new();
    for &(class, lo, hi, (x, _, z)) in monsters {
        let score = (
            gap(lo, hi),
            ((x - center.0).powi(2) + (z - center.2).powi(2)).sqrt(),
        );
        best.entry(class)
            .and_modify(|b| {
                if score.0 < b.0 || (score.0 == b.0 && score.1 < b.1) {
                    *b = score;
                }
            })
            .or_insert(score);
    }
    let mut ranked: Vec<(u32, (u32, f32))> = best.into_iter().collect();
    ranked.sort_by(|a, b| {
        a.1.0
            .cmp(&b.1.0)
            .then(a.1.1.total_cmp(&b.1.1))
            .then(a.0.cmp(&b.0))
    });
    ranked.into_iter().take(n).map(|(c, _)| c).collect()
}

/// The Round tracker's fifth line (PrivateGLBattleRoundNormal), always
/// shown as `work.roundNumber/roundNumberMax`, "on" while the first is
/// lower. The leve sheet has no round count, so the leve is one round:
/// 0/1 while any objective is open, 1/1 once all are met.
fn round_line(class: &str, aim: &[i8; 4], now: &[i8; 4]) -> Option<(u8, u8)> {
    if class != "PrivateGLBattleRoundNormal" {
        return None;
    }
    let met = (0..4).all(|i| now[i] >= aim[i]);
    Some((met as u8, 1))
}

/// The `work` field behind a director class's fifth tracker line, for the
/// classes that hide it at -1 (PrivateGLBattleHuntNormal and
/// PrivateGLBattleDetectNormal in the 1.23b client scripts).
fn extra_line_field(class: &str) -> Option<&'static str> {
    match class {
        "PrivateGLBattleHuntNormal" => Some("work.searchNumber"),
        "PrivateGLBattleDetectNormal" => Some("work.detectNumber"),
        _ => None,
    }
}

/// A dropped member back in the zone this long (ms) rejoins: long enough
/// for their client to finish loading the zone.
const REJOIN_AFTER_MS: u64 = 5_000;

/// Members who dropped off a running leve and are back in its zone, in
/// the same party as the one running it: after [`REJOIN_AFTER_MS`] they
/// get the director and the tracker again and are on the leve.
async fn rejoin_dropped(leve: &Leve, now_ms: u64, registry: &ActorRegistry, world: &WorldManager) {
    if leve.dropped.is_empty() {
        return;
    }
    let party = crate::parties::members_of(leve.owner);
    let mut back = Vec::new();
    let mut away = Vec::new();
    for &d in &leve.dropped {
        if party.contains(&d) && in_zone(registry, world, d, leve.zone_id).await {
            back.push(d);
        } else {
            away.push(d);
        }
    }
    let director_id = leve.director_id;
    let ready: Vec<u32> = with_active(|a| {
        let Some(l) = a.iter_mut().find(|l| l.director_id == director_id) else {
            return Vec::new();
        };
        for d in &away {
            l.back_since.remove(d);
        }
        let mut ready = Vec::new();
        for &d in &back {
            let since = *l.back_since.entry(d).or_insert(now_ms);
            if now_ms >= since + REJOIN_AFTER_MS {
                ready.push(d);
            }
        }
        for d in &ready {
            l.back_since.remove(d);
            l.dropped.retain(|x| x != d);
            if !l.has(*d) {
                l.members.push(*d);
            }
        }
        ready
    });
    if ready.is_empty() {
        return;
    }
    let Some(spawn) = director_spawn(leve, world).await else {
        return;
    };
    for &d in &ready {
        send(registry, world, d, spawn.clone()).await;
        send(registry, world, d, tracker_state(leve)).await;
        message(
            registry,
            world,
            d,
            TEXT_BEGIN,
            &[
                LuaParam::Int32(leve.guildleve_id as i32),
                LuaParam::Int32(i32::from(leve.difficulty)),
            ],
        )
        .await;
        tracing::info!(
            player = d,
            gl_id = leve.guildleve_id,
            "back on the party's battle leve"
        );
    }
}

/// Spawn one leve monster at the leve's next ground spot.
#[allow(clippy::too_many_arguments)]
async fn spawn_one(
    leve: &mut Leve,
    class_id: u32,
    at: Option<(f32, f32, f32)>,
    ally_hp: Option<u32>,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Option<&Arc<LuaEngine>>,
) -> Option<u32> {
    let class = db.load_actor_class(class_id).await.ok().flatten()?;
    let genus = crate::processor::gm_spawn::genus_for(db, class_id, &class.class_path).await;
    let k = (leve.next_spot + 1) as f32;
    let mut used_spot = None;
    let (x, y, z) = match at {
        Some(p) => p,
        None => {
            // a spot no living target stands on, else share one, spread
            // out around it, wider on each pass
            let len = leve.spots.len();
            let (idx, r) = match free_spot(leve.next_spot, len, &leve.spot_of) {
                Some(j) => (j, 0.0),
                None => (leve.next_spot % len, spot_spread(leve.next_spot, len)),
            };
            let (x, y, z) = leve.spots[idx];
            leve.next_spot += 1;
            used_spot = Some(idx);
            let (dx, dz) = away_from_camp(
                (x, z),
                (r * (k * 2.4).sin(), r * (k * 2.4).cos()),
                leve.camp,
            );
            // stand on the ground where the target lands, not at the
            // spot's height, which is wrong on a slope
            let zone_name = match world.zone(leve.zone_id).await {
                Some(zone) => Some(zone.read().await.core.zone_name.clone()),
                None => None,
            };
            if let Some(name) = &zone_name {
                await_terrain(name).await;
            }
            on_ground((x, y, z), dx, dz, |x, z| {
                match crate::terrain::floors(zone_name.as_deref()?, x, z) {
                    crate::terrain::Floors::Known(f) => Some(f),
                    crate::terrain::Floors::Unknown => None,
                }
            })
        }
    };
    let rotation = (k * 1.7) % std::f32::consts::TAU;
    tracing::debug!(class_id, x, y, z, "guildleve: target placed");
    let (bnpc_ids, group_id, pool_id) = db
        .gm_spawn_insert(
            class_id,
            class_id.to_string(),
            genus,
            leve.zone_id,
            leve.monster_level,
            vec![(x, y, z, rotation)],
        )
        .await
        .ok()?;
    if let Some(hp) = ally_hp {
        if let Err(e) = db.gm_spawn_make_ally(group_id, hp).await {
            tracing::warn!(error = %e, "guildleve: making the spawn an ally failed");
        }
    } else {
        // leve monsters get the HP of an open-world monster of their level
        // (the retail capture curve), not the level x 100 spawn fallback:
        // the retail party battle leve's level 30 targets had 550-770 (#824)
        let hp = crate::battle::utils::monster_base_hp(leve.monster_level as i16);
        if let Err(e) = db.gm_spawn_set_hp(group_id, hp).await {
            tracing::warn!(error = %e, "guildleve: setting the spawn's HP failed");
        }
    }
    let mut spawned = None;
    for bnpc_id in &bnpc_ids {
        let actor_id = (4 << 28) | (leve.zone_id << 19) | crate::processor::gm_spawn::next_number();
        if crate::runtime::bnpc_spawn::spawn_battle_npc(
            *bnpc_id,
            leve.zone_id,
            actor_id,
            Some(None),
            db,
            world,
            registry,
            lua,
        )
        .await
        {
            spawned = Some(actor_id);
        }
    }
    if let Err(e) = db.gm_spawn_delete(bnpc_ids, group_id, pool_id).await {
        tracing::warn!(error = %e, "guildleve: removing the temporary spawn rows failed");
    }
    if let (Some(id), Some(j)) = (spawned, used_spot) {
        leve.spot_of.insert(id, j);
    }
    spawned
}

/// The first spot from `next` (cycling over `len`) no living target
/// stands on.
fn free_spot(next: usize, len: usize, spot_of: &HashMap<u32, usize>) -> Option<usize> {
    (0..len)
        .map(|j| (next + j) % len)
        .find(|j| !spot_of.values().any(|s| s == j))
}

/// A battle NPC died: count it for the leve that spawned it.
pub async fn on_death(
    victim_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: Option<&Database>,
    lua: Option<&Arc<LuaEngine>>,
    now_ms: u64,
) {
    // update under the lock, act after it
    let hit = with_active(|a| {
        let leve = a.iter_mut().find(|l| {
            matches!(l.phase, Phase::Running { .. }) && l.spawned.contains_key(&victim_id)
        })?;
        let objective = leve.spawned.remove(&victim_id)?;
        leve.spot_of.remove(&victim_id);
        if let Some(i) = leve.disguises.remove(&victim_id) {
            // a disguise put down before it was found: another beast
            // hides the target
            return Some((leve.clone(), i, None, false, true));
        }
        let i = objective?;
        if leve.now[i] >= leve.aim[i] {
            return None;
        }
        leve.now[i] += 1;
        let up: [i8; 4] = std::array::from_fn(|k| {
            (leve.spawned.values().filter(|o| **o == Some(k)).count()
                + leve.disguises.values().filter(|o| **o == k).count()) as i8
        });
        let respawn = if leve.staged || !leve.disguise_classes.is_empty() {
            (leve.now[i] + up[i] < leve.aim[i]).then_some(i)
        } else {
            bring_in(i, &leve.aim, &leve.now, &up, &leve.classes)
        };
        if leve.necrologos && (0..3).all(|k| leve.now[k] >= leve.aim[k]) {
            // every page is in: the tome is destroyed
            leve.now[3] = leve.aim[3];
        }
        let done = (0..4).all(|k| leve.now[k] >= leve.aim[k]);
        Some((leve.clone(), i, respawn, done, false))
    });
    let Some((leve, i, respawn, done, lost_disguise)) = hit else {
        return;
    };
    if lost_disguise {
        if let Some(db) = db {
            hide_again(leve, i, registry, world, db, lua).await;
        }
        return;
    }
    if leve.rescuee.is_none() {
        let subs = director_packets(&leve, "guildleveWork/infoVariable", |b| {
            b.add_byte(&format!("guildleveWork.aimNumNow[{i}]"), leve.now[i] as u8);
            if leve.necrologos && done {
                b.add_byte("guildleveWork.aimNumNow[3]", leve.now[3] as u8);
            }
        });
        send_all(registry, world, &leve.participants(), subs).await;
    }
    tracing::info!(
        player = leve.owner,
        gl_id = leve.guildleve_id,
        objective = i,
        now = leve.now[i],
        aim = leve.aim[i],
        "battle leve kill"
    );
    if leve.tutorial && !done && leve.now.iter().map(|n| i32::from(*n)).sum::<i32>() == 1 {
        // the first kill: how many there are, and where experience comes from
        let total: i32 = leve.aim.iter().map(|a| i32::from(*a)).sum();
        for p in leve.participants() {
            message(
                registry,
                world,
                p,
                TEXT_TUTORIAL_COUNT,
                &[LuaParam::Int32(total)],
            )
            .await;
            message(registry, world, p, TEXT_TUTORIAL_EXP, &[]).await;
        }
    }
    if done {
        if let Some(db) = db {
            complete(leve.owner, registry, world, db, now_ms).await;
        }
        return;
    }
    if leve.staged && leve.now[i] >= leve.aim[i] {
        if let Some(db) = db {
            next_stage(leve, registry, world, db, lua).await;
        }
        return;
    }
    if let Some(i) = respawn
        && let Some(db) = db
    {
        let mut leve = leve;
        if !leve.disguise_classes.is_empty() {
            // a target found and lost: it hides again
            hide_again(leve, i, registry, world, db, lua).await;
            return;
        }
        let class_id = leve.classes[i];
        if let Some(actor_id) =
            spawn_one(&mut leve, class_id, None, None, registry, world, db, lua).await
        {
            tracing::info!(
                gl_id = leve.guildleve_id,
                objective = i,
                actor = format!("0x{actor_id:08X}"),
                "battle leve target respawned"
            );
            with_active(|a| {
                if let Some(l) = a.iter_mut().find(|l| l.director_id == leve.director_id) {
                    l.spawned.insert(actor_id, Some(i));
                    l.next_spot = leve.next_spot;
                    if let Some(&j) = leve.spot_of.get(&actor_id) {
                        l.spot_of.insert(actor_id, j);
                    }
                }
            });
        }
    }
}

/// After a kill for objective `i`, which objective a new target comes in
/// for: `i` while it needs more than are up (`now + up < aim`); once it
/// doesn't, another that does, the one needing most (lowest index on ties),
/// with fewer than [`MAX_UP`] of it up. A soloist with fewer up than
/// objectives (#849) otherwise never sees the ones left out of the first
/// wave. One comes in for each one down, so no more are ever up than at
/// the start. `up`: how many of each are up now, the victim not counted.
fn bring_in(
    i: usize,
    aim: &[i8; 4],
    now: &[i8; 4],
    up: &[i8; 4],
    classes: &[u32; 4],
) -> Option<usize> {
    let need = |k: usize| aim[k] - now[k] - up[k];
    if need(i) > 0 {
        return Some(i);
    }
    (0..4)
        .filter(|&k| classes[k] != 0 && need(k) > 0 && (up[k] as usize) < MAX_UP)
        .max_by_key(|&k| (need(k), std::cmp::Reverse(k)))
}

/// A disguised target for objective `i` hides in a new local beast.
async fn hide_again(
    mut leve: Leve,
    i: usize,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Option<&Arc<LuaEngine>>,
) {
    let n = leve.disguise_classes.len().max(1);
    let Some(&class_id) = leve.disguise_classes.get(leve.next_spot % n) else {
        return;
    };
    if let Some(actor_id) =
        spawn_one(&mut leve, class_id, None, None, registry, world, db, lua).await
    {
        with_active(|a| {
            if let Some(l) = a.iter_mut().find(|l| l.director_id == leve.director_id) {
                l.spawned.insert(actor_id, None);
                l.disguises.insert(actor_id, i);
                l.next_spot = leve.next_spot;
                if let Some(&j) = leve.spot_of.get(&actor_id) {
                    l.spot_of.insert(actor_id, j);
                }
            }
        });
    }
}

/// `player` used an emote on `target`. A /poke on a beast hiding a
/// disguised target of their leve shows the target in its place.
pub async fn on_emote(
    player: u32,
    target: u32,
    anim_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Option<&Arc<LuaEngine>>,
) {
    if anim_id != POKE_ANIM || target == 0 {
        return;
    }
    reveal(player, target, false, registry, world, db, lua).await;
}

/// The monster a Veracity leve's targets hide as: the sheet's second
/// monster, when it names one.
fn veracity_disguise(plate_id: u32, mobs: &[u32; 4]) -> Option<u32> {
    (plate_id == PLATE_VERACITY && mobs[1] != 0).then_some(mobs[1])
}

/// `player` struck `target`. On a Veracity leve, a beast hiding one of
/// their leve's targets turns into it; returns true when it did (the
/// struck beast is gone).
pub async fn on_hit(
    player: u32,
    target: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Option<&Arc<LuaEngine>>,
) -> bool {
    reveal(player, target, true, registry, world, db, lua).await
}

/// Show the target hiding in `target` in its place, for a leve whose
/// disguises come off by a hit (`by_hit`) or by /poke.
async fn reveal(
    player: u32,
    target: u32,
    by_hit: bool,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Option<&Arc<LuaEngine>>,
) -> bool {
    let found = with_active(|a| {
        let leve = a.iter_mut().find(|l| {
            matches!(l.phase, Phase::Running { .. })
                && l.reveal_on_hit == by_hit
                && l.has(player)
                && l.disguises.contains_key(&target)
        })?;
        let i = leve.disguises.remove(&target)?;
        leve.spawned.remove(&target);
        Some((leve.clone(), i))
    });
    let Some((mut leve, i)) = found else {
        return false;
    };
    let at = match registry.get(target).await {
        Some(h) => {
            let c = h.character.read().await;
            Some((c.base.position_x, c.base.position_y, c.base.position_z))
        }
        None => None,
    };
    crate::runtime::quest_apply::apply_despawn_actor(leve.zone_id, target, registry, world).await;
    let class_id = leve.classes[i];
    let shown = spawn_one(&mut leve, class_id, at, None, registry, world, db, lua).await;
    with_active(|a| {
        if let Some(l) = a.iter_mut().find(|l| l.director_id == leve.director_id) {
            if let Some(actor_id) = shown {
                l.spawned.insert(actor_id, Some(i));
            }
            l.next_spot = leve.next_spot;
        }
    });
    tracing::info!(
        player,
        gl_id = leve.guildleve_id,
        disguise = format!("0x{target:08X}"),
        shown = ?shown.map(|a| format!("0x{a:08X}")),
        by_hit,
        "battle leve disguise revealed"
    );
    true
}

/// A staged leve's group is down: the next group appears further out, the
/// marker moves to it and the tracker lights its line.
async fn next_stage(
    mut leve: Leve,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Option<&Arc<LuaEngine>>,
) {
    let Some(next) = stage(&leve.aim, &leve.now) else {
        return;
    };
    let points = off_camp(&leve.points, leve.camp);
    let floors_at = zone_floors(world, leve.zone_id).await;
    let clear_points: Vec<(f32, f32, f32)> = points
        .iter()
        .copied()
        .filter(|p| placement::clear(*p, &leve.hostile))
        .collect();
    let mut center = next_stage_center(&clear_points, leve.camp, leve.marker);
    if !placement::clear(center, &leve.hostile) {
        let near = next_stage_center(&points, leve.camp, leve.marker);
        center = placement::clear_spot_near(
            near,
            leve.camp,
            MIN_CAMP_DISTANCE,
            &leve.hostile,
            &floors_at,
        )
        .unwrap_or(near);
    }
    let mut count = (leve.aim[next].max(0) as usize).min(MAX_UP);
    let widest = if db
        .monster_class_aggressive(leve.classes[next])
        .await
        .unwrap_or(false)
    {
        placement::SIGHT_SPACING
    } else {
        placement::TARGET_SPACING
    };
    let mut spots = leve_spots(
        leve.guildleve_id,
        center,
        &leve.points,
        leve.camp,
        &leve.hostile,
        count,
        widest,
        &floors_at,
    );
    if let Some(up) = solo_up(&leve, center, spots.spacing, count, &floors_at) {
        count = up;
        spots = leve_spots(
            leve.guildleve_id,
            center,
            &leve.points,
            leve.camp,
            &leve.hostile,
            count,
            widest,
            &floors_at,
        );
    }
    leve.spots = spots.spots;
    leve.next_spot = 0;
    leve.spot_of.clear();
    leve.marker = center;
    let mut new = Vec::new();
    if leve.classes[next] != 0 {
        for _ in 0..count {
            let class_id = leve.classes[next];
            if let Some(actor_id) =
                spawn_one(&mut leve, class_id, None, None, registry, world, db, lua).await
            {
                new.push(actor_id);
            }
        }
    }
    let director_id = leve.director_id;
    let still_running = with_active(|a| {
        let Some(l) = a
            .iter_mut()
            .find(|l| l.director_id == director_id && matches!(l.phase, Phase::Running { .. }))
        else {
            return false;
        };
        l.spots = leve.spots.clone();
        l.next_spot = leve.next_spot;
        l.spot_of = leve.spot_of.clone();
        l.marker = leve.marker;
        for a in &new {
            l.spawned.insert(*a, Some(next));
        }
        true
    });
    if !still_running {
        for a in new {
            crate::runtime::quest_apply::apply_despawn_actor(leve.zone_id, a, registry, world)
                .await;
        }
        return;
    }
    send_all(registry, world, &leve.participants(), tracker_state(&leve)).await;
    tracing::info!(
        gl_id = leve.guildleve_id,
        stage = next,
        center = ?center,
        actors = ?new.iter().map(|a| format!("0x{a:08X}")).collect::<Vec<_>>(),
        "battle leve next stage"
    );
}

/// The objective a staged leve is on: the first one not yet met.
fn stage(aim: &[i8; 4], now: &[i8; 4]) -> Option<usize> {
    (0..4).find(|&i| aim[i] > 0 && now[i] < aim[i])
}

/// `guildleveWork.uiState` of objective `i`: shown (1) for a leve that runs
/// its objectives at once; for a staged one, cleared (2) once met, shown
/// while it's the current stage and hidden (0) before that.
fn ui_state(staged: bool, aim: &[i8; 4], now: &[i8; 4], i: usize) -> u8 {
    if !staged {
        return 1;
    }
    if now[i] >= aim[i] {
        2
    } else if stage(aim, now) == Some(i) {
        1
    } else {
        0
    }
}

/// Where a staged leve's next group waits: the spawn point nearest the last
/// group that is at least [`STAGE_STEP`] from it and no closer to the camp,
/// so the chase leads away from camp; any point [`STAGE_STEP`] away when
/// none is; the last spot when there are none.
fn next_stage_center(
    points: &[(f32, f32, f32)],
    camp: (f32, f32, f32),
    from: (f32, f32, f32),
) -> (f32, f32, f32) {
    let d =
        |a: (f32, f32, f32), b: (f32, f32, f32)| ((a.0 - b.0).powi(2) + (a.2 - b.2).powi(2)).sqrt();
    let nearest = |ok: &dyn Fn(&(f32, f32, f32)) -> bool| {
        points
            .iter()
            .copied()
            .filter(|p| d(*p, from) >= STAGE_STEP && ok(p))
            .min_by(|a, b| d(*a, from).total_cmp(&d(*b, from)))
    };
    nearest(&|p| d(*p, camp) >= d(from, camp))
        .or_else(|| nearest(&|_| true))
        .unwrap_or(from)
}

/// The spawn points at least `MIN_CAMP_DISTANCE` from the camp: a leve's
/// targets don't stand on the aetheryte, where they would attack whoever
/// starts the leve before they can walk out (#825).
fn off_camp(points: &[(f32, f32, f32)], camp: (f32, f32, f32)) -> Vec<(f32, f32, f32)> {
    points
        .iter()
        .copied()
        .filter(|p| ((p.0 - camp.0).powi(2) + (p.2 - camp.2).powi(2)).sqrt() >= MIN_CAMP_DISTANCE)
        .collect()
}

/// The zone's floor heights at (x, z) for placing leve spots, `None`
/// where the terrain is unknown; waits for the terrain to load.
async fn zone_floors(
    world: &WorldManager,
    zone_id: u32,
) -> impl Fn(f32, f32) -> Option<Vec<f32>> + use<> {
    let name = match world.zone(zone_id).await {
        Some(zone) => Some(zone.read().await.core.zone_name.clone()),
        None => None,
    };
    if let Some(name) = &name {
        await_terrain(name).await;
    }
    move |x, z| match crate::terrain::floors(name.as_deref()?, x, z) {
        crate::terrain::Floors::Known(f) => Some(f),
        crate::terrain::Floors::Unknown => None,
    }
}

/// Spots for `count` targets around `center` (see [`placement`]), logging
/// when they couldn't all stand `widest` apart: [`placement::SIGHT_SPACING`]
/// for aggressive targets, [`placement::TARGET_SPACING`] for the rest.
#[allow(clippy::too_many_arguments)]
fn leve_spots(
    gl_id: u32,
    center: (f32, f32, f32),
    points: &[(f32, f32, f32)],
    camp: (f32, f32, f32),
    hostile: &[(f32, f32, f32)],
    count: usize,
    widest: f32,
    floors_at: &impl Fn(f32, f32) -> Option<Vec<f32>>,
) -> placement::Spots {
    let s = placement::target_spots(
        center,
        &off_camp(points, camp),
        camp,
        MIN_CAMP_DISTANCE,
        MAX_SPOT_RANGE,
        hostile,
        count,
        widest,
        floors_at,
    );
    if s.spacing < widest || s.spots.len() < count {
        tracing::info!(
            gl_id,
            count,
            spots = s.spots.len(),
            spacing = s.spacing,
            wanted = widest,
            "guildleve: targets couldn't all stand apart; using the widest spacing that fits"
        );
    }
    s
}

/// For a soloist whose targets can't all stand [`placement::TARGET_SPACING`]
/// apart (they'd come two and three at a time): how many to put up at once,
/// as many as fit that far apart (at least 1). The rest come in as those
/// fall ([`on_death`]), on free spots; the number to defeat, the time and
/// the reward don't change. Our sizing, not retail's. `None`: all of them.
fn solo_up(
    leve: &Leve,
    center: (f32, f32, f32),
    spacing: f32,
    count: usize,
    floors_at: &impl Fn(f32, f32) -> Option<Vec<f32>>,
) -> Option<usize> {
    if !leve.members.is_empty() || spacing >= placement::TARGET_SPACING {
        return None;
    }
    let fit = placement::fit_at(
        center,
        &off_camp(&leve.points, leve.camp),
        leve.camp,
        MIN_CAMP_DISTANCE,
        MAX_SPOT_RANGE,
        &leve.hostile,
        placement::TARGET_SPACING,
        floors_at,
    );
    (fit < count).then(|| {
        tracing::info!(
            gl_id = leve.guildleve_id,
            count,
            up = fit,
            "guildleve: solo, and the targets can't all stand apart; fewer up at once"
        );
        fit
    })
}

/// The first `up` of a wave: the targets, one of each objective in turn,
/// then the decoys.
fn solo_wave<W: Copy>(
    wave: Vec<(u32, Option<usize>, W)>,
    up: usize,
) -> Vec<(u32, Option<usize>, W)> {
    if wave.len() <= up {
        return wave;
    }
    let mut by_objective: [Vec<(u32, Option<usize>, W)>; 4] = Default::default();
    let mut decoys = Vec::new();
    for w in wave {
        match w.1 {
            Some(i) if i < 4 => by_objective[i].push(w),
            _ => decoys.push(w),
        }
    }
    let mut out = Vec::new();
    let mut k = 0;
    while out.len() < up && by_objective.iter().any(|b| k < b.len()) {
        for b in &by_objective {
            if out.len() < up && k < b.len() {
                out.push(b[k]);
            }
        }
        k += 1;
    }
    out.extend(decoys.into_iter().take(up - out.len()));
    out
}

/// A target's spread (`dx`, `dz`) from its spot at (`x`, `z`), turned to
/// the side of the spot away from the camp. Spread toward the camp, a target
/// whose spot is just past [`MIN_CAMP_DISTANCE`] stood 8-11 yalms closer
/// (#831). Away from it, the target and every point between it and its
/// spot (where [`on_ground`] may pull it back in) are at least as far from
/// the camp as the spot.
fn away_from_camp(spot: (f32, f32), spread: (f32, f32), camp: (f32, f32, f32)) -> (f32, f32) {
    let (dx, dz) = spread;
    if dx * (spot.0 - camp.0) + dz * (spot.1 - camp.2) < 0.0 {
        (-dx, -dz)
    } else {
        (dx, dz)
    }
}

/// How far (yalms) the `n`th target stands from its spot: on it on the
/// first pass over the `len` spots (they are spaced already, #836), 3 more
/// on each pass after, when targets come back and share spots.
fn spot_spread(n: usize, len: usize) -> f32 {
    3.0 * (n / len.max(1)) as f32
}

/// Start loading the zone's terrain if it isn't loaded and wait for it,
/// up to 3 s: it loads on first use (about a second), and the first leve
/// in a zone since the server started is often that first use.
async fn await_terrain(zone_name: &str) {
    crate::terrain::preload(zone_name);
    for _ in 0..30 {
        if !crate::terrain::loading(zone_name) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// How far (yalms) a spread target's ground may sit above or below its
/// spot before it is pulled in toward the spot.
const MAX_GROUND_STEP: f32 = 6.0;

/// Where a target spread (`dx`, `dz`) from `spot` stands: on the floor
/// there nearest the spot's height. Where that floor is more than
/// `MAX_GROUND_STEP` off (a cliff, a rock, a drop), it is pulled in toward
/// the spot until the ground fits, ending at the spot itself. Where
/// `floors_at` can't say (terrain not loaded), the spot's height as before.
fn on_ground(
    spot: (f32, f32, f32),
    dx: f32,
    dz: f32,
    floors_at: impl Fn(f32, f32) -> Option<Vec<f32>>,
) -> (f32, f32, f32) {
    let (x, y, z) = spot;
    for t in [1.0, 0.75, 0.5, 0.25] {
        let (px, pz) = (x + dx * t, z + dz * t);
        let Some(floors) = floors_at(px, pz) else {
            return (x + dx, y, z + dz);
        };
        if let Some(g) = floors
            .iter()
            .copied()
            .min_by(|a, b| (a - y).abs().total_cmp(&(b - y).abs()))
            && (g - y).abs() <= MAX_GROUND_STEP
        {
            return (px, g, pz);
        }
    }
    spot
}

/// The spawn points a leve center is picked from. Where the terrain at the
/// camp is known, every one: [`placement::pick_center`] keeps to points a
/// player walks to from the camp, on its level first. Only without terrain
/// does it need [`at_camp_height`], which over a whole zone can leave
/// nothing near a camp on a rise: the Treespeak gate stands at y 40 over
/// ground at 19-33, and 12521's center went 295 yalms off (#847).
fn center_points<'a>(
    all: &'a [(f32, f32, f32)],
    level: &'a [(f32, f32, f32)],
    camp: (f32, f32, f32),
    floors_at: &impl Fn(f32, f32) -> Option<Vec<f32>>,
) -> &'a [(f32, f32, f32)] {
    if floors_at(camp.0, camp.2).is_some() {
        all
    } else {
        level
    }
}

/// The spawn points near the camp's height (`MAX_SPOT_RISE`), or all of
/// them when too few are (`MIN_LEVEL_SPOTS`).
fn at_camp_height(points: Vec<(f32, f32, f32)>, camp: (f32, f32, f32)) -> Vec<(f32, f32, f32)> {
    let level: Vec<(f32, f32, f32)> = points
        .iter()
        .copied()
        .filter(|p| (p.1 - camp.1).abs() <= MAX_SPOT_RISE)
        .collect();
    if level.len() >= MIN_LEVEL_SPOTS {
        level
    } else {
        points
    }
}

/// End the running leve `player_id` owns; returns it with its phase set to
/// Ended.
fn finish(player_id: u32, now_ms: u64) -> Option<Leve> {
    with_active(|a| {
        let leve = a
            .iter_mut()
            .find(|l| l.owner == player_id && matches!(l.phase, Phase::Running { .. }))?;
        leve.phase = Phase::Ended {
            remove_at_ms: now_ms + LINGER_MS,
        };
        let out = leve.clone();
        leve.spawned.clear();
        Some(out)
    })
}

async fn wrap_up(leve: &Leve, registry: &ActorRegistry, world: &WorldManager, db: &Database) {
    for &actor_id in leve.spawned.keys().chain(leve.rescuee.iter()) {
        crate::runtime::quest_apply::apply_despawn_actor(leve.zone_id, actor_id, registry, world)
            .await;
    }
    let subs = {
        let mut s = director_packets(leve, "guildleveWork/signal", |b| {
            b.add_byte("guildleveWork.signal", (-1i8) as u8);
        });
        s.extend(director_packets(leve, "guildleveWork/start", |b| {
            b.add_int("guildleveWork.startTime", 0);
        }));
        s
    };
    send_all(registry, world, &leve.participants(), subs).await;
    remove(leve.holder, leve.guildleve_id, registry, world, db).await;
}

/// Everyone on the leve who is still in its zone: they hear the result
/// and share the reward.
async fn present(leve: &Leve, registry: &ActorRegistry, world: &WorldManager) -> Vec<u32> {
    let mut out = Vec::new();
    for p in leve.participants() {
        if in_zone(registry, world, p, leve.zone_id).await {
            out.push(p);
        }
    }
    out
}

async fn complete(
    player_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    now_ms: u64,
) {
    let Some(leve) = finish(player_id, now_ms) else {
        return;
    };
    let paid = present(&leve, registry, world).await;
    for &p in &paid {
        music(registry, world, p, MUSIC_VICTORY).await;
        message(
            registry,
            world,
            p,
            TEXT_COMPLETE,
            &[LuaParam::Int32(leve.guildleve_id as i32)],
        )
        .await;
    }
    wrap_up(&leve, registry, world, db).await;
    // the host's [economy] gil_drop_percent (retail 100)
    let gil = crate::gameplay::current()
        .gil_reward(i64::from(leve.reward_gil))
        .clamp(0, i64::from(i32::MAX)) as i32;
    for &p in &paid {
        crate::runtime::quest_apply::apply_add_gil(p, gil, registry, Some(world), db).await;
    }
    if let Some((faction, credits)) = leve.sponsor {
        for &p in &paid {
            crate::leve::faction::add_credits(p, faction, credits, registry, db).await;
        }
    }
    // The Leve History window (#1026), after the rewards: a failed write
    // is logged and costs nobody anything.
    for &p in &paid {
        if let Err(e) = db.record_leve_win(p, leve.guildleve_id).await {
            tracing::warn!(player = p, gl_id = leve.guildleve_id, error = %e, "leve history: win not recorded");
        }
    }
    tracing::info!(
        player = player_id,
        gl_id = leve.guildleve_id,
        gil,
        paid = ?paid,
        "battle leve complete"
    );
}

/// The level of a leve's monsters at `difficulty` stars over its own
/// level: each star past the first is +3 (the client's difficulty menu).
fn monster_level_at(level: u32, difficulty: u8) -> u32 {
    level + 3 * u32::from(difficulty.max(1) - 1)
}

/// What lowering a leve's difficulty does with one of its actors.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Lowered {
    /// Stays as it is: the person a rescue protects, an errand's crates
    /// and the beast it follows (the errand knows them by id).
    Keep,
    /// Replaced at the new level on a free leve spot.
    OnSpot,
    /// Replaced at the new level where it stands: a Survive hold's
    /// attackers on their ring, a rescue's ambushers around the person.
    Where((f32, f32, f32)),
}

/// What a running leve is, as far as lowering it goes.
struct LowerKind<'a> {
    rescuee: Option<u32>,
    crates: &'a [u32],
    guide: Option<u32>,
    holding: bool,
}

/// [`Lowered`] for actor `id` (counting for `objective`, standing at
/// `at`) of a leve of `kind`. An actor to replace where it stands that
/// is nowhere (gone already) stays as it is.
fn lowered(
    kind: &LowerKind,
    id: u32,
    objective: Option<usize>,
    at: Option<(f32, f32, f32)>,
) -> Lowered {
    if kind.rescuee == Some(id) || kind.crates.contains(&id) || kind.guide == Some(id) {
        return Lowered::Keep;
    }
    let in_place = kind.rescuee.is_some() || (kind.holding && objective.is_none());
    match (in_place, at) {
        (false, _) => Lowered::OnSpot,
        (true, Some(p)) => Lowered::Where(p),
        (true, None) => Lowered::Keep,
    }
}

/// `player_id` lowers the difficulty of the leve they run to `difficulty`
/// (the active-leve menu's "Adjust levequest difficulty"; the client only
/// offers lower ones, and says so itself at one star). The kills so far
/// stay; the monsters still up are replaced by ones at the new level
/// ([`lowered`] says which and where); completion pays the new
/// difficulty's reward. Only the one who started it may. False when
/// nothing changed.
pub async fn lower_difficulty(
    player_id: u32,
    difficulty: u8,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Option<&Arc<LuaEngine>>,
) -> bool {
    let found = with_active(|a| {
        let l = a.iter_mut().find(|l| {
            l.owner == player_id
                && matches!(l.phase, Phase::Running { .. })
                && (1..l.difficulty).contains(&difficulty)
        })?;
        let level = l.monster_level - 3 * u32::from(l.difficulty - 1);
        let from = l.difficulty;
        l.difficulty = difficulty;
        l.monster_level = monster_level_at(level, difficulty);
        l.reward_gil = reward_gil(level as u16, difficulty);
        Some((l.clone(), from))
    });
    let Some((mut leve, from)) = found else {
        return false;
    };
    let crates = leve
        .errand
        .as_ref()
        .map(|e| e.crates.clone())
        .unwrap_or_default();
    let kind = LowerKind {
        rescuee: leve.rescuee,
        crates: &crates,
        guide: leve.errand.as_ref().and_then(|e| e.guide),
        holding: leve.holding,
    };
    let mut up: Vec<(u32, Option<usize>)> = leve.spawned.iter().map(|(&id, &o)| (id, o)).collect();
    up.sort_unstable();
    let mut replaced = 0;
    for (id, objective) in up {
        let plan = lowered(&kind, id, objective, position(registry, id).await);
        let at = match plan {
            Lowered::Keep => continue,
            Lowered::OnSpot => None,
            Lowered::Where(p) => Some(p),
        };
        let class_id = match registry.get(id).await {
            Some(h) => h.character.read().await.chara.actor_class_id,
            None => objective.map_or(0, |i| leve.classes[i]),
        };
        let hides = leve.disguises.get(&id).copied();
        leve.spot_of.remove(&id);
        // gone already: killed (and counted) since the list was made, or
        // the leve has ended (which empties `spawned`); nothing to replace
        let taken = with_active(|a| {
            a.iter_mut()
                .find(|l| l.director_id == leve.director_id)
                .is_some_and(|l| {
                    l.disguises.remove(&id);
                    l.spot_of.remove(&id);
                    l.spawned.remove(&id).is_some()
                })
        });
        if !taken {
            continue;
        }
        crate::runtime::quest_apply::apply_despawn_actor(leve.zone_id, id, registry, world).await;
        if class_id == 0 {
            continue;
        }
        if let Some(new_id) =
            spawn_one(&mut leve, class_id, at, None, registry, world, db, lua).await
        {
            replaced += 1;
            tracing::info!(
                gl_id = leve.guildleve_id,
                old = format!("0x{id:08X}"),
                actor = format!("0x{new_id:08X}"),
                in_place = at.is_some(),
                "battle leve target replaced at the lower difficulty"
            );
            let kept = with_active(|a| {
                let Some(l) = a.iter_mut().find(|l| {
                    l.director_id == leve.director_id && matches!(l.phase, Phase::Running { .. })
                }) else {
                    return false;
                };
                l.spawned.insert(new_id, objective);
                if let Some(i) = hides {
                    l.disguises.insert(new_id, i);
                }
                l.next_spot = leve.next_spot;
                if let Some(&j) = leve.spot_of.get(&new_id) {
                    l.spot_of.insert(new_id, j);
                }
                true
            });
            if !kept {
                // the leve ended while it came up: nobody owns it
                crate::runtime::quest_apply::apply_despawn_actor(
                    leve.zone_id,
                    new_id,
                    registry,
                    world,
                )
                .await;
                break;
            }
        }
    }
    if let Some(person) = leve.rescuee {
        // the new ambushers go for the person, as the first ones did
        let now = with_active(|a| {
            a.iter()
                .find(|l| l.director_id == leve.director_id)
                .cloned()
        });
        if let Some(now) = now {
            set_on(&now, person, registry).await;
        }
    }
    for p in present(&leve, registry, world).await {
        message(
            registry,
            world,
            p,
            TEXT_BEGIN,
            &[
                LuaParam::Int32(leve.guildleve_id as i32),
                LuaParam::Int32(i32::from(difficulty)),
            ],
        )
        .await;
    }
    tracing::info!(
        player = player_id,
        gl_id = leve.guildleve_id,
        from,
        to = difficulty,
        replaced,
        reward_gil = leve.reward_gil,
        monster_level = leve.monster_level,
        "battle leve difficulty lowered"
    );
    true
}

/// [`lower_difficulty`] built straight on the heap, for the Lua command
/// dispatchers. A `Box::pin(..)` written in their match arm still builds
/// the future in the arm's frame first (debug builds), and that frame is
/// reserved for every poll of the whole match: over a 2 MB stack on Linux
/// (#856 CI). Not async and never inlined, so the future's size stays here.
#[inline(never)]
pub fn lower_difficulty_boxed<'a>(
    player_id: u32,
    difficulty: u8,
    registry: &'a ActorRegistry,
    world: &'a WorldManager,
    db: &'a Database,
    lua: Option<&'a Arc<LuaEngine>>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
    Box::pin(lower_difficulty(
        player_id, difficulty, registry, world, db, lua,
    ))
}

/// Give up the running leve. The one running it ends it for everyone; a
/// party member on it just leaves it.
pub async fn abandon(
    player_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    now_ms: u64,
) {
    let left = with_active(|a| {
        let l = a
            .iter_mut()
            .find(|l| l.members.contains(&player_id) && matches!(l.phase, Phase::Running { .. }))?;
        l.members.retain(|&m| m != player_id);
        Some((l.guildleve_id, l.director_id))
    });
    if let Some((gl_id, director_id)) = left {
        message(
            registry,
            world,
            player_id,
            TEXT_ABANDON,
            &[LuaParam::Int32(gl_id as i32)],
        )
        .await;
        let sub = crate::packets::send::actor::build_remove_actor(director_id);
        send(registry, world, player_id, vec![sub]).await;
        tracing::info!(player = player_id, gl_id, "left the party's battle leve");
        return;
    }
    let Some(leve) = finish(player_id, now_ms) else {
        return;
    };
    for p in present(&leve, registry, world).await {
        message(
            registry,
            world,
            p,
            TEXT_ABANDON,
            &[LuaParam::Int32(leve.guildleve_id as i32)],
        )
        .await;
    }
    wrap_up(&leve, registry, world, db).await;
    tracing::info!(
        player = player_id,
        gl_id = leve.guildleve_id,
        "battle leve abandoned"
    );
}

/// Time limits, players who left, and taking ended leves' directors down.
/// A member who leaves the zone (or logs out) drops off the leve; when the
/// one running it leaves, it passes to a member still there, and fails
/// when nobody is.
pub async fn tick(
    now_ms: u64,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Option<&Arc<LuaEngine>>,
) {
    // once a second is plenty
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let last = LAST.load(std::sync::atomic::Ordering::Relaxed);
    if now_ms < last + 1000 {
        return;
    }
    LAST.store(now_ms, std::sync::atomic::Ordering::Relaxed);
    let snapshot: Vec<Leve> = with_active(|a| a.clone());
    if snapshot.is_empty() {
        return;
    }
    for leve in snapshot {
        let here = present(&leve, registry, world).await;
        let director_id = leve.director_id;
        match leve.phase {
            Phase::Running { deadline_ms } => {
                if here.len() != leve.participants().len() && !here.is_empty() {
                    // drop who left; a new owner if the owner did
                    let owner = if here.contains(&leve.owner) {
                        leve.owner
                    } else {
                        here[0]
                    };
                    let gone: Vec<u32> = leve
                        .participants()
                        .into_iter()
                        .filter(|p| !here.contains(p))
                        .collect();
                    with_active(|a| {
                        if let Some(l) = a.iter_mut().find(|l| l.director_id == director_id) {
                            l.owner = owner;
                            l.members = here.iter().copied().filter(|&p| p != owner).collect();
                            for g in &gone {
                                if !l.dropped.contains(g) {
                                    l.dropped.push(*g);
                                }
                            }
                        }
                    });
                    if owner != leve.owner {
                        tracing::info!(
                            gl_id = leve.guildleve_id,
                            from = leve.owner,
                            to = owner,
                            "battle leve passed to a party member"
                        );
                    }
                }
                if !here.is_empty() && now_ms < deadline_ms {
                    rejoin_dropped(&leve, now_ms, registry, world).await;
                    if leve.tutorial && !leve.told_nearby {
                        tell_nearby(&leve, registry, world).await;
                    }
                    if let Some(person) = leve.rescuee {
                        rescue_tick(&leve, person, now_ms, registry, world, db, lua).await;
                    } else {
                        close_in(&leve, &here, registry).await;
                    }
                    if leve.errand.is_some() {
                        errand::tick(&leve, &here, now_ms, registry, world, db).await;
                    }
                    if leve.hold.is_some() {
                        if all_down(&leve, registry).await {
                            if let Some(ended) = finish(leve.owner, now_ms) {
                                wrap_up(&ended, registry, world, db).await;
                                for &p in &here {
                                    say(
                                        registry,
                                        world,
                                        p,
                                        "You have fallen. The levequest has failed.",
                                    )
                                    .await;
                                }
                                tracing::info!(
                                    gl_id = leve.guildleve_id,
                                    "battle leve failed: everyone fell"
                                );
                            }
                            continue;
                        }
                        if leve.holding {
                            hold_tick(&leve, now_ms, registry, world, db, lua).await;
                        }
                    }
                }
                if here.is_empty() || now_ms >= deadline_ms {
                    let owner = here.first().copied().unwrap_or(leve.owner);
                    if let Some(ended) = finish(owner, now_ms) {
                        wrap_up(&ended, registry, world, db).await;
                        for &p in &here {
                            say(registry, world, p, "Time is up. The levequest has failed.").await;
                        }
                        tracing::info!(
                            player = owner,
                            gl_id = ended.guildleve_id,
                            left = here.is_empty(),
                            "battle leve failed"
                        );
                    }
                }
            }
            Phase::Ended { remove_at_ms } if now_ms >= remove_at_ms || here.is_empty() => {
                with_active(|a| a.retain(|l| l.director_id != director_id));
                let bgm = match world.zone(leve.zone_id).await {
                    Some(z) => z.read().await.core.bgm_day,
                    None => 0,
                };
                for &p in &here {
                    let sub = crate::packets::send::actor::build_remove_actor(director_id);
                    send(registry, world, p, vec![sub]).await;
                    if bgm != 0 {
                        music(registry, world, p, bgm).await;
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leve(
        id: u32,
        aetheryte: u32,
        level: u16,
        plate: u32,
        aim: [i8; 4],
        mobs: [u32; 4],
    ) -> GuildleveGamedata {
        GuildleveGamedata {
            id,
            class_type: 1,
            location: 1,
            level,
            aetheryte,
            plate_id: plate,
            time_limit: 30,
            aim_num: aim,
            mobs,
            ..Default::default()
        }
    }

    fn field(id: u32, skill: u8, level: u16, camp_zone: u32) -> GuildleveGamedata {
        GuildleveGamedata {
            class_type: 2,
            skill,
            camp_zone,
            location: 3,
            objective: OBJECTIVE_PROCURE,
            ..leve(id, 1280032, level, 20044, [3, 0, 0, 0], [0; 4])
        }
    }

    #[test]
    fn fieldcraft_leves_run_on_their_class_points() {
        assert_eq!(
            field_harvest_type(&field(4000, 39, 1, 170)),
            Some(crate::gathering::HARVEST_TYPE_MINE)
        );
        assert_eq!(
            field_harvest_type(&field(4200, 40, 1, 170)),
            Some(crate::gathering::HARVEST_TYPE_LOG)
        );
        assert_eq!(
            field_harvest_type(&field(4400, 41, 1, 170)),
            Some(crate::gathering::HARVEST_TYPE_FISH)
        );
        assert!(is_supported(&field(4000, 39, 1, 170)));
        // a battle leve has no harvest type; a fieldcraft leve with no count
        // can't run
        assert_eq!(
            field_harvest_type(&leve(10821, 1280002, 1, 20021, [5, 0, 0, 0], [1, 0, 0, 0])),
            None
        );
        let mut empty = field(4001, 39, 1, 170);
        empty.aim_num = [0; 4];
        assert!(!is_supported(&empty));
    }

    #[test]
    fn the_fieldcraft_menu_lists_a_citys_leves_near_the_players_level() {
        let mut catalog = HashMap::new();
        for (i, level) in [1u16, 10, 20, 30, 40, 50, 1, 10, 20, 30].iter().enumerate() {
            let g = field(4000 + i as u32, 39, *level, 170);
            catalog.insert(g.id, g);
        }
        // another class, another city, and a zone with no mining point
        catalog.insert(4500, field(4500, 40, 1, 170));
        let mut other_city = field(4501, 39, 1, 170);
        other_city.location = 1;
        catalog.insert(4501, other_city);
        catalog.insert(4502, field(4502, 39, 1, 999));
        let points: std::collections::HashSet<(u32, u32)> =
            [(170, crate::gathering::HARVEST_TYPE_MINE)]
                .into_iter()
                .collect();
        let low = field_offers(&catalog, 3, 39, 1, &points);
        assert_eq!(low.len(), CARDS);
        assert!(!low.contains(&4500) && !low.contains(&4501) && !low.contains(&4502));
        assert!(
            !low.contains(&4005),
            "the level 50 one is furthest from level 1"
        );
        let high = field_offers(&catalog, 3, 39, 50, &points);
        assert!(high.contains(&4005));
        assert!(field_offers(&catalog, 3, 39, 1, &Default::default()).is_empty());
    }

    #[test]
    fn a_gc_officer_offers_one_of_its_companys_leves_at_its_camp() {
        let gc = |id, authority, camp_zone, mob| GuildleveGamedata {
            authority,
            camp_zone,
            ..leve(id, 1280004, 40, 20036, [2, 0, 0, 0], [mob, 0, 0, 0])
        };
        let mut cat = HashMap::new();
        for g in [
            gc(20903, 40065, 129, 3200103),
            gc(20904, 40065, 129, 3200103),
            gc(21422, 40065, 132, 3200103),
            gc(20901, 40065, 129, 4000625),
            // a rescue runs too: its target is the person to save
            GuildleveGamedata {
                plate_id: 20051,
                ..gc(20902, 40065, 129, 3200103)
            },
            gc(22523, 40066, 129, 3200103),
            gc(10821, 40065, 129, 3200103),
        ] {
            cat.insert(g.id, g);
        }
        // (a target with no monster of its own runs with a stand-in)
        cat.get_mut(&20901).unwrap().mob_missing[0] = true;
        assert_eq!(company_offer(&cat, 1, 129, 0), Some(20901));
        assert_eq!(company_offer(&cat, 1, 129, ROTATION_SECS), Some(20902));
        assert_eq!(company_offer(&cat, 1, 129, 2 * ROTATION_SECS), Some(20903));
        assert_eq!(company_offer(&cat, 1, 129, 3 * ROTATION_SECS), Some(20904));
        assert_eq!(company_offer(&cat, 1, 129, 4 * ROTATION_SECS), Some(20901));
        assert_eq!(company_offer(&cat, 1, 132, 0), Some(21422));
        assert_eq!(company_offer(&cat, 2, 129, 0), Some(22523));
        assert_eq!(company_offer(&cat, 3, 129, 0), None);
    }

    #[test]
    fn a_survive_leve_runs_only_with_its_hold_known() {
        let mut sweet_revenge = leve(
            12528,
            1280073,
            40,
            PLATE_SURVIVE,
            [2, 0, 0, 0],
            [3201303, 0, 0, 0],
        );
        assert!(!is_supported(&sweet_revenge));
        sweet_revenge.survive = Some(crate::gamedata::SurviveHold {
            seconds: 300,
            recorded: true,
            waves: vec![crate::gamedata::SurviveWave {
                mob: 3200107,
                min: 1,
                max: 2,
            }],
        });
        assert!(is_supported(&sweet_revenge));
        // a horde leve (no final targets) runs once its hold is known:
        // the hold alone wins it
        let mut horde = leve(10906, 1280004, 40, PLATE_SURVIVE, [0; 4], [0; 4]);
        assert!(!is_supported(&horde));
        horde.survive = sweet_revenge.survive.clone();
        assert!(is_supported(&horde));
    }

    fn wave(mob: u32, min: u8, max: u8) -> crate::gamedata::SurviveWave {
        crate::gamedata::SurviveWave { mob, min, max }
    }

    #[test]
    fn hold_waves_grow_with_the_party() {
        // Keeping the Peace: jackals 1-2 and rams 4 (#821)
        let jackals = wave(3101405, 1, 2);
        let rams = wave(3206010, 4, 4);
        assert_eq!(wave_size(jackals, 1), 1);
        assert_eq!(wave_size(jackals, 2), 2);
        assert_eq!(wave_size(jackals, 4), 2);
        // a soloist never faces more than 2 at once, a pair 3
        assert_eq!(wave_size(rams, 1), 1);
        assert_eq!(wave_size(rams, 2), 3);
        assert_eq!(wave_size(rams, 3), 4);
        assert_eq!(wave_size(wave(1, 1, 3), 2), 2);
        assert_eq!(wave_size(wave(1, 0, 0), 1), 1);
    }

    /// Runs `hold_step` a second at a time and returns when each monster
    /// joined (seconds, wave index); each is killed `kill_after` seconds
    /// after it joins.
    fn run_hold(
        waves: &[crate::gamedata::SurviveWave],
        people: usize,
        kill_after: u64,
        secs: u64,
    ) -> Vec<(u64, usize)> {
        let mut w = HoldWaves {
            due_ms: Some(0),
            ..Default::default()
        };
        let mut joined = Vec::new();
        let mut up: Vec<u64> = Vec::new();
        for t in 0..secs {
            up.retain(|&j| t < j + kill_after);
            let (next, join) = hold_step(w, up.len(), t * 1000, people, waves);
            w = next;
            if let Some(i) = join {
                joined.push((t, i));
                up.push(t);
            }
        }
        joined
    }

    #[test]
    fn hold_waves_come_in_turn_with_a_pause_between() {
        let waves = [wave(3101405, 1, 2), wave(3206010, 4, 4)];
        // solo, each monster down 10 s after it joins: one at a time, a
        // jackal at once, one ram the solo pause after it falls, the next
        // jackal the solo pause after the ram falls
        let gap = SOLO_HOLD_WAVE_GAP_MS / 1000;
        let joined = run_hold(&waves, 1, 10, 2 * gap + 30);
        assert_eq!(joined, vec![(0, 0), (10 + gap, 1), (20 + 2 * gap, 0)]);
        // two people: the jackal pair 4 s apart, then three rams 20 s
        // after the second jackal falls
        let joined = run_hold(&waves, 2, 10, 45);
        assert_eq!(joined, vec![(0, 0), (4, 0), (34, 1), (38, 1), (42, 1)]);
    }

    #[test]
    fn a_wave_joins_a_few_seconds_apart() {
        // a party of three gets the whole group of 4, one every 4 s, so
        // their TP moves don't land together
        let joined = run_hold(&[wave(3206010, 4, 4)], 3, 60, 20);
        assert_eq!(joined, vec![(0, 0), (4, 0), (8, 0), (12, 0)]);
    }

    #[test]
    fn tutorials_run_but_stay_off_the_camp_cards() {
        let tutorial = leve(11601, 1280032, 1, 20021, [3, 0, 0, 0], [3205702, 0, 0, 0]);
        let regular = leve(11621, 1280032, 1, 20021, [3, 0, 0, 0], [3205703, 0, 0, 0]);
        assert!(is_supported(&tutorial));
        let mut cat = HashMap::new();
        cat.insert(tutorial.id, tutorial);
        cat.insert(regular.id, regular);
        assert_eq!(offers(&cat, 1280032, 0), vec![11621]);
    }

    #[test]
    fn the_rescue_bar_reads_zero_only_when_the_person_is_down() {
        assert_eq!(npc_hp_percent(3000, 3000, false), 100);
        assert_eq!(npc_hp_percent(1500, 3000, false), 50);
        assert_eq!(npc_hp_percent(1, 3000, false), 1);
        assert_eq!(npc_hp_percent(0, 3000, false), 0);
        assert_eq!(npc_hp_percent(200, 3000, true), 0);
    }

    #[test]
    fn offers_the_camps_base_level_and_rotates() {
        let mut cat = HashMap::new();
        for k in 0..10 {
            let id = 10821 + k;
            cat.insert(
                id,
                leve(id, 1280002, 1, 20021, [5, 0, 0, 0], [3205701 + k, 0, 0, 0]),
            );
        }
        // unused copies of one row
        for id in [10840, 10841] {
            cat.insert(
                id,
                leve(id, 1280002, 1, 20021, [3, 0, 0, 0], [3204101, 0, 0, 0]),
            );
        }
        // other levels, other camps, tutorials and unsupported plates
        cat.insert(
            1119,
            leve(1119, 1280002, 50, 20059, [1, 0, 0, 0], [3109003, 0, 0, 0]),
        );
        cat.insert(
            10801,
            leve(10801, 1280002, 1, 20021, [3, 0, 0, 0], [3204001, 0, 0, 0]),
        );
        cat.insert(
            10846,
            leve(10846, 1280002, 1, 20023, [3, 0, 0, 0], [0, 0, 0, 0]),
        );
        cat.insert(
            10881,
            leve(10881, 1280003, 10, 20021, [3, 0, 0, 0], [3205602, 0, 0, 0]),
        );
        let first = offers(&cat, 1280002, 0);
        assert_eq!(first, (10821..10829).collect::<Vec<_>>());
        let later = offers(&cat, 1280002, ROTATION_SECS);
        assert_eq!(later.len(), 8);
        assert_ne!(later, first, "the set rotates");
        assert!(later.iter().all(|id| (10821..10831).contains(id)));
        assert_eq!(offers(&cat, 1280003, 0), vec![10881]);
        assert!(offers(&cat, 1280099, 0).is_empty());
    }

    #[test]
    fn levemete_offers_regional_leves_only() {
        let mut cat = HashMap::new();
        cat.insert(
            11641,
            leve(11641, 1280033, 10, 20021, [5, 0, 0, 0], [3200101, 0, 0, 0]),
        );
        // a faction leve and a Grand Company leve at the same camp and level
        cat.insert(
            1101,
            leve(1101, 1280033, 10, 20021, [1, 0, 0, 0], [3200102, 0, 0, 0]),
        );
        cat.insert(
            20901,
            leve(20901, 1280033, 10, 20049, [3, 0, 0, 0], [3200103, 0, 0, 0]),
        );
        assert_eq!(offers(&cat, 1280033, 0), vec![11641]);
    }

    #[test]
    fn a_target_with_no_monster_runs_with_a_stand_in() {
        // Securing Horizon's Edge: footpads and raiders have no monster class
        let mut footpads = leve(
            11661,
            1280034,
            20,
            20021,
            [5, 5, 0, 0],
            [3280101, 3280105, 0, 0],
        );
        footpads.mob_missing = [true, true, false, false];
        assert!(is_supported(&footpads));
        // the stand-in: another target's class, a decoy's, else a local beast
        assert_eq!(
            stand_in(&[0, 2203101, 0, 0], &[2200101], &[2201001]),
            2203101
        );
        assert_eq!(stand_in(&[0; 4], &[2200101], &[2201001]), 2200101);
        assert_eq!(stand_in(&[0; 4], &[], &[2201001]), 2201001);
        assert_eq!(stand_in(&[0; 4], &[], &[]), 0);
        // a Detect leve's decoy without a monster doesn't matter
        let mut imps = leve(
            11668,
            1280034,
            20,
            20028,
            [2, 0, 0, 0],
            [3202603, 3280114, 0, 3209901],
        );
        imps.mob_missing = [false, true, false, false];
        assert!(is_supported(&imps));
        // an objective with no mob of its own counts the first one
        let mut fallback = leve(1, 1280034, 20, 20021, [2, 3, 0, 0], [3280101, 0, 0, 0]);
        fallback.mob_missing = [true, false, false, false];
        assert!(is_supported(&fallback));
    }

    #[test]
    fn needs_a_target_to_be_supported() {
        assert!(!is_supported(&leve(
            10863,
            1280005,
            20,
            20025,
            [3, 0, 0, 0],
            [0, 0, 0, 0]
        )));
        assert!(is_supported(&leve(
            10866,
            1280005,
            20,
            20028,
            [4, 0, 0, 0],
            [3202603, 3206004, 0, 0]
        )));
    }

    #[test]
    fn necrologos_leves_are_supported_by_their_pages() {
        // Necrologos: Lords of Skyey Realms: three charred pages, then the tome
        let mut orb = leve(10846, 1280007, 30, 20023, [3, 0, 0, 0], [0; 4]);
        orb.items = [12000003, 0, 0, 12000004];
        assert!(is_supported(&orb));
        assert!(is_page(&orb, 0) && !is_page(&orb, 1) && !is_page(&orb, 3));
        // no page, nothing to do
        orb.items = [0, 0, 0, 12000004];
        assert!(!is_supported(&orb));
        // a page whose named beast has no monster
        orb.items = [12000003, 0, 0, 12000004];
        orb.mobs = [3280101, 0, 0, 0];
        orb.mob_missing = [true, false, false, false];
        assert!(!is_supported(&orb));
        // Survive is still out
        assert!(!is_supported(&leve(
            10907,
            1280004,
            40,
            20027,
            [1, 0, 0, 0],
            [3203101, 0, 0, 0]
        )));
    }

    #[test]
    fn a_gather_leve_with_no_monster_uses_local_beasts() {
        // To Catch a Thief: three items, no monster named
        let mut thief = leve(10863, 1280005, 20, 20025, [3, 0, 0, 0], [0; 4]);
        thief.items = [12000058, 0, 0, 0];
        assert!(carried_by_local_beasts(&thief, 0));
        assert!(is_supported(&thief));
        // a Gather leve that names its monster keeps it
        let mut claws = leve(
            10883,
            1280003,
            10,
            20025,
            [2, 2, 0, 0],
            [3200101, 3204102, 0, 0],
        );
        claws.items = [12000043, 12000044, 0, 0];
        assert!(!carried_by_local_beasts(&claws, 0));
        assert!(is_supported(&claws));
        // a Sweep leve with nothing to defeat stays out
        assert!(!is_supported(&leve(
            11004,
            1280050,
            100,
            20021,
            [3, 0, 0, 0],
            [0; 4]
        )));
    }

    #[test]
    fn necrologos_beasts_are_local_and_near_the_leve_level() {
        let at = |x: f32| (x, 0.0, 0.0);
        let monsters = [
            (2201, 1, 5, at(10.0)),    // too weak
            (2230, 28, 32, at(400.0)), // right level, far
            (2231, 29, 31, at(50.0)),  // right level, near
            (2231, 29, 31, at(900.0)),
            (2240, 33, 36, at(20.0)), // a little strong
        ];
        let picked = pick_beasts(&monsters, at(0.0), 30, 3);
        assert_eq!(picked, vec![2231, 2230, 2240]);
        assert!(pick_beasts(&[], at(0.0), 30, 3).is_empty());
    }

    #[test]
    fn chase_stages_run_in_order() {
        // Sating the Simians: 2, then 4, then 6 galagos
        let aim = [2, 4, 6, 0];
        assert_eq!(stage(&aim, &[0, 0, 0, 0]), Some(0));
        assert_eq!(stage(&aim, &[2, 0, 0, 0]), Some(1));
        assert_eq!(stage(&aim, &[2, 4, 5, 0]), Some(2));
        assert_eq!(stage(&aim, &[2, 4, 6, 0]), None);
        // the tracker: cleared, current, hidden
        let now = [2, 1, 0, 0];
        assert_eq!(ui_state(true, &aim, &now, 0), 2);
        assert_eq!(ui_state(true, &aim, &now, 1), 1);
        assert_eq!(ui_state(true, &aim, &now, 2), 0);
        // a leve that isn't staged shows every line
        assert_eq!(ui_state(false, &aim, &now, 2), 1);
    }

    #[test]
    fn the_next_chase_group_is_further_from_camp() {
        let camp = (0.0, 0.0, 0.0);
        let from = (50.0, 0.0, 0.0);
        let points = [
            (60.0, 0.0, 0.0),  // too close to the last group
            (10.0, 0.0, 0.0),  // back towards camp
            (95.0, 0.0, 10.0), // away from camp, 40+ out
            (200.0, 0.0, 0.0),
        ];
        assert_eq!(next_stage_center(&points, camp, from), (95.0, 0.0, 10.0));
        // nothing further out: any point far enough
        assert_eq!(
            next_stage_center(&[(10.0, 0.0, 0.0), (55.0, 0.0, 0.0)], camp, from),
            (10.0, 0.0, 0.0)
        );
        assert_eq!(next_stage_center(&[], camp, from), from);
    }

    #[test]
    fn hunt_and_detect_trackers_hide_their_fifth_line() {
        assert_eq!(
            extra_line_field("PrivateGLBattleHuntNormal"),
            Some("work.searchNumber")
        );
        assert_eq!(
            extra_line_field("PrivateGLBattleDetectNormal"),
            Some("work.detectNumber")
        );
        assert_eq!(extra_line_field("PrivateGLBattleSweepNormal"), None);
    }

    #[test]
    fn veracity_targets_hide_as_the_second_monster() {
        // 10866 An Imp in Sheep's Clothing: imp 3202603 hides as a ram.
        assert_eq!(
            veracity_disguise(20028, &[3202603, 3206004, 0, 0]),
            Some(3206004)
        );
        assert_eq!(veracity_disguise(20028, &[3202603, 0, 0, 0]), None);
        assert_eq!(veracity_disguise(20021, &[3202002, 3206004, 0, 0]), None);
    }

    #[test]
    fn round_tracker_counts_one_round() {
        let aim = [2, 0, 0, 0];
        assert_eq!(
            round_line("PrivateGLBattleRoundNormal", &aim, &[1, 0, 0, 0]),
            Some((0, 1))
        );
        assert_eq!(
            round_line("PrivateGLBattleRoundNormal", &aim, &[2, 0, 0, 0]),
            Some((1, 1))
        );
        assert_eq!(
            round_line("PrivateGLBattleSweepNormal", &aim, &[2, 0, 0, 0]),
            None
        );
    }

    #[test]
    fn leve_spots_stay_at_the_camp_height() {
        // Camp Bentbranch (camp y 4): the ledges at y 13.5 and y 27 go.
        let camp = (288.0, 4.0, -543.9);
        let points = vec![
            (256.5, 7.2, -531.1),
            (243.4, 13.5, -536.8),
            (283.9, 4.0, -548.3),
            (232.7, 27.0, -559.1),
            (270.5, 5.7, -566.7),
            (321.7, 5.3, -507.5),
            (195.0, 4.0, -485.0),
            (182.0, 4.0, -495.0),
        ];
        let kept = at_camp_height(points, camp);
        assert_eq!(kept.len(), 6);
        assert!(kept.iter().all(|p| p.1 < 8.0), "{kept:?}");
    }

    #[test]
    fn leve_targets_notice_people_on_the_ground_plane() {
        // Bentbranch: Wren below the rise at 9 yalms, the marmot on it.
        assert!(noticed((256.5, -531.1), (265.5, -533.0)));
        assert!(!noticed((243.4, -536.8), (266.3, -535.7)));
    }

    #[test]
    fn leve_targets_come_to_a_member_attacking_them() {
        // #775: a marmot on the rise 27.7 yalms from the cliff base at
        // Camp Bentbranch, engaged from below
        let (marmot, below) = ((330.0, -538.3), (323.5, -511.3));
        assert!(!goes_for(marmot, below, false));
        assert!(goes_for(marmot, below, true));
        // the notice range still works for anyone
        assert!(goes_for((256.5, -531.1), (265.5, -533.0), false));
        // past the leve's range even an attacked target stays
        assert!(!goes_for((0.0, 0.0), (60.0, 0.0), true));
    }

    #[test]
    fn a_soloists_wave_keeps_targets_of_each_objective_first() {
        // 3 of objective 0, 2 of objective 1, 2 decoys; 3 up at once
        let wave = vec![
            (1, Some(0), ()),
            (1, Some(0), ()),
            (1, Some(0), ()),
            (2, Some(1), ()),
            (2, Some(1), ()),
            (9, None, ()),
            (9, None, ()),
        ];
        let up = solo_wave(wave.clone(), 3);
        assert_eq!(
            up.iter().map(|w| w.1).collect::<Vec<_>>(),
            [Some(0), Some(1), Some(0)]
        );
        assert_eq!(
            solo_wave(wave.clone(), 6)
                .iter()
                .filter(|w| w.1.is_none())
                .count(),
            1
        );
        assert_eq!(solo_wave(wave.clone(), 9), wave);
    }

    /// A soloist's leve from the first wave to done, `cap` up at a time,
    /// the oldest up killed first. The most ever up, or `None` if it gets
    /// stuck with objectives short and nothing up.
    fn play_solo(aim: [i8; 4], classes: [u32; 4], cap: usize, pages: bool) -> Option<usize> {
        let mut wave = Vec::new();
        for i in (0..4).filter(|&i| classes[i] != 0) {
            for _ in 0..(aim[i] as usize).min(MAX_UP) {
                wave.push((classes[i], Some(i), ()));
            }
        }
        let mut live: std::collections::VecDeque<usize> =
            solo_wave(wave, cap).iter().filter_map(|w| w.1).collect();
        let (mut now, mut most) = ([0i8; 4], live.len());
        let done = |now: &[i8; 4]| (0..4).all(|k| now[k] >= aim[k] || (pages && k == 3));
        while !done(&now) {
            let i = live.pop_front()?;
            now[i] += 1;
            let mut up = [0i8; 4];
            for &k in &live {
                up[k] += 1;
            }
            if let Some(k) = bring_in(i, &aim, &now, &up, &classes) {
                live.push_back(k);
            }
            most = most.max(live.len());
        }
        Some(most)
    }

    #[test]
    fn a_soloist_with_fewer_up_than_objectives_sees_every_objective() {
        // aims 3/2, one up at a time: objective 1 comes in once 0 is done
        assert_eq!(play_solo([3, 2, 0, 0], [1, 2, 0, 0], 1, false), Some(1));
        // three objectives, one up
        assert_eq!(play_solo([2, 3, 1, 0], [1, 2, 3, 0], 1, false), Some(1));
        // two up over three objectives, never more than two
        assert_eq!(play_solo([2, 3, 1, 0], [1, 2, 3, 0], 2, false), Some(2));
        // a Necrologos: pages 0-2 (the tome, 3, is no monster), one up
        assert_eq!(play_solo([2, 1, 3, 1], [1, 2, 3, 0], 1, true), Some(1));
        // the objective still short keeps coming before any other
        let (aim, classes) = ([3, 2, 0, 0], [1, 2, 0, 0]);
        assert_eq!(bring_in(0, &aim, &[1, 0, 0, 0], &[0; 4], &classes), Some(0));
        assert_eq!(bring_in(0, &aim, &[3, 0, 0, 0], &[0; 4], &classes), Some(1));
        // the most needed of the others, and none past MAX_UP of one
        let (aim, classes) = ([1, 2, 9, 0], [1, 2, 3, 0]);
        assert_eq!(bring_in(0, &aim, &[1, 0, 0, 0], &[0; 4], &classes), Some(2));
        assert_eq!(
            bring_in(0, &aim, &[1, 0, 0, 0], &[0, 0, MAX_UP as i8, 0], &classes),
            Some(1)
        );
        assert_eq!(bring_in(0, &aim, &[1, 2, 9, 0], &[0; 4], &classes), None);
    }

    #[test]
    fn a_target_after_a_kill_takes_a_free_spot() {
        // spots 0-2, targets on 0 and 2: the next goes on 1 whatever comes next
        let spot_of = HashMap::from([(10, 0), (12, 2)]);
        assert_eq!(free_spot(3, 3, &spot_of), Some(1));
        assert_eq!(free_spot(5, 3, &spot_of), Some(1));
        let full = HashMap::from([(10, 0), (11, 1), (12, 2)]);
        assert_eq!(free_spot(3, 3, &full), None);
    }

    #[test]
    fn leve_center_picks_from_every_point_where_terrain_is_known() {
        // Treespeak (#847): the gate at y 40, the spawn points near it at
        // y 20-33; the only ones at the gate's height are far off
        let camp = (-888.0, 40.0, -2192.0);
        let mut all = vec![(-930.0, 32.0, -2175.0), (-945.0, 20.0, -2174.0)];
        all.extend((0..6).map(|i| (-1069.0 - i as f32, 43.9, -1960.0)));
        let level = at_camp_height(all.clone(), camp);
        assert_eq!(level.len(), 6);
        let known = |_: f32, _: f32| Some(vec![40.0]);
        let unknown = |_: f32, _: f32| None;
        assert_eq!(center_points(&all, &level, camp, &known).len(), 8);
        assert_eq!(center_points(&all, &level, camp, &unknown).len(), 6);
    }

    #[test]
    fn leve_spots_keep_everything_when_few_are_level() {
        let camp = (0.0, 0.0, 0.0);
        let points = vec![(10.0, 0.0, 0.0), (20.0, 12.0, 0.0), (30.0, 15.0, 0.0)];
        assert_eq!(at_camp_height(points.clone(), camp), points);
    }

    #[test]
    fn spots_stay_off_the_camp() {
        // Camp Emerald Moss: the center is 30 out, and spawn points
        // within 50 of it reach back onto the aetheryte
        let camp = (-1052.0, 21.0, -1760.0);
        let points = [
            (-1056.0, 20.0, -1760.0),
            (-1040.0, 21.0, -1750.0),
            (-1026.0, 22.0, -1744.0),
            (-1010.0, 22.0, -1730.0),
        ];
        let kept = off_camp(&points, camp);
        assert_eq!(
            kept,
            vec![(-1026.0, 22.0, -1744.0), (-1010.0, 22.0, -1730.0)]
        );
        let center = (-1026.0, 22.0, -1744.0);
        let s = placement::target_spots(
            center,
            &kept,
            camp,
            MIN_CAMP_DISTANCE,
            MAX_SPOT_RANGE,
            &[],
            8,
            placement::TARGET_SPACING,
            &|_, _| None,
        );
        assert_eq!(s.spots.len(), 8);
        assert!(s.spots.iter().all(|p| {
            ((p.0 - camp.0).powi(2) + (p.2 - camp.2).powi(2)).sqrt() >= MIN_CAMP_DISTANCE
        }));
    }

    #[test]
    fn leve_spots_stay_near_the_center() {
        // #441: Camp Bentbranch after #434 — three spawn points by the
        // center, the rest 130+ yalms away.
        let center = (321.7, 5.3, -507.5);
        let points = vec![
            (195.0, 4.0, -485.0),
            (322.0, 5.3, -508.0),
            (346.0, 5.0, -512.0),
            (-10.0, 3.4, -573.0),
            (338.0, 5.5, -509.0),
            (260.0, 3.5, -380.0),
        ];
        let camp = (290.0, 5.0, -540.0);
        let s = placement::target_spots(
            center,
            &points,
            camp,
            MIN_CAMP_DISTANCE,
            MAX_SPOT_RANGE,
            &[],
            8,
            placement::TARGET_SPACING,
            &|_, _| None,
        );
        assert_eq!(s.spots.len(), 8);
        let d = |p: &(f32, f32, f32)| ((p.0 - center.0).powi(2) + (p.2 - center.2).powi(2)).sqrt();
        assert!(
            s.spots.iter().all(|p| d(p) <= MAX_SPOT_RANGE),
            "{:?}",
            s.spots
        );
        // Nothing around: the center still serves.
        let s = placement::target_spots(
            center,
            &[],
            camp,
            MIN_CAMP_DISTANCE,
            MAX_SPOT_RANGE,
            &[],
            3,
            placement::TARGET_SPACING,
            &|_, _| Some(vec![]),
        );
        assert_eq!(s.spots, vec![center]);
    }

    #[test]
    fn spread_targets_stand_on_the_ground() {
        let spot = (100.0, 46.0, -28.0);
        // a slope: the ground 4 below the spot's height
        assert_eq!(
            on_ground(spot, -8.0, 12.0, |_, _| Some(vec![42.0])),
            (92.0, 42.0, -16.0)
        );
        // a ledge overhead and the slope below: the one nearer the spot
        assert_eq!(
            on_ground(spot, 0.0, 8.0, |_, _| Some(vec![40.0, 47.0])),
            (100.0, 47.0, -20.0)
        );
        // a cliff top at full spread: pulled in to where the ground fits
        let cliff = |x: f32, _z: f32| Some(vec![if x > 110.0 { 80.0 } else { 48.0 }]);
        assert_eq!(on_ground(spot, 20.0, 0.0, cliff), (110.0, 48.0, -28.0));
        // no ground that fits anywhere out: the spot itself
        assert_eq!(on_ground(spot, 20.0, 0.0, |_, _| Some(vec![90.0])), spot);
        // terrain not known: the spot's height, as before
        assert_eq!(on_ground(spot, 3.0, 4.0, |_, _| None), (103.0, 46.0, -24.0));
    }

    #[test]
    fn spread_targets_stay_out_of_camp() {
        // #831: 12442 at Camp Emerald Moss, three spots just past 30 yalms
        // and 8 targets plus decoys spread up to 11 yalms around them.
        let camp = (-1044.0, 21.0, -1752.0);
        let dist = |x: f32, z: f32| ((x - camp.0).powi(2) + (z - camp.2).powi(2)).sqrt();
        let spots = [(-1014.0, -1752.0), (-1044.0, -1721.0), (-1066.0, -1773.0)];
        for (n, spot) in (0..12).map(|n| (n, spots[n % spots.len()])) {
            let k = (n + 1) as f32;
            let r = spot_spread(n, spots.len());
            let (dx, dz) = away_from_camp(spot, (r * (k * 2.4).sin(), r * (k * 2.4).cos()), camp);
            assert!((dx.hypot(dz) - r).abs() < 1e-3, "the spread keeps its size");
            for t in [0.25, 0.5, 1.0] {
                let d = dist(spot.0 + t * dx, spot.1 + t * dz);
                assert!(d >= dist(spot.0, spot.1) - 1e-3, "target {n} at {d}");
                assert!(d >= MIN_CAMP_DISTANCE, "target {n} at {d}");
            }
        }
        // straight at the camp: turned round
        assert_eq!(
            away_from_camp((-1014.0, -1752.0), (-8.0, 0.0), camp),
            (8.0, 0.0)
        );
        // already away: kept
        assert_eq!(
            away_from_camp((-1014.0, -1752.0), (0.0, 8.0), camp),
            (0.0, 8.0)
        );
    }

    /// Every battle leve against the placement rules (#836, #840): its
    /// center clear of aggressive open-world spawns, its first group 15
    /// yalms apart. Prints the leves that can't meet them. Needs the
    /// client install for terrain (`XIV_CLIENT`) and a test database:
    /// `cargo test -p map-server --lib -- --ignored leve_placement_report --nocapture`
    #[tokio::test]
    #[ignore = "a report over the game data; needs XIV_CLIENT"]
    async fn leve_placement_report() {
        let db = Database::open(common::test_db::fresh().await.expect("test db"))
            .await
            .expect("db");
        let zones: HashMap<u32, String> = db
            .load_zones("127.0.0.1", 1989)
            .await
            .expect("zones")
            .into_iter()
            .map(|z| (z.id, z.zone_name))
            .collect();
        let mut leves: Vec<GuildleveGamedata> = db
            .get_guildleve_gamedata()
            .await
            .expect("leves")
            .into_values()
            .filter(|g| g.class_type == 1 && field_harvest_type(g).is_none())
            .collect();
        leves.sort_by_key(|g| g.id);
        let (mut ok, mut short, mut at_15, mut grew, mut unwalked, mut no_camp) = (
            0,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        let mut farthest = 0.0f32;
        let mut calib = (0usize, 0usize);
        let mut cut_off = Vec::new();
        let (mut center_ms, mut spots_ms) = (Vec::<f64>::new(), Vec::<f64>::new());

        let mut camp_calib = (0usize, 0usize);
        for gd in &leves {
            let Ok(Some((zone_id, x, y, z))) = db.aetheryte_spot(gd.aetheryte).await else {
                no_camp.push(format!(
                    "{} zone {} L{} aetheryte {}",
                    gd.id, gd.zone_id, gd.level, gd.aetheryte
                ));
                continue;
            };
            let camp = (x, y, z);
            let name = zones.get(&zone_id).cloned();
            if let Some(n) = &name {
                await_terrain(n).await;
            }
            let floors_at = |x: f32, z: f32| match crate::terrain::floors(name.as_deref()?, x, z) {
                crate::terrain::Floors::Known(f) => Some(f),
                crate::terrain::Floors::Unknown => None,
            };
            let all_points = db.battlenpc_spawn_points(zone_id).await.unwrap_or_default();
            let points = at_camp_height(all_points.clone(), camp);
            let hostile = db
                .battlenpc_hostile_points(zone_id)
                .await
                .unwrap_or_default();
            let t = std::time::Instant::now();
            let (center, from) = placement::pick_center(
                center_points(&all_points, &points, camp, &floors_at),
                camp,
                MIN_CAMP_DISTANCE,
                &hostile,
                &floors_at,
            );
            center_ms.push(t.elapsed().as_secs_f64() * 1000.0);
            let aims: Vec<usize> = gd
                .aim_num
                .iter()
                .map(|&a| (a.max(0) as usize).min(MAX_UP))
                .collect();
            let decoys = gd
                .mobs
                .iter()
                .enumerate()
                .filter(|&(j, &m)| m != 0 && gd.aim_num[j] <= 0 && !gd.mobs[..j].contains(&m))
                .count();
            let count = if gd.plate_id == PLATE_SURVIVE {
                0
            } else if gd.plate_id == PLATE_CHASE {
                aims.iter().copied().max().unwrap_or(0)
            } else {
                let per = if gd.plate_id == PLATE_DISGUISED { 2 } else { 1 };
                aims.iter().sum::<usize>() * per + EXTRAS * decoys
            };
            // aggressive when any target or decoy class is
            let mut aggressive = false;
            for k in 0..4 {
                let m = if gd.aim_num[k] > 0 {
                    target_of(gd, k)
                } else {
                    gd.mobs[k]
                };
                if m == 0 {
                    continue;
                }
                if let Ok(Some(c)) = db.monster_class_for_name(m).await
                    && db.monster_class_aggressive(c).await.unwrap_or(false)
                {
                    aggressive = true;
                }
            }
            let widest = if aggressive {
                placement::SIGHT_SPACING
            } else {
                placement::TARGET_SPACING
            };
            let layout = |widest: f32| {
                placement::target_spots(
                    center,
                    &off_camp(&points, camp),
                    camp,
                    MIN_CAMP_DISTANCE,
                    MAX_SPOT_RANGE,
                    &hostile,
                    count,
                    widest,
                    &floors_at,
                )
            };
            let t = std::time::Instant::now();
            let spots = layout(widest);
            spots_ms.push(t.elapsed().as_secs_f64() * 1000.0);
            let narrow = layout(placement::TARGET_SPACING);
            let flat = |a: (f32, f32, f32), b: (f32, f32, f32)| (a.0 - b.0).hypot(a.2 - b.2);
            let far = |s: &placement::Spots| {
                s.spots
                    .iter()
                    .map(|&p| flat(p, center))
                    .fold(0.0f32, f32::max)
            };
            let (far_w, far_n) = (far(&spots), far(&narrow));
            farthest = farthest.max(far_w);
            if count > 0 && far_w - far_n >= 10.0 {
                grew.push(format!(
                    "{} zone {zone_id}: farthest target {far_n:.0} -> {far_w:.0} yalms from the center",
                    gd.id
                ));
            }
            let from_camp =
                placement::Reach::from_camp(camp, placement::CAMP_WALK_RANGE, &floors_at);
            for &p in points
                .iter()
                .filter(|p| flat(**p, camp) <= placement::CAMP_WALK_RANGE)
            {
                if floors_at(p.0, p.2).is_some() {
                    camp_calib.0 += 1;
                    if from_camp.reaches(p) {
                        camp_calib.1 += 1;
                    }
                }
            }
            if count > 0
                && (flat(center, camp) > placement::CAMP_WALK_RANGE || !from_camp.reaches(center))
            {
                cut_off.push(format!(
                    "{} zone {zone_id}: center {center:?}, {:.0} yalms from the camp",
                    gd.id,
                    flat(center, camp)
                ));
            }

            let reach = placement::Reach::from(center, &floors_at);
            let walk = |to: (f32, f32, f32)| reach.reaches(to);
            // for scale: the spawn points near the center the same walk check reaches
            for &p in points
                .iter()
                .filter(|p| flat(**p, center) <= MAX_SPOT_RANGE && flat(**p, center) > 1.0)
            {
                if floors_at(p.0, p.2).is_some() {
                    calib.0 += 1;
                    if reach.reaches(p) {
                        calib.1 += 1;
                    }
                }
            }
            let in_camp = spots
                .spots
                .iter()
                .filter(|&&p| flat(p, camp) < MIN_CAMP_DISTANCE)
                .count();
            // spawn points are ground monsters walk already: only the new spots
            let no_walk = spots
                .spots
                .iter()
                .filter(|&&p| !points.contains(&p) && !walk(p))
                .count();
            if count > 0 && no_walk > 0 {
                unwalked.push(format!(
                    "{} zone {zone_id}: {no_walk} of {} targets (not spawn points) not reached on foot from the center",
                    gd.id,
                    spots.spots.len()
                ));
            }
            let terrain = if floors_at(center.0, center.2).is_some() {
                ""
            } else {
                " (no terrain)"
            };
            let fits = count == 0 || (spots.spacing >= widest && spots.spots.len() >= count);
            let fits_15 = count == 0
                || (spots.spacing >= placement::TARGET_SPACING && spots.spots.len() >= count);
            let center_ok = from != placement::CenterFrom::Blocked;
            if center_ok && fits && in_camp == 0 {
                ok += 1;
            } else {
                let line = format!(
                    "{} zone {zone_id} plate {} L{}{}: center {from:?}, {count} targets at {} yalms ({} spots){}{terrain}",
                    gd.id,
                    gd.plate_id,
                    gd.level,
                    if aggressive { " aggressive" } else { "" },
                    spots.spacing,
                    spots.spots.len(),
                    if in_camp > 0 {
                        format!(", {in_camp} in camp")
                    } else {
                        String::new()
                    }
                );
                // a soloist gets as many up at once as fit 15 apart
                let line = if count > 0 && spots.spacing < placement::TARGET_SPACING {
                    let up = placement::fit_at(
                        center,
                        &off_camp(&points, camp),
                        camp,
                        MIN_CAMP_DISTANCE,
                        MAX_SPOT_RANGE,
                        &hostile,
                        placement::TARGET_SPACING,
                        &floors_at,
                    );
                    format!("{line}; solo {} up at once", up.min(count))
                } else {
                    line
                };
                if fits_15 && center_ok && in_camp == 0 {
                    at_15.push(line);
                } else {
                    short.push(line);
                }
            }
        }
        println!(
            "{ok} of {} battle leves with a camp meet the placement rules; {} more fall back to 15 yalms; {} can't meet 15",
            leves.len() - no_camp.len(),
            at_15.len(),
            short.len()
        );
        println!("farthest target from its center: {farthest:.1} yalms");
        // time per leve (build with --release for numbers that mean anything)
        for (what, ms) in [
            ("pick_center", &mut center_ms),
            ("target_spots", &mut spots_ms),
        ] {
            ms.sort_by(f64::total_cmp);
            if let (Some(max), false) = (ms.last(), ms.is_empty()) {
                println!(
                    "{what}: median {:.1} ms, max {max:.1} ms over {} leves",
                    ms[ms.len() / 2],
                    ms.len()
                );
            }
        }
        println!(
            "for scale, spawn points near a center reached on foot from it: {} of {}",
            calib.1, calib.0
        );
        println!(
            "for scale, spawn points within {} of a camp reached on foot from it: {} of {}",
            placement::CAMP_WALK_RANGE,
            camp_calib.1,
            camp_calib.0
        );
        println!("\n## Can't meet 15 yalms or a clear center");
        for line in &short {
            println!("{line}");
        }
        println!("\n## Aggressive, fall back to 15 yalms");
        for line in &at_15 {
            println!("{line}");
        }
        println!("\n## Farthest target grew 10+ yalms with the wider spacing");
        for line in &grew {
            println!("{line}");
        }
        println!("\n## Targets not reached on foot from the center");
        for line in &unwalked {
            println!("{line}");
        }
        println!(
            "\n## Center not reached on foot from the camp (or over {} yalms from it)",
            placement::CAMP_WALK_RANGE
        );
        for line in &cut_off {
            println!("{line}");
        }

        println!("\n## No camp spot in the data ({})", no_camp.len());
        for line in &no_camp {
            println!("{line}");
        }
    }

    #[test]
    fn shared_spots_spread_wider_each_pass() {
        assert_eq!(spot_spread(0, 3), 0.0);
        assert_eq!(spot_spread(2, 3), 0.0);
        assert_eq!(spot_spread(3, 3), 3.0);
        assert_eq!(spot_spread(6, 3), 6.0);
        assert_eq!(spot_spread(5, 24), 0.0);
    }

    fn ordinary() -> LowerKind<'static> {
        LowerKind {
            rescuee: None,
            crates: &[],
            guide: None,
            holding: false,
        }
    }

    const HERE: (f32, f32, f32) = (10.0, 2.0, -5.0);

    #[test]
    fn lowering_an_ordinary_leve_moves_its_targets_to_free_spots() {
        assert_eq!(
            lowered(&ordinary(), 7, Some(0), Some(HERE)),
            Lowered::OnSpot
        );
        // a decoy too
        assert_eq!(lowered(&ordinary(), 8, None, Some(HERE)), Lowered::OnSpot);
    }

    #[test]
    fn lowering_keeps_a_disguised_beast_a_target_on_a_spot() {
        // the disguise is carried over by the caller; the beast is an
        // ordinary target as far as where it goes
        assert_eq!(
            lowered(&ordinary(), 9, Some(1), Some(HERE)),
            Lowered::OnSpot
        );
    }

    #[test]
    fn lowering_an_errand_leaves_its_crates_standing() {
        let crates = [20, 21, 22];
        let kind = LowerKind {
            crates: &crates,
            ..ordinary()
        };
        for id in crates {
            assert_eq!(lowered(&kind, id, None, Some(HERE)), Lowered::Keep);
        }
    }

    #[test]
    fn lowering_an_errand_leaves_its_guide_walking() {
        let kind = LowerKind {
            guide: Some(30),
            ..ordinary()
        };
        assert_eq!(lowered(&kind, 30, None, Some(HERE)), Lowered::Keep);
    }

    #[test]
    fn lowering_a_hold_replaces_its_attackers_where_they_stand() {
        let kind = LowerKind {
            holding: true,
            ..ordinary()
        };
        assert_eq!(lowered(&kind, 40, None, Some(HERE)), Lowered::Where(HERE));
        // one already gone stays counted as it was
        assert_eq!(lowered(&kind, 41, None, None), Lowered::Keep);
        // after the hold its targets are ordinary
        assert_eq!(
            lowered(&ordinary(), 42, Some(0), Some(HERE)),
            Lowered::OnSpot
        );
    }

    #[test]
    fn lowering_a_rescue_keeps_the_person_and_the_ambush_around_them() {
        let kind = LowerKind {
            rescuee: Some(50),
            ..ordinary()
        };
        assert_eq!(lowered(&kind, 50, None, Some(HERE)), Lowered::Keep);
        assert_eq!(
            lowered(&kind, 51, Some(0), Some(HERE)),
            Lowered::Where(HERE)
        );
    }

    #[test]
    fn each_star_past_the_first_is_three_levels() {
        assert_eq!(monster_level_at(40, 1), 40);
        assert_eq!(monster_level_at(40, 2), 43);
        assert_eq!(monster_level_at(40, 5), 52);
        // lowering 2 -> 1 undoes it, as lower_difficulty works it back
        let (at2, from) = (monster_level_at(40, 2), 2u32);
        assert_eq!(monster_level_at(at2 - 3 * (from - 1), 1), 40);
        assert!(reward_gil(40, 1) < reward_gil(40, 2));
    }

    #[test]
    fn reward_grows_with_level_and_difficulty() {
        assert!(reward_gil(1, 1) < reward_gil(1, 5));
        assert!(reward_gil(1, 3) < reward_gil(20, 3));
        assert_eq!(reward_gil(1, 1), 140);
    }
}
