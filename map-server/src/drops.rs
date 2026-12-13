// XIVLegacy Server — FINAL FANTASY XIV v1.23b server (lobby/world/map)
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Monster drops: the `server_drop_lists` table, loaded once at start-up,
//! and the roll when a monster falls.
//!
//! A monster uses its group's `dropListId`, or, when that is 0, the list
//! whose id is its actor class id. Each row rolls on its own: its chance
//! (per 10000) times the host's `[drops] drop_rate_percent`, and for a rare
//! row `rare_drop_percent` too, capped at certain. A dropped item rolls HQ
//! at its `hqChance` times `rare_drop_percent`. Gil rows (item 1000001) pay
//! their amount at `[economy] gil_drop_percent`. See `crate::gameplay`.

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

use crate::gameplay::Gameplay;

/// Gil's item id.
pub const GIL: u32 = 1_000_001;
/// Quality of an HQ (+1) item.
pub const QUALITY_HQ: u8 = 2;
/// `rarity` of a rare row.
pub const RARITY_RARE: u8 = 2;

/// One row of a drop list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DropEntry {
    pub item_id: u32,
    pub quantity_min: u32,
    pub quantity_max: u32,
    /// Per 10000.
    pub chance: u32,
    /// 0 common, 1 uncommon, 2 rare.
    pub rarity: u8,
    /// Per 10000.
    pub hq_chance: u32,
}

/// One thing a kill gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drop {
    Item {
        item_id: u32,
        quantity: i32,
        quality: u8,
    },
    Gil(i32),
}

/// Roll `entries` once. `roll(n)` returns a number in `0..n` (random in play).
pub fn roll(entries: &[DropEntry], g: &Gameplay, mut roll: impl FnMut(u32) -> u32) -> Vec<Drop> {
    let mut out = Vec::new();
    for e in entries {
        let lo = e.quantity_min.max(1);
        let hi = e.quantity_max.max(lo);
        if e.item_id == GIL {
            // gil rows: listed chance only; the amount takes the gil rate
            if roll(10_000) >= e.chance.min(10_000) {
                continue;
            }
            let amount = lo + roll(hi - lo + 1);
            let gil = g
                .gil_reward(i64::from(amount))
                .clamp(0, i64::from(i32::MAX)) as i32;
            if gil > 0 {
                out.push(Drop::Gil(gil));
            }
            continue;
        }
        if roll(10_000) >= g.drop_chance(e.chance, e.rarity >= RARITY_RARE) {
            continue;
        }
        let quantity = (lo + roll(hi - lo + 1)).min(i32::MAX as u32) as i32;
        let quality = if roll(10_000) < g.hq_chance(e.hq_chance) {
            QUALITY_HQ
        } else {
            1
        };
        out.push(Drop::Item {
            item_id: e.item_id,
            quantity,
            quality,
        });
    }
    out
}

// ---------------------------------------------------------------------------
// Crystals by element (#516)
// ---------------------------------------------------------------------------
//
// Elements number as the crystal items run: 1 fire, 2 ice, 3 wind, 4 earth,
// 5 lightning, 6 water; 0 none. As in 1.0 and 2.0, every monster drops
// shards of its own element: its family's (`server_battlenpc_genus.element`:
// elementals, bombs...), else the weather in its zone at the time, else its
// region's. Shards drop on nearly every kill (`[drops] shard_chance_percent`,
// 1 to `shard_count_max`); crystals, the next tier, only from monsters of
// `crystal_min_level` and up, at `crystal_chance_percent`. A monster too weak
// to give EXP drops neither ([`crystals_allowed`]). The drop lists' own shard
// and crystal rows give way to these ([`without_shards_and_crystals`]).

/// The Fire Shard; the six shards run 1000003-1000008 in element order.
pub const FIRE_SHARD: u32 = 1_000_003;
/// The Fire Crystal; the six crystals run 1000009-1000014 in element order.
pub const FIRE_CRYSTAL: u32 = 1_000_009;

/// An elemental shard or crystal (not a cluster).
pub fn is_shard_or_crystal(item_id: u32) -> bool {
    (FIRE_SHARD..FIRE_CRYSTAL + 6).contains(&item_id)
}

/// The element a weather carries, by the 1.x weather ids (8001 clear ...
/// 8017 gloomy, as Meteor's `Weather` enum numbers them); 0 for clear,
/// cloudy, foggy and the event skies.
pub fn weather_element(weather: u16) -> u8 {
    match weather {
        8013 | 8014 => 1, // hot spells, heat waves
        8015 | 8016 => 2, // snow, blizzards
        8005 | 8006 => 3, // wind, gales
        8011 | 8012 => 4, // dust, sandstorms
        8009 | 8010 => 5, // thunder, thunderstorms
        8007 | 8008 => 6, // rain, showers
        _ => 0,
    }
}

