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

//! Game-loop ticker.
//!
//! Spawned from `main.rs` alongside `server::run`. Ticks at a configurable
//! cadence (default 100ms); each tick:
//!
//! 1. Advances the global millisecond clock.
//! 2. Walks every zone and, within each zone, every actor whose `zone_id`
//!    matches. For each actor, drives:
//!    - `StatusEffectContainer::update` → emits `StatusEvent`s.
//!    - `AIContainer::update`           → emits `BattleEvent`s.
//! 3. Drains and dispatches all typed outboxes (status / battle / area /
//!    inventory). Events route through the existing dispatcher functions,
//!    which turn them into real packets on session queues, DB writes, and
//!    Lua calls.
//!
//! The ticker holds `Arc` references to the `Database`, `WorldManager`,
//! `ActorRegistry`, and (later) `LuaEngine` — shareable and cheap to
//! clone into spawned tasks.

#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::RwLock;
use tokio::time::interval;

use crate::actor::Character;
use crate::actor::modifier::ModifierMap;
use crate::battle::controller::{ControllerOwnerView, LEASH_DISTANCE};
use crate::battle::outbox::{BattleEvent, BattleOutbox};
use crate::battle::target_find::{ActorArena, ActorView};
use crate::database::Database;
use crate::lua::LuaEngine;
use crate::status::{StatusEvent, StatusOutbox};
use crate::world_manager::WorldManager;
use crate::zone::outbox::AreaOutbox;
use crate::zone::zone::Zone;

use super::actor_registry::{ActorHandle, ActorKindTag, ActorRegistry};
use super::dispatcher::{dispatch_area_event, dispatch_battle_event, dispatch_status_event};

/// Inn rested-XP accrual rate: 1 percentage point per N seconds while
/// the player is parked in an `is_inn` zone. 60s gives a +100% rested
/// bonus across a full inn-night sleep without being so fast that an
/// AFK lunch break maxes the bar.
pub const INN_REST_INTERVAL_SECS: u32 = 60;
/// Cap for the rested-bonus pool — 100% is retail's effective max
/// (matches the `accruerest` GM-command clamp + `consume_rested_xp`'s
/// `rested_pct.min(100)` ceiling).
pub const INN_REST_BONUS_CAP: i32 = 100;

/// BattleNpc respawn delay — how many seconds after `apply_die`
/// elapses before the ticker brings the NPC back at its spawn
/// position. Retail tunes this per-spawner via
/// `server_battlenpc_spawn_locations.respawnTimeMs`; the value here
/// is the conservative default the spawner falls back to when the
/// per-row override is missing or zero. 30s is a reasonable
/// playtest value (Meteor's default is 60s).
pub const BNPC_DEFAULT_RESPAWN_SECS: u32 = 30;

/// Corpse linger time for one-shot (respawn-disabled) BattleNpcs — the
/// SEQ_005 tutorial wolves. Long enough for the collapse animation +
/// a beat, short enough that the field clears while the player is
/// still nearby. pmeteor's DeathState despawn timer is 10s.
pub const CORPSE_DESPAWN_SECS: u32 = 10;

/// Out-of-combat TP decay per 3 s regen tick, toward 0. pmeteor
/// Modifier.cs:178 (`Regain = 127, //TP regen, should be -90 out of
/// combat`) is the only numeric era source; pmeteor never wires the
/// base value, so the ticker supplies it here.
pub const OUT_OF_COMBAT_TP_DECAY_PER_TICK: i32 = 90;
/// Out-of-combat HP regen while the weapon is sheathed
/// (`MAIN_STATE_PASSIVE`), as % of max HP per 3 s regen tick.
/// UNATTESTED: no local 1.x source (wikis / Discord / pmeteor) records
/// the passive rate — only that sheathed heals faster than drawn.
/// Tunable; 2%/tick ≈ 2.5 min zero-to-full sheathed.
pub const PASSIVE_MODE_HP_REGEN_PERCENT: i32 = 2;
/// Out-of-combat HP regen with the weapon drawn but disengaged, as % of
/// max HP per 3 s regen tick. Same unattested/tunable caveat as
/// [`PASSIVE_MODE_HP_REGEN_PERCENT`].
pub const ACTIVE_MODE_HP_REGEN_PERCENT: i32 = 1;
/// Out-of-combat MP regen while the weapon is sheathed, as % of max MP
/// per 3 s regen tick (#421). 1.x players got MP back out of combat, and
/// it stopped in active mode (Engadget, "The Mog Log: Auto-Refresh",
/// 2011-03-12), so drawn or engaged gets none. The rate isn't recorded;
/// it matches the sheathed HP rate.
pub const PASSIVE_MODE_MP_REGEN_PERCENT: i32 = 2;

/// Per-actor death-state tick decision. Returned from the read-lock
/// scan inside `tick_zone` so the follow-up write lock + dispatcher
/// call happens after the read lock is released.
enum DeathTickAction {
    None,
    /// `Modifier::Raise > 0` on a dead actor — bring them back where
    /// they fell.
    AutoRevive,
    /// BattleNpc whose respawn timer has elapsed — snap back to
    /// spawn position + revive.
    Respawn,
    /// One-shot (respawn-disabled) BattleNpc whose corpse-linger timer
    /// elapsed — broadcast RemoveActor + drop from registry/grid.
    Despawn,
}

#[derive(Debug, Clone, Copy)]
pub struct TickerConfig {
    /// Tick period. Retail runs the zone thread ~every 333 ms, but 100 ms
    /// keeps combat + regen crisper without adding much load.
    pub tick_interval: Duration,
}

impl Default for TickerConfig {
    fn default() -> Self {
        Self {
            tick_interval: Duration::from_millis(100),
        }
    }
}

pub struct GameTicker {
    pub config: TickerConfig,
    pub world: Arc<WorldManager>,
    pub registry: Arc<ActorRegistry>,
    pub db: Arc<Database>,
    /// Optional Lua engine — when present, combat-side hooks like
    /// `onKillBNpc` can fire from the ticker's `dispatch_battle_event`
    /// path. Test harnesses pass `None`; main.rs wires the real engine.
    pub lua: Option<Arc<LuaEngine>>,
    /// Shared gamedata catalogs (items, quests, recipes, passive GL).
    /// Pulled from `lua.catalogs()` when a real `LuaEngine` is present;
    /// otherwise an empty instance so test harnesses don't need to wire
    /// up Catalogs just to run the ticker. The dispatchers consume this
    /// (gear-paramBonus summer reads `items`).
    pub catalogs: Arc<crate::lua::Catalogs>,
    /// Last `now_ms` the per-content-area `onUpdate` driver fired —
    /// delta-gated (see `tick_once`).
    last_content_update_ms: tokio::sync::Mutex<u64>,
}

impl GameTicker {
    pub fn new(
        config: TickerConfig,
        world: Arc<WorldManager>,
        registry: Arc<ActorRegistry>,
        db: Arc<Database>,
    ) -> Self {
        Self::with_lua(config, world, registry, db, None)
    }

    pub fn with_lua(
        config: TickerConfig,
        world: Arc<WorldManager>,
        registry: Arc<ActorRegistry>,
        db: Arc<Database>,
        lua: Option<Arc<LuaEngine>>,
    ) -> Self {
        let catalogs = lua
            .as_ref()
            .map(|l| l.catalogs().clone())
            .unwrap_or_else(|| Arc::new(crate::lua::Catalogs::default()));
        // Anchor the shared battle clock now so AI deadlines armed
        // before the first frame (login-time engages) share the domain.
        let _ = crate::runtime::clock::server_now_ms();
        Self {
            config,
            world,
            registry,
            db,
            lua,
            catalogs,
            last_content_update_ms: tokio::sync::Mutex::new(0),
        }
    }

    /// Run forever — suitable for `tokio::spawn`. Returns only on error.
    pub async fn run(self) -> ! {
        tracing::info!(
            interval_ms = self.config.tick_interval.as_millis() as u64,
            has_lua = self.lua.is_some(),
            "game ticker started",
        );
        let mut int = interval(self.config.tick_interval);
        // The first tick fires immediately; we want the period to apply
        // between ticks.
        int.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut frames: u64 = 0;
        loop {
            int.tick().await;
            // Shared battle-clock anchor (`runtime/clock.rs`) — the same
            // domain `apply_actor_engage` / the set-target engage arm use
            // to arm `AttackState.next_swing_ms`. The loop arithmetic
            // below is unchanged; only the anchor is shared. (#28 S0.2.)
            let now_ms = crate::runtime::clock::server_now_ms();
            self.tick_once(now_ms).await;
            frames += 1;
            // Seasonal events start and stop by date, night NPCs come and
            // go with the Eorzean hour, and a script can make one vanish:
            // every 10 s, take hidden event NPCs off the clients that have
            // them.
            if frames.is_multiple_of(100) {
                let removed = self.world.remove_inactive_seasonal_actors().await;
                if removed > 0 {
                    tracing::info!(removed, "seasonal event NPCs removed");
                }
                let looks = self.world.refresh_seasonal_looks(&self.registry).await;
                if looks > 0 {
                    tracing::info!(players = looks, "seasonal weather and music sent");
                }
                self.world.refresh_special_event_work(&self.registry).await;
                // Atomos opens and closes over its camps by the Eorzean
                // hour while its event runs (crate::atomos).
                crate::atomos::tick(&self.world, &self.registry, &self.db).await;
                // A zone change the client never finished (#585).
                crate::zone_in_trace::report_stuck();
            }
            // Liveness heartbeat — a frozen/starved ticker (the SEQ_005
            // wait(1) continuation silently never firing) is otherwise
            // invisible in the logs. Scheduler depths included so a
            // parked-but-never-drained coroutine is directly visible.
            if frames.is_multiple_of(100) {
                let (t, s, e) = self
                    .lua
                    .as_ref()
                    .and_then(|l| {
                        l.scheduler().lock().ok().map(|sch| {
                            (
                                sch.pending_time_count(),
                                sch.pending_signal_count(),
                                sch.pending_event_count(),
                            )
                        })
                    })
                    .unwrap_or((usize::MAX, usize::MAX, usize::MAX));
                tracing::debug!(
                    frames,
                    now_ms,
                    parked_time = t,
                    parked_signal = s,
                    parked_event = e,
                    "game ticker heartbeat",
                );
            }
        }
    }

    /// One pass of the tick loop. Exposed separately so tests can call it
    /// without waiting on the interval.
    pub async fn tick_once(&self, now_ms: u64) {
        let zone_ids = self.world.zone_ids().await;
        for zone_id in zone_ids {
            let Some(zone_arc) = self.world.zone(zone_id).await else {
                continue;
            };
            self.tick_zone(now_ms, zone_id, &zone_arc).await;
        }
        crate::leve::battle::tick(
            now_ms,
            &self.registry,
            &self.world,
            &self.db,
            self.lua.as_ref(),
        )
        .await;
        // Lua coroutine scheduler — resume every parked-on-time
        // coroutine whose deadline passed this frame (director
        // `main` scripts that yielded on `wait(N)`, player-script
        // coroutines from the same pool). Commands emitted by the
        // resumed slices drain through the shared runtime pipeline
        // so a resumed `director:EndGuildleve(true)` fan-out hits
        // the dispatcher + seal accrual same as a fresh script call.
        if let Some(lua) = self.lua.as_ref() {
            let lua = lua.clone();
            let resumed = match tokio::task::spawn_blocking(move || lua.tick()).await {
                Ok(batches) => batches,
                Err(e) => {
                    // A panic inside the scheduler tick would otherwise
                    // vanish into `unwrap_or_default()` — and a panicked
                    // resume means a parked coroutine was lost.
                    tracing::warn!(error = %e, "lua scheduler tick panicked");
                    Vec::new()
                }
            };
            // Per-owner batches: a coroutine resumed off a `wait(n)` may
            // queue EVENT-flavoured commands (the SEQ_005 director's
            // post-`wait(1)` `kickEventContinue` + `processTtrBtl002`
            // RunEventFunction) which the plain runtime drain DROPS at
            // its catch-all. Route batches with a known owner player
            // through the event bridge — same path the F-press command
            // dispatch uses — and fall back to the runtime drain for
            // ownerless coroutines. (Garlemald-Server #28.)
            for (owner, cmds) in resumed {
                let handle = if owner != 0 {
                    self.registry.get(owner).await
                } else {
                    None
                };
                if let Some(handle) = handle {
                    crate::runtime::quest_apply::apply_event_script_commands(
                        &handle,
                        cmds,
                        &self.registry,
                        &self.db,
                        &self.world,
                        self.lua.as_ref(),
                    )
                    .await;
                } else {
                    crate::runtime::quest_apply::apply_runtime_lua_commands(
                        cmds,
                        &self.registry,
                        &self.db,
                        &self.world,
                        self.lua.as_ref(),
                    )
                    .await;
                }
            }
        }

        // B6 of the SEQ_005 unblock plan: per-active-content-area
        // `onUpdate(tick, area)` driver. The combat tutorial's
        // `SimpleContent30010.lua::onUpdate` polls for engagement
        // state every tick and engages allies when it detects the
        // player in combat. We fire it every CONTENT_UPDATE_PERIOD_MS
        // milliseconds (~500ms by default) — the C# `Director`
        // tick interval. Sessions without an active content script
        // are skipped.
        const CONTENT_UPDATE_PERIOD_MS: u64 = 500;
        // Delta-based gate — `now_ms.is_multiple_of(500)` almost never
        // fired in production because `start.elapsed().as_millis()`
        // jitters off the exact multiples (the live SEQ_005 sessions
        // show ZERO content onUpdate activity — the ally-engage loop
        // was never running). (Garlemald-Server #28.)
        let content_due = {
            let mut last = self.last_content_update_ms.lock().await;
            if now_ms.saturating_sub(*last) >= CONTENT_UPDATE_PERIOD_MS {
                *last = now_ms;
                true
            } else {
                false
            }
        };
        // Close login windows once the client has finished loading (its
        // `/_init`, then 0x0007s gone quiet) or at the deadline, and apply
        // the zone change each held (#585).
        {
            let now_ms = crate::runtime::clock::server_now_ms();
            for session in self.world.all_sessions().await {
                if !crate::processor::login_window_due(&session, now_ms) {
                    continue;
                }
                let at_deadline = now_ms >= session.login_settle_deadline_ms;
                let Some(mut snap) = self.world.session(session.id).await else {
                    continue;
                };
                snap.defer_warps_until_zone_in_ack = false;
                snap.login_settle_deadline_ms = 0;
                snap.login_init_seen = false;
                snap.login_last_ack_ms = 0;
                let held = snap.deferred_login_warp.take();
                self.world.upsert_session(snap).await;
                tracing::info!(
                    session = session.id,
                    held_warp = held.is_some(),
                    at_deadline,
                    "login window closed (client done loading, #585)",
                );
                if let Some(w) = held {
                    crate::runtime::quest_apply::apply_do_zone_change(
                        w.player_id,
                        w.zone_id,
                        w.private_area,
                        w.private_area_type,
                        w.spawn_type,
                        w.x,
                        w.y,
                        w.z,
                        w.rotation,
                        &self.registry,
                        &self.db,
                        &self.world,
                        self.lua.as_ref(),
                    )
                    .await;
                }
                crate::runtime::quest_apply::remind_unread_npc_ls_calls(
                    session.id,
                    &self.registry,
                    &self.world,
                )
                .await;
            }
        }
        // Deferred zone-in bundles (retail same-region pacing — see
        // `apply_do_zone_change`). Fire once due; while parked, the
        // position handler holds stale client coordinate reports off
        // the warp destination.
        {
            let now_unix_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            for session in self.world.all_sessions().await {
                let Some(pending) = session.pending_zone_in.clone() else {
                    continue;
                };
                if now_unix_ms < pending.fire_at_unix_ms {
                    continue;
                }
                if let Some(mut snap) = self.world.session(session.id).await {
                    snap.pending_zone_in = None;
                    self.world.upsert_session(snap).await;
                }
                self.world
                    .send_zone_in_bundle(
                        &self.registry,
                        &self.db,
                        self.lua.as_ref(),
                        session.id,
                        pending.spawn_type,
                        pending.commit_keep_list,
                    )
                    .await;
                if pending.notify_private_area
                    && let Some(client) = self.world.client(session.id).await
                {
                    let mut msg = crate::packets::send::misc::build_text_sheet_no_source_x28(
                        crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
                        crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
                        34108,
                        0x20,
                    );
                    msg.set_target_id(session.id);
                    client.send_bytes(msg.to_bytes()).await;
                }
                tracing::info!(
                    session = session.id,
                    "deferred zone-in bundle dispatched (retail same-region pacing)",
                );
            }
        }

        if content_due && let Some(lua) = self.lua.as_ref() {
            let sessions = self.world.all_sessions().await;
            for session in sessions {
                let Some(active) = session.active_content_script.clone() else {
                    continue;
                };
                // One driver per copy: the owner's session runs it.
                if active.party_member {
                    continue;
                }
                // Park the content driver until the client has finished
                // loading into the instance (it echoed its post-warp zone-in,
                // setting `content_warp_acked`). Driving the escort/combat
                // before then fires actor packets at a still-loading client
                // and crashes it. (Garlemald-Server #46.)
                if !session.content_warp_acked {
                    continue;
                }
                // Boss rooms: gates that close behind the party, and the
                // way back to the entrance after a lost fight.
                crate::runtime::dungeon_fight::tick_boss_fights(
                    now_ms,
                    &self.registry,
                    &self.world,
                    &self.db,
                    active.parent_zone_id,
                    active.instance_id,
                )
                .await;
                // The Aurum Vale's gold gas and goldbile pools.
                crate::runtime::aurum_hazards::tick(
                    now_ms,
                    &self.registry,
                    &self.world,
                    &self.db,
                    lua,
                    active.parent_zone_id,
                    active.instance_id,
                )
                .await;
                let script_path = lua.resolver().content(&active.content_script);
                if !script_path.exists() {
                    continue;
                }
                let placeholder_queue = crate::lua::command::CommandQueue::new();
                let (players_vec, allies_vec, monsters_vec) = build_content_rosters(
                    &self.registry,
                    &session,
                    &active,
                    placeholder_queue.clone(),
                )
                .await;

                let area = crate::lua::userdata::LuaContentArea {
                    parent_zone_id: active.parent_zone_id,
                    area_name: active.area_name.clone(),
                    area_class_path: active.area_class_path.clone(),
                    director_name: active.director_name.clone(),
                    director_actor_id: active.director_actor_id,
                    instance_id: active.instance_id,
                    slot: crate::content_instance::get(active.instance_id).map_or(0, |i| i.slot),
                    queue: placeholder_queue,
                    players: players_vec,
                    allies: allies_vec,
                    monsters: monsters_vec,
                };
                let lua_clone = lua.clone();
                let tick = now_ms / CONTENT_UPDATE_PERIOD_MS;
                let result = tokio::task::spawn_blocking(move || {
                    lua_clone.call_content_on_update(&script_path, tick, area)
                })
                .await;
                let partial = match result {
                    Ok(p) => p,
                    Err(_) => continue,
                };
                if let Some(e) = partial.error {
                    tracing::debug!(
                        session = session.id,
                        content_script = %active.content_script,
                        error = %e,
                        "content onUpdate errored (likely missing binding — Phase B6 expected)",
                    );
                }
                if !partial.commands.is_empty() {
                    // Route through the EVENT bridge with the owning
                    // player's handle so content scripts can `sendSignal`
                    // (resuming parked director beats — the S4.1 kill
                    // gate's `battleComplete` shape) and emit event-
                    // flavoured commands; both were silent drops on the
                    // plain runtime drain. The bridge falls back to the
                    // same runtime appliers for everything else, so this
                    // is a strict superset. (#28 S1.4.)
                    if let Some(handle) = self.registry.by_session(session.id).await {
                        crate::runtime::quest_apply::apply_event_script_commands(
                            &handle,
                            partial.commands,
                            &self.registry,
                            &self.db,
                            &self.world,
                            self.lua.as_ref(),
                        )
                        .await;
                    } else {
                        crate::runtime::quest_apply::apply_runtime_lua_commands(
                            partial.commands,
                            &self.registry,
                            &self.db,
                            &self.world,
                            self.lua.as_ref(),
                        )
                        .await;
                    }
                }
            }
        }
    }

