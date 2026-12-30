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

//! Damage formulas + hit resolution. Port of
//! `Actors/Chara/Ai/Utils/BattleUtils.cs`.
//!
//! This module is deliberately pure: it takes plain `CombatView` snapshots
//! (level, HP, modifier readings, boolean status flags) and mutates a
//! `CommandResult`. All side effects — DB writes, packet broadcasts, hate
//! updates — are emitted through the `BattleOutbox` + caller. That makes
//! the math trivially unit-testable.

#![allow(dead_code)]

use crate::actor::modifier::Modifier;
use crate::actor::modifier::ModifierMap;

use super::command::{BattleCommand, CommandResult, CommandResultContainer, CommandType};
use super::effects::{ActionProperty, ActionType, HitDirection, HitEffect, HitType};

// ---------------------------------------------------------------------------
// Text-id + HitEffect lookup tables (1:1 with the C# dictionaries).
// ---------------------------------------------------------------------------

pub fn physical_hit_text_id(ty: HitType) -> u16 {
    match ty {
        HitType::Miss => 30311,
        HitType::Evade => 30310,
        HitType::Parry => 30308,
        HitType::Block => 30306,
        HitType::Hit => 30301,
        HitType::Crit => 30302,
        _ => 0,
    }
}

pub fn magical_hit_text_id(ty: HitType) -> u16 {
    match ty {
        HitType::SingleResist => 30318,
        HitType::DoubleResist => 30317,
        HitType::TripleResist => 30316,
        HitType::FullResist => 30316,
        HitType::Hit => 30319,
        HitType::Crit => 30392,
        _ => 0,
    }
}

pub fn multi_hit_text_id(ty: HitType) -> u16 {
    match ty {
        HitType::Miss => 30449,
        HitType::Parry => 30448,
        HitType::Block => 30447,
        HitType::Hit => 30443,
        HitType::Crit => 30444,
        _ => 0,
    }
}

pub fn physical_hit_effect(ty: HitType) -> HitEffect {
    match ty {
        HitType::Miss => HitEffect::MISS,
        HitType::Evade => HitEffect::EVADE,
        HitType::Parry => HitEffect::PARRY,
        HitType::Block => HitEffect::BLOCK,
        HitType::Hit => HitEffect::HIT,
        HitType::Crit => HitEffect::CRIT | HitEffect::CRITICAL_HIT,
        _ => HitEffect::NONE,
    }
}

pub fn magical_hit_effect(ty: HitType) -> HitEffect {
    match ty {
        HitType::SingleResist => HitEffect::WEAK_RESIST,
        HitType::DoubleResist => HitEffect::WEAK_RESIST,
        HitType::TripleResist => HitEffect::WEAK_RESIST,
        HitType::FullResist => HitEffect::FULL_RESIST,
        HitType::Hit => HitEffect::NO_RESIST,
        HitType::Crit => HitEffect::CRIT,
        _ => HitEffect::NONE,
    }
}

// Level-based base EXP table (1..=50). Matches the C# `BASEEXP[]`.
pub const BASE_EXP: [u16; 50] = [
    150, 150, 150, 150, 150, 150, 150, 150, 150, 150, // level <= 10
    150, 150, 150, 150, 150, 150, 150, 150, 160, 170, // level <= 20
    180, 190, 190, 200, 210, 220, 230, 240, 250, 260, // level <= 30
    270, 280, 290, 300, 310, 320, 330, 340, 350, 360, // level <= 40
    370, 380, 380, 390, 400, 410, 420, 430, 430, 440, // level <= 50
];

// ---------------------------------------------------------------------------
// CombatView — lightweight snapshot of a Character used by pure formulas.
// ---------------------------------------------------------------------------

/// Just the subset of Character the math needs. Callers build this from
/// a live `Character` (Phase E) or construct one by hand in tests.
#[derive(Debug, Clone)]
pub struct CombatView<'a> {
    pub actor_id: u32,
    pub level: i16,
    pub max_hp: i16,
    pub mods: &'a ModifierMap,
    /// The share of `mods` the actor's statuses, traits and gear put there
    /// ([`crate::actor::Character::bonus_mod_totals`]). Accuracy, evasion
    /// and potency count only this share, so stat baselines (which
    /// monsters don't have) keep the tuned rates.
    pub status: &'a ModifierMap,
    pub has_aegis_boon: bool,
    pub has_protect: bool,
    pub has_shell: bool,
    pub has_stoneskin: bool,
    /// A player character (not a monster, ally or other NPC). A monster's
    /// physical hit on a player counts the player's armor (#863).
    pub is_player: bool,
}

impl CombatView<'_> {
    pub fn get_mod(&self, m: Modifier) -> f64 {
        self.mods.get(m)
    }

    /// How much the actor's status effects moved `m`.
    pub fn status_delta(&self, m: Modifier) -> f64 {
        self.status.get(m)
    }
}

/// An empty status share, for views of actors with no effects.
pub fn no_status() -> &'static ModifierMap {
    static EMPTY: std::sync::LazyLock<ModifierMap> = std::sync::LazyLock::new(ModifierMap::new);
    &EMPTY
}

/// Hit rate per point of Accuracy (attacker) or Evasion (defender) a status
/// adds or takes away: Blind's 50 at level 50 costs 25%, Minuet's 35 adds
/// 17.5%.
pub const HIT_RATE_PER_ACCURACY: f64 = 0.5;

/// Resist rate per point of MagicEvasion (defender) or MagicAccuracy
/// (caster) a status moves: Stone's Magic Evasion Down (50) takes 12.5% off
/// the 15% base.
pub const RESIST_RATE_PER_MAGIC_ACCURACY: f64 = 0.25;

/// How much a potency modifier scales a spell. `effects` is the share the
/// actor's status effects alone put on (`Character::status_mod_totals`).
/// Cleric Stance multiplies AttackMagicPotency by 1.2 and
/// HealingMagicPotency by 0.8, so the ratio to the value without effects is
/// exactly that; an actor with no potency of its own (a monster) takes 1% per
/// point instead. Gear and traits add a flat 1% per point: the level 8
/// thaumaturge trait's +8 over an INT-derived 7 used to double every spell.
pub fn potency_scale(view: &CombatView<'_>, m: Modifier, effects: &ModifierMap) -> f64 {
    let now = view.get_mod(m);
    let from_effects = effects.get(m);
    let from_gear_and_traits = view.status_delta(m) - from_effects;
    let by_effects = if from_effects == 0.0 {
        1.0
    } else if now - from_effects > 0.0 {
        now / (now - from_effects)
    } else {
        1.0 + from_effects / 100.0
    };
    (by_effects * (1.0 + from_gear_and_traits / 100.0)).clamp(0.25, 4.0)
}

/// Scale a damage spell by AttackMagicPotency or a heal by
/// HealingMagicPotency (see [`potency_scale`]).
pub fn apply_magic_potency(
    caster: &CombatView<'_>,
    action_type: ActionType,
    amount: u16,
    effects: &ModifierMap,
) -> u16 {
    let m = match action_type {
        ActionType::Magic => Modifier::AttackMagicPotency,
        ActionType::Heal => Modifier::HealingMagicPotency,
        _ => return amount,
    };
    let scale = potency_scale(caster, m, effects);
    if scale == 1.0 {
        return amount;
    }
    (f64::from(amount) * scale).round().clamp(1.0, 9999.0) as u16
}

/// The defender's resistance to an elemental action, if it has an element.
pub fn elemental_resistance(defender: &CombatView<'_>, property: ActionProperty) -> f64 {
    let m = match property {
        ActionProperty::Fire => Modifier::FireResistance,
        ActionProperty::Ice => Modifier::IceResistance,
        ActionProperty::Wind => Modifier::WindResistance,
        ActionProperty::Earth => Modifier::EarthResistance,
        ActionProperty::Lightning => Modifier::LightningResistance,
        ActionProperty::Water => Modifier::WaterResistance,
        _ => return 0.0,
    };
    defender.get_mod(m)
}

/// The six elemental resistance modifiers.
pub const ELEMENTAL_RESISTANCES: [Modifier; 6] = [
    Modifier::FireResistance,
    Modifier::IceResistance,
    Modifier::WindResistance,
    Modifier::EarthResistance,
    Modifier::LightningResistance,
    Modifier::WaterResistance,
];

/// A monster's resistance to one element from its mod tables. The tables
/// hold a percent: how much of a same-level base spell
/// ([`skill_level_base`]) the element takes off (negative = weakness, extra
/// damage). The spell formula subtracts `levelMod x resistance` and
/// `levelMod` is 0.225 at equal level, so the percent becomes resistance
/// points for the monster's level. A monster above the caster's level
/// resists (and suffers) more, as with Defense.
pub fn monster_elemental_resistance(percent: f64, level: i16) -> f64 {
    (percent / 100.0 * skill_level_base(level) / calculate_dlvl_modifier(0)).round()
}

/// Random source abstraction. The real game loop uses `rand::thread_rng`
/// wrapped; tests hand over a fixed-sequence implementation.
pub trait Rng {
    /// Returns a value in `[0.0, 1.0)`.
    fn next_f64(&mut self) -> f64;
}

/// Fixed-sequence RNG for deterministic testing.
pub struct FixedRng<'a> {
    values: &'a [f64],
    cursor: usize,
}

impl<'a> FixedRng<'a> {
    pub fn new(values: &'a [f64]) -> Self {
        Self { values, cursor: 0 }
    }
}

impl Rng for FixedRng<'_> {
    fn next_f64(&mut self) -> f64 {
        let v = self.values[self.cursor % self.values.len()];
        self.cursor += 1;
        v
    }
}

// ---------------------------------------------------------------------------
// Dlvl modifier.
// ---------------------------------------------------------------------------

/// Port of `CalculateDlvlModifier`. `dlvl = defender.level - attacker.level`.
pub fn calculate_dlvl_modifier(dlvl: i16) -> f64 {
    let raw = if dlvl >= 0 {
        (0.35 * dlvl as f64) + 0.225
    } else {
        (0.01 * dlvl as f64) + 0.25
    };
    raw.clamp(0.0, 1.0)
}

// ---------------------------------------------------------------------------
// Damage mutators — change `action.amount`/`amount_mitigated` in-place.
// ---------------------------------------------------------------------------

fn clamp_damage(v: f64) -> u16 {
    v.clamp(0.0, 9999.0) as u16
}

/// The attacker's `DamageDealtPercent` as a factor on its damage (a battle
/// NPC pool's `combatDmgMult`, #538): -75 deals a quarter, +50 half again.
pub fn damage_dealt_scale(attacker: &CombatView<'_>) -> f64 {
    (1.0 + attacker.get_mod(Modifier::DamageDealtPercent) / 100.0).max(0.0)
}

/// `combatDmgMult` as the `DamageDealtPercent` modifier value.
pub fn damage_dealt_percent(combat_dmg_mult: f64) -> f64 {
    ((combat_dmg_mult - 1.0) * 100.0).max(-100.0)
}

pub fn calculate_physical_damage_taken(
    attacker: &CombatView<'_>,
    defender: &CombatView<'_>,
    action: &mut CommandResult,
) {
    let dmg_down = 1.0 - defender.get_mod(Modifier::DamageTakenDown) / 100.0;
    let pre = if defender.is_player && !attacker.is_player {
        monster_hit_on_player(attacker, defender, f64::from(action.amount))
    } else {
        let dlvl = defender.level - attacker.level;
        let mitigation = calculate_dlvl_modifier(dlvl) * defender.get_mod(Modifier::Defense);
        (action.amount as f64 - mitigation).max(0.0)
    };
    action.amount = clamp_damage(pre);
    action.amount = clamp_damage(action.amount as f64 * dmg_down * damage_dealt_scale(attacker));
}

// ---------------------------------------------------------------------------
// A monster's physical hit on a player (#863).
//
// Retail patch 1.20 community tests (kanican "stat testing 3", bluegartr
// "Stats and how they work"; xivl-captures studies kanican-tables and
// bluegartr-stat-tests): damage taken falls linearly with the player's
// Defense, `raw - k x (DEF + 0.67 x VIT)`, and the slope k depends on how
// far the monster is above or below the player: 0.158 per point from a
// monster 10 below, 0.179 at -7, 0.213 at -4, 0.228 at -1, 0.295 at +2.
// More Defense stops helping at a floor (35-42 against a +2 monster).
//
// Ours: the slope above the player (+0.010 a level; retail's steeper rise
// comes with a steeper raw curve we don't model), the floor (15% of the
// hit), and the ordinary armor a monster's hit is sized against.
// ---------------------------------------------------------------------------

/// Defense of a full set of ordinary armor for a level (**ours**): the
/// median armor Defense in `gamedata_items_armor` summed over the six
/// armor slots by item level (51 at 10, 87 at 20, 148 at 30, 242 at 40,
/// 406 at 50). At level 1 it is 30, what a class's starter kit and the
/// race undergarments come to (25-32).
pub fn ordinary_armor(level: i16) -> f64 {
    let l = f64::from(level.max(1));
    30.0 + 0.15 * l * l
}

