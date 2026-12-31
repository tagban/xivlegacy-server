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

//! Which classes and jobs may wear a piece of gear, from the item's
//! `gamedata_items.compatibility` id (#886). The client shows the same id as
//! the line under the item's name:
//!
//! - 1xxx: "Suits: All Classes" (1001) or "Favors: <list>" (1004-1121). A
//!   preference only: every class and job may wear it.
//! - 2xxx: "Requires: <list>". Only the classes and jobs listed may wear
//!   it. Some 2xxx ids aren't class rules (undergarments per style and sex,
//!   men's and women's summer wear, the GM Judge set, relic weapons); they
//!   get no class check here.
//!
//! The lists are the 1.23b client text (checked against the item pages of
//! the time, 2794 items).

const PGL: u8 = 2;
const GLA: u8 = 3;
const MRD: u8 = 4;
const ARC: u8 = 7;
const LNC: u8 = 8;
const MNK: u8 = 15;
const PLD: u8 = 16;
const WAR: u8 = 17;
const BRD: u8 = 18;
const DRG: u8 = 19;
const THM: u8 = 22;
const CNJ: u8 = 23;
const BLM: u8 = 26;
const WHM: u8 = 27;
const CRP: u8 = 29;
const BSM: u8 = 30;
const ARM: u8 = 31;
const GSM: u8 = 32;
const LTW: u8 = 33;
const WVR: u8 = 34;
const ALC: u8 = 35;
const CUL: u8 = 36;
const MIN: u8 = 39;
const BTN: u8 = 40;
const FSH: u8 = 41;

const WAR_DISCIPLINE: &[u8] = &[GLA, PGL, MRD, LNC, ARC, PLD, MNK, WAR, DRG, BRD];
const MAGIC: &[u8] = &[CNJ, THM, WHM, BLM];
const HAND: &[u8] = &[CRP, BSM, ARM, GSM, LTW, WVR, ALC, CUL];
const LAND: &[u8] = &[MIN, BTN, FSH];

/// The classes and jobs a "Requires" id allows, or `None` when the id puts
/// no class limit on the piece.
pub fn required_classes(compatibility: u32) -> Option<&'static [u8]> {
    Some(match compatibility {
        2002 => &[
            GLA, PGL, MRD, LNC, ARC, CNJ, THM, PLD, MNK, WAR, DRG, BRD, WHM, BLM,
        ],
        2003 => &[CRP, BSM, ARM, GSM, LTW, WVR, ALC, CUL, MIN, BTN, FSH],
        2004 => WAR_DISCIPLINE,
        2005 => MAGIC,
        2006 => HAND,
        2007 => LAND,
        2101 => &[GLA, MRD, PLD, WAR],
        2103 => &[GLA, MRD, LNC, PLD, WAR, DRG],
        2104 => &[
            GLA, PGL, MRD, LNC, ARC, CRP, BSM, ARM, MIN, BTN, FSH, PLD, MNK, WAR, DRG, BRD,
        ],
        2105 => &[GLA, CNJ, THM, PLD, WHM, BLM],
        2106 => &[GLA, PLD],
        2107 => &[THM, BLM],
        2108 => &[CNJ, WHM],
        2109 => &[CRP, BSM, ARM, MIN, BTN, FSH],
        2110 => &[GSM, LTW, WVR, ALC, CUL],
        2111 => &[PGL, ARC, CNJ, THM, MNK, BRD, WHM, BLM],
        2117 => &[GLA, CNJ, PLD, WHM],
        2118 => &[GLA, THM, PLD, BLM],
        2119 => &[MNK],
        2120 => &[PLD],
        2121 => &[WAR],
        2122 => &[BRD],
        2123 => &[DRG],
        2124 => &[BLM],
        2125 => &[WHM],
        2126 => &[PLD, WAR],
        2127 => &[PLD, WAR, DRG],
        2128 => &[MNK, DRG, BRD],
        2129 => &[BRD, WHM, BLM],
        2130 => &[PGL, MNK],
        2131 => &[GLA, PLD],
        2132 => &[MRD, WAR],
        2133 => &[ARC, BRD],
        2134 => &[LNC, DRG],
        2135 => &[THM, BLM],
        2136 => &[CNJ, WHM],
        2137 => &[CRP],
        2138 => &[BSM],
        2139 => &[ARM],
        2140 => &[GSM],
        2141 => &[LTW],
        2142 => &[WVR],
        2143 => &[ALC],
        2144 => &[CUL],
        2145 => &[MIN],
        2146 => &[BTN],
        2147 => &[FSH],
        2155 => &[GLA, MRD],
        2156 => &[PGL, LNC, ARC],
        2157 => &[CNJ, THM],
        2158 => &[PGL, LNC, ARC, MIN, BTN, FSH, MNK, DRG, BRD],
        _ => return None,
    })
}

