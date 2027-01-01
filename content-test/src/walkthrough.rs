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

//! The `walkthrough` bridge: a spec-side userdata that drives the real
//! map-server [`LuaEngine`] through a quest's hooks and lets a Lua spec
//! assert on the side effects.
//!
//! # How it works
//!
//! A quest script is a set of hooks (`onStart`, `onStateChange`, `onTalk`,
//! `onPush`, …) that, instead of touching the world directly, push typed
//! [`LuaCommand`]s onto an outbox the engine drains after each call. When a
//! hook calls `callClientFunction(...)` it *yields*, parking a coroutine,
//! and resumes only when the client's next `EventUpdate` arrives.
//!
//! This harness reproduces that loop headlessly. A [`Walkthrough`] holds:
//!   * a freshly-built [`LuaEngine`] (its own VM cache + coroutine scheduler,
//!     so specs can't contaminate each other),
//!   * the tracked quest state (`sequence`, `flags`, `counters`), which it
//!     threads into the [`PlayerSnapshot`] / [`LuaQuestHandle`] of every hook
//!     call. This is mandatory: the engine's `data:SetFlag(n)` binding only
//!     *enqueues* a `QuestSetFlag` command. It does **not** mutate the
//!     snapshot, so nothing but this harness advances the flags between
//!     steps.
//!
//! Drivers (`onStart`/`stateChange`/`talk`/`push`/`emote`) fire a hook and
//! reset the "current step" command buffer; resumes (`ack`/`answer`) feed a
//! simulated client `EventUpdate` into the parked coroutine and *extend* the
//! buffer. The `emote` driver additionally resumes through `wait(n)` time
//! parks (man0u1's `onEmote` opens with `wait(2.5)`) by fast-forwarding the
//! scheduler clock and ticking the engine — the headless mirror of the live
//! game-loop ticker.
//! Every quest-state command that comes back is applied to the tracked state.
//! Assertions (`expect*`) check the current step's commands (or the tracked
//! state) and raise a Lua error on mismatch, which the runner reports as a
//! failed test.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use mlua::{AnyUserData, UserData, UserDataMethods};

use common::luaparam::LuaParam;
use map_server::lua::command::{CommandQueue, LuaCommand, LuaCommandArg};
use map_server::lua::userdata::{LuaQuestHandle, PlayerSnapshot};
use map_server::lua::{LuaEngine, LuaNpcSpec, QuestHookArg, QuestStateSnapshot};

/// Wrap a harness assertion/driver error (a `String`) as a Lua runtime error
/// so it surfaces as a failed spec instead of aborting the whole run.
fn lua_err(message: String) -> mlua::Error {
    mlua::Error::RuntimeError(message)
}

/// Synthetic player id used for every walkthrough. Each [`Walkthrough`] owns
/// its own engine + scheduler, so a fixed id can't collide across specs.
const PLAYER_ID: u32 = 0x0250_0001;

/// The spec-facing driver for one quest playthrough.
pub struct Walkthrough {
    engine: LuaEngine,
    script_path: std::path::PathBuf,
    quest_id: u32,
    zone_id: u32,

    // Tracked quest state, threaded into every hook call.
    sequence: u32,
    flags: u32,
    counters: [u16; 4],

    /// Commands drained by the most recent driver + its resumes. Reset by a
    /// driver, extended by `ack`/`answer`. Assertions read this.
    step: Vec<LuaCommand>,

    /// Quest ids handed to the player via `AddQuest` (e.g. the SEQ_010 → next
    /// quest handoff) and completed via `CompleteQuest`, for `expectHandoff`.
    added: Vec<u32>,
    completed: Vec<u32>,

    /// (item_id, quantity) the player carries, set by `give` and kept in step
    /// with the quest's own `AddItem`/`RemoveItem` calls. `HasItem` and
    /// `GetItemQuantity` read it through the snapshot.
    inventory: Vec<(u32, i32)>,

    /// Bag slots taken by other items (`fillBag`), on top of one slot per
    /// tracked item, so a spec can run a step with a full bag (#918).
    filler_slots: usize,
    /// The character's home city as `GetInitialTown` reports it (1 Limsa,
    /// 2 Gridania, 3 Ul'dah); 0 = none, as an old save (#1019).
    initial_town: u8,

    /// EXP and gil the quest has paid so far, for the disconnect sweep.
    exp_total: i64,
    gil_total: i64,
    /// Seals the quest has paid so far, any company.
    seals_total: i64,

    /// What the spec did, for the disconnect sweep to replay. `None` for a
    /// replay itself.
    recording: Option<Arc<Mutex<Recording>>>,

    /// Accepting the quest itself (`AcceptQuest`, an `AddQuest` of its own
    /// id at SEQ_ACCEPT) puts it in the journal at sequence 0 and runs
    /// `onStart`, as the server does. Only the disconnect explorer models
    /// this; the specs drive `onStart` themselves.
    accepts: bool,
    /// An accept is waiting for its `onStart`.
    pending_start: bool,
}

/// One argument of a recorded hook call.
#[derive(Clone, Debug)]
pub enum Arg {
    Npc(u32),
    Int(i64),
    Str(String),
    Bool(bool),
}

/// One state-changing thing a spec did to a walkthrough. Every spec method
/// that changes state goes through [`Walkthrough::act`], so a recording
/// replays the spec exactly.
#[derive(Clone, Debug)]
pub enum Action {
    /// Fire a quest hook; `drive_time` resumes `wait(n)` parks after it.
    Fire {
        hook: String,
        args: Vec<Arg>,
        drive_time: bool,
    },
    /// Resume the waiting client call (`ack`/`answer`).
    Resume(Vec<LuaParam>),
    Counter(usize, u16),
    SetFlag(u32),
    Give(u32, i32),
    FillBag(usize),
    FreeSlot,
    InitialTown(u8),
    Unique(Vec<u32>),
}

/// A walkthrough's start and everything a spec did to it.
#[derive(Clone, Debug)]
pub struct Recording {
    pub script_root: PathBuf,
    pub code: String,
    pub start_sequence: u32,
    pub actions: Vec<Action>,
}

/// Recordings of the walkthroughs started since the last [`take_recordings`].
static RECORDINGS: Mutex<Vec<Arc<Mutex<Recording>>>> = Mutex::new(Vec::new());

/// The recordings of every walkthrough started since the last call.
pub fn take_recordings() -> Vec<Recording> {
    let taken = std::mem::take(&mut *RECORDINGS.lock().unwrap());
    taken
        .into_iter()
        .map(|r| r.lock().unwrap().clone())
        .collect()
}

/// What a playthrough ended with: what was saved and what was paid.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub completed: Vec<u32>,
    pub added: Vec<u32>,
    pub inventory: Vec<(u32, i32)>,
    pub exp: i64,
    pub gil: i64,
    pub seals: i64,
    pub sequence: u32,
    pub flags: u32,
    pub counters: [u16; 4],
}

/// `SEQ_ACCEPT` in `quest.lua`: a quest on offer, not yet accepted.
pub(crate) const SEQ_ACCEPT: u32 = 65_535;

/// The catalog id `fillBag` fills the bag with: no quest gives it.
const FILLER_ITEM: u32 = 10_009_999;

impl Walkthrough {
    /// Build a walkthrough for a quest by its class code (e.g. `"Man0l0"`).
    /// Resolves the on-disk script path and the quest id; errors if either is
    /// unknown so the spec fails loudly instead of silently no-opping.
    ///
    /// `start_sequence` seeds the tracked sequence so a spec can pick up a quest
    /// mid-flight: e.g. start at SEQ_010 to walk the post-combat town leg and
    /// the hand-off, without re-running the SEQ_000 tutorial (whose flags the
    /// content warp clears anyway).
    pub fn new(script_root: &Path, quest_code: &str, start_sequence: u32) -> Result<Self, String> {
        let mut w = Self::unrecorded(script_root, quest_code, start_sequence)?;
        let recording = Arc::new(Mutex::new(Recording {
            script_root: script_root.to_path_buf(),
            code: quest_code.to_string(),
            start_sequence,
            actions: Vec::new(),
        }));
        RECORDINGS.lock().unwrap().push(recording.clone());
        w.recording = Some(recording);
        Ok(w)
    }

    /// A walkthrough that records nothing (the disconnect sweep's replays).
    pub fn unrecorded(
        script_root: &Path,
        quest_code: &str,
        start_sequence: u32,
    ) -> Result<Self, String> {
        let lower = quest_code.to_lowercase();
        let prefix: String = lower.chars().take(3).collect();
        let script_path = script_root
            .join("quests")
            .join(&prefix)
            .join(format!("{lower}.lua"));
        if !script_path.exists() {
            return Err(format!(
                "quest script not found for '{quest_code}': {}",
                script_path.display()
            ));
        }
        // Codes missing from the table come from gamedata_quests (zone 0).
        let (quest_id, zone_id) = resolve_quest(quest_code)
            .or_else(|| {
                quest_rows(script_root)
                    .into_iter()
                    .find(|(_, class, _)| class.eq_ignore_ascii_case(quest_code))
                    .map(|(id, _, _)| (id, 0))
            })
            .ok_or_else(|| format!("unknown quest code '{quest_code}': not in gamedata_quests"))?;
        let engine = LuaEngine::new(script_root.to_path_buf());
        if let Some(min_level) = quest_min_level(script_root, quest_id) {
            engine
                .catalogs()
                .install_quest(quest_id, quest_code, min_level);
        }
        Ok(Self {
            engine,
            script_path,
            quest_id,
            zone_id,
            sequence: start_sequence,
            flags: 0,
            counters: [0; 4],
            step: Vec::new(),
            added: Vec::new(),
            completed: Vec::new(),
            inventory: Vec::new(),
            filler_slots: 0,
            initial_town: 0,
            exp_total: 0,
            gil_total: 0,
            seals_total: 0,
            recording: None,
            accepts: false,
            pending_start: false,
        })
    }

