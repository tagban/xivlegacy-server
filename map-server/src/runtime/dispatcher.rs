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

//! Outbox → side-effect dispatchers.
//!
//! Four entry points — one per typed outbox — turn events into real
//! packets (routed to the right client via the SessionRegistry held on
//! WorldManager), DB writes (via `Database`), and script hooks (via
//! `LuaEngine`). Broadcast events fan out through `broadcast.rs`.
//!
//! Each dispatch function is `async` because the side effects are:
//! channel sends (socket queues), SQL round-trips, and Lua dispatch. The
//! functions are intentionally small and independently callable so the
//! game ticker can sequence them explicitly per tick.

use std::sync::Arc;

use tokio::sync::RwLock;

use crate::battle::command::{BattleCommand, CommandResult, CommandResultContainer, CommandType};
use crate::battle::effects::{ActionProperty, ActionType};
use crate::battle::outbox::BattleEvent;
use crate::battle::utils as battle_utils;
use crate::database::Database;
use crate::inventory::outbox::InventoryEvent;
use crate::packets::send as tx;
use crate::status::outbox::StatusEvent;
use crate::world_manager::WorldManager;
use crate::zone::outbox::AreaEvent;
use crate::zone::zone::Zone;

use super::actor_registry::ActorRegistry;
use super::broadcast::broadcast_around_actor;

// Stateless RNG adapter for the battle-utils `Rng` trait. Each call pulls
// a fresh `f64` from the thread-local generator. Implemented this way
// (instead of wrapping `rand::rngs::ThreadRng`) because the dispatcher
// future must be `Send`, and `ThreadRng` holds an `Rc` internally.
struct ThreadRng;

impl battle_utils::Rng for ThreadRng {
    fn next_f64(&mut self) -> f64 {
        #[cfg(test)]
        {
            test_dice::next_f64()
        }
        #[cfg(not(test))]
        {
            rand::random::<f64>()
        }
    }
}

/// Battle dice in tests: one seeded generator per test thread, so a test
/// rolls the same numbers on every run instead of failing on a rare
/// unlucky streak (#1012). `XIVLEGACY_TEST_SEED` picks another seed, to
/// check that a test holds for other rolls too.
#[cfg(test)]
pub(crate) mod test_dice {
    use rand::{Rng, SeedableRng, rngs::StdRng};
    use std::cell::RefCell;

    const DEFAULT_SEED: u64 = 1012;

    thread_local! {
        static DICE: RefCell<StdRng> = RefCell::new(StdRng::seed_from_u64(seed()));
    }

    fn seed() -> u64 {
        std::env::var("XIVLEGACY_TEST_SEED")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(DEFAULT_SEED)
    }

    pub(crate) fn next_f64() -> f64 {
        DICE.with(|d| d.borrow_mut().random::<f64>())
    }
}

// ---------------------------------------------------------------------------
// Status events
// ---------------------------------------------------------------------------

/// pmeteor `HitEffect.StatusEffectType`: marks a CommandResult's effect
/// field as a status effect id.
const STATUS_EFFECT_HIT: u32 = 1 << 29;
/// "You are <status>." — status gain text with no command behind it.
const COMMANDLESS_GAIN_TEXT_ID: u16 = 30330;