    /// A rented chocobo whose time is up goes home (#981). The rental end
    /// is wall-clock (`StartChocoboRental` stamps `unix_timestamp()`), so
    /// it is compared with wall-clock time, never the ticker's
    /// server-start-relative `now_ms` (which never reached it: rentals
    /// never ended). The dismount waits while the player is in an event
    /// (talk, menu, cutscene) or a warp, then runs the ride command
    /// script's `onRentalExpired`: the same dismount as the chocobo icon,
    /// plus the rental's own line.
    async fn end_rental_if_expired(&self, handle: &ActorHandle) {
        let now = common::utils::unix_timestamp() as u32;
        let over_on_foot = {
            let mut c = handle.character.write().await;
            let expire = c.chara.rental_expire_time;
            if expire == 0 {
                return;
            }
            if expire > now {
                // Also a rental kept on foot in a town or duty after a
                // relog (#987): the next zone-in that allows riding
                // remounts it, so it waits here.
                c.chara.rental_min_left = rental_minutes_left(expire, now);
                return;
            }
            // Off the bird some other way (a death, a world-end wipe, a
            // relog into a town): the rental is over, with nothing left to
            // dismount.
            if c.base.current_main_state != crate::actor::MAIN_STATE_MOUNTED {
                c.chara.rental_expire_time = 0;
                c.chara.rental_min_left = 0;
                true
            } else {
                false
            }
        };
        if over_on_foot {
            crate::runtime::quest_apply::save_rental_end(&self.db, handle.actor_id, 0).await;
            return;
        }
        // The event the client is playing, not `event_session`: a script's
        // `player:EndEvent()` never clears that one (see the dispatcher).
        if crate::event::dispatcher::in_event_with_client(handle.actor_id) {
            return;
        }
        if let Some(session) = self.world.session(handle.session_id).await
            && (session.reload_in_flight
                || session.pending_zone_in.is_some()
                || session.warp_position_pending)
        {
            return;
        }
        let snapshot = {
            let mut c = handle.character.write().await;
            // The lock was let go for the session read: recheck that the
            // rental is still there, still over, and still being ridden.
            let expire = c.chara.rental_expire_time;
            if expire == 0
                || expire > now
                || c.base.current_main_state != crate::actor::MAIN_STATE_MOUNTED
            {
                return;
            }
            // Once only: the script's dismount clears it too, but a missing
            // or failing script must not retry every tick.
            c.chara.rental_min_left = 0;
            let snapshot = crate::processor::build_player_snapshot_from_character(&c);
            c.chara.rental_expire_time = 0;
            snapshot
        };
        crate::runtime::quest_apply::save_rental_end(&self.db, handle.actor_id, 0).await;
        let Some(lua) = self.lua.as_ref() else {
            return;
        };
        let script = lua.resolver().command("ChocoboRideCommand");
        let lua_clone = lua.clone();
        let result = tokio::task::spawn_blocking(move || {
            lua_clone.call_player_hook_best_effort(&script, "onRentalExpired", snapshot)
        })
        .await;
        let Ok(partial) = result else {
            return;
        };
        if let Some(e) = partial.error {
            tracing::warn!(player = handle.actor_id, error = %e, "rental expiry script failed");
        }
        crate::runtime::quest_apply::apply_runtime_lua_commands(
            partial.commands,
            &self.registry,
            &self.db,
            &self.world,
            self.lua.as_ref(),
        )
        .await;
        tracing::info!(player = handle.actor_id, "chocobo rental ended");
    }

    /// A rental kept on foot (#987: a relog in a town, a private area or a
    /// duty) gets its bird back once the player may ride: time left, alive,
    /// on foot and passive (not fighting), no event playing on the client,
    /// no zone change or login in flight, and riding allowed here
    /// (`world_manager::may_ride_here`, the zone-in remount's check). Same
    /// live steps as the chocobo lender's `mountChocobo`, so the rider and
    /// everyone nearby see it at once.
    async fn remount_kept_rental(&self, handle: &ActorHandle, zone_can_ride: bool) {
        use crate::actor::{MAIN_STATE_MOUNTED, MAIN_STATE_PASSIVE};
        let now = common::utils::unix_timestamp() as u32;
        let kept = |c: &crate::actor::Character| {
            c.chara.rental_expire_time > now
                && c.chara.mount_state == 0
                && c.base.current_main_state == MAIN_STATE_PASSIVE
                && !c.ai_container.is_engaged()
        };
        if !zone_can_ride || !kept(&*handle.character.read().await) {
            return;
        }
        if crate::event::dispatcher::in_event_with_client(handle.actor_id) {
            return;
        }
        let Some(session) = self.world.session(handle.session_id).await else {
            return;
        };
        // A login is the zone-in remount's (the bundle carries the bird);
        // live packets before the client has loaded would race it.
        if session.reload_in_flight
            || session.pending_zone_in.is_some()
            || session.warp_position_pending
            || crate::processor::login_window_held(&session)
            || !crate::world_manager::may_ride_here(zone_can_ride, &session)
        {
            return;
        }
        let minutes_left = {
            let mut c = handle.character.write().await;
            // The locks were let go for the session read: recheck.
            if !kept(&c) {
                return;
            }
            c.chara.mount_state = 1;
            c.chara.rental_min_left = rental_minutes_left(c.chara.rental_expire_time, now);
            c.chara.rental_min_left
        };
        let (id, reg, world) = (handle.actor_id, &*self.registry, &*self.world);
        crate::runtime::quest_apply::apply_change_music(id, 64, reg, world).await;
        crate::runtime::quest_apply::apply_send_mount_appearance(id, reg, world).await;
        crate::runtime::quest_apply::apply_change_speed(id, 0.0, 5.0, 10.0, 10.0, reg, world).await;
        crate::runtime::quest_apply::apply_change_state(
            id,
            MAIN_STATE_MOUNTED,
            reg,
            world,
            self.lua.as_ref(),
        )
        .await;
        tracing::info!(
            player = id,
            minutes_left,
            "kept rental: back on the bird where riding is allowed",
        );
    }

    async fn tick_zone(&self, now_ms: u64, zone_id: u32, zone: &Arc<RwLock<Zone>>) {
        let actors = self.registry.actors_in_zone(zone_id).await;
        // Hoist the zone's `is_inn` flag once per tick so the per-actor
        // rest-bonus loop doesn't have to re-acquire the read lock.
        let (zone_is_inn, zone_can_ride) = {
            let z = zone.read().await;
            (z.core.is_inn, z.core.can_ride_chocobo)
        };
        // Everyone's level, once per tick: the zone's own actor views
        // don't carry it, and the aggro level-gap rule needs it.
        let mut levels: std::collections::HashMap<u32, i16> =
            std::collections::HashMap::with_capacity(actors.len());
        for h in &actors {
            levels.insert(h.actor_id, h.character.read().await.chara.level);
        }

        for handle in actors {
            let mut status_outbox = StatusOutbox::new();
            let mut battle_outbox = BattleOutbox::new();

            // Drive status effects + AI while holding the character write lock.
            let dot_source;
            let mut owner_view = {
                let mut chara = handle.character.write().await;
                // Before the tick: the effect may end with this very tick.
                dot_source = damage_over_time_source(&chara, handle.is_player());
                tick_status(&mut chara, now_ms, &mut status_outbox);
                build_owner_view(&chara, handle.actor_id, zone_id)
            };
            // The target's body size, for edge-to-edge reach (#506).
            // Read after our own lock is released.
            if let Some(target_id) = owner_view.current_target_actor_id
                && target_id != handle.actor_id
                && let Some(target) = self.registry.get(target_id).await
            {
                owner_view.target_body_radius = crate::battle::body_size::body_radius(
                    target.character.read().await.chara.model_id,
                );
            }

            // AIContainer::update needs an ActorArena — the zone itself.
            // The movement intent (#28 S2.2) is taken in the same lock
            // scope, gated on `can_change_state()` — a Magic state on
            // top suppresses the step (pmeteor's HasMoved cast-interrupt
            // rule, satisfied without implementing interrupts).
            //
            // Corpses don't think and don't walk: a DEAD actor's
            // controller could still hold a MoveTo from its final tick
            // (live SEQ_005: a killed wolf glided away in its death
            // pose) — skip the whole AI/movement pass while dead. The
            // death-state housekeeping below owns dead actors.
            let is_dead_actor = {
                let chara = handle.character.read().await;
                chara.base.current_main_state == crate::actor::MAIN_STATE_DEAD
            };
            if !is_dead_actor && matches!(handle.kind, ActorKindTag::Ally) {
                ally_support_pass(&self.registry, zone, &handle, now_ms, &mut battle_outbox).await;
            }
            if !is_dead_actor && matches!(handle.kind, ActorKindTag::BattleNpc) {
                Box::pin(mob_link_assist(&self.registry, zone, &handle)).await;
            }
            let movement = if is_dead_actor {
                let mut chara = handle.character.write().await;
                chara.ai_container.pending_movement = None;
                None
            } else {
                let zone_read = zone.read().await;
                let mut chara = handle.character.write().await;
                let arena = LeveledArena {
                    zone: &zone_read,
                    levels: &levels,
                };
                chara
                    .ai_container
                    .update(now_ms, owner_view, &arena, &mut battle_outbox);
                if chara.ai_container.can_change_state() {
                    chara.ai_container.pending_movement.take()
                } else {
                    chara.ai_container.pending_movement = None;
                    None
                }
            };
            if let Some(step) = movement {
                apply_npc_movement_step(&self.world, &self.registry, zone, &handle, step).await;
            }

            // A knockback's sped-up run is over: others get the usual
            // speed again (dispatcher `apply_knockback`).
            let restore = {
                let mut chara = handle.character.write().await;
                if chara.knockback_speed_until_ms != 0 && now_ms >= chara.knockback_speed_until_ms {
                    chara.knockback_speed_until_ms = 0;
                    Some(chara.speed_sent)
                } else {
                    None
                }
            };
            if let Some(multiplier) = restore {
                let sub = crate::packets::send::actor::build_set_actor_speed_scaled(
                    handle.actor_id,
                    multiplier,
                );
                crate::runtime::broadcast::broadcast_around_actor(
                    &self.world,
                    &self.registry,
                    zone,
                    handle.actor_id,
                    sub.to_bytes(),
                )
                .await;
            }

            // Chocobo rental expiry (#981): see `end_rental_if_expired`.
            // Then a rental kept on foot (#987) gets its bird back once the
            // player is somewhere riding is allowed (a seamless walk out of
            // a town never runs the zone-in remount).
            if matches!(handle.kind, ActorKindTag::Player) {
                self.end_rental_if_expired(&handle).await;
                self.remount_kept_rental(&handle, zone_can_ride).await;
            }

            // Inn auto-accrual — Tier 4 #17 follow-up. While the
            // player is in an `is_inn` zone, accumulate `restBonus`
            // toward the +100% cap.
            //
            // Accrual rate: 1% per `INN_REST_INTERVAL_SECS` (default
            // 60s) — coarse enough that long inn stays visibly fill
            // the bar without a cliff. Persistence is deferred to the
            // logout / explicit-flush path so each tick stays a
            // single in-memory increment; `Database::set_rest_bonus_exp_rate`
            // already exists when we choose to flush.
            {
                let tick_utc = (now_ms / 1000) as u32;
                let mut chara = handle.character.write().await;
                if zone_is_inn && chara.chara.rest_bonus_exp_rate < INN_REST_BONUS_CAP {
                    if chara.chara.last_rest_accrual_utc == 0 {
                        // Fresh entry — anchor the accrual window
                        // without granting points. Subsequent ticks
                        // measure elapsed time from here.
                        chara.chara.last_rest_accrual_utc = tick_utc;
                    } else {
                        let elapsed_since_last =
                            tick_utc.saturating_sub(chara.chara.last_rest_accrual_utc);
                        let earned = (elapsed_since_last / INN_REST_INTERVAL_SECS) as i32;
                        if earned > 0 {
                            chara.chara.rest_bonus_exp_rate =
                                (chara.chara.rest_bonus_exp_rate + earned).min(INN_REST_BONUS_CAP);
                            // Advance the anchor by exactly the
                            // earned amount * interval so any
                            // sub-interval remainder carries to the
                            // next tick instead of being lost.
                            chara.chara.last_rest_accrual_utc = chara
                                .chara
                                .last_rest_accrual_utc
                                .saturating_add(earned as u32 * INN_REST_INTERVAL_SECS);
                        }
                    }
                } else if !zone_is_inn {
                    // Player left the inn (or this is a non-inn
                    // tick) — reset the anchor so a future inn entry
                    // starts a fresh accrual window.
                    chara.chara.last_rest_accrual_utc = 0;
                }
            }

            // ---- Death-state housekeeping (Tier 1 #7 follow-up) ----
            //   * `Modifier::Raise > 0` — auto-revive a dead actor on
            //     the next tick (Players + NPCs alike). Mirrors
            //     Meteor's `Spawn` tail when a Raise modifier catches
            //     the actor before the despawn timer fires. Modifier
            //     stays in place — the matching status effect
            //     (Medic raise, Phoenix down) owns its own
            //     decay/cleanup.
            //   * BattleNpc respawn timer — for non-Player actors,
            //     when `time_of_death_utc + BNPC_DEFAULT_RESPAWN_SECS
            //     <= now`, restore HP/MP to max + flip back to
            //     PASSIVE at the spawn position. Player home-point
            //     revive is *not* automatic; it waits on a future
            //     packet handler.
            let action = {
                let chara = handle.character.read().await;
                if chara.base.current_main_state != crate::actor::MAIN_STATE_DEAD {
                    DeathTickAction::None
                } else {
                    let raise = chara.chara.mods.get(crate::actor::Modifier::Raise);
                    if raise > 0.0 {
                        DeathTickAction::AutoRevive
                    } else if !matches!(handle.kind, ActorKindTag::Player)
                        && !chara.chara.respawn_disabled
                        && chara.chara.time_of_death_utc != 0
                        // Not while a player holds it in Monster Mode.
                        && crate::runtime::monster_mode::may_respawn(handle.actor_id)
                        // `time_of_death_utc` is wall-clock (apply_die
                        // stamps `unix_timestamp()`), so the comparison
                        // must read wall-clock too — never the ticker's
                        // server-start-relative `now_ms`. (#28 S0.2:
                        // one clock domain per field, asserted in
                        // `respawn_timer_compares_wall_clock`.)
                        && common::utils::unix_timestamp() as u32
                            >= chara
                                .chara
                                .time_of_death_utc
                                .saturating_add(BNPC_DEFAULT_RESPAWN_SECS)
                    {
                        DeathTickAction::Respawn
                    } else if !matches!(handle.kind, ActorKindTag::Player)
                        && chara.chara.respawn_disabled
                        && chara.chara.time_of_death_utc != 0
                        && crate::runtime::monster_mode::may_respawn(handle.actor_id)
                        && common::utils::unix_timestamp() as u32
                            >= chara
                                .chara
                                .time_of_death_utc
                                .saturating_add(CORPSE_DESPAWN_SECS)
                    {
                        // One-shot (respawn-disabled) BNpcs — the SEQ_005
                        // tutorial wolves — fade their corpse instead of
                        // respawning (pmeteor DeathState: despawn timer
                        // after the collapse). Registry removal inside
                        // the applier is the once-only latch. (#28.)
                        DeathTickAction::Despawn
                    } else {
                        DeathTickAction::None
                    }
                }
            };
            match action {
                DeathTickAction::None => {}
                DeathTickAction::Despawn => {
                    crate::runtime::monster_mode::on_respawn(handle.actor_id);
                    crate::runtime::quest_apply::apply_despawn_actor(
                        zone_id,
                        handle.actor_id,
                        &self.registry,
                        &self.world,
                    )
                    .await;
                }
                DeathTickAction::AutoRevive | DeathTickAction::Respawn => {
                    // For respawn, also snap back to the spawn
                    // position before reviving — matches Meteor's
                    // BattleNpc respawn flow which restores to the
                    // initial spawn coords. AutoRevive (raise) just
                    // brings the actor back where they fell.
                    let respawn = matches!(action, DeathTickAction::Respawn);
                    if respawn {
                        let spawn = {
                            let mut c = handle.character.write().await;
                            let (sx, sy, sz) = (c.chara.spawn_x, c.chara.spawn_y, c.chara.spawn_z);
                            c.base.position_x = sx;
                            c.base.position_y = sy;
                            c.base.position_z = sz;
                            common::Vector3::new(sx, sy, sz)
                        };
                        // The spatial grid too: instance streaming and
                        // the AI radius queries read positions from it.
                        let mut ob = AreaOutbox::new();
                        zone.write().await.core.update_actor_position(
                            handle.actor_id,
                            spawn,
                            &mut ob,
                        );
                    }
                    crate::runtime::dispatcher::apply_revive(
                        handle.actor_id,
                        &self.registry,
                        &self.world,
                        zone,
                    )
                    .await;
                    if respawn {
                        crate::runtime::monster_mode::on_respawn(handle.actor_id);
                        // Clients faded the corpse; a state flip alone
                        // never brings it back. Drop it from their actor
                        // tables so streaming spawns it afresh, alive.
                        self.world
                            .forget_actor_for_all_sessions(handle.actor_id)
                            .await;
                    }
                }
            }

            for e in status_outbox.drain() {
                let hurts = matches!(e, StatusEvent::HpTick { delta, .. } if delta < 0);
                dispatch_status_event(&e, &self.registry, &self.world, &self.db, &self.catalogs)
                    .await;
                if hurts
                    && Box::pin(crate::runtime::dispatcher::die_if_tick_killed(
                        handle.actor_id,
                        dot_source,
                        &self.registry,
                        &self.world,
                        zone,
                        self.lua.as_ref(),
                        Some(&self.db),
                    ))
                    .await
                {
                    // What it meant to do this tick dies with it.
                    battle_outbox = BattleOutbox::new();
                }
            }
            for e in battle_outbox.drain() {
                dispatch_battle_event(
                    &e,
                    &self.registry,
                    &self.world,
                    zone,
                    self.lua.as_ref(),
                    Some(&self.db),
                )
                .await;
            }
        }

        // Area-level events (weather sweeps, broadcasts queued by scripts).
        let mut area_outbox = AreaOutbox::new();
        {
            let mut zone_write = zone.write().await;
            zone_write.sweep_finished_content(&mut area_outbox);
        }
        for e in area_outbox.drain() {
            dispatch_area_event(&e, &self.registry, &self.world, zone).await;
        }
    }
}