    /// Record an action, then do it.
    pub fn act(&mut self, action: Action) -> Result<(), String> {
        if let Some(recording) = &self.recording {
            recording.lock().unwrap().actions.push(action.clone());
        }
        self.run(&action)
    }

    /// Do an action without recording it.
    pub fn run(&mut self, action: &Action) -> Result<(), String> {
        match action {
            Action::Fire {
                hook,
                args,
                drive_time,
            } => {
                let args = args
                    .iter()
                    .map(|a| match a {
                        Arg::Npc(class_id) => self.make_npc(*class_id),
                        Arg::Int(v) => QuestHookArg::Int(*v),
                        Arg::Str(v) => QuestHookArg::Str(v.clone()),
                        Arg::Bool(v) => QuestHookArg::Bool(*v),
                    })
                    .collect();
                self.fire(hook, args)?;
                if *drive_time {
                    self.drive_time_parks()?;
                }
            }
            Action::Resume(params) => self.resume(params)?,
            Action::Counter(idx, value) => {
                *self
                    .counters
                    .get_mut(*idx)
                    .ok_or_else(|| format!("no quest counter {idx}"))? = *value;
            }
            Action::SetFlag(idx) => self.flags |= 1 << idx,
            Action::Give(item, qty) => self.change_item(*item, *qty),
            Action::FillBag(free) => self.fill_bag(*free),
            Action::FreeSlot => self.filler_slots = self.filler_slots.saturating_sub(1),
            Action::InitialTown(town) => self.initial_town = *town,
            Action::Unique(ids) => self.engine.catalogs().install_unique_items(ids),
        }
        Ok(())
    }

    /// Make every `math.random` roll its lowest value (0 with no bound, else
    /// the lower bound), so a branch behind a lucky roll (a rare drop) is
    /// always taken and a search is the same from run to run.
    pub(crate) fn lucky_rolls(&mut self) {
        if let Ok((lua, _)) = self.engine.load_script(&self.script_path) {
            let _ = lua
                .load(
                    "math.random = function(m, n) \
                     if m == nil then return 0 end \
                     if n == nil then return 1 end \
                     return m end",
                )
                .exec();
        }
    }

    /// Put the player in another zone (for a talk that checks
    /// `player:GetZoneID()`).
    pub(crate) fn set_zone(&mut self, zone_id: u32) {
        self.zone_id = zone_id;
    }

    /// The quest this walkthrough plays.
    pub fn quest_id(&self) -> u32 {
        self.quest_id
    }

    /// Whether a script is waiting on a client call (a scene, a menu).
    pub fn waiting_on_client(&self) -> bool {
        self.engine
            .scheduler()
            .lock()
            .map(|s| s.pending_event_count() > 0)
            .unwrap_or(false)
    }

    /// What a disconnect does to a waiting script: the session end purges
    /// it, and the rest of it never runs (`handle_session_end`).
    pub fn disconnect(&mut self) {
        if let Ok(mut s) = self.engine.scheduler().lock() {
            s.purge_owner(PLAYER_ID);
            s.discard_parked_event(PLAYER_ID);
        }
    }

    /// What login does for an active quest: re-run `onStateChange` at the
    /// saved sequence to rebuild its NPC markers. Returns the marked NPCs as
    /// (class id, talk, push, emote); empty once the quest is complete.
    pub fn relog(&mut self) -> Vec<(u32, bool, bool, bool)> {
        if self.completed.contains(&self.quest_id) {
            return Vec::new();
        }
        let seq = self.sequence as i64;
        let _ = self.fire("onStateChange", vec![QuestHookArg::Int(seq)]);
        self.step
            .iter()
            .filter_map(|c| match c {
                LuaCommand::QuestSetEnpc {
                    actor_class_id,
                    is_talk_enabled,
                    is_push_enabled,
                    is_emote_enabled,
                    ..
                } => Some((
                    *actor_class_id,
                    *is_talk_enabled,
                    *is_push_enabled,
                    *is_emote_enabled,
                )),
                _ => None,
            })
            .collect()
    }

    /// What the playthrough has saved and paid so far.
    pub fn outcome(&self) -> Outcome {
        let mut inventory: Vec<(u32, i32)> = self
            .inventory
            .iter()
            .copied()
            .filter(|(_, q)| *q != 0)
            .collect();
        inventory.sort();
        Outcome {
            completed: self.completed.clone(),
            added: self.added.clone(),
            inventory,
            exp: self.exp_total,
            gil: self.gil_total,
            seals: self.seals_total,
            sequence: self.sequence,
            flags: self.flags,
            counters: self.counters,
        }
    }

    fn snapshot(&self) -> PlayerSnapshot {
        PlayerSnapshot {
            actor_id: PLAYER_ID,
            zone_id: self.zone_id,
            // A quest on offer isn't in the journal yet, so
            // `player:HasQuest(quest)` is false there, as on the server.
            active_quests: if self.sequence == SEQ_ACCEPT {
                Vec::new()
            } else {
                vec![self.quest_id]
            },
            active_quest_states: vec![self.quest_state()],
            inventory: self.inventory.clone(),
            inventory_slots: self.bag_slots(),
            initial_town: self.initial_town,
            ..Default::default()
        }
    }

    fn quest_state(&self) -> QuestStateSnapshot {
        QuestStateSnapshot {
            quest_id: self.quest_id,
            sequence: self.sequence,
            flags: self.flags,
            counters: self.counters,
            npc_ls_from: 0,
            npc_ls_msg_step: 0,
        }
    }

    fn handle(&self) -> LuaQuestHandle {
        LuaQuestHandle {
            player_id: PLAYER_ID,
            quest_id: self.quest_id,
            has_quest: true,
            sequence: self.sequence,
            flags: self.flags,
            counters: self.counters,
            npc_ls_from: 0,
            npc_ls_msg_step: 0,
            // Replaced inside `call_quest_hook`; a placeholder is fine.
            queue: CommandQueue::new(),
        }
    }

    /// A throwaway NPC the quest's `onTalk`/`onPush` reads only via
    /// `npc:GetActorClassId()`, so only `actor_class_id` needs to be real.
    pub(crate) fn make_npc(&self, class_id: u32) -> QuestHookArg {
        QuestHookArg::Npc(LuaNpcSpec {
            actor_id: 0x4600_0000 | (class_id & 0x00FF_FFFF),
            name: String::new(),
            class_name: "PopulaceStandard".to_string(),
            class_path: "/Chara/Npc/Populace/PopulaceStandard".to_string(),
            unique_id: format!("npc_{class_id}"),
            zone_id: self.zone_id,
            zone_name: String::new(),
            state: 0,
            pos: (0.0, 0.0, 0.0),
            rotation: 0.0,
            actor_class_id: class_id,
            quest_graphic: 0,
        })
    }

    /// Fire a hook, replacing the current step's command buffer.
    pub(crate) fn fire(&mut self, hook: &str, extra: Vec<QuestHookArg>) -> Result<(), String> {
        let snapshot = self.snapshot();
        let handle = self.handle();
        let result = self
            .engine
            .call_quest_hook(&self.script_path, hook, snapshot, handle, extra);
        self.step = result.commands.clone();
        self.apply(&result.commands);
        if let Some(e) = result.error {
            return Err(format!("{hook} errored: {e}"));
        }
        Ok(())
    }

    /// Resume through any `wait(n)` time parks the current step left behind:
    /// fast-forward every parked deadline, then tick the engine and fold the
    /// resumed batches into the step buffer. This is the headless mirror of
    /// the live game-loop ticker (`LuaEngine::tick` once per tick) and the
    /// testkit's `advance_one_time_park`, minus the wall-clock sleep. Bounded
    /// so a pathological wait-loop fails the spec instead of hanging the run.
    pub(crate) fn drive_time_parks(&mut self) -> Result<(), String> {
        const MAX_WAIT_HOPS: usize = 8;
        for _ in 0..MAX_WAIT_HOPS {
            let pending = self
                .engine
                .scheduler()
                .lock()
                .map(|s| s.pending_time_count())
                .unwrap_or(0);
            if pending == 0 {
                return Ok(());
            }
            if let Ok(mut scheduler) = self.engine.scheduler().lock() {
                scheduler.expire_time_parks();
            }
            for (_owner, commands) in self.engine.tick() {
                self.apply(&commands);
                self.step.extend(commands);
            }
        }
        Err(format!(
            "coroutines still parked on wait() after {MAX_WAIT_HOPS} scheduler hops"
        ))
    }

