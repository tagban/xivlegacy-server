//! Guard for the quest reward window (#654).
//!
//! Quest scripts open the reward window with
//! `callClientFunction(player, "delegateEvent", player, quest, "sqrwa",
//! exp, column, row, row, ...)`. The client's `QuestRewardWidget` draws one
//! line per row from its own quest reward sheet, which has 16 slots per
//! quest. Asking for more rows than the window holds crashed the client
//! (`c000000d`, #654): rows 1-5 drew, rows 1-8 crashed. No shipped script
//! asks for more than five.
//!
//! The guard keeps rows in 1..=16, drops repeats, keeps at most five, and
//! logs a warning for anything it drops.
//!
//! A slot the sheet leaves empty draws as "-1 gil" (#664). The guild 200,
//! 300 and 306 quests, Exc/Pgl 300/306 and Spl0i2 have no filled slots at
//! all (`NO_REWARD_ROWS`), and the 1.23b client keeps their rewards nowhere
//! else, so their scripts open no reward window. Spl0i3 and Spl0i4 fill
//! only slots 9-10 and 9 (their items), so they ask for those.

use crate::lua::command::LuaCommandArg;

/// Reward slots per quest in the client's sheet.
pub const SLOTS: i64 = 16;
/// The most rows the window is asked for (the most any shipped script
/// uses); more crashed the client in testing.
pub const MAX_ROWS: usize = 5;

/// Quests whose row in the client's reward sheet fills none of its 16
/// slots (every slot is the empty pattern, which draws "-1 gil"). Their
/// scripts must not open the reward window (#664). Read from the 1.23b
/// client's sheet (data/01/03/05); only the ids are kept here.
pub const NO_REWARD_ROWS: &[u32] = &[
    110061, 110062, 110080, 110081, 110082, 110101, 110102, 110160, 110161, 110162, 110180, 110181,
    110182, 110240, 110241, 110242, 110260, 110261, 110262, 110300, 110301, 110302, 110320, 110321,
    110322, 110360, 110361, 110362, 110380, 110381, 110382, 110400, 110401, 110402, 110420, 110421,
    110422, 110440, 110441, 110442, 110460, 110461, 110462, 110480, 110481, 110482, 110500, 110501,
    110502, 110800,
];

/// Rows to keep, and the rows dropped.
pub fn keep_rows(rows: &[i64]) -> (Vec<i64>, Vec<i64>) {
    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    for &r in rows {
        if (1..=SLOTS).contains(&r) && kept.len() < MAX_ROWS && !kept.contains(&r) {
            kept.push(r);
        } else {
            dropped.push(r);
        }
    }
    (kept, dropped)
}

fn as_int(a: &LuaCommandArg) -> Option<i64> {
    match a {
        LuaCommandArg::Int(v) => Some(*v),
        LuaCommandArg::UInt(v) => i64::try_from(*v).ok(),
        LuaCommandArg::Float(v) if v.fract() == 0.0 => Some(*v as i64),
        _ => None,
    }
}

