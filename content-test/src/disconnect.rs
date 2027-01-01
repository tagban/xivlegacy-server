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

//! The disconnect sweep: what happens to a quest when the player drops
//! while a script waits on a client call (a scene or a menu).
//!
//! The server purges a waiting script at session end, so the rest of it
//! never runs; what the script did before the wait is saved. At login the
//! server re-runs `onStateChange` at the saved sequence to rebuild the NPC
//! markers, and a talk reaches the quest only through a marked NPC.
//!
//! For each recorded walkthrough, the sweep cuts the playthrough at every
//! point where a script waits, does exactly that, talks to the same NPC
//! again (if it is marked) and plays the rest of the spec. The result must
//! match an uninterrupted playthrough: the same completions and hand-offs,
//! and the same EXP, gil and items, so nothing is lost and nothing is paid
//! twice.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use common::luaparam::LuaParam;
use map_server::lua::QuestHookArg;

use crate::walkthrough::{
    Action, Arg, Outcome, Recording, Walkthrough, lua_integers, lua_sequences, with_libraries,
};

/// One cut that ends differently from the uninterrupted playthrough.
pub struct Finding {
    pub quest: String,
    /// Index of the action the cut came before.
    pub cut: usize,
    /// The hook that started the interrupted step, e.g. `onTalk(1000123)`.
    pub step: String,
    pub problems: Vec<String>,
}

fn replay(rec: &Recording, actions: &[Action]) -> Result<Walkthrough, String> {
    let mut w = Walkthrough::unrecorded(&rec.script_root, &rec.code, rec.start_sequence)?;
    for a in actions {
        // A hook error in a replay is part of what's being compared.
        let _ = w.run(a);
    }
    Ok(w)
}

fn describe(action: &Action) -> String {
    match action {
        Action::Fire { hook, args, .. } => {
            let args: Vec<String> = args
                .iter()
                .map(|a| match a {
                    Arg::Npc(c) => c.to_string(),
                    Arg::Int(v) => v.to_string(),
                    Arg::Str(s) => format!("{s:?}"),
                    Arg::Bool(b) => b.to_string(),
                })
                .collect();
            format!("{hook}({})", args.join(", "))
        }
        other => format!("{other:?}"),
    }
}

/// What differs between the cut playthrough and the clean one.
fn compare(quest_id: u32, clean: &Outcome, cut: &Outcome) -> Vec<String> {
    let mut problems = Vec::new();
    let done = |o: &Outcome| o.completed.contains(&quest_id);
    if done(clean) && !done(cut) {
        problems.push("the quest is not completed".to_string());
    }
    if clean.added != cut.added {
        problems.push(format!(
            "quests handed over {:?}, uninterrupted {:?}",
            cut.added, clean.added
        ));
    }
    if clean.exp != cut.exp {
        problems.push(format!("EXP {} (uninterrupted {})", cut.exp, clean.exp));
    }
    if clean.gil != cut.gil {
        problems.push(format!("gil {} (uninterrupted {})", cut.gil, clean.gil));
    }
    if clean.inventory != cut.inventory {
        problems.push(format!(
            "items {:?} (uninterrupted {:?})",
            cut.inventory, clean.inventory
        ));
    }
    if problems.is_empty()
        && !done(clean)
        && (clean.sequence, clean.counters) != (cut.sequence, cut.counters)
    {
        problems.push(format!(
            "ends at sequence {} counters {:?} (uninterrupted {} {:?})",
            cut.sequence, cut.counters, clean.sequence, clean.counters
        ));
    }
    problems
}

/// Hooks the player starts by acting on an NPC.
fn player_hook(hook: &str) -> bool {
    matches!(hook, "onTalk" | "onPush" | "onEmote")
}

fn marker_kind(hook: &str) -> &'static str {
    match hook {
        "onPush" => "push",
        "onEmote" => "emote",
        _ => "talk",
    }
}

/// Whether the markers let the player start `hook` on NPC `class`.
fn is_marked(marked: &[(u32, bool, bool, bool)], class: u32, hook: &str) -> bool {
    marked.iter().any(|&(c, talk, push, emote)| {
        c == class
            && match hook {
                "onPush" => push,
                "onEmote" => emote,
                _ => talk,
            }
    })
}

/// Sweep one recording; returns the cuts that end differently.
pub fn sweep(rec: &Recording) -> Result<Vec<Finding>, String> {
    let actions = &rec.actions;
    let clean = replay(rec, actions)?;
    let quest_id = clean.quest_id();
    let clean = clean.outcome();
    let mut findings = Vec::new();

    for cut in 1..=actions.len() {
        let mut w = replay(rec, &actions[..cut])?;
        if !w.waiting_on_client() {
            continue;
        }
        // The step the wait belongs to: the last hook fired before it.
        let Some(driver) = (0..cut)
            .rev()
            .find(|&i| matches!(actions[i], Action::Fire { .. }))
        else {
            continue;
        };
        let mut problems = Vec::new();

        w.disconnect();
        let marked = w.relog();
        let quest_open = !w.outcome().completed.contains(&quest_id);

        // The first action after the interrupted step's own answers.
        let after_step = (cut..actions.len())
            .find(|&i| !matches!(actions[i], Action::Resume(_)))
            .unwrap_or(actions.len());

        let mut unmarked: Option<String> = None;
        let redo_from = match &actions[driver] {
            Action::Fire { hook, args, .. } if quest_open && player_hook(hook) => {
                let class = match args.first() {
                    Some(Arg::Npc(c)) => *c,
                    _ => 0,
                };
                let marked_now = is_marked(&marked, class, hook);
                // Only count a missing marker when the uninterrupted state
                // before the step marks it the same way (some NPCs reach the
                // quest by other routes the runner doesn't model).
                let marked_before = {
                    let mut before = replay(rec, &actions[..driver])?;
                    is_marked(&before.relog(), class, hook)
                };
                if marked_now || !marked_before {
                    Some(driver)
                } else {
                    // No redo; the rest of the spec decides whether that
                    // lost anything.
                    unmarked = Some(format!(
                        "after a relog NPC {class} has no {} marker, so the step can't be redone",
                        marker_kind(hook)
                    ));
                    Some(after_step)
                }
            }
            // A completed quest no longer reaches any hook.
            _ if !quest_open => None,
            // Other steps start from the server (a sequence change, a
            // director notice, a linkpearl call): carry on after them.
            _ => Some(after_step),
        };

        if let Some(from) = redo_from {
            for a in &actions[from..] {
                if matches!(a, Action::Resume(_)) && !w.waiting_on_client() {
                    continue;
                }
                let _ = w.run(a);
            }
        }

        let differs = compare(quest_id, &clean, &w.outcome());
        if !differs.is_empty() {
            problems.extend(unmarked);
        }
        problems.extend(differs);
        if !problems.is_empty() {
            findings.push(Finding {
                quest: rec.code.clone(),
                cut,
                step: describe(&actions[driver]),
                problems,
            });
        }
    }
    Ok(findings)
}

