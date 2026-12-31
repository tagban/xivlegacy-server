// XIVLegacy Server — FINAL FANTASY XIV v1.23b server (lobby/world/map)
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Host-chosen gameplay settings: `[progression]`, `[storage]`, `[economy]`,
//! `[drops]`, `[leves]`, `[monster_damage]` and `[guild_marks]` in
//! `settings/map.toml`.
//!
//! Every default is the 1.23b retail value. Each setting has a
//! [`Bounded`] spec with its safe and hard range; [`install`] checks the
//! configured values once at start-up (logging anything non-retail, risky or
//! clamped) and publishes them for the code that reads them through
//! [`current`]. The table in `settings/README.md` documents the same limits.

use std::sync::RwLock;

use common::bounded::Bounded;
use serde::Deserialize;

/// `[progression]` as written in the settings file. Numbers are `i64` so any
/// integer parses: a value out of range is clamped with an error in the log
/// rather than refusing to start.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProgressionSection {
    pub level_cap: i64,
    pub exp_rate_percent: i64,
    pub crafting_gathering_exp_rate_percent: i64,
}

impl Default for ProgressionSection {
    fn default() -> Self {
        Self {
            level_cap: LEVEL_CAP.retail,
            exp_rate_percent: EXP_RATE.retail,
            crafting_gathering_exp_rate_percent: CRAFT_GATHER_EXP_RATE.retail,
        }
    }
}

/// `[storage]` as written in the settings file.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StorageSection {
    pub bag_slots: i64,
}

impl Default for StorageSection {
    fn default() -> Self {
        Self {
            bag_slots: BAG_SLOTS.retail,
        }
    }
}

/// `[economy]` as written in the settings file.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EconomySection {
    pub shop_price_percent: i64,
    pub chocobo_price_percent: i64,
    pub gil_drop_percent: i64,
    /// Player-to-player trading (#914). On by default; off refuses every
    /// trade request with the client's own "Your trade request fails."
    pub player_trade: bool,
    /// Player bazaars (#914). On by default; off refuses listing and
    /// buying with our "The bazaar isn't available yet." line.
    pub player_bazaar: bool,
    /// The share of a bazaar sale the seller pays as tax, percent of the
    /// total, rounded down. 5 is Project Meteor's figure; no 1.0 source.
    pub bazaar_tax_percent: i64,
}

impl Default for EconomySection {
    fn default() -> Self {
        Self {
            shop_price_percent: SHOP_PRICE.retail,
            chocobo_price_percent: CHOCOBO_PRICE.retail,
            gil_drop_percent: GIL_DROP.retail,
            player_trade: true,
            player_bazaar: true,
            bazaar_tax_percent: BAZAAR_TAX.retail,
        }
    }
}

/// `[drops]` as written in the settings file.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DropsSection {
    pub drop_rate_percent: i64,
    pub rare_drop_percent: i64,
    pub shard_chance_percent: i64,
    pub shard_count_max: i64,
    pub crystal_chance_percent: i64,
    pub crystal_min_level: i64,
}

impl Default for DropsSection {
    fn default() -> Self {
        Self {
            drop_rate_percent: DROP_RATE.retail,
            rare_drop_percent: RARE_DROP.retail,
            shard_chance_percent: SHARD_CHANCE.retail,
            shard_count_max: SHARD_COUNT_MAX.retail,
            crystal_chance_percent: CRYSTAL_CHANCE.retail,
            crystal_min_level: CRYSTAL_MIN_LEVEL.retail,
        }
    }
}

/// `[leves]` as written in the settings file: leve allowances
/// (crate::leve::allowance).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LevesSection {
    pub allowance_cap: i64,
    pub allowance_refill_amount: i64,
    pub allowance_refill_hours: i64,
}

impl Default for LevesSection {
    fn default() -> Self {
        Self {
            allowance_cap: LEVE_ALLOWANCE_CAP.retail,
            allowance_refill_amount: LEVE_ALLOWANCE_REFILL.retail,
            allowance_refill_hours: LEVE_ALLOWANCE_HOURS.retail,
        }
    }
}

/// `[monster_damage]` as written in the settings file: how hard each type of
/// monster hits, on top of its pool's damage multiplier (#538). Monsters are
/// typed by that multiplier: quest foes are tuned below 1.0 for a solo fight,
/// ordinary monsters sit at 1.0, bosses and notorious monsters above it.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MonsterDamageSection {
    pub quest_floor_percent: i64,
    pub quest_percent: i64,
    pub normal_percent: i64,
    pub boss_percent: i64,
}

