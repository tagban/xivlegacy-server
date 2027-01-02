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

/// True when `command` is in one of `bar`'s slots.
pub fn is_on_bar(bar: &[HotbarEntry], command: u16) -> bool {
    slot_of(bar, command).is_some()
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

/// `(job, job action, the job quest that teaches it)`. Each job quest's
/// client script shows `showGetJobAbilityWidget(<command>)` for exactly
/// one job action; these are those calls. The Actions menu can't set a
/// job's own actions (its Job Actions row has no button event), so the
/// server puts them on the job's bar (#923).
pub const JOB_ACTION_QUESTS: &[(u8, u16, u32)] = &[
    // Monk: Mnk0j1-4, Mnk0j6
    (15, 27108, 111221), // shoulder tackle
    (15, 27107, 111222), // spinning heel
    (15, 27109, 111223), // fists of wind
    (15, 27118, 111224), // dragon kick
    (15, 27106, 111226), // hundred fists
    // Paladin: Pld0j1-3, Pld0j5-6
    (16, 27146, 111281), // cover
    (16, 27147, 111282), // divine veil
    (16, 27149, 111283), // holy succor
    (16, 27159, 111285), // spirits within
    (16, 27148, 111286), // hallowed ground
    // Warrior: War0j1-3, War0j5-6
    (17, 27186, 111201), // vengeance
    (17, 27187, 111202), // antagonize
    (17, 27188, 111203), // collusion
    (17, 27192, 111205), // steel cyclone
    (17, 27189, 111206), // mighty strikes
    // Bard: Brd0j1-4, Brd0j6
    (18, 27237, 111301), // ballad of magi
    (18, 27239, 111302), // minuet of rigor
    (18, 27238, 111303), // paeon of war
    (18, 27232, 111304), // rain of death
    (18, 27227, 111306), // battle voice
    // Dragoon: Drg0j1-3, Drg0j5-6
    (19, 27266, 111321), // jump
    (19, 27272, 111322), // disembowel
    (19, 27267, 111323), // elusive jump
    (19, 27277, 111325), // ring of talons
    (19, 27268, 111326), // dragonfire dive
    // Black Mage: Blm0j1-4, Blm0j6
    (26, 27305, 111261), // convert
    (26, 27319, 111262), // freeze
    (26, 27318, 111263), // flare
    (26, 27317, 111264), // sleepga
    (26, 27316, 111266), // burst
    // White Mage: Whm0j1-4, Whm0j6
    (27, 27344, 111241), // presence of mind
    (27, 27358, 111242), // regen
    (27, 27357, 111243), // esuna
    (27, 27359, 111244), // holy
    (27, 27345, 111246), // benediction
];

/// The job actions of `job` whose teaching quest is complete, in the
/// order the quests teach them.
pub fn learned_job_actions(job: u8, completed: impl Fn(u32) -> bool) -> Vec<u16> {
    JOB_ACTION_QUESTS
        .iter()
        .filter(|(j, _, quest)| *j == job && completed(*quest))
        .map(|(_, command, _)| *command)
        .collect()
}

/// True when completing `quest` teaches a job action.
pub fn teaches_job_action(quest: u32) -> bool {
    JOB_ACTION_QUESTS.iter().any(|(_, _, q)| *q == quest)
}

/// Where each of `commands` not yet on `bar` goes: the bar's empty
/// slots, lowest first. Actions that don't fit on a full bar are left
/// out.
pub fn place_missing(bar: &[HotbarEntry], commands: &[u16]) -> Vec<(u16, u16)> {
    let mut taken: Vec<u16> = (0..BAR_SLOTS)
        .filter(|s| command_at(bar, *s).is_some())
        .collect();
    let mut placed = Vec::new();
    for &command in commands {
        if slot_of(bar, command).is_some() {
            continue;
        }
        let Some(slot) = (0..BAR_SLOTS).find(|s| !taken.contains(s)) else {
            break;
        };
        taken.push(slot);
        placed.push((slot, command));
    }
    placed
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

    #[test]
    fn every_job_has_five_job_actions_each_taught_by_its_own_quest() {
        for job in [15u8, 16, 17, 18, 19, 26, 27] {
            let rows: Vec<_> = JOB_ACTION_QUESTS.iter().filter(|r| r.0 == job).collect();
            assert_eq!(rows.len(), 5, "job {job}");
        }
        let mut quests: Vec<u32> = JOB_ACTION_QUESTS.iter().map(|r| r.2).collect();
        let mut commands: Vec<u16> = JOB_ACTION_QUESTS.iter().map(|r| r.1).collect();
        quests.sort_unstable();
        quests.dedup();
        commands.sort_unstable();
        commands.dedup();
        assert_eq!(quests.len(), JOB_ACTION_QUESTS.len());
        assert_eq!(commands.len(), JOB_ACTION_QUESTS.len());
    }

    #[test]
    fn only_completed_quests_teach_their_job_action() {
        assert!(learned_job_actions(MNK, |_| false).is_empty());
        assert_eq!(learned_job_actions(MNK, |q| q == 111221), vec![27108]);
        // Another job's quests teach nothing here.
        assert!(learned_job_actions(PLD, |q| q == 111221).is_empty());
        assert_eq!(
            learned_job_actions(MNK, |q| q == 111221 || q == 111226),
            vec![27108, 27106]
        );
        assert!(teaches_job_action(111226));
        assert!(!teaches_job_action(111225));
    }

    #[test]
    fn missing_job_actions_go_to_the_empty_slots_in_order() {
        // Pummel in slot 0, slot 1 empty (command 0), Featherfoot in slot 2.
        let b = bar(&[(0, 27110 | 0xA0F0_0000), (1, 0), (2, 27103)]);
        assert_eq!(
            place_missing(&b, &[27108, 27107]),
            vec![(1, 27108), (3, 27107)]
        );
        // Already on the bar (anywhere): left alone.
        let b = bar(&[(0, 27110), (5, 27108 | 0xA0F0_0000)]);
        assert_eq!(place_missing(&b, &[27108, 27107]), vec![(1, 27107)]);
    }

    #[test]
    fn a_full_bar_takes_no_job_action() {
        let b: Vec<_> = (0..BAR_SLOTS)
            .map(|s| HotbarEntry {
                hotbar_slot: s,
                command_id: 27000 + u32::from(s),
                recast_time: 0,
            })
            .collect();
        assert!(place_missing(&b, &[27108]).is_empty());
    }
}