// --- the explorer: every quest script, no spec needed -------------------

/// Most states the explorer visits from each starting sequence.
const MAX_STATES: usize = 160;
/// Most client calls one step may wait on.
const MAX_CALLS: usize = 16;

/// Fire a step: talk, push or emote on `class`, or a fight's win (a hook
/// named `win...`, no NPC), past any `wait(n)`.
fn fire_step(w: &mut Walkthrough, hook: &str, class: u32) -> Result<(), String> {
    let args = if is_win(hook) {
        Vec::new()
    } else if hook == KILL {
        // As the server fires it: the fallen battle NPC's class id.
        vec![QuestHookArg::Int(i64::from(class))]
    } else {
        let mut args = vec![w.make_npc(class)];
        if hook == "onEmote" {
            args.push(QuestHookArg::Str("emoteDefault1".to_string()));
        }
        args
    };
    w.fire(hook, args)?;
    w.run_pending_start();
    w.drive_time_parks()
}

/// Answer the waiting call (1: the first choice, or just "seen").
fn answer(w: &mut Walkthrough) -> Result<(), String> {
    w.resume(&[LuaParam::Int32(1)])?;
    w.run_pending_start();
    w.drive_time_parks()
}

/// The saved state a step starts from, minus what it has paid.
fn start_of(o: &Outcome) -> Outcome {
    Outcome {
        completed: Vec::new(),
        added: Vec::new(),
        exp: 0,
        gil: 0,
        seals: 0,
        ..o.clone()
    }
}

/// A fight's win: what a quest director runs once the foes are down.
fn is_win(hook: &str) -> bool {
    hook.starts_with("win") || hook == JOB_WIN
}

/// The shim's dispatcher for a job quest's registered fight win.
const JOB_WIN: &str = "__jobWin";

/// A kill step: `onKillBNpc(bnpcClassId)`, as the server fires it when a
/// battle NPC the player fought falls.
const KILL: &str = "onKillBNpc";

/// The battle NPCs a script's `onKillBNpc` can be handed: every class id it
/// names (2,000,000-2,999,999; an item id in that range is left out).
fn kill_targets(script_root: &Path, src: &str) -> Vec<u32> {
    if !src.contains("function onKillBNpc") {
        return Vec::new();
    }
    let table = item_table(script_root);
    let mut out: Vec<u32> = lua_integers(src)
        .into_iter()
        .filter_map(|n| u32::try_from(n).ok())
        .filter(|n| (2_000_000..3_000_000).contains(n) && !table.contains_key(n))
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The zones a script's talks can ask for (`player:GetZoneID()`): every
/// zone id it names, as `server_zones` lists them. Only zone 0 when it
/// never asks.
fn script_zones(script_root: &Path, src: &str) -> Vec<u32> {
    let mut out = vec![0];
    if !src.contains("GetZoneID") {
        return out;
    }
    static ZONES: std::sync::OnceLock<HashSet<u32>> = std::sync::OnceLock::new();
    let zones = ZONES.get_or_init(|| {
        let data = script_root.join("../../common/sql/data/server_zones.sql");
        std::fs::read_to_string(data)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.strip_prefix('(')?.split(',').next()?.trim().parse().ok())
            .filter(|&z| z != 0)
            .collect()
    });
    // With the libraries it requires beyond quests/ (dungeon.lua names the
    // dungeons' zones); global and quest name every town.
    let mut text = src.to_string();
    for line in src.lines() {
        if let Some(rest) = line.trim().strip_prefix("require")
            && let Some(name) = rest.split('"').nth(1)
            && !name.starts_with("quests/")
            && name != "global"
            && name != "quest"
            && let Ok(lib) = std::fs::read_to_string(script_root.join(format!("{name}.lua")))
        {
            text.push('\n');
            text.push_str(&lib);
        }
    }
    for n in lua_integers(&text) {
        if let Ok(n) = u32::try_from(n)
            && zones.contains(&n)
            && !out.contains(&n)
        {
            out.push(n);
        }
    }
    out
}

/// The six elemental crystals (fire first). Scripts pick one by offset from
/// the first (`FIRE_CRYSTAL + element - 1`), so naming any means all six.
const ELEMENTAL_CRYSTALS: std::ops::RangeInclusive<u32> = 1_000_009..=1_000_014;

/// Job quests keep their fight wins in `jobQuest.fights`, not in a global
/// the runner can fire: run them through a copy of the script with a
/// global that looks the win up (`__jobWin`).
fn job_shim(script: &Path, quest_id: u32) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join(format!("content-test-disconnect-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let shim = dir.join(script.file_name().ok_or("no file name")?);
    let body = format!(
        "dofile([==[{}]==])\n\
         function {JOB_WIN}(player, quest)\n\
         \tlocal fights = jobQuest.fights[{quest_id}];\n\
         \tlocal win = fights and fights[quest:GetSequence()];\n\
         \tif (win ~= nil) then win(player, quest); end\n\
         end\n",
        script.display()
    );
    std::fs::write(&shim, body).map_err(|e| e.to_string())?;
    Ok(shim)
}

/// Catalog ids named in the top-level library scripts (`scripts/lua/*.lua`,
/// such as jobquest.lua's soul crystals), which quest scripts hand out too.
fn library_items(script_root: &Path) -> &'static [u32] {
    static ITEMS: std::sync::OnceLock<Vec<u32>> = std::sync::OnceLock::new();
    ITEMS.get_or_init(|| {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(script_root)
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "lua")
                && let Ok(src) = std::fs::read_to_string(&path)
            {
                out.extend(
                    lua_integers(&src)
                        .into_iter()
                        .filter_map(|n| u32::try_from(n).ok())
                        .filter(|n| (2_000_000..20_000_000).contains(n)),
                );
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    })
}

/// What exploring one quest script gives: its findings, or why it couldn't run.
pub type Explored = Result<Vec<Finding>, String>;

/// Whether a problem line fails the CI gate (`--disconnect-gate`): a quest
/// that can no longer be finished, or a reward paid twice.
pub fn blocks_ci(problem: &str) -> bool {
    problem.starts_with("STUCK")
        || problem.starts_with("PAID TWICE")
        || problem.starts_with("KEPT PAYOUT")
        || problem.starts_with("KEPT STORY ITEMS")
}