/// A region's own element, for a monster of no element under a sky of none.
pub fn region_element(region_id: u32) -> u8 {
    match region_id {
        101 => 6,       // La Noscea: water
        102 => 2,       // Coerthas: ice
        103 | 106 => 4, // the Black Shroud: earth
        104 | 107 => 1, // Thanalan: fire
        105 => 5,       // Mor Dhona: lightning
        _ => 0,
    }
}

/// The element a fallen monster's shards and crystals take.
pub fn crystal_element(monster: u8, weather: u16, region_id: u32) -> u8 {
    if (1..=6).contains(&monster) {
        return monster;
    }
    match weather_element(weather) {
        0 => region_element(region_id),
        e => e,
    }
}

/// Whether a kill drops shards and crystals at all: the same cut as kill EXP
/// (`crate::battle::exp::base_kill_exp`), judged for the highest-level
/// player sharing the kill, so a monster too weak to give EXP gives no
/// crystals either. Any further rule (a Grand Company gate, say) goes here.
pub fn crystals_allowed(top_player_level: i16, mob_level: i16) -> bool {
    crate::battle::exp::base_kill_exp(top_player_level, mob_level, 1) > 0
}

/// `entries` without its shard and crystal rows (clusters stay).
pub fn without_shards_and_crystals(entries: &[DropEntry]) -> Vec<DropEntry> {
    entries
        .iter()
        .filter(|e| !is_shard_or_crystal(e.item_id))
        .copied()
        .collect()
}

/// Items that drop only while a seasonal event (`settings/events.toml`)
/// runs: the event's name for `item_id`, or `None` for an all-year item.
/// The Hatching-tide eggs (10012001 Archon .. 10012012 umbral) are on the
/// spriggans' lists; out of season they don't drop (#667).
pub fn seasonal_event_of(item_id: u32) -> Option<&'static str> {
    match item_id {
        10_012_001..=10_012_012 => Some("hatchingtide"),
        _ => None,
    }
}

/// `entries` without the rows of seasonal events that aren't running.
/// `running(name)` says whether an event runs (`crate::seasonal::is_active`
/// in play).
pub fn in_season(entries: &[DropEntry], running: impl Fn(&str) -> bool) -> Vec<DropEntry> {
    entries
        .iter()
        .filter(|e| seasonal_event_of(e.item_id).is_none_or(&running))
        .copied()
        .collect()
}

/// Roll a kill's shards and crystal of `element` (none for element 0).
/// `roll(n)` returns a number in `0..n`.
pub fn roll_crystals(
    element: u8,
    mob_level: i16,
    g: &Gameplay,
    mut roll: impl FnMut(u32) -> u32,
) -> Vec<Drop> {
    let mut out = Vec::new();
    if !(1..=6).contains(&element) {
        return out;
    }
    let k = u32::from(element) - 1;
    if roll(100) < g.shard_chance_percent {
        let max = u32::from(g.shard_count_max.max(1));
        out.push(Drop::Item {
            item_id: FIRE_SHARD + k,
            quantity: (1 + roll(max)) as i32,
            quality: 1,
        });
    }
    if mob_level >= g.crystal_min_level && roll(100) < g.crystal_chance_percent {
        out.push(Drop::Item {
            item_id: FIRE_CRYSTAL + k,
            quantity: 1,
            quality: 1,
        });
    }
    out
}

/// The list a monster uses: its group's, else the one named by its class.
pub fn list_id(group_drop_list_id: u32, actor_class_id: u32) -> u32 {
    if group_drop_list_id != 0 {
        group_drop_list_id
    } else {
        actor_class_id
    }
}

fn lists() -> &'static RwLock<HashMap<u32, Vec<DropEntry>>> {
    static L: OnceLock<RwLock<HashMap<u32, Vec<DropEntry>>>> = OnceLock::new();
    L.get_or_init(Default::default)
}

/// Put the loaded drop lists in force.
pub fn install(map: HashMap<u32, Vec<DropEntry>>) {
    *lists().write().unwrap_or_else(|e| e.into_inner()) = map;
}

