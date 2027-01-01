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

//! The Quest Items part of `--journal-gate` (#995). At every state the
//! explorer reaches, a quest's `getJournalInformation` must give numbers,
//! and the items the client then lists (`quest_item_rules`) must match
//! what the player holds:
//!
//! - five numbers wherever the client reads a slot: no nil, no missing
//!   value, and no item id (11000000 and up) where it wants a count;
//! - in every state played to from the start (not the explorer's seeded
//!   ones, which hold every item at once), an item the script gives
//!   (`AddItem`) is listed while it is held and not listed while it isn't;
//! - an item the script gives is listed in some reached state (the seeded
//!   ones hold every item), so a getter that never lists it fails even
//!   where the explorer can't play to the step that gives it;
//! - a key item the script takes back (`RemoveItem`) is one it gives;
//! - an item the script doesn't give (a count it keeps in a counter) is not
//!   listed at the quest's first state, before anything is done, unless
//!   the client lists it for 0 there (shown until the quest says done).
//!
//! `KNOWN` lists the quests still wrong, each with the batch that fixes it.
//! A listed quest that passes is a failure too, so the list only shrinks.
//!
//! The Current text prints some slots as numbers (`PRINTED_SLOTS`: a time
//! limit, a level, a party size, a count to reach). `printed_problems`
//! fails a reached state at such a step that sends 0 there, which the
//! player reads as "0 minutes" or "level 0". `KNOWN_PRINTED` lists the
//! quests still doing it.

use std::collections::{BTreeMap, BTreeSet};

use crate::disconnect::{JournalState, Reached};
use crate::quest_item_rules::{ITEM_RULES, ItemRule, PRINTED_SLOTS, Printed};

/// Quests whose Quest Items are still wrong, and the batch of #995 that
/// fixes them. "no change": the client lists items the script never gives,
/// which needs quest work first. Remove a row when its fix lands.
#[rustfmt::skip]
pub const KNOWN: &[(u32, &str)] = &[
    (110360, "Gld200: batch 2"),
    (110500, "Fsh200: batch 2"),
    (110648, "Etc2l5: batch 2"),
    (110668, "Etc2g4: batch 2"),
    (110669, "Etc2g5: batch 2"),
    (110683, "Etc1u8: batch 2"),
    (110690, "Etc2u5: batch 2"),
    (110744, "Etc3l1: batch 2"),
    (110745, "Etc3l2: batch 2"),
    (110818, "Etc200: batch 2"),
    (111420, "Gcl304: batch 2"),
    (111430, "Gcl104: batch 2"),
    (111617, "Gcg301: batch 2"),
    (111618, "Gcg302: batch 2"),
    (111620, "Gcg304: batch 2"),
    (111627, "Gcg102: batch 2"),
    (111630, "Gcg104: batch 2"),
    (111820, "Gcu304: batch 2"),
    (111827, "Gcu102: batch 2"),
    (111830, "Gcu104: batch 2"),
    (110016, "Man304: batch 3"),
    (110300, "Wdk200: batch 3"),
    (110302, "Wdk306: batch 3"),
    (110322, "Bsm306: batch 3"),
    (110361, "Gld300: batch 3"),
    (110362, "Gld306: batch 3"),
    (110380, "Tan200: batch 3"),
    (110402, "Wvr306: batch 3"),
    (110421, "Alc300: batch 3"),
    (110442, "Cul306: batch 3"),
    (110460, "Min200: batch 3"),
    (110481, "Hrv300: batch 3"),
    (110482, "Hrv306: batch 3"),
    (110801, "Spl0i3: batch 3"),
    (110802, "Spl0i4: batch 3"),
    (110828, "Etc5g0: batch 3"),
    (110838, "Etc5l0: batch 3"),
    (111817, "Gcu301: batch 3"),
    (110101, "Exc300: batch 4"),
    (110695, "Etc3u0: batch 4"),
    (110772, "Wld0l2: batch 4"),
    (110321, "Bsm300: no change"),
    (110480, "Hrv200: no change"),
    (110774, "Wld0l4: no change"),
    (111431, "Gcl105: no change"),
    (111631, "Gcg105: no change"),
    (111831, "Gcu105: no change"),
];

