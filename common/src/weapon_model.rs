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

//! The second model some weapons are drawn with.
//!
//! A look (0x00D6) has a main-hand and an off-hand weapon model. Fist weapons
//! are one item but two models, right and left, and a bow comes with a quiver.
//! Neither has an off-hand item to take the second model from. Every recorded
//! 1.0 NPC with fist weapons has the matching left one, and 264 of 265 with a
//! common bow have a quiver.
//!
//! A Pugilist with no left-hand model never finishes drawing their weapon, and
//! the client then holds back any later change of look: a loading screen that
//! waits for one never closes (#777).

/// The quiver most recorded 1.0 archers carry, and a new Archer starts with.
const QUIVER: u32 = 226 << 20 | 1 << 10 | 10;

const fn model_of(graphic: u32) -> u32 {
    graphic >> 20
}

const fn is_fist(graphic: u32) -> bool {
    matches!(model_of(graphic), 56 | 58 | 60 | 62 | 64 | 66 | 68)
}

const fn is_bow(graphic: u32) -> bool {
    matches!(model_of(graphic), 201..=205)
}

/// The second model the packed main-hand graphic is drawn with, if any: the
/// left fist (the next model number, same equipment and variant), or a quiver.
pub const fn second_weapon_model(main_hand: u32) -> Option<u32> {
    if is_fist(main_hand) {
        Some(main_hand + (1 << 20))
    } else if is_bow(main_hand) {
        Some(QUIVER)
    } else {
        None
    }
}

/// The off-hand graphic to show for a saved main and off hand. Characters
/// saved before the second model was sent get it here; a saved quiver stays.
pub const fn off_hand_graphic(main_hand: u32, off_hand: u32) -> u32 {
    match second_weapon_model(main_hand) {
        Some(_) if is_bow(main_hand) && matches!(model_of(off_hand), 221 | 226) => off_hand,
        Some(second) => second,
        None => off_hand,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn packed(model: u32, equipment: u32, variant: u32) -> u32 {
        model << 20 | equipment << 10 | variant
    }

    #[test]
    fn fists_are_drawn_as_a_pair() {
        // Dodoskin Cesti, Unbreakable Knuckles, Weathered Hora.
        for (main, left) in [
            (packed(56, 2, 20), packed(57, 2, 20)),
            (packed(56, 3, 1), packed(57, 3, 1)),
            (packed(58, 1, 0), packed(59, 1, 0)),
        ] {
            assert_eq!(second_weapon_model(main), Some(left));
            assert_eq!(off_hand_graphic(main, 0), left);
            // A new Pugilist is saved with the right-hand model twice.
            assert_eq!(off_hand_graphic(main, main), left);
        }
    }

    #[test]
    fn bows_come_with_a_quiver() {
        let bow = packed(201, 2, 2);
        assert_eq!(off_hand_graphic(bow, 0), packed(226, 1, 10));
        assert_eq!(off_hand_graphic(bow, packed(226, 1, 0)), packed(226, 1, 0));
    }

    #[test]
    fn other_weapons_keep_their_off_hand() {
        let shield = packed(31, 1, 90);
        assert_eq!(off_hand_graphic(packed(76, 1, 90), shield), shield);
        assert_eq!(off_hand_graphic(packed(76, 1, 90), 0), 0);
        assert_eq!(off_hand_graphic(packed(161, 1, 0), 0), 0);
        assert_eq!(off_hand_graphic(0, 0), 0);
    }
}
