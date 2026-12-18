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

//! Point Allotment (#796): attribute points a class earns by level, put
//! into STR/VIT/DEX/INT/MND/PIE from the main menu
//! (`scripts/lua/commands/BonusPointCommand.lua`).
//!
//! Points belong to the class (`characters_bonus_points`, one row per
//! character and class) and are added to that class's primaries on every
//! stat rebuild, right after the level baseline. The window only adds:
//! once confirmed, points stay where they went until the guild shop's
//! "Undo Point Allotment" clears the class.
//!
//! How many points a level gives is not in the client and no 1.0 source
//! states it outright. [`earned`] follows the schedule players reported:
//! 3 at level 10, one every second level after, one more at 20 and 30,
//! and one a level from 41, which comes to 30 at level 50 (the total 1.0
//! players quote). There's no cap on a single attribute beyond that.

use crate::actor::Character;
use crate::actor::modifier::Modifier;
use crate::database::Database;
use crate::runtime::actor_registry::ActorRegistry;
use crate::world_manager::WorldManager;

/// The six attributes in the window's order: STR, VIT, DEX, INT, MND, PIE.
pub const STATS: [Modifier; 6] = [
    Modifier::Strength,
    Modifier::Vitality,
    Modifier::Dexterity,
    Modifier::Intelligence,
    Modifier::Mind,
    Modifier::Piety,
];

/// Points a class has earned by `level`: 0 below 10, 30 at 50.
pub fn earned(level: i16) -> u16 {
    let level = level.clamp(0, 50) as u16;
    if level < 10 {
        return 0;
    }
    let mut n = 3;
    // One every second level from 12 to 40.
    n += (level.min(40) - 10) / 2;
    // A bonus point at 20 and at 30.
    if level >= 20 {
        n += 1;
    }
    if level >= 30 {
        n += 1;
    }
    // One a level from 41 to 50.
    n += level.saturating_sub(40);
    n
}

/// Check a new allotment against what was there: no attribute goes down
/// and the total stays within `earned`. Returns the allotment to keep.
pub fn validate(old: [u16; 6], new: [i64; 6], earned: u16) -> Option<[u16; 6]> {
    let mut out = [0u16; 6];
    let mut total: u32 = 0;
    for i in 0..6 {
        let v = new[i];
        if v < i64::from(old[i]) || v > i64::from(earned) {
            return None;
        }
        out[i] = v as u16;
        total += u32::from(out[i]);
    }
    (total <= u32::from(earned)).then_some(out)
}

/// Add the current class's allotted points to the primaries. Runs in the
/// stat rebuild after the level baseline.
pub fn apply(c: &mut Character) {
    let class = c.chara.class.clamp(0, i16::from(u8::MAX)) as u8;
    let Some(points) = c.chara.bonus_points.get(&class).copied() else {
        return;
    };
    for (m, p) in STATS.into_iter().zip(points) {
        if p > 0 {
            c.chara.mods.add(m, f64::from(p));
        }
    }
}

/// `player:SetBonusPoints(...)` from the window: keep the new allotment
/// for the player's current class if it's valid, save it and rebuild the
/// stats. A refused allotment (lowered or over the total) changes nothing.
pub async fn set(
    player_id: u32,
    points: [i64; 6],
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Option<&std::sync::Arc<crate::lua::LuaEngine>>,
    db: &Database,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let (class, kept) = {
        let mut c = handle.character.write().await;
        let class = c.chara.class.clamp(0, i16::from(u8::MAX)) as u8;
        let old = c
            .chara
            .bonus_points
            .get(&class)
            .copied()
            .unwrap_or_default();
        let Some(kept) = validate(old, points, earned(c.chara.level)) else {
            tracing::warn!(
                player = player_id,
                class,
                ?points,
                "point allotment refused (lowered or over the total)"
            );
            return;
        };
        if kept == old {
            return;
        }
        c.chara.bonus_points.insert(class, kept);
        (class, kept)
    };
    if let Err(e) = db.save_bonus_points(player_id, class, kept).await {
        tracing::warn!(player = player_id, class, error = %e, "saving point allotment failed");
    }
    if let Some(lua) = lua {
        crate::runtime::dispatcher::recalc_stats_now(
            registry,
            world,
            lua.catalogs(),
            db,
            player_id,
        )
        .await;
    }
}

/// The guild shop's "Undo Point Allotment": clear the current class's
/// allotment so the points can be spent again.
pub async fn reset(
    player_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Option<&std::sync::Arc<crate::lua::LuaEngine>>,
    db: &Database,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let class = {
        let mut c = handle.character.write().await;
        let class = c.chara.class.clamp(0, i16::from(u8::MAX)) as u8;
        if c.chara.bonus_points.remove(&class).is_none() {
            return;
        }
        class
    };
    if let Err(e) = db.save_bonus_points(player_id, class, [0; 6]).await {
        tracing::warn!(player = player_id, class, error = %e, "clearing point allotment failed");
    }
    if let Some(lua) = lua {
        crate::runtime::dispatcher::recalc_stats_now(
            registry,
            world,
            lua.catalogs(),
            db,
            player_id,
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_by_level() {
        assert_eq!(earned(1), 0);
        assert_eq!(earned(9), 0);
        assert_eq!(earned(10), 3);
        assert_eq!(earned(12), 4);
        assert_eq!(earned(20), 9);
        assert_eq!(earned(30), 15);
        assert_eq!(earned(40), 20);
        assert_eq!(earned(41), 21);
        assert_eq!(earned(50), 30);
        assert_eq!(earned(60), 30);
        // Never goes down from one level to the next.
        for l in 1..50 {
            assert!(earned(l + 1) >= earned(l), "level {l}");
        }
    }

    #[test]
    fn allotment_only_adds_and_stays_within_the_total() {
        let old = [5, 0, 0, 0, 0, 0];
        assert_eq!(
            validate(old, [10, 10, 0, 0, 0, 10], 30),
            Some([10, 10, 0, 0, 0, 10])
        );
        assert_eq!(validate(old, [4, 0, 0, 0, 0, 0], 30), None, "lowered");
        assert_eq!(validate(old, [20, 11, 0, 0, 0, 0], 30), None, "over 30");
        assert_eq!(validate(old, [5, -1, 0, 0, 0, 0], 30), None, "negative");
    }

    #[test]
    fn allotted_points_add_to_the_class_primaries() {
        let mut c = Character::new(1);
        c.chara.class = 3;
        c.chara.bonus_points.insert(3, [20, 0, 0, 0, 0, 10]);
        c.chara.bonus_points.insert(4, [0, 30, 0, 0, 0, 0]);
        c.chara.mods.set(Modifier::Strength, 100.0);
        apply(&mut c);
        assert_eq!(c.chara.mods.get(Modifier::Strength), 120.0);
        assert_eq!(c.chara.mods.get(Modifier::Piety), 10.0);
        assert_eq!(
            c.chara.mods.get(Modifier::Vitality),
            0.0,
            "other class's points"
        );
    }
}