/// Phase C2b — build the content-area roster snapshots for the 500 ms
/// `onUpdate(tick, area)` driver, so the script's `area:GetPlayers()` /
/// `:GetAllies()` / `:GetMonsters()` iterators yield real userdata
/// instead of empty tables. Sources the roster from
/// `session.transient_director_members[director_id]` (Phase B4 records
/// the director's member list there) + the live `ActorRegistry`,
/// classified by `ActorKindTag`. The session-owning player is always in
/// `players`.
///
/// #28 S0.5 — dead actors are filtered out of the ally/monster vectors:
/// "in the roster table ≡ alive", so the content script needs no
/// liveness checks and corpses leave `GetMonsters()` the tick they die.
pub(crate) async fn build_content_rosters(
    registry: &ActorRegistry,
    session: &crate::data::Session,
    active: &crate::data::ActiveContentScript,
    placeholder_queue: std::sync::Arc<std::sync::Mutex<crate::lua::command::CommandQueue>>,
) -> (
    Vec<crate::lua::userdata::PlayerSnapshot>,
    Vec<crate::lua::userdata::LuaActor>,
    Vec<crate::lua::userdata::LuaActor>,
) {
    let mut players_vec = Vec::new();
    let mut allies_vec = Vec::new();
    let mut monsters_vec = Vec::new();

    // Resolve the owning player → PlayerSnapshot.
    if let Some(player_handle) = registry.by_session(session.id).await {
        let snap = {
            let c = player_handle.character.read().await;
            crate::processor::build_player_snapshot_from_character(&c)
        };
        players_vec.push(snap);
    }

    // Resolve every director member → LuaActor / PlayerSnapshot,
    // classified by ActorKindTag.
    let member_ids = if active.director_actor_id.ne(&0) {
        session
            .transient_director_members
            .get(&active.director_actor_id)
            .cloned()
            .unwrap_or_default()
    } else {
        Default::default()
    };
    for mid in member_ids {
        let Some(handle) = registry.get(mid).await else {
            continue;
        };
        let c = handle.character.read().await;
        match handle.kind {
            crate::runtime::actor_registry::ActorKindTag::Player => {
                // Skip the session-owner — already in players_vec from
                // the by_session branch.
                if mid != players_vec.first().map(|p| p.actor_id).unwrap_or(0) {
                    players_vec.push(crate::processor::build_player_snapshot_from_character(&c));
                }
            }
            kind @ (crate::runtime::actor_registry::ActorKindTag::Ally
            | crate::runtime::actor_registry::ActorKindTag::BattleNpc
            | crate::runtime::actor_registry::ActorKindTag::Npc
            | crate::runtime::actor_registry::ActorKindTag::Pet) => {
                // S0.5 dead-filter (see fn doc).
                if c.base.current_main_state == crate::actor::MAIN_STATE_DEAD {
                    continue;
                }
                let actor = crate::lua::userdata::LuaActor {
                    actor_id: mid,
                    name: c.base.actor_name.clone(),
                    // The model class (e.g. "MoogleDarkKing"), so content
                    // scripts can tell monsters apart.
                    class_name: c.base.class_name.clone(),
                    class_path: String::new(),
                    unique_id: String::new(),
                    zone_id: handle.zone_id,
                    zone_name: String::new(),
                    state: c.base.current_main_state,
                    pos: (c.base.position_x, c.base.position_y, c.base.position_z),
                    rotation: c.base.rotation,
                    queue: placeholder_queue.clone(),
                    // Engagement = an active AttackState (pmeteor
                    // `aiContainer.IsEngaged()`), NOT
                    // `Character::is_engaged()` which reads
                    // `current_target != INVALID_ACTORID` and
                    // defaults to `0 != 0xC0000000` = always-true
                    // for NPCs that never get a `current_target`.
                    // With the buggy value the content script's
                    // `if not allies[i]:IsEngaged()` guard never
                    // passes and allies never engage. (Garlemald #28.)
                    is_engaged: c.ai_container.is_engaged(),
                    speed: c.get_speed(),
                    target_actor_id: c
                        .ai_container
                        .current_state()
                        .map(|s| s.target_actor_id)
                        .filter(|id| *id != 0)
                        .unwrap_or(0),
                    // #46 escort R4a — live HP for `actor:GetHP()` /
                    // `GetMaxHP()` (escort onUpdate monitors Sisipu).
                    hp: c.chara.hp,
                    max_hp: c.chara.max_hp,
                };
                // Ally if the registered kind says so OR the BattleNpc
                // was spawned with allegiance==1 (we can't read that
                // from ActorKindTag::BattleNpc alone, but B1 tags ally
                // BNpcs as `Ally`).
                match kind {
                    crate::runtime::actor_registry::ActorKindTag::Ally => allies_vec.push(actor),
                    _ => monsters_vec.push(actor),
                }
            }
        }
    }
    (players_vec, allies_vec, monsters_vec)
}

/// pmeteor `Actor.LookAt` (Actor.cs:688-704): face `(x, z)` from
/// `(owner_x, owner_z)` — `rotation = π - atan2(dz, dx) + π/2` with the
/// deltas measured owner − target.
pub(crate) fn look_at_rotation(owner_x: f32, owner_z: f32, x: f32, z: f32) -> f32 {
    if owner_x == x && owner_z == z {
        return 0.0;
    }
    let d_x = owner_x - x;
    let d_z = owner_z - z;
    std::f32::consts::PI - d_z.atan2(d_x) + std::f32::consts::FRAC_PI_2
}

/// #28 S2.2 — apply one straight-line movement step (Option B: the
/// SEQ_005 arena is flat, ≤ 11 y across and obstacle-free; the `PathFind`
/// port stays untouched for future zones). Per tick:
///
///   1. advance `min(speed * 0.1, dist)` toward the stop-ring destination
///      (the controller already projected the ring point, so walking the
///      full remaining distance can never overshoot — pmeteor
///      `PathFind.StepTo` shape; LSB: mob_controller.cpp::Move (shape
///      re-derived, GPL-3 — no verbatim copy));
///   2. rotate toward the destination (same ray as the target);
///   3. write `Character.base.position_*` then re-insert into the zone's
///      spatial grid so `actors_around` (the AI arena + broadcast radii)
///      stays truthful — the S0.3 sibling for the AI path;
///   4. emit 0x00CF via `broadcast_around_actor` (per-recipient
///      target-stamping handled there) on the FIRST step, every 3rd step
///      after (~300 ms — pmeteor's observed 333-360 ms cadence; the
///      client interpolates between waypoints), and on arrival.
///      `move_state = 2` (running) while stepping, final packet at the
///      ring with `move_state = 0` — moveState 2-vs-0 is the one
///      empirical unknown (pmeteor ships 0; wiki says 2 = running); flip
///      the constant if the live client double-plays the run animation.
///
/// Concrete wire shape per emission (wolf bnpc 3 closing on the player):
///   SubPacket size=0x50 source=<wolf id> target=<stamped per recipient>
///   opcode=0x00CF, body +0x00..07 zero | +0x08 f32 x | +0x0C f32 y |
///   +0x10 f32 z | +0x14 f32 rot | +0x18 u16 moveState | +0x24
///   floatingHeight = 0 (ground mobs).
async fn apply_npc_movement_step(
    world: &Arc<WorldManager>,
    registry: &Arc<ActorRegistry>,
    zone: &Arc<RwLock<Zone>>,
    handle: &crate::runtime::actor_registry::ActorHandle,
    step: crate::battle::ai_container::MovementStep,
) {
    use crate::battle::ai_container::MovementStep;

    let (emit, x, y, z, rot, move_state) = {
        let mut chara = handle.character.write().await;
        let pos = chara.base.position();
        match step {
            MovementStep::Face { position } => {
                // In range — rotation only, no translation, no wire (the
                // arrival packet already carried the facing; combat
                // result packets keep the client's pose fresh).
                chara.base.rotation = look_at_rotation(pos.x, pos.z, position.x, position.z);
                chara.ai_container.movement_step_count = 0;
                return;
            }
            MovementStep::MoveTo { destination } => {
                let dx = destination.x - pos.x;
                let dz = destination.z - pos.z;
                let dist = (dx * dx + dz * dz).sqrt();
                // speed 5.0 → 0.5 y per 100 ms tick = the announced
                // 0x00D0 run band, so client animation ≈ server step.
                let step_len = chara.get_speed() * 0.1;
                let arrived = step_len >= dist;
                let advance = step_len.min(dist);
                let (nx, ny, nz) = if dist > f32::EPSILON {
                    let t = advance / dist;
                    (
                        pos.x + dx * t,
                        pos.y + (destination.y - pos.y) * t,
                        pos.z + dz * t,
                    )
                } else {
                    (pos.x, pos.y, pos.z)
                };
                // A step that goes nowhere has no direction: keep facing
                // (look_at of the same point is 0.0, which turned
                // monsters away from their target).
                let rot = if dist > f32::EPSILON {
                    look_at_rotation(pos.x, pos.z, destination.x, destination.z)
                } else {
                    chara.base.rotation
                };
                chara.base.position_x = nx;
                chara.base.position_y = ny;
                chara.base.position_z = nz;
                chara.base.rotation = rot;
                chara.ai_container.movement_step_count += 1;
                let count = chara.ai_container.movement_step_count;
                let emit = arrived || count % 3 == 1;
                if arrived {
                    chara.ai_container.movement_step_count = 0;
                }
                let move_state = if arrived { 0u16 } else { 2u16 };
                (emit, nx, ny, nz, rot, move_state)
            }
        }
    };

    // Grid re-insert — keeps `actors_around` (AI arena, broadcast radii)
    // in sync with the authoritative position we just wrote.
    {
        let mut zone_w = zone.write().await;
        let mut ob = AreaOutbox::new();
        zone_w
            .core
            .update_actor_position(handle.actor_id, common::Vector3::new(x, y, z), &mut ob);
        // ActorMoved grid events are visibility bookkeeping; the player
        // position path drops them too (world_manager.rs:2280-2298).
        let _ = ob.drain();
    }

    if emit {
        let sub = crate::packets::send::actor::build_move_actor_to_position(
            handle.actor_id,
            x,
            y,
            z,
            rot,
            move_state,
        );
        crate::runtime::broadcast::broadcast_around_actor(
            world,
            registry,
            zone,
            handle.actor_id,
            sub.to_bytes(),
        )
        .await;
    }
}

/// Who a kill by damage over time belongs to: the caster of the newest
/// effect behind the damage. A monster hurt by something nobody cast goes
/// to whoever it hates most.
fn damage_over_time_source(chara: &Character, is_player: bool) -> Option<u32> {
    let regen_down = crate::actor::Modifier::RegenDown;
    if chara.chara.mods.get(regen_down) <= 0.0 {
        return None;
    }
    let caster = chara
        .status_effects
        .iter()
        .filter(|e| {
            e.source_actor_id != 0
                && e.source_actor_id != e.owner_actor_id
                && chara.status_mods.get(&e.id).is_some_and(|mods| {
                    mods.iter()
                        .any(|&(k, d)| k == regen_down.as_u32() && d > 0.0)
                })
        })
        .max_by_key(|e| (e.start_time, e.id))
        .map(|e| e.source_actor_id);
    if is_player {
        caster
    } else {
        caster.or_else(|| chara.hate.most_hated())
    }
}

fn tick_status(chara: &mut Character, now_ms: u64, outbox: &mut StatusOutbox) {
    // Clone the ModifierMap so we can hand it in without aliasing — the
    // underlying HashMap is small enough that this is essentially free.
    let mods_snapshot: ModifierMap = chara.chara.mods.clone();
    let passive = compute_passive_regen(chara);
    // Effects are stamped in wall-clock Unix time; regen paces on the
    // ticker's clock.
    let wall_ms = (common::utils::unix_timestamp() as u64).saturating_mul(1000);
    chara
        .status_effects
        .update_with_clocks(now_ms, wall_ms, &mods_snapshot, passive, outbox);
}

/// Base out-of-combat pool deltas fed into the 3 s regen tick alongside
/// the Regen/Refresh/Regain status modifiers. Era rules:
///
///   * HP auto-regens while disengaged; sheathed (`MAIN_STATE_PASSIVE`)
///     heals faster than drawn — rates are the tunable
///     `*_MODE_HP_REGEN_PERCENT` constants above (min 1 HP/tick).
///   * MP regens only while sheathed and disengaged
///     (`PASSIVE_MODE_MP_REGEN_PERCENT`, #421); drawn gets none. Before
///     #421 MP never came back outside a level-up, so a caster who ran
///     dry stayed dry.
///   * TP decays toward 0 only while SHEATHED (`MAIN_STATE_PASSIVE`).
///     pmeteor's "should be -90 out of combat" (Modifier.cs:178) maps to
///     passive stance — "combat mode" in 1.x parlance IS the drawn-weapon
///     active stance (the client's own gate reads "That command can only
///     be performed in active mode"). Draining whenever merely
///     disengaged emptied the pool between escort ambush waves even
///     though the player never sheathed (live 2026-07-05: one
///     main_state=2 flip for the whole leg, TP 489→0 across a 44 s wave
///     gap), so the 1000-TP Fast Blade never lit while the 250-TP
///     Phalanx did. The retail escort recording shows weaponskill
///     openers on waves ~45 s apart — TP banks across waves while the
///     weapon stays drawn. (Garlemald-Server #199, round 2.)
///
/// Corpses and engaged actors get nothing here — their pools move only
/// through the status-effect modifiers `regen_tick` reads separately.
fn compute_passive_regen(chara: &Character) -> crate::status::PassiveRegen {
    if chara.base.current_main_state == crate::actor::MAIN_STATE_DEAD
        || !chara.is_alive()
        || chara.ai_container.is_engaged()
    {
        return crate::status::PassiveRegen::default();
    }
    let max_hp = chara.chara.max_hp as i32;
    let pct = if chara.base.current_main_state == crate::actor::MAIN_STATE_PASSIVE {
        PASSIVE_MODE_HP_REGEN_PERCENT
    } else {
        ACTIVE_MODE_HP_REGEN_PERCENT
    };
    // A poison or other damage-over-time stops natural HP regen, or the
    // percent regen would wipe out its ticks out of combat (the Aurum
    // Vale's Gold Lung and goldbile).
    let poisoned = chara.chara.mods.get(crate::actor::Modifier::RegenDown) > 0.0;
    let hp = if (chara.chara.hp as i32) < max_hp && !poisoned {
        (max_hp * pct / 100).max(1)
    } else {
        0
    };
    let sheathed = chara.base.current_main_state == crate::actor::MAIN_STATE_PASSIVE;
    let max_mp = chara.chara.max_mp as i32;
    let mp = if sheathed && (chara.chara.mp as i32) < max_mp {
        (max_mp * PASSIVE_MODE_MP_REGEN_PERCENT / 100).max(1)
    } else {
        0
    };
    let tp = if sheathed {
        -OUT_OF_COMBAT_TP_DECAY_PER_TICK.min(chara.chara.tp as i32)
    } else {
        0
    };
    crate::status::PassiveRegen { hp, mp, tp }
}

