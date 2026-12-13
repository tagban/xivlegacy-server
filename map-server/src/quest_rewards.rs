//! Guard for the quest reward window (#654).
//!
//! Quest scripts open the reward window with
//! `callClientFunction(player, "delegateEvent", player, quest, "sqrwa",
//! exp, column, row, row, ...)`. The client's `QuestRewardWidget` draws one
//! line per row, read from its own quest reward sheet (16 slots of 13
//! columns per quest). Asking for a slot the quest doesn't use draws
//! "-1 gil" (#650), and asking for more rows than the window holds crashes
//! the client (`c000000d`, #654). No quest in 1.23b uses more than five
//! slots.
//!
//! The sheet is read at run time from the operator's own 1.23b install
//! (`data/01/03/05/62.DAT` = (first id, count) header, `61.DAT` = one
//! 832-byte row per quest; nothing from the client is stored in the repo).
//! A slot is in use when its first column is 100. Without an install the
//! guard still drops rows outside 1..=16 and caps the count.

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

use crate::lua::command::LuaCommandArg;

/// Reward slots per quest in the client's sheet.
pub const SLOTS: i64 = 16;
/// The most rows the window is ever asked for (the most any 1.23b quest
/// uses); more crashed the client in testing.
pub const MAX_ROWS: usize = 5;
const SLOT_COLUMNS: usize = 13;
const ROW_BYTES: usize = SLOT_COLUMNS * SLOTS as usize * 4;
const SLOT_IN_USE: i32 = 100;

/// Used reward slots per quest id, as a bit mask (bit 0 = slot 1).
#[derive(Debug, Default)]
pub struct RewardSheet {
    used: HashMap<u32, u16>,
}

impl RewardSheet {
    /// Parse the header (u32 pairs of first id, count) and the rows.
    pub fn parse(header: &[u8], rows: &[u8]) -> Option<Self> {
        if header.len() % 8 != 0 {
            return None;
        }
        let words: Vec<u32> = header
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        let ids: Vec<u32> = words
            .chunks_exact(2)
            .flat_map(|p| p[0]..p[0].saturating_add(p[1]))
            .collect();
        if ids.is_empty() || rows.len() != ids.len() * ROW_BYTES {
            return None;
        }
        let mut used = HashMap::with_capacity(ids.len());
        for (i, id) in ids.into_iter().enumerate() {
            let row = &rows[i * ROW_BYTES..(i + 1) * ROW_BYTES];
            let mut mask = 0u16;
            for slot in 0..SLOTS as usize {
                let o = slot * SLOT_COLUMNS * 4;
                let first = i32::from_le_bytes([row[o], row[o + 1], row[o + 2], row[o + 3]]);
                if first == SLOT_IN_USE {
                    mask |= 1 << slot;
                }
            }
            used.insert(id, mask);
        }
        Some(Self { used })
    }

    fn load(data: &Path) -> Option<Self> {
        let dir = data.join("01").join("03").join("05");
        let header = std::fs::read(dir.join("62.DAT")).ok()?;
        let rows = std::fs::read(dir.join("61.DAT")).ok()?;
        Self::parse(&header, &rows)
    }

    /// `Some(mask)` for a quest the sheet has, `None` otherwise.
    pub fn used_slots(&self, quest_id: u32) -> Option<u16> {
        self.used.get(&quest_id).copied()
    }
}

fn sheet() -> Option<&'static RewardSheet> {
    static S: OnceLock<Option<RewardSheet>> = OnceLock::new();
    S.get_or_init(|| {
        let dir = std::env::var_os("XIVLEGACY_CLIENT_DIR").or_else(|| std::env::var_os("XIV_CLIENT"))?;
        let data = Path::new(&dir).join("data");
        let sheet = RewardSheet::load(&data);
        match &sheet {
            Some(s) => tracing::info!(quests = s.used.len(), "quest rewards: reward sheet from the client install"),
            None => tracing::warn!(path = %data.display(), "quest rewards: no reward sheet; only range-checking reward rows"),
        }
        sheet
    })
    .as_ref()
}