/// Story items a drop may leave in the bag on purpose (#980), as
/// (quest script, catalog id, why). Every other story item a quest gives
/// goes back when the quest is dropped (`returnQuestItems` in quest.lua),
/// or `--abandon-gate` fails.
pub const KEPT_ON_DROP: &[(&str, u32, &str)] = &[
    (
        "sum6a0",
        10_011_126,
        "Inferno Tapers drop from kills while the quest is open and are \
         collected toward the lamp; a retake still needs them and they come \
         only from kills, so a drop keeping them pays nothing twice",
    ),
    (
        "sum6g0",
        10_011_155,
        "Vortex Headdresses drop from kills while the quest is open and are \
         collected toward the lamp; a retake still needs them and they come \
         only from kills, so a drop keeping them pays nothing twice",
    ),
];

/// What a script author should do about a problem that fails the gate.
pub fn advice(problem: &str) -> &'static str {
    if problem.starts_with("STUCK") {
        "a disconnect during this step's scenes saves a state no step can \
         leave: change the sequence (StartSequence) before the scene, or let \
         onStateChange mark an NPC whose talk finishes the step from that save"
    } else if problem.starts_with("PAID TWICE") {
        "a disconnect during this step's scenes keeps the reward while the \
         step can be done again: give EXP, gil and items after the last scene, \
         in the same batch as StartSequence or CompleteQuest"
    } else if problem.starts_with("KEPT STORY ITEMS") {
        "a drop leaves this quest's story items in the bag: list them (id and \
         the most the quest gives) under the quest in QUEST_STORY_ITEMS in \
         scripts/lua/quest.lua and call returnQuestItems(player, quest, completed) \
         first thing in onFinish(player, quest, completed); an item kept on purpose goes in \
         KEPT_ON_DROP with the reason"
    } else if problem.starts_with("KEPT PAYOUT") {
        "dropping the quest here keeps a payout a retake pays again: pay EXP, \
         gil and seals together with the completion, and give sellable or \
         tradeable items at the step that uses them or take them back in \
         onFinish(player, quest, false)"
    } else {
        "the explorer couldn't run this script; fix the error above"
    }
}

/// What the gates need to know of a catalog item, from the repo's
/// `gamedata_items` data file.
#[derive(Clone, Copy, Default)]
struct ItemInfo {
    /// Unique (`isRare`): the server won't give one the player holds.
    unique: bool,
    /// Can't be traded (`isExclusive`).
    untradeable: bool,
    /// What a vendor pays (`sellPrice`).
    sell_price: i64,
}

impl ItemInfo {
    /// Only good for its quest: no vendor buys it and it can't be traded.
    fn story_only(self) -> bool {
        self.untradeable && self.sell_price == 0
    }
}

fn item_table(script_root: &Path) -> &'static HashMap<u32, ItemInfo> {
    static ITEMS: std::sync::OnceLock<HashMap<u32, ItemInfo>> = std::sync::OnceLock::new();
    ITEMS.get_or_init(|| {
        let data = script_root.join("../../common/sql/data/gamedata_items.sql");
        let text = std::fs::read_to_string(data).unwrap_or_default();
        let mut out = HashMap::new();
        for line in text.lines() {
            let Some(row) = line.strip_prefix('(') else {
                continue;
            };
            // Drop the quoted fields (names may hold commas and ''), then
            // count the columns.
            let mut plain = String::new();
            let mut quoted = false;
            let mut chars = row.chars().peekable();
            while let Some(c) = chars.next() {
                if c == '\'' {
                    if quoted && chars.peek() == Some(&'\'') {
                        chars.next();
                        continue;
                    }
                    quoted = !quoted;
                    if !quoted {
                        plain.push('Q');
                    }
                } else if !quoted {
                    plain.push(c);
                }
            }
            let fields: Vec<&str> = plain.split(',').map(str::trim).collect();
            // catalogID, name, singular, plural, category, maxStack,
            // stackSize, isRare, isExclusive, durability, sellPrice.
            let Some(Ok(id)) = fields.first().map(|f| f.parse::<u32>()) else {
                continue;
            };
            out.insert(
                id,
                ItemInfo {
                    unique: fields.get(7) == Some(&"1"),
                    untradeable: fields.get(8) == Some(&"1"),
                    sell_price: fields.get(10).and_then(|f| f.parse().ok()).unwrap_or(0),
                },
            );
        }
        out
    })
}

/// Catalog ids marked Unique (`isRare`): the server won't give one the
/// player already holds.
fn unique_items(script_root: &Path) -> &'static HashSet<u32> {
    static UNIQUE: std::sync::OnceLock<HashSet<u32>> = std::sync::OnceLock::new();
    UNIQUE.get_or_init(|| {
        item_table(script_root)
            .iter()
            .filter(|(_, i)| i.unique)
            .map(|(id, _)| *id)
            .collect()
    })
}

/// What the explorer reached in one quest script (#995).
#[derive(Default)]
pub struct Reached {
    /// The sequences after its steps.
    pub sequences: std::collections::BTreeSet<u32>,
    /// (sequence, step) for every state where the script's own
    /// `getJournalStep` gave a step.
    pub own_steps: std::collections::BTreeSet<(u32, u32)>,
    /// Every state a step starts from (after the first), with its Quest
    /// Items values and client step, and whether a player gets there by
    /// playing from the quest's first sequence with an empty bag
    /// (`true`) or only from a seeded one.
    pub states: Vec<JournalState>,
    /// Items a step added to the bag (however the script names them).
    pub given: std::collections::BTreeSet<u32>,
}

/// One state the explorer reached, as the journal sees it (#995).
pub struct JournalState {
    pub sequence: u32,
    pub flags: u32,
    pub counters: [u16; 4],
    /// What the player holds: (item, quantity).
    pub inventory: Vec<(u32, i32)>,
    /// `getJournalInformation`'s first five values, or why they aren't
    /// numbers.
    pub info: Result<Vec<i64>, String>,
    /// The step `qtdata` sends.
    pub step: u32,
    /// Reached by playing from the start with an empty bag.
    pub played: bool,
}