/// Whether `compatibility` is an id the table knows: no line (0), a
/// "Suits"/"Favors" line (1xxx), a "Requires" list, or one of the
/// non-class "Requires" ids (2001, 2008-2033, 2148-2154). Anything else
/// is a gap in the table and never refuses gear.
pub fn is_known(compatibility: u32) -> bool {
    compatibility == 0
        || (1000..2000).contains(&compatibility)
        || matches!(compatibility, 2001 | 2008..=2033 | 2148..=2154)
        || required_classes(compatibility).is_some()
}

/// Whether gear with `compatibility` may be worn as `wearer` (a class, or a
/// job while one is on). A job also passes where its class is listed, so a
/// class-only list (2155-2158) doesn't strip a job of its gear.
pub fn class_can_wear(compatibility: u32, wearer: u8) -> bool {
    let Some(list) = required_classes(compatibility) else {
        return true;
    };
    list.contains(&wearer)
        || crate::runtime::class_level::class_of_job(wearer).is_some_and(|c| list.contains(&c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn favors_and_all_class_gear_never_restrict() {
        // Weathered Slops (1001), Weathered Dalmatica (1103), Felt Coif (1001).
        for compat in [1001, 1004, 1103, 1104, 1121] {
            for wearer in [PGL, GLA, MRD, CNJ, WHM, WAR, CRP, CUL, FSH] {
                assert!(class_can_wear(compat, wearer), "{compat} on {wearer}");
            }
        }
    }

    #[test]
    fn requires_lists_hold_their_classes_and_jobs() {
        // Steel Celata 2101 "GLA MRD PLD WAR".
        assert!(class_can_wear(2101, MRD));
        assert!(class_can_wear(2101, WAR));
        assert!(!class_can_wear(2101, CNJ));
        assert!(!class_can_wear(2101, WHM));
        // Fighter's Cuirass 2121 "WAR": the job, not the class.
        assert!(class_can_wear(2121, WAR));
        assert!(!class_can_wear(2121, MRD));
        // Healer's Robe 2125 "WHM".
        assert!(class_can_wear(2125, WHM));
        assert!(!class_can_wear(2125, CNJ));
        // Steel Sallet 2004 "Discipline of War".
        assert!(class_can_wear(2004, PGL) && class_can_wear(2004, DRG));
        assert!(!class_can_wear(2004, THM) && !class_can_wear(2004, BSM));
        // A class-only list lets the job through: 2155 "GLA MRD" on a Warrior.
        assert!(class_can_wear(2155, WAR) && class_can_wear(2155, PLD));
        assert!(!class_can_wear(2155, MNK));
    }

    #[test]
    fn crafters_and_gatherers_keep_their_tools_and_clothes() {
        for (compat, class) in [(2137, CRP), (2144, CUL), (2145, MIN), (2147, FSH)] {
            assert!(class_can_wear(compat, class));
            assert!(!class_can_wear(compat, GLA));
        }
        for c in [CRP, BSM, ARM, GSM, LTW, WVR, ALC, CUL] {
            assert!(class_can_wear(2006, c) && class_can_wear(2003, c));
        }
        for c in [MIN, BTN, FSH] {
            assert!(class_can_wear(2007, c) && class_can_wear(2003, c));
        }
    }

    #[test]
    fn non_class_requires_ids_are_left_alone() {
        // Undergarments, summer wear, Judge set, relic weapons.
        for compat in [2001, 2008, 2020, 2030, 2031, 2032, 2033, 2148, 2154] {
            assert!(required_classes(compat).is_none());
            assert!(class_can_wear(compat, CUL));
        }
    }

    #[test]
    fn every_class_and_job_has_a_requires_list_of_its_own_weapons() {
        // Each class's own arms id lets the class and its job hold them.
        for (compat, class, job) in [
            (2130, PGL, Some(MNK)),
            (2131, GLA, Some(PLD)),
            (2132, MRD, Some(WAR)),
            (2133, ARC, Some(BRD)),
            (2134, LNC, Some(DRG)),
            (2135, THM, Some(BLM)),
            (2136, CNJ, Some(WHM)),
        ] {
            assert!(class_can_wear(compat, class));
            if let Some(job) = job {
                assert!(class_can_wear(compat, job));
            }
        }
    }
}
