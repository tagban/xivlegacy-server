// SPDX-License-Identifier: AGPL-3.0-or-later

//! The quest cast's data (`server_spawn_location_quests`, #1042), read
//! straight from `common/sql/data`:
//!
//! - no quest opens two copies of one NPC class in one place, where a
//!   script that finds its NPC by class in the player's zone would get
//!   either one;
//! - every step that names a class standing only as quest cast still
//!   opens at least one spawn of it, so the step's NPC is there.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::lua::command::{CommandQueue, LuaCommand};
use crate::lua::userdata::{LuaQuestHandle, PlayerSnapshot, QuestStateSnapshot};
use crate::lua::{LuaEngine, QuestHookArg};

fn repo() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/.."))
}

/// The value tuples of a data file's INSERTs, one per line as the files
/// keep them: numbers and 'strings' ('' is a quote), NULL as "".
fn tuples(file: &str) -> Vec<Vec<String>> {
    let text = std::fs::read_to_string(repo().join("common/sql/data").join(file)).unwrap();
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if !line.starts_with('(') || line.starts_with("(`") {
            continue;
        }
        let body = line
            .trim_end_matches([',', ';'])
            .trim_start_matches('(')
            .trim_end_matches(')');
        let mut vals = Vec::new();
        let mut cur = String::new();
        let mut chars = body.chars().peekable();
        let mut quoted = false;
        while let Some(c) = chars.next() {
            if quoted {
                if c == '\'' {
                    if chars.peek() == Some(&'\'') {
                        cur.push('\'');
                        chars.next();
                    } else {
                        quoted = false;
                    }
                } else if c == '\\' {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                    }
                } else {
                    cur.push(c);
                }
            } else if c == '\'' {
                quoted = true;
            } else if c == ',' {
                vals.push(std::mem::take(&mut cur).trim().to_string());
            } else {
                cur.push(c);
            }
        }
        vals.push(cur.trim().to_string());
        out.push(
            vals.into_iter()
                .map(|v| if v == "NULL" { String::new() } else { v })
                .collect(),
        );
    }
    out
}

/// (zone, private area, private area level)
type Place = (u32, String, u32);

#[derive(Debug, Clone)]
struct Spawn {
    class: u32,
    name: String,
    place: Place,
}

/// `server_spawn_locations`, by id.
fn spawns() -> HashMap<u32, Spawn> {
    tuples("server_spawn_locations.sql")
        .into_iter()
        .map(|t| {
            (
                t[0].parse().unwrap(),
                Spawn {
                    class: t[1].parse().unwrap(),
                    name: t[2].clone(),
                    place: (
                        t[3].parse().unwrap(),
                        t[4].clone(),
                        t[5].parse().unwrap_or(0),
                    ),
                },
            )
        })
        .collect()
}

/// `server_spawn_location_quests`: (spawn, quest, gate).
fn links() -> Vec<(u32, u32, String)> {
    tuples("server_spawn_location_quests.sql")
        .into_iter()
        .map(|t| (t[0].parse().unwrap(), t[1].parse().unwrap(), t[2].clone()))
        .collect()
}

/// Copies of one class a quest may open in one place, and why.
const SAME_PLACE_ALLOWED: &[(u32, u32, &str)] = &[(
    110_010,
    1_000_690,
    "Man0u1's miner stands once in the mine scene and once in Frondale's \
     ward; both scenes are in the one private area, far apart",
)];

