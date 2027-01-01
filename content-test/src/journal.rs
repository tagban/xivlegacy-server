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

//! `--journal-gate` (#995): every sequence a quest script reaches must be
//! sent in `qtdata` as a step the client has for that quest, and every row
//! in map-server's `journal_steps` must be for a sequence a script reaches.
//!
//! What a quest reaches: what the explorer reaches by playing its steps
//! (`disconnect::reached_sequences`; this is how a sequence held in a
//! variable counts), and every `StartSequence` whose argument names a
//! sequence, in the quest's script and its libraries and in the directors
//! that name the quest's id (fight wins, kills and duty endings the
//! explorer can't fire).

use std::collections::BTreeSet;
use std::path::Path;

use map_server::journal_steps::{JOURNAL_STEPS, client_step};

use crate::client_steps::CLIENT_STEPS;
use crate::disconnect::reached_sequences;
use crate::walkthrough::{quest_files, quest_rows, with_libraries};

/// The sequences a script starts by name or number: `StartSequence(SEQ_010)`,
/// `StartSequenceForNpcLs(25)`. A name is looked up among the file's
/// `NAME = n` lines, then read as `SEQ_nnn`; anything else (a variable) is
/// left to the explorer.
pub fn started_in_text(src: &str) -> BTreeSet<u32> {
    let code: Vec<&str> = src
        .lines()
        .map(|l| l.split("--").next().unwrap_or(""))
        .collect();
    let mut names = std::collections::HashMap::new();
    for line in &code {
        let line = line.trim();
        let line = line.strip_prefix("local ").unwrap_or(line);
        if let Some((name, value)) = line.split_once('=')
            && let Ok(n) = value.trim().trim_end_matches(';').trim().parse::<u32>()
        {
            let name = name.trim();
            if name.contains("SEQ") && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                names.insert(name.to_string(), n);
            }
        }
    }
    let mut out = BTreeSet::new();
    for line in &code {
        let mut rest = *line;
        while let Some(i) = rest.find("StartSequence") {
            rest = &rest[i + "StartSequence".len()..];
            let after = rest.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
            let Some(args) = after.trim_start().strip_prefix('(') else {
                continue;
            };
            let arg = args.split([')', ',']).next().unwrap_or("").trim();
            let n = arg
                .parse::<u32>()
                .ok()
                .or_else(|| names.get(arg).copied())
                .or_else(|| arg.strip_prefix("SEQ_").and_then(|d| d.parse::<u32>().ok()));
            if let Some(n) = n {
                out.insert(n);
            }
        }
    }
    out
}

/// The director scripts, read once.
fn directors(script_root: &Path) -> &'static Vec<String> {
    static SRC: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    SRC.get_or_init(|| {
        let mut out = Vec::new();
        let mut todo = vec![script_root.join("directors")];
        while let Some(dir) = todo.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    todo.push(path);
                } else if path.extension().is_some_and(|e| e == "lua")
                    && let Ok(src) = std::fs::read_to_string(&path)
                {
                    out.push(src);
                }
            }
        }
        out
    })
}

/// The sequences a quest's own script (with its libraries) and the
/// directors that open it start by name.
fn started_by_name(script_root: &Path, rel: &str, quest_id: u32) -> BTreeSet<u32> {
    let own = std::fs::read_to_string(script_root.join("quests").join(rel)).unwrap_or_default();
    let mut out = started_in_text(&with_libraries(script_root, &own));
    // A director names the quest by id: `GetQuest(110627)` or a constant
    // set to it.
    let id = quest_id.to_string();
    let names_it = |src: &str| {
        src.match_indices(&id).any(|(i, _)| {
            let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
            !digit(src[..i].chars().next_back()) && !digit(src[i + id.len()..].chars().next())
        })
    };
    for src in directors(script_root).iter().filter(|s| names_it(s)) {
        out.extend(started_in_text(src));
    }
    out
}

/// What exploring one script reached, or why it couldn't run.
type Reached = std::sync::Mutex<Option<Result<crate::disconnect::Reached, String>>>;