impl Default for MonsterDamageSection {
    fn default() -> Self {
        Self {
            quest_floor_percent: QUEST_DAMAGE_FLOOR_DEFAULT,
            quest_percent: QUEST_DAMAGE.retail,
            normal_percent: NORMAL_DAMAGE.retail,
            boss_percent: BOSS_DAMAGE.retail,
        }
    }
}

/// `[guild_marks]` as written in the settings file: how players earn the
/// guild marks the guild counters take for shards, crystals and materia
/// (#568). 1.23b paid none (1.20 stopped mark income), so retail is 0.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GuildMarksSection {
    pub shard_trade_in: i64,
}

impl Default for GuildMarksSection {
    fn default() -> Self {
        Self {
            shard_trade_in: SHARD_TRADE_IN_DEFAULT,
        }
    }
}

/// Marks a guild counter pays per shard traded in, by default (owner's
/// pick, 2026-11-30): half the counter's 20-mark sale price, so trading
/// shards of one element for another costs marks overall.
pub const SHARD_TRADE_IN_DEFAULT: i64 = 10;

/// Guild marks paid for each shard traded in at a guild counter.
pub const SHARD_TRADE_IN: Bounded<i64> = Bounded {
    name: "guild_marks.shard_trade_in",
    retail: 0,
    safe: 0..=15,
    hard: 0..=19,
    risky: "above 15 marks a shard trade-in costs almost nothing, so any \
            element turns into any other for free",
    breaks: "at 20 or more a shard bought at the counter for 20 marks sells \
             back for as much, an endless mark source",
};

/// The server's default floor (owner's pick, 2026-11-30): the 0.15-0.2
/// quest foes did about 0 damage to a level 20 in starter gear.
pub const QUEST_DAMAGE_FLOOR_DEFAULT: i64 = 35;

/// The lowest damage multiplier a quest-tuned pool keeps.
pub const QUEST_DAMAGE_FLOOR: Bounded<i64> = Bounded {
    name: "monster_damage.quest_floor_percent",
    retail: 0,
    safe: 0..=100,
    hard: 0..=100,
    risky: "",
    breaks: "a floor above 100% would make quest foes hit harder than \
             ordinary monsters; use quest_percent for that",
};

/// Scales quest foes (pools below 1.0), after the floor.
pub const QUEST_DAMAGE: Bounded<i64> = Bounded {
    name: "monster_damage.quest_percent",
    retail: 100,
    safe: 25..=300,
    hard: 0..=1000,
    risky: "far from 100% quest fights are either free or unwinnable solo",
    breaks: "past 10x every quest foe kills in a hit or two",
};

/// Scales ordinary monsters (pool multiplier 1.0, or none).
pub const NORMAL_DAMAGE: Bounded<i64> = Bounded {
    name: "monster_damage.normal_percent",
    retail: 100,
    safe: 25..=300,
    hard: 0..=1000,
    risky: "far from 100% field monsters are either harmless or deadly",
    breaks: "past 10x every monster kills in a hit or two",
};

/// Scales bosses and notorious monsters (pools above 1.0).
pub const BOSS_DAMAGE: Bounded<i64> = Bounded {
    name: "monster_damage.boss_percent",
    retail: 100,
    safe: 25..=300,
    hard: 0..=1000,
    risky: "far from 100% boss fights are either free or unwinnable",
    breaks: "past 10x every boss kills in a hit or two",
};

/// The most leve allowances a character can stockpile.
pub const LEVE_ALLOWANCE_CAP: Bounded<i64> = Bounded {
    name: "leves.allowance_cap",
    retail: 99,
    safe: 1..=99,
    hard: 1..=999,
    risky: "above 99 a character stockpiles more leves than 1.0 ever allowed",
    breaks: "the levemete's count is only tried up to three digits, and \
             a cap below 1 would refuse every leve",
};

/// Leve allowances granted each refill period.
pub const LEVE_ALLOWANCE_REFILL: Bounded<i64> = Bounded {
    name: "leves.allowance_refill_amount",
    retail: 4,
    safe: 1..=20,
    hard: 0..=999,
    risky: "above 20 per period leves stop having a pace, and 0 means \
            spent allowances never come back",
    breaks: "past the most a character can hold, a bigger refill means nothing",
};

/// Real hours per leve allowance refill.
pub const LEVE_ALLOWANCE_HOURS: Bounded<i64> = Bounded {
    name: "leves.allowance_refill_hours",
    retail: 12,
    safe: 1..=48,
    hard: 1..=720,
    risky: "outside 1-48 hours allowances come back much faster or slower \
            than 1.0's twice a day",
    breaks: "a period under an hour isn't supported, and past 30 days \
             allowances in effect never come back",
};

