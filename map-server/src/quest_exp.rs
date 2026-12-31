// XIVLegacy Server — FINAL FANTASY XIV v1.23b server (lobby/world/map)
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Quest EXP tiers (#736).
//!
//! The 1.23b client shows many quest rewards as a tier, not a number: a
//! reward slot of type -13 whose value is the tier. The offer window turns
//! it into EXP with `Player.calcSkillPoint` (client script
//! `chara/player/player_work`):
//! `ceil(getSkillPointMax(questLevel) * (tier / 100))`, where
//! `getSkillPointMax` is the EXP needed at that level
//! ([`LEVEL_THRESHOLDS`]) and the quest level is the quest's own level
//! (`gamedata_quests.minLevel`), never the player's. The "~" in front of
//! the number is literal text.
//!
//! Quests pay exactly what the window shows, through [`quest_exp`] (Lua
//! `QuestExp(questId)`), so the number lives in one place. The client
//! divides first and multiplies after, in doubles, so tier 7 comes out one
//! higher than exact arithmetic (38,000 x 0.07 = 2,661, as the window
//! shows); [`tier_exp`] does the same.

use crate::battle::save::LEVEL_THRESHOLDS;
use crate::lua::catalogs::Catalogs;

/// Every scripted quest whose client reward sheet carries an EXP tier
/// (type -13), with that tier. Quests with no script are left out.
pub const QUEST_EXP_TIERS: &[(u32, u8)] = &[
    (110013, 50), // Man200 Fade to White, level 18
    (110014, 50), // Man206 Together We Stand, level 22
    (110015, 50), // Man300 Toll of the Warden, level 30
    (110016, 50), // Man304 Forever Taken, level 34
    (110017, 50), // Man308 Lord Errant, level 38
    (110018, 50), // Man402 Of Men They Sing, level 42
    (110019, 50), // Man406 Futures Perfect, level 46
    (110100, 20), // Exc200 Bloody Baptism, level 20
    (110627, 6),  // Sum6a0 Ifrit Bleeds, We Can Kill It, level 45
    (110633, 9),  // Etc1l0 Assessing the Damage, level 20
    (110636, 6),  // Etc1l3 Revenge on the Reavers, level 45
    (110638, 9),  // Etc1l5 Till Death Do Us Part, level 20
    (110639, 9),  // Etc1l6 Beryl Overboard, level 20
    (110640, 8),  // Etc1l7 Have You Seen My Son, level 30
    (110641, 7),  // Etc1l8 Food for Thought, level 20
    (110642, 7),  // Etc1l9 Seashells by the Seashore, level 20
    (110643, 7),  // Etc2l0 Fishing for Answers, level 25
    (110644, 8),  // Etc2l1 Moonstruck, level 20
    (110646, 7),  // Etc2l3 A Misty Past, level 17
    (110648, 5),  // Etc2l5 Carving a Name, level 47
    (110656, 7),  // Etc1g2 A Well-Balanced Diet, level 25
    (110658, 7),  // Etc1g4 The Penultimate Prank, level 30
    (110660, 6),  // Etc1g6 The Ultimate Prank, level 35
    (110662, 8),  // Etc1g8 Say it with Wolf Tails, level 30
    (110663, 7),  // Etc1g9 Embarrassing Excerpts, level 30
    (110664, 7),  // Etc2g0 A Forbidden Love, level 30
    (110665, 6),  // Etc2g1 Last Respects, level 40
    (110666, 9),  // Etc2g2 Stone Deaf, level 18
    (110667, 7),  // Etc2g3 Hunting the Hunters, level 24
    (110668, 6),  // Etc2g4 To Deskunk A Beer, level 31
    (110669, 9),  // Etc2g5 Losing One's Thread, level 25
    (110675, 6),  // Etc1u0 A Knock in the Night, level 35
    (110677, 6),  // Etc1u2 Dressed to Be Killed, level 45
    (110679, 7),  // Etc1u4 The Customer Comes First, level 30
    (110682, 6),  // Etc1u7 Clasping to Hope, level 34
    (110683, 6),  // Etc1u8 Traumaturgy, level 36
    (110685, 9),  // Etc2u0 The Unheard Horizon, level 20
    (110686, 6),  // Etc2u1 Freedom Isn't Free, level 32
    (110687, 9),  // Etc2u2 Ore for an Ore, level 28
    (110706, 6),  // Etc2i0 Counting Sheep, level 25
    (110707, 6),  // Etc2i1 A Hypocritical Oath, level 25
    (110708, 6),  // Etc2i2 Blood Price, level 45
    (110727, 7),  // Etc3u2 There Might Be Blood, level 21
    (110734, 6),  // Etc3u9 Monster of Maw Most Massive, level 45
    (110736, 7),  // Etc3g2 Disorganized Crime, level 21
    (110745, 7),  // Etc3l2 Shot Through the Heart, level 21
    (110754, 7),  // Wld0u2 Sanguine Studies, level 27
    (110755, 8),  // Wld0u3 Secrets Unearthed, level 17
    (110756, 6),  // Wld0u4 Rustproof, level 28
    (110764, 8),  // Wld0g3 A Bitter Oil to Swallow, level 17
    (110773, 7),  // Wld0l3 Sour Grapes, level 17
    (110774, 5),  // Wld0l4 Sniffing Out a Profit, level 37
    (110811, 6),  // Etc101 Risky Business, level 18
    (110816, 6),  // Sum6m0 A Feast of Fools, level 45
    (110818, 6),  // Etc200 A Light in the Dark, level 45
    (110819, 6),  // Etc201 What Glitters Always Isn't Gold, level 45
    (110840, 7),  // Etc5l2 Mysteries of the Red Moon, level 20
    (110841, 7),  // Etc5l3 Prophecy Inspection, level 20
    (110867, 6),  // Sum6g0 Taming the Tempest, level 45
    (110869, 6),  // Etc304 Living on a Prayer, level 45
    (110870, 6),  // Sum6w0 The Raven, Nevermore, level 45
    (111401, 8),  // Com0l1 The Price of Integrity, level 22
    (111402, 5),  // Com0l2 Testing the Waters, level 22
    (111403, 5),  // Com0l3 Seals for the Whorl, level 22
    (111404, 7),  // Com0l4 Engineering Victory, level 22
    (111405, 7),  // Com0l5 An Officer and a Wise Man, level 25
    (111406, 7),  // Com0l6 Ceruleum Shock, level 25
    (111407, 4),  // Com0l7 Till Sea Swallows All, level 25
    (111410, 8),  // Com5l0 Imperial Devices (Limsa Lominsa), level 25
    (111411, 7),  // Com5l1 Into the Dark (Limsa Lominsa), level 45
    (111416, 8),  // Gcl101 It Kills with Fire (Limsa Lominsa), level 30
    (111417, 7),  // Gcl301 The Cove, level 25
    (111418, 7),  // Gcl302 Saving the Stead Instead, level 25
    (111419, 6),  // Gcl303 It's a Piece of Cake to Bake a Poison Cake, level 40
    (111420, 5),  // Gcl304 Kobold and the Beautiful, level 45
    (111426, 6),  // Gcl305 Oil Crisis, level 50
    (111427, 7),  // Gcl102 Alive, level 40
    (111428, 7),  // Gcl701 The Weakest Link, level 45
    (111429, 6),  // Gcl103 Deus ex Machina, level 45
    (111430, 7),  // Gcl104 In for Garuda Wakening (Limsa Lominsa), level 45
    (111431, 7),  // Gcl105 Don't Hate the Messenger (Limsa Lominsa), level 45
    (111432, 7),  // Gcl106 United We Stand (Limsa Lominsa), level 45
    (111433, 6),  // Gcl107 To Kill a Raven (Limsa Lominsa), level 45
    (111434, 6),  // Gcl702 Patrol, Interrupted, level 50
    (111601, 7),  // Com0g1 Breaking the Seals, level 22
    (111602, 5),  // Com0g2 Why Did It Have to Be Snakes, level 22
    (111603, 5),  // Com0g3 Adder's Nest Egg, level 22
    (111604, 7),  // Com0g4 The Mail Must Get Through, level 22
    (111605, 7),  // Com0g5 Their Finest Hour, level 25
    (111606, 7),  // Com0g6 Appetite for Destruction, level 25
    (111607, 4),  // Com0g7 Serenity, Purity, Sanctity, level 25
    (111610, 8),  // Com5g0 Imperial Devices (Gridania), level 25
    (111611, 7),  // Com5g1 Into the Dark (Gridania), level 45
    (111616, 8),  // Gcg101 It Kills with Fire (Gridania), level 30
    (111617, 7),  // Gcg301 Eternal Recurrence, level 25
    (111618, 7),  // Gcg302 The Pen Is Mightier Than the Spear, level 25
    (111619, 6),  // Gcg303 Woes of the Botanist, level 40
    (111620, 5),  // Gcg304 Gone with the Wind, level 45
    (111626, 6),  // Gcg305 A Taste for Death, level 50
    (111627, 7),  // Gcg102 Two Vans are Better than One, level 40
    (111628, 7),  // Gcg701 You Don't Have the Rite, level 45
    (111629, 6),  // Gcg103 Shadow of the Raven, level 45
    (111630, 7),  // Gcg104 In for Garuda Wakening (Gridania), level 45
    (111631, 7),  // Gcg105 Don't Hate the Messenger (Gridania), level 45
    (111632, 7),  // Gcg106 United We Stand (Gridania), level 45
    (111633, 6),  // Gcg107 To Kill a Raven (Gridania), level 45
    (111634, 6),  // Gcg702 Cure for the Common Pox, level 50
    (111801, 8),  // Com0u1 Career Opportunities, level 22
    (111802, 5),  // Com0u2 Kindling a Flame, level 22
    (111803, 5),  // Com0u3 Burning a Hole in One's Pocket, level 22
    (111804, 8),  // Com0u4 Arms Race, level 22
    (111805, 7),  // Com0u5 Burning Man, level 25
    (111806, 7),  // Com0u6 Know Your Enemy, level 25
    (111807, 4),  // Com0u7 By Fire Reborn, level 25
    (111810, 8),  // Com5u0 Imperial Devices (Ul'dah), level 25
    (111811, 7),  // Com5u1 Into the Dark (Ul'dah), level 45
    (111816, 8),  // Gcu101 It Kills with Fire (Ul'dah), level 30
    (111817, 7),  // Gcu301 Prying Eyes, level 25
    (111818, 7),  // Gcu302 Different Strokes, level 25
    (111819, 6),  // Gcu303 A Weaver and a Mummer, level 40
    (111820, 5),  // Gcu304 When Alchemists Cry, level 45
    (111826, 6),  // Gcu305 Challenge Accepted, level 50
    (111827, 7),  // Gcu102 Like Father, Like Son, level 40
    (111828, 7),  // Gcu701 Gore a Lizard, Hurry, level 45
    (111829, 6),  // Gcu103 Careless Whispers, level 45
    (111830, 7),  // Gcu104 In for Garuda Wakening (Ul'dah), level 45
    (111831, 7),  // Gcu105 Don't Hate the Messenger (Ul'dah), level 45
    (111832, 7),  // Gcu106 United We Stand (Ul'dah), level 45
    (111833, 6),  // Gcu107 To Kill a Raven (Ul'dah), level 45
    (111834, 6),  // Gcu702 Mess with the Goat, Get the Horns, level 50
];

/// The tier of a quest's EXP reward, if it has one.
pub fn tier_for(quest_id: u32) -> Option<u8> {
    QUEST_EXP_TIERS
        .iter()
        .find(|(id, _)| *id == quest_id)
        .map(|(_, tier)| *tier)
}

/// The client's `calcSkillPoint`: `ceil(threshold(level) * (tier / 100))`,
/// in the same order and precision as the client.
pub fn tier_exp(level: u16, tier: u8) -> i32 {
    let level = level.clamp(1, LEVEL_THRESHOLDS.len() as u16) as usize;
    let threshold = LEVEL_THRESHOLDS[level - 1] as f64;
    (threshold * (tier as f64 / 100.0)).ceil() as i32
}

/// What a tier quest pays: its tier at its own level (`minLevel`). 0 for a
/// quest with no tier or no catalog row (logged).
pub fn quest_exp(catalogs: &Catalogs, quest_id: u32) -> i32 {
    let Some(tier) = tier_for(quest_id) else {
        tracing::warn!(quest_id, "QuestExp: not a tier-reward quest (0 EXP)");
        return 0;
    };
    let level = catalogs
        .quests
        .read()
        .ok()
        .and_then(|q| q.get(&quest_id).map(|m| m.min_level));
    match level {
        Some(level) => tier_exp(level, tier),
        None => {
            tracing::warn!(quest_id, "QuestExp: quest not in gamedata_quests (0 EXP)");
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lua::paths::PathResolver;

    /// What the 1.23b offer window shows for each tier quest
    /// (`ceil(threshold(level) * (tier / 100))` at the quest's level),
    /// checked against the window on the rig for Man200, Etc1g4, Gcl305
    /// and Sum6g0.
    const CLIENT_SHOWS: &[(u32, i32)] = &[
        (110013, 6500),
        (110014, 11000),
        (110015, 19000),
        (110016, 26500),
        (110017, 32500),
        (110018, 39000),
        (110019, 46000),
        (110100, 3200),
        (110627, 5340),
        (110633, 1440),
        (110636, 5340),
        (110638, 1440),
        (110639, 1440),
        (110640, 3040),
        (110641, 1120),
        (110642, 1120),
        (110643, 1891),
        (110644, 1280),
        (110646, 841),
        (110648, 4800),
        (110656, 1891),
        (110658, 2661),
        (110660, 3360),
        (110662, 3040),
        (110663, 2661),
        (110664, 2661),
        (110665, 4260),
        (110666, 1170),
        (110667, 1751),
        (110668, 2700),
        (110669, 2430),
        (110675, 3360),
        (110677, 5340),
        (110679, 2661),
        (110682, 3180),
        (110683, 3540),
        (110685, 1440),
        (110686, 2820),
        (110687, 2970),
        (110706, 1620),
        (110707, 1620),
        (110708, 5340),
        (110727, 1401),
        (110734, 5340),
        (110736, 1401),
        (110745, 1401),
        (110754, 2170),
        (110755, 960),
        (110756, 1980),
        (110764, 960),
        (110773, 841),
        (110774, 3100),
        (110811, 780),
        (110816, 5340),
        (110818, 5340),
        (110819, 5340),
        (110840, 1120),
        (110841, 1120),
        (110867, 5340),
        (110869, 5340),
        (110870, 5340),
        (111401, 1760),
        (111402, 1100),
        (111403, 1100),
        (111404, 1541),
        (111405, 1891),
        (111406, 1891),
        (111407, 1080),
        (111410, 2160),
        (111411, 6231),
        (111416, 3040),
        (111417, 1891),
        (111418, 1891),
        (111419, 4260),
        (111420, 4450),
        (111426, 6600),
        (111427, 4971),
        (111428, 6231),
        (111429, 5340),
        (111430, 6231),
        (111431, 6231),
        (111432, 6231),
        (111433, 5340),
        (111434, 6600),
        (111601, 1541),
        (111602, 1100),
        (111603, 1100),
        (111604, 1541),
        (111605, 1891),
        (111606, 1891),
        (111607, 1080),
        (111610, 2160),
        (111611, 6231),
        (111616, 3040),
        (111617, 1891),
        (111618, 1891),
        (111619, 4260),
        (111620, 4450),
        (111626, 6600),
        (111627, 4971),
        (111628, 6231),
        (111629, 5340),
        (111630, 6231),
        (111631, 6231),
        (111632, 6231),
        (111633, 5340),
        (111634, 6600),
        (111801, 1760),
        (111802, 1100),
        (111803, 1100),
        (111804, 1760),
        (111805, 1891),
        (111806, 1891),
        (111807, 1080),
        (111810, 2160),
        (111811, 6231),
        (111816, 3040),
        (111817, 1891),
        (111818, 1891),
        (111819, 4260),
        (111820, 4450),
        (111826, 6600),
        (111827, 4971),
        (111828, 6231),
        (111829, 5340),
        (111830, 6231),
        (111831, 6231),
        (111832, 6231),
        (111833, 5340),
        (111834, 6600),
    ];

    #[test]
    fn matches_the_offer_windows_seen_in_the_client() {
        assert_eq!(tier_exp(18, 50), 6_500); // Man200
        assert_eq!(tier_exp(30, 7), 2_661); // Etc1g4
        assert_eq!(tier_exp(50, 6), 6_600); // Gcl305
        assert_eq!(tier_exp(45, 6), 5_340); // Sum6g0
    }

    #[test]
    fn each_quest_is_listed_once() {
        let mut ids: Vec<u32> = QUEST_EXP_TIERS.iter().map(|(id, _)| *id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), QUEST_EXP_TIERS.len());
        assert_eq!(ids.len(), CLIENT_SHOWS.len());
    }

    fn catalogs_from_db() -> Catalogs {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let quests = rt.block_on(async {
            crate::database::Database::open(common::test_db::fresh_blocking())
                .await
                .expect("db")
                .get_quest_gamedata()
                .await
                .expect("gamedata_quests")
        });
        let catalogs = Catalogs::new();
        catalogs.install_quests(quests);
        catalogs
    }

    /// Every tier quest pays what the window shows, with its level read
    /// from `gamedata_quests`.
    #[test]
    fn every_tier_quest_pays_what_the_client_shows() {
        let catalogs = catalogs_from_db();
        for (id, shows) in CLIENT_SHOWS {
            assert_eq!(quest_exp(&catalogs, *id), *shows, "quest {id}");
        }
        assert_eq!(
            quest_exp(&catalogs, 110_002),
            0,
            "a fixed-EXP quest has no tier"
        );
    }

    /// The script lines of a quest and the `quests/...` files it requires,
    /// comments dropped.
    fn script_lines(root: &std::path::Path, path: &std::path::Path) -> Vec<String> {
        let src = std::fs::read(path).unwrap_or_else(|_| panic!("{}", path.display()));
        let src = String::from_utf8_lossy(&src).into_owned();
        let mut out = Vec::new();
        let mut in_block = false;
        for line in src.lines() {
            if in_block {
                in_block = !line.contains("]]");
                continue;
            }
            let code = line.split("--").next().unwrap_or("");
            if line.trim_start().starts_with("--[[") && !line.contains("]]") {
                in_block = true;
            }
            out.push(code.to_string());
            if let Some(req) = code
                .split("require")
                .nth(1)
                .and_then(|r| r.split('"').nth(1))
                .filter(|r| r.starts_with("quests/"))
            {
                out.extend(script_lines(root, &root.join(format!("{req}.lua"))));
            }
        }
        out
    }

    /// Whether the code after `lines` is inside a `for`, `while` or
    /// `repeat` block: a keyword-level block stack, enough for these
    /// scripts (comments are already dropped).
    fn in_loop(lines: &[String]) -> bool {
        let mut stack: Vec<bool> = Vec::new();
        for line in lines {
            let mut pending_do = false;
            for word in line.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
                match word {
                    "for" | "while" => {
                        stack.push(true);
                        pending_do = true;
                    }
                    "do" if pending_do => pending_do = false,
                    "do" | "function" | "if" => stack.push(false),
                    "repeat" => stack.push(true),
                    "end" | "until" => {
                        stack.pop();
                    }
                    _ => {}
                }
            }
        }
        stack.iter().any(|&is_loop| is_loop)
    }

    #[test]
    fn the_loop_check_sees_open_loops_only() {
        let l = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(in_loop(&l(&["function f()", "for i = 1, 3 do", "x()"])));
        assert!(in_loop(&l(&["while true do", "if a then b() end"])));
        assert!(!in_loop(&l(&[
            "function f()",
            "for k, v in pairs(t) do",
            "end",
            "x()"
        ])));
        assert!(!in_loop(&l(&["function f()", "if a then", "end"])));
    }

    /// Each tier quest's script pays the EXP once: one `AddExp`, of
    /// `QuestExp(...)`, not inside a loop, followed by `CompleteQuest` in
    /// the same function, so it pays when the quest completes and only
    /// then. Repeatable quests (Sum6?) pay once per completion.
    #[test]
    fn every_tier_quest_script_pays_once_at_completion() {
        let root = std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/lua"));
        let paths = PathResolver::new(&root);
        let catalogs = catalogs_from_db();
        let quests = catalogs.quests.read().unwrap();
        for (id, _) in QUEST_EXP_TIERS {
            let class = &quests
                .get(id)
                .unwrap_or_else(|| panic!("quest {id}"))
                .class_name;
            let lines = script_lines(&root, &paths.quest(class));
            let pays: Vec<usize> = lines
                .iter()
                .enumerate()
                .filter(|(_, l)| l.contains("AddExp("))
                .map(|(i, _)| i)
                .collect();
            assert_eq!(pays.len(), 1, "{class}: AddExp calls");
            let at = pays[0];
            assert!(
                lines[at].contains("player:AddExp(QuestExp(quest:GetQuestId()),"),
                "{class}: pays {}",
                lines[at].trim()
            );
            assert!(!in_loop(&lines[..at]), "{class}: AddExp sits in a loop");
            let completes = lines[at..]
                .iter()
                .take_while(|l| !l.contains("function "))
                .any(|l| l.contains("CompleteQuest(quest)"));
            assert!(
                completes,
                "{class}: no CompleteQuest after AddExp in that function"
            );
        }
    }

    /// Com0l2, one of the quests that paid nothing: a yes pays the
    /// window's EXP once with the completion; a no pays nothing.
    #[test]
    fn com0l2_pays_its_exp_when_the_player_joins() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/lua");
        let run = |answer: i64| -> Vec<String> {
            let lua = mlua::Lua::new();
            let catalogs = std::sync::Arc::new(catalogs_from_db());
            crate::lua::globals::install_globals(
                &lua,
                crate::lua::command::CommandQueue::new(),
                catalogs,
            )
            .unwrap();
            lua.load(format!(
                "function require(name) end\n\
                 SEQ_ACCEPT = 65535\n\
                 log = {{}}\n\
                 function callClientFunction() return {answer} end\n\
                 player = {{ charaWork = {{ parameterSave = {{ state_mainSkill = {{ [0] = 8 }} }} }} }}\n\
                 function player:AddExp(exp, class, bonus) table.insert(log, 'exp ' .. exp .. ' ' .. class) end\n\
                 function player:CompleteQuest(q) table.insert(log, 'complete') end\n\
                 function player:AcceptQuest(q) table.insert(log, 'accept') end\n\
                 function player:JoinGC() end\n\
                 function player:AddSeals() end\n\
                 function player:EndEvent() end\n\
                 quest = {{}}\n\
                 function quest:getSequence() return SEQ_ACCEPT end\n\
                 function quest:GetQuestId() return 111402 end\n\
                 npc = {{}}\n\
                 function npc:GetActorClassId() return 1500199 end"
            ))
            .exec()
            .unwrap();
            lua.load(std::fs::read_to_string(format!("{root}/quests/com/com0l2.lua")).unwrap())
                .exec()
                .unwrap();
            lua.load("onTalk(player, quest, npc)").exec().unwrap();
            lua.load("return log").eval::<Vec<String>>().unwrap()
        };
        assert_eq!(run(1), vec!["accept", "exp 1100 8", "complete"]);
        assert_eq!(run(0), Vec::<String>::new());
    }
}