/// The sequences the explorer reaches in a quest script (#995): the
/// sequence after every step it can play (an accept runs `onStart`), from
/// each of the script's sequences as `explore` starts. Steps it can't fire
/// (kills, fight wins run by a director, NPC linkpearl calls) are not in the
/// set; `journal::check` adds the sequences those start by name.
pub fn reached_sequences(
    script_root: &Path,
    rel: &str,
    quest_id: u32,
    min_level: u16,
) -> Result<Reached, String> {
    let (ex, items, _name, all_src) = load(script_root, rel, quest_id, min_level)?;
    let blank = Outcome {
        completed: Vec::new(),
        added: Vec::new(),
        inventory: Vec::new(),
        exp: 0,
        gil: 0,
        seals: 0,
        sequence: 0,
        flags: 0,
        counters: [0; 4],
    };
    // (seed, state, played from the start with an empty bag). The played
    // states go first, so a seed never claims one a player reaches.
    let mut played_queue: VecDeque<(usize, Outcome, bool)> = VecDeque::new();
    let mut queue: VecDeque<(usize, Outcome, bool)> = VecDeque::new();
    let mut seqs = lua_sequences(&all_src);
    if all_src.contains("SEQ_ACCEPT") {
        seqs.insert(0, crate::walkthrough::SEQ_ACCEPT);
    }
    for (seed, seq) in seqs.iter().enumerate() {
        let mut state = Outcome {
            sequence: *seq,
            ..blank.clone()
        };
        if seed == 0 {
            played_queue.push_back((seed, state.clone(), true));
        } else {
            queue.push_back((seed, state.clone(), false));
        }
        state.inventory = items.iter().map(|&id| (id, 99)).collect();
        state.inventory.sort();
        queue.push_back((seed, state, false));
    }
    let mut budget = vec![0usize; seqs.len()];
    let mut seen: HashSet<String> = HashSet::new();
    let mut reached = Reached::default();
    while let Some((seed, start, played)) = played_queue.pop_front().or_else(|| queue.pop_front()) {
        if budget[seed] >= MAX_STATES || !seen.insert(format!("{start:?}")) {
            continue;
        }
        budget[seed] += 1;
        if start.sequence != crate::walkthrough::SEQ_ACCEPT {
            let at = ex.at(&start);
            let own = at.journal_step()?;
            if let Some(step) = own {
                reached.own_steps.insert((start.sequence, step));
            }
            reached.states.push(JournalState {
                sequence: start.sequence,
                flags: start.flags,
                counters: start.counters,
                inventory: start.inventory.clone(),
                info: at.journal_slots(),
                step: own.unwrap_or_else(|| {
                    map_server::journal_steps::client_step(quest_id, start.sequence)
                }),
                played,
            });
        }
        for (hook, class) in ex.steps(&start) {
            let Some(done) = ex.step(&start, &hook, class) else {
                continue;
            };
            let done = done.outcome;
            for &(item, qty) in &done.inventory {
                let before = start
                    .inventory
                    .iter()
                    .find(|(i, _)| *i == item)
                    .map_or(0, |(_, q)| *q);
                if qty > before {
                    reached.given.insert(item);
                }
            }
            if done.completed.contains(&quest_id) {
                continue;
            }
            if done.sequence != crate::walkthrough::SEQ_ACCEPT {
                reached.sequences.insert(done.sequence);
            }
            if start_of(&done) != start {
                if played {
                    played_queue.push_back((seed, start_of(&done), true));
                } else {
                    queue.push_back((seed, start_of(&done), false));
                }
            }
        }
    }
    Ok(reached)
}

/// Most states a completion search visits.
const MAX_SEARCH: usize = 120;

/// One quest script under exploration.
struct Explorer<'a> {
    script_root: &'a Path,
    script: PathBuf,
    quest_id: u32,
    min_level: u16,
    hooks: Vec<String>,
    /// Fight wins (see `is_win`).
    wins: Vec<String>,
    /// The script's items that are Unique.
    uniques: Vec<u32>,
    /// Battle NPCs whose kill is a step (`kill_targets`); the drop search
    /// fills it.
    kills: Vec<u32>,
    /// The zone the player stands in for the next steps (0 unless the drop
    /// search tries the script's zones, see `script_zones`).
    zone: std::cell::Cell<u32>,
    /// Every roll lucky (`Walkthrough::lucky_rolls`); the drop search sets it.
    lucky: bool,
    /// Whether the quest can still be completed from a state.
    finishable: HashMap<String, bool>,
}

/// One player step's result.
struct Step {
    outcome: Outcome,
    calls: usize,
}

impl Explorer<'_> {
    fn at(&self, state: &Outcome) -> Walkthrough {
        let mut w = Walkthrough::at_state(
            self.script_root,
            &self.script,
            self.quest_id,
            self.min_level,
            state,
        );
        let _ = w.run(&Action::Unique(self.uniques.clone()));
        w.set_zone(self.zone.get());
        if self.lucky {
            w.lucky_rolls();
        }
        w
    }

    /// The steps open from a state: what the relog markers let the player
    /// start, and the fight wins while any NPC is marked (a fight starts
    /// from a marked NPC or trigger).
    fn steps(&self, state: &Outcome) -> Vec<(String, u32)> {
        let marked = self.at(state).relog();
        let mut out: Vec<(String, u32)> = Vec::new();
        for &(class, _, _, _) in &marked {
            for hook in &self.hooks {
                let step = (hook.clone(), class);
                if is_marked(&marked, class, hook) && !out.contains(&step) {
                    out.push(step);
                }
            }
        }
        if !marked.is_empty() {
            out.extend(self.wins.iter().map(|w| (w.clone(), 0)));
        }
        if state.sequence != crate::walkthrough::SEQ_ACCEPT {
            out.extend(self.kills.iter().map(|&b| (KILL.to_string(), b)));
        }
        out
    }

    /// Play a step to its end, answering 1 at every call.
    fn play(&self, w: &mut Walkthrough, hook: &str, class: u32) -> Option<usize> {
        fire_step(w, hook, class).ok()?;
        let mut calls = 0;
        while w.waiting_on_client() && calls < MAX_CALLS {
            calls += 1;
            if answer(w).is_err() {
                break;
            }
        }
        Some(calls)
    }

    fn step(&self, state: &Outcome, hook: &str, class: u32) -> Option<Step> {
        let mut w = self.at(state);
        let calls = self.play(&mut w, hook, class)?;
        Some(Step {
            outcome: w.outcome(),
            calls,
        })
    }

    /// Whether some run of steps from `state` completes the quest, or (with
    /// a target) reaches the target's sequence, and its counters too when
    /// `counters` is set (a step that keeps the sequence counts its
    /// progress there).
    fn can_reach(&mut self, state: &Outcome, target: Option<(&Outcome, bool)>) -> bool {
        let key = format!("{state:?}{target:?}");
        if let Some(&known) = self.finishable.get(&key) {
            return known;
        }
        let at_target = |s: &Outcome| {
            target.is_some_and(|(t, counters)| {
                s.sequence == t.sequence && (!counters || s.counters == t.counters)
            })
        };
        if at_target(state) {
            self.finishable.insert(key, true);
            return true;
        }
        let mut queue = VecDeque::from([state.clone()]);
        let mut seen: HashSet<String> = HashSet::new();
        let mut found = false;
        while let Some(s) = queue.pop_front() {
            if !seen.insert(format!("{s:?}")) {
                continue;
            }
            if seen.len() > MAX_SEARCH {
                break;
            }
            for (hook, class) in self.steps(&s) {
                let Some(step) = self.step(&s, &hook, class) else {
                    continue;
                };
                let next = start_of(&step.outcome);
                if step.outcome.completed.contains(&self.quest_id) || at_target(&next) {
                    found = true;
                    break;
                }
                if next != s {
                    queue.push_back(next);
                }
            }
            if found {
                break;
            }
        }
        self.finishable.insert(key, found);
        found
    }
}