/// The highest level a class reaches by earning EXP.
pub const LEVEL_CAP: Bounded<i64> = Bounded {
    name: "progression.level_cap",
    retail: 50,
    safe: 1..=50,
    hard: 1..=50,
    risky: "",
    breaks: "the client's EXP bar and the server's level, stat and ability \
             tables end at level 50",
};

/// EXP multiplier for battle classes (and any class but the crafters and
/// gatherers): kills, quests, leves, GM grants.
pub const EXP_RATE: Bounded<i64> = Bounded {
    name: "progression.exp_rate_percent",
    retail: 100,
    safe: 0..=1000,
    hard: 0..=10_000,
    risky: "above 10x, one kill or quest levels a character several times",
    breaks: "past 100x a single quest reward covers the whole 1-50 curve \
             (1,781,150 EXP), so higher means nothing",
};

/// EXP multiplier for the crafters (29-36) and gatherers (39-41).
pub const CRAFT_GATHER_EXP_RATE: Bounded<i64> = Bounded {
    name: "progression.crafting_gathering_exp_rate_percent",
    retail: 100,
    safe: 0..=1000,
    hard: 0..=10_000,
    risky: "above 10x, one synthesis or gathering levels a class several times",
    breaks: "past 100x a single synthesis covers the whole 1-50 curve, \
             so higher means nothing",
};

/// How many slots of the normal bag (package 0) take new items.
pub const BAG_SLOTS: Bounded<i64> = Bounded {
    name: "storage.bag_slots",
    retail: 200,
    safe: 50..=200,
    hard: 1..=200,
    risky: "below 50 the bag fills fast and quest rewards, purchases and \
            gathered items that don't fit are lost",
    breaks: "the 1.23b client crashes at every login with an item at bag \
             slot 200 or above",
};

/// NPC shop prices in gil (not seals or guild marks). The window shows the
/// client's own retail price; the purchase message and the charge use this.
pub const SHOP_PRICE: Bounded<i64> = Bounded {
    name: "economy.shop_price_percent",
    retail: 100,
    safe: 50..=300,
    hard: 0..=1000,
    risky: "the shop window still shows retail prices, so a price far from \
            them surprises players at the till",
    breaks: "past 10x a stack of the dearest goods (99 x 514,800 gil) \
             passes the 32-bit gil limit",
};

/// Chocobo gil costs (the rental fee, retail 800 gil).
pub const CHOCOBO_PRICE: Bounded<i64> = Bounded {
    name: "economy.chocobo_price_percent",
    retail: 100,
    safe: 0..=500,
    hard: 0..=10_000,
    risky: "above 5x a rental costs more than new players earn in an hour",
    breaks: "past 100x the fee means nothing but a locked menu",
};

/// Gil from monsters, leves and treasure chests.
pub const GIL_DROP: Bounded<i64> = Bounded {
    name: "economy.gil_drop_percent",
    retail: 100,
    safe: 0..=1000,
    hard: 0..=10_000,
    risky: "above 10x gil stops mattering and shop goods are free in effect",
    breaks: "past 100x a few leves pass the 32-bit gil limit",
};

/// The seller's tax on a bazaar sale, percent of the total (rounded down).
/// 5 is Project Meteor's rate; no 1.0 source gives one.
pub const BAZAAR_TAX: Bounded<i64> = Bounded {
    name: "economy.bazaar_tax_percent",
    retail: 5,
    safe: 0..=20,
    hard: 0..=100,
    risky: "above 20% selling to another player loses to selling to an NPC",
    breaks: "at 100% the seller gets nothing for a sale",
};

/// The chance of each monster item drop. The final chance is capped at 100%.
pub const DROP_RATE: Bounded<i64> = Bounded {
    name: "drops.drop_rate_percent",
    retail: 100,
    safe: 0..=500,
    hard: 0..=10_000,
    risky: "above 5x common materials flood bags and the market",
    breaks: "past 100x even a 1-in-10,000 drop is certain, so higher means nothing",
};

/// An extra multiplier for rare-tier drops and the HQ chance of every drop.
pub const RARE_DROP: Bounded<i64> = Bounded {
    name: "drops.rare_drop_percent",
    retail: 100,
    safe: 0..=500,
    hard: 0..=10_000,
    risky: "above 5x rare items stop being rare",
    breaks: "past 100x even a 1-in-10,000 rare drop is certain, so higher means nothing",
};