/// Rows to keep for `quest_id`, and the rows dropped. With a sheet: slots
/// the quest uses (none if the quest isn't in it); without: 1..=16. At most
/// `MAX_ROWS` either way.
pub fn keep_rows(sheet: Option<&RewardSheet>, quest_id: u32, rows: &[i64]) -> (Vec<i64>, Vec<i64>) {
    let mask = sheet.map(|s| s.used_slots(quest_id).unwrap_or(0));
    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    for &r in rows {
        let ok = (1..=SLOTS).contains(&r)
            && mask.map_or(true, |m| m & (1 << (r - 1)) != 0)
            && kept.len() < MAX_ROWS
            && !kept.contains(&r);
        if ok {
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
    guard_with(sheet(), function_name, args);
}

pub fn guard_with(sheet: Option<&RewardSheet>, function_name: &str, args: &mut Vec<LuaCommandArg>) {
    if function_name != "delegateEvent"
        || !matches!(args.get(2), Some(LuaCommandArg::String(s)) if s == "sqrwa")
        || args.len() <= 5
    {
        return;
    }
    let quest_id = match args.get(1) {
        Some(LuaCommandArg::ActorId(id)) if id & 0xFFF0_0000 == 0xA0F0_0000 => id & 0x000F_FFFF,
        _ => return,
    };
    let rows: Vec<i64> = args[5..].iter().map(|a| as_int(a).unwrap_or(-1)).collect();
    let (kept, dropped) = keep_rows(sheet, quest_id, &rows);
    if dropped.is_empty() {
        return;
    }
    tracing::warn!(
        quest = quest_id,
        asked = ?rows,
        kept = ?kept,
        dropped = ?dropped,
        "reward window: dropped rows the quest doesn't use (#654)",
    );
    args.truncate(5);
    args.extend(kept.into_iter().map(LuaCommandArg::Int));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sheet_with(rows: &[(u32, &[usize])]) -> RewardSheet {
        let mut header = Vec::new();
        let mut data = Vec::new();
        for (id, used) in rows {
            header.extend_from_slice(&id.to_le_bytes());
            header.extend_from_slice(&1u32.to_le_bytes());
            let mut row = vec![0u8; ROW_BYTES];
            for slot in 0..SLOTS as usize {
                let first: i32 = if used.contains(&(slot + 1)) {
                    SLOT_IN_USE
                } else {
                    301
                };
                row[slot * SLOT_COLUMNS * 4..][..4].copy_from_slice(&first.to_le_bytes());
            }
            data.extend(row);
        }
        RewardSheet::parse(&header, &data).expect("sheet")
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
    fn unused_slots_are_dropped() {
        // Gc?701: only slot 1 (the experience) is in use.
        let s = sheet_with(&[(111828, &[1]), (111834, &[1, 5])]);
        let mut a = call(111828, &[1, 5]);
        guard_with(Some(&s), "delegateEvent", &mut a);
        assert_eq!(rows_of(&a), vec![1]);
        let mut a = call(111834, &[1, 5]);
        guard_with(Some(&s), "delegateEvent", &mut a);
        assert_eq!(rows_of(&a), vec![1, 5]);
    }

    #[test]
    fn rows_past_the_sheet_and_the_window_are_dropped() {
        let s = sheet_with(&[(110001, &[1, 2, 3, 4, 5, 6, 7])]);
        let mut a = call(110001, &[1, 2, 3, 4, 5, 6, 7, 17, 0]);
        guard_with(Some(&s), "delegateEvent", &mut a);
        assert_eq!(rows_of(&a), vec![1, 2, 3, 4, 5]);
        // No install: range and count only.
        let mut a = call(110001, &[1, 2, 3, 4, 5, 6, 7, 8]);
        guard_with(None, "delegateEvent", &mut a);
        assert_eq!(rows_of(&a), vec![1, 2, 3, 4, 5]);
        let mut a = call(110001, &[0, 17, 2]);
        guard_with(None, "delegateEvent", &mut a);
        assert_eq!(rows_of(&a), vec![2]);
    }

    #[test]
    fn quests_missing_from_the_sheet_get_no_rows() {
        let s = sheet_with(&[(110001, &[1])]);
        let mut a = call(119999, &[1, 2]);
        guard_with(Some(&s), "delegateEvent", &mut a);
        assert!(rows_of(&a).is_empty());
        assert_eq!(a.len(), 5);
    }

    #[test]
    fn other_calls_are_untouched() {
        let s = sheet_with(&[(110001, &[1])]);
        let mut a = call(110001, &[1, 9]);
        a[2] = LuaCommandArg::String("processEvent010".into());
        let before = format!("{a:?}");
        guard_with(Some(&s), "delegateEvent", &mut a);
        assert_eq!(format!("{a:?}"), before);
        let mut a = call(110001, &[1, 9]);
        let before = format!("{a:?}");
        guard_with(Some(&s), "eventTalkJoined", &mut a);
        assert_eq!(format!("{a:?}"), before);
    }
}