/// A player's Defense from VIT at a level, with the placeholder stats
/// (`apply_player_stat_baseline`): VIT `8 + 2 x level`, Defense
/// `0.667 x VIT`.
pub fn player_vit_defense(level: i16) -> f64 {
    let l = f64::from(level.max(1));
    0.667 * (8.0 + 2.0 * l)
}

/// The share of each Defense point a monster's hit loses, by
/// `d = monster level - player level`. At or below the player: retail
/// 1.20 tests (0.235 at the same level, 0.0085 less a level below). The
/// tests stop 10 levels below, so further down it is held at the -10 value,
/// 0.15 (**ours**). Above: 0.010 more a level (**ours**).
pub fn monster_hit_defense_share(d: i16) -> f64 {
    let d = f64::from(d);
    if d <= 0.0 {
        (0.235 + 0.0085 * d).max(0.15)
    } else {
        (0.235 + 0.010 * d).min(1.0)
    }
}

/// What a monster's hit is sized against (**ours**): the mitigation a
/// player of the monster's level in ordinary armor gets from a same-level
/// hit, so that player takes about 7% of max HP a swing. Never scaled by a
/// move's multiplier.
pub fn monster_armor_allowance(monster_level: i16) -> f64 {
    monster_hit_defense_share(0)
        * (ordinary_armor(monster_level) + player_vit_defense(monster_level))
}

/// Floor of a monster's hit on a player, as a share of the hit before
/// Defense (**ours**, sized to the retail 1.20 floor of 35-42 on a hit
/// of about 275).
pub const MONSTER_HIT_FLOOR: f64 = 0.15;

/// A monster's ordinary swing before mitigation, without the random
/// spread: what [`attack_calculate_base_damage`] centers on.
fn monster_normal_swing(attacker: &CombatView<'_>) -> f64 {
    physical_damage_scale(attacker.level.max(1))
        * (attacker.get_mod(Modifier::WeaponDamagePower)
            + 0.85 * attacker.get_mod(Modifier::Strength)
            + attacker.get_mod(Modifier::Attack))
}

/// A monster's physical hit of `amount` on a player, after the player's
/// Defense (armor, VIT, buffs):
/// `max(floor, hit + A - k x Defense)`, `floor = 0.15 x (hit + A)`, where
/// `hit` is `amount` without the VIT-only allowance of
/// [`monster_melee_power`] (so a same-level swing's `hit` is 7% of HP).
/// `A` is [`monster_armor_allowance`] and `k` [`monster_hit_defense_share`].
/// A hit smaller than the monster's normal swing (a multi-hit's piece, a
/// multiplier under 1) gets `A` and the Defense term in proportion, so it
/// isn't inflated on an unarmored player. The result is never less than
/// the same blow (as a share of HP) from a lower-level monster.
pub fn monster_hit_on_player(
    attacker: &CombatView<'_>,
    defender: &CombatView<'_>,
    amount: f64,
) -> f64 {
    if amount <= 0.0 {
        return 0.0;
    }
    // A monster without melee stats (a script-set hit) is sized against
    // what its fallback stats would swing for.
    let swing = match monster_normal_swing(attacker) {
        s if s > 0.0 => s,
        _ => monster_melee_power(attacker.level),
    };
    // The hit as a multiple of the monster's normal swing (a move's 1.8x,
    // a multi-hit's piece).
    let ratio = amount / swing;
    // Take the VIT-only allowance back out of the monster's stats (it
    // scaled with the move's multiplier): what's left is the 7%-of-HP hit.
    let vit_part = monster_melee_vit_allowance(attacker.level).min(swing);
    let hit = (amount - ratio * vit_part).max(0.0);
    let share = ratio.min(1.0);
    let defense = defender.get_mod(Modifier::Defense) + defender.get_mod(Modifier::ArmorDefense);
    let taken = |level: i16, hit: f64| {
        let before = hit + share * monster_armor_allowance(level);
        let k = monster_hit_defense_share(level - defender.level);
        (before - share * k * defense).max(MONSTER_HIT_FLOOR * before)
    };
    // Each Defense point counts for less against a lower monster (the
    // retail slope), so with far more Defense than the level's heavy armor
    // a lower monster could out-hit a higher one. It never does: the hit is
    // at least what the same blow from each lower level would be.
    let mut best = taken(attacker.level, hit);
    let per_hp = if attacker.level >= 1 {
        hit / player_base_hp(attacker.level).max(1.0)
    } else {
        0.0
    };
    for level in 1..attacker.level {
        best = best.max(taken(level, per_hp * player_base_hp(level)));
    }
    best
}

/// Floor of a monster's spell on a player, as a share of the spell before
/// mitigation (**ours**, the same as [`MONSTER_HIT_FLOOR`]).
pub const MONSTER_SPELL_FLOOR: f64 = 0.15;

/// A monster's magic damage of `amount` on a player (#865), after
/// `defense` (Defense + 0.67 x VIT + the element's resistance; armor never
/// counts: no 1.20 test measured armor against magic, so leaving it out is
/// **ours**): `max(0.15 x amount, amount - k x defense)`, with `k` the same
/// level-gap share as a melee hit ([`monster_hit_defense_share`]; using the
/// 1.20 physical slopes for magic is **ours**). Today's level modifier read
/// the gap backwards, so a caster a few levels below did nothing.
///
/// Never less than the same spell from a lower-level caster: with a big
/// resistance, a lower caster's shallower slope could otherwise out-hit a
/// higher one.
pub fn monster_spell_on_player(
    caster_level: i16,
    player_level: i16,
    amount: f64,
    defense: f64,
) -> f64 {
    if amount <= 0.0 {
        return 0.0;
    }
    let taken = |level: i16, amount: f64| {
        let k = monster_hit_defense_share(level - player_level);
        (amount - k * defense).max(MONSTER_SPELL_FLOOR * amount)
    };
    // A lower caster's version of the spell, scaled by the slowest-growing
    // spell curve (`4 x level + 20`, the potency spells'). Every monster
    // spell grows at least that fast with level (the swing-based moves
    // faster), so this never shrinks as the caster levels up.
    let per_base = amount / skill_level_base(caster_level);
    let mut best = taken(caster_level, amount);
    for level in 1..caster_level {
        best = best.max(taken(level, per_base * skill_level_base(level)));
    }
    best
}

pub fn calculate_spell_damage_taken(
    attacker: &CombatView<'_>,
    defender: &CombatView<'_>,
    action: &mut CommandResult,
) {
    let dmg_down = 1.0 - defender.get_mod(Modifier::DamageTakenDown) / 100.0;
    // An element's resistance is magic defense against that element
    // (Protect II adds 6.67 per point of potency to all six), mitigated
    // like Defense. Negative resistance adds damage. Armor never counts.
    let resistance = elemental_resistance(defender, action.action_property);
    let defense = defender.get_mod(Modifier::Defense)
        + 0.67 * defender.get_mod(Modifier::Vitality)
        + resistance;
    let pre = if defender.is_player && !attacker.is_player {
        monster_spell_on_player(
            attacker.level,
            defender.level,
            f64::from(action.amount),
            defense,
        )
    } else {
        let dlvl = defender.level - attacker.level;
        (action.amount as f64 - calculate_dlvl_modifier(dlvl) * defense).max(0.0)
    };
    action.amount = clamp_damage(pre);
    action.amount = clamp_damage(action.amount as f64 * dmg_down * damage_dealt_scale(attacker));
}

pub fn calculate_block_damage(defender: &CombatView<'_>, action: &mut CommandResult) {
    let percent_blocked = if defender.has_aegis_boon {
        1.0
    } else {
        defender.get_mod(Modifier::Block) * 0.002 + defender.get_mod(Modifier::Vitality) * 0.001
    };
    action.amount_mitigated = clamp_damage(action.amount as f64 * percent_blocked);
    action.amount = clamp_damage(action.amount as f64 * (1.0 - percent_blocked));
}

pub fn calculate_crit_damage(
    attacker: &CombatView<'_>,
    defender: &CombatView<'_>,
    action: &mut CommandResult,
) {
    let dlvl = (defender.level - attacker.level) as f64;
    let mut bonus = 0.04 * (dlvl * dlvl) - 2.0 * dlvl;
    bonus += 1.20;
    let bonus = bonus.clamp(1.15, 1.75);
    action.amount = clamp_damage(action.amount as f64 * bonus);
}

pub fn calculate_parry_damage(action: &mut CommandResult) {
    let percent_parry = 0.75;
    action.amount_mitigated = clamp_damage(action.amount as f64 * (1.0 - percent_parry));
    action.amount = clamp_damage(action.amount as f64 * percent_parry);
}

pub fn calculate_resist_damage(action: &mut CommandResult) {
    // Single=1, Double=2, Triple=3, Full=4 → 25% per tier.
    let tier = match action.hit_type {
        HitType::SingleResist => 1,
        HitType::DoubleResist => 2,
        HitType::TripleResist => 3,
        HitType::FullResist => 4,
        _ => 0,
    } as f64;
    // `percent_resist` is the share the defender shrugs off: a single
    // resist keeps 75% of the damage, a full resist none. (This used to
    // keep `percent_resist` itself, so a single resist dealt 25% and a
    // full resist 100%.)
    let percent_resist = 0.25 * tier;
    action.amount_mitigated = clamp_damage(action.amount as f64 * percent_resist);
    action.amount = clamp_damage(action.amount as f64 * (1.0 - percent_resist));
}

/// Stoneskin absorbs damage from `action.amount` and subtracts the absorbed
/// amount from the Stoneskin modifier. Mirrors `HandleStoneskin`.
pub fn handle_stoneskin(defender_mods: &mut ModifierMap, action: &mut CommandResult) {
    let stoneskin = defender_mods.get(Modifier::Stoneskin);
    let mitigation = (action.amount as f64).min(stoneskin);
    action.amount = clamp_damage(action.amount as f64 - mitigation);
    defender_mods.subtract(Modifier::Stoneskin, mitigation);
}

/// An aspected attacker (`Modifier::Aspect`, Man2g0's Spirit of the Wood)
/// deals damage of its current element, whatever the move's own property.
pub fn apply_aspect(attacker: &CombatView<'_>, action: &mut CommandResult) {
    let aspect = attacker.get_mod(Modifier::Aspect);
    if aspect > 0.0 && ward_for(ActionProperty::from_u16(aspect as u16)).is_some() {
        action.action_property = ActionProperty::from_u16(aspect as u16);
    }
}

/// The ward modifier that blocks an element, if it is one.
pub fn ward_for(property: ActionProperty) -> Option<Modifier> {
    Some(match property {
        ActionProperty::Fire => Modifier::FireWard,
        ActionProperty::Ice => Modifier::IceWard,
        ActionProperty::Wind => Modifier::WindWard,
        ActionProperty::Earth => Modifier::EarthWard,
        ActionProperty::Lightning => Modifier::LightningWard,
        ActionProperty::Water => Modifier::WaterWard,
        _ => return None,
    })
}

/// A ward absorbs damage of its element from `action.amount` and loses
/// what it absorbed; at 0 it is destroyed. Other elements pass through.
pub fn handle_ward(defender_mods: &mut ModifierMap, action: &mut CommandResult) {
    let Some(ward) = ward_for(action.action_property) else {
        return;
    };
    let pool = defender_mods.get(ward);
    if pool <= 0.0 {
        return;
    }
    let mitigation = (action.amount as f64).min(pool);
    action.amount = clamp_damage(action.amount as f64 - mitigation);
    defender_mods.subtract(ward, mitigation);
}

// ---------------------------------------------------------------------------
// Rate functions — return 0..=100.
// ---------------------------------------------------------------------------

pub fn get_hit_rate(
    attacker: &CombatView<'_>,
    defender: &CombatView<'_>,
    skill: Option<&BattleCommand>,
) -> f64 {
    let mut hit_rate = 80.0;
    // pmeteor uses a flat 80% whatever the levels, so a level 50 missed a
    // level 3 one swing in five and a level 10 hit a level 50 as often.
    // Each level of difference moves it 2%, between 20% and 95%.
    let dlvl = f64::from(attacker.level) - f64::from(defender.level);
    hit_rate += (2.0 * dlvl).clamp(-60.0, 15.0);
    let hit_buff = attacker.get_mod(Modifier::RawHitRate);
    let evade_buff = defender.get_mod(Modifier::RawEvadeRate);
    let accuracy_modifier = skill.map(|s| s.accuracy_modifier).unwrap_or(0.0) as f64;
    // Negative buffs (accuracy downs) count too.
    hit_rate += (hit_buff + accuracy_modifier).clamp(-100.0, 100.0);
    hit_rate -= evade_buff;
    // Statuses that move Accuracy or Evasion (Blind, Glare, Hawk's Eye,
    // Minuet of Rigor) shift the rate on top of the level gap.
    hit_rate += HIT_RATE_PER_ACCURACY
        * (attacker.status_delta(Modifier::Accuracy) - defender.status_delta(Modifier::Evasion));
    hit_rate.clamp(0.0, 100.0)
}