/// The chance (percent) a kill drops shards of the monster's element
/// (`crate::drops::roll_crystals`). No 1.23b number survives; 1.0 and 2.0
/// players describe shards on nearly every kill, so the default is 90.
pub const SHARD_CHANCE: Bounded<i64> = Bounded {
    name: "drops.shard_chance_percent",
    retail: 90,
    safe: 25..=100,
    hard: 0..=100,
    risky: "below 25% crafters run short of shards, which no vendor sells",
    breaks: "a chance is a percent: 0-100",
};

/// The most shards one kill drops (at least 1).
pub const SHARD_COUNT_MAX: Bounded<i64> = Bounded {
    name: "drops.shard_count_max",
    retail: 3,
    safe: 1..=10,
    hard: 1..=99,
    risky: "above 10 shards stop mattering",
    breaks: "one drop is one stack of at most 99",
};

/// The chance (percent) a kill of a monster of `crystal_min_level` or more
/// also drops one crystal. A guess: lower than shards, as the next tier.
pub const CRYSTAL_CHANCE: Bounded<i64> = Bounded {
    name: "drops.crystal_chance_percent",
    retail: 30,
    safe: 5..=100,
    hard: 0..=100,
    risky: "below 5% crystal recipes stall, and no vendor sells crystals",
    breaks: "a chance is a percent: 0-100",
};

/// The lowest monster level that drops crystals. 26, the item level of the
/// crystals in 2.0 (shards are level 1).
pub const CRYSTAL_MIN_LEVEL: Bounded<i64> = Bounded {
    name: "drops.crystal_min_level",
    retail: 26,
    safe: 1..=50,
    hard: 1..=99,
    risky: "above 50 no 1.23b monster drops crystals",
    breaks: "monster levels stop at 99",
};

/// The gameplay settings in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gameplay {
    /// 1..=50.
    pub level_cap: i16,
    /// Percent, 0..=10000.
    pub exp_rate_percent: u32,
    /// Percent, 0..=10000.
    pub crafting_gathering_exp_rate_percent: u32,
    /// 1..=200.
    pub bag_slots: u16,
    /// Percent, 0..=1000.
    pub shop_price_percent: u32,
    /// Percent, 0..=10000.
    pub chocobo_price_percent: u32,
    /// Percent, 0..=10000.
    pub gil_drop_percent: u32,
    /// Percent, 0..=10000.
    pub drop_rate_percent: u32,
    /// Percent, 0..=10000.
    pub rare_drop_percent: u32,
    /// Percent, 0..=100.
    pub shard_chance_percent: u32,
    /// 1..=99.
    pub shard_count_max: u8,
    /// Percent, 0..=100.
    pub crystal_chance_percent: u32,
    /// 1..=99.
    pub crystal_min_level: i16,
    /// Leve allowances a character can stockpile, 1..=999.
    pub leve_allowance_cap: u16,
    /// Leve allowances granted each period, 0..=999.
    pub leve_allowance_refill_amount: u16,
    /// Real hours per refill period, 1..=720.
    pub leve_allowance_refill_hours: u16,
    pub quest_damage_floor_percent: u32,
    pub quest_damage_percent: u32,
    pub normal_damage_percent: u32,
    pub boss_damage_percent: u32,
    /// Marks per shard traded in at a guild counter, 0..=19.
    pub shard_trade_in_marks: u32,
    /// Players may trade with each other (#914).
    pub player_trade: bool,
    /// Players may run bazaars (#914).
    pub player_bazaar: bool,
    /// Seller's tax on a bazaar sale, percent, 0..=100.
    pub bazaar_tax_percent: u8,
}

impl Gameplay {
    /// Retail 1.23b.
    pub const RETAIL: Self = Self {
        level_cap: 50,
        exp_rate_percent: 100,
        crafting_gathering_exp_rate_percent: 100,
        bag_slots: 200,
        shop_price_percent: 100,
        chocobo_price_percent: 100,
        gil_drop_percent: 100,
        drop_rate_percent: 100,
        rare_drop_percent: 100,
        shard_chance_percent: 90,
        shard_count_max: 3,
        crystal_chance_percent: 30,
        crystal_min_level: 26,
        leve_allowance_cap: 99,
        leve_allowance_refill_amount: 4,
        leve_allowance_refill_hours: 12,
        quest_damage_floor_percent: 0,
        quest_damage_percent: 100,
        normal_damage_percent: 100,
        boss_damage_percent: 100,
        shard_trade_in_marks: 0,
        player_trade: true,
        player_bazaar: true,
        bazaar_tax_percent: 5,
    };