/// Quests whose Current text still prints a slot the script sends as 0.
/// Remove a row when its fix lands.
#[rustfmt::skip]
pub const KNOWN_PRINTED: &[(u32, &str)] = &[
    (110013, "Man200: slot 3 picks a name variant at step 10 (#1016)"),
    (110019, "Man406: slot 3 picks a name variant at steps 20, 25 (#1016)"),
    (111222, "Mnk0j2: slot 1 picks the item name's number at step 0 (#1016)"),
];

/// The problems with the numbers one quest's Current text prints: a slot
/// it prints at a step must not be 0 in any reached state at that step.
pub fn printed_problems(class: &str, id: u32, reached: &Reached) -> Vec<String> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for &(_, slot, how, steps) in PRINTED_SLOTS.iter().filter(|p| p.0 == id) {
        for s in reached.states.iter().filter(|s| steps.contains(&s.step)) {
            let Ok(info) = &s.info else { continue };
            if value(info, slot) == 0 {
                let what = match how {
                    Printed::Number => "as a number",
                    Printed::Words => "as a number word",
                    Printed::Other => "inside a tag",
                };
                out.entry(format!(
                    "the Current text prints slot {slot} {what} at step {}, and it is 0",
                    s.step
                ))
                .or_insert_with(|| state_name(s));
            }
        }
    }
    out.into_iter()
        .map(|(kind, at)| format!("{class} ({id}): {kind}, at {at}"))
        .collect()
}

/// What a script author should do about a printed-slot problem.
pub const PRINTED_ADVICE: &str = "send the number the text means in that slot (the script's own \
    constant: TIME_LIMIT, ENTRY_LEVEL, PARTY_MAX, the amount to reach); \
    content-test/src/quest_item_rules.rs PRINTED_SLOTS lists the slots each text prints";

/// The item ids a script passes to `call(`: a number, or a name set to one
/// in the script (`LETTER = 11000257;`). Arguments held in variables are
/// not resolved.
pub fn item_calls(src: &str, call: &str) -> BTreeSet<u32> {
    calls_where(src, call, |_| true)
}

/// The key items a script takes back: `RemoveItem` on the key items
/// package, named on the line or through a local set to it. A normal bag
/// item may be one the player crafts or buys, so it isn't counted.
pub fn key_items_taken(src: &str) -> BTreeSet<u32> {
    let mut packages: Vec<String> = Vec::new();
    for line in src.lines() {
        let line = line.split("--").next().unwrap_or("").trim();
        let line = line.strip_prefix("local ").unwrap_or(line);
        if let Some((name, value)) = line.split_once('=')
            && value.contains("GetItemPackage(INVENTORY_KEYITEMS)")
        {
            packages.push(format!("{}:RemoveItem(", name.trim()));
        }
    }
    calls_where(src, "RemoveItem", |line| {
        line.contains("INVENTORY_KEYITEMS)") || packages.iter().any(|p| line.contains(p.as_str()))
    })
}

fn calls_where(src: &str, call: &str, keep: impl Fn(&str) -> bool) -> BTreeSet<u32> {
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
            names.insert(name.trim().to_string(), n);
        }
    }
    let mut out = BTreeSet::new();
    let pat = format!("{call}(");
    for line in code.iter().filter(|l| keep(l)) {
        let mut rest = *line;
        while let Some(i) = rest.find(&pat) {
            rest = &rest[i + pat.len()..];
            let arg = rest.split([')', ',']).next().unwrap_or("").trim();
            if let Some(n) = arg.parse::<u32>().ok().or_else(|| names.get(arg).copied()) {
                out.insert(n);
            }
        }
    }
    out
}

/// Whether `rule` lists its item for `value`.
fn lists(rule: &ItemRule, value: i64) -> bool {
    let inside = value >= i64::from(rule.lo) && value <= i64::from(rule.hi);
    inside != rule.outside
}

/// The slot values at a state, 0 where the getter gave fewer than five.
fn value(info: &[i64], slot: usize) -> i64 {
    info.get(slot - 1).copied().unwrap_or(0)
}