pub fn get_parry_rate(defender: &CombatView<'_>, action: &CommandResult) -> f64 {
    // Shield prevents parry; can't parry from the rear.
    if defender.get_mod(Modifier::CanBlock) != 0.0 || action.param == HitDirection::REAR.bits() {
        return 0.0;
    }
    let mut parry = 10.0;
    parry += defender.get_mod(Modifier::Parry) * 0.1;
    parry + defender.get_mod(Modifier::RawParryRate)
}

pub fn get_crit_rate(
    attacker: &CombatView<'_>,
    action: &CommandResult,
    skill: Option<&BattleCommand>,
) -> f64 {
    if action.action_type == ActionType::Status {
        return 0.0;
    }
    let mut crit = 10.0;
    crit += 0.16 * skill.map(|s| s.bonus_crit_rate).unwrap_or(0.0) as f64;
    crit + attacker.get_mod(Modifier::RawCritRate)
}

/// How far statuses move a spell's resist chance, in percent: up with the
/// target's MagicEvasion, down with the caster's MagicAccuracy.
pub fn magic_resist_shift(attacker: &CombatView<'_>, defender: &CombatView<'_>) -> f64 {
    RESIST_RATE_PER_MAGIC_ACCURACY
        * (defender.status_delta(Modifier::MagicEvasion)
            - attacker.status_delta(Modifier::MagicAccuracy))
}

pub fn get_resist_rate(
    attacker: &CombatView<'_>,
    defender: &CombatView<'_>,
    action: &CommandResult,
) -> f64 {
    let is_spell = action.command_type == CommandType::SPELL;
    let is_ele = matches!(
        action.action_property,
        ActionProperty::Fire
            | ActionProperty::Ice
            | ActionProperty::Wind
            | ActionProperty::Earth
            | ActionProperty::Lightning
            | ActionProperty::Water
            | ActionProperty::Astral
            | ActionProperty::Umbral
    );
    if !is_spell && !is_ele {
        return 0.0;
    }
    (15.0 + defender.get_mod(Modifier::RawResistRate) + magic_resist_shift(attacker, defender))
        .clamp(0.0, 100.0)
}

pub fn get_block_rate(
    attacker: &CombatView<'_>,
    defender: &CombatView<'_>,
    action: &CommandResult,
) -> f64 {
    // Need a shield, can't block from rear.
    if defender.get_mod(Modifier::CanBlock) == 0.0 || action.param == HitDirection::REAR.bits() {
        return 0.0;
    }
    let dlvl = (defender.level - attacker.level) as f64;
    let mut block = 2.5 * dlvl + 5.0;
    block += defender.get_mod(Modifier::Dexterity) * 0.1;
    block += defender.get_mod(Modifier::BlockRate) * 0.2;
    block.min(25.0) + defender.get_mod(Modifier::RawBlockRate)
}

// ---------------------------------------------------------------------------
// Try-* hit probes — roll, set hit type + damage, report whether it fired.
// ---------------------------------------------------------------------------

pub fn try_miss(
    attacker: &CombatView<'_>,
    defender: &CombatView<'_>,
    skill: Option<&BattleCommand>,
    action: &mut CommandResult,
    rng: &mut dyn Rng,
) -> bool {
    // `calc_rates` filled the rate; status hooks may have moved it since
    // (Paralysis, Presence of Mind), so roll against what's on the action.
    let _ = (attacker, defender, skill);
    let roll = rng.next_f64() * 100.0;
    if roll >= action.hit_rate {
        action.hit_type = HitType::Miss;
        action.amount_mitigated = action.amount;
        action.amount = 0;
        return true;
    }
    false
}

pub fn try_crit(
    attacker: &CombatView<'_>,
    defender: &CombatView<'_>,
    skill: Option<&BattleCommand>,
    action: &mut CommandResult,
    rng: &mut dyn Rng,
) -> bool {
    let roll = rng.next_f64() * 100.0;
    if roll <= action.crit_rate {
        action.hit_type = HitType::Crit;
        calculate_crit_damage(attacker, defender, action);
        return true;
    }
    // Keep the skill's rate fresh.
    let _ = get_crit_rate(attacker, action, skill);
    false
}

pub fn try_resist(action: &mut CommandResult, rng: &mut dyn Rng) -> bool {
    let mut rate = action.resist_rate;
    let mut i: i32 = -1;
    while rng.next_f64() * 100.0 <= rate && i < 4 {
        rate /= 2.0;
        i += 1;
    }
    if i != -1 {
        action.hit_type = match i {
            0 => HitType::SingleResist,
            1 => HitType::DoubleResist,
            2 => HitType::TripleResist,
            _ => HitType::FullResist,
        };
        calculate_resist_damage(action);
        return true;
    }
    false
}

pub fn try_block(defender: &CombatView<'_>, action: &mut CommandResult, rng: &mut dyn Rng) -> bool {
    if rng.next_f64() * 100.0 <= action.block_rate {
        action.hit_type = HitType::Block;
        calculate_block_damage(defender, action);
        return true;
    }
    false
}

pub fn try_parry(action: &mut CommandResult, rng: &mut dyn Rng) -> bool {
    if rng.next_f64() * 100.0 <= action.parry_rate {
        action.hit_type = HitType::Parry;
        calculate_parry_damage(action);
        return true;
    }
    false
}

// ---------------------------------------------------------------------------
// Rate calc — mirror of CommandResult.CalcRates.
// ---------------------------------------------------------------------------

pub fn calc_rates(
    attacker: &CombatView<'_>,
    defender: &CombatView<'_>,
    skill: Option<&BattleCommand>,
    action: &mut CommandResult,
) {
    action.hit_rate = get_hit_rate(attacker, defender, skill);
    action.crit_rate = get_crit_rate(attacker, action, skill);
    action.block_rate = get_block_rate(attacker, defender, action);
    action.parry_rate = get_parry_rate(defender, action);
    action.resist_rate = get_resist_rate(attacker, defender, action);
}

// ---------------------------------------------------------------------------
// Hit-effect painters — build the bitfield on `action.effect_id`.
// ---------------------------------------------------------------------------

pub fn set_hit_effect_physical(
    defender: &CombatView<'_>,
    skill: Option<&mut BattleCommand>,
    action: &mut CommandResult,
) {
    let mut effect = HitEffect::HIT_EFFECT_TYPE;

    if action.hit_type == HitType::Crit {
        effect |= HitEffect::CRITICAL_HIT;
    } else {
        let percent_dealt = 100.0 * action.amount as f64 / defender.max_hp.max(1) as f64;
        if percent_dealt > 10.0 {
            effect |= HitEffect::RECOIL_LV3;
        } else if percent_dealt > 5.0 {
            effect |= HitEffect::RECOIL_LV2;
        }
    }

    effect |= physical_hit_effect(action.hit_type);

    if let Some(skill) = skill
        && skill.is_combo
        && action.action_landed()
        && !skill.combo_effect_added
    {
        // combo_step << 15 lines up with SKILL_COMBO{1,2,3,4}.
        let combo_bit = (skill.combo_step.max(0) as u32) << 15;
        effect |= HitEffect::from(combo_bit);
        skill.combo_effect_added = true;
    }

    if action.hit_type as u16 >= HitType::Parry as u16 {
        if defender.has_protect {
            effect |= HitEffect::PROTECT;
        }
        if defender.has_stoneskin {
            effect |= HitEffect::STONESKIN;
        }
    }

    action.effect_id = effect.bits();
}

pub fn set_hit_effect_spell(
    defender: &CombatView<'_>,
    skill: Option<&mut BattleCommand>,
    action: &mut CommandResult,
) {
    let mut effect = HitEffect::MAGIC_EFFECT_TYPE;
    effect |= magical_hit_effect(action.hit_type);

    if let Some(skill) = skill
        && skill.is_combo
        && !skill.combo_effect_added
    {
        let combo_bit = (skill.combo_step.max(0) as u32) << 15;
        effect |= HitEffect::from(combo_bit);
        skill.combo_effect_added = true;
    }

    if action.action_landed() && defender.has_shell {
        effect |= HitEffect::MAGIC_SHELL;
    }
    action.effect_id = effect.bits();
}

pub fn set_hit_effect_heal(action: &mut CommandResult) {
    let mut effect = HitEffect::MAGIC_EFFECT_TYPE | HitEffect::HEAL;
    effect |= HitEffect::RECOIL_LV3;
    action.effect_id = effect.bits();
}

pub fn set_hit_effect_status(skill: &BattleCommand, action: &mut CommandResult) {
    let effect = HitEffect::STATUS_EFFECT_TYPE.bits() | skill.status_id;
    action.effect_id = effect;
    action.hit_type = HitType::Hit;
}

// ---------------------------------------------------------------------------
// Full hit chains — mirror FinishAction* without doing DB/packet work.
// The returned `DamageRequest` tells the caller (game loop) what HP delta
// to apply and whether to trigger hate.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct DamageRequest {
    pub target_actor_id: u32,
    pub amount: u16,
    pub enmity: u16,
}

#[derive(Debug, Clone, Copy)]
pub struct HealRequest {
    pub target_actor_id: u32,
    pub amount: u16,
}

pub fn finish_action_physical(
    attacker: &CombatView<'_>,
    defender: &CombatView<'_>,
    defender_mods: &mut ModifierMap,
    mut skill: Option<&mut BattleCommand>,
    action: &mut CommandResult,
    results: &mut CommandResultContainer,
    rng: &mut dyn Rng,
) -> Option<DamageRequest> {
    apply_aspect(attacker, action);
    if !try_miss(attacker, defender, skill.as_deref(), action, rng) {
        handle_stoneskin(defender_mods, action);
        handle_ward(defender_mods, action);

        if !try_crit(attacker, defender, skill.as_deref(), action, rng)
            && !try_block(defender, action, rng)
            && !try_parry(action, rng)
        {
            action.hit_type = HitType::Hit;
        }
    }

    let multi_hit = matches!(skill.as_deref(), Some(s) if s.num_hits > 1);
    if multi_hit && action.hit_num == 1 {
        // Add the "You use [command] on [target]" preamble. The row's
        // target is the [target] in that text (the attacker read "on you").
        results.add_action(CommandResult {
            target_actor_id: defender.actor_id,
            world_master_text_id: 30441,
            effect_id: 0,
            hit_num: 1,
            ..Default::default()
        });
    }

    action.world_master_text_id = if multi_hit {
        multi_hit_text_id(action.hit_type)
    } else {
        physical_hit_text_id(action.hit_type)
    };

    set_hit_effect_physical(defender, skill.as_deref_mut(), action);
    calculate_physical_damage_taken(attacker, defender, action);

    let enmity_mod = skill.as_deref().map(|s| s.enmity_modifier).unwrap_or(1.0) as f64;
    action.enmity =
        ((action.enmity as f64) * enmity_mod * enmity_scale(attacker)).min(u16::MAX as f64) as u16;

    let request = if defender.actor_id == 0 {
        None
    } else {
        Some(DamageRequest {
            target_actor_id: defender.actor_id,
            amount: action.amount,
            enmity: action.enmity,
        })
    };

    results.add_action(action.clone());
    request
}

/// The attacker's `Enmity` modifier as a percent on the enmity it makes
/// (Maddening Potion +100, Nerve Drops -80, gear "Enmity -20").
pub fn enmity_scale(attacker: &CombatView<'_>) -> f64 {
    (1.0 + attacker.get_mod(Modifier::Enmity) / 100.0).max(0.0)
}

pub fn finish_action_spell(
    attacker: &CombatView<'_>,
    defender: &CombatView<'_>,
    defender_mods: &mut ModifierMap,
    skill: Option<&mut BattleCommand>,
    action: &mut CommandResult,
    results: &mut CommandResultContainer,
    rng: &mut dyn Rng,
) -> Option<DamageRequest> {
    // C# calls HandleStoneskin twice — once pre-resist, once post. We
    // preserve the double-apply because the second hit will be a no-op
    // if the first consumed the pool.
    apply_aspect(attacker, action);
    handle_stoneskin(defender_mods, action);
    handle_ward(defender_mods, action);

    if !try_resist(action, rng) && !try_crit(attacker, defender, skill.as_deref(), action, rng) {
        action.hit_type = HitType::Hit;
    }

    action.world_master_text_id = magical_hit_text_id(action.hit_type);
    set_hit_effect_spell(defender, skill, action);

    handle_stoneskin(defender_mods, action);
    calculate_spell_damage_taken(attacker, defender, action);
    action.enmity = ((action.enmity as f64) * enmity_scale(attacker)).min(u16::MAX as f64) as u16;

    results.add_action(action.clone());
    if defender.actor_id == 0 {
        None
    } else {
        Some(DamageRequest {
            target_actor_id: defender.actor_id,
            amount: action.amount,
            enmity: action.enmity,
        })
    }
}

pub fn finish_action_heal(
    _caster: &CombatView<'_>,
    target: &CombatView<'_>,
    action: &mut CommandResult,
    results: &mut CommandResultContainer,
) -> HealRequest {
    set_hit_effect_heal(action);
    results.add_action(action.clone());
    HealRequest {
        target_actor_id: target.actor_id,
        amount: action.amount,
    }
}