    /// What a server runs with no settings file: retail, except the quest
    /// damage floor ([`QUEST_DAMAGE_FLOOR_DEFAULT`]) and the guild-mark
    /// income ([`SHARD_TRADE_IN_DEFAULT`]).
    pub const DEFAULT: Self = Self {
        quest_damage_floor_percent: QUEST_DAMAGE_FLOOR_DEFAULT as u32,
        shard_trade_in_marks: SHARD_TRADE_IN_DEFAULT as u32,
        ..Self::RETAIL
    };

    /// The settings file's values checked against their limits (logged).
    pub fn from_config(cfg: &crate::config::Config) -> Self {
        let (p, s, e, d) = (&cfg.progression, &cfg.storage, &cfg.economy, &cfg.drops);
        let l = &cfg.leves;
        let m = &cfg.monster_damage;
        let gm = &cfg.guild_marks;
        // `apply` clamps into the hard range, so the casts can't truncate.
        Self {
            level_cap: LEVEL_CAP.apply(p.level_cap) as i16,
            exp_rate_percent: EXP_RATE.apply(p.exp_rate_percent) as u32,
            crafting_gathering_exp_rate_percent: CRAFT_GATHER_EXP_RATE
                .apply(p.crafting_gathering_exp_rate_percent)
                as u32,
            bag_slots: BAG_SLOTS.apply(s.bag_slots) as u16,
            shop_price_percent: SHOP_PRICE.apply(e.shop_price_percent) as u32,
            chocobo_price_percent: CHOCOBO_PRICE.apply(e.chocobo_price_percent) as u32,
            gil_drop_percent: GIL_DROP.apply(e.gil_drop_percent) as u32,
            drop_rate_percent: DROP_RATE.apply(d.drop_rate_percent) as u32,
            rare_drop_percent: RARE_DROP.apply(d.rare_drop_percent) as u32,
            shard_chance_percent: SHARD_CHANCE.apply(d.shard_chance_percent) as u32,
            shard_count_max: SHARD_COUNT_MAX.apply(d.shard_count_max) as u8,
            crystal_chance_percent: CRYSTAL_CHANCE.apply(d.crystal_chance_percent) as u32,
            crystal_min_level: CRYSTAL_MIN_LEVEL.apply(d.crystal_min_level) as i16,
            leve_allowance_cap: LEVE_ALLOWANCE_CAP.apply(l.allowance_cap) as u16,
            leve_allowance_refill_amount: LEVE_ALLOWANCE_REFILL.apply(l.allowance_refill_amount)
                as u16,
            leve_allowance_refill_hours: LEVE_ALLOWANCE_HOURS.apply(l.allowance_refill_hours)
                as u16,
            quest_damage_floor_percent: QUEST_DAMAGE_FLOOR.apply(m.quest_floor_percent) as u32,
            quest_damage_percent: QUEST_DAMAGE.apply(m.quest_percent) as u32,
            normal_damage_percent: NORMAL_DAMAGE.apply(m.normal_percent) as u32,
            boss_damage_percent: BOSS_DAMAGE.apply(m.boss_percent) as u32,
            shard_trade_in_marks: SHARD_TRADE_IN.apply(gm.shard_trade_in) as u32,
            player_trade: e.player_trade,
            player_bazaar: e.player_bazaar,
            bazaar_tax_percent: BAZAAR_TAX.apply(e.bazaar_tax_percent) as u8,
        }
    }

    /// The damage multiplier a monster fights with, from its pool's
    /// `combatDmgMult` (None = 1.0): quest foes (below 1.0) are raised to
    /// the floor and scaled by `quest_percent`, ordinary monsters scaled by
    /// `normal_percent`, bosses and notorious monsters by `boss_percent`.
    pub fn monster_damage_mult(&self, pool_mult: Option<f64>) -> f64 {
        let mult = pool_mult.unwrap_or(1.0).max(0.0);
        let pct = |p: u32| f64::from(p) / 100.0;
        if (mult - 1.0).abs() <= f64::EPSILON {
            pct(self.normal_damage_percent)
        } else if mult < 1.0 {
            mult.max(pct(self.quest_damage_floor_percent)) * pct(self.quest_damage_percent)
        } else {
            mult * pct(self.boss_damage_percent)
        }
    }

    /// What a gil shop charges for goods whose retail price is `retail`
    /// (all units) and which an NPC buys back for `sell_back` (all units).
    /// Never below the buy-back price, so buying to sell back can't make
    /// gil; never above retail on that account either.
    pub fn shop_buy_price(&self, retail: i64, sell_back: i64) -> i64 {
        let floor = sell_back.clamp(0, retail.max(0));
        percent_of(retail, self.shop_price_percent).max(floor)
    }