/// What the redo paid on top of the uninterrupted step.
fn paid_twice(clean: &Outcome, redo: &Outcome) -> Vec<String> {
    let mut out = Vec::new();
    if redo.exp > clean.exp {
        out.push(format!(
            "EXP paid twice: {} (once: {})",
            redo.exp, clean.exp
        ));
    }
    if redo.gil > clean.gil {
        out.push(format!(
            "gil paid twice: {} (once: {})",
            redo.gil, clean.gil
        ));
    }
    if redo.seals > clean.seals {
        out.push(format!(
            "seals paid twice: {} (once: {})",
            redo.seals, clean.seals
        ));
    }
    let count = |o: &Outcome, id: u32| {
        o.inventory
            .iter()
            .find(|(i, _)| *i == id)
            .map_or(0, |(_, q)| *q)
    };
    for &(id, q) in &redo.inventory {
        if q > count(clean, id) {
            out.push(format!(
                "item {id} given twice: {q} (once: {})",
                count(clean, id)
            ));
        }
    }
    for &(id, q) in &clean.inventory {
        if count(redo, id) < q {
            out.push(format!(
                "item {id} taken again: {} left (once: {q})",
                count(redo, id)
            ));
        }
    }
    out
}

/// Load a quest script for exploring: the explorer, the script's item ids,
/// its short name and its source with the shared libraries.
fn load<'a>(
    script_root: &'a Path,
    rel: &str,
    quest_id: u32,
    min_level: u16,
) -> Result<(Explorer<'a>, Vec<u32>, String, String), String> {
    let path = script_root.join("quests").join(rel);
    let src = std::fs::read_to_string(&path).map_err(|e| format!("{rel}: {e}"))?;
    let all_src = with_libraries(script_root, &src);
    let mut items: Vec<u32> = Vec::new();
    for n in lua_integers(&all_src) {
        if let Ok(n) = u32::try_from(n)
            && (2_000_000..20_000_000).contains(&n)
            && !items.contains(&n)
        {
            items.push(n);
        }
    }
    // Crystals sit below the item range above (which NPC class ids share):
    // one named is all six (a burial or hand-in that picks by element).
    if lua_integers(&all_src)
        .into_iter()
        .any(|n| u32::try_from(n).is_ok_and(|n| ELEMENTAL_CRYSTALS.contains(&n)))
    {
        for id in ELEMENTAL_CRYSTALS {
            if !items.contains(&id) {
                items.push(id);
            }
        }
    }
    let hooks: Vec<String> = ["onTalk", "onPush", "onEmote"]
        .into_iter()
        .filter(|h| all_src.contains(&format!("function {h}")))
        .map(str::to_string)
        .collect();
    let mut wins: Vec<String> = all_src
        .lines()
        .filter_map(|l| l.trim_start().strip_prefix("function win"))
        .filter_map(|rest| rest.split('(').next())
        .map(|name| format!("win{name}"))
        .collect();
    wins.dedup();
    let mut script = path.clone();
    if src.contains("jobQuest.registerFight") {
        script = job_shim(&path, quest_id)?;
        wins.push(JOB_WIN.to_string());
    }
    let name = rel.trim_end_matches(".lua").to_string();
    let ex = Explorer {
        script_root,
        script,
        quest_id,
        min_level,
        hooks,
        wins,
        // The script's Unique items, and those the shared libraries hand
        // out (the soul crystals in jobquest.lua).
        uniques: items
            .iter()
            .chain(library_items(script_root))
            .copied()
            .filter(|id| unique_items(script_root).contains(id))
            .collect::<HashSet<u32>>()
            .into_iter()
            .collect(),
        finishable: HashMap::new(),
        kills: Vec::new(),
        zone: std::cell::Cell::new(0),
        lucky: false,
    };

    Ok((ex, items, name, all_src))
}