    /// Resume a parked coroutine with a simulated client `EventUpdate`,
    /// extending the current step's command buffer.
    pub(crate) fn resume(&mut self, params: &[LuaParam]) -> Result<(), String> {
        // The bag as it is now, as the server reads it on every resume.
        let bag = (self.inventory.clone(), self.bag_slots());
        match self
            .engine
            .fire_player_event_and_drain_with_bag(PLAYER_ID, params, Some(bag))
        {
            Some(commands) => {
                self.apply(&commands);
                self.step.extend(commands);
                Ok(())
            }
            None => Err(
                "no parked coroutine to resume: did the previous step delegate to the client \
                 (callClientFunction)? ack()/answer() only follow a step that yielded"
                    .to_string(),
            ),
        }
    }

    /// Fold the quest-state subset of a command batch into the tracked state.
    /// Non-quest commands (event RPCs, zone changes, director ops) are left
    /// for the spec to assert on but don't mutate state here.
    fn apply(&mut self, commands: &[LuaCommand]) {
        for c in commands {
            match c {
                LuaCommand::QuestStartSequence { sequence, .. } => self.sequence = *sequence,
                LuaCommand::QuestSetFlag { bit, .. } if *bit < 32 => self.flags |= 1u32 << *bit,
                LuaCommand::QuestClearFlag { bit, .. } if *bit < 32 => {
                    self.flags &= !(1u32 << *bit)
                }
                LuaCommand::QuestClearFlags { .. } => self.flags = 0,
                // `quest:GetData():ClearData()` wipes all per-quest data: the
                // openers call it in doContentArea/doExitTrigger right before
                // StartSequence(SEQ_005).
                LuaCommand::QuestClearData { .. } => {
                    self.flags = 0;
                    self.counters = [0; 4];
                }
                LuaCommand::QuestSetCounter { idx, value, .. } if (*idx as usize) < 4 => {
                    self.counters[*idx as usize] = *value;
                }
                LuaCommand::QuestIncCounter { idx, .. } if (*idx as usize) < 4 => {
                    let s = &mut self.counters[*idx as usize];
                    *s = s.saturating_add(1);
                }
                LuaCommand::QuestDecCounter { idx, .. } if (*idx as usize) < 4 => {
                    let s = &mut self.counters[*idx as usize];
                    *s = s.saturating_sub(1);
                }
                LuaCommand::AddQuest { quest_id, .. } => {
                    self.added.push(*quest_id);
                    if self.accepts && *quest_id == self.quest_id && self.sequence == SEQ_ACCEPT {
                        self.sequence = 0;
                        self.flags = 0;
                        self.counters = [0; 4];
                        self.pending_start = true;
                    }
                }
                LuaCommand::AddExp { exp, .. } => self.exp_total += *exp as i64,
                LuaCommand::AddGil { amount, .. } => self.gil_total += *amount as i64,
                LuaCommand::AddSeals { amount, .. } => self.seals_total += *amount as i64,
                LuaCommand::CompleteQuest { quest_id, .. } => self.completed.push(*quest_id),
                LuaCommand::AddItem {
                    item_id, quantity, ..
                } => self.change_item(*item_id, *quantity),
                LuaCommand::RemoveItem {
                    catalog_id,
                    quantity,
                    ..
                } => self.change_item(*catalog_id, -*quantity),
                // Fewer held, fewer taken, as the server's TakeBackItem.
                LuaCommand::TakeBackItem {
                    catalog_id,
                    quantity,
                    ..
                } => {
                    let held = self
                        .inventory
                        .iter()
                        .find(|(id, _)| id == catalog_id)
                        .map_or(0, |(_, q)| *q);
                    self.change_item(*catalog_id, -(*quantity).min(held));
                }
                _ => {}
            }
        }
    }

    // --- assertions ----------------------------------------------------

    fn expect_start_sequence(&self, seq: u32) -> Result<(), String> {
        if self.step.iter().any(
            |c| matches!(c, LuaCommand::QuestStartSequence { sequence, .. } if *sequence == seq),
        ) {
            Ok(())
        } else {
            Err(format!(
                "expected StartSequence({seq}), got [{}]",
                summarize(&self.step)
            ))
        }
    }

    fn expect_flag_set(&self, bit: u8) -> Result<(), String> {
        if self
            .step
            .iter()
            .any(|c| matches!(c, LuaCommand::QuestSetFlag { bit: b, .. } if *b == bit))
        {
            Ok(())
        } else {
            Err(format!(
                "expected SetFlag({bit}), got [{}]",
                summarize(&self.step)
            ))
        }
    }

    fn expect_enpc(&self, class: u32, flag: u8) -> Result<(), String> {
        match self.step.iter().find_map(|c| match c {
            LuaCommand::QuestSetEnpc {
                actor_class_id,
                quest_flag_type,
                ..
            } if *actor_class_id == class => Some(*quest_flag_type),
            _ => None,
        }) {
            Some(f) if f == flag => Ok(()),
            Some(f) => Err(format!("ENPC {class}: expected flag {flag}, got {f}")),
            None => Err(format!(
                "expected SetEnpc for class {class}, got [{}]",
                summarize(&self.step)
            )),
        }
    }

    /// Negative mirror of [`expect_enpc`]: the step must contain NO
    /// `QuestSetEnpc` for the class at all — the scoping assertion for
    /// split-class casts (e.g. man0u1's stage vs gate F'lhaminn, where
    /// arming one class must not touch the other's spawn).
    fn expect_no_enpc(&self, class: u32) -> Result<(), String> {
        match self.step.iter().find_map(|c| match c {
            LuaCommand::QuestSetEnpc {
                actor_class_id,
                quest_flag_type,
                ..
            } if *actor_class_id == class => Some(*quest_flag_type),
            _ => None,
        }) {
            Some(f) => Err(format!(
                "expected NO SetEnpc for class {class}, but found one with flag {f}: [{}]",
                summarize(&self.step)
            )),
            None => Ok(()),
        }
    }

    /// The NPC linkshell line the step said (or that it said none), and that
    /// it closed the event: a call left open locks the player.
    fn expect_call_line(&self, want: Option<u32>) -> Result<(), String> {
        self.expect_call_closed()?;
        let said: Vec<u32> = self
            .step
            .iter()
            .filter_map(|c| match c {
                LuaCommand::SendGameMessageLocalizedDisplayName { text_id, .. } => {
                    Some(u32::from(*text_id))
                }
                _ => None,
            })
            .collect();
        if said != want.into_iter().collect::<Vec<_>>() {
            return Err(format!("expected call line {want:?}, got {said:?}"));
        }
        Ok(())
    }

    fn expect_call_closed(&self) -> Result<(), String> {
        if !self
            .step
            .iter()
            .any(|c| matches!(c, LuaCommand::EndEvent { .. }))
        {
            return Err("the call left the event open (no EndEvent)".to_string());
        }
        Ok(())
    }

    /// `quest:NewNpcLsMsg(from)` surfaces as a `QuestSetNpcLsFrom` command
    /// (the linkpearl-glow trigger); the companion `PlayerSetNpcLs` pair is
    /// implied by the same binding, so asserting the `from` write is enough.
    fn expect_npc_ls_msg(&self, from: u32) -> Result<(), String> {
        if self
            .step
            .iter()
            .any(|c| matches!(c, LuaCommand::QuestSetNpcLsFrom { from: f, .. } if *f == from))
        {
            Ok(())
        } else {
            Err(format!(
                "expected NewNpcLsMsg({from}) (QuestSetNpcLsFrom), got [{}]",
                summarize(&self.step)
            ))
        }
    }

    fn expect_delegate(&self, name: &str) -> Result<(), String> {
        let found = self.step.iter().any(|c| {
            matches!(c, LuaCommand::RunEventFunction { args, .. }
                if args.iter().any(|a| matches!(a, LuaCommandArg::String(s) if s == name)))
        });
        if found {
            Ok(())
        } else {
            Err(format!(
                "expected client delegate '{name}', got [{}]",
                summarize(&self.step)
            ))
        }
    }

    /// Assert the current step moved nothing in the quest: no sequence
    /// change, no flag or counter write, no client event, no completion.
    /// (A wrong emote at a quest NPC, say, just plays.)
    fn expect_no_progress(&self) -> Result<(), String> {
        let moved = self.step.iter().any(|c| {
            matches!(
                c,
                LuaCommand::QuestStartSequence { .. }
                    | LuaCommand::QuestSetFlag { .. }
                    | LuaCommand::QuestClearFlag { .. }
                    | LuaCommand::QuestClearFlags { .. }
                    | LuaCommand::QuestClearData { .. }
                    | LuaCommand::QuestSetCounter { .. }
                    | LuaCommand::QuestIncCounter { .. }
                    | LuaCommand::QuestDecCounter { .. }
                    | LuaCommand::RunEventFunction { .. }
                    | LuaCommand::CompleteQuest { .. }
            )
        });
        if moved {
            Err(format!(
                "expected no quest progress, got [{}]",
                summarize(&self.step)
            ))
        } else {
            Ok(())
        }
    }