    /// A chocobo gil cost whose retail price is `retail`.
    pub fn chocobo_price(&self, retail: i64) -> i64 {
        percent_of(retail, self.chocobo_price_percent)
    }

    /// Gil from a monster, leve or chest whose retail amount is `retail`.
    pub fn gil_reward(&self, retail: i64) -> i64 {
        percent_of(retail, self.gil_drop_percent)
    }

    /// The chance, per 10000, of a drop entry whose listed chance is
    /// `per_10000`: `drop_rate_percent`, and for a rare entry
    /// `rare_drop_percent` on top, capped at 10000 (certain).
    pub fn drop_chance(&self, per_10000: u32, rare: bool) -> u32 {
        let mut c = u64::from(per_10000) * u64::from(self.drop_rate_percent) / 100;
        if rare {
            c = c * u64::from(self.rare_drop_percent) / 100;
        }
        c.min(10_000) as u32
    }

    /// The HQ chance, per 10000, of a dropped item listed at `per_10000`:
    /// `rare_drop_percent`, capped at 10000.
    pub fn hq_chance(&self, per_10000: u32) -> u32 {
        (u64::from(per_10000) * u64::from(self.rare_drop_percent) / 100).min(10_000) as u32
    }

    /// The EXP rate for `class_id`.
    pub fn exp_rate_for(&self, class_id: u8) -> u32 {
        if is_crafter_or_gatherer(class_id) {
            self.crafting_gathering_exp_rate_percent
        } else {
            self.exp_rate_percent
        }
    }
}

impl Default for Gameplay {
    fn default() -> Self {
        Self::DEFAULT
    }
}

static CURRENT: RwLock<Gameplay> = RwLock::new(Gameplay::DEFAULT);

/// The gameplay settings in force (retail until [`install`]).
pub fn current() -> Gameplay {
    *CURRENT.read().unwrap_or_else(|e| e.into_inner())
}

/// Put `g` in force and log a one-line summary.
pub fn install(g: Gameplay) {
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = g;
    tracing::info!(
        level_cap = g.level_cap,
        exp_rate_percent = g.exp_rate_percent,
        crafting_gathering_exp_rate_percent = g.crafting_gathering_exp_rate_percent,
        bag_slots = g.bag_slots,
        shop_price_percent = g.shop_price_percent,
        chocobo_price_percent = g.chocobo_price_percent,
        gil_drop_percent = g.gil_drop_percent,
        drop_rate_percent = g.drop_rate_percent,
        rare_drop_percent = g.rare_drop_percent,
        shard_chance_percent = g.shard_chance_percent,
        shard_count_max = g.shard_count_max,
        crystal_chance_percent = g.crystal_chance_percent,
        crystal_min_level = g.crystal_min_level,
        leve_allowance_cap = g.leve_allowance_cap,
        leve_allowance_refill_amount = g.leve_allowance_refill_amount,
        leve_allowance_refill_hours = g.leve_allowance_refill_hours,
        quest_damage_floor_percent = g.quest_damage_floor_percent,
        quest_damage_percent = g.quest_damage_percent,
        normal_damage_percent = g.normal_damage_percent,
        boss_damage_percent = g.boss_damage_percent,
        shard_trade_in_marks = g.shard_trade_in_marks,
        player_trade = g.player_trade,
        player_bazaar = g.player_bazaar,
        bazaar_tax_percent = g.bazaar_tax_percent,
        "gameplay settings",
    );
}

/// Crafters (carpenter..culinarian, 29-36) and gatherers (miner, botanist,
/// fisher, 39-41).
pub fn is_crafter_or_gatherer(class_id: u8) -> bool {
    matches!(class_id, 29..=36 | 39..=41)
}

/// `exp` scaled by `percent`, rounded up (a gain never rounds away to
/// nothing at a positive rate, like the retail bonus folds). Losses and
/// zero pass through unscaled.
pub fn scale_exp(exp: i32, percent: u32) -> i32 {
    if exp <= 0 {
        return exp;
    }
    let scaled = (i64::from(exp) * i64::from(percent) + 99) / 100;
    scaled.min(i64::from(i32::MAX)) as i32
}