/// Explore one quest script from each of its sequences and the states its
/// steps lead to. At each player step (an NPC the relog markers allow),
/// cut at every client call, disconnect and relog. Then:
/// * STUCK: the quest can no longer be completed by any run of marked
///   steps, though it can from the uninterrupted step's end;
/// * PAID TWICE: redoing the step (when its NPC is still marked) pays or
///   takes more than the step does once;
/// * LOST: the quest completed before the scene ended and something the
///   step does after it (a payment, a hand-over) is gone.
pub fn explore(
    script_root: &Path,
    rel: &str,
    quest_id: u32,
    min_level: u16,
) -> Result<Vec<Finding>, String> {
    let (mut ex, items, name, all_src) = load(script_root, rel, quest_id, min_level)?;
    let blank = Outcome {
        completed: Vec::new(),
        added: Vec::new(),
        inventory: Vec::new(),
        exp: 0,
        gil: 0,
        seals: 0,
        sequence: 0,
        flags: 0,
        counters: [0; 4],
    };
    // Each state carries the starting sequence it was reached from, so one
    // sequence's many flag combinations can't use up the others' budget.
    let mut queue: VecDeque<(usize, Outcome)> = VecDeque::new();
    let mut seqs = lua_sequences(&all_src);
    if all_src.contains("SEQ_ACCEPT") {
        seqs.insert(0, crate::walkthrough::SEQ_ACCEPT);
    }
    for (seed, seq) in seqs.iter().enumerate() {
        let mut state = Outcome {
            sequence: *seq,
            ..blank.clone()
        };
        queue.push_back((seed, state.clone()));
        state.inventory = items.iter().map(|&id| (id, 99)).collect();
        state.inventory.sort();
        queue.push_back((seed, state));
    }
    let mut budget = vec![0usize; seqs.len()];

    let mut seen: HashSet<String> = HashSet::new();
    let mut findings = Vec::new();
    let mut reported: HashSet<String> = HashSet::new();
    while let Some((seed, start)) = queue.pop_front() {
        if budget[seed] >= MAX_STATES || !seen.insert(format!("{start:?}")) {
            continue;
        }
        budget[seed] += 1;
        for (hook, class) in ex.steps(&start) {
            let hook = hook.as_str();
            let Some(clean) = ex.step(&start, hook, class) else {
                continue;
            };
            let done = clean.outcome;
            let completes = done.completed.contains(&quest_id);
            if !completes && start_of(&done) != start {
                queue.push_back((seed, start_of(&done)));
            }
            for cut in 0..clean.calls {
                let mut w = ex.at(&start);
                let _ = fire_step(&mut w, hook, class);
                for _ in 0..cut {
                    let _ = answer(&mut w);
                }
                if !w.waiting_on_client() {
                    break;
                }
                w.disconnect();
                let saved = w.outcome();
                // Nothing saved yet: a redo is the same step.
                if saved == start {
                    continue;
                }
                // Everything already saved: nothing is lost.
                if compare(quest_id, &done, &saved).is_empty() && saved.flags == done.flags {
                    continue;
                }
                let mut problems = Vec::new();
                if saved.completed.contains(&quest_id) {
                    for p in compare(quest_id, &done, &saved) {
                        problems.push(format!("LOST: completed before the scene ended; {p}"));
                    }
                } else {
                    let after = start_of(&saved);
                    let redo = if ex.steps(&after).contains(&(hook.to_string(), class)) {
                        let mut r = ex.at(&after);
                        ex.play(&mut r, hook, class).map(|_| {
                            let mut o = r.outcome();
                            o.exp += saved.exp;
                            o.gil += saved.gil;
                            o.seals += saved.seals;
                            o.completed.extend(saved.completed.iter().copied());
                            o
                        })
                    } else {
                        None
                    };
                    if let Some(redo) = &redo {
                        for p in paid_twice(&done, redo) {
                            let kind = if p.contains("taken again") {
                                "TAKEN TWICE"
                            } else {
                                "PAID TWICE"
                            };
                            problems.push(format!("{kind}: {p}"));
                        }
                    }
                    // Lost progress: from what was saved, no run of steps
                    // completes the quest or gets back to where the
                    // uninterrupted step leads.
                    let target = start_of(&done);
                    let counters = target.sequence == start.sequence;
                    let target = (!completes).then_some((&target, counters));
                    let finishable_cut = match &redo {
                        Some(r) if r.completed.contains(&quest_id) => true,
                        Some(r) => {
                            ex.can_reach(&start_of(r), target) || ex.can_reach(&after, target)
                        }
                        None => ex.can_reach(&after, target),
                    };
                    let finishable_clean = completes || target.is_some();
                    if finishable_clean && !finishable_cut {
                        let taken: Vec<u32> = start
                            .inventory
                            .iter()
                            .filter(|(id, q)| {
                                saved
                                    .inventory
                                    .iter()
                                    .find(|(i, _)| i == id)
                                    .map_or(0, |(_, sq)| *sq)
                                    < *q
                            })
                            .map(|(id, _)| *id)
                            .collect();
                        problems.push(format!(
                            "STUCK: saved at sequence {} counters {:?}{}; {}",
                            saved.sequence,
                            saved.counters,
                            if taken.is_empty() {
                                String::new()
                            } else {
                                format!(", items {taken:?} already taken")
                            },
                            if redo.is_some() {
                                "the redo doesn't lead to completion".to_string()
                            } else if is_win(hook) {
                                "the fight can't be started again".to_string()
                            } else {
                                format!(
                                    "NPC {class} has no {} marker after a relog",
                                    marker_kind(hook)
                                )
                            }
                        ));
                    }
                }
                if problems.is_empty() {
                    continue;
                }
                let key = format!("{hook}{class}{}", problems.join(";"));
                if !reported.insert(key) {
                    continue;
                }
                findings.push(Finding {
                    quest: name.clone(),
                    cut: cut + 1,
                    step: format!(
                        "{hook}({class}) at sequence {} flags {:#x} counters {:?}{}",
                        start.sequence,
                        start.flags,
                        start.counters,
                        if start.inventory.is_empty() {
                            ""
                        } else {
                            " holding items"
                        }
                    ),
                    problems,
                });
            }
        }
    }
    Ok(findings)
}

/// States the abandon pass visits per quest.
const MAX_DROP_STATES: usize = 400;

/// What the quest has paid along a path, and the item counts it changed.
#[derive(Clone, Default)]
struct Paid {
    exp: i64,
    gil: i64,
    seals: i64,
    items: HashMap<u32, i32>,
    /// The quest's sequence, flags and counters at each state on the path.
    visited: Vec<(u32, u32, [u16; 4])>,
}

impl Paid {
    fn add(&self, before: &Outcome, after: &Outcome) -> Paid {
        let mut p = self.clone();
        p.exp += after.exp;
        p.gil += after.gil;
        p.seals += after.seals;
        let count = |o: &Outcome, id: u32| {
            o.inventory
                .iter()
                .find(|(i, _)| *i == id)
                .map_or(0, |(_, q)| *q)
        };
        let ids: HashSet<u32> = before
            .inventory
            .iter()
            .chain(after.inventory.iter())
            .map(|(i, _)| *i)
            .collect();
        for id in ids {
            let d = count(after, id) - count(before, id);
            if d != 0 {
                *p.items.entry(id).or_insert(0) += d;
            }
        }
        p
    }

    /// `add`, counting only the story-only items (see `ItemInfo::story_only`).
    fn add_story(&self, before: &Outcome, after: &Outcome, table: &HashMap<u32, ItemInfo>) -> Paid {
        let all = Paid::default().add(before, after);
        let mut p = self.clone();
        for (id, d) in all.items {
            if table.get(&id).copied().unwrap_or_default().story_only() {
                *p.items.entry(id).or_insert(0) += d;
            }
        }
        p
    }
}

/// The search key for a drop state: the quest's sequence and flags, its
/// counters held to 8, each item's change from the start (99 of every
/// script item) held to -2..=2, and which quests were completed or added.
/// EXP, gil and seal totals are left out. So a talk that can be repeated (a
/// give, a hand-in, a reward, a talk counter like Pgl200's) makes no new
/// state; its first passes already show what a drop after it keeps. No
/// script compares a counter with more than 5 today.
fn drop_key(state: &Outcome) -> String {
    let items: Vec<(u32, i32)> = state
        .inventory
        .iter()
        .map(|&(id, q)| (id, q.clamp(0, 101)))
        .map(|(id, q)| (id, if q > 2 { (q - 99).clamp(-2, 2) + 99 } else { q }))
        .filter(|&(_, d)| d != 0)
        .collect();
    format!(
        "{} {:#x} {:?} {items:?} {:?} {:?}",
        state.sequence,
        state.flags,
        state.counters.map(|c| c.min(8)),
        state.completed,
        state.added
    )
}