/// Try to apply a status as a side effect of a command. Returns `true` if
/// the status should be added by the caller — we just report the roll.
pub fn try_status(
    attacker: &CombatView<'_>,
    defender: &CombatView<'_>,
    action: &CommandResult,
    skill: &BattleCommand,
    rng: &mut dyn Rng,
) -> bool {
    if skill.status_id == 0 {
        return false;
    }
    if !action.action_landed() {
        return false;
    }
    // C# compares NextDouble() (0..1) to statusChance directly — values above
    // 1.0 are effectively "always lands". Match that.
    let mut chance = skill.status_chance as f64;
    // A spell's ailment lands more often on a target with its magic evasion
    // lowered (Stone) and from a caster with Minuet. Only chances below
    // "always" move, so trait-unlocked statuses (chance 0) stay off.
    if skill.command_type == CommandType::SPELL && chance > 0.0 && chance < 1.0 {
        chance = (chance - magic_resist_shift(attacker, defender) / 100.0).clamp(0.0, 1.0);
    }
    rng.next_f64() < chance
}

pub fn finish_action_status(
    skill: &BattleCommand,
    action: &mut CommandResult,
    results: &mut CommandResultContainer,
) {
    set_hit_effect_status(skill, action);
    results.add_action(action.clone());
}

// ---------------------------------------------------------------------------
// Position helpers.
// ---------------------------------------------------------------------------

pub fn hit_dir_to_position(dir: HitDirection) -> super::command::BattleCommandPositionBonus {
    use super::command::BattleCommandPositionBonus as P;
    if dir.contains(HitDirection::FRONT) {
        P::Front
    } else if dir.contains(HitDirection::RIGHT) || dir.contains(HitDirection::LEFT) {
        P::Flank
    } else if dir.contains(HitDirection::REAR) {
        P::Rear
    } else {
        P::None
    }
}

// ---------------------------------------------------------------------------
// AttackUtils — auto-attack damage.
//
// Meteor's committed C# (`AttackUtils.cs::CalculateBaseDamage`) is a true
// placeholder: `Random.Next(10) * 10` — 0..=90 regardless of attacker or
// weapon. Now that the stat pipeline produces real STR + Attack +
// WeaponDamagePower, we replace that with the formula Meteor's
// `weaponskill.lua::CalculateDamage` *sketched out but left commented*:
//
//     base = basePotency + (0.85 * cappedStr) + (0.65 * cappedSec);
//     dev  = 0.96 + (math.random() * 0.08);   -- "~8% max deviation"
//     base = clamp(base * dev, 1, 9999);
//
// For auto-attacks, `basePotency` ≈ the weapon's raw `damagePower` and
// `cappedSec` is the class's secondary stat. Since we don't yet track
// per-class secondary caps or stat caps (Meteor never finished that
// pass either), this implementation substitutes the derived `Attack`
// modifier in place of `(0.65 * cappedSec)` — Attack is populated by
// baseline + gear paramBonus + STR derivation, so it already carries
// the "all the physical-hit contributors" summary the formula wants.
//
// **Pre-mitigation output.** The pipeline's
// `calculate_physical_damage_taken` then subtracts `dlvl × defender
// Defense` to get the final on-wire amount.
//
// Note on the `* 8` vs `* 0.08` typo: Meteor's commented-out Lua reads
// `0.96 + (math.random() * 8)` which expands to 0.96..=8.96 — an 800%
// damage swing that would immediately blow past the `clamp(_, 1, 9999)`
// ceiling in ~100% of cases. The comment *above* the formula says
// "The maximum deviation for weaponskills is ~8%", so the `* 8` is a
// clear typo for `* 0.08`. We use the corrected 0.96..=1.04 range.
// ---------------------------------------------------------------------------

/// The share of `WeaponDamagePower + 0.85 × STR + Attack` a physical hit
/// deals, fitted to retail 1.23b captures: a level 27 gladiator's swing on a
/// level 30 monster did 18-23 and a level 26 marauder's 42-53, where the
/// unscaled sum (with the monster's Defense) gave about 3x that. Monster
/// melee stats ([`monster_melee_stats`]) are sized against it.
pub const PHYSICAL_DAMAGE_SCALE: f64 = 0.4;

/// How much [`PHYSICAL_DAMAGE_SCALE`] grows per level above 30. Retail
/// monster HP rises about 4.4x from level 30 to 50 (723 to ~3200) and a
/// level 50 pugilist's swing was 106-296 (median 165, war_quest_update2
/// capture), but the placeholder stat curve only doubles a hit over those
/// levels: without this a level 50 swing took 2-4% of a same-level monster.
pub const PHYSICAL_SCALE_PER_LEVEL_OVER_30: f64 = 0.02;

/// The physical scale at an attacker's level: 0.4 to level 30, then +2% a
/// level (x1.4 at 50).
pub fn physical_damage_scale(level: i16) -> f64 {
    let over = f64::from((level - 30).max(0));
    PHYSICAL_DAMAGE_SCALE * (1.0 + PHYSICAL_SCALE_PER_LEVEL_OVER_30 * over)
}

pub fn attack_calculate_base_damage(attacker: &CombatView<'_>, rng: &mut dyn Rng) -> i32 {
    let str_v = attacker.get_mod(Modifier::Strength);
    let attack_v = attacker.get_mod(Modifier::Attack);
    let weapon_dmg = attacker.get_mod(Modifier::WeaponDamagePower);
    let base = (weapon_dmg + 0.85 * str_v + attack_v) * physical_damage_scale(attacker.level);
    let dev = 0.96 + rng.next_f64() * 0.08;
    ((base * dev).round() as i32).clamp(1, 9999)
}

/// How much a status that adds auto-attack hits (Spinning Heel: fists 2 -> 3)
/// grows one swing. `total_hits` is the actor's HitCount and `bonus_hits`
/// the share statuses/gear put on top of the weapon's own count. The swing
/// is balanced per weapon, so the weapon's own hits are 1.0 and every extra
/// hit adds its share: 3 of 2 = 1.5.
pub fn auto_attack_hit_multiplier(total_hits: f64, bonus_hits: f64) -> f64 {
    let total = total_hits.max(1.0);
    let base = (total - bonus_hits).max(1.0);
    (total / base).max(1.0)
}

/// A player's max HP before gear, fitted to retail 1.23b captures: 126 at
/// level 3, 148 at 5, 758 at 26 and 750 at 27 (2634 at 50 with gear).
pub fn player_base_hp(level: i16) -> f64 {
    let l = f64::from(level.max(1));
    (110.0 + 3.5 * l + 0.82 * l * l).round()
}

/// A monster's max HP at `level`: the curve the open-world spawn groups use
/// (`tools/world_spawns/generate.py` `hp_curve`), the median retail 1.23b
/// capture value per level (`tools/world_spawns/data/xivl_mob_level_hp.csv`),
/// log-linear between them and past the last two. 80 at 1, 210 at 10, 723 at
/// 30, 1946 at 41. The level 25-39 points come mostly from the retail
/// `party_battle_leve` capture, whose eight level 30 leve targets had 550 and
/// 770 HP.
pub fn monster_base_hp(level: i16) -> u32 {
    const PTS: [(f64, f64); 41] = [
        (1.0, 80.0),
        (2.0, 89.0),
        (3.0, 99.0),
        (4.0, 91.0),
        (5.0, 102.0),
        (6.0, 136.0),
        (7.0, 127.0),
        (8.0, 169.0),
        (9.0, 189.0),
        (10.0, 210.0),
        (11.0, 194.0),
        (12.0, 258.0),
        (13.0, 285.0),
        (14.0, 262.0),
        (15.0, 288.0),
        (16.0, 380.0),
        (17.0, 338.0),
        (18.0, 361.0),
        (19.0, 385.0),
        (21.0, 437.0),
        (22.0, 466.0),
        (23.0, 497.0),
        (24.0, 530.0),
        (25.0, 565.0),
        (26.0, 603.0),
        (27.0, 773.0),
        (28.0, 633.0),
        (29.0, 735.0),
        (30.0, 723.0),
        (31.0, 1007.0),
        (32.0, 897.0),
        (36.0, 1077.0),
        (39.0, 1711.0),
        (41.0, 1946.0),
        (67.0, 8373.0),
        (76.0, 10693.0),
        (78.0, 11703.0),
        (80.0, 15343.0),
        (81.0, 16027.0),
        (84.0, 18223.0),
        (88.0, 21501.0),
    ];
    let l = f64::from(level.max(1));
    if l <= PTS[0].0 {
        return PTS[0].1 as u32;
    }
    let lerp = |(l0, h0): (f64, f64), (l1, h1): (f64, f64)| {
        let t = (l - l0) / (l1 - l0);
        (h0.ln() + t * (h1.ln() - h0.ln())).exp().round() as u32
    };
    match PTS.windows(2).find(|w| w[0].0 <= l && l <= w[1].0) {
        Some(w) => lerp(w[0], w[1]),
        None => lerp(PTS[PTS.len() - 2], PTS[PTS.len() - 1]),
    }
}

/// What a monster's melee swing should deal to a same-level player before
/// Defense: about 7% of that player's HP (retail: a level 30 monster hit a
/// level 27 gladiator with 750 HP for 56-63), plus what the player's own
/// Defense takes off at the same level.
///
/// The `1.5 + 0.3 x level` part ([`monster_melee_vit_allowance`]) is that
/// Defense: what VIT alone takes off at the same level. A hit on a player
/// swaps it for [`monster_armor_allowance`] (#863); hits on allies and
/// other NPCs keep it.
pub fn monster_melee_power(level: i16) -> f64 {
    0.07 * player_base_hp(level) + monster_melee_vit_allowance(level)
}

/// The VIT-only allowance in [`monster_melee_power`].
pub fn monster_melee_vit_allowance(level: i16) -> f64 {
    1.5 + 0.3 * f64::from(level.max(1))
}

/// Fallback melee stats for a monster with none of its own: WeaponDamagePower,
/// Strength, Attack and Defense. The first three split
/// [`monster_melee_power`] a quarter, a half and a quarter (after
/// [`physical_damage_scale`]), so its weaponskills, which scale off its own
/// hit, keep their size. Defense equals the level: with the full level
/// modifier a level 30 monster takes about 30 off a level 27 player's hit,
/// which brings the gladiator's 47 down to the retail 18-23.
pub fn monster_melee_stats(level: i16) -> [(Modifier, f64); 4] {
    let t = monster_melee_power(level) / physical_damage_scale(level.max(1));
    [
        (Modifier::WeaponDamagePower, (0.25 * t).round()),
        (Modifier::Strength, (0.5 * t / 0.85).round()),
        (Modifier::Attack, (0.25 * t).round()),
        (Modifier::Defense, f64::from(level.max(1))),
    ]
}

pub fn attack_calculate_damage(
    attacker: &CombatView<'_>,
    _defender: &CombatView<'_>,
    rng: &mut dyn Rng,
) -> i32 {
    attack_calculate_base_damage(attacker, rng)
}

// ---------------------------------------------------------------------------
// Skill power (seed 291).
//
// Stat-scaled skills (spells, cures, a few abilities) carry a 1.x potency
// (1000 = 1.0x) and up to two stats with weights:
//
//     amount = potency / 1000 * (4 * level + 20 + mod1 * stat1 + mod2 * stat2)
//
// The level term is fitted to retail captures: a level 26-27 Cure (1000,
// MND x 0.2) healed 151-166 and Second Wind (1550, INT x 0.5) about 205.
// Physical skills deal a multiple of the user's own auto-attack hit, fitted
// per skill from the same captures (Fast Blade 3.1x for a gladiator, Heavy
// Swing 1.8x for a marauder); skills with no capture use 2.5x. A monster's
// moves use MONSTER_SKILL_MULTIPLIER instead. Both get the usual +-4% swing
// and then the defender's mitigation.
// ---------------------------------------------------------------------------

/// Default weapon-skill multiplier for players' physical skills with no
/// fitted value.
pub const DEFAULT_PHYSICAL_SKILL_MULTIPLIER: f64 = 2.5;

/// Default multiplier for a monster's move (`job` 0) with no value of its
/// own (#835). Retail 1.23b captures: level 30 monsters' Head Butt hit for
/// 81-103 against swings of 43-59 from the same monsters, Hoofkick 49
/// against 29, so about 1.7-1.9x a swing. Boss and primal moves keep
/// their own values in `server_battle_commands`.
pub const MONSTER_SKILL_MULTIPLIER: f64 = 1.8;

/// TP a monster banks per landed swing (#835): +300 on 39 of 40 landed
/// swings in the retail captures, whatever the swing delay. Players bank
/// delay-seconds x 100.
pub const MONSTER_TP_PER_SWING: i32 = 300;

fn stat_modifier(stat: i8) -> Option<Modifier> {
    Some(match stat {
        1 => Modifier::Strength,
        2 => Modifier::Vitality,
        3 => Modifier::Dexterity,
        4 => Modifier::Intelligence,
        5 => Modifier::Mind,
        6 => Modifier::Piety,
        _ => return None,
    })
}

/// The level part of a stat-scaled skill's power.
pub fn skill_level_base(level: i16) -> f64 {
    4.0 * f64::from(level.max(1)) + 20.0
}