    fn expect_create_content_area(&self) -> Result<(), String> {
        if self
            .step
            .iter()
            .any(|c| matches!(c, LuaCommand::CreateContentArea { .. }))
        {
            Ok(())
        } else {
            Err(format!(
                "expected CreateContentArea, got [{}]",
                summarize(&self.step)
            ))
        }
    }

    /// The step says `text_id` (a quest-sheet or system line).
    fn expect_game_message(&self, id: u32) -> Result<(), String> {
        if self
            .step
            .iter()
            .any(|c| matches!(c, LuaCommand::SendGameMessage { text_id, .. } if *text_id == id))
        {
            Ok(())
        } else {
            Err(format!(
                "expected SendGameMessage({id}), got [{}]",
                summarize(&self.step)
            ))
        }
    }

    /// The step moves the player (`DoZoneChange`) to this zone and room.
    fn expect_zone_change(&self, zone: u32, area: &str) -> Result<(), String> {
        if self.step.iter().any(|c| {
            matches!(c, LuaCommand::DoZoneChange { zone_id, private_area, .. }
                if *zone_id == zone && private_area.as_deref().unwrap_or("") == area)
        }) {
            Ok(())
        } else {
            Err(format!(
                "expected DoZoneChange({zone}, {area:?}), got [{}]",
                summarize(&self.step)
            ))
        }
    }

    fn expect_zone_change_content(&self) -> Result<(), String> {
        if self
            .step
            .iter()
            .any(|c| matches!(c, LuaCommand::DoZoneChangeContent { .. }))
        {
            Ok(())
        } else {
            Err(format!(
                "expected DoZoneChangeContent, got [{}]",
                summarize(&self.step)
            ))
        }
    }

    fn expect_handoff(&self, new_quest_id: u32) -> Result<(), String> {
        if self.added.contains(&new_quest_id) {
            Ok(())
        } else {
            Err(format!(
                "expected handoff to quest {new_quest_id} (AddQuest); added={:?} completed={:?}",
                self.added, self.completed
            ))
        }
    }

    fn expect_sequence(&self, seq: u32) -> Result<(), String> {
        if self.sequence == seq {
            Ok(())
        } else {
            Err(format!(
                "expected tracked sequence {seq}, but it is {}",
                self.sequence
            ))
        }
    }

    /// The quest's own journal step at the tracked state (#995): what its
    /// `getJournalStep` returns, or `None` without one (or a `nil`: the
    /// server then sends the mapped step).
    pub(crate) fn journal_step(&self) -> Result<Option<u32>, String> {
        let params = self
            .engine
            .call_quest_getter(
                &self.script_path,
                "getJournalStep",
                self.snapshot(),
                self.handle(),
            )
            .map_err(|e| format!("getJournalStep errored: {e}"))?;
        match params.first() {
            None | Some(LuaParam::Nil) => Ok(None),
            Some(LuaParam::Int32(n)) if *n >= 0 => Ok(Some(*n as u32)),
            Some(LuaParam::UInt32(n)) => Ok(Some(*n)),
            Some(other) => Err(format!(
                "getJournalStep returned {other:?} at sequence {}: a step number or nil",
                self.sequence
            )),
        }
    }

    /// Run the quest's `getJournalMapMarkerList` getter against the tracked
    /// state (same direct-call path the live journal pane uses) and compare
    /// the returned marker ids, in order, against the spec's expectation.
    fn expect_markers(&self, expected: &[i64]) -> Result<(), String> {
        let params = self
            .engine
            .call_quest_getter(
                &self.script_path,
                "getJournalMapMarkerList",
                self.snapshot(),
                self.handle(),
            )
            .map_err(|e| format!("getJournalMapMarkerList errored: {e}"))?;
        let mut got: Vec<i64> = Vec::with_capacity(params.len());
        for p in &params {
            match p {
                LuaParam::Int32(i) => got.push(i64::from(*i)),
                other => {
                    return Err(format!(
                        "getJournalMapMarkerList returned a non-integer param {other:?} \
                         at sequence {} — marker lists must be integer-only",
                        self.sequence
                    ));
                }
            }
        }
        if got == expected {
            Ok(())
        } else {
            Err(format!(
                "expected journal markers {expected:?} at sequence {}, got {got:?}",
                self.sequence
            ))
        }
    }

    /// The Quest Items values (#995): `getJournalInformation`'s first five
    /// returns, which must be numbers. What follows them (the MSQ's
    /// nickname string) is the Current text's, not checked here.
    pub(crate) fn journal_slots(&self) -> Result<Vec<i64>, String> {
        self.journal_values(5)
    }

    fn journal_values(&self, count: usize) -> Result<Vec<i64>, String> {
        let params = self
            .engine
            .call_quest_getter(
                &self.script_path,
                "getJournalInformation",
                self.snapshot(),
                self.handle(),
            )
            .map_err(|e| format!("getJournalInformation errored: {e}"))?;
        params
            .iter()
            .take(count)
            .map(|p| match p {
                LuaParam::Int32(i) => Ok(i64::from(*i)),
                LuaParam::UInt32(u) => Ok(i64::from(*u)),
                other => Err(format!(
                    "getJournalInformation returned {other:?} at sequence {}: numbers only",
                    self.sequence
                )),
            })
            .collect()
    }

    /// Only the values the spec names are compared, so a getter's trailing
    /// string (Man200/Man406's companion nickname, slot 6) can follow.
    fn expect_journal_info(&self, expected: &[i64]) -> Result<(), String> {
        let got = self.journal_values(expected.len())?;
        if got == expected {
            Ok(())
        } else {
            Err(format!(
                "expected Quest Items values {expected:?} at sequence {}, got {got:?}",
                self.sequence
            ))
        }
    }

    /// The normal bag as slots: filler first, then one stack per tracked item.
    fn bag_slots(&self) -> Vec<map_server::lua::userdata::SlotItem> {
        let filler = (0..self.filler_slots).map(|_| (FILLER_ITEM, 1));
        filler
            .chain(self.inventory.iter().copied())
            .enumerate()
            .map(|(slot, (id, qty))| (0, slot as u16, id, qty, 1))
            .collect()
    }

    /// Fill the bag with other items, leaving `free` slots empty.
    pub(crate) fn fill_bag(&mut self, free: usize) {
        let capacity = map_server::lua::userdata::bag_capacity() as usize;
        self.filler_slots = capacity.saturating_sub(free + self.inventory.len());
    }

    /// Add (or, negative, take) `quantity` of an item in the tracked bag.
    fn change_item(&mut self, item_id: u32, quantity: i32) {
        match self.inventory.iter_mut().find(|(id, _)| *id == item_id) {
            Some((_, q)) => *q += quantity,
            None => self.inventory.push((item_id, quantity)),
        }
        self.inventory.retain(|(_, q)| *q > 0);
    }

    /// Assert the current step gave this item (`AddItem`, any package).
    fn expect_add_item(&self, item_id: u32, quantity: i32) -> Result<(), String> {
        let found = self.step.iter().any(|c| {
            matches!(c, LuaCommand::AddItem { item_id: i, quantity: q, .. }
                if *i == item_id && *q == quantity)
        });
        if found {
            Ok(())
        } else {
            Err(format!(
                "expected AddItem({item_id}, {quantity}), got [{}]",
                summarize(&self.step)
            ))
        }
    }

    /// Assert the current step took this item (`RemoveItem`, any package).
    fn expect_remove_item(&self, item_id: u32, quantity: i32) -> Result<(), String> {
        let found = self.step.iter().any(|c| {
            matches!(c, LuaCommand::RemoveItem { catalog_id: i, quantity: q, .. }
                if *i == item_id && *q == quantity)
        });
        if found {
            Ok(())
        } else {
            Err(format!(
                "expected RemoveItem({item_id}, {quantity}), got [{}]",
                summarize(&self.step)
            ))
        }
    }

    /// Assert the current step took no item at all.
    fn expect_no_remove_item(&self) -> Result<(), String> {
        if self
            .step
            .iter()
            .any(|c| matches!(c, LuaCommand::RemoveItem { .. }))
        {
            Err(format!(
                "expected no RemoveItem, got [{}]",
                summarize(&self.step)
            ))
        } else {
            Ok(())
        }
    }

    /// Assert the current step granted exactly this much gil (`AddGil`).
    fn expect_gil(&self, amount: i32) -> Result<(), String> {
        let found = self
            .step
            .iter()
            .any(|c| matches!(c, LuaCommand::AddGil { amount: a, .. } if *a == amount));
        if found {
            Ok(())
        } else {
            Err(format!(
                "expected AddGil({amount}), got [{}]",
                summarize(&self.step)
            ))
        }
    }

    /// Assert the current step granted exactly this much exp (`AddExp`).
    fn expect_exp(&self, exp: i32) -> Result<(), String> {
        let found = self
            .step
            .iter()
            .any(|c| matches!(c, LuaCommand::AddExp { exp: e, .. } if *e == exp));
        if found {
            Ok(())
        } else {
            Err(format!(
                "expected AddExp({exp}), got [{}]",
                summarize(&self.step)
            ))
        }
    }