/// Filter the rows of a `delegateEvent(player, quest, "sqrwa", exp,
/// column, rows...)` call in place. Other calls are left alone.
pub fn guard_reward_window(function_name: &str, args: &mut Vec<LuaCommandArg>) {
    if function_name != "delegateEvent"
        || !matches!(args.get(2), Some(LuaCommandArg::String(s)) if s == "sqrwa")
        || args.len() <= 5
    {
        return;
    }
    let quest_id = match args.get(1) {
        Some(LuaCommandArg::ActorId(id)) => id & 0x000F_FFFF,
        _ => 0,
    };
    let rows: Vec<i64> = args[5..].iter().map(|a| as_int(a).unwrap_or(-1)).collect();
    let (kept, dropped) = keep_rows(&rows);
    if dropped.is_empty() {
        return;
    }
    tracing::warn!(
        quest = quest_id,
        asked = ?rows,
        kept = ?kept,
        dropped = ?dropped,
        "reward window: dropped rows out of range or past the window's {MAX_ROWS} (#654)",
    );
    args.truncate(5);
    args.extend(kept.into_iter().map(LuaCommandArg::Int));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every `.lua` file under `dir`.
    fn lua_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                lua_files(&p, out);
            } else if p.extension().is_some_and(|x| x == "lua") {
                out.push(p);
            }
        }
    }

    /// No shipped quest opens the reward window when the client has no
    /// reward rows for it: the window would draw "-1 gil" (#664).
    #[test]
    fn quests_without_reward_rows_open_no_window() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/lua/quests");
        let mut files = Vec::new();
        lua_files(&root, &mut files);
        let mut seen = Vec::new();
        for f in files {
            let src = std::fs::read_to_string(&f).unwrap();
            let Some(id) = src
                .lines()
                .find_map(|l| l.trim().strip_prefix("Id:"))
                .and_then(|v| v.trim().parse::<u32>().ok())
            else {
                continue;
            };
            if NO_REWARD_ROWS.contains(&id) {
                seen.push(id);
                assert!(
                    !src.contains("\"sqrwa\""),
                    "{} (quest {id}) opens the reward window, but the client has no reward rows for it",
                    f.display()
                );
            }
        }
        seen.sort_unstable();
        assert_eq!(seen, NO_REWARD_ROWS, "every listed quest has a script");
    }

    fn call(quest: u32, rows: &[i64]) -> Vec<LuaCommandArg> {
        let mut a = vec![
            LuaCommandArg::ActorId(2),
            LuaCommandArg::ActorId(0xA0F0_0000 | quest),
            LuaCommandArg::String("sqrwa".into()),
            LuaCommandArg::Int(4400),
            LuaCommandArg::Int(1),
        ];
        a.extend(rows.iter().map(|r| LuaCommandArg::Int(*r)));
        a
    }

    fn rows_of(args: &[LuaCommandArg]) -> Vec<i64> {
        args[5..].iter().map(|a| as_int(a).unwrap()).collect()
    }

    #[test]
    fn ordinary_calls_keep_their_rows() {
        // Shipped shapes: [1, 2] (Man*), [9, 10] (Spl0i3), [1, 5] (Gc?702).
        for rows in [&[1, 2][..], &[1], &[1, 5], &[1, 2, 3, 4, 5]] {
            let mut a = call(110080, rows);
            guard_reward_window("delegateEvent", &mut a);
            assert_eq!(rows_of(&a), rows.to_vec());
        }
    }

    #[test]
    fn rows_past_the_window_are_dropped() {
        // The #654 probe: rows 1-8 crashed the client.
        let mut a = call(111828, &[1, 2, 3, 4, 5, 6, 7, 8]);
        guard_reward_window("delegateEvent", &mut a);
        assert_eq!(rows_of(&a), vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn out_of_range_and_repeated_rows_are_dropped() {
        let mut a = call(110001, &[0, 17, 2, 2, -1, 3]);
        guard_reward_window("delegateEvent", &mut a);
        assert_eq!(rows_of(&a), vec![2, 3]);
        let mut a = call(110001, &[1]);
        a.push(LuaCommandArg::String("x".into()));
        guard_reward_window("delegateEvent", &mut a);
        assert_eq!(rows_of(&a), vec![1]);
    }

    #[test]
    fn other_calls_are_untouched() {
        let mut a = call(110001, &[1, 9, 9, 9, 9, 9, 9]);
        a[2] = LuaCommandArg::String("processEvent010".into());
        let before = format!("{a:?}");
        guard_reward_window("delegateEvent", &mut a);
        assert_eq!(format!("{a:?}"), before);
        let mut a = call(110001, &[0, 99]);
        let before = format!("{a:?}");
        guard_reward_window("eventTalkJoined", &mut a);
        assert_eq!(format!("{a:?}"), before);
    }
}