#[test]
fn no_quest_opens_two_copies_of_one_class_in_one_place() {
    let spawns = spawns();
    // (quest, class, place) -> the copies it opens there
    let mut by_place: BTreeMap<(u32, u32, Place), BTreeSet<String>> = BTreeMap::new();
    for (spawn, quest, _) in links() {
        let s = &spawns[&spawn];
        by_place
            .entry((quest, s.class, s.place.clone()))
            .or_default()
            .insert(format!("{spawn} {}", s.name));
    }
    let mut bad = Vec::new();
    for ((quest, class, place), copies) in &by_place {
        if copies.len() < 2 {
            continue;
        }
        if SAME_PLACE_ALLOWED
            .iter()
            .any(|(q, c, _)| q == quest && c == class)
        {
            continue;
        }
        bad.push(format!(
            "quest {quest} class {class} in {place:?}: {copies:?}"
        ));
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The script file of each quest in `gamedata_quests` that has one.
fn quest_scripts(root: &Path) -> Vec<(u32, PathBuf)> {
    tuples("gamedata_quests.sql")
        .into_iter()
        .filter_map(|t| {
            let id: u32 = t[0].parse().ok()?;
            let code = t[2].to_ascii_lowercase();
            let dir = code.get(..3)?;
            let p = root.join("quests").join(dir).join(format!("{code}.lua"));
            p.exists().then_some((id, p))
        })
        .collect()
}

/// The sequence numbers a script and the quest files it requires define
/// (`SEQ_... = n;`).
fn sequences(root: &Path, script: &Path) -> BTreeSet<u32> {
    let mut out = BTreeSet::new();
    let mut todo = vec![script.to_path_buf()];
    let mut seen = HashSet::new();
    while let Some(p) = todo.pop() {
        if !seen.insert(p.clone()) {
            continue;
        }
        let Ok(src) = std::fs::read_to_string(&p) else {
            continue;
        };
        for line in src.lines() {
            let l = line.trim_start();
            if let Some(rest) = l.strip_prefix("SEQ_")
                && let Some((_, v)) = rest.split_once('=')
                && let Ok(n) = v
                    .trim()
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
                    .parse::<u32>()
            {
                out.insert(n);
            }
            if let Some(i) = l.find("require") {
                let r = &l[i..];
                if let Some(a) = r.find('"')
                    && let Some(b) = r[a + 1..].find('"')
                {
                    let name = &r[a + 1..a + 1 + b];
                    if name.starts_with("quests/") {
                        todo.push(root.join(format!("{name}.lua")));
                    }
                }
            }
        }
    }
    out
}

/// The classes each of a quest's steps names (`quest:SetENpc` in
/// `onStateChange`), per sequence.
fn named_per_step(
    engine: &LuaEngine,
    quest: u32,
    script: &Path,
    seqs: &BTreeSet<u32>,
) -> Vec<(u32, BTreeSet<u32>)> {
    let mut out = Vec::new();
    for &seq in seqs {
        let snapshot = PlayerSnapshot {
            actor_id: 42,
            active_quests: vec![quest],
            active_quest_states: vec![QuestStateSnapshot {
                quest_id: quest,
                sequence: seq,
                flags: 0,
                counters: [0; 4],
                npc_ls_from: 0,
                npc_ls_msg_step: 0,
            }],
            ..Default::default()
        };
        let handle = LuaQuestHandle {
            player_id: 42,
            quest_id: quest,
            has_quest: true,
            sequence: seq,
            flags: 0,
            counters: [0; 4],
            npc_ls_from: 0,
            npc_ls_msg_step: 0,
            queue: CommandQueue::new(),
        };
        let r = engine.call_quest_hook(
            script,
            "onStateChange",
            snapshot,
            handle,
            vec![QuestHookArg::Int(i64::from(seq))],
        );
        let named: BTreeSet<u32> = r
            .commands
            .iter()
            .filter_map(|c| match c {
                LuaCommand::QuestSetEnpc { actor_class_id, .. } => Some(*actor_class_id),
                _ => None,
            })
            .collect();
        out.push((seq, named));
    }
    out
}

#[test]
fn every_step_naming_quest_only_cast_opens_a_spawn_of_it() {
    let root = repo().join("scripts/lua");
    let spawns = spawns();
    let links = links();
    let gated: HashSet<u32> = links.iter().map(|(s, _, _)| *s).collect();
    // Classes with quest cast, and those that also stand for everyone.
    let mut cast: HashSet<u32> = HashSet::new();
    let mut public: HashSet<u32> = HashSet::new();
    for (id, s) in &spawns {
        if gated.contains(id) {
            cast.insert(s.class);
        } else {
            public.insert(s.class);
        }
    }
    let mut opens: HashMap<u32, HashSet<u32>> = HashMap::new();
    for (spawn, quest, _) in &links {
        opens.entry(*quest).or_default().insert(spawns[spawn].class);
    }
    let engine = LuaEngine::new(&root);
    let mut bad = Vec::new();
    let mut checked = 0;
    for (quest, script) in quest_scripts(&root) {
        let seqs = sequences(&root, &script);
        for (seq, named) in named_per_step(&engine, quest, &script, &seqs) {
            for class in named {
                if !cast.contains(&class) || public.contains(&class) {
                    continue;
                }
                checked += 1;
                if !opens.get(&quest).is_some_and(|c| c.contains(&class)) {
                    bad.push(format!(
                        "quest {quest} ({}) seq {seq} names class {class}, which stands only as quest cast, and opens no spawn of it",
                        script.display()
                    ));
                }
            }
        }
    }
    assert!(checked > 100, "only {checked} step NPCs checked");
    bad.sort();
    bad.dedup();
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