/// The pre-mitigation amount of a damage or healing skill, or `None` when
/// the skill has no power data (callers then keep `base_potency`).
pub fn skill_amount(
    attacker: &CombatView<'_>,
    skill: &BattleCommand,
    rng: &mut dyn Rng,
) -> Option<u16> {
    let dev = 0.96 + rng.next_f64() * 0.08;
    if skill.magic_potency > 0 {
        let mut base = skill_level_base(attacker.level);
        for (stat, weight) in [
            (skill.main_stat, skill.main_stat_mod),
            (skill.second_stat, skill.second_stat_mod),
        ] {
            if let Some(m) = stat_modifier(stat) {
                base += f64::from(weight) * attacker.get_mod(m);
            }
        }
        let amount = f64::from(skill.magic_potency) / 1000.0 * base * dev;
        return Some(amount.round().clamp(1.0, 9999.0) as u16);
    }
    // A magic move with no magic potency but a damage multiplier (the
    // monster moves) scales off the user's own hit like a physical one;
    // magic defense, not physical, still mitigates it.
    let magic_by_hit = skill.action_type == ActionType::Magic && skill.damage_multiplier > 0.0;
    if skill.action_type == ActionType::Physical || magic_by_hit {
        let mult = if skill.damage_multiplier > 0.0 {
            f64::from(skill.damage_multiplier)
        } else if skill.job == 0 {
            MONSTER_SKILL_MULTIPLIER
        } else {
            DEFAULT_PHYSICAL_SKILL_MULTIPLIER
        };
        let hit = f64::from(attack_calculate_base_damage(attacker, rng));
        return Some((hit * mult).round().clamp(1.0, 9999.0) as u16);
    }
    None
}

// ---------------------------------------------------------------------------
// EXP helpers.
// ---------------------------------------------------------------------------

/// Port of `GetBaseEXP`. `party_member_count` is 1 when solo and the group
/// size otherwise — the C# party_modifier is 0.667 for 2+ members.
pub fn get_base_exp(player_level: i16, mob_level: i16, party_member_count: usize) -> u16 {
    let dlvl = mob_level as i32 - player_level as i32;
    if dlvl <= -20 {
        return 0;
    }
    let base_level = player_level
        .min(mob_level)
        .max(1)
        .min(BASE_EXP.len() as i16) as usize;
    let base_exp = BASE_EXP[base_level - 1] as f64;

    let mut dlvl_modifier = 1.0;
    if dlvl >= 0 {
        dlvl_modifier += 0.2 * dlvl as f64;
    } else {
        dlvl_modifier += 0.1 * dlvl as f64 + 0.0025 * (dlvl * dlvl) as f64;
    }

    let party_modifier = if party_member_count <= 1 { 1.0 } else { 0.667 };
    (base_exp * dlvl_modifier * party_modifier).clamp(0.0, u16::MAX as f64) as u16
}

pub fn get_link_bonus(link_count: u16) -> u8 {
    match link_count {
        0 => 0,
        1 => 25,
        2 => 50,
        3 => 75,
        _ => 100,
    }
}

pub fn get_chain_bonus(tier: u16) -> u8 {
    match tier {
        0 => 0,
        1 => 20,
        2 => 25,
        3 => 30,
        4 => 40,
        _ => 50,
    }
}