    /// Assert the current step armed Baderon's linkpearl:
    /// `quest:NewNpcLsMsg(from)` enqueues a `QuestSetNpcLsFrom` alongside
    /// the ALERT icon flip — a dropped arm soft-locks the wait sequence in
    /// live play while the hook walk otherwise stays green.
    fn expect_npc_ls_alert(&self, from: u32) -> Result<(), String> {
        let found = self
            .step
            .iter()
            .any(|c| matches!(c, LuaCommand::QuestSetNpcLsFrom { from: f, .. } if *f == from));
        if found {
            Ok(())
        } else {
            Err(format!(
                "expected QuestSetNpcLsFrom({from}) (quest:NewNpcLsMsg), got [{}]",
                summarize(&self.step)
            ))
        }
    }

    fn expect_completed(&self, quest_id: u32) -> Result<(), String> {
        if self.completed.contains(&quest_id) {
            Ok(())
        } else {
            Err(format!(
                "expected CompleteQuest({quest_id}); completed={:?} added={:?}",
                self.completed, self.added
            ))
        }
    }
}

/// The rows of the repo's `gamedata_quests` data file as (id, class name,
/// `minLevel`). Rows look like `(110667, 'Name', 'Etc2g3', 0, 24),`.
pub(crate) fn quest_rows(script_root: &Path) -> Vec<(u32, String, u16)> {
    let data = script_root.join("../../common/sql/data/gamedata_quests.sql");
    let Ok(text) = std::fs::read_to_string(data) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|l| {
            let row = l.strip_prefix('(')?;
            let row = row.trim_end_matches([',', ';']).trim_end_matches(')');
            let id = row.split(", ").next()?.parse().ok()?;
            let mut tail = row.rsplitn(3, ", ");
            let level = tail.next()?.trim().parse().ok()?;
            let _prerequisite = tail.next()?;
            // The class name is the last quoted field (names may hold '').
            let class = tail.next()?.rsplit('\'').nth(1)?.to_string();
            Some((id, class, level))
        })
        .collect()
}

/// The quest's `minLevel`, so `QuestExp` works as on a server (#736).
fn quest_min_level(script_root: &Path, quest_id: u32) -> Option<u16> {
    quest_rows(script_root)
        .into_iter()
        .find(|(id, _, _)| *id == quest_id)
        .map(|(_, _, level)| level)
}

/// Resolve a quest class code to `(quest_id, default_zone_id)` for the quests
/// with a known zone; other codes are looked up in gamedata_quests. The zone
/// is informational (quest hooks don't gate on it).
fn resolve_quest(code: &str) -> Option<(u32, u32)> {
    Some(match code {
        "Man0l0" => (110_001, 193),
        "Whm0j5" => (111_245, 0),
        "Whm0j6" => (111_246, 0),
        "Gcl702" => (111_434, 0),
        "Man0l1" => (110_002, 193),
        "Man1l0" => (110_003, 230),
        "Man0g0" => (110_005, 0),
        "Man0g1" => (110_006, 0),
        "Man0u0" => (110_009, 0),
        "Man0u1" => (110_010, 0),
        "Man1g0" => (110_007, 0),
        "Man1u0" => (110_011, 0),
        "Man206" => (110_014, 0),
        "Man2g0" => (110_008, 0),
        "Man2l0" => (110_004, 0),
        "Man2u0" => (110_012, 0),
        "Man406" => (110_019, 0),
        "Gla306" => (110_082, 0),
        "Arc306" => (110_162, 0),
        "Etc1u9" => (110_684, 0),
        "Etc2u0" => (110_685, 0),
        "Etc2u5" => (110_690, 0),
        "Etc101" => (110_811, 0),
        "Etc3l1" => (110_744, 0),
        "Etc2l1" => (110_644, 0),
        "Etc1l9" => (110_642, 0),
        "Etc3g1" => (110_735, 0),
        "Etc1g0" => (110_654, 0),
        "Etc1g1" => (110_655, 0),
        "Etc3u2" => (110_727, 0),
        "Etc3g2" => (110_736, 0),
        "Etc3l2" => (110_745, 0),
        "Etc2g3" => (110_667, 0),
        "Etc2g5" => (110_669, 0),
        "Etc2g4" => (110_668, 0),
        "Etc1u7" => (110_682, 0),
        "Etc1u8" => (110_683, 0),
        "Etc2l5" => (110_648, 0),
        "Etc200" => (110_818, 0),
        "Cnj300" => (110_261, 0),
        "Pgl306" => (110_062, 0),
        "Cnj306" => (110_262, 0),
        "Spl0i2" => (110_800, 230),
        "Etc5l2" => (110_840, 0), // Hildibrand: the memorandum
        "Etc5l3" => (110_841, 0),
        "Spl0u2" => (110_790, 0), // Dreamer's Dilemma, Ul'dah
        "Blm0j2" => (111_262, 209),
        "Blm0j3" => (111_263, 209),
        "Blm0j4" => (111_264, 209),
        "Blm0j5" => (111_265, 209),
        "Blm0j6" => (111_266, 209),
        "Spl0i3" => (110_801, 152),
        "Spl102" => (110_860, 150), // Camp Bentbranch's bomb site
        "Spl0i4" => (110_802, 152),
        // Crafting and gathering guild quests (L20/L30/L36).
        "Wdk200" => (110_300, 0),
        "Wdk300" => (110_301, 0),
        "Wdk306" => (110_302, 150), // the Mirror, where its last steps are
        "Bsm200" => (110_320, 0),
        "Bsm300" => (110_321, 0),
        "Bsm306" => (110_322, 0),
        "Gld200" => (110_360, 0),
        "Gld300" => (110_361, 0),
        "Gld306" => (110_362, 0),
        "Tan200" => (110_380, 0),
        "Tan300" => (110_381, 0),
        "Tan306" => (110_382, 0),
        "Wvr200" => (110_400, 0),
        "Wvr300" => (110_401, 0),
        "Wvr306" => (110_402, 0),
        "Alc200" => (110_420, 0),
        "Alc300" => (110_421, 0),
        "Alc306" => (110_422, 0),
        "Cul200" => (110_440, 0),
        "Cul300" => (110_441, 0),
        "Cul306" => (110_442, 0),
        "Min200" => (110_460, 0),
        "Min300" => (110_461, 0),
        "Min306" => (110_462, 0),
        "Hrv200" => (110_480, 0),
        "Hrv300" => (110_481, 0),
        "Hrv306" => (110_482, 0),
        "Fsh200" => (110_500, 0),
        "Fsh300" => (110_501, 0),
        "Fsh306" => (110_502, 0),
        _ => return None,
    })
}

/// Compact one-line rendering of a command batch for assertion failures.
fn summarize(commands: &[LuaCommand]) -> String {
    commands
        .iter()
        .map(cmd_token)
        .collect::<Vec<_>>()
        .join(", ")
}