fn state_name(s: &JournalState) -> String {
    let held: Vec<String> = s
        .inventory
        .iter()
        .filter(|(_, q)| *q > 0)
        .map(|(i, q)| format!("{i}x{q}"))
        .collect();
    format!(
        "sequence {} (step {}, flags {:#x}, counters {:?}, holding [{}]{})",
        s.sequence,
        s.step,
        s.flags,
        s.counters,
        held.join(" "),
        if s.played { "" } else { ", seeded" }
    )
}

/// The problems with one quest's Quest Items, at most one line per item
/// and kind, each naming the first state it shows at.
///
/// `src` is the script with its libraries. An item it gives (`AddItem` with
/// the id or a name set to it, or one a step the explorer played added) is
/// checked against the bag; one it only counts is checked as a count.
pub fn problems(class: &str, id: u32, src: &str, reached: &Reached) -> Vec<String> {
    let rules: Vec<&ItemRule> = ITEM_RULES.iter().filter(|r| r.quest == id).collect();
    let mut given = item_calls(src, "AddItem");
    given.extend(reached.given.iter().copied());
    let taken = key_items_taken(src);
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    let mut note = |kind: String, at: &JournalState| {
        out.entry(kind).or_insert_with(|| state_name(at));
    };
    if let Some(first) = reached.states.first() {
        for item in taken.difference(&given) {
            if rules.iter().any(|r| r.item == *item) {
                note(
                    format!("key item {item} is taken back but never given (no AddItem)"),
                    first,
                );
            }
        }
    }
    // The quest's first state: the first one played to, nothing done.
    let first = reached.states.iter().find(|s| s.played);
    // Items the script names that the client lists from a slot at a
    // reached step, and whether any reached state listed them.
    let mut ever: BTreeMap<u32, (bool, &JournalState)> = BTreeMap::new();
    for s in &reached.states {
        let info = match &s.info {
            Ok(v) => v,
            Err(e) => {
                note(format!("getJournalInformation: {e}"), s);
                continue;
            }
        };
        if rules.is_empty() {
            continue;
        }
        if info.is_empty() {
            note(
                "no getJournalInformation values, but the client lists items from them".into(),
                s,
            );
            continue;
        }
        if info.len() < 5 {
            note(
                format!("getJournalInformation gave {} values, not 5", info.len()),
                s,
            );
        }
        // Per item at this step: whether any of its slots lists it.
        let mut listed: BTreeMap<u32, bool> = BTreeMap::new();
        for r in rules.iter().filter(|r| r.steps.contains(&s.step)) {
            let v = value(info, r.slot);
            if v >= 11_000_000 {
                note(
                    format!(
                        "slot {} sends item id {v}; the client wants a count there",
                        r.slot
                    ),
                    s,
                );
            }
            *listed.entry(r.item).or_default() |= lists(r, v);
        }
        for (&item, &shown) in &listed {
            if given.contains(&item) {
                let e = ever.entry(item).or_insert((false, s));
                e.0 |= shown;
            }
        }
        // Holdings only mean something in a state a player can be in: one
        // played to from the start. A seeded state holds every item.
        if !s.played {
            continue;
        }
        for (&item, &shown) in &listed {
            let held = s.inventory.iter().any(|&(i, q)| i == item && q > 0);
            if given.contains(&item) {
                if held && !shown {
                    note(format!("{item} is held but not listed"), s);
                } else if shown && !held {
                    note(format!("{item} is listed but not held"), s);
                }
            } else if shown
                && first.is_some_and(|f| std::ptr::eq(f, s))
                && !rules
                    .iter()
                    .any(|r| r.item == item && r.steps.contains(&s.step) && lists(r, 0))
            {
                note(
                    format!("{item} is listed at the first state, before anything is done"),
                    s,
                );
            }
        }
    }
    for (item, (shown, at)) in ever {
        if !shown {
            note(format!("{item} is never listed, held or not"), at);
        }
    }
    out.into_iter()
        .map(|(kind, at)| format!("{class} ({id}): Quest Items: {kind}, at {at}"))
        .collect()
}

/// What a script author should do about a Quest Items problem.
pub const ADVICE: &str = "make getJournalInformation send what the player holds: a slot the \
    client lists an item from is HasItem (or the count held) for an item the script gives, \
    and a count from the quest's counters for one it doesn't (content-test/src/quest_item_rules.rs \
    has the values each slot lists at each step)";