/// What an ally's support pass (#334) can do this tick, read from its
/// controller.
struct AllySupportSnapshot {
    role: crate::battle::ally_ai::AllyRole,
    heal: Option<crate::battle::BattleCommand>,
    buffs: Vec<crate::battle::BattleCommand>,
    raise: Option<crate::battle::BattleCommand>,
    enmity: Option<crate::battle::BattleCommand>,
    /// Spells may start: casting on, no Silence, heal/buff/raise gates
    /// are checked per spell.
    can_cast: bool,
    can_ability: bool,
    heal_due: bool,
    buff_due: bool,
    raise_due: bool,
    enmity_due: bool,
    mp: Option<(i16, i16)>,
    origin: common::Vector3,
}

/// Someone near an ally: a player or another ally to help, or a foe.
struct NearbyActor {
    actor_id: u32,
    kind: ActorKindTag,
    alive: bool,
    hp: i16,
    max_hp: i16,
    distance: f32,
    statuses: Vec<u32>,
    /// A foe's top enmity, if it is fighting someone.
    top_hate: Option<u32>,
}

/// An ally's support pass (#334): what its role does beside the
/// controller's swings, spells and TP moves. While it fights, every tick:
///
/// * a **healer** raises a fallen player or ally ([`ALLY_RAISE_GAP_MS`]),
///   else cures the one lowest under
///   [`crate::battle::controller::ALLY_HEAL_BELOW_HPP`]
///   ([`crate::battle::controller::ALLY_HEAL_GAP_MS`]), else puts its
///   first missing buff (Protect, Stoneskin) on whoever lacks it
///   ([`crate::battle::controller::ALLY_BUFF_GAP_MS`]);
/// * a **tank** uses its enmity move (Flash, Provoke, Taunt) on the
///   nearest foe whose top enmity isn't on a tank, at the move's recast.
///   Like 1.20's Provoke it puts the tank one point over the foe's top
///   enmity, and the move's own enmity lands on top when it resolves.
///
/// Spells run through the usual Magic state (`CastStart` shows the chant,
/// completion's `ResolveAction` lands them); the enmity move is an
/// Ability that resolves on the next tick. Never mid-action, and spells
/// only with the MP for them (an ally with no MP pool casts freely).
///
/// [`ALLY_RAISE_GAP_MS`]: crate::battle::controller::ALLY_RAISE_GAP_MS
async fn ally_support_pass(
    registry: &ActorRegistry,
    zone: &Arc<RwLock<Zone>>,
    handle: &ActorHandle,
    now_ms: u64,
    battle_outbox: &mut BattleOutbox,
) {
    use crate::battle::ally_ai::{AllyRole, pick_buff, pick_enmity_target};
    use crate::battle::controller::{HealCandidate, pick_heal_target};
    use crate::status::StatusEffectFlags;

    let snap = {
        let c = handle.character.read().await;
        let Some(ctrl) = c.ai_container.controller.as_ref() else {
            return;
        };
        let b = &ctrl.battle;
        if !c.ai_container.is_engaged() {
            // Idle with nothing to fight: help with a fight its side is in.
            if b.ally_role != AllyRole::Escortee && c.hate.most_hated().is_none() {
                drop(c);
                ally_assist(registry, zone, handle).await;
            }
            return;
        }
        if (b.heal_spell.is_none()
            && b.buff_spells.is_empty()
            && b.raise_spell.is_none()
            && b.enmity_move.is_none())
            || !c.ai_container.can_change_state()
        {
            return;
        }
        AllySupportSnapshot {
            role: b.ally_role,
            heal: b.heal_spell.clone(),
            buffs: b.buff_spells.clone(),
            raise: b.raise_spell.clone(),
            enmity: b.enmity_move.clone(),
            can_cast: ctrl.casting_enabled
                && !c
                    .status_effects
                    .has_by_flag(StatusEffectFlags::PREVENT_SPELL),
            can_ability: !c
                .status_effects
                .has_by_flag(StatusEffectFlags::PREVENT_ABILITY),
            heal_due: now_ms >= b.next_heal_ms,
            buff_due: now_ms >= b.next_buff_ms,
            raise_due: now_ms >= b.next_raise_ms,
            enmity_due: now_ms >= b.next_enmity_ms,
            mp: (c.chara.max_mp > 0).then_some((c.chara.mp, c.chara.level)),
            origin: c.base.position(),
        }
    };
    let affordable = |spell: &crate::battle::BattleCommand| match snap.mp {
        Some((mp, level)) => i32::from(mp) >= i32::from(spell.calculate_mp_cost(level, 0.0)),
        None => true,
    };

    let reach = [&snap.heal, &snap.raise, &snap.enmity]
        .into_iter()
        .flatten()
        .chain(snap.buffs.iter())
        .map(|c| c.range)
        .fold(1.0f32, f32::max);
    let nearby_ids: Vec<u32> = {
        let z = zone.read().await;
        z.core
            .actors_around(handle.actor_id, reach)
            .into_iter()
            .map(|a| a.actor_id)
            .filter(|id| *id != handle.actor_id)
            .collect()
    };
    let mut nearby = Vec::new();
    for id in std::iter::once(handle.actor_id).chain(nearby_ids) {
        let Some(h) = registry.get(id).await else {
            continue;
        };
        if !matches!(
            h.kind,
            ActorKindTag::Player | ActorKindTag::Ally | ActorKindTag::BattleNpc
        ) || !crate::runtime::dungeon_fight::may_interact(handle.actor_id, id)
        {
            continue;
        }
        let c = h.character.read().await;
        let p = c.base.position();
        nearby.push(NearbyActor {
            actor_id: id,
            kind: h.kind,
            alive: c.is_alive(),
            hp: c.chara.hp,
            max_hp: c.chara.max_hp,
            distance: ((p.x - snap.origin.x).powi(2) + (p.z - snap.origin.z).powi(2)).sqrt(),
            statuses: c.status_effects.iter().map(|s| s.id).collect(),
            top_hate: if h.kind == ActorKindTag::BattleNpc {
                c.hate.most_hated()
            } else {
                None
            },
        });
    }
    let friends = || {
        nearby
            .iter()
            .filter(|a| matches!(a.kind, ActorKindTag::Player | ActorKindTag::Ally))
    };

    // A healer kit (any of cure, buffs, Raise) makes a healer.
    let healer = snap.role == AllyRole::Healer
        || snap.heal.is_some()
        || !snap.buffs.is_empty()
        || snap.raise.is_some();
    if healer && snap.can_cast {
        // Raise: the nearest fallen player or ally.
        if let Some(raise) = snap
            .raise
            .as_ref()
            .filter(|r| snap.raise_due && affordable(r))
            && let Some(target) = friends()
                .filter(|a| !a.alive && a.distance <= raise.range)
                .min_by(|a, b| a.distance.total_cmp(&b.distance))
                .map(|a| a.actor_id)
            && start_ally_cast(handle, target, raise.clone(), now_ms, battle_outbox).await
        {
            set_ally_gate(handle, |b| {
                b.next_raise_ms = now_ms + crate::battle::controller::ALLY_RAISE_GAP_MS;
            })
            .await;
            return;
        }
        // Cure: the lowest under the threshold.
        if let Some(heal) = snap
            .heal
            .as_ref()
            .filter(|h| snap.heal_due && affordable(h))
        {
            let candidates: Vec<HealCandidate> = friends()
                .filter(|a| a.alive)
                .map(|a| HealCandidate {
                    actor_id: a.actor_id,
                    hp: a.hp,
                    max_hp: a.max_hp,
                    distance: a.distance,
                })
                .collect();
            if let Some(target) = pick_heal_target(&candidates, heal.range) {
                if start_ally_cast(handle, target, heal.clone(), now_ms, battle_outbox).await {
                    set_ally_gate(handle, |b| {
                        b.next_heal_ms = now_ms + crate::battle::controller::ALLY_HEAL_GAP_MS;
                    })
                    .await;
                }
                // Someone needs a cure: no buffing until it is cast.
                return;
            }
        }
        // Buffs: the first one someone in reach is missing.
        if snap.buff_due {
            let targets: Vec<(u32, f32)> = friends()
                .filter(|a| a.alive)
                .map(|a| (a.actor_id, a.distance))
                .collect();
            let missing = |b: &crate::battle::BattleCommand, id: u32| {
                b.status_id != 0
                    && affordable(b)
                    && nearby
                        .iter()
                        .find(|a| a.actor_id == id)
                        .is_some_and(|a| !a.statuses.contains(&b.status_id))
            };
            if let Some((i, target)) = pick_buff(&snap.buffs, &targets, missing)
                && start_ally_cast(handle, target, snap.buffs[i].clone(), now_ms, battle_outbox)
                    .await
            {
                set_ally_gate(handle, |b| {
                    b.next_buff_ms = now_ms + crate::battle::controller::ALLY_BUFF_GAP_MS;
                })
                .await;
            }
        }
        return;
    }

    if !healer
        && snap.can_ability
        && snap.enmity_due
        && let Some(enmity) = snap.enmity.as_ref()
    {
        // A foe is held when its top enmity is on this ally or another tank.
        let mut foes = Vec::new();
        for a in nearby
            .iter()
            .filter(|a| a.kind == ActorKindTag::BattleNpc && a.alive)
        {
            let Some(top) = a.top_hate else {
                continue;
            };
            let on_tank = if top == handle.actor_id {
                true
            } else {
                match registry.get(top).await {
                    Some(h) if h.kind == ActorKindTag::Ally => {
                        let c = h.character.read().await;
                        c.ai_container
                            .controller
                            .as_ref()
                            .is_some_and(|ctrl| ctrl.battle.ally_role == AllyRole::Tank)
                    }
                    Some(h) => h.kind != ActorKindTag::Player && h.kind != ActorKindTag::Ally,
                    None => true,
                }
            };
            foes.push((a.actor_id, a.distance, on_tank));
        }
        let Some(target) = pick_enmity_target(&foes, enmity.range.max(1.0)) else {
            return;
        };
        let started = {
            let mut c = handle.character.write().await;
            let ok = c
                .ai_container
                .internal_ability(target, enmity.clone(), now_ms);
            if ok {
                // Turn to the foe it just pulled.
                let top = c
                    .hate
                    .entries()
                    .map(|e| e.cumulative_enmity)
                    .max()
                    .unwrap_or(0);
                let mine = c.hate.get(target).map_or(0, |e| e.cumulative_enmity);
                c.hate
                    .update_hate(target, (top.saturating_sub(mine) + 1) as i32);
                if let Some(ctrl) = c.ai_container.controller.as_mut() {
                    ctrl.battle.next_enmity_ms = now_ms
                        + u64::from(enmity.recast_time_ms)
                            .clamp(1_000, crate::battle::controller::ALLY_ENMITY_GAP_MS);
                }
            }
            ok
        };
        if !started {
            return;
        }
        // 1.20 Provoke: one point over the foe's top enmity.
        if let Some(h) = registry.get(target).await {
            let mut c = h.character.write().await;
            let top = c
                .hate
                .entries()
                .filter(|e| e.is_active)
                .map(|e| e.cumulative_enmity)
                .max()
                .unwrap_or(0);
            let mine = c
                .hate
                .get(handle.actor_id)
                .map_or(0, |e| e.cumulative_enmity);
            c.hate.update_hate(
                handle.actor_id,
                (top.saturating_sub(mine) + 1).min(i32::MAX as u32) as i32,
            );
        }
        tracing::debug!(
            ally = format!("0x{:08X}", handle.actor_id),
            target = format!("0x{target:08X}"),
            command = enmity.id,
            "tank ally pulls a foe off the player",
        );
    }
}

/// An idle ally joins its side's fight (the Lua `allyGlobal.HelpPlayers`
/// idea): the nearest live foe within
/// [`crate::battle::controller::ALLY_ASSIST_RANGE`] whose top enmity is
/// on a player or an ally goes on its hate list, and its controller
/// engages it next tick. Without this an ally whose foe died stood idle
/// for the rest of the fight unless a script engaged it again. Escort
/// charges don't (the escort loop moves them).
async fn ally_assist(registry: &ActorRegistry, zone: &Arc<RwLock<Zone>>, handle: &ActorHandle) {
    let around: Vec<(u32, common::Vector3)> = {
        let z = zone.read().await;
        z.core
            .actors_around(
                handle.actor_id,
                crate::battle::controller::ALLY_ASSIST_RANGE,
            )
            .into_iter()
            .filter(|a| a.actor_id != handle.actor_id)
            .map(|a| (a.actor_id, a.position))
            .collect()
    };
    let origin = handle.character.read().await.base.position();
    let mut best: Option<(u32, f32)> = None;
    for (id, pos) in around {
        let Some(h) = registry.get(id).await else {
            continue;
        };
        if h.kind != ActorKindTag::BattleNpc
            || !crate::runtime::dungeon_fight::may_interact(handle.actor_id, id)
        {
            continue;
        }
        let top = {
            let c = h.character.read().await;
            if !c.is_alive() {
                continue;
            }
            c.hate.most_hated()
        };
        let Some(top) = top else {
            continue;
        };
        let on_our_side = match registry.get(top).await {
            Some(t) => matches!(t.kind, ActorKindTag::Player | ActorKindTag::Ally),
            None => false,
        };
        let d = ((pos.x - origin.x).powi(2) + (pos.z - origin.z).powi(2)).sqrt();
        if on_our_side
            && d <= crate::battle::controller::ALLY_ASSIST_RANGE
            && best.is_none_or(|(_, bd)| d < bd)
        {
            best = Some((id, d));
        }
    }
    if let Some((foe, _)) = best {
        handle.character.write().await.hate.update_hate(foe, 1);
        tracing::debug!(
            ally = format!("0x{:08X}", handle.actor_id),
            foe = format!("0x{foe:08X}"),
            "idle ally joins the fight",
        );
    }
}

/// Linked monsters help each other (#795): an idle monster with a
/// nonzero pool `linkType` takes on the foe of a nearby monster of the
/// same link group (within [`crate::battle::controller::MOB_LINK_RANGE`])
/// whose top enmity is on a player or an ally. Its controller engages
/// that foe next tick, the way [`ally_assist`] brings an idle ally in.
async fn mob_link_assist(registry: &ActorRegistry, zone: &Arc<RwLock<Zone>>, handle: &ActorHandle) {
    use crate::battle::controller::MOB_LINK_RANGE;
    let link = {
        let c = handle.character.read().await;
        let Some(ctrl) = c.ai_container.controller.as_ref() else {
            return;
        };
        let link = ctrl.battle.link_type;
        if link == 0 || c.ai_container.is_engaged() || c.hate.most_hated().is_some() {
            return;
        }
        link
    };
    let around: Vec<(u32, common::Vector3)> = {
        let z = zone.read().await;
        z.core
            .actors_around(handle.actor_id, MOB_LINK_RANGE)
            .into_iter()
            .filter(|a| a.actor_id != handle.actor_id)
            .map(|a| (a.actor_id, a.position))
            .collect()
    };
    let origin = handle.character.read().await.base.position();
    let mut best: Option<(u32, f32)> = None;
    for (id, pos) in around {
        let Some(h) = registry.get(id).await else {
            continue;
        };
        if h.kind != ActorKindTag::BattleNpc
            || !crate::runtime::dungeon_fight::may_interact(handle.actor_id, id)
        {
            continue;
        }
        let top = {
            let c = h.character.read().await;
            let same_group = c
                .ai_container
                .controller
                .as_ref()
                .is_some_and(|ctrl| ctrl.battle.link_type == link);
            if !same_group || !c.is_alive() {
                continue;
            }
            c.hate.most_hated()
        };
        let Some(top) = top else {
            continue;
        };
        let foe_is_ours = match registry.get(top).await {
            Some(t) => matches!(t.kind, ActorKindTag::Player | ActorKindTag::Ally),
            None => false,
        };
        let d = ((pos.x - origin.x).powi(2) + (pos.z - origin.z).powi(2)).sqrt();
        if foe_is_ours && d <= MOB_LINK_RANGE && best.is_none_or(|(_, bd)| d < bd) {
            best = Some((top, d));
        }
    }
    if let Some((foe, _)) = best {
        handle.character.write().await.hate.update_hate(foe, 1);
        tracing::debug!(
            mob = format!("0x{:08X}", handle.actor_id),
            foe = format!("0x{foe:08X}"),
            link,
            "linked monster joins the fight",
        );
    }
}

/// Write one of an ally's support gates.
async fn set_ally_gate(
    handle: &ActorHandle,
    f: impl FnOnce(&mut crate::battle::controller::BattleNpcControllerState),
) {
    let mut c = handle.character.write().await;
    if let Some(ctrl) = c.ai_container.controller.as_mut() {
        f(&mut ctrl.battle);
    }
}

/// Start an ally's support spell: the Magic state, its MP, the attack
/// spell's wait and the `CastStart` fan-out. False when it can't start.
async fn start_ally_cast(
    handle: &ActorHandle,
    target: u32,
    spell: crate::battle::BattleCommand,
    now_ms: u64,
    battle_outbox: &mut BattleOutbox,
) -> bool {
    let mut c = handle.character.write().await;
    let (id, cast_ms, recast_ms, cast_type) = (
        spell.id,
        spell.cast_time_ms,
        spell.recast_time_ms,
        spell.cast_type,
    );
    let mp_cost = spell.calculate_mp_cost(c.chara.level, 0.0);
    if !c.ai_container.internal_cast(target, spell, now_ms) {
        return false;
    }
    if c.chara.max_mp > 0 && mp_cost != 0 {
        c.add_mp(-i32::from(mp_cost));
    }
    if let Some(ctrl) = c.ai_container.controller.as_mut() {
        // The attack spell waits for this one to finish and recast.
        ctrl.battle.next_cast_ms = ctrl
            .battle
            .next_cast_ms
            .max(now_ms + u64::from(cast_ms) + u64::from(recast_ms));
    }
    battle_outbox.push(BattleEvent::CastStart {
        owner_actor_id: handle.actor_id,
        target_actor_id: target,
        command_id: id,
        cast_time_ms: cast_ms,
        cast_type,
    });
    tracing::debug!(
        ally = format!("0x{:08X}", handle.actor_id),
        target = format!("0x{target:08X}"),
        spell = id,
        "ally casts a support spell",
    );
    true
}

