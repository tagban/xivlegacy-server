//! `[raids]` in settings/map.toml: the raid duty timers (#710).
//!
//! Every raid (the GC raids and the summoner hard modes) counts down on
//! screen from the director's `startEvent` and puts the party out when the
//! count reaches zero (`startRaidClock` in scripts/lua/dungeon.lua). Both
//! read the limit through the Lua global `RaidLimitSeconds(minutes)`, which
//! scales a raid's retail minutes by `time_limit_multiplier`, so the
//! countdown the player sees and the moment they are put out always agree.

use std::sync::RwLock;

use common::bounded::Bounded;
use serde::Deserialize;

/// How much longer (or shorter) every raid timer runs than in 1.23b.
pub const TIME_LIMIT_MULTIPLIER: Bounded<f64> = Bounded {
    name: "raids.time_limit_multiplier",
    retail: 1.0,
    safe: 0.5..=3.0,
    hard: 0.25..=10.0,
    risky: "below 0.5 even a full party rarely beats a raid in time; above 3.0 a \
            raid copy can stay open for hours",
    breaks: "below 0.25 a 30-minute raid ends before the fight is reachable; \
             above 10 a copy can outlive a server day",
};

/// `[raids]` as written in the settings file.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RaidsSection {
    pub time_limit_multiplier: f64,
}

impl Default for RaidsSection {
    fn default() -> Self {
        Self {
            time_limit_multiplier: TIME_LIMIT_MULTIPLIER.retail,
        }
    }
}

/// The multiplier to use for `value`, logged when it isn't retail (a value
/// that isn't a number falls back to retail, with an error).
pub fn checked_multiplier(value: f64) -> f64 {
    if !value.is_finite() {
        tracing::error!(
            "setting out of range: {} = {value} is not a number; using {} instead",
            TIME_LIMIT_MULTIPLIER.name,
            TIME_LIMIT_MULTIPLIER.retail
        );
        return TIME_LIMIT_MULTIPLIER.retail;
    }
    TIME_LIMIT_MULTIPLIER.apply(value)
}

static MULTIPLIER: RwLock<f64> = RwLock::new(1.0);

/// Read `[raids]` once, at start-up.
pub fn configure(section: &RaidsSection) {
    let m = checked_multiplier(section.time_limit_multiplier);
    set_multiplier(m);
    tracing::info!(time_limit_multiplier = m, "raids");
}

fn set_multiplier(m: f64) {
    *MULTIPLIER.write().unwrap_or_else(|e| e.into_inner()) = m;
}

/// The multiplier in force (retail until [`configure`]).
pub fn multiplier() -> f64 {
    *MULTIPLIER.read().unwrap_or_else(|e| e.into_inner())
}

/// A raid's time limit in seconds: `minutes` (its retail limit) x `m`,
/// rounded to the nearest second.
pub fn limit_seconds(minutes: f64, m: f64) -> i64 {
    (minutes * 60.0 * m).round().max(0.0) as i64
}

/// Puts `m` in force for a test (the Lua test that checks the scripts use
/// it); restores retail when dropped.
#[cfg(test)]
pub(crate) struct TestMultiplier;

#[cfg(test)]
impl TestMultiplier {
    pub(crate) fn set(m: f64) -> Self {
        set_multiplier(m);
        Self
    }
}

#[cfg(test)]
impl Drop for TestMultiplier {
    fn drop(&mut self) {
        set_multiplier(TIME_LIMIT_MULTIPLIER.retail);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retail_is_one_and_the_default() {
        assert_eq!(RaidsSection::default().time_limit_multiplier, 1.0);
        assert_eq!(checked_multiplier(1.0), 1.0);
    }

    #[test]
    fn two_doubles_every_raid_timer() {
        assert_eq!(limit_seconds(30.0, 1.0), 1800);
        assert_eq!(limit_seconds(30.0, 2.0), 3600);
        assert_eq!(limit_seconds(60.0, 2.0), 7200);
        assert_eq!(limit_seconds(30.0, 1.5), 2700);
        assert_eq!(limit_seconds(0.0, 2.0), 0);
    }

    #[test]
    fn risky_values_are_used_and_out_of_range_values_clamped() {
        assert_eq!(checked_multiplier(0.4), 0.4);
        assert_eq!(checked_multiplier(4.0), 4.0);
        assert_eq!(checked_multiplier(0.1), 0.25);
        assert_eq!(checked_multiplier(50.0), 10.0);
        assert_eq!(checked_multiplier(-1.0), 0.25);
        assert_eq!(checked_multiplier(f64::NAN), 1.0);
        assert_eq!(checked_multiplier(f64::INFINITY), 1.0);
    }

    #[test]
    fn shipped_settings_file_is_retail() {
        let raw = include_str!("../../settings/default/map.toml");
        let cfg: crate::config::Config = toml::from_str(raw).expect("map.toml parses");
        assert_eq!(cfg.raids.time_limit_multiplier, 1.0);
    }

    #[test]
    fn the_settings_file_reads_it() {
        let s: RaidsSection = toml::from_str("time_limit_multiplier = 2.0").unwrap();
        assert_eq!(s.time_limit_multiplier, 2.0);
        assert!(toml::from_str::<RaidsSection>("time_limit_multiplier = 2").is_ok());
    }
}