fn cmd_token(c: &LuaCommand) -> String {
    match c {
        LuaCommand::QuestStartSequence { sequence, .. } => format!("StartSequence({sequence})"),
        LuaCommand::QuestSetFlag { bit, .. } => format!("SetFlag({bit})"),
        LuaCommand::QuestClearFlag { bit, .. } => format!("ClearFlag({bit})"),
        LuaCommand::QuestSetEnpc {
            actor_class_id,
            quest_flag_type,
            ..
        } => format!("SetEnpc({actor_class_id},{quest_flag_type})"),
        LuaCommand::QuestUpdateEnpcs { .. } => "UpdateEnpcs".to_string(),
        LuaCommand::RunEventFunction { args, .. } => {
            let target = args
                .iter()
                .find_map(|a| match a {
                    LuaCommandArg::String(s) => Some(s.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            format!("Delegate({target})")
        }
        LuaCommand::KickEvent { trigger, .. } => format!("KickEvent({trigger})"),
        LuaCommand::EndEvent { .. } => "EndEvent".to_string(),
        LuaCommand::AddQuest { quest_id, .. } => format!("AddQuest({quest_id})"),
        LuaCommand::CompleteQuest { quest_id, .. } => format!("CompleteQuest({quest_id})"),
        LuaCommand::CreateContentArea { .. } => "CreateContentArea".to_string(),
        LuaCommand::DoZoneChangeContent { .. } => "DoZoneChangeContent".to_string(),
        LuaCommand::StartDirectorMain { .. } => "StartDirectorMain".to_string(),
        LuaCommand::SetLoginDirector { .. } => "SetLoginDirector".to_string(),
        _ => "<other>".to_string(),
    }
}

impl UserData for Walkthrough {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        // --- drivers (reset the step buffer) ---------------------------
        methods.add_function("onStart", |_, this: AnyUserData| {
            this.borrow_mut::<Walkthrough>()?
                .act(Action::Fire {
                    hook: "onStart".to_string(),
                    args: Vec::new(),
                    drive_time: false,
                })
                .map_err(lua_err)?;
            Ok(this)
        });
        // `w:finish(completed)`: the quest's onFinish, as the server runs it
        // when the quest completes (true) or ends without completing (false).
        methods.add_function("finish", |_, (this, completed): (AnyUserData, bool)| {
            this.borrow_mut::<Walkthrough>()?
                .act(Action::Fire {
                    hook: "onFinish".to_string(),
                    args: vec![Arg::Bool(completed)],
                    drive_time: false,
                })
                .map_err(lua_err)?;
            Ok(this)
        });
        methods.add_function("stateChange", |_, (this, seq): (AnyUserData, u32)| {
            this.borrow_mut::<Walkthrough>()?
                .act(Action::Fire {
                    hook: "onStateChange".to_string(),
                    args: vec![Arg::Int(seq as i64)],
                    drive_time: false,
                })
                .map_err(lua_err)?;
            Ok(this)
        });
        methods.add_function("talk", |_, (this, class_id): (AnyUserData, u32)| {
            this.borrow_mut::<Walkthrough>()?
                .act(Action::Fire {
                    hook: "onTalk".to_string(),
                    args: vec![Arg::Npc(class_id)],
                    drive_time: false,
                })
                .map_err(lua_err)?;
            Ok(this)
        });
        methods.add_function("push", |_, (this, class_id): (AnyUserData, u32)| {
            this.borrow_mut::<Walkthrough>()?
                .act(Action::Fire {
                    hook: "onPush".to_string(),
                    args: vec![Arg::Npc(class_id)],
                    drive_time: false,
                })
                .map_err(lua_err)?;
            Ok(this)
        });
        // `counter(idx, value)` sets one of the quest's counters, for a spec
        // that starts partway through a step.
        methods.add_function(
            "counter",
            |_, (this, idx, value): (AnyUserData, usize, u16)| {
                this.borrow_mut::<Walkthrough>()?
                    .act(Action::Counter(idx, value))
                    .map_err(lua_err)?;
                Ok(this)
            },
        );
        // `readCall(from, step)` opens an NPC linkpearl call at line `step`,
        // as the server does for a click on the glowing pearl.
        methods.add_function(
            "readCall",
            |_, (this, from, step): (AnyUserData, i64, i64)| {
                this.borrow_mut::<Walkthrough>()?
                    .act(Action::Fire {
                        hook: "onNpcLS".to_string(),
                        args: vec![Arg::Int(from), Arg::Int(step)],
                        drive_time: true,
                    })
                    .map_err(lua_err)?;
                Ok(this)
            },
        );
        // `expectCallLine(id)`: the call said this text. `expectNoCallLine()`:
        // it said nothing. Both need the event closed.
        methods.add_function("expectCallLine", |_, (this, id): (AnyUserData, u32)| {
            this.borrow::<Walkthrough>()?
                .expect_call_line(Some(id))
                .map_err(lua_err)?;
            Ok(this)
        });
        methods.add_function("expectCallClosed", |_, this: AnyUserData| {
            this.borrow::<Walkthrough>()?
                .expect_call_closed()
                .map_err(lua_err)?;
            Ok(this)
        });
        methods.add_function("expectNoCallLine", |_, this: AnyUserData| {
            this.borrow::<Walkthrough>()?
                .expect_call_line(None)
                .map_err(lua_err)?;
            Ok(this)
        });
        // `notice()` fires the quest's `onNotice` hook the way a director's
        // `quest:OnNotice(player)` does on the server: with no target.
        methods.add_function("notice", |_, this: AnyUserData| {
            this.borrow_mut::<Walkthrough>()?
                .act(Action::Fire {
                    hook: "onNotice".to_string(),
                    args: Vec::new(),
                    drive_time: false,
                })
                .map_err(lua_err)?;
            Ok(this)
        });
        // `emote(classId, "emoteDefault1")` fires the quest's `onEmote` hook
        // with the Meteor calling convention `(player, quest, npc, eventName)`,
        // then resumes through any `wait(n)` park the hook opened with (the
        // DoEmote animation delay) so the spec observes the post-wait commands
        // in the same step.
        methods.add_function(
            "emote",
            |_, (this, class_id, event_name): (AnyUserData, u32, String)| {
                this.borrow_mut::<Walkthrough>()?
                    .act(Action::Fire {
                        hook: "onEmote".to_string(),
                        args: vec![Arg::Npc(class_id), Arg::Str(event_name)],
                        drive_time: true,
                    })
                    .map_err(lua_err)?;
                Ok(this)
            },
        );

        // --- resumes (extend the step buffer) --------------------------
        methods.add_function("ack", |_, this: AnyUserData| {
            this.borrow_mut::<Walkthrough>()?
                .act(Action::Resume(Vec::new()))
                .map_err(lua_err)?;
            Ok(this)
        });
        methods.add_function("answer", |_, (this, choice): (AnyUserData, i64)| {
            this.borrow_mut::<Walkthrough>()?
                .act(Action::Resume(vec![LuaParam::Int32(choice as i32)]))
                .map_err(lua_err)?;
            Ok(this)
        });
        // `answerWith(...)`: a scene that returns several values (numbers
        // and booleans, in order), like a trade widget.
        methods.add_function(
            "answerWith",
            |_, (this, values): (AnyUserData, mlua::Variadic<mlua::Value>)| {
                let params = values
                    .iter()
                    .map(|v| match v {
                        mlua::Value::Integer(i) => Ok(LuaParam::Int32(*i as i32)),
                        mlua::Value::Number(n) => Ok(LuaParam::Int32(*n as i32)),
                        mlua::Value::Boolean(true) => Ok(LuaParam::True),
                        mlua::Value::Boolean(false) => Ok(LuaParam::False),
                        mlua::Value::Nil => Ok(LuaParam::Nil),
                        other => Err(mlua::Error::RuntimeError(format!(
                            "answerWith: unsupported value {other:?}"
                        ))),
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                this.borrow_mut::<Walkthrough>()?
                    .act(Action::Resume(params))
                    .map_err(lua_err)?;
                Ok(this)
            },
        );

        // --- assertions (return self for chaining) ---------------------
        methods.add_function(
            "expectStartSequence",
            |_, (this, seq): (AnyUserData, u32)| {
                this.borrow::<Walkthrough>()?
                    .expect_start_sequence(seq)
                    .map_err(lua_err)?;
                Ok(this)
            },
        );
        methods.add_function(
            "expectMarkers",
            |_, (this, expected): (AnyUserData, mlua::Variadic<i64>)| {
                this.borrow::<Walkthrough>()?
                    .expect_markers(&expected)
                    .map_err(lua_err)?;
                Ok(this)
            },
        );
        // The five Quest Items values getJournalInformation sends (#995).
        methods.add_function(
            "expectJournalInfo",
            |_, (this, expected): (AnyUserData, mlua::Variadic<i64>)| {
                this.borrow::<Walkthrough>()?
                    .expect_journal_info(&expected)
                    .map_err(lua_err)?;
                Ok(this)
            },
        );
        methods.add_function("expectGil", |_, (this, amount): (AnyUserData, i32)| {
            this.borrow::<Walkthrough>()?
                .expect_gil(amount)
                .map_err(lua_err)?;
            Ok(this)
        });
        // Put items in the player's bag before a driver (crafted goods to
        // hand in, gathered materials). `give(id, qty)`; qty defaults to 1.
        methods.add_function(
            "give",
            |_, (this, item, qty): (AnyUserData, u32, Option<i32>)| {
                this.borrow_mut::<Walkthrough>()?
                    .act(Action::Give(item, qty.unwrap_or(1)))
                    .map_err(lua_err)?;
                Ok(this)
            },
        );
        // A full bag (#918): `fillBag(free)` fills it with other items,
        // leaving `free` slots (default 0); `freeSlot()` drops one of them.
        methods.add_function(
            "fillBag",
            |_, (this, free): (AnyUserData, Option<usize>)| {
                this.borrow_mut::<Walkthrough>()?
                    .act(Action::FillBag(free.unwrap_or(0)))
                    .map_err(lua_err)?;
                Ok(this)
            },
        );
        // `unique({ids})` marks catalog ids Unique (`isRare`) in the
        // engine's item catalog, which is empty in the runner (#931).
        methods.add_function("unique", |_, (this, ids): (AnyUserData, Vec<u32>)| {
            this.borrow_mut::<Walkthrough>()?
                .act(Action::Unique(ids))
                .map_err(lua_err)?;
            Ok(this)
        });
        methods.add_function("freeSlot", |_, this: AnyUserData| {
            {
                this.borrow_mut::<Walkthrough>()?
                    .act(Action::FreeSlot)
                    .map_err(lua_err)?;
            }
            Ok(this)
        });
        methods.add_function("expectNoAddItem", |_, this: AnyUserData| {
            {
                let w = this.borrow::<Walkthrough>()?;
                if w.step
                    .iter()
                    .any(|c| matches!(c, LuaCommand::AddItem { .. }))
                {
                    return Err(lua_err(format!(
                        "expected no AddItem, got [{}]",
                        summarize(&w.step)
                    )));
                }
            }
            Ok(this)
        });
        methods.add_function(
            "expectAddItem",
            |_, (this, item, qty): (AnyUserData, u32, Option<i32>)| {
                this.borrow::<Walkthrough>()?
                    .expect_add_item(item, qty.unwrap_or(1))
                    .map_err(lua_err)?;
                Ok(this)
            },
        );
        methods.add_function(
            "expectRemoveItem",
            |_, (this, item, qty): (AnyUserData, u32, Option<i32>)| {
                this.borrow::<Walkthrough>()?
                    .expect_remove_item(item, qty.unwrap_or(1))
                    .map_err(lua_err)?;
                Ok(this)
            },
        );
        methods.add_function("expectNoRemoveItem", |_, this: AnyUserData| {
            this.borrow::<Walkthrough>()?
                .expect_no_remove_item()
                .map_err(lua_err)?;
            Ok(this)
        });
        methods.add_function("expectExp", |_, (this, exp): (AnyUserData, i32)| {
            this.borrow::<Walkthrough>()?
                .expect_exp(exp)
                .map_err(lua_err)?;
            Ok(this)
        });
        methods.add_function("expectNpcLsAlert", |_, (this, from): (AnyUserData, u32)| {
            this.borrow::<Walkthrough>()?
                .expect_npc_ls_alert(from)
                .map_err(lua_err)?;
            Ok(this)
        });
        // A character saved partway: preset one of the quest's flags.
        methods.add_function("setFlag", |_, (this, idx): (AnyUserData, u32)| {
            if idx >= 32 {
                return Err(lua_err(format!("no flag {idx}")));
            }
            this.borrow_mut::<Walkthrough>()?
                .act(Action::SetFlag(idx))
                .map_err(lua_err)?;
            Ok(this)
        });
        // The character's home city, `setInitialTown(town)` (#1019).
        methods.add_function("setInitialTown", |_, (this, town): (AnyUserData, u8)| {
            this.borrow_mut::<Walkthrough>()?
                .act(Action::InitialTown(town))
                .map_err(lua_err)?;
            Ok(this)
        });
        // A character saved partway: preset one of the quest's counters.
        methods.add_function(
            "setCounter",
            |_, (this, idx, value): (AnyUserData, usize, u16)| {
                this.borrow_mut::<Walkthrough>()?
                    .act(Action::Counter(idx, value))
                    .map_err(lua_err)?;
                Ok(this)
            },
        );
        methods.add_function("expectGameMessage", |_, (this, id): (AnyUserData, u32)| {
            this.borrow::<Walkthrough>()?
                .expect_game_message(id)
                .map_err(lua_err)?;
            Ok(this)
        });
        methods.add_function(
            "expectZoneChange",
            |_, (this, zone, area): (AnyUserData, u32, String)| {
                this.borrow::<Walkthrough>()?
                    .expect_zone_change(zone, &area)
                    .map_err(lua_err)?;
                Ok(this)
            },
        );
        methods.add_function("expectFlagSet", |_, (this, bit): (AnyUserData, u8)| {
            this.borrow::<Walkthrough>()?
                .expect_flag_set(bit)
                .map_err(lua_err)?;
            Ok(this)
        });
        methods.add_function(
            "expectEnpc",
            |_, (this, class, flag): (AnyUserData, u32, u8)| {
                this.borrow::<Walkthrough>()?
                    .expect_enpc(class, flag)
                    .map_err(lua_err)?;
                Ok(this)
            },
        );
        methods.add_function("expectNoEnpc", |_, (this, class): (AnyUserData, u32)| {
            this.borrow::<Walkthrough>()?
                .expect_no_enpc(class)
                .map_err(lua_err)?;
            Ok(this)
        });
        methods.add_function("expectGil", |_, (this, amount): (AnyUserData, i32)| {
            this.borrow::<Walkthrough>()?
                .expect_gil(amount)
                .map_err(lua_err)?;
            Ok(this)
        });
        methods.add_function("expectNoNpcLsMsg", |_, this: AnyUserData| {
            let rang = this
                .borrow::<Walkthrough>()?
                .step
                .iter()
                .any(|c| matches!(c, LuaCommand::QuestSetNpcLsFrom { .. }));
            if rang {
                return Err(lua_err("expected no linkpearl call".to_string()));
            }
            Ok(this)
        });
        methods.add_function("expectNpcLsMsg", |_, (this, from): (AnyUserData, u32)| {
            this.borrow::<Walkthrough>()?
                .expect_npc_ls_msg(from)
                .map_err(lua_err)?;
            Ok(this)
        });
        methods.add_function(
            "expectDelegate",
            |_, (this, name): (AnyUserData, String)| {
                this.borrow::<Walkthrough>()?
                    .expect_delegate(&name)
                    .map_err(lua_err)?;
                Ok(this)
            },
        );
        methods.add_function("expectNoProgress", |_, this: AnyUserData| {
            this.borrow::<Walkthrough>()?
                .expect_no_progress()
                .map_err(lua_err)?;
            Ok(this)
        });
        methods.add_function("expectCreateContentArea", |_, this: AnyUserData| {
            this.borrow::<Walkthrough>()?
                .expect_create_content_area()
                .map_err(lua_err)?;
            Ok(this)
        });
        methods.add_function("expectZoneChangeContent", |_, this: AnyUserData| {
            this.borrow::<Walkthrough>()?
                .expect_zone_change_content()
                .map_err(lua_err)?;
            Ok(this)
        });
        methods.add_function(
            "expectHandoff",
            |_, (this, quest_id): (AnyUserData, u32)| {
                this.borrow::<Walkthrough>()?
                    .expect_handoff(quest_id)
                    .map_err(lua_err)?;
                Ok(this)
            },
        );
        methods.add_function("expectSequence", |_, (this, seq): (AnyUserData, u32)| {
            this.borrow::<Walkthrough>()?
                .expect_sequence(seq)
                .map_err(lua_err)?;
            Ok(this)
        });
        methods.add_function(
            "expectCompleted",
            |_, (this, quest_id): (AnyUserData, u32)| {
                this.borrow::<Walkthrough>()?
                    .expect_completed(quest_id)
                    .map_err(lua_err)?;
                Ok(this)
            },
        );
    }
}

// --- #933: the reward room sweep -------------------------------------------
//
// Every quest script that asks `questBagHasRoom(..., QUEST_BAG_FULL_REWARD)`
// is driven without a hand-written spec: the sweep searches the script's
// steps, NPC and trigger ids for the talk or push that answers 40228 with a
// full bag, checks that the refusal queued nothing but that line and
// `EndEvent`, then frees the bag and runs the same action to its end.

/// "Unable to receive reward. Make room in your inventory and try again."
const REWARD_BAG_FULL: u32 = 40228;

/// Integer literals in Lua source (decimal only), in order of appearance.
pub(crate) fn lua_integers(src: &str) -> Vec<u64> {
    let mut out = Vec::new();
    for line in src.lines() {
        let code = line.split("--").next().unwrap_or("");
        let bytes = code.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i].is_ascii_digit()
                && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
            {
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i < bytes.len() && (bytes[i] == b'.' || bytes[i] == b'x') {
                    i += 1;
                    continue;
                }
                if let Ok(n) = code[start..i].parse::<u64>() {
                    out.push(n);
                }
            } else {
                i += 1;
            }
        }
    }
    out
}

/// The values of `SEQ_xxx = n` assignments.
pub(crate) fn lua_sequences(src: &str) -> Vec<u32> {
    let mut out = vec![0];
    for line in src.lines() {
        let code = line.split("--").next().unwrap_or("").trim_start();
        let code = code.strip_prefix("local ").unwrap_or(code);
        if let Some(rest) = code.strip_prefix("SEQ_")
            && let Some((_, value)) = rest.split_once('=')
            && let Ok(n) = value.trim().trim_end_matches(';').trim().parse::<u32>()
            && !out.contains(&n)
        {
            out.push(n);
        }
    }
    out
}

/// A script's source followed by the quest libraries it `require`s, two
/// levels deep (a library's own `require`s included).
pub(crate) fn with_libraries(script_root: &Path, src: &str) -> String {
    let mut all = src.to_string();
    let mut todo = vec![src.to_string()];
    for _ in 0..2 {
        let mut next = Vec::new();
        for text in &todo {
            for line in text.lines() {
                if let Some(rest) = line.trim().strip_prefix("require")
                    && let Some(name) = rest.split('"').nth(1)
                    && name.starts_with("quests/")
                    && let Ok(lib) =
                        std::fs::read_to_string(script_root.join(format!("{name}.lua")))
                    && !all.contains(&lib)
                {
                    all.push_str(&lib);
                    next.push(lib);
                }
            }
        }
        todo = next;
    }
    all
}

/// Quest scripts (relative to `quests/`) with a reward room check, their
/// own or in a quest library they require.
pub fn reward_guard_files(script_root: &Path) -> Vec<String> {
    quest_files(script_root)
        .into_iter()
        .filter(|rel| {
            std::fs::read_to_string(script_root.join("quests").join(rel)).is_ok_and(|s| {
                let all = with_libraries(script_root, &s);
                (all.contains("function onTalk")
                    || all.contains("function onPush")
                    || all.contains("function onEmote"))
                    && all.contains("QUEST_BAG_FULL_REWARD")
            })
        })
        .collect()
}

/// Every quest script under `quests/` (as paths below it), leaving out the
/// shared files that wrappers `require`.
pub(crate) fn quest_files(script_root: &Path) -> Vec<String> {
    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "lua") {
                out.push(p);
            }
        }
    }
    let quests = script_root.join("quests");
    let mut files = Vec::new();
    walk(&quests, &mut files);
    // Shared scripts that wrappers `require` (gc702 for the three
    // nations' Gc?702) run through their wrappers, not on their own.
    let mut libraries = std::collections::HashSet::new();
    for p in &files {
        if let Ok(s) = std::fs::read_to_string(p) {
            for line in s.lines() {
                if let Some(rest) = line.trim().strip_prefix("require")
                    && let Some(name) = rest.split('"').nth(1)
                    && let Some(rel) = name.strip_prefix("quests/")
                {
                    libraries.insert(format!("{rel}.lua"));
                }
            }
        }
    }
    let mut out: Vec<String> = files
        .into_iter()
        .filter(|p| {
            let rel = p
                .strip_prefix(&quests)
                .map(|r| r.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            !libraries.contains(&rel)
        })
        .filter_map(|p| {
            p.strip_prefix(&quests)
                .ok()
                .map(|r| r.to_string_lossy().replace('\\', "/"))
        })
        .collect();
    out.sort();
    out
}