pub(crate) fn build_owner_view(
    chara: &Character,
    actor_id: u32,
    zone_id: u32,
) -> ControllerOwnerView {
    let is_engaged = chara.ai_container.is_engaged();
    let current_target = chara
        .ai_container
        .current_state()
        .map(|s| s.target_actor_id)
        .filter(|id| *id != 0);
    let most_hated = chara.hate.most_hated();
    // (0, 0, 0) = no spawn point (scripted and test actors).
    let spawn = common::Vector3::new(
        chara.chara.spawn_x,
        chara.chara.spawn_y,
        chara.chara.spawn_z,
    );
    let spawn_position = (spawn.x != 0.0 || spawn.y != 0.0 || spawn.z != 0.0).then_some(spawn);
    let pos = chara.base.position();
    // Monsters a duty or quest script spawned (no respawn) aren't
    // leashed: they follow the fight wherever it goes. Leashed, an escort
    // monster pulled near the edge of its 50 yalms gave up at once, the
    // script engaged it again the next tick, and it sat at the line
    // while the player walked on (Man0u1 chinchillas).
    let is_close_to_spawn = chara.chara.respawn_disabled
        || spawn_position.is_none_or(|sp| {
            let (dx, dz) = (pos.x - sp.x, pos.z - sp.z);
            dx * dx + dz * dz <= LEASH_DISTANCE * LEASH_DISTANCE
        });
    ControllerOwnerView {
        actor: ActorView {
            actor_id,
            position: chara.base.position(),
            rotation: chara.base.rotation,
            is_alive: chara.is_alive(),
            is_static: false,
            allegiance: actor_id_to_allegiance(actor_id, chara),
            party_id: 0,
            zone_id,
            is_updates_locked: false,
            is_player: false,
            is_battle_npc: true,
            level: chara.chara.level,
        },
        is_engaged,
        is_spawned: true,
        is_following_path: chara
            .ai_container
            .path_find
            .as_ref()
            .is_some_and(|p| p.is_following_path()),
        at_path_end: chara
            .ai_container
            .path_find
            .as_ref()
            .is_none_or(|p| !p.is_following_path()),
        most_hated_actor_id: most_hated,
        current_target_actor_id: current_target,
        has_prevent_movement: chara
            .status_effects
            .has_by_flag(crate::status::StatusEffectFlags::PREVENT_MOVEMENT),
        has_prevent_attack: chara
            .status_effects
            .has_by_flag(crate::status::StatusEffectFlags::PREVENT_ATTACK),
        status_flags: chara
            .status_effects
            .iter()
            .fold(0, |f, e| f | e.flags.bits()),
        max_hp: chara.get_max_hp(),
        current_hp: chara.get_hp(),
        target_hpp: None,
        target_has_stealth: false,
        is_close_to_spawn,
        spawn_position,
        target_is_locked: false,
        attack_delay_ms: chara.get_attack_delay_ms(),
        attack_range: chara.get_attack_range(),
        body_radius: crate::battle::body_size::body_radius(chara.chara.model_id),
        // Filled in by the ticker from the target's own model.
        target_body_radius: 0.0,
        tp: chara.chara.tp,
    }
}

fn actor_id_to_allegiance(_actor_id: u32, chara: &Character) -> u32 {
    // Allegiance is on BattleSave/Character in retail; Phase 1 treats
    // anyone with an AI controller as "BattleNpc allegiance = 2" and the
    // rest as "Player allegiance = 1". Refined in Phase 3 once the Npc
    // types carry explicit allegiance fields.
    if chara.ai_container.controller.is_some() {
        2
    } else {
        1
    }
}

// ActorArena is implemented on Zone (crate::zone::zone). We re-export it
// here as a sanity check so downstream code knows the trait is in scope.
#[allow(dead_code)]
/// The zone as the AI's arena, with each view's `level` filled in from
/// the live characters (the zone's spatial store doesn't keep levels).
struct LeveledArena<'a> {
    zone: &'a Zone,
    levels: &'a std::collections::HashMap<u32, i16>,
}

impl LeveledArena<'_> {
    fn with_level(&self, mut v: ActorView) -> ActorView {
        if let Some(&level) = self.levels.get(&v.actor_id) {
            v.level = level;
        }
        v
    }
}

impl ActorArena for LeveledArena<'_> {
    fn get(&self, actor_id: u32) -> Option<ActorView> {
        self.zone.get(actor_id).map(|v| self.with_level(v))
    }

    fn actors_around(&self, center: u32, radius: f32) -> Vec<ActorView> {
        self.zone
            .actors_around(center, radius)
            .into_iter()
            .map(|v| self.with_level(v))
            .collect()
    }
}

fn _zone_is_actor_arena(z: &Zone) -> &dyn ActorArena {
    z
}