pub async fn dispatch_status_event(
    event: &StatusEvent,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    catalogs: &std::sync::Arc<crate::lua::Catalogs>,
) {
    match event {
        StatusEvent::DbSave { owner_actor_id } => {
            // Persist the owner's active effects. `owner_actor_id` == the
            // character id in this server's lobby flow (handle_session_begin
            // sets `actor_id = session_id`), so it feeds
            // `save_player_status_effects` directly. Mirrors C#
            // `Database.SavePlayerStatusEffects`.
            if let Some(handle) = registry.get(*owner_actor_id).await
                && handle.is_player()
            {
                let entries = {
                    let c = handle.character.read().await;
                    c.status_effects.to_db_entries()
                };
                if let Err(e) = db
                    .save_player_status_effects(*owner_actor_id, &entries)
                    .await
                {
                    tracing::warn!(
                        owner = owner_actor_id,
                        err = %e,
                        "status: save_player_status_effects failed",
                    );
                }
            }
        }
        StatusEvent::PacketSetStatus {
            owner_actor_id,
            slot_index,
            status_id,
        } => {
            // Emit a SetActorStatusPacket to the owner and every client
            // around them (pmeteor `BroadcastPacketsAroundActor`). The owner
            // needs it too: the statusShownTime write below lands in their
            // own status row, and a countdown on an empty slot crashes the
            // client looking up status 0.
            let bytes =
                tx::build_set_actor_status(*owner_actor_id, *slot_index, *status_id).to_bytes();
            send_to_self_if_player(registry, world, *owner_actor_id, bytes.clone()).await;
            broadcast_to_neighbours(world, registry, *owner_actor_id, bytes).await;
        }
        StatusEvent::PacketSetStatusTime {
            owner_actor_id,
            slot_index,
            expires_at,
        } => {
            // Buff/debuff countdown. Retail rides `statusShownTime[i]` on the
            // ActorPropertyPacketUtil bundle keyed by the target object path
            // `charaWork/status`, with the property named
            // `charaWork.statusShownTime[i]` (pmeteor
            // `StatusEffectContainer.SetTimeAtIndex`,
            // StatusEffectContainer.cs:389-392). We emit the equivalent as a
            // single 0x0137 SetActorProperty u32 write — the property id is the
            // Murmur2 hash of the indexed dotted name, matching the hashing the
            // shared `ActorPropertyPacketBuilder::add_int` uses. `expires_at`
            // is already stance-corrected (u32::MAX sentinel) by
            // `StatusEffect::wire_end_time`.
            let prop_name = format!("charaWork.statusShownTime[{slot_index}]");
            let prop_id = common::utils::murmur_hash2(&prop_name, 0);
            let sub = tx::build_set_actor_property_u32(
                *owner_actor_id,
                "charaWork/status",
                prop_id,
                *expires_at,
            );
            let bytes = sub.to_bytes();
            // Owner sees their own countdown; neighbours get the nameplate
            // buff-row time (companion to the PacketSetStatus icon arm).
            send_to_self_if_player(registry, world, *owner_actor_id, bytes.clone()).await;
            broadcast_to_neighbours(world, registry, *owner_actor_id, bytes).await;
        }
        StatusEvent::HpTick {
            owner_actor_id,
            delta,
        } => {
            tracing::debug!(owner = owner_actor_id, delta, "status: hp tick");
            // The same regen tick can carry damage and healing: once the
            // damage has killed, the healing must not stand the body up.
            if *delta > 0
                && let Some(handle) = registry.get(*owner_actor_id).await
                && handle.character.read().await.is_dead()
            {
                return;
            }
            if apply_hp_delta(registry, *owner_actor_id, *delta).await {
                sync_pools_after_tick(registry, world, *owner_actor_id).await;
            }
        }
        StatusEvent::MpTick {
            owner_actor_id,
            delta,
        } => {
            if apply_mp_delta(registry, *owner_actor_id, *delta).await {
                sync_pools_after_tick(registry, world, *owner_actor_id).await;
            }
        }
        StatusEvent::TpTick {
            owner_actor_id,
            delta,
        } => {
            if apply_tp_delta(registry, *owner_actor_id, *delta).await {
                sync_pools_after_tick(registry, world, *owner_actor_id).await;
            }
        }
        StatusEvent::RecalcStats { owner_actor_id } => {
            apply_recalc_stats(registry, world, catalogs, db, *owner_actor_id).await;
        }
        StatusEvent::LuaCall {
            owner_actor_id,
            status_effect_id,
            function_name,
            effect,
        } => {
            // pmeteor `combo.lua` onLose: the Combo status wearing off
            // ends the combo (unless a new link just put it back).
            if *status_effect_id == STATUS_COMBO
                && *function_name == "onLose"
                && let Some(h) = registry.get(*owner_actor_id).await
            {
                let ended = {
                    let mut c = h.character.write().await;
                    let ended = c.combo_next != [0, 0] && !c.status_effects.has(STATUS_COMBO);
                    if ended {
                        c.combo_next = [0, 0];
                    }
                    ended
                };
                if ended {
                    send_combo_property(*owner_actor_id, [0, 0], registry, world).await;
                }
            }
            apply_status_script(
                registry,
                world,
                db,
                catalogs,
                *owner_actor_id,
                *status_effect_id,
                function_name,
                *effect,
            )
            .await;
        }
        StatusEvent::WorldMasterText {
            owner_actor_id,
            text_id,
            status_effect_id,
            play_gain_animation,
        } => {
            // "You gain/lose the effect of X." The text reads the status from
            // a CommandResult's effect field (`[@SHEET(xtx/status,$E8(11),3)]`),
            // so it has to ride a 0x0139 CommandResultX01 with the effect id
            // flagged as a status (retail invigorate: text 30328, effect
            // 0x20036776). As a plain game message with the id as a LuaParam
            // the client finds no effect field and crashes.
            //
            // There's no command here, so the default gain text 30328 ("Your
            // <command> grants you the effect of X.") becomes 30330 ("You are
            // X."), the commandless one.
            let text_id = if *text_id == crate::status::DEFAULT_GAIN_TEXT_ID {
                COMMANDLESS_GAIN_TEXT_ID
            } else {
                *text_id
            };
            let result = crate::packets::send::actor_battle::CommandResult {
                target_id: *owner_actor_id,
                worldmaster_text_id: text_id,
                hit_effect: STATUS_EFFECT_HIT | *status_effect_id,
                hit_num: 1,
                ..Default::default()
            };
            let bytes = crate::packets::send::actor_battle::build_command_result_x01(
                *owner_actor_id,
                0,
                0,
                &result,
            )
            .to_bytes();
            // The owner always sees the log line; neighbours only receive the
            // packet when the gain/lose animation should splash on nearby
            // clients (pmeteor's `playEffect` / `HitEffect.StatusEffectType`).
            send_to_self_if_player(registry, world, *owner_actor_id, bytes.clone()).await;
            if *play_gain_animation {
                broadcast_to_neighbours(world, registry, *owner_actor_id, bytes).await;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Battle events
// ---------------------------------------------------------------------------

/// 0x0195 SetEnmityIndicator to everyone near `owner_actor_id`, unless the
/// owner is a player.
///
/// The 1.23b client's handler (`HateStatusReceiver`, 0x0089D030) casts the
/// packet's actor to `NpcBase` and writes the target into the result without
/// a null check. A player actor isn't an `NpcBase`, so the packet crashes
/// every client that can see that player: sheathing mid-fight took down the
/// party member's client (launcher #117).
async fn broadcast_enmity_gem(
    world: &WorldManager,
    registry: &ActorRegistry,
    zone: &Arc<RwLock<Zone>>,
    owner_actor_id: u32,
    target_actor_id: u32,
    hate_amount: u16,
) {
    use crate::runtime::actor_registry::ActorKindTag;
    match registry.get(owner_actor_id).await {
        Some(owner) if owner.kind != ActorKindTag::Player => {}
        _ => return,
    }
    let gem =
        tx::actor_battle::build_set_enmity_indicator(owner_actor_id, target_actor_id, hate_amount);
    broadcast_around_actor(world, registry, zone, owner_actor_id, gem.to_bytes()).await;
}

pub async fn dispatch_battle_event(
    event: &BattleEvent,
    registry: &ActorRegistry,
    world: &WorldManager,
    zone: &Arc<RwLock<Zone>>,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    db: Option<&Arc<crate::database::Database>>,
) {
    match event {
        BattleEvent::Engage {
            owner_actor_id,
            target_actor_id,
        } => {
            tracing::debug!(owner = owner_actor_id, kind = ?event_tag(event), "battle event");
            // 0x0195 SetEnmityIndicator — paint the mob's hate gem red
            // and lock it onto the player who pulled aggro. Decoded
            // from `ffxiv_traces/combat_skills.pcapng`; see
            // `captures/retail_pcap_gap_analysis.md`. Project Meteor
            // never emits this opcode so combat-side targeting in the
            // C# fork comes through entirely via 0x00DB SetActorTarget
            // (which drives only the in-world reticle, not the hate
            // gem on the nameplate).
            broadcast_enmity_gem(
                world,
                registry,
                zone,
                *owner_actor_id,
                *target_actor_id,
                100,
            )
            .await;
            // Seed the hate container so `most_hated()` resolves to the target
            // we just engaged. Without this, the very next combat tick sees
            // `most_hated == None` and `should_deaggro` immediately disengages
            // the mob (controller.rs::do_combat_tick) — the wolf would swing
            // once and then drop out of combat. The auto-attack swing clock is
            // driven by the AttackState pushed in `internal_engage`; this entry
            // is what keeps the controller in its combat branch tick-to-tick.
            if let Some(handle) = registry.get(*owner_actor_id).await {
                let mut chara = handle.character.write().await;
                chara.hate.update_hate(*target_actor_id, 1);
            }
            // pmeteor re-broadcasts the State trio per NPC at engage time
            // (reference capture 15:54:31.414, one per combatant) — the
            // mode-change action that arms the client's combat
            // presentation for this actor. See `emit_change_state_trio`.
            emit_change_state_trio(
                *owner_actor_id,
                crate::actor::MAIN_STATE_ACTIVE,
                registry,
                world,
                zone,
            )
            .await;
            // Hostile engage flip: `npcWork.hateType = 2` (HATE_TYPE_ENGAGED)
            // — the engaged ORANGE nameplate tint, party-independent.
            // NEVER 3: the round-2 decomp of `DepictionJudge:
            // judgeNameplate()` showed 3 renders RED only when the mob's
            // party is the player party's occupancy group (which needs
            // the 0x0187 Set Occupancy Group claim wiring garlemald
            // doesn't emit); without the claim the client falls through
            // to the PURPLE "claimed by another party" tint (2026-07-01
            // retest). The judge RE-RUNS on every WorkSync — no latch —
            // so this live flip re-colors the plate; hateType drives
            // COLOR only (no HP gauge — `_setNameplateGauge` is a RET
            // 0x8 stub in 1.23b). Full table on
            // `build_npc_hate_type_packet`.
            // Allies/players skip — friendly nameplates stay passive.
            let is_hostile_bnpc = matches!(
                registry.get(*owner_actor_id).await.map(|h| h.kind),
                Some(crate::runtime::actor_registry::ActorKindTag::BattleNpc)
            );
            if is_hostile_bnpc {
                let sub = tx::actor::build_npc_hate_type_packet(
                    *owner_actor_id,
                    crate::npc::HATE_TYPE_ENGAGED,
                );
                send_to_self_if_player(registry, world, *owner_actor_id, sub.to_bytes()).await;
                broadcast_around_actor(world, registry, zone, *owner_actor_id, sub.to_bytes())
                    .await;
            }
        }
        BattleEvent::Disengage { owner_actor_id } => {
            tracing::debug!(owner = owner_actor_id, kind = ?event_tag(event), "battle event");
            // Clear the hate gem — (no target, hate=0).
            broadcast_enmity_gem(
                world,
                registry,
                zone,
                *owner_actor_id,
                tx::actor_battle::NO_ENMITY_TARGET,
                0,
            )
            .await;
            // State trio back to passive. The helper's corpse guard
            // keeps a dead actor dead (the death path owns the DEAD
            // trio; overwriting it would stand the corpse back up).
            emit_change_state_trio(
                *owner_actor_id,
                crate::actor::MAIN_STATE_PASSIVE,
                registry,
                world,
                zone,
            )
            .await;
            // Claim release — hateType back to passive 1 (gauge off).
            if matches!(
                registry.get(*owner_actor_id).await.map(|h| h.kind),
                Some(crate::runtime::actor_registry::ActorKindTag::BattleNpc)
            ) {
                let sub = tx::actor::build_npc_hate_type_packet(*owner_actor_id, 1);
                broadcast_around_actor(world, registry, zone, *owner_actor_id, sub.to_bytes())
                    .await;
            }
            // 0x00DE ResetHead — stop the mob's head from continuing
            // to track the player's last position. Captured retail
            // pairs this with the gem clear at disengage. Project
            // Meteor leaves the head locked indefinitely; emitting
            // ResetHead returns the mob to its neutral pose.
            let head = tx::actor::build_reset_head(*owner_actor_id);
            broadcast_around_actor(world, registry, zone, *owner_actor_id, head.to_bytes()).await;
            // Drop all hate so `most_hated()` is None and the controller stays
            // in its non-combat branch — otherwise residual hate would re-arm
            // `do_combat_tick` on the next tick and the mob would re-engage.
            if let Some(handle) = registry.get(*owner_actor_id).await {
                let mut chara = handle.character.write().await;
                chara.hate.clear_hate(None);
            }
        }
        BattleEvent::Spawn { owner_actor_id }
        | BattleEvent::Despawn { owner_actor_id }
        | BattleEvent::RecalcStats { owner_actor_id } => {
            tracing::debug!(owner = owner_actor_id, kind = ?event_tag(event), "battle event");
        }
        BattleEvent::Die { owner_actor_id } => {
            // `BattleEvent::Die` carries no attacker (scripted / GM
            // `!die` paths don't need one). `die_if_defender_fell` is
            // where real combat deaths route through with an attacker
            // id for `onKillBNpc` dispatch.
            apply_die(*owner_actor_id, registry, world, zone, lua, db).await;
        }
        BattleEvent::Revive { owner_actor_id } => {
            apply_revive(*owner_actor_id, registry, world, zone).await;
        }
        BattleEvent::TargetChange {
            owner_actor_id,
            new_target_actor_id,
        } => {
            tracing::debug!(owner = owner_actor_id, "battle: target change");
            // Re-lock the hate gem onto the new target.
            let target = new_target_actor_id.unwrap_or(tx::actor_battle::NO_ENMITY_TARGET);
            let hate = if new_target_actor_id.is_some() {
                100
            } else {
                0
            };
            broadcast_enmity_gem(world, registry, zone, *owner_actor_id, target, hate).await;
        }
        BattleEvent::DoBattleAction {
            owner_actor_id,
            skill_handler: _,
            battle_animation,
            results,
        } => {
            // Render each CommandResult into a wire-level entry and pack
            // into the appropriate container.
            let wire: Vec<tx::actor_battle::CommandResult> =
                results.iter().map(battle_result_to_wire).collect();

            let mut offset = 0;
            while offset < wire.len() {
                // X10 carries 10 rows max post-S0.6 (pmeteor capacity).
                let sub = if wire.len() - offset <= 10 {
                    tx::actor_battle::build_command_result_x10(
                        *owner_actor_id,
                        *battle_animation,
                        /* command_id */ 0,
                        &wire,
                        &mut offset,
                    )
                } else {
                    tx::actor_battle::build_command_result_x18(
                        *owner_actor_id,
                        *battle_animation,
                        0,
                        &wire,
                        &mut offset,
                    )
                };
                broadcast_around_actor(world, registry, zone, *owner_actor_id, sub.to_bytes())
                    .await;
            }
        }
        BattleEvent::PlayAnimation {
            owner_actor_id,
            animation,
        } => {
            let sub = tx::actor_battle::build_command_result_x00(*owner_actor_id, *animation, 0);
            broadcast_around_actor(world, registry, zone, *owner_actor_id, sub.to_bytes()).await;
        }
        BattleEvent::SkillReady {
            owner_actor_id,
            target_actor_id,
            command_id,
            knockback,
        } => {
            // The terrain loads on first use; a knockback without it doesn't
            // push, so start the load during the wind-up (#720).
            if *knockback > 0 {
                crate::terrain::preload(&zone.read().await.core.zone_name);
            }
            // Client text 30126 (English: "<name> readies <command>.",
            // the line beside 30128 "begins casting"). No animation:
            // which 0x0139 animation 1.0 played here is unknown, so only
            // the battle-log line is sent.
            let row = tx::actor_battle::CommandResult {
                target_id: *target_actor_id,
                worldmaster_text_id: MONSTER_READIES_TEXT_ID,
                param: 1,
                hit_num: 1,
                ..Default::default()
            };
            let ready =
                tx::actor_battle::build_command_result_x01(*owner_actor_id, 0, *command_id, &row);
            broadcast_around_actor(world, registry, zone, *owner_actor_id, ready.to_bytes()).await;
        }
        BattleEvent::CastStart {
            owner_actor_id,
            target_actor_id,
            command_id,
            cast_time_ms: _,
            cast_type,
        } => {
            // #28 S2.4 — pmeteor `MagicState.OnStart` (MagicState.cs:61-105):
            // chant glow on (0x0144 chantId 0xF0) + the "You begin
            // casting" line as a 0x0139 whose animation is
            // `0x6F000000 | castType` (6F000002 = BLM/THM, 6F000003 =
            // WHM, 6F000008 = BRD), text 30128, param 1. The anim value
            // is self-consistent with the seed's castType but visually
            // unverified — flagged for the live pass.
            let chant = tx::actor::build_set_actor_sub_state(*owner_actor_id, 0, 0xF0, 0, 0, 0, 0);
            broadcast_around_actor(world, registry, zone, *owner_actor_id, chant.to_bytes()).await;
            let row = tx::actor_battle::CommandResult {
                target_id: *target_actor_id,
                worldmaster_text_id: 30128,
                param: 1,
                hit_num: 1,
                ..Default::default()
            };
            let begin = tx::actor_battle::build_command_result_x01(
                *owner_actor_id,
                0x6F00_0000 | *cast_type as u32,
                *command_id,
                &row,
            );
            broadcast_around_actor(world, registry, zone, *owner_actor_id, begin.to_bytes()).await;
            // An NPC caster (an ally healer) pays its MP when the cast
            // starts (ticker `start_ally_cast`), not at resolve, so the
            // resolve-time pool sync never sees the change. Send its pools
            // now or the party list's MP gauge never moves (#346). Players
            // pay at resolve, which syncs them.
            let npc_caster = registry
                .get(*owner_actor_id)
                .await
                .is_some_and(|h| !h.is_player());
            if npc_caster {
                broadcast_state_quickly(registry, world, zone, *owner_actor_id).await;
            }
        }
        BattleEvent::CastComplete { owner_actor_id, .. }
        | BattleEvent::CastInterrupted { owner_actor_id, .. } => {
            // Chant glow off (pmeteor `MagicState.Cleanup`: chantId = 0).
            // Completion damage rides the separate ResolveAction event.
            let sub = tx::actor::build_set_actor_sub_state(*owner_actor_id, 0, 0, 0, 0, 0, 0);
            broadcast_around_actor(world, registry, zone, *owner_actor_id, sub.to_bytes()).await;
        }
        BattleEvent::HateAdd {
            owner_actor_id,
            target_actor_id,
            amount,
        } => {
            // Apply to the character's hate container so the next controller
            // tick reflects it.
            if let Some(handle) = registry.get(*owner_actor_id).await {
                let mut chara = handle.character.write().await;
                chara.hate.update_hate(*target_actor_id, *amount);
            }
        }
        BattleEvent::HateClear {
            owner_actor_id,
            target_actor_id,
        } => {
            if let Some(handle) = registry.get(*owner_actor_id).await {
                let mut chara = handle.character.write().await;
                chara.hate.clear_hate(*target_actor_id);
            }
        }
        BattleEvent::QueryTargets { .. } => {
            // Target queries are run inline by the battle engine; this
            // event is here for observability only.
        }
        BattleEvent::LuaCall { function_name, .. } => {
            tracing::debug!(fn_name = function_name, "battle: LuaCall (TODO)");
        }
        BattleEvent::WorldMasterText {
            owner_actor_id,
            text_id,
        } => {
            tracing::debug!(
                owner = owner_actor_id,
                text = text_id,
                "battle: WorldMasterText"
            );
        }
        BattleEvent::ResolveAutoAttack {
            attacker_actor_id,
            defender_actor_id,
        } => {
            resolve_auto_attack(
                *attacker_actor_id,
                *defender_actor_id,
                registry,
                world,
                zone,
                lua,
                db,
            )
            .await;
        }
        BattleEvent::AutoAttackOutOfRange { owner_actor_id } => {
            // pmeteor AttackState.cs:222-229: a range-blocked player
            // auto-attack answers with worldMaster text 32537 "The
            // target is too far away." — player-only (the C# gates on
            // `owner is Player`; `send_to_self_if_player` is our
            // equivalent), once per swing-delay window (the AIContainer
            // re-arms before emitting). (#199 round 2.)
            let sub = tx::build_game_message_actor1(
                tx::WORLD_MASTER_ACTOR_ID,
                *owner_actor_id,
                tx::WORLD_MASTER_ACTOR_ID,
                32537,
                tx::MESSAGE_TYPE_SYSTEM,
            );
            send_to_self_if_player(registry, world, *owner_actor_id, sub.to_bytes()).await;
        }
        BattleEvent::ResolveAction {
            attacker_actor_id,
            defender_actor_id,
            command,
        } => {
            resolve_action(
                *attacker_actor_id,
                *defender_actor_id,
                command,
                registry,
                world,
                zone,
                lua,
                db,
            )
            .await;
        }
    }
}

/// Client hit-effect bits for knockback level 1-5 (0 = none). Never sent
/// (see resolve_action, #720); the tests check that.
#[cfg(test)]
pub(crate) fn knockback_hit_effect(level: u8) -> u32 {
    use crate::battle::effects::HitEffect as H;
    match level {
        0 => 0,
        1 => H::KNOCKBACK_LV1.0,
        2 => H::KNOCKBACK_LV2.0,
        3 => H::KNOCKBACK_LV3.0,
        4 => H::KNOCKBACK_LV4.0,
        _ => H::KNOCKBACK_LV5.0,
    }
}

/// Client battle text "<name> readies <command>." (sheet 03/A2/00/BC).
pub(crate) const MONSTER_READIES_TEXT_ID: u16 = 30126;

// ---------------------------------------------------------------------------
// Auto-attack + cast-complete resolution.
//
// Called from the battle-event dispatcher when the AIContainer emits a
// `ResolveAutoAttack` (Attack state ready) or `ResolveAction` (cast state
// complete). Responsibilities:
//
//   1. Look up both actors. If either is missing or dead, bail.
//   2. Snapshot attacker stats (immutable) while holding a short read lock.
//   3. Take the defender's write lock. Snapshot its mods for the immutable
//      `CombatView`, then hand the live map to `finish_action_*` so
//      stoneskin can consume its pool in place.
//   4. Apply HP delta + hate update on the defender.
//   5. Broadcast each `CommandResult` row via the same packet builders the
//      existing `DoBattleAction` event uses.
// ---------------------------------------------------------------------------

/// Sleep breaks on damage (pmeteor `sleep.lua` `onDamageTaken`). Removes it
/// from a defender that just took damage, into `outbox` for the caller to
/// flush once the actor lock is released.
fn wake_on_damage(c: &mut crate::actor::Character, outbox: &mut crate::status::StatusOutbox) {
    if c.status_effects.has(crate::status::ids::STATUS_SLEEP) {
        c.status_effects.remove_status_effect(
            crate::status::ids::STATUS_SLEEP,
            crate::status::DEFAULT_LOSS_TEXT_ID,
            true,
            outbox,
        );
    }
}

async fn flush_wake_outbox(
    mut outbox: crate::status::StatusOutbox,
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    db: Option<&Arc<crate::database::Database>>,
) {
    if let (Some(db), Some(l)) = (db, lua) {
        for e in outbox.drain() {
            dispatch_status_event(&e, registry, world, db, l.catalogs()).await;
        }
    }
}

/// How far past its attack range an auto-attack still lands, by the two
/// actors' own positions (each side moves between the swing gate and
/// here).
const AUTO_ATTACK_REACH_SLACK: f32 = 1.0;

async fn resolve_auto_attack(
    attacker_actor_id: u32,
    defender_actor_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    zone: &Arc<RwLock<Zone>>,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    db: Option<&Arc<crate::database::Database>>,
) {
    if attacker_actor_id == defender_actor_id {
        return;
    }
    // A sealed boss room keeps its fight and the rest of the copy apart.
    if !crate::runtime::dungeon_fight::may_interact(attacker_actor_id, defender_actor_id) {
        return;
    }
    let Some(attacker_handle) = registry.get(attacker_actor_id).await else {
        return;
    };
    let Some(defender_handle) = registry.get(defender_actor_id).await else {
        return;
    };
    // The last word on reach: both sides' own positions. The swing gate
    // reads the target from the zone grid, which can lag behind; a
    // monster once landed 46 swings from 32 yalms while the client still
    // drew it at its spawn.
    let (center_distance, edge_distance) = {
        let (reach, apos, a_radius) = {
            let a = attacker_handle.character.read().await;
            (
                a.get_attack_range(),
                a.base.position(),
                crate::battle::body_size::body_radius(a.chara.model_id),
            )
        };
        let (dpos, d_radius) = {
            let d = defender_handle.character.read().await;
            (
                d.base.position(),
                crate::battle::body_size::body_radius(d.chara.model_id),
            )
        };
        let (dx, dz) = (dpos.x - apos.x, dpos.z - apos.z);
        // Edge to edge, like the swing gate (#506).
        let center = (dx * dx + dz * dz).sqrt();
        let dist = crate::battle::body_size::edge_gap(center, a_radius, d_radius);
        if dist > reach + AUTO_ATTACK_REACH_SLACK {
            tracing::debug!(
                attacker = format!("0x{attacker_actor_id:08X}"),
                defender = format!("0x{defender_actor_id:08X}"),
                distance = dist,
                reach,
                attacker_at = ?apos,
                defender_at = ?dpos,
                "battle: auto-attack out of reach, dropped",
            );
            return;
        }
        (center, dist)
    };
    // Cover: a melee swing at a Covered actor lands on their paladin.
    let ranged = attacker_handle
        .character
        .read()
        .await
        .chara
        .mods
        .get(crate::actor::modifier::Modifier::AttackRange)
        > f64::from(COVER_RANGE_YALMS);
    let (defender_actor_id, defender_handle) =
        match covering_actor(registry, &defender_handle).await {
            Some((id, h)) if !ranged && id != attacker_actor_id => (id, h),
            _ => (defender_actor_id, defender_handle),
        };

    // Attacker snapshot — released before we lock the defender.
    let root = script_root(lua);
    let (atk_level, atk_max_hp, atk_mods, atk_status, atk_pos, attacker_side) = {
        let a = attacker_handle.character.read().await;
        if !a.is_alive() {
            return;
        }
        (
            a.chara.level,
            a.chara.max_hp,
            a.chara.mods.clone(),
            a.bonus_mod_totals(),
            common::Vector3::new(a.base.position_x, a.base.position_y, a.base.position_z),
            root.as_ref()
                .map(|_| crate::status::hooks::HookSide::of(&a)),
        )
    };
    let hook_now_ms = (common::utils::unix_timestamp() as u64).saturating_mul(1000);
    let mut hook_outbox = crate::status::StatusOutbox::new();
    let mut hook_rows: Vec<crate::status::script::HookRow> = Vec::new();
    let mut counters: Vec<(u32, CommandResult)> = Vec::new();
    let mut hook_queue = AttackerHookQueue::default();

    let mut rng = ThreadRng;
    // Compute base damage off an attacker-only CombatView — the defender
    // view is only needed for post-base mitigation, which runs further
    // down inside the defender lock scope via calculate_physical_damage_taken.
    let atk_view_for_base = battle_utils::CombatView {
        actor_id: attacker_actor_id,
        level: atk_level,
        max_hp: atk_max_hp,
        mods: &atk_mods,
        status: &atk_status,
        has_aegis_boon: false,
        has_protect: false,
        has_shell: false,
        has_stoneskin: false,
        is_player: attacker_handle.is_player(),
    };
    let base = battle_utils::attack_calculate_base_damage(&atk_view_for_base, &mut rng);
    // Extra hits from statuses (Spinning Heel) grow the swing; the
    // weapon's own hit count is what the swing is balanced for.
    let mut hit_mult = battle_utils::auto_attack_hit_multiplier(
        atk_mods.get(crate::actor::modifier::Modifier::HitCount),
        atk_status.get(crate::actor::modifier::Modifier::HitCount),
    );
    // Spinning Heel: "Damage of auto-attacks is reduced" (client text), so
    // each hit of the longer swing is lighter.
    if attacker_handle
        .character
        .read()
        .await
        .status_effects
        .has(STATUS_SPINNING_HEEL)
    {
        hit_mult *= SPINNING_HEEL_HIT_SHARE;
    }
    let base = (f64::from(base) * hit_mult).round() as i32;

    let mut result = CommandResult::for_target(defender_actor_id, 0, 0);
    result.amount = base.max(0) as u16;
    result.command_type = CommandType::AUTO_ATTACK;
    result.action_type = ActionType::Physical;
    result.action_property = ActionProperty::Slashing;
    result.enmity = result.amount;

    let mut container = CommandResultContainer::new();
    let mut dmg_request;
    let procs;
    let mut wake_outbox = crate::status::StatusOutbox::new();
    {
        let mut d = defender_handle.character.write().await;
        if !d.is_alive() {
            return;
        }
        let def_level = d.chara.level;
        let def_max_hp = d.chara.max_hp;
        let def_mods_snapshot = d.chara.mods.clone();
        let def_status = d.bonus_mod_totals();

        let atk_view = battle_utils::CombatView {
            actor_id: attacker_actor_id,
            level: atk_level,
            max_hp: atk_max_hp,
            mods: &atk_mods,
            status: &atk_status,
            has_aegis_boon: false,
            has_protect: false,
            has_shell: false,
            has_stoneskin: false,
            is_player: attacker_handle.is_player(),
        };
        let def_view = battle_utils::CombatView {
            actor_id: defender_actor_id,
            level: def_level,
            max_hp: def_max_hp,
            mods: &def_mods_snapshot,
            status: &def_status,
            has_aegis_boon: d.status_effects.has(crate::status::ids::STATUS_AEGIS_BOON),
            has_protect: has_any(&d, &PROTECT_IDS),
            has_shell: has_any(&d, &SHELL_IDS),
            has_stoneskin: has_any(&d, &STONESKIN_IDS),
            is_player: defender_handle.is_player(),
        };

        let direction = crate::status::hooks::hit_direction(
            common::Vector3::new(d.base.position_x, d.base.position_y, d.base.position_z),
            d.base.rotation,
            atk_pos,
        );
        // The side the swing comes from (no parry or block from behind).
        result.param = direction;
        battle_utils::calc_rates(&atk_view, &def_view, None, &mut result);
        if let (Some(root), Some(atk)) = (&root, &attacker_side) {
            use crate::status::StatusEffectFlags as F;
            use crate::status::hooks::{HookSide, run};
            let def = HookSide::of(&d);
            if atk.has(F::ACTIVATE_ON_PREACTION_CASTER) || def.has(F::ACTIVATE_ON_PREACTION_TARGET)
            {
                let mut hs = crate::status::script::HookSkill::auto_attack();
                let mut act = Some(crate::status::script::HookAction::from_result(
                    &result, direction,
                ));
                let r = run(
                    root,
                    "onPreAction",
                    F::ACTIVATE_ON_PREACTION_CASTER,
                    atk,
                    Some(&def.actor),
                    true,
                    &mut hs,
                    &mut act,
                );
                hook_queue.attacker_ran(r, &mut d, &mut hook_rows, &mut hook_outbox);
                let r = run(
                    root,
                    "onPreAction",
                    F::ACTIVATE_ON_PREACTION_TARGET,
                    &def,
                    Some(&atk.actor),
                    false,
                    &mut hs,
                    &mut act,
                );
                hook_queue.defender_ran(
                    r,
                    &mut d,
                    &mut hook_rows,
                    lua,
                    hook_now_ms,
                    &mut hook_outbox,
                );
                if let Some(a) = act {
                    a.apply_to(&mut result);
                }
            }
        }
        miss_while_airborne(&d, &mut result);
        dmg_request = battle_utils::finish_action_physical(
            &atk_view,
            &def_view,
            &mut d.chara.mods,
            None,
            &mut result,
            &mut container,
            &mut rng,
        );
        procs = procs_for(result.hit_type, attacker_actor_id, defender_actor_id);

        if let (Some(root), Some(atk)) = (&root, &attacker_side) {
            let (amount, enmity) = dmg_request.map_or((0, 0), |dr| (dr.amount, dr.enmity));
            let rows_before = hook_rows.len();
            let (new_amount, new_enmity) = run_after_roll_hooks(
                root,
                atk,
                &mut d,
                crate::status::script::HookSkill::auto_attack(),
                &result,
                amount,
                enmity,
                direction,
                &mut hook_queue,
                &mut hook_rows,
                lua,
                hook_now_ms,
                &mut hook_outbox,
            );
            take_counters(
                &mut hook_rows,
                rows_before,
                defender_actor_id,
                &mut counters,
            );
            if let Some(dr) = dmg_request.as_mut()
                && (dr.amount, dr.enmity) != (new_amount, new_enmity)
            {
                dr.amount = new_amount;
                dr.enmity = new_enmity;
                if let Some(row) = container.main_results.last_mut() {
                    row.amount = new_amount;
                    row.enmity = new_enmity;
                }
            }
            for row in hook_rows.drain(..) {
                container.add_action(row.to_result(defender_actor_id));
            }
        }

        if let Some(dr) = dmg_request
            && dr.amount > 0
        {
            d.add_hp(-(dr.amount as i32));
            d.hate.update_hate(attacker_actor_id, dr.enmity as i32);
            wake_on_damage(&mut d, &mut wake_outbox);
            // #28 S3.3 — defender TP on damage taken (pmeteor
            // `Character.OnDamageTaken`, Character.cs:905-908):
            // ceil(5 · e^(−0.0667 · level) · damage). The dead bank
            // nothing (pmeteor `AddTP` IsAlive gate).
            if d.is_alive() {
                let gain = (5.0 * (-0.0667 * f64::from(def_level)).exp() * f64::from(dr.amount))
                    .ceil() as i32;
                d.add_tp(gain);
            }
        } else if d.is_alive() && attacker_actor_id != defender_actor_id {
            // A miss still pulls the monster (skills add their hate either
            // way): without this a target the attacker can't hit, such as
            // one far above their level, never fights back.
            d.hate.add_base_hate(attacker_actor_id);
        }
    }

    let mut attacker_pools_moved = false;
    let party_statuses = std::mem::take(&mut hook_queue.party_status);
    if !hook_queue.is_empty() {
        let mut a = attacker_handle.character.write().await;
        attacker_pools_moved = hook_queue.apply(&mut a, lua, hook_now_ms, &mut hook_outbox);
    }
    flush_wake_outbox(wake_outbox, registry, world, lua, db).await;
    flush_wake_outbox(hook_outbox, registry, world, lua, db).await;
    apply_party_statuses(party_statuses, registry, world, lua, db).await;
    Box::pin(set_procs(&procs, registry, world, lua, db)).await;

    // #28 S3.3 — attacker TP per landed swing (pmeteor
    // `Character.OnAttack`, Character.cs:886-895): delay-seconds × 100.
    // A monster banks a flat MONSTER_TP_PER_SWING instead (#835, retail
    // captures). StoreTp omitted — no lvl-1 sources. Misses bank nothing.
    let landed = dmg_request.map_or(0, |dr| dr.amount);
    let attacker_tp_after = if landed > 0 {
        let monster =
            attacker_handle.kind == crate::runtime::actor_registry::ActorKindTag::BattleNpc;
        let mut a = attacker_handle.character.write().await;
        let gain = if monster {
            battle_utils::MONSTER_TP_PER_SWING
        } else {
            (f64::from(a.get_attack_delay_ms()) / 1000.0 * 100.0) as i32
        };
        a.add_tp(gain);
        a.chara.tp
    } else {
        0
    };
    // Tutorial milestone signals (pmeteor parity): "playerAttack" fires
    // at the end of every player swing (hit or miss — Player.OnAttack);
    // "tpOver1000" whenever an accrual leaves the player at/above 1000
    // (Character.AddTP). Both no-op without an active content script.
    if attacker_handle.is_player() {
        fire_content_signal(attacker_actor_id, "playerAttack", registry, world, lua, db).await;
        if attacker_tp_after >= 1000 {
            fire_content_signal(attacker_actor_id, "tpOver1000", registry, world, lua, db).await;
        }
    }
    // Defender-side accrual can also cross the threshold (the player
    // taking wolf hits banks TP too — pmeteor OnDamageTaken → AddTP).
    if defender_handle.is_player() {
        let tp = defender_handle.character.read().await.chara.tp;
        if tp >= 1000 {
            fire_content_signal(defender_actor_id, "tpOver1000", registry, world, lua, db).await;
        }
    }
    // Combat-resolution log — before this line existed, the entire
    // damage pipeline was wire-only (zero log vocabulary for swings /
    // damage / TP), which is why the live SEQ_005 failures took a
    // packet-capture diff to localise. One line per resolved swing.
    {
        let (def_hp, def_max) = {
            let d = defender_handle.character.read().await;
            (d.chara.hp, d.chara.max_hp)
        };
        tracing::debug!(
            attacker = format!("0x{attacker_actor_id:08X}"),
            defender = format!("0x{defender_actor_id:08X}"),
            damage = landed,
            defender_hp = format!("{def_hp}/{def_max}"),
            attacker_tp = attacker_tp_after,
            center_distance,
            edge_distance,
            "battle: auto-attack resolved",
        );
    }

    // Swing animation per attacker kind — pmeteor `AttackState.cs:141-146`:
    // `(25 << 24 | 1 << 12)` for players, `(17 << 24 | 1 << 12)` for NPCs.
    // Retail confirms the player value (combat_skills.pcapng record #3,
    // anim 0x19001000); the NPC value is pmeteor-source INFERENCE flagged
    // for the live A/B (#28 S0.6).
    let battle_animation = if attacker_handle.is_player() {
        0x1900_1000
    } else {
        0x1100_1000
    };
    broadcast_results(
        attacker_actor_id,
        battle_animation,
        AUTO_ATTACK_COMMAND_ID,
        &container.main_results,
        registry,
        world,
        zone,
    )
    .await;
    broadcast_counters(counters, registry, world, zone).await;

    // #28 S3.3 — HP/TP wire sync: the defender's nameplate/roster HP bar
    // and the attacker's TP gauge only move when a fresh
    // `charaWork/stateAtQuicklyForAll` lands; without it the init
    // bundle's values go stale on the first hit.
    if landed > 0 || attacker_pools_moved {
        broadcast_state_quickly(registry, world, zone, defender_actor_id).await;
        broadcast_state_quickly(registry, world, zone, attacker_actor_id).await;
    }

    die_if_defender_fell(
        defender_actor_id,
        Some(attacker_actor_id),
        registry,
        world,
        zone,
        lua,
        db,
    )
    .await;
}

/// One target's share of a resolved command, gathered before any packet
/// goes out so the whole command rides one CommandResult container.
struct ActionHit {
    target_actor_id: u32,
    /// HP actually taken off the target (0 on a miss or for non-damage).
    damage: u16,
    /// HP restored (heals).
    healed: bool,
    /// The heal's size before the target's max HP caps it.
    heal_amount: u16,
    /// The row connected (hit / crit / block / parry / status landed).
    landed: bool,
    /// Rolled the row's status rider / status effect.
    status_roll: bool,
}

/// Every actor a command lands on: the main target plus, for AoE rows,
/// everything the row's shape covers (pmeteor `TargetFind.FindWithinArea`).
/// Views come from the live characters (position + facing) of the actors
/// the zone grid says are in the same area. Parties aren't modelled in
/// battle views, so the party-only bits are dropped: friendly AoE covers
/// the caster and nearby players/allies.
async fn action_targets(
    attacker_actor_id: u32,
    primary_actor_id: u32,
    command: &BattleCommand,
    registry: &ActorRegistry,
    zone: &Arc<RwLock<Zone>>,
) -> Vec<u32> {
    use crate::battle::target_find::{ActorView, TargetFind, TargetFindAOEType, ValidTarget};
    use crate::runtime::actor_registry::ActorKindTag as K;

    if command.aoe_type == TargetFindAOEType::None || command.aoe_range <= 0.0 {
        return vec![primary_actor_id];
    }
    let radius = command.aoe_range + command.range.max(0.0) + 5.0;
    let candidates: Vec<u32> = {
        let z = zone.read().await;
        let mut ids: Vec<u32> = z
            .core
            .actors_around(attacker_actor_id, radius)
            .into_iter()
            .map(|a| a.actor_id)
            .collect();
        ids.push(attacker_actor_id);
        ids.push(primary_actor_id);
        ids.sort_unstable();
        ids.dedup();
        ids
    };
    let mut arena: std::collections::HashMap<u32, ActorView> = std::collections::HashMap::new();
    for id in candidates {
        let Some(h) = registry.get(id).await else {
            continue;
        };
        let c = h.character.read().await;
        arena.insert(
            id,
            ActorView {
                actor_id: id,
                position: common::Vector3::new(
                    c.base.position_x,
                    c.base.position_y,
                    c.base.position_z,
                ),
                rotation: c.base.rotation,
                is_alive: c.is_alive(),
                is_static: h.kind == K::Npc,
                allegiance: match h.kind {
                    K::Player | K::Ally | K::Pet => 1,
                    K::BattleNpc => 2,
                    K::Npc => 0,
                },
                party_id: 0,
                zone_id: h.zone_id,
                is_updates_locked: false,
                is_player: h.kind == K::Player,
                is_battle_npc: h.kind == K::BattleNpc,
                level: c.chara.level,
            },
        );
    }
    let (Some(owner), Some(main)) = (
        arena.get(&attacker_actor_id).copied(),
        arena.get(&primary_actor_id).copied(),
    ) else {
        return vec![primary_actor_id];
    };
    let flags = ValidTarget(
        command.valid_target.bits()
            & !(ValidTarget::PARTY_ONLY.bits() | ValidTarget::MAIN_TARGET_PARTY_ONLY.bits()),
    );
    let mut find = TargetFind::new(owner, Some(main));
    if command.aoe_type == TargetFindAOEType::Box {
        find.set_aoe_box(
            flags,
            command.aoe_target,
            command.aoe_range,
            command.range_width.max(1.0),
            command.aoe_rotate_angle,
        );
        find.height = command.range_height.max(1.0);
        find.min_distance = command.aoe_min_range;
    } else {
        // Seed cone angles are in units of pi (0.5 = a 90-degree cone),
        // the same unit `find_within_area` applies to `aoeRotateAngle`.
        find.set_aoe_type(
            flags,
            command.aoe_type,
            command.aoe_target,
            command.aoe_range,
            command.aoe_min_range,
            command.range_height.max(1.0),
            command.aoe_rotate_angle,
            command.aoe_cone_angle * std::f32::consts::PI,
        );
    }
    find.find_within_area(main, flags, command.aoe_target, &arena);
    let mut out: Vec<u32> = find.targets().iter().map(|v| v.actor_id).collect();
    if out.is_empty() {
        tracing::debug!(
            command = command.id,
            owner = ?owner.position,
            owner_rot = owner.rotation,
            main = ?main.position,
            aoe = ?command.aoe_type,
            range = command.aoe_range,
            height = command.range_height,
            candidates = ?arena.keys().collect::<Vec<_>>(),
            "battle: area action found no targets",
        );
    }
    // The finder has no party ids, so party-only AoEs (Enhanced Rampart)
    // keep to the party here: other players are left out, duty allies
    // (who fight beside the party without joining it) stay in.
    let npc_ally = |id: &u32| {
        arena
            .get(id)
            .is_some_and(|v| !v.is_player && v.allegiance == 1)
    };
    if command.valid_target.intersects(ValidTarget::PARTY_ONLY) {
        let party = crate::parties::members_of(attacker_actor_id);
        out.retain(|id| party.contains(id) || npc_ally(id));
    }
    if command
        .valid_target
        .intersects(ValidTarget::MAIN_TARGET_PARTY_ONLY)
    {
        let party = crate::parties::members_of(primary_actor_id);
        out.retain(|id| party.contains(id) || npc_ally(id));
    }
    // Main target first (it carries the result row the client keys the
    // animation on); an AoE centred on the caster may leave it out.
    if let Some(pos) = out.iter().position(|id| *id == primary_actor_id) {
        out.swap(0, pos);
    }
    out
}

/// The status effect a command applies, built from the
/// `server_statuseffects` template when the catalog has one (flags such
/// as Stance and the overwrite rule come from there) and from the row's
/// own duration / magnitude / tier.
/// Tests: one auto-attack swing from `attacker` at `defender`.
#[cfg(test)]
pub(crate) async fn test_auto_attack(
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    db: Option<&Arc<crate::database::Database>>,
    zone_id: u32,
    attacker: u32,
    defender: u32,
) {
    let zone = world.zone(zone_id).await.expect("zone");
    resolve_auto_attack(attacker, defender, registry, world, &zone, lua, db).await;
}

/// Tests: resolve `command` from `attacker` on `defender` as a landed
/// command does (no hotbar gate, no costs).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn test_resolve(
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    db: Option<&Arc<crate::database::Database>>,
    zone_id: u32,
    attacker: u32,
    defender: u32,
    command: &BattleCommand,
) {
    let zone = world.zone(zone_id).await.expect("zone");
    resolve_action(attacker, defender, command, registry, world, &zone, lua, db).await;
}

/// Tests: put `command`'s status on `actor_id` the way a landed command
/// does (catalog rules, onGain stat changes, icons).
#[cfg(test)]
pub(crate) async fn test_add_status(
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    db: Option<&Arc<crate::database::Database>>,
    actor_id: u32,
    command: &BattleCommand,
) {
    let Some(h) = registry.get(actor_id).await else {
        return;
    };
    let now_ms = (common::utils::unix_timestamp() as u64).saturating_mul(1000);
    let mut outbox = crate::status::StatusOutbox::new();
    {
        let mut c = h.character.write().await;
        let effect = command_status_effect(command, actor_id, lua, now_ms);
        c.status_effects
            .add_status_effect(effect, actor_id, now_ms, 0, &mut outbox);
    }
    flush_wake_outbox(outbox, registry, world, lua, db).await;
}

fn command_status_effect(
    command: &BattleCommand,
    target_actor_id: u32,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    now_ms: u64,
) -> crate::status::StatusEffect {
    catalog_status_effect(
        command,
        target_actor_id,
        lua.map(|l| l.catalogs().as_ref()),
        now_ms,
    )
}

/// [`command_status_effect`] from the catalogs alone (status-event paths
/// have no Lua engine handle).
fn catalog_status_effect(
    command: &BattleCommand,
    target_actor_id: u32,
    catalogs: Option<&crate::lua::Catalogs>,
    now_ms: u64,
) -> crate::status::StatusEffect {
    let template = catalogs.and_then(|c| {
        c.status_effects
            .read()
            .ok()
            .and_then(|m| m.get(&command.status_id).cloned())
    });
    let mut effect = match template {
        Some(t) => {
            let mut e = crate::status::StatusEffect::from_template(
                t.id,
                t.name,
                t.flags,
                t.overwrite,
                t.tick_ms,
                t.hidden,
                t.silent_on_gain,
                t.silent_on_loss,
                t.status_gain_text_id,
                t.status_loss_text_id,
            );
            e.owner_actor_id = target_actor_id;
            e.last_tick_ms = now_ms;
            e
        }
        None => crate::status::StatusEffect::new(
            target_actor_id,
            command.status_id,
            0.0,
            0,
            0,
            1,
            now_ms,
        ),
    };
    effect.duration = command.status_duration;
    effect.magnitude = command.status_magnitude;
    effect.tier = command.status_tier.max(1);
    effect
}

/// Fists of Fire, Earth and Wind.
const PUGILIST_FISTS: [u32; 3] = [223209, 223210, 223211];

/// The Lua script root, when scripts are loaded.
fn script_root(lua: Option<&Arc<crate::lua::LuaEngine>>) -> Option<std::path::PathBuf> {
    lua.and_then(|l| l.catalogs().script_root.read().ok().map(|r| r.clone()))
        .filter(|r| !r.as_os_str().is_empty())
}

/// `owner.statusEffects.ReplaceEffect` from a combat hook (Power Surge
/// stepping up a tier): the new effect comes from the status catalog.
fn replace_status_from_hook(
    c: &mut crate::actor::Character,
    old_id: u32,
    rep: crate::status::script::HookReplace,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    now_ms: u64,
    outbox: &mut crate::status::StatusOutbox,
) {
    let mut cmd = BattleCommand::new(0, "");
    cmd.status_id = rep.status_id;
    cmd.status_duration = rep.duration;
    cmd.status_magnitude = rep.magnitude;
    cmd.status_tier = rep.tier;
    let effect = command_status_effect(&cmd, c.base.actor_id, lua, now_ms);
    c.status_effects
        .replace_effect(old_id, effect, now_ms, outbox);
}

const STATUS_BLISSFUL_MIND: u32 = 223228;
const STATUS_BERSERK2: u32 = 223207;
/// Rampage (WAR): its stacks of Parry and attack speed live with the effect.
const STATUS_RAMPAGE2: u32 = 223208;
const STATUS_FISTS_OF_WIND: u32 = 223211;
const STATUS_SPINNING_HEEL: u32 = 223245;
/// Each auto-attack hit's share under Spinning Heel: fists 2 -> 3 hits at
/// 0.8 each make the swing 1.2x. 0.8 is ours (unsourced).
const SPINNING_HEEL_HIT_SHARE: f64 = 0.8;
/// Hundred Fists and Spinning Heel: "Cannot be used simultaneously"
/// (client text): using one ends the other.
const MONK_STANCES: [u32; 2] = [223244, STATUS_SPINNING_HEEL];
/// Fists of Wind's "bonus to ... weaponskill recast times" (client text):
/// the share of the recast left. 0.9 is ours (unsourced).
const FISTS_OF_WIND_RECAST: f64 = 0.9;

/// The command's recast in seconds for a caster holding `held`.
fn recast_seconds(command: &BattleCommand, held: &[u32]) -> u32 {
    let s = command.max_recast_time_seconds;
    if command.command_type == CommandType::WEAPON_SKILL && held.contains(&STATUS_FISTS_OF_WIND) {
        (f64::from(s) * FISTS_OF_WIND_RECAST).round() as u32
    } else {
        s
    }
}
/// Gallant Gauntlets (PLD AF hands).
const GALLANT_GAUNTLETS: u32 = 8_071_401;
/// The dragoon's Jump (27266) and Elusive Jump (27267), and how long
/// each keeps them out of reach of physical attacks.
const DRAGOON_JUMPS: [(u16, u64); 2] = [(27266, JUMP_AIR_MS), (27267, ELUSIVE_JUMP_AIR_MS)];
/// Jump, timed in the 1.23b client (three presses): the dragoon leaves
/// the ground 0.9-1.4 s after the press and is back down at 2.15-2.33 s,
/// so 2.1 s never outlasts the landing.
const JUMP_AIR_MS: u64 = 2100;
/// Elusive Jump: the client shows its effect from about 1.4 to 2.6 s but
/// no leap of its own, so the server moves the dragoon back (#958) and the
/// air time is that slide (1.5 s, ours: unsourced).
const ELUSIVE_JUMP_AIR_MS: u64 = 1500;
const ELUSIVE_JUMP_ID: u16 = 27267;
/// How far Elusive Jump goes back. The client only says "far behind you"
/// (JP: 自身の後方に大きくバックジャンプ, a big back-jump), so 10 yalms is
/// ours (unsourced).
pub(crate) const ELUSIVE_JUMP_YALMS: f32 = 10.0;

/// The dragoon job (actor::job::JOBS: lancer -> dragoon).
pub(crate) const DRAGOON_JOB: u16 = 19;

/// Elusive Jump needs the zone's terrain to find the landing spot, and the
/// terrain loads on first use, which made the first jump in a zone stay put
/// (#964). So a dragoon's zone starts loading when they zone in or become a
/// dragoon: only for dragoons, so no one else pays for it. `preload` does
/// nothing where the zone is loaded or has no terrain (towns).
pub(crate) async fn preload_jump_terrain(
    handle: &crate::runtime::ActorHandle,
    world: &WorldManager,
) {
    if handle.character.read().await.chara.current_job != DRAGOON_JOB {
        return;
    }
    if let Some(zone) = world.zone(handle.zone_id).await {
        crate::terrain::preload(&zone.read().await.core.zone_name);
    }
}

/// A physical attack on a dragoon in the air misses: the normal miss
/// roll, with no chance to hit.
fn miss_while_airborne(defender: &crate::actor::Character, result: &mut CommandResult) {
    if result.action_type == ActionType::Physical
        && crate::runtime::clock::server_now_ms() < defender.jump_air_until_ms
    {
        result.hit_rate = 0.0;
    }
}

/// The Black Mage's Freeze, Flare and Burst (monster moves 23513, 23510
/// and 23522 share the names).
const FREEZE_ID: u16 = 27319;
const FLARE_ID: u16 = 27318;
const BURST_ID: u16 = 27316;
/// Freeze's enmity off the caster on the foe it hits (pmeteor
/// `freeze.lua`: `UpdateHate(caster, -720)`).
const FREEZE_ENMITY_SHED: u32 = 720;
/// Flare's damage at the edge of its area, as a share of what a foe
/// beside the caster takes (ours, unsourced).
const FLARE_EDGE_SHARE: f64 = 0.5;
/// Burst's combo damage at 0 HP, as a multiple (ours, unsourced): x1 at
/// full HP, rising evenly to this.
const BURST_LOW_HP_MULT: f64 = 1.5;

fn flare_proximity_scale(distance: f64, radius: f64) -> f64 {
    if radius <= 0.0 {
        return 1.0;
    }
    1.0 - (1.0 - FLARE_EDGE_SHARE) * (distance / radius).clamp(0.0, 1.0)
}

fn burst_combo_scale(hp_share: f64) -> f64 {
    1.0 + (BURST_LOW_HP_MULT - 1.0) * (1.0 - hp_share.clamp(0.0, 1.0))
}

/// War Drum's enmity on top of its damage (pmeteor `war_drum.lua`).
const WAR_DRUM_EXTRA_ENMITY: i32 = 400;
/// "You recover [amount] HP." (pmeteor `holy_succor.lua`).
const HOLY_SUCCOR_RECOVER_TEXT: u16 = 33012;
/// The Combo status (pmeteor `StatusEffectId.Combo`): up for 13 s while a
/// combo can continue.
pub(crate) const STATUS_COMBO: u32 = 223205;

/// Defender statuses that change how a hit lands or looks: Aegis Boon
/// blocks it whole, Protect / Shell / Stoneskin add their shimmer.
const PROTECT_IDS: [u32; 2] = [223129, 223239];
const SHELL_IDS: [u32; 1] = [223130];
const STONESKIN_IDS: [u32; 1] = [223133];

fn has_any(c: &crate::actor::Character, ids: &[u32]) -> bool {
    ids.iter().any(|id| c.status_effects.has(*id))
}

/// The hidden proc statuses, by `procRequirement - 1` (Miss, Evade, Parry,
/// Block) — the index of `charaWork.battleTemp.timingCommandFlag` too.
pub(crate) const PROC_STATUSES: [u32; 4] = [
    crate::status::ids::STATUS_MISS_PROC,
    crate::status::ids::STATUS_EVADE_PROC,
    crate::status::ids::STATUS_PARRY_PROC,
    crate::status::ids::STATUS_BLOCK_PROC,
];
/// How long an evade, parry, block or miss keeps its weaponskill open
/// (pmeteor `SetProc`: 5 s).
const PROC_SECONDS: u32 = 5;

/// The procs a physical swing's outcome hands out (pmeteor `OnEvade` /
/// `OnParry` / `OnBlock` / `OnMiss` → `SetProc`): a miss opens the
/// attacker's Feint and the defender's Haymaker, a parry Fracture, a block
/// Phalanx. `(actor, proc index)`.
fn procs_for(
    hit: crate::battle::effects::HitType,
    attacker: u32,
    defender: u32,
) -> Vec<(u32, usize)> {
    use crate::battle::effects::HitType as H;
    match hit {
        H::Miss | H::Evade => vec![(attacker, 0), (defender, 1)],
        H::Parry => vec![(defender, 2)],
        H::Block => vec![(defender, 3)],
        _ => Vec::new(),
    }
}

/// Open the procs on the players among them for [`PROC_SECONDS`].
async fn set_procs(
    procs: &[(u32, usize)],
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    db: Option<&Arc<crate::database::Database>>,
) {
    for &(actor_id, idx) in procs {
        let Some(h) = registry.get(actor_id).await else {
            continue;
        };
        if !h.is_player() {
            continue;
        }
        let now_ms = (common::utils::unix_timestamp() as u64).saturating_mul(1000);
        let mut outbox = crate::status::StatusOutbox::new();
        {
            let mut c = h.character.write().await;
            if !c.is_alive() {
                continue;
            }
            let mut cmd = BattleCommand::new(0, "");
            cmd.status_id = PROC_STATUSES[idx];
            cmd.status_duration = PROC_SECONDS;
            let mut effect = command_status_effect(&cmd, actor_id, lua, now_ms);
            effect.overwrite = crate::status::StatusEffectOverwrite::Always;
            effect.silent_on_gain = true;
            effect.silent_on_loss = true;
            c.status_effects
                .add_status_effect(effect, actor_id, now_ms, 0, &mut outbox);
        }
        flush_wake_outbox(outbox, registry, world, lua, db).await;
        send_timing_flags(actor_id, registry, world).await;
    }
}

/// Test hook: open the proc a `procRequirement` (1-4) asks for.
#[cfg(test)]
pub(crate) async fn test_open_proc(
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    db: Option<&Arc<crate::database::Database>>,
    actor_id: u32,
    requirement: u8,
) {
    if let Some(i) = usize::from(requirement).checked_sub(1) {
        Box::pin(set_procs(&[(actor_id, i)], registry, world, lua, db)).await;
    }
}

/// Whether the player holds the proc a `procRequirement` (1 Miss, 2 Evade,
/// 3 Parry, 4 Block) asks for. No requirement is always met.
pub(crate) fn has_proc(c: &crate::actor::Character, requirement: u8) -> bool {
    match requirement {
        0 => true,
        r => PROC_STATUSES
            .get(usize::from(r) - 1)
            .is_some_and(|s| c.status_effects.has(*s)),
    }
}

/// Use up the proc a weaponskill needed (one Haymaker per evade).
pub(crate) async fn spend_proc(
    actor_id: u32,
    requirement: u8,
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    db: Option<&Arc<crate::database::Database>>,
) {
    let Some(&status) = usize::from(requirement)
        .checked_sub(1)
        .and_then(|i| PROC_STATUSES.get(i))
    else {
        return;
    };
    let Some(h) = registry.get(actor_id).await else {
        return;
    };
    let mut outbox = crate::status::StatusOutbox::new();
    {
        let mut c = h.character.write().await;
        if c.status_effects.has(status) {
            c.status_effects.remove_status_effect(
                status,
                crate::status::DEFAULT_LOSS_TEXT_ID,
                false,
                &mut outbox,
            );
        }
    }
    flush_wake_outbox(outbox, registry, world, lua, db).await;
    send_timing_flags(actor_id, registry, world).await;
}

/// pmeteor `SetProc`'s `charaWork/timingCommand` property: which proc
/// weaponskills the client lights up on the hotbar.
async fn send_timing_flags(actor_id: u32, registry: &ActorRegistry, world: &WorldManager) {
    let Some(h) = registry.get(actor_id).await else {
        return;
    };
    if !h.is_player() {
        return;
    }
    let flags = {
        let c = h.character.read().await;
        PROC_STATUSES.map(|s| c.status_effects.has(s))
    };
    let mut b = tx::actor::ActorPropertyPacketBuilder::new(actor_id, "charaWork/timingCommand");
    for (i, on) in flags.iter().enumerate() {
        b.add_byte(
            &format!("charaWork.battleTemp.timingCommandFlag[{i}]"),
            u8::from(*on),
        );
    }
    for sub in b.done() {
        send_to_self_if_player(registry, world, actor_id, sub.to_bytes()).await;
    }
}
const COMBO_SECONDS: u32 = 13;
/// Heavy Shot and Piercing Arrow open a combo only from at least this
/// far (both descriptions: "at least 8 yalms ... for use in a combo";
/// 1.20 patch notes, JP wiki "コンボ成立射程：8m以上").
const ARCHER_COMBO_MIN_YALMS: f32 = 8.0;
const ARCHER_RANGED_OPENERS: [&str; 2] = ["heavy_shot", "piercing_arrow"];

/// How far each knockback level pushes (ours, no 1.0 source: STUCK.md
/// 2026-11-06). Level 1 = 2 yalms, 3 = 6.
pub(crate) const KNOCKBACK_YALMS_PER_LEVEL: f32 = 2.0;
/// The push walks the path in steps this long and stops where the
/// ground drops or rises too much (a wall or a cliff).
const KNOCKBACK_STEP_YALMS: f32 = 0.5;
/// Most a step may climb, and drop, onto the next floor.
const KNOCKBACK_MAX_CLIMB: f32 = 0.75;
const KNOCKBACK_MAX_DROP: f32 = 2.0;
/// A second floor this little above a step's floor means the step is inside
/// something solid (a ledge, a rim, a raised edge such as Rivenroad's, #720),
/// not under open sky. Ceilings face down and aren't floors, so they never
/// count.
const KNOCKBACK_HEADROOM: f32 = 2.5;
/// The in-zone quick move a player's client accepts (the GM warp's
/// SetActorPosition: spawn type 0x11, embedded id 0xC0000000).
const KNOCKBACK_SPAWN_TYPE: u16 = 0x11;
const KNOCKBACK_EMBEDDED_ID: i32 = 0xC000_0000_u32 as i32;
/// The 0x00CF move state others see a knockback with (2 = running).
const KNOCKBACK_MOVE_STATE: u16 = 2;

/// Where a knockback of `level` from `from` leaves an actor at `at`:
/// straight away from the attacker (along `facing` if they stand on the
/// same spot), walked in short steps over `ground` (the floor under a
/// point nearest a height, `None` off the mesh, `Err` when unknown), and
/// stopped at the last step a wall or cliff doesn't block. Unknown terrain
/// leaves the actor where it is.
pub(crate) fn knockback_destination(
    from: common::Vector3,
    at: common::Vector3,
    facing: f32,
    level: u8,
    mut ground: impl FnMut(f32, f32, f32) -> Result<Option<f32>, ()>,
) -> common::Vector3 {
    let (mut dx, mut dz) = (at.x - from.x, at.z - from.z);
    let len = (dx * dx + dz * dz).sqrt();
    if len < 0.01 {
        // 1.0 rotation: 0 faces +z, π/2 faces +x (`look_at_rotation`).
        (dx, dz) = (facing.sin(), facing.cos());
    } else {
        (dx, dz) = (dx / len, dz / len);
    }
    let distance = KNOCKBACK_YALMS_PER_LEVEL * f32::from(level.max(1));
    ground_path(at, (dx, dz), distance, &mut ground, |_, _| false)
}

/// Walk `distance` yalms from `at` along the unit ground direction `dir` in
/// short steps over `ground` (the floor under a point nearest a height,
/// `None` off the mesh, `Err` when unknown) and return the last step that
/// no wall, cliff, mesh edge or `blocked` point (x, z) stops. Unknown terrain
/// leaves the actor where it is.
pub(crate) fn ground_path(
    at: common::Vector3,
    dir: (f32, f32),
    distance: f32,
    mut ground: impl FnMut(f32, f32, f32) -> Result<Option<f32>, ()>,
    mut blocked: impl FnMut(f32, f32) -> bool,
) -> common::Vector3 {
    let (dx, dz) = dir;
    let steps = (distance / KNOCKBACK_STEP_YALMS).ceil() as u32;
    let mut pos = at;
    for k in 1..=steps {
        let d = (KNOCKBACK_STEP_YALMS * k as f32).min(distance);
        let (x, z) = (at.x + dx * d, at.z + dz * d);
        if blocked(x, z) {
            break;
        }
        match ground(x, z, pos.y) {
            // No terrain for this zone (no 1.23b install, or a zone the
            // terrain doesn't cover): a blind push can end inside a wall or
            // past an edge and under the floor (#720), so don't move.
            Err(()) => return at,
            Ok(Some(y)) if y - pos.y <= KNOCKBACK_MAX_CLIMB && pos.y - y <= KNOCKBACK_MAX_DROP => {
                pos = common::Vector3::new(x, y, z);
            }
            // A wall, a cliff or the edge of the mesh: stop here.
            _ => break,
        }
    }
    pos
}

/// The floor a knockback step lands on among `floors` (low to high): the one
/// nearest `near`, or None (stop) when there is none or another floor sits
/// within [`KNOCKBACK_HEADROOM`] above it.
pub(crate) fn knockback_floor(floors: &[f32], near: f32) -> Option<f32> {
    let y = floors
        .iter()
        .copied()
        .min_by(|a, b| (a - near).abs().total_cmp(&(b - near).abs()))?;
    let buried = floors
        .iter()
        .any(|&f| f - y > KNOCKBACK_MAX_CLIMB && f - y <= KNOCKBACK_HEADROOM);
    (!buried).then_some(y)
}

/// Push `target_id` away from `attacker_id` (a landed knockback hit).
async fn apply_knockback(
    attacker_id: u32,
    target_id: u32,
    level: u8,
    registry: &ActorRegistry,
    world: &WorldManager,
    zone: &Arc<RwLock<Zone>>,
) {
    let (Some(a), Some(t)) = (
        registry.get(attacker_id).await,
        registry.get(target_id).await,
    ) else {
        return;
    };
    let (from, facing) = {
        let c = a.character.read().await;
        (c.base.position(), c.base.rotation)
    };
    let (at, rotation, alive) = {
        let c = t.character.read().await;
        (c.base.position(), c.base.rotation, c.is_alive())
    };
    if !alive {
        return;
    }
    let zone_name = zone.read().await.core.zone_name.clone();
    let to =
        knockback_destination(
            from,
            at,
            facing,
            level,
            |x, z, near| match crate::terrain::floors(&zone_name, x, z) {
                crate::terrain::Floors::Known(f) => Ok(knockback_floor(&f, near)),
                crate::terrain::Floors::Unknown => Err(()),
            },
        );
    if (to.x - at.x).abs() < 1e-3 && (to.z - at.z).abs() < 1e-3 {
        return;
    }
    let (dx, dz) = (to.x - at.x, to.z - at.z);
    let distance = (dx * dx + dz * dz).sqrt();
    let (dir_x, dir_z) = if distance > 1e-4 {
        (dx / distance, dz / distance)
    } else {
        (0.0, 0.0)
    };
    // Face the attacker: back along the push (rotation = atan2(dx, dz)
    // toward what you face, as `summon.rs` and `gm_spawn.rs` turn actors).
    let face = if distance > 1e-4 {
        (-dir_x).atan2(-dir_z)
    } else {
        rotation
    };
    let duration_ms = knockback_slide_ms(distance);
    tracing::debug!(
        target = target_id,
        level,
        from = ?at,
        to = ?to,
        duration_ms,
        "knockback"
    );
    slide_actor(&t, at, to, face, duration_ms, registry, world).await;
}

/// Move `t` from `at` to `to` (on the ground) over `duration_ms`, facing
/// `face`: a sped-up run for everyone around, the stored position, and for a
/// player the in-zone warp with the slide note (our clients slide on it, others
/// just land there).
async fn slide_actor(
    t: &crate::runtime::actor_registry::ActorHandle,
    at: common::Vector3,
    to: common::Vector3,
    face: f32,
    duration_ms: u16,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let target_id = t.actor_id;
    let (dx, dz) = (to.x - at.x, to.z - at.z);
    let distance = (dx * dx + dz * dz).sqrt();
    let (dir_x, dir_z) = if distance > 1e-4 {
        (dx / distance, dz / distance)
    } else {
        (0.0, 0.0)
    };
    // Everyone around: a quick run back to the spot, still facing the
    // attacker. The run speed goes up for the slide and back after it.
    let multiplier = knockback_speed_multiplier(distance, duration_ms);
    {
        let mut c = t.character.write().await;
        c.knockback_speed_until_ms =
            crate::runtime::clock::server_now_ms() + u64::from(duration_ms);
    }
    broadcast_to_neighbours(
        world,
        registry,
        target_id,
        tx::actor::build_set_actor_speed_scaled(target_id, multiplier).to_bytes(),
    )
    .await;
    // Stored position, zone grid and the 0x00CF move for everyone around.
    crate::runtime::quest_apply::apply_move_actor_to_position(
        target_id,
        to.x,
        to.y,
        to.z,
        face,
        KNOCKBACK_MOVE_STATE,
        registry,
        world,
    )
    .await;
    if t.is_player() {
        if let Some(mut session) = world.session(t.session_id).await {
            session.destination_x = to.x;
            session.destination_y = to.y;
            session.destination_z = to.z;
            session.destination_rot = face;
            world.upsert_session(session).await;
        }
        // The player's own client ignores 0x00CF for itself: it gets the
        // in-zone warp (a fade, for a client without our knockback hook)
        // with a note a patched client slides on instead.
        let note = tx::actor::KnockbackNote {
            dir_x,
            dir_z,
            distance,
            duration_ms,
            start: [at.x, at.y, at.z],
        };
        let pkt = tx::actor::build_knockback_warp(
            target_id,
            KNOCKBACK_EMBEDDED_ID,
            to.x,
            to.y,
            to.z,
            face,
            KNOCKBACK_SPAWN_TYPE,
            &note,
        );
        send_to_self_if_player(registry, world, target_id, pkt.to_bytes()).await;
    }
}

/// Where Elusive Jump lands a dragoon standing at `at` and facing `facing`:
/// [`ELUSIVE_JUMP_YALMS`] straight back, over `ground` like a knockback, and
/// never into `blocked` points (a zone line: seam box or push circle).
pub(crate) fn elusive_jump_destination(
    at: common::Vector3,
    facing: f32,
    ground: impl FnMut(f32, f32, f32) -> Result<Option<f32>, ()>,
    blocked: impl FnMut(f32, f32) -> bool,
) -> common::Vector3 {
    // 1.0 rotation: 0 faces +z, π/2 faces +x (`look_at_rotation`); back is
    // the opposite way.
    let back = (-facing.sin(), -facing.cos());
    ground_path(at, back, ELUSIVE_JUMP_YALMS, ground, blocked)
}

/// Elusive Jump's back-jump (#958): the dragoon lands
/// [`ELUSIVE_JUMP_YALMS`] behind where they face, still facing the same way,
/// over [`ELUSIVE_JUMP_AIR_MS`]. Bound (or dead), they stay put; the evasion
/// and enmity drop still apply (no 1.0 rule found either way; ours). It never
/// crosses into a seamless zone box or an armed push circle (zone exits) the
/// dragoon isn't already in, and with no terrain for the zone (dungeons,
/// interiors) it doesn't move.
async fn apply_back_jump(
    actor_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    zone: &Arc<RwLock<Zone>>,
) {
    let Some(t) = registry.get(actor_id).await else {
        return;
    };
    let (at, facing) = {
        let c = t.character.read().await;
        let bound = c.status_effects.has(crate::status::ids::STATUS_BIND)
            || c.status_effects.has(crate::status::ids::STATUS_BIND2);
        if !c.is_alive() || bound {
            return;
        }
        (c.base.position(), c.base.rotation)
    };
    let zone_id = t.zone_id;
    let (zone_name, region_id) = {
        let z = zone.read().await;
        (z.core.zone_name.clone(), u32::from(z.core.region_id))
    };
    // This zone's seam boxes (field zone lines): a box the dragoon already
    // stands in is theirs; landing in any other would change zones.
    let boxes: Vec<[f32; 4]> = world
        .seamless_boundaries_for(region_id)
        .await
        .iter()
        .filter(|b| b.zone_id_1 == zone_id || b.zone_id_2 == zone_id)
        .flat_map(|b| {
            [
                [b.zone1_x1, b.zone1_y1, b.zone1_x2, b.zone1_y2],
                [b.zone2_x1, b.zone2_y1, b.zone2_x2, b.zone2_y2],
                [b.merge_x1, b.merge_y1, b.merge_x2, b.merge_y2],
            ]
        })
        .collect();
    // Push circles that are on (zone exits such as the region borders,
    // armed quest triggers): the client fires one when its player lands in
    // it, so the jump stops short of any the dragoon isn't already in.
    let mut circles: Vec<(f32, f32, f32)> = Vec::new();
    for h in registry.actors_in_zone(zone_id).await {
        if h.kind != crate::runtime::actor_registry::ActorKindTag::Npc {
            continue;
        }
        let c = h.character.read().await;
        for pc in c
            .base
            .event_conditions
            .push_circle
            .iter()
            .filter(|pc| pc.is_enabled)
        {
            circles.push((c.base.position_x, c.base.position_z, pc.radius));
        }
    }
    let in_circle = |&(cx, cz, r): &(f32, f32, f32), x: f32, z: f32| {
        (x - cx).powi(2) + (z - cz).powi(2) <= r * r
    };
    let inside = |b: &[f32; 4], x: f32, z: f32| {
        crate::data::check_pos_in_bounds(x, z, b[0], b[1], b[2], b[3])
    };
    let to = elusive_jump_destination(
        at,
        facing,
        |x, z, near| match crate::terrain::floors(&zone_name, x, z) {
            crate::terrain::Floors::Known(f) => Ok(knockback_floor(&f, near)),
            crate::terrain::Floors::Unknown => Err(()),
        },
        |x, z| {
            boxes
                .iter()
                .any(|b| inside(b, x, z) && !inside(b, at.x, at.z))
                || circles
                    .iter()
                    .any(|c| in_circle(c, x, z) && !in_circle(c, at.x, at.z))
        },
    );
    if (to.x - at.x).abs() < 1e-3 && (to.z - at.z).abs() < 1e-3 {
        return;
    }
    tracing::debug!(actor = actor_id, from = ?at, to = ?to, "elusive jump");
    slide_actor(
        &t,
        at,
        to,
        facing,
        ELUSIVE_JUMP_AIR_MS as u16,
        registry,
        world,
    )
    .await;
}

/// How long a knockback slide of `distance` yalms takes: fast, a bit
/// longer for a longer push (2 yalms 0.33 s, 6 yalms 0.49 s).
pub(crate) fn knockback_slide_ms(distance: f32) -> u16 {
    (250.0 + 40.0 * distance.max(0.0)).min(500.0) as u16
}

/// The run-speed multiplier that covers `distance` in `duration_ms`
/// (never slower than the usual run).
pub(crate) fn knockback_speed_multiplier(distance: f32, duration_ms: u16) -> f32 {
    let speed = distance / (f32::from(duration_ms.max(1)) / 1000.0);
    (speed / tx::actor::SPEED_DEFAULT_RUN).max(1.0)
}

/// Weaponskill damage bonus per 1000 TP above its cost (ours: no 1.0 source;
/// STUCK.md 2026-11-06). 3000 TP on a 1000-TP weaponskill: ×1.10.
pub(crate) const WS_BONUS_PER_1000_TP_OVER_COST: f64 = 0.05;

/// The damage factor for `surplus` TP above a weaponskill's cost.
pub(crate) fn ws_tp_bonus(surplus: i32) -> f64 {
    1.0 + WS_BONUS_PER_1000_TP_OVER_COST * f64::from(surplus.max(0)) / 1000.0
}
/// pmeteor `SetCombos`: `playerWork.comboCostBonusRate = 1`, so a link
/// that continues a combo costs no MP or TP.
const COMBO_COST_BONUS_RATE: f32 = 1.0;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct ComboUse {
    /// The command starts or continues a combo: its hit carries the step.
    is_combo: bool,
    /// It is the next link of the player's combo (free, runs `onCombo`).
    continues: bool,
    run_on_combo: bool,
}

/// What a command does to a combo (pmeteor `WeaponSkillState` and
/// `MagicState`): it has to be the player's class's or job's. A
/// weaponskill runs `onCombo` only as a continuing link; a spell runs it
/// when it starts a combo too.
fn combo_use(command: &BattleCommand, class: u8, job: u8, continues: bool) -> ComboUse {
    let ws = command.command_type == CommandType::WEAPON_SKILL;
    let spell = command.command_type == CommandType::SPELL;
    if !(ws || spell) || command.job == 0 || (command.job != class && command.job != job) {
        return ComboUse::default();
    }
    let starts = command.combo_step == 1;
    ComboUse {
        is_combo: starts || continues,
        continues,
        run_on_combo: continues || (spell && starts),
    }
}

fn character_combo(c: &crate::actor::Character, command: &BattleCommand) -> ComboUse {
    let class = c.chara.class.max(0) as u8;
    let job = if c.chara.current_job != 0 {
        c.chara.current_job as u8
    } else {
        class
    };
    let id = i32::from(command.id);
    let continues = c.combo_next.contains(&id) && c.status_effects.has(STATUS_COMBO);
    combo_use(command, class, job, continues)
}

async fn player_combo(
    h: &crate::runtime::actor_registry::ActorHandle,
    command: &BattleCommand,
) -> ComboUse {
    if !h.is_player() {
        return ComboUse::default();
    }
    character_combo(&*h.character.read().await, command)
}

/// A spell that starts or continues a combo casts for as long as its
/// `onCombo` says (Fira and Firaga halve the cast). Called when the cast
/// starts; the rest of `onCombo` applies when it lands.
pub(crate) fn apply_combo_cast_time(
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    c: &mut BattleCommand,
    caster: &crate::actor::Character,
) {
    let Some(root) = script_root(lua) else {
        return;
    };
    if c.command_type != CommandType::SPELL || !character_combo(caster, c).run_on_combo {
        return;
    }
    let mut probe = c.clone();
    let view = crate::status::script::OwnerView {
        mods: caster.chara.mods.clone(),
        level: caster.chara.level,
        max_hp: i32::from(caster.chara.max_hp),
        max_mp: 0,
        status_ids: caster.status_effects.iter().map(|e| e.id).collect(),
        traits: caster.traits.clone(),
        equipped: caster.equipped_by_slot.clone(),
    };
    apply_skill_hook(&root, "onCombo", &mut probe, &view);
    c.cast_time_ms = probe.cast_time_ms;
}

/// Put what the command's `onCombo` / `onPositional` changed on the
/// command. Power comes from `magicPotency` / `damageMultiplier` here, so
/// a script's `basePotency` change scales those.
/// Swiftsong, Ballad of Magi, Paeon of War, Minuet of Rigor: a bard's
/// songs on one target replace each other (pmeteor's song scripts take
/// the caster's old song off the target before the new one lands).
const BARD_SONGS: [u32; 4] = [223224, 223254, 223255, 223256];
/// Battle Voice's song-doubling marker on the bard, and how long it lasts.
const STATUS_BATTLE_VOICE: u32 = 223253;
const BATTLE_VOICE_SONG_SECONDS: u32 = 30;

/// Take `bard`'s other songs off `target` before `song` lands. Another
/// bard's songs stay.
#[allow(clippy::too_many_arguments)]
async fn drop_other_songs(
    bard: u32,
    target: u32,
    song: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
) {
    let Some(h) = registry.get(target).await else {
        return;
    };
    let mut outbox = crate::status::StatusOutbox::new();
    {
        let mut c = h.character.write().await;
        let old: Vec<u32> = c
            .status_effects
            .iter()
            .filter(|e| e.id != song && BARD_SONGS.contains(&e.id) && e.source_actor_id == bard)
            .map(|e| e.id)
            .collect();
        for id in old {
            c.status_effects.remove_status_effect(
                id,
                crate::status::DEFAULT_LOSS_TEXT_ID,
                true,
                &mut outbox,
            );
        }
    }
    if let Some(l) = lua {
        for e in outbox.drain() {
            dispatch_status_event(&e, registry, world, db, l.catalogs()).await;
        }
    }
}

/// A script's `aoeType` number as the command's AoE shape.
fn aoe_from(n: f64) -> crate::battle::target_find::TargetFindAOEType {
    use crate::battle::target_find::TargetFindAOEType;
    match n as u8 {
        1 => TargetFindAOEType::Circle,
        2 => TargetFindAOEType::Cone,
        3 => TargetFindAOEType::Box,
        _ => TargetFindAOEType::None,
    }
}

fn apply_skill_hook(
    root: &std::path::Path,
    hook: &str,
    c: &mut BattleCommand,
    caster: &crate::status::script::OwnerView,
) {
    let start = crate::status::script::ComboSkill {
        base_potency: f64::from(c.base_potency.max(1)),
        cast_time_ms: f64::from(c.cast_time_ms),
        recast_time_ms: f64::from(c.recast_time_ms),
        aoe_type: c.aoe_type as u8 as f64,
        status_id: f64::from(c.status_id),
        status_chance: f64::from(c.status_chance),
        status_duration: f64::from(c.status_duration),
        status_magnitude: c.status_magnitude,
        num_hits: f64::from(c.num_hits),
        accuracy_modifier: f64::from(c.accuracy_modifier),
        bonus_crit_rate: f64::from(c.bonus_crit_rate),
        enmity_modifier: f64::from(c.enmity_modifier),
    };
    let set =
        match crate::status::script::run_command_skill_hook(root, &c.name, hook, caster, start) {
            Ok(Some(set)) => set,
            Ok(None) => return,
            Err(e) => {
                tracing::debug!(command = %c.name, hook, error = %e, "skill hook failed");
                return;
            }
        };
    let ratio = set.base_potency / start.base_potency;
    if (ratio - 1.0).abs() > 1e-9 {
        c.base_potency = (f64::from(c.base_potency) * ratio)
            .round()
            .clamp(0.0, 65535.0) as u16;
        c.magic_potency = (f64::from(c.magic_potency) * ratio)
            .round()
            .clamp(0.0, 65535.0) as u16;
        if c.action_type == ActionType::Physical {
            let m = if c.damage_multiplier > 0.0 {
                f64::from(c.damage_multiplier)
            } else {
                battle_utils::DEFAULT_PHYSICAL_SKILL_MULTIPLIER
            };
            c.damage_multiplier = (m * ratio) as f32;
        }
    }
    c.cast_time_ms = set.cast_time_ms.max(0.0) as u32;
    let recast = set.recast_time_ms.max(0.0) as u32;
    if recast != c.recast_time_ms {
        c.recast_time_ms = recast;
        c.max_recast_time_seconds = recast.div_ceil(1000);
    }
    c.aoe_type = aoe_from(set.aoe_type);
    c.status_id = set.status_id.max(0.0) as u32;
    c.status_chance = set.status_chance as f32;
    c.status_duration = set.status_duration.max(0.0) as u32;
    c.status_magnitude = set.status_magnitude;
    c.num_hits = set.num_hits.clamp(0.0, 255.0) as u8;
    c.accuracy_modifier = set.accuracy_modifier as f32;
    c.bonus_crit_rate = set.bonus_crit_rate as f32;
    c.enmity_modifier = set.enmity_modifier as f32;
    tracing::debug!(command = %c.name, hook, ?set, "skill hook applied");
}

/// Which side of `target` an attacker at `attacker` stands on (pmeteor
/// `ConvertHitDirToPosition`): front, rear, or flank for either side.
async fn side_of_target(
    registry: &ActorRegistry,
    target: u32,
    attacker: common::Vector3,
) -> Option<crate::battle::command::BattleCommandPositionBonus> {
    use crate::battle::command::BattleCommandPositionBonus as P;
    let h = registry.get(target).await?;
    let c = h.character.read().await;
    let dir = crate::status::hooks::hit_direction(
        common::Vector3::new(c.base.position_x, c.base.position_y, c.base.position_z),
        c.base.rotation,
        attacker,
    );
    tracing::debug!(
        target_x = c.base.position_x,
        target_z = c.base.position_z,
        target_rot = c.base.rotation,
        attacker_x = attacker.x,
        attacker_z = attacker.z,
        dir,
        "battle: positional side",
    );
    Some(match dir {
        1 => P::Front,
        4 => P::Rear,
        _ => P::Flank,
    })
}

/// pmeteor `Player.SetCombos`: the commands that continue the combo, the
/// Combo status while one can (13 s), and `playerWork/combo` for the
/// client's hotbar. `[0, 0]` ends it.
pub(crate) async fn set_combos(
    actor_id: u32,
    next: [i32; 2],
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    db: Option<&Arc<crate::database::Database>>,
) {
    let Some(h) = registry.get(actor_id).await else {
        return;
    };
    let now_ms = (common::utils::unix_timestamp() as u64).saturating_mul(1000);
    let mut outbox = crate::status::StatusOutbox::new();
    let changed = {
        let mut c = h.character.write().await;
        let was = c.combo_next;
        c.combo_next = next;
        if next[0] != 0 {
            let mut cmd = BattleCommand::new(0, "");
            cmd.status_id = STATUS_COMBO;
            cmd.status_duration = COMBO_SECONDS;
            let mut effect = command_status_effect(&cmd, actor_id, lua, now_ms);
            effect.overwrite = crate::status::StatusEffectOverwrite::Always;
            effect.silent_on_gain = true;
            c.status_effects
                .add_status_effect(effect, actor_id, now_ms, 0, &mut outbox);
        } else if c.status_effects.has(STATUS_COMBO) {
            c.status_effects.remove_status_effect(
                STATUS_COMBO,
                crate::status::DEFAULT_LOSS_TEXT_ID,
                false,
                &mut outbox,
            );
        }
        was != next
    };
    flush_wake_outbox(outbox, registry, world, lua, db).await;
    if changed || next[0] != 0 {
        send_combo_property(actor_id, next, registry, world).await;
    }
}

async fn send_combo_property(
    actor_id: u32,
    next: [i32; 2],
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let mut b = tx::actor::ActorPropertyPacketBuilder::new(actor_id, "playerWork/combo");
    b.add_float(
        "playerWork.comboCostBonusRate",
        if next[0] != 0 {
            COMBO_COST_BONUS_RATE
        } else {
            0.0
        },
    );
    b.add_int("playerWork.comboNextCommandId[0]", next[0].max(0) as u32);
    b.add_int("playerWork.comboNextCommandId[1]", next[1].max(0) as u32);
    for sub in b.done() {
        send_to_self_if_player(registry, world, actor_id, sub.to_bytes()).await;
    }
}
const STATUS_COVERED: u32 = 223173;
/// Covered only redirects while its paladin stands this close (pmeteor
/// `covered.lua`), and only melee: attacks from farther out are ranged.
const COVER_RANGE_YALMS: f32 = 8.0;

/// The paladin covering `defender` (pmeteor `covered.lua` onPreAction,
/// which only reassigned a local there): the Covered effect's source,
/// still in `defender`'s party ("against target party member", client
/// text; Cover's main target is party only), alive, in the same zone and
/// within [`COVER_RANGE_YALMS`].
async fn covering_actor(
    registry: &ActorRegistry,
    defender: &crate::runtime::actor_registry::ActorHandle,
) -> Option<(u32, crate::runtime::actor_registry::ActorHandle)> {
    let (source, zone, pos) = {
        let d = defender.character.read().await;
        let e = d.status_effects.get(STATUS_COVERED)?;
        (
            e.source_actor_id,
            d.base.zone_id,
            common::Vector3::new(d.base.position_x, d.base.position_y, d.base.position_z),
        )
    };
    if source == 0
        || source == defender.actor_id
        || !crate::parties::members_of(defender.actor_id).contains(&source)
    {
        return None;
    }
    let h = registry.get(source).await?;
    let near = {
        let c = h.character.read().await;
        c.is_alive()
            && c.base.zone_id == zone
            && common::utils::distance(
                pos,
                common::Vector3::new(c.base.position_x, c.base.position_y, c.base.position_z),
            ) <= COVER_RANGE_YALMS
    };
    near.then_some((source, h))
}

/// Hand out the party statuses the hooks asked for
/// (`AddPartyStatusEffect`): every living party member of the owner, in
/// the owner's zone and within range of them, the owner included.
async fn apply_party_statuses(
    list: Vec<crate::status::script::HookPartyStatus>,
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    db: Option<&Arc<crate::database::Database>>,
) {
    let Some(db) = db else {
        return;
    };
    let now_ms = (common::utils::unix_timestamp() as u64).saturating_mul(1000);
    for p in list {
        let Some(owner) = registry.get(p.owner).await else {
            continue;
        };
        let (zone, pos) = {
            let c = owner.character.read().await;
            (
                c.base.zone_id,
                common::Vector3::new(c.base.position_x, c.base.position_y, c.base.position_z),
            )
        };
        for member in crate::parties::members_of(p.owner) {
            let Some(h) = registry.get(member).await else {
                continue;
            };
            let near = {
                let c = h.character.read().await;
                c.is_alive()
                    && c.base.zone_id == zone
                    && common::utils::distance(
                        pos,
                        common::Vector3::new(
                            c.base.position_x,
                            c.base.position_y,
                            c.base.position_z,
                        ),
                    ) <= p.range
            };
            if !near {
                continue;
            }
            let mut cmd = BattleCommand::new(0, "");
            cmd.status_id = p.status_id;
            cmd.status_duration = p.duration;
            cmd.status_magnitude = p.magnitude;
            cmd.status_tier = p.tier;
            let effect = command_status_effect(&cmd, member, lua, now_ms);
            let gain_text = effect.status_gain_text_id;
            crate::runtime::quest_apply::install_status_effect(
                p.owner, member, effect, gain_text, registry, db, world, lua,
            )
            .await;
        }
    }
}
const STATUS_FULLY_BLISSFUL_MIND: u32 = 223242;

/// Combat-hook work for the attacker, held until no defender is locked.
#[derive(Default)]
struct AttackerHookQueue {
    owner: Vec<crate::status::hooks::EffectResult>,
    other: Vec<crate::status::script::HookActorChange>,
    /// Statuses for a party (Divine Veil's Divine Regen), handed out by
    /// [`apply_party_statuses`] once no actor is locked.
    party_status: Vec<crate::status::script::HookPartyStatus>,
}

impl AttackerHookQueue {
    /// The attacker's own effects ran: their share for the attacker
    /// waits, the defender's lands now.
    fn attacker_ran(
        &mut self,
        run: crate::status::hooks::HookRun,
        d: &mut crate::actor::Character,
        rows: &mut Vec<crate::status::script::HookRow>,
        outbox: &mut crate::status::StatusOutbox,
    ) {
        crate::status::hooks::apply_other(d, &run.other, outbox);
        self.party_status
            .extend(crate::status::hooks::party_statuses(&run));
        self.owner.extend(run.owner);
        rows.extend(run.rows);
    }

    /// The defender's effects ran: their share for the defender lands
    /// now, the attacker's waits.
    fn defender_ran(
        &mut self,
        run: crate::status::hooks::HookRun,
        d: &mut crate::actor::Character,
        rows: &mut Vec<crate::status::script::HookRow>,
        lua: Option<&Arc<crate::lua::LuaEngine>>,
        now_ms: u64,
        outbox: &mut crate::status::StatusOutbox,
    ) {
        self.party_status
            .extend(crate::status::hooks::party_statuses(&run));
        for r in &run.owner {
            if let Some((old, rep)) = crate::status::hooks::apply_owner(d, r, outbox) {
                replace_status_from_hook(d, old, rep, lua, now_ms, outbox);
            }
        }
        if !run.other.is_empty() {
            self.other.push(run.other);
        }
        rows.extend(run.rows);
    }

    fn is_empty(&self) -> bool {
        self.owner.is_empty() && self.other.is_empty()
    }

    /// Apply what waited. True when the attacker's HP, MP or TP moved.
    fn apply(
        self,
        a: &mut crate::actor::Character,
        lua: Option<&Arc<crate::lua::LuaEngine>>,
        now_ms: u64,
        outbox: &mut crate::status::StatusOutbox,
    ) -> bool {
        let mut pools = false;
        for r in &self.owner {
            pools |= r.owner.hp != 0 || r.owner.mp != 0 || r.owner.tp != 0;
            if let Some((old, rep)) = crate::status::hooks::apply_owner(a, r, outbox) {
                replace_status_from_hook(a, old, rep, lua, now_ms, outbox);
            }
        }
        for o in &self.other {
            pools |= o.hp != 0 || o.mp != 0 || o.tp != 0;
            crate::status::hooks::apply_other(a, o, outbox);
        }
        pools
    }
}

/// Run the after-the-roll hooks of one attacker → defender exchange
/// (pmeteor `BattleUtils.HandleHitType` / `Character.OnDamageTaken`):
/// onHit / onCrit / onMiss on the attacker's effects, onBlock / onParry /
/// onEvade / onDamageTaken on the defender's. `amount` is the damage about
/// to be taken; returns it and the enmity after the hooks (Dread Spike
/// soaks the hit, Sentinel adds enmity).
#[allow(clippy::too_many_arguments)]
fn run_after_roll_hooks(
    root: &std::path::Path,
    attacker: &crate::status::hooks::HookSide,
    d: &mut crate::actor::Character,
    skill: crate::status::script::HookSkill,
    result: &CommandResult,
    amount: u16,
    enmity: u16,
    direction: u8,
    queue: &mut AttackerHookQueue,
    rows: &mut Vec<crate::status::script::HookRow>,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    now_ms: u64,
    outbox: &mut crate::status::StatusOutbox,
) -> (u16, u16) {
    use crate::battle::effects::HitType;
    use crate::status::StatusEffectFlags as F;
    use crate::status::hooks::{HookSide, run};
    let defender = HookSide::of(d);
    let wanted = F::ACTIVATE_ON_HIT | F::ACTIVATE_ON_CRIT | F::ACTIVATE_ON_MISS;
    let wanted_def = F::ACTIVATE_ON_BLOCK
        | F::ACTIVATE_ON_PARRY
        | F::ACTIVATE_ON_EVADE
        | F::ACTIVATE_ON_DAMAGE_TAKEN;
    if !attacker.has(wanted) && !defender.has(wanted_def) {
        return (amount, enmity);
    }
    let mut skill = skill;
    let mut action = crate::status::script::HookAction::from_result(result, direction);
    action.amount = f64::from(amount);
    action.enmity = f64::from(enmity);
    let mut action = Some(action);
    let other = Some(&defender.actor);
    let me = Some(&attacker.actor);
    let mut attacker_hook = |hook: &str,
                             flag,
                             skill: &mut _,
                             action: &mut _,
                             d: &mut _,
                             rows: &mut _,
                             outbox: &mut _| {
        let r = run(root, hook, flag, attacker, other, true, skill, action);
        queue.attacker_ran(r, d, rows, outbox);
    };
    if result.action_landed() {
        attacker_hook(
            "onHit",
            F::ACTIVATE_ON_HIT,
            &mut skill,
            &mut action,
            d,
            rows,
            outbox,
        );
        if result.hit_type == HitType::Crit {
            attacker_hook(
                "onCrit",
                F::ACTIVATE_ON_CRIT,
                &mut skill,
                &mut action,
                d,
                rows,
                outbox,
            );
        }
    } else {
        attacker_hook(
            "onMiss",
            F::ACTIVATE_ON_MISS,
            &mut skill,
            &mut action,
            d,
            rows,
            outbox,
        );
    }
    let mut defender_hook = |hook: &str,
                             flag,
                             skill: &mut _,
                             action: &mut _,
                             d: &mut _,
                             rows: &mut _,
                             outbox: &mut _| {
        let r = run(root, hook, flag, &defender, me, false, skill, action);
        queue.defender_ran(r, d, rows, lua, now_ms, outbox);
    };
    match result.hit_type {
        HitType::Block => defender_hook(
            "onBlock",
            F::ACTIVATE_ON_BLOCK,
            &mut skill,
            &mut action,
            d,
            rows,
            outbox,
        ),
        HitType::Parry => defender_hook(
            "onParry",
            F::ACTIVATE_ON_PARRY,
            &mut skill,
            &mut action,
            d,
            rows,
            outbox,
        ),
        HitType::Miss | HitType::Evade => defender_hook(
            "onEvade",
            F::ACTIVATE_ON_EVADE,
            &mut skill,
            &mut action,
            d,
            rows,
            outbox,
        ),
        _ => {}
    }
    if action.is_some_and(|a| a.amount > 0.0) {
        defender_hook(
            "onDamageTaken",
            F::ACTIVATE_ON_DAMAGE_TAKEN,
            &mut skill,
            &mut action,
            d,
            rows,
            outbox,
        );
    }
    let a = action.unwrap_or_default();
    (
        a.amount.floor().clamp(0.0, f64::from(u16::MAX)) as u16,
        a.enmity.floor().clamp(0.0, f64::from(u16::MAX)) as u16,
    )
}

/// Spirits Within's damage scale at `hpp` percent HP (see its use).
fn spirits_within_scale(hpp: f64) -> f64 {
    (hpp.clamp(0.0, 100.0) + 25.0) / 125.0
}

#[allow(clippy::too_many_arguments)]
async fn resolve_action(
    attacker_actor_id: u32,
    defender_actor_id: u32,
    command: &BattleCommand,
    registry: &ActorRegistry,
    world: &WorldManager,
    zone: &Arc<RwLock<Zone>>,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    db: Option<&Arc<crate::database::Database>>,
) {
    let Some(attacker_handle) = registry.get(attacker_actor_id).await else {
        return;
    };
    if registry.get(defender_actor_id).await.is_none() {
        return;
    }
    // Jump and Elusive Jump: "Evades physical attacks" (client text) while
    // the dragoon is in the air. By id: monster move 23493 is also "jump".
    if let Some(&(_, air_ms)) = DRAGOON_JUMPS.iter().find(|(id, _)| *id == command.id) {
        attacker_handle.character.write().await.jump_air_until_ms =
            crate::runtime::clock::server_now_ms() + air_ms;
    }

    let (
        atk_level,
        atk_max_hp,
        atk_mods,
        atk_status,
        atk_effects,
        atk_pos,
        atk_status_ids,
        atk_traits,
        atk_equipped,
    ) = {
        let a = attacker_handle.character.read().await;
        if !a.is_alive() {
            return;
        }
        (
            a.chara.level,
            a.chara.max_hp,
            a.chara.mods.clone(),
            a.bonus_mod_totals(),
            a.status_mod_totals(),
            common::Vector3::new(a.base.position_x, a.base.position_y, a.base.position_z),
            a.status_effects.iter().map(|e| e.id).collect::<Vec<u32>>(),
            a.traits.clone(),
            a.equipped_by_slot.clone(),
        )
    };

    // Combos (pmeteor `WeaponSkillState` / `MagicState`): a command that
    // starts or continues the player's combo carries the combo step on
    // its hit, a link that continues one runs its script's `onCombo`
    // (Thundara's potency, Bloodletter's status…) and costs nothing.
    let mut combo = player_combo(&attacker_handle, command).await;
    // Heavy Shot and Piercing Arrow count toward a combo only from at
    // least 8 yalms (their command descriptions).
    if combo.is_combo && ARCHER_RANGED_OPENERS.contains(&command.name.as_str()) {
        let near = match registry.get(defender_actor_id).await {
            Some(d) => {
                let d = d.character.read().await;
                let (dx, dz) = (d.base.position_x - atk_pos.x, d.base.position_z - atk_pos.z);
                dx * dx + dz * dz < ARCHER_COMBO_MIN_YALMS * ARCHER_COMBO_MIN_YALMS
            }
            None => false,
        };
        if near {
            combo = ComboUse::default();
        }
    }
    // Whirlwind in combo spends the warrior's Berserk stacks for ×1.5
    // power (its script looks for an old Berserk id; the stacks' Attack
    // and Defense live with the effect here).
    let spend_berserk = combo.continues
        && command.name == "whirlwind"
        && attacker_handle
            .character
            .read()
            .await
            .status_effects
            .get(STATUS_BERSERK2)
            .is_some_and(|e| e.extra > 0.0);
    // Steel Cyclone resets an active Rampage for ×1.5 damage (pmeteor
    // `steel_cyclone.lua` onSkillStart; the client text: "Resets Rampage
    // effect when active to increase damage").
    let spend_rampage = command.name == "steel_cyclone"
        && attacker_handle
            .character
            .read()
            .await
            .status_effects
            .get(STATUS_RAMPAGE2)
            .is_some_and(|e| e.extra > 0.0);
    let comboed;
    let command = if combo.is_combo {
        let mut c = command.clone();
        c.is_combo = true;
        if combo.run_on_combo
            && let Some(root) = script_root(lua)
        {
            let caster = crate::status::script::OwnerView {
                mods: atk_mods.clone(),
                level: atk_level,
                max_hp: atk_max_hp as i32,
                max_mp: 0,
                status_ids: atk_status_ids.clone(),
                traits: atk_traits.clone(),
                equipped: atk_equipped.clone(),
            };
            apply_skill_hook(&root, "onCombo", &mut c, &caster);
        }
        if spend_berserk {
            let m = if c.damage_multiplier > 0.0 {
                f64::from(c.damage_multiplier)
            } else {
                battle_utils::DEFAULT_PHYSICAL_SKILL_MULTIPLIER
            };
            c.damage_multiplier = (m * 1.5) as f32;
        }
        comboed = c;
        &comboed
    } else {
        command
    };
    // Spirits Within: "Increased damage with greater current HP" (client
    // text). pmeteor scales by current HP% + 25; here that is taken
    // relative to full HP (x1.0 at full, x0.2 near 0: our normalisation),
    // so the balance bands, run at full HP, stay where they are.
    let within;
    let command = if command.name == "spirits_within" {
        let hpp = {
            let a = attacker_handle.character.read().await;
            f64::from(a.chara.hp.max(0)) / f64::from(a.chara.max_hp.max(1)) * 100.0
        };
        let mut c = command.clone();
        let m = if c.damage_multiplier > 0.0 {
            f64::from(c.damage_multiplier)
        } else {
            battle_utils::DEFAULT_PHYSICAL_SKILL_MULTIPLIER
        };
        c.damage_multiplier = (m * spirits_within_scale(hpp)) as f32;
        within = c;
        &within
    } else {
        command
    };
    let raged;
    let command = if spend_rampage {
        let mut c = command.clone();
        let m = if c.damage_multiplier > 0.0 {
            f64::from(c.damage_multiplier)
        } else {
            battle_utils::DEFAULT_PHYSICAL_SKILL_MULTIPLIER
        };
        c.damage_multiplier = (m * 1.5) as f32;
        raged = c;
        &raged
    } else {
        command
    };

    // TP above the cost (ours, no 1.0 source): a weaponskill used with
    // more TP than it spends hits a little harder. 1.0 spends only the
    // fixed cost, so the surplus stays and the bonus is kept small.
    let tp_scaled;
    let command = if command.command_type == CommandType::WEAPON_SKILL
        && command.action_type == ActionType::Physical
        && command.tp_cost > 0
    {
        let tp = i32::from(attacker_handle.character.read().await.chara.tp);
        let surplus = (tp - i32::from(command.tp_cost)).max(0);
        if surplus > 0 {
            let mut c = command.clone();
            let m = if c.damage_multiplier > 0.0 {
                f64::from(c.damage_multiplier)
            } else {
                battle_utils::DEFAULT_PHYSICAL_SKILL_MULTIPLIER
            };
            c.damage_multiplier = (m * ws_tp_bonus(surplus)) as f32;
            tp_scaled = c;
            &tp_scaled
        } else {
            command
        }
    } else {
        command
    };

    // Positionals (pmeteor `WeaponSkillState.OnStart`): a weaponskill used
    // from the side its row names (front, rear or flank of the target)
    // runs its script's `onPositional` (Fast Blade's power, Goring
    // Blade's status chance…).
    let positioned;
    let command = if command.command_type == CommandType::WEAPON_SKILL
        && command.position_bonus != crate::battle::command::BattleCommandPositionBonus::None
        && let Some(root) = script_root(lua)
        && let Some(side) = side_of_target(registry, defender_actor_id, atk_pos).await
        && side == command.position_bonus
    {
        let mut c = command.clone();
        let caster = crate::status::script::OwnerView {
            mods: atk_mods.clone(),
            level: atk_level,
            max_hp: atk_max_hp as i32,
            max_mp: 0,
            status_ids: atk_status_ids.clone(),
            traits: atk_traits.clone(),
            equipped: atk_equipped.clone(),
        };
        apply_skill_hook(&root, "onPositional", &mut c, &caster);
        tracing::debug!(
            command = command.id,
            side = ?side,
            "battle: positional bonus (onPositional ran)",
        );
        positioned = c;
        &positioned
    } else {
        command
    };

    // The command's script settles the status it applies (Protect's size
    // comes from the caster's enhancing potency, Invigorate's from gear…).
    let scripted;
    let mut setup_removed: Vec<(u32, u16)> = Vec::new();
    let mut setup_added: Vec<crate::status::script::SetupAddedStatus> = Vec::new();
    let mut setup_toggled_off = false;
    let mut setup_enmity: Option<f64> = None;
    let command = match (command.status_id, lua) {
        (status_id, Some(l)) if status_id != 0 => {
            let root = l
                .catalogs()
                .script_root
                .read()
                .map(|r| r.clone())
                .unwrap_or_default();
            let caster = crate::status::script::OwnerView {
                mods: atk_mods.clone(),
                level: atk_level,
                max_hp: atk_max_hp as i32,
                max_mp: 0,
                status_ids: atk_status_ids.clone(),
                traits: atk_traits.clone(),
                equipped: atk_equipped.clone(),
            };
            let start = crate::status::script::CommandStatus {
                status_id: command.status_id,
                duration: command.status_duration,
                magnitude: command.status_magnitude,
                tier: command.status_tier,
                chance: f64::from(command.status_chance),
                aoe_type: f64::from(command.aoe_type as u8),
                recast_ms: f64::from(command.max_recast_time_seconds) * 1000.0,
                ..Default::default()
            };
            match crate::status::script::run_command_setup(&root, &command.name, &caster, start) {
                Ok(Some(set)) => {
                    let mut c = command.clone();
                    c.status_id = set.status_id;
                    c.status_duration = set.duration;
                    // Formulas tuned for endgame potency go negative at low
                    // level (Regen: 0.625 × potency − 109); no effect then,
                    // rather than a buff that drains.
                    c.status_magnitude = set.magnitude.max(0.0);
                    c.status_tier = set.tier;
                    c.status_chance = set.chance as f32;
                    c.aoe_type = aoe_from(set.aoe_type);
                    c.max_recast_time_seconds = (set.recast_ms / 1000.0).round() as u32;
                    tracing::debug!(
                        command = %command.name,
                        held = ?atk_status_ids,
                        removed = ?set.removed,
                        toggled_off = set.toggled_off,
                        "command setup"
                    );
                    setup_removed = set.removed;
                    setup_added = set.added;
                    setup_toggled_off = set.toggled_off;
                    setup_enmity = set.enmity;
                    scripted = c;
                    &scripted
                }
                Ok(None) => command,
                Err(e) => {
                    tracing::debug!(command = %command.name, error = %e, "command setup failed");
                    command
                }
            }
        }
        _ => command,
    };

    // Status effects' combat hooks (pmeteor `CallLuaFunctionByFlag`):
    // onCommandStart / onMagicCast change the command before it rolls
    // (Barrage's extra hits, Parsimony's MP), the rest run per target.
    let root = script_root(lua);
    let hook_now_ms = (common::utils::unix_timestamp() as u64).saturating_mul(1000);
    let mut hook_outbox = crate::status::StatusOutbox::new();
    let mut hook_rows: Vec<crate::status::script::HookRow> = Vec::new();
    let mut counters: Vec<(u32, CommandResult)> = Vec::new();
    let mut hook_queue = AttackerHookQueue::default();
    let mut attacker_side = None;
    let hooked;
    let command = match &root {
        Some(root) => {
            use crate::status::StatusEffectFlags as F;
            use crate::status::hooks::{HookSide, apply_owner, run};
            let mut a = attacker_handle.character.write().await;
            let mut side = HookSide::of(&a);
            let before = crate::status::script::HookSkill::from_command(command);
            let mut skill = before;
            if side.has(F::ACTIVATE_ON_COMMAND_START | F::ACTIVATE_ON_CAST_START) {
                let mut none = None;
                let mut runs = vec![run(
                    root,
                    "onCommandStart",
                    F::ACTIVATE_ON_COMMAND_START,
                    &side,
                    None,
                    true,
                    &mut skill,
                    &mut none,
                )];
                if command.command_type == CommandType::SPELL {
                    runs.push(run(
                        root,
                        "onMagicCast",
                        F::ACTIVATE_ON_CAST_START,
                        &side,
                        None,
                        true,
                        &mut skill,
                        &mut none,
                    ));
                }
                for r in runs {
                    for e in &r.owner {
                        if let Some((old, rep)) = apply_owner(&mut a, e, &mut hook_outbox) {
                            replace_status_from_hook(
                                &mut a,
                                old,
                                rep,
                                lua,
                                hook_now_ms,
                                &mut hook_outbox,
                            );
                        }
                    }
                    hook_rows.extend(r.rows);
                }
                side = HookSide::of(&a);
            }
            attacker_side = Some(side);
            drop(a);
            if skill != before {
                let mut c = command.clone();
                skill.apply_to(&mut c);
                hooked = c;
                &hooked
            } else {
                command
            }
        }
        None => command,
    };

    // A boss's summoning move hits nobody: only its adds fight.
    let summoning;
    let command = match crate::runtime::summon::harmless_row(command) {
        Some(c) if !attacker_handle.is_player() => {
            summoning = c;
            &summoning
        }
        _ => command,
    };

    let is_heal = command.action_type == ActionType::Heal;
    let is_status_row = matches!(command.action_type, ActionType::Status | ActionType::None);
    // Raise-style rows (mainTarget CorpseOnly) act on a KO'd target.
    let revives = command
        .main_target
        .intersects(crate::battle::target_find::ValidTarget::CORPSE_ONLY);

    let mut targets = action_targets(
        attacker_actor_id,
        defender_actor_id,
        command,
        registry,
        zone,
    )
    .await;
    // A sealed boss room keeps its fight and the rest of the copy apart:
    // no attacks, heals, buffs or raises across the gate.
    targets.retain(|t| crate::runtime::dungeon_fight::may_interact(attacker_actor_id, *t));
    // Cover: a single-target melee attack on a Covered actor lands on
    // their paladin.
    if targets.len() == 1
        && command.action_type == ActionType::Physical
        && !command.is_ranged
        && let Some(h) = registry.get(targets[0]).await
        && let Some((id, _)) = covering_actor(registry, &h).await
        && id != attacker_actor_id
    {
        targets[0] = id;
    }

    // Flare: "Damage dealt increases with proximity" (client text). Its
    // area is around the caster, so foes farther from the black mage take
    // less. Burst's combo bonus: "Increased damage with lesser current
    // HP", the caster's: the French row says it falls with "votre
    // pourcentage de PV restants". By id: monster moves 23510 flare and
    // 23522 burst share the names.
    let flare_center =
        (command.id == FLARE_ID && command.aoe_range > 0.0).then_some((atk_pos.x, atk_pos.z));
    let burst_scale = if command.id == BURST_ID && combo.continues {
        let a = attacker_handle.character.read().await;
        burst_combo_scale(f64::from(a.chara.hp.max(0)) / f64::from(a.chara.max_hp.max(1)))
    } else {
        1.0
    };

    let mut rng = ThreadRng;
    let mut container = CommandResultContainer::new();
    let mut hits: Vec<ActionHit> = Vec::new();
    let mut all_procs: Vec<(u32, usize)> = Vec::new();
    let mut wake_outbox = crate::status::StatusOutbox::new();
    let mut knockbacks: Vec<(u32, u8)> = Vec::new();
    for target_id in targets {
        let Some(defender_handle) = registry.get(target_id).await else {
            continue;
        };
        let mut result = CommandResult::from_command(target_id, command, 1);

        let mut d_write = defender_handle.character.write().await;
        let alive = d_write.is_alive();
        if !alive && !revives {
            continue;
        }
        let def_level = d_write.chara.level;
        let def_max_hp = d_write.chara.max_hp;
        let def_mods_snapshot = d_write.chara.mods.clone();
        let def_status = d_write.bonus_mod_totals();
        let atk_view = battle_utils::CombatView {
            actor_id: attacker_actor_id,
            level: atk_level,
            max_hp: atk_max_hp,
            mods: &atk_mods,
            status: &atk_status,
            has_aegis_boon: false,
            has_protect: false,
            has_shell: false,
            has_stoneskin: false,
            is_player: attacker_handle.is_player(),
        };
        let def_view = battle_utils::CombatView {
            actor_id: target_id,
            level: def_level,
            max_hp: def_max_hp,
            mods: &def_mods_snapshot,
            status: &def_status,
            has_aegis_boon: d_write
                .status_effects
                .has(crate::status::ids::STATUS_AEGIS_BOON),
            has_protect: has_any(&d_write, &PROTECT_IDS),
            has_shell: has_any(&d_write, &SHELL_IDS),
            has_stoneskin: has_any(&d_write, &STONESKIN_IDS),
            is_player: defender_handle.is_player(),
        };

        // Skill power from seed 291 (`battle_utils::skill_amount`). A row
        // with no power data keeps its `base_potency`; zero falls back to
        // a conservative level-scaled placeholder so casts still produce
        // a visible hit number.
        result.amount = battle_utils::skill_amount(&atk_view, command, &mut rng).unwrap_or(
            if command.base_potency > 0 {
                command.base_potency
            } else {
                (15 + 5 * i32::from(atk_level.max(1))).min(9999) as u16
            },
        );
        // Benediction (WHM 50) restores all of each target's HP; it has no
        // power data or script of its own.
        if command.name == "benediction" {
            result.amount = def_max_hp.max(0) as u16;
        }
        // Cleric Stance and other potency statuses scale spells and heals.
        // Not Benediction: it restores exactly the target's max HP, and a
        // scaled number reads as more HP than the target has (#930).
        if command.name != "benediction" {
            result.amount = battle_utils::apply_magic_potency(
                &atk_view,
                command.action_type,
                result.amount,
                &atk_effects,
            );
        }
        // Gallant Gauntlets: "Increases HP recovered by Holy Succor"
        // (the client's AF bonus text); +10% is pmeteor's number.
        if command.name == "holy_succor"
            && atk_equipped.get(&crate::actor::player::SLOT_HANDS) == Some(&GALLANT_GAUNTLETS)
        {
            result.amount = (f64::from(result.amount) * 1.10)
                .round()
                .min(f64::from(u16::MAX)) as u16;
        }
        if let Some((cx, cz)) = flare_center {
            let (dx, dz) = (d_write.base.position_x - cx, d_write.base.position_z - cz);
            let d = f64::from((dx * dx + dz * dz).sqrt());
            result.amount = (f64::from(result.amount)
                * flare_proximity_scale(d, f64::from(command.aoe_range)))
            .round() as u16;
        }
        if burst_scale != 1.0 {
            result.amount = (f64::from(result.amount) * burst_scale)
                .round()
                .min(f64::from(u16::MAX)) as u16;
        }
        result.enmity = result.amount;

        let mut skill = command.clone();
        let direction = crate::status::hooks::hit_direction(
            common::Vector3::new(
                d_write.base.position_x,
                d_write.base.position_y,
                d_write.base.position_z,
            ),
            d_write.base.rotation,
            atk_pos,
        );
        result.param = direction;
        battle_utils::calc_rates(&atk_view, &def_view, Some(&skill), &mut result);
        if let (Some(root), Some(atk)) = (&root, &attacker_side)
            && target_id != attacker_actor_id
        {
            use crate::status::StatusEffectFlags as F;
            use crate::status::hooks::{HookSide, run};
            let def = HookSide::of(&d_write);
            if atk.has(F::ACTIVATE_ON_PREACTION_CASTER) || def.has(F::ACTIVATE_ON_PREACTION_TARGET)
            {
                let mut hs = crate::status::script::HookSkill::from_command(&skill);
                let mut act = Some(crate::status::script::HookAction::from_result(
                    &result, direction,
                ));
                let r = run(
                    root,
                    "onPreAction",
                    F::ACTIVATE_ON_PREACTION_CASTER,
                    atk,
                    Some(&def.actor),
                    true,
                    &mut hs,
                    &mut act,
                );
                hook_queue.attacker_ran(r, &mut d_write, &mut hook_rows, &mut hook_outbox);
                let r = run(
                    root,
                    "onPreAction",
                    F::ACTIVATE_ON_PREACTION_TARGET,
                    &def,
                    Some(&atk.actor),
                    false,
                    &mut hs,
                    &mut act,
                );
                hook_queue.defender_ran(
                    r,
                    &mut d_write,
                    &mut hook_rows,
                    lua,
                    hook_now_ms,
                    &mut hook_outbox,
                );
                if let Some(a) = act {
                    a.apply_to(&mut result);
                }
                hs.apply_to(&mut skill);
            }
        }
        miss_while_airborne(&d_write, &mut result);
        let mut hit = ActionHit {
            target_actor_id: target_id,
            damage: 0,
            healed: false,
            heal_amount: 0,
            landed: false,
            status_roll: false,
        };
        let dmg_request = match command.action_type {
            // Multi-hit weaponskills (Rage of Halone, Simian Thrash...): the
            // skill's power is split across its hits, and each hit rolls
            // miss, crit, block and parry on its own row.
            ActionType::Physical if command.num_hits > 1 => {
                let n = command.num_hits;
                let total = result.amount;
                let mut sum: Option<battle_utils::DamageRequest> = None;
                let mut last_landed: Option<CommandResult> = None;
                let mut last = result.clone();
                for h in 1..=n {
                    let mut part = CommandResult::from_command(target_id, command, h);
                    part.param = direction;
                    part.amount =
                        total / u16::from(n) + if h == 1 { total % u16::from(n) } else { 0 };
                    part.enmity = part.amount;
                    battle_utils::calc_rates(&atk_view, &def_view, Some(&skill), &mut part);
                    miss_while_airborne(&d_write, &mut part);
                    if let Some(dr) = battle_utils::finish_action_physical(
                        &atk_view,
                        &def_view,
                        &mut d_write.chara.mods,
                        Some(&mut skill),
                        &mut part,
                        &mut container,
                        &mut rng,
                    ) {
                        let s = sum.get_or_insert(battle_utils::DamageRequest {
                            target_actor_id: dr.target_actor_id,
                            amount: 0,
                            enmity: 0,
                        });
                        s.amount = s.amount.saturating_add(dr.amount);
                        s.enmity = s.enmity.saturating_add(dr.enmity);
                    }
                    if part.action_landed() {
                        last_landed = Some(part.clone());
                    }
                    last = part;
                }
                result = last_landed.unwrap_or(last);
                sum
            }
            ActionType::Physical => battle_utils::finish_action_physical(
                &atk_view,
                &def_view,
                &mut d_write.chara.mods,
                Some(&mut skill),
                &mut result,
                &mut container,
                &mut rng,
            ),
            ActionType::Magic => battle_utils::finish_action_spell(
                &atk_view,
                &def_view,
                &mut d_write.chara.mods,
                Some(&mut skill),
                &mut result,
                &mut container,
                &mut rng,
            ),
            ActionType::Heal => {
                let heal = battle_utils::finish_action_heal(
                    &atk_view,
                    &def_view,
                    &mut result,
                    &mut container,
                );
                d_write.add_hp(heal.amount as i32);
                hit.healed = heal.amount > 0;
                hit.heal_amount = heal.amount;
                None
            }
            ActionType::Status | ActionType::None => {
                // The row itself announces the status ("Your X grants you
                // the effect of Y"), so roll first: a failed roll reads as
                // a resist instead of claiming an effect that never lands.
                result.amount = 0;
                // A status with no chance is one a trait unlocks (Flash's
                // Blind, Provoke's Attack Down): without it the command is
                // plain enmity and lands, rather than reading as a resist.
                let has_status = command.status_id != 0 && skill.status_chance > 0.0;
                let rolled = has_status
                    && battle_utils::try_status(&atk_view, &def_view, &result, &skill, &mut rng);
                if !has_status || rolled {
                    battle_utils::finish_action_status(&skill, &mut result, &mut container);
                    if !has_status {
                        // No status: never point the text at status 0.
                        container.main_results.last_mut().unwrap().effect_id = 0;
                    }
                } else {
                    result.hit_type = crate::battle::effects::HitType::FullResist;
                    result.world_master_text_id =
                        battle_utils::magical_hit_text_id(result.hit_type);
                    battle_utils::set_hit_effect_spell(&def_view, None, &mut result);
                    container.add_action(result.clone());
                }
                hit.status_roll = rolled;
                // Status commands on a monster (Provoke, Flash, Sleep) still
                // draw its attention. A monster's buff on itself (Stoneskin,
                // Shock Spikes) doesn't: hating itself, it turned on itself.
                if defender_handle.kind == crate::runtime::actor_registry::ActorKindTag::BattleNpc
                    && attacker_actor_id != defender_actor_id
                {
                    // The script's flat figure when it sets one (Provoke
                    // 750, Flash 400), else the row's potency.
                    let enmity =
                        setup_enmity.map_or(i32::from(command.base_potency.max(1)), |e| e as i32);
                    d_write.hate.update_hate(attacker_actor_id, enmity);
                }
                None
            }
        };
        let mut dmg_request = dmg_request;
        if let (Some(root), Some(atk)) = (&root, &attacker_side)
            && target_id != attacker_actor_id
            && matches!(
                command.action_type,
                ActionType::Physical | ActionType::Magic
            )
        {
            let (amount, enmity) = dmg_request.map_or((0, 0), |dr| (dr.amount, dr.enmity));
            let rows_before = hook_rows.len();
            let (new_amount, new_enmity) = run_after_roll_hooks(
                root,
                atk,
                &mut d_write,
                crate::status::script::HookSkill::from_command(&skill),
                &result,
                amount,
                enmity,
                direction,
                &mut hook_queue,
                &mut hook_rows,
                lua,
                hook_now_ms,
                &mut hook_outbox,
            );
            take_counters(&mut hook_rows, rows_before, target_id, &mut counters);
            if let Some(dr) = dmg_request.as_mut()
                && (dr.amount, dr.enmity) != (new_amount, new_enmity)
            {
                dr.amount = new_amount;
                dr.enmity = new_enmity;
                if let Some(row) = container
                    .main_results
                    .iter_mut()
                    .rev()
                    .find(|r| r.target_actor_id == target_id)
                {
                    row.amount = new_amount;
                    row.enmity = new_enmity;
                }
            }
        }
        // Knockback: a landed hit from a knockback move pushes the target
        // (apply_knockback, over the terrain). No knockback hit-effect bits:
        // with them the 1.0 client knocks its player back again by itself,
        // 7-10 yalms past the server's landing spot with no edge check, off
        // Rivenroad's arena and under its floor (#720).
        if command.knockback > 0
            && target_id != attacker_actor_id
            && dmg_request.is_some_and(|dr| dr.amount > 0)
            && d_write
                .chara
                .mods
                .get(crate::actor::modifier::Modifier::KnockbackImmune)
                <= 0.0
            && container
                .main_results
                .iter()
                .any(|r| r.target_actor_id == target_id)
        {
            knockbacks.push((target_id, command.knockback));
        }
        if is_heal && let (Some(root), Some(atk)) = (&root, &attacker_side) {
            use crate::status::StatusEffectFlags as F;
            let def = crate::status::hooks::HookSide::of(&d_write);
            if def.has(F::ACTIVATE_ON_HEALED) {
                let mut hs = crate::status::script::HookSkill::from_command(&skill);
                let mut act = Some(crate::status::script::HookAction::from_result(
                    &result, direction,
                ));
                let r = crate::status::hooks::run(
                    root,
                    "onHealed",
                    F::ACTIVATE_ON_HEALED,
                    &def,
                    Some(&atk.actor),
                    false,
                    &mut hs,
                    &mut act,
                );
                hook_queue.defender_ran(
                    r,
                    &mut d_write,
                    &mut hook_rows,
                    lua,
                    hook_now_ms,
                    &mut hook_outbox,
                );
            }
        }
        // Rows the hooks added (Life Surge's drain, Dread Spike's soak)
        // follow the target's own row.
        for row in hook_rows.drain(..) {
            container.add_action(row.to_result(target_id));
        }
        hit.landed = result.action_landed();
        if command.action_type == ActionType::Physical && target_id != attacker_actor_id {
            all_procs.extend(procs_for(result.hit_type, attacker_actor_id, target_id));
        }
        // Steel Cyclone stuns only a target that is attacking you, and
        // Shoulder Tackle only one that has no enmity toward you (the
        // client's texts; pmeteor checks `target.target == caster` and
        // `HasHateForTarget`). The hit's own enmity lands after this.
        let stun_ok = match command.name.as_str() {
            "steel_cyclone" => {
                d_write
                    .ai_container
                    .current_state()
                    .map(|s| s.target_actor_id)
                    == Some(attacker_actor_id)
            }
            "shoulder_tackle" => !d_write.hate.has_hate_for(attacker_actor_id),
            _ => true,
        };
        if !is_status_row && command.status_id != 0 && stun_ok {
            hit.status_roll =
                battle_utils::try_status(&atk_view, &def_view, &result, &skill, &mut rng);
        }

        if let Some(dr) = dmg_request
            && dr.amount > 0
        {
            d_write.add_hp(-(dr.amount as i32));
            // War Drum "generates massive enmity" (client text): pmeteor's
            // +400 on each foe it hits.
            let extra = if command.name == "war_drum" {
                WAR_DRUM_EXTRA_ENMITY
            } else {
                0
            };
            if command.id == FREEZE_ID {
                // Freeze "Reduces enmity" (client text): none for its
                // damage, and pmeteor's flat 720 off.
                d_write.hate.add_base_hate(attacker_actor_id);
                if let Some(e) = d_write.hate.get_mut(attacker_actor_id) {
                    e.cumulative_enmity = e.cumulative_enmity.saturating_sub(FREEZE_ENMITY_SHED);
                }
            } else {
                d_write
                    .hate
                    .update_hate(attacker_actor_id, dr.enmity as i32 + extra);
            }
            wake_on_damage(&mut d_write, &mut wake_outbox);
            hit.damage = dr.amount;
            // #28 S3.3 — defender TP on damage taken, same formula as
            // the auto-attack arm (pmeteor `OnDamageTaken` runs for any
            // landed damage, Character.cs:905-908).
            if d_write.is_alive() {
                let gain = (5.0 * (-0.0667 * f64::from(def_level)).exp() * f64::from(dr.amount))
                    .ceil() as i32;
                d_write.add_tp(gain);
            }
        }
        drop(d_write);
        hits.push(hit);
    }
    let mut attacker_pools_moved = false;
    let party_statuses = std::mem::take(&mut hook_queue.party_status);
    if let Some(root) = &root {
        use crate::status::StatusEffectFlags as F;
        let mut a = attacker_handle.character.write().await;
        if !hook_queue.is_empty() {
            attacker_pools_moved =
                std::mem::take(&mut hook_queue).apply(&mut a, lua, hook_now_ms, &mut hook_outbox);
        }
        let side = crate::status::hooks::HookSide::of(&a);
        if side.has(F::ACTIVATE_ON_COMMAND_FINISH) {
            let mut hs = crate::status::script::HookSkill::from_command(command);
            let r = crate::status::hooks::run(
                root,
                "onCommandFinish",
                F::ACTIVATE_ON_COMMAND_FINISH,
                &side,
                None,
                true,
                &mut hs,
                &mut None,
            );
            for e in &r.owner {
                if let Some((old, rep)) =
                    crate::status::hooks::apply_owner(&mut a, e, &mut hook_outbox)
                {
                    replace_status_from_hook(&mut a, old, rep, lua, hook_now_ms, &mut hook_outbox);
                }
            }
        }
    }
    for row in hook_rows.drain(..) {
        container.add_action(row.to_result(attacker_actor_id));
    }
    flush_wake_outbox(wake_outbox, registry, world, lua, db).await;
    flush_wake_outbox(hook_outbox, registry, world, lua, db).await;
    apply_party_statuses(party_statuses, registry, world, lua, db).await;
    Box::pin(set_procs(&all_procs, registry, world, lua, db)).await;

    // Pugilist fists (1.23b: "Effect ends upon reuse. Cannot be used
    // simultaneously with..."): using one ends whichever fists are up, and
    // using the one that was up only ends it.
    if PUGILIST_FISTS.contains(&command.status_id) {
        let mut outbox = crate::status::StatusOutbox::new();
        let had = {
            let mut a = attacker_handle.character.write().await;
            let had = a.status_effects.has(command.status_id);
            for id in PUGILIST_FISTS {
                if a.status_effects.has(id) {
                    a.status_effects.remove_status_effect(
                        id,
                        crate::status::DEFAULT_LOSS_TEXT_ID,
                        true,
                        &mut outbox,
                    );
                }
            }
            had
        };
        flush_wake_outbox(outbox, registry, world, lua, db).await;
        if had {
            for hit in hits.iter_mut() {
                hit.status_roll = false;
            }
        }
    }

    // Battle Voice: the bard's own marker that doubles the songs they sing
    // while it lasts ("enhances effect of all songs sung while active",
    // client text). pmeteor `battle_voice.lua` adds it in onSkillFinish,
    // for 30 s; the songs' scripts read it when they start.
    if command.name == "battle_voice" {
        setup_added.push(crate::status::script::SetupAddedStatus {
            status_id: STATUS_BATTLE_VOICE,
            tier: 1,
            magnitude: 0.0,
            duration: BATTLE_VOICE_SONG_SECONDS,
        });
    }

    if MONK_STANCES.contains(&command.status_id) {
        let mut outbox = crate::status::StatusOutbox::new();
        {
            let mut a = attacker_handle.character.write().await;
            for id in MONK_STANCES {
                if id != command.status_id && a.status_effects.has(id) {
                    a.status_effects.remove_status_effect(
                        id,
                        crate::status::DEFAULT_LOSS_TEXT_ID,
                        true,
                        &mut outbox,
                    );
                }
            }
        }
        flush_wake_outbox(outbox, registry, world, lua, db).await;
    }

    // What the command's script put on the caster (Cover gives the
    // paladin Cover, whose Enhanced tier turns damage taken into MP).
    if !setup_added.is_empty()
        && let Some(db) = db
    {
        let now_ms = (common::utils::unix_timestamp() as u64).saturating_mul(1000);
        for add in setup_added {
            let mut cmd = BattleCommand::new(0, "");
            cmd.status_id = add.status_id;
            cmd.status_duration = add.duration;
            cmd.status_magnitude = add.magnitude;
            cmd.status_tier = add.tier.max(1);
            let effect = command_status_effect(&cmd, attacker_actor_id, lua, now_ms);
            let gain_text = effect.status_gain_text_id;
            crate::runtime::quest_apply::install_status_effect(
                attacker_actor_id,
                attacker_actor_id,
                effect,
                gain_text,
                registry,
                db,
                world,
                lua,
            )
            .await;
        }
    }

    // What the command's script took off the caster (Rampage ends
    // Berserk, Dread Spike eats a Power Surge), and toggles used with
    // their buff up (Rampage, Cleric Stance…): they end it and land none.
    if !setup_removed.is_empty() && command.name != "blissful_mind" {
        let mut outbox = crate::status::StatusOutbox::new();
        {
            let mut a = attacker_handle.character.write().await;
            for &(id, text) in &setup_removed {
                let text = if text == 0 {
                    crate::status::DEFAULT_LOSS_TEXT_ID
                } else {
                    text
                };
                a.status_effects
                    .remove_status_effect(id, text, true, &mut outbox);
            }
        }
        flush_wake_outbox(outbox, registry, world, lua, db).await;
        if setup_toggled_off {
            for hit in hits.iter_mut() {
                hit.status_roll = false;
            }
        }
    }

    // Blissful Mind (pmeteor commands/ability/blissful_mind.lua
    // `onSkillFinish`): used with the buff up, it pays out the MP banked so
    // far and ends; otherwise it costs a quarter of current HP, and that
    // amount is the MP the buff banks up to.
    let blissful;
    let command = if command.name == "blissful_mind" {
        let mut a = attacker_handle.character.write().await;
        let held = [STATUS_BLISSFUL_MIND, STATUS_FULLY_BLISSFUL_MIND]
            .into_iter()
            .find_map(|id| {
                a.status_effects.get(id).map(|e| {
                    // Fully Blissful Mind is a full bank: its magnitude.
                    let banked = if id == STATUS_FULLY_BLISSFUL_MIND {
                        e.magnitude
                    } else {
                        e.extra
                    };
                    (id, banked.max(0.0).floor() as i32)
                })
            });
        attacker_pools_moved = true;
        match held {
            Some((id, banked)) => {
                a.add_mp(banked);
                let mut outbox = crate::status::StatusOutbox::new();
                a.status_effects
                    .remove_status_effect(id, 30329, true, &mut outbox);
                drop(a);
                flush_wake_outbox(outbox, registry, world, lua, db).await;
                for hit in hits.iter_mut() {
                    hit.status_roll = false;
                }
                container.add_action(
                    crate::status::script::HookRow {
                        kind: crate::status::script::HookRowKind::Mp,
                        target_actor_id: attacker_actor_id,
                        text_id: 33007,
                        amount: banked.clamp(0, i32::from(u16::MAX)) as u16,
                    }
                    .to_result(attacker_actor_id),
                );
                command
            }
            None => {
                let cost = (f64::from(a.chara.hp) * 0.25).floor();
                a.add_hp(-(cost as i32));
                let mut c = command.clone();
                c.status_magnitude = cost;
                blissful = c;
                &blissful
            }
        }
    } else {
        command
    };

    // Status effects (pmeteor `CommandResult.TryStatus`). The command's
    // own row (status commands) or an extra row in the same container
    // (damage riders: stun, heavy, bind…) carries the gain text, so the
    // effect installs silently instead of sending its own "You are X."
    if command.status_id != 0
        && let Some(db) = db
    {
        let now_ms = (common::utils::unix_timestamp() as u64).saturating_mul(1000);
        for hit in hits.iter().filter(|h| h.status_roll) {
            if BARD_SONGS.contains(&command.status_id) {
                drop_other_songs(
                    attacker_actor_id,
                    hit.target_actor_id,
                    command.status_id,
                    registry,
                    world,
                    db,
                    lua,
                )
                .await;
            }
            let mut effect = command_status_effect(command, hit.target_actor_id, lua, now_ms);
            effect.silent_on_gain = true;
            let gain_text = effect.status_gain_text_id;
            let landed = crate::runtime::quest_apply::install_status_effect(
                attacker_actor_id,
                hit.target_actor_id,
                effect,
                gain_text,
                registry,
                db,
                world,
                lua,
            )
            .await;
            if landed && !is_status_row {
                container.add_action(CommandResult {
                    target_actor_id: hit.target_actor_id,
                    world_master_text_id: if gain_text != 0 {
                        gain_text
                    } else {
                        crate::status::DEFAULT_GAIN_TEXT_ID
                    },
                    effect_id: STATUS_EFFECT_HIT | command.status_id,
                    hit_num: 1,
                    ..Default::default()
                });
            }
        }
    }

    // Row-specific effects the seed can't express (pmeteor per-skill
    // scripts): Convert swaps HP and MP, Esuna strips one esuna-able
    // effect, Chameleon / Elusive Jump shed the caster's enmity.
    match command.name.as_str() {
        "convert" => {
            let mut a = attacker_handle.character.write().await;
            let (hp, mp) = (i32::from(a.chara.hp), i32::from(a.chara.mp));
            let (max_hp, max_mp) = (i32::from(a.chara.max_hp), i32::from(a.chara.max_mp));
            a.set_hp(mp.min(max_hp).max(1));
            a.set_mp(hp.min(max_mp));
        }
        "esuna" => {
            for hit in &hits {
                let Some(h) = registry.get(hit.target_actor_id).await else {
                    continue;
                };
                let mut outbox = crate::status::StatusOutbox::new();
                let removed = {
                    let mut c = h.character.write().await;
                    let id = c
                        .status_effects
                        .iter()
                        .find(|e| {
                            e.flags
                                .contains(crate::status::StatusEffectFlags::LOSE_ON_ESUNA)
                        })
                        .map(|e| e.id);
                    if let Some(id) = id {
                        c.status_effects.remove_status_effect(
                            id,
                            crate::status::DEFAULT_LOSS_TEXT_ID,
                            true,
                            &mut outbox,
                        );
                    }
                    id
                };
                if let Some(id) = removed {
                    if let Some(row) = container
                        .main_results
                        .iter_mut()
                        .find(|r| r.target_actor_id == hit.target_actor_id)
                    {
                        row.effect_id = STATUS_EFFECT_HIT | id;
                    }
                    if let (Some(db), Some(l)) = (db, lua) {
                        for e in outbox.drain() {
                            dispatch_status_event(&e, registry, world, db, l.catalogs()).await;
                        }
                    }
                }
            }
        }
        "steel_cyclone" if spend_rampage => {
            let mut a = attacker_handle.character.write().await;
            a.remove_status_mods(STATUS_RAMPAGE2);
            if let Some(e) = a.status_effects.get_mut(STATUS_RAMPAGE2) {
                e.extra = 0.0;
            }
        }
        "whirlwind" if spend_berserk => {
            let mut a = attacker_handle.character.write().await;
            a.remove_status_mods(STATUS_BERSERK2);
            if let Some(e) = a.status_effects.get_mut(STATUS_BERSERK2) {
                e.extra = 0.0;
            }
        }
        // pmeteor `holy_succor.lua`: cast on someone else, the paladin
        // recovers half of what it restored ("You recover [n] HP.").
        "holy_succor" => {
            let back: u32 = hits
                .iter()
                .filter(|h| h.target_actor_id != attacker_actor_id && h.healed)
                .map(|h| u32::from(h.heal_amount) / 2)
                .sum();
            if back > 0 {
                let back = back.min(u32::from(u16::MAX)) as u16;
                attacker_handle
                    .character
                    .write()
                    .await
                    .add_hp(i32::from(back));
                container.add_action(CommandResult {
                    target_actor_id: attacker_actor_id,
                    amount: back,
                    world_master_text_id: HOLY_SUCCOR_RECOVER_TEXT,
                    effect_id: (crate::battle::effects::HitEffect::SELF_HEAL_TYPE
                        | crate::battle::effects::HitEffect::SELF_HEAL
                        | crate::battle::effects::HitEffect::SELF_HEAL_HP)
                        .bits(),
                    hit_num: 1,
                    ..Default::default()
                });
            }
        }
        "chameleon" | "elusive_jump" => {
            for h in registry.actors_in_zone(attacker_handle.zone_id).await {
                if h.kind != crate::runtime::actor_registry::ActorKindTag::BattleNpc {
                    continue;
                }
                let mut c = h.character.write().await;
                if c.hate.has_hate_for(attacker_actor_id) {
                    c.hate.clear_hate(Some(attacker_actor_id));
                }
            }
        }
        _ => {}
    }

    // #28 S3.3 — player completion bookkeeping: costs come off the
    // pools, the used hotbar slot starts its recast (in-memory +
    // persisted via the equip-ability upsert), and the
    // `charaWork/commandDetailForSelf` pair reaches the owning client.
    // pmeteor splits this across `DoBattleCommand` (DelMP/DelTP,
    // Character.cs:1159-1160) and `Player.OnWeaponSkill/OnAbility/
    // OnCast` (`UpdateHotbarTimer`, Player.cs:2901-2928). MP costs are
    // per-mille of the level curve (`CalculateMpCost`).
    let landed: u32 = hits.iter().map(|h| u32::from(h.damage)).sum();
    if attacker_handle.is_player() {
        let now_unix = common::utils::unix_timestamp() as u32;
        let recast_s = recast_seconds(command, &atk_status_ids);
        let recast_end = now_unix.saturating_add(recast_s);
        let (class_id, slot0) = {
            let mut a = attacker_handle.character.write().await;
            let bonus = if combo.continues {
                COMBO_COST_BONUS_RATE
            } else {
                0.0
            };
            let mp_cost = command.calculate_mp_cost(a.chara.level, bonus);
            if command.name == "holy" {
                // "Consumes all MP to deal damage to enemies in range."
                // (the client's tooltip; its MP cost is the minimum to
                // cast, checked before the cast) (#928).
                a.set_mp(0);
            } else if mp_cost != 0 {
                a.add_mp(-i32::from(mp_cost));
            }
            let tp_cost = command.calculate_tp_cost(bonus);
            if tp_cost != 0 {
                a.add_tp(-i32::from(tp_cost));
            }
            // Abilities accrue TP like swings (pmeteor `OnAttack` gate:
            // AutoAttack | Ability, non-miss); WS/spells gain none.
            if command.command_type == CommandType::ABILITY && landed > 0 {
                let delay_ms = a.get_attack_delay_ms();
                a.add_tp((f64::from(delay_ms) / 1000.0 * 100.0) as i32);
            }
            // The live bar's owner: on a job that is the job, whose bar
            // is a different set of rows from the class's (#900).
            let class_id = a.chara.bar_owner();
            let slot0 = a
                .chara
                .hotbar
                .iter_mut()
                .find(|e| (e.command_id & 0xFFFF) as u16 == command.id)
                .map(|e| {
                    e.recast_time = recast_end;
                    e.hotbar_slot
                });
            (class_id, slot0)
        };
        if let Some(slot0) = slot0 {
            if let Some(db) = db
                && let Err(e) = db
                    .equip_ability(
                        attacker_actor_id,
                        class_id,
                        slot0,
                        u32::from(command.id),
                        recast_end,
                    )
                    .await
            {
                tracing::warn!(
                    player = attacker_actor_id,
                    command = command.id,
                    err = %e,
                    "resolve_action: recast persist failed",
                );
            }
            for sub in tx::actor::build_hotbar_recast_update(
                attacker_actor_id,
                slot0,
                recast_s as u16,
                recast_end,
            ) {
                // Self-only; the helper stamps the session id (proxy rule).
                send_to_self_if_player(registry, world, attacker_actor_id, sub.to_bytes()).await;
            }
        }
    }

    // A monster's TP move spends all its TP (1.0 and pmeteor
    // `BattleNpc` TP moves fire at 1000 and reset the gauge; the move
    // rows carry no tpCost).
    if !attacker_handle.is_player() && command.command_type == CommandType::WEAPON_SKILL {
        attacker_handle.character.write().await.chara.tp = 0;
    }

    // pmeteor `Character.DoBattleCommand`: a combo link that hit moves
    // the combo on; any other spell or weaponskill ends it (abilities can
    // go between links).
    if attacker_handle.is_player() {
        let is_link = command.command_type == CommandType::WEAPON_SKILL
            || command.command_type == CommandType::SPELL;
        if command.is_combo && hits.iter().any(|h| h.landed) {
            set_combos(
                attacker_actor_id,
                command.combo_next_command_id,
                registry,
                world,
                lua,
                db,
            )
            .await;
        } else if is_link {
            set_combos(attacker_actor_id, [0, 0], registry, world, lua, db).await;
        }
    }

    // Monster Mode: every move a transformed player uses goes to
    // `log_monster_mode`, one row per target.
    if attacker_handle.is_player()
        && crate::runtime::monster_mode::is_transformed(attacker_actor_id)
    {
        let mut logged = Vec::with_capacity(hits.len());
        for hit in &hits {
            let target_class_id = match registry.get(hit.target_actor_id).await {
                Some(t) => t.character.read().await.chara.actor_class_id,
                None => 0,
            };
            logged.push(crate::runtime::monster_mode::MoveHit {
                target_class_id,
                landed: hit.landed,
                damage: u32::from(hit.damage),
                heal: if hit.healed {
                    u32::from(hit.heal_amount)
                } else {
                    0
                },
                status_id: if hit.status_roll {
                    command.status_id
                } else {
                    0
                },
            });
        }
        crate::runtime::monster_mode::log_move(
            attacker_actor_id,
            command.id,
            command.battle_animation,
            attacker_handle.zone_id,
            &logged,
        );
    }

    // Combat-resolution log (companion to the auto-attack line).
    for hit in &hits {
        let (def_hp, def_max) = match registry.get(hit.target_actor_id).await {
            Some(d) => {
                let d = d.character.read().await;
                (d.chara.hp, d.chara.max_hp)
            }
            None => (0, 0),
        };
        tracing::debug!(
            attacker = format!("0x{attacker_actor_id:08X}"),
            defender = format!("0x{:08X}", hit.target_actor_id),
            command = command.id,
            amount = hit.damage,
            heal = is_heal,
            heal_amount = hit.heal_amount,
            landed = hit.landed,
            status = hit.status_roll,
            defender_hp = format!("{def_hp}/{def_max}"),
            "battle: action resolved",
        );
    }

    // Tutorial milestone signal: "weaponskillUsed" fires when a player's
    // weaponskill resolves (pmeteor `WeaponSkillState.OnComplete`).
    if attacker_handle.is_player() && command.command_type == CommandType::WEAPON_SKILL {
        fire_content_signal(
            attacker_actor_id,
            "weaponskillUsed",
            registry,
            world,
            lua,
            db,
        )
        .await;
    }

    broadcast_results(
        attacker_actor_id,
        command.battle_animation,
        command.id, // raw catalog id — retail stamps it on every row
        &container.main_results,
        registry,
        world,
        zone,
    )
    .await;
    broadcast_counters(counters, registry, world, zone).await;

    // Knockback: push each target the hit knocked back, after the hit
    // shows (the server owns positions; a player's client is sent there).
    for (target_id, level) in knockbacks {
        apply_knockback(attacker_actor_id, target_id, level, registry, world, zone).await;
    }
    // Elusive Jump: the back-jump the client text promises (#958). By id:
    // only the player action moves.
    if command.id == ELUSIVE_JUMP_ID && attacker_handle.is_player() {
        apply_back_jump(attacker_actor_id, registry, world, zone).await;
    }

    // A boss's summoning move calls its adds once it lands.
    if !attacker_handle.is_player()
        && let Some(db) = db
    {
        // whoever the boss is fighting: its target, else its most hated, else
        // the move's target unless that's the boss itself (a self-cast move)
        let target = {
            let a = attacker_handle.character.read().await;
            [
                a.chara.current_target,
                a.hate.most_hated().unwrap_or(0),
                defender_actor_id,
            ]
            .into_iter()
            .find(|&t| t != 0 && t != attacker_actor_id)
            .unwrap_or(0)
        };
        crate::runtime::summon::on_move(
            attacker_actor_id,
            command.id,
            target,
            registry,
            world,
            zone,
            db,
            lua,
        )
        .await;
    }

    // Raise: back on their feet after the row lands.
    if revives {
        for hit in &hits {
            apply_revive(hit.target_actor_id, registry, world, zone).await;
        }
    }

    // #28 S3.3 — HP/TP wire sync (see the auto-attack arm). The attacker
    // re-sync is unconditional for players: costs drain even on a miss.
    for hit in &hits {
        if hit.target_actor_id != attacker_actor_id && (hit.damage > 0 || hit.healed) {
            broadcast_state_quickly(registry, world, zone, hit.target_actor_id).await;
        }
    }
    if attacker_handle.is_player()
        || attacker_pools_moved
        || hits
            .iter()
            .any(|h| h.target_actor_id == attacker_actor_id && h.healed)
    {
        broadcast_state_quickly(registry, world, zone, attacker_actor_id).await;
    }

    for hit in &hits {
        if hit.target_actor_id == attacker_actor_id {
            continue;
        }
        die_if_defender_fell(
            hit.target_actor_id,
            Some(attacker_actor_id),
            registry,
            world,
            zone,
            lua,
            db,
        )
        .await;
    }

    // Self-destruct spends the monster that uses it: once the blast lands,
    // the bomb falls. Nobody gets the kill.
    if !attacker_handle.is_player() && self_destructs(command) {
        attacker_handle.character.write().await.chara.hp = 0;
        die_if_defender_fell(attacker_actor_id, None, registry, world, zone, lua, db).await;
    }
}

/// A move that KOs its own user when it lands (the bomb's Self-destruct,
/// both of its command rows).
pub(crate) fn self_destructs(command: &BattleCommand) -> bool {
    command.name == "self_destruct"
}

/// pmeteor `CommandResultX01PacketCommand.Attack` — the synthetic
/// command id retail stamps on every auto-attack result row
/// (`/Command/Game/AttackCommand`; byte-confirmed in
/// `combat_skills.pcapng` record #3, cmd 0x5658).
pub(crate) const AUTO_ATTACK_COMMAND_ID: u16 = 22104;

/// Move the counter rows (`AddHitAction`: Vengeance, Shock Spikes,
/// Stygian Spikes) a defender's hooks added since `from` out of the
/// attacker's rows. Inside the attacker's packet the client names the
/// attacker as the one countering ("The wild hog hits the wild hog", #937);
/// they go out in their own packet from `owner` instead.
fn take_counters(
    rows: &mut Vec<crate::status::script::HookRow>,
    from: usize,
    owner: u32,
    out: &mut Vec<(u32, CommandResult)>,
) {
    use crate::status::script::HookRowKind;
    let mut i = from.min(rows.len());
    while i < rows.len() {
        if rows[i].kind == HookRowKind::Hit {
            let row = rows.remove(i);
            out.push((owner, row.to_result(owner)));
        } else {
            i += 1;
        }
    }
}

/// Send each counter as its own result, with the status owner as actor.
/// Animation and command 0, like the other rows that aren't an action of
/// their own: a swing would play on the owner at every hit, over their own
/// weapon skill or a Spikes caster's casting pose.
async fn broadcast_counters(
    counters: Vec<(u32, CommandResult)>,
    registry: &ActorRegistry,
    world: &WorldManager,
    zone: &Arc<RwLock<Zone>>,
) {
    for (owner, row) in counters {
        broadcast_results(
            owner,
            0,
            0,
            std::slice::from_ref(&row),
            registry,
            world,
            zone,
        )
        .await;
    }
}

async fn broadcast_results(
    source_actor_id: u32,
    battle_animation: u32,
    command_id: u16,
    results: &[CommandResult],
    registry: &ActorRegistry,
    world: &WorldManager,
    zone: &Arc<RwLock<Zone>>,
) {
    if results.is_empty() {
        return;
    }
    let wire: Vec<tx::actor_battle::CommandResult> =
        results.iter().map(battle_result_to_wire).collect();
    let mut offset = 0;
    while offset < wire.len() {
        // pmeteor container choice: X01 for the single-row case (what
        // retail ships per skill press / swing), X10 up to 10 rows,
        // X18 beyond.
        let remaining = wire.len() - offset;
        let sub = if remaining == 1 {
            let row = &wire[offset];
            offset += 1;
            tx::actor_battle::build_command_result_x01(
                source_actor_id,
                battle_animation,
                command_id,
                row,
            )
        } else if remaining <= 10 {
            tx::actor_battle::build_command_result_x10(
                source_actor_id,
                battle_animation,
                command_id,
                &wire,
                &mut offset,
            )
        } else {
            tx::actor_battle::build_command_result_x18(
                source_actor_id,
                battle_animation,
                command_id,
                &wire,
                &mut offset,
            )
        };
        let bytes = sub.to_bytes();
        // The acting player must SEE their own result —
        // `broadcast_around_actor` excludes the source (same bug class
        // as the draw trio, quest_apply.rs). The helper stamps the
        // session id into the target_id (proxy drop rule). (#28 S0.6.)
        send_to_self_if_player(registry, world, source_actor_id, bytes.clone()).await;
        broadcast_around_actor(world, registry, zone, source_actor_id, bytes).await;
    }
}

/// One `charaWork/stateAtQuicklyForAll` bundle for the actor's current
/// pools — self-send (the player's own HP/MP/TP gauges) + in-zone
/// broadcast (nameplate + content-roster HP bars). pmeteor drives the
/// same wire from `Character.PostUpdate`'s `HpTpMp` update flag; the
/// resolve fns call this after any pool change. (#28 S3.3.)
async fn broadcast_state_quickly(
    registry: &ActorRegistry,
    world: &WorldManager,
    zone: &Arc<RwLock<Zone>>,
    actor_id: u32,
) {
    let Some(handle) = registry.get(actor_id).await else {
        return;
    };
    let (hp, hp_max, mp, mp_max, tp) = {
        let c = handle.character.read().await;
        (
            c.chara.hp.max(0) as u16,
            c.chara.max_hp.max(0) as u16,
            c.chara.mp.max(0) as u16,
            c.chara.max_mp.max(0) as u16,
            c.chara.tp,
        )
    };
    for sub in tx::actor::build_chara_state_at_quickly_for_all(actor_id, hp, hp_max, mp, mp_max, tp)
    {
        let bytes = sub.to_bytes();
        send_to_self_if_player(registry, world, actor_id, bytes.clone()).await;
        broadcast_around_actor(world, registry, zone, actor_id, bytes).await;
    }
}

fn event_tag(event: &BattleEvent) -> &'static str {
    match event {
        BattleEvent::Engage { .. } => "engage",
        BattleEvent::Disengage { .. } => "disengage",
        BattleEvent::Spawn { .. } => "spawn",
        BattleEvent::Die { .. } => "die",
        BattleEvent::Despawn { .. } => "despawn",
        BattleEvent::RecalcStats { .. } => "recalc",
        _ => "other",
    }
}

fn battle_result_to_wire(
    r: &crate::battle::command::CommandResult,
) -> tx::actor_battle::CommandResult {
    tx::actor_battle::CommandResult {
        target_id: r.target_actor_id,
        hit_num: r.hit_num,
        sub_command: 0,
        hit_effect: r.effect_id,
        mitigated_amount: r.amount_mitigated as u32,
        amount: r.amount as u32,
        command_type: r.command_type.bits() as u8,
        animation_id: r.animation,
        worldmaster_text_id: r.world_master_text_id,
        param: r.param as u32,
        action_property: r.action_property as u8,
    }
}

// ---------------------------------------------------------------------------
// Inventory events
// ---------------------------------------------------------------------------

pub async fn dispatch_inventory_event(
    event: &InventoryEvent,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    catalogs: &std::sync::Arc<crate::lua::Catalogs>,
) {
    match event {
        // ---- DB mutations --------------------------------------------------
        InventoryEvent::DbAdd {
            owner_actor_id,
            item,
            item_package,
            slot,
        } => {
            if let Err(e) = db
                .add_item(*owner_actor_id, item.unique_id, *item_package, *slot)
                .await
            {
                tracing::warn!(owner = owner_actor_id, err = %e, "inventory: add_item failed");
            }
        }
        InventoryEvent::DbRemove {
            owner_actor_id,
            server_item_id,
        } => {
            if let Err(e) = db.remove_item(*owner_actor_id, *server_item_id).await {
                tracing::warn!(
                    owner = owner_actor_id,
                    iid = server_item_id,
                    err = %e,
                    "inventory: remove_item failed",
                );
            }
        }
        InventoryEvent::DbQuantity {
            owner_actor_id,
            server_item_id,
            quantity,
        } => {
            if let Err(e) = db
                .set_quantity(*owner_actor_id, *server_item_id, *quantity)
                .await
            {
                tracing::warn!(iid = server_item_id, err = %e, "inventory: set_quantity failed");
            }
        }
        InventoryEvent::DbPositions {
            owner_actor_id,
            item_package,
            updates,
        } => {
            if let Err(e) = db
                .update_item_positions(*owner_actor_id, *item_package, updates)
                .await
            {
                tracing::warn!(err = %e, "inventory: update_item_positions failed");
            }
        }
        InventoryEvent::DbEquip {
            owner_actor_id,
            equip_slot,
            unique_item_id,
        } => {
            let class_id = resolve_current_class_id(registry, *owner_actor_id).await;
            let is_undergarment = *equip_slot == crate::actor::player::SLOT_UNDERSHIRT
                || *equip_slot == crate::actor::player::SLOT_UNDERGARMENT;
            match db
                .equip_item(
                    *owner_actor_id,
                    class_id,
                    *equip_slot,
                    *unique_item_id,
                    is_undergarment,
                )
                .await
            {
                Ok(()) => apply_recalc_stats(registry, world, catalogs, db, *owner_actor_id).await,
                Err(e) => tracing::warn!(
                    owner = owner_actor_id,
                    slot = equip_slot,
                    err = %e,
                    "inventory: equip_item failed",
                ),
            }
        }
        InventoryEvent::DbUnequip {
            owner_actor_id,
            equip_slot,
        } => {
            let class_id = resolve_current_class_id(registry, *owner_actor_id).await;
            match db
                .unequip_item(*owner_actor_id, class_id, *equip_slot)
                .await
            {
                Ok(()) => apply_recalc_stats(registry, world, catalogs, db, *owner_actor_id).await,
                Err(e) => tracing::warn!(
                    owner = owner_actor_id,
                    slot = equip_slot,
                    err = %e,
                    "inventory: unequip_item failed",
                ),
            }
        }

        // ---- Packet emissions ---------------------------------------------
        InventoryEvent::PacketBeginChange { owner_actor_id } => {
            send_inventory_packet(
                registry,
                world,
                *owner_actor_id,
                tx::actor_inventory::build_inventory_begin_change(*owner_actor_id, false),
            )
            .await;
        }
        InventoryEvent::PacketEndChange { owner_actor_id } => {
            send_inventory_packet(
                registry,
                world,
                *owner_actor_id,
                tx::actor_inventory::build_inventory_end_change(*owner_actor_id),
            )
            .await;
        }
        InventoryEvent::PacketSetBegin {
            owner_actor_id,
            capacity,
            code,
        } => {
            send_inventory_packet(
                registry,
                world,
                *owner_actor_id,
                tx::actor_inventory::build_inventory_set_begin(*owner_actor_id, *capacity, *code),
            )
            .await;
        }
        InventoryEvent::PacketSetEnd { owner_actor_id } => {
            send_inventory_packet(
                registry,
                world,
                *owner_actor_id,
                tx::actor_inventory::build_inventory_set_end(*owner_actor_id),
            )
            .await;
        }
        InventoryEvent::PacketItems {
            owner_actor_id,
            items,
        } => {
            let Some(client) = resolve_client(registry, world, *owner_actor_id).await else {
                return;
            };
            let mut offset = 0usize;
            while offset < items.len() {
                let remaining = items.len() - offset;
                let sub = if remaining >= 64 {
                    tx::actor_inventory::build_inventory_list_x64(
                        *owner_actor_id,
                        items,
                        &mut offset,
                    )
                } else if remaining >= 32 {
                    tx::actor_inventory::build_inventory_list_x32(
                        *owner_actor_id,
                        items,
                        &mut offset,
                    )
                } else if remaining >= 16 {
                    tx::actor_inventory::build_inventory_list_x16(
                        *owner_actor_id,
                        items,
                        &mut offset,
                    )
                } else if remaining >= 8 {
                    tx::actor_inventory::build_inventory_list_x08_n(
                        *owner_actor_id,
                        items,
                        &mut offset,
                    )
                } else {
                    let sub = tx::actor_inventory::build_inventory_list_x01(
                        *owner_actor_id,
                        &items[offset],
                    );
                    offset += 1;
                    sub
                };
                client.send_bytes(sub.to_bytes()).await;
            }
        }
        InventoryEvent::PacketModifierFrame {
            owner_actor_id,
            items,
        } => {
            let Some(client) = resolve_client(registry, world, *owner_actor_id).await else {
                return;
            };
            for sub in
                tx::actor_inventory::build_mass_set_item_modifier_frame(*owner_actor_id, items)
            {
                client.send_bytes(sub.to_bytes()).await;
            }
        }
        InventoryEvent::PacketRemoveSlots {
            owner_actor_id,
            slots,
        } => {
            let Some(client) = resolve_client(registry, world, *owner_actor_id).await else {
                return;
            };
            let mut offset = 0usize;
            while offset < slots.len() {
                let remaining = slots.len() - offset;
                let sub = if remaining >= 64 {
                    tx::actor_inventory::build_inventory_remove_x64(
                        *owner_actor_id,
                        slots,
                        &mut offset,
                    )
                } else if remaining >= 32 {
                    tx::actor_inventory::build_inventory_remove_x32(
                        *owner_actor_id,
                        slots,
                        &mut offset,
                    )
                } else if remaining >= 16 {
                    tx::actor_inventory::build_inventory_remove_x16(
                        *owner_actor_id,
                        slots,
                        &mut offset,
                    )
                } else if remaining >= 8 {
                    tx::actor_inventory::build_inventory_remove_x08(
                        *owner_actor_id,
                        slots,
                        &mut offset,
                    )
                } else {
                    let sub = tx::actor_inventory::build_inventory_remove_x01(
                        *owner_actor_id,
                        slots[offset],
                    );
                    offset += 1;
                    sub
                };
                client.send_bytes(sub.to_bytes()).await;
            }
        }
        InventoryEvent::PacketLinkedSingle {
            owner_actor_id,
            position,
            item,
        } => {
            send_inventory_packet(
                registry,
                world,
                *owner_actor_id,
                tx::actor_inventory::build_linked_item_list_x01(
                    *owner_actor_id,
                    *position,
                    item.as_ref(),
                ),
            )
            .await;
        }
        InventoryEvent::PacketLinkedMany {
            owner_actor_id,
            items,
        } => {
            let Some(client) = resolve_client(registry, world, *owner_actor_id).await else {
                return;
            };
            let mut offset = 0usize;
            while offset < items.len() {
                let remaining = items.len() - offset;
                let sub = if remaining >= 64 {
                    tx::actor_inventory::build_linked_item_list_x64(
                        *owner_actor_id,
                        items,
                        &mut offset,
                    )
                } else if remaining >= 32 {
                    tx::actor_inventory::build_linked_item_list_x32(
                        *owner_actor_id,
                        items,
                        &mut offset,
                    )
                } else if remaining >= 16 {
                    tx::actor_inventory::build_linked_item_list_x16(
                        *owner_actor_id,
                        items,
                        &mut offset,
                    )
                } else if remaining >= 8 {
                    tx::actor_inventory::build_linked_item_list_x08(
                        *owner_actor_id,
                        items,
                        &mut offset,
                    )
                } else {
                    let (position, item) = &items[offset];
                    let sub = tx::actor_inventory::build_linked_item_list_x01(
                        *owner_actor_id,
                        *position,
                        Some(item),
                    );
                    offset += 1;
                    sub
                };
                client.send_bytes(sub.to_bytes()).await;
            }
        }
    }
}

async fn resolve_client(
    registry: &ActorRegistry,
    world: &WorldManager,
    owner_actor_id: u32,
) -> Option<crate::data::ClientHandle> {
    let handle = registry.get(owner_actor_id).await?;
    world.client(handle.session_id).await
}

async fn send_inventory_packet(
    registry: &ActorRegistry,
    world: &WorldManager,
    owner_actor_id: u32,
    sub: common::subpacket::SubPacket,
) {
    if let Some(client) = resolve_client(registry, world, owner_actor_id).await {
        client.send_bytes(sub.to_bytes()).await;
    }
}

/// Resolve the `class_id` Player currently has equipped (or 0 for NPCs).
/// Mirrors the C# `player.charaWork.parameterSave.state_mainSkill[0]` lookup
/// that `Database.EquipItem/UnequipItem` feeds as the `classId` column.
async fn resolve_current_class_id(registry: &ActorRegistry, owner_actor_id: u32) -> u8 {
    let Some(handle) = registry.get(owner_actor_id).await else {
        return 0;
    };
    let chara = handle.character.read().await;
    if chara.chara.current_job != 0 {
        chara.chara.current_job as u8
    } else {
        chara.chara.class as u8
    }
}

// ---------------------------------------------------------------------------
// Area events
// ---------------------------------------------------------------------------

pub async fn dispatch_area_event(
    event: &AreaEvent,
    registry: &ActorRegistry,
    world: &WorldManager,
    zone: &Arc<RwLock<Zone>>,
) {
    match event {
        AreaEvent::BroadcastAroundActor {
            source_actor_id,
            payload,
            ..
        } => {
            broadcast_around_actor(world, registry, zone, *source_actor_id, payload.clone()).await;
        }
        AreaEvent::WeatherChange {
            area_id,
            weather_id,
            transition_time,
            target_actor_id,
            zone_wide,
        } => {
            // Per-recipient target stamp — untargeted subpackets are
            // dropped by the world-server proxy fan-out.
            let payload = tx::build_set_weather(*area_id, *weather_id, *transition_time).to_bytes();
            if let (Some(aid), false) = (target_actor_id, zone_wide) {
                if let Some(handle) = registry.get(*aid).await
                    && let Some(client) = world.client(handle.session_id).await
                {
                    let mut bytes = payload;
                    common::subpacket::SubPacket::stamp_target_id_if_zero(
                        &mut bytes,
                        handle.session_id,
                    );
                    client.send_bytes(bytes).await;
                }
            } else {
                // Zone-wide — queue to every player in this zone.
                let players = registry.actors_in_zone(*area_id).await;
                for p in players {
                    if !p.is_player() {
                        continue;
                    }
                    if let Some(client) = world.client(p.session_id).await {
                        let mut bytes = payload.clone();
                        common::subpacket::SubPacket::stamp_target_id_if_zero(
                            &mut bytes,
                            p.session_id,
                        );
                        client.send_bytes(bytes).await;
                    }
                }
            }
        }
        AreaEvent::ActorAdded { area_id, actor_id } => {
            // Fan the Npc::GetSpawnPackets bundle to every Player
            // within 50 yalms. Uses the zone's spatial grid — no
            // broadcast when the actor being added *is* the player
            // themselves (they'll get a self-spawn via a separate
            // zone-in flow).
            spawn_bundle_fanout(world, registry, zone, *area_id, *actor_id).await;
        }
        AreaEvent::ActorRemoved {
            area_id: _,
            actor_id,
        } => {
            // Broadcast RemoveActor to nearby players. The grid has
            // already dropped the projection; we reach around it via
            // broadcast_around_actor's 50-yalm neighbour set using the
            // actor's last-known cell. The broadcast helper is happy
            // with a missing actor (falls back to no-op).
            let packet = tx::actor::build_remove_actor(*actor_id);
            broadcast_around_actor(world, registry, zone, *actor_id, packet.to_bytes()).await;
        }
        AreaEvent::ActorMoved { .. }
        | AreaEvent::DirectorCreated { .. }
        | AreaEvent::DirectorDeleted { .. }
        | AreaEvent::ContentAreaCreated { .. }
        | AreaEvent::ContentAreaDeleted { .. }
        | AreaEvent::SpawnActor { .. } => {
            tracing::debug!(?event, "area event (observability-only)");
        }
    }
}

/// Pump the full actor-spawn bundle to every Player within
/// BROADCAST_RADIUS of `actor_id`. Mirrors C# `Npc::GetSpawnPackets`:
/// AddActor + Speed + SpawnPosition + **Appearance** + Name + State +
/// **SubState** + **StatusAll** + **Icon** + IsZoning. Without the
/// starred packets the client's `DepictionJudge:judgeNameplate` Lua
/// tries to read appearance/status fields that are still nil on the
/// neighbouring actor and crashes ~10s after zone-in. ScriptBind
/// (0x00CC ActorInstantiate) is still deferred — it needs the full
/// LuaParam bind list and is a follow-up once Lua wire-up for
/// broadcast spawns lands.
pub(crate) async fn spawn_bundle_fanout(
    world: &WorldManager,
    registry: &ActorRegistry,
    zone: &Arc<RwLock<Zone>>,
    _area_id: u32,
    actor_id: u32,
) {
    let Some(handle) = registry.get(actor_id).await else {
        return;
    };
    // Snapshot the character's base + appearance state for the spawn
    // bundle. Holding the read lock across the whole snapshot keeps
    // the fields consistent (position + appearance + status together).
    let (name, state, display_name_id, position, rotation, model_id, appearance_ids) = {
        let c = handle.character.read().await;
        (
            c.base.display_name().to_string(),
            c.base.current_main_state as u8,
            c.base.display_name_id,
            c.base.position(),
            c.base.rotation,
            c.chara.model_id,
            c.chara.appearance_ids,
        )
    };
    let packets = [
        tx::actor::build_add_actor(actor_id, 0).to_bytes(),
        tx::actor::build_set_actor_speed_default(actor_id).to_bytes(),
        // Target = the actor's own id and spawn type 0 (FADEIN), as for every
        // NPC (`send_zone_in_bundle`, Meteor `Npc.GetSpawnPackets`). The -1
        // target is the receiving player's OWN avatar, and type 1
        // (PLAYERWAKE) the own-avatar warp-in; neither belongs on someone
        // else's spawn, which every nearby player got whenever another
        // player zoned in or warped close by.
        tx::actor::build_set_actor_position(
            actor_id,
            actor_id as i32,
            position.x,
            position.y,
            position.z,
            rotation,
            0,
            false,
        )
        .to_bytes(),
        tx::actor::build_set_actor_appearance(actor_id, model_id, &appearance_ids).to_bytes(),
        tx::actor::build_set_actor_name(actor_id, display_name_id, &name).to_bytes(),
        tx::actor::build_set_actor_state(actor_id, state, 0).to_bytes(),
        tx::actor::build_set_actor_sub_state(actor_id, 0, 0, 0, 0, 0, 0).to_bytes(),
        tx::actor::build_set_actor_status_all(actor_id, &[0u16; 20]).to_bytes(),
        tx::actor::build_set_actor_icon(actor_id, crate::gm_tags::icon(actor_id)).to_bytes(),
        tx::actor::build_set_actor_is_zoning(actor_id, false).to_bytes(),
    ];
    for bytes in packets {
        broadcast_around_actor(world, registry, zone, actor_id, bytes).await;
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

pub(crate) async fn broadcast_to_neighbours(
    world: &WorldManager,
    registry: &ActorRegistry,
    source_actor_id: u32,
    packet_bytes: Vec<u8>,
) {
    let Some(handle) = registry.get(source_actor_id).await else {
        return;
    };
    let Some(zone) = world.zone(handle.zone_id).await else {
        return;
    };
    broadcast_around_actor(world, registry, &zone, source_actor_id, packet_bytes).await;
}

// The pool appliers report whether the value actually moved — clamping
// at full HP / empty TP returns `false` so idle-at-rest actors produce
// zero wire traffic from the regen tick.

pub(crate) async fn apply_hp_delta(registry: &ActorRegistry, actor_id: u32, delta: i32) -> bool {
    let Some(handle) = registry.get(actor_id).await else {
        return false;
    };
    let mut c = handle.character.write().await;
    let before = c.chara.hp;
    c.add_hp(delta);
    c.chara.hp != before
}

pub(crate) async fn apply_mp_delta(registry: &ActorRegistry, actor_id: u32, delta: i32) -> bool {
    let Some(handle) = registry.get(actor_id).await else {
        return false;
    };
    let mut c = handle.character.write().await;
    let before = c.chara.mp;
    c.add_mp(delta);
    c.chara.mp != before
}

pub(crate) async fn apply_tp_delta(registry: &ActorRegistry, actor_id: u32, delta: i32) -> bool {
    let Some(handle) = registry.get(actor_id).await else {
        return false;
    };
    let mut c = handle.character.write().await;
    let before = c.chara.tp;
    c.add_tp(delta);
    c.chara.tp != before
}

/// Pool-tick → client sync. The Hp/Mp/TpTick arms previously mutated
/// memory only, leaving the client's gauges frozen until an unrelated
/// pool broadcast fired. Resolve the owner's zone and ride the same
/// `charaWork/stateAtQuicklyForAll` bundle the battle resolve fns use
/// (pmeteor `Character.PostUpdate`'s HpTpMp update flag).
pub(crate) async fn sync_pools_after_tick(
    registry: &ActorRegistry,
    world: &WorldManager,
    actor_id: u32,
) {
    let Some(handle) = registry.get(actor_id).await else {
        return;
    };
    let Some(zone) = world.zone(handle.zone_id).await else {
        return;
    };
    broadcast_state_quickly(registry, world, &zone, actor_id).await;
}

/// Recompute HP/MP pools from the modifier map, then — for Players — run
/// the four-stage stat pipeline (reset → baseline → gear sum → derivation).
/// Dispatched from both `StatusEvent::RecalcStats` and the equip/unequip
/// arms of `dispatch_inventory_event`.
///
/// **Player pipeline ordering is load-bearing:**
///   1. [`Character::reset_player_bonus_stats`] — zeroes primaries +
///      Hp/Mp/Tp + derived secondaries so the pipeline is idempotent.
///      Without this, unequipping gear would never remove its stat
///      contributions (gear_sum uses `add`).
///   2. [`Character::apply_player_stat_baseline`] — class+level seeded
///      placeholder (real per-level curves not reversed). Seeds the
///      primaries freshly since step 1 zeroed them.
///   3. [`Character::apply_player_gear_stats`] — sums paramBonus from
///      currently-equipped items, mapping `paramBonusType -
///      15001 → Modifier` per the decoder in `actor/modifier.rs`.
///      Equipment comes from a DB roundtrip; the catalog from the
///      `Catalogs::items` reader installed at boot.
///   4. [`Character::apply_player_stat_derivation`] — STR→Attack,
///      VIT→Defense, etc.
///
/// For Players, a post-pipeline diff of the four pool values drives the
/// `charaWork/stateAtQuicklyForAll` broadcast — if any of hp/hpMax/mp/mpMax
/// changed, both the owner and neighbor clients receive the bundle so
/// nameplate HP bars and the self-HUD stay in sync with the new gear
/// pool. Unchanged recalcs (status-effect tick routed through
/// `StatusEvent::RecalcStats`, for example) produce no wire traffic.
/// A status effect's script hook. `onGain` runs the effect's Lua and puts
/// the modifier changes it makes on the owner; `onLose` takes them back off
/// (the scripts' own `onLose` only mirrors `onGain`). The `RecalcStats` the
/// container queues next refreshes the derived numbers. `onTick` scripts
/// aren't run yet; Regen/Refresh/Regain/DoT ticks come from the modifiers.
#[allow(clippy::too_many_arguments)]
async fn apply_status_script(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    catalogs: &std::sync::Arc<crate::lua::Catalogs>,
    owner_actor_id: u32,
    status_effect_id: u32,
    function_name: &str,
    effect: crate::status::script::EffectView,
) {
    let Some(handle) = registry.get(owner_actor_id).await else {
        return;
    };
    // A player's saved effects follow every gain and loss (the container
    // already has the change when its Lua call goes out), so a crash or a
    // dropped connection doesn't lose them or bring back ended ones.
    if handle.is_player() && matches!(function_name, "onGain" | "onLose") {
        let entries = handle.character.read().await.status_effects.to_db_entries();
        if let Err(e) = db
            .save_player_status_effects(owner_actor_id, &entries)
            .await
        {
            tracing::warn!(owner = owner_actor_id, err = %e, "status: save_player_status_effects failed");
        }
    }
    match function_name {
        // "onRestore": an effect brought back at login runs its onGain for
        // the stat changes, before the client is in to hear about speed.
        "onGain" | "onRestore" => {
            let Some(name) = catalogs
                .status_effects
                .read()
                .ok()
                .and_then(|m| m.get(&status_effect_id).map(|d| d.name.clone()))
            else {
                return;
            };
            let root = catalogs
                .script_root
                .read()
                .map(|r| r.clone())
                .unwrap_or_default();
            let owner = {
                let mut c = handle.character.write().await;
                // Speed effects multiply MovementSpeed (Heavy 0.8x, Quick
                // 1.25x); an unset mod means the default run speed, so give
                // them that to multiply.
                if c.chara
                    .mods
                    .get(crate::actor::modifier::Modifier::MovementSpeed)
                    <= 0.0
                {
                    c.chara.mods.set(
                        crate::actor::modifier::Modifier::MovementSpeed,
                        f64::from(tx::actor::SPEED_DEFAULT_RUN),
                    );
                }
                crate::status::script::OwnerView {
                    mods: c.chara.mods.clone(),
                    level: c.chara.level,
                    max_hp: c.chara.max_hp as i32,
                    max_mp: c.chara.max_mp as i32,
                    status_ids: Vec::new(),
                    traits: c.traits.clone(),
                    equipped: c.equipped_by_slot.clone(),
                }
            };
            let outcome = match crate::status::script::run_on_gain(&root, &name, &owner, effect) {
                Ok(o) => o,
                Err(e) => {
                    tracing::warn!(owner = owner_actor_id, effect = %name, error = %e, "status onGain failed");
                    return;
                }
            };
            tracing::debug!(
                owner = owner_actor_id,
                effect = %name,
                mods = ?outcome.mod_deltas,
                hp = outcome.hp,
                "status onGain"
            );
            handle
                .character
                .write()
                .await
                .apply_status_mods(status_effect_id, outcome.mod_deltas);
            if function_name == "onRestore" {
                // Zone-in sends the bands from the live MovementSpeed mod.
                let mut c = handle.character.write().await;
                c.speed_sent = c.get_speed() / tx::actor::SPEED_DEFAULT_RUN;
                return;
            }
            sync_status_speed(registry, world, owner_actor_id).await;
            if outcome.hp != 0 {
                // A raised max HP has to land before the heal or the heal
                // clamps to the old max.
                apply_recalc_stats(registry, world, catalogs, db, owner_actor_id).await;
                if apply_hp_delta(registry, owner_actor_id, outcome.hp).await {
                    sync_pools_after_tick(registry, world, owner_actor_id).await;
                }
            }
        }
        "onTick" => {
            run_status_tick(
                registry,
                world,
                db,
                catalogs,
                owner_actor_id,
                status_effect_id,
            )
            .await;
        }
        "onLose" => {
            let mut c = handle.character.write().await;
            if c.status_mods.contains_key(&status_effect_id) {
                tracing::debug!(
                    owner = owner_actor_id,
                    effect = status_effect_id,
                    "status onLose: mods off"
                );
            }
            c.remove_status_mods(status_effect_id);
            drop(c);
            sync_status_speed(registry, world, owner_actor_id).await;
            if PROC_STATUSES.contains(&status_effect_id) {
                Box::pin(send_timing_flags(owner_actor_id, registry, world)).await;
            }
        }
        _ => {}
    }
}

/// Tell the client how fast its actor may move: 0 while Bind, Sleep, Stun
/// or Petrification hold it (pmeteor gates movement on PREVENT_MOVEMENT;
/// the player's own client drives its movement, so the bands have to say
/// so), else the MovementSpeed mod against the default run speed. Sent
/// only when it changes.
async fn sync_status_speed(registry: &ActorRegistry, world: &WorldManager, actor_id: u32) {
    let Some(handle) = registry.get(actor_id).await else {
        return;
    };
    let multiplier = {
        let mut c = handle.character.write().await;
        let m = if c
            .status_effects
            .has_by_flag(crate::status::StatusEffectFlags::PREVENT_MOVEMENT)
        {
            0.0
        } else {
            c.get_speed() / tx::actor::SPEED_DEFAULT_RUN
        };
        if (m - c.speed_sent).abs() < 1e-4 {
            return;
        }
        c.speed_sent = m;
        m
    };
    tracing::debug!(actor = actor_id, multiplier, "status: movement speed");
    let bytes = tx::actor::build_set_actor_speed_scaled(actor_id, multiplier).to_bytes();
    send_to_self_if_player(registry, world, actor_id, bytes.clone()).await;
    broadcast_to_neighbours(world, registry, actor_id, bytes).await;
}

/// An effect's `onTick` (pmeteor `StatusEffect.Update` → `CallLuaFunction
/// (owner, this, "onTick")`): Blissful Mind banking MP, Excruciate's crit
/// rate climbing, Rampage's stacks wearing off. Pool and modifier changes
/// land on the owner and stay with the effect; a `ReplaceEffect` swaps it.
async fn run_status_tick(
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
    catalogs: &std::sync::Arc<crate::lua::Catalogs>,
    owner_actor_id: u32,
    status_effect_id: u32,
) {
    let Some(handle) = registry.get(owner_actor_id).await else {
        return;
    };
    let root = catalogs
        .script_root
        .read()
        .map(|r| r.clone())
        .unwrap_or_default();
    let now_ms = (common::utils::unix_timestamp() as u64).saturating_mul(1000);
    let mut outbox = crate::status::StatusOutbox::new();
    let pools_moved = {
        let mut c = handle.character.write().await;
        if !c.is_alive() {
            return;
        }
        let side = crate::status::hooks::HookSide::of(&c);
        let Some(e) = side.effects.iter().find(|e| e.id == status_effect_id) else {
            return;
        };
        let call = crate::status::script::HookCall {
            hook: "onTick",
            effect_name: &e.name,
            effect: e.view,
            owner: &side.actor,
            other: None,
            owner_acts: true,
            skill: crate::status::script::HookSkill::default(),
            action: None,
        };
        let o = match crate::status::script::run_hook(&root, &call) {
            Ok(Some(o)) => o,
            Ok(None) => return,
            Err(err) => {
                tracing::debug!(owner = owner_actor_id, effect = %e.name, error = %err, "status onTick failed");
                return;
            }
        };
        tracing::debug!(
            owner = owner_actor_id,
            effect = %e.name,
            mods = ?o.owner.mod_deltas,
            hp = o.owner.hp,
            mp = o.owner.mp,
            magnitude = o.effect.magnitude,
            extra = o.effect.extra,
            replace = ?o.replace.map(|r| r.status_id),
            "status onTick"
        );
        let r = crate::status::hooks::EffectResult {
            effect_id: status_effect_id,
            owner: o.owner,
            effect: o.effect,
            remove_self: o.remove_self,
            replace: o.replace,
        };
        let pools = r.owner.hp != 0 || r.owner.mp != 0 || r.owner.tp != 0;
        if let Some((old, rep)) = crate::status::hooks::apply_owner(&mut c, &r, &mut outbox) {
            let mut cmd = BattleCommand::new(0, "");
            cmd.status_id = rep.status_id;
            cmd.status_duration = rep.duration;
            cmd.status_magnitude = rep.magnitude;
            cmd.status_tier = rep.tier;
            let effect =
                catalog_status_effect(&cmd, owner_actor_id, Some(catalogs.as_ref()), now_ms);
            c.status_effects
                .replace_effect(old, effect, now_ms, &mut outbox);
            outbox.push(crate::status::StatusEvent::RecalcStats { owner_actor_id });
        }
        pools
    };
    if pools_moved {
        sync_pools_after_tick(registry, world, owner_actor_id).await;
    }
    for e in outbox.drain() {
        Box::pin(dispatch_status_event(&e, registry, world, db, catalogs)).await;
    }
}

async fn apply_recalc_stats(
    registry: &ActorRegistry,
    world: &WorldManager,
    catalogs: &std::sync::Arc<crate::lua::Catalogs>,
    db: &crate::database::Database,
    actor_id: u32,
) {
    recalc_stats(registry, world, catalogs, db, actor_id, true).await;
}

/// The rebuild for a player in the world, outside the status/equip events
/// (a GM changing a class's level): pools and level go out when they change.
pub(crate) async fn recalc_stats_now(
    registry: &ActorRegistry,
    world: &WorldManager,
    catalogs: &std::sync::Arc<crate::lua::Catalogs>,
    db: &crate::database::Database,
    actor_id: u32,
) {
    recalc_stats(registry, world, catalogs, db, actor_id, true).await;
}

/// The same rebuild for a player still logging in: the client isn't in the
/// world yet, so nothing is sent (the zone-in bundle carries the pools).
/// Login used to seed max HP/MP from the saved row and skip gear, so the
/// first status or equip change moved them.
pub(crate) async fn recalc_stats_at_login(
    registry: &ActorRegistry,
    world: &WorldManager,
    catalogs: &std::sync::Arc<crate::lua::Catalogs>,
    db: &crate::database::Database,
    actor_id: u32,
) {
    recalc_stats(registry, world, catalogs, db, actor_id, false).await;
}

async fn recalc_stats(
    registry: &ActorRegistry,
    world: &WorldManager,
    catalogs: &std::sync::Arc<crate::lua::Catalogs>,
    db: &crate::database::Database,
    actor_id: u32,
    broadcast: bool,
) {
    let Some(handle) = registry.get(actor_id).await else {
        return;
    };
    let is_player = handle.is_player();
    // Monster Mode: the player wears the monster's stats; the class,
    // gear and level pipeline would overwrite them. The player's own
    // stats come back from the snapshot when they turn back.
    if is_player && crate::runtime::monster_mode::is_transformed(actor_id) {
        return;
    }

    // Resolve the active class *before* taking the write lock — the
    // lookup itself reads the character, so holding a write lock for
    // the roundtrip would deadlock on the registry's own shared state.
    let class_id = if is_player {
        resolve_current_class_id(registry, actor_id).await
    } else {
        0
    };

    // Load equipment catalog ids from DB outside the write lock. `.ok()`
    // swallows the unlikely I/O error — an empty equipment set just
    // means gear_sum skips, baseline + derivation still produce usable
    // numbers.
    let equipped: std::collections::HashMap<u16, u32> = if is_player {
        db.load_equipped_catalog_ids(actor_id, class_id)
            .await
            .unwrap_or_default()
    } else {
        std::collections::HashMap::new()
    };
    let hq_slots: std::collections::HashSet<u16> = if is_player {
        db.load_equipped_hq_slots(actor_id, class_id)
            .await
            .unwrap_or_default()
    } else {
        std::collections::HashSet::new()
    };

    let mut param_changes: Vec<(usize, i16)> = Vec::new();
    let (pre_pools, post_pools, class_slot, main_skill_level) = {
        let mut c = handle.character.write().await;
        let pre = if is_player {
            Some((c.chara.hp, c.chara.max_hp, c.chara.mp, c.chara.max_mp))
        } else {
            None
        };
        if is_player {
            // Full Player pipeline — ordering load-bearing:
            //   1. reset — zeroes the pipeline's targets so the rest
            //      of the passes are idempotent.
            //   2. baseline — seeds primaries + Hp/Mp/Tp from class+
            //      level (seed-if-zero, so DB-persisted pool values
            //      survive the reset→baseline round-trip at login).
            //   3. gear_sum — additive paramBonus deltas from all slots.
            //   4. weapon_stats — Delay/AttackType/HitCount from main-
            //      hand (overrides any paramBonus HitCount); flat
            //      Attack/Parry from both hands stack.
            //   5. weapon_damage_power — main-hand `damagePower`
            //      stashed on Modifier::WeaponDamagePower for the
            //      auto-attack damage formula to read.
            //   6. derivation — STR → Attack, VIT → Defense, etc.
            //   7. recalculate_stats — project Hp/Mp mods onto the
            //      character's HP/MP pools and plant the HitCount=1
            //      h2h fallback if the weapon stage didn't set one.
            c.remove_trait_mods();
            c.reset_player_bonus_stats();
            c.apply_player_stat_baseline();
            crate::runtime::bonus_points::apply(&mut c);
            if let Ok(items) = catalogs.items.read() {
                c.apply_player_gear_stats(&items, &equipped);
                c.apply_player_hq_gear_stats(&items, &equipped, &hq_slots);
                c.apply_player_weapon_stats(&items, &equipped);
                c.apply_player_weapon_damage_power(&items, &equipped);
            }
            c.apply_player_stat_derivation();
            if let Ok(traits) = catalogs.battle_traits.read() {
                c.apply_traits(&traits);
            }
            c.apply_food_bonuses();
            c.apply_status_pipeline_mods();
        }
        c.recalculate_stats();
        let post = if is_player {
            Some((c.chara.hp, c.chara.max_hp, c.chara.mp, c.chara.max_mp))
        } else {
            None
        };
        // `chara.class` is the active class slot — same value
        // `state_main_skill[0]` stores on the DB side. `chara.level`
        // mirrors `skill_level[class]` and is what the baseline +
        // nameplate expect.
        let main_skill = c.chara.class.max(0) as u8;
        let main_skill_level = c.chara.level.max(1) as u16;
        // The character window's stats (generalParameter): keep the
        // copy the client has, and collect the slots that moved.
        if is_player {
            let new_params = c.player_general_parameter();
            let old_params = c.battle_temp.general_parameter;
            if broadcast {
                param_changes = (0..new_params.len())
                    .filter(|&i| new_params[i] != old_params[i])
                    .map(|i| (i, new_params[i]))
                    .collect();
            }
            c.battle_temp.general_parameter = new_params;
        }
        (pre, post, main_skill, main_skill_level)
    };

    // Stats go to the player only: other clients never show them.
    if !param_changes.is_empty() {
        for sub in
            crate::packets::send::actor::build_battle_parameter_changes(actor_id, &param_changes)
        {
            send_to_self_if_player(registry, world, actor_id, sub.to_bytes()).await;
        }
    }

    // Broadcast HP/MP if any of the four pool values changed. Gating
    // keeps no-op recalcs (e.g. status-effect tick reroute) quiet — a
    // Player standing still with no equip events fires ~0 bundles/sec.
    if let (Some(pre), Some(post)) = (pre_pools, post_pools)
        && broadcast
        && pre != post
    {
        let hp = post.0.max(0) as u16;
        let hp_max = post.1.max(0) as u16;
        let mp = post.2.max(0) as u16;
        let mp_max = post.3.max(0) as u16;
        // `tp` is read separately because it's on a different tick
        // lifecycle than HP/MP — if TP didn't change we still need a
        // value to fill the packet. Use the current snapshot.
        let tp = {
            let c = handle.character.read().await;
            c.chara.tp
        };
        let mut subs = crate::packets::send::actor::build_chara_state_at_quickly_for_all(
            actor_id, hp, hp_max, mp, mp_max, tp,
        );
        subs.extend(
            crate::packets::send::actor::build_player_state_at_quickly_for_all(
                actor_id,
                hp,
                hp_max,
                class_slot,
                main_skill_level,
            ),
        );
        for sub in subs {
            let bytes = sub.to_bytes();
            send_to_self_if_player(registry, world, actor_id, bytes.clone()).await;
            broadcast_to_neighbours(world, registry, actor_id, bytes).await;
        }
    }
}

// ---------------------------------------------------------------------------
// Death / revive
// ---------------------------------------------------------------------------

/// Inline-post-damage death check. Called from `resolve_auto_attack` /
/// `resolve_action` once the defender's write lock is released. If the
/// defender's HP crossed to 0 on this frame and they're not already in
/// the DEAD state, flip them into it and broadcast the wire change.
/// Idempotent — a double-invoke for the same actor is a cheap no-op.
///
/// `attacker_actor_id` and `lua` are threaded through for the
/// `onKillBNpc(player, quest, bnpc_class_id)` hook: when the defender
/// is a BattleNpc and the attacker is a Player, fire the hook once per
/// quest in the attacker's journal (Meteor's convention — scripts
/// filter by `bnpc_class_id` themselves).
/// Set an actor's main state and broadcast pmeteor's State-flag flush
/// TRIO: `0x0134 SetActorState` + `0x013C CommandResultX00` (anim
/// 0x72000062) + `0x0139 CommandResultX01` (anim 0x7C000062, command
/// 21001 Activate, one self-hit). The 1.x client keys its per-actor
/// combat presentation — draw/sheathe animation AND whether subsequent
/// battle actions/HP/death states are *applied visually* — off this
/// mode-change action, not the bare 0x0134. The live SEQ_005 run proved
/// it: every damage/HP/death packet reached the client (ws2_32 trace)
/// yet none rendered, and the one delta vs pmeteor's reference capture
/// is that pmeteor re-broadcasts this trio per NPC at engage while
/// garlemald shipped bare 0x0134s. Mirrors `quest_apply::
/// apply_change_state` (the player F-press path, which fixed the
/// identical invisible-draw bug in round 6). (Garlemald-Server #28.)
pub(crate) async fn emit_change_state_trio(
    actor_id: u32,
    main_state: u16,
    registry: &ActorRegistry,
    world: &WorldManager,
    zone: &Arc<RwLock<Zone>>,
) {
    let Some(handle) = registry.get(actor_id).await else {
        return;
    };
    {
        let mut c = handle.character.write().await;
        // A corpse must stay a corpse: a stale Engage/Disengage event
        // racing a death would otherwise stand the actor back up
        // client-side. Revival transitions out of DEAD via
        // `apply_revive`, which doesn't route through this helper.
        if c.base.current_main_state == crate::actor::MAIN_STATE_DEAD
            && main_state != crate::actor::MAIN_STATE_DEAD
        {
            return;
        }
        c.base.current_main_state = main_state;
        c.chara.new_main_state = main_state;
    }
    // Pre-warp content NPCs: keep the stored-state mutation, suppress
    // the wire broadcast — the client hasn't been sent those actors yet
    // (their spawn fan-out is deferred to the zone-in bundle, which
    // replays the stored state). Engages can't normally fire pre-warp
    // (the content script's battleStarted latch needs an engaged
    // player), so on those paths this is belt-and-braces parity with
    // the Lua ChangeState path that has always enforced it.
    for snap in world.all_sessions().await {
        if let Some(active) = snap.active_content_script.as_ref()
            && !active.warp_complete
            && snap
                .transient_director_members
                .get(&active.director_actor_id)
                .is_some_and(|roster| roster.contains(&actor_id))
        {
            tracing::debug!(
                actor = format!("0x{actor_id:08X}"),
                main_state,
                "state trio stored; broadcast suppressed (pre-warp content roster)",
            );
            return;
        }
    }
    let state_sub = tx::build_set_actor_state(actor_id, (main_state & 0xFF) as u8, 0);
    let x00 = tx::actor_battle::build_command_result_x00(actor_id, 0x7200_0062, 0);
    let x01 = tx::actor_battle::build_command_result_x01(
        actor_id,
        0x7C00_0062,
        21001,
        &tx::actor_battle::CommandResult {
            target_id: actor_id,
            hit_num: 1,
            hit_effect: 1,
            ..Default::default()
        },
    );
    let mut bytes = state_sub.to_bytes();
    bytes.extend(x00.to_bytes());
    bytes.extend(x01.to_bytes());
    send_to_self_if_player(registry, world, actor_id, bytes.clone()).await;
    let recipients = broadcast_around_actor(world, registry, zone, actor_id, bytes).await;
    tracing::debug!(
        actor = format!("0x{actor_id:08X}"),
        main_state,
        recipients,
        "state trio applied (0x134 + X00/X01)",
    );
}

/// A damage-over-time tick that took the last HP kills like a blow does
/// (pmeteor `Character.DelHP` → `Die`), and the kill is its caster's.
/// Returns whether the actor died here.
pub(crate) async fn die_if_tick_killed(
    actor_id: u32,
    source_actor_id: Option<u32>,
    registry: &ActorRegistry,
    world: &WorldManager,
    zone: &Arc<RwLock<Zone>>,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    db: Option<&Arc<crate::database::Database>>,
) -> bool {
    let Some(handle) = registry.get(actor_id).await else {
        return false;
    };
    let fell = {
        let c = handle.character.read().await;
        c.is_dead() && c.base.current_main_state != crate::actor::MAIN_STATE_DEAD
    };
    if fell {
        tracing::debug!(
            actor = actor_id,
            source = source_actor_id,
            "status: tick took the last HP"
        );
        die_if_defender_fell(actor_id, source_actor_id, registry, world, zone, lua, db).await;
    }
    fell
}

pub(crate) async fn die_if_defender_fell(
    defender_actor_id: u32,
    attacker_actor_id: Option<u32>,
    registry: &ActorRegistry,
    world: &WorldManager,
    zone: &Arc<RwLock<Zone>>,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    db: Option<&Arc<crate::database::Database>>,
) {
    // A Veracity leve's disguise struck by a player on that leve turns
    // into the target it hides; the struck beast is gone, so there is no
    // death to settle.
    if let (Some(attacker), Some(db)) = (attacker_actor_id, db)
        && crate::leve::battle::on_hit(attacker, defender_actor_id, registry, world, db, lua).await
    {
        return;
    }
    let Some(handle) = registry.get(defender_actor_id).await else {
        return;
    };
    let (is_dead_now, already_marked) = {
        let c = handle.character.read().await;
        (
            c.is_dead(),
            c.base.current_main_state == crate::actor::MAIN_STATE_DEAD,
        )
    };
    if !is_dead_now || already_marked {
        return;
    }
    let is_bnpc = matches!(
        handle.kind,
        crate::runtime::actor_registry::ActorKindTag::BattleNpc,
    );
    let (bnpc_class_id, mob_level) = if is_bnpc {
        let c = handle.character.read().await;
        (c.chara.actor_class_id, c.chara.level.max(1))
    } else {
        (0, 1)
    };

    apply_die(defender_actor_id, registry, world, zone, lua, db).await;

    // log_combat: a player's death, and what killed them (a monster by
    // class id, a player by id).
    if let Some(db) = db
        && matches!(
            handle.kind,
            crate::runtime::actor_registry::ActorKindTag::Player
        )
    {
        let killer = match attacker_actor_id {
            Some(id) => match registry.get(id).await {
                Some(a) if a.kind == crate::runtime::actor_registry::ActorKindTag::BattleNpc => {
                    a.character.read().await.chara.actor_class_id
                }
                Some(_) => id,
                None => 0,
            },
            None => 0,
        };
        if let Err(e) = db
            .log_combat(defender_actor_id, "death", killer, 0, handle.zone_id)
            .await
        {
            tracing::debug!(error = %e, "log_combat death");
        }
    }

    if !is_bnpc {
        return;
    }
    // Monster Mode: a transformed player's kills earn nothing — no leve,
    // seal, EXP or quest credit — and neither does finishing, after
    // letting go, a monster they fought as one.
    let no_rewards = attacker_actor_id
        .is_some_and(|a| crate::runtime::monster_mode::no_rewards(a, defender_actor_id));
    if no_rewards {
        crate::runtime::monster_mode::forget_fights(defender_actor_id);
        // The one reward of a monster's kill: Monster Points.
        if let (Some(killer), Some(db)) = (attacker_actor_id, db) {
            let now = common::utils::unix_timestamp() as u32;
            let points =
                crate::runtime::monster_mode::kill_reward(killer, bnpc_class_id, mob_level, now);
            crate::runtime::monster_points::award(killer, points, "kill", registry, world, db)
                .await;
        }
        return;
    }
    // A battle leve's target counts whoever landed the blow.
    crate::leve::battle::on_death(
        defender_actor_id,
        registry,
        world,
        db.map(|d| d.as_ref()),
        lua,
        crate::runtime::clock::server_now_ms(),
    )
    .await;
    // #28 S4.1 — the content-area kill gate fires from `apply_die`'s tail
    // (which this function just called with the same lua/db pair), so it
    // already covered this death — including ally killing blows, whose
    // attacker the gates below reject. A second call here was a proven
    // duplicate dispatch (today's live log fired the gate twice for the
    // third wolf, the second a resumed=0 no-op) and would double-resume
    // the director if the script ever re-parks on "battleComplete".
    let Some(attacker_id) = attacker_actor_id else {
        return;
    };
    let Some(attacker_handle) = registry.get(attacker_id).await else {
        return;
    };
    if !matches!(
        attacker_handle.kind,
        crate::runtime::actor_registry::ActorKindTag::Player,
    ) {
        return;
    }
    let Some(db_arc) = db else {
        // No DB in scope (test harness) — the runtime-command drain for
        // AddExp/QuestSetFlag/etc. needs it to persist state. Skip the
        // hook rather than emitting packets without persistence.
        return;
    };
    // log_combat: the kill, by the monster's class id and level.
    if let Err(e) = db_arc
        .log_combat(
            attacker_id,
            "kill",
            bnpc_class_id,
            i64::from(mob_level),
            handle.zone_id,
        )
        .await
    {
        tracing::debug!(error = %e, "log_combat kill");
    }

    // Grand Company seal reward — port of Meteor's "kill grants
    // seals" payout. Hook fires before the quest-hook chain so a
    // quest that consumes the kill (e.g. "kill 10 hectaeyes for
    // the Maelstrom") sees the post-reward seal balance if it
    // queries it. Approximation of retail's per-rank/per-dlvl
    // curve: `seals = mob_level` (clamped to [1, 100]); promotion
    // through the rank-cap table eventually reduces returns once
    // the player exceeds the mob level. The richer curve from
    // `BattleUtils.cs:GetEXPReward` is the follow-up.
    // The killer's party shares the kill: members close by get the
    // seals, the EXP (with the party modifier) and the quest kill credit,
    // as the killer does.
    let sharers = kill_sharers(&attacker_handle, defender_actor_id, registry, zone).await;
    crate::runtime::monster_mode::forget_fights(defender_actor_id);
    let party_size = sharers.len() as u32;
    for h in &sharers {
        award_grand_company_seals(h, mob_level, db_arc).await;
    }

    // Kill EXP — pmeteor pays it in the same death batch
    // (`BattleNpc.cs:376` → `BattleUtils.AddBattleBonusEXP`), and it
    // likewise fires before the quest-hook chain so `onKillBNpc` sees
    // the post-award EXP state. Tutorial-content kills are gated off
    // inside (their Lua already self-pays a fixed grant).
    for h in &sharers {
        award_battle_exp(
            h,
            defender_actor_id,
            mob_level,
            party_size,
            h.actor_id == attacker_id,
            registry,
            world,
            zone,
            db_arc,
            lua,
        )
        .await;
    }

    // Monster drops: the monster's list, rolled once, and its element's
    // shards and crystals (#516), each thing to a random player sharing
    // the kill.
    let (drop_list_id, monster_element) = {
        let c = handle.character.read().await;
        (c.chara.drop_list_id, c.chara.crystal_element)
    };
    let mut top_level = 0i16;
    for h in &sharers {
        top_level = top_level.max(h.character.read().await.chara.level);
    }
    let element = if crate::drops::crystals_allowed(top_level, mob_level) {
        let region_id = u32::from(zone.read().await.core.region_id);
        crate::drops::crystal_element(
            monster_element,
            world.zone_weather(handle.zone_id),
            region_id,
        )
    } else {
        0
    };
    let got = roll_kill_drops(drop_list_id, element, mob_level);
    award_drops(got, &sharers, registry, world, db_arc, lua).await;

    let Some(lua) = lua else {
        return;
    };
    for h in &sharers {
        crate::runtime::quest_hook::fire_on_kill_bnpc(
            h,
            lua,
            bnpc_class_id,
            registry,
            db_arc,
            world,
        )
        .await;
    }
}

/// How close (yalms) to a defeated monster a party member must be to
/// share the kill.
const KILL_SHARE_RANGE: f32 = 50.0;

/// Who shares a kill: the killer, then the members of their party who are
/// online, alive, in the same zone and content copy as the killer, and
/// within [`KILL_SHARE_RANGE`] of the monster. (Two copies of a duty stand
/// at the same coordinates, so the copy check matters; the killer's copy
/// is used because the dead monster may already have left the area.)
async fn kill_sharers(
    killer: &crate::runtime::actor_registry::ActorHandle,
    victim_id: u32,
    registry: &ActorRegistry,
    zone: &Arc<RwLock<Zone>>,
) -> Vec<crate::runtime::actor_registry::ActorHandle> {
    let mut out = vec![killer.clone()];
    let copy_of = |id: u32| async move { zone.read().await.core.instance_of(id) };
    let killer_copy = copy_of(killer.actor_id).await;
    let at = match registry.get(victim_id).await {
        Some(v) => {
            let c = v.character.read().await;
            (c.base.zone_id, c.base.position_x, c.base.position_z)
        }
        None => return out,
    };
    for m in crate::parties::others(killer.actor_id) {
        let Some(h) = registry.get(m).await else {
            continue;
        };
        if !h.is_player() || h.session_id == 0 || copy_of(m).await != killer_copy {
            continue;
        }
        // A party member in Monster Mode, or who fought this monster as
        // one, shares nothing.
        if crate::runtime::monster_mode::no_rewards(m, victim_id) {
            continue;
        }
        let near = {
            let c = h.character.read().await;
            c.is_alive()
                && c.base.zone_id == at.0
                && ((c.base.position_x - at.1).powi(2) + (c.base.position_z - at.2).powi(2)).sqrt()
                    <= KILL_SHARE_RANGE
        };
        if near {
            out.push(h);
        }
    }
    out
}

/// #28 S4.1 — the all-hostiles-dead gate for scripted content (the
/// SEQ_005 combat tutorial). Scans sessions for the one whose active
/// content roster (`transient_director_members[director]`) contains the
/// dead actor, counts roster members that are still-live hostiles
/// (`kind == BattleNpc` — Yda/Papalymo register as `Ally`, so only wolf
/// deaths move the count; `apply_die` flips the dying wolf to DEAD
/// before this runs, so it counts itself out), and on zero live fires
/// `SendSignal("battleComplete")` through
/// `quest_apply::apply_event_script_commands` with the owning player's
/// handle — byte-for-byte the same routing as the working F-press
/// `playerActive` resume, so the director's continuation (success
/// widgets → processEvent020_1 → StartSequence(10) → ContentFinished →
/// DoZoneChange) runs in the death-path call stack with full wire
/// access. Firing the signal with nothing parked is a logged no-op, and
/// the caller-side death-transition guards keep this single-fire per
/// death; signal scoping per player is deferred (single-player server —
/// `"battleComplete:" .. actorId` is the trivial multi-session upgrade).
/// Fire a named scheduler signal through the event bridge for a player
/// who owns an active content script — the tutorial-milestone twin of
/// `check_content_battle_complete`'s battleComplete dispatch. pmeteor's
/// emitters: `Player.OnAttack` → "playerAttack" (every swing),
/// `Character.AddTP` → "tpOver1000" (every accrual past 1000),
/// `WeaponSkillState.OnComplete` → "weaponskillUsed". Repeat fires with
/// nothing parked are logged no-ops (waitForSignal de-registers), and
/// the active-content gate keeps open-world combat off the scheduler.
/// (Garlemald-Server #28, tutorial tooltip chain.)
pub(crate) async fn fire_content_signal(
    player_actor_id: u32,
    signal: &str,
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    db: Option<&Arc<crate::database::Database>>,
) {
    let (Some(lua), Some(db)) = (lua, db) else {
        return;
    };
    let Some(handle) = registry.get(player_actor_id).await else {
        return;
    };
    if !handle.is_player() || handle.session_id == 0 {
        return;
    }
    let Some(session) = world.session(handle.session_id).await else {
        return;
    };
    if session.active_content_script.is_none() {
        return;
    }
    crate::runtime::quest_apply::apply_event_script_commands(
        &handle,
        vec![crate::lua::command::LuaCommand::SendSignal {
            name: signal.into(),
        }],
        registry,
        db,
        world,
        Some(lua),
    )
    .await;
}

pub(crate) async fn check_content_battle_complete(
    dead_actor_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Arc<crate::database::Database>,
    lua: &Arc<crate::lua::LuaEngine>,
) {
    for session in world.all_sessions().await {
        let Some(active) = session.active_content_script.as_ref() else {
            continue;
        };
        let Some(roster) = session
            .transient_director_members
            .get(&active.director_actor_id)
        else {
            continue;
        };
        if !roster.contains(&dead_actor_id) {
            continue;
        }
        let mut live = 0u32;
        for &member_id in roster {
            let Some(member) = registry.get(member_id).await else {
                continue;
            };
            if !matches!(
                member.kind,
                crate::runtime::actor_registry::ActorKindTag::BattleNpc,
            ) {
                continue;
            }
            let c = member.character.read().await;
            if c.base.current_main_state != crate::actor::MAIN_STATE_DEAD {
                live += 1;
            }
        }
        if live > 0 {
            return;
        }
        let Some(player) = registry.by_session(session.id).await else {
            return;
        };
        tracing::info!(
            session = session.id,
            dead = format!("0x{dead_actor_id:08X}"),
            director = format!("0x{:08X}", active.director_actor_id),
            "content battle complete — firing battleComplete through the event bridge",
        );
        // The DoW combat tutorials wait on in-fight milestones (a swing,
        // TP 1000, a weaponskill) before battleComplete. Yda and Papalymo
        // can finish the wolves first; battleComplete then found nothing
        // waiting and the tutorial hung on "use a weaponskill" with no
        // enemies left. Release any milestone still being waited on, in
        // order, so the director runs through to its battleComplete wait.
        for milestone in ["playerAttack", "tpOver1000", "weaponskillUsed"] {
            let waiting = lua
                .scheduler()
                .lock()
                .is_ok_and(|s| s.has_signal_waiter(milestone));
            if !waiting {
                continue;
            }
            tracing::info!(
                session = session.id,
                milestone,
                "content battle complete — releasing a pending fight milestone",
            );
            crate::runtime::quest_apply::apply_event_script_commands(
                &player,
                vec![crate::lua::command::LuaCommand::SendSignal {
                    name: milestone.into(),
                }],
                registry,
                db,
                world,
                Some(lua),
            )
            .await;
        }
        crate::runtime::quest_apply::apply_event_script_commands(
            &player,
            vec![crate::lua::command::LuaCommand::SendSignal {
                name: "battleComplete".into(),
            }],
            registry,
            db,
            world,
            Some(lua),
        )
        .await;
        return;
    }
}

/// A fallen monster's drops: its drop list (`crate::drops`) rolled once,
/// less the list's own shard and crystal rows and any seasonal rows whose
/// event isn't running (#667), and the shards and crystal
/// of `element` (#516; 0 drops none).
fn roll_kill_drops(drop_list_id: u32, element: u8, mob_level: i16) -> Vec<crate::drops::Drop> {
    let g = crate::gameplay::current();
    let entries = if drop_list_id == 0 {
        Vec::new()
    } else {
        crate::drops::in_season(
            &crate::drops::without_shards_and_crystals(&crate::drops::list(drop_list_id)),
            crate::seasonal::is_active,
        )
    };
    let mut got = crate::drops::roll(&entries, &g, |n| rand::random_range(0..n.max(1)));
    got.extend(crate::drops::roll_crystals(element, mob_level, &g, |n| {
        rand::random_range(0..n.max(1))
    }));
    got
}

/// Hand each of a kill's drops to a random player of `sharers`, telling
/// them all who got what. The client already prints "You obtain N gil." to
/// whoever gets gil, so that player gets no extra gil line; item lines go
/// to everyone.
pub(crate) async fn award_drops(
    got: Vec<crate::drops::Drop>,
    sharers: &[crate::runtime::actor_registry::ActorHandle],
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Arc<crate::database::Database>,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
) {
    if sharers.is_empty() {
        return;
    }
    for drop in got {
        let who = &sharers[rand::random_range(0..sharers.len())];
        let is_gil = matches!(drop, crate::drops::Drop::Gil(_));
        let line = match drop {
            crate::drops::Drop::Gil(gil) => {
                crate::runtime::quest_apply::apply_add_gil(
                    who.actor_id,
                    gil,
                    registry,
                    Some(world),
                    db,
                )
                .await;
                format!("obtains {gil} gil.")
            }
            crate::drops::Drop::Item {
                item_id,
                quantity,
                quality,
            } => {
                // A Unique item they already hold: gone for them, with
                // 40279; no reroll (#941, our choice).
                if crate::runtime::unique_items::skip_for(
                    db,
                    who.actor_id,
                    item_id,
                    registry,
                    Some(world),
                )
                .await
                {
                    continue;
                }
                crate::runtime::quest_apply::apply_add_item_quality(
                    who.actor_id,
                    crate::inventory::PKG_NORMAL,
                    item_id,
                    quantity,
                    quality,
                    registry,
                    Some(world),
                    db,
                )
                .await;
                let name = lua
                    .and_then(|l| {
                        l.catalogs()
                            .items
                            .read()
                            .ok()
                            .and_then(|m| m.get(&item_id).map(|d| d.name.clone()))
                    })
                    .unwrap_or_else(|| format!("item {item_id}"));
                let hq = if quality > 1 { " (HQ)" } else { "" };
                if quantity > 1 {
                    format!("obtains {name}{hq} x{quantity}.")
                } else {
                    format!("obtains {name}{hq}.")
                }
            }
        };
        let who_name = who.character.read().await.base.display_name().to_string();
        let line = format!("{who_name} {line}");
        for h in sharers {
            if is_gil && h.actor_id == who.actor_id {
                continue;
            }
            crate::runtime::quest_apply::apply_send_message(
                h.actor_id, 0x20, "", &line, registry, world,
            )
            .await;
        }
    }
}

/// Award GC seals to `attacker_handle` for killing a mob of the given
/// level. No-ops when the attacker isn't enlisted. Cap is the per-rank
/// seal cap (matches `gcseals.lua::AddGCSeals` — refusing the deposit
/// over-cap), implemented at the DB layer in `add_seals`'s
/// transactional upsert. Failure to persist is logged but not fatal.
async fn award_grand_company_seals(
    attacker_handle: &crate::runtime::actor_registry::ActorHandle,
    mob_level: i16,
    db: &Arc<crate::database::Database>,
) {
    let (gc, gc_rank) = {
        let c = attacker_handle.character.read().await;
        let gc = c.chara.gc_current;
        if gc == 0 {
            return;
        }
        let rank = match gc {
            crate::actor::gc::GC_MAELSTROM => c.chara.gc_rank_limsa,
            crate::actor::gc::GC_TWIN_ADDER => c.chara.gc_rank_gridania,
            crate::actor::gc::GC_IMMORTAL_FLAMES => c.chara.gc_rank_uldah,
            _ => return,
        };
        (gc, rank)
    };
    let base_reward = (mob_level as i32).clamp(1, 100);
    let cap = crate::actor::gc::rank_seal_cap(gc_rank);
    if cap == 0 {
        // Rank-0 (no enlistment), or post-cap rank like Chief Admiral
        // (111) — the Lua helper returns INV_ERROR_FULL there too.
        return;
    }
    let current = db
        .get_seals(attacker_handle.actor_id, gc)
        .await
        .unwrap_or(0);
    if current >= cap {
        return;
    }
    let grant = base_reward.min(cap - current);
    if grant <= 0 {
        return;
    }
    if let Err(e) = db.add_seals(attacker_handle.actor_id, gc, grant).await {
        tracing::warn!(
            attacker = attacker_handle.actor_id,
            gc,
            err = %e,
            "GC seal reward DB persist failed",
        );
    } else {
        tracing::info!(
            attacker = attacker_handle.actor_id,
            gc,
            mob_level,
            grant,
            "GC seal reward applied",
        );
    }
}

/// Tutorial content scripts that pay fixed kill EXP from their own Lua
/// `onUpdate` (`owner:AddExp(1000/3000, …)` — SimpleContent30010.lua:132,
/// SimpleContent30002.lua:123, SimpleContent30079.lua:112). The generic
/// death-path award skips kills made under these to avoid a double-pay;
/// every other content script — notably the man0l1 escort
/// (`SimpleContentMan0l101`), whose retail footage shows 601/625 EXP per
/// ankle biter — defers to the generic path.
const SELF_PAYING_CONTENT_SCRIPTS: [&str; 3] = [
    "SimpleContent30010", // Gridania opener wolves
    "SimpleContent30002", // Limsa opener aurelias
    "SimpleContent30079", // Ul'dah opener goobbue
];

/// Kill-EXP award — port of pmeteor's death-path payout
/// (`BattleNpc.cs:363-385` → `BattleUtils.cs:AddBattleBonusEXP`):
///
///   1. the 30108 "<attacker> defeats <target>." row (BattleNpc.cs:364),
///   2. on a running EXP chain, the 33919 "EXP chain N!" row with the
///      next window in seconds (BattleUtils.cs:1001),
///   3. base EXP from [`crate::battle::exp::base_kill_exp`] with the
///      chain bonus folded in like the Lua `AddExp` binding
///      (`exp += ceil(exp*bonus/100)`), riding the shared
///      `apply_add_exp` → `emit_exp_property_updates` pipeline which
///      renders "You earn N experience points." / "You attain level N."
///      and persists everything.
///
/// Chain state is the hidden EXPChain status (id 300004, seed
/// 032_server_statuseffects.sql:209) whose `tier` counts qualifying
/// kills; the refresh stores `tier + 1` with the *previous* tier's
/// window as duration (BattleUtils.cs:995-1005). EXP goes to the
/// killer's CURRENT class — pmeteor `attacker.GetClass()`. Link bonus
/// stays 0 until LinkCount mob-mod plumbing lands. In a party every
/// member sharing the kill ([`kill_sharers`]) is paid with the flat 0.667
/// party modifier (`party_size` > 1); only the `killer` gets the
/// "defeats" line.
#[allow(clippy::too_many_arguments)]
async fn award_battle_exp(
    attacker_handle: &crate::runtime::actor_registry::ActorHandle,
    defender_actor_id: u32,
    mob_level: i16,
    party_size: u32,
    killer: bool,
    registry: &ActorRegistry,
    world: &WorldManager,
    zone: &Arc<RwLock<Zone>>,
    db: &Arc<crate::database::Database>,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
) {
    if attacker_handle.session_id != 0
        && let Some(session) = world.session(attacker_handle.session_id).await
        && let Some(active) = session.active_content_script.as_ref()
        && SELF_PAYING_CONTENT_SCRIPTS.contains(&active.content_script.as_str())
    {
        tracing::debug!(
            attacker = attacker_handle.actor_id,
            script = %active.content_script,
            "kill EXP skipped — tutorial content script self-pays",
        );
        return;
    }
    let (player_level, class_id) = {
        let c = attacker_handle.character.read().await;
        (c.chara.level, c.chara.class.clamp(0, u8::MAX as i16) as u8)
    };
    let base = crate::battle::exp::base_kill_exp(player_level, mob_level, party_size) as i32;
    if base == 0 {
        // dlvl <= -20: no EXP and no message (BattleUtils.cs:876).
        return;
    }

    // EXP chain — an existing (unexpired) EXPChain effect sets the
    // chain number; the refresh below stores tier+1 with the previous
    // tier's time window as the new duration.
    let now_ms = (common::utils::unix_timestamp() as u64).saturating_mul(1000);
    let now_s = (now_ms / 1000) as u32;
    let mut status_outbox = crate::status::StatusOutbox::new();
    let (chain_tier, chain_window_s) = {
        let mut c = attacker_handle.character.write().await;
        let tier = c
            .status_effects
            .get(crate::status::ids::STATUS_EXP_CHAIN)
            // The ticker sweeps expired effects lazily — a stale entry
            // is "no chain".
            .filter(|e| e.end_time > now_s)
            .map(|e| e.tier)
            .unwrap_or(0);
        let window_s = crate::battle::exp::chain_time_limit_s(tier) as u32;
        let mut chain = crate::status::StatusEffect::new(
            attacker_handle.actor_id,
            crate::status::ids::STATUS_EXP_CHAIN,
            0.0,
            0,
            window_s,
            tier.saturating_add(1),
            now_ms,
        );
        // Mirror the seed template row (032_server_statuseffects.sql:209
        // — flags 273, overwrite Always, hidden, silent both ways): the
        // chain marker is server-side bookkeeping, nothing rides the
        // wire for it.
        chain.name = "expchain".into();
        chain.flags = crate::status::StatusEffectFlags::from(273);
        chain.overwrite = crate::status::StatusEffectOverwrite::Always;
        chain.hidden = true;
        chain.silent_on_gain = true;
        chain.silent_on_loss = true;
        c.status_effects.add_status_effect(
            chain,
            attacker_handle.actor_id,
            now_ms,
            crate::status::DEFAULT_GAIN_TEXT_ID,
            &mut status_outbox,
        );
        (tier, window_s)
    };
    let catalogs = lua
        .map(|e| e.catalogs().clone())
        .unwrap_or_else(|| std::sync::Arc::new(crate::lua::Catalogs::new()));
    for event in status_outbox.drain() {
        dispatch_status_event(&event, registry, world, db, &catalogs).await;
    }

    // pmeteor packs these rows into the killing blow's actionContainer
    // (`CommandResultContainer.CombineLists`); garlemald resolves the
    // death after the attack batch has shipped, so they ride their own
    // X01/X10 container right behind it.
    // The "defeats" line is the killer's; a party member sharing the
    // kill only gets their own chain line.
    let mut rows = Vec::new();
    if killer {
        rows.push(tx::actor_battle::CommandResult {
            target_id: defender_actor_id,
            worldmaster_text_id: 30108, // "<attacker> defeats <target>."
            hit_num: 1,
            ..Default::default()
        });
    }
    if chain_tier > 0 {
        rows.push(tx::actor_battle::CommandResult {
            target_id: attacker_handle.actor_id,
            worldmaster_text_id: 33919, // "EXP chain N!" — amount = tier
            amount: chain_tier as u32,
            param: chain_window_s, // window (s) for the next link
            hit_num: 1,
            ..Default::default()
        });
    }
    let mut offset = 0usize;
    while offset < rows.len() {
        let remaining = rows.len() - offset;
        let sub = if remaining == 1 {
            let row = &rows[offset];
            offset += 1;
            tx::actor_battle::build_command_result_x01(attacker_handle.actor_id, 0, 0, row)
        } else {
            tx::actor_battle::build_command_result_x10(
                attacker_handle.actor_id,
                0,
                0,
                &rows,
                &mut offset,
            )
        };
        let bytes = sub.to_bytes();
        send_to_self_if_player(registry, world, attacker_handle.actor_id, bytes.clone()).await;
        broadcast_around_actor(world, registry, zone, attacker_handle.actor_id, bytes).await;
    }

    let total_bonus = (crate::battle::exp::link_bonus(0) as u32)
        .saturating_add(crate::battle::exp::chain_bonus(chain_tier) as u32)
        .min(u8::MAX as u32) as u8;
    let total_exp = crate::battle::exp::with_bonus(base, total_bonus);
    crate::runtime::quest_apply::apply_add_exp(
        attacker_handle.actor_id,
        class_id,
        total_exp,
        registry,
        db,
        Some(world),
        lua,
    )
    .await;
}

/// Per-difficulty base seal payout for a completed guildleve. Retail's
/// canonical formula isn't preserved in any of the local archive
/// dumps, so this uses a sensible escalation pinned at the dialogue-
/// anchored Recruit→Pvt3 cost (100 seals, the cheapest hop in
/// `gc_promotion_cost`). A 1-star leve grants 150 seals — enough to
/// cover the first promotion plus a small buffer; a 5-star leve grants
/// 550. Calibrated so a player completing two 3-star leves can afford
/// the Recruit→Private Third Class hop with seals to spare, and a
/// streak of higher-difficulty leves keeps pace with the escalating
/// promotion-cost curve. Returns 0 for unknown difficulty values so
/// the caller cleanly skips the deposit.
pub fn leve_completion_seal_reward(difficulty: u8) -> i32 {
    match difficulty {
        1 => 150,
        2 => 250,
        3 => 350,
        4 => 450,
        5 => 550,
        _ => 0,
    }
}

/// Award GC seals to `member_handle` for completing a guildleve at
/// the given star difficulty. Mirrors `award_grand_company_seals` but
/// keyed on leve difficulty rather than mob level, called from
/// `director::dispatcher` on `GuildleveEnded { was_completed: true }`.
/// No-op when the player isn't enlisted, when the difficulty isn't in
/// the reward table (`leve_completion_seal_reward` returns 0), or when
/// the player's seal balance is already at their rank's cap.
pub async fn award_leve_completion_seals(
    member_handle: &crate::runtime::actor_registry::ActorHandle,
    difficulty: u8,
    db: &crate::database::Database,
) {
    let (gc, gc_rank) = {
        let c = member_handle.character.read().await;
        let gc = c.chara.gc_current;
        if gc == 0 {
            return;
        }
        let rank = match gc {
            crate::actor::gc::GC_MAELSTROM => c.chara.gc_rank_limsa,
            crate::actor::gc::GC_TWIN_ADDER => c.chara.gc_rank_gridania,
            crate::actor::gc::GC_IMMORTAL_FLAMES => c.chara.gc_rank_uldah,
            _ => return,
        };
        (gc, rank)
    };
    let base_reward = leve_completion_seal_reward(difficulty);
    if base_reward <= 0 {
        return;
    }
    let cap = crate::actor::gc::rank_seal_cap(gc_rank);
    if cap == 0 {
        return;
    }
    let current = db.get_seals(member_handle.actor_id, gc).await.unwrap_or(0);
    if current >= cap {
        return;
    }
    let grant = base_reward.min(cap - current);
    if grant <= 0 {
        return;
    }
    if let Err(e) = db.add_seals(member_handle.actor_id, gc, grant).await {
        tracing::warn!(
            member = member_handle.actor_id,
            gc,
            difficulty,
            err = %e,
            "leve-completion seal reward DB persist failed",
        );
    } else {
        tracing::info!(
            member = member_handle.actor_id,
            gc,
            difficulty,
            grant,
            "leve-completion seal reward applied",
        );
    }
}

/// Port of Meteor's `DeathState.OnStart` tail: disengage the AI, flip
/// `current_main_state` to DEAD, broadcast `SetActorState` around the
/// owner, then purge every status effect tagged `LoseOnDeath` and drain
/// the resulting wire/save/recalc events so the client-side icon strip
/// clears in lock-step with the death animation. The `lua` / `db` args
/// are optional so synthetic test paths can still call apply_die
/// without standing up the full engine; when either is absent the
/// status removal still mutates the in-memory container but the wire
/// emission and DbSave events are dropped (matching the existing test
/// posture for the rest of the dispatcher).
pub(crate) async fn apply_die(
    owner_actor_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    zone: &Arc<RwLock<Zone>>,
    lua: Option<&Arc<crate::lua::LuaEngine>>,
    db: Option<&Arc<crate::database::Database>>,
) {
    let Some(handle) = registry.get(owner_actor_id).await else {
        return;
    };
    let mut status_outbox = crate::status::StatusOutbox::new();
    let was_riding;
    {
        let mut c = handle.character.write().await;
        if c.base.current_main_state == crate::actor::MAIN_STATE_DEAD {
            return;
        }
        was_riding = matches!(
            handle.kind,
            crate::runtime::actor_registry::ActorKindTag::Player
        ) && c.chara.mount_state != 0;
        // Force HP to zero so `is_dead` stays consistent if some caller
        // invoked `apply_die` without a prior damage settle (e.g. a
        // scripted `BattleNpc::die`).
        if c.chara.hp > 0 {
            c.chara.hp = 0;
        }
        c.base.current_main_state = crate::actor::MAIN_STATE_DEAD;
        c.chara.new_main_state = crate::actor::MAIN_STATE_DEAD;
        // Stamp the death timestamp so the ticker's NPC respawn pass
        // (and the Modifier::Raise auto-revive pass) can measure
        // elapsed time. Wall-clock seconds, mirroring how
        // `last_rest_accrual_utc` carries the inn-tick anchor.
        c.chara.time_of_death_utc = common::utils::unix_timestamp() as u32;
        // Skip `internal_disengage` here — it would push a follow-up
        // Disengage event. The state-change packet we emit below is
        // load-bearing; the per-actor AI also picks the DEAD state on its
        // next tick, which short-circuits Attack/Cast states without us
        // needing an explicit Disengage broadcast.
        c.ai_container.clear_states();
        // Purge status effects flagged LoseOnDeath. Mirrors Meteor's
        // `Character.cs` death tail (the `RemoveStatusEffectsByFlags`
        // call that lives in `DeathState.OnStart`). The outbox is drained
        // after the lock is released so dispatch_status_event can
        // re-acquire the registry handle for packet emission.
        c.status_effects.remove_by_flag(
            crate::status::StatusEffectFlags::LOSE_ON_DEATH,
            &mut status_outbox,
        );
        // Drop the dead actor's own hate so a respawned NPC starts fresh.
        c.hate.clear_hate(None);
    }

    // Disengage every OTHER actor that was targeting (or hated) the now-dead
    // actor. Without this, an attacker's `AttackState` keeps `Continue`-ing on
    // the corpse — `ai_container.is_engaged()` stays true and `most_hated()`
    // keeps pointing at the dead id, so `should_deaggro` never fires and the
    // attacker is permanently combat-locked. For SEQ_005 this is load-bearing:
    // the content `onUpdate` re-engages an ally onto the next wolf only
    // `if not ally:IsEngaged()`, so a stale AttackState on the first dead wolf
    // would stop the ally ever helping with wolves 2 and 3. Mobs locked onto a
    // dead player would likewise never return to neutral. (Garlemald #28.)
    let zone_id = handle.zone_id;
    for other in registry.actors_in_zone(zone_id).await {
        if other.actor_id == owner_actor_id {
            continue;
        }
        let mut oc = other.character.write().await;
        let targets_dead = oc
            .ai_container
            .current_state()
            .map(|s| s.target_actor_id == owner_actor_id)
            .unwrap_or(false);
        // `clear_hate(Some(id))` is idempotent — a no-op when no entry exists.
        oc.hate.clear_hate(Some(owner_actor_id));
        if targets_dead {
            // Clear the swing state so `is_engaged()` flips false; the next
            // controller tick re-engages the next live `most_hated` (if any)
            // via the retaliation branch, or goes idle.
            oc.ai_container.clear_states();
        }
    }

    // DEAD-state trio — pmeteor's `DeathState.OnStart` routes through
    // `ChangeState(MAIN_STATE_DEAD)`, whose PostUpdate flush is the
    // 0x0134 + X00/X01 mode-change trio. The bare 0x0134 this used to
    // send flips the logical state but the client never *plays* the
    // collapse — the live SEQ_005 run delivered all three wolf deaths
    // to the client socket and the user still saw standing wolves.
    // (`emit_change_state_trio` re-stamps current_main_state = DEAD;
    // the write above already set it, so it's an idempotent set.)
    emit_change_state_trio(
        owner_actor_id,
        crate::actor::MAIN_STATE_DEAD,
        registry,
        world,
        zone,
    )
    .await;
    // A rider falls off: the ride (and any rental) ends with the death, so
    // the player revives on foot at walking speed (#981).
    if was_riding {
        crate::runtime::quest_apply::end_ride_quietly(
            owner_actor_id,
            registry,
            world,
            db.map(|d| d.as_ref()),
        )
        .await;
    }
    // Retail rides npcWork.hateType=4 with the death state (pcap kill
    // sequences pack it with the hp=0 stateAtQuicklyForAll) — the
    // corpse plate style. BattleNpcs only; players carry no npcWork.
    // (Round-3 nameplate RCA, 2026-07-02.)
    if matches!(
        handle.kind,
        crate::runtime::actor_registry::ActorKindTag::BattleNpc
    ) {
        let sub = crate::packets::send::actor::build_npc_hate_type_packet(
            owner_actor_id,
            crate::npc::HATE_TYPE_DEAD,
        );
        broadcast_around_actor(world, registry, zone, owner_actor_id, sub.to_bytes()).await;
    }
    if let (Some(lua_ref), Some(db_ref)) = (lua, db) {
        for evt in status_outbox.drain() {
            dispatch_status_event(&evt, registry, world, db_ref, lua_ref.catalogs()).await;
        }
    }

    // Monster Mode: a defeated monster body hands the player back their
    // own, standing, with the HP they had before. Every death path (a
    // blow, GM `!die`, a script) comes through here.
    if handle.is_player() && crate::runtime::monster_mode::is_transformed(owner_actor_id) {
        crate::runtime::monster_mode::on_defeat(owner_actor_id, registry, world, zone).await;
        return;
    }

    // #28 S4.1 — second gate call site: scripted deaths (`BattleEvent::
    // Die`, GM `!die`) reach `apply_die` without transiting
    // `die_if_defender_fell`, so the content kill gate fires here too —
    // placement-independent. The already-DEAD guard above keeps this on
    // the death transition only.
    if matches!(
        handle.kind,
        crate::runtime::actor_registry::ActorKindTag::BattleNpc,
    ) && let (Some(lua_ref), Some(db_ref)) = (lua, db)
    {
        check_content_battle_complete(owner_actor_id, registry, world, db_ref, lua_ref).await;
    }
}

/// Bring an actor back from the DEAD state. For Players this is the
/// home-point revive button; for NPCs the spawner re-spawns them through
/// the same entry point. Mirrors Meteor's `Spawn` tail used when
/// `Modifier.Raise > 0` catches a player before the despawn timer fires.
pub(crate) async fn apply_revive(
    owner_actor_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    zone: &Arc<RwLock<Zone>>,
) {
    let Some(handle) = registry.get(owner_actor_id).await else {
        return;
    };
    {
        let mut c = handle.character.write().await;
        if c.base.current_main_state != crate::actor::MAIN_STATE_DEAD {
            return;
        }
        let max_hp = c.chara.max_hp as i32;
        let max_mp = c.chara.max_mp as i32;
        c.set_hp(max_hp);
        c.set_mp(max_mp);
        c.base.current_main_state = crate::actor::MAIN_STATE_PASSIVE;
        c.chara.new_main_state = crate::actor::MAIN_STATE_PASSIVE;
        // Clear the death-timestamp so the ticker stops tracking the
        // raise / respawn window for this actor.
        c.chara.time_of_death_utc = 0;
    }
    let sub = tx::build_set_actor_state(owner_actor_id, crate::actor::MAIN_STATE_PASSIVE as u8, 0);
    let bytes = sub.to_bytes();
    send_to_self_if_player(registry, world, owner_actor_id, bytes.clone()).await;
    broadcast_around_actor(world, registry, zone, owner_actor_id, bytes).await;
    if handle.is_player() {
        // The state change alone leaves the client lying in the
        // knocked-out pose, unable to move: it stands up on the
        // getting-up animation (the one TeleportCommand's knocked-out
        // Return plays).
        let bytes = crate::packets::send::actor::build_play_animation_on_actor(
            owner_actor_id,
            GET_UP_ANIMATION,
        )
        .to_bytes();
        send_to_self_if_player(registry, world, owner_actor_id, bytes.clone()).await;
        broadcast_around_actor(world, registry, zone, owner_actor_id, bytes).await;
    }
}

/// Animation a revived player plays to get back on their feet.
pub const GET_UP_ANIMATION: u32 = 0x0100_0066;

/// GM `settp`: set the actor's TP and push the pool bundle so the client's
/// gauge (and its weaponskill icons) follow at once.
pub(crate) async fn apply_set_tp(
    actor_id: u32,
    tp: u16,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(actor_id).await else {
        return;
    };
    handle.character.write().await.chara.tp = tp;
    sync_pools_after_tick(registry, world, actor_id).await;
}

/// Outcome of [`apply_home_point_revive`] — surfaced for callers that
/// need to render a different message depending on whether the warp
/// actually happened.
#[derive(Debug, Clone, Copy)]
pub enum HomePointReviveOutcome {
    /// HP/state restored AND the player was warped to their home-point
    /// aetheryte. Carries the destination zone id + xyz so the caller
    /// can echo / verify.
    Warped {
        homepoint: u32,
        zone_id: u32,
        x: f32,
        y: f32,
        z: f32,
    },
    /// HP/state restored but the player wasn't warped — either they
    /// have no homepoint set (`homepoint == 0`) or the homepoint id
    /// isn't in the [`crate::actor::aetheryte::AETHERYTE_SPAWNS`]
    /// table. Mirrors the safe fallback `apply_revive` already
    /// provides for the in-place case.
    InPlace,
    /// Player not in the registry — nothing happened.
    UnknownPlayer,
}

/// Home-point revive flow: restore HP/MP/state via [`apply_revive`],
/// then warp the player to the coords for their stored
/// `chara.homepoint` (if any). Mutates `BaseActor` position +
/// `Session.destination_*` so the next zone-in bundle (or any in-
/// flight position broadcast) lands at the new spot. The packet-side
/// `DoZoneChange` emission is left for the caller — `runtime` doesn't
/// own the session/client glue and the GM-command path is satisfied
/// by the server-state mutation alone.
///
/// Mirrors the "bandaid fix for returning while dead" branch in
/// `scripts/lua/commands/TeleportCommand.lua`: `SetHP(maxHP) +
/// ChangeState(0) + DoZoneChange`. Wrapping it server-side means GM
/// `home <name>` and any future `player:HomePointRevive()` Lua
/// binding use the same path.
pub async fn apply_home_point_revive(
    player_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    zone: &Arc<RwLock<Zone>>,
) -> HomePointReviveOutcome {
    let Some(handle) = registry.get(player_id).await else {
        return HomePointReviveOutcome::UnknownPlayer;
    };
    apply_revive(player_id, registry, world, zone).await;
    let homepoint = {
        let c = handle.character.read().await;
        c.chara.homepoint
    };
    if homepoint == 0 {
        return HomePointReviveOutcome::InPlace;
    }
    let Some(spawn) = crate::actor::aetheryte::lookup(homepoint) else {
        tracing::debug!(
            player = player_id,
            homepoint,
            "home-point revive: aetheryte id not in coords table; in-place revive only",
        );
        return HomePointReviveOutcome::InPlace;
    };
    {
        let mut c = handle.character.write().await;
        c.base.zone_id = spawn.zone_id;
        c.base.position_x = spawn.x;
        c.base.position_y = spawn.y;
        c.base.position_z = spawn.z;
    }
    if let Some(mut session) = world.session(handle.session_id).await {
        session.destination_zone_id = spawn.zone_id;
        session.destination_x = spawn.x;
        session.destination_y = spawn.y;
        session.destination_z = spawn.z;
        // Spawn type 2 = retail "warp by gm" / aetheryte-teleport code,
        // matching the value `TeleportCommand.lua` uses in its
        // `DoZoneChange(player, zone, nil, 0, 2, ...)` call.
        session.destination_spawn_type = 2;
        world.upsert_session(session).await;
    }
    HomePointReviveOutcome::Warped {
        homepoint,
        zone_id: spawn.zone_id,
        x: spawn.x,
        y: spawn.y,
        z: spawn.z,
    }
}

/// Ceiling for the `!speed` GM command's multiplier.
const MOVEMENT_SPEED_MAX_MULTIPLIER: f32 = 10.0;

/// Outcome of [`apply_movement_speed`] - surfaced so the GM command can
/// echo what actually happened after the reset/clamp policy applied.
#[derive(Debug, Clone, Copy)]
pub(crate) enum MovementSpeedOutcome {
    /// Bands scaled to `multiplier`x (already clamped to the ceiling).
    Applied { multiplier: f32 },
    /// Requested value was <= 0 (or NaN) - bands back to the defaults.
    Reset,
    /// Player not in the registry - nothing happened.
    UnknownPlayer,
}

/// Scale a player's movement-speed bands to `requested`x the defaults
/// (the `!speed` GM command). `requested <= 0` or NaN resets to 1x;
/// values above [`MOVEMENT_SPEED_MAX_MULTIPLIER`] clamp to it. Also
/// pins `Modifier::MovementSpeed` to the scaled run speed so
/// `get_speed()` (Lua snapshots, the zone-in band derivation in
/// `world_manager`) agrees with what the client renders. Fan-out
/// mirrors C# `Actor.PostUpdate` for `ActorUpdateFlags.Speed`: the
/// packet goes to the player and everyone around them.
pub(crate) async fn apply_movement_speed(
    player_id: u32,
    requested: f32,
    registry: &ActorRegistry,
    world: &WorldManager,
    zone: &Arc<RwLock<Zone>>,
) -> MovementSpeedOutcome {
    let Some(handle) = registry.get(player_id).await else {
        return MovementSpeedOutcome::UnknownPlayer;
    };
    let reset = requested.is_nan() || requested <= 0.0;
    let multiplier = if reset {
        1.0
    } else {
        requested.min(MOVEMENT_SPEED_MAX_MULTIPLIER)
    };
    {
        let mut c = handle.character.write().await;
        c.chara.mods.set(
            crate::actor::modifier::Modifier::MovementSpeed,
            (tx::actor::SPEED_DEFAULT_RUN * multiplier) as f64,
        );
        c.speed_sent = multiplier;
    }
    let bytes = tx::actor::build_set_actor_speed_scaled(player_id, multiplier).to_bytes();
    send_to_self_if_player(registry, world, player_id, bytes.clone()).await;
    broadcast_around_actor(world, registry, zone, player_id, bytes).await;
    if reset {
        MovementSpeedOutcome::Reset
    } else {
        MovementSpeedOutcome::Applied { multiplier }
    }
}

/// The zone broadcaster excludes the source actor, so Players who die or
/// revive wouldn't otherwise see their own state-change packet. Send it
/// directly to their session.
pub(crate) async fn send_to_self_if_player(
    registry: &ActorRegistry,
    world: &WorldManager,
    owner_actor_id: u32,
    bytes: Vec<u8>,
) {
    let Some(handle) = registry.get(owner_actor_id).await else {
        return;
    };
    if !handle.is_player() {
        return;
    }
    if let Some(client) = world.client(handle.session_id).await {
        // Same proxy rule as `broadcast_around_actor`: untargeted
        // subpackets are dropped by the world-server fan-out, so stamp
        // the recipient's session id into any header still carrying 0.
        let mut bytes = bytes;
        common::subpacket::SubPacket::stamp_target_id_if_zero(&mut bytes, handle.session_id);
        client.send_bytes(bytes).await;
    }
}

#[cfg(test)]
mod self_destruct_tests {
    use super::*;

    #[test]
    fn only_self_destruct_spends_its_user() {
        assert!(self_destructs(&BattleCommand::new(23033, "self_destruct")));
        assert!(self_destructs(&BattleCommand::new(23628, "self_destruct")));
        assert!(!self_destructs(&BattleCommand::new(23034, "bomb_toss")));
    }
}

#[cfg(test)]
mod knockback_tests {
    use super::*;
    use common::Vector3;

    #[test]
    fn floor_nearest_the_height_unless_something_solid_is_right_above() {
        // Open ground, and a bridge deck high overhead: the ground.
        assert_eq!(knockback_floor(&[0.0], 0.0), Some(0.0));
        assert_eq!(knockback_floor(&[0.0, 21.2], 0.0), Some(0.0));
        // Standing on the bridge: the deck, nothing above it.
        assert_eq!(knockback_floor(&[0.0, 21.2], 20.0), Some(21.2));
        // Rivenroad's rim (z -12 to -18): ledge tops 1.6-2.7 over the floor.
        assert_eq!(knockback_floor(&[0.0, 1.63, 2.16, 2.34], 0.0), None);
        assert_eq!(knockback_floor(&[0.0, 2.16, 2.64], 0.0), None);
        // A low step within the climb is the same floor, not a ledge.
        assert_eq!(knockback_floor(&[0.0, 0.5], 0.0), Some(0.0));
        // Off the mesh.
        assert_eq!(knockback_floor(&[], 0.0), None);
    }

    #[test]
    fn pushes_straight_away_from_the_attacker() {
        let to = knockback_destination(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(1.0, 0.0, 0.0),
            0.0,
            2,
            |_, _, y| Ok(Some(y)),
        );
        assert!((to.x - (1.0 + 2.0 * KNOCKBACK_YALMS_PER_LEVEL)).abs() < 1e-4 && to.z.abs() < 1e-4);
    }

    #[test]
    fn same_spot_uses_the_attackers_facing() {
        let p = Vector3::new(5.0, 0.0, 5.0);
        let to = knockback_destination(p, p, std::f32::consts::FRAC_PI_2, 1, |_, _, y| Ok(Some(y)));
        assert!(
            (to.x - (5.0 + KNOCKBACK_YALMS_PER_LEVEL)).abs() < 1e-4,
            "{to:?}"
        );
    }

    #[test]
    fn slide_is_quick_and_others_run_fast_enough_to_keep_up() {
        assert_eq!(knockback_slide_ms(2.0), 330);
        assert_eq!(knockback_slide_ms(6.0), 490);
        assert_eq!(knockback_slide_ms(20.0), 500);
        for d in [2.0_f32, 4.0, 6.0] {
            let ms = knockback_slide_ms(d);
            let m = knockback_speed_multiplier(d, ms);
            let covered = tx::actor::SPEED_DEFAULT_RUN * m * f32::from(ms) / 1000.0;
            assert!((covered - d).abs() < 1e-3, "{d}: {covered}");
        }
        // A short push never slows the run down.
        assert_eq!(knockback_speed_multiplier(0.5, 330), 1.0);
    }

    #[test]
    fn walls_cliffs_and_slopes() {
        let (from, at) = (Vector3::new(0.0, 10.0, 0.0), Vector3::new(0.0, 10.0, 1.0));
        // A wall 1 yalm behind: the ground jumps up 3.
        let to = knockback_destination(from, at, 0.0, 3, |_, z, _| {
            Ok(Some(if z > 2.0 { 13.0 } else { 10.0 }))
        });
        assert!((to.z - 2.0).abs() < 1e-4, "stops at the wall: {to:?}");
        // A gentle slope down: follows it.
        let to = knockback_destination(from, at, 0.0, 1, |_, z, _| Ok(Some(10.0 - 0.2 * z)));
        assert!(
            (to.y - (10.0 - 0.2 * to.z)).abs() < 1e-4 && to.z > 2.9,
            "{to:?}"
        );
        // Off the mesh: stops at the edge.
        let to = knockback_destination(from, at, 0.0, 2, |_, z, _| Ok((z <= 2.5).then_some(10.0)));
        assert!((to.z - 2.5).abs() < 1e-4, "{to:?}");
        // Into a raised rim (Rivenroad, #720): the ground goes on at the same
        // height, but from z 2 a ledge top 2.2 above covers it. Stops short.
        let floors_at = |z: f32| -> Vec<f32> {
            if z > 2.0 {
                vec![10.0, 12.2, 12.6]
            } else {
                vec![10.0]
            }
        };
        let to = knockback_destination(from, at, 0.0, 3, |_, z, near| {
            Ok(knockback_floor(&floors_at(z), near))
        });
        assert!((to.z - 2.0).abs() < 1e-4 && to.y == 10.0, "{to:?}");
        // No terrain for the zone: no push at all (the hit still lands).
        let to = knockback_destination(from, at, 0.0, 1, |_, _, _| Err(()));
        assert_eq!(to, at, "{to:?}");
    }
}

#[cfg(test)]
mod combo_tests {
    use super::*;

    fn cmd(job: u8, kind: CommandType, step: i16) -> BattleCommand {
        let mut c = BattleCommand::new(27150, "fast_blade");
        c.job = job;
        c.command_type = kind;
        c.combo_step = step;
        c
    }

    #[test]
    fn combo_rules_follow_pmeteor() {
        let ws = CommandType::WEAPON_SKILL;
        // A first link starts a combo; onCombo waits for a continuing one.
        let u = combo_use(&cmd(3, ws, 1), 3, 3, false);
        assert!(u.is_combo && !u.continues && !u.run_on_combo);
        let u = combo_use(&cmd(3, ws, 2), 3, 3, true);
        assert!(u.is_combo && u.continues && u.run_on_combo);
        // A second link out of order is no combo.
        assert_eq!(combo_use(&cmd(3, ws, 2), 3, 3, false), ComboUse::default());
        // Another class's skill is no combo; the job's is.
        assert_eq!(combo_use(&cmd(4, ws, 1), 3, 3, false), ComboUse::default());
        assert!(combo_use(&cmd(16, ws, 2), 3, 16, true).is_combo);
        // A spell runs onCombo when it starts the combo too.
        let u = combo_use(&cmd(22, CommandType::SPELL, 1), 22, 22, false);
        assert!(u.is_combo && u.run_on_combo);
        // Abilities don't take part.
        assert_eq!(
            combo_use(&cmd(3, CommandType::ABILITY, 1), 3, 3, false),
            ComboUse::default()
        );
    }
}

#[cfg(test)]
mod movement_speed_tests {
    use super::*;
    use crate::actor::Character;
    use crate::runtime::actor_registry::{ActorHandle, ActorKindTag};
    use crate::zone::navmesh::StubNavmeshLoader;

    fn make_zone(zone_id: u32) -> Zone {
        Zone::new(
            zone_id,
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
        )
    }

    async fn fixture() -> (
        Arc<WorldManager>,
        Arc<ActorRegistry>,
        Arc<RwLock<Zone>>,
        ActorHandle,
    ) {
        let world = Arc::new(WorldManager::new());
        let registry = Arc::new(ActorRegistry::new());
        let zone_id = 100u32;
        world.register_zone(make_zone(zone_id)).await;
        let character = Character::new(7);
        let handle = ActorHandle::new(7, ActorKindTag::Player, zone_id, 42, character);
        registry.insert(handle.clone()).await;
        let zone = world.zone(zone_id).await.expect("zone registered");
        (world, registry, zone, handle)
    }

    #[tokio::test]
    async fn multiplier_scales_the_movement_speed_mod() {
        let (world, registry, zone, handle) = fixture().await;
        let outcome = apply_movement_speed(7, 5.0, &registry, &world, &zone).await;
        match outcome {
            MovementSpeedOutcome::Applied { multiplier } => assert_eq!(multiplier, 5.0),
            other => panic!("expected Applied, got {other:?}"),
        }
        let c = handle.character.read().await;
        assert_eq!(c.get_speed(), 25.0, "run speed = 5.0 * multiplier");
    }

    #[tokio::test]
    async fn multiplier_caps_at_ten() {
        let (world, registry, zone, handle) = fixture().await;
        let outcome = apply_movement_speed(7, 15.0, &registry, &world, &zone).await;
        match outcome {
            MovementSpeedOutcome::Applied { multiplier } => assert_eq!(multiplier, 10.0),
            other => panic!("expected Applied, got {other:?}"),
        }
        let c = handle.character.read().await;
        assert_eq!(c.get_speed(), 50.0);
    }

    #[tokio::test]
    async fn zero_and_negative_reset_to_default() {
        let (world, registry, zone, handle) = fixture().await;
        apply_movement_speed(7, 5.0, &registry, &world, &zone).await;
        let outcome = apply_movement_speed(7, 0.0, &registry, &world, &zone).await;
        assert!(matches!(outcome, MovementSpeedOutcome::Reset));
        assert_eq!(handle.character.read().await.get_speed(), 5.0);

        apply_movement_speed(7, 5.0, &registry, &world, &zone).await;
        let outcome = apply_movement_speed(7, -3.0, &registry, &world, &zone).await;
        assert!(matches!(outcome, MovementSpeedOutcome::Reset));
        assert_eq!(handle.character.read().await.get_speed(), 5.0);
    }

    /// NaN parses as a valid f32 (`"NaN".parse::<f32>()` succeeds) and
    /// would sail through `min()` as 10x - it must reset instead.
    #[tokio::test]
    async fn nan_resets_to_default() {
        let (world, registry, zone, handle) = fixture().await;
        apply_movement_speed(7, 5.0, &registry, &world, &zone).await;
        let outcome = apply_movement_speed(7, f32::NAN, &registry, &world, &zone).await;
        assert!(matches!(outcome, MovementSpeedOutcome::Reset));
        assert_eq!(handle.character.read().await.get_speed(), 5.0);
    }

    #[tokio::test]
    async fn unknown_player_is_reported() {
        let world = Arc::new(WorldManager::new());
        let registry = Arc::new(ActorRegistry::new());
        world.register_zone(make_zone(100)).await;
        let zone = world.zone(100).await.expect("zone registered");
        let outcome = apply_movement_speed(999, 2.0, &registry, &world, &zone).await;
        assert!(matches!(outcome, MovementSpeedOutcome::UnknownPlayer));
    }
}

#[cfg(test)]
mod home_point_revive_tests {
    use super::*;
    use crate::actor::Character;
    use crate::data::Session;
    use crate::runtime::actor_registry::{ActorHandle, ActorKindTag};
    use crate::zone::navmesh::StubNavmeshLoader;

    fn make_zone(zone_id: u32) -> Zone {
        Zone::new(
            zone_id,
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
        )
    }

    /// Happy path: dead player with a Limsa-CAP homepoint set →
    /// `Warped` outcome, HP restored, base position + session
    /// destination updated to the aetheryte coords.
    #[tokio::test]
    async fn warps_dead_player_to_homepoint_aetheryte() {
        let world = Arc::new(WorldManager::new());
        let registry = Arc::new(ActorRegistry::new());

        let source_zone = 100u32;
        let zone = make_zone(source_zone);
        world.register_zone(zone).await;

        let mut character = Character::new(7);
        character.chara.max_hp = 1000;
        character.chara.max_mp = 500;
        character.chara.hp = 0;
        character.chara.mp = 0;
        character.base.current_main_state = crate::actor::MAIN_STATE_DEAD;
        character.base.zone_id = source_zone;
        character.base.position_x = 1.0;
        character.base.position_y = 2.0;
        character.base.position_z = 3.0;
        character.chara.homepoint = 1_280_001; // Limsa Lominsa CAP → zone 230.
        let handle = ActorHandle::new(7, ActorKindTag::Player, source_zone, 42, character);
        registry.insert(handle.clone()).await;

        // Pre-seat a session so destination_* can be updated.
        let session = Session {
            id: 42,
            current_zone_id: source_zone,
            ..Default::default()
        };
        world.upsert_session(session).await;

        let zone_arc = world.zone(source_zone).await.expect("zone registered");
        let outcome = apply_home_point_revive(7, &registry, &world, &zone_arc).await;

        match outcome {
            HomePointReviveOutcome::Warped {
                homepoint, zone_id, ..
            } => {
                assert_eq!(homepoint, 1_280_001);
                assert_eq!(zone_id, 230);
            }
            other => panic!("expected Warped, got {other:?}"),
        }

        let c = handle.character.read().await;
        assert_eq!(c.chara.hp, c.chara.max_hp, "HP restored");
        assert_eq!(c.chara.mp, c.chara.max_mp, "MP restored");
        assert_eq!(
            c.base.current_main_state,
            crate::actor::MAIN_STATE_PASSIVE,
            "no longer dead",
        );
        assert_eq!(c.base.zone_id, 230, "warped to Limsa CAP zone");
        assert_eq!(c.base.position_x, -407.0);
        assert!((c.base.position_y - 42.5).abs() < 1e-3);
        assert_eq!(c.base.position_z, 337.0);

        let session = world.session(42).await.expect("session present");
        assert_eq!(session.destination_zone_id, 230);
        assert_eq!(session.destination_x, -407.0);
        assert_eq!(session.destination_spawn_type, 2);
    }

    /// Corpse-lock regression (#28): when an actor dies, every other actor
    /// whose `AttackState` targets it must disengage and drop its hate toward
    /// the dead id — otherwise an ally that kills the first wolf stays
    /// `is_engaged()` on the corpse and the content `onUpdate` never re-engages
    /// it onto the next wolf.
    #[tokio::test]
    async fn apply_die_disengages_actors_targeting_the_dead() {
        let world = Arc::new(WorldManager::new());
        let registry = Arc::new(ActorRegistry::new());
        let zone_id = 100u32;
        world.register_zone(make_zone(zone_id)).await;
        let zone_arc = world.zone(zone_id).await.expect("zone registered");

        // The wolf that is about to die.
        let mut wolf = Character::new(2);
        wolf.chara.max_hp = 100;
        wolf.chara.hp = 1;
        wolf.base.zone_id = zone_id;
        registry
            .insert(ActorHandle::new(
                2,
                ActorKindTag::BattleNpc,
                zone_id,
                0,
                wolf,
            ))
            .await;

        // An ally attacking the wolf: AttackState on id 2 + hate toward 2.
        let mut ally = Character::new(3);
        ally.base.zone_id = zone_id;
        ally.ai_container.internal_engage(2, 0, 2000);
        ally.hate.update_hate(2, 50);
        let ally_handle = ActorHandle::new(3, ActorKindTag::Ally, zone_id, 0, ally);
        registry.insert(ally_handle.clone()).await;

        assert!(
            ally_handle.character.read().await.ai_container.is_engaged(),
            "pre-condition: ally engaged on the wolf",
        );

        apply_die(2, &registry, &world, &zone_arc, None, None).await;

        let c = ally_handle.character.read().await;
        assert!(
            !c.ai_container.is_engaged(),
            "ally must disengage from the dead wolf",
        );
        assert_eq!(
            c.hate.most_hated(),
            None,
            "ally hate toward the dead wolf must be cleared",
        );
    }

    /// NPC death must ship pmeteor's State trio (0x0134 DEAD + X00 +
    /// X01 cmd-21001 mode-change action), not a bare 0x0134 — the live
    /// SEQ_005 run delivered bare death states to the client and the
    /// wolves never visibly fell (Garlemald #28).
    #[tokio::test]
    async fn apply_die_broadcasts_dead_state_trio() {
        let world = Arc::new(WorldManager::new());
        let registry = Arc::new(ActorRegistry::new());
        let zone_id = 100u32;
        world.register_zone(make_zone(zone_id)).await;
        let zone_arc = world.zone(zone_id).await.expect("zone registered");

        // Grid: dying wolf at origin + a player 5 yalms away.
        {
            let mut z = zone_arc.write().await;
            let mut ob = crate::zone::outbox::AreaOutbox::new();
            for (id, kind, x) in [
                (2u32, crate::zone::area::ActorKind::BattleNpc, 0.0f32),
                (9u32, crate::zone::area::ActorKind::Player, 5.0),
            ] {
                z.core.add_actor(
                    crate::zone::area::StoredActor {
                        actor_id: id,
                        kind,
                        position: common::Vector3::new(x, 0.0, 0.0),
                        grid: (0, 0),
                        is_alive: true,
                    },
                    &mut ob,
                );
            }
        }

        let mut wolf = Character::new(2);
        wolf.chara.max_hp = 100;
        wolf.chara.hp = 0;
        wolf.base.zone_id = zone_id;
        registry
            .insert(ActorHandle::new(
                2,
                ActorKindTag::BattleNpc,
                zone_id,
                0,
                wolf,
            ))
            .await;
        registry
            .insert(ActorHandle::new(
                9,
                ActorKindTag::Player,
                zone_id,
                /* session */ 77,
                Character::new(9),
            ))
            .await;
        let (tx_ch, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(8);
        world
            .register_client(77, crate::data::ClientHandle::new(77, tx_ch))
            .await;

        apply_die(2, &registry, &world, &zone_arc, None, None).await;

        let bytes = rx.try_recv().expect("death trio broadcast to the player");
        // Walk the concatenated subpackets: opcode lives at +0x12 of
        // each subpacket (u16 size header first).
        let mut opcodes = Vec::new();
        let mut off = 0usize;
        while off + 0x14 <= bytes.len() {
            let size = u16::from_le_bytes([bytes[off], bytes[off + 1]]) as usize;
            let opcode = u16::from_le_bytes([bytes[off + 0x12], bytes[off + 0x13]]);
            opcodes.push(opcode);
            off += size.max(0x14);
        }
        assert_eq!(
            opcodes,
            vec![
                crate::packets::opcodes::OP_SET_ACTOR_STATE,
                crate::packets::opcodes::OP_COMMAND_RESULT_X00,
                crate::packets::opcodes::OP_COMMAND_RESULT_X01,
            ],
            "death must ship the 0x0134 + 0x013C + 0x0139 trio in order",
        );
        // The 0x0134 body's first byte is the main_state — DEAD = 1.
        assert_eq!(bytes[0x20], crate::actor::MAIN_STATE_DEAD as u8);
    }

    /// Player with `homepoint == 0` (never attuned to an aetheryte)
    /// falls back to in-place revive. HP/state restored, position
    /// unchanged.
    #[tokio::test]
    async fn revives_in_place_when_homepoint_unset() {
        let world = Arc::new(WorldManager::new());
        let registry = Arc::new(ActorRegistry::new());
        let source_zone = 100u32;
        let zone = make_zone(source_zone);
        world.register_zone(zone).await;

        let mut character = Character::new(8);
        character.chara.max_hp = 500;
        character.chara.hp = 0;
        character.base.current_main_state = crate::actor::MAIN_STATE_DEAD;
        character.base.zone_id = source_zone;
        character.base.position_x = 50.0;
        character.base.position_y = 0.0;
        character.base.position_z = 50.0;
        character.chara.homepoint = 0;
        let handle = ActorHandle::new(8, ActorKindTag::Player, source_zone, 0, character);
        registry.insert(handle.clone()).await;

        let zone_arc = world.zone(source_zone).await.expect("zone registered");
        let outcome = apply_home_point_revive(8, &registry, &world, &zone_arc).await;

        assert!(
            matches!(outcome, HomePointReviveOutcome::InPlace),
            "expected InPlace, got {outcome:?}",
        );

        let c = handle.character.read().await;
        assert_eq!(c.chara.hp, c.chara.max_hp);
        assert_eq!(c.base.zone_id, source_zone, "still in source zone");
        assert_eq!(c.base.position_x, 50.0, "position unchanged");
    }

    /// Unknown aetheryte id (something outside the
    /// `1_280_001..=1_280_125` range, or a missing-from-table id)
    /// also falls back to in-place revive.
    #[tokio::test]
    async fn unknown_aetheryte_id_falls_back_to_in_place() {
        let world = Arc::new(WorldManager::new());
        let registry = Arc::new(ActorRegistry::new());
        let source_zone = 100u32;
        let zone = make_zone(source_zone);
        world.register_zone(zone).await;

        let mut character = Character::new(9);
        character.chara.max_hp = 200;
        character.chara.hp = 0;
        character.base.current_main_state = crate::actor::MAIN_STATE_DEAD;
        character.base.zone_id = source_zone;
        character.chara.homepoint = 9_999_999; // Definitely not in the table.
        let handle = ActorHandle::new(9, ActorKindTag::Player, source_zone, 0, character);
        registry.insert(handle.clone()).await;

        let zone_arc = world.zone(source_zone).await.expect("zone registered");
        let outcome = apply_home_point_revive(9, &registry, &world, &zone_arc).await;

        assert!(
            matches!(outcome, HomePointReviveOutcome::InPlace),
            "expected InPlace, got {outcome:?}",
        );
        let c = handle.character.read().await;
        assert_eq!(c.base.zone_id, source_zone);
    }

    /// Player not in the registry → `UnknownPlayer` outcome, no
    /// panic, no state mutated.
    #[tokio::test]
    async fn missing_player_returns_unknown_outcome() {
        let world = Arc::new(WorldManager::new());
        let registry = Arc::new(ActorRegistry::new());
        let source_zone = 100u32;
        let zone = make_zone(source_zone);
        world.register_zone(zone).await;

        let zone_arc = world.zone(source_zone).await.expect("zone registered");
        let outcome = apply_home_point_revive(404, &registry, &world, &zone_arc).await;
        assert!(matches!(outcome, HomePointReviveOutcome::UnknownPlayer));
    }

    /// Alive player calling home-point revive still warps — the
    /// underlying `apply_revive` no-ops (state isn't DEAD), but the
    /// warp half of the operation still runs. Mirrors how `/return`
    /// behaves at retail when a live player invokes it.
    #[tokio::test]
    async fn alive_player_still_warps_to_homepoint() {
        let world = Arc::new(WorldManager::new());
        let registry = Arc::new(ActorRegistry::new());
        let source_zone = 100u32;
        let zone = make_zone(source_zone);
        world.register_zone(zone).await;

        let mut character = Character::new(11);
        character.chara.max_hp = 300;
        character.chara.hp = 250; // alive
        character.base.current_main_state = crate::actor::MAIN_STATE_PASSIVE;
        character.base.zone_id = source_zone;
        character.chara.homepoint = 1_280_031; // Ul'dah CAP → zone 175.
        let handle = ActorHandle::new(11, ActorKindTag::Player, source_zone, 0, character);
        registry.insert(handle.clone()).await;

        let zone_arc = world.zone(source_zone).await.expect("zone registered");
        let outcome = apply_home_point_revive(11, &registry, &world, &zone_arc).await;

        match outcome {
            HomePointReviveOutcome::Warped { zone_id, .. } => assert_eq!(zone_id, 175),
            other => panic!("expected Warped, got {other:?}"),
        }
        let c = handle.character.read().await;
        // HP unchanged because apply_revive's MAIN_STATE_DEAD guard
        // skipped the restore branch — the warp still happened, but
        // the HP path is short-circuited (matches retail: a live
        // `/return` doesn't burst-heal).
        assert_eq!(c.chara.hp, 250);
        assert_eq!(c.base.zone_id, 175, "warped despite being alive");
    }
}

#[cfg(test)]
mod battle_exp_award_tests {
    use super::*;
    use crate::actor::Character;
    use crate::data::{ActiveContentScript, ClientHandle, Session};
    use crate::runtime::actor_registry::{ActorHandle, ActorKindTag};
    use crate::zone::navmesh::StubNavmeshLoader;

    const PLAYER_ID: u32 = 9;
    const SESSION_ID: u32 = 77;
    const ZONE_ID: u32 = 100;
    const GLADIATOR: i16 = 3;

    fn tempdb() -> String {
        common::test_db::fresh_blocking()
    }

    fn make_zone(zone_id: u32) -> Zone {
        Zone::new(
            zone_id,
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
        )
    }

    /// Zone 100 with a level-6 Gladiator (session 77, client rx attached)
    /// and `mob_count` dead level-6 BattleNpcs (ids 2, 3, …) ready for
    /// `die_if_defender_fell`.
    async fn setup(
        mob_count: u32,
    ) -> (
        Arc<WorldManager>,
        Arc<ActorRegistry>,
        Arc<RwLock<Zone>>,
        Arc<crate::database::Database>,
        ActorHandle,
        tokio::sync::mpsc::Receiver<Vec<u8>>,
    ) {
        let world = Arc::new(WorldManager::new());
        let registry = Arc::new(ActorRegistry::new());
        world.register_zone(make_zone(ZONE_ID)).await;
        let zone_arc = world.zone(ZONE_ID).await.expect("zone registered");
        {
            let mut z = zone_arc.write().await;
            let mut ob = crate::zone::outbox::AreaOutbox::new();
            z.core.add_actor(
                crate::zone::area::StoredActor {
                    actor_id: PLAYER_ID,
                    kind: crate::zone::area::ActorKind::Player,
                    position: common::Vector3::new(5.0, 0.0, 0.0),
                    grid: (0, 0),
                    is_alive: true,
                },
                &mut ob,
            );
            for mob_id in 2..2 + mob_count {
                z.core.add_actor(
                    crate::zone::area::StoredActor {
                        actor_id: mob_id,
                        kind: crate::zone::area::ActorKind::BattleNpc,
                        position: common::Vector3::ZERO,
                        grid: (0, 0),
                        is_alive: true,
                    },
                    &mut ob,
                );
            }
        }

        let mut player = Character::new(PLAYER_ID);
        player.chara.max_hp = 300;
        player.chara.hp = 300;
        player.chara.class = GLADIATOR;
        player.chara.level = 6;
        player.battle_save.skill_level[GLADIATOR as usize] = 6;
        player.base.zone_id = ZONE_ID;
        let player_handle =
            ActorHandle::new(PLAYER_ID, ActorKindTag::Player, ZONE_ID, SESSION_ID, player);
        registry.insert(player_handle.clone()).await;

        for mob_id in 2..2 + mob_count {
            let mut mob = Character::new(mob_id);
            mob.chara.max_hp = 60;
            mob.chara.hp = 0; // killing blow already settled
            mob.chara.level = 6;
            mob.base.zone_id = ZONE_ID;
            registry
                .insert(ActorHandle::new(
                    mob_id,
                    ActorKindTag::BattleNpc,
                    ZONE_ID,
                    0,
                    mob,
                ))
                .await;
        }

        let (tx_ch, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
        world
            .register_client(SESSION_ID, ClientHandle::new(SESSION_ID, tx_ch))
            .await;
        let db = Arc::new(
            crate::database::Database::open(tempdb())
                .await
                .expect("test db"),
        );
        (world, registry, zone_arc, db, player_handle, rx)
    }

    /// Drain every frame queued so far and collect the worldmaster text
    /// ids from X01 (0x0139) and X10 (0x013A) CommandResult subpackets.
    fn drain_text_ids(rx: &mut tokio::sync::mpsc::Receiver<Vec<u8>>) -> Vec<u16> {
        let mut ids = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            let mut off = 0usize;
            while off + 0x20 <= frame.len() {
                let size = u16::from_le_bytes([frame[off], frame[off + 1]]) as usize;
                if size < 0x20 || off + size > frame.len() {
                    break;
                }
                let opcode = u16::from_le_bytes([frame[off + 0x12], frame[off + 0x13]]);
                let body = &frame[off + 0x20..off + size];
                match opcode {
                    // X01 row: worldMasterTextId at +0x2E of the body.
                    0x0139 if body.len() >= 0x30 => {
                        ids.push(u16::from_le_bytes([body[0x2E], body[0x2F]]));
                    }
                    // X10 rows: numActions at +0x20, text-id column at
                    // +0x64 (CommandResultX10Packet.cs:54-81).
                    0x013A if body.len() >= 0x78 => {
                        let n = u32::from_le_bytes([body[0x20], body[0x21], body[0x22], body[0x23]])
                            as usize;
                        for i in 0..n.min(10) {
                            let p = 0x64 + i * 2;
                            ids.push(u16::from_le_bytes([body[p], body[p + 1]]));
                        }
                    }
                    _ => {}
                }
                off += size;
            }
        }
        ids
    }

    /// A player-killed BattleNpc pays the dlvl-0 base row (601 at level
    /// 6 — the retail ankle-biter calibration point), emits the 30108
    /// "defeats" line plus the 33935 Gladiator "You earn N experience
    /// points." row, and arms the EXP-chain status at tier 1.
    #[tokio::test]
    async fn player_kill_awards_exp_and_emits_defeat_line() {
        let (world, registry, zone_arc, db, player_handle, mut rx) = setup(1).await;

        die_if_defender_fell(
            2,
            Some(PLAYER_ID),
            &registry,
            &world,
            &zone_arc,
            None,
            Some(&db),
        )
        .await;

        {
            let c = player_handle.character.read().await;
            assert_eq!(
                c.battle_save.skill_point[GLADIATOR as usize], 601,
                "level-6 kill at dlvl 0 pays the calibrated 601 base",
            );
            assert_eq!(c.chara.level, 6, "601 SP must not cross the 6→7 threshold");
            let chain = c
                .status_effects
                .get(crate::status::ids::STATUS_EXP_CHAIN)
                .expect("EXP-chain status armed by the kill");
            assert_eq!(chain.tier, 1, "first kill arms the chain at tier 1");
        }

        let ids = drain_text_ids(&mut rx);
        assert!(ids.contains(&30108), "\"defeats\" row shipped: {ids:?}");
        assert!(
            ids.contains(&33935),
            "Gladiator \"You earn N experience points.\" row shipped: {ids:?}",
        );
        assert!(
            !ids.contains(&33919),
            "no chain line on the chain-opening kill: {ids:?}",
        );
    }

    /// A second kill inside the chain window pays the tier-1 bonus
    /// (601 + ceil(20%) = 722) and ships the 33919 chain line.
    #[tokio::test]
    async fn chained_kill_pays_chain_bonus_and_emits_chain_line() {
        let (world, registry, zone_arc, db, player_handle, mut rx) = setup(2).await;

        die_if_defender_fell(
            2,
            Some(PLAYER_ID),
            &registry,
            &world,
            &zone_arc,
            None,
            Some(&db),
        )
        .await;
        die_if_defender_fell(
            3,
            Some(PLAYER_ID),
            &registry,
            &world,
            &zone_arc,
            None,
            Some(&db),
        )
        .await;

        {
            let c = player_handle.character.read().await;
            assert_eq!(
                c.battle_save.skill_point[GLADIATOR as usize],
                601 + 722,
                "second kill pays 601 + ceil(601*20/100) chain bonus",
            );
            let chain = c
                .status_effects
                .get(crate::status::ids::STATUS_EXP_CHAIN)
                .expect("EXP-chain status still armed");
            assert_eq!(chain.tier, 2, "chain advanced to tier 2");
        }

        let ids = drain_text_ids(&mut rx);
        assert!(
            ids.contains(&33919),
            "\"EXP chain\" row shipped on the chained kill: {ids:?}",
        );
    }

    fn content_session(script: &str) -> Session {
        let mut session = Session::new(SESSION_ID);
        session.current_zone_id = ZONE_ID;
        session.active_content_script = Some(ActiveContentScript {
            parent_zone_id: ZONE_ID,
            area_name: "test".into(),
            area_class_path: "/Area/PrivateArea/Test".into(),
            director_name: "TestDirector".into(),
            director_actor_id: 0x5FF8_0001,
            content_area_actor_id: 0x5FF8_0002,
            content_script: script.into(),
            warp_complete: true,
            spawned_actor_ids: Vec::new(),
            instance_id: 0,
            party_member: false,
        });
        session
    }

    /// Kills made under the three tutorial content scripts are skipped —
    /// their Lua `onUpdate` already self-pays a fixed AddExp, so the
    /// generic award double-paying was the hazard.
    #[tokio::test]
    async fn tutorial_content_kill_skips_generic_award() {
        let (world, registry, zone_arc, db, player_handle, _rx) = setup(1).await;
        world
            .upsert_session(content_session("SimpleContent30010"))
            .await;

        die_if_defender_fell(
            2,
            Some(PLAYER_ID),
            &registry,
            &world,
            &zone_arc,
            None,
            Some(&db),
        )
        .await;

        let c = player_handle.character.read().await;
        assert_eq!(
            c.battle_save.skill_point[GLADIATOR as usize], 0,
            "tutorial content self-pays via Lua — the generic award must skip",
        );
    }

    /// The man0l1 escort runs under a content script too, but it does
    /// NOT self-pay — retail screenshots show 601/625 EXP per ankle
    /// biter during the duty, so the generic award must fire for it.
    #[tokio::test]
    async fn escort_content_kill_still_awards() {
        let (world, registry, zone_arc, db, player_handle, _rx) = setup(1).await;
        world
            .upsert_session(content_session("SimpleContentMan0l101"))
            .await;

        die_if_defender_fell(
            2,
            Some(PLAYER_ID),
            &registry,
            &world,
            &zone_arc,
            None,
            Some(&db),
        )
        .await;

        let c = player_handle.character.read().await;
        assert_eq!(
            c.battle_save.skill_point[GLADIATOR as usize], 601,
            "non-tutorial content (escort) defers to the generic award",
        );
    }
}

#[cfg(test)]
mod pool_tick_sync_tests {
    use super::*;
    use crate::actor::Character;
    use crate::data::ClientHandle;
    use crate::runtime::actor_registry::{ActorHandle, ActorKindTag};
    use crate::status::outbox::StatusEvent;
    use crate::zone::navmesh::StubNavmeshLoader;

    const PLAYER_ID: u32 = 5;
    const SESSION_ID: u32 = 88;
    const ZONE_ID: u32 = 100;

    fn tempdb() -> String {
        common::test_db::fresh_blocking()
    }

    /// Zone 100 with one Player (session + client channel attached),
    /// pools at `hp`/`tp`, ready for a dispatched pool-tick event.
    async fn setup(
        hp: i16,
        tp: u16,
    ) -> (
        Arc<WorldManager>,
        Arc<ActorRegistry>,
        Arc<crate::database::Database>,
        ActorHandle,
        tokio::sync::mpsc::Receiver<Vec<u8>>,
    ) {
        let world = Arc::new(WorldManager::new());
        let registry = Arc::new(ActorRegistry::new());
        let mut zone = Zone::new(
            ZONE_ID,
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
        let mut ob = crate::zone::outbox::AreaOutbox::new();
        zone.core.add_actor(
            crate::zone::area::StoredActor {
                actor_id: PLAYER_ID,
                kind: crate::zone::area::ActorKind::Player,
                position: common::Vector3::ZERO,
                grid: (0, 0),
                is_alive: true,
            },
            &mut ob,
        );
        world.register_zone(zone).await;

        let mut player = Character::new(PLAYER_ID);
        player.chara.max_hp = 1000;
        player.chara.hp = hp;
        player.chara.max_mp = 500;
        player.chara.mp = 250;
        player.chara.tp = tp;
        player.base.zone_id = ZONE_ID;
        let handle = ActorHandle::new(PLAYER_ID, ActorKindTag::Player, ZONE_ID, SESSION_ID, player);
        registry.insert(handle.clone()).await;

        let (tx_ch, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
        world
            .register_client(SESSION_ID, ClientHandle::new(SESSION_ID, tx_ch))
            .await;
        let db = Arc::new(
            crate::database::Database::open(tempdb())
                .await
                .expect("test db"),
        );
        (world, registry, db, handle, rx)
    }

    /// True if any queued frame carries the `charaWork/stateAtQuicklyForAll`
    /// target path (the pool-gauge bundle).
    fn received_state_bundle(rx: &mut tokio::sync::mpsc::Receiver<Vec<u8>>) -> bool {
        let needle = b"charaWork/stateAtQuicklyForAll";
        let mut found = false;
        while let Ok(frame) = rx.try_recv() {
            if frame.windows(needle.len()).any(|w| w == needle) {
                found = true;
            }
        }
        found
    }

    /// A regen HpTick that moves the pool must ship the
    /// `charaWork/stateAtQuicklyForAll` bundle — pre-change the tick arms
    /// mutated memory only and the client gauge stayed frozen.
    #[tokio::test]
    async fn hp_tick_that_changes_pool_syncs_client() {
        let (world, registry, db, handle, mut rx) = setup(500, 0).await;
        let catalogs = std::sync::Arc::new(crate::lua::Catalogs::default());

        dispatch_status_event(
            &StatusEvent::HpTick {
                owner_actor_id: PLAYER_ID,
                delta: 20,
            },
            &registry,
            &world,
            &db,
            &catalogs,
        )
        .await;

        assert_eq!(handle.character.read().await.chara.hp, 520);
        assert!(
            received_state_bundle(&mut rx),
            "HP tick must ride the stateAtQuicklyForAll sync",
        );
    }

    /// A tick that clamps (full HP) produces zero wire traffic — the
    /// idle-at-full case must stay silent.
    #[tokio::test]
    async fn hp_tick_clamped_at_full_emits_nothing() {
        let (world, registry, db, handle, mut rx) = setup(1000, 0).await;
        let catalogs = std::sync::Arc::new(crate::lua::Catalogs::default());

        dispatch_status_event(
            &StatusEvent::HpTick {
                owner_actor_id: PLAYER_ID,
                delta: 20,
            },
            &registry,
            &world,
            &db,
            &catalogs,
        )
        .await;

        assert_eq!(handle.character.read().await.chara.hp, 1000);
        assert!(
            !received_state_bundle(&mut rx),
            "clamped tick must not emit a state bundle",
        );
    }

    /// TP decay ticks sync the client too (the TP gauge empties visibly),
    /// and a decay against an already-empty pool stays silent.
    #[tokio::test]
    async fn tp_tick_syncs_client_and_empty_pool_stays_silent() {
        let (world, registry, db, handle, mut rx) = setup(1000, 200).await;
        let catalogs = std::sync::Arc::new(crate::lua::Catalogs::default());

        dispatch_status_event(
            &StatusEvent::TpTick {
                owner_actor_id: PLAYER_ID,
                delta: -90,
            },
            &registry,
            &world,
            &db,
            &catalogs,
        )
        .await;
        assert_eq!(handle.character.read().await.chara.tp, 110);
        assert!(
            received_state_bundle(&mut rx),
            "TP decay must ride the stateAtQuicklyForAll sync",
        );

        {
            let mut c = handle.character.write().await;
            c.chara.tp = 0;
        }
        dispatch_status_event(
            &StatusEvent::TpTick {
                owner_actor_id: PLAYER_ID,
                delta: -90,
            },
            &registry,
            &world,
            &db,
            &catalogs,
        )
        .await;
        assert_eq!(handle.character.read().await.chara.tp, 0);
        assert!(
            !received_state_bundle(&mut rx),
            "empty-TP decay must not emit a state bundle",
        );
    }

    /// An ally healer pays its MP when its cast starts (ticker
    /// `start_ally_cast`), so the CastStart must carry its pools to the
    /// party: else the party list's MP gauge never moves (#346). A
    /// player's own CastStart stays as it was (its cost syncs at resolve).
    #[tokio::test]
    async fn ally_cast_start_syncs_its_pools() {
        const ALLY_ID: u32 = 0x4660_0007;
        let (world, registry, _db, _handle, mut rx) = setup(1000, 0).await;
        let zone = world.zone(ZONE_ID).await.expect("zone");
        {
            let mut ob = crate::zone::outbox::AreaOutbox::new();
            zone.write().await.core.add_actor(
                crate::zone::area::StoredActor {
                    actor_id: ALLY_ID,
                    kind: crate::zone::area::ActorKind::Ally,
                    position: common::Vector3::ZERO,
                    grid: (0, 0),
                    is_alive: true,
                },
                &mut ob,
            );
        }
        let mut ally = Character::new(ALLY_ID);
        ally.chara.max_hp = 500;
        ally.chara.hp = 500;
        ally.chara.max_mp = 400;
        ally.chara.mp = 395;
        ally.base.zone_id = ZONE_ID;
        registry
            .insert(ActorHandle::new(
                ALLY_ID,
                ActorKindTag::Ally,
                ZONE_ID,
                0,
                ally,
            ))
            .await;
        // Drain the setup traffic.
        let _ = received_state_bundle(&mut rx);

        let cast = |owner_actor_id| BattleEvent::CastStart {
            owner_actor_id,
            target_actor_id: PLAYER_ID,
            command_id: 27346,
            cast_time_ms: 2000,
            cast_type: 3,
        };
        dispatch_battle_event(&cast(ALLY_ID), &registry, &world, &zone, None, None).await;
        assert!(
            received_state_bundle(&mut rx),
            "an ally's cast start must sync its MP to the party",
        );

        dispatch_battle_event(&cast(PLAYER_ID), &registry, &world, &zone, None, None).await;
        assert!(
            !received_state_bundle(&mut rx),
            "a player's cast start pays nothing yet, so no pool sync",
        );
    }
}

#[cfg(test)]
mod kill_share_tests {
    use super::*;
    use crate::actor::Character;
    use crate::runtime::actor_registry::{ActorHandle, ActorKindTag};
    use crate::zone::navmesh::StubNavmeshLoader;

    /// Who shares a kill: the killer and the party members close to the
    /// monster; not a member far off, in another zone or content copy, dead
    /// or offline,
    /// and never a stranger standing next to it.
    #[tokio::test]
    async fn party_members_close_by_share_the_kill() {
        // Own ids: the party table is process-wide.
        let (killer, near, far, away, dead, offline, stranger, mob, copy2) =
            (9631u32, 9632, 9633, 9634, 9635, 9636, 9637, 9638, 9639);
        for m in [near, far, away, dead, offline, copy2] {
            crate::parties::join_for_test(killer, m).expect("party");
        }
        let registry = ActorRegistry::new();
        // (id, kind, zone, x, hp, session)
        let actors = [
            (killer, ActorKindTag::Player, 100, 2.0, 100, 1),
            (near, ActorKindTag::Player, 100, 30.0, 100, 2),
            (far, ActorKindTag::Player, 100, 80.0, 100, 3),
            (away, ActorKindTag::Player, 101, 1.0, 100, 4),
            (dead, ActorKindTag::Player, 100, 5.0, 0, 5),
            (offline, ActorKindTag::Player, 100, 5.0, 100, 0),
            (stranger, ActorKindTag::Player, 100, 1.0, 100, 7),
            (mob, ActorKindTag::BattleNpc, 100, 0.0, 0, 0),
            (copy2, ActorKindTag::Player, 100, 3.0, 100, 8),
        ];
        for (id, kind, zone, x, hp, session) in actors {
            let mut c = Character::new(id);
            c.base.zone_id = zone;
            c.base.position_x = x;
            c.chara.hp = hp;
            c.chara.max_hp = 100;
            registry
                .insert(ActorHandle::new(id, kind, zone, session, c))
                .await;
        }
        let zone = Arc::new(RwLock::new(Zone::new(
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
        )));
        {
            // the killer's party is in copy 1; copy2 stands in copy 2
            let mut z = zone.write().await;
            for id in [killer, near, far, dead, offline, stranger, mob] {
                z.core.set_instance(id, 1);
            }
            z.core.set_instance(copy2, 2);
        }
        let killer_handle = registry.get(killer).await.unwrap();
        let ids: Vec<u32> = kill_sharers(&killer_handle, mob, &registry, &zone)
            .await
            .iter()
            .map(|h| h.actor_id)
            .collect();
        assert_eq!(ids, vec![killer, near]);
    }
}