/// `value` x `percent` / 100, rounded to the nearest whole number.
pub fn percent_of(value: i64, percent: u32) -> i64 {
    (value.saturating_mul(i64::from(percent)) + 50).div_euclid(100)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_retail_except_the_quest_floor_and_marks() {
        let g = Gameplay::from_config(&crate::config::Config::default());
        assert_eq!(g, Gameplay::DEFAULT);
    }

    #[test]
    fn shipped_settings_file_is_the_default() {
        let raw = include_str!("../../settings/default/map.toml");
        let cfg: crate::config::Config = toml::from_str(raw).expect("map.toml parses");
        let g = Gameplay::from_config(&cfg);
        assert_eq!(g, Gameplay::DEFAULT);
    }

    #[test]
    fn out_of_range_values_are_clamped() {
        let cfg = crate::config::Config {
            progression: ProgressionSection {
                level_cap: 99,
                exp_rate_percent: -50,
                crafting_gathering_exp_rate_percent: 1_000_000,
            },
            storage: StorageSection { bag_slots: 500 },
            economy: EconomySection {
                shop_price_percent: 5000,
                chocobo_price_percent: -1,
                gil_drop_percent: 20_000,
                player_trade: false,
                player_bazaar: false,
                bazaar_tax_percent: 400,
            },
            drops: DropsSection {
                drop_rate_percent: 99_999,
                rare_drop_percent: -3,
                shard_chance_percent: 500,
                shard_count_max: 0,
                crystal_chance_percent: -5,
                crystal_min_level: 200,
            },
            leves: LevesSection {
                allowance_cap: 0,
                allowance_refill_amount: 5000,
                allowance_refill_hours: -12,
            },
            monster_damage: MonsterDamageSection {
                quest_floor_percent: 500,
                quest_percent: -1,
                normal_percent: 5000,
                boss_percent: 100,
            },
            guild_marks: GuildMarksSection { shard_trade_in: 25 },
            ..Default::default()
        };
        let g = Gameplay::from_config(&cfg);
        assert_eq!(g.quest_damage_floor_percent, 100);
        assert_eq!(g.quest_damage_percent, 0);
        assert_eq!(g.normal_damage_percent, 1000);
        assert_eq!(g.boss_damage_percent, 100);
        assert_eq!(g.shard_trade_in_marks, 19);
        assert_eq!(g.level_cap, 50);
        assert_eq!(g.exp_rate_percent, 0);
        assert_eq!(g.crafting_gathering_exp_rate_percent, 10_000);
        assert_eq!(g.bag_slots, 200);
        assert_eq!(g.shop_price_percent, 1000);
        assert_eq!(g.chocobo_price_percent, 0);
        assert_eq!(g.gil_drop_percent, 10_000);
        assert_eq!(g.drop_rate_percent, 10_000);
        assert_eq!(g.rare_drop_percent, 0);
        assert_eq!(g.shard_chance_percent, 100);
        assert_eq!(g.shard_count_max, 1);
        assert_eq!(g.crystal_chance_percent, 0);
        assert_eq!(g.crystal_min_level, 99);
        assert_eq!(g.leve_allowance_cap, 1);
        assert_eq!(g.leve_allowance_refill_amount, 999);
        assert_eq!(g.leve_allowance_refill_hours, 1);
        assert_eq!(g.bazaar_tax_percent, 100);
        assert!(!g.player_bazaar);
    }

    #[test]
    fn monster_damage_by_type() {
        let close = |a: f64, b: f64| assert!((a - b).abs() < 1e-9, "{a} != {b}");
        let r = Gameplay::RETAIL;
        close(r.monster_damage_mult(Some(0.15)), 0.15);
        close(r.monster_damage_mult(None), 1.0);
        close(r.monster_damage_mult(Some(1.6)), 1.6);
        let d = Gameplay::DEFAULT;
        close(d.monster_damage_mult(Some(0.15)), 0.35);
        close(d.monster_damage_mult(Some(0.25)), 0.35);
        close(d.monster_damage_mult(Some(0.5)), 0.5);
        close(d.monster_damage_mult(Some(0.0)), 0.35);
        close(d.monster_damage_mult(Some(1.0)), 1.0);
        close(d.monster_damage_mult(Some(1.3)), 1.3);
        let g = Gameplay {
            quest_damage_percent: 200,
            normal_damage_percent: 50,
            boss_damage_percent: 150,
            ..Gameplay::DEFAULT
        };
        close(g.monster_damage_mult(Some(0.2)), 0.7);
        close(g.monster_damage_mult(None), 0.5);
        close(g.monster_damage_mult(Some(1.2)), 1.8);
    }

    #[test]
    fn leve_allowance_limits() {
        // retail and inside the safe range: used as set
        assert_eq!(LEVE_ALLOWANCE_CAP.apply(99), 99);
        assert_eq!(LEVE_ALLOWANCE_REFILL.apply(4), 4);
        assert_eq!(LEVE_ALLOWANCE_HOURS.apply(12), 12);
        // risky (warned) but used
        assert_eq!(LEVE_ALLOWANCE_CAP.apply(500), 500);
        assert_eq!(LEVE_ALLOWANCE_REFILL.apply(0), 0);
        assert_eq!(LEVE_ALLOWANCE_HOURS.apply(100), 100);
        // past the hard range: the nearest end
        assert_eq!(LEVE_ALLOWANCE_CAP.apply(5000), 999);
        assert_eq!(LEVE_ALLOWANCE_CAP.apply(-1), 1);
        assert_eq!(LEVE_ALLOWANCE_REFILL.apply(-4), 0);
        assert_eq!(LEVE_ALLOWANCE_HOURS.apply(0), 1);
        assert_eq!(LEVE_ALLOWANCE_HOURS.apply(10_000), 720);
    }

    #[test]
    fn exp_at_200_percent_doubles_a_grant() {
        assert_eq!(scale_exp(750, 200), 1500);
        assert_eq!(scale_exp(750, 100), 750);
        assert_eq!(scale_exp(750, 0), 0);
        // rounds up: 1 EXP at 150% is 2, not 1
        assert_eq!(scale_exp(1, 150), 2);
        // losses aren't boosted
        assert_eq!(scale_exp(-40, 200), -40);
        // no overflow at the hard maximum
        assert_eq!(scale_exp(i32::MAX, 10_000), i32::MAX);
    }

    #[test]
    fn crafters_and_gatherers_get_their_own_rate() {
        let g = Gameplay {
            exp_rate_percent: 300,
            crafting_gathering_exp_rate_percent: 150,
            ..Gameplay::RETAIL
        };
        assert_eq!(g.exp_rate_for(2), 300); // pugilist
        assert_eq!(g.exp_rate_for(22), 300); // thaumaturge
        assert_eq!(g.exp_rate_for(29), 150); // carpenter
        assert_eq!(g.exp_rate_for(36), 150); // culinarian
        assert_eq!(g.exp_rate_for(39), 150); // miner
        assert_eq!(g.exp_rate_for(41), 150); // fisher
    }

    #[test]
    fn shop_prices_scale_but_never_below_the_buy_back_price() {
        let half = Gameplay {
            shop_price_percent: 50,
            ..Gameplay::RETAIL
        };
        assert_eq!(Gameplay::RETAIL.shop_buy_price(2700, 270), 2700);
        assert_eq!(half.shop_buy_price(2700, 270), 1350);
        let double = Gameplay {
            shop_price_percent: 200,
            ..Gameplay::RETAIL
        };
        assert_eq!(double.shop_buy_price(2700, 270), 5400);
        // free shops still charge what the NPC pays back
        let free = Gameplay {
            shop_price_percent: 0,
            ..Gameplay::RETAIL
        };
        assert_eq!(free.shop_buy_price(2700, 270), 270);
        // odd data: a buy-back above the price never raises it past retail
        assert_eq!(free.shop_buy_price(100, 500), 100);
        // hard maximum, dearest goods, a full stack: no overflow
        let max = Gameplay {
            shop_price_percent: 1000,
            ..Gameplay::RETAIL
        };
        assert!(max.shop_buy_price(99 * 514_800, 0) < i64::from(i32::MAX));
    }

    #[test]
    fn chocobo_and_gil_scale() {
        let g = Gameplay {
            chocobo_price_percent: 50,
            gil_drop_percent: 300,
            ..Gameplay::RETAIL
        };
        assert_eq!(g.chocobo_price(800), 400);
        assert_eq!(Gameplay::RETAIL.chocobo_price(800), 800);
        assert_eq!(g.gil_reward(140), 420);
        assert_eq!(Gameplay::RETAIL.gil_reward(140), 140);
    }

    #[test]
    fn drop_chances_scale_and_cap_at_certain() {
        let g = Gameplay {
            drop_rate_percent: 200,
            rare_drop_percent: 300,
            ..Gameplay::RETAIL
        };
        assert_eq!(Gameplay::RETAIL.drop_chance(1000, false), 1000);
        assert_eq!(g.drop_chance(1000, false), 2000);
        // rare: both multipliers
        assert_eq!(g.drop_chance(100, true), 600);
        // common entries don't get the rare boost
        assert_eq!(g.drop_chance(100, false), 200);
        // capped at 100%
        assert_eq!(g.drop_chance(8000, false), 10_000);
        assert_eq!(g.drop_chance(4000, true), 10_000);
        // HQ: the rare multiplier only
        assert_eq!(g.hq_chance(100), 300);
        assert_eq!(g.hq_chance(5000), 10_000);
    }
}