/// Whole minutes left on a rental, for the client's counter.
pub(crate) fn rental_minutes_left(expire: u32, now: u32) -> u8 {
    (expire.saturating_sub(now) / 60).min(u8::MAX as u32) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::Character;
    use crate::zone::area::{ActorKind, StoredActor};
    use crate::zone::navmesh::StubNavmeshLoader;
    use common::Vector3;

    fn tempdb() -> String {
        common::test_db::fresh_blocking()
    }

    async fn setup_one_zone_one_actor() -> (GameTicker, Arc<RwLock<Zone>>) {
        let world = Arc::new(WorldManager::new());
        let registry = Arc::new(ActorRegistry::new());
        let db = Arc::new(Database::open(tempdb()).await.expect("database stub"));

        let mut zone = Zone::new(
            100,
            "test",
            1,
            "/Area/Zone/Test",
            0,
            0,
            0,
            false,
            false,
            false,
            false,
            false,
            Some(&StubNavmeshLoader),
        );
        let mut ob = AreaOutbox::new();
        zone.core.add_actor(
            StoredActor {
                actor_id: 1,
                kind: ActorKind::BattleNpc,
                position: Vector3::ZERO,
                grid: (0, 0),
                is_alive: true,
            },
            &mut ob,
        );
        world.register_zone(zone).await;

        let mut character = Character::new(1);
        character.chara.hp = 1000;
        character.chara.max_hp = 1000;
        character
            .chara
            .mods
            .set(crate::actor::modifier::Modifier::Regen, 5.0);
        registry
            .insert(ActorHandle::new(
                1,
                ActorKindTag::BattleNpc,
                100,
                0,
                character,
            ))
            .await;

        let ticker = GameTicker::new(TickerConfig::default(), world.clone(), registry, db);
        let zone_arc = world.zone(100).await.unwrap();
        (ticker, zone_arc)
    }

    #[tokio::test]
    async fn one_tick_runs_without_panic() {
        let (ticker, _zone) = setup_one_zone_one_actor().await;
        ticker.tick_once(1_000).await;
    }

    #[tokio::test]
    async fn regen_tick_applies_hp_delta() {
        let (ticker, _zone) = setup_one_zone_one_actor().await;

        // Drop the actor's HP first, then tick far enough to cross the 3s
        // regen cadence.
        let handle = ticker.registry.get(1).await.unwrap();
        {
            let mut chara = handle.character.write().await;
            chara.chara.hp = 500;
        }
        ticker.tick_once(5_000).await;

        let hp_after = handle.character.read().await.chara.hp;
        assert!(
            hp_after > 500,
            "regen should have bumped hp, got {hp_after}"
        );
    }

    /// Like `setup_one_zone_one_actor` but with no Regen modifier and
    /// caller-set pools — isolates the passive out-of-combat leg from
    /// the status-effect-modifier leg.
    async fn setup_one_zone_plain_actor(hp: i16, max_hp: i16, tp: u16) -> GameTicker {
        let world = Arc::new(WorldManager::new());
        let registry = Arc::new(ActorRegistry::new());
        let db = Arc::new(Database::open(tempdb()).await.expect("database stub"));

        let mut zone = Zone::new(
            100,
            "test",
            1,
            "/Area/Zone/Test",
            0,
            0,
            0,
            false,
            false,
            false,
            false,
            false,
            Some(&StubNavmeshLoader),
        );
        let mut ob = AreaOutbox::new();
        zone.core.add_actor(
            StoredActor {
                actor_id: 1,
                kind: ActorKind::BattleNpc,
                position: Vector3::ZERO,
                grid: (0, 0),
                is_alive: true,
            },
            &mut ob,
        );
        world.register_zone(zone).await;

        let mut character = Character::new(1);
        character.chara.hp = hp;
        character.chara.max_hp = max_hp;
        character.chara.tp = tp;
        registry
            .insert(ActorHandle::new(
                1,
                ActorKindTag::BattleNpc,
                100,
                0,
                character,
            ))
            .await;

        GameTicker::new(TickerConfig::default(), world, registry, db)
    }

    /// Out-of-combat TP decays `OUT_OF_COMBAT_TP_DECAY_PER_TICK` per 3 s
    /// tick, lands on exactly 0, and never goes negative (pmeteor
    /// Modifier.cs:178 — "should be -90 out of combat").
    #[tokio::test]
    async fn tp_decays_90_per_tick_to_zero_out_of_combat() {
        let ticker = setup_one_zone_plain_actor(1000, 1000, 200).await;
        let handle = ticker.registry.get(1).await.unwrap();

        ticker.tick_once(3_000).await;
        assert_eq!(handle.character.read().await.chara.tp, 110);

        ticker.tick_once(6_000).await;
        assert_eq!(handle.character.read().await.chara.tp, 20);

        // The last partial step clamps to exactly 0…
        ticker.tick_once(9_000).await;
        assert_eq!(handle.character.read().await.chara.tp, 0);

        // …and an empty pool stays put.
        ticker.tick_once(12_000).await;
        assert_eq!(handle.character.read().await.chara.tp, 0);
    }

    /// TP banks while the weapon stays drawn: a disengaged actor in
    /// ACTIVE stance keeps its full pool across regen ticks — decay only
    /// applies to `MAIN_STATE_PASSIVE` (sheathed). This is what lets an
    /// escort player carry TP across the ~45 s ambush-wave gaps and
    /// eventually fire the 1000-TP Fast Blade. (#199 round 2.)
    #[tokio::test]
    async fn tp_persists_between_fights_while_active_stance() {
        let ticker = setup_one_zone_plain_actor(1000, 1000, 500).await;
        let handle = ticker.registry.get(1).await.unwrap();
        {
            let mut c = handle.character.write().await;
            c.base.current_main_state = crate::actor::MAIN_STATE_ACTIVE;
        }

        // Several 3 s regen cadences — enough that the old
        // always-decay behavior would have drained all 500 TP.
        for t in [3_000, 6_000, 9_000, 12_000, 15_000, 18_000] {
            ticker.tick_once(t).await;
        }
        assert_eq!(
            handle.character.read().await.chara.tp,
            500,
            "active-stance TP must not decay between fights",
        );

        // Sheathing flips decay back on.
        {
            let mut c = handle.character.write().await;
            c.base.current_main_state = crate::actor::MAIN_STATE_PASSIVE;
        }
        ticker.tick_once(21_000).await;
        assert_eq!(
            handle.character.read().await.chara.tp,
            410,
            "passive-stance TP must resume the -90/3 s decay",
        );
    }

    /// The SEQ_005 tutorial's `MinimumTpLock` floor holds under the
    /// out-of-combat decay (`Character::add_tp` clamps at the lock).
    #[tokio::test]
    async fn minimum_tp_lock_floors_out_of_combat_decay() {
        let ticker = setup_one_zone_plain_actor(1000, 1000, 1050).await;
        let handle = ticker.registry.get(1).await.unwrap();
        {
            let mut c = handle.character.write().await;
            c.chara
                .mods
                .set(crate::actor::modifier::Modifier::MinimumTpLock, 1000.0);
        }

        ticker.tick_once(3_000).await;
        assert_eq!(handle.character.read().await.chara.tp, 1000);
        ticker.tick_once(6_000).await;
        assert_eq!(handle.character.read().await.chara.tp, 1000);
    }

    /// Out-of-combat HP fills at the stance-dependent tunable rates:
    /// 2% of max sheathed (MAIN_STATE_PASSIVE), 1% drawn-but-disengaged.
    #[tokio::test]
    async fn hp_regens_at_stance_rate_out_of_combat() {
        let ticker = setup_one_zone_plain_actor(500, 1000, 0).await;
        let handle = ticker.registry.get(1).await.unwrap();

        // Sheathed (Character::new defaults to MAIN_STATE_PASSIVE).
        ticker.tick_once(3_000).await;
        assert_eq!(handle.character.read().await.chara.hp, 520);

        // Drawn but disengaged.
        {
            let mut c = handle.character.write().await;
            c.base.current_main_state = crate::actor::MAIN_STATE_ACTIVE;
        }
        ticker.tick_once(6_000).await;
        assert_eq!(handle.character.read().await.chara.hp, 530);
    }

    /// MP regens out of combat while sheathed (#421), up to max MP.
    #[tokio::test]
    async fn mp_regens_out_of_combat_while_sheathed() {
        let ticker = setup_one_zone_plain_actor(1000, 1000, 0).await;
        let handle = ticker.registry.get(1).await.unwrap();
        {
            let mut c = handle.character.write().await;
            c.chara.max_mp = 500;
            c.chara.mp = 100;
        }

        // Sheathed (Character::new defaults to MAIN_STATE_PASSIVE): 2%.
        ticker.tick_once(3_000).await;
        assert_eq!(handle.character.read().await.chara.mp, 110);

        // Drawn: no MP regen.
        {
            let mut c = handle.character.write().await;
            c.base.current_main_state = crate::actor::MAIN_STATE_ACTIVE;
        }
        ticker.tick_once(6_000).await;
        assert_eq!(handle.character.read().await.chara.mp, 110);

        // Sheathed again, near full: stops at max.
        {
            let mut c = handle.character.write().await;
            c.base.current_main_state = crate::actor::MAIN_STATE_PASSIVE;
            c.chara.mp = 495;
        }
        ticker.tick_once(9_000).await;
        assert_eq!(handle.character.read().await.chara.mp, 500);
    }

    /// The passive-regen gates: engaged and dead actors get no base
    /// deltas (their pools only move via status-effect modifiers).
    #[test]
    fn passive_regen_gates_engaged_and_dead() {
        let mut c = Character::new(1);
        c.chara.max_hp = 1000;
        c.chara.hp = 1000;
        c.chara.tp = 3000;

        // Full HP: no HP delta, TP still decays.
        let p = compute_passive_regen(&c);
        assert_eq!((p.hp, p.mp, p.tp), (0, 0, -90));

        // Damaged + disengaged + sheathed: 2% of max HP; MP 2% of max (#421).
        c.chara.hp = 500;
        let p = compute_passive_regen(&c);
        assert_eq!((p.hp, p.mp, p.tp), (20, 0, -90));
        c.chara.max_mp = 300;
        c.chara.mp = 0;
        let p = compute_passive_regen(&c);
        assert_eq!((p.hp, p.mp, p.tp), (20, 6, -90));

        // Poisoned (any damage-over-time): no HP regen; MP and TP go on.
        c.chara.mods.set(crate::actor::Modifier::RegenDown, 5.0);
        let p = compute_passive_regen(&c);
        assert_eq!((p.hp, p.mp, p.tp), (0, 6, -90));
        c.chara.mods.set(crate::actor::Modifier::RegenDown, 0.0);

        // Engaged: nothing at all.
        c.ai_container.internal_engage(2, 0, 2500);
        let p = compute_passive_regen(&c);
        assert_eq!((p.hp, p.mp, p.tp), (0, 0, 0));

        // Dead: nothing at all.
        let mut dead = Character::new(2);
        dead.chara.max_hp = 1000;
        dead.chara.hp = 0;
        dead.chara.tp = 500;
        dead.base.current_main_state = crate::actor::MAIN_STATE_DEAD;
        let p = compute_passive_regen(&dead);
        assert_eq!((p.hp, p.mp, p.tp), (0, 0, 0));
    }

    /// Set up one zone with one Player (id=1) and one passive BattleNpc
    /// (id=2). The NPC has no controller so it won't retaliate. Shared by
    /// the auto-attack / cast-resolution tests below.
    async fn setup_player_vs_npc() -> (GameTicker, Arc<RwLock<Zone>>) {
        let world = Arc::new(WorldManager::new());
        let registry = Arc::new(ActorRegistry::new());
        let db = Arc::new(Database::open(tempdb()).await.expect("database stub"));

        let mut zone = Zone::new(
            100,
            "test",
            1,
            "/Area/Zone/Test",
            0,
            0,
            0,
            false,
            false,
            false,
            false,
            false,
            Some(&StubNavmeshLoader),
        );
        let mut ob = AreaOutbox::new();
        zone.core.add_actor(
            StoredActor {
                actor_id: 1,
                kind: ActorKind::Player,
                position: Vector3::ZERO,
                grid: (0, 0),
                is_alive: true,
            },
            &mut ob,
        );
        zone.core.add_actor(
            StoredActor {
                actor_id: 2,
                kind: ActorKind::BattleNpc,
                position: Vector3::new(3.0, 0.0, 0.0),
                grid: (0, 0),
                is_alive: true,
            },
            &mut ob,
        );
        world.register_zone(zone).await;

        let mut player = Character::new(1);
        player.chara.hp = 1000;
        player.chara.max_hp = 1000;
        player.chara.level = 10;
        registry
            .insert(ActorHandle::new(1, ActorKindTag::Player, 100, 42, player))
            .await;

        let mut npc = Character::new(2);
        npc.chara.hp = 1000;
        npc.chara.max_hp = 1000;
        npc.chara.level = 10;
        npc.base.position_x = 3.0;
        registry
            .insert(ActorHandle::new(2, ActorKindTag::BattleNpc, 100, 0, npc))
            .await;

        let ticker = GameTicker::new(TickerConfig::default(), world.clone(), registry, db);
        let zone_arc = world.zone(100).await.unwrap();
        (ticker, zone_arc)
    }

    #[tokio::test]
    async fn auto_attack_drops_defender_hp() {
        let (ticker, _zone) = setup_player_vs_npc().await;

        // Player engages the NPC. The default swing delay is 2500 ms.
        {
            let handle = ticker.registry.get(1).await.unwrap();
            let mut chara = handle.character.write().await;
            chara.ai_container.internal_engage(2, 0, 2500);
        }
        // Engage the defender too: the harness NPC has no controller to
        // engage itself, and a disengaged defender would passively regen
        // between swings (compute_passive_regen), racing the damage this
        // test asserts on.
        {
            let handle = ticker.registry.get(2).await.unwrap();
            let mut chara = handle.character.write().await;
            chara.ai_container.internal_engage(1, 0, 2500);
        }

        let npc_handle = ticker.registry.get(2).await.unwrap();
        let initial_hp = npc_handle.character.read().await.get_hp();
        assert_eq!(initial_hp, 1000);

        // Tick through ~10 swings. Base auto-attack damage is 0..=90 with
        // a ~10% chance of zero, so run enough swings that the combined
        // probability of no damage is negligible.
        for i in 1..=10 {
            ticker.tick_once((i as u64) * 2_600).await;
        }

        let final_hp = npc_handle.character.read().await.get_hp();
        assert!(
            final_hp < initial_hp,
            "npc hp should have dropped after 10 swings, got {final_hp}"
        );
    }

    /// #28 S0.5(a) — dead actors leave the onUpdate roster: a wolf at
    /// `MAIN_STATE_DEAD` must be excluded from the monsters vector so
    /// the content script's "in the table ≡ alive" invariant holds.
    #[tokio::test]
    async fn dead_actor_excluded_from_content_rosters() {
        let registry = ActorRegistry::new();
        let director_id = 0x6608_0001u32;

        for (id, kind, dead) in [
            (0x4000_0010u32, ActorKindTag::BattleNpc, false),
            (0x4000_0011u32, ActorKindTag::BattleNpc, true),
            (0x4000_0012u32, ActorKindTag::Ally, true),
        ] {
            let mut c = Character::new(id);
            if dead {
                c.base.current_main_state = crate::actor::MAIN_STATE_DEAD;
            }
            registry.insert(ActorHandle::new(id, kind, 166, 0, c)).await;
        }

        let mut session = crate::data::Session::new(7);
        session
            .transient_director_members
            .insert(director_id, vec![0x4000_0010, 0x4000_0011, 0x4000_0012]);
        let active = crate::data::ActiveContentScript {
            parent_zone_id: 166,
            area_name: "man0g01".to_string(),
            area_class_path: String::new(),
            director_name: String::new(),
            director_actor_id: director_id,
            content_area_actor_id: 0,
            content_script: "SimpleContent30010".to_string(),
            warp_complete: true,
            spawned_actor_ids: Vec::new(),
            instance_id: 0,
            party_member: false,
        };

        let (players, allies, monsters) = super::build_content_rosters(
            &registry,
            &session,
            &active,
            crate::lua::command::CommandQueue::new(),
        )
        .await;
        assert!(players.is_empty(), "no player session registered");
        let monster_ids: Vec<u32> = monsters.iter().map(|m| m.actor_id).collect();
        assert_eq!(
            monster_ids,
            vec![0x4000_0010],
            "dead wolf must be filtered out of the monsters roster",
        );
        assert!(
            allies.is_empty(),
            "dead ally must be filtered out of the allies roster",
        );
    }

    /// #28 S0.5(b) — `respawn_disabled` corpses stay dead past
    /// `BNPC_DEFAULT_RESPAWN_SECS` (and despawn entirely once the
    /// corpse-linger window elapses); without the flag the same corpse
    /// respawns. Also asserts the S0.2 domain choice: the death-tick
    /// compares wall-clock `unix_timestamp()` against the wall-clock
    /// `time_of_death_utc` apply_die stamps — never the ticker's
    /// relative `now_ms` (which is 0 here and would never trigger).
    #[tokio::test]
    async fn respawn_timer_compares_wall_clock() {
        let (ticker, _zone) = setup_one_zone_one_actor().await;
        let died_at = common::utils::unix_timestamp() as u32 - (BNPC_DEFAULT_RESPAWN_SECS + 1);

        // Respawn-disabled corpse: stays dead through the respawn
        // window, then DESPAWNS once the corpse-linger window elapses
        // (BNPC_DEFAULT_RESPAWN_SECS+1 > CORPSE_DESPAWN_SECS) — the
        // registry entry is gone, never revived. (#28: tutorial wolves
        // must fade after defeat.)
        {
            let handle = ticker.registry.get(1).await.unwrap();
            let mut c = handle.character.write().await;
            c.base.current_main_state = crate::actor::MAIN_STATE_DEAD;
            c.chara.hp = 0;
            c.chara.time_of_death_utc = died_at;
            c.chara.respawn_disabled = true;
        }
        ticker.tick_once(0).await;
        assert!(
            ticker.registry.get(1).await.is_none(),
            "respawn-disabled corpse must despawn after the linger window",
        );

        // Re-insert the same corpse shape for the respawn-path half.
        {
            let mut c = crate::actor::Character::new(1);
            c.base.current_main_state = crate::actor::MAIN_STATE_DEAD;
            c.chara.hp = 0;
            c.chara.max_hp = 100;
            c.chara.time_of_death_utc = died_at;
            c.chara.respawn_disabled = true;
            ticker
                .registry
                .insert(crate::runtime::actor_registry::ActorHandle::new(
                    1,
                    crate::runtime::actor_registry::ActorKindTag::BattleNpc,
                    100,
                    0,
                    c,
                ))
                .await;
        }

        // Same corpse with the flag cleared: the elapsed wall-clock
        // window revives it even though the tick's now_ms is 0.
        {
            let handle = ticker.registry.get(1).await.unwrap();
            let mut c = handle.character.write().await;
            c.chara.respawn_disabled = false;
        }
        ticker.tick_once(0).await;
        {
            let handle = ticker.registry.get(1).await.unwrap();
            let c = handle.character.read().await;
            assert_ne!(
                c.base.current_main_state,
                crate::actor::MAIN_STATE_DEAD,
                "default corpse must respawn once the wall-clock window elapses",
            );
        }
    }

    /// Shared harness for the #28 S2.2/S2.4 movement + caster tests:
    /// one zone (100) with a Player (id 1, session 42, client channel
    /// captured) and one controller-driven NPC (id 2) at `npc_x`,
    /// engaged on the player with seeded hate.
    async fn setup_engaged_npc_vs_player(
        npc_x: f32,
        configure: impl FnOnce(&mut crate::battle::controller::Controller),
    ) -> (
        GameTicker,
        Arc<RwLock<Zone>>,
        tokio::sync::mpsc::Receiver<Vec<u8>>,
    ) {
        let world = Arc::new(WorldManager::new());
        let registry = Arc::new(ActorRegistry::new());
        let db = Arc::new(Database::open(tempdb()).await.expect("database stub"));

        let mut zone = Zone::new(
            100,
            "test",
            1,
            "/Area/Zone/Test",
            0,
            0,
            0,
            false,
            false,
            false,
            false,
            false,
            Some(&StubNavmeshLoader),
        );
        let mut ob = AreaOutbox::new();
        zone.core.add_actor(
            StoredActor {
                actor_id: 1,
                kind: ActorKind::Player,
                position: Vector3::ZERO,
                grid: (0, 0),
                is_alive: true,
            },
            &mut ob,
        );
        zone.core.add_actor(
            StoredActor {
                actor_id: 2,
                kind: ActorKind::BattleNpc,
                position: Vector3::new(npc_x, 0.0, 0.0),
                grid: (0, 0),
                is_alive: true,
            },
            &mut ob,
        );
        world.register_zone(zone).await;

        let mut player = Character::new(1);
        player.chara.hp = 1000;
        player.chara.max_hp = 1000;
        player.chara.level = 10;
        registry
            .insert(ActorHandle::new(1, ActorKindTag::Player, 100, 42, player))
            .await;
        let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(512);
        world
            .register_client(42, crate::data::ClientHandle::new(42, tx))
            .await;
        world
            .upsert_session(crate::data::Session {
                id: 42,
                current_zone_id: 100,
                ..crate::data::Session::default()
            })
            .await;

        let mut npc = Character::new(2);
        npc.chara.hp = 1000;
        npc.chara.max_hp = 1000;
        npc.chara.level = 10;
        npc.base.position_x = npc_x;
        let mut ctrl = crate::battle::controller::BattleNpcController::new_for(2);
        configure(&mut ctrl);
        npc.ai_container.controller = Some(ctrl);
        npc.hate.update_hate(1, 10);
        npc.ai_container.internal_engage(1, 0, 2500);
        registry
            .insert(ActorHandle::new(2, ActorKindTag::BattleNpc, 100, 0, npc))
            .await;

        let ticker = GameTicker::new(TickerConfig::default(), world.clone(), registry, db);
        let zone_arc = world.zone(100).await.unwrap();
        (ticker, zone_arc, rx)
    }

    fn drain_subpackets(
        rx: &mut tokio::sync::mpsc::Receiver<Vec<u8>>,
    ) -> Vec<common::subpacket::SubPacket> {
        let mut out = Vec::new();
        while let Ok(bytes) = rx.try_recv() {
            let mut offset = 0;
            while offset < bytes.len() {
                match common::subpacket::SubPacket::parse(&bytes, &mut offset) {
                    Ok(sub) => out.push(sub),
                    Err(_) => break,
                }
            }
        }
        out
    }

    /// #28 S2.2 (a)+(b)+(c) — an engaged wolf 9 y out converges to the
    /// 2.8 y melee ring in < 2 s of ticks, never steps inside it, keeps
    /// the spatial grid in sync, and emits 0x00CF on the first step,
    /// every 3rd step after, and at arrival (final move_state 0).
    #[tokio::test]
    async fn s2_2_wolf_pursuit_converges_to_ring_with_throttled_wire() {
        let (ticker, zone, mut rx) = setup_engaged_npc_vs_player(9.0, |_| {}).await;

        for i in 1..=20u64 {
            ticker.tick_once(i * 100).await;
        }

        let handle = ticker.registry.get(2).await.unwrap();
        let (x, z) = {
            let c = handle.character.read().await;
            (c.base.position_x, c.base.position_z)
        };
        let dist = (x * x + z * z).sqrt();
        assert!(
            (dist - 2.8).abs() < 1e-3,
            "wolf must park exactly on the 2.8 y stop ring, got {dist}",
        );

        // Spatial grid tracked the authoritative position.
        {
            let zr = zone.read().await;
            let stored = zr.core.find_actor(2).expect("wolf in grid");
            assert!(
                (stored.position.x - x).abs() < 1e-3,
                "grid x {} must track authoritative x {x}",
                stored.position.x,
            );
        }

        // Wire: 0x00CF at steps 1,4,7,10 (move_state 2) + arrival 13
        // (move_state 0). 13 steps × 100 ms = 1.3 s < 2 s.
        let moves: Vec<(f32, u16)> = drain_subpackets(&mut rx)
            .into_iter()
            .filter(|s| s.game_message.opcode == crate::packets::opcodes::OP_MOVE_ACTOR_TO_POSITION)
            .map(|s| {
                let x = f32::from_le_bytes(s.data[0x08..0x0C].try_into().unwrap());
                let state = u16::from_le_bytes(s.data[0x18..0x1A].try_into().unwrap());
                (x, state)
            })
            .collect();
        assert_eq!(
            moves.len(),
            5,
            "first step + every 3rd + arrival = 5 emissions, got {moves:?}",
        );
        assert!(
            moves[..4].iter().all(|(_, st)| *st == 2),
            "in-flight packets run with move_state 2, got {moves:?}",
        );
        assert_eq!(moves[4].1, 0, "arrival packet must carry move_state 0");
        assert!(
            (moves[4].0 - 2.8).abs() < 1e-3,
            "arrival packet x must sit on the ring, got {moves:?}",
        );
        // Monotonic approach — never inside the ring.
        for (x, _) in &moves {
            assert!(
                *x >= 2.8 - 1e-3,
                "no packet may report a position inside the ring"
            );
        }
    }

    /// #28 S2.2 (d) — a caster (standback_range 15) closes from 20 y to
    /// the 15 y ring and parks there.
    #[tokio::test]
    async fn s2_2_caster_standoff_stops_at_standback_ring() {
        let (ticker, _zone, _rx) = setup_engaged_npc_vs_player(20.0, |ctrl| {
            ctrl.battle.is_caster = true;
            ctrl.auto_attack_enabled = false;
            // No spell resolved — the caster stands back without casting.
        })
        .await;

        for i in 1..=20u64 {
            ticker.tick_once(i * 100).await;
        }
        let handle = ticker.registry.get(2).await.unwrap();
        let x = handle.character.read().await.base.position_x;
        assert!(
            (x - 15.0).abs() < 1e-3,
            "caster must park on the 15 y standback ring, got {x}",
        );
    }

    /// #28 S2.2 (e) — a Magic state on top suppresses the movement step
    /// (`can_change_state` gate): the actor holds position for the whole
    /// cast.
    #[tokio::test]
    async fn s2_2_magic_state_suppresses_movement_step() {
        let (ticker, _zone, _rx) = setup_engaged_npc_vs_player(9.0, |_| {}).await;
        {
            let handle = ticker.registry.get(2).await.unwrap();
            let mut c = handle.character.write().await;
            let mut cmd = crate::battle::BattleCommand::new(100, "stone");
            cmd.cast_time_ms = 60_000;
            assert!(c.ai_container.internal_cast(1, cmd, 0));
        }
        for i in 1..=10u64 {
            ticker.tick_once(i * 100).await;
        }
        let handle = ticker.registry.get(2).await.unwrap();
        let x = handle.character.read().await.base.position_x;
        assert_eq!(x, 9.0, "casting actor must not take a single step");
    }

    /// #28 S2.4 — the full caster loop against the REAL seed catalog:
    /// thunder 27313 resolves through the gamedata→battle converter,
    /// CastStart renders chant 0xF0 (0x0144) + begin-cast 0x0139 (anim
    /// 0x6F000002, cmd 27313, text 30128), completion clears the chant
    /// and lands ResolveAction damage, and the recast clock holds the
    /// next cast ≥ 8 s after the first.
    #[tokio::test]
    async fn s2_4_caster_loop_chants_casts_and_damages() {
        let (ticker, _zone, mut rx) = setup_engaged_npc_vs_player(10.0, |_| {}).await;

        // Resolve thunder out of the seeded battle-command catalog and
        // pin the converter's load-bearing fields (report C §5).
        let (catalog, _) = ticker
            .db
            .load_global_battle_command_list()
            .await
            .expect("battle command catalog");
        let thunder = catalog.get(&27313).expect("thunder 27313 seeded");
        let spell = thunder.to_battle_command();
        assert_eq!(spell.range, 20.0);
        assert_eq!(spell.cast_time_ms, 2000);
        assert_eq!(spell.recast_time_ms, 6000);
        assert_eq!(spell.cast_type, 2);
        assert_eq!(spell.battle_animation, 16781815);
        assert_eq!(spell.base_potency, 100);
        assert_eq!(spell.command_type, crate::battle::CommandType::SPELL);
        assert_eq!(spell.action_type, crate::battle::ActionType::Magic);

        {
            let handle = ticker.registry.get(2).await.unwrap();
            let mut c = handle.character.write().await;
            let ctrl = c.ai_container.controller.as_mut().unwrap();
            ctrl.battle.is_caster = true;
            ctrl.battle.spell = Some(spell);
            ctrl.auto_attack_enabled = false;
        }

        // The player under attack is in combat — engage them on the
        // caster (out of melee range at 10 y, so no swings back) so the
        // passive out-of-combat HP regen (compute_passive_regen) doesn't
        // heal the thunder damage back before the assertion below.
        {
            let handle = ticker.registry.get(1).await.unwrap();
            let mut c = handle.character.write().await;
            c.ai_container.internal_engage(2, 0, 2500);
        }

        let player_initial_hp = {
            let handle = ticker.registry.get(1).await.unwrap();
            let c = handle.character.read().await;
            c.get_hp()
        };

        // First tick fires the Cast decision (10 y < range 20, inside the
        // 15 y ring → no movement); cast completes at 100 + 2000; the
        // second cast unlocks at 8100 (tick 81).
        for i in 1..=82u64 {
            ticker.tick_once(i * 100).await;
        }

        let subs = drain_subpackets(&mut rx);
        let substates: Vec<u8> = subs
            .iter()
            .filter(|s| {
                s.game_message.opcode == crate::packets::opcodes::OP_SET_ACTOR_SUB_STATE
                    && s.header.source_id == 2
            })
            .map(|s| s.data[1]) // chant_id byte
            .collect();
        assert!(
            substates.starts_with(&[0xF0, 0x00]),
            "chant glow on at cast start, off at completion; got {substates:?}",
        );

        let begin_casts: Vec<(u32, u16, u32, u16)> = subs
            .iter()
            .filter(|s| {
                s.game_message.opcode == crate::packets::opcodes::OP_COMMAND_RESULT_X01
                    && s.header.source_id == 2
            })
            .map(|s| {
                let anim = u32::from_le_bytes(s.data[0x04..0x08].try_into().unwrap());
                let cmd = u16::from_le_bytes(s.data[0x24..0x26].try_into().unwrap());
                let target = u32::from_le_bytes(s.data[0x28..0x2C].try_into().unwrap());
                let text = u16::from_le_bytes(s.data[0x2E..0x30].try_into().unwrap());
                (anim, cmd, target, text)
            })
            .collect();
        assert!(
            begin_casts.contains(&(0x6F00_0002, 27313, 1, 30128)),
            "begin-cast 0x0139: anim 0x6F000002, cmd 27313, target player, text 30128; got {begin_casts:?}",
        );
        assert!(
            begin_casts
                .iter()
                .any(|(anim, cmd, ..)| *anim == 16781815 && *cmd == 27313),
            "completion damage X01 must ride battleAnimation 16781815; got {begin_casts:?}",
        );

        // Damage landed on the target.
        let player_hp = {
            let handle = ticker.registry.get(1).await.unwrap();
            let c = handle.character.read().await;
            c.get_hp()
        };
        assert!(
            player_hp < player_initial_hp,
            "thunder completion must damage the target ({player_initial_hp} → {player_hp})",
        );

        // Recast: first cast at t=100 → next no earlier than 8100. Two
        // chant-on packets across 8 s of ticks (t=100 and t=8100), never
        // a third.
        let chant_ons = substates.iter().filter(|b| **b == 0xF0).count();
        assert_eq!(
            chant_ons, 2,
            "exactly two casts in 8 s (recast = cast 2 s + 6 s); got {substates:?}",
        );
    }

    /// A healer ally (Papalymo's shape: caster, no swings) fighting
    /// beside a hurt player casts Cure on them: the chant and begin-cast
    /// go out, the heal lands, MP is spent, and the next cure waits out
    /// the gap even while the player stays low. A healthy player gets
    /// no cure.
    #[tokio::test]
    async fn healer_ally_cures_the_hurt_player() {
        let world = Arc::new(WorldManager::new());
        let registry = Arc::new(ActorRegistry::new());
        let db = Arc::new(Database::open(tempdb()).await.expect("database stub"));
        let mut zone = Zone::new(
            100,
            "test",
            1,
            "/Area/Zone/Test",
            0,
            0,
            0,
            false,
            false,
            false,
            false,
            false,
            Some(&StubNavmeshLoader),
        );
        let mut ob = AreaOutbox::new();
        for (id, kind, x) in [
            (1, ActorKind::Player, 0.0),
            (2, ActorKind::Ally, 5.0),
            (3, ActorKind::BattleNpc, 8.0),
        ] {
            zone.core.add_actor(
                StoredActor {
                    actor_id: id,
                    kind,
                    position: Vector3::new(x, 0.0, 0.0),
                    grid: (0, 0),
                    is_alive: true,
                },
                &mut ob,
            );
        }
        world.register_zone(zone).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(1024);
        world
            .register_client(42, crate::data::ClientHandle::new(42, tx))
            .await;
        world
            .upsert_session(crate::data::Session {
                id: 42,
                current_zone_id: 100,
                ..crate::data::Session::default()
            })
            .await;

        let (catalog, _) = db
            .load_global_battle_command_list()
            .await
            .expect("battle command catalog");
        let cure = catalog
            .get(&crate::battle::controller::ALLY_HEAL_SPELL_ID)
            .expect("cure 27346 seeded")
            .to_battle_command();

        // The player is at 40% and fighting the monster from out of reach
        // (no swings, no out-of-combat regen to muddy the HP read).
        let mut player = Character::new(1);
        player.chara.hp = 400;
        player.chara.max_hp = 1000;
        player.chara.level = 10;
        player.hate.update_hate(3, 1);
        player.ai_container.internal_engage(3, 0, 2500);
        registry
            .insert(ActorHandle::new(1, ActorKindTag::Player, 100, 42, player))
            .await;

        let mut ally = Character::new(2);
        ally.chara.hp = 1000;
        ally.chara.max_hp = 1000;
        ally.chara.mp = 500;
        ally.chara.max_mp = 500;
        ally.chara.level = 10;
        ally.base.position_x = 5.0;
        let mut ctrl = crate::battle::controller::AllyController::new_for(2);
        ctrl.auto_attack_enabled = false;
        ctrl.battle.is_caster = true;
        ctrl.battle.heal_spell = Some(cure);
        ally.ai_container.controller = Some(ctrl);
        ally.hate.update_hate(3, 10);
        ally.ai_container.internal_engage(3, 0, 2500);
        registry
            .insert(ActorHandle::new(2, ActorKindTag::Ally, 100, 0, ally))
            .await;

        let mut monster = Character::new(3);
        monster.chara.hp = 1000;
        monster.chara.max_hp = 1000;
        monster.chara.level = 10;
        monster.base.position_x = 8.0;
        registry
            .insert(ActorHandle::new(
                3,
                ActorKindTag::BattleNpc,
                100,
                0,
                monster,
            ))
            .await;

        let ticker = GameTicker::new(TickerConfig::default(), world.clone(), registry, db);
        // Cure: 2 s cast. 4 s of ticks lands it.
        for i in 1..=40u64 {
            ticker.tick_once(i * 100).await;
        }
        let (hp, ally_mp, next_heal) = {
            let p = ticker.registry.get(1).await.unwrap();
            let a = ticker.registry.get(2).await.unwrap();
            let hp = p.character.read().await.chara.hp;
            let a = a.character.read().await;
            let next = a
                .ai_container
                .controller
                .as_ref()
                .unwrap()
                .battle
                .next_heal_ms;
            (hp, a.chara.mp, next)
        };
        assert!(hp > 400, "the cure must land on the player (HP {hp})");
        assert!(ally_mp < 500, "the cure costs the ally MP ({ally_mp})");
        assert_eq!(next_heal, 100 + crate::battle::controller::ALLY_HEAL_GAP_MS);

        let subs = drain_subpackets(&mut rx);
        let begin_casts: Vec<(u16, u32)> = subs
            .iter()
            .filter(|s| {
                s.game_message.opcode == crate::packets::opcodes::OP_COMMAND_RESULT_X01
                    && s.header.source_id == 2
            })
            .map(|s| {
                let cmd = u16::from_le_bytes(s.data[0x24..0x26].try_into().unwrap());
                let target = u32::from_le_bytes(s.data[0x28..0x2C].try_into().unwrap());
                (cmd, target)
            })
            .collect();
        assert!(
            begin_casts.contains(&(27346, 1)),
            "the client sees Cure cast on the player; got {begin_casts:?}",
        );

        // Still hurt, but inside the gap: no second cure.
        {
            let p = ticker.registry.get(1).await.unwrap();
            p.character.write().await.chara.hp = 100;
        }
        for i in 41..=90u64 {
            ticker.tick_once(i * 100).await;
        }
        let hp = ticker
            .registry
            .get(1)
            .await
            .unwrap()
            .character
            .read()
            .await
            .chara
            .hp;
        assert_eq!(hp, 100, "one cure per gap");

        // Healthy: past the gap, nothing to cure.
        {
            let p = ticker.registry.get(1).await.unwrap();
            p.character.write().await.chara.hp = 900;
        }
        let mp_before = ticker
            .registry
            .get(2)
            .await
            .unwrap()
            .character
            .read()
            .await
            .chara
            .mp;
        for i in 91..=160u64 {
            ticker.tick_once(i * 100).await;
        }
        let a = ticker.registry.get(2).await.unwrap();
        assert_eq!(
            a.character.read().await.chara.mp,
            mp_before,
            "no cure at 90%"
        );
    }

    /// Monster TP moves against the real catalog: at 1000 TP the
    /// monster uses a move from its list, the move lands damage, and the
    /// monster's TP goes back to 0. Nutshell (23012) is single-target;
    /// Bleat (23090) is centered on the monster, so it aims at itself
    /// and still hits the player inside its 6 y radius.
    #[tokio::test]
    async fn monster_tp_moves_land_and_spend_tp() {
        // Gladiator and archer enemies use player weaponskills (lists
        // 125 / 126): Fast Blade 27150 and Heavy Shot 27228.
        for (move_id, expect_self_target) in [
            (23012u16, false),
            (23090u16, true),
            (27150u16, false),
            (27228u16, false),
        ] {
            let (ticker, _zone, _rx) = setup_engaged_npc_vs_player(2.0, |_| {}).await;
            let (catalog, _) = ticker
                .db
                .load_global_battle_command_list()
                .await
                .expect("battle command catalog");
            let skill = catalog
                .get(&move_id)
                .expect("monster move seeded")
                .to_battle_command();
            assert_eq!(skill.command_type, crate::battle::CommandType::WEAPON_SKILL);
            assert_eq!(
                crate::battle::controller::command_target(&skill, 2, 1) == 2,
                expect_self_target,
                "move {move_id} target choice",
            );
            {
                let handle = ticker.registry.get(2).await.unwrap();
                let mut c = handle.character.write().await;
                c.chara.tp = 1000;
                let ctrl = c.ai_container.controller.as_mut().unwrap();
                ctrl.battle.skills = vec![skill];
                // Swings off, so only the move can hurt the player.
                ctrl.auto_attack_enabled = false;
            }
            {
                let handle = ticker.registry.get(1).await.unwrap();
                let mut c = handle.character.write().await;
                c.ai_container.internal_engage(2, 0, 2500);
            }
            // A move can miss, so give the monster up to ten tries.
            let mut player_hp = 1000;
            for attempt in 0..10u64 {
                let base = attempt * 4_000;
                if attempt > 0 {
                    let handle = ticker.registry.get(2).await.unwrap();
                    let mut c = handle.character.write().await;
                    c.chara.tp = 1000;
                    c.ai_container
                        .controller
                        .as_mut()
                        .unwrap()
                        .battle
                        .next_skill_ms = 0;
                }
                for i in 1..=40u64 {
                    ticker.tick_once(base + i * 100).await;
                }
                let handle = ticker.registry.get(2).await.unwrap();
                let tp = handle.character.read().await.chara.tp;
                // The player's own swings bank the monster a little TP
                // back after the reset, so check it fell below 1000.
                assert!(
                    tp < 1000,
                    "move {move_id} must spend the monster's TP, tp {tp}"
                );
                let player = ticker.registry.get(1).await.unwrap();
                player_hp = player.character.read().await.get_hp();
                if player_hp < 1000 {
                    break;
                }
            }
            assert!(
                player_hp < 1000,
                "move {move_id} must damage the player, hp {player_hp}"
            );
        }
    }

    /// A monster starting a TP move sends the battle-log line
    /// "<monster> readies <move>." (0x0139, text 30126, the move's id,
    /// aimed at its target) before the move lands.
    #[tokio::test]
    async fn monster_tp_move_sends_readies_line() {
        let (ticker, _zone, mut rx) = setup_engaged_npc_vs_player(2.0, |_| {}).await;
        let (catalog, _) = ticker.db.load_global_battle_command_list().await.unwrap();
        // Nutshell: single target, 2.5 s wind-up.
        let skill = catalog.get(&23012).unwrap().to_battle_command();
        {
            let handle = ticker.registry.get(2).await.unwrap();
            let mut c = handle.character.write().await;
            c.chara.tp = 1000;
            let ctrl = c.ai_container.controller.as_mut().unwrap();
            ctrl.battle.skills = vec![skill];
            ctrl.auto_attack_enabled = false;
        }
        // Two ticks: the move starts, but its 2.5 s wind-up has not run.
        ticker.tick_once(100).await;
        ticker.tick_once(200).await;
        let lines: Vec<(u32, u16, u32, u16)> = drain_subpackets(&mut rx)
            .iter()
            .filter(|s| {
                s.game_message.opcode == crate::packets::opcodes::OP_COMMAND_RESULT_X01
                    && s.header.source_id == 2
            })
            .map(|s| {
                let anim = u32::from_le_bytes(s.data[0x04..0x08].try_into().unwrap());
                let cmd = u16::from_le_bytes(s.data[0x24..0x26].try_into().unwrap());
                let target = u32::from_le_bytes(s.data[0x28..0x2C].try_into().unwrap());
                let text = u16::from_le_bytes(s.data[0x2E..0x30].try_into().unwrap());
                (anim, cmd, target, text)
            })
            .collect();
        assert_eq!(
            lines,
            vec![(
                0,
                23012,
                1,
                crate::runtime::dispatcher::MONSTER_READIES_TEXT_ID
            )],
            "exactly one readies line, before any damage"
        );
        let player_hp = ticker
            .registry
            .get(1)
            .await
            .unwrap()
            .character
            .read()
            .await
            .get_hp();
        assert_eq!(player_hp, 1000, "the move has not landed yet");
    }

    /// A monster-centered area move hits the players around it, never
    /// the monster itself or a second monster standing beside it.
    #[tokio::test]
    async fn monster_area_move_spares_monsters() {
        let (ticker, zone, _rx) = setup_engaged_npc_vs_player(2.0, |_| {}).await;
        // A second monster 1 y from the user, well inside Bleat's 6 y.
        {
            let mut ob = AreaOutbox::new();
            zone.write().await.core.add_actor(
                StoredActor {
                    actor_id: 3,
                    kind: ActorKind::BattleNpc,
                    position: Vector3::new(3.0, 0.0, 0.0),
                    grid: (0, 0),
                    is_alive: true,
                },
                &mut ob,
            );
            let mut other = Character::new(3);
            other.chara.hp = 1000;
            other.chara.max_hp = 1000;
            other.chara.level = 10;
            other.base.position_x = 3.0;
            ticker
                .registry
                .insert(ActorHandle::new(3, ActorKindTag::BattleNpc, 100, 0, other))
                .await;
        }
        let (catalog, _) = ticker.db.load_global_battle_command_list().await.unwrap();
        let bleat = catalog.get(&23090).unwrap().to_battle_command();
        let mut player_hp = 1000;
        for attempt in 0..10u64 {
            {
                let handle = ticker.registry.get(2).await.unwrap();
                let mut c = handle.character.write().await;
                c.chara.tp = 1000;
                let ctrl = c.ai_container.controller.as_mut().unwrap();
                ctrl.battle.skills = vec![bleat.clone()];
                ctrl.battle.next_skill_ms = 0;
                ctrl.auto_attack_enabled = false;
            }
            for i in 1..=40u64 {
                ticker.tick_once(attempt * 4_000 + i * 100).await;
            }
            player_hp = ticker
                .registry
                .get(1)
                .await
                .unwrap()
                .character
                .read()
                .await
                .get_hp();
            if player_hp < 1000 {
                break;
            }
        }
        assert!(player_hp < 1000, "Bleat must hit the player");
        for id in [2u32, 3] {
            let hp = ticker
                .registry
                .get(id)
                .await
                .unwrap()
                .character
                .read()
                .await
                .get_hp();
            assert_eq!(
                hp, 1000,
                "monster {id} must not be hit by a monster's Bleat"
            );
        }
    }

    /// Drop Kick (23074, knockback 1 from its 1.0 page): a landed hit
    /// carries the client's knockback hit-effect bits; a target with
    /// KnockbackImmune gets the damage without them.
    #[tokio::test]
    async fn knockback_move_pushes_unless_immune_without_client_bits() {
        for immune in [false, true] {
            let (ticker, _zone, mut rx) = setup_engaged_npc_vs_player(2.0, |_| {}).await;
            let (catalog, _) = ticker.db.load_global_battle_command_list().await.unwrap();
            let kick = catalog.get(&23074).unwrap().to_battle_command();
            assert_eq!(
                kick.knockback, 1,
                "Drop Kick knockback level from skill_info"
            );
            if immune {
                let handle = ticker.registry.get(1).await.unwrap();
                handle
                    .character
                    .write()
                    .await
                    .chara
                    .mods
                    .set(crate::actor::modifier::Modifier::KnockbackImmune, 1.0);
            }
            let pos_of = |id: u32| {
                let registry = ticker.registry.clone();
                async move {
                    let h = registry.get(id).await.unwrap();
                    let c = h.character.read().await;
                    c.base.position()
                }
            };
            let start = pos_of(1).await;
            let mut landed: Option<u32> = None;
            let mut pushed_to = start;
            let mut set_position_sent = false;
            let mut warp: Option<common::subpacket::SubPacket> = None;
            for attempt in 0..10u64 {
                {
                    let handle = ticker.registry.get(2).await.unwrap();
                    let mut c = handle.character.write().await;
                    c.chara.tp = 1000;
                    let ctrl = c.ai_container.controller.as_mut().unwrap();
                    ctrl.battle.skills = vec![kick.clone()];
                    ctrl.battle.next_skill_ms = 0;
                    ctrl.auto_attack_enabled = false;
                }
                for i in 1..=40u64 {
                    ticker.tick_once(attempt * 4_000 + i * 100).await;
                }
                let subs = drain_subpackets(&mut rx);
                if let Some(w) = subs.iter().find(|s| {
                    s.game_message.opcode == crate::packets::opcodes::OP_SET_ACTOR_POSITION
                        && s.header.source_id == 1
                }) {
                    set_position_sent = true;
                    warp = Some(w.clone());
                }
                landed = subs
                    .iter()
                    .filter(|s| {
                        s.game_message.opcode == crate::packets::opcodes::OP_COMMAND_RESULT_X01
                            && s.header.source_id == 2
                    })
                    .filter(|s| u16::from_le_bytes(s.data[0x24..0x26].try_into().unwrap()) == 23074)
                    .filter(|s| u16::from_le_bytes(s.data[0x2C..0x2E].try_into().unwrap()) > 0)
                    .map(|s| u32::from_le_bytes(s.data[0x30..0x34].try_into().unwrap()))
                    .next();
                if landed.is_some() {
                    pushed_to = pos_of(1).await;
                    break;
                }
            }
            let effect = landed.expect("Drop Kick must land within ten tries");
            let mob = pos_of(2).await;
            let dist = |a: common::Vector3, b: common::Vector3| {
                ((a.x - b.x).powi(2) + (a.z - b.z).powi(2)).sqrt()
            };
            let moved = dist(start, pushed_to);
            if immune {
                assert!(moved < 0.01, "immune target stays put, moved {moved}");
            } else {
                let want = crate::runtime::dispatcher::KNOCKBACK_YALMS_PER_LEVEL;
                assert!(
                    (moved - want).abs() < 0.3 && dist(mob, pushed_to) > dist(mob, start),
                    "pushed {moved} y away from the monster (want {want})"
                );
                assert!(
                    set_position_sent,
                    "the player's client is sent the new spot"
                );
                // The warp carries the knockback note: push direction,
                // distance and start, facing the monster.
                let w = warp.unwrap();
                let d = &w.data;
                let f = |o: usize| f32::from_le_bytes(d[o..o + 4].try_into().unwrap());
                assert_eq!(d.len(), 0x48, "warp body + note");
                assert_eq!(&d[0x28..0x2C], b"XKB1");
                assert!(
                    (f(0x08) - pushed_to.x).abs() < 1e-3 && (f(0x10) - pushed_to.z).abs() < 1e-3
                );
                let (dir_x, dir_z) = (f(0x2C), f(0x30));
                assert!(((pushed_to.x - start.x) - dir_x * f(0x34)).abs() < 1e-3);
                assert!(((pushed_to.z - start.z) - dir_z * f(0x34)).abs() < 1e-3);
                assert_eq!(
                    u16::from_le_bytes([d[0x38], d[0x39]]),
                    crate::runtime::dispatcher::knockback_slide_ms(f(0x34))
                );
                assert!((f(0x3C) - start.x).abs() < 1e-3 && (f(0x44) - start.z).abs() < 1e-3);
                let face = (mob.x - pushed_to.x).atan2(mob.z - pushed_to.z);
                assert!(
                    (f(0x14) - face).abs() < 1e-3,
                    "faces the monster: {} vs {face}",
                    f(0x14)
                );
                // The sped-up run for onlookers ends on the server clock
                // (the dispatcher arms it there; this test's ticks run on
                // their own small clock).
                ticker
                    .tick_once(crate::runtime::clock::server_now_ms() + 1000)
                    .await;
                let h = ticker.registry.get(1).await.unwrap();
                assert_eq!(h.character.read().await.knockback_speed_until_ms, 0);
            }
            // Never the client's own knockback bits (#720): with them the
            // client pushes its player again, past the server's spot.
            let kb = crate::runtime::dispatcher::knockback_hit_effect(1);
            assert_ne!(
                effect & kb,
                kb,
                "no knockback bits on the hit, effect {effect:#x}"
            );
        }
    }

    /// A monster move that inflicts a status lands it on the player:
    /// Yawn (23208, Sleep 228001) and Stone Gaze (23023, Petrify
    /// 223004), both single target.
    #[tokio::test]
    async fn monster_status_moves_land_on_the_player() {
        for (move_id, status_id) in [(23208u16, 228001u32), (23023u16, 223004u32)] {
            let (ticker, _zone, _rx) = setup_engaged_npc_vs_player(2.0, |_| {}).await;
            let (catalog, _) = ticker.db.load_global_battle_command_list().await.unwrap();
            let skill = catalog.get(&move_id).unwrap().to_battle_command();
            assert_eq!(skill.status_id, status_id);
            let mut has = false;
            for attempt in 0..10u64 {
                {
                    let handle = ticker.registry.get(2).await.unwrap();
                    let mut c = handle.character.write().await;
                    c.chara.tp = 1000;
                    let ctrl = c.ai_container.controller.as_mut().unwrap();
                    ctrl.battle.skills = vec![skill.clone()];
                    ctrl.battle.next_skill_ms = 0;
                    ctrl.auto_attack_enabled = false;
                }
                for i in 1..=40u64 {
                    ticker.tick_once(attempt * 4_000 + i * 100).await;
                }
                let player = ticker.registry.get(1).await.unwrap();
                has = player.character.read().await.status_effects.has(status_id);
                if has {
                    break;
                }
            }
            assert!(
                has,
                "move {move_id} must put status {status_id} on the player"
            );
        }
    }

    /// A player put to sleep by a monster's Yawn stops swinging: the
    /// monster takes no auto-attack damage while the player sleeps.
    #[tokio::test]
    async fn player_slept_by_a_monster_stops_swinging() {
        let (mut ticker, _zone, _rx) = setup_engaged_npc_vs_player(2.0, |_| {}).await;
        // The real status catalog, so Sleep carries its PREVENT_ATTACK flag.
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scripts/lua");
        let lua = Arc::new(crate::lua::LuaEngine::new(&root));
        lua.catalogs()
            .install_status_effects(ticker.db.load_global_status_effect_list().await.unwrap());
        ticker.lua = Some(lua);
        let (catalog, _) = ticker.db.load_global_battle_command_list().await.unwrap();
        let yawn = catalog.get(&23208).unwrap().to_battle_command();
        {
            let handle = ticker.registry.get(1).await.unwrap();
            handle
                .character
                .write()
                .await
                .ai_container
                .internal_engage(2, 0, 2500);
        }
        let mut now = 0u64;
        let mut asleep = false;
        for _ in 0..10 {
            {
                let handle = ticker.registry.get(2).await.unwrap();
                let mut c = handle.character.write().await;
                c.chara.tp = 1000;
                let ctrl = c.ai_container.controller.as_mut().unwrap();
                ctrl.battle.skills = vec![yawn.clone()];
                ctrl.battle.next_skill_ms = 0;
                ctrl.auto_attack_enabled = false;
            }
            for _ in 0..40 {
                now += 100;
                ticker.tick_once(now).await;
            }
            let player = ticker.registry.get(1).await.unwrap();
            asleep = player.character.read().await.status_effects.has(228001);
            if asleep {
                break;
            }
        }
        assert!(asleep, "Yawn must put the player to sleep");
        let hp_before = ticker
            .registry
            .get(2)
            .await
            .unwrap()
            .character
            .read()
            .await
            .get_hp();
        // 8 s of a 15 s sleep: three swing windows pass with no swing.
        for _ in 0..80 {
            now += 100;
            ticker.tick_once(now).await;
        }
        let player = ticker.registry.get(1).await.unwrap();
        assert!(
            player.character.read().await.status_effects.has(228001),
            "still asleep"
        );
        let hp_after = ticker
            .registry
            .get(2)
            .await
            .unwrap()
            .character
            .read()
            .await
            .get_hp();
        assert_eq!(
            hp_after, hp_before,
            "a sleeping player must not hit the monster"
        );
    }

    /// Nobody left on its hate list: the monster leaves combat once
    /// (one hate-gem clear), not every tick.
    #[tokio::test]
    async fn monster_with_no_hate_leaves_combat_once() {
        let (ticker, _zone, mut rx) = setup_engaged_npc_vs_player(2.0, |_| {}).await;
        {
            let handle = ticker.registry.get(2).await.unwrap();
            handle.character.write().await.hate.clear_hate(None);
        }
        drain_subpackets(&mut rx);
        for i in 1..=10u64 {
            ticker.tick_once(i * 100).await;
        }
        let handle = ticker.registry.get(2).await.unwrap();
        assert!(
            !handle.character.read().await.ai_container.is_engaged(),
            "a monster with nobody to fight leaves combat"
        );
        let gem_clears = drain_subpackets(&mut rx)
            .iter()
            .filter(|s| {
                s.header.source_id == 2
                    && s.game_message.opcode == crate::packets::opcodes::OP_SET_ENMITY_INDICATOR
            })
            .count();
        assert!(gem_clears <= 1, "disengage sent {gem_clears} times");
    }

    /// Led too far from its spawn point, a monster drops the fight and
    /// walks back home.
    #[tokio::test]
    async fn monster_dragged_from_spawn_gives_up_and_walks_home() {
        let (ticker, _zone, _rx) = setup_engaged_npc_vs_player(2.0, |_| {}).await;
        {
            let handle = ticker.registry.get(2).await.unwrap();
            let mut c = handle.character.write().await;
            c.chara.spawn_x = 2.0 + LEASH_DISTANCE + 5.0;
        }
        for i in 1..=10u64 {
            ticker.tick_once(i * 100).await;
        }
        let handle = ticker.registry.get(2).await.unwrap();
        let (engaged, hated, x0) = {
            let c = handle.character.read().await;
            (
                c.ai_container.is_engaged(),
                c.hate.most_hated(),
                c.base.position_x,
            )
        };
        assert!(!engaged, "too far from spawn: drops the fight");
        assert_eq!(hated, None);
        assert!(x0 > 2.0, "heading home, at {x0}");
        for i in 11..=250u64 {
            ticker.tick_once(i * 100).await;
        }
        let c = handle.character.read().await;
        assert!(
            (c.base.position_x - c.chara.spawn_x).abs() < 0.01,
            "home at {}",
            c.base.position_x
        );
        assert!(!c.ai_container.is_engaged());
    }

    /// A monster a duty spawned (no respawn) follows the fight past the
    /// leash: it keeps fighting and closes on the player.
    #[tokio::test]
    async fn duty_monster_is_not_leashed() {
        let (ticker, _zone, _rx) = setup_engaged_npc_vs_player(2.0, |_| {}).await;
        {
            let handle = ticker.registry.get(2).await.unwrap();
            let mut c = handle.character.write().await;
            c.chara.spawn_x = 2.0 + LEASH_DISTANCE + 5.0;
            c.chara.respawn_disabled = true;
        }
        for i in 1..=10u64 {
            ticker.tick_once(i * 100).await;
        }
        let handle = ticker.registry.get(2).await.unwrap();
        let c = handle.character.read().await;
        assert!(c.ai_container.is_engaged(), "a duty monster keeps fighting");
        assert_eq!(c.hate.most_hated(), Some(1));
    }

    /// The zone grid still has the player beside the monster, but the
    /// player is really 40 yalms off: the swing gate passes on the grid,
    /// the swing itself must not land.
    #[tokio::test]
    async fn monster_swing_out_of_real_reach_does_not_land() {
        let (ticker, _zone, _rx) = setup_engaged_npc_vs_player(2.0, |_| {}).await;
        // Every swing connects (hit rate clamps at 100%), so the test
        // doesn't depend on the miss roll. Without this, every swing in the
        // 10 s "back beside it" phase missed now and then.
        //
        // The monster also gets real attack power and the player can't
        // parry (#754): with no Attack mod every swing did the 1 HP minimum,
        // a parry (x0.75, truncated) took that to 0, and natural regen on
        // the same tick could hide the hit, so the phase could end with no
        // HP lost now and then.
        {
            let monster = ticker.registry.get(2).await.unwrap();
            let mut m = monster.character.write().await;
            m.set_mod(crate::actor::Modifier::RawHitRate, 100.0);
            m.set_mod(crate::actor::Modifier::Attack, 200.0);
        }
        let player = ticker.registry.get(1).await.unwrap();
        let hp_before = {
            let mut c = player.character.write().await;
            c.set_mod(crate::actor::Modifier::RawParryRate, -100.0);
            c.base.position_x = 40.0;
            c.get_hp()
        };
        // A hit here takes 1 HP and natural regen gives it back a few
        // ticks later, so watch the lowest HP of each phase, not the end.
        let mut lowest = hp_before;
        for i in 1..=100u64 {
            ticker.tick_once(i * 100).await;
            lowest = lowest.min(player.character.read().await.get_hp());
        }
        assert_eq!(lowest, hp_before, "no hit from 38 yalms");
        // Back beside it: the swings land again.
        player.character.write().await.base.position_x = 0.0;
        for i in 101..=200u64 {
            ticker.tick_once(i * 100).await;
            lowest = lowest.min(player.character.read().await.get_hp());
        }
        assert!(
            lowest < hp_before.saturating_sub(5),
            "hit at 2 yalms (lowest {lowest} of {hp_before})"
        );
    }

    /// Inside the leash a monster keeps fighting.
    #[tokio::test]
    async fn monster_near_spawn_keeps_fighting() {
        let (ticker, _zone, _rx) = setup_engaged_npc_vs_player(2.0, |_| {}).await;
        {
            let handle = ticker.registry.get(2).await.unwrap();
            handle.character.write().await.chara.spawn_x = 2.0 + LEASH_DISTANCE - 5.0;
        }
        for i in 1..=10u64 {
            ticker.tick_once(i * 100).await;
        }
        let handle = ticker.registry.get(2).await.unwrap();
        assert!(handle.character.read().await.ai_container.is_engaged());
    }

    /// Below 1000 TP a monster never uses a move.
    #[tokio::test]
    async fn monster_without_tp_uses_no_move() {
        let (ticker, _zone, _rx) = setup_engaged_npc_vs_player(2.0, |_| {}).await;
        let (catalog, _) = ticker.db.load_global_battle_command_list().await.unwrap();
        let skill = catalog.get(&23012).unwrap().to_battle_command();
        {
            let handle = ticker.registry.get(2).await.unwrap();
            let mut c = handle.character.write().await;
            c.chara.tp = 999;
            let ctrl = c.ai_container.controller.as_mut().unwrap();
            ctrl.battle.skills = vec![skill];
            ctrl.auto_attack_enabled = false;
        }
        {
            let handle = ticker.registry.get(1).await.unwrap();
            handle
                .character
                .write()
                .await
                .ai_container
                .internal_engage(2, 0, 2500);
        }
        for i in 1..=40u64 {
            ticker.tick_once(i * 100).await;
        }
        let player_hp = ticker
            .registry
            .get(1)
            .await
            .unwrap()
            .character
            .read()
            .await
            .get_hp();
        assert_eq!(player_hp, 1000, "no TP, no move");
    }

    #[tokio::test]
    async fn cast_completion_resolves_spell_damage() {
        let (ticker, _zone) = setup_player_vs_npc().await;

        // Give the NPC a little defense so the damage math actually has
        // something to bite into, and queue a spell against it.
        {
            let handle = ticker.registry.get(2).await.unwrap();
            let mut chara = handle.character.write().await;
            chara
                .chara
                .mods
                .set(crate::actor::modifier::Modifier::Defense, 50.0);
        }
        {
            let handle = ticker.registry.get(1).await.unwrap();
            let mut chara = handle.character.write().await;
            let mut cmd = crate::battle::BattleCommand::new(100, "stone");
            cmd.cast_time_ms = 1_000;
            cmd.action_type = crate::battle::ActionType::Magic;
            cmd.command_type = crate::battle::CommandType::SPELL;
            cmd.base_potency = 300;
            assert!(chara.ai_container.internal_cast(2, cmd, 0));
        }

        let npc_handle = ticker.registry.get(2).await.unwrap();
        let initial_hp = npc_handle.character.read().await.get_hp();

        // One tick after cast finish resolves the spell.
        ticker.tick_once(1_500).await;

        let final_hp = npc_handle.character.read().await.get_hp();
        assert!(
            final_hp < initial_hp,
            "cast should have dropped npc hp from {initial_hp}, got {final_hp}"
        );
    }

    /// Linked monsters (#795): an idle monster joins a nearby monster of
    /// its own link group that is fighting a player. One of another
    /// group, one with no group and one out of range stay idle.
    #[tokio::test]
    async fn linked_monster_joins_its_group_fight() {
        let registry = ActorRegistry::new();
        let mut zone = Zone::new(
            100,
            "test",
            1,
            "/Area/Zone/Test",
            0,
            0,
            0,
            false,
            false,
            false,
            false,
            false,
            Some(&StubNavmeshLoader),
        );
        let mut ob = AreaOutbox::new();
        // (id, kind, x, link group); 2 is fighting the player.
        let cast = [
            (1u32, ActorKind::Player, 0.0f32, 0u32),
            (2, ActorKind::BattleNpc, 3.0, 5),
            (3, ActorKind::BattleNpc, 9.0, 5),
            (4, ActorKind::BattleNpc, 6.0, 0),
            (5, ActorKind::BattleNpc, 6.0, 7),
            (6, ActorKind::BattleNpc, 30.0, 5),
        ];
        for (id, kind, x, _) in cast {
            zone.core.add_actor(
                StoredActor {
                    actor_id: id,
                    kind,
                    position: Vector3::new(x, 0.0, 0.0),
                    grid: (0, 0),
                    is_alive: true,
                },
                &mut ob,
            );
        }
        let zone = Arc::new(RwLock::new(zone));
        let mut player = Character::new(1);
        player.chara.hp = 1000;
        player.chara.max_hp = 1000;
        registry
            .insert(ActorHandle::new(1, ActorKindTag::Player, 100, 42, player))
            .await;
        for (id, _, x, link) in cast.into_iter().skip(1) {
            let mut npc = Character::new(id);
            npc.chara.hp = 1000;
            npc.chara.max_hp = 1000;
            npc.base.position_x = x;
            let mut ctrl = crate::battle::controller::BattleNpcController::new_for(id);
            ctrl.battle.link_type = link;
            npc.ai_container.controller = Some(ctrl);
            if id == 2 {
                npc.hate.update_hate(1, 10);
            }
            registry
                .insert(ActorHandle::new(id, ActorKindTag::BattleNpc, 100, 0, npc))
                .await;
        }
        for id in 3..=6 {
            let h = registry.get(id).await.unwrap();
            mob_link_assist(&registry, &zone, &h).await;
        }
        let hates = |id| {
            let registry = &registry;
            async move {
                let h = registry.get(id).await.unwrap();
                let c = h.character.read().await;
                c.hate.has_hate_for(1)
            }
        };
        assert!(hates(3).await, "same group, 6 y from the fight: joins");
        assert!(!hates(4).await, "no link group: stays idle");
        assert!(!hates(5).await, "another link group: stays idle");
        assert!(!hates(6).await, "same group but 27 y away: stays idle");
    }
}