/// One attempt's starting state.
#[derive(Clone, Copy)]
struct SweepState {
    sequence: u32,
    flags: u32,
    counters: [u16; 4],
    hold_items: bool,
}

/// What the action must do once the bag has room.
#[derive(Clone, Copy, PartialEq)]
pub enum SweepExpect {
    /// The reward is given and the quest completes.
    Complete,
    /// The item is given; the quest goes on (one piece of several).
    Give,
    /// The action goes on to a quest battle whose win gives the reward.
    Battle,
}

impl Walkthrough {
    /// A walkthrough of a quest script, starting from a saved state, for
    /// the disconnect explorer.
    pub(crate) fn at_state(
        script_root: &Path,
        script_path: &Path,
        quest_id: u32,
        min_level: u16,
        start: &Outcome,
    ) -> Self {
        let engine = LuaEngine::new(script_root.to_path_buf());
        let class = script_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        engine.catalogs().install_quest(quest_id, &class, min_level);
        Self {
            engine,
            script_path: script_path.to_path_buf(),
            quest_id,
            zone_id: 0,
            sequence: start.sequence,
            flags: start.flags,
            counters: start.counters,
            step: Vec::new(),
            added: Vec::new(),
            completed: Vec::new(),
            inventory: start.inventory.clone(),
            filler_slots: 0,
            initial_town: 0,
            exp_total: 0,
            gil_total: 0,
            seals_total: 0,
            recording: None,
            accepts: true,
            pending_start: false,
        }
    }

