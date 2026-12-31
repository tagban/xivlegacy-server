//! Actions menu rules: setting, moving and removing actions on the
//! 30-slot action bar (`EquipAbilityCommand`, #893).
//!
//! The client sends `(slot, command_id)`: `slot` is 1-based on the bar,
//! or 0 for "the first empty slot"; `command_id` 0 means "remove what is
//! in `slot`". This module decides what to do; the processor applies it.
//!
//! **Additional actions** are actions from a class or job the player is
//! not on. Their count and cap show in the menu as "Additional Actions
//! n/m" (`charaWork.parameterTemp.otherClassAbilityCount[0/1]`). The cap
//! follows the patch 1.20 class reform: a class may set 1 at level 1,
//! 2 at level 10 and one more every 5 levels, up to 10 at level 50; a job
//! gets one per 10 levels, up to 5.

use crate::gamedata::HotbarEntry;

/// Slots on the action bar.
pub const BAR_SLOTS: u16 = 30;

/// "That action is already set to an action slot."
pub const TEXT_ALREADY_SET: u16 = 30719;
/// "You cannot set any more actions."
pub const TEXT_NO_MORE: u16 = 30720;
/// "You have not yet acquired that action."
pub const TEXT_NOT_ACQUIRED: u16 = 30742;
/// "Actions of your current class or job cannot be removed."
pub const TEXT_CANT_REMOVE_OWN: u16 = 30745;

/// What the bar needs to know about one action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActionInfo {
    /// `server_battle_commands.classJob`: a class id, or a job id for
    /// job-only actions.
    pub job: u8,
    pub level: u8,
}

/// Who is setting the action.
#[derive(Debug, Clone, Copy)]
pub struct BarOwner<'a> {
    /// Current class (the job's class while on a job).
    pub class: u8,
    /// Current job, 0 when on a class.
    pub job: u8,
    /// `battle_save.skill_level`, indexed by class id.
    pub skill_levels: &'a [i16],
}

impl BarOwner<'_> {
    fn level_of(&self, class: u8) -> i16 {
        self.skill_levels.get(class as usize).copied().unwrap_or(0)
    }

    /// The level the cap is read from: the class's level (a job's level
    /// is its class's level).
    pub fn level(&self) -> i16 {
        self.level_of(self.class)
    }

    /// True when `action` belongs to the class or job the player is on.
    pub fn owns(&self, action: ActionInfo) -> bool {
        action.job == self.class || (self.job != 0 && action.job == self.job)
    }

    /// True when the player has learned `action`: its class has reached
    /// the action's level. A job's own actions need that job to be the
    /// current one.
    pub fn has_learned(&self, action: ActionInfo) -> bool {
        let class = match crate::runtime::class_level::class_of_job(action.job) {
            Some(class) => {
                if action.job != self.job {
                    return false;
                }
                class
            }
            None => action.job,
        };
        self.level_of(class) >= i16::from(action.level)
    }
}

/// How many additional actions a player may set.
pub fn other_class_cap(level: i16, on_job: bool) -> u8 {
    let level = level.clamp(1, 50);
    if on_job {
        (level / 10).clamp(1, 5) as u8
    } else if level < 10 {
        1
    } else {
        (2 + (level - 10) / 5).min(10) as u8
    }
}

/// How many additional actions are on `bar` now.
pub fn other_class_count(
    bar: &[HotbarEntry],
    owner: &BarOwner<'_>,
    lookup: impl Fn(u16) -> Option<ActionInfo>,
) -> u8 {
    bar.iter()
        .filter(|e| e.command_id & 0xFFFF != 0 && e.hotbar_slot < BAR_SLOTS)
        .filter_map(|e| lookup((e.command_id & 0xFFFF) as u16))
        .filter(|a| !owner.owns(*a))
        .count()
        .min(u8::MAX as usize) as u8
}