pub fn get_chain_time_limit(tier: u16) -> u8 {
    match tier {
        0 => 100,
        1 => 80,
        2 => 60,
        3 => 20,
        _ => 10,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// The same values `tools/world_spawns/generate.py`'s `hp_curve` gives
    /// the open-world spawn groups (#824).
    #[test]
    fn monster_base_hp_matches_the_spawn_group_curve() {
        for (level, hp) in [
            (1, 80),
            (10, 210),
            (15, 288),
            (20, 410),
            (30, 723),
            (35, 1029),
            (40, 1825),
            (45, 2436),
            (50, 3225),
        ] {
            assert_eq!(monster_base_hp(level), hp, "level {level}");
        }
        assert_eq!(monster_base_hp(0), 80);
    }

    fn zero_mods() -> ModifierMap {
        ModifierMap::default()
    }

    fn stub_view<'a>(
        level: i16,
        max_hp: i16,
        mods: &'a ModifierMap,
        actor_id: u32,
    ) -> CombatView<'a> {
        CombatView {
            actor_id,
            level,
            max_hp,
            mods,
            status: no_status(),
            has_aegis_boon: false,
            has_protect: false,
            has_shell: false,
            has_stoneskin: false,
            is_player: false,
        }
    }

    #[test]
    fn hit_rate_follows_the_level_gap() {
        let m = zero_mods();
        let rate = |a: i16, d: i16| {
            get_hit_rate(&stub_view(a, 100, &m, 1), &stub_view(d, 100, &m, 2), None)
        };
        assert_eq!(rate(20, 20), 80.0);
        assert_eq!(rate(22, 20), 84.0);
        assert_eq!(rate(50, 3), 95.0);
        assert_eq!(rate(10, 50), 20.0);
        let mut blind = zero_mods();
        blind.set(Modifier::RawHitRate, -30.0);
        assert_eq!(
            get_hit_rate(
                &stub_view(20, 100, &blind, 1),
                &stub_view(20, 100, &m, 2),
                None
            ),
            50.0
        );
    }

    #[test]
    fn dlvl_modifier_clamps() {
        assert!((calculate_dlvl_modifier(0) - 0.225).abs() < 1e-6);
        assert!((calculate_dlvl_modifier(2) - 0.925).abs() < 1e-6);
        // +3 gives 0.35*3 + 0.225 = 1.275 -> clamped to 1.0.
        assert!((calculate_dlvl_modifier(3) - 1.0).abs() < 1e-6);
        assert!((calculate_dlvl_modifier(-50) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn stoneskin_absorbs_damage() {
        let mut mods = ModifierMap::default();
        mods.set(Modifier::Stoneskin, 30.0);
        let mut action = CommandResult::for_target(1, 0, 0);
        action.amount = 100;
        handle_stoneskin(&mut mods, &mut action);
        assert_eq!(action.amount, 70);
        assert_eq!(mods.get(Modifier::Stoneskin), 0.0);
    }

    #[test]
    fn stoneskin_caps_at_pool() {
        let mut mods = ModifierMap::default();
        mods.set(Modifier::Stoneskin, 200.0);
        let mut action = CommandResult::for_target(1, 0, 0);
        action.amount = 50;
        handle_stoneskin(&mut mods, &mut action);
        assert_eq!(action.amount, 0);
        assert_eq!(mods.get(Modifier::Stoneskin), 150.0);
    }

    // ----- A monster's hit on a player (#863) -----------------------------

    fn monster_mods(level: i16) -> ModifierMap {
        let mut m = zero_mods();
        for (k, v) in monster_melee_stats(level) {
            m.set(k, v);
        }
        m
    }

    fn player_mods(level: i16, armor: f64) -> ModifierMap {
        let mut m = zero_mods();
        m.set(Modifier::Defense, player_vit_defense(level));
        m.set(Modifier::ArmorDefense, armor);
        m
    }

    /// The monster's hit of `mult` times its normal swing on the player.
    fn monster_hits(ml: i16, pl: i16, defense: &ModifierMap, mult: f64) -> f64 {
        let atk_mods = monster_mods(ml);
        let atk = stub_view(ml, 1000, &atk_mods, 0x4000_0001);
        let mut def = stub_view(pl, 1000, defense, 1);
        def.is_player = true;
        monster_hit_on_player(&atk, &def, mult * monster_normal_swing(&atk))
    }

    /// Today's formula, for the pairs that keep it.
    fn old_taken(amount: f64, atk_level: i16, def_level: i16, defense: f64) -> f64 {
        (amount - calculate_dlvl_modifier(def_level - atk_level) * defense).max(0.0)
    }

    #[test]
    fn monster_hit_on_player_sizes() {
        let hp = |l| player_base_hp(l);
        for l in [1i16, 3, 5, 10, 20, 30, 40, 50] {
            let at = |armor: f64| monster_hits(l, l, &player_mods(l, armor), 1.0) / hp(l);
            let (none, ord) = (at(0.0), at(ordinary_armor(l)));
            // ordinary armor for the level: about 7% of max HP a swing
            assert!((0.06..=0.08).contains(&ord), "L{l} ordinary {ord}");
            // no armor takes more, more armor less, never 0
            assert!(none > ord + 0.02, "L{l} none {none} ord {ord}");
            assert!(at(2.0 * ordinary_armor(l)) < ord, "L{l} heavy");
            assert!(at(5000.0) > 0.0, "L{l} floor");
        }
        // the retail 1.23b case: a level 30 monster on a level 27 gladiator
        // in ordinary armor, swings 56-63 and moves about 1.8x a swing
        let gla = player_mods(27, ordinary_armor(27));
        let swing = monster_hits(30, 27, &gla, 1.0);
        let mv = monster_hits(30, 27, &gla, MONSTER_SKILL_MULTIPLIER);
        // (today 68; ours 63-68 by how much VIT the class has)
        assert!((52.0..=70.0).contains(&swing), "{swing}");
        assert!((1.6..=2.0).contains(&(mv / swing)), "{mv} / {swing}");
    }

    #[test]
    fn monster_hit_never_shrinks_as_the_monster_levels_up() {
        for pl in (10i16..=50).step_by(5) {
            for d in (0..=1000).step_by(25) {
                let def = player_mods(pl, 0.0);
                let mut def = def.clone();
                def.set(Modifier::ArmorDefense, f64::from(d));
                let mut last = 0.0;
                for ml in 1..=(pl + 10).min(60) {
                    let v = monster_hits(ml, pl, &def, 1.0);
                    // (one HP: the monster stats are whole numbers)
                    assert!(v >= last - 1.0, "P{pl} D{d}: L{ml} {v} < {last}");
                    last = v;
                }
            }
        }
    }

    #[test]
    fn monster_hits_fall_off_gradually_below_the_player() {
        for pl in [20i16, 30, 40, 50] {
            let def = player_mods(pl, ordinary_armor(pl));
            let same = monster_hits(pl, pl, &def, 1.0);
            let three = monster_hits(pl - 3, pl, &def, 1.0);
            let ten = monster_hits(pl - 10, pl, &def, 1.0);
            assert!(three > 0.6 * same, "P{pl} -3 {three} vs {same}");
            assert!(ten > 0.2 * same && ten < three, "P{pl} -10 {ten}");
        }
    }

    /// Below the 1.20 tests' range (10 levels down) the slope is held, so a
    /// far lower monster still lands a small hit: a level 30 monster on a
    /// level 50 player in ordinary armor takes 1.5-2.5% of max HP.
    #[test]
    fn far_lower_monsters_land_small_hits() {
        assert_eq!(
            monster_hit_defense_share(-10),
            monster_hit_defense_share(-25)
        );
        let v = monster_hits(30, 50, &player_mods(50, ordinary_armor(50)), 1.0);
        let share = v / player_base_hp(50);
        assert!((0.015..=0.025).contains(&share), "{v} = {share}");
    }

    #[test]
    fn monster_moves_stay_near_todays_size_in_ordinary_armor() {
        for l in [10i16, 20, 30, 40, 50] {
            let def = player_mods(l, ordinary_armor(l));
            for mult in [MONSTER_SKILL_MULTIPLIER, 2.5, 4.0] {
                let new = monster_hits(l, l, &def, mult);
                let atk_mods = monster_mods(l);
                let atk = stub_view(l, 1000, &atk_mods, 0x4000_0001);
                let today = old_taken(
                    mult * monster_normal_swing(&atk),
                    l,
                    l,
                    player_vit_defense(l),
                );
                let r = new / today;
                // A big move no longer multiplies the VIT-only allowance
                // (1.5 + 0.3 x level), which is large next to the HP up to
                // about level 20.
                let lo = if l <= 20 { 0.8 } else { 0.85 };
                assert!(
                    (lo..=1.1).contains(&r),
                    "L{l} x{mult}: {new} vs today {today}"
                );
            }
        }
    }

    /// The job quest bosses (#249) and Whm0j6's elementals were tuned in
    /// client runs, at the quest's level, before armor counted. In ordinary
    /// armor for that level their swings and moves stay within a tenth of
    /// what the tuning saw, so the fights stay winnable; heavy armor
    /// doesn't make them trivial, and no armor doesn't make them a wall.
    #[test]
    fn quest_bosses_hit_about_as_hard_as_when_they_were_tuned() {
        // (group, level, pool combatDmgMult) from server_battlenpc_groups /
        // _pools; the server's quest floor (35%) applies to the multiplier.
        const BOSSES: [(&str, i16, f64); 10] = [
            ("war0j6_curious_gorge", 50, 0.25),
            ("mnk0j6_widargelt", 50, 0.25),
            ("whm0j4_bandit", 36, 0.35),
            ("whm0j6_wind_elemental", 45, 0.35),
            ("whm0j6_earth_elemental", 45, 0.35),
            ("pld0j5_jenlyns", 45, 0.25),
            ("pld0j5_sultansworn_elite", 41, 0.25),
            ("brd0j4_ixali_limbcutter", 42, 0.4),
            ("brd0j6_ixali_cloudwalker", 46, 0.45),
            ("drg0j6_drake", 46, 0.45),
        ];
        let floor = crate::gameplay::QUEST_DAMAGE_FLOOR_DEFAULT as f64 / 100.0;
        for (name, l, mult) in BOSSES {
            let m = mult.max(floor);
            let atk_mods = monster_mods(l);
            let atk = stub_view(l, 1000, &atk_mods, 0x4000_0001);
            for (what, x) in [("swing", 1.0), ("move", MONSTER_SKILL_MULTIPLIER)] {
                let amount = x * monster_normal_swing(&atk);
                let today = m * old_taken(amount, l, l, player_vit_defense(l));
                let at = |armor: f64| m * monster_hits(l, l, &player_mods(l, armor), x);
                let (cl, hv) = (0.85 * ordinary_armor(l), 1.3 * ordinary_armor(l));
                let ord = at(ordinary_armor(l)) / today;
                assert!(
                    (0.88..=1.1).contains(&ord),
                    "{name} {what}: ordinary x{ord:.2} of tuned"
                );
                assert!(
                    at(hv) / today >= 0.7,
                    "{name} {what}: heavy x{:.2}",
                    at(hv) / today
                );
                assert!(
                    at(cl) / today <= 1.25,
                    "{name} {what}: cloth x{:.2}",
                    at(cl) / today
                );
                assert!(
                    at(0.0) / today <= 1.8,
                    "{name} {what}: no armor x{:.2}",
                    at(0.0) / today
                );
            }
        }
    }

    // ----- A monster's spell on a player (#865) ----------------------------

    /// A level `pl` player's spell mitigation stats, plus `fire` fire
    /// resistance and `armor` armor.
    fn player_spell_mods(pl: i16, fire: f64, armor: f64) -> ModifierMap {
        let mut m = player_mods(pl, armor);
        m.set(Modifier::Vitality, f64::from(8 + 2 * pl));
        m.set(Modifier::FireResistance, fire);
        m
    }

    /// A fire spell of `amount` from a level `ml` caster to a level `pl`
    /// target, through `calculate_spell_damage_taken`.
    fn spell_taken(
        ml: i16,
        atk_player: bool,
        def: &ModifierMap,
        pl: i16,
        def_player: bool,
        amount: u16,
    ) -> u16 {
        let atk_mods = monster_mods(ml);
        let mut atk = stub_view(ml, 1000, &atk_mods, 0x4000_0001);
        atk.is_player = atk_player;
        let mut d = stub_view(pl, 1000, def, 1);
        d.is_player = def_player;
        let mut a = CommandResult::for_target(1, 0, 0);
        a.amount = amount;
        a.action_property = ActionProperty::Fire;
        calculate_spell_damage_taken(&atk, &d, &mut a);
        a.amount
    }

    /// Today's spell formula, for comparison.
    fn old_spell(amount: f64, ml: i16, pl: i16, defense: f64) -> f64 {
        (amount - calculate_dlvl_modifier(pl - ml) * defense).max(0.0)
    }

    /// The monster magic moves: 1.8x / 2.5x a swing, the 5x / 7.5x / 10x
    /// Memento Moogle, and the potency breaths (1300, 1350; no stat).
    fn monster_spell_amounts(ml: i16) -> Vec<(&'static str, f64)> {
        let swing = monster_melee_power(ml);
        let mut v: Vec<(&str, f64)> = [
            ("x1.8", 1.8),
            ("x2.5", 2.5),
            ("x5", 5.0),
            ("x7.5", 7.5),
            ("x10", 10.0),
        ]
        .into_iter()
        .map(|(n, m)| (n, m * swing))
        .collect();
        v.push(("breath 1300", 1.3 * skill_level_base(ml)));
        v.push(("breath 1350", 1.35 * skill_level_base(ml)));
        v
    }

    #[test]
    fn monster_spells_at_the_same_level_land_where_they_did() {
        for l in (10i16..=50).step_by(10) {
            let def = player_spell_mods(l, 0.0, 0.0);
            let t = player_vit_defense(l) + 0.67 * f64::from(8 + 2 * l);
            for (name, amount) in monster_spell_amounts(l) {
                let new = f64::from(spell_taken(l, false, &def, l, true, amount as u16));
                let old = old_spell(f64::from(amount as u16), l, l, t).floor();
                assert!(
                    (new - old).abs() <= (0.02 * old).max(1.0),
                    "L{l} {name}: {new} vs today {old}"
                );
            }
        }
    }

    #[test]
    fn monster_spells_never_shrink_as_the_caster_levels_up() {
        for pl in (5i16..=50).step_by(5) {
            for res in (0..=1000).step_by(25) {
                let t = player_vit_defense(pl) + 0.67 * f64::from(8 + 2 * pl) + f64::from(res);
                // 0.0 stands for a potency breath (1350, no stat)
                for mult in [1.8, 2.5, 5.0, 0.0] {
                    let mut last = 0.0;
                    for ml in 1..=(pl + 10).min(60) {
                        let amount = if mult > 0.0 {
                            mult * monster_melee_power(ml)
                        } else {
                            1.35 * skill_level_base(ml)
                        };
                        let v = monster_spell_on_player(ml, pl, amount, t);
                        assert!(
                            v >= last - 1e-6,
                            "P{pl} res {res} x{mult}: L{ml} {v} < {last}"
                        );
                        last = v;
                    }
                }
            }
        }
    }

    #[test]
    fn monster_spells_fall_off_gradually_below_the_player() {
        for pl in [20i16, 30, 50] {
            let t = player_vit_defense(pl) + 0.67 * f64::from(8 + 2 * pl);
            let at = |ml: i16| monster_spell_on_player(ml, pl, 1.8 * monster_melee_power(ml), t);
            let (same, five, ten) = (at(pl), at(pl - 5), at(pl - 10));
            assert!(
                five > 0.6 * same && five < same,
                "P{pl} -5 {five} vs {same}"
            );
            assert!(ten > 0.2 * same && ten < five, "P{pl} -10 {ten}");
        }
    }

    #[test]
    fn resistance_and_protect_still_matter_on_monster_spells() {
        let l = 30;
        let amount = (1.8 * monster_melee_power(l)) as u16;
        let base = spell_taken(l, false, &player_spell_mods(l, 0.0, 0.0), l, true, amount);
        let resist = spell_taken(l, false, &player_spell_mods(l, 100.0, 0.0), l, true, amount);
        let weak = spell_taken(
            l,
            false,
            &player_spell_mods(l, -100.0, 0.0),
            l,
            true,
            amount,
        );
        let mut protect = player_spell_mods(l, 0.0, 0.0);
        protect.add(Modifier::Defense, 100.0);
        let protected = spell_taken(l, false, &protect, l, true, amount);
        assert!(
            resist < base && protected < base && weak > base,
            "{resist} {protected} {base} {weak}"
        );
        // a huge resistance stops at the 15% floor, not 0
        let wall = spell_taken(
            l,
            false,
            &player_spell_mods(l, 5000.0, 0.0),
            l,
            true,
            amount,
        );
        assert_eq!(wall, (MONSTER_SPELL_FLOOR * f64::from(amount)) as u16);
    }

    #[test]
    fn only_monster_spells_on_players_change_and_armor_never_counts() {
        let def = player_spell_mods(30, 20.0, 0.0);
        let armored = player_spell_mods(30, 20.0, 400.0);
        let t = player_vit_defense(30) + 0.67 * 68.0 + 20.0;
        for ml in [20i16, 27, 30, 33] {
            // armor doesn't change a spell, on any pair
            for (ap, dp) in [(false, true), (true, false), (false, false), (true, true)] {
                assert_eq!(
                    spell_taken(ml, ap, &def, 30, dp, 300),
                    spell_taken(ml, ap, &armored, 30, dp, 300)
                );
            }
            // players' spells, allies and NPCs against each other: today's numbers
            for (ap, dp) in [(true, false), (false, false), (true, true)] {
                assert_eq!(
                    f64::from(spell_taken(ml, ap, &def, 30, dp, 300)),
                    old_spell(300.0, ml, 30, t).floor()
                );
            }
        }
    }

    /// Every hostile quest group two or more levels below its quest
    /// (`gamedata_quests.minLevel`): one swing on a player at the quest's
    /// level, in ordinary armor, takes at most 4.5% of max HP. These groups
    /// come in threes to sixes and were tuned while the reversed level gap
    /// made them nearly harmless; at `combatDmgMult` 1.0 they take about 6%
    /// and War0j1 can't be won solo (#878).
    #[tokio::test]
    async fn quest_groups_below_their_quest_stay_winnable() {
        use common::db::ConnCallExt;
        let conn = common::sql::Connection::open(&common::test_db::fresh_blocking())
            .await
            .expect("open db");
        let groups: Vec<(String, i64, i64, f64)> = conn
            .call_db(|c| {
                let mut stmt = c.prepare(
                    "SELECT g.scriptName, g.minLevel, q.minLevel, p.combatDmgMult
                       FROM server_battlenpc_groups g
                       JOIN server_battlenpc_pools p ON p.poolId = g.poolId
                       JOIN gamedata_quests q
                         ON SUBSTRING_INDEX(LOWER(g.scriptName), '_', 1) = LOWER(q.className)
                      WHERE g.allegiance = 0 AND g.minLevel <= q.minLevel - 2",
                )?;
                let rows = stmt.query_map((), |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, f64>(3)?))
                })?;
                rows.collect::<Result<Vec<_>, _>>()
            })
            .await
            .expect("query");
        assert!(groups.len() >= 40, "only {} groups found", groups.len());
        let play = crate::gameplay::Gameplay::DEFAULT;
        let mut too_hard = Vec::new();
        for (name, foe, quest, mult) in groups {
            let (foe, quest) = (foe as i16, quest as i16);
            let hit = monster_hits(foe, quest, &player_mods(quest, ordinary_armor(quest)), 1.0);
            let share = play.monster_damage_mult(Some(mult)) * hit / player_base_hp(quest);
            if share > 0.045 {
                too_hard.push(format!("{name} L{foe} at L{quest}: {:.1}%", share * 100.0));
            }
        }
        assert!(too_hard.is_empty(), "{too_hard:#?}");
    }

    /// The quest bosses' magic moves (Updraft for Brd0j4/0j6's Ixali; the
    /// Drg0j6 drake's Burning Cyclone, Levinshower and Flames of Defiance,
    /// all 1.8x; Whm0j6's elementals have only physical moves) at the
    /// quest's level stay within a tenth of today.
    #[test]
    fn quest_boss_magic_moves_stay_near_today() {
        for (name, l) in [
            ("brd0j4_ixali_limbcutter", 42i16),
            ("brd0j6_ixali_cloudwalker", 46),
            ("drg0j6_drake", 46),
        ] {
            let def = player_spell_mods(l, 0.0, ordinary_armor(l));
            let t = player_vit_defense(l) + 0.67 * f64::from(8 + 2 * l);
            let amount = (1.8 * monster_melee_power(l)) as u16;
            let new = f64::from(spell_taken(l, false, &def, l, true, amount));
            let old = old_spell(f64::from(amount), l, l, t).floor();
            assert!(
                (new / old - 1.0).abs() <= 0.1,
                "{name}: {new} vs today {old}"
            );
        }
    }

    #[test]
    fn a_small_hit_is_not_inflated_on_an_unarmored_player() {
        for l in [5i16, 20, 40] {
            let def = player_mods(l, 0.0);
            let full = monster_hits(l, l, &def, 1.0);
            let half = monster_hits(l, l, &def, 0.5);
            assert!((half - 0.5 * full).abs() <= 1.0, "L{l}: {half} vs {full}");
        }
    }

    #[test]
    fn armor_counts_only_on_a_monsters_physical_hit_on_a_player() {
        let mut armored = zero_mods();
        armored.set(Modifier::Defense, 40.0);
        armored.set(Modifier::ArmorDefense, 300.0);
        let plain = zero_mods();
        let mut bare = zero_mods();
        bare.set(Modifier::Defense, 40.0);
        let hit = |atk_player: bool, def_player: bool, def: &ModifierMap, spell: bool| {
            let mut atk = stub_view(30, 1000, &plain, 1);
            atk.is_player = atk_player;
            let mut d = stub_view(30, 1000, def, 2);
            d.is_player = def_player;
            let mut a = CommandResult::for_target(2, 0, 0);
            a.amount = 200;
            if spell {
                calculate_spell_damage_taken(&atk, &d, &mut a);
            } else {
                calculate_physical_damage_taken(&atk, &d, &mut a);
            }
            a.amount
        };
        // player on monster, ally on monster, player on player: today's numbers, armor ignored
        for (ap, dp) in [(true, false), (false, false), (true, true)] {
            assert_eq!(hit(ap, dp, &armored, false), hit(ap, dp, &bare, false));
            assert_eq!(
                f64::from(hit(ap, dp, &bare, false)),
                old_taken(200.0, 30, 30, 40.0).floor()
            );
        }
        // spells keep today's numbers on a player too
        assert_eq!(
            hit(false, true, &armored, true),
            hit(false, true, &bare, true)
        );
        // a monster's swing on a player counts it
        assert!(hit(false, true, &armored, false) < hit(false, true, &bare, false));
    }

    #[test]
    fn physical_damage_scales_with_defense() {
        let mut atk_mods = zero_mods();
        let mut def_mods = zero_mods();
        def_mods.set(Modifier::Defense, 100.0);
        let atk = stub_view(10, 2000, &atk_mods, 1);
        let def = stub_view(10, 2000, &def_mods, 2);
        let mut action = CommandResult::for_target(2, 0, 0);
        action.amount = 500;
        calculate_physical_damage_taken(&atk, &def, &mut action);
        // Dlvl=0 -> modifier 0.225; 500 - 0.225*100 = 477.5 floor 477.
        assert_eq!(action.amount, 477);
        // Silence unused warning.
        let _ = &mut atk_mods;
    }

    /// A pool's `combatDmgMult` scales the hit after mitigation, for
    /// melee and spells alike (#538).
    #[test]
    fn damage_dealt_percent_scales_hits_and_spells() {
        assert_eq!(damage_dealt_percent(0.25), -75.0);
        assert_eq!(damage_dealt_percent(1.5), 50.0);
        assert_eq!(damage_dealt_percent(0.0), -100.0);
        let def_mods = zero_mods();
        let def = stub_view(10, 2000, &def_mods, 2);
        for (mult, want) in [(1.0, 400), (0.25, 100), (1.5, 600), (0.0, 0)] {
            let mut atk_mods = zero_mods();
            atk_mods.set(Modifier::DamageDealtPercent, damage_dealt_percent(mult));
            let atk = stub_view(10, 2000, &atk_mods, 1);
            let mut hit = CommandResult::for_target(2, 0, 0);
            hit.amount = 400;
            calculate_physical_damage_taken(&atk, &def, &mut hit);
            assert_eq!(hit.amount, want, "melee at x{mult}");
            let mut spell = CommandResult::for_target(2, 0, 0);
            spell.amount = 400;
            calculate_spell_damage_taken(&atk, &def, &mut spell);
            assert_eq!(spell.amount, want, "spell at x{mult}");
        }
    }

    #[test]
    fn try_miss_uses_rng() {
        let mods = zero_mods();
        let atk = stub_view(10, 2000, &mods, 1);
        let def = stub_view(10, 2000, &mods, 2);
        let mut action = CommandResult::for_target(2, 0, 0);
        action.amount = 100;
        calc_rates(&atk, &def, None, &mut action);

        let mut rng = FixedRng::new(&[0.99]); // guaranteed miss (99 >= 80)
        let missed = try_miss(&atk, &def, None, &mut action, &mut rng);
        assert!(missed);
        assert_eq!(action.amount, 0);
        assert_eq!(action.amount_mitigated, 100);

        action.amount = 100;
        action.amount_mitigated = 0;
        let mut rng = FixedRng::new(&[0.0]); // guaranteed hit (0 < 80)
        let missed = try_miss(&atk, &def, None, &mut action, &mut rng);
        assert!(!missed);
        assert_eq!(action.amount, 100);

        // A hook that took the rate to 0 (Paralysis) makes it a miss.
        action.hit_rate = 0.0;
        let mut rng = FixedRng::new(&[0.0]);
        assert!(try_miss(&atk, &def, None, &mut action, &mut rng));
    }

    #[test]
    fn resist_tier_math() {
        let mut action = CommandResult::for_target(1, 0, 0);
        action.amount = 1000;
        action.hit_type = HitType::DoubleResist;
        calculate_resist_damage(&mut action);
        // 50% resist -> 500 mitigated, 500 damage.
        assert_eq!(action.amount, 500);
        assert_eq!(action.amount_mitigated, 500);

        // Single resist keeps 75%, full resist keeps nothing.
        let mut single = CommandResult::for_target(1, 0, 0);
        single.amount = 1000;
        single.hit_type = HitType::SingleResist;
        calculate_resist_damage(&mut single);
        assert_eq!(single.amount, 750);
        assert_eq!(single.amount_mitigated, 250);
        let mut full = CommandResult::for_target(1, 0, 0);
        full.amount = 1000;
        full.hit_type = HitType::FullResist;
        calculate_resist_damage(&mut full);
        assert_eq!(full.amount, 0);
    }

    #[test]
    fn block_rate_zero_without_shield() {
        let atk_mods = zero_mods();
        let def_mods = zero_mods(); // no CanBlock
        let atk = stub_view(10, 2000, &atk_mods, 1);
        let def = stub_view(10, 2000, &def_mods, 2);
        let action = CommandResult::for_target(2, 0, 0);
        assert_eq!(get_block_rate(&atk, &def, &action), 0.0);
    }

    #[test]
    fn exp_curve() {
        // Level 50 vs level 45 enemy, solo party: 400 * (1 + 0.1*-5 + 0.0025*25) * 1.0
        // = 400 * (1 - 0.5 + 0.0625) = 400 * 0.5625 = 225
        assert_eq!(get_base_exp(50, 45, 1), 225);
        // 2-member party: * 0.667 = 150.07 → 150
        assert_eq!(get_base_exp(50, 45, 2), 150);
        // Below -19 dlvl yields 0.
        assert_eq!(get_base_exp(50, 30, 1), 0);
    }

    #[test]
    fn link_and_chain_bonus_tables() {
        assert_eq!(get_link_bonus(0), 0);
        assert_eq!(get_link_bonus(2), 50);
        assert_eq!(get_link_bonus(99), 100);

        assert_eq!(get_chain_bonus(0), 0);
        assert_eq!(get_chain_bonus(2), 25);
        assert_eq!(get_chain_bonus(99), 50);

        assert_eq!(get_chain_time_limit(0), 100);
        assert_eq!(get_chain_time_limit(2), 60);
        assert_eq!(get_chain_time_limit(99), 10);
    }

    #[test]
    fn base_damage_floors_at_1_for_zero_inputs() {
        // Defensive: a bare-fisted zero-stat attacker (no baseline, no
        // weapon) must still produce at least 1 damage so auto-attacks
        // don't silently no-op. The `.max(1)` in the formula handles
        // this; the rng is only consulted to advance its cursor.
        let mods = zero_mods();
        let atk = stub_view(1, 100, &mods, 1);
        let mut rng = FixedRng::new(&[0.0]);
        assert_eq!(attack_calculate_base_damage(&atk, &mut rng), 1);
    }

    #[test]
    fn base_damage_scales_with_str_and_weapon_power() {
        // Minimum-deviation point (rng = 0.0 → dev = 0.96) so the math
        // is deterministic. Weapon power 20 + STR 30 + Attack 10 →
        // (20 + 0.85*30 + 10) × 0.4 = 22.2, × 0.96 = 21.31, rounds to 21.
        let mut mods = ModifierMap::default();
        mods.set(Modifier::Strength, 30.0);
        mods.set(Modifier::Attack, 10.0);
        mods.set(Modifier::WeaponDamagePower, 20.0);
        let atk = stub_view(10, 1000, &mods, 1);
        let mut rng = FixedRng::new(&[0.0]);
        assert_eq!(attack_calculate_base_damage(&atk, &mut rng), 21);
    }

    #[test]
    fn base_damage_deviation_is_within_eight_percent_band() {
        // Two draws at the extremes of the 8% deviation band must
        // bracket the center value. Catches a drift if someone
        // "restores" Meteor's 800% typo.
        let mut mods = ModifierMap::default();
        mods.set(Modifier::Strength, 400.0);
        let atk = stub_view(10, 1000, &mods, 1);

        // rng = 0.0 → dev = 0.96 → 340 × 0.4 = 136 → 130.56 → 131
        let mut rng_lo = FixedRng::new(&[0.0]);
        let low = attack_calculate_base_damage(&atk, &mut rng_lo);

        // rng = 0.9999 → dev ≈ 1.04 → 136 × 1.04 ≈ 141.4 → 141
        let mut rng_hi = FixedRng::new(&[0.9999]);
        let high = attack_calculate_base_damage(&atk, &mut rng_hi);

        let center = 136.0f64; // 0.85 * 400.0 * PHYSICAL_DAMAGE_SCALE
        assert!(
            (low as f64) < center && (high as f64) > center,
            "expected {center} to be inside (low={low}, high={high})"
        );
        // Band width is 8% of center; low < high < center * 1.05.
        assert!(
            (high as f64) < center * 1.05,
            "high={high} exceeded +5% of center={center} — deviation formula may be buggy"
        );
    }

    #[test]
    fn base_damage_clamps_at_9999() {
        // Absurd inputs shouldn't overflow the clamp ceiling — the
        // formula is the pre-mitigation value, and the wire field is
        // u16; anything above 9999 is already wrong.
        let mut mods = ModifierMap::default();
        mods.set(Modifier::Strength, 100_000.0);
        mods.set(Modifier::WeaponDamagePower, 100_000.0);
        let atk = stub_view(10, 1000, &mods, 1);
        let mut rng = FixedRng::new(&[0.5]);
        assert_eq!(attack_calculate_base_damage(&atk, &mut rng), 9999);
    }

    #[test]
    fn cure_heals_like_retail_at_level_27() {
        // Retail: a level 26-27 conjurer's Cure healed 151-166. Potency
        // 1000, MND x 0.2; MND 70 is the server baseline at 27 plus a
        // little gear. dev 1.0 (rng 0.5): 1.0 * (128 + 14) = 142.
        let mut mods = ModifierMap::default();
        mods.set(Modifier::Mind, 70.0);
        let caster = stub_view(27, 1000, &mods, 1);
        let mut cure = BattleCommand::new(27346, "cure");
        cure.action_type = ActionType::Heal;
        cure.magic_potency = 1000;
        cure.main_stat = 5;
        cure.main_stat_mod = 0.2;
        let mut rng = FixedRng::new(&[0.5]);
        assert_eq!(skill_amount(&caster, &cure, &mut rng), Some(142));
    }

    #[test]
    fn spells_scale_with_potency_and_level() {
        let mut mods = ModifierMap::default();
        mods.set(Modifier::Intelligence, 12.0);
        let lv1 = stub_view(1, 300, &mods, 1);
        let mut thunder = BattleCommand::new(27313, "thunder");
        thunder.action_type = ActionType::Magic;
        thunder.magic_potency = 1050;
        thunder.main_stat = 4;
        thunder.main_stat_mod = 0.5;
        // 1.05 * (24 + 6) = 31.5 -> 32 at level 1
        assert_eq!(
            skill_amount(&lv1, &thunder, &mut FixedRng::new(&[0.5])),
            Some(32)
        );
        let mut firaga = thunder.clone();
        firaga.magic_potency = 1600;
        firaga.main_stat_mod = 1.5;
        mods.set(Modifier::Intelligence, 110.0);
        let lv50 = stub_view(50, 3000, &mods, 1);
        // 1.6 * (220 + 165) = 616
        assert_eq!(
            skill_amount(&lv50, &firaga, &mut FixedRng::new(&[0.5])),
            Some(616)
        );
    }

    #[test]
    fn physical_scale_grows_past_level_30() {
        assert_eq!(physical_damage_scale(1), 0.4);
        assert_eq!(physical_damage_scale(30), 0.4);
        assert!((physical_damage_scale(50) - 0.56).abs() < 1e-9);
        // Monster stats divide the scale back out: a level 50 monster's
        // hit stays at its melee power.
        let mut mods = ModifierMap::default();
        for (m, v) in monster_melee_stats(50) {
            mods.set(m, v);
        }
        let mob = stub_view(50, 1000, &mods, 2);
        let hit = attack_calculate_base_damage(&mob, &mut FixedRng::new(&[0.5]));
        assert!(
            (f64::from(hit) - monster_melee_power(50)).abs() <= 2.0,
            "{hit}"
        );
    }

    #[test]
    fn extra_auto_attack_hits_grow_the_swing() {
        // Fists hit twice; Spinning Heel adds one: 1.5x.
        assert!((auto_attack_hit_multiplier(3.0, 1.0) - 1.5).abs() < 1e-9);
        // The weapon's own hits are the balanced swing.
        assert_eq!(auto_attack_hit_multiplier(2.0, 0.0), 1.0);
        assert_eq!(auto_attack_hit_multiplier(1.0, 0.0), 1.0);
        // Bad data never shrinks or zeroes a swing.
        assert_eq!(auto_attack_hit_multiplier(0.0, 0.0), 1.0);
        assert_eq!(auto_attack_hit_multiplier(1.0, 2.0), 1.0);
    }

    #[test]
    fn physical_skills_multiply_the_auto_attack_hit() {
        let mut mods = ModifierMap::default();
        mods.set(Modifier::Strength, 40.0);
        let atk = stub_view(27, 1000, &mods, 1);
        let mut fast_blade = BattleCommand::new(27150, "fast_blade");
        fast_blade.job = 3;
        fast_blade.action_type = ActionType::Physical;
        fast_blade.damage_multiplier = 3.1;
        // auto-attack hit at dev 1.0: 0.85 * 40 * 0.4 = 13.6 -> 14; x 3.1 = 43.4
        let mut rng = FixedRng::new(&[0.5, 0.5]);
        assert_eq!(skill_amount(&atk, &fast_blade, &mut rng), Some(43));
        fast_blade.damage_multiplier = 0.0;
        let mut rng = FixedRng::new(&[0.5, 0.5]);
        assert_eq!(skill_amount(&atk, &fast_blade, &mut rng), Some(35));
    }

    #[test]
    fn monster_moves_default_below_player_skills() {
        // #835: a monster move with no multiplier of its own hits for 1.8x
        // a swing; a player's skill keeps 2.5x.
        let mut mods = ModifierMap::default();
        mods.set(Modifier::Strength, 40.0);
        let atk = stub_view(27, 1000, &mods, 1);
        let mut head_butt = BattleCommand::new(23166, "head_butt");
        head_butt.action_type = ActionType::Physical;
        // auto-attack hit at dev 1.0: 14; x 1.8 = 25.2
        let mut rng = FixedRng::new(&[0.5, 0.5]);
        assert_eq!(skill_amount(&atk, &head_butt, &mut rng), Some(25));
        // its own value wins (boss and primal moves)
        head_butt.damage_multiplier = 2.5;
        let mut rng = FixedRng::new(&[0.5, 0.5]);
        assert_eq!(skill_amount(&atk, &head_butt, &mut rng), Some(35));
        let mut skill = BattleCommand::new(27190, "heavy_swing");
        skill.job = 4;
        skill.action_type = ActionType::Physical;
        let mut rng = FixedRng::new(&[0.5, 0.5]);
        assert_eq!(skill_amount(&atk, &skill, &mut rng), Some(35));
    }

    #[test]
    fn skills_without_power_data_keep_base_potency() {
        let mods = ModifierMap::default();
        let atk = stub_view(10, 1000, &mods, 1);
        let mut provoke = BattleCommand::new(27151, "provoke");
        provoke.action_type = ActionType::Status;
        assert_eq!(
            skill_amount(&atk, &provoke, &mut FixedRng::new(&[0.5])),
            None
        );
    }

    #[test]
    fn magic_monster_moves_scale_off_the_users_hit() {
        let mods = with(&[(Modifier::Strength, 120.0), (Modifier::Attack, 60.0)]);
        let goblin = stub_view(52, 3000, &mods, 1);
        let mut toss = BattleCommand::new(23311, "bomb_toss");
        toss.action_type = ActionType::Magic;
        toss.base_potency = 100;
        // no multiplier: no power data, the caller keeps base_potency
        assert_eq!(
            skill_amount(&goblin, &toss, &mut FixedRng::new(&[0.5])),
            None
        );
        toss.damage_multiplier = 2.5;
        let mut swipe = toss.clone();
        swipe.action_type = ActionType::Physical;
        let rolls = [0.5, 0.5, 0.5, 0.5];
        let magic = skill_amount(&goblin, &toss, &mut FixedRng::new(&rolls)).unwrap();
        let physical = skill_amount(&goblin, &swipe, &mut FixedRng::new(&rolls)).unwrap();
        assert_eq!(magic, physical);
        assert!(
            magic > 100,
            "a level 52 move must beat the flat 100: {magic}"
        );
    }

    /// `stub_view` with a status share: `mods` already includes it, as on a
    /// live Character.
    fn status_view<'a>(
        level: i16,
        mods: &'a ModifierMap,
        status: &'a ModifierMap,
        actor_id: u32,
    ) -> CombatView<'a> {
        CombatView {
            status,
            ..stub_view(level, 1000, mods, actor_id)
        }
    }

    fn with(pairs: &[(Modifier, f64)]) -> ModifierMap {
        let mut m = ModifierMap::default();
        for &(k, v) in pairs {
            m.set(k, v);
        }
        m
    }

    #[test]
    fn accuracy_and_evasion_statuses_move_the_hit_rate() {
        let none = zero_mods();
        // A level 50 with 66 accuracy from DEX: gear and stat accuracy don't
        // move the tuned rate, only what statuses add.
        let base = with(&[(Modifier::Accuracy, 66.0)]);
        let plain = get_hit_rate(
            &status_view(50, &base, &none, 1),
            &stub_view(50, 100, &none, 2),
            None,
        );
        assert_eq!(plain, 80.0);
        // Minuet of Rigor at 50: +35 accuracy, +17.5%.
        let minuet = with(&[(Modifier::Accuracy, 35.0)]);
        let buffed = with(&[(Modifier::Accuracy, 101.0)]);
        assert_eq!(
            get_hit_rate(
                &status_view(50, &buffed, &minuet, 1),
                &stub_view(50, 100, &none, 2),
                None
            ),
            97.5
        );
        // Blind on a monster with no accuracy of its own: -50, 25% less.
        let blind = with(&[(Modifier::Accuracy, -50.0)]);
        assert_eq!(
            get_hit_rate(
                &status_view(50, &blind, &blind, 1),
                &stub_view(50, 100, &none, 2),
                None
            ),
            55.0
        );
        // An evasion buff on the defender works the other way.
        let eva = with(&[(Modifier::Evasion, 20.0)]);
        assert_eq!(
            get_hit_rate(
                &stub_view(50, 100, &none, 1),
                &status_view(50, &eva, &eva, 2),
                None
            ),
            70.0
        );
        // The level gap still caps first and the total stays in 0..=100.
        assert_eq!(
            get_hit_rate(
                &status_view(10, &blind, &blind, 1),
                &stub_view(50, 100, &none, 2),
                None
            ),
            0.0
        );
    }

    #[test]
    fn magic_accuracy_and_evasion_move_the_resist_rate() {
        let none = zero_mods();
        let mut fire = CommandResult::for_target(2, 0, 0);
        fire.command_type = CommandType::SPELL;
        fire.action_property = ActionProperty::Fire;
        let rate = |a: &CombatView<'_>, d: &CombatView<'_>| get_resist_rate(a, d, &fire);
        let caster = stub_view(50, 100, &none, 1);
        assert_eq!(rate(&caster, &stub_view(50, 100, &none, 2)), 15.0);
        // Stone's Magic Evasion Down (50).
        let med = with(&[(Modifier::MagicEvasion, -50.0)]);
        assert_eq!(rate(&caster, &status_view(50, &med, &med, 2)), 2.5);
        // Minuet's +35 magic accuracy on the caster.
        let minuet = with(&[(Modifier::MagicAccuracy, 35.0)]);
        assert_eq!(
            rate(
                &status_view(50, &minuet, &minuet, 1),
                &stub_view(50, 100, &none, 2)
            ),
            6.25
        );
        // Both together floor at 0.
        assert_eq!(
            rate(
                &status_view(50, &minuet, &minuet, 1),
                &status_view(50, &med, &med, 2)
            ),
            0.0
        );
        // Base magic stats (MND/PIE) alone don't move it.
        let piety = with(&[(Modifier::MagicEvasion, 40.0)]);
        assert_eq!(rate(&caster, &status_view(50, &piety, &none, 2)), 15.0);
    }

    #[test]
    fn spell_ailments_land_more_through_lowered_magic_evasion() {
        let none = zero_mods();
        let mut sleep = BattleCommand::new(27306, "sleep");
        sleep.status_id = 228001;
        sleep.status_chance = 0.9;
        sleep.command_type = CommandType::SPELL;
        let action = CommandResult::for_target(2, 0, 0);
        let caster = stub_view(50, 100, &none, 1);
        // 0.95 misses the plain 0.9 chance...
        assert!(!try_status(
            &caster,
            &stub_view(50, 100, &none, 2),
            &action,
            &sleep,
            &mut FixedRng::new(&[0.95])
        ));
        // ...but lands once the target's magic evasion is down 50 (+12.5%).
        let med = with(&[(Modifier::MagicEvasion, -50.0)]);
        assert!(try_status(
            &caster,
            &status_view(50, &med, &med, 2),
            &action,
            &sleep,
            &mut FixedRng::new(&[0.95])
        ));
        // A trait-gated status (chance 0) stays off whatever the target has.
        sleep.status_chance = 0.0;
        assert!(!try_status(
            &caster,
            &status_view(50, &med, &med, 2),
            &action,
            &sleep,
            &mut FixedRng::new(&[0.0])
        ));
    }

    #[test]
    fn cleric_stance_swaps_attack_and_healing_potency() {
        // A conjurer with 25 of each potency under Cleric Stance: x1.2 and
        // x0.8, kept as status deltas of +5 and -5.
        let mods = with(&[
            (Modifier::AttackMagicPotency, 30.0),
            (Modifier::HealingMagicPotency, 20.0),
        ]);
        let status = with(&[
            (Modifier::AttackMagicPotency, 5.0),
            (Modifier::HealingMagicPotency, -5.0),
        ]);
        let caster = status_view(50, &mods, &status, 1);
        assert_eq!(
            apply_magic_potency(&caster, ActionType::Magic, 278, &status),
            334
        );
        assert_eq!(
            apply_magic_potency(&caster, ActionType::Heal, 160, &status),
            128
        );
        // Physical skills don't read magic potency.
        assert_eq!(
            apply_magic_potency(&caster, ActionType::Physical, 200, &status),
            200
        );
        // Without statuses the tuned amounts are untouched.
        let plain = status_view(50, &mods, no_status(), 1);
        assert_eq!(
            apply_magic_potency(&plain, ActionType::Magic, 278, no_status()),
            278
        );
        // A monster with no potency of its own takes 1% per point.
        let up = with(&[(Modifier::AttackMagicPotency, 20.0)]);
        let mob = status_view(30, &up, &up, 3);
        assert_eq!(apply_magic_potency(&mob, ActionType::Magic, 100, &up), 120);
        // A trait's +8 over an INT-derived 7 adds 8%, not x2.1.
        let thm = with(&[(Modifier::AttackMagicPotency, 15.0)]);
        let trait_share = with(&[(Modifier::AttackMagicPotency, 8.0)]);
        let thm_view = status_view(10, &thm, &trait_share, 1);
        assert_eq!(
            apply_magic_potency(&thm_view, ActionType::Magic, 100, no_status()),
            108
        );
    }

    #[test]
    fn a_ward_blocks_its_element_until_destroyed() {
        let none = zero_mods();
        // The Spirit of the Wood's blunt moves take its Wind aspect.
        let aspect = with(&[(Modifier::Aspect, ActionProperty::Wind as u16 as f64)]);
        let spirit = stub_view(28, 2930, &aspect, 1);
        let mut hit = CommandResult::for_target(2, 0, 0);
        hit.action_property = ActionProperty::Blunt;
        apply_aspect(&spirit, &mut hit);
        assert_eq!(hit.action_property, ActionProperty::Wind);
        // Without an aspect the move keeps its own property.
        let mut plain = CommandResult::for_target(2, 0, 0);
        plain.action_property = ActionProperty::Blunt;
        apply_aspect(&stub_view(28, 2930, &none, 1), &mut plain);
        assert_eq!(plain.action_property, ActionProperty::Blunt);

        let mut ally = with(&[(Modifier::WindWard, 150.0)]);
        let strike = |prop: ActionProperty, mods: &mut ModifierMap| {
            let mut a = CommandResult::for_target(2, 0, 0);
            a.amount = 100;
            a.action_property = prop;
            handle_ward(mods, &mut a);
            a.amount
        };
        // Another element passes straight through.
        assert_eq!(strike(ActionProperty::Earth, &mut ally), 100);
        assert_eq!(ally.get(Modifier::WindWard), 150.0);
        // The ward's element is absorbed until the pool is spent...
        assert_eq!(strike(ActionProperty::Wind, &mut ally), 0);
        assert_eq!(strike(ActionProperty::Wind, &mut ally), 50);
        assert_eq!(ally.get(Modifier::WindWard), 0.0);
        // ...and then it's gone.
        assert_eq!(strike(ActionProperty::Wind, &mut ally), 100);
    }

    #[test]
    fn elemental_resistance_mitigates_matching_spells() {
        let none = zero_mods();
        let atk = stub_view(50, 1000, &none, 1);
        // Protect II at potency 25: 6.67 * 25 = 166.75 to every element.
        let res = with(&[
            (Modifier::FireResistance, 166.75),
            (Modifier::IceResistance, 166.75),
        ]);
        let def = stub_view(50, 1000, &res, 2);
        let cast = |prop: ActionProperty, def: &CombatView<'_>| {
            let mut a = CommandResult::for_target(2, 0, 0);
            a.amount = 300;
            a.action_property = prop;
            calculate_spell_damage_taken(&atk, def, &mut a);
            a.amount
        };
        // Equal level: 0.225 x 166.75 = 37.5 off.
        assert_eq!(cast(ActionProperty::Fire, &def), 262);
        assert_eq!(cast(ActionProperty::Ice, &def), 262);
        // Other elements and non-elemental spells ignore it.
        assert_eq!(cast(ActionProperty::Lightning, &def), 300);
        assert_eq!(cast(ActionProperty::Astral, &def), 300);
        // Lowered resistance adds damage.
        let weak = with(&[(Modifier::FireResistance, -100.0)]);
        assert_eq!(
            cast(ActionProperty::Fire, &stub_view(50, 1000, &weak, 2)),
            322
        );
    }
}