    /// Run `onStart` for an accept the last batch made (see `accepts`).
    pub(crate) fn run_pending_start(&mut self) {
        if std::mem::take(&mut self.pending_start) {
            let _ = self.fire("onStart", Vec::new());
        }
    }

    fn for_sweep(script_root: &Path, rel: &str, state: SweepState, items: &[u32]) -> Self {
        Self {
            engine: LuaEngine::new(script_root.to_path_buf()),
            script_path: script_root.join("quests").join(rel),
            quest_id: 119_933,
            zone_id: 0,
            sequence: state.sequence,
            flags: state.flags,
            counters: state.counters,
            step: Vec::new(),
            added: Vec::new(),
            completed: Vec::new(),
            inventory: if state.hold_items {
                items.iter().map(|&id| (id, 99)).collect()
            } else {
                Vec::new()
            },
            filler_slots: 0,
            initial_town: 0,
            exp_total: 0,
            gil_total: 0,
            seals_total: 0,
            recording: None,
            accepts: false,
            pending_start: false,
        }
    }

    /// Acknowledge every client call until the event ends (first choice
    /// in menus), at most `limit` times.
    pub(crate) fn run_to_end(&mut self, limit: usize) {
        for _ in 0..limit {
            if self.resume(&[LuaParam::Int32(1)]).is_err() {
                return;
            }
            if self.drive_time_parks().is_err() {
                return;
            }
        }
    }
}

/// Find the action that refuses the reward with a full bag, check the
/// refusal and then the run with room. Returns a one-line account.
pub fn reward_sweep(script_root: &Path, rel: &str, expect: SweepExpect) -> Result<String, String> {
    let path = script_root.join("quests").join(rel);
    let src = std::fs::read_to_string(&path).map_err(|e| format!("{rel}: {e}"))?;
    let all_src = with_libraries(script_root, &src);
    let ints = lua_integers(&all_src);
    let mut ids: Vec<u32> = Vec::new();
    let mut items: Vec<u32> = Vec::new();
    for n in ints {
        let Ok(n) = u32::try_from(n) else { continue };
        if (1_000_000..2_000_000).contains(&n) && !(1_000_003..=1_000_020).contains(&n) {
            if !ids.contains(&n) {
                ids.push(n);
            }
        } else if (2_000_000..20_000_000).contains(&n) && !items.contains(&n) {
            items.push(n);
        }
    }
    let seqs = lua_sequences(&all_src);
    let variants = [
        (0u32, [0u16; 4], false),
        (0, [0; 4], true),
        (u32::MAX, [99; 4], true),
        (u32::MAX, [99; 4], false),
    ];
    let hooks: Vec<&str> = ["onTalk", "onPush", "onEmote"]
        .into_iter()
        .filter(|h| all_src.contains(&format!("function {h}")))
        .collect();
    let fire = |w: &mut Walkthrough, hook: &str, npc: u32| {
        let mut args = vec![w.make_npc(npc)];
        if hook == "onEmote" {
            // The salutes and the emote quests read the first default emote.
            args.push(QuestHookArg::Str("emoteDefault1".to_string()));
        }
        w.fire(hook, args)?;
        // Past any wait() (an emote's animation), as the game loop would.
        w.drive_time_parks()
    };
    for &(flags, counters, hold_items) in &variants {
        for &sequence in &seqs {
            for &hook in &hooks {
                for &npc in &ids {
                    let state = SweepState {
                        sequence,
                        flags,
                        counters,
                        hold_items,
                    };
                    let mut w = Walkthrough::for_sweep(script_root, rel, state, &items);
                    w.fill_bag(0);
                    if fire(&mut w, hook, npc).is_err() {
                        continue;
                    }
                    let refused = w.step.iter().any(|c| {
                        matches!(c, LuaCommand::SendGameMessage { text_id, .. } if *text_id == REWARD_BAG_FULL)
                    });
                    if !refused {
                        continue;
                    }
                    let what = format!("{hook} {npc} at step {sequence}");
                    // Full bag: the line and EndEvent, nothing else (no
                    // scene, EXP, gil, item, flag, step or completion).
                    let extra: Vec<String> = w
                        .step
                        .iter()
                        .filter(|c| {
                            !matches!(c, LuaCommand::EndEvent { .. })
                                && !matches!(c, LuaCommand::SendGameMessage { text_id, .. } if *text_id == REWARD_BAG_FULL)
                        })
                        .map(cmd_token)
                        .collect();
                    if !extra.is_empty() {
                        return Err(format!(
                            "{what}: a full bag also queued [{}]",
                            extra.join(", ")
                        ));
                    }
                    if !w
                        .step
                        .iter()
                        .any(|c| matches!(c, LuaCommand::EndEvent { .. }))
                    {
                        return Err(format!("{what}: a full bag left the event open"));
                    }
                    // Room: the same action, run to its end.
                    let mut w = Walkthrough::for_sweep(script_root, rel, state, &items);
                    fire(&mut w, hook, npc).map_err(|e| format!("{what}: {e}"))?;
                    w.run_to_end(40);
                    let gave = w
                        .step
                        .iter()
                        .filter(|c| matches!(c, LuaCommand::AddItem { .. }))
                        .count();
                    let completed = !w.completed.is_empty();
                    let refused_again = w.step.iter().any(|c| {
                        matches!(c, LuaCommand::SendGameMessage { text_id, .. } if *text_id == REWARD_BAG_FULL)
                    });
                    if refused_again {
                        return Err(format!("{what}: refused again with room"));
                    }
                    return match expect {
                        SweepExpect::Complete if gave > 0 && completed => {
                            Ok(format!("{what}: {gave} item(s), completed"))
                        }
                        SweepExpect::Give if gave > 0 => Ok(format!("{what}: {gave} item(s)")),
                        SweepExpect::Battle
                            if w.step.iter().any(|c| {
                                matches!(
                                    c,
                                    LuaCommand::CreateContentArea { .. }
                                        | LuaCommand::DoZoneChangeContent { .. }
                                        | LuaCommand::StartDirectorMain { .. }
                                )
                            }) =>
                        {
                            Ok(format!("{what}: goes on to the battle"))
                        }
                        _ => Err(format!(
                            "{what}: with room, gave {gave} item(s), completed={completed}: [{}]",
                            summarize(&w.step)
                        )),
                    };
                }
            }
        }
    }
    Err(format!(
        "{rel}: no talk, push or emote answered 40228 with a full bag (steps {seqs:?}, {} ids)",
        ids.len()
    ))
}