/// What a menu request turns into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarChange {
    /// Put `command` in 0-based `slot` (replacing what was there).
    Set { slot: u16, command: u16 },
    /// Swap two 0-based slots (moving an action that is already set).
    Swap { from: u16, to: u16 },
    /// Empty 0-based `slot`.
    Remove { slot: u16 },
    /// Refuse with this message.
    Refuse(u16),
    /// Nothing to do (a stale request, an empty slot).
    Nothing,
}

fn command_at(bar: &[HotbarEntry], slot: u16) -> Option<u16> {
    bar.iter()
        .find(|e| e.hotbar_slot == slot && e.command_id & 0xFFFF != 0)
        .map(|e| (e.command_id & 0xFFFF) as u16)
}

fn slot_of(bar: &[HotbarEntry], command: u16) -> Option<u16> {
    bar.iter()
        .filter(|e| e.hotbar_slot < BAR_SLOTS)
        .find(|e| (e.command_id & 0xFFFF) as u16 == command)
        .map(|e| e.hotbar_slot)
}

fn first_empty(bar: &[HotbarEntry]) -> Option<u16> {
    (0..BAR_SLOTS).find(|s| command_at(bar, *s).is_none())
}

/// Decide what `(slot, command_id)` from the Actions menu does to `bar`.
pub fn plan(
    slot: u16,
    command_id: u32,
    bar: &[HotbarEntry],
    owner: &BarOwner<'_>,
    lookup: impl Fn(u16) -> Option<ActionInfo>,
) -> BarChange {
    let command = (command_id & 0xFFFF) as u16;
    if command == 0 {
        // Remove what is in `slot`.
        let Some(target) = slot.checked_sub(1).filter(|s| *s < BAR_SLOTS) else {
            return BarChange::Nothing;
        };
        let Some(current) = command_at(bar, target) else {
            return BarChange::Nothing;
        };
        return match lookup(current) {
            Some(action) if owner.owns(action) => BarChange::Refuse(TEXT_CANT_REMOVE_OWN),
            _ => BarChange::Remove { slot: target },
        };
    }

    let Some(action) = lookup(command) else {
        return BarChange::Refuse(TEXT_NOT_ACQUIRED);
    };
    if !owner.has_learned(action) {
        return BarChange::Refuse(TEXT_NOT_ACQUIRED);
    }
    let already = slot_of(bar, command);
    let target = if slot == 0 {
        if already.is_some() {
            return BarChange::Refuse(TEXT_ALREADY_SET);
        }
        match first_empty(bar) {
            Some(s) => s,
            None => return BarChange::Refuse(TEXT_NO_MORE),
        }
    } else {
        match slot.checked_sub(1).filter(|s| *s < BAR_SLOTS) {
            Some(s) => s,
            None => return BarChange::Nothing,
        }
    };
    if let Some(from) = already {
        // A move keeps the same actions on the bar, so the cap can't bite.
        return if from == target {
            BarChange::Nothing
        } else {
            BarChange::Swap { from, to: target }
        };
    }
    if !owner.owns(action) {
        let count = other_class_count(bar, owner, &lookup);
        // The action this replaces, if it was an additional one, frees
        // its place.
        let freed = command_at(bar, target)
            .and_then(&lookup)
            .is_some_and(|a| !owner.owns(a));
        let after = count - u8::from(freed) + 1;
        if after > other_class_cap(owner.level(), owner.job != 0) {
            return BarChange::Refuse(TEXT_NO_MORE);
        }
    }
    BarChange::Set {
        slot: target,
        command,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GLA: u8 = 3;
    const PUG: u8 = 2;
    const CNJ: u8 = 23;
    const PLD: u8 = 16;
    const MNK: u8 = 15;

    fn lookup(id: u16) -> Option<ActionInfo> {
        match id {
            27150 => Some(ActionInfo { job: GLA, level: 1 }), // fast blade
            27152 => Some(ActionInfo {
                job: GLA,
                level: 10,
            }),
            27153 => Some(ActionInfo {
                job: GLA,
                level: 50,
            }),
            27146 => Some(ActionInfo {
                job: PLD,
                level: 30,
            }), // cover
            27110 => Some(ActionInfo { job: PUG, level: 1 }),
            27111 => Some(ActionInfo { job: PUG, level: 2 }),
            27112 => Some(ActionInfo { job: PUG, level: 4 }),
            27106 => Some(ActionInfo {
                job: MNK,
                level: 50,
            }),
            27346 => Some(ActionInfo { job: CNJ, level: 1 }),
            27353 => Some(ActionInfo { job: CNJ, level: 2 }),
            27351 => Some(ActionInfo { job: CNJ, level: 4 }),
            _ => None,
        }
    }

    fn levels(pairs: &[(u8, i16)]) -> Vec<i16> {
        let mut v = vec![0i16; 42];
        for (c, l) in pairs {
            v[*c as usize] = *l;
        }
        v
    }

    fn bar(entries: &[(u16, u32)]) -> Vec<HotbarEntry> {
        entries
            .iter()
            .map(|(slot, cmd)| HotbarEntry {
                hotbar_slot: *slot,
                command_id: *cmd,
                recast_time: 0,
            })
            .collect()
    }

    #[test]
    fn caps_follow_the_class_reform_table() {
        assert_eq!(other_class_cap(1, false), 1);
        assert_eq!(other_class_cap(9, false), 1);
        assert_eq!(other_class_cap(10, false), 2);
        assert_eq!(other_class_cap(14, false), 2);
        assert_eq!(other_class_cap(15, false), 3);
        assert_eq!(other_class_cap(30, false), 6);
        assert_eq!(other_class_cap(50, false), 10);
        assert_eq!(other_class_cap(30, true), 3);
        assert_eq!(other_class_cap(50, true), 5);
    }

    #[test]
    fn setting_an_own_action_into_the_first_empty_slot() {
        let lv = levels(&[(GLA, 30)]);
        let o = BarOwner {
            class: GLA,
            job: 0,
            skill_levels: &lv,
        };
        let b = bar(&[(0, 27150)]);
        assert_eq!(
            plan(0, 27152, &b, &o, lookup),
            BarChange::Set {
                slot: 1,
                command: 27152
            }
        );
        assert_eq!(
            plan(5, 0xA0F0_0000 | 27152, &b, &o, lookup),
            BarChange::Set {
                slot: 4,
                command: 27152
            }
        );
    }

    #[test]
    fn unlearned_and_unknown_actions_are_refused() {
        let lv = levels(&[(GLA, 30), (PUG, 1)]);
        let o = BarOwner {
            class: GLA,
            job: 0,
            skill_levels: &lv,
        };
        assert_eq!(
            plan(1, 27153, &[], &o, lookup),
            BarChange::Refuse(TEXT_NOT_ACQUIRED)
        );
        assert_eq!(
            plan(1, 27111, &[], &o, lookup),
            BarChange::Refuse(TEXT_NOT_ACQUIRED)
        );
        // A job's actions need that job.
        let lv = levels(&[(GLA, 50)]);
        let o = BarOwner {
            class: GLA,
            job: 0,
            skill_levels: &lv,
        };
        assert_eq!(
            plan(1, 27146, &[], &o, lookup),
            BarChange::Refuse(TEXT_NOT_ACQUIRED)
        );
        let o = BarOwner {
            class: GLA,
            job: PLD,
            skill_levels: &lv,
        };
        assert_eq!(
            plan(1, 27146, &[], &o, lookup),
            BarChange::Set {
                slot: 0,
                command: 27146
            }
        );
        assert_eq!(
            plan(1, 9999, &[], &o, lookup),
            BarChange::Refuse(TEXT_NOT_ACQUIRED)
        );
    }

    #[test]
    fn an_action_already_set_moves_instead_of_doubling() {
        let lv = levels(&[(GLA, 30)]);
        let o = BarOwner {
            class: GLA,
            job: 0,
            skill_levels: &lv,
        };
        let b = bar(&[(0, 27150), (1, 27152)]);
        assert_eq!(
            plan(0, 27150, &b, &o, lookup),
            BarChange::Refuse(TEXT_ALREADY_SET)
        );
        assert_eq!(
            plan(8, 27150, &b, &o, lookup),
            BarChange::Swap { from: 0, to: 7 }
        );
        assert_eq!(plan(1, 27150, &b, &o, lookup), BarChange::Nothing);
    }

    #[test]
    fn additional_actions_stop_at_the_cap() {
        // GLA 9: one additional action.
        let lv = levels(&[(GLA, 9), (PUG, 10), (CNJ, 10)]);
        let o = BarOwner {
            class: GLA,
            job: 0,
            skill_levels: &lv,
        };
        let b = bar(&[(0, 27150)]);
        assert_eq!(
            plan(2, 27110, &b, &o, lookup),
            BarChange::Set {
                slot: 1,
                command: 27110
            }
        );
        let b = bar(&[(0, 27150), (1, 27110)]);
        assert_eq!(other_class_count(&b, &o, lookup), 1);
        assert_eq!(
            plan(3, 27346, &b, &o, lookup),
            BarChange::Refuse(TEXT_NO_MORE)
        );
        // Replacing the one additional action with another is fine.
        assert_eq!(
            plan(2, 27346, &b, &o, lookup),
            BarChange::Set {
                slot: 1,
                command: 27346
            }
        );
        // Moving it is fine too.
        assert_eq!(
            plan(6, 27110, &b, &o, lookup),
            BarChange::Swap { from: 1, to: 5 }
        );
        // An own action above the class level is still refused.
        assert_eq!(
            plan(3, 27150 + 2, &b, &o, lookup),
            BarChange::Refuse(TEXT_NOT_ACQUIRED)
        );
    }

    #[test]
    fn on_a_job_the_class_and_job_actions_are_own() {
        let lv = levels(&[(PUG, 50), (GLA, 30)]);
        let o = BarOwner {
            class: PUG,
            job: MNK,
            skill_levels: &lv,
        };
        let b = bar(&[(0, 27110), (1, 27106), (2, 27150)]);
        assert_eq!(other_class_count(&b, &o, lookup), 1);
        assert_eq!(
            plan(1, 0, &b, &o, lookup),
            BarChange::Refuse(TEXT_CANT_REMOVE_OWN)
        );
        assert_eq!(
            plan(2, 0, &b, &o, lookup),
            BarChange::Refuse(TEXT_CANT_REMOVE_OWN)
        );
        assert_eq!(plan(3, 0, &b, &o, lookup), BarChange::Remove { slot: 2 });
    }

    #[test]
    fn removing_an_empty_or_out_of_range_slot_does_nothing() {
        let lv = levels(&[(GLA, 30)]);
        let o = BarOwner {
            class: GLA,
            job: 0,
            skill_levels: &lv,
        };
        let b = bar(&[(0, 27150)]);
        assert_eq!(plan(2, 0, &b, &o, lookup), BarChange::Nothing);
        assert_eq!(plan(0, 0, &b, &o, lookup), BarChange::Nothing);
        assert_eq!(plan(31, 0, &b, &o, lookup), BarChange::Nothing);
        assert_eq!(plan(31, 27150, &b, &o, lookup), BarChange::Nothing);
    }

    #[test]
    fn a_full_bar_refuses_the_first_empty_slot_request() {
        let lv = levels(&[(GLA, 30)]);
        let o = BarOwner {
            class: GLA,
            job: 0,
            skill_levels: &lv,
        };
        let b: Vec<_> = (0..BAR_SLOTS)
            .map(|s| HotbarEntry {
                hotbar_slot: s,
                command_id: 27150 + 100 + u32::from(s),
                recast_time: 0,
            })
            .collect();
        assert_eq!(
            plan(0, 27150, &b, &o, lookup),
            BarChange::Refuse(TEXT_NO_MORE)
        );
    }
}