/// A drop list's rows (empty for an unknown list).
pub fn list(id: u32) -> Vec<DropEntry> {
    lists()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .cloned()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {

    fn entry(item_id: u32) -> DropEntry {
        DropEntry {
            item_id,
            quantity_min: 1,
            quantity_max: 1,
            chance: 200,
            rarity: RARITY_RARE,
            hq_chance: 0,
        }
    }

    #[test]
    fn hatching_tide_eggs_drop_only_in_season() {
        // A scurrying spriggan's list: two eggs and an all-year item.
        let list = [entry(10_012_006), entry(10_012_012), entry(2_001_001)];
        let out = in_season(&list, |_| false);
        assert_eq!(out, vec![entry(2_001_001)], "out of season: no eggs");
        let out = in_season(&list, |name| name == "hatchingtide");
        assert_eq!(out, list.to_vec(), "in season: everything");
        // The edges of the egg range.
        assert_eq!(seasonal_event_of(10_012_000), None);
        assert_eq!(seasonal_event_of(10_012_001), Some("hatchingtide"));
        assert_eq!(seasonal_event_of(10_012_012), Some("hatchingtide"));
        assert_eq!(seasonal_event_of(10_012_013), None);
    }

    /// Fancy eggs (Archon, colored, painted, darkened) come only from the
    /// cave Sprinting Spriggans (2106213), not the field ones (#667).
    #[test]
    fn field_spriggans_drop_no_fancy_eggs() {
        let sql = include_str!("../../common/sql/data/server_drop_lists.sql");
        for line in sql.lines().filter(|l| l.starts_with('(')) {
            let mut f = line.trim_start_matches('(').split(", ");
            let list: u32 = f.next().unwrap().parse().unwrap();
            let item: u32 = f.next().unwrap().parse().unwrap();
            if (2_106_210..=2_106_212).contains(&list) {
                assert!(
                    !(10_012_001..=10_012_004).contains(&item),
                    "field spriggan {list} drops fancy egg {item}"
                );
            }
        }
    }
    use super::*;

    const ORE: DropEntry = DropEntry {
        item_id: 10_001_006,
        quantity_min: 1,
        quantity_max: 1,
        chance: 1000,
        rarity: 0,
        hq_chance: 100,
    };
    const GEM: DropEntry = DropEntry {
        item_id: 10_009_999,
        quantity_min: 1,
        quantity_max: 1,
        chance: 200,
        rarity: RARITY_RARE,
        hq_chance: 0,
    };

    /// A fixed sequence of rolls.
    fn rolls(seq: &[u32]) -> impl FnMut(u32) -> u32 + '_ {
        let mut i = 0;
        move |n| {
            let v = seq[i % seq.len()] % n;
            i += 1;
            v
        }
    }

    #[test]
    fn a_roll_under_the_chance_drops() {
        // ORE: chance roll 999 < 1000 drops; quantity roll; HQ roll 5000 misses
        let got = roll(&[ORE], &Gameplay::RETAIL, rolls(&[999, 0, 5000]));
        assert_eq!(
            got,
            vec![Drop::Item {
                item_id: ORE.item_id,
                quantity: 1,
                quality: 1
            }]
        );
        // 1000 is not under 1000
        assert!(roll(&[ORE], &Gameplay::RETAIL, rolls(&[1000])).is_empty());
    }

    #[test]
    fn drop_rate_doubles_the_chance() {
        let g = Gameplay {
            drop_rate_percent: 200,
            ..Gameplay::RETAIL
        };
        // 1500 misses at retail (1000), hits at 200% (2000)
        assert!(roll(&[ORE], &Gameplay::RETAIL, rolls(&[1500])).is_empty());
        assert_eq!(roll(&[ORE], &g, rolls(&[1500, 0, 9999])).len(), 1);
    }

    #[test]
    fn chance_is_capped_at_certain() {
        let g = Gameplay {
            drop_rate_percent: 10_000,
            ..Gameplay::RETAIL
        };
        // the highest roll still drops
        assert_eq!(roll(&[ORE], &g, rolls(&[9999, 0, 9999])).len(), 1);
    }

    #[test]
    fn rare_boost_touches_rare_rows_and_hq_only() {
        let g = Gameplay {
            rare_drop_percent: 500,
            ..Gameplay::RETAIL
        };
        // GEM 200 -> 1000 at 500%: a roll of 900 now drops
        assert!(roll(&[GEM], &Gameplay::RETAIL, rolls(&[900])).is_empty());
        assert_eq!(roll(&[GEM], &g, rolls(&[900, 0, 9999])).len(), 1);
        // ORE (common) keeps 1000: a roll of 1200 misses either way
        assert!(roll(&[ORE], &g, rolls(&[1200])).is_empty());
        // ORE's HQ chance 100 -> 500: an HQ roll of 300 makes it HQ
        assert_eq!(
            roll(&[ORE], &g, rolls(&[0, 0, 300])),
            vec![Drop::Item {
                item_id: ORE.item_id,
                quantity: 1,
                quality: QUALITY_HQ
            }]
        );
    }

    #[test]
    fn quantity_is_within_the_range() {
        let shards = DropEntry {
            item_id: 1_000_006,
            quantity_min: 1,
            quantity_max: 6,
            chance: 10_000,
            rarity: 0,
            hq_chance: 0,
        };
        for q in 0..6 {
            match roll(&[shards], &Gameplay::RETAIL, rolls(&[0, q, 0]))[0] {
                Drop::Item { quantity, .. } => assert_eq!(quantity, q as i32 + 1),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn gil_rows_pay_at_the_gil_rate() {
        let gil = DropEntry {
            item_id: GIL,
            quantity_min: 10,
            quantity_max: 20,
            chance: 10_000,
            rarity: 0,
            hq_chance: 0,
        };
        assert_eq!(
            roll(&[gil], &Gameplay::RETAIL, rolls(&[0, 5])),
            vec![Drop::Gil(15)]
        );
        let g = Gameplay {
            gil_drop_percent: 300,
            drop_rate_percent: 0,
            ..Gameplay::RETAIL
        };
        // the drop rate doesn't touch gil rows; the gil rate does
        assert_eq!(roll(&[gil], &g, rolls(&[0, 5])), vec![Drop::Gil(45)]);
    }

    /// #516: an ice elemental drops ice; a beast drops by the weather, and
    /// with no weather element by its region.
    #[test]
    fn crystals_follow_the_monster_then_weather_then_region() {
        assert_eq!(crystal_element(2, 8013, 104), 2); // ice elemental in a heat wave
        assert_eq!(crystal_element(0, 8016, 104), 2); // blizzard in Thanalan
        assert_eq!(crystal_element(0, 8001, 102), 2); // clear Coerthas
        assert_eq!(crystal_element(0, 1, 104), 1); // the default sky, Thanalan
        assert_eq!(crystal_element(0, 8003, 999), 0);
    }

    /// #516: shards on nearly every kill, crystals from higher-level
    /// monsters only, nothing from a monster too weak for EXP.
    #[test]
    fn shards_every_kill_crystals_from_higher_levels() {
        let g = Gameplay::RETAIL;
        let ice = |lvl, seq: &[u32]| roll_crystals(2, lvl, &g, rolls(seq));
        let shard = |q| Drop::Item {
            item_id: 1_000_004,
            quantity: q,
            quality: 1,
        };
        let crystal = Drop::Item {
            item_id: 1_000_010,
            quantity: 1,
            quality: 1,
        };
        // a level-10 monster: shards (count roll 2 -> 3), never a crystal
        assert_eq!(ice(10, &[0, 2, 0]), vec![shard(3)]);
        // at the crystal level: shards and a crystal on low rolls
        assert_eq!(
            ice(g.crystal_min_level, &[0, 0, 0]),
            vec![shard(1), crystal]
        );
        // high rolls: nothing
        assert_eq!(ice(g.crystal_min_level, &[99, 99]), vec![]);
        // no element, nothing
        assert!(roll_crystals(0, 40, &g, rolls(&[0])).is_empty());

        // the EXP cut: dlvl -20 gives no EXP, so no crystals
        assert!(crystals_allowed(40, 30));
        assert!(!crystals_allowed(40, 20));
        assert!(crystals_allowed(1, 50));

        let mixed = [
            ORE,
            DropEntry {
                item_id: 1_000_009, // fire crystal
                quantity_min: 1,
                quantity_max: 1,
                chance: 500,
                rarity: 0,
                hq_chance: 0,
            },
            DropEntry {
                item_id: 1_000_015, // fire cluster
                quantity_min: 1,
                quantity_max: 1,
                chance: 500,
                rarity: 0,
                hq_chance: 0,
            },
        ];
        let kept: Vec<u32> = without_shards_and_crystals(&mixed)
            .iter()
            .map(|e| e.item_id)
            .collect();
        assert_eq!(kept, vec![ORE.item_id, 1_000_015]);
    }

    #[test]
    fn a_group_list_wins_over_the_class_list() {
        assert_eq!(list_id(17, 2_101_111), 17);
        assert_eq!(list_id(0, 2_101_111), 2_101_111);
    }
}