/// Dropping a quest: play it from its offer along every marked step (and
/// every state a disconnect can save), drop it at each state short of
/// completion (`onFinish(player, quest, false)`, as `AbandonQuest` runs),
/// and report what the player keeps: EXP, gil, seals, and items the quest
/// gave on balance (Unique story items left out: a second can't be had).
/// A retake pays those again, so EXP, gil, seals and sellable or tradeable
/// items are KEPT PAYOUT (fails the gate); items only good for the quest
/// are KEPT STORY ITEMS (report only). A quest with no offer (`SEQ_ACCEPT`)
/// is reported as one that can't be taken again; the server refuses the
/// journal's drop for those. A search that reaches `MAX_DROP_STATES` is
/// reported as CAPPED.
pub fn abandon(
    script_root: &Path,
    rel: &str,
    quest_id: u32,
    min_level: u16,
) -> Result<Vec<Finding>, String> {
    let (mut ex, items, name, all_src) = load(script_root, rel, quest_id, min_level)?;
    ex.kills = kill_targets(script_root, &all_src);
    let zones = script_zones(script_root, &all_src);
    ex.lucky = true;
    if !all_src.contains("SEQ_ACCEPT") {
        return Ok(vec![Finding {
            quest: name,
            cut: 0,
            step: "drop".to_string(),
            problems: vec!["NO RETAKE: no offer in the script (SEQ_ACCEPT)".to_string()],
        }]);
    }
    let offer = Outcome {
        completed: Vec::new(),
        added: Vec::new(),
        // The script's items on hand, so hand-ins go through.
        inventory: {
            let mut v: Vec<(u32, i32)> = items
                .iter()
                .map(|&id| (id, if ex.uniques.contains(&id) { 0 } else { 99 }))
                .collect();
            v.sort();
            v
        },
        exp: 0,
        gil: 0,
        seals: 0,
        sequence: crate::walkthrough::SEQ_ACCEPT,
        flags: 0,
        counters: [0; 4],
    };
    let mut queue: VecDeque<(Outcome, Paid, Vec<String>)> =
        VecDeque::from([(offer.clone(), Paid::default(), Vec::new())]);
    // Then every sequence the script names, as `explore` seeds them: a step
    // a director runs (a fight's end, a duty's scene) starts the next
    // sequence where the search can't follow. What a seed pays counts from
    // the seed on, so these find what the later steps give.
    for seq in lua_sequences(&all_src) {
        if seq != crate::walkthrough::SEQ_ACCEPT {
            queue.push_back((
                Outcome {
                    sequence: seq,
                    ..offer.clone()
                },
                Paid::default(),
                vec![format!("seed at sequence {seq}")],
            ));
        }
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut findings = Vec::new();
    let mut reported: HashSet<String> = HashSet::new();
    // Story items any drop keeps (most kept of each), reported once for the quest.
    let mut story_kept: std::collections::BTreeMap<u32, i32> = Default::default();
    let mut capped = false;
    while let Some((state, paid, path)) = queue.pop_front() {
        if seen.len() >= MAX_DROP_STATES {
            capped = true;
            break;
        }
        if !seen.insert(drop_key(&state)) {
            continue;
        }
        if state.sequence != crate::walkthrough::SEQ_ACCEPT {
            // Drop here.
            ex.zone.set(0);
            let mut w = ex.at(&state);
            let _ = w.fire("onFinish", vec![QuestHookArg::Bool(false)]);
            let kept = paid.add(&state, &w.outcome());
            let mut what = Vec::new();
            if kept.exp > 0 {
                what.push(format!("EXP {}", kept.exp));
            }
            if kept.gil > 0 {
                what.push(format!("gil {}", kept.gil));
            }
            if kept.seals > 0 {
                what.push(format!("seals {}", kept.seals));
            }
            let mut gained: Vec<(u32, i32)> = kept
                .items
                .iter()
                .filter(|(_, q)| **q > 0)
                .map(|(id, q)| (*id, *q))
                .collect();
            gained.sort();
            let table = item_table(script_root);
            // A Unique story item can't be had twice. A Unique item that
            // sells or trades can: sell it, drop, retake, get another.
            gained.retain(|(id, _)| {
                !(ex.uniques.contains(id)
                    && table.get(id).copied().unwrap_or_default().story_only())
            });
            let (story_items, payout_items): (Vec<_>, Vec<_>) = gained
                .into_iter()
                .partition(|(id, _)| table.get(id).copied().unwrap_or_default().story_only());
            if !payout_items.is_empty() {
                what.push(format!("sellable or tradeable items {payout_items:?}"));
            }
            for (id, q) in &story_items {
                let most = story_kept.entry(*id).or_insert(0);
                *most = (*most).max(*q);
            }
            if !what.is_empty() {
                let problems = vec![format!("KEPT PAYOUT: {}", what.join(", "))];
                let key = problems.join("; ");
                if reported.insert(key.clone()) {
                    findings.push(Finding {
                        quest: name.clone(),
                        cut: 0,
                        step: format!(
                            "drop at sequence {} flags {:#x} counters {:?} after [{}]",
                            state.sequence,
                            state.flags,
                            state.counters,
                            path.join(" > ")
                        ),
                        problems,
                    });
                }
            }
        }
        for ((hook, class), zone) in ex
            .steps(&state)
            .into_iter()
            .flat_map(|s| zones.iter().map(move |&z| (s.clone(), z)))
        {
            ex.zone.set(zone);
            let Some(clean) = ex.step(&state, &hook, class) else {
                continue;
            };
            let label = if zone == 0 {
                format!("{hook}({class})")
            } else {
                format!("{hook}({class}) in zone {zone}")
            };
            let mut next_states = Vec::new();
            if !clean.outcome.completed.contains(&quest_id) {
                next_states.push((clean.outcome.clone(), label.clone()));
            }
            // What a disconnect at each call saves.
            for cut in 0..clean.calls {
                let mut w = ex.at(&state);
                let _ = fire_step(&mut w, &hook, class);
                for _ in 0..cut {
                    let _ = answer(&mut w);
                }
                if !w.waiting_on_client() {
                    break;
                }
                w.disconnect();
                let saved = w.outcome();
                if !saved.completed.contains(&quest_id) {
                    next_states.push((saved, format!("{label} cut {}", cut + 1)));
                }
            }
            for (o, l) in next_states {
                let next = start_of(&o);
                if next != state {
                    let mut p = path.clone();
                    p.push(l);
                    // A step that brings the quest back to where it already
                    // stood on this path closes a loop the player can run
                    // again without a drop (an event's drop on every kill, a
                    // Bombard's ash at each burst): that pays per loop, not
                    // per take. Only its story items count.
                    let here = (state.sequence, state.flags, state.counters);
                    let there = (o.sequence, o.flags, o.counters);
                    let mut now = if there == here || paid.visited.contains(&there) {
                        paid.add_story(&state, &o, item_table(script_root))
                    } else {
                        paid.add(&state, &o)
                    };
                    now.visited.push(here);
                    queue.push_back((next, now, p));
                }
            }
        }
    }
    if capped {
        findings.push(Finding {
            quest: name.clone(),
            cut: 0,
            step: "drop".to_string(),
            problems: vec![format!(
                "CAPPED: stopped after {MAX_DROP_STATES} states; later drops weren't checked"
            )],
        });
    }
    let stem = name
        .rsplit('/')
        .next()
        .unwrap_or(&name)
        .to_ascii_lowercase();
    story_kept.retain(|id, _| {
        !KEPT_ON_DROP
            .iter()
            .any(|(q, i, _)| q.eq_ignore_ascii_case(&stem) && i == id)
    });
    if !story_kept.is_empty() {
        findings.push(Finding {
            quest: name,
            cut: 0,
            step: "drop before completion".to_string(),
            problems: vec![format!("KEPT STORY ITEMS: {story_kept:?}")],
        });
    }
    Ok(findings)
}

#[cfg(test)]
mod drop_gate_tests {
    //! The drop search on small quests in `testdata/drop`, one for each way
    //! it used to miss what a drop keeps (#1030).
    use super::*;

    fn problems(fixture: &str) -> Vec<String> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/lua");
        // Quest scripts load from `<root>/quests/<rel>`.
        let rel = format!("../../../content-test/testdata/drop/{fixture}.lua");
        abandon(&root, &rel, 999_001, 1)
            .unwrap_or_else(|e| panic!("{fixture}: {e}"))
            .into_iter()
            .flat_map(|f| f.problems)
            .collect()
    }

    fn keeps_the_story_item(fixture: &str) {
        let found = problems(fixture);
        assert!(
            found
                .iter()
                .any(|p| p.starts_with("KEPT STORY ITEMS") && p.contains("11000096")),
            "{fixture}: expected the story item kept on a drop, got {found:?}"
        );
    }

    #[test]
    fn an_offer_that_checks_has_quest_is_taken() {
        keeps_the_story_item("offer_hasquest");
    }

    #[test]
    fn a_kill_is_a_step() {
        keeps_the_story_item("kill_gift");
    }

    #[test]
    fn a_sequence_a_director_starts_is_searched() {
        keeps_the_story_item("director_step");
    }

    #[test]
    fn a_talk_that_checks_the_zone_is_tried_there() {
        keeps_the_story_item("zone_talk");
    }

    #[test]
    fn an_elemental_crystal_is_in_the_bag() {
        keeps_the_story_item("crystal_burial");
    }

    #[test]
    fn a_rare_drop_is_always_found() {
        keeps_the_story_item("rare_drop");
    }

    /// Man304 (#1030): dropped at any step and taken again with what the
    /// drop left in the bag, it can still be finished, and the drop takes
    /// the unaspected crystal back. A save from before the row, still
    /// holding that crystal, can take it again and finish it too.
    #[test]
    fn man304_is_finished_after_a_drop_at_every_step() {
        const UNASPECTED: u32 = 11_000_096;
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/lua");
        let (mut ex, _, _, src) = load(&root, "man/man304.lua", 110_016, 1).unwrap();
        ex.lucky = true;
        // What a player brings: five crystals of each element.
        let crystals: Vec<(u32, i32)> = ELEMENTAL_CRYSTALS.map(|id| (id, 5)).collect();
        let offer = Outcome {
            completed: Vec::new(),
            added: Vec::new(),
            inventory: crystals.clone(),
            exp: 0,
            gil: 0,
            seals: 0,
            sequence: crate::walkthrough::SEQ_ACCEPT,
            flags: 0,
            counters: [0; 4],
        };
        assert!(
            ex.can_reach(&offer, None),
            "Man304 can't be finished from the offer"
        );
        let held = |o: &Outcome| o.inventory.iter().any(|&(i, q)| i == UNASPECTED && q > 0);
        for seq in lua_sequences(&src) {
            let mut bag = crystals.clone();
            if seq == 10 {
                // buried: the crystal is held until Hedyn takes it
                bag.push((UNASPECTED, 1));
            }
            let at = Outcome {
                sequence: seq,
                inventory: bag,
                ..offer.clone()
            };
            let mut w = ex.at(&at);
            w.fire("onFinish", vec![QuestHookArg::Bool(false)]).unwrap();
            let left = w.outcome();
            assert!(!held(&left), "drop at {seq}: the unaspected crystal stays");
            let retake = Outcome {
                inventory: left.inventory,
                ..offer.clone()
            };
            assert!(
                ex.can_reach(&retake, None),
                "drop at {seq}: the retake can't be finished"
            );
        }
        let mut leftover = offer.clone();
        leftover.inventory.push((UNASPECTED, 1));
        assert!(
            ex.can_reach(&leftover, None),
            "a save holding the crystal from an earlier drop can't finish a retake"
        );
    }

    /// Etc3g3 and Etc3u3 (#1030): the pilot takes the airship pass and the
    /// player flies; a save from before the pass was a real item, at
    /// SEQ_000 without it, flies all the same.
    #[test]
    fn the_airship_pass_is_taken_and_an_old_save_still_flies() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/lua");
        for (rel, id, pass, pilot) in [
            ("etc/etc3g3.lua", 110_737, 11_000_208, 1_500_055),
            ("etc/etc3u3.lua", 110_728, 11_000_209, 1_500_208),
        ] {
            let (ex, _, _, _) = load(&root, rel, id, 15).unwrap();
            for held in [true, false] {
                let state = Outcome {
                    completed: Vec::new(),
                    added: Vec::new(),
                    inventory: if held { vec![(pass, 1)] } else { Vec::new() },
                    exp: 0,
                    gil: 0,
                    seals: 0,
                    sequence: 0,
                    flags: 0,
                    counters: [0; 4],
                };
                let step = ex
                    .step(&state, "onTalk", pilot)
                    .unwrap_or_else(|| panic!("{rel}: the pilot's talk didn't play"));
                assert_eq!(
                    step.outcome.sequence, 1,
                    "{rel} (pass held: {held}): no flight"
                );
                assert!(
                    !step
                        .outcome
                        .inventory
                        .iter()
                        .any(|&(i, q)| i == pass && q > 0),
                    "{rel}: the pass is still held after the flight"
                );
            }
        }
    }

    #[test]
    fn loot_on_every_kill_is_no_payout() {
        let found = problems("kill_loot");
        assert!(
            !found.iter().any(|p| p.starts_with("KEPT PAYOUT")),
            "kill_loot: a per-kill drop isn't a payout a retake repeats, got {found:?}"
        );
    }
}