/// Check every quest script (those whose path contains `filter`). Returns
/// the journal step problems and the Quest Items problems
/// (`quest_items`), one line each.
pub fn check(
    script_root: &Path,
    filter: Option<&str>,
    workers: usize,
) -> (Vec<String>, Vec<String>) {
    let rows = quest_rows(script_root);
    let mut jobs = Vec::new();
    for rel in quest_files(script_root) {
        if filter.is_some_and(|f| !rel.contains(f)) {
            continue;
        }
        let stem = rel
            .rsplit('/')
            .next()
            .unwrap_or(&rel)
            .trim_end_matches(".lua");
        if let Some((id, class, level)) = rows.iter().find(|(_, c, _)| c.eq_ignore_ascii_case(stem))
        {
            jobs.push((rel, *id, class.clone(), *level));
        }
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: Vec<Reached> = jobs.iter().map(|_| std::sync::Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..workers.max(1) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((rel, id, _, level)) = jobs.get(i) else {
                        break;
                    };
                    *results[i].lock().unwrap() =
                        Some(reached_sequences(script_root, rel, *id, *level));
                }
            });
        }
    });
    let mut problems = Vec::new();
    let mut item_problems = Vec::new();
    let mut scripted = BTreeSet::new();
    for ((rel, id, class, _), result) in jobs.iter().zip(results) {
        scripted.insert(*id);
        let own_steps;
        let reached = match result.into_inner().unwrap() {
            Some(Ok(r)) => {
                let own = std::fs::read_to_string(script_root.join("quests").join(rel))
                    .unwrap_or_default();
                let found = crate::quest_items::problems(
                    class,
                    *id,
                    &with_libraries(script_root, &own),
                    &r,
                );
                let printed = crate::quest_items::printed_problems(class, *id, &r);
                let known = crate::quest_items::KNOWN_PRINTED
                    .iter()
                    .find(|(q, _)| q == id);
                match known {
                    Some((_, why)) if printed.is_empty() => problems.push(format!(
                        "{class} ({id}): printed slots: listed as known wrong ({why}) but right \
                         now: remove it from quest_items::KNOWN_PRINTED"
                    )),
                    Some(_) => {}
                    None => item_problems.extend(printed),
                }
                let known = crate::quest_items::KNOWN.iter().find(|(q, _)| q == id);
                match known {
                    Some((_, why)) if found.is_empty() => problems.push(format!(
                        "{class} ({id}): Quest Items: listed as known wrong ({why}) but right now: \
                         remove it from quest_items::KNOWN"
                    )),
                    Some(_) => {}
                    None => item_problems.extend(found),
                }
                own_steps = r.own_steps;
                let mut seqs = r.sequences;
                seqs.extend(started_by_name(script_root, rel, *id));
                seqs.remove(&crate::walkthrough::SEQ_ACCEPT);
                seqs
            }
            Some(Err(e)) => {
                problems.push(format!("{class} ({id}): explore failed: {e} [{rel}]"));
                continue;
            }
            None => {
                problems.push(format!("{class} ({id}): explore didn't run"));
                continue;
            }
        };
        let steps = CLIENT_STEPS.iter().find(|(q, _)| q == id).map(|(_, s)| *s);
        match steps {
            // The client has no journal text for it: nothing to show wrong.
            Some([]) | None => {}
            Some(steps) => {
                for &(seq, step) in &own_steps {
                    if !steps.contains(&step) {
                        problems.push(format!(
                            "{class} ({id}): getJournalStep gives step {step} at sequence {seq}, \
                             which the client doesn't have (its steps: {steps:?})"
                        ));
                    }
                }
                for &seq in &reached {
                    let step = client_step(*id, seq);
                    if !steps.contains(&step) {
                        problems.push(format!(
                            "{class} ({id}): sequence {seq} is sent as step {step}, which the \
                             client doesn't have (its steps: {steps:?})"
                        ));
                    }
                }
            }
        }
        if let Some((_, map)) = JOURNAL_STEPS.iter().find(|(q, _)| q == id) {
            for (seq, _) in map.iter() {
                if !reached.contains(seq) {
                    problems.push(format!(
                        "{class} ({id}): journal_steps has sequence {seq}, which no step reaches"
                    ));
                }
            }
        }
    }
    if filter.is_none() {
        for (id, _) in JOURNAL_STEPS {
            if !scripted.contains(id) {
                problems.push(format!("quest {id}: journal_steps has a row but no script"));
            }
        }
        for (id, _) in crate::quest_items::KNOWN
            .iter()
            .chain(crate::quest_items::KNOWN_PRINTED)
        {
            if !scripted.contains(id) {
                problems.push(format!(
                    "quest {id}: quest_items::KNOWN has a row but no script"
                ));
            }
        }
    }
    (problems, item_problems)
}

/// What a script author should do about a journal-gate problem.
pub const ADVICE: &str = "add or fix the quest's row in map-server/src/journal_steps.rs: map the \
    sequence to the client step that says what the player does next (never one ahead), or \
    drop a row no step reaches";
