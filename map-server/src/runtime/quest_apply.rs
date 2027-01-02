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

//! Shared quest-mutation command application.
//!
//! Both the packet processor (`map-server/src/processor.rs`) and the
//! battle-path quest-hook dispatcher (`runtime/quest_hook.rs`) need to
//! drain `LuaCommand::Quest*` / `AddExp` / `AddGil` variants the same
//! way. This module holds the free-function version so neither caller
//! owns the logic — the processor forwards its runtime-safe arms here,
//! and `fire_on_kill_bnpc` can route hook-emitted commands through the
//! same pipeline without needing an `Arc<PacketProcessor>` threaded
//! through the battle dispatcher.
//!
//! Callers still need a `Database` / `ActorRegistry` / `WorldManager`
//! (for ENPC broadcasts) + optional `LuaEngine` (for auto-fire hooks
//! like `onStateChange` from a `QuestStartSequence` command).
//!
//! Login-flow-only commands (`SetLoginDirector`, `CreateDirector`,
//! `SetPos` during tutorial spawn) stay on the processor because they
//! mutate session state this module doesn't see. `KickEvent` has TWO
//! homes by design: the processor's login arm captures into
//! `session.pending_kick_event` (deferred emission at the end of the
//! zone-in bundle / pre-warp window), while the runtime arm here sends
//! immediately — the mid-flow `kickEventContinue` shape drained from
//! ticker/signal contexts where no bundle is coming. (#28 S1.1.)

#![allow(dead_code)]

use std::sync::Arc;

use crate::actor::quest::{AddEnpcOutcome, QuestEnpc};
use crate::database::Database;
use crate::lua::LuaCommandKind;
use crate::lua::LuaEngine;
use crate::runtime::actor_registry::{ActorHandle, ActorKindTag, ActorRegistry};
use crate::world_manager::WorldManager;

/// Whether `apply_runtime_lua_command` consumed the command. `false` means
/// the variant is login-scoped (processor handles it) or simply unrecognised.
pub type Handled = bool;

/// Dispatch a single `LuaCommand` through the runtime-safe command set
/// (Quest* mutations, AddExp, AddGil, Die/Revive) using only the four
/// long-lived Arcs every runtime subsystem holds. Returns `true` when
/// the command was recognised + applied; `false` when the caller should
/// fall back to its own handler (login-scoped variants).
pub async fn apply_runtime_lua_command(
    cmd: LuaCommandKind,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) -> Handled {
    use LuaCommandKind as LC;
    match cmd {
        // Grand Company standing: the company officers enlist and promote
        // from their own scripts, whose commands drain here.
        LC::JoinGC { player_id, gc } => {
            crate::runtime::gc_apply::apply_join_gc(registry, db, world, player_id, gc).await;
            true
        }
        LC::SetGCRank {
            player_id,
            gc,
            rank,
        } => {
            crate::runtime::gc_apply::apply_set_gc_rank(registry, db, world, player_id, gc, rank)
                .await;
            true
        }
        LC::AddSeals {
            player_id,
            gc,
            amount,
        } => {
            crate::runtime::gc_apply::apply_add_seals(registry, db, world, player_id, gc, amount)
                .await;
            true
        }
        LC::PromoteGC { player_id, gc } => {
            crate::runtime::gc_apply::apply_promote_gc(registry, db, world, player_id, gc).await;
            true
        }
        LC::SetPool {
            actor_id,
            kind,
            value,
        } => {
            apply_set_pool(registry, world, actor_id, kind, value).await;
            true
        }
        LC::AddQuest {
            player_id,
            quest_id,
        } => {
            apply_add_quest(player_id, quest_id, registry, db, world, lua).await;
            true
        }
        LC::CompleteQuest {
            player_id,
            quest_id,
        } => {
            apply_complete_quest(player_id, quest_id, registry, db, world, lua).await;
            true
        }
        LC::AbandonQuest {
            player_id,
            quest_id,
            from_journal,
        } => {
            apply_abandon_quest(player_id, quest_id, from_journal, registry, db, world, lua).await;
            true
        }
        LC::QuestClearData {
            player_id,
            quest_id,
        } => {
            apply_quest_mutation(player_id, quest_id, registry, db, |q| q.clear_data()).await;
            true
        }
        LC::QuestClearFlags {
            player_id,
            quest_id,
        } => {
            apply_quest_mutation(player_id, quest_id, registry, db, |q| q.clear_flags()).await;
            true
        }
        LC::QuestSetFlag {
            player_id,
            quest_id,
            bit,
        } => {
            apply_quest_mutation(player_id, quest_id, registry, db, |q| q.set_flag(bit)).await;
            true
        }
        LC::QuestClearFlag {
            player_id,
            quest_id,
            bit,
        } => {
            apply_quest_mutation(player_id, quest_id, registry, db, |q| q.clear_flag(bit)).await;
            true
        }
        LC::QuestSetCounter {
            player_id,
            quest_id,
            idx,
            value,
        } => {
            apply_quest_mutation(player_id, quest_id, registry, db, |q| {
                q.set_counter(idx as usize, value)
            })
            .await;
            true
        }
        LC::QuestIncCounter {
            player_id,
            quest_id,
            idx,
        } => {
            apply_quest_mutation(player_id, quest_id, registry, db, |q| {
                q.inc_counter(idx as usize);
            })
            .await;
            true
        }
        LC::QuestDecCounter {
            player_id,
            quest_id,
            idx,
        } => {
            apply_quest_mutation(player_id, quest_id, registry, db, |q| {
                q.dec_counter(idx as usize);
            })
            .await;
            true
        }
        LC::QuestStartSequence {
            player_id,
            quest_id,
            sequence,
        } => {
            apply_quest_start_sequence(player_id, quest_id, sequence, registry, db, world, lua)
                .await;
            true
        }
        LC::QuestSetEnpc {
            player_id,
            quest_id,
            actor_class_id,
            quest_flag_type,
            is_talk_enabled,
            is_push_enabled,
            is_emote_enabled,
            is_spawned,
        } => {
            apply_quest_set_enpc(
                player_id,
                quest_id,
                actor_class_id,
                quest_flag_type,
                is_talk_enabled,
                is_push_enabled,
                is_emote_enabled,
                is_spawned,
                registry,
                world,
            )
            .await;
            true
        }
        LC::QuestUpdateEnpcs {
            player_id,
            quest_id,
        } => {
            apply_quest_update_enpcs(player_id, quest_id, registry, db, world, lua).await;
            true
        }
        LC::SetQuestComplete {
            player_id,
            quest_id,
            flag,
        } => {
            apply_set_quest_complete(player_id, quest_id, flag, registry, db).await;
            true
        }
        // `GetWorldManager():DoPlayerMoveInZone(...)` / `WarpToPosition`
        // from a quest/NPC hook. The login pipeline handles this command
        // in `PacketProcessor::apply_login_lua_command`, but the quest
        // drain (chat-resume `apply_event_script_commands` → here) had
        // NO arm — so man0u0's `onPush(EXIT_TRIGGER)` bounce and the
        // OpeningStoper "exit" bounce played their dialogue and then
        // silently dropped the move, letting the player walk out of the
        // Ul'dah opening zone (issue #26 retest).
        LC::WarpToPosition {
            actor_id,
            x,
            y,
            z,
            rotation,
            spawn_type,
        } => {
            apply_warp_to_position_runtime(
                actor_id, x, y, z, rotation, spawn_type, registry, world,
            )
            .await;
            true
        }
        // `player:SendGameMessage(...)` from a quest/NPC hook — e.g. the
        // opening stoppers' "caution" circle (text 34109 "off limits").
        LC::SendGameMessage {
            actor_id,
            text_owner_id,
            text_id,
            log_type,
            params,
        } => {
            apply_send_game_message(
                actor_id,
                text_owner_id,
                text_id,
                log_type,
                &params,
                registry,
                world,
            )
            .await;
            true
        }
        // `player:SendMessage(messageType, sender, text)` from a
        // quest/NPC hook — the raw 0x0003 chat-log line (shop/retainer
        // error feedback, new-player notices, NPC-linkshell glow toast
        // `[sheet:...]`). Previously fell through to the "unhandled" log,
        // so all 101 live `:SendMessage(...)` call sites were silently
        // dropped on the runtime drain path.
        LC::SendMessage {
            actor_id,
            message_type,
            sender,
            text,
        } => {
            apply_send_message(actor_id, message_type, &sender, &text, registry, world).await;
            true
        }
        LC::OpenDungeonChest {
            player_id,
            chest_actor_id,
            loot,
        } => {
            crate::runtime::dungeon_chest::open(
                player_id,
                chest_actor_id,
                &loot,
                registry,
                db,
                world,
                lua,
            )
            .await;
            true
        }
        // `player:UnlockAetheryteNode(id)` — first-touch aetheryte
        // attunement from AetheryteParent.lua / AetheryteChild.lua
        // `onEventStarted` (Garlemald-Server #46, round 5). The
        // aetheryte-touch event runs on this runtime drain, so this
        // arm is the live path; the login applier carries a mirror
        // arm for hook symmetry.
        LC::UnlockAetheryte {
            player_id,
            aetheryte_id,
        } => {
            apply_unlock_aetheryte(player_id, aetheryte_id, registry, db, world).await;
            true
        }
        // The linkshell NPC (crate::linkshells). Creation answers the
        // script waiting on `ls_result` with Meteor's result code.
        LC::LinkshellCreate {
            player_id,
            name,
            crest,
        } => {
            let code =
                crate::linkshells::create(registry, world, db, player_id, &name, crest).await;
            if let Some(lua) = lua {
                let cmds = lua.fire_owner_signal_and_drain(player_id, "ls_result", code);
                Box::pin(crate::event::dispatcher::apply_resumed_event_commands(
                    player_id, cmds, registry, world, db, lua,
                ))
                .await;
            }
            true
        }
        LC::LinkshellCrestModify {
            player_id,
            name,
            crest,
        } => {
            crate::linkshells::change_crest(registry, world, db, player_id, &name, crest).await;
            true
        }
        LC::LinkshellDelete { player_id, name } => {
            crate::linkshells::disband(registry, world, db, player_id, &name).await;
            true
        }
        LC::LinkshellInvite {
            player_id,
            name,
            invitee,
        } => {
            crate::linkshells::invite(registry, world, db, player_id, &name, invitee).await;
            true
        }
        LC::LinkshellInviteCancel { player_id } => {
            crate::linkshells::cancel_invite(registry, world, player_id).await;
            true
        }
        LC::LinkshellLeave { player_id, name } => {
            crate::linkshells::leave(registry, world, db, player_id, &name).await;
            true
        }
        LC::LinkshellKick {
            player_id,
            name,
            kicked,
        } => {
            crate::linkshells::kick(registry, world, db, player_id, &name, &kicked).await;
            true
        }
        LC::LinkshellChangeActive { player_id, name } => {
            crate::linkshells::change_active(registry, world, db, player_id, &name).await;
            true
        }
        LC::LinkshellRankChange {
            player_id,
            name,
            member,
            rank,
        } => {
            crate::linkshells::change_rank(registry, world, db, player_id, &name, &member, rank)
                .await;
            true
        }
        LC::BazaarDeal {
            player_id,
            server_item_id,
            item_package,
            slot,
            mode,
            quantity,
            price,
        } => {
            crate::runtime::bazaar_apply::deal(
                registry,
                world,
                db,
                player_id,
                crate::runtime::bazaar_apply::DealArgs {
                    server_item_id,
                    item_package,
                    slot,
                    mode,
                    quantity,
                    price,
                },
            )
            .await;
            true
        }
        LC::BazaarSeek { player_id, args } => {
            crate::runtime::bazaar_apply::seek(registry, world, db, player_id, args).await;
            true
        }
        LC::BazaarFill { player_id, args } => {
            crate::runtime::bazaar_apply::fill(registry, world, db, player_id, args).await;
            true
        }
        LC::BazaarUndeal {
            player_id,
            server_item_id,
            slot,
        } => {
            crate::runtime::bazaar_apply::undeal(
                registry,
                world,
                db,
                player_id,
                server_item_id,
                slot,
            )
            .await;
            true
        }
        LC::BazaarBuy {
            player_id,
            seller,
            server_item_id,
            slot,
            price,
            quantity,
        } => {
            crate::runtime::bazaar_apply::buy(
                registry,
                world,
                db,
                player_id,
                crate::runtime::bazaar_apply::BuyArgs {
                    seller,
                    server_item_id,
                    slot,
                    price,
                    quantity,
                },
            )
            .await;
            true
        }
        LC::TradeInvite { player_id, target } => {
            crate::runtime::trade_apply::invite(registry, world, db, lua, player_id, &target).await;
            true
        }
        LC::TradeAnswer { player_id, accept } => {
            crate::runtime::trade_apply::answer(registry, world, db, lua, player_id, accept).await;
            true
        }
        LC::TradeCancel { player_id } => {
            crate::runtime::trade_apply::end(registry, world, db, player_id, Some(player_id)).await;
            true
        }
        LC::TradePollSent {
            player_id,
            revision,
        } => {
            crate::runtime::trade_apply::poll_sent(registry, world, db, lua, player_id, revision)
                .await;
            true
        }
        LC::TradeOffer {
            player_id,
            trade_slot,
            owner_actor,
            item_package,
            item_slot,
            quantity,
        } => {
            crate::runtime::trade_apply::offer(
                registry,
                world,
                db,
                player_id,
                trade_slot,
                crate::runtime::trade_apply::ItemRef {
                    owner_actor,
                    item_package,
                    item_slot,
                },
                quantity,
            )
            .await;
            true
        }
        LC::TradeClear {
            player_id,
            trade_slot,
        } => {
            crate::runtime::trade_apply::clear(registry, world, db, player_id, trade_slot).await;
            true
        }
        LC::TradeOk {
            player_id,
            window_current,
        } => {
            crate::runtime::trade_apply::ok(registry, world, db, lua, player_id, window_current)
                .await;
            true
        }
        LC::TradeReEdit { player_id } => {
            crate::runtime::trade_apply::re_edit(world, player_id);
            true
        }
        LC::PartyInvite { player_id, target } => {
            crate::parties::invite(registry, world, db, player_id, &target).await;
            true
        }
        LC::PartyLeave { player_id } => {
            crate::parties::leave(registry, world, db, player_id).await;
            true
        }
        LC::PartyDisband { player_id } => {
            crate::parties::disband(registry, world, player_id).await;
            true
        }
        LC::PartyKick { player_id, target } => {
            crate::parties::kick(registry, world, db, player_id, &target).await;
            true
        }
        LC::PartyPromote { player_id, target } => {
            crate::parties::promote(registry, world, db, player_id, &target).await;
            true
        }
        // 0x2711 a party offer, 0x2712 a linkshell one
        LC::GroupInviteResult {
            player_id,
            group_type,
            result,
        } => {
            if group_type == 0x2712 {
                crate::linkshells::invite_result(registry, world, db, player_id, result).await;
            } else if group_type == crate::parties::INVITE_COMMAND_PARTY {
                crate::parties::invite_result(registry, world, db, player_id, result).await;
            } else {
                tracing::info!(
                    player = player_id,
                    group_type,
                    result,
                    "group invite result for a group this server doesn't handle yet"
                );
            }
            true
        }
        // `player:SendGameMessageLocalizedDisplayName(...)` — the NPC
        // linkshell narration line (0x0161 DispId-sender family).
        LC::SendGameMessageLocalizedDisplayName {
            player_id,
            text_owner_actor_id,
            text_id,
            log_type,
            display_id,
            sender_name,
            params,
        } => {
            apply_send_game_message_localized_display_name(
                player_id,
                text_owner_actor_id,
                text_id,
                log_type,
                display_id,
                sender_name.as_deref(),
                &params,
                registry,
                world,
            )
            .await;
            true
        }
        LC::AddExp {
            actor_id,
            class_id,
            exp,
        } => {
            apply_add_exp(actor_id, class_id, exp, registry, db, Some(world), lua).await;
            true
        }
        LC::AddGil { actor_id, amount } => {
            apply_add_gil(actor_id, amount, registry, Some(world), db).await;
            true
        }
        LC::EarnAchievement {
            actor_id,
            achievement_id,
            points,
        } => {
            apply_earn_achievement(actor_id, achievement_id, points, registry, world, db).await;
            true
        }
        LC::SetTitle { actor_id, title_id } => {
            apply_set_title(actor_id, title_id, registry, world, db).await;
            true
        }
        // NPC-linkshell scratchpad writes — these ride quest hooks that
        // often park on a callClientFunction coroutine (man0l1 Baderon
        // talk), so the NewNpcLsMsg / ReadNpcLsMsg / EndOfNpcLsMsgs burst
        // is drained HERE on the EventUpdate resume. Without these arms
        // the flashing-pearl glow (PlayerSetNpcLs) was dropped → onNpcLS
        // unreachable → endTutorialMode never fired. (Garlemald-Server
        // #46 live test round 2.)
        LC::PlayerSetNpcLs {
            player_id,
            npc_ls_id,
            state,
        } => {
            apply_player_set_npc_ls(player_id, npc_ls_id, state, registry, db, world).await;
            true
        }
        LC::QuestSetNpcLsFrom {
            player_id,
            quest_id,
            from,
        } => {
            apply_quest_set_npc_ls_from(player_id, quest_id, from, registry, db, world).await;
            true
        }
        LC::QuestIncrementNpcLsMsgStep {
            player_id,
            quest_id,
        } => {
            apply_quest_increment_npc_ls_msg_step(player_id, quest_id, registry, db).await;
            true
        }
        LC::QuestClearNpcLs {
            player_id,
            quest_id,
        } => {
            apply_quest_clear_npc_ls(player_id, quest_id, registry, db).await;
            true
        }
        LC::AddItem {
            actor_id,
            item_package,
            item_id,
            quantity,
            quality,
        } => {
            apply_add_item_quality(
                actor_id,
                item_package,
                item_id,
                quantity,
                quality,
                registry,
                Some(world),
                db,
            )
            .await;
            // Tier 3 #13 — tick any accepted fieldcraft leves whose
            // objective targets this item. Runs after `apply_add_item`
            // so the DB write sequence is: inventory row → leve
            // progress. Short-circuits cleanly when the catalog isn't
            // installed (fresh-DB boot) or the player has no matching
            // active leve.
            if item_package == crate::inventory::PKG_NORMAL && quantity > 0 && item_id != 0 {
                let delta = quantity.min(u16::MAX as i32) as u16;
                advance_fieldcraft_leves(actor_id, item_id, delta, registry, db, lua).await;
            }
            true
        }
        // Quest items handed over in a talk (a key item delivered to its
        // recipient) drain here, not through the processor.
        LC::RemoveItem {
            actor_id,
            item_package,
            catalog_id,
            quantity,
        } => {
            apply_remove_item(
                actor_id,
                item_package,
                catalog_id,
                quantity,
                registry,
                Some(world),
                db,
            )
            .await;
            true
        }
        LC::TakeBackItem {
            actor_id,
            catalog_id,
            quantity,
        } => {
            apply_take_back_item(actor_id, catalog_id, quantity, registry, Some(world), db).await;
            true
        }
        LC::RemoveItemAtSlot {
            actor_id,
            item_package,
            slot,
            quantity,
            expected_unique_id,
        } => {
            apply_remove_item_at_slot(
                actor_id,
                item_package,
                slot,
                quantity,
                expected_unique_id,
                registry,
                Some(world),
                db,
            )
            .await;
            true
        }
        LC::SellItemAtSlot {
            actor_id,
            slot,
            quantity,
            item_id,
            quality,
            unit_price,
            currency,
        } => {
            apply_sell_item_at_slot(
                actor_id, slot, quantity, item_id, quality, unit_price, currency, registry, world,
                db,
            )
            .await;
            true
        }
        LC::AddItemToRetainer {
            retainer_id,
            item_package,
            item_id,
            quantity,
        } => {
            apply_add_item_to_retainer(retainer_id, item_package, item_id, quantity, db).await;
            true
        }
        // Garlemald-Server #28 — `player:GetEquipment():Set(...)`. Equip
        // the bag items the per-class `equipClassItems` table names into
        // the matching gear slots, but only when the slot is currently
        // EMPTY (idempotent backfill — see `apply_equip_from_package`).
        LC::EquipFromPackage {
            player_id,
            gear_slots,
            src_positions,
            src_package,
        } => {
            apply_equip_from_package(
                player_id,
                &gear_slots,
                &src_positions,
                src_package,
                registry,
                db,
                world,
                lua,
            )
            .await;
            true
        }
        LC::HandInRegionalLeve { player_id, leve_id } => {
            let _ = apply_regional_leve_hand_in(player_id, leve_id, registry, Some(world), db, lua)
                .await;
            true
        }
        LC::AddGuildleve {
            player_id,
            guildleve_id,
            spend,
        } => {
            crate::leve::battle::add(player_id, guildleve_id, spend, registry, world, db).await;
            true
        }
        LC::SpendLeveAllowance { player_id } => {
            crate::leve::allowance::spend(player_id, registry, db).await;
            true
        }
        // Point Allotment's Apply and the guild shop's Undo come after a
        // `callClientFunction`, so they drain here on resume, not through the
        // processor; without these arms both were dropped at `_ => false`.
        LC::SetBonusPoints { player_id, points } => {
            Box::pin(crate::runtime::bonus_points::set(
                player_id, points, registry, world, lua, db,
            ))
            .await;
            true
        }
        LC::ResetBonusPoints { player_id } => {
            Box::pin(crate::runtime::bonus_points::reset(
                player_id, registry, world, lua, db,
            ))
            .await;
            true
        }
        LC::AcceptFactionLeve {
            player_id,
            guildleve_id,
        } => {
            crate::leve::faction::accept(player_id, guildleve_id, registry, world, db, lua).await;
            true
        }
        LC::AddFactionCredits {
            player_id,
            faction,
            amount,
        } => {
            crate::leve::faction::add_credits(player_id, faction, amount, registry, db).await;
            true
        }
        LC::SpendAnima { player_id, amount } => {
            crate::runtime::anima::spend(player_id, amount, registry, db).await;
            true
        }
        LC::GainAnima { player_id, amount } => {
            crate::runtime::anima::gain(player_id, amount, registry, db).await;
            true
        }
        LC::StartBattleleve {
            player_id,
            guildleve_id,
            difficulty,
        } => {
            crate::stack::boxed(|| {
                crate::leve::battle::start(
                    player_id,
                    guildleve_id,
                    difficulty,
                    registry,
                    world,
                    db,
                    lua,
                    crate::runtime::clock::server_now_ms(),
                )
            })
            .await;
            true
        }
        LC::OpenLeveCrate {
            player_id,
            crate_actor_id,
        } => {
            crate::leve::battle::on_crate(
                player_id,
                crate_actor_id,
                registry,
                world,
                db,
                crate::runtime::clock::server_now_ms(),
            )
            .await;
            true
        }
        LC::LeveGatherVisit {
            player_id,
            zone_id,
            unique_id,
            gained,
        } => {
            crate::leve::battle::on_gather(
                player_id,
                zone_id,
                &unique_id,
                gained,
                registry,
                world,
                db,
                crate::runtime::clock::server_now_ms(),
            )
            .await;
            true
        }
        LC::AbandonBattleleve { player_id } => {
            crate::leve::battle::abandon(
                player_id,
                registry,
                world,
                db,
                crate::runtime::clock::server_now_ms(),
            )
            .await;
            true
        }
        LC::LowerBattleleveDifficulty {
            player_id,
            difficulty,
        } => {
            crate::leve::battle::lower_difficulty_boxed(
                player_id, difficulty, registry, world, db, lua,
            )
            .await;
            true
        }
        LC::AcceptRegionalLeve {
            player_id,
            leve_id,
            difficulty,
        } => {
            let _ =
                apply_accept_regional_leve(player_id, leve_id, difficulty, registry, db, lua).await;
            true
        }
        LC::PurchaseRetainerBazaarItem {
            buyer_id,
            retainer_id,
            server_item_id,
        } => {
            let _ = apply_purchase_retainer_bazaar_item(buyer_id, retainer_id, server_item_id, db)
                .await;
            true
        }
        LC::TryStatus {
            source_actor_id,
            target_actor_id,
            status_id,
            duration_s,
            magnitude,
            tick_ms,
            tier,
        } => {
            let _ = apply_try_status(
                source_actor_id,
                target_actor_id,
                status_id,
                duration_s,
                magnitude,
                tick_ms,
                tier,
                registry,
                db,
                world,
                lua,
            )
            .await;
            true
        }
        LC::QuestOnNotice {
            player_id,
            quest_id,
        } => {
            apply_quest_on_notice(player_id, quest_id, registry, db, world, lua).await;
            true
        }
        // --- Director outbox ops --------------------------------------
        //
        // Leve-side bindings — `director:StartGuildleve()`,
        // `EndGuildleve`, etc. The runtime drain needs to handle
        // these because scheduler-resumed director `main` coroutines
        // (parked on `wait(N)`) emit them from inside
        // `runtime::ticker::tick_once`, where the PacketProcessor's
        // `apply_login_lua_command` isn't reachable. Same lock +
        // drain shape as the processor's `apply_director_outbox_op`
        // helper.
        LC::EndGuildleve {
            director_actor_id,
            was_completed,
        } => {
            let now = common::utils::unix_timestamp() as u32;
            apply_director_outbox_op(
                director_actor_id,
                "EndGuildleve",
                registry,
                db,
                world,
                |gld, ob| gld.end_guildleve(now, was_completed, ob),
            )
            .await;
            true
        }
        LC::StartGuildleve { director_actor_id } => {
            let now = common::utils::unix_timestamp() as u32;
            apply_director_outbox_op(
                director_actor_id,
                "StartGuildleve",
                registry,
                db,
                world,
                |gld, ob| gld.start_guildleve(now, ob),
            )
            .await;
            true
        }
        LC::AbandonGuildleve { director_actor_id } => {
            let now = common::utils::unix_timestamp() as u32;
            apply_director_outbox_op(
                director_actor_id,
                "AbandonGuildleve",
                registry,
                db,
                world,
                |gld, ob| gld.abandon_guildleve(now, ob),
            )
            .await;
            true
        }
        LC::UpdateAimNumNow {
            director_actor_id,
            index,
            value,
        } => {
            apply_director_outbox_op(
                director_actor_id,
                "UpdateAimNumNow",
                registry,
                db,
                world,
                |gld, ob| gld.update_aim_num_now(index, value, ob),
            )
            .await;
            true
        }
        LC::UpdateUiState {
            director_actor_id,
            index,
            value,
        } => {
            apply_director_outbox_op(
                director_actor_id,
                "UpdateUIState",
                registry,
                db,
                world,
                |gld, ob| gld.update_ui_state(index, value, ob),
            )
            .await;
            true
        }
        LC::UpdateMarkers {
            director_actor_id,
            index,
            x,
            y,
            z,
        } => {
            apply_director_outbox_op(
                director_actor_id,
                "UpdateMarkers",
                registry,
                db,
                world,
                |gld, ob| gld.update_marker(index, x, y, z, ob),
            )
            .await;
            true
        }
        LC::SyncAllInfo { director_actor_id } => {
            apply_director_outbox_op(
                director_actor_id,
                "SyncAllInfo",
                registry,
                db,
                world,
                |gld, ob| gld.sync_all(ob),
            )
            .await;
            true
        }
        LC::AddRetainerBazaarItem {
            retainer_id,
            item_id,
            quantity,
            quality,
            price_gil,
        } => {
            apply_add_retainer_bazaar_item(retainer_id, item_id, quantity, quality, price_gil, db)
                .await;
            true
        }
        LC::SetActorMod {
            actor_id,
            modifier_key,
            value,
        } => {
            apply_set_actor_mod(actor_id, modifier_key, value, registry).await;
            if modifier_key == crate::actor::Modifier::MinimumHpLock.as_u32() && value == 0 {
                heal_if_left_at_hp_pin(registry, world, actor_id).await;
            }
            true
        }
        LC::MonsterMove {
            actor_id,
            command_id,
            learn,
        } => {
            apply_monster_move(actor_id, command_id, learn, registry, lua).await;
            true
        }
        LC::ActorEngage {
            actor_id,
            target_actor_id,
        } => {
            apply_actor_engage(actor_id, target_actor_id, registry, world).await;
            true
        }
        LC::ChangeState {
            actor_id,
            main_state,
        } => {
            apply_change_state(actor_id, main_state, registry, world, lua).await;
            true
        }
        // `player:Revive()` from a command or event script (Return inside
        // a dungeon copy); the login hooks have their own arm.
        LC::Revive { actor_id } => {
            let zone_id = match registry.get(actor_id).await {
                Some(h) => h.zone_id,
                None => return true,
            };
            if let Some(zone) = world.zone(zone_id).await {
                crate::runtime::dispatcher::apply_revive(actor_id, registry, world, &zone).await;
            }
            true
        }
        LC::DirectorAddMember {
            director_actor_id,
            member_actor_id,
        } => {
            crate::stack::boxed(|| {
                apply_director_add_member(director_actor_id, member_actor_id, world)
            })
            .await;
            true
        }
        LC::PartyAddMember {
            leader_actor_id,
            member_actor_id,
        } => {
            apply_party_add_member(leader_actor_id, member_actor_id, registry, world).await;
            true
        }
        LC::PlayAnimation {
            actor_id,
            animation_id,
        } => {
            apply_play_animation(actor_id, animation_id, registry, world).await;
            true
        }
        LC::ChangeMusic {
            player_id,
            music_id,
        } => {
            apply_change_music(player_id, music_id, registry, world).await;
            true
        }
        LC::ResetMusic { player_id } => {
            apply_reset_music(player_id, registry, world).await;
            true
        }
        LC::SetMountState { player_id, state } => {
            apply_set_mount_state(player_id, state, registry, world, db).await;
            true
        }
        LC::SendMountAppearance { player_id } => {
            apply_send_mount_appearance(player_id, registry, world).await;
            true
        }
        LC::ChangeSpeed {
            player_id,
            stop,
            walk,
            run,
            active,
        } => {
            apply_change_speed(player_id, stop, walk, run, active, registry, world).await;
            true
        }
        LC::SendDataPacket { player_id, params } => {
            apply_send_data_packet(player_id, &params, registry, world).await;
            true
        }
        LC::DespawnActor { zone_id, actor_id } => {
            apply_despawn_actor(zone_id, actor_id, registry, world).await;
            true
        }
        LC::HideActor {
            player_id,
            actor_id,
        } => {
            apply_hide_actor(player_id, actor_id, registry, world).await;
            true
        }
        LC::HideActorByUniqueId {
            player_id,
            unique_id,
            zone_id,
            hidden,
        } => {
            apply_hide_actor_by_unique_id(player_id, &unique_id, zone_id, hidden, registry, world)
                .await;
            true
        }
        LC::RestGatherNode {
            zone_id,
            unique_id,
            seconds,
        } => {
            match world.gather_node_actor_id(zone_id, &unique_id).await {
                Some(actor_id) => world.rest_gather_node(actor_id, seconds).await,
                None => tracing::debug!(zone_id, %unique_id, "RestGatherNode: no live gather node"),
            }
            true
        }
        LC::UseFishingTackle {
            player_id,
            catalog_id,
        } => {
            crate::gathering::tackle::use_tackle(player_id, catalog_id, registry, Some(world), db)
                .await;
            true
        }
        LC::RestGatherNodeForPlayer {
            player_id,
            zone_id,
            unique_id,
            seconds,
        } => {
            let Some(node) = world.gather_node_actor_id(zone_id, &unique_id).await else {
                tracing::debug!(zone_id, %unique_id, "RestGatherNodeForMe: no live gather node");
                return true;
            };
            let session_id = match registry.get(player_id).await {
                Some(h) => h.session_id,
                None => 0,
            };
            let removed = world
                .rest_gather_node_for_player(node, player_id, session_id, seconds)
                .await;
            tracing::info!(
                player = player_id,
                node = format!("0x{node:08X}"),
                seconds,
                removed,
                "gather point rests for one player",
            );
            true
        }
        LC::HateContainerAddBaseHate {
            actor_id,
            target_actor_id,
        } => {
            apply_hate_container_add_base_hate(actor_id, target_actor_id, registry).await;
            true
        }
        LC::MoveActorToPosition {
            actor_id,
            x,
            y,
            z,
            rotation,
            move_state,
        } => {
            apply_move_actor_to_position(actor_id, x, y, z, rotation, move_state, registry, world)
                .await;
            true
        }
        LC::SetActorTargetAnimated {
            source_actor_id,
            target_actor_id,
        } => {
            apply_set_actor_target_animated(source_actor_id, target_actor_id, registry, world)
                .await;
            true
        }
        LC::KickEvent {
            player_id,
            actor_id,
            trigger,
            args,
        } => {
            crate::stack::boxed(|| {
                apply_kick_event(player_id, actor_id, &trigger, &args, registry, world)
            })
            .await;
            true
        }
        LC::DoZoneChange {
            player_id,
            zone_id,
            private_area,
            private_area_type,
            spawn_type,
            x,
            y,
            z,
            rotation,
        } => {
            crate::stack::boxed(|| {
                apply_do_zone_change(
                    player_id,
                    zone_id,
                    private_area,
                    private_area_type,
                    spawn_type,
                    x,
                    y,
                    z,
                    rotation,
                    registry,
                    db,
                    world,
                    lua,
                )
            })
            .await;
            true
        }
        LC::LeaveContent { player_id } => {
            crate::stack::boxed(|| apply_leave_content(player_id, registry, world, lua)).await;
            true
        }
        LC::ContentFinished {
            parent_zone_id,
            area_name,
            instance_id,
        } => {
            crate::stack::boxed(|| {
                apply_content_finished(
                    parent_zone_id,
                    &area_name,
                    instance_id,
                    registry,
                    world,
                    lua,
                )
            })
            .await;
            true
        }
        // DoEmote reaches the runtime drain when a *command* script emits it —
        // EmoteStandardCommand.lua's `player:doEmote(...)` for a free emote from
        // the menu is dispatched via dispatch_command_script ->
        // apply_event_script_commands -> here (NOT the login applier the quest
        // onEmote hook uses). Without this arm the emote animation packet was
        // dropped, so emotes only played inside a scripted quest interaction.
        // Mirrors the processor's `apply_do_emote` fan-out. (Garlemald-Server #46.)
        // `player:SetSNpc(...)` from a quest talk (Fade to White's Path
        // companion choice) reaches this drain, not the login applier, and
        // fell through as unhandled: the choice was never kept, so every
        // later companion scene was given skin 0 and stalled. Mirrors the
        // processor's `apply_set_snpc`.
        LC::SetSNpc {
            player_id,
            nickname,
            actor_class_id,
            personality,
        } => {
            if let Some(handle) = registry.get(player_id).await {
                let skin = actor_class_id.saturating_sub(1_070_000) as u8;
                let coordinate = {
                    let mut c = handle.character.write().await;
                    c.chara.snpc_nickname = nickname.clone();
                    c.chara.snpc_skin = skin;
                    c.chara.snpc_personality = personality;
                    c.chara.snpc_coordinate
                };
                match db
                    .save_snpc(player_id, nickname, skin, personality, coordinate)
                    .await
                {
                    Ok(()) => {
                        tracing::info!(player = player_id, skin, personality, "SetSNpc applied")
                    }
                    Err(e) => {
                        tracing::warn!(player = player_id, err = %e, "SetSNpc: DB persist failed")
                    }
                }
            }
            true
        }
        LC::DoEmote {
            actor_id,
            target_actor_id,
            emote_id,
            message_id,
        } => {
            if registry.get(actor_id).await.is_some() {
                let bytes = crate::packets::send::actor::build_actor_do_emote(
                    actor_id,
                    emote_id,
                    target_actor_id,
                    message_id,
                )
                .to_bytes();
                crate::runtime::dispatcher::send_to_self_if_player(
                    registry,
                    world,
                    actor_id,
                    bytes.clone(),
                )
                .await;
                crate::runtime::dispatcher::broadcast_to_neighbours(
                    world, registry, actor_id, bytes,
                )
                .await;
                // the Bombard King of `worldend` only falls to /firedance (boxed: its
                // death runs back through this applier)
                Box::pin(crate::command_processor::world_end::on_emote(
                    actor_id,
                    target_actor_id,
                    emote_id,
                    registry,
                    world,
                ))
                .await;
                // a /poke can show a battle leve's disguised target
                Box::pin(crate::leve::battle::on_emote(
                    actor_id,
                    target_actor_id,
                    emote_id,
                    registry,
                    world,
                    db,
                    lua,
                ))
                .await;
            }
            true
        }
        // WarpToPublicArea / WarpToPrivateArea resolve the destination from
        // the player's CURRENT zone + position then funnel through the same
        // `apply_do_zone_change` helper as `DoZoneChange` (mirrors the
        // processor's `apply_warp_to_{public,private}_area`). These MUST live
        // here too: a quest-talk coroutine that parks on `callClientFunction`
        // and emits the warp on resume (man0l1 SEQ_007 — Isandorel's second
        // cutscene ends with `WarpToPrivateArea("PrivateAreaMasterPast", 3)`)
        // is drained through this runtime path, not the login applier. Without
        // these arms the warp hit `_ => false` and was silently dropped, so
        // the client finished the cutscene and sat on "Now Loading" forever.
        // (Garlemald-Server #46.)
        LC::WarpToPublicArea { player_id, target } => {
            let Some(handle) = registry.get(player_id).await else {
                tracing::warn!(player = player_id, "WarpToPublicArea: actor missing");
                return true;
            };
            let (zone_id, x, y, z, rotation) = warp_origin(&handle, target).await;
            crate::stack::boxed(|| {
                apply_do_zone_change(
                    player_id, zone_id, None, 0, 15, x, y, z, rotation, registry, db, world, lua,
                )
            })
            .await;
            true
        }
        LC::WarpToPrivateArea {
            player_id,
            area_class,
            area_index,
            target,
        } => {
            let Some(handle) = registry.get(player_id).await else {
                tracing::warn!(
                    player = player_id,
                    %area_class,
                    area_index,
                    "WarpToPrivateArea: actor missing"
                );
                return true;
            };
            let (zone_id, x, y, z, rotation) = warp_origin(&handle, target).await;
            crate::stack::boxed(|| {
                apply_do_zone_change(
                    player_id,
                    zone_id,
                    Some(area_class),
                    area_index,
                    15,
                    x,
                    y,
                    z,
                    rotation,
                    registry,
                    db,
                    world,
                    lua,
                )
            })
            .await;
            true
        }
        _ => false,
    }
}

/// Resolve a warp's origin zone + spawn coordinates: an explicit
/// `target` overrides, otherwise fall back to the actor's current zone and
/// position (pmeteor `WarpTo{Public,Private}Area` with no coords reuses the
/// player's current pos so the visible effect is just a loading flicker).
async fn warp_origin(
    handle: &ActorHandle,
    target: Option<(f32, f32, f32, f32)>,
) -> (u32, f32, f32, f32, f32) {
    let c = handle.character.read().await;
    let zone_id = c.base.zone_id;
    let (x, y, z, rotation) = target.unwrap_or((
        c.base.position_x,
        c.base.position_y,
        c.base.position_z,
        c.base.rotation,
    ));
    (zone_id, x, y, z, rotation)
}

/// Phase C3 — port of C# `Controller::Engage(target)` /
/// `BattleNpcController::Engage`. Pushes a fresh `BattleState::Attack`
/// onto the actor's AIContainer (target locked in, swing-clock armed
/// against `Character::get_attack_delay_ms`). The AIContainer's
/// per-tick `update` loop emits the `BattleEvent::Engage` /
/// `BattleEvent::ResolveAutoAttack` events from there.
///
/// Quietly no-ops for actors not in the registry or actors already
/// engaged — re-engaging the same target would clobber the existing
/// state's swing clock, restarting the swing window. The C# engage
/// path has the same gate (`if (IsEngaged) return false`).
pub(crate) async fn apply_actor_engage(
    actor_id: u32,
    target_actor_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    if target_actor_id == 0 {
        tracing::debug!(
            actor = format!("0x{actor_id:08X}"),
            "ActorEngage skipped — target_actor_id == 0",
        );
        return;
    }
    let Some(handle) = registry.get(actor_id).await else {
        tracing::debug!(
            actor = format!("0x{actor_id:08X}"),
            target = format!("0x{target_actor_id:08X}"),
            "ActorEngage skipped — actor not in registry",
        );
        return;
    };
    // Shared battle-clock anchor (`runtime/clock.rs`) — the ticker drives
    // `AIContainer::update` in this domain. Arming the swing clock with
    // epoch ms (the pre-#28 bug) parked `is_attack_ready` ~56 years out:
    // script-engaged allies entered the engaged state but never swung.
    let now_ms = crate::runtime::clock::server_now_ms();
    let started = {
        let mut c = handle.character.write().await;
        let delay = c.get_attack_delay_ms();
        let started = c
            .ai_container
            .internal_engage(target_actor_id, now_ms, delay);
        // Seed hate toward the target. AI-controlled actors (allies driven by
        // `allyGlobal.EngageTarget`, scripted BattleNpcs) run `do_combat_tick`,
        // which `should_deaggro`s the instant `most_hated()` is None. Attacking
        // only seeds hate on the *defender* (`resolve_auto_attack`), so without
        // this the engager would emit a Disengage on its very next tick and spin
        // an engage/disengage loop while its AttackState keeps swinging. Mirrors
        // the `BattleEvent::Engage` hate-seed in `dispatcher.rs`. (Garlemald #28.)
        c.hate.update_hate(target_actor_id, 1);
        tracing::debug!(
            actor = format!("0x{actor_id:08X}"),
            target = format!("0x{target_actor_id:08X}"),
            delay,
            started,
            "ActorEngage applied",
        );
        started
    };
    // Script-driven engages (allyGlobal.EngageTarget) bypass the
    // BattleEvent::Engage dispatch arm, so emit the State trio here —
    // the per-NPC mode-change action pmeteor broadcasts at engage time
    // that arms the client's combat presentation for this actor (see
    // `dispatcher::emit_change_state_trio`). Fresh engages only — a
    // re-engage no-op shouldn't re-spam the trio.
    if started && let Some(zone_arc) = world.zone(handle.zone_id).await {
        crate::runtime::dispatcher::emit_change_state_trio(
            actor_id,
            crate::actor::MAIN_STATE_ACTIVE,
            registry,
            world,
            &zone_arc,
        )
        .await;
        // Mirror the rest of the `BattleEvent::Engage` arm's hostile-mob
        // packet pair (runtime/dispatcher.rs) — dispatching a real
        // BattleEvent::Engage here instead would double-fire the State
        // trio + hate seed above, so the two families are emitted inline:
        //   * 0x0195 SetEnmityIndicator — locks the red hate gem onto the
        //     engaged target (decoded from ffxiv_traces/combat_skills.pcapng;
        //     pmeteor never emits this opcode).
        //   * npcWork.hateType = 2 (HATE_TYPE_ENGAGED) — flips the nameplate
        //     to the engaged ORANGE tint. NEVER 3: per the round-2 decomp of
        //     `DepictionJudge:judgeNameplate()`, 3 renders RED only when the
        //     mob's party is the player party's occupancy group (0x0187 Set
        //     Occupancy Group claim wiring, which garlemald doesn't emit) —
        //     without the claim the client falls through to the PURPLE
        //     "claimed by another party" tint. 2 is party-independent (no
        //     party deref in the judge's colour table). hateType drives
        //     nameplate COLOR only — no value renders an overhead HP gauge
        //     (`_setNameplateGauge` is a RET 0x8 stub in 1.23b); enemy HP
        //     shows in the target parameter widget. See
        //     `build_npc_hate_type_packet` for the full corrected table.
        // Allies/players skip both, same gate as the dispatch arm —
        // friendly nameplates stay passive. Without these the tutorial's
        // script-engaged enemies fought with no hate gem / engaged tint.
        if matches!(handle.kind, ActorKindTag::BattleNpc) {
            let gem = crate::packets::send::actor_battle::build_set_enmity_indicator(
                actor_id,
                target_actor_id,
                100,
            );
            crate::runtime::broadcast::broadcast_around_actor(
                world,
                registry,
                &zone_arc,
                actor_id,
                gem.to_bytes(),
            )
            .await;
            let hate_type = crate::packets::send::actor::build_npc_hate_type_packet(
                actor_id,
                crate::npc::HATE_TYPE_ENGAGED,
            );
            crate::runtime::broadcast::broadcast_around_actor(
                world,
                registry,
                &zone_arc,
                actor_id,
                hate_type.to_bytes(),
            )
            .await;
        }
    }
}

/// `actor:ChangeState(main_state)` — port of pmeteor `Actor.cs::ChangeState`.
/// Updates the actor's stored `current_main_state` AND broadcasts the
/// `0x0134 SetActorState` packet to nearby players so the client renders
/// the new pose (e.g. main_state 2 = active/combat stance — Yda + tutorial
/// wolves in `SimpleContent30010` need this to stand up instead of lying in
/// the default passive state). Without this applier the LuaCommand falls
/// through to the unhandled-tag log and the actor stays in its spawn pose.
pub(crate) async fn apply_change_state(
    actor_id: u32,
    main_state: u16,
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    let Some(handle) = registry.get(actor_id).await else {
        tracing::debug!(
            actor = format!("0x{actor_id:08X}"),
            main_state,
            "ChangeState skipped — actor not in registry",
        );
        return;
    };
    let Some(zone_arc) = world.zone(handle.zone_id).await else {
        tracing::debug!(
            actor = format!("0x{actor_id:08X}"),
            zone = handle.zone_id,
            "ChangeState skipped — zone not loaded",
        );
        return;
    };
    // A passive flip on an actor that is mid-fight is a disengage: flush its
    // battle states the way a player's sheathe does
    // (`Processor::flush_battle_states_on_sheathe`). Content scripts call
    // `mob:ChangeState(0)` from onUpdate to end a fight (the Man0u1
    // Coliseum loss), and without this the gladiator's AttackState kept
    // swinging for ~25 s after "You are defeated." and undid the HP
    // restore. The Disengage arm emits the passive trio itself.
    if main_state == crate::actor::MAIN_STATE_PASSIVE {
        let mut battle_outbox = crate::battle::outbox::BattleOutbox::new();
        let engaged = {
            let mut c = handle.character.write().await;
            if c.ai_container.state_stack().is_empty() {
                false
            } else {
                c.ai_container.internal_disengage(&mut battle_outbox);
                c.chara.current_target = crate::actor::INVALID_ACTORID;
                true
            }
        };
        if engaged {
            tracing::debug!(
                actor = format!("0x{actor_id:08X}"),
                "ChangeState passive flushed engaged battle states (InternalDisengage)",
            );
            for ev in battle_outbox.drain() {
                // Boxed: the dispatcher can run Lua, which drains back here.
                Box::pin(crate::runtime::dispatcher::dispatch_battle_event(
                    &ev, registry, world, &zone_arc, lua, None,
                ))
                .await;
            }
            return;
        }
    }
    // pmeteor's State-flag flush (Character.cs PostUpdate:411-419) ships a
    // TRIO, not just the 0x0134: SetActorState + CommandResultX00 (anim
    // 0x72000062) + CommandResultX01 (anim 0x7C000062, command 21001
    // Activate, one self-hit). The 1.x client plays the draw-/sheathe-
    // weapon animation (and arms per-actor combat presentation) off the
    // X00/X01 battle actions — a bare 0x0134 changes the logical state
    // invisibly. The shared helper owns the byte shape, the pre-warp
    // content-roster suppression, and the corpse guard. (Garlemald #28.)
    crate::runtime::dispatcher::emit_change_state_trio(
        actor_id, main_state, registry, world, &zone_arc,
    )
    .await;
}

/// `director:AddMember(actor)` — populates the director's transient
/// roster (`session.transient_director_members[director_actor_id]`).
/// The runtime ticker reads this roster to build the script's
/// `area:GetPlayers() / :GetAllies() / :GetMonsters()` iterators —
/// without this applier the iterators yield empty tables and the
/// content script's ally/enemy AI loops never fire (e.g.
/// `SimpleContent30010.lua::onUpdate`'s `EngageTarget` branch never
/// runs, so Yda/Papalymo never engage the wolves).
///
/// The Lua command doesn't carry a session_id; we resolve it by
/// scanning sessions for the one whose active content script targets
/// this director. Each player has at most one active content script,
/// so the scan terminates quickly.
async fn apply_director_add_member(
    director_actor_id: u32,
    member_actor_id: u32,
    world: &WorldManager,
) {
    if director_actor_id == 0 || member_actor_id == 0 {
        return;
    }
    let sessions = world.all_sessions().await;
    let mut target = None;
    for snap in sessions {
        if let Some(active) = snap.active_content_script.as_ref()
            && active.director_actor_id == director_actor_id
            && !active.party_member
        {
            target = Some(snap);
            break;
        }
    }
    let Some(mut snap) = target else {
        tracing::debug!(
            director = format!("0x{director_actor_id:08X}"),
            member = format!("0x{member_actor_id:08X}"),
            "DirectorAddMember skipped — no session with this content director",
        );
        return;
    };
    let session_id = snap.id;
    let roster = snap
        .transient_director_members
        .entry(director_actor_id)
        .or_default();
    if !roster.contains(&member_actor_id) {
        roster.push(member_actor_id);
    }
    let count = roster.len();
    world.upsert_session(snap).await;
    tracing::debug!(
        session = session_id,
        director = format!("0x{director_actor_id:08X}"),
        member = format!("0x{member_actor_id:08X}"),
        roster_size = count,
        "DirectorAddMember applied",
    );
}

/// Roster half of `currentParty:AddMember(actor)` — appends
/// `member_actor_id` to the leader's transient party roster
/// (`session.transient_party_members`) and bumps the session's
/// party-composition ordinal when the roster actually changed (the
/// ordinal feeds `groups::party_group_index`'s fresh-per-composition
/// group id — #46 round 5). No wire emission: callers pair this with
/// [`emit_party_group_trio`], either immediately (single-command path)
/// or once per drain batch (the retail shape — pmeteor/retail never
/// ship the intermediate roster=2 trio when two allies join in one
/// script pass).
pub(crate) async fn apply_party_add_member_roster(
    leader_actor_id: u32,
    member_actor_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    if leader_actor_id == 0 || member_actor_id == 0 {
        return;
    }
    let Some(leader_handle) = registry.get(leader_actor_id).await else {
        tracing::debug!(
            leader = format!("0x{leader_actor_id:08X}"),
            "PartyAddMember skipped — leader not in registry",
        );
        return;
    };
    let session_id = leader_handle.session_id;
    if session_id == 0 {
        tracing::debug!(
            leader = format!("0x{leader_actor_id:08X}"),
            "PartyAddMember skipped — leader has no session",
        );
        return;
    }
    let Some(mut snap) = world.session(session_id).await else {
        tracing::debug!(
            session = session_id,
            "PartyAddMember skipped — session not found",
        );
        return;
    };
    if !snap.transient_party_members.contains(&member_actor_id) {
        snap.transient_party_members.push(member_actor_id);
        // Composition changed → the next trio must ship under a fresh
        // group_index (the client ignores roster changes re-sent under
        // an id it already registered — #46 round 5 wire finding).
        snap.party_group_ordinal = snap.party_group_ordinal.wrapping_add(1);
    }
    world.upsert_session(snap).await;
}

/// Emit the party GroupHeader / GroupMembersBegin / X08 / End trio for
/// the leader's CURRENT transient roster to the leader's client — the
/// wire half of `currentParty:AddMember`. Shared by the runtime drain
/// (one emission per batch), the processor's content-area partition
/// loop, and the single-command applier.
///
/// The roster is the player's party (crate::parties) and then the content
/// allies. Returns the group id sent and the roster size.
pub(crate) async fn emit_party_group_trio(
    leader_actor_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
) -> Option<(u64, usize)> {
    let leader_handle = registry.get(leader_actor_id).await?;
    let session_id = leader_handle.session_id;
    let snap = world.session(session_id).await?;
    let roster_ids = crate::parties::roster(leader_actor_id, &snap.transient_party_members);
    let composition_ordinal = snap.party_group_ordinal;

    // Build the roster: leader first, then the transient members.
    // Encoding via `GroupMember::row_for_actor` — an NPC ally (empty
    // display name) must carry its localized display-name id in
    // `localized_name` or the client's PartyParameterWidget renders a
    // blank row (Garlemald-Server #46, round 4; see the helper's doc).
    // The leader is the recipient, so their row is the only `is_self`
    // one (retail flags every non-self row — #46 round 5).
    let leader_name = {
        let c = leader_handle.character.read().await;
        c.base.display_name().to_string()
    };
    let mut members: Vec<crate::packets::send::groups::GroupMember> = Vec::new();
    members.push(crate::packets::send::groups::GroupMember::row_for_actor(
        leader_actor_id,
        &leader_name,
        0,
        true,
    ));
    for &mid in &roster_ids {
        let member = if let Some(h) = registry.get(mid).await {
            let c = h.character.read().await;
            crate::packets::send::groups::GroupMember::row_for_actor(
                mid,
                c.base.display_name(),
                c.base.display_name_id,
                false,
            )
        } else {
            crate::packets::send::groups::GroupMember::row_for_actor(
                mid,
                &format!("bnpc_{mid:08X}"),
                0,
                false,
            )
        };
        members.push(member);
    }

    // Emit the trio. Mirrors the party block in
    // `world_manager.rs::send_zone_in_bundle`: group_index from the
    // shared fresh-per-composition scheme (solo keeps the immutable
    // login id; multi-member compositions get a NEW id keyed by the
    // session ordinal — see `party_group_index`'s doc for the retail
    // evidence).
    let group_index = crate::parties::solo_group(leader_actor_id)
        .filter(|_| members.len() <= 1)
        .unwrap_or_else(|| {
            crate::packets::send::groups::party_group_index(
                leader_actor_id,
                members.len(),
                composition_ordinal,
            )
        });
    let location_code = leader_handle.zone_id as u64;
    let sequence_id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default();

    let mut offset = 0usize;
    let pkts = vec![
        crate::packets::send::groups::build_group_header(
            leader_actor_id,
            location_code,
            sequence_id,
            group_index,
            crate::packets::send::groups::GROUP_TYPE_PLAYER_PARTY,
            -1,
            "",
            members.len() as u32,
        ),
        crate::packets::send::groups::build_group_members_begin(
            leader_actor_id,
            location_code,
            sequence_id,
            group_index,
            members.len() as u32,
        ),
        crate::packets::send::groups::build_group_members_x08(
            leader_actor_id,
            location_code,
            sequence_id,
            &members,
            &mut offset,
        ),
        crate::packets::send::groups::build_group_members_end(
            leader_actor_id,
            location_code,
            sequence_id,
            group_index,
        ),
    ];

    let Some(client) = world.client(session_id).await else {
        tracing::debug!(
            session = session_id,
            "PartyAddMember: roster updated but client gone — wire emit skipped",
        );
        return None;
    };
    for mut sub in pkts {
        sub.set_target_id(session_id);
        client.send_bytes(sub.to_bytes()).await;
    }

    tracing::debug!(
        leader = format!("0x{leader_actor_id:08X}"),
        roster_size = members.len(),
        group_index = format!("0x{group_index:016X}"),
        "party group trio emitted for current roster",
    );
    Some((group_index, members.len()))
}

/// `currentParty:AddMember(actor)` — single-command path: roster update
/// then an immediate trio emission. Batched callers
/// (`apply_runtime_lua_commands`, the processor's content-area
/// partition loop) call the two halves directly so a multi-AddMember
/// batch ships ONE trio for the final composition instead of one per
/// call — the intermediate-roster trios have no retail analogue and
/// each one churned the client's group registration (#46 round 5).
async fn apply_party_add_member(
    leader_actor_id: u32,
    member_actor_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    apply_party_add_member_roster(leader_actor_id, member_actor_id, registry, world).await;
    emit_party_group_trio(leader_actor_id, registry, world).await;
}

/// `actor:PlayAnimation(animation_id)` — port of C#
/// `Actor::PlayAnimation`. Broadcasts the `0x00E0`
/// PlayAnimationOnActor packet to nearby players so the client triggers
/// the actor's animation sequence (used by cinematics and quest events).
async fn apply_play_animation(
    actor_id: u32,
    animation_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(actor_id).await else {
        tracing::debug!(
            actor = format!("0x{actor_id:08X}"),
            animation_id,
            "PlayAnimation skipped — actor not in registry",
        );
        return;
    };
    let Some(zone_arc) = world.zone(handle.zone_id).await else {
        return;
    };
    let sub = crate::packets::send::actor::build_play_animation_on_actor(actor_id, animation_id);
    let recipients = crate::runtime::broadcast::broadcast_around_actor(
        world,
        registry,
        &zone_arc,
        actor_id,
        sub.to_bytes(),
    )
    .await;
    tracing::debug!(
        actor = format!("0x{actor_id:08X}"),
        animation_id,
        recipients,
        "PlayAnimation applied",
    );
}

/// `player:ChangeMusic(music_id)` — port of C# `Player::ChangeMusic`.
/// Sends `0x006D SetMusic` to the player's client to override the zone's
/// background music (used for combat themes, scripted scenes, etc.).
/// Music track mode is 0 (immediate switch); MUSIC_CROSSFADE etc. are
/// available constants but not currently parameterised — pmeteor's Lua
/// API takes a single id.
pub(crate) async fn apply_change_music(
    player_id: u32,
    music_id: u16,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(player_id).await else {
        tracing::debug!(
            player = format!("0x{player_id:08X}"),
            music_id,
            "ChangeMusic skipped — player not in registry",
        );
        return;
    };
    let session_id = handle.session_id;
    if session_id == 0 {
        return;
    }
    let Some(client) = world.client(session_id).await else {
        return;
    };
    let mut sub = crate::packets::send::misc::build_set_music(player_id, music_id, 0);
    sub.set_target_id(session_id);
    client.send_bytes(sub.to_bytes()).await;
    tracing::debug!(
        player = format!("0x{player_id:08X}"),
        music_id,
        "ChangeMusic applied",
    );
}

/// `player:ResetMusic()`: the music the player hears when nothing scripted
/// plays — their `!setmusic` pick, else their area's own
/// (`WorldManager::own_music`).
async fn apply_reset_music(player_id: u32, registry: &ActorRegistry, world: &WorldManager) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    if handle.session_id == 0 {
        return;
    }
    let Some(music_id) = world.own_music(handle.session_id).await else {
        return;
    };
    if music_id != 0 {
        apply_change_music(player_id, music_id, registry, world).await;
    }
}

/// `player:ChangeSpeed(stop, walk, run, active)` — port of C#
/// `Actor::ChangeSpeed`. Sends `0x00D0 SetActorSpeed` carrying the four
/// movement bands (stop/walk/run/active) to the player's own client.
/// Drives the `!speed` GM command, `ChocoboRideCommand`, and
/// `PopulaceChocoboLender`; before this the `ChangeSpeed` Lua binding was
/// a no-op stub, so those scripts printed their confirmation but never
/// changed the client's movement speed.
pub(crate) async fn apply_change_speed(
    player_id: u32,
    stop: f32,
    walk: f32,
    run: f32,
    active: f32,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(player_id).await else {
        tracing::debug!(
            player = format!("0x{player_id:08X}"),
            "ChangeSpeed skipped — player not in registry",
        );
        return;
    };
    let session_id = handle.session_id;
    if session_id == 0 {
        return;
    }
    let Some(client) = world.client(session_id).await else {
        return;
    };
    let mut sub =
        crate::packets::send::actor::build_set_actor_speed(player_id, stop, walk, run, active);
    // Meteor's ChangeSpeed flags the speed for the area broadcast, so
    // players nearby animate a mounted rider at riding pace instead of
    // sliding a walking avatar around.
    if let Some(zone) = world.zone(handle.zone_id).await {
        crate::runtime::broadcast::broadcast_around_actor(
            world,
            registry,
            &zone,
            player_id,
            sub.to_bytes(),
        )
        .await;
    }
    sub.set_target_id(session_id);
    client.send_bytes(sub.to_bytes()).await;
    tracing::debug!(
        player = format!("0x{player_id:08X}"),
        stop,
        walk,
        run,
        active,
        "ChangeSpeed applied",
    );
}

/// `player:SendDataPacket(dataType, ...)` — port of C#
/// `Player::SendDataPacket` (emits a 0x0133 GenericDataPacket). Marshals the
/// Lua args to a LuaParam list and ships them to the player's client. This is
/// what `tutorial.lua`'s `startTutorialMode` / `openTutorialWidget` /
/// `showTutorialSuccessWidget` / `closeTutorialWidget` and `"attention"`
/// messages ride on. The SEQ_005 director's first action is
/// `startTutorialMode(player)` = `SendDataPacket(9)`, which arms the client's
/// active-mode (F / draw-weapon) toggle; without it the client never lets the
/// player press F and the director hangs on `waitForSignal("playerActive")`.
///
/// IMPORTANT — target_id MUST be the player's ACTOR id, not the session id.
/// The 1.x client silently drops 0x0133 subpackets whose
/// `SubPacketHeader.target_id` != the receiving actor's id (the same gotcha
/// `send_quest_journal_data` documents for the qtdata 0x0133). `build_set_music`
/// above gets away with `set_target_id(session_id)` because 0x006D isn't gated
/// that way; 0x0133 is. (Garlemald-Server #28.)
async fn apply_send_data_packet(
    player_id: u32,
    params: &[crate::lua::command::LuaCommandArg],
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(player_id).await else {
        tracing::debug!(
            player = format!("0x{player_id:08X}"),
            "SendDataPacket skipped — player not in registry",
        );
        return;
    };
    let session_id = handle.session_id;
    if session_id == 0 {
        return;
    }
    let Some(client) = world.client(session_id).await else {
        return;
    };
    let lua_params: Vec<common::luaparam::LuaParam> = params
        .iter()
        .map(crate::event::lua_bridge::arg_to_lua_param)
        .collect();
    let mut sub = crate::packets::send::player::build_generic_data(player_id, &lua_params);
    sub.set_target_id(player_id);
    client.send_bytes(sub.to_bytes()).await;
    tracing::debug!(
        player = format!("0x{player_id:08X}"),
        params = params.len(),
        "SendDataPacket applied (0x0133 GenericData)",
    );
}

/// `player:HideActor(actor_id)` — `0x00CB RemoveActor` to the one player,
/// leaving the actor in the registry and the zone for everyone else.
pub(crate) async fn apply_hide_actor(
    player_id: u32,
    actor_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let session_id = handle.session_id;
    if session_id == 0 {
        return;
    }
    let Some(client) = world.client(session_id).await else {
        return;
    };
    world.hide_actor_for_session(session_id, actor_id).await;
    let mut sub = crate::packets::send::actor::build_remove_actor(actor_id);
    sub.set_target_id(session_id);
    client.send_bytes(sub.to_bytes()).await;
    tracing::debug!(
        player = player_id,
        actor = format!("0x{actor_id:08X}"),
        "HideActor applied (RemoveActor to one player)",
    );
}

/// `player:HideActorByUniqueId(uniqueId[, zoneId])`: `apply_hide_actor` for
/// the actor with that unique id in `zone_id` (default: the player's zone),
/// if one is live there. The zone matters next to a seamless neighbor: a
/// player in 175 already has 209's actors on screen. With `hidden: false`
/// (`player:ShowActorByUniqueId`) the actor leaves the player's hidden set
/// instead, so the next zone-in or instance update sends it again.
pub(crate) async fn apply_hide_actor_by_unique_id(
    player_id: u32,
    unique_id: &str,
    zone_id: Option<u32>,
    hidden: bool,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let zone_id = match zone_id {
        Some(z) => z,
        None => handle.character.read().await.base.zone_id,
    };
    for h in registry.actors_in_zone(zone_id).await {
        if h.actor_id != player_id && h.character.read().await.base.unique_id == unique_id {
            if hidden {
                apply_hide_actor(player_id, h.actor_id, registry, world).await;
            } else if handle.session_id != 0 {
                world
                    .show_actor_for_session(handle.session_id, h.actor_id)
                    .await;
                tracing::debug!(
                    player = player_id,
                    actor = format!("0x{:08X}", h.actor_id),
                    "ShowActorByUniqueId applied (streams back on the next update)",
                );
            }
            return;
        }
    }
    tracing::debug!(
        player = player_id,
        unique_id,
        zone_id,
        "HideActorByUniqueId: no such actor"
    );
}

/// `zone:DespawnActor(actor_id)` — port of C# `Zone::DespawnActor`.
/// Broadcasts `0x00CB RemoveActor` to nearby players and removes the
/// actor from the registry. Used by cinematics and content cleanup.
pub(crate) async fn apply_despawn_actor(
    _zone_id: u32,
    actor_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(actor_id).await else {
        tracing::debug!(
            actor = format!("0x{actor_id:08X}"),
            "DespawnActor skipped — actor not in registry",
        );
        return;
    };
    let zone = handle.zone_id;
    let Some(zone_arc) = world.zone(zone).await else {
        return;
    };
    // pmeteor parity: despawn is RemoveActor ONLY — no SetEventStatus
    // disables first. A disarm pass was tried here (#26, the arena
    // fence's ghost "exit" circle surviving RemoveActor) and it
    // hard-closed the client INSTANTLY in two captured runs: the
    // event-status disables landing in the same burst as the
    // EndEvent + teardown removes are the one byte-level delta vs the
    // run that survived the warp (packet forensics 2026-06-12, bursts
    // at 06:50:36.94x and 08:07:42.57x vs the surviving load — PR #156
    // Round 7). The ghost-circle problem is solved at the source
    // instead: content areas must not spawn circle-bearing props
    // (SimpleContent30079's stopper dropped — Limsa's 30002, the
    // upstream-tested twin, never had one).
    let sub = crate::packets::send::actor::build_remove_actor(actor_id);
    let recipients = crate::runtime::broadcast::broadcast_around_actor(
        world,
        registry,
        &zone_arc,
        actor_id,
        sub.to_bytes(),
    )
    .await;
    // Remove from registry AND the zone's spatial grid after the
    // broadcast (so spatial-grid lookups during fan-out still see it).
    // The grid removal mirrors the spawn appliers' `zone.core.add_actor`
    // insertion — without it a despawned actor leaks a ghost entry that
    // `actors_around` keeps yielding to AI/broadcast radius queries.
    // (#28 S1.3.)
    registry.remove(actor_id).await;
    {
        let mut zone_write = zone_arc.write().await;
        let mut ob = crate::zone::outbox::AreaOutbox::new();
        zone_write.core.remove_actor(actor_id, &mut ob);
    }
    tracing::debug!(
        actor = format!("0x{actor_id:08X}"),
        zone,
        recipients,
        "DespawnActor applied",
    );
}

/// Phase C3 — port of C# `HateContainer::AddBaseHate(target)`. Inserts
/// a zero-enmity hate entry for `target_actor_id` on `actor_id`'s
/// hate container so `most_hated()` resolves to this target. The
/// damage path (`update_hate(target, dmg)`) is responsible for
/// incrementing enmity after each hit; this primes the container.
async fn apply_hate_container_add_base_hate(
    actor_id: u32,
    target_actor_id: u32,
    registry: &ActorRegistry,
) {
    if target_actor_id == 0 {
        return;
    }
    let Some(handle) = registry.get(actor_id).await else {
        tracing::debug!(
            actor = format!("0x{actor_id:08X}"),
            "HateContainerAddBaseHate skipped — actor not in registry",
        );
        return;
    };
    let mut c = handle.character.write().await;
    c.hate.add_base_hate(target_actor_id);
    tracing::debug!(
        actor = format!("0x{actor_id:08X}"),
        target = format!("0x{target_actor_id:08X}"),
        "HateContainerAddBaseHate applied",
    );
}

/// `actor:MoveTo(x, y, z, rotation, move_state)` — port of C#
/// `Actor.SetPos(x, y, z, rot, instant=false, ...)`'s broadcast
/// branch. Updates the actor's stored position AND fans a 0x00CF
/// MoveActorToPositionPacket out to nearby players so they see the
/// actor walk/run/sprint to the new coords. Mirrors pmeteor
/// `Actor.cs:665`:
/// ```csharp
/// CurrentArea.BroadcastPacketAroundActor(this,
///     MoveActorToPositionPacket.BuildPacket(Id, x, y, z, rot, moveState));
/// ```
///
/// `move_state` values follow the wiki + pmeteor
/// `UpdatePlayerPositionPacket.cs:33` (0 = standing, 1 = walking,
/// 2 = running). The dispatch is best-effort: if the actor isn't in
/// the registry or has no zone we just log and drop, matching the C#
/// implicit silent-skip when CurrentArea is null.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply_move_actor_to_position(
    actor_id: u32,
    x: f32,
    y: f32,
    z: f32,
    rotation: f32,
    move_state: u16,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(actor_id).await else {
        tracing::debug!(
            actor = format!("0x{actor_id:08X}"),
            "MoveActorToPosition skipped — actor not in registry",
        );
        return;
    };
    // 1. Update the character's stored position. This makes
    //    subsequent position reads (other Lua scripts, neighbour
    //    spatial-grid resolution) see the new coords even before
    //    the move animation finishes.
    {
        let mut c = handle.character.write().await;
        c.base.position_x = x;
        c.base.position_y = y;
        c.base.position_z = z;
        c.base.rotation = rotation;
    }
    // 2. Broadcast the 0x00CF MoveActorToPositionPacket to nearby
    //    players. Use the actor's zone (read from the handle) to
    //    scope the fan-out.
    let Some(zone_arc) = world.zone(handle.zone_id).await else {
        tracing::debug!(
            actor = format!("0x{actor_id:08X}"),
            zone = handle.zone_id,
            "MoveActorToPosition skipped — zone not loaded",
        );
        return;
    };
    // 2b. Re-insert into the zone's spatial grid — `actors_around`
    //     (the AI arena + broadcast radius source) reads the grid, not
    //     `Character.base.position_*`, so without this every scripted
    //     move desyncs aggro/visibility from the authoritative
    //     position. Mirrors the player path
    //     (`world_manager.rs::update_actor_position`). (#28 S0.3.)
    {
        let mut zone_write = zone_arc.write().await;
        let mut ob = crate::zone::outbox::AreaOutbox::new();
        zone_write
            .core
            .update_actor_position(actor_id, common::Vector3::new(x, y, z), &mut ob);
    }
    let sub = crate::packets::send::actor::build_move_actor_to_position(
        actor_id, x, y, z, rotation, move_state,
    );
    let recipients = crate::runtime::broadcast::broadcast_around_actor(
        world,
        registry,
        &zone_arc,
        actor_id,
        sub.to_bytes(),
    )
    .await;
    tracing::debug!(
        actor = format!("0x{actor_id:08X}"),
        x,
        y,
        z,
        rotation,
        move_state,
        recipients,
        "MoveActorToPosition applied",
    );
}

/// `actor:LookAt(target)` — broadcasts a 0x00D3
/// SetActorTargetAnimatedPacket so the client animates the actor's
/// head/body turning to face the target. No position state mutation;
/// the rotation that follows is computed client-side from the
/// source actor's position and the target's position.
///
/// Auto-fires in pmeteor when a player sends an inbound SetTarget;
/// here we expose it as an explicit Lua call so cinematic scripts
/// can choreograph look-at directly between dialogue beats.
async fn apply_set_actor_target_animated(
    source_actor_id: u32,
    target_actor_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(source_actor_id).await else {
        tracing::debug!(
            actor = format!("0x{source_actor_id:08X}"),
            "SetActorTargetAnimated skipped — source actor not in registry",
        );
        return;
    };
    let Some(zone_arc) = world.zone(handle.zone_id).await else {
        tracing::debug!(
            actor = format!("0x{source_actor_id:08X}"),
            zone = handle.zone_id,
            "SetActorTargetAnimated skipped — zone not loaded",
        );
        return;
    };
    let sub = crate::packets::send::actor::build_set_actor_target_animated(
        source_actor_id,
        target_actor_id,
    );
    let recipients = crate::runtime::broadcast::broadcast_around_actor(
        world,
        registry,
        &zone_arc,
        source_actor_id,
        sub.to_bytes(),
    )
    .await;
    tracing::debug!(
        actor = format!("0x{source_actor_id:08X}"),
        target = format!("0x{target_actor_id:08X}"),
        recipients,
        "SetActorTargetAnimated applied",
    );
}

/// `player:KickEvent(director, trigger, ...)` drained from a runtime /
/// event-bridge context (ticker resume, signal resume, death path) —
/// the mid-flow `kickEventContinue` shape. Builds + sends the 0x012F
/// immediately, copying the post-zone-in direct-dispatch shape
/// (`processor::apply_post_zone_in_lua_command`). This is deliberately
/// NOT the login-bundle capture: `apply_login_lua_command`'s KickEvent
/// arm defers emission to the zone-in bundle / pre-warp window, which
/// never comes for a director resumed mid-flow. `event_type` is always
/// 5 — the "noticeEvent" tag the client's kick receiver[+0x80] gate
/// requires; any other value is a silent client-side drop. The
/// event-bridge translator keeps its deliberate KickEvent exclusion
/// (`event/lua_bridge.rs`); this arm is the one runtime home. (#28 S1.1.)
pub(crate) async fn apply_kick_event(
    player_id: u32,
    actor_id: u32,
    trigger: &str,
    args: &[crate::lua::command::LuaCommandArg],
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    if actor_id == 0 {
        tracing::debug!(
            player = format!("0x{player_id:08X}"),
            trigger,
            "KickEvent skipped — no owner actor id",
        );
        return;
    }
    let Some(handle) = registry.get(player_id).await else {
        tracing::debug!(
            player = format!("0x{player_id:08X}"),
            trigger,
            "KickEvent skipped — player not in registry",
        );
        return;
    };
    let session_id = handle.session_id;
    if session_id == 0 {
        tracing::debug!(
            player = format!("0x{player_id:08X}"),
            trigger,
            "KickEvent skipped — player has no session",
        );
        return;
    }
    let Some(client) = world.client(session_id).await else {
        tracing::warn!(
            session = session_id,
            trigger,
            "KickEvent dropped — no client handle",
        );
        return;
    };
    let lua_params: Vec<common::luaparam::LuaParam> = args
        .iter()
        .map(crate::event::lua_bridge::arg_to_lua_param)
        .collect();
    // #46 escort R1 — a 0x012F TX'd into an unacked wipe+0x10 content-
    // reload window is silently dropped by the client (the owner actor
    // was just wiped by DeleteAllActors; wire-proven, session 53943).
    // Two windows are guarded:
    //  * `reload_in_flight` — the wipe pair is already on the wire and
    //    the client hasn't echoed RX 0x0007 yet (kick drained AFTER the
    //    content warp in the same burst, or cross-drain pre-ack);
    //  * the pre-ack content window — `CreateContentArea` has installed
    //    the content script but `apply_do_zone_change_content` hasn't
    //    completed yet (`!content_warp_acked`), and the kick targets
    //    THAT content director (the `startMan0l1Content` shape). Kicks
    //    for other owners keep direct dispatch — e.g. the mid-flow
    //    `kickEventContinue` resumes fire long after the ack and are
    //    unaffected.
    // Parked kicks are released by `handle_zone_in_complete` on the
    // client's RX 0x0007 content-warp ack. (Garlemald-Server #46.)
    if let Some(session) = world.session(session_id).await {
        let in_reload_window = session.reload_in_flight;
        let in_pre_ack_content_window = !session.content_warp_acked
            && session
                .active_content_script
                .as_ref()
                .is_some_and(|active| active.director_actor_id == actor_id);
        if in_reload_window || in_pre_ack_content_window {
            let mut snap = session;
            if let Some(prev) = snap.pending_content_kick_event.as_ref() {
                tracing::warn!(
                    session = session_id,
                    prev_event = %prev.event_name,
                    new_event = %trigger,
                    "pending_content_kick_event overwritten — only one content kick can park at a time",
                );
            }
            snap.pending_content_kick_event = Some(crate::data::PendingKickEvent {
                trigger_actor_id: player_id,
                owner_actor_id: actor_id,
                event_name: trigger.to_string(),
                args: lua_params,
            });
            world.upsert_session(snap).await;
            tracing::info!(
                session = session_id,
                trigger_actor = format!("0x{player_id:08X}"),
                owner_actor = format!("0x{actor_id:08X}"),
                event = %trigger,
                reload_in_flight = in_reload_window,
                "KickEvent parked until content-warp zone-in ack (RX 0x0007)",
            );
            return;
        }
    }
    let mut sub = crate::packets::send::events::build_kick_event(
        player_id,
        actor_id,
        trigger,
        crate::packets::send::events::script_kick_event_type(actor_id),
        &lua_params,
    );
    sub.set_target_id(session_id);
    client.send_bytes(sub.to_bytes()).await;
    tracing::info!(
        session = session_id,
        trigger_actor = format!("0x{player_id:08X}"),
        owner_actor = format!("0x{actor_id:08X}"),
        event = %trigger,
        args = lua_params.len(),
        "KickEvent dispatched directly to client (runtime drain)",
    );
}

/// `zone:ContentFinished()` / `area:ContentFinished()` — full teardown
/// of the active scripted content. pmeteor's `PrivateAreaContent.
/// ContentFinished` only sets `isContentFinished` and defers the real
/// cleanup to the next `DoZoneChange`'s CheckDestroy sweep; garlemald's
/// fixed director command order (ContentFinished immediately followed
/// by DoZoneChange in the same drained batch) lets us be eager here
/// (#28 S1.3, report E §3.2):
///
/// 1. resolve the owning session by `active_content_script` scan
///    (`area_name` is empty from the LuaZone binding — the live area is
///    whatever the session carries);
/// 2. despawn the content NPCs: director-roster members with kind ∈
///    {BattleNpc, Ally} plus every id the spawn appliers recorded on
///    `spawned_actor_ids` (catches the `openingstoper` trigger that is
///    SpawnActor'd but never AddMember'd). RemoveActor packets pre-warp
///    are harmless — the warp's DeleteAllActors wipes client state;
/// 3. clear the director roster + (defensively) the transient party;
/// 4. `active_content_script = None` — stops the 500 ms onUpdate driver
///    and the 0x0133 `/_init` content branch;
/// 5. clear the player's tutorial `MinimumHpLock` (set in onCreate;
///    mods survive warps — without this the player is unkillable
///    forever);
/// 6. purge the player's parked coroutines so a stale `_WAIT_EVENT`
///    director can't resume into the torn-down instance.
///
/// Wire: nothing mandatory — the reference capture carries zero 0x0143
/// DeleteGroup in 60,232 lines; the warp's DeleteAllActors resets
/// client group state and the post-warp zone-in bundle re-sends the
/// solo party trio.
pub(crate) async fn apply_content_finished(
    parent_zone_id: u32,
    area_name: &str,
    instance_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    // 1. Owning session — the one running this copy when the caller knew
    //    it, else the one whose active content matches this parent zone
    //    (+ area name when the caller knew that).
    let mut owner: Option<crate::data::Session> = None;
    for snap in world.all_sessions().await {
        if let Some(active) = snap.active_content_script.as_ref()
            && active.parent_zone_id == parent_zone_id
            && (area_name.is_empty() || active.area_name == area_name)
            && (instance_id == 0 || active.instance_id == instance_id)
            && !active.party_member
        {
            owner = Some(snap);
            break;
        }
    }
    let Some(mut snap) = owner else {
        tracing::info!(
            parent_zone = parent_zone_id,
            area = %area_name,
            "ContentFinished: no session with active content — nothing to tear down",
        );
        return;
    };
    let session_id = snap.id;
    let Some(active) = snap.active_content_script.clone() else {
        return;
    };
    let director_id = active.director_actor_id;

    // 2. Despawn set: roster content-NPCs (never the player or the
    //    director) + the spawn appliers' recorded ids, deduped.
    let mut despawn: Vec<u32> = Vec::new();
    if let Some(roster) = snap.transient_director_members.get(&director_id) {
        for &member_id in roster {
            let Some(member) = registry.get(member_id).await else {
                continue;
            };
            if matches!(member.kind, ActorKindTag::BattleNpc | ActorKindTag::Ally)
                && !despawn.contains(&member_id)
            {
                despawn.push(member_id);
            }
        }
    }
    for &spawned_id in &active.spawned_actor_ids {
        if !despawn.contains(&spawned_id) {
            despawn.push(spawned_id);
        }
    }
    let despawn_count = despawn.len();
    for actor_id in despawn {
        apply_despawn_actor(parent_zone_id, actor_id, registry, world).await;
    }
    // The copy is over: free its slot, and drop the members' views of it.
    // Its players keep their tag until they warp out (the zone change
    // clears it).
    crate::content_instance::release(active.instance_id);
    crate::dungeon_gates::release_instance(active.instance_id);
    crate::runtime::dungeon_fight::release_instance(active.instance_id);
    crate::runtime::aurum_hazards::release_instance(active.instance_id);
    crate::runtime::dungeon_chest::release_instance(active.instance_id);
    if active.instance_id != 0 {
        for mut member in world.all_sessions().await {
            if member.id != session_id
                && member
                    .active_content_script
                    .as_ref()
                    .is_some_and(|a| a.instance_id == active.instance_id)
            {
                member.active_content_script = None;
                member.pending_content_kick_event = None;
                if let Some(h) = registry.by_session(member.id).await {
                    h.character.write().await.chara.content_area_name.clear();
                    close_raid_ui_on_client(h.actor_id, &active, registry, world).await;
                }
                world.upsert_session(member).await;
            }
        }
    }

    // 3 + 4. Roster + content-script clears. The content director was
    //    also installed as the session's LOGIN director by the opener
    //    flows (`doContentArea` → `player:SetLoginDirector(director)`)
    //    — clear that too, or every later zone-in bundle RESURRECTS the
    //    despawned director: spawn packets for a dead actor with a
    //    stale zone-suffixed name, plus the player's "Is Init Director"
    //    script bind referencing it. That corpse rode every crashing
    //    Hob → inn bundle and none of the working loads (cold logins /
    //    GM warps carry no login director). pmeteor never resurrects it
    //    either — `RemoveDirector` drops it from `ownedDirectors`
    //    before any `SendZoneInPackets` runs.
    snap.transient_director_members.remove(&director_id);
    if !snap.transient_party_members.is_empty() {
        snap.transient_party_members.clear();
        // Composition changed (back to solo) — keep the party-group
        // ordinal in step so the NEXT multi-member composition ships
        // under a fresh group_index (see `groups::party_group_index`).
        snap.party_group_ordinal = snap.party_group_ordinal.wrapping_add(1);
    }
    snap.active_content_script = None;
    // A kick parked for the (now torn-down) content director must not
    // fire on a LATER RX 0x0007 (e.g. the SEQ_055 camp warp's ack) —
    // the owner actor no longer exists. (#46 escort R1.)
    snap.pending_content_kick_event = None;
    if snap
        .login_director
        .as_ref()
        .is_some_and(|spec| spec.actor_id == director_id)
    {
        snap.login_director = None;
    }
    world.upsert_session(snap).await;

    // 5. Player teardown — MinimumHpLock off + the chara-side login-
    //    director reference (the bundle's player-bind branch reads it).
    let player_id = match registry.by_session(session_id).await {
        Some(player) => {
            {
                let mut c = player.character.write().await;
                c.chara.mods.set(crate::actor::Modifier::MinimumHpLock, 0.0);
                c.chara.content_area_name.clear();
                if c.chara.login_director_actor_id == director_id {
                    c.chara.login_director_actor_id = 0;
                }
            }
            player.actor_id
        }
        None => 0,
    };

    // 6. The duty's countdown, if a script opened one (contenttimer.lua):
    //    closed on every way out, the clock having run out or not.
    if player_id != 0 {
        close_content_timer(player_id, registry, world).await;
        close_raid_ui_on_client(player_id, &active, registry, world).await;
    }

    // 7. Scheduler purge.
    let purged = match (player_id, lua) {
        (0, _) | (_, None) => 0,
        (pid, Some(engine)) => engine
            .scheduler()
            .lock()
            .map(|mut s| s.purge_owner(pid))
            .unwrap_or(0),
    };

    tracing::info!(
        session = session_id,
        parent_zone = parent_zone_id,
        area = %active.area_name,
        director = format!("0x{director_id:08X}"),
        despawned = despawn_count,
        purged_coroutines = purged,
        "ContentFinished applied (full teardown)",
    );
}

/// Closes the countdown `ShowContentTimer` (scripts/lua/contenttimer.lua)
/// opened: GenericData `'xlContentTimer', 0, 0`. Only the XIVLegacy client
/// acts on it (its player script learns that data type); the stock client
/// ignores string data types it doesn't know.
async fn close_content_timer(player_id: u32, registry: &ActorRegistry, world: &WorldManager) {
    use crate::lua::command::LuaCommandArg;
    apply_send_data_packet(
        player_id,
        &[
            LuaCommandArg::String("xlContentTimer".to_string()),
            LuaCommandArg::Int(0),
            LuaCommandArg::Int(0),
        ],
        registry,
        world,
    )
    .await;
}

/// Party members entering their leader's content copy
/// (`DoZoneChangeContentParty`), before their warps: each member's session
/// gets a member's view of the owner's content state (`party_member`), so
/// the copy's actors stream to them while its hooks (`onUpdate`, the kill
/// gate, the teardown) keep running once, on the owner's session, which
/// alone holds the director's roster. `members` holds (actor id, session
/// id) pairs.
///
/// `kick` is the owner's opening kick of the copy's director (dungeon.lua's
/// `noticeEvent`): each member gets its own, so the director's
/// `onEventStarted` runs for them too. The Grand Company duties' directors
/// open the duty timer there and, on the win, advance the player's quest,
/// play the closing scene and take them out; without it a member had no
/// timer, no quest step and no way out. The owner's content mods (the
/// `MinimumHpLock` the duties set in `onCreate`) carry over likewise.
pub(crate) async fn join_party_to_copy(
    registry: &ActorRegistry,
    world: &WorldManager,
    owner_id: u32,
    owner_active: &crate::data::ActiveContentScript,
    kick: Option<&crate::data::PendingKickEvent>,
    members: &[(u32, u32)],
) {
    let hp_lock = match registry.get(owner_id).await {
        Some(h) => h
            .character
            .read()
            .await
            .chara
            .mods
            .get(crate::actor::Modifier::MinimumHpLock),
        None => 0.0,
    };
    for &(member_id, session_id) in members {
        if let Some(mut snap) = world.session(session_id).await {
            snap.active_content_script = Some(crate::data::ActiveContentScript {
                spawned_actor_ids: Vec::new(),
                party_member: true,
                ..owner_active.clone()
            });
            snap.content_warp_acked = false;
            if let Some(k) = kick.filter(|k| k.owner_actor_id == owner_active.director_actor_id) {
                snap.pending_kick_event = Some(crate::data::PendingKickEvent {
                    trigger_actor_id: member_id,
                    ..k.clone()
                });
            }
            world.upsert_session(snap).await;
        }
        if let Some(h) = registry.get(member_id).await {
            let mut c = h.character.write().await;
            c.chara.content_area_name = owner_active.area_name.clone();
            if hp_lock != 0.0 {
                c.chara
                    .mods
                    .set(crate::actor::Modifier::MinimumHpLock, hp_lock);
            }
        }
    }
}

/// The content group a session's client is sent for its copy: the
/// director's roster where the session holds it (the owner), else, for a
/// party member, the owner's roster with the member in it. Only the
/// owner's session stores the roster: the kill gate fires `battleComplete`
/// through whichever session holds one.
pub(crate) async fn content_group_roster(
    world: &WorldManager,
    session: &crate::data::Session,
    player_id: u32,
) -> Vec<u32> {
    let Some(active) = session.active_content_script.as_ref() else {
        return Vec::new();
    };
    if let Some(r) = session
        .transient_director_members
        .get(&active.director_actor_id)
        .filter(|r| !r.is_empty())
    {
        return r.clone();
    }
    if !active.party_member || active.instance_id == 0 {
        return Vec::new();
    }
    let mut roster = world
        .all_sessions()
        .await
        .into_iter()
        .find(|s| {
            s.active_content_script
                .as_ref()
                .is_some_and(|a| a.instance_id == active.instance_id && !a.party_member)
        })
        .and_then(|s| {
            s.transient_director_members
                .get(&active.director_actor_id)
                .cloned()
        })
        .unwrap_or_default();
    if !roster.is_empty() && !roster.contains(&player_id) {
        roster.push(player_id);
    }
    roster
}

/// Whether leaving this copy must close the client's raid UI first: a
/// dungeon copy (`dungeon.lua`, content `SimpleContentDungeon*`) run by an
/// instance-raid director (Aurum Vale, Cutter's Cry). In such a copy the
/// client switches its desktop to the raid layout, and only the director's
/// own exits put it back (`clearEvent`, `failedEvent`, `exitCutScene` in
/// the client's InstanceRaidBaseClass: `orderDesktopWidgetMode(126)`). The
/// Grand Company raids run `exitCutScene` from their director scripts;
/// the dungeons have no ending yet, so nothing did, and the client kept
/// the raid layout after the warp out: no NPC would talk to the player,
/// in any zone, until a relog.
pub(crate) fn closes_raid_ui_on_leave(active: &crate::data::ActiveContentScript) -> bool {
    active.director_name.starts_with("InstanceRaid/")
        && active.content_script.starts_with("SimpleContentDungeon")
}

/// The `(player, director)` notice events [`close_raid_ui_on_client`] has
/// kicked and the client hasn't answered yet. When the copy is gone by the
/// time the client's EventStart for it arrives (a quest's own way out, such
/// as Etc200's tomb, tears the copy down in the same tick), no director is
/// left to end the event, and the client would stay inside it and start no
/// NPC talk until a relog. [`take_raid_ui_close_kick`] lets the EventStart
/// router end it instead.
fn raid_ui_close_kicks() -> &'static std::sync::Mutex<std::collections::HashSet<(u32, u32)>> {
    static KICKS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<(u32, u32)>>> =
        std::sync::OnceLock::new();
    KICKS.get_or_init(Default::default)
}

/// Whether `director`'s raid-UI notice event for `player` is still open
/// (see [`raid_ui_close_kicks`]); forgets it either way.
pub(crate) fn take_raid_ui_close_kick(player_id: u32, director: u32) -> bool {
    raid_ui_close_kicks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&(player_id, director))
}

/// Runs the copy director's `clearEvent` on one player's client inside a
/// notice event of its own (kick, function, end; the same order the Grand
/// Company raid directors use for `exitCutScene`), for a copy where
/// [`closes_raid_ui_on_leave`] holds. Sent before the warp out.
async fn close_raid_ui_on_client(
    player_id: u32,
    active: &crate::data::ActiveContentScript,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    if !closes_raid_ui_on_leave(active) {
        return;
    }
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let Some(client) = world.client(handle.session_id).await else {
        return;
    };
    use crate::packets::send::events;
    let director = active.director_actor_id;
    raid_ui_close_kicks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert((player_id, director));
    for mut sub in [
        events::build_kick_event(player_id, director, "noticeEvent", 5, &[]),
        events::build_run_event_function(player_id, director, "noticeEvent", 5, "clearEvent", &[]),
        events::build_end_event(player_id, director, "noticeEvent", 5),
    ] {
        sub.set_target_id(handle.session_id);
        client.send_bytes(sub.to_bytes()).await;
    }
    tracing::info!(
        player = format!("0x{player_id:08X}"),
        director = format!("0x{director:08X}"),
        director_name = %active.director_name,
        "raid UI closed on the client before leaving the copy (director clearEvent)",
    );
}

/// A player's own side of leaving a copy that goes on without them: the
/// duty timer closed, the content's `MinimumHpLock` off, and their
/// director coroutine (parked on `battleComplete`) dropped, so a later
/// win can't resume it and take them out of wherever they are by then.
async fn leave_copy_player_cleanup(
    player_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    if let Some(h) = registry.get(player_id).await {
        let mut c = h.character.write().await;
        c.chara.mods.set(crate::actor::Modifier::MinimumHpLock, 0.0);
        c.chara.content_area_name.clear();
    }
    close_content_timer(player_id, registry, world).await;
    if let Some(engine) = lua
        && let Ok(mut s) = engine.scheduler().lock()
    {
        s.purge_owner(player_id);
    }
}

/// Whether a zone change to `dest_zone` takes a player out of their
/// content copy for good: any zone other than the copy's. Warps inside the
/// copy's zone stay in it. Quest duties included: their scripts finish
/// the content before warping out, so this only catches the other ways
/// out (a GM `!zone`, Return, a teleport), which left the duty, its
/// monsters and its timer up for good.
pub(crate) fn leaves_copy(active: &crate::data::ActiveContentScript, dest_zone: u32) -> bool {
    dest_zone != active.parent_zone_id
}

/// A player leaving a content copy (walking out, warping away, logging
/// off). A party member just drops their view of it. The owner hands the
/// copy to a member still inside (its hooks and spawns move with it), or,
/// when nobody is left, the copy finishes (`apply_content_finished`).
pub(crate) async fn apply_leave_content(
    player_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let Some(mut snap) = world.session(handle.session_id).await else {
        return;
    };
    let Some(active) = snap.active_content_script.clone() else {
        return;
    };
    if active.instance_id == 0 {
        // Untracked content (no slot was free): the old single-owner path.
        apply_content_finished(
            active.parent_zone_id,
            &active.area_name,
            0,
            registry,
            world,
            lua,
        )
        .await;
        return;
    }
    if active.party_member {
        snap.active_content_script = None;
        snap.pending_content_kick_event = None;
        world.upsert_session(snap).await;
        close_raid_ui_on_client(player_id, &active, registry, world).await;
        leave_copy_player_cleanup(player_id, registry, world, lua).await;
        return;
    }
    let heir = world.all_sessions().await.into_iter().find(|m| {
        m.id != snap.id
            && m.active_content_script
                .as_ref()
                .is_some_and(|a| a.instance_id == active.instance_id)
    });
    match heir {
        Some(mut heir) => {
            if let Some(a) = heir.active_content_script.as_mut() {
                a.party_member = false;
                a.spawned_actor_ids = active.spawned_actor_ids.clone();
            }
            // The heir runs the copy from here, the director's roster with
            // it (the kill gate reads it): the owner's, less the owner.
            let mut roster = snap
                .transient_director_members
                .remove(&active.director_actor_id)
                .unwrap_or_default();
            roster.retain(|&id| id != player_id);
            heir.transient_director_members
                .insert(active.director_actor_id, roster);
            let heir_id = heir.id;
            world.upsert_session(heir).await;
            snap.active_content_script = None;
            snap.pending_content_kick_event = None;
            world.upsert_session(snap).await;
            tracing::info!(
                instance = active.instance_id,
                from = handle.session_id,
                to = heir_id,
                "content copy handed to a party member still inside",
            );
            close_raid_ui_on_client(player_id, &active, registry, world).await;
            leave_copy_player_cleanup(player_id, registry, world, lua).await;
        }
        None => {
            apply_content_finished(
                active.parent_zone_id,
                &active.area_name,
                active.instance_id,
                registry,
                world,
                lua,
            )
            .await;
        }
    }
}

/// B3 of the SEQ_005 unblock plan — port of C# `Chara::SetMod`.
/// Writes `value` into the target actor's `ModifierMap` keyed by
/// the numeric modifier id (the Rust `Modifier` enum's `as_u32`).
/// Tolerant of unknown modifier keys: the map stores them keyed by
/// the raw u32 even if no enum variant matches, so future scripts
/// that touch new ids don't abort here.
async fn apply_set_actor_mod(
    actor_id: u32,
    modifier_key: u32,
    value: i64,
    registry: &ActorRegistry,
) {
    let Some(handle) = registry.get(actor_id).await else {
        tracing::debug!(
            actor = format!("0x{actor_id:08X}"),
            modifier_key,
            value,
            "SetActorMod skipped — actor not in registry",
        );
        return;
    };
    {
        let mut c = handle.character.write().await;
        c.chara.mods.set_raw(modifier_key, value as f64);
    }
    tracing::debug!(
        actor = format!("0x{actor_id:08X}"),
        modifier_key,
        value,
        "SetActorMod applied",
    );
}

/// A duty's end lifts its `MinimumHpLock`. A player the lock saved from a
/// lethal blow during the duty leaves at full HP: the client had been told
/// 0 HP by the blow the pin absorbed, so after Challenge Accepted (Gcu305) it
/// showed 0/3200 (server 1/3200), drew the commander twice and sent no talk
/// until a relog. Regen keeps ticking at the pin, so by the time the lock
/// lifts HP is rarely still 1 (161/3200 in the retest): the flag, not the
/// HP value, says the player was pinned.
async fn heal_if_left_at_hp_pin(registry: &ActorRegistry, world: &WorldManager, actor_id: u32) {
    let Some(handle) = registry.get(actor_id).await else {
        return;
    };
    if !handle.is_player() {
        return;
    }
    let max_hp = {
        let mut c = handle.character.write().await;
        let pinned = std::mem::take(&mut c.chara.hp_pinned) || c.chara.hp <= 1;
        if !pinned || c.chara.max_hp <= 1 {
            return;
        }
        c.chara.max_hp
    };
    apply_set_pool(
        registry,
        world,
        actor_id,
        crate::lua::command::SetPoolKind::Hp,
        i32::from(max_hp),
    )
    .await;
    tracing::info!(
        actor = actor_id,
        max_hp,
        "HP lock lifted at the pin: healed to full"
    );
}

/// `bnpc:LearnMonsterMove(id)` / `bnpc:UseMonsterMove(id)`: add a monster
/// move to the battle NPC's list, or queue it for its next combat tick
/// (the `!usemove` path: no TP needed, and an idle monster waits for a foe).
async fn apply_monster_move(
    actor_id: u32,
    command_id: u16,
    learn: bool,
    registry: &ActorRegistry,
    lua: Option<&Arc<LuaEngine>>,
) {
    let Some(cmd) = lua.and_then(|l| {
        l.catalogs()
            .battle_commands
            .read()
            .ok()
            .and_then(|c| c.get(&command_id).map(|gd| gd.to_battle_command()))
    }) else {
        tracing::debug!(command_id, "MonsterMove skipped — no such battle command");
        return;
    };
    let Some(handle) = registry.get(actor_id).await else {
        return;
    };
    let mut c = handle.character.write().await;
    let Some(ctrl) = c.ai_container.controller.as_mut() else {
        return;
    };
    if learn {
        if !ctrl.battle.skills.iter().any(|s| s.id == command_id) {
            ctrl.battle.skills.push(cmd);
        }
    } else {
        ctrl.battle.forced_skill = Some(cmd);
    }
    tracing::debug!(
        actor = format!("0x{actor_id:08X}"),
        command_id,
        learn,
        "MonsterMove applied",
    );
}

/// Runtime-side counterpart to the processor's
/// `apply_add_retainer_bazaar_item`: transactional upsert into the
/// `characters_retainer_bazaar` table. Exposed for scheduler-resumed
/// coroutines so a parked retainer-bazaar-seed script (rare, but
/// plausible once NPC-vendor bazaar seeding moves into director main
/// coroutines) can drain without reaching back through the
/// PacketProcessor.
async fn apply_add_retainer_bazaar_item(
    retainer_id: u32,
    item_id: u32,
    quantity: i32,
    quality: u8,
    price_gil: i32,
    db: &Database,
) {
    match db
        .add_retainer_bazaar_item(retainer_id, item_id, quantity, quality, price_gil)
        .await
    {
        Ok(server_item_id) => {
            tracing::info!(
                retainer_id,
                item_id,
                quantity,
                quality,
                price_gil,
                server_item_id,
                "AddRetainerBazaarItem applied (runtime)",
            );
        }
        Err(e) => {
            tracing::warn!(
                retainer_id,
                item_id,
                quantity,
                quality,
                price_gil,
                err = %e,
                "AddRetainerBazaarItem (runtime): DB upsert failed",
            );
        }
    }
}

/// Runtime-side counterpart to the processor's
/// `apply_director_outbox_op`: lets `apply_runtime_lua_command`
/// route `EndGuildleve` / `StartGuildleve` / `UpdateAimNumNow` /
/// etc. without reaching back through the processor. Same semantics:
/// single zone write lock, roster snapshot BEFORE `mutate` (so ops
/// that tear down the director — `abandon_guildleve`, which clears
/// `player_members` via `Director::end` — still fan to the right
/// recipients), immediate drain via `dispatch_director_event`.
async fn apply_director_outbox_op<F>(
    director_actor_id: u32,
    op_name: &'static str,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    mutate: F,
) where
    F: FnOnce(&mut crate::director::GuildleveDirector, &mut crate::director::DirectorOutbox),
{
    let zone_id = (director_actor_id >> 19) & 0x1FF;
    let Some(zone_arc) = world.zone(zone_id).await else {
        tracing::debug!(
            director = director_actor_id,
            zone = zone_id,
            op = op_name,
            "runtime director-outbox op skipped — zone not loaded",
        );
        return;
    };
    let (events, player_members) = {
        let mut zone = zone_arc.write().await;
        let Some(gld) = zone.core.guildleve_director_mut(director_actor_id) else {
            tracing::debug!(
                director = director_actor_id,
                zone = zone_id,
                op = op_name,
                "runtime director-outbox op skipped — guildleve director not on zone",
            );
            return;
        };
        let roster: Vec<u32> = gld.base.player_members().collect();
        let mut outbox = crate::director::DirectorOutbox::new();
        mutate(gld, &mut outbox);
        (outbox.drain(), roster)
    };
    // Pass the Arc<Database> through so `award_leve_completion_seals`
    // can persist on the `GuildleveEnded { was_completed: true }`
    // branch.
    for e in events {
        crate::director::dispatch_director_event(&e, &player_members, registry, world, Some(db))
            .await;
    }
    tracing::debug!(
        director = director_actor_id,
        zone = zone_id,
        op = op_name,
        "runtime director-outbox op applied",
    );
}

/// `GetWorldManager():DoZoneChange(player, zoneId, privateArea_or_nil,
/// privateAreaType, spawnType, x, y, z, rot)` — full cross-zone warp.
/// Extracted from the processor (#28 S1.2) so the runtime drain
/// (ticker / signal resumes — the SEQ_005 director's final warp-out
/// runs in a death-path call stack) can reach it; the processor's
/// login arm delegates here.
///
/// Same-zone targets short-circuit the registry move and behave like a
/// glorified `WarpToPosition` followed by a re-render. `private_area =
/// Some` routes the actor into that `PrivateArea` instance's core pool
/// (zone 155 ships a `PrivateAreaMasterPast` level-1 replica in the
/// seed — `034_server_zones_privateareas.sql` row 5 — so the tutorial
/// return warp resolves it rather than taking the parent-zone fallback
/// logged by `do_zone_change_with_private_area`).
///
/// Every directly-built subpacket in the warp burst is target-stamped
/// with the session id — untargeted subpackets are dropped by the
/// world-server proxy fan-out.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply_do_zone_change(
    player_id: u32,
    zone_id: u32,
    private_area: Option<String>,
    private_area_type: u32,
    spawn_type: u8,
    x: f32,
    y: f32,
    z: f32,
    rotation: f32,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    // A jailed character (crate::jail) only goes to their gaol cell: a
    // teleport, a script or a GM command can't take them out before !pardon.
    let jail_zone = crate::jail::get().zone;
    let (zone_id, private_area, private_area_type, x, y, z) =
        match db.jail_of_character(player_id).await {
            Ok(Some((cell, _))) if zone_id != jail_zone => {
                let c = crate::jail::cell(cell);
                tracing::info!(
                    player = player_id,
                    from_dest = zone_id,
                    cell,
                    "jailed: zone change sent to the gaol instead"
                );
                (jail_zone, None, 0, c.x, c.y, c.z)
            }
            _ => (zone_id, private_area, private_area_type, x, y, z),
        };
    // A zone this map server never loaded (a server_zones row with no map
    // name, or a typo'd id): going on would latch the client's zone change
    // and then replay the old zone's bundle, and the client waits on "Now
    // Loading" for good. Refuse it and leave the player where they are.
    if world.zone(zone_id).await.is_none() {
        tracing::warn!(
            player = player_id,
            zone = zone_id,
            "DoZoneChange refused: zone not loaded on this map server"
        );
        return;
    }
    let Some(handle) = registry.get(player_id).await else {
        tracing::warn!(player = player_id, "DoZoneChange: actor missing");
        return;
    };
    let session_id = handle.session_id;
    let actor_id = handle.actor_id;
    if session_id == 0 {
        tracing::debug!(player = player_id, "DoZoneChange: no session (NPC?)");
        return;
    }
    // Out of a content copy by any other way than its exit (a GM warp,
    // Return, a teleport, a home point after a fall): leave it like the
    // exit does, so it goes on with the party or ends. Without this the
    // copy, its monsters and its timer stayed up for good, and the player
    // carried its content group into the field.
    if let Some(active) = world
        .session(session_id)
        .await
        .and_then(|s| s.active_content_script)
        && leaves_copy(&active, zone_id)
    {
        tracing::info!(
            player = player_id,
            instance = active.instance_id,
            from_zone = active.parent_zone_id,
            to_zone = zone_id,
            "zone change out of a content copy: leaving it",
        );
        apply_leave_content(player_id, registry, world, lua).await;
    }

    // LOGIN-WINDOW deferral — a warp drained while the client is still
    // loading zone-in bundle #1 must NOT fire a second world-load. The
    // login arm re-runs quest `onStateChange` AFTER dispatching the
    // login bundle (processor.rs `handle_language_code`), and a rescue
    // warp drained there (man0l1's PrivateAreaMasterPast/3 relog arm's
    // `WarpToPublicArea`) used to apply immediately: wipe pair + bundle
    // #2 + kick landed 6-15 ms behind bundle #1 and the client's
    // UI/event layer never finished initializing — dead menus/talks for
    // the whole session (wire 00:09:23.876-.891). Park the WHOLE warp
    // (no session/character/DB mutation yet — the replay performs all
    // of it) and let the `RX 0x0007` arm apply it against a
    // fully-loaded client. Last writer wins if several warps drain in
    // the window. (Garlemald-Server #46, round 4.)
    if let Some(mut snap) = world.session(session_id).await
        && snap.defer_warps_until_zone_in_ack
    {
        snap.deferred_login_warp = Some(crate::data::DeferredWarp {
            player_id,
            zone_id,
            private_area: private_area.clone(),
            private_area_type,
            spawn_type,
            x,
            y,
            z,
            rotation,
        });
        world.upsert_session(snap).await;
        tracing::info!(
            player = player_id,
            zone = zone_id,
            ?private_area,
            "DoZoneChange parked until login zone-in ack (login-window warp deferral)",
        );
        return;
    }

    // Pre-move zone + private-area routing — feeds the transition
    // classification in step 4 (same-seamless-family detection needs to
    // know the ORIGIN was public; `do_zone_change_with_private_area`
    // overwrites both fields, so snapshot before the migration).
    let (old_zone_id, old_private_area_name) = world
        .session(session_id)
        .await
        .map(|s| (s.current_zone_id, s.current_private_area_name.clone()))
        .unwrap_or((0, None));

    // 1. Migrate the actor between zones (no-op if zone_id is the
    //    same as the current zone). `do_zone_change_with_private_area`
    //    also updates the session's destination + zone +
    //    private-area fields. `private_area = Some` routes the
    //    actor into that PrivateArea instance's core pool;
    //    `None` (or unknown name) goes to the parent zone's core.
    let spawn = common::Vector3::new(x, y, z);
    if let Err(e) = world
        .do_zone_change_with_private_area(
            actor_id,
            session_id,
            zone_id,
            private_area.clone(),
            private_area_type,
            spawn,
            rotation,
        )
        .await
    {
        tracing::error!(
            error = %e,
            player = player_id,
            zone = zone_id,
            ?private_area,
            "DoZoneChange: world.do_zone_change_with_private_area failed"
        );
        return;
    }

    // 2. Update the character's persistent zone_id + position
    //    (the registry move above only touches the spatial grid;
    //    the Character row's `base.zone_id` is what `send_zone_in_bundle`
    //    reads on the next login + what persists to disk). Also
    //    purge any status effects tagged LOSE_ON_ZONING — mirrors
    //    Meteor's `Player.CleanupAndSave`
    //    (`Map Server/Actors/Chara/Player/Player.cs:844`) which
    //    drops these effects unconditionally as the player crosses
    //    the zone boundary.
    let mut status_outbox = crate::status::StatusOutbox::new();
    {
        let mut c = handle.character.write().await;
        c.base.zone_id = zone_id;
        c.base.position_x = x;
        c.base.position_y = y;
        c.base.position_z = z;
        c.base.rotation = rotation;
        c.status_effects.remove_by_flag(
            crate::status::StatusEffectFlags::LOSE_ON_ZONING,
            &mut status_outbox,
        );
    }
    // Rebind the REGISTRY handle's zone to the destination too. The
    // combat ticker (`ticker::tick_zone` → `actor_registry::actors_in_zone`)
    // and the broadcast fan-out both filter on `ActorHandle.zone_id`,
    // which is otherwise frozen at registration (the class of bug the
    // "frozen at registration" notes below already work around by reading
    // `session.current_zone_id`). Without this, a player warped into a new
    // zone is still ticked in the OLD zone's arena, so any actor spawned
    // into the destination (content mobs, quest ENPCs) never resolves for
    // the player's combat/interaction path — the tutorial (`man0l0`
    // SEQ_005) only works today because its login zone happens to equal
    // the mob zone. Private-area routing still keys on the PARENT zone id:
    // `tick_zone(zone_id)` builds its arena from the whole `Zone` (core +
    // every private area), so the parent id is the correct registry key.
    // Same-zone / public⇄private flips are a no-op (dest == current).
    // Mirrors the seamless path and the content-warp path. (Garlemald-Server #199.)
    registry.reassign_zone(actor_id, zone_id).await;
    // Persist the new zone + private area + coords to the characters
    // row IMMEDIATELY (pmeteor `Player.CleanupAndSave` semantics). The
    // DB writer existed but had zero callers, so currentZoneId only
    // ever held the lobby-creation value — any crash/force-quit after a
    // warp made the next login cold-load the STALE zone (the recurring
    // "softlocked on Now Loading showing the ship" relogs).
    if let Err(e) = db
        .save_player_position(
            player_id,
            zone_id,
            private_area.as_deref().unwrap_or(""),
            private_area_type,
            zone_id,
            spawn_type,
            x,
            y,
            z,
            rotation,
        )
        .await
    {
        tracing::warn!(
            player = player_id,
            err = %e,
            "DoZoneChange: position persist failed",
        );
    }
    // Same drain shape as the processor's `drain_status_outbox` —
    // without the Lua engine the wire/save/recalc fan-out is dropped
    // but the in-memory purge above has already landed.
    if let Some(lua_ref) = lua {
        for evt in status_outbox.drain() {
            crate::runtime::dispatcher::dispatch_status_event(
                &evt,
                registry,
                world,
                db,
                lua_ref.catalogs(),
            )
            .await;
        }
    }

    // 3. Classify the transition BEFORE emitting a single packet.
    //
    // Round-3 archaeology (2026-07-02, full packet-log sweep of every
    // captured session): the 0x00E2(0x02) reload recipe is
    // STATE-dependent. It completes whenever the destination forces a
    // genuine map-resource load (cross-region 193→230; same-region
    // different layout 230→133, 128→230 — all capture-proven), but a
    // warp whose destination geometry is ALREADY resident — the same
    // zone (public⇄private flips included: sea0Town01a on both sides),
    // or the seamless partner the client has merged in (133⇄230 town
    // pair) — schedules a reload the level streamer can never finish:
    // no RX 0x0007, "Now Loading" forever. The round-2 spawnType-0x16
    // "instant bypass" branch that used to live here never produced a
    // single captured completion (its escort precedent bcfc0aa was
    // itself abandoned for the cross-map 0x10 path in ebe7ecf).
    //
    // The capture-proven recipe for the resident-geometry family is
    // the CONTENT-warp shape (processor.rs
    // apply_do_zone_change_content — the man0l0/man0g0 tutorial
    // reload): targeted DeleteAllActors wipe + 0x00E2 subcode 0x10
    // (the in-place/content reload latch) + an IMMEDIATE full zone-in
    // bundle with commit_keep_list = false. That shape completes a
    // same-zone reload even with a cutscene's
    // startFadeInCutSceneAfterWarp veil armed — RX 0x0007 in ≤3 s on
    // four separate captured runs, including 2026-07-02T07:17:15 on
    // this exact build: the forced teardown/re-commit fires a real
    // warp-END that clears both the order machine and the veil.
    //
    // Scope: same zone (any private-area combination — the man0l1
    // musketeer WarpToPrivateArea/WarpToPublicArea flips need this) or
    // a directly-paired seamless partner with both endpoints public
    // (the 133→230 aetheryte teleport). Cross-zone private flips like
    // 230→133/PrivateAreaMasterPast keep the 0x02 reload recipe —
    // capture-proven working there. (Garlemald-Server #46, round 3.)
    let (old_region, new_region) = {
        let old_region = match world.zone(old_zone_id).await {
            Some(z) => z.read().await.core.region_id,
            None => 0,
        };
        let new_region = match world.zone(zone_id).await {
            Some(z) => z.read().await.core.region_id,
            None => u16::MAX,
        };
        (old_region, new_region)
    };
    let same_region = old_region == new_region;
    let same_zone = old_zone_id == zone_id;
    let merged_pair_public = same_region
        && !same_zone
        && old_private_area_name.is_none()
        && private_area.is_none()
        && world
            .seamless_partner_zones(new_region as u32, old_zone_id)
            .await
            .contains(&zone_id);
    let use_wipe_reload_recipe = same_zone || merged_pair_public;

    if let Some(mut snap) = world.session(session_id).await {
        snap.destination_spawn_type = spawn_type;
        // The immediate wipe+0x10 recipe never parks a `pending_zone_in`,
        // so `handle_update_position`'s stale-report guard didn't cover
        // it: a 0x00CA sent pre-Now-Loading (old-zone coords) landed
        // AFTER the warp applied, overwrote the warped position, and
        // pointed the partner-zone scan at the origin (34 phantom
        // Drowning Wench NPCs streamed into the camp view 8 ms after
        // the 23:44:06 133→128 bundle). Latch until the client's
        // RX 0x0007 zone-in-complete. (Garlemald-Server #46, round 4.)
        if use_wipe_reload_recipe {
            snap.reload_in_flight = true;
        }
        // Every recipe, the cross-region immediate one included: hold
        // old-zone position reports off the warped character until the
        // client's RX 0x0007 (#503).
        snap.warp_position_pending = true;
        world.upsert_session(snap).await;
    }

    // 4. Emit the zone-change packets.
    let Some(client) = world.client(session_id).await else {
        tracing::warn!(player = player_id, "DoZoneChange: no client");
        return;
    };
    if use_wipe_reload_recipe {
        // Resident-geometry warp — the content-reload shape (see the
        // classification note above; mirrors processor.rs
        // apply_do_zone_change_content, the capture-proven emitter).
        // Both subpackets MUST be target_id-tagged or the world-server
        // proxy drops them.
        {
            let mut wipe = crate::packets::send::handshake::build_delete_all_actors(actor_id);
            wipe.set_target_id(session_id);
            client.send_bytes(wipe.to_bytes()).await;
            let mut e2 = crate::packets::send::handshake::build_0xe2(actor_id, 0x10);
            e2.set_target_id(session_id);
            client.send_bytes(e2.to_bytes()).await;
        }
        crate::zone_in_trace::open(session_id, zone_id, old_zone_id, "wipe+0x10");
        // Immediate bundle, commit_keep_list = false: the bare wipe
        // above is load-bearing for the in-place transition, so no
        // trailing keep-list commit is added on top (the shape the
        // tutorial content warp ships).
        world
            .send_zone_in_bundle(
                registry,
                db,
                lua,
                session_id,
                spawn_type as u16,
                /* commit_keep_list */ false,
            )
            .await;
        if private_area.is_some() {
            let mut msg = crate::packets::send::misc::build_text_sheet_no_source_x28(
                crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
                crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
                34108,
                0x20,
            );
            msg.set_target_id(session_id);
            client.send_bytes(msg.to_bytes()).await;
        }
        tracing::info!(
            player = player_id,
            zone = zone_id,
            old_zone = old_zone_id,
            ?private_area,
            spawn_type,
            x,
            y,
            z,
            rotation,
            "DoZoneChange applied (resident-geometry wipe+0x10 reload recipe)",
        );
        return;
    }
    // Force-reload latch only. Retail warps NEVER wipe the old zone's
    // actors up front (`return_to_inn` / `teleport_to_gridania` /
    // `move_out_of_room` pcaps): the old-actor cleanup is the Mass
    // Delete KEEP-LIST commit at the END of the zone-in bundle
    // (`send_zone_in_bundle(.., commit_keep_list = true)` below), whose
    // exempt lists name every just-spawned actor — the player included.
    // The prior shape here — a bare 0x0007 wipe-all ahead of the bundle
    // — deleted the player's own actor mid-scene: tolerated on
    // cross-region warps (the region mismatch forces a clean scene
    // rebuild) but FATAL on a same-region map change (the 230 → 133
    // Drowning Wench warp crashed four live runs while a cold login
    // into the identical destination bundle works). Subcode 0x02 is the
    // full-zone-change latch value retail/pmeteor use (0x10 is the
    // in-place / content-instance variant). Tagged with the session id
    // — untargeted subpackets are dropped by the world-server proxy
    // fan-out. (Garlemald-Server #28.)
    {
        let mut e2 = crate::packets::send::handshake::build_0xe2(actor_id, 0x02);
        e2.set_target_id(session_id);
        client.send_bytes(e2.to_bytes()).await;
    }
    let defer_same_region = same_region && old_zone_id != zone_id;
    crate::zone_in_trace::open(
        session_id,
        zone_id,
        old_zone_id,
        if defer_same_region {
            "0x02 deferred"
        } else {
            "0x02 immediate"
        },
    );

    // 5. Dispatch the zone-in bundle — retail-paced. SAME-REGION map
    //    changes get the bundle DEFERRED ~6 s behind the 0x00E2 latch
    //    (parked on the session; the game ticker fires it), matching
    //    retail's bundle pacing (return_to_inn / move_out_of_room /
    //    teleport_to_gridania pcaps, uniformly ~5.8-6.0 s of
    //    bundle-silence — though never SESSION-silence: pongs keep
    //    flowing). Decomp note (FUN_0059ced0/FUN_0059e3c0, 2026-06-12):
    //    the client's scene teardown is asynchronous and driven by the
    //    0x00CE order machine, NOT by this gap — the deferral is
    //    retail parity, not a proven client requirement, and could
    //    likely be shortened. It shipped as part of the fix stack that
    //    stopped the 230 → 133 Drowning Wench warp crash (with the
    //    keep-list cleanup and the per-class NPC init binds — the
    //    latter being the proven in-bundle crash: door NPCs with the
    //    populace-shaped bind tail die in initForEvent mid-load).
    //    Cross-region warps keep the live-proven immediate flush. The
    //    34108 PrivateArea notice travels with whichever path
    //    dispatches the bundle (pmeteor: after it, WorldManager.cs:
    //    887-888).
    //
    // Defer ONLY for a genuine cross-zone change within the same region (the
    // 230 → 133 Drowning Wench case the pacing was added for — note that
    // seamless-family pairs like 230 → 133 now take the instant recipe above
    // and never reach this arm). A SAME-zone warp — entering/leaving a
    // private-area instance (WarpToPrivate/PublicArea, both 230 → 230) —
    // must flush immediately, exactly like a cold login does. The 6 s
    // deferral on a same-zone warp leaves the client interactive in a
    // half-transitioned state for 6 s; any input during that window (man0l1
    // SEQ_040: the player talks to Sisipu again after the hand-signal
    // cutscene) corrupts the instance-exit and the client hangs on "Now
    // Loading" — it never sends the 0x0007 zone-in-complete. pmeteor never
    // defers; the deferral is "retail parity, not a proven client
    // requirement". (Garlemald-Server #46.)
    if defer_same_region {
        const RETAIL_ZONE_CHANGE_GAP_MS: u64 = 6_000;
        let fire_at_unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
            + RETAIL_ZONE_CHANGE_GAP_MS;
        if let Some(mut snap) = world.session(session_id).await {
            snap.pending_zone_in = Some(crate::data::PendingZoneIn {
                fire_at_unix_ms,
                spawn_type: spawn_type as u16,
                commit_keep_list: true,
                notify_private_area: private_area.is_some(),
            });
            world.upsert_session(snap).await;
        }
        tracing::info!(
            player = player_id,
            zone = zone_id,
            old_zone = old_zone_id,
            "zone-in bundle deferred (retail same-region pacing)",
        );
    } else {
        world
            .send_zone_in_bundle(
                registry,
                db,
                lua,
                session_id,
                spawn_type as u16,
                /* commit_keep_list */ true,
            )
            .await;

        if private_area.is_some() {
            let mut msg = crate::packets::send::misc::build_text_sheet_no_source_x28(
                crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
                crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
                34108,
                0x20,
            );
            msg.set_target_id(session_id);
            client.send_bytes(msg.to_bytes()).await;
        }
    }

    tracing::info!(
        player = player_id,
        zone = zone_id,
        ?private_area,
        private_area_type,
        spawn_type,
        x,
        y,
        z,
        rotation,
        "DoZoneChange applied (cross-zone warp + zone-in replay)",
    );
}

/// Apply a script's drained `LuaCommand`s with EVENT-bridge routing —
/// the shared engine behind `PacketProcessor::apply_event_script_commands`
/// and the ticker's per-owner coroutine drains. Event-flavoured commands
/// (`RunEventFunction` / `EndEvent` / `KickEvent` / ...) are translated
/// through the `EventOutbox` + dispatcher so cinematic packets reach the
/// wire (the plain runtime drain drops them at its catch-all); the rest
/// go through the runtime; and any `SendSignal` resumes the coroutines
/// parked on `waitForSignal(name)` (e.g. the combat tutorial director on
/// "playerActive") and applies THEIR commands, recursively.
/// (Garlemald-Server #28.)
/// Player id of a warp-family command — one whose applier funnels into
/// `apply_do_zone_change` / the content-warp machinery and therefore puts
/// the `0x00E2` reload latch on the wire. `WarpToPosition` is deliberately
/// absent (same-zone `SetActorPosition` snap, no reload latch), as is the
/// consumer-less `LuaCommand::Warp` (no applier arm anywhere — it can't
/// emit anything today).
fn warp_family_player(cmd: &crate::lua::command::LuaCommand) -> Option<u32> {
    use crate::lua::command::LuaCommand;
    match cmd {
        LuaCommand::DoZoneChange { player_id, .. }
        | LuaCommand::DoZoneChangeContent { player_id, .. }
        | LuaCommand::WarpToPublicArea { player_id, .. }
        | LuaCommand::WarpToPrivateArea { player_id, .. } => Some(*player_id),
        _ => None,
    }
}

/// Stable-reorder a drained script batch so a player's `EndEvent` reaches
/// the wire BEFORE that player's first warp-family command.
///
/// 0x0131 EndEvent ahead of the 0x00E2 reload latch is retail's invariant
/// ordering on every captured transition (see the Hob → Musketeers'
/// hand-off rationale in `scripts/lua/quests/man/man0l1.lua:149-153`) —
/// with the event still open inside the Now-Loading window the client
/// never completes zone-in. Scripts that order the two correctly are left
/// byte-identical; only an `EndEvent` that appears AFTER the same player's
/// first warp command is hoisted to just ahead of it (e.g.
/// `TeleportCommand.lua`'s `DoZoneChange` → `player:EndEvent()` tail).
/// Everything else keeps its relative order — per-command interleave is
/// load-bearing on the wire (see `apply_event_script_commands`).
pub(crate) fn hoist_end_events_before_warps(
    batch: Vec<crate::lua::command::LuaCommand>,
) -> Vec<crate::lua::command::LuaCommand> {
    use std::collections::HashMap;

    use crate::lua::command::LuaCommand;

    // Index of each player's FIRST warp-family command.
    let mut first_warp_idx: HashMap<u32, usize> = HashMap::new();
    for (i, cmd) in batch.iter().enumerate() {
        if let Some(player_id) = warp_family_player(cmd) {
            first_warp_idx.entry(player_id).or_insert(i);
        }
    }
    if first_warp_idx.is_empty() {
        return batch;
    }
    // Misordered EndEvents: those that appear AFTER the same player's
    // first warp. Keyed by the warp index they must be hoisted ahead of,
    // in original relative order.
    let mut hoisted_before: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut any_misordered = false;
    for (i, cmd) in batch.iter().enumerate() {
        if let LuaCommand::EndEvent { player_id, .. } = cmd
            && let Some(&warp_idx) = first_warp_idx.get(player_id)
            && i > warp_idx
        {
            hoisted_before.entry(warp_idx).or_default().push(i);
            any_misordered = true;
        }
    }
    if !any_misordered {
        // Already ordered — return the batch untouched so correct scripts
        // stay byte-identical on the wire.
        return batch;
    }
    let mut slots: Vec<Option<LuaCommand>> = batch.into_iter().map(Some).collect();
    let mut out = Vec::with_capacity(slots.len());
    for i in 0..slots.len() {
        if let Some(end_event_idxs) = hoisted_before.get(&i) {
            for &j in end_event_idxs {
                // `j > i` always holds, so the hoisted EndEvent is still
                // in its slot; the later pass over `j` then no-ops.
                if let Some(end_event) = slots[j].take() {
                    out.push(end_event);
                }
            }
        }
        if let Some(cmd) = slots[i].take() {
            out.push(cmd);
        }
    }
    out
}

pub(crate) async fn apply_event_script_commands(
    handle: &ActorHandle,
    commands: Vec<crate::lua::command::LuaCommand>,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    use crate::lua::command::LuaCommand;
    if commands.is_empty() {
        return;
    }
    // Pull `SendSignal` out — it re-enters the engine (resumes parked
    // coroutines) rather than being applied as a state mutation.
    let mut signals: Vec<String> = Vec::new();
    let mut rest: Vec<LuaCommand> = Vec::with_capacity(commands.len());
    for c in commands {
        match c {
            LuaCommand::SendSignal { name } => signals.push(name),
            other => rest.push(other),
        }
    }
    // Enforce the EndEvent-before-warp wire invariant across the whole
    // drained batch — scripts that warp first and close the event after
    // (TeleportCommand.lua) would otherwise ship 0x00E2 → 0x0131 and
    // softlock the client at Now Loading.
    let rest = hoist_end_events_before_warps(rest);
    if !rest.is_empty() {
        let event_session_snapshot = {
            let c = handle.character.read().await;
            c.event_session.clone()
        };
        // Process commands in their ORIGINAL order, routing each to
        // exactly one path — order is load-bearing on the wire (see the
        // per-command interleave rationale in the PacketProcessor
        // delegate's history).
        for c in rest {
            let mut outbox = crate::event::outbox::EventOutbox::new();
            crate::event::lua_bridge::translate_lua_commands_into_outbox(
                std::slice::from_ref(&c),
                &event_session_snapshot,
                &mut outbox,
            );
            let events = outbox.drain();
            if events.is_empty() {
                apply_runtime_lua_command(c, registry, db, world, lua).await;
            } else {
                for e in events {
                    Box::pin(crate::event::dispatcher::dispatch_event_event(
                        &e, registry, world, db, lua,
                    ))
                    .await;
                }
            }
        }
    }
    if let Some(lua_engine) = lua {
        for name in signals {
            let resumed = lua_engine.fire_signal_and_drain(&name);
            if resumed.is_empty() {
                // Either nothing was parked on this signal, or the
                // resumed coroutine queued no commands before its next
                // yield (e.g. straight into `wait(1)`) — the
                // `fire_signal: draining parked coroutines` line above
                // disambiguates.
                tracing::debug!(
                    signal = %name,
                    "sendSignal resumed no commands",
                );
            } else {
                tracing::debug!(
                    signal = %name,
                    commands = resumed.len(),
                    "sendSignal resumed parked coroutine(s)",
                );
                Box::pin(apply_event_script_commands(
                    handle, resumed, registry, db, world, lua,
                ))
                .await;
            }
        }
    }
}

/// Bulk-drain helper — calls [`apply_runtime_lua_command`] for every
/// command in `cmds`. Commands that fall through (return `false`) are
/// logged at `debug` level; callers expecting only the runtime-safe
/// subset can pass arbitrary command vecs without pre-filtering.
pub async fn apply_runtime_lua_commands(
    cmds: Vec<LuaCommandKind>,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    // Party-trio coalescing (#46 round 5): a script pass that
    // `currentParty:AddMember`s several allies used to emit one full
    // GroupHeader/Begin/X08/End trio PER member — the intermediate
    // roster trios have no retail analogue (retail ships exactly one
    // trio per composition, under a fresh group id), and each header
    // churned the client's group registration. Roster updates apply
    // per-command below; the single trio per affected leader is
    // emitted after the batch.
    let mut party_trio_leaders: Vec<u32> = Vec::new();
    for cmd in cmds {
        if let LuaCommandKind::PartyAddMember {
            leader_actor_id,
            member_actor_id,
        } = cmd
        {
            apply_party_add_member_roster(leader_actor_id, member_actor_id, registry, world).await;
            if !party_trio_leaders.contains(&leader_actor_id) {
                party_trio_leaders.push(leader_actor_id);
            }
            continue;
        }
        // Keep a copy for diagnostics only when DEBUG is enabled for this
        // target, so non-debug filters pay nothing. The drain is low-frequency
        // (quest-hook command batches), so the clone cost is negligible. We log
        // the whole command (variant name + fields) rather than the opaque
        // `Discriminant(N)`: event-flavoured commands (e.g. `RunEventFunction`,
        // `EndEvent`) routinely fall through here *after* the event bridge has
        // already emitted them, so naming the command is what lets a genuinely
        // dropped command be told apart from expected post-bridge noise.
        let diag = tracing::enabled!(tracing::Level::DEBUG).then(|| cmd.clone());
        let handled = apply_runtime_lua_command(cmd, registry, db, world, lua).await;
        if !handled && let Some(cmd) = diag {
            tracing::debug!(
                ?cmd,
                "runtime lua command unhandled (login-scoped or unrecognised)",
            );
        }
    }
    // One trio per leader for the batch's final composition (see the
    // coalescing note above the loop).
    for leader_actor_id in party_trio_leaders {
        emit_party_group_trio(leader_actor_id, registry, world).await;
    }
}

// ---------------------------------------------------------------------------
// Quest-mutation helpers (ported from Meteor's `Quest.cs` / `QuestData.cs`
// runtime surface — same logic lives in `PacketProcessor`, kept in sync via
// thin wrappers there).
// ---------------------------------------------------------------------------

pub async fn apply_quest_mutation<F>(
    player_id: u32,
    quest_id: u32,
    registry: &ActorRegistry,
    db: &Database,
    mutate: F,
) where
    F: FnOnce(&mut crate::actor::quest::Quest),
{
    let Some(handle) = registry.get(player_id).await else {
        tracing::debug!(
            player = player_id,
            quest = quest_id,
            "quest mutation skipped — player not in registry",
        );
        return;
    };
    let save_tuple = {
        let mut c = handle.character.write().await;
        let Some(slot) = c.quest_journal.slot_of(quest_id) else {
            tracing::debug!(
                player = player_id,
                quest = quest_id,
                "quest mutation skipped — quest not in journal",
            );
            return;
        };
        let Some(q) = c.quest_journal.slots[slot].as_mut() else {
            return;
        };
        mutate(q);
        if q.is_dirty() {
            let sequence = q.get_sequence();
            let flags = q.get_flags();
            let counters = [
                q.get_counter(0),
                q.get_counter(1),
                q.get_counter(2),
                q.get_counter(3),
            ];
            let actor_id = q.actor_id;
            q.clear_dirty();
            Some((slot as i32, actor_id, sequence, flags, counters))
        } else {
            None
        }
    };
    if let Some((slot, actor_id, sequence, flags, [c1, c2, c3, c4])) = save_tuple
        && let Err(e) = db
            .save_quest(player_id, slot, actor_id, sequence, flags, c1, c2, c3, c4)
            .await
    {
        tracing::warn!(
            error = %e,
            player = player_id,
            quest = quest_id,
            "quest save failed",
        );
    }
}

pub async fn apply_add_quest(
    player_id: u32,
    quest_id: u32,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    if !add_quest_to_journal(&handle, player_id, quest_id, db, world, lua).await {
        return;
    }
    if let Some(lua_engine) = lua {
        fire_quest_hook(
            &handle,
            quest_id,
            "onStart",
            Vec::new(),
            lua_engine,
            registry,
            db,
            None,
        )
        .await;
    }
}

/// Accept core shared by BOTH `AddQuest` drain paths (the processor's and
/// the runtime's), like [`finish_complete_quest`]: the journal slot, its
/// DB row, the client's journal slot (`playerWork.questScenario[slot]`,
/// pmeteor `SendQuestClientUpdate`) and the 25224 "accepted" line. Without
/// the slot packet the open journal only lists the quest after a re-zone.
/// Returns whether the quest was added (the caller then fires `onStart`).
pub(crate) async fn add_quest_to_journal(
    handle: &ActorHandle,
    player_id: u32,
    quest_id: u32,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) -> bool {
    let (slot, actor_id) = {
        let mut c = handle.character.write().await;
        if c.quest_journal.has(quest_id) {
            tracing::debug!(
                player = player_id,
                quest = quest_id,
                "AddQuest skipped — already in journal",
            );
            return false;
        }
        if c.quest_journal.is_completed(quest_id) {
            tracing::debug!(
                player = player_id,
                quest = quest_id,
                "AddQuest skipped — already completed",
            );
            return false;
        }
        let actor_id = crate::actor::quest::quest_actor_id(quest_id);
        let name = lua
            .and_then(|e| e.catalogs().quest_script_name(quest_id))
            .unwrap_or_default();
        let quest = crate::actor::quest::Quest::new(actor_id, name);
        let Some(slot) = c.quest_journal.add(quest) else {
            tracing::warn!(
                player = player_id,
                quest = quest_id,
                "AddQuest failed — journal full (16 slots)",
            );
            return false;
        };
        c.quest_offers_stale = true;
        (slot as i32, actor_id)
    };
    if let Err(e) = db
        .save_quest(player_id, slot, actor_id, 0, 0, 0, 0, 0, 0)
        .await
    {
        tracing::warn!(
            error = %e,
            player = player_id,
            quest = quest_id,
            "AddQuest DB persist failed",
        );
    }
    tracing::info!(
        player = player_id,
        quest = quest_id,
        slot,
        "AddQuest applied",
    );
    send_journal_slot(handle, world, slot as u32, actor_id, 25224, quest_id).await;
    true
}

/// Tell the player's client that a journal slot changed: the slot's
/// quest actor (0 when emptied), then the system line `text_id` naming
/// the quest (25224 accepted, 25236 abandoned).
async fn send_journal_slot(
    handle: &ActorHandle,
    world: &WorldManager,
    slot: u32,
    quest_actor_id: u32,
    text_id: u16,
    quest_id: u32,
) {
    let session_id = handle.session_id;
    if session_id == 0 {
        return;
    }
    let Some(client) = world.client(session_id).await else {
        return;
    };
    for mut sub in crate::packets::send::actor::build_player_journal_property(
        handle.actor_id,
        &[(slot, quest_actor_id)],
    ) {
        sub.set_target_id(session_id);
        client.send_bytes(sub.to_bytes()).await;
    }
    // Header source = WorldMaster (the client dispatches by header source;
    // it must be an always-present static actor, never the player —
    // Garlemald-Server #28 crash RCA).
    let mut pkt = crate::packets::send::misc::build_text_sheet_no_source_auto(
        crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
        crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
        text_id,
        crate::packets::send::misc::MESSAGE_TYPE_SYSTEM,
        &[common::luaparam::LuaParam::UInt32(quest_id)],
        /* prefer_alt */ false,
    );
    pkt.set_target_id(session_id);
    client.send_bytes(pkt.to_bytes()).await;
}

pub async fn apply_complete_quest(
    player_id: u32,
    quest_id: u32,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    // Idempotence guard — pmeteor Player.cs:1804 `if (HasQuest(id))`: a
    // completed quest's turn-in must never re-fire (double-click, replayed
    // drain, script re-call after completion) — no second onFinish, no
    // repeat toast / DB writes. (Garlemald-Server #46 — Treasures of the
    // Main infinite gil/EXP turn-in.)
    let in_journal = {
        let c = handle.character.read().await;
        c.quest_journal.has(quest_id)
    };
    if !in_journal {
        tracing::debug!(
            player = player_id,
            quest = quest_id,
            "CompleteQuest skipped — quest not in journal",
        );
        return;
    }
    if let Some(lua_engine) = lua {
        fire_quest_hook(
            &handle,
            quest_id,
            "onFinish",
            vec![crate::lua::QuestHookArg::Bool(true)],
            lua_engine,
            registry,
            db,
            Some(world),
        )
        .await;
    }
    finish_complete_quest(&handle, player_id, quest_id, registry, db, world).await;
}

/// Every ENPC quest `quest_id` has registered for the player, both halves
/// of its state merged (a turn-in or drop can land mid sequence-swap);
/// `current` wins on a shared class id. Empty when it isn't in the journal.
fn quest_enpcs(c: &crate::actor::Character, quest_id: u32) -> Vec<QuestEnpc> {
    c.quest_journal
        .get(quest_id)
        .map(|q| {
            let mut merged: std::collections::HashMap<u32, QuestEnpc> =
                std::collections::HashMap::new();
            for e in q.state.old.values().chain(q.state.current.values()) {
                merged.insert(e.actor_class_id, *e);
            }
            merged.into_values().collect()
        })
        .unwrap_or_default()
}

/// Send the finished-quest bit of `quest_id` to the player's client, so the
/// journal's History lists it without a relog (#1024). Sent as the whole
/// byte holding its bit, with the real bits of the quests beside it.
pub(crate) async fn push_quest_complete_bit(
    handle: &ActorHandle,
    player_id: u32,
    quest_id: u32,
    world: &WorldManager,
) {
    let Some((from, to)) = crate::packets::send::player::quest_complete_push_window(quest_id)
    else {
        return;
    };
    let Some(client) = world.client(handle.session_id).await else {
        return;
    };
    let (mut sub, from, to) = {
        let c = handle.character.read().await;
        let done = &c.quest_journal.completed;
        crate::packets::send::player::build_quest_complete_bits(player_id, from, to, |bit| {
            done.get(bit)
        })
    };
    sub.set_target_id(handle.session_id);
    client.send_bytes(sub.to_bytes()).await;
    tracing::debug!(
        player = player_id,
        quest = quest_id,
        from,
        to,
        "questCompleteS bit pushed"
    );
}

/// Completion core shared by BOTH `CompleteQuest` drain paths — the
/// processor's login-scoped arm (`PacketProcessor::apply_complete_quest`)
/// and the runtime arm above — so the two can't drift. Mirrors pmeteor
/// Player.cs:1804-1849 `CompleteQuest`:
///  1. journal-slot removal + completion bit (scenario-row delete +
///     `characters_quest_completed` bitstream persist),
///  2. `playerWork.questScenario[slot] = 0` journal wire-clear — the
///     Rust mirror of `SendQuestClientUpdate` (Player.cs:2028),
///  3. the 25086 "<Quest> complete!" toast (C# `Quest.OnComplete`),
///  4. event-status + quest-graphic clears for every ENPC the quest
///     still had registered, so the "!" dies immediately and the next
///     talk falls through to the NPC's populace default script
///     (dispatcher.rs `owner_claimed_by_current_quest` returns false
///     once the journal slot is gone).
pub(crate) async fn finish_complete_quest(
    handle: &ActorHandle,
    player_id: u32,
    quest_id: u32,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
) {
    // Snapshot the registered ENPCs BEFORE the journal removal drops the
    // quest state. Merge both diff halves (a turn-in can land mid
    // sequence-swap); `current` wins on a shared class id.
    let (removed_slot, enpcs) = {
        let mut c = handle.character.write().await;
        let slot = c.quest_journal.slot_of(quest_id);
        let enpcs = quest_enpcs(&c, quest_id);
        c.quest_journal.complete(quest_id);
        c.quest_offers_stale = true;
        (slot.map(|s| s as i32), enpcs)
    };
    if let Some(slot) = removed_slot
        && let Err(e) = db.remove_quest(player_id, quest_id).await
    {
        tracing::warn!(
            error = %e,
            player = player_id,
            quest = quest_id,
            slot,
            "CompleteQuest: scenario-row delete failed",
        );
    }
    if let Err(e) = db.complete_quest(player_id, quest_id).await {
        tracing::warn!(
            error = %e,
            player = player_id,
            quest = quest_id,
            "CompleteQuest: bitstream save failed",
        );
    }
    tracing::info!(
        player = player_id,
        quest = quest_id,
        "CompleteQuest applied",
    );
    push_quest_complete_bit(handle, player_id, quest_id, world).await;
    // A job quest teaches a job action: on that job it goes on the bar
    // now; on the class it waits for the next job change (#923).
    if crate::runtime::action_bar::teaches_job_action(quest_id) {
        let (job, done, mut bar) = {
            let c = handle.character.read().await;
            let done: Vec<u32> = crate::runtime::action_bar::JOB_ACTION_QUESTS
                .iter()
                .map(|r| r.2)
                .filter(|q| c.quest_journal.is_completed(*q))
                .collect();
            (c.chara.current_job as u8, done, c.chara.hotbar.clone())
        };
        if job != 0 {
            let filled =
                fill_learned_job_actions(db, player_id, job, |q| done.contains(&q), &mut bar).await;
            if !filled.is_empty() {
                handle.character.write().await.chara.hotbar = bar;
                for slot in filled {
                    send_hotbar_slot_update(player_id, slot, registry, world, None).await;
                }
            }
        }
    }
    // A main story step can grow Dalamud in this player's sky.
    if handle.session_id != 0 {
        let stage = crate::dalamud::stage_for_story(&handle.character.read().await.quest_journal);
        world
            .refresh_dalamud_stage(handle.session_id, handle.actor_id, stage)
            .await;
    }

    let session_id = handle.session_id;
    if session_id != 0
        && let Some(client) = world.client(session_id).await
    {
        // `playerWork.questScenario[slot] = 0` — pmeteor Player.cs:2028
        // `SendQuestClientUpdate(slot)`. Without it the client's journal
        // keeps the turned-in quest until the next re-zone.
        if let Some(slot) = removed_slot {
            for mut sub in crate::packets::send::actor::build_player_journal_property(
                handle.actor_id,
                &[(slot as u32, 0)],
            ) {
                sub.set_target_id(session_id);
                client.send_bytes(sub.to_bytes()).await;
            }
        }
        // Fan out the canonical "<Quest> complete!" toast. Mirror C#
        // `Quest.OnComplete`'s
        // `SendGameMessage(WorldMaster, 25086, 0x20, GetQuestId())`.
        let mut pkt = crate::packets::send::misc::build_text_sheet_no_source_auto(
            // Header source = WorldMaster (the client dispatches by
            // header source; it must be an always-present static
            // actor, never the player — Garlemald-Server #28 crash RCA).
            crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
            crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
            /* text_id */ 25086,
            crate::packets::send::misc::MESSAGE_TYPE_SYSTEM,
            &[common::luaparam::LuaParam::UInt32(quest_id)],
            /* prefer_alt */ false,
        );
        pkt.set_target_id(session_id);
        client.send_bytes(pkt.to_bytes()).await;
    }
    // Kill the "!" (and the talk/push event-status overrides) on every
    // NPC the quest still had registered — otherwise the marker lingers
    // until a re-zone even though the journal slot is already clear.
    for enpc in enpcs {
        broadcast_quest_enpc_clear(player_id, enpc, registry, world).await;
    }
}

pub async fn apply_abandon_quest(
    player_id: u32,
    quest_id: u32,
    from_journal: bool,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    if from_journal
        && let Some(engine) = lua
        && crate::processor::quest_offers::refuse_drop(&handle, quest_id, engine, world).await
    {
        return;
    }
    if let Some(lua_engine) = lua {
        fire_quest_hook(
            &handle,
            quest_id,
            "onFinish",
            vec![crate::lua::QuestHookArg::Bool(false)],
            lua_engine,
            registry,
            db,
            // Its commands run: a drop takes the quest's story items back
            // (#980). Without the world they were logged and dropped.
            Some(world),
        )
        .await;
    }
    remove_quest_from_journal(&handle, player_id, quest_id, registry, db, world).await;
}

/// Drop core shared by BOTH `AbandonQuest` drain paths, run after
/// `onFinish(false)`: the journal slot, its DB row, the emptied client
/// slot and the 25236 "abandoned" line (C# `WorldManager.AbandonQuest`).
/// The offers are marked stale so the giver offers the quest again.
pub(crate) async fn remove_quest_from_journal(
    handle: &ActorHandle,
    player_id: u32,
    quest_id: u32,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
) {
    let (slot, enpcs) = {
        let mut c = handle.character.write().await;
        let slot = c.quest_journal.slot_of(quest_id);
        let enpcs = quest_enpcs(&c, quest_id);
        if c.quest_journal.remove(quest_id).is_some() {
            c.quest_offers_stale = true;
        }
        (slot, enpcs)
    };
    let Some(slot) = slot else {
        tracing::debug!(
            player = player_id,
            quest = quest_id,
            "AbandonQuest skipped — not in journal",
        );
        return;
    };
    if let Err(e) = db.remove_quest(player_id, quest_id).await {
        tracing::warn!(
            error = %e,
            player = player_id,
            quest = quest_id,
            "AbandonQuest DB delete failed",
        );
    }
    tracing::info!(player = player_id, quest = quest_id, "AbandonQuest applied");
    send_journal_slot(handle, world, slot as u32, 0, 25236, quest_id).await;
    // The quest's NPCs go back to what a fresh spawn gives them, as on a
    // completion: its markers come down and their own lines answer again
    // (#1027). A giver that offers the quest again is re-marked by the
    // offer refresh this drop set stale.
    for enpc in enpcs {
        broadcast_quest_enpc_clear(player_id, enpc, registry, world).await;
    }
}

pub async fn apply_quest_start_sequence(
    player_id: u32,
    quest_id: u32,
    sequence: u32,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    // Forensic breadcrumb: several drain paths (fire_quest_event_hook,
    // quest_apply resumes) reach here without any log line of their own,
    // leaving sequence hops invisible in the map-server log.
    tracing::debug!(
        player = player_id,
        quest = quest_id,
        sequence,
        "quest sequence transition",
    );
    apply_quest_mutation(player_id, quest_id, registry, db, |q| {
        q.start_sequence(sequence)
    })
    .await;
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    {
        let mut c = handle.character.write().await;
        if let Some(q) = c.quest_journal.get_mut(quest_id) {
            q.state.begin_sequence_swap();
        }
    }
    if let Some(lua_engine) = lua {
        fire_quest_hook(
            &handle,
            quest_id,
            "onStateChange",
            vec![crate::lua::QuestHookArg::Int(sequence as i64)],
            lua_engine,
            registry,
            db,
            Some(world),
        )
        .await;
    }
    let stale: Vec<QuestEnpc> = {
        let mut c = handle.character.write().await;
        match c.quest_journal.get_mut(quest_id) {
            Some(q) => q.state.drain_stale_enpcs().collect(),
            None => Vec::new(),
        }
    };
    for enpc in stale {
        broadcast_quest_enpc_clear(player_id, enpc, registry, world).await;
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn apply_quest_set_enpc(
    player_id: u32,
    quest_id: u32,
    actor_class_id: u32,
    quest_flag_type: u8,
    is_talk_enabled: bool,
    is_push_enabled: bool,
    is_emote_enabled: bool,
    is_spawned: bool,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let enpc = QuestEnpc::new(
        actor_class_id,
        quest_flag_type,
        is_spawned,
        is_talk_enabled,
        is_emote_enabled,
        is_push_enabled,
    );
    let outcome = {
        let mut c = handle.character.write().await;
        let Some(q) = c.quest_journal.get_mut(quest_id) else {
            return;
        };
        q.state.add_enpc(enpc)
    };
    match outcome {
        AddEnpcOutcome::Unchanged => {}
        AddEnpcOutcome::New(snapshot) | AddEnpcOutcome::Updated(snapshot) => {
            broadcast_quest_enpc_update(player_id, snapshot, registry, world).await;
        }
    }
}

pub async fn apply_quest_update_enpcs(
    player_id: u32,
    quest_id: u32,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    // Mirror Meteor's `QuestState.UpdateState()` — re-run the script's
    // `onStateChange(sequence)` hook so flag-dependent `quest:SetENpc(...)`
    // calls re-evaluate, then drain stale entries and broadcast clears.
    // Same fix as `processor::apply_quest_update_enpcs`; both paths are
    // hot now that `dispatch_event_updated_drain` (post-cinematic
    // resume of a parked _WAIT_EVENT coroutine) routes through
    // `apply_runtime_lua_commands` instead of the processor's login-
    // command pipeline. Without the runtime re-run, the post-talk-tutorial
    // Yda→off / Papalymo→talk swap never propagated to the client and
    // Papalymo's quest icon stayed dark.
    let sequence = {
        let c = handle.character.read().await;
        c.quest_journal.get(quest_id).map(|q| q.get_sequence())
    };
    if let (Some(sequence), Some(lua_engine)) = (sequence, lua) {
        // begin_sequence_swap: move `current` to `old` so SetEnpc calls
        // populate a fresh `current` and we can diff for stale clears.
        {
            let mut c = handle.character.write().await;
            if let Some(q) = c.quest_journal.get_mut(quest_id) {
                q.state.begin_sequence_swap();
            }
        }
        fire_quest_hook(
            &handle,
            quest_id,
            "onStateChange",
            vec![crate::lua::QuestHookArg::Int(sequence as i64)],
            lua_engine,
            registry,
            db,
            Some(world),
        )
        .await;
    }
    let stale: Vec<QuestEnpc> = {
        let mut c = handle.character.write().await;
        match c.quest_journal.get_mut(quest_id) {
            Some(q) => q.state.drain_stale_enpcs().collect(),
            None => Vec::new(),
        }
    };
    for enpc in stale {
        broadcast_quest_enpc_clear(player_id, enpc, registry, world).await;
    }

    // Re-broadcast the quest GRAPHIC (head marker) of every ENPC
    // currently active for this quest — but NOT the SetEventStatus
    // overrides.
    //
    // Why the graphic: `apply_quest_set_enpc` only emits a broadcast
    // when `add_enpc` returns `New` or `Updated`. After a cinematic
    // noticeEvent ack, re-running `onStateChange` typically computes
    // the *same* flags as zone-in (e.g. man0g0 SEQ_000 with
    // MINITUT0/MINITUT1 still false), so every SetEnpc returns
    // `Unchanged` and no packets go out — yet the 1.x client drops
    // quest-graphic state across cinematic playback, so without a
    // fresh graphic Yda's `!` icon never reappears.
    //
    // Why NOT the statuses: pmeteor's `QuestState.AddENpc` is silent
    // for unchanged entries — quest SetEventStatus overrides only go
    // out for new/changed registrations, and entries dropped from the
    // sequence get RESET to the actor's own per-condition defaults
    // (`UpdateQuestNpcInInstance(enpc, clearInstance=true)` →
    // `GetSetEventStatusPackets()` with `pushEnabled = null`).
    // Re-emitting the overrides here permanently re-disabled the
    // Ul'dah opening stopper's own "exit"/"caution" push circles —
    // man0u0 registers it with `isPushEnabled=false` every sequence,
    // so each UpdateENPCs run re-killed the conditions the spawn
    // bundle's defaults had armed, and the player could walk straight
    // out of the Merchant Strip (issue #26 retest).
    let active: Vec<QuestEnpc> = {
        let c = handle.character.read().await;
        c.quest_journal
            .get(quest_id)
            .map(|q| q.state.current.values().copied().collect())
            .unwrap_or_default()
    };
    for enpc in active {
        broadcast_quest_enpc_graphic(player_id, enpc, registry, world).await;
    }
}

// ---------------------------------------------------------------------------
// Rewards
// ---------------------------------------------------------------------------

/// Apply an XP gain to `actor_id`'s `class_id` skill pool.
///
/// Pipeline (Tier 4 #19 refresh):
///   1. Read `restBonus` (0..=100 percentage from CharaState).
///   2. Apply rested-XP multiplier via [`consume_rested_xp`] — the
///      effective gain is `exp + floor(exp * restBonus / 100)`,
///      and the rested pool decays by roughly `exp / 50` per call
///      (so ~5000 XP at 100% rested drains the pool).
///   3. Food / manual bonuses, then the host's EXP rate
///      (`crate::gameplay`, `[progression] exp_rate_percent`) over it all.
///      Every EXP source (kills, quests, leves, synthesis, gathering, GM
///      `!giveexp`) comes through here, so this is the one place it applies.
///   4. Run the existing level-up rollover via
///      `battle::save::level_up_if_threshold_crossed` (stops at the
///      host's `[progression] level_cap`).
///   5. Persist `skillPoint` / `skillLevel` / `restBonus` to DB.
///   6. When `world` is available, emit `SetActorProperty` packets
///      so the client UI refreshes without a full re-login:
///        - `charaWork.battleSave.skillPoint[class-1]` on every gain,
///        - `charaWork.battleSave.skillLevel[class-1]` +
///          `charaWork.parameterSave.state_mainSkillLevel` on level-up,
///        - `playerWork.restBonusExpRate` when rested decayed.
///
/// `world` is optional so existing unit tests that don't wire a
/// WorldManager keep working; the packet branch silently skips when
/// `None`.
pub async fn apply_add_exp(
    actor_id: u32,
    class_id: u8,
    exp: i32,
    registry: &ActorRegistry,
    db: &Database,
    world: Option<&WorldManager>,
    lua: Option<&Arc<LuaEngine>>,
) {
    if exp == 0 {
        return;
    }
    // No EXP in Monster Mode (the level on show is the monster's).
    if crate::runtime::monster_mode::is_transformed(actor_id) {
        return;
    }
    let Some(handle) = registry.get(actor_id).await else {
        return;
    };
    let class_slot = class_id as usize;
    // Read-modify-write inside the write lock so a concurrent AddExp
    // doesn't lose a level-up crossing to a race. `new_exp` and
    // `new_level` are the post-rollover values.
    let Some((
        effective_gain,
        new_exp,
        new_level,
        levels_gained,
        rested_before,
        rested_after,
        is_active_class,
    )) = ({
        let mut c = handle.character.write().await;
        if class_slot >= c.battle_save.skill_point.len() {
            tracing::warn!(class = class_id, "AddExp: class_id out of range");
            None
        } else if exp > 0
            && c.battle_save
                .skill_level
                .get(class_slot)
                .copied()
                .unwrap_or(1)
                >= crate::gameplay::current().level_cap
        {
            // At the host's level cap (`[progression] level_cap`) EXP
            // stops: nothing is earned, no "You earn" line, and rested
            // EXP is kept for later.
            tracing::debug!(
                actor = actor_id,
                class = class_id,
                exp,
                "AddExp: at the level cap, nothing earned"
            );
            None
        } else {
            let rested_before = c.chara.rest_bonus_exp_rate;
            let (effective_gain, rested_after) = consume_rested_xp(exp, rested_before);
            c.chara.rest_bonus_exp_rate = rested_after;
            // Food's EXP bonus and the company-issue manuals.
            let effective_gain =
                crate::processor::items::item_exp_bonus(&mut c, class_id, effective_gain);
            // The host's EXP rate (`[progression] exp_rate_percent`, or
            // the crafting/gathering one), over every other bonus.
            let effective_gain = crate::gameplay::scale_exp(
                effective_gain,
                crate::gameplay::current().exp_rate_for(class_id),
            );
            let prior_sp = c.battle_save.skill_point[class_slot];
            let combined = prior_sp.saturating_add(effective_gain).max(0);
            let prior_level = c
                .battle_save
                .skill_level
                .get(class_slot)
                .copied()
                .unwrap_or(1)
                .max(1);
            let (lvl, sp, gained) =
                crate::battle::save::level_up_if_threshold_crossed(prior_level, combined);
            c.battle_save.skill_point[class_slot] = sp;
            let is_active_class = c.chara.class as i32 == class_id as i32;
            if gained > 0 {
                if let Some(slot) = c.battle_save.skill_level.get_mut(class_slot) {
                    *slot = lvl;
                }
                // If this class is the active slot, also refresh the
                // top-level `chara.level` the stat pipeline reads. No
                // other class gets reflected into `chara.level` — the
                // player has one active class at a time.
                if is_active_class {
                    c.chara.level = lvl;
                }
            }
            Some((
                effective_gain,
                sp,
                lvl,
                gained,
                rested_before,
                rested_after,
                is_active_class,
            ))
        }
    })
    else {
        return;
    };

    if let Err(e) = db.set_exp(actor_id, class_id, new_exp).await {
        tracing::warn!(
            actor = actor_id,
            class = class_id,
            err = %e,
            "AddExp: DB persist failed",
        );
    }
    if levels_gained > 0 {
        if let Err(e) = db.set_level(actor_id, class_id, new_level).await {
            tracing::warn!(
                actor = actor_id,
                class = class_id,
                err = %e,
                "AddExp: set_level DB persist failed",
            );
        }
        // pmeteor Player.cs:2965 parity — the level-up branch persists BOTH
        // characters_class_levels (Database.SetLevel) and the char-select
        // surface characters_parametersave.mainSkill/mainSkillLevel
        // (Database.SavePlayerCurrentClass, Map Server/Database.cs:374). The
        // lobby reads mainSkillLevel for the char-select level, so skipping
        // this write froze every character at its creation-time level there.
        // Active class only: garlemald's port takes an explicit (class,
        // level) instead of reading the player's current class the way C#
        // does, so a gain on a parked class must not clobber mainSkill.
        if is_active_class
            && let Err(e) = db
                .save_player_current_class(actor_id, class_id, new_level)
                .await
        {
            tracing::warn!(
                actor = actor_id,
                class = class_id,
                err = %e,
                "AddExp: save_player_current_class DB persist failed",
            );
        }
        tracing::info!(
            actor = actor_id,
            class = class_id,
            new_level,
            levels_gained,
            "AddExp: level up",
        );
        // pmeteor `Player.LevelUp` tail (Player.cs:3013) — every crossed
        // level auto-equips the commands it unlocks (class bar + job
        // mirror + live hotbar push) so new skills are usable without a
        // manual /eaction. Once per crossed level, oldest first — the
        // same order the 33909 rows take in `emit_exp_property_updates`,
        // which keeps ownership of the 33926 "You learn" text line;
        // this arm owns only the DB / mirror / wire equip.
        if let Some(lua) = lua {
            for at_level in (new_level - levels_gained + 1)..=new_level {
                equip_abilities_at_level(actor_id, class_id, at_level, registry, db, world, lua)
                    .await;
            }
        }
    }
    if rested_after != rested_before
        && let Err(e) = db.set_rest_bonus_exp_rate(actor_id, rested_after).await
    {
        tracing::warn!(
            actor = actor_id,
            err = %e,
            "AddExp: restBonus DB persist failed",
        );
    }

    // Client-facing property emits — only fire when we have a
    // WorldManager to reach the session → client handle. Also
    // carries the ability-unlock lookup through `lua.catalogs()` so
    // the learn-commands game-messages fire for the player when
    // level-up crosses a threshold that unlocks an ability.
    if let Some(world) = world {
        emit_exp_property_updates(
            actor_id,
            class_id,
            exp,
            effective_gain,
            new_exp,
            new_level,
            levels_gained,
            rested_before,
            rested_after,
            &handle,
            world,
            registry,
            lua,
        )
        .await;
    }

    if levels_gained > 0 && is_active_class {
        refill_pools_on_level_up(actor_id, &handle, registry, db, world, lua).await;
    }

    tracing::info!(
        actor = actor_id,
        class = class_id,
        delta = exp,
        applied = effective_gain,
        skill_point = new_exp,
        level = new_level,
        rested_before,
        rested_after,
        "AddExp applied",
    );
}

/// A level-up on the class being played fills HP and MP (retail 1.0).
///
/// The stat pipeline is rebuilt first so max HP/MP are the new level's,
/// then both pools are set to their max and the HP/MP bars go out
/// (`charaWork/stateAtQuicklyForAll`, the same update every HP/MP change
/// uses). Without a `WorldManager` (unit tests) the pools still fill at
/// the current max. A KO'd player stays down.
async fn refill_pools_on_level_up(
    actor_id: u32,
    handle: &ActorHandle,
    registry: &ActorRegistry,
    db: &Database,
    world: Option<&WorldManager>,
    lua: Option<&Arc<LuaEngine>>,
) {
    if let Some(world) = world {
        let catalogs = lua
            .map(|l| l.catalogs().clone())
            .unwrap_or_else(|| Arc::new(crate::lua::Catalogs::new()));
        crate::runtime::dispatcher::recalc_stats_now(registry, world, &catalogs, db, actor_id)
            .await;
    }
    let refilled = {
        let mut c = handle.character.write().await;
        if c.base.current_main_state == crate::actor::MAIN_STATE_DEAD || c.chara.hp <= 0 {
            false
        } else {
            c.chara.hp = c.chara.max_hp;
            c.chara.mp = c.chara.max_mp;
            true
        }
    };
    if refilled && let Some(world) = world {
        crate::runtime::dispatcher::sync_pools_after_tick(registry, world, actor_id).await;
    }
}

/// Apply rested-XP bonus to an incoming gain.
///
/// `rested` is the 0..=100 bonus percentage stored on
/// `CharaState.rest_bonus_exp_rate`. Returns `(total_gain, new_rested)`.
/// The bonus is `floor(exp * rested_pct / 100)` — a 100%-rested
/// player gets double XP on their next gain. Decay is `max(1, exp/50)`
/// per call: ~5000 XP at steady 100% rested drains the pool; smaller
/// gains sip more slowly. Negative `rested` clamps to 0. Zero / negative
/// `exp` is a no-op and leaves the pool alone (matches the `exp == 0`
/// early return in `apply_add_exp`).
pub fn consume_rested_xp(exp: i32, rested: i32) -> (i32, i32) {
    if exp <= 0 || rested <= 0 {
        return (exp, rested.max(0));
    }
    let rested_pct = rested.min(100);
    let bonus = (exp as i64 * rested_pct as i64 / 100) as i32;
    let total = exp.saturating_add(bonus);
    // ~1 point decayed per 50 XP of base gain, min 1 so tiny gains
    // don't freeload.
    let decay = ((exp + 49) / 50).max(1);
    let new_rested = (rested - decay).max(0);
    (total, new_rested)
}

/// Per-class "You earn [exp] experience points." text ids — pmeteor's
/// `BattleUtils.ClassExperienceTextIds` (`Map Server/Actors/Chara/Ai/
/// Utils/BattleUtils.cs:102-123`). One id per class because non-English
/// locales inflect the class name into the line. Returns `None` for
/// ids outside the table (e.g. jobs, retired classes): the gain still
/// applies, the chat line is just skipped.
fn class_experience_text_id(class_id: u8) -> Option<u16> {
    Some(match class_id {
        2 => 33934,  // Pugilist
        3 => 33935,  // Gladiator
        4 => 33936,  // Marauder
        7 => 33937,  // Archer
        8 => 33938,  // Lancer
        10 => 33939, // Sentinel (retired class; the text id survives in the client files)
        22 => 33940, // Thaumaturge
        23 => 33941, // Conjurer
        29 => 33945, // Carpenter
        30 => 33946, // Blacksmith
        31 => 33947, // Armorer
        32 => 33948, // Goldsmith
        33 => 33949, // Leatherworker
        34 => 33950, // Weaver
        35 => 33951, // Alchemist
        36 => 33952, // Culinarian
        39 => 33953, // Miner
        40 => 33954, // Botanist
        41 => 33955, // Fisher
        _ => return None,
    })
}

/// Emit the wire updates Meteor's `AddExp` sends after a successful
/// gain, in pmeteor's order (`Player.cs:2932-2976` + the caller's
/// `DoBattleAction(0, 0, actionList)`):
///
///   1. `charaWork/stateForAll` → `skillLevel[class-1]`,
///      `state_mainSkillLevel` (self + nearby broadcast, level-up only),
///   2. `charaWork/battleStateForSelf` → `skillPoint[class-1]`,
///      `playerWork.restBonusExpRate` (self-only),
///   3. one 0x0139-family CommandResult batch carrying the text rows
///      ("You earn …" / "You attain level …" / "You learn …").
///
/// Wire rules (the reason this path's first live run showed nothing
/// client-side):
///   - Ship RAW subpacket bytes — the connection write task wraps each
///     mpsc frame in a BasePacket itself
///     (`server.rs`/`wrap_subpackets_in_basepacket`); pre-wrapping with
///     `BasePacket::create_from_subpacket` double-framed every packet
///     and the world-server proxy read the inner BasePacket header as
///     a garbage subpacket.
///   - Stamp the owner's session into self-bound subpackets — the
///     proxy fan-out drops `target_id == 0` frames (the rule
///     `send_to_self_if_player` / `apply_send_game_message` already
///     follow). Broadcast legs stay 0 for per-recipient stamping
///     inside `broadcast_around_actor`.
///   - Text ids 33909/33926/the 33934-family render ONLY as
///     CommandResult rows on the battle-log channel; the previous
///     `build_game_message` emission used opcode 0x01FD, which exists
///     in neither pmeteor's packet family nor the 1.x opcode table.
#[allow(clippy::too_many_arguments)]
async fn emit_exp_property_updates(
    actor_id: u32,
    class_id: u8,
    base_exp: i32,
    effective_gain: i32,
    new_exp: i32,
    new_level: i16,
    levels_gained: i16,
    rested_before: i32,
    rested_after: i32,
    handle: &ActorHandle,
    world: &WorldManager,
    registry: &ActorRegistry,
    lua: Option<&Arc<LuaEngine>>,
) {
    let session_id = handle.session_id;
    if session_id == 0 {
        return;
    }
    let Some(client) = world.client(session_id).await else {
        return;
    };
    let class_slot = class_id.saturating_sub(1);
    // Silent None when the zone isn't live (pure DB-only tests) — the
    // broadcast legs just skip.
    let zone = world.zone(handle.zone_id).await;

    // 1. Level-up: skillLevel + state_mainSkillLevel, self + nearby —
    // `/stateForAll` is retail's "everyone who can see this actor"
    // convention. The source is excluded by `actors_around`, so the
    // direct self leg is required (same pair the live combat log's
    // `broadcast_results` uses).
    if levels_gained > 0 {
        let mut b = crate::packets::send::actor::ActorPropertyPacketBuilder::new(
            actor_id,
            "charaWork/stateForAll",
        );
        b.add_short(
            &format!("charaWork.battleSave.skillLevel[{}]", class_slot),
            new_level as u16,
        );
        b.add_short(
            "charaWork.parameterSave.state_mainSkillLevel",
            new_level as u16,
        );
        for sub in b.done() {
            let bytes = sub.to_bytes();
            crate::runtime::dispatcher::send_to_self_if_player(
                registry,
                world,
                actor_id,
                bytes.clone(),
            )
            .await;
            if let Some(zone) = &zone {
                let _ = crate::runtime::broadcast::broadcast_around_actor(
                    world,
                    registry,
                    zone,
                    handle.actor_id,
                    bytes,
                )
                .await;
            }
        }
    }

    // 2. Self-only: skillPoint + restBonusExpRate — owner sees their
    // own XP bar and rested-exp UI widget, nobody else needs to.
    {
        let mut b = crate::packets::send::actor::ActorPropertyPacketBuilder::new(
            actor_id,
            "charaWork/battleStateForSelf",
        );
        b.add_int(
            &format!("charaWork.battleSave.skillPoint[{}]", class_slot),
            new_exp as u32,
        );
        if rested_before != rested_after {
            b.add_int("playerWork.restBonusExpRate", rested_after as u32);
        }
        for mut sub in b.done() {
            sub.set_target_id(session_id);
            client.send_bytes(sub.to_bytes()).await;
        }
    }

    // 3. The text batch — pmeteor's actionList rows verbatim
    // (`CommandResult(targetId, worldMasterTextId, effectId, amount,
    // param, hitNum = 1)`):
    //   exp:   (Id, ClassExperienceTextIds[class], 0, exp, bonus%) —
    //          "You earn [exp](+[bonus]%) experience points."
    //          (Player.cs:2939; amount caps at u16 — "the exp graphic
    //          overflows after ~65k", Player.cs:2931). The bonus here
    //          is garlemald's rested-XP cut.
    //   level: (Id, 33909, 0, level) — "You attain level [level]."
    //          one per crossed level, oldest first (Player.cs:3011).
    //   learn: (Id, 33926, 0, commandId) — "You learn [command]." per
    //          `Catalogs::commands_unlocked_at` (Player.cs:2995,
    //          `EquipAbilitiesAtLevel`).
    // `param` on the level and learn rows is the class id. pmeteor left
    // it at 0, which only the English text survives: the German,
    // French and Japanese level lines (and the Japanese learn line)
    // look the class name up with it (`xtx/text_skillName`). With 0,
    // German clients closed right after every level-up.
    let mut rows: Vec<crate::packets::send::actor_battle::CommandResult> = Vec::new();
    if effective_gain > 0
        && let Some(text_id) = class_experience_text_id(class_id)
    {
        let bonus_pct = if base_exp > 0 && effective_gain > base_exp {
            (((effective_gain - base_exp) as i64 * 100) / base_exp as i64) as u32
        } else {
            0
        };
        rows.push(crate::packets::send::actor_battle::CommandResult {
            target_id: actor_id,
            worldmaster_text_id: text_id,
            amount: effective_gain.min(u16::MAX as i32) as u32,
            param: bonus_pct.min(u8::MAX as u32),
            hit_num: 1,
            ..Default::default()
        });
    }
    for gained_idx in (0..levels_gained).rev() {
        // `new_level` is the *final* post-rollover level; the
        // intermediate levels we passed through are at
        // `new_level - gained_idx`.
        let at_level = new_level - gained_idx;
        rows.push(crate::packets::send::actor_battle::CommandResult {
            target_id: actor_id,
            worldmaster_text_id: 33909,
            amount: at_level.max(0) as u32,
            param: class_id as u32,
            hit_num: 1,
            ..Default::default()
        });
        if let Some(lua) = lua {
            for command_id in lua.catalogs().commands_unlocked_at(class_id, at_level) {
                tracing::info!(
                    actor = actor_id,
                    class = class_id,
                    level = at_level,
                    command_id,
                    "ability unlock: You learn <command>",
                );
                rows.push(crate::packets::send::actor_battle::CommandResult {
                    target_id: actor_id,
                    worldmaster_text_id: 33926,
                    amount: command_id as u32,
                    param: class_id as u32,
                    hit_num: 1,
                    ..Default::default()
                });
            }
        }
    }
    let mut offset = 0usize;
    while offset < rows.len() {
        // pmeteor container choice (matches `broadcast_results`): X01
        // for a single row, X10 up to 10, X18 beyond.
        let remaining = rows.len() - offset;
        let sub = if remaining == 1 {
            let row = &rows[offset];
            offset += 1;
            crate::packets::send::actor_battle::build_command_result_x01(actor_id, 0, 0, row)
        } else if remaining <= 10 {
            crate::packets::send::actor_battle::build_command_result_x10(
                actor_id,
                0,
                0,
                &rows,
                &mut offset,
            )
        } else {
            crate::packets::send::actor_battle::build_command_result_x18(
                actor_id,
                0,
                0,
                &rows,
                &mut offset,
            )
        };
        let bytes = sub.to_bytes();
        crate::runtime::dispatcher::send_to_self_if_player(
            registry,
            world,
            actor_id,
            bytes.clone(),
        )
        .await;
        if let Some(zone) = &zone {
            let _ = crate::runtime::broadcast::broadcast_around_actor(
                world,
                registry,
                zone,
                handle.actor_id,
                bytes,
            )
            .await;
        }
    }
}

/// The 1.x action bar holds 30 command slots (0-based; wire slot =
/// `charaWork.commandBorder` (32) + slot0). Shared by the slot-search
/// helpers here and the processor's full-bar refresh loop.
pub const HOTBAR_SLOTS: u16 = 30;

/// First open 0-based slot on the 30-slot in-memory hotbar mirror —
/// pmeteor `Player.FindFirstCommandSlotById(0)` scanning
/// `charaWork.command` (Player.cs, used by `EquipAbilityInFirstOpenSlot`
/// for the ACTIVE class). A slot is free when no mirror entry carries a
/// real command there — an entry whose low word is 0 counts as free,
/// matching the C# `charaWork.command[i] == 0` test. Returns
/// `HOTBAR_SLOTS` when the bar is full (same "one past the end"
/// convention as `db.find_first_command_slot`).
fn first_free_hotbar_slot(hotbar: &[crate::gamedata::HotbarEntry]) -> u16 {
    (0..HOTBAR_SLOTS)
        .find(|s| {
            !hotbar
                .iter()
                .any(|e| e.hotbar_slot == *s && e.command_id & 0xFFFF != 0)
        })
        .unwrap_or(HOTBAR_SLOTS)
}

/// Per-slot live hotbar push — pmeteor `Player.UpdateHotbar(slots)`
/// (`UpdateHotbarCommands` + `UpdateRecastTimers`, Player.cs:2502-2543).
/// Free-function twin shared by the processor's Equip/Unequip/Swap
/// appliers (`processor.rs::send_hotbar_slot_update` delegates here)
/// and the level-up auto-equip below. Reads the post-mutation
/// `chara.hotbar` mirror; an absent entry emits the disable shape
/// (command 0, category / compatibility 0). Self-only, every subpacket
/// target-stamped (proxy rule — the fan-out drops `target_id == 0`
/// frames). (#28 S3.1, hoisted for #46 round 2.)
pub async fn send_hotbar_slot_update(
    player_id: u32,
    slot0: u16,
    registry: &ActorRegistry,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let Some(client) = world.client(handle.session_id).await else {
        return;
    };
    let (command_masked, recast_end) = {
        let c = handle.character.read().await;
        c.chara
            .hotbar
            .iter()
            .find(|e| e.hotbar_slot == slot0 && e.command_id & 0xFFFF != 0)
            // An empty slot goes out as 0: a bare 0xA0F00000 is an id
            // the client can't resolve, and it crashes (#893).
            .map(|e| (e.command_id | 0xA0F0_0000, e.recast_time))
            .unwrap_or((0, 0))
    };
    let max_recast_s = lua
        .and_then(|l| l.catalogs().battle_commands.read().ok())
        .and_then(|m| {
            m.get(&((command_masked & 0xFFFF) as u16))
                .map(|c| c.max_recast_time_seconds as u16)
        })
        .unwrap_or(0);
    for mut sub in crate::packets::send::actor::build_hotbar_slot_update(
        player_id,
        slot0,
        command_masked,
        max_recast_s,
        recast_end,
    ) {
        sub.set_target_id(handle.session_id);
        client.send_bytes(sub.to_bytes()).await;
    }
}

/// pmeteor `Player.EquipAbilitiesAtLevel` (Map Server/Actors/Chara/
/// Player/Player.cs:2980-2998; EchoGate identical) — auto-equip every
/// battle command `class_id` unlocks at exactly `at_level`:
///
///   * class bar: first open slot 0..30 — the ACTIVE class scans the
///     live in-memory `chara.hotbar` mirror (pmeteor
///     `FindFirstCommandSlotById(0)` on `charaWork.command`); a parked
///     class reads its rows from the DB (pmeteor
///     `Database.FindFirstCommandSlot`).
///   * an action already on the bar is left where it is (#1048).
///   * job mirror: `convert_class_id_to_job_id` — when the job id
///     differs, the same command also lands in the JOB's first open
///     slot (Player.cs:2987-2989). Whichever of the two bars is live
///     (`CharaState::bar_owner`: the job's while on the job) is mirrored
///     and sent; the other is DB-only.
///   * new skills start ON COOLDOWN: `recast_end = now + maxRecastTime`
///     (pmeteor `EquipAbility`, Player.cs:2568 — `recastEnd =
///     UnixTimeStampUTC() + maxRecastTime`, 5 s fallback when the
///     catalog misses the id).
///   * a full bar warn-logs and SKIPS the equip — the 33926 "You
///     learn" line (owned by `emit_exp_property_updates`) still fires;
///     the player slots the command by hand.
///   * active class only: the in-memory `chara.hotbar` mirror is
///     updated (same shape as `processor.rs::apply_equip_ability`) and
///     the slot's `charaWork/command` + `commandDetailForSelf` pair
///     goes out self-only via `send_hotbar_slot_update` when a
///     WorldManager is wired (`None` in DB-only tests).
///
/// Quiet no-op when nothing unlocks at this level (most levels).
/// No 30603 "equipped" toast — pmeteor passes `printMessage = false`
/// from this path (Player.cs:2986).
pub async fn equip_abilities_at_level(
    actor_id: u32,
    class_id: u8,
    at_level: i16,
    registry: &ActorRegistry,
    db: &Database,
    world: Option<&WorldManager>,
    lua: &Arc<LuaEngine>,
) {
    let unlocked = lua.catalogs().commands_unlocked_at(class_id, at_level);
    if unlocked.is_empty() {
        return;
    }
    let Some(handle) = registry.get(actor_id).await else {
        return;
    };
    // The live bar is the class's when on the class and the job's when on
    // its job. Only the live one is mirrored in memory and sent to the
    // client; the other is written to the DB only. Comparing
    // `chara.class` alone took the class bar for live while on the job,
    // so class slots landed in the job's live bar (#900).
    let live_bar = handle.character.read().await.chara.bar_owner();
    let now_unix = common::utils::unix_timestamp();
    let job_id = crate::actor::Player::convert_class_id_to_job_id(class_id);
    let bars: &[u8] = if job_id != class_id {
        &[class_id, job_id]
    } else {
        &[class_id]
    };
    for command_id in unlocked {
        // pmeteor `EquipAbility`: `maxRecastTime = ability != null ?
        // ability.maxRecastTimeSeconds : 5` — the fresh skill starts
        // its recast the moment it's learned.
        let max_recast_s: u32 = lua
            .catalogs()
            .battle_commands
            .read()
            .ok()
            .and_then(|m| m.get(&command_id).map(|c| c.max_recast_time_seconds))
            .unwrap_or(5);
        let recast_end = now_unix.saturating_add(max_recast_s);

        for &bar in bars {
            let live = bar == live_bar;
            let on_bar = if live {
                handle.character.read().await.chara.hotbar.clone()
            } else {
                match db.load_hotbar(actor_id, bar).await {
                    Ok(b) => b,
                    Err(e) => {
                        tracing::warn!(
                            actor = actor_id, bar, command_id,
                            err = %e,
                            "EquipAbilitiesAtLevel: load_hotbar failed",
                        );
                        continue;
                    }
                }
            };
            // Reaching the level a second time (a level set down and up
            // again) must not add the action again: the bar filled up with
            // copies (#1048).
            if crate::runtime::action_bar::is_on_bar(&on_bar, command_id) {
                tracing::debug!(
                    actor = actor_id,
                    bar,
                    command_id,
                    "EquipAbilitiesAtLevel: already on the bar",
                );
                continue;
            }
            let slot = first_free_hotbar_slot(&on_bar);
            if slot >= HOTBAR_SLOTS {
                // Keep the learn message (emit_exp_property_updates owns it) —
                // only the auto-equip is skipped.
                tracing::warn!(
                    actor = actor_id,
                    bar,
                    command_id,
                    "EquipAbilitiesAtLevel: hotbar full — learn message only, no auto-equip",
                );
                continue;
            }
            if let Err(e) = db
                .equip_ability(actor_id, bar, slot, u32::from(command_id), recast_end)
                .await
            {
                tracing::warn!(
                    actor = actor_id, bar, command_id, slot,
                    err = %e,
                    "EquipAbilitiesAtLevel: DB persist failed",
                );
                continue;
            }
            if live {
                // Mirror the in-memory CharaState hotbar (same shape as
                // `apply_equip_ability`) so PlayerSnapshot builds and
                // subsequent slot searches see the equip immediately.
                // C# wire mask: `0xA0F00000 | command_id`.
                {
                    let mut c = handle.character.write().await;
                    let masked = u32::from(command_id) | 0xA0F0_0000;
                    if let Some(entry) = c.chara.hotbar.iter_mut().find(|e| e.hotbar_slot == slot) {
                        entry.command_id = masked;
                        entry.recast_time = recast_end;
                    } else {
                        c.chara.hotbar.push(crate::gamedata::HotbarEntry {
                            hotbar_slot: slot,
                            command_id: masked,
                            recast_time: recast_end,
                        });
                    }
                }
                if let Some(world) = world {
                    send_hotbar_slot_update(actor_id, slot, registry, world, Some(lua)).await;
                }
            }
            tracing::info!(
                actor = actor_id,
                class = class_id,
                bar,
                live,
                level = at_level,
                command_id,
                slot,
                "EquipAbilitiesAtLevel: auto-equipped",
            );
        }
    }
}

/// Put the job actions a player has learned for `job` (their job quest
/// is complete) into the empty slots of that job's bar: in the DB and in
/// `bar`, the in-memory copy of the same bar. Returns the slots filled.
///
/// The client gives no way to set a job's own actions (the Actions
/// menu's Job Actions row has no button event), and nothing else puts
/// them there, so this runs at login on a job, on a job change and when
/// a teaching quest completes on its job (#923). They go on with no
/// cooldown: they were learned earlier, not just now.
pub async fn fill_learned_job_actions(
    db: &Database,
    chara_id: u32,
    job: u8,
    completed: impl Fn(u32) -> bool,
    bar: &mut Vec<crate::gamedata::HotbarEntry>,
) -> Vec<u16> {
    let learned = crate::runtime::action_bar::learned_job_actions(job, completed);
    let mut filled = Vec::new();
    for (slot, command) in crate::runtime::action_bar::place_missing(bar, &learned) {
        if let Err(e) = db
            .equip_ability(chara_id, job, slot, u32::from(command), 0)
            .await
        {
            tracing::warn!(chara_id, job, slot, command, err = %e, "job action: saving to the bar failed");
            continue;
        }
        let masked = u32::from(command) | 0xA0F0_0000;
        match bar.iter_mut().find(|e| e.hotbar_slot == slot) {
            Some(entry) => {
                entry.command_id = masked;
                entry.recast_time = 0;
            }
            None => bar.push(crate::gamedata::HotbarEntry {
                hotbar_slot: slot,
                command_id: masked,
                recast_time: 0,
            }),
        }
        tracing::info!(
            chara_id,
            job,
            slot,
            command,
            "job action put on the job's bar (#923)"
        );
        filled.push(slot);
    }
    filled
}

/// `player:SetQuestComplete(id, flag)` — direct-set the 2048-bit
/// completion bit without running the quest's `onFinish` hook. Used by
/// GM `!completedQuest` debug commands and cross-quest prerequisites.
pub async fn apply_set_quest_complete(
    player_id: u32,
    quest_id: u32,
    flag: bool,
    registry: &ActorRegistry,
    db: &Database,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    {
        let mut c = handle.character.write().await;
        c.quest_journal.set_completed(quest_id, flag);
    }
    if flag {
        if let Err(e) = db.complete_quest(player_id, quest_id).await {
            tracing::warn!(
                error = %e,
                player = player_id,
                quest = quest_id,
                "SetQuestComplete(true): bitstream save failed",
            );
        }
    } else {
        // Clearing a bit: reload the current bitstream from DB, flip
        // the bit, write back. `db.complete_quest` is set-only; the
        // complement path lives here inline.
        match db.load_completed_quests(player_id).await {
            Ok(mut bs) => {
                if let Some(bit) = crate::actor::quest::quest_id_to_bit(quest_id) {
                    bs.clear(bit);
                    if let Err(e) = db.save_completed_quests(player_id, &bs).await {
                        tracing::warn!(
                            error = %e,
                            player = player_id,
                            quest = quest_id,
                            "SetQuestComplete(false): bitstream save failed",
                        );
                    }
                }
            }
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    player = player_id,
                    quest = quest_id,
                    "SetQuestComplete(false): bitstream load failed",
                );
            }
        }
    }
    tracing::info!(
        player = player_id,
        quest = quest_id,
        flag,
        "SetQuestComplete applied",
    );
}

/// Grant one stack of `item_id` to the NORMAL bag on `actor_id`.
/// Used by:
///  * Gathering's `HarvestReward` Lua helper when the strike minigame
///    lands a copper/rock-salt/ore drop (actor_id = player character
///    id, item_package = `PKG_NORMAL = 0`).
///  * Future `onReward` quest-finish hooks once those land.
///
/// Persistence is direct-DB via [`Database::add_harvest_item`] — the
/// in-memory `ItemPackage` on `Player` is not yet accessible from the
/// registry (`Player` is not in `ActorRegistry`; the registry stores
/// only the `Character` sub-struct). The player picks up the new
/// stack on the next inventory resync / zone-in, which matches
/// retail 1.x behaviour where the `textInputWidget` remains open and
/// the bag only refreshes on the next `/_init` bundle.
///
/// Silently no-ops for:
///  * non-NORMAL packages (currency / key items go through their own
///    paths — `AddGil` and a future AddKeyItem),
///  * zero or negative quantity (`player:AddItem(..., 0)` is a legal
///    Lua no-op that shouldn't insert a zero-quantity row),
///  * item id 0.
pub async fn apply_add_item(
    actor_id: u32,
    item_package: u16,
    item_id: u32,
    quantity: i32,
    registry: &ActorRegistry,
    world: Option<&WorldManager>,
    db: &Database,
) {
    apply_add_item_quality(
        actor_id,
        item_package,
        item_id,
        quantity,
        1,
        registry,
        world,
        db,
    )
    .await;
}

/// [`apply_add_item`] with an item quality: 1 normal, 2-4 high quality
/// +1 to +3. Quality only applies to the NORMAL bag; the other bags
/// ignore it.
#[allow(clippy::too_many_arguments)]
pub async fn apply_add_item_quality(
    actor_id: u32,
    item_package: u16,
    item_id: u32,
    quantity: i32,
    quality: u8,
    registry: &ActorRegistry,
    world: Option<&WorldManager>,
    db: &Database,
) {
    if quantity <= 0 || item_id == 0 {
        return;
    }
    // Shards, crystals and clusters always go to the currency bag, from
    // any caller: a GM `!giveitem`, a synthesis result (Alchemist makes
    // them), a reward. Synthesis takes its crystals from that bag.
    // Other currency-bag stacks (guild marks, seals) are added there
    // too; only gil goes through `apply_add_gil` below.
    let crystal = crate::inventory::is_crystal(item_id)
        && (item_package == crate::inventory::PKG_NORMAL
            || item_package == crate::inventory::PKG_CURRENCY_CRYSTALS);
    let currency_stack =
        item_package == crate::inventory::PKG_CURRENCY_CRYSTALS && item_id != crate::drops::GIL;
    if crystal || currency_stack {
        match db.add_currency_item(actor_id, item_id, quantity).await {
            Ok(total) => {
                tracing::info!(
                    actor = actor_id,
                    item = item_id,
                    delta = quantity,
                    total,
                    package = crate::inventory::PKG_CURRENCY_CRYSTALS,
                    "AddItem applied",
                );
                if let Some(world) = world {
                    send_inventory_package_update(
                        actor_id,
                        crate::inventory::PKG_CURRENCY_CRYSTALS,
                        crate::inventory::CAP_CURRENCY,
                        Some(item_id),
                        registry,
                        world,
                        db,
                    )
                    .await;
                }
            }
            Err(e) => {
                tracing::warn!(
                    actor = actor_id,
                    item = item_id,
                    delta = quantity,
                    err = %e,
                    "AddItem: currency-bag DB persist failed",
                );
            }
        }
        return;
    }
    // Gil in the currency bag goes through add_gil so the 1_000_001 gil
    // row stays the single-stack well-known layout: Lua scripts call
    // `GetItemPackage(99):AddItem(1000001, 10)`.
    if item_package == crate::inventory::PKG_CURRENCY_CRYSTALS {
        apply_add_gil(actor_id, quantity, registry, world, db).await;
        return;
    }
    // Key items live in their own KEYITEMS bag (package 100). They are
    // unique / non-stacking, so the grant is idempotent: `add_key_item`
    // inserts at most one row and reports whether it was newly added.
    // Soul crystals are key items too.
    if item_package == crate::inventory::PKG_KEYITEMS {
        let capacity = crate::inventory::default_capacity(item_package);
        match db.add_unique_item(actor_id, item_id, item_package).await {
            Ok(true) => {
                tracing::info!(actor = actor_id, item = item_id, "AddKeyItem applied",);
                // Live no-wipe refresh of the KEYITEMS bag, same shape as
                // the NORMAL path. `world: None` keeps DB-only behaviour
                // for callers without a live zone (tests, batch seeders).
                if let Some(world) = world {
                    send_inventory_package_update(
                        actor_id,
                        item_package,
                        capacity,
                        Some(item_id),
                        registry,
                        world,
                        db,
                    )
                    .await;
                }
            }
            Ok(false) => {
                tracing::debug!(
                    actor = actor_id,
                    item = item_id,
                    "AddKeyItem: key item already owned — no-op",
                );
            }
            Err(e) => {
                tracing::warn!(
                    actor = actor_id,
                    item = item_id,
                    err = %e,
                    "AddKeyItem: DB persist failed",
                );
            }
        }
        return;
    }
    // Everything else (bazaar / trade / loot / meld) still lands in
    // NORMAL for the first cut; those bags get their own paths as they're
    // wired up. Key items are now handled above.
    if item_package != crate::inventory::PKG_NORMAL {
        tracing::debug!(
            actor = actor_id,
            package = item_package,
            item = item_id,
            qty = quantity,
            "AddItem: non-NORMAL packages not yet implemented — logging only",
        );
        return;
    }
    match db
        .add_harvest_item(actor_id, item_id, quantity, quality.clamp(1, 4))
        .await
    {
        Ok(total) => {
            tracing::info!(
                actor = actor_id,
                item = item_id,
                delta = quantity,
                total,
                "AddItem applied",
            );
            // Live no-wipe refresh: push the freshly-changed NORMAL rows to
            // the owning client mid-session so the bag renders the new
            // stack without a re-zone (mirrors `apply_add_gil` →
            // `send_gil_update`). `world: None` keeps the DB-only behaviour
            // for callers without a live zone (tests, batch seeders).
            // NOTE: mid-session-added items still vanish on the NEXT
            // zone-in because `send_zone_in_bundle` re-sends empty NORMAL
            // brackets — a documented limitation gated behind the separate
            // bulk bag-load Wine RCA, not a regression here.
            if let Some(world) = world {
                send_inventory_package_update(
                    actor_id,
                    crate::inventory::PKG_NORMAL,
                    crate::inventory::CAP_NORMAL,
                    Some(item_id),
                    registry,
                    world,
                    db,
                )
                .await;
            }
        }
        Err(e) => {
            tracing::warn!(
                actor = actor_id,
                item = item_id,
                delta = quantity,
                err = %e,
                "AddItem: DB persist failed",
            );
        }
    }
}

/// Garlemald-Server #28 — runtime drain of `player:GetEquipment():Set(
/// slots, srcPositions, srcPackage)`. For each paired
/// `(gear_slot, src_position)`, equip the item currently sitting in the
/// player's bag at `(src_package, src_position)` into gear slot
/// `gear_slot`.
///
/// Flow per index:
///  1. Resolve the bag item's `serverItemId` + catalog id via
///     [`Database::resolve_bag_slot_item_id`]; skip empty bag slots.
///  2. Skip the gear slot if it's ALREADY equipped
///     ([`Database::is_gear_slot_equipped`]) — this is the idempotence
///     guarantee that lets `player.lua::equipClassItems` run on EVERY
///     login (FIX C) to backfill broken / seed characters without ever
///     clobbering a normal player's chosen gear.
///  3. Equip through the EXISTING `InventoryEvent::DbEquip` path
///     ([`dispatch_inventory_event`]) — it writes
///     `characters_inventory_equipment` via `db.equip_item(...)` and runs
///     `apply_recalc_stats(...)`, so STR/VIT/HP/MP/weapon-damage all
///     refresh exactly like a manual equip.
///
/// After all slots are processed, re-send the 0x014E
/// SetInitialEquipment packet (built from the now-updated DB) to the
/// player's own client so the equipment table the client gates Active
/// mode on is populated mid-session — without this the freshly-equipped
/// Gladiator still couldn't press F until a re-zone.
///
/// `lua` carries the [`Catalogs`] the `DbEquip` recalc needs; if it's
/// absent (battle-path callers without a LuaEngine) we fall back to a
/// direct `db.equip_item` + best-effort skip so the DB row still lands.
///
/// [`Catalogs`]: crate::lua::Catalogs
/// [`dispatch_inventory_event`]: crate::runtime::dispatcher::dispatch_inventory_event
#[allow(clippy::too_many_arguments)]
pub async fn apply_equip_from_package(
    player_id: u32,
    gear_slots: &[u16],
    src_positions: &[u16],
    src_package: u32,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    // The active class id keys the equipment table (undergarments use
    // class 0, handled inside `equip_item`). Read it once up front.
    let class_id = resolve_player_class_id(registry, player_id).await;
    let mut equipped_any = false;
    // Pair the two index tables positionally; a length mismatch simply
    // drops the trailing unpaired entries (zip semantics).
    for (&gear_slot, &src_position) in gear_slots.iter().zip(src_positions.iter()) {
        // (1) Resolve the bag item at (src_package, src_position).
        let resolved = match db
            .resolve_bag_slot_item_id(player_id, src_package as u16, src_position)
            .await
        {
            Ok(Some(pair)) => pair,
            Ok(None) => {
                tracing::debug!(
                    player = format!("0x{player_id:08X}"),
                    gear_slot,
                    src_position,
                    src_package,
                    "EquipFromPackage: bag slot empty — skipping",
                );
                continue;
            }
            Err(e) => {
                tracing::warn!(
                    player = format!("0x{player_id:08X}"),
                    gear_slot,
                    src_position,
                    err = %e,
                    "EquipFromPackage: bag-slot resolve failed",
                );
                continue;
            }
        };
        let (server_item_id, catalog_id) = resolved;
        // The Lua tables name bag positions, which only hold the class's
        // starter kit on a fresh character; skip anything else that doesn't
        // go in this gear slot (chausses on the head, gloves as a body, bait
        // on the belt) and anything that isn't gear at all (a fish, ore).
        // (Point 0 is food and medicine: their rows carry effects, not a slot.)
        let point = db.item_equip_point(catalog_id).await;
        if matches!(point, Ok(None) | Ok(Some(0))) {
            tracing::debug!(
                player = format!("0x{player_id:08X}"),
                gear_slot,
                src_position,
                item = catalog_id,
                "EquipFromPackage: not gear — skipping",
            );
            continue;
        }
        if let Ok(Some(point)) = point
            && crate::actor::player::gear_slot_fits(point, gear_slot) == Some(false)
        {
            tracing::debug!(
                player = format!("0x{player_id:08X}"),
                gear_slot,
                src_position,
                item = catalog_id,
                point,
                "EquipFromPackage: item doesn't go in that gear slot — skipping",
            );
            continue;
        }
        // (2) Idempotence — only fill EMPTY gear slots.
        match db
            .is_gear_slot_equipped(player_id, class_id, gear_slot)
            .await
        {
            Ok(true) => {
                tracing::debug!(
                    player = format!("0x{player_id:08X}"),
                    gear_slot,
                    "EquipFromPackage: gear slot already filled — skipping (idempotent)",
                );
                continue;
            }
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(
                    player = format!("0x{player_id:08X}"),
                    gear_slot,
                    err = %e,
                    "EquipFromPackage: occupancy check failed — skipping for safety",
                );
                continue;
            }
        }
        // An empty slot can be empty because worn gear covers it (a cowl
        // locks the head, the Reindeer Suit hands/legs/feet): leave it so.
        if slot_covered_by_worn_gear(db, player_id, class_id as u8, gear_slot).await {
            tracing::debug!(
                player = format!("0x{player_id:08X}"),
                gear_slot,
                "EquipFromPackage: worn gear covers this slot — skipping",
            );
            continue;
        }
        // (3) Equip via the existing DbEquip path (DB write + recalc).
        if let Some(lua) = lua {
            let event = crate::inventory::InventoryEvent::DbEquip {
                owner_actor_id: player_id,
                equip_slot: gear_slot,
                unique_item_id: server_item_id,
            };
            crate::runtime::dispatcher::dispatch_inventory_event(
                &event,
                registry,
                world,
                db,
                lua.catalogs(),
            )
            .await;
            equipped_any = true;
        } else {
            // No LuaEngine in scope — write the equip row directly so the
            // gear at least persists; stat recalc is best-effort skipped
            // (callers without a LuaEngine don't drive Active mode).
            let is_undergarment = gear_slot == crate::actor::player::SLOT_UNDERSHIRT
                || gear_slot == crate::actor::player::SLOT_UNDERGARMENT;
            if let Err(e) = db
                .equip_item(
                    player_id,
                    class_id as u8,
                    gear_slot,
                    server_item_id,
                    is_undergarment,
                )
                .await
            {
                tracing::warn!(
                    player = format!("0x{player_id:08X}"),
                    gear_slot,
                    err = %e,
                    "EquipFromPackage: direct equip_item failed",
                );
            } else {
                equipped_any = true;
            }
        }
    }

    // Re-send the 0x014E SetInitialEquipment packet from the now-updated
    // DB so the client's equipment table reflects the new gear without a
    // re-zone — this is what unblocks Active mode for the tutorial.
    if equipped_any {
        resend_initial_equipment(player_id, class_id, registry, db, world).await;
    }
}

/// Whether the body or legs item `player_id` wears for `class_id` locks
/// `gear_slot` (`gear_locked_slots`: a cowl locks the head, the Reindeer
/// Suit hands/legs/feet, flanchards the feet).
async fn slot_covered_by_worn_gear(
    db: &Database,
    player_id: u32,
    class_id: u8,
    gear_slot: u16,
) -> bool {
    use crate::actor::player::{SLOT_BODY, SLOT_LEGS, gear_locked_slots};
    for worn_slot in [SLOT_BODY, SLOT_LEGS] {
        if worn_slot == gear_slot {
            continue;
        }
        let Ok(Some((_, worn, _))) = db.equipped_item(player_id, class_id, worn_slot).await else {
            continue;
        };
        if let Ok(Some(point)) = db.item_equip_point(worn).await
            && gear_locked_slots(point).contains(&gear_slot)
        {
            return true;
        }
    }
    false
}

/// Garlemald-Server #28 — resolve the player's active class id (current
/// job if set, else the class slot). Mirrors the dispatcher's private
/// `resolve_current_class_id` but returns `u16` to match the equipment
/// table's `classId` column type used by `is_gear_slot_equipped` /
/// `get_equipment`.
async fn resolve_player_class_id(registry: &ActorRegistry, player_id: u32) -> u16 {
    let Some(handle) = registry.get(player_id).await else {
        return 0;
    };
    let c = handle.character.read().await;
    if c.chara.current_job != 0 {
        c.chara.current_job as u16
    } else {
        c.chara.class.max(0) as u16
    }
}

/// Garlemald-Server #28 — re-send the 0x014E SetInitialEquipment packet
/// to the player's own client, wrapped in the inventory begin/set/end
/// brackets the zone-in bundle uses. Built from
/// [`Database::load_equipped_catalog_ids`] so the `(equip_slot,
/// catalog_id)` pairs match what FIX B sends at zone-in. No-ops cleanly
/// when the player isn't in the registry or has no live session.
async fn resend_initial_equipment(
    player_id: u32,
    class_id: u16,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let session_id = handle.session_id;
    if session_id == 0 {
        return;
    }
    let Some(client) = world.client(session_id).await else {
        return;
    };
    let pairs = load_initial_equipment_pairs(db, player_id, class_id as u8).await;
    let mut subs = vec![
        crate::packets::send::actor_inventory::build_inventory_begin_change(player_id, false),
        crate::packets::send::actor_inventory::build_inventory_set_begin(player_id, 35, 0x00FE),
    ];
    subs.extend(
        crate::packets::send::actor_inventory::build_set_initial_equipment(player_id, &pairs),
    );
    subs.push(crate::packets::send::actor_inventory::build_inventory_set_end(player_id));
    subs.push(crate::packets::send::actor_inventory::build_inventory_end_change(player_id));
    for mut sub in subs {
        sub.set_target_id(session_id);
        client.send_bytes(sub.to_bytes()).await;
    }
    tracing::debug!(
        player = format!("0x{player_id:08X}"),
        slots = pairs.len(),
        "EquipFromPackage: re-sent SetInitialEquipment",
    );
}

/// The player's equipped gear as `(equip_slot, link)` pairs for
/// `build_set_initial_equipment` (0x014E, the same body as
/// LinkedItemListX08). `link` is the bag position the gear slot points
/// at: bag slot in the low 16 bits, item package in the high 16 (Meteor
/// `SetInitialEquipmentPacket.SetItem(slot, itemSlot)`). Sending catalog
/// ids here linked every gear slot to a bag position that doesn't exist.
/// Shared by the mid-session re-send (above) and the zone-in bundle.
pub async fn load_initial_equipment_pairs(
    db: &Database,
    player_id: u32,
    class_id: u8,
) -> Vec<(u16, u32)> {
    db.equipment_links(player_id, class_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|(equip_slot, slot, package)| (equip_slot, slot as u32 | (package as u32) << 16))
        .collect()
}

/// Tier 3 #13 — advance any fieldcraft leves the player currently
/// has accepted whose band-0 objective matches `item_catalog_id`.
/// Returns the list of leve ids that transitioned to completed on
/// this call (used by callers that want to emit a "leve complete"
/// GameMessage without a before/after diff).
///
/// Short-circuits when:
///  * no [`RegionalLeveResolver`] is installed (fresh DB, boot
///    race) — catalogs hand out `None` and we early-return;
///  * the resolver reports zero leves targeting this item — no
///    matching active leve can possibly exist;
///  * the player isn't in [`ActorRegistry`] — mirrors every other
///    apply helper.
///
/// Progress persists through [`Database::save_quest`] exactly like
/// any other quest mutation — the dirty-bit on [`Quest`] flips
/// inside [`RegionalLeveView::advance_progress`] so existing
/// machinery picks it up.
///
/// [`RegionalLeveResolver`]: crate::leve::RegionalLeveResolver
/// [`RegionalLeveView::advance_progress`]: crate::leve::RegionalLeveView::advance_progress
pub async fn advance_fieldcraft_leves(
    player_id: u32,
    item_catalog_id: u32,
    delta: u16,
    registry: &ActorRegistry,
    db: &Database,
    lua: Option<&Arc<LuaEngine>>,
) -> Vec<u32> {
    if delta == 0 {
        return Vec::new();
    }
    let Some(lua) = lua else {
        return Vec::new();
    };
    let Some(resolver) = lua.catalogs().regional_leve_resolver() else {
        return Vec::new();
    };
    let leve_ids = resolver.fieldcraft_leves_for_item(item_catalog_id);
    if leve_ids.is_empty() {
        return Vec::new();
    }
    advance_regional_leves(player_id, leve_ids, delta, &resolver, registry, db).await
}

/// Tier 3 #13 — battlecraft counterpart. Advance any accepted
/// battlecraft leves whose band-0 objective matches
/// `actor_class_id`. Invoked from [`fire_on_kill_bnpc`] after the
/// kill is resolved.
///
/// [`fire_on_kill_bnpc`]: crate::runtime::quest_hook::fire_on_kill_bnpc
pub async fn advance_battlecraft_leves(
    player_id: u32,
    actor_class_id: u32,
    registry: &ActorRegistry,
    db: &Database,
    lua: Option<&Arc<LuaEngine>>,
) -> Vec<u32> {
    let Some(lua) = lua else {
        return Vec::new();
    };
    let Some(resolver) = lua.catalogs().regional_leve_resolver() else {
        return Vec::new();
    };
    let leve_ids = resolver.battlecraft_leves_for_class(actor_class_id);
    if leve_ids.is_empty() {
        return Vec::new();
    }
    advance_regional_leves(player_id, leve_ids, 1, &resolver, registry, db).await
}

/// Shared fieldcraft/battlecraft inner loop. Walks the candidate
/// leve ids, finds each one's quest slot, advances the view, and
/// persists any dirty slots. Keeps the fan-out shape in one place
/// so the fieldcraft and battlecraft entry points stay narrow.
async fn advance_regional_leves(
    player_id: u32,
    leve_ids: &[u32],
    delta: u16,
    resolver: &crate::leve::RegionalLeveResolver,
    registry: &ActorRegistry,
    db: &Database,
) -> Vec<u32> {
    let Some(handle) = registry.get(player_id).await else {
        return Vec::new();
    };
    let mut completed = Vec::new();
    // Collect dirty-slot save work under the write lock, then drop
    // the lock before awaiting the DB so a slow disk write doesn't
    // hold the player's character lock.
    let pending_saves: Vec<(i32, u32, u32, u32, [u16; 4], u32)> = {
        let mut c = handle.character.write().await;
        let mut saves = Vec::new();
        for &leve_id in leve_ids {
            let Some(data) = resolver.by_id(leve_id) else {
                continue;
            };
            let Some(slot) = c.quest_journal.slot_of(leve_id) else {
                continue;
            };
            let Some(quest) = c.quest_journal.slots[slot].as_mut() else {
                continue;
            };
            let just_completed = {
                let mut view = crate::leve::RegionalLeveView::new(quest, data);
                view.advance_progress(delta)
            };
            if just_completed {
                completed.push(leve_id);
            }
            if quest.is_dirty() {
                let sequence = quest.get_sequence();
                let flags = quest.get_flags();
                let counters = [
                    quest.get_counter(0),
                    quest.get_counter(1),
                    quest.get_counter(2),
                    quest.get_counter(3),
                ];
                let actor_id = quest.actor_id;
                quest.clear_dirty();
                saves.push((slot as i32, actor_id, sequence, flags, counters, leve_id));
            }
        }
        saves
    };
    for (slot, actor_id, sequence, flags, [c1, c2, c3, c4], leve_id) in pending_saves {
        if let Err(e) = db
            .save_quest(player_id, slot, actor_id, sequence, flags, c1, c2, c3, c4)
            .await
        {
            tracing::warn!(
                player = player_id,
                leve = leve_id,
                err = %e,
                "regional leve progress: save_quest failed",
            );
        }
    }
    completed
}

/// Tier 4 #14 C — grant a stack to a retainer's personal
/// inventory. Parallel to [`apply_add_item`] (the player-scoped
/// variant) but routes to
/// [`Database::add_retainer_inventory_item`] so the write lands in
/// `characters_retainer_inventory` rather than
/// `characters_inventory`.
///
/// Silently no-ops for:
///  * non-NORMAL packages — retainer bazaar adds go through the
///    dedicated `AddRetainerBazaarItem` command + `add_retainer_bazaar_item`
///    DB helper, not this path.
///  * zero or negative quantity — mirrors the player-side behaviour.
///  * item id 0.
pub async fn apply_add_item_to_retainer(
    retainer_id: u32,
    item_package: u16,
    item_id: u32,
    quantity: i32,
    db: &Database,
) {
    if quantity <= 0 || item_id == 0 {
        return;
    }
    // Non-NORMAL packages on a retainer are unexpected today; the
    // only script path that reaches here is
    // `retainer:GetItemPackage(0):AddItem(...)` which always uses
    // INVENTORY_NORMAL = 0. Log + bail so a future Lua typo surfaces
    // visibly.
    if item_package != crate::inventory::PKG_NORMAL {
        tracing::debug!(
            retainer = retainer_id,
            package = item_package,
            item = item_id,
            qty = quantity,
            "AddItemToRetainer: non-NORMAL packages not implemented — logging only",
        );
        return;
    }
    match db
        .add_retainer_inventory_item(retainer_id, item_id, quantity, 1, item_package)
        .await
    {
        Ok(total) => {
            tracing::info!(
                retainer = retainer_id,
                item = item_id,
                delta = quantity,
                total,
                "AddItemToRetainer applied",
            );
        }
        Err(e) => {
            tracing::warn!(
                retainer = retainer_id,
                item = item_id,
                delta = quantity,
                err = %e,
                "AddItemToRetainer: DB persist failed",
            );
        }
    }
}

/// Tier 1 #2 C — Lua-driven status-effect application. Parallels
/// the internal `add_status_effect` path the Rust dispatcher uses
/// during combat resolution, but gated behind a dedicated
/// [`LuaCommand::TryStatus`] variant so Lua scripts can apply
/// buffs / debuffs / DoTs without going through the full
/// battle-event pipeline.
///
/// Behaviour matches Meteor's `action.TryStatus(action, target,
/// status, tier?, magnitude?, duration?)` shape: build a fresh
/// [`StatusEffect`] on the target, insert into its
/// [`StatusEffectContainer`] (which honours the existing overwrite
/// rules + 20-effect cap), and drain the resulting
/// [`StatusOutbox`] through the shared
/// [`crate::runtime::dispatcher::dispatch_status_event`] so the
/// gain packet + `onGain` Lua hook fire just as they would for a
/// Rust-internal apply.
///
/// Returns `true` when the effect landed (fresh or successful
/// overwrite), `false` on any no-op path (missing target, full
/// table, overwrite-rejected). Short-circuits silently when `lua`
/// is `None` (test harness without a Catalogs clone) since the
/// dispatcher requires a real `Arc<Catalogs>`.
///
/// [`StatusEffect`]: crate::status::StatusEffect
/// [`StatusEffectContainer`]: crate::status::StatusEffectContainer
/// [`StatusOutbox`]: crate::status::StatusOutbox
#[allow(clippy::too_many_arguments)]
pub async fn apply_try_status(
    source_actor_id: u32,
    target_actor_id: u32,
    status_id: u32,
    duration_s: u32,
    magnitude: f64,
    tick_ms: u32,
    tier: u8,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) -> bool {
    // Status effects use ms-precision for tick accounting. Convert
    // the seconds-precision `unix_timestamp()` helper into ms; this
    // drifts by at most 999 ms vs a true ms clock, which is well
    // below the finest granularity any ticking effect uses
    // (typically 3 s).
    let now_ms = (common::utils::unix_timestamp() as u64).saturating_mul(1000);
    let mut effect = crate::status::StatusEffect::new(
        target_actor_id,
        status_id,
        magnitude,
        tick_ms,
        duration_s,
        tier,
        now_ms,
    );
    if let Some(m) = lua.and_then(|l| l.catalogs().status_effects.read().ok()) {
        effect.apply_catalog(&m);
    }
    install_status_effect(
        source_actor_id,
        target_actor_id,
        effect,
        crate::status::DEFAULT_GAIN_TEXT_ID,
        registry,
        db,
        world,
        lua,
    )
    .await
}

/// Insert a built [`crate::status::StatusEffect`] on the target and drain
/// the resulting status events (gain text, icon slot, DB save, recalc)
/// through the shared dispatcher. Shared by `TryStatus` (Lua, items) and
/// the battle-command status riders in `dispatcher::resolve_action`.
/// Returns `true` when the effect landed.
#[allow(clippy::too_many_arguments)]
pub async fn install_status_effect(
    source_actor_id: u32,
    target_actor_id: u32,
    effect: crate::status::StatusEffect,
    gain_text_id: u16,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) -> bool {
    let status_id = effect.id;
    let duration_s = effect.duration;
    let magnitude = effect.magnitude;
    let Some(target) = registry.get(target_actor_id).await else {
        tracing::debug!(
            target = target_actor_id,
            status = status_id,
            "TryStatus: target not in registry",
        );
        return false;
    };
    let now_ms = (common::utils::unix_timestamp() as u64).saturating_mul(1000);
    let mut outbox = crate::status::StatusOutbox::new();
    let landed = {
        let mut c = target.character.write().await;
        c.status_effects.add_status_effect(
            effect,
            source_actor_id,
            now_ms,
            gain_text_id,
            &mut outbox,
        )
    };
    if !landed {
        tracing::debug!(
            source = source_actor_id,
            target = target_actor_id,
            status = status_id,
            "TryStatus: effect did not land (overwrite-rejected or table full)",
        );
        return false;
    }
    // Drain the outbox through the status dispatcher so packets /
    // DB save / on-gain Lua hooks fire. Dispatcher needs a
    // Catalogs Arc — reuse the LuaEngine's when available; fall
    // back to a fresh empty Catalogs for the test-harness case.
    let catalogs = lua
        .map(|e| e.catalogs().clone())
        .unwrap_or_else(|| std::sync::Arc::new(crate::lua::Catalogs::new()));
    for event in outbox.drain() {
        crate::runtime::dispatcher::dispatch_status_event(&event, registry, world, db, &catalogs)
            .await;
    }
    tracing::info!(
        source = source_actor_id,
        target = target_actor_id,
        status = status_id,
        duration_s,
        magnitude,
        "TryStatus applied",
    );
    true
}

/// Tier 4 #14 D — bazaar purchase drain helper. Thin wrapper over
/// [`Database::purchase_retainer_bazaar_item`] that logs the
/// outcome at the right level: `info` on success, `debug` for the
/// "legitimate rejection" paths (`InsufficientGil`, `ListingGone`,
/// `CannotBuyFromSelf`, `NoOwner`), `warn` only on actual DB
/// errors. Callers rarely need the outcome enum beyond logging;
/// the test harness can still reach the DB method directly when
/// it does.
pub async fn apply_purchase_retainer_bazaar_item(
    buyer_id: u32,
    retainer_id: u32,
    server_item_id: u64,
    db: &Database,
) -> Option<crate::database::PurchaseOutcome> {
    match db
        .purchase_retainer_bazaar_item(buyer_id, retainer_id, server_item_id)
        .await
    {
        Ok(outcome) => {
            tracing::info!(
                buyer = buyer_id,
                retainer = retainer_id,
                server_item = server_item_id,
                outcome = ?outcome,
                "PurchaseRetainerBazaarItem outcome",
            );
            Some(outcome)
        }
        Err(e) => {
            tracing::warn!(
                buyer = buyer_id,
                retainer = retainer_id,
                server_item = server_item_id,
                err = %e,
                "PurchaseRetainerBazaarItem: DB error",
            );
            None
        }
    }
}

/// Tier 3 #13 accept-side binding. The levemete counterpart to
/// [`apply_regional_leve_hand_in`]: installs the leve in the
/// player's journal with [`crate::leve::ACCEPTED_FLAG_BIT`] set and
/// the chosen difficulty band stamped on `counter2` so the
/// fieldcraft / battlecraft progress hooks tick correctly against
/// the band's objective quantity.
///
/// Returns `true` when a fresh journal entry was created, `false`
/// on any no-op path: missing catalog, missing player, missing
/// leve data row, journal full, already-accepted. The idempotent
/// already-in-journal path silently succeeds — retail levemetes
/// just re-render the "you already have this leve" dialog line.
pub async fn apply_accept_regional_leve(
    player_id: u32,
    leve_id: u32,
    difficulty: u8,
    registry: &ActorRegistry,
    db: &Database,
    lua: Option<&Arc<LuaEngine>>,
) -> bool {
    let Some(lua) = lua else {
        return false;
    };
    let Some(resolver) = lua.catalogs().regional_leve_resolver() else {
        return false;
    };
    if resolver.by_id(leve_id).is_none() {
        tracing::debug!(
            player = player_id,
            leve = leve_id,
            "AcceptRegionalLeve: leve id not in catalog",
        );
        return false;
    }
    let Some(handle) = registry.get(player_id).await else {
        return false;
    };
    // Clamp to the valid band range up front — mirrors
    // `RegionalLeveData::clamp_difficulty`. Saturating is cheaper
    // than failing since retail scripts sometimes pass the 1-indexed
    // UI band; we normalise to the 0-indexed storage band.
    let band = difficulty.min(3);

    let save_tuple = {
        let mut c = handle.character.write().await;
        if c.quest_journal.has(leve_id) {
            tracing::debug!(
                player = player_id,
                leve = leve_id,
                "AcceptRegionalLeve: already in journal (idempotent no-op)",
            );
            return false;
        }
        let actor_id = crate::actor::quest::quest_actor_id(leve_id);
        // Regional leves don't have `gamedata_quests` catalog rows
        // (they're a separate data model), so there's no
        // script-name lookup. Use a formulaic name so the DB row
        // is distinguishable in audits — same convention my test
        // fixtures used.
        let name = format!("leve{leve_id}");
        let mut quest = crate::actor::quest::Quest::new(actor_id, name);
        quest.set_flag(crate::leve::ACCEPTED_FLAG_BIT);
        quest.set_counter(1, band as u16);
        quest.clear_dirty();
        let Some(slot) = c.quest_journal.add(quest) else {
            tracing::warn!(
                player = player_id,
                leve = leve_id,
                "AcceptRegionalLeve: journal full",
            );
            return false;
        };
        let flags = 1u32 << crate::leve::ACCEPTED_FLAG_BIT;
        (slot as i32, actor_id, flags)
    };
    let (slot, actor_id, flags) = save_tuple;
    // save_quest params (per database.rs:2118): counter1 / counter2 /
    // counter3 = the DB column names. RegionalLeveView's
    // `set_counter(1, band)` writes the *in-memory* idx-1 counter,
    // which persists to the `counter2` DB column. So: counter1 = 0
    // (progress starts fresh), counter2 = band (difficulty),
    // counter3 = 0 (reserved).
    if let Err(e) = db
        .save_quest(player_id, slot, actor_id, 0, flags, 0, band as u16, 0, 0)
        .await
    {
        tracing::warn!(
            player = player_id,
            leve = leve_id,
            err = %e,
            "AcceptRegionalLeve: DB persist failed",
        );
    }
    tracing::info!(
        player = player_id,
        leve = leve_id,
        slot,
        band,
        "AcceptRegionalLeve applied",
    );
    true
}

/// Outcome of a [`apply_regional_leve_hand_in`] call. Carried back
/// so callers (and tests) can assert exactly which side effects
/// fired without re-reading the DB for each assertion.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LeveHandInOutcome {
    /// `true` when the leve was in the journal + marked completed
    /// and the reward pipeline ran. `false` on any no-op path
    /// (leve not in journal, not completed, catalog row missing,
    /// etc.).
    pub applied: bool,
    pub gil_granted: i32,
    /// `(item_catalog_id, quantity)` when a reward item was
    /// granted. `None` when the band's `reward_item_id == 0` or
    /// the grant path was skipped.
    pub item_granted: Option<(u32, i32)>,
    /// `(gc, seals)` granted for an enlisted battlecraft hand-in.
    /// `None` for fieldcraft, unenlisted battlecraft, or any
    /// no-op path.
    pub seals_granted: Option<(u8, i32)>,
}

/// Tier 3 #13 reward payout + Tier 4 #16 C seal accrual.
/// Drain-side helper for the levemete hand-in flow. Semantics:
///
///  * the leve must be present in the player's journal AND have
///    `COMPLETED_FLAG_BIT` set (i.e. a prior `advance_progress`
///    call must already have saturated the objective) — otherwise
///    no rewards fire and the journal is left untouched;
///  * reward_gil for the active band is granted via
///    [`Database::add_gil`];
///  * if `reward_item_id[band] != 0`, that quantity of the item
///    lands in `characters_inventory` via
///    [`Database::add_harvest_item`];
///  * for battlecraft leves, if the player is enlisted (`gc_current
///    != 0`), Storm / Serpent / Flame seals are granted to their
///    current GC via [`Database::add_seals`] at a rate of
///    `reward_gil / 2` (placeholder — retail had dedicated per-leve
///    seal-reward columns mozk-tabetai doesn't publish). Fieldcraft
///    never grants seals.
///  * on success the leve is removed from the journal (in-memory +
///    DB) so the slot frees up for another levemete pickup.
///
/// Intended call sites: the future levemete-hand-in RPC
/// (`handInLeve` / `completeLeve` `callClientFunction`) and the
/// `LC::HandInRegionalLeve` runtime drain.
///
/// Short-circuits silently when the `RegionalLeveResolver` isn't
/// installed — catalogs hand out `None` and the no-op outcome lets
/// the caller distinguish "catalog missing" from "reward paid".
pub async fn apply_regional_leve_hand_in(
    player_id: u32,
    leve_id: u32,
    registry: &ActorRegistry,
    world: Option<&WorldManager>,
    db: &Database,
    lua: Option<&Arc<LuaEngine>>,
) -> LeveHandInOutcome {
    let mut outcome = LeveHandInOutcome::default();
    let Some(lua) = lua else {
        return outcome;
    };
    let Some(resolver) = lua.catalogs().regional_leve_resolver() else {
        return outcome;
    };
    let Some(data) = resolver.by_id(leve_id).cloned() else {
        return outcome;
    };
    let Some(handle) = registry.get(player_id).await else {
        return outcome;
    };

    // Snapshot everything we need + clear the journal slot, under
    // one write lock. If the leve isn't completed we bail without
    // touching the journal.
    let (band, gc_current, was_removed) = {
        let mut c = handle.character.write().await;
        let (is_completed, band) = {
            let Some(quest) = c.quest_journal.get(leve_id) else {
                return outcome;
            };
            // Read the same counter/flag positions
            // `RegionalLeveView` does, without constructing a
            // mutable view (we don't mutate through it here).
            let completed = quest.get_flag(crate::leve::COMPLETED_FLAG_BIT);
            let difficulty = quest.get_counter(1).min(3) as usize;
            (completed, difficulty)
        };
        if !is_completed {
            return outcome;
        }
        let gc = c.chara.gc_current;
        let removed = c.quest_journal.remove(leve_id).is_some();
        (band, gc, removed)
    };
    if !was_removed {
        return outcome;
    }

    // DB side: drop the scenario row so a fresh accept of the same
    // leve id starts from zero progress + flags.
    if let Err(e) = db.remove_quest(player_id, leve_id).await {
        tracing::warn!(
            player = player_id,
            leve = leve_id,
            err = %e,
            "LeveHandIn: DB scenario clear failed (journal was already updated in-memory)",
        );
    }

    // Rewards. Apply in the order retail's `handInLeve` ticks them
    // so the client's message log reads gil → item → seals.
    let gil = data.reward_gil.get(band).copied().unwrap_or(0);
    // the host's [economy] gil_drop_percent (retail 100)
    let gil = crate::gameplay::current()
        .gil_reward(i64::from(gil))
        .clamp(0, i64::from(i32::MAX)) as i32;
    if gil > 0 {
        apply_add_gil(player_id, gil, registry, world, db).await;
        outcome.gil_granted = gil;
    }
    let item_id = data.reward_item_id.get(band).copied().unwrap_or(0);
    let item_qty = data.reward_quantity.get(band).copied().unwrap_or(0);
    // A Unique reward item they already hold is skipped (40279); the rest
    // of the reward still goes (#941, our choice: a leve never sticks).
    if item_id > 0
        && item_qty > 0
        && crate::runtime::unique_items::skip_for(db, player_id, item_id as u32, registry, world)
            .await
    {
        tracing::info!(
            player = player_id,
            leve = leve_id,
            item = item_id,
            "LeveHandIn: Unique reward already held; skipped",
        );
    } else if item_id > 0 && item_qty > 0 {
        if let Err(e) = db
            .add_harvest_item(player_id, item_id as u32, item_qty, 1)
            .await
        {
            tracing::warn!(
                player = player_id,
                leve = leve_id,
                item = item_id,
                err = %e,
                "LeveHandIn: reward-item grant failed",
            );
        } else {
            outcome.item_granted = Some((item_id as u32, item_qty));
        }
    }
    // Seal accrual — battlecraft + enlisted only. Tier 4 #16 C.
    if data.leve_type == crate::leve::LeveType::Battlecraft
        && crate::actor::gc::is_valid_gc(gc_current)
    {
        let seals = gil / 2;
        if seals > 0 {
            match db.add_seals(player_id, gc_current, seals).await {
                Ok(_) => {
                    outcome.seals_granted = Some((gc_current, seals));
                }
                Err(e) => tracing::warn!(
                    player = player_id,
                    leve = leve_id,
                    gc = gc_current,
                    err = %e,
                    "LeveHandIn: seal accrual failed",
                ),
            }
        }
    }
    outcome.applied = true;
    tracing::info!(
        player = player_id,
        leve = leve_id,
        band,
        gil = outcome.gil_granted,
        item = ?outcome.item_granted,
        seals = ?outcome.seals_granted,
        "LeveHandIn applied",
    );
    outcome
}

/// `player:AddGil(amount)` — persist the delta, then push the new
/// balance to the owning client so the currency UI updates without a
/// re-zone (Garlemald-Server #46: the man0l1 CUL/FSH gil rewards were
/// the first script-driven grants, and the DB-only applier left the
/// client's gil display stale until the next login).
///
/// `world: None` keeps the DB-only behaviour for callers without a live
/// zone (integration tests, the leve hand-in's test harness).
pub async fn apply_add_gil(
    actor_id: u32,
    amount: i32,
    registry: &ActorRegistry,
    world: Option<&WorldManager>,
    db: &Database,
) {
    if amount == 0 {
        return;
    }
    match db.add_gil(actor_id, amount).await {
        Ok(total) => {
            tracing::info!(actor = actor_id, delta = amount, total, "AddGil applied",);
            if let Some(handle) = registry.get(actor_id).await {
                handle.character.write().await.chara.gil = total;
            }
            if let Some(world) = world {
                send_gil_update(actor_id, amount, registry, world, db).await;
            }
        }
        Err(e) => {
            tracing::warn!(
                actor = actor_id,
                delta = amount,
                err = %e,
                "AddGil: DB persist failed",
            );
        }
    }
}

/// `player:EarnAchievement(id[, points])` drain. Persists to
/// `characters_achievements`, then — only on a first-time earn — pops the
/// earned toast and re-syncs the authoritative points total + latest-5
/// (read back from the DB) to the owning client via the achievement
/// dispatcher. `chara_id == actor_id` in this server's lobby flow
/// (processor.rs: "`chara_id` == session id"). Re-earns are silent.
pub async fn apply_earn_achievement(
    actor_id: u32,
    achievement_id: u32,
    points: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
) {
    let newly = match db.award_achievement(actor_id, achievement_id, points).await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(
                actor = actor_id,
                id = achievement_id,
                err = %e,
                "EarnAchievement: DB persist failed",
            );
            return;
        }
    };
    if !newly {
        // Already earned — no toast, no state re-sync (retail parity).
        return;
    }
    let points_total = db.get_achievement_points(actor_id).await.unwrap_or(0);
    let latest_ids = db
        .get_latest_achievements(actor_id)
        .await
        .unwrap_or([0u32; 5]);

    let mut ob = crate::achievement::AchievementOutbox::new();
    ob.push(crate::achievement::AchievementEvent::Earned {
        player_actor_id: actor_id,
        achievement_id,
    });
    ob.push(crate::achievement::AchievementEvent::SetPoints {
        player_actor_id: actor_id,
        points: points_total,
    });
    ob.push(crate::achievement::AchievementEvent::SetLatest {
        player_actor_id: actor_id,
        latest_ids,
    });
    for e in ob.drain() {
        crate::achievement::dispatch_achievement_event(&e, registry, world).await;
    }
    tracing::info!(
        actor = actor_id,
        id = achievement_id,
        points = points_total,
        "EarnAchievement applied",
    );
}

/// `player:SetTitle(titleId)` drain. Persists `characters.currentTitle`
/// (so it survives relog — login reads it back into `chara.current_title`),
/// mirrors it onto the live registry Character so a same-session zone-in
/// renders it, and broadcasts `SetPlayerTitle` (0x019D). `title_id == 0`
/// clears the title.
pub async fn apply_set_title(
    actor_id: u32,
    title_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
) {
    if let Err(e) = db.set_current_title(actor_id, title_id).await {
        tracing::warn!(
            actor = actor_id,
            title = title_id,
            err = %e,
            "SetTitle: DB persist failed",
        );
        return;
    }
    // Mirror onto the live Character so a same-session zone-in bundle
    // (which reads `c.chara.current_title`) reflects the change without a
    // relog.
    if let Some(handle) = registry.get(actor_id).await {
        handle.character.write().await.chara.current_title = title_id;
    }
    let mut ob = crate::achievement::AchievementOutbox::new();
    ob.push(crate::achievement::AchievementEvent::SetPlayerTitle {
        player_actor_id: actor_id,
        title_id,
    });
    for e in ob.drain() {
        crate::achievement::dispatch_achievement_event(&e, registry, world).await;
    }
    tracing::info!(actor = actor_id, title = title_id, "SetTitle applied");
}

/// Re-send one currency-bag row (gil, a company seal, a crystal) to its
/// owner so the client's own count follows a server-side change. The
/// client reads these counts itself (the GC officer's "You currently
/// possess" line calls `getGrandCompanySealCount`), so a change that only
/// reaches the DB leaves it showing the login value. Returns false when
/// nothing was sent (no live session, or the player holds no such row).
pub(crate) async fn send_currency_update(
    actor_id: u32,
    item_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
) -> bool {
    let Some(handle) = registry.get(actor_id).await else {
        return false;
    };
    let session_id = handle.session_id;
    if session_id == 0 {
        return false;
    }
    let Some(client) = world.client(session_id).await else {
        return false;
    };
    let rows = db
        .get_item_package(actor_id, crate::inventory::PKG_CURRENCY_CRYSTALS as u32)
        .await
        .unwrap_or_default();
    let Some(row) = rows.into_iter().find(|i| i.item_id == item_id) else {
        return false;
    };
    use crate::packets::send::actor_inventory as inv;
    let subs = vec![
        inv::build_inventory_begin_change(actor_id, false),
        inv::build_inventory_set_begin(
            actor_id,
            crate::inventory::CAP_CURRENCY,
            crate::inventory::PKG_CURRENCY_CRYSTALS,
        ),
        inv::build_inventory_list_x01(actor_id, &row),
        inv::build_inventory_set_end(actor_id),
        inv::build_inventory_end_change(actor_id),
    ];
    for mut sub in subs {
        sub.set_target_id(session_id);
        client.send_bytes(sub.to_bytes()).await;
    }
    true
}

/// Push the player's post-grant gil balance to their client as a
/// currency-package delta bracket, then (for positive deltas) the
/// retail "You obtain [item]." toast.
///
/// Bracket shape mirrors pmeteor's `Inventory.SendUpdatePackets` for a
/// single dirty currency slot — the same sequence the live equip path
/// emits through the `InventoryEvent` dispatcher arms:
///   `InventoryBeginChange(no-wipe) 0x016D` →
///   `InventorySetBegin(320, 99) 0x0146` → `InventoryListX01 0x0148` →
///   `InventorySetEnd 0x0147` → `InventoryEndChange 0x016E`.
///
/// Wire rules (see `emit_exp_property_updates`): raw subpacket bytes
/// (the writer task adds the BasePacket frame) and every self-bound
/// subpacket stamped with the session id (the world proxy drops
/// `target_id == 0` frames).
///
/// The item row is re-read from the DB after the grant so the wire
/// carries the authoritative `unique_id` (`server_items.id`) — the
/// client tracks item instances by unique id, and `add_gil` may have
/// just created the row for a first-time grant.
async fn send_gil_update(
    actor_id: u32,
    delta: i32,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
) {
    const GIL_ITEM_ID: u32 = 1_000_001;
    if !send_currency_update(actor_id, GIL_ITEM_ID, registry, world, db).await {
        return;
    }
    let Some(handle) = registry.get(actor_id).await else {
        return;
    };
    let session_id = handle.session_id;
    let Some(client) = world.client(session_id).await else {
        return;
    };
    // "You obtain [1,000,001 = gil] x[delta]." — worldMaster sheet 25246
    // with `(itemId, quantity)` params, the exact shape pmeteor's quest
    // scripts use for item grants (`etc1u2.lua: SendGameMessage(
    // GetWorldMaster(), 25246, 0x20, OBJECTIVE_ITEMID, 1)`). Skipped for
    // deductions — retail has separate "hand over" lines that the
    // deducting script owns.
    if delta > 0 {
        let mut pkt = crate::packets::send::misc::build_text_sheet_no_source_auto(
            crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
            crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
            25246,
            crate::packets::send::misc::MESSAGE_TYPE_SYSTEM,
            &[
                common::luaparam::LuaParam::UInt32(GIL_ITEM_ID),
                common::luaparam::LuaParam::UInt32(delta as u32),
            ],
            false,
        );
        pkt.set_target_id(session_id);
        client.send_bytes(pkt.to_bytes()).await;
    }
}

/// Resolve `actor_id`'s owning client and emit a NO-WIPE single-package
/// inventory bracket wrapping `middle` (the per-row `ListX01` / `RemoveX01`
/// subpackets). Every subpacket is stamped with the session id — the world
/// proxy drops `target_id == 0` frames.
///
/// Shape mirrors `send_gil_update`:
///   `InventoryBeginChange(no-wipe) 0x016D` →
///   `InventorySetBegin(cap, code) 0x0146` → `middle…` →
///   `InventorySetEnd 0x0147` → `InventoryEndChange 0x016E`.
///
/// No-ops cleanly when the player isn't registered or has no live session.
async fn send_inventory_bracket(
    actor_id: u32,
    cap: u16,
    code: u16,
    middle: Vec<common::subpacket::SubPacket>,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(actor_id).await else {
        return;
    };
    let session_id = handle.session_id;
    if session_id == 0 {
        return;
    }
    let Some(client) = world.client(session_id).await else {
        return;
    };
    use crate::packets::send::actor_inventory as inv;
    let mut subs = Vec::with_capacity(middle.len() + 4);
    subs.push(inv::build_inventory_begin_change(actor_id, false));
    subs.push(inv::build_inventory_set_begin(actor_id, cap, code));
    subs.extend(middle);
    subs.push(inv::build_inventory_set_end(actor_id));
    subs.push(inv::build_inventory_end_change(actor_id));
    for mut sub in subs {
        sub.set_target_id(session_id);
        client.send_bytes(sub.to_bytes()).await;
    }
}

/// Package-generic mid-session inventory refresh. Re-reads the authoritative
/// rows from the DB AFTER the mutation (so the wire carries the real
/// `server_items.id` the client tracks by), then emits a no-wipe bracket for
/// the changed rows via [`send_inventory_bracket`].
///
/// `changed_item_id = Some(id)` emits a `ListX01` for EVERY row whose
/// `item_id == id` — critical for multi-slot spill, where a stack that hit
/// the cap spilled into a second slot and both rows must render. `None`
/// emits every row in the package.
///
/// Written cap+code-generic (the proven `send_gil_update` template) so
/// key-items / loot / bazaar can reuse it once their per-table persistence
/// lands. Never wipes and never touches the crashy bulk zone-in bag-load.
pub(crate) async fn send_inventory_package_update(
    actor_id: u32,
    package_code: u16,
    cap: u16,
    changed_item_id: Option<u32>,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
) {
    let rows = db
        .get_item_package(actor_id, package_code as u32)
        .await
        .unwrap_or_default();
    use crate::packets::send::actor_inventory as inv;
    let middle: Vec<common::subpacket::SubPacket> = rows
        .iter()
        .filter(|r| changed_item_id.map(|id| r.item_id == id).unwrap_or(true))
        .map(|r| inv::build_inventory_list_x01(actor_id, r))
        .collect();
    if middle.is_empty() {
        return;
    }
    send_inventory_bracket(actor_id, cap, package_code, middle, registry, world).await;
}

/// `LuaCommand::TakeBackItem`: up to `quantity` of the item, from the
/// key-item bag first, then the normal bag, each counted before it is
/// taken from, so the two never take more than `quantity` together (#980).
pub async fn apply_take_back_item(
    actor_id: u32,
    catalog_id: u32,
    quantity: i32,
    registry: &ActorRegistry,
    world: Option<&WorldManager>,
    db: &Database,
) {
    let mut left = quantity;
    for package in [crate::inventory::PKG_KEYITEMS, crate::inventory::PKG_NORMAL] {
        if left <= 0 {
            break;
        }
        let have = db
            .item_count(actor_id, package, catalog_id)
            .await
            .unwrap_or(0);
        let take = (have.min(left as i64)) as i32;
        if take > 0 {
            apply_remove_item(actor_id, package, catalog_id, take, registry, world, db).await;
            left -= take;
        }
    }
}

/// `package:RemoveItem(catalogId[, quantity])` drain. Removes up to
/// `quantity` of `catalog_id` from `item_package`, walking the matching
/// stacks back-to-front (highest slot first, mirroring
/// `ItemPackage::remove`): a stack larger than the remaining count is
/// decremented in place (`db.set_quantity`); a stack that fully drains is
/// deleted (`db.remove_item`). The stacks after an emptied one then move
/// down to close the hole (`realign_after_remove`, saved with
/// `db.update_item_positions`), as the bag itself does. The client gets a
/// `ListX01` for each stack with a new count or slot and a `RemoveX01` for
/// each slot past the new end, in one no-wipe bracket.
///
/// `world: None` keeps the DB-only behaviour for callers without a live
/// zone (integration tests, batch tooling).
pub async fn apply_remove_item(
    actor_id: u32,
    item_package: u16,
    catalog_id: u32,
    quantity: i32,
    registry: &ActorRegistry,
    world: Option<&WorldManager>,
    db: &Database,
) {
    if quantity <= 0 || catalog_id == 0 {
        return;
    }
    // One transaction reads, checks and writes (#946).
    let done = match db
        .remove_items(
            actor_id,
            item_package,
            crate::database::RemoveTarget::Catalog {
                catalog_id,
                quantity,
            },
        )
        .await
    {
        Ok(Ok(done)) => done,
        Ok(Err(why)) => {
            tracing::debug!(
                actor = actor_id,
                item = catalog_id,
                qty = quantity,
                ?why,
                "RemoveItem: nothing removed",
            );
            return;
        }
        Err(e) => {
            tracing::warn!(
                actor = actor_id,
                package = item_package,
                item = catalog_id,
                err = %e,
                "RemoveItem: DB transaction failed, nothing removed",
            );
            return;
        }
    };
    tracing::info!(
        actor = actor_id,
        package = item_package,
        item = catalog_id,
        removed = done.removed,
        "RemoveItem applied",
    );
    send_after_remove(actor_id, item_package, &done.packed, registry, world).await;
}

/// The most gil a player can hold.
pub const GIL_CAP: i64 = 999_999_999;

/// "That item is equipped by your Gladiator and can't be sold." — naming
/// every class whose gear set holds it, so the player knows where to
/// unequip it. `done` finishes the line ("sold", "discarded").
pub(crate) fn equipped_by_message(classes: &[u8], done: &str) -> String {
    // class_name is lowercase ("gladiator"); the chat line capitalizes.
    let names: Vec<String> = classes
        .iter()
        .map(|&c| {
            let n = crate::runtime::class_level::class_name(c);
            let mut chars = n.chars();
            chars
                .next()
                .map(|f| f.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        })
        .collect();
    let who = match names.as_slice() {
        [] => "one of your classes".to_string(),
        [one] => format!("your {one}"),
        [rest @ .., last] => format!("your {} and {last}", rest.join(", ")),
    };
    format!("That item is equipped by {who} and can't be {done}.")
}

/// An NPC buys the stack (or part of it) at one bag slot: see
/// [`LuaCommand::SellItemAtSlot`]. Pays only for what was removed, in one
/// step, so a sale can't take the item without paying or pay without
/// taking it. Returns the gil paid.
#[allow(clippy::too_many_arguments)]
pub async fn apply_sell_item_at_slot(
    actor_id: u32,
    slot: u16,
    quantity: i32,
    item_id: u32,
    quality: u8,
    unit_price: i32,
    currency: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
) -> i64 {
    let refuse = |why: &str| {
        tracing::warn!(
            actor = actor_id,
            slot,
            item = item_id,
            quality,
            quantity,
            unit_price,
            why,
            "SellItemAtSlot refused, nothing sold",
        );
        0
    };
    if quantity <= 0 || unit_price <= 0 || currency == 0 {
        return refuse("bad quantity, price or currency");
    }
    let rows = match db
        .get_item_package(actor_id, crate::inventory::PKG_NORMAL as u32)
        .await
    {
        Ok(r) => r,
        Err(_) => return refuse("bag read failed"),
    };
    let Some(row) = rows.iter().find(|r| r.slot == slot) else {
        return refuse("slot is empty");
    };
    if row.item_id != item_id || row.quality != quality {
        return refuse("slot holds a different item or quality");
    }
    if quantity > row.quantity {
        return refuse("slot doesn't hold that many");
    }
    // Gear any class has equipped (a gear set the client doesn't show from
    // another class too) stays: say why, since the window offered it.
    match db.classes_equipping_item(actor_id, row.unique_id).await {
        Ok(classes) if classes.is_empty() => {}
        Ok(classes) => {
            let text = equipped_by_message(&classes, "sold");
            apply_send_message(actor_id, 0x20, "", &text, registry, world).await;
            return refuse("item is equipped");
        }
        Err(_) => return refuse("equipped check failed"),
    }
    let cost = i64::from(quantity) * i64::from(unit_price);
    let held: i64 = match db
        .get_item_package(actor_id, crate::inventory::PKG_CURRENCY_CRYSTALS as u32)
        .await
    {
        Ok(r) => r
            .iter()
            .filter(|c| c.item_id == currency)
            .map(|c| i64::from(c.quantity))
            .sum(),
        Err(_) => return refuse("currency read failed"),
    };
    if held + cost > GIL_CAP {
        return refuse("pay would pass the gil cap");
    }
    let removed = apply_remove_item_at_slot(
        actor_id,
        crate::inventory::PKG_NORMAL,
        slot,
        Some(quantity),
        Some(row.unique_id),
        registry,
        Some(world),
        db,
    )
    .await;
    if removed != quantity {
        return refuse("removal failed");
    }
    let paid = i64::from(removed) * i64::from(unit_price);
    apply_add_item_quality(
        actor_id,
        crate::inventory::PKG_CURRENCY_CRYSTALS,
        currency,
        paid as i32,
        1,
        registry,
        Some(world),
        db,
    )
    .await;
    // You sell <quantity> <itemId> <quality> for <cost> gil.
    apply_send_game_message(
        actor_id,
        crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
        25075,
        0x20,
        &[
            i64::from(item_id),
            i64::from(quality),
            i64::from(removed),
            paid,
        ],
        registry,
        world,
    )
    .await;
    paid
}

/// `package:RemoveItemAtSlot(slot[, quantity])` (#907): take `quantity`
/// from the stack at `slot`, or all of it when `None`. Nothing happens when
/// the slot is empty or holds fewer than asked for, so a sale can never
/// remove less than it pays for. Returns how many were removed.
#[allow(clippy::too_many_arguments)]
pub async fn apply_remove_item_at_slot(
    actor_id: u32,
    item_package: u16,
    slot: u16,
    quantity: Option<i32>,
    expected_unique_id: Option<u64>,
    registry: &ActorRegistry,
    world: Option<&WorldManager>,
    db: &Database,
) -> i32 {
    use crate::database::RemoveRefusal as R;
    let tell = |text: String| async move {
        if let Some(w) = world {
            apply_send_message(actor_id, 0x20, "", &text, registry, w).await;
        }
    };
    // A bazaar listing is taken down first (#914).
    if item_package == crate::inventory::PKG_BAZAAR {
        tracing::info!(actor_id, slot, "remove from a bazaar listing refused");
        return 0;
    }
    // One transaction reads, checks and writes (#946).
    let result = db
        .remove_items(
            actor_id,
            item_package,
            crate::database::RemoveTarget::Slot {
                slot,
                quantity,
                expected: expected_unique_id,
            },
        )
        .await;
    let done = match result {
        Ok(Ok(done)) => done,
        Ok(Err(R::Moved { found })) => {
            // The item the caller saw there has moved (the bag closed a gap
            // since its window drew): leave whatever is there now.
            tracing::warn!(
                actor = actor_id,
                package = item_package,
                slot,
                expected = expected_unique_id,
                found,
                "RemoveItemAtSlot: the slot holds another item now, nothing removed",
            );
            tell("That item has moved in your bag. Reopen the window and try again.".to_string())
                .await;
            return 0;
        }
        Ok(Err(R::Equipped(classes))) => {
            // Gear a class has equipped stays put: discarding or selling it
            // would leave that class's gear slot pointing at nothing.
            tracing::warn!(
                actor = actor_id,
                package = item_package,
                slot,
                "RemoveItemAtSlot: the item is equipped, nothing removed",
            );
            tell(equipped_by_message(&classes, "discarded")).await;
            return 0;
        }
        Ok(Err(why)) => {
            tracing::warn!(
                actor = actor_id,
                package = item_package,
                slot,
                asked = quantity,
                ?why,
                "RemoveItemAtSlot: nothing removed",
            );
            return 0;
        }
        Err(e) => {
            tracing::warn!(
                actor = actor_id,
                package = item_package,
                slot,
                err = %e,
                "RemoveItemAtSlot: DB transaction failed, nothing removed",
            );
            return 0;
        }
    };
    tracing::info!(
        actor = actor_id,
        package = item_package,
        slot,
        item = done.item_id,
        removed = done.removed,
        "RemoveItemAtSlot applied",
    );
    send_after_remove(actor_id, item_package, &done.packed, registry, world).await;
    done.removed
}

/// Send the client the stacks a removal changed or moved, and clear the
/// slots past the packed end. The DB side (quantities, deletes, new slots)
/// is already done in [`Database::remove_items`]'s transaction.
pub(crate) async fn send_after_remove(
    actor_id: u32,
    item_package: u16,
    packed: &PackedAfterRemove,
    registry: &ActorRegistry,
    world: Option<&WorldManager>,
) {
    if let Some(world) = world {
        use crate::packets::send::actor_inventory as inv;
        let mut middle: Vec<common::subpacket::SubPacket> =
            Vec::with_capacity(packed.changed.len() + packed.tail_slots.len());
        for r in &packed.changed {
            middle.push(inv::build_inventory_list_x01(actor_id, r));
        }
        for slot in &packed.tail_slots {
            middle.push(inv::build_inventory_remove_x01(actor_id, *slot));
        }
        let cap = crate::inventory::default_capacity(item_package);
        send_inventory_bracket(actor_id, cap, item_package, middle, registry, world).await;
    }
}

/// What `apply_remove_item` has to tell the DB and the client once the
/// emptied stacks are gone.
#[derive(Debug, Clone, Default)]
pub(crate) struct PackedAfterRemove {
    /// Stacks that changed slot: their new positions for the DB.
    pub moved: Vec<crate::data::InventoryItem>,
    /// Stacks the client must hear about again (a new slot or a new
    /// quantity), at their final slot and quantity.
    pub changed: Vec<crate::data::InventoryItem>,
    /// Slots past the end of the packed list that held a stack before.
    pub tail_slots: Vec<u16>,
}

/// Close the holes emptied stacks leave, as the bag itself does
/// (`ItemPackage::realign`, the C# `DoRealign`). The client keeps its list
/// packed: a hole hides the last stacks of the bag from it (a trade window
/// shows them as 0) even after a zone change. Old holes are closed too.
pub(crate) fn realign_after_remove(
    rows: &[crate::data::InventoryItem],
    updated: &[crate::data::InventoryItem],
    removed_ids: &[u64],
) -> PackedAfterRemove {
    let mut live: Vec<crate::data::InventoryItem> = rows
        .iter()
        .filter(|r| !removed_ids.contains(&r.unique_id))
        .map(|r| {
            updated
                .iter()
                .find(|u| u.unique_id == r.unique_id)
                .cloned()
                .unwrap_or_else(|| r.clone())
        })
        .collect();
    live.sort_by_key(|r| r.slot);
    let mut out = PackedAfterRemove::default();
    for (i, r) in live.iter_mut().enumerate() {
        let quantity_changed = updated.iter().any(|u| u.unique_id == r.unique_id);
        if r.slot != i as u16 {
            r.slot = i as u16;
            out.moved.push(r.clone());
            out.changed.push(r.clone());
        } else if quantity_changed {
            out.changed.push(r.clone());
        }
    }
    let end = live.len() as u16;
    let mut tail: Vec<u16> = rows.iter().map(|r| r.slot).filter(|s| *s >= end).collect();
    tail.sort_unstable();
    tail.dedup();
    out.tail_slots = tail;
    out
}

// ---------------------------------------------------------------------------
// ENPC broadcast
// ---------------------------------------------------------------------------

pub(crate) async fn broadcast_quest_enpc_update(
    player_id: u32,
    enpc: QuestEnpc,
    registry: &ActorRegistry,
    world: &WorldManager,
) -> Option<u32> {
    let player_handle = registry.get(player_id).await?;
    // Several quests can set one NPC: the client gets them merged (#716),
    // or the story offer that goes ahead of them (#725).
    let enpc = player_handle
        .character
        .read()
        .await
        .npc_marker(enpc.actor_class_id)
        .unwrap_or(enpc);
    let session_id = player_handle.session_id;
    if session_id == 0 {
        return None;
    }
    // Between a deferred zone change and its zone-in bundle the client
    // has none of the destination's actors; the bundle sends this state
    // itself (#348).
    if world.zone_in_deferred(session_id).await {
        tracing::debug!(
            player = player_id,
            class_id = enpc.actor_class_id,
            "quest ENPC broadcast held — zone-in bundle pending",
        );
        return None;
    }
    let client = world.client(session_id).await?;
    // Resolve the player's CURRENT zone + private-area routing from the
    // session — the ActorHandle's zone_id is frozen at registration
    // (`reassign_zone` has no production callers), so after the man0g0
    // zone-166 → 155 warp the handle still says 166 and the SEQ_010
    // quest NPCs spawned into 155 would never resolve. Pre-warp call
    // sites read the same zone either way. (Garlemald-Server #28, req 4.)
    let (zone_id, requester_area) = match world.session(session_id).await {
        Some(s) if s.current_zone_id != 0 => (
            s.current_zone_id,
            s.current_private_area_name
                .clone()
                .map(|n| (n, s.current_private_area_level)),
        ),
        _ => (player_handle.zone_id, None),
    };
    let Some(npc_handle) = find_npc_by_class_id(
        registry,
        world,
        zone_id,
        enpc.actor_class_id,
        requester_area.as_ref(),
        Some(player_xz(&player_handle).await),
        quest_view(&player_handle).await.as_ref(),
    )
    .await
    else {
        tracing::debug!(
            player = player_id,
            class_id = enpc.actor_class_id,
            "quest ENPC broadcast skipped — no live NPC",
        );
        return None;
    };
    let (npc_actor_id, conditions, npc_xz) = {
        let c = npc_handle.character.read().await;
        (
            c.base.actor_id,
            c.base.event_conditions.clone(),
            (c.base.position_x, c.base.position_z),
        )
    };
    // Not on the client yet: the stream sends it with this state (#71).
    if world
        .enpc_update_must_wait(
            session_id,
            npc_actor_id,
            player_xz(&player_handle).await,
            npc_xz,
        )
        .await
    {
        tracing::debug!(
            player = player_id,
            npc_actor = format!("0x{:08X}", npc_actor_id),
            "quest ENPC broadcast held — actor not spawned on the client",
        );
        return None;
    }

    tracing::info!(
        player = player_id,
        npc_class = enpc.actor_class_id,
        npc_actor = format!("0x{:08X}", npc_actor_id),
        quest_flag = enpc.quest_flag_type,
        talk = enpc.is_talk_enabled,
        push = enpc.is_push_enabled,
        emote = enpc.is_emote_enabled,
        "broadcast_quest_enpc_update",
    );
    let subpackets = crate::packets::send::build_actor_event_status_packets(
        npc_actor_id,
        &conditions,
        enpc.is_talk_enabled,
        enpc.is_emote_enabled,
        Some(enpc.is_push_enabled),
        true,
    );
    for mut sub in subpackets {
        // 1.x client silently drops event-related subpackets whose
        // SubPacketHeader.target_id != receiving actor's session id.
        // See `processor::broadcast_quest_enpc_update` for the longer
        // diagnosis — the upshot is that without setting target_id the
        // SetEventStatus + SetActorQuestGraphic broadcasts evaporate on
        // the wire and the client never updates the talk-arrow icon
        // when a quest's `onStateChange` swaps which ENPC is active.
        sub.set_target_id(player_id);
        client.send_bytes(sub.to_bytes()).await;
    }
    let mut graphic =
        crate::packets::send::build_set_actor_quest_graphic(npc_actor_id, enpc.quest_flag_type);
    graphic.set_target_id(player_id);
    client.send_bytes(graphic.to_bytes()).await;
    Some(npc_actor_id)
}

/// Same-zone teleport for the quest-drain pipeline. Mirrors
/// `PacketProcessor::apply_warp_to_position` (the login-pipeline arm,
/// live-verified by the SEQ_005 content warp): mutate the pose, refresh
/// the session destination, emit a target-stamped `SetActorPosition`.
/// `player:SendGameMessage(...)` — emit the localized text-sheet line
/// (Meteor `GameMessagePacket` 0x157 "with actor ×1", WorldMaster as
/// the text owner) to the player's client, target-stamped for the
/// world relay. Mirrors `Player.SendGameMessage(sourceActor,
/// textIdOwner, textId, log)`.
/// Actor references among `SendGameMessage` params travel in the `i64`
/// param list as `ACTOR_PARAM_TAG - actor_id` (far below any real
/// integer param) and go on the wire as a LuaParam actor, so text such as
/// "<player> botches the synthesis!" can name its subject.
pub(crate) const ACTOR_PARAM_TAG: i64 = -(1 << 40);

/// Encode an actor id for a `SendGameMessage` param list.
pub(crate) fn actor_param(actor_id: u32) -> i64 {
    ACTOR_PARAM_TAG - actor_id as i64
}

/// The rental's end in the DB, so it outlives a relog (#987). Written where
/// the in-memory copy is set or cleared; a failed write only costs the
/// remount after a relog.
pub(crate) async fn save_rental_end(db: &Database, player_id: u32, expire: u32) {
    if let Err(e) = db.save_rental_end(player_id, expire).await {
        tracing::warn!(player = player_id, expire, err = %e, "rental end: DB save failed");
    }
}

/// Ends a ride without the dismount: no line, no state change (the caller
/// owns the state, e.g. a death). Mount state 0, any rental cleared, walking
/// speed and the player's own music back. (#981: a rider killed on a rental
/// kept it, and its timer later dismounted them mid-fight or took their own
/// bird away.)
pub(crate) async fn end_ride_quietly(
    player_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: Option<&Database>,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let had_rental = {
        let mut c = handle.character.write().await;
        c.chara.mount_state = 0;
        let had = c.chara.rental_expire_time != 0;
        c.chara.rental_expire_time = 0;
        c.chara.rental_min_left = 0;
        had
    };
    if had_rental && let Some(db) = db {
        save_rental_end(db, player_id, 0).await;
    }
    apply_change_speed(player_id, 0.0, 2.0, 5.0, 5.0, registry, world).await;
    apply_reset_music(player_id, registry, world).await;
}

/// `player:SetMountState(state)`: 0 on foot, 1 chocobo, 2 goobbue. Getting
/// off also ends a rental: the bird goes home the moment its rider
/// dismounts, so its timer must not dismount them again later (#981).
pub(crate) async fn apply_set_mount_state(
    player_id: u32,
    state: u8,
    registry: &ActorRegistry,
    world: &WorldManager,
    db: &Database,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let ended_rental = {
        let mut c = handle.character.write().await;
        c.chara.mount_state = state;
        let ended = state == 0 && c.chara.rental_expire_time != 0;
        if state == 0 {
            c.chara.rental_expire_time = 0;
            c.chara.rental_min_left = 0;
        }
        ended
    };
    if ended_rental {
        save_rental_end(db, player_id, 0).await;
    }
    // A full mount appearance broadcast so nearby players see the mount
    // swap at once, as Meteor's `Player.SetMountState` does.
    apply_send_mount_appearance(player_id, registry, world).await;
}

/// Sends the mount's appearance to its rider and everyone nearby; nothing
/// when on foot. (Moved from the processor so the runtime drain and the
/// rental ticker use it too, #981.)
pub(crate) async fn apply_send_mount_appearance(
    player_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let (mount_state, appearance, expire, min_left) = {
        let c = handle.character.read().await;
        (
            c.chara.mount_state,
            c.chara.chocobo_appearance,
            c.chara.rental_expire_time,
            c.chara.rental_min_left,
        )
    };
    if mount_state == 0 {
        return; // No mount — nothing to broadcast.
    }
    let pkt = match mount_state {
        1 => crate::packets::send::player::build_set_current_mount_chocobo(
            handle.actor_id,
            appearance,
            expire,
            min_left,
        ),
        2 => crate::packets::send::player::build_set_current_mount_goobbue(handle.actor_id, 1),
        _ => return,
    };
    // Raw subpacket bytes — the map-server writer task owns BasePacket
    // framing (`wrap_subpackets_in_basepacket`); pre-framing here both
    // double-wrapped the frame AND hid the zero `target_id` from the
    // stamp helper, so the packet died at the world-server proxy.
    {
        let mut self_bytes = pkt.to_bytes();
        // Self-emit — the mount owner needs the packet for their
        // own HUD regardless of whether any neighbours are
        // around to see them.
        if let Some(client) = world.client(handle.session_id).await {
            common::subpacket::SubPacket::stamp_target_id_if_zero(
                &mut self_bytes,
                handle.session_id,
            );
            client.send_bytes(self_bytes).await;
        }
        // Fan to every nearby Player via the shared zone-grid
        // broadcast (source is auto-excluded by `actors_around`).
        if let Some(zone) = world.zone(handle.zone_id).await {
            let sent = crate::runtime::broadcast::broadcast_around_actor(
                world,
                registry,
                &zone,
                handle.actor_id,
                pkt.to_bytes(),
            )
            .await;
            tracing::debug!(
                player = player_id,
                nearby = sent,
                "SendMountAppearance broadcast fan-out",
            );
        }
    }
}

pub(crate) async fn apply_send_game_message(
    actor_id: u32,
    text_owner_id: u32,
    text_id: u32,
    log_type: u8,
    params: &[i64],
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(actor_id).await else {
        return;
    };
    let session_id = handle.session_id;
    let Some(client) = world.client(session_id).await else {
        return;
    };
    // The text OWNER is load-bearing: the client resolves `text_id`
    // against the owner's text sheet. The old hardcoded WorldMaster
    // owner made quest-sheet ids (man0l1's 320/321 on static actor
    // 0xA0F1ADB2) resolve as garbage and crashed the client at the
    // Hob handoff — 8-for-8 across the packet logs.
    // The packet's header SOURCE is a different thing: the 1.23b client
    // dispatches game messages by it, so it must be an actor that always
    // exists client-side (pmeteor sends WorldMaster). With the text owner
    // there, quest-sheet lines (owner = the quest's static actor
    // 0xA0F00000 | id) were dropped silently: no chat line at all.
    let text_id_u16 = text_id.min(u16::MAX as u32) as u16;
    let mut sub = if params.is_empty() {
        crate::packets::send::build_game_message_actor1(
            crate::packets::send::WORLD_MASTER_ACTOR_ID,
            actor_id,
            text_owner_id,
            text_id_u16,
            log_type,
        )
    } else {
        // Params present (e.g. "You obtain <item>", text 25117 + item id):
        // use the WITH-params builder (GameMessageWithActor2..5) so the
        // client resolves the item name instead of rendering it blank.
        // (Garlemald-Server #46.)
        let lua_params: Vec<common::luaparam::LuaParam> = params
            .iter()
            .map(|&v| {
                if v <= ACTOR_PARAM_TAG {
                    common::luaparam::LuaParam::Actor((ACTOR_PARAM_TAG - v) as u32)
                } else if (0..=u32::MAX as i64).contains(&v) && v > i32::MAX as i64 {
                    common::luaparam::LuaParam::UInt32(v as u32)
                } else {
                    common::luaparam::LuaParam::Int32(v as i32)
                }
            })
            .collect();
        crate::packets::send::build_game_message_actor1_with_params(
            crate::packets::send::WORLD_MASTER_ACTOR_ID,
            actor_id,
            text_owner_id,
            text_id_u16,
            log_type,
            &lua_params,
        )
    };
    sub.set_target_id(session_id);
    client.send_bytes(sub.to_bytes()).await;
    tracing::debug!(
        actor = actor_id,
        text_id,
        log = format!("0x{log_type:02X}"),
        params = params.len(),
        "SendGameMessage emitted",
    );
}

/// `player:SendMessage(messageType, sender, text)` — emit one raw
/// chat-log line (0x0003 `SendMessagePacket`) into the invoking
/// player's own client. Covers MESSAGE_TYPE_SYSTEM (0x20) yellow log
/// lines, new-player notices, shop/retainer error feedback, and
/// quest-script debug/progress echoes. Self-only, target-stamped (the
/// builder stamps the target session so the world proxy relays it).
/// Mirrors the send/target-stamp shape of [`apply_send_game_message`].
pub(crate) async fn apply_send_message(
    actor_id: u32,
    message_type: u8,
    sender: &str,
    text: &str,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(actor_id).await else {
        return;
    };
    let session_id = handle.session_id;
    if session_id == 0 {
        return;
    }
    let Some(client) = world.client(session_id).await else {
        return;
    };
    // build_send_message stamps target_id = session_id internally; for a
    // self-message the source and target sessions are the same player.
    let sub = crate::packets::send::build_send_message(
        session_id,
        session_id,
        message_type,
        sender,
        text,
    );
    client.send_bytes(sub.to_bytes()).await;
    tracing::debug!(
        actor = actor_id,
        kind = format!("0x{message_type:02X}"),
        %sender,
        %text,
        "SendMessage emitted",
    );
}

/// `player:UnlockAetheryteNode(id)` — first-touch aetheryte attunement
/// (Garlemald-Server #46, round 5). Inserts into the registry-reachable
/// `CharaState::unlocked_aetherytes` set (skips everything if already
/// present — re-touching an attuned aetheryte is a no-op), persists via
/// `characters_aetherytes` (migration 068, INSERT OR IGNORE), and toasts
/// the attunement confirmation into the player's system log.
///
/// The toast is a literal-text `SendMessagePacket` (the same path
/// `TeleportCommand.lua`'s "not attuned" denial uses) rather than a
/// text-sheet id: pmeteor never implemented an attunement toast (its
/// only "attune" hit is a GM-command comment) and the round-5
/// investigation didn't surface the retail 1.x sheet id.
/// TODO(#46 round 5): swap for the retail text-sheet emission
/// (`build_text_sheet_no_source_auto`, 25xxx/33xxx system family —
/// cf. the 25118 "linkpearl obtained" toast in
/// [`apply_player_set_npc_ls`]) once the attunement text id is mapped.
pub(crate) async fn apply_unlock_aetheryte(
    player_id: u32,
    aetheryte_id: u32,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let newly_unlocked = {
        let mut c = handle.character.write().await;
        c.chara.unlocked_aetherytes.insert(aetheryte_id)
    };
    if !newly_unlocked {
        tracing::debug!(
            player = player_id,
            aetheryte = aetheryte_id,
            "UnlockAetheryte: already attuned, no-op",
        );
        return;
    }
    if let Err(e) = db.insert_character_aetheryte(player_id, aetheryte_id).await {
        tracing::warn!(
            player = player_id,
            aetheryte = aetheryte_id,
            err = %e,
            "UnlockAetheryte: DB persist failed",
        );
    }
    apply_send_message(
        player_id,
        crate::packets::send::misc::MESSAGE_TYPE_SYSTEM,
        "",
        "You are now attuned to the aetheryte.",
        registry,
        world,
    )
    .await;
    tracing::info!(
        player = player_id,
        aetheryte = aetheryte_id,
        "UnlockAetheryte applied",
    );
}

/// `player:SendGameMessageLocalizedDisplayName(...)` — port of C#
/// `Player.SendGameMessageLocalizedDisplayName` (Player.cs:1004) →
/// `GameMessagePacket.BuildPacket(worldMaster, textOwner.Id, textId,
/// displayId, log)`, the 0x0161-0x0165 DispId-sender family. The
/// SubPacket source is WorldMaster (matching the system-toast source);
/// the body's `textOwnerActorId` is the TEXT-SHEET host (the quest's
/// 0xA0F0xxxx static actor — `text_id` resolves against ITS sheet, the
/// same load-bearing owner rule as `apply_send_game_message`), and the
/// sender name shown to the player is `display_id`. Self-only, stamped
/// (the proxy drops `target_id == 0`). (Garlemald-Server #46.)
#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply_send_game_message_localized_display_name(
    player_id: u32,
    text_owner_actor_id: u32,
    text_id: u16,
    log_type: u8,
    display_id: u32,
    sender_name: Option<&str>,
    params: &[common::luaparam::LuaParam],
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let session_id = handle.session_id;
    if session_id == 0 {
        return;
    }
    let Some(client) = world.client(session_id).await else {
        return;
    };
    // A name string (the Path companion) rides the custom-sender
    // family; a display id rides the DispId family.
    let mut sub = match sender_name {
        Some(name) => crate::packets::send::misc::build_text_sheet_custom_sender_auto(
            crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
            name,
            text_owner_actor_id,
            text_id,
            log_type,
            params,
        ),
        None => crate::packets::send::misc::build_text_sheet_dispid_auto(
            crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
            display_id,
            text_owner_actor_id,
            text_id,
            log_type,
            params,
        ),
    };
    sub.set_target_id(session_id);
    client.send_bytes(sub.to_bytes()).await;
    tracing::debug!(
        player = player_id,
        text_id,
        display_id,
        sender_name,
        owner = format!("0x{text_owner_actor_id:08X}"),
        log = format!("0x{log_type:02X}"),
        "SendGameMessageLocalizedDisplayName emitted (DispId or custom-sender family)",
    );
}

// ---------------------------------------------------------------------------
// NPC-linkshell scratchpad appliers (shared by the processor's login drain
// AND the runtime drain). The flashing-pearl chain (quest:NewNpcLsMsg →
// PlayerSetNpcLs + QuestSetNpcLsFrom) is emitted from quest hooks that often
// PARK on a callClientFunction coroutine (man0l1's Baderon talk), so the
// burst is drained on the EventUpdate-resume path → apply_runtime_lua_command.
// Before these free-fns existed the runtime drain had no NpcLs arms and
// silently dropped them, so the pearl never glowed → onNpcLS unreachable →
// endTutorialMode never fired. (Garlemald-Server #46 live test round 2.)
// ---------------------------------------------------------------------------

/// `player:SetNpcLs(id, state)` / `AddNpcLs` / the NewNpcLsMsg ALERT glow.
/// Persists the row + emits the `playerWork.npcLinkshellChat{Extra,Calling}`
/// pearl-glow property and the 25118 first-add toast. Canonical impl;
/// the processor method delegates here.
pub(crate) async fn apply_player_set_npc_ls(
    player_id: u32,
    npc_ls_id: u32,
    state: u8,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
) {
    if !(1..=40).contains(&npc_ls_id) {
        tracing::debug!(
            player = player_id,
            npc_ls_id,
            state,
            "SetNpcLs: id out of range"
        );
        return;
    }
    let (is_calling, is_extra) = match state {
        0 => (false, false),
        1 => (false, true),
        2 => (true, false),
        3 => (true, true),
        _ => {
            tracing::debug!(
                player = player_id,
                npc_ls_id,
                state,
                "SetNpcLs: unknown state"
            );
            return;
        }
    };
    let zero_based = npc_ls_id - 1;
    let was_owned = match db.load_npc_ls_state(player_id, zero_based).await {
        Ok(Some((c, e))) => c || e,
        _ => false,
    };
    if let Err(e) = db
        .save_npc_ls(player_id, zero_based, is_calling, is_extra)
        .await
    {
        tracing::warn!(player = player_id, npc_ls_id, err = %e, "SetNpcLs: DB persist failed");
        return;
    }
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    // Keep the in-memory CharaState in sync with the DB row. The zone-in
    // bundle's pearl re-emit (world_manager::send_zone_in_bundle) reads
    // `chara.npc_linkshells`, which is otherwise only populated at LOGIN.
    // Without this sync the re-emit restores the pearl after a relog but
    // NOT after a SAME-SESSION warp — and NewNpcLsMsg's ALERT glow is
    // immediately followed by a warp on the man0l1 Baderon beat
    // (DoZoneChange 133→133). The warp re-inits the client's
    // playerWork.npcLinkshellChat, the re-emit finds an empty in-memory
    // list and skips it, so the client's `isNpcLinkshellChatCalling()`
    // gate stays false and the NPC-linkshell read (the command's
    // `canFire`) never fires → the player can never read Baderon's
    // message → softlock. (Garlemald-Server #46.)
    {
        let mut c = handle.character.write().await;
        let zb = zero_based as u16;
        if let Some(e) = c
            .chara
            .npc_linkshells
            .iter_mut()
            .find(|e| e.npc_ls_id == zb)
        {
            e.is_calling = is_calling;
            e.is_extra = is_extra;
        } else {
            c.chara
                .npc_linkshells
                .push(crate::gamedata::NpcLinkshellEntry {
                    npc_ls_id: zb,
                    is_calling,
                    is_extra,
                });
        }
    }
    let Some(client) = world.client(handle.session_id).await else {
        return;
    };
    // Pearl glow — EXTRA-then-CALLING (C# Player.cs:2042-2045).
    let mut b = crate::packets::send::actor::ActorPropertyPacketBuilder::new(
        player_id,
        "playerWork/npcLinkshellChat",
    );
    b.add_byte(
        &format!("playerWork.npcLinkshellChatExtra[{zero_based}]"),
        is_extra as u8,
    );
    b.add_byte(
        &format!("playerWork.npcLinkshellChatCalling[{zero_based}]"),
        is_calling as u8,
    );
    for mut sub in b.done() {
        sub.set_target_id(handle.session_id);
        client.send_bytes(sub.to_bytes()).await;
    }
    // First-add "linkpearl obtained" toast.
    if !was_owned && (is_calling || is_extra) {
        let mut pkt = crate::packets::send::misc::build_text_sheet_no_source_auto(
            crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
            crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
            25118,
            crate::packets::send::misc::MESSAGE_TYPE_SYSTEM,
            &[common::luaparam::LuaParam::UInt32(npc_ls_id)],
            false,
        );
        pkt.set_target_id(handle.session_id);
        client.send_bytes(pkt.to_bytes()).await;
    }
}

/// `quest:NewNpcLsMsg(from)` → set the quest's npc-ls scratchpad (from +
/// msg_step=1) + persist + the 25119 "new message" toast.
pub(crate) async fn apply_quest_set_npc_ls_from(
    player_id: u32,
    quest_id: u32,
    from: u32,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let (slot, step) = {
        let mut c = handle.character.write().await;
        let Some(slot) = c.quest_journal.slot_of(quest_id) else {
            return;
        };
        let step = if let Some(q) = c.quest_journal.slots[slot].as_mut() {
            q.set_npc_ls_from(from);
            q.get_npc_ls_msg_step()
        } else {
            return;
        };
        (slot as i32, step)
    };
    if let Err(e) = db.save_quest_npc_ls(player_id, slot, from, step).await {
        tracing::warn!(player = player_id, quest = quest_id, from, err = %e, "QuestSetNpcLsFrom: DB persist failed");
    }
    send_npc_ls_glow(handle.session_id, from, world).await;
}

/// "A glow emanates from the <NPC linkshell> linkpearl." (25119)
async fn send_npc_ls_glow(session_id: u32, from: u32, world: &WorldManager) {
    let Some(client) = world.client(session_id).await else {
        return;
    };
    let mut pkt = crate::packets::send::misc::build_text_sheet_no_source_auto(
        crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
        crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
        25119,
        crate::packets::send::misc::MESSAGE_TYPE_SYSTEM,
        &[common::luaparam::LuaParam::UInt32(from)],
        false,
    );
    pkt.set_target_id(session_id);
    client.send_bytes(pkt.to_bytes()).await;
}

/// At login: say again that a linkpearl glows for each quest call the player
/// hasn't finished reading. Some quests move on only once it is read, and the
/// line that announced it is gone from the log after a relog.
pub(crate) async fn remind_unread_npc_ls_calls(
    session_id: u32,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.by_session(session_id).await else {
        return;
    };
    let mut from: Vec<u32> = handle
        .character
        .read()
        .await
        .quest_journal
        .slots
        .iter()
        .flatten()
        .map(|q| q.get_npc_ls_from())
        .filter(|&from| from != 0)
        .collect();
    from.sort_unstable();
    from.dedup();
    for from in from {
        send_npc_ls_glow(session_id, from, world).await;
    }
}

/// `quest:ReadNpcLsMsg()` — bump the message step + persist.
pub(crate) async fn apply_quest_increment_npc_ls_msg_step(
    player_id: u32,
    quest_id: u32,
    registry: &ActorRegistry,
    db: &Database,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let (slot, from, step) = {
        let mut c = handle.character.write().await;
        let Some(slot) = c.quest_journal.slot_of(quest_id) else {
            return;
        };
        let (from, step) = if let Some(q) = c.quest_journal.slots[slot].as_mut() {
            let step = q.inc_npc_ls_msg_step();
            (q.get_npc_ls_from(), step)
        } else {
            return;
        };
        (slot as i32, from, step)
    };
    if let Err(e) = db.save_quest_npc_ls(player_id, slot, from, step).await {
        tracing::warn!(player = player_id, quest = quest_id, err = %e, "QuestIncrementNpcLsMsgStep: DB persist failed");
    }
}

/// `quest:EndOfNpcLsMsgs()` — clear the npc-ls scratchpad + persist.
pub(crate) async fn apply_quest_clear_npc_ls(
    player_id: u32,
    quest_id: u32,
    registry: &ActorRegistry,
    db: &Database,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    let slot = {
        let mut c = handle.character.write().await;
        let Some(slot) = c.quest_journal.slot_of(quest_id) else {
            return;
        };
        if let Some(q) = c.quest_journal.slots[slot].as_mut() {
            q.clear_npc_ls();
        }
        slot as i32
    };
    if let Err(e) = db.save_quest_npc_ls(player_id, slot, 0, 0).await {
        tracing::warn!(player = player_id, quest = quest_id, err = %e, "QuestClearNpcLs: DB persist failed");
    }
}

/// Used by the `LC::WarpToPosition` arm above — quest `onPush` bounce
/// paths (`DoPlayerMoveInZone`) ride this.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply_warp_to_position_runtime(
    actor_id: u32,
    x: f32,
    y: f32,
    z: f32,
    rotation: f32,
    spawn_type: u8,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(actor_id).await else {
        tracing::debug!(actor = actor_id, "WarpToPosition: actor not in registry");
        return;
    };
    let session_id = handle.session_id;
    {
        let mut c = handle.character.write().await;
        c.base.position_x = x;
        c.base.position_y = y;
        c.base.position_z = z;
        c.base.rotation = rotation;
    }
    if let Some(mut session) = world.session(session_id).await {
        session.destination_x = x;
        session.destination_y = y;
        session.destination_z = z;
        session.destination_rot = rotation;
        session.destination_spawn_type = spawn_type;
        world.upsert_session(session).await;
    }
    if let Some(client) = world.client(session_id).await {
        let mut pkt = crate::packets::send::build_set_actor_position(
            actor_id,
            actor_id as i32,
            x,
            y,
            z,
            rotation,
            spawn_type.into(),
            false,
        );
        // Untargeted subpackets are dropped by the world-server proxy
        // fan-out (Garlemald-Server #28).
        pkt.set_target_id(session_id);
        client.send_bytes(pkt.to_bytes()).await;
        tracing::info!(
            actor = actor_id,
            x,
            y,
            z,
            rotation,
            spawn_type,
            "WarpToPosition (quest drain) applied + SetActorPosition emitted"
        );
    } else {
        tracing::debug!(
            actor = actor_id,
            "WarpToPosition (quest drain): no client handle — pose updated, no packet"
        );
    }
}

/// Graphic-only variant of [`broadcast_quest_enpc_update`] — re-emits the
/// head-marker (`SetActorQuestGraphic`) WITHOUT the SetEventStatus
/// overrides. Used by `apply_quest_update_enpcs`'s unchanged-entry
/// refresh: pmeteor's `QuestState.AddENpc` sends nothing for unchanged
/// registrations, so repeating the status overrides there diverges from
/// the reference — concretely it kept re-disabling the Ul'dah opening
/// stopper's own "exit"/"caution" push circles (registered with
/// `isPushEnabled=false` every sequence), undoing the spawn bundle's
/// per-condition defaults and letting the player walk out of the
/// Merchant Strip.
async fn broadcast_quest_enpc_graphic(
    player_id: u32,
    enpc: QuestEnpc,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(player_handle) = registry.get(player_id).await else {
        return;
    };
    let session_id = player_handle.session_id;
    if session_id == 0 {
        return;
    }
    if world.zone_in_deferred(session_id).await {
        return; // the pending zone-in bundle carries it (#348)
    }
    let Some(client) = world.client(session_id).await else {
        return;
    };
    // Same session-driven zone + private-area resolution as
    // `broadcast_quest_enpc_update` — the ActorHandle's zone_id is
    // frozen at registration.
    let (zone_id, requester_area) = match world.session(session_id).await {
        Some(s) if s.current_zone_id != 0 => (
            s.current_zone_id,
            s.current_private_area_name
                .clone()
                .map(|n| (n, s.current_private_area_level)),
        ),
        _ => (player_handle.zone_id, None),
    };
    let Some(npc_handle) = find_npc_by_class_id(
        registry,
        world,
        zone_id,
        enpc.actor_class_id,
        requester_area.as_ref(),
        Some(player_xz(&player_handle).await),
        quest_view(&player_handle).await.as_ref(),
    )
    .await
    else {
        return;
    };
    let (npc_actor_id, npc_xz) = {
        let c = npc_handle.character.read().await;
        (c.base.actor_id, (c.base.position_x, c.base.position_z))
    };
    // Not on the client yet: the stream sends it with this state. A
    // graphic for an actor the client doesn't have yet keeps that NPC's
    // marker off when it streams in, until a relog (#768).
    if world
        .enpc_update_must_wait(
            session_id,
            npc_actor_id,
            player_xz(&player_handle).await,
            npc_xz,
        )
        .await
    {
        return;
    }
    let mut graphic =
        crate::packets::send::build_set_actor_quest_graphic(npc_actor_id, enpc.quest_flag_type);
    graphic.set_target_id(player_id);
    client.send_bytes(graphic.to_bytes()).await;
}

pub(crate) async fn broadcast_quest_enpc_clear(
    player_id: u32,
    enpc: QuestEnpc,
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(player_handle) = registry.get(player_id).await else {
        return;
    };
    // Another active quest still sets this NPC: show its state, not a
    // blank one (#716). The merged state goes to the copy the player is
    // sent; any other copy on the client that is now hidden is cleared.
    let still_set = player_handle
        .character
        .read()
        .await
        .npc_marker(enpc.actor_class_id);
    let shown = match still_set {
        Some(merged) => broadcast_quest_enpc_update(player_id, merged, registry, world).await,
        None => None,
    };
    let session_id = player_handle.session_id;
    if session_id == 0 {
        return;
    }
    if world.zone_in_deferred(session_id).await {
        return; // the pending zone-in bundle carries it (#348)
    }
    let Some(client) = world.client(session_id).await else {
        return;
    };
    // Session-resolved zone + area (see broadcast_quest_enpc_update), and
    // the actors this client has.
    let Some(session) = world.session(session_id).await else {
        return;
    };
    let zone_id = match session.current_zone_id {
        0 => player_handle.zone_id,
        z => z,
    };
    let requester_area = session
        .current_private_area_name
        .clone()
        .filter(|_| session.current_zone_id != 0)
        .map(|n| (n, session.current_private_area_level));
    // The clear goes by what the client has, not by the quest view: the
    // step or quest that named this NPC is already gone from the journal,
    // so its quest cast counts as hidden, yet the actor stays on the
    // client until the player walks off (#1042). A copy the client
    // doesn't have needs nothing: it streams in at its class defaults,
    // which is what this clear sets (#768, launcher #71).
    let view = match still_set {
        Some(_) => quest_view(&player_handle).await,
        None => None,
    };
    for npc_handle in class_copies(
        registry,
        world,
        zone_id,
        enpc.actor_class_id,
        requester_area.as_ref(),
    )
    .await
    {
        let npc_actor_id = npc_handle.actor_id;
        if !session.actor_instance_list.contains(&npc_actor_id) || shown == Some(npc_actor_id) {
            continue;
        }
        // Still set by another quest: only hidden copies are cleared; a
        // copy the player is sent keeps what it shows.
        if still_set.is_some()
            && !view
                .as_ref()
                .is_some_and(|v| crate::quest_cast::hidden(npc_actor_id, v))
        {
            continue;
        }
        let conditions = npc_handle
            .character
            .read()
            .await
            .base
            .event_conditions
            .clone();
        // Back to exactly what a fresh spawn gives the NPC: talk, emote and
        // notice on, each push circle at its class default. A forced-off
        // talk silenced the NPC's own line, shop or guild menu until a zone
        // change (#1027); a forced-off push shut the player in the Waking
        // Sands (#781). Quest-only triggers default to off, so they still
        // switch off.
        let subpackets = crate::packets::send::actor::build_actor_default_event_status_packets(
            npc_actor_id,
            &conditions,
        );
        for mut sub in subpackets {
            // Same target_id requirement as `broadcast_quest_enpc_update`.
            sub.set_target_id(player_id);
            client.send_bytes(sub.to_bytes()).await;
        }
        let mut graphic = crate::packets::send::build_set_actor_quest_graphic(npc_actor_id, 0);
        graphic.set_target_id(player_id);
        client.send_bytes(graphic.to_bytes()).await;
    }
}

/// Every live NPC of `class_id` in the zone and its seamless partners that
/// a player in `requester_area` (or the zone root) could have: the root
/// copies and those in the same private area.
async fn class_copies(
    registry: &ActorRegistry,
    world: &WorldManager,
    zone_id: u32,
    class_id: u32,
    requester_area: Option<&(String, u32)>,
) -> Vec<ActorHandle> {
    let mut zones = vec![zone_id];
    if let Some(z) = world.zone(zone_id).await {
        let region_id = z.read().await.core.region_id as u32;
        zones.extend(world.seamless_partner_zones(region_id, zone_id).await);
    }
    let mut out = Vec::new();
    for zid in zones {
        for h in registry.actors_in_zone(zid).await {
            if h.character.read().await.chara.actor_class_id != class_id {
                continue;
            }
            let same_place = match (&h.private_area, requester_area) {
                (None, _) => true,
                (Some(npc_area), Some(req)) => npc_area.as_ref() == req,
                (Some(_), None) => false,
            };
            if same_place {
                out.push(h);
            }
        }
    }
    out
}

/// Resolve a quest ENPC by actor class id within a zone, preferring the
/// copy whose private-area pool matches the requesting player's routing.
/// Several city NPCs are seeded both at the zone root and inside a
/// `PrivateAreaMasterPast` phase under the same class id (Baderon,
/// Momodi, Miounne, …) — without the area preference this pick was
/// HashMap-iteration-order nondeterministic, and a broadcast bound to
/// the copy the client never spawned is silently dropped. Falls back to
/// a zone-root copy when the player's area has none (private-area player
/// whose quest NPC only exists at the root). (Garlemald-Server #28.)
pub(crate) async fn find_npc_by_class_id(
    registry: &ActorRegistry,
    world: &WorldManager,
    zone_id: u32,
    class_id: u32,
    requester_area: Option<&(String, u32)>,
    near: Option<(f32, f32)>,
    viewer: Option<&crate::quest_cast::QuestView>,
) -> Option<ActorHandle> {
    // Search the session zone first, then its seamless partner zones. Split
    // towns (Gridania 155/206, Limsa 133/230) seed each half's NPCs in its
    // OWN zone but share one coordinate space, so a player whose session sits
    // in one half must still resolve a quest ENPC seeded in the partner half
    // — e.g. LNC-guild Willelda/Burchard live in 206 while the 155-session
    // player stands at the (206) guild, and a mid-scene marker move (SEQ_080
    // Willelda → SEQ_085 Burchard) re-broadcasts with no re-stream to ride the
    // spawn overlay. Mirrors `partner_zone_actors_around`. (Garlemald-Server #41.)
    //
    // One area can hold several copies of a class: zone 209's
    // PrivateAreaMasterPast 5 seats Niellefresne in both Man0u1's
    // Coliseum echo and Man2u0's sickroom. With `near` (the player's x/z)
    // the closest copy wins, so the marker lands on the one in front of
    // the player.
    //
    // With `viewer` (the player's quest view), a copy of quest cast that
    // player isn't sent is never picked (#1042): Cid on the Royal
    // Promenade is Gc?105/106's, and a Com0u6 player standing beside him
    // must get the marker on the landing's Cid, not an update for an
    // actor their client doesn't have (launcher #71).
    let mut zones = vec![zone_id];
    if let Some(z) = world.zone(zone_id).await {
        let region_id = z.read().await.core.region_id as u32;
        zones.extend(world.seamless_partner_zones(region_id, zone_id).await);
    }
    let mut area_match: Option<(f32, ActorHandle)> = None;
    let mut root_match: Option<(f32, ActorHandle)> = None;
    for zid in zones {
        for h in registry.actors_in_zone(zid).await {
            let (matches, x, z) = {
                let c = h.character.read().await;
                (
                    c.chara.actor_class_id == class_id,
                    c.base.position_x,
                    c.base.position_z,
                )
            };
            if !matches || viewer.is_some_and(|v| crate::quest_cast::hidden(h.actor_id, v)) {
                continue;
            }
            let dist = near.map_or(0.0, |(px, pz)| (x - px).powi(2) + (z - pz).powi(2));
            let slot = match (&h.private_area, requester_area) {
                (Some(npc_area), Some(req)) if npc_area.as_ref() == req => &mut area_match,
                (None, None) => &mut area_match,
                // Root copy — keep as fallback for a private-area player.
                (None, Some(_)) => &mut root_match,
                _ => continue,
            };
            if slot.as_ref().is_none_or(|(best, _)| dist < *best) {
                *slot = Some((dist, h));
            }
            if near.is_none() && area_match.is_some() {
                return area_match.map(|(_, h)| h);
            }
        }
    }
    area_match.or(root_match).map(|(_, h)| h)
}

/// The player's quest view, for leaving out quest cast they aren't sent
/// (None while no live actor carries gates).
pub(crate) async fn quest_view(handle: &ActorHandle) -> Option<crate::quest_cast::QuestView> {
    if !crate::quest_cast::any_tagged() {
        return None;
    }
    Some(crate::quest_cast::QuestView::of(
        &handle.character.read().await.quest_journal,
    ))
}

/// The player's x/z, for picking the nearest of several same-class NPCs.
pub(crate) async fn player_xz(handle: &ActorHandle) -> (f32, f32) {
    let c = handle.character.read().await;
    (c.base.position_x, c.base.position_z)
}

// ---------------------------------------------------------------------------
// Cross-script quest dispatch — `quest:OnNotice(player)` triggered from a
// director script (`AfterQuestWarpDirector` et al.) routes through this
// helper so the target quest's `onNotice(player, quest, target)` hook
// fires with full command-drain support (unlike `fire_quest_hook` which
// only drains a narrow subset).
// ---------------------------------------------------------------------------

/// Dispatch a `quest:OnNotice(player)` call: look up the target quest's
/// script, build a fresh player snapshot + quest handle, invoke
/// `onNotice(player, quest, target)` via `spawn_blocking`, and drain any
/// emitted `LuaCommand`s through `apply_runtime_lua_commands` so scripted
/// side effects (flag flips, sequence starts, ENPC registration) land
/// after the cross-script hop.
///
/// No-ops quietly if:
/// * the player isn't in the registry,
/// * the player doesn't actually hold the quest (director may have
///   fired us after the quest was abandoned mid-zone-change),
/// * the quest id isn't in the catalog (no className → no script path),
/// * or the script file is missing on disk.
///
/// The `target` arg is fired as `nil` — mirroring how the C# LuaEngine
/// surfaces an unsupplied `triggerName` when directors call
/// `quest:OnNotice(player)` with just one arg.
pub async fn apply_quest_on_notice(
    player_id: u32,
    quest_id: u32,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    let Some(lua) = lua else {
        tracing::debug!(
            player = player_id,
            quest = quest_id,
            "quest:OnNotice dropped — no LuaEngine handle",
        );
        return;
    };
    let Some(handle) = registry.get(player_id).await else {
        tracing::debug!(
            player = player_id,
            quest = quest_id,
            "quest:OnNotice skipped — player not in registry",
        );
        return;
    };
    if !matches!(handle.kind, ActorKindTag::Player) {
        tracing::debug!(
            player = player_id,
            quest = quest_id,
            kind = ?handle.kind,
            "quest:OnNotice skipped — actor handle is not a Player",
        );
        return;
    }
    let Some(script_name) = lua.catalogs().quest_script_name(quest_id) else {
        tracing::debug!(
            player = player_id,
            quest = quest_id,
            "quest:OnNotice skipped — quest id not in catalog",
        );
        return;
    };
    tracing::debug!(
        player = player_id,
        quest = quest_id,
        script = %script_name,
        "quest:OnNotice — passed guards, running hook",
    );
    let script_path = lua.resolver().quest(&script_name);
    if !script_path.exists() {
        tracing::debug!(
            player = player_id,
            quest = quest_id,
            script = %script_path.display(),
            "quest:OnNotice skipped — script file missing",
        );
        return;
    }

    let (snapshot, quest_handle) = {
        let c = handle.character.read().await;
        if !c.quest_journal.has(quest_id) {
            tracing::debug!(
                player = player_id,
                quest = quest_id,
                "quest:OnNotice skipped — player no longer holds quest",
            );
            return;
        }
        let snap = crate::lua::userdata::PlayerSnapshot {
            actor_id: c.base.actor_id,
            name: c.base.actor_name.clone(),
            zone_id: c.base.zone_id,
            pos: (c.base.position_x, c.base.position_y, c.base.position_z),
            rotation: c.base.rotation,
            state: c.base.current_main_state,
            hp: c.chara.hp,
            max_hp: c.chara.max_hp,
            mp: c.chara.mp,
            max_mp: c.chara.max_mp,
            tp: c.chara.tp,
            current_gil: c.chara.gil.max(0) as u32,
            // Class, level and Grand Company standing: quest rewards
            // (`AddExp` on `state_mainSkill[0]`) and company gates read them.
            current_class: c.chara.class.max(0) as u8,
            current_level: c.chara.level,
            current_job: c.chara.current_job as u8,
            gc_current: c.chara.gc_current,
            faction_credits: c.chara.faction_credits,
            anima: c.chara.anima_now(),
            leve_allowances: c.chara.leve_allowances_now(),
            bonus_points: c.chara.current_bonus_points(),
            gc_rank_limsa: c.chara.gc_rank_limsa,
            gc_rank_gridania: c.chara.gc_rank_gridania,
            gc_rank_uldah: c.chara.gc_rank_uldah,
            active_quests: c
                .quest_journal
                .slots
                .iter()
                .flatten()
                .map(|q| q.quest_id())
                .collect(),
            active_quest_states: c
                .quest_journal
                .slots
                .iter()
                .flatten()
                .map(|q| crate::lua::QuestStateSnapshot {
                    quest_id: q.quest_id(),
                    sequence: q.get_sequence(),
                    flags: q.get_flags(),
                    counters: [
                        q.get_counter(0),
                        q.get_counter(1),
                        q.get_counter(2),
                        q.get_counter(3),
                    ],
                    npc_ls_from: q.get_npc_ls_from(),
                    npc_ls_msg_step: q.get_npc_ls_msg_step(),
                })
                .collect(),
            completed_quests: c.quest_journal.iter_completed().collect(),
            ..Default::default()
        };
        let q = c
            .quest_journal
            .get(quest_id)
            .expect("quest_journal.has is true");
        let quest_handle = crate::lua::LuaQuestHandle {
            player_id: snap.actor_id,
            quest_id,
            has_quest: true,
            sequence: q.get_sequence(),
            flags: q.get_flags(),
            counters: [
                q.get_counter(0),
                q.get_counter(1),
                q.get_counter(2),
                q.get_counter(3),
            ],
            npc_ls_from: q.get_npc_ls_from(),
            npc_ls_msg_step: q.get_npc_ls_msg_step(),
            queue: crate::lua::command::CommandQueue::new(),
        };
        (snap, quest_handle)
    };

    let engine_clone = lua.clone();
    let script_path_clone = script_path.clone();
    let result = tokio::task::spawn_blocking(move || {
        engine_clone.call_quest_hook(
            &script_path_clone,
            "onNotice",
            snapshot,
            quest_handle,
            Vec::new(),
        )
    })
    .await;

    let result = match result {
        Ok(r) => r,
        Err(join_err) => {
            tracing::warn!(
                error = %join_err,
                quest = quest_id,
                "quest:OnNotice dispatch panicked",
            );
            return;
        }
    };
    if let Some(e) = result.error {
        // warn — same tripwire rationale as the onTalk site (#46).
        tracing::warn!(
            error = %e,
            quest = quest_id,
            "quest:OnNotice errored",
        );
    }
    if !result.commands.is_empty() {
        // The quest's `onNotice` hook is what kicks the per-city intro
        // cutscene — `callClientFunction(player, "delegateEvent", player,
        // quest, "processTtrNomal001withHQ")` becomes a
        // `LuaCommand::RunEventFunction` and `player:EndEvent()` becomes
        // a `LuaCommand::EndEvent`. Both are event-flavoured: they have
        // no arm in `apply_runtime_lua_command` and would be silently
        // logged as "unhandled" — the cutscene packets would never reach
        // the client and the player would sit at "Now Loading" forever.
        // Translate them into the EventOutbox first (using the player's
        // EventSession for the in-flight event_owner / event_name /
        // event_type that the bridge needs), drain through
        // `dispatch_event_event` to actually emit the
        // `RunEventFunctionPacket` / `EndEventPacket`, then fall through
        // to the runtime apply for non-event commands. Mirrors the
        // pattern in `event::dispatcher::dispatch_director_event_started`.
        let event_session_snapshot = {
            let c = handle.character.read().await;
            c.event_session.clone()
        };
        let mut outbox = crate::event::outbox::EventOutbox::new();
        crate::event::lua_bridge::translate_lua_commands_into_outbox(
            &result.commands,
            &event_session_snapshot,
            &mut outbox,
        );
        for e in outbox.drain() {
            // Box::pin matches the recursion-guard already used below.
            Box::pin(crate::event::dispatcher::dispatch_event_event(
                &e,
                registry,
                world,
                db,
                Some(lua),
            ))
            .await;
        }

        // `apply_runtime_lua_commands` → ... → `apply_quest_on_notice`
        // is a potential recursion cycle (an `onNotice` hook could emit
        // another `QuestOnNotice`). Box the future so the compiler
        // doesn't need a statically-known size.
        Box::pin(apply_runtime_lua_commands(
            result.commands,
            registry,
            db,
            world,
            Some(lua),
        ))
        .await;

        // The opening-cutscene hook (e.g. `man0g0.lua::onNotice`) runs:
        //
        //     callClientFunction(player, "delegateEvent", player, quest,
        //                        "processTtrNomal001withHQ")
        //     player:EndEvent()
        //     quest:UpdateENPCs()
        //
        // `callClientFunction` (scripts/lua/global.lua) does
        // `coroutine.yield("_WAIT_EVENT", player)`, so the coroutine parks
        // after emitting just the `RunEventFunction` (0x0130) above. The
        // remaining lines — `player:EndEvent()` (0x0131, which frees the
        // client from event-locked state) and `quest:UpdateENPCs()` — must
        // run ONLY after the client has finished playing the cinematic.
        // The 1.x client signals completion with an `EventUpdate` (0x012E),
        // which `handle_event_update` → `dispatch_event_updated_drain` →
        // `fire_player_event_and_drain` uses to resume this parked coroutine
        // (the player-0 bare-string park is picked up by that path's
        // `take_event(0)` fallback). This mirrors Meteor's
        // `LuaEngine.OnEventUpdate` (`Map Server/Lua/LuaEngine.cs`).
        //
        // We deliberately DO NOT auto-fire the parked coroutine here. A
        // previous version did — to dodge a hang back when the `target_id`
        // bug made the client ignore event subpackets and never send the
        // `EventUpdate` — but that emitted `EndEvent` in the same pass as
        // `RunEventFunction`, tearing the event down mid-cinematic and
        // crashing the client at the dialog center→top-left handoff, before
        // movement control was granted. With `target_id` now set to the
        // player (see `set_target_id` in event/dispatcher.rs) the client
        // receives the cutscene and drives the resume itself, so leaving the
        // coroutine parked is both correct and necessary.
    }
}

/// Proximity-push dispatcher: walk the player's active quests, find
/// any push-enabled ENPC the quest registered via `quest:SetENpc(...,
/// canPush=true)`, look up its actor in the same zone, compute the
/// distance to the player, and if it's inside the trigger radius fire
/// `onPush(player, quest, npc)` once. The hook's emitted commands
/// (typically `callClientFunction("delegateEvent", "processTtr...") +
/// player:EndEvent()`) flow through the same EventOutbox bridge that
/// `talkto` uses.
///
/// Tracking the already-fired pushes lives on the per-quest
/// `QuestState::recently_pushed` set: without it, the hook would re-
/// fire on every inbound `0x00CA UpdatePlayerPosition` packet (~3 per
/// second), spamming the client with the same cutscene call. The set
/// is cleared on every `begin_sequence_swap` so a new sequence can
/// re-arm pushes for the same NPCs.
///
/// Trigger radius is hardcoded at 3.0 world units — matches the
/// 1.x-era retail observed value (most NPC-side `pushOffsetXZ` values
/// in the spawn data sit between 2 and 4 units).
#[allow(clippy::too_many_arguments)]
pub async fn check_quest_proximity_pushes(
    player_id: u32,
    pos: (f32, f32, f32),
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    let Some(lua) = lua else { return };
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    if !matches!(handle.kind, ActorKindTag::Player) {
        return;
    }

    // Snapshot the (quest_id, push-enabled class_ids, recently_pushed
    // set) tuples so we can iterate without holding the character
    // write lock across `await` points.
    let quest_pushes: Vec<(u32, Vec<u32>)> = {
        let c = handle.character.read().await;
        c.quest_journal
            .slots
            .iter()
            .flatten()
            .map(|q| {
                let to_check: Vec<u32> = q
                    .state
                    .current
                    .values()
                    .filter(|e| {
                        e.is_push_enabled && !q.state.recently_pushed.contains(&e.actor_class_id)
                    })
                    .map(|e| e.actor_class_id)
                    .collect();
                (q.quest_id(), to_check)
            })
            .filter(|(_, v)| !v.is_empty())
            .collect()
    };
    if quest_pushes.is_empty() {
        return;
    }

    let zone_id = {
        let c = handle.character.read().await;
        c.base.zone_id
    };
    let zone_actors = registry.actors_in_zone(zone_id).await;

    const TRIGGER_RADIUS: f32 = 3.0;
    let trigger_radius_sq = TRIGGER_RADIUS * TRIGGER_RADIUS;

    for (quest_id, class_ids) in quest_pushes {
        for class_id in class_ids {
            // Find the NPC's live actor in this zone with matching class.
            let mut npc_handle = None;
            for h in &zone_actors {
                let m = {
                    let c = h.character.read().await;
                    c.chara.actor_class_id == class_id
                };
                if m {
                    npc_handle = Some(h.clone());
                    break;
                }
            }
            let Some(npc_handle) = npc_handle else {
                continue;
            };

            let npc_spec = {
                let c = npc_handle.character.read().await;
                let dx = pos.0 - c.base.position_x;
                let dz = pos.2 - c.base.position_z;
                let dist_sq = dx * dx + dz * dz;
                // Per-class circle radius from the parsed event
                // conditions — the client arms its pushDefault circle
                // with this exact value (the Carline Canopy exit is
                // r=6.0), so a flat 3.0 server gate rejects pushes the
                // client legitimately fired from 3-6y out. (#28, req 4.)
                let class_radius_sq = c
                    .base
                    .event_conditions
                    .push_circle
                    .iter()
                    .map(|pc| pc.radius * pc.radius)
                    .fold(trigger_radius_sq, f32::max);
                if dist_sq > class_radius_sq {
                    continue;
                }
                crate::lua::LuaNpcSpec {
                    actor_id: c.base.actor_id,
                    name: c.base.actor_name.clone(),
                    class_name: c.base.class_name.clone(),
                    class_path: c.base.class_path.clone(),
                    unique_id: String::new(),
                    zone_id: c.base.zone_id,
                    zone_name: String::new(),
                    state: c.base.current_main_state,
                    pos: (c.base.position_x, c.base.position_y, c.base.position_z),
                    rotation: c.base.rotation,
                    actor_class_id: c.chara.actor_class_id,
                    quest_graphic: 0,
                }
            };

            // Mark as pushed BEFORE firing the hook — if the hook
            // somehow re-enters this path (recursive event dispatch),
            // we don't want a double-fire.
            {
                let mut c = handle.character.write().await;
                if let Some(q) = c.quest_journal.get_mut(quest_id) {
                    q.state.recently_pushed.insert(class_id);
                }
            }

            tracing::info!(
                player = player_id,
                quest = quest_id,
                npc_class = class_id,
                "proximity push triggered",
            );

            fire_quest_on_push_via_command(
                &handle,
                quest_id,
                npc_spec,
                registry,
                db,
                world,
                Some(lua),
            )
            .await;
        }
    }
}

/// Proximity-push dispatcher (KickEvent variant). Walks the player's
/// active quests, finds any push-enabled ENPC inside trigger radius,
/// and emits `KickEventPacket("pushDefault", owner=npc_actor_id,
/// type=2)` directly to the client. The 1.x client responds with an
/// `EventStart(eventType=2, owner=npc)` which lands in
/// `processor::handle_event_start` — that handler sets up the
/// player's `EventSession` (owner / event_name / event_type) and runs
/// the per-quest `onPush` fan-out within that active context, so the
/// resulting `RunEventFunction` packet from the script's
/// `callClientFunction(...)` carries the correct event-routing fields.
///
/// Same per-actor-class debouncing as the older
/// `check_quest_proximity_pushes` (via `QuestState::recently_pushed`)
/// so we don't spam KickEvent on every position update inside the
/// trigger radius.
pub async fn kick_quest_proximity_pushes(
    player_id: u32,
    session_id: u32,
    pos: (f32, f32, f32),
    registry: &ActorRegistry,
    world: &WorldManager,
) {
    let Some(handle) = registry.get(player_id).await else {
        return;
    };
    if !matches!(handle.kind, ActorKindTag::Player) {
        return;
    }
    let Some(client) = world.client(session_id).await else {
        return;
    };

    // Snapshot the (quest_id, push-enabled class_ids) tuples. Filter
    // out class ids that already fired this sequence — without this
    // the trigger re-fires every ~350ms while the player sits inside
    // the radius.
    #[allow(clippy::type_complexity)]
    let (quest_pushes, journal_summary): (Vec<(u32, Vec<u32>)>, Vec<(u32, usize, usize)>) = {
        let c = handle.character.read().await;
        let pushes: Vec<(u32, Vec<u32>)> = c
            .quest_journal
            .slots
            .iter()
            .flatten()
            .map(|q| {
                let to_check: Vec<u32> = q
                    .state
                    .current
                    .values()
                    .filter(|e| {
                        e.is_push_enabled && !q.state.recently_pushed.contains(&e.actor_class_id)
                    })
                    .map(|e| e.actor_class_id)
                    .collect();
                (q.quest_id(), to_check)
            })
            .filter(|(_, v)| !v.is_empty())
            .collect();
        let summary: Vec<(u32, usize, usize)> = c
            .quest_journal
            .slots
            .iter()
            .flatten()
            .map(|q| {
                let push_enabled = q
                    .state
                    .current
                    .values()
                    .filter(|e| e.is_push_enabled)
                    .count();
                (q.quest_id(), q.state.current.len(), push_enabled)
            })
            .collect();
        (pushes, summary)
    };
    if quest_pushes.is_empty() {
        if !journal_summary.is_empty() {
            // Throttle: only log every Nth call so we don't spam.
            use std::sync::atomic::{AtomicU32, Ordering};
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            if n.is_multiple_of(30) {
                tracing::info!(
                    player = player_id,
                    journal = ?journal_summary,
                    "proximity push: nothing to check (no push-enabled, un-fired ENPCs)",
                );
            }
        }
        return;
    }
    tracing::info!(
        player = player_id,
        pos = ?pos,
        quest_pushes = ?quest_pushes,
        "proximity push: walking active push-enabled NPCs",
    );

    let zone_id = {
        let c = handle.character.read().await;
        c.base.zone_id
    };
    let zone_actors = registry.actors_in_zone(zone_id).await;

    const TRIGGER_RADIUS: f32 = 3.0;
    let trigger_radius_sq = TRIGGER_RADIUS * TRIGGER_RADIUS;

    for (quest_id, class_ids) in quest_pushes {
        for class_id in class_ids {
            // Find the NPC's live actor in this zone with matching class.
            let mut npc_handle = None;
            for h in &zone_actors {
                let m = {
                    let c = h.character.read().await;
                    c.chara.actor_class_id == class_id
                };
                if m {
                    npc_handle = Some(h.clone());
                    break;
                }
            }
            let Some(npc_handle) = npc_handle else {
                continue;
            };

            let npc_actor_id = {
                let c = npc_handle.character.read().await;
                let dx = pos.0 - c.base.position_x;
                let dz = pos.2 - c.base.position_z;
                let dist_sq = dx * dx + dz * dz;
                // Per-class circle radius (see check_quest_proximity_pushes).
                let class_radius_sq = c
                    .base
                    .event_conditions
                    .push_circle
                    .iter()
                    .map(|pc| pc.radius * pc.radius)
                    .fold(trigger_radius_sq, f32::max);
                if dist_sq > class_radius_sq {
                    continue;
                }
                c.base.actor_id
            };

            // Mark as pushed BEFORE firing so a re-entrant position-
            // update inside the radius doesn't double-kick.
            {
                let mut c = handle.character.write().await;
                if let Some(q) = c.quest_journal.get_mut(quest_id) {
                    q.state.recently_pushed.insert(class_id);
                }
            }

            tracing::info!(
                player = player_id,
                quest = quest_id,
                npc_class = class_id,
                npc_actor = format!("0x{:08X}", npc_actor_id),
                "proximity push: kicking pushDefault on client",
            );

            // Build + send `KickEventPacket("pushDefault", owner=npc,
            // event_type=2)`. Server-side `EventSession` is left alone —
            // the client's reply EventStart(eventType=2) is what
            // populates it via `processor::handle_event_start`.
            let mut sub = crate::packets::send::events::build_kick_event(
                player_id,
                npc_actor_id,
                "pushDefault",
                2,
                &[],
            );
            sub.set_target_id(player_id);
            client.send_bytes(sub.to_bytes()).await;
        }
    }
}

/// Fire a quest's `onPush(player, quest, npc)` hook. Mirrors
/// `fire_quest_on_talk_via_command` exactly — the only difference is
/// the hook name. Both run the script, bridge event-flavoured
/// commands into the EventOutbox, drain the rest via runtime apply,
/// and auto-resume any `_WAIT_EVENT`-parked coroutine so
/// `player:EndEvent()` after `callClientFunction` doesn't stall.
#[allow(clippy::too_many_arguments)]
pub async fn fire_quest_on_push_via_command(
    handle: &ActorHandle,
    quest_id: u32,
    npc_spec: crate::lua::LuaNpcSpec,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    fire_quest_npc_hook_via_command(
        handle, quest_id, "onPush", npc_spec, registry, db, world, lua,
    )
    .await;
}

/// Shared backend for `fire_quest_on_talk_via_command` and
/// `fire_quest_on_push_via_command` — runs the named hook with a
/// `(player, quest, npc)` arg list and drains commands through the
/// event-outbox + runtime-apply pipelines. Auto-resumes parked
/// `_WAIT_EVENT` coroutines.
#[allow(clippy::too_many_arguments)]
async fn fire_quest_npc_hook_via_command(
    handle: &ActorHandle,
    quest_id: u32,
    hook_name: &'static str,
    npc_spec: crate::lua::LuaNpcSpec,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    let Some(lua) = lua else { return };
    if !matches!(handle.kind, ActorKindTag::Player) {
        return;
    }
    let Some(script_name) = lua.catalogs().quest_script_name(quest_id) else {
        return;
    };
    let script_path = lua.resolver().quest(&script_name);
    if !script_path.exists() {
        return;
    }

    let (snapshot, quest_handle) = {
        let c = handle.character.read().await;
        if !c.quest_journal.has(quest_id) {
            return;
        }
        let snap = crate::lua::userdata::PlayerSnapshot {
            actor_id: c.base.actor_id,
            name: c.base.actor_name.clone(),
            zone_id: c.base.zone_id,
            pos: (c.base.position_x, c.base.position_y, c.base.position_z),
            rotation: c.base.rotation,
            state: c.base.current_main_state,
            hp: c.chara.hp,
            max_hp: c.chara.max_hp,
            mp: c.chara.mp,
            max_mp: c.chara.max_mp,
            tp: c.chara.tp,
            current_gil: c.chara.gil.max(0) as u32,
            // Class, level and Grand Company standing: quest rewards
            // (`AddExp` on `state_mainSkill[0]`) and company gates read them.
            current_class: c.chara.class.max(0) as u8,
            current_level: c.chara.level,
            current_job: c.chara.current_job as u8,
            gc_current: c.chara.gc_current,
            faction_credits: c.chara.faction_credits,
            anima: c.chara.anima_now(),
            leve_allowances: c.chara.leve_allowances_now(),
            bonus_points: c.chara.current_bonus_points(),
            gc_rank_limsa: c.chara.gc_rank_limsa,
            gc_rank_gridania: c.chara.gc_rank_gridania,
            gc_rank_uldah: c.chara.gc_rank_uldah,
            active_quests: c
                .quest_journal
                .slots
                .iter()
                .flatten()
                .map(|q| q.quest_id())
                .collect(),
            active_quest_states: c
                .quest_journal
                .slots
                .iter()
                .flatten()
                .map(|q| crate::lua::QuestStateSnapshot {
                    quest_id: q.quest_id(),
                    sequence: q.get_sequence(),
                    flags: q.get_flags(),
                    counters: [
                        q.get_counter(0),
                        q.get_counter(1),
                        q.get_counter(2),
                        q.get_counter(3),
                    ],
                    npc_ls_from: q.get_npc_ls_from(),
                    npc_ls_msg_step: q.get_npc_ls_msg_step(),
                })
                .collect(),
            completed_quests: c.quest_journal.iter_completed().collect(),
            ..Default::default()
        };
        let q = c.quest_journal.get(quest_id).expect("has");
        let qh = crate::lua::LuaQuestHandle {
            player_id: snap.actor_id,
            quest_id,
            has_quest: true,
            sequence: q.get_sequence(),
            flags: q.get_flags(),
            counters: [
                q.get_counter(0),
                q.get_counter(1),
                q.get_counter(2),
                q.get_counter(3),
            ],
            npc_ls_from: q.get_npc_ls_from(),
            npc_ls_msg_step: q.get_npc_ls_msg_step(),
            queue: crate::lua::command::CommandQueue::new(),
        };
        (snap, qh)
    };

    // Reset the server-side `EventSession` to its zero / no-event
    // state before running the Lua hook. Without this, `EventSession`
    // still carries the previous event's `current_event_owner`,
    // `current_event_name` (e.g. `"noticeEvent"` from the
    // OpeningDirector login cinematic) and `current_event_type`,
    // because retail-shaped `LuaCommand::EndEvent` only dispatches an
    // `EndEventPacket` to the client — it never calls
    // `EventSession::end_event` server-side, so the server's view of
    // "what event is active" never gets cleared.
    //
    // Concretely: the next `callClientFunction` from the Lua hook
    // produces a `RunEventFunction` packet whose owner /
    // event_name / event_type are inherited from that stale session.
    // The client has already torn the prior event down (it received
    // the EndEvent packet), so it sees a `RunEventFunction` for an
    // event it doesn't think exists and silently drops it — visible
    // symptom: walking into Rostnsthal's push radius after the
    // opening cinematic does nothing on screen, even though the
    // server-side proximity dispatcher fires and the 712-byte packet
    // is on the wire.
    //
    // Zeroing the session — `(owner=0, name="", type=0)` — mirrors
    // how `EventSession::end_event` would have left it, and matches
    // the working "no cinematic enabled" baseline from earlier in
    // this session, where the proximity push's `RunEventFunction`
    // packet went out with owner=0 / event_name="" and the client
    // accepted it as a free-form scripted call.
    {
        let mut c = handle.character.write().await;
        c.event_session.current_event_owner = 0;
        c.event_session.current_event_name.clear();
        c.event_session.current_event_type = 0;
    }

    let lua_clone = lua.clone();
    let extra = vec![crate::lua::QuestHookArg::Npc(npc_spec)];
    let result = tokio::task::spawn_blocking(move || {
        lua_clone.call_quest_hook(&script_path, hook_name, snapshot, quest_handle, extra)
    })
    .await;
    let result = match result {
        Ok(r) => r,
        Err(join_err) => {
            tracing::warn!(error = %join_err, quest = quest_id, hook = hook_name, "panicked");
            return;
        }
    };
    if let Some(e) = result.error {
        // warn — same tripwire rationale as the onTalk site (#46).
        tracing::warn!(error = %e, quest = quest_id, hook = hook_name, "errored");
    }
    if result.commands.is_empty() {
        return;
    }

    let event_session_snapshot = {
        let c = handle.character.read().await;
        c.event_session.clone()
    };
    let mut outbox = crate::event::outbox::EventOutbox::new();
    crate::event::lua_bridge::translate_lua_commands_into_outbox(
        &result.commands,
        &event_session_snapshot,
        &mut outbox,
    );
    for e in outbox.drain() {
        Box::pin(crate::event::dispatcher::dispatch_event_event(
            &e,
            registry,
            world,
            db,
            Some(lua),
        ))
        .await;
    }
    Box::pin(apply_runtime_lua_commands(
        result.commands,
        registry,
        db,
        world,
        Some(lua),
    ))
    .await;

    // Auto-resume parked `_WAIT_EVENT` coroutine.
    let player_id = handle.actor_id;
    if let Some(after) = lua.fire_player_event_and_drain(player_id, &[])
        && !after.is_empty()
    {
        let session_after = {
            let c = handle.character.read().await;
            c.event_session.clone()
        };
        let mut outbox = crate::event::outbox::EventOutbox::new();
        crate::event::lua_bridge::translate_lua_commands_into_outbox(
            &after,
            &session_after,
            &mut outbox,
        );
        for e in outbox.drain() {
            Box::pin(crate::event::dispatcher::dispatch_event_event(
                &e,
                registry,
                world,
                db,
                Some(lua),
            ))
            .await;
        }
        Box::pin(apply_runtime_lua_commands(
            after,
            registry,
            db,
            world,
            Some(lua),
        ))
        .await;
    }
}

/// Fire a quest's `onTalk(player, quest, npc)` hook on behalf of an
/// out-of-band caller (currently the GM `talkto` command). Mirrors
/// `PacketProcessor::fire_quest_hook` + the EventOutbox bridge step
/// from `apply_quest_on_notice`: runs the hook, translates the
/// event-flavoured commands (RunEventFunction / EndEvent / KickEvent)
/// into the outbox so their packets actually reach the client, then
/// falls through to `apply_runtime_lua_commands` for the rest.
///
/// Without this, `talkto` only fires `EventStarted` against the NPC's
/// class script, and the actual cutscene-driving lines in
/// `man0l0.lua::seq000_onTalk` (the ROSTNSTHAL branch that calls
/// `processTtrNomal003`) never run.
#[allow(clippy::too_many_arguments)]
pub async fn fire_quest_on_talk_via_command(
    handle: &ActorHandle,
    quest_id: u32,
    npc_spec: crate::lua::LuaNpcSpec,
    registry: &ActorRegistry,
    db: &Database,
    world: &WorldManager,
    lua: Option<&Arc<LuaEngine>>,
) {
    let Some(lua) = lua else { return };
    if !matches!(handle.kind, ActorKindTag::Player) {
        return;
    }
    let Some(script_name) = lua.catalogs().quest_script_name(quest_id) else {
        return;
    };
    let script_path = lua.resolver().quest(&script_name);
    if !script_path.exists() {
        return;
    }

    let (snapshot, quest_handle) = {
        let c = handle.character.read().await;
        if !c.quest_journal.has(quest_id) {
            return;
        }
        let snap = crate::lua::userdata::PlayerSnapshot {
            actor_id: c.base.actor_id,
            name: c.base.actor_name.clone(),
            zone_id: c.base.zone_id,
            pos: (c.base.position_x, c.base.position_y, c.base.position_z),
            rotation: c.base.rotation,
            state: c.base.current_main_state,
            hp: c.chara.hp,
            max_hp: c.chara.max_hp,
            mp: c.chara.mp,
            max_mp: c.chara.max_mp,
            tp: c.chara.tp,
            current_gil: c.chara.gil.max(0) as u32,
            // Class, level and Grand Company standing: quest rewards
            // (`AddExp` on `state_mainSkill[0]`) and company gates read them.
            current_class: c.chara.class.max(0) as u8,
            current_level: c.chara.level,
            current_job: c.chara.current_job as u8,
            gc_current: c.chara.gc_current,
            faction_credits: c.chara.faction_credits,
            anima: c.chara.anima_now(),
            leve_allowances: c.chara.leve_allowances_now(),
            bonus_points: c.chara.current_bonus_points(),
            gc_rank_limsa: c.chara.gc_rank_limsa,
            gc_rank_gridania: c.chara.gc_rank_gridania,
            gc_rank_uldah: c.chara.gc_rank_uldah,
            active_quests: c
                .quest_journal
                .slots
                .iter()
                .flatten()
                .map(|q| q.quest_id())
                .collect(),
            active_quest_states: c
                .quest_journal
                .slots
                .iter()
                .flatten()
                .map(|q| crate::lua::QuestStateSnapshot {
                    quest_id: q.quest_id(),
                    sequence: q.get_sequence(),
                    flags: q.get_flags(),
                    counters: [
                        q.get_counter(0),
                        q.get_counter(1),
                        q.get_counter(2),
                        q.get_counter(3),
                    ],
                    npc_ls_from: q.get_npc_ls_from(),
                    npc_ls_msg_step: q.get_npc_ls_msg_step(),
                })
                .collect(),
            completed_quests: c.quest_journal.iter_completed().collect(),
            ..Default::default()
        };
        let q = c
            .quest_journal
            .get(quest_id)
            .expect("has(quest_id) is true");
        let qh = crate::lua::LuaQuestHandle {
            player_id: snap.actor_id,
            quest_id,
            has_quest: true,
            sequence: q.get_sequence(),
            flags: q.get_flags(),
            counters: [
                q.get_counter(0),
                q.get_counter(1),
                q.get_counter(2),
                q.get_counter(3),
            ],
            npc_ls_from: q.get_npc_ls_from(),
            npc_ls_msg_step: q.get_npc_ls_msg_step(),
            queue: crate::lua::command::CommandQueue::new(),
        };
        (snap, qh)
    };

    let lua_clone = lua.clone();
    let extra = vec![crate::lua::QuestHookArg::Npc(npc_spec)];
    let result = tokio::task::spawn_blocking(move || {
        lua_clone.call_quest_hook(&script_path, "onTalk", snapshot, quest_handle, extra)
    })
    .await;
    let result = match result {
        Ok(r) => r,
        Err(join_err) => {
            tracing::warn!(error = %join_err, quest = quest_id, "onTalk panicked");
            return;
        }
    };
    if let Some(e) = result.error {
        // warn (not debug): an argument-shape mismatch killing a hook
        // mid-arm while its queued commands still apply was invisible at
        // debug level for weeks — the #46 infinite-turn-in root cause.
        tracing::warn!(error = %e, quest = quest_id, "onTalk errored");
    }

    if result.commands.is_empty() {
        return;
    }

    // Bridge step — translate event-flavoured commands into the
    // EventOutbox, drain through `dispatch_event_event`. Same
    // pattern as `apply_quest_on_notice` and the patched
    // `dispatch_npc_event_started`.
    let event_session_snapshot = {
        let c = handle.character.read().await;
        c.event_session.clone()
    };
    let mut outbox = crate::event::outbox::EventOutbox::new();
    crate::event::lua_bridge::translate_lua_commands_into_outbox(
        &result.commands,
        &event_session_snapshot,
        &mut outbox,
    );
    for e in outbox.drain() {
        Box::pin(crate::event::dispatcher::dispatch_event_event(
            &e,
            registry,
            world,
            db,
            Some(lua),
        ))
        .await;
    }
    // Then drain the rest (quest flag mutates, AddExp, UpdateENPCs,
    // etc.) through the regular runtime apply pipeline.
    Box::pin(apply_runtime_lua_commands(
        result.commands,
        registry,
        db,
        world,
        Some(lua),
    ))
    .await;

    // Auto-resume any coroutine the onTalk hook parked via
    // `callClientFunction`'s `coroutine.yield("_WAIT_EVENT", player)`.
    // Mirrors the same auto-resume in `apply_quest_on_notice` — without
    // it, `player:EndEvent()` after `callClientFunction` never runs and
    // the client stays in event-locked state.
    let player_id = handle.actor_id;
    if let Some(after) = lua.fire_player_event_and_drain(player_id, &[])
        && !after.is_empty()
    {
        let session_after = {
            let c = handle.character.read().await;
            c.event_session.clone()
        };
        let mut outbox = crate::event::outbox::EventOutbox::new();
        crate::event::lua_bridge::translate_lua_commands_into_outbox(
            &after,
            &session_after,
            &mut outbox,
        );
        for e in outbox.drain() {
            Box::pin(crate::event::dispatcher::dispatch_event_event(
                &e,
                registry,
                world,
                db,
                Some(lua),
            ))
            .await;
        }
        Box::pin(apply_runtime_lua_commands(
            after,
            registry,
            db,
            world,
            Some(lua),
        ))
        .await;
    }
}

// ---------------------------------------------------------------------------
// Lua hook firing — mirror of `PacketProcessor::fire_quest_hook` that
// drains emitted commands back through `apply_runtime_lua_command`.
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
async fn fire_quest_hook(
    handle: &ActorHandle,
    quest_id: u32,
    hook_name: &str,
    extra_args: Vec<crate::lua::QuestHookArg>,
    lua: &Arc<LuaEngine>,
    registry: &ActorRegistry,
    db: &Database,
    world: Option<&WorldManager>,
) {
    // Skip Lua work on actors that aren't Players — NPCs / BattleNpcs
    // carry a default-empty quest_journal but shouldn't ever reach this
    // path in practice, and a missing session id would drop any
    // downstream packet anyway.
    if !matches!(handle.kind, ActorKindTag::Player) {
        return;
    }
    let Some(script_name) = lua.catalogs().quest_script_name(quest_id) else {
        return;
    };
    let script_path = lua.resolver().quest(&script_name);
    if !script_path.exists() {
        return;
    }

    let (snapshot, quest_handle) = {
        let c = handle.character.read().await;
        let snap = crate::lua::userdata::PlayerSnapshot {
            actor_id: c.base.actor_id,
            name: c.base.actor_name.clone(),
            zone_id: c.base.zone_id,
            pos: (c.base.position_x, c.base.position_y, c.base.position_z),
            rotation: c.base.rotation,
            state: c.base.current_main_state,
            hp: c.chara.hp,
            max_hp: c.chara.max_hp,
            mp: c.chara.mp,
            max_mp: c.chara.max_mp,
            tp: c.chara.tp,
            current_gil: c.chara.gil.max(0) as u32,
            // Class, level and Grand Company standing: quest rewards
            // (`AddExp` on `state_mainSkill[0]`) and company gates read them.
            current_class: c.chara.class.max(0) as u8,
            current_level: c.chara.level,
            current_job: c.chara.current_job as u8,
            gc_current: c.chara.gc_current,
            faction_credits: c.chara.faction_credits,
            anima: c.chara.anima_now(),
            leve_allowances: c.chara.leve_allowances_now(),
            bonus_points: c.chara.current_bonus_points(),
            gc_rank_limsa: c.chara.gc_rank_limsa,
            gc_rank_gridania: c.chara.gc_rank_gridania,
            gc_rank_uldah: c.chara.gc_rank_uldah,
            active_quests: c
                .quest_journal
                .slots
                .iter()
                .flatten()
                .map(|q| q.quest_id())
                .collect(),
            active_quest_states: c
                .quest_journal
                .slots
                .iter()
                .flatten()
                .map(|q| crate::lua::QuestStateSnapshot {
                    quest_id: q.quest_id(),
                    sequence: q.get_sequence(),
                    flags: q.get_flags(),
                    counters: [
                        q.get_counter(0),
                        q.get_counter(1),
                        q.get_counter(2),
                        q.get_counter(3),
                    ],
                    npc_ls_from: q.get_npc_ls_from(),
                    npc_ls_msg_step: q.get_npc_ls_msg_step(),
                })
                .collect(),
            completed_quests: c.quest_journal.iter_completed().collect(),
            ..Default::default()
        };
        let quest = c
            .quest_journal
            .get(quest_id)
            .map(|q| {
                (
                    q.get_sequence(),
                    q.get_flags(),
                    [
                        q.get_counter(0),
                        q.get_counter(1),
                        q.get_counter(2),
                        q.get_counter(3),
                    ],
                    q.get_npc_ls_from(),
                    q.get_npc_ls_msg_step(),
                )
            })
            .unwrap_or((0, 0, [0; 4], 0, 0));
        let handle = crate::lua::LuaQuestHandle {
            player_id: snap.actor_id,
            quest_id,
            has_quest: c.quest_journal.has(quest_id),
            sequence: quest.0,
            flags: quest.1,
            counters: quest.2,
            npc_ls_from: quest.3,
            npc_ls_msg_step: quest.4,
            queue: crate::lua::command::CommandQueue::new(),
        };
        (snap, handle)
    };

    let lua_clone = lua.clone();
    let hook_name_owned = hook_name.to_string();
    let result = tokio::task::spawn_blocking(move || {
        lua_clone.call_quest_hook(
            &script_path,
            &hook_name_owned,
            snapshot,
            quest_handle,
            extra_args,
        )
    })
    .await;
    let result = match result {
        Ok(r) => r,
        Err(join_err) => {
            tracing::warn!(error = %join_err, quest = quest_id, hook = hook_name, "hook panicked");
            return;
        }
    };
    if let Some(e) = result.error {
        // warn — same tripwire rationale as the onTalk site (#46).
        tracing::warn!(error = %e, quest = quest_id, hook = hook_name, "hook errored");
    }

    // Drain emitted commands. When the caller has a `WorldManager`,
    // route them through `apply_runtime_lua_commands` so world-needing
    // commands (QuestSetEnpc → broadcast_quest_enpc_update,
    // QuestUpdateEnpcs, QuestStartSequence's stale-drain) actually fire.
    // Without this, re-running `onStateChange` (e.g. via
    // `apply_quest_update_enpcs` after a cinematic noticeEvent) would
    // produce SetENpc lua commands that get silently dropped — leaving
    // the post-cinematic `current` ENPC set empty and `drain_stale_enpcs`
    // broadcasting CLEAR (SetEventStatus enabled=0) for every NPC that
    // was supposed to remain active. Symptom: walking into Yda after
    // the man0g0 opening cinematic does nothing because her pushDefault
    // and talkDefault triggers were just disabled.
    //
    // Callers without a `world` (the apply_add_quest onStart path, which
    // today is reached via the processor's login pipeline) pass `None` and
    // the legacy log-and-drop behaviour is preserved. apply_complete_quest
    // and apply_abandon_quest (#980) pass `Some(world)` so their onFinish
    // drains like the processor copy's.
    // Box::pin handles the recursive future size since hooks can emit
    // AddQuest which re-enters fire_quest_hook.
    if !result.commands.is_empty() {
        if let Some(world) = world {
            tracing::debug!(
                quest = quest_id,
                hook = hook_name,
                commands = result.commands.len(),
                "draining hook commands through apply_runtime_lua_commands",
            );
            Box::pin(apply_runtime_lua_commands(
                result.commands,
                registry,
                db,
                world,
                Some(lua),
            ))
            .await;
        } else {
            tracing::debug!(
                quest = quest_id,
                hook = hook_name,
                commands = result.commands.len(),
                "hook emitted runtime commands (not drained from fire_quest_hook)",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::Character;
    use crate::actor::quest::{Quest, quest_actor_id};
    use crate::runtime::actor_registry::ActorKindTag;

    /// The login starter-kit backfill leaves a slot alone when worn gear
    /// covers it: the Reindeer Suit (point 43) locks hands, legs and feet,
    /// a cowl (point 42) the head, flanchards (point 44) the feet. (#595.)
    #[tokio::test]
    async fn backfill_skips_slots_worn_gear_covers() {
        use crate::actor::player::*;
        let db = Database::open(&common::test_db::fresh_blocking())
            .await
            .expect("open db");
        let wear = |slot: u16, bag: u16| {
            let db = &db;
            async move {
                let (sid, _) = db
                    .resolve_bag_slot_item_id(42, 0, bag)
                    .await
                    .expect("query")
                    .expect("bag item");
                db.equip_item(42, 23, slot, sid, false)
                    .await
                    .expect("equip");
            }
        };
        // Bag 0: Reindeer Suit, bag 1: Dated Hempen Cowl, bag 2: Heavy Darksteel Flanchard.
        for id in [8032102u32, 8031801, 8051503] {
            db.add_harvest_item(42, id, 1, 1).await.expect("add item");
        }
        assert!(
            !slot_covered_by_worn_gear(&db, 42, 23, SLOT_LEGS).await,
            "nothing worn yet"
        );

        wear(SLOT_BODY, 0).await;
        for slot in [SLOT_HANDS, SLOT_LEGS, SLOT_FEET] {
            assert!(
                slot_covered_by_worn_gear(&db, 42, 23, slot).await,
                "suit covers {slot}"
            );
        }
        for slot in [SLOT_HEAD, SLOT_BODY, SLOT_WAIST] {
            assert!(
                !slot_covered_by_worn_gear(&db, 42, 23, slot).await,
                "suit leaves {slot}"
            );
        }

        wear(SLOT_BODY, 1).await;
        assert!(
            slot_covered_by_worn_gear(&db, 42, 23, SLOT_HEAD).await,
            "cowl covers the head"
        );
        assert!(
            !slot_covered_by_worn_gear(&db, 42, 23, SLOT_LEGS).await,
            "cowl leaves the legs"
        );

        wear(SLOT_LEGS, 2).await;
        assert!(
            slot_covered_by_worn_gear(&db, 42, 23, SLOT_FEET).await,
            "flanchards cover the feet"
        );
        // Another class's gear doesn't count.
        assert!(
            !slot_covered_by_worn_gear(&db, 42, 3, SLOT_FEET).await,
            "GLA wears nothing"
        );
    }

    pub(crate) fn tmpdir() -> std::path::PathBuf {
        // Two parallel tests landing on the same nanosecond tick would
        // share this dir and clobber each other's scripts; the atomic
        // counter guarantees uniqueness.
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = common::test_tmp::dir().join(format!("garlemald-onnotice-{nanos}-{seq}"));
        std::fs::create_dir_all(dir.join("quests/man")).unwrap();
        dir
    }

    pub(crate) fn tempdb() -> String {
        common::test_db::fresh_blocking()
    }

    /// `apply_quest_on_notice` resolves the script, fires
    /// `onNotice(player, quest, target)`, and drains any commands the
    /// hook emits. We have the hook flip a quest flag bit so we can
    /// assert both halves (hook ran, drain applied) from one side
    /// effect.
    #[tokio::test]
    async fn apply_quest_on_notice_fires_hook_and_drains_commands() {
        let root = tmpdir();
        std::fs::write(
            root.join("quests/man/man0l1.lua"),
            r#"
                function onNotice(player, quest, target)
                    quest:SetQuestFlag(3)
                end
            "#,
        )
        .unwrap();

        let lua = Arc::new(LuaEngine::new(&root));
        {
            let mut quests = std::collections::HashMap::new();
            quests.insert(
                110_002u32,
                crate::gamedata::QuestMeta {
                    id: 110_002,
                    quest_name: "Call of the Sea".to_string(),
                    class_name: "Man0l1".to_string(),
                    prerequisite: 0,
                    min_level: 1,
                },
            );
            lua.catalogs().install_quests(quests);
        }

        let registry = ActorRegistry::new();
        let mut character = Character::new(13);
        let mut quest = Quest::new(quest_actor_id(110_002), "Man0l1".to_string());
        quest.clear_dirty();
        character.quest_journal.add(quest);
        let handle = ActorHandle::new(13, ActorKindTag::Player, 100, 42, character);
        registry.insert(handle.clone()).await;
        let world = WorldManager::new();
        let db = crate::database::Database::open(tempdb())
            .await
            .expect("db stub");

        apply_quest_on_notice(13, 110_002, &registry, &db, &world, Some(&lua)).await;

        // The onNotice hook's `SetQuestFlag(3)` should have walked the
        // drain → `apply_quest_mutation` → `Quest::set_flag(3)`, leaving
        // bit 3 set on the live quest in the registry.
        let flags = {
            let c = handle.character.read().await;
            c.quest_journal
                .get(110_002)
                .map(|q| q.get_flags())
                .unwrap_or(0)
        };
        assert_eq!(
            flags & (1 << 3),
            1 << 3,
            "onNotice should have set flag bit 3 via drained SetQuestFlag",
        );

        let _ = std::fs::remove_dir_all(root);
    }

    /// Missing `onNotice` function is a quiet no-op — mirrors how
    /// `AfterQuestWarpDirector` can fire `quest:OnNotice` on any quest
    /// in the journal without every script defining the hook.
    #[tokio::test]
    async fn apply_quest_on_notice_is_a_quiet_no_op_when_hook_missing() {
        let root = tmpdir();
        // Script with no onNotice — just a top-level global assignment
        // so load_script succeeds.
        std::fs::write(
            root.join("quests/man/man0l0.lua"),
            "_no_notice_defined = true",
        )
        .unwrap();

        let lua = Arc::new(LuaEngine::new(&root));
        {
            let mut quests = std::collections::HashMap::new();
            quests.insert(
                110_001u32,
                crate::gamedata::QuestMeta {
                    id: 110_001,
                    quest_name: "Shapeless Melody".to_string(),
                    class_name: "Man0l0".to_string(),
                    prerequisite: 0,
                    min_level: 1,
                },
            );
            lua.catalogs().install_quests(quests);
        }

        let registry = ActorRegistry::new();
        let mut character = Character::new(21);
        let mut quest = Quest::new(quest_actor_id(110_001), "Man0l0".to_string());
        quest.clear_dirty();
        character.quest_journal.add(quest);
        let handle = ActorHandle::new(21, ActorKindTag::Player, 100, 42, character);
        registry.insert(handle.clone()).await;
        let world = WorldManager::new();
        let db = crate::database::Database::open(tempdb())
            .await
            .expect("db stub");

        // Should not panic; should not emit any side effects.
        apply_quest_on_notice(21, 110_001, &registry, &db, &world, Some(&lua)).await;

        let flags = {
            let c = handle.character.read().await;
            c.quest_journal
                .get(110_001)
                .map(|q| q.get_flags())
                .unwrap_or(0)
        };
        assert_eq!(flags, 0, "missing onNotice leaves flags untouched");

        let _ = std::fs::remove_dir_all(root);
    }

    /// Player-not-in-registry (e.g. the director fired OnNotice after
    /// a fast logout) is a quiet no-op. Guard the happy path from
    /// panicking on a stale cross-script reference.
    #[tokio::test]
    async fn apply_quest_on_notice_skips_unknown_player() {
        let root = tmpdir();
        let lua = Arc::new(LuaEngine::new(&root));

        let registry = ActorRegistry::new();
        let world = WorldManager::new();
        let db = crate::database::Database::open(tempdb())
            .await
            .expect("db stub");

        apply_quest_on_notice(9999, 110_001, &registry, &db, &world, Some(&lua)).await;
        // Assertion here is "no panic". The function walks out of the
        // `registry.get` branch without touching the LuaEngine.
        let _ = std::fs::remove_dir_all(root);
    }

    /// B3: `apply_set_actor_mod` writes the value through to the
    /// target character's `ModifierMap`. Tests both registered actors
    /// (success) and unknown actors (quiet skip).
    /// Two copies of one class in the same private area (Niellefresne in
    /// zone 209's PrivateAreaMasterPast 5, for Man0u1 and Man2u0): the
    /// quest marker goes to the copy nearest the player.
    #[tokio::test]
    async fn find_npc_by_class_id_prefers_nearest_copy() {
        let registry = ActorRegistry::new();
        let world = WorldManager::new();
        let area = ("PrivateAreaMasterPast".to_string(), 5u32);
        for (id, x, z) in [(1u32, -187.0f32, 195.0f32), (2, -219.5, 311.5)] {
            let mut c = Character::new(id);
            c.chara.actor_class_id = 1000037;
            c.base.position_x = x;
            c.base.position_z = z;
            registry
                .insert(
                    ActorHandle::new(id, ActorKindTag::Npc, 209, 0, c)
                        .with_private_area(area.0.clone(), area.1),
                )
                .await;
        }
        let pick = |near: Option<(f32, f32)>| {
            find_npc_by_class_id(&registry, &world, 209, 1000037, Some(&area), near, None)
        };
        assert_eq!(
            pick(Some((-218.0, 306.0))).await.map(|h| h.actor_id),
            Some(2)
        );
        assert_eq!(
            pick(Some((-186.0, 194.0))).await.map(|h| h.actor_id),
            Some(1)
        );
        assert!(pick(None).await.is_some());
        // Another area's copy is never picked.
        let other = ("PrivateAreaMasterPast".to_string(), 3u32);
        assert!(
            find_npc_by_class_id(&registry, &world, 209, 1000037, Some(&other), None, None)
                .await
                .is_none()
        );
    }

    /// #1042: the nearest copy of a class can be quest cast this player
    /// isn't sent (Cid on the Royal Promenade, opened by Gc?105/106 only).
    /// The marker goes to the nearest copy they are sent.
    #[tokio::test]
    async fn find_npc_by_class_id_skips_copies_hidden_for_the_player() {
        use crate::quest_cast::{QuestView, parse_gates, tag_actor};
        const CID: u32 = 1_001_572;
        let registry = ActorRegistry::new();
        let world = WorldManager::new();
        // ids far from any the spawner hands out, so tests don't collide
        let (landing, promenade) = (0x7F52_0001u32, 0x7F52_0002u32);
        for (id, x, z) in [(landing, -109.5f32, 168.0f32), (promenade, -106.0, 204.3)] {
            let mut c = Character::new(id);
            c.chara.actor_class_id = CID;
            c.base.position_x = x;
            c.base.position_z = z;
            registry
                .insert(ActorHandle::new(id, ActorKindTag::Npc, 209, 0, c))
                .await;
        }
        tag_actor(landing, CID, &parse_gates("111806:step,111827:step"));
        tag_actor(promenade, CID, &parse_gates("111831:step,111832:step"));
        // a Com0u6 player standing beside the Promenade's Cid
        let com0u6 = QuestView::from_parts(&[111_806], &[(111_806, CID)]);
        let near = Some((-104.0, 215.0));
        let pick = |v: Option<&QuestView>| {
            let v = v.cloned();
            let (registry, world) = (&registry, &world);
            async move {
                find_npc_by_class_id(registry, world, 209, CID, None, near, v.as_ref())
                    .await
                    .map(|h| h.actor_id)
            }
        };
        assert_eq!(pick(Some(&com0u6)).await, Some(landing));
        // no view: the nearest, as before
        assert_eq!(pick(None).await, Some(promenade));
        // a Gcu106 player gets the Promenade's
        let gcu106 = QuestView::from_parts(&[111_832], &[(111_832, CID)]);
        assert_eq!(pick(Some(&gcu106)).await, Some(promenade));
        // nobody's step names Cid: no copy is theirs
        assert_eq!(pick(Some(&QuestView::default())).await, None);
        tag_actor(landing, CID, &[]);
        tag_actor(promenade, CID, &[]);
    }

    #[tokio::test]
    async fn apply_set_actor_mod_writes_modifier_map() {
        let registry = ActorRegistry::new();
        let actor_id = 0x1234_5678u32;
        let character = Character::new(actor_id);
        registry
            .insert(crate::runtime::actor_registry::ActorHandle::new(
                actor_id,
                ActorKindTag::Player,
                /* zone */ 166,
                /* session */ 0,
                character,
            ))
            .await;

        // MinimumHpLock = 114 → 1.0
        apply_set_actor_mod(actor_id, 114, 1, &registry).await;

        let handle = registry.get(actor_id).await.expect("registered");
        let c = handle.character.read().await;
        let lock = c.chara.mods.get_raw(114);
        assert_eq!(lock, 1.0);
    }

    #[tokio::test]
    async fn apply_set_actor_mod_unknown_actor_is_quiet() {
        let registry = ActorRegistry::new();
        // 0xDEADBEEF isn't registered — the call should log+return
        // without panicking.
        apply_set_actor_mod(0xDEAD_BEEF, 114, 1, &registry).await;
    }

    /// Phase C3 — `apply_actor_engage` pushes the actor's AIContainer
    /// into a `BattleState::Attack` state with the target locked in.
    /// Subsequent ticks drive auto-attack swings through this state.
    #[tokio::test]
    async fn c3_apply_actor_engage_pushes_attack_state() {
        let registry = ActorRegistry::new();
        let actor_id = 0x4000_0001u32;
        let target_id = 0x4000_0099u32;
        let character = Character::new(actor_id);
        registry
            .insert(crate::runtime::actor_registry::ActorHandle::new(
                actor_id,
                ActorKindTag::Ally,
                166,
                0,
                character,
            ))
            .await;

        // Pre-condition: not engaged.
        {
            let handle = registry.get(actor_id).await.expect("registered");
            let c = handle.character.read().await;
            assert!(!c.ai_container.is_engaged());
        }

        apply_actor_engage(actor_id, target_id, &registry, &WorldManager::new()).await;

        // Post-condition: engaged, current state targets `target_id`.
        let handle = registry.get(actor_id).await.expect("registered");
        let c = handle.character.read().await;
        assert!(
            c.ai_container.is_engaged(),
            "ally should be engaged after Engage()"
        );
        let cs = c
            .ai_container
            .current_state()
            .expect("battle state should exist");
        assert_eq!(cs.target_actor_id, target_id);
    }

    /// Phase C3 — re-engaging the same target with `apply_actor_engage`
    /// is a quiet no-op (matches C# `Controller::Engage`'s `if IsEngaged`
    /// gate). Re-engaging would clobber the existing swing clock.
    #[tokio::test]
    async fn c3_apply_actor_engage_when_already_engaged_is_noop() {
        let registry = ActorRegistry::new();
        let actor_id = 0x4000_0001u32;
        let target_id = 0x4000_0099u32;
        registry
            .insert(crate::runtime::actor_registry::ActorHandle::new(
                actor_id,
                ActorKindTag::Ally,
                166,
                0,
                Character::new(actor_id),
            ))
            .await;

        apply_actor_engage(actor_id, target_id, &registry, &WorldManager::new()).await;
        // Second call with a different target should NOT change state
        // — re-engage is gated on `IsEngaged` (use ChangeTarget for
        // retargets).
        apply_actor_engage(actor_id, 0x4000_00AAu32, &registry, &WorldManager::new()).await;

        let handle = registry.get(actor_id).await.expect("registered");
        let c = handle.character.read().await;
        assert_eq!(
            c.ai_container.current_state().unwrap().target_actor_id,
            target_id,
            "second Engage with different target should not retarget the existing state",
        );
    }

    /// Phase C3 — `apply_hate_container_add_base_hate` seeds a base
    /// hate entry. Without this seed, `most_hated()` returns None and
    /// `should_deaggro` fires on the very next combat tick.
    #[tokio::test]
    async fn c3_apply_hate_container_add_base_hate_seeds_entry() {
        let registry = ActorRegistry::new();
        let actor_id = 0x4000_0001u32;
        let target_id = 0x4000_0099u32;
        registry
            .insert(crate::runtime::actor_registry::ActorHandle::new(
                actor_id,
                ActorKindTag::Ally,
                166,
                0,
                Character::new(actor_id),
            ))
            .await;

        apply_hate_container_add_base_hate(actor_id, target_id, &registry).await;

        let handle = registry.get(actor_id).await.expect("registered");
        let c = handle.character.read().await;
        assert!(
            c.hate.has_hate_for(target_id),
            "base hate entry should exist"
        );
    }

    /// Phase C3 — apply paths quietly skip when target=0 or actor
    /// isn't registered. Mirrors `apply_set_actor_mod_unknown_actor_is_quiet`.
    #[tokio::test]
    async fn c3_apply_actor_engage_skips_zero_target_and_missing_actor() {
        let registry = ActorRegistry::new();
        // No registered actors — both calls should log+return.
        apply_actor_engage(0xDEAD_BEEF, 0x4000_0099, &registry, &WorldManager::new()).await;
        apply_actor_engage(0xDEAD_BEEF, 0, &registry, &WorldManager::new()).await;
        apply_hate_container_add_base_hate(0xDEAD_BEEF, 0x4000_0099, &registry).await;
        apply_hate_container_add_base_hate(0xDEAD_BEEF, 0, &registry).await;
    }

    /// Garlemald-Server #28 — `load_initial_equipment_pairs` builds the
    /// `&[(equip_slot, bag link)]` slice both the FIX-A mid-session
    /// re-send and the FIX-B zone-in bundle feed into
    /// `build_set_initial_equipment`. Verifies (a) the slot→bag-link
    /// mapping is correct, (b) the result is sorted by equip slot
    /// (deterministic packet bytes), and (c) a character with no
    /// equipment yields an empty slice (the legacy zone-in behaviour).
    #[tokio::test]
    async fn load_initial_equipment_pairs_builds_sorted_slot_value_slice() {
        let db = crate::database::Database::open(tempdb()).await.unwrap();

        // No equipment yet → empty slice (must stay valid for zone-in).
        let empty = load_initial_equipment_pairs(&db, 42, 3).await;
        assert!(empty.is_empty(), "no equipment → empty slice");

        // Seed two bag items, equip them into out-of-order gear slots, and
        // confirm the pairs come back sorted with the right bag links.
        // `add_harvest_item` lands NORMAL slots 0 (4030010) and 1 (8050245).
        db.add_harvest_item(42, 4030010, 1, 1).await.unwrap();
        db.add_harvest_item(42, 8050245, 1, 1).await.unwrap();
        let (weapon_sid, _) = db
            .resolve_bag_slot_item_id(42, 0, 0)
            .await
            .unwrap()
            .unwrap();
        let (legs_sid, _) = db
            .resolve_bag_slot_item_id(42, 0, 1)
            .await
            .unwrap()
            .unwrap();
        // Equip legs (slot 10) BEFORE main-hand (slot 0) so insertion
        // order is reversed vs. the expected sorted output.
        db.equip_item(42, 3, 10, legs_sid, false).await.unwrap();
        db.equip_item(
            42,
            3,
            crate::actor::player::SLOT_MAINHAND,
            weapon_sid,
            false,
        )
        .await
        .unwrap();

        let pairs = load_initial_equipment_pairs(&db, 42, 3).await;
        assert_eq!(pairs.len(), 2, "two equipped slots");
        // Sorted by equip slot: main-hand (0) first, legs (10) second.
        // Each gear slot links to its bag position (slot | package << 16).
        assert_eq!(pairs[0].0, crate::actor::player::SLOT_MAINHAND);
        assert_eq!(pairs[0].1, 0, "main-hand links bag slot 0");
        assert_eq!(pairs[1].0, 10);
        assert_eq!(pairs[1].1, 1, "legs link bag slot 1");
    }
}

#[cfg(test)]
mod change_state_self_send_tests {
    use super::*;
    use crate::actor::Character;
    use crate::data::ClientHandle;
    use crate::runtime::actor_registry::ActorKindTag;
    use crate::zone::area::StoredActor;
    use crate::zone::navmesh::StubNavmeshLoader;
    use crate::zone::{ActorKind, Zone};
    use common::Vector3;
    use std::sync::Arc;
    use tokio::sync::RwLock;
    use tokio::sync::mpsc;

    /// A player toggling their own main state (the F-press Engage) must
    /// receive their own 0x0134 SetActorState — `broadcast_around_actor`
    /// excludes the source, so without the explicit self-send the weapon
    /// never draws on the acting client (`recipients=0` in the SEQ_005
    /// live test). (Garlemald-Server #28.)
    /// Content-area scripts drain through the runtime path, not the packet
    /// processor; `owner:SetHP(...)` there used to be dropped (Man0u1
    /// Coliseum: the post-match heal never landed). The shared handler
    /// writes the pool and tells the owning client.
    #[tokio::test]
    async fn set_pool_from_runtime_drain_heals_and_notifies() {
        let world = WorldManager::new();
        let registry = ActorRegistry::new();
        let mut zone = Zone::new(
            166,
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
            StoredActor {
                actor_id: 1,
                kind: ActorKind::Player,
                position: Vector3::ZERO,
                grid: (0, 0),
                is_alive: true,
            },
            &mut ob,
        );
        world.register_zone(zone).await;
        let handle = crate::runtime::actor_registry::ActorHandle::new(
            1,
            ActorKindTag::Player,
            166,
            7,
            Character::new(1),
        );
        {
            let mut c = handle.character.write().await;
            c.chara.max_hp = 137;
            c.chara.hp = 1;
        }
        registry.insert(handle.clone()).await;
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(8);
        world.register_client(7, ClientHandle::new(7, tx)).await;

        apply_set_pool(
            &registry,
            &world,
            1,
            crate::lua::command::SetPoolKind::Hp,
            137,
        )
        .await;

        assert_eq!(handle.character.read().await.chara.hp, 137);
        assert!(rx.try_recv().is_ok(), "owner should get the pool update");
    }

    /// Lifting the HP lock at the pin (a duty's end) heals to full; above
    /// the pin HP is left alone.
    #[tokio::test]
    async fn lifting_the_hp_lock_at_the_pin_heals_to_full() {
        let world = WorldManager::new();
        let registry = ActorRegistry::new();
        let handle = crate::runtime::actor_registry::ActorHandle::new(
            1,
            ActorKindTag::Player,
            166,
            7,
            Character::new(1),
        );
        {
            let mut c = handle.character.write().await;
            c.chara.max_hp = 3200;
            c.chara.hp = 1;
            c.chara.mods.set(crate::actor::Modifier::MinimumHpLock, 1.0);
        }
        registry.insert(handle.clone()).await;
        let (tx, _rx) = mpsc::channel::<Vec<u8>>(8);
        world.register_client(7, ClientHandle::new(7, tx)).await;

        heal_if_left_at_hp_pin(&registry, &world, 1).await;
        assert_eq!(handle.character.read().await.chara.hp, 3200);

        // Never pinned: HP is left alone.
        handle.character.write().await.chara.hp = 900;
        heal_if_left_at_hp_pin(&registry, &world, 1).await;
        assert_eq!(handle.character.read().await.chara.hp, 900);

        // Pinned by a lethal blow, then regen ticked HP up before the lock
        // lifted (161/3200 in the Gcu305 retest): still healed to full.
        {
            let mut c = handle.character.write().await;
            c.chara.mods.set(crate::actor::Modifier::MinimumHpLock, 1.0);
            c.set_hp(-500);
            c.add_hp(160);
            assert_eq!(c.chara.hp, 161);
        }
        heal_if_left_at_hp_pin(&registry, &world, 1).await;
        let c = handle.character.read().await;
        assert_eq!(c.chara.hp, 3200);
        assert!(!c.chara.hp_pinned);
    }

    #[tokio::test]
    async fn change_state_reaches_the_acting_player() {
        let world = WorldManager::new();
        let registry = ActorRegistry::new();

        let mut zone = Zone::new(
            166,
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
            StoredActor {
                actor_id: 1,
                kind: ActorKind::Player,
                position: Vector3::ZERO,
                grid: (0, 0),
                is_alive: true,
            },
            &mut ob,
        );
        world.register_zone(zone).await;

        registry
            .insert(crate::runtime::actor_registry::ActorHandle::new(
                1,
                ActorKindTag::Player,
                166,
                7,
                Character::new(1),
            ))
            .await;
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(4);
        world.register_client(7, ClientHandle::new(7, tx)).await;

        apply_change_state(1, 2, &registry, &world, None).await;

        let got = rx.try_recv().expect("player should receive own state trio");
        let mut off = 0usize;
        let sub = common::subpacket::SubPacket::parse(&got, &mut off).unwrap();
        assert_eq!(sub.game_message.opcode, 0x0134);
        assert_eq!(
            sub.header.target_id, 7,
            "self-send must stamp the session id"
        );
        assert_eq!(sub.data[0], 2, "main_state byte");
        // pmeteor parity: the draw-animation battle actions ride along.
        // Byte layout re-pinned to the retail/pmeteor container after
        // the S0.6 re-lay (pmeteor capture map-packets.log:38304ff —
        // F-press 0x13C + 0x139 trio members): sourceActorId at +0x00,
        // animationId at +0x04, commandId at +0x24, row from +0x28.
        let x00 = common::subpacket::SubPacket::parse(&got, &mut off).unwrap();
        assert_eq!(x00.game_message.opcode, 0x013C);
        assert_eq!(x00.header.target_id, 7);
        assert_eq!(&x00.data[..4], &1u32.to_le_bytes());
        assert_eq!(&x00.data[4..8], &0x7200_0062u32.to_le_bytes());
        let x01 = common::subpacket::SubPacket::parse(&got, &mut off).unwrap();
        assert_eq!(x01.game_message.opcode, 0x0139);
        assert_eq!(&x01.data[..4], &1u32.to_le_bytes());
        assert_eq!(&x01.data[4..8], &0x7C00_0062u32.to_le_bytes());
        assert_eq!(&x01.data[0x24..0x26], &21001u16.to_le_bytes());
        assert_eq!(
            &x01.data[0x28..0x2C],
            &1u32.to_le_bytes(),
            "self-targeted draw row"
        );
        assert_eq!(&x01.data[0x30..0x34], &1u32.to_le_bytes(), "effectId 1");
        assert_eq!(x01.data[0x35], 1, "hitNum 1");

        // Stored state mutated too.
        let handle = registry.get(1).await.unwrap();
        let c = handle.character.read().await;
        assert_eq!(c.base.current_main_state, 2);
    }
}

#[cfg(test)]
mod actor_engage_clock_tests {
    use super::*;
    use crate::actor::Character;
    use crate::battle::outbox::{BattleEvent, BattleOutbox};
    use crate::runtime::actor_registry::ActorKindTag;
    use crate::zone::area::StoredActor;
    use crate::zone::navmesh::StubNavmeshLoader;
    use crate::zone::{ActorKind, Zone};
    use common::Vector3;

    /// Regression test for "Yda engages but never swings" (#28 S0.2):
    /// `apply_actor_engage` must arm `AttackState.next_swing_ms` in the
    /// same clock domain the ticker drives `AIContainer::update` with
    /// (`runtime/clock.rs`). With the old epoch-ms arming, the swing
    /// stayed ~56 years out and this test's single update tick emitted
    /// nothing.
    #[tokio::test]
    async fn script_engage_swings_on_the_shared_clock() {
        let world = WorldManager::new();
        let registry = ActorRegistry::new();

        let mut zone = Zone::new(
            166,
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
        for (id, pos) in [(1u32, Vector3::ZERO), (2u32, Vector3::new(2.0, 0.0, 0.0))] {
            zone.core.add_actor(
                StoredActor {
                    actor_id: id,
                    kind: ActorKind::BattleNpc,
                    position: pos,
                    grid: (0, 0),
                    is_alive: true,
                },
                &mut ob,
            );
        }
        world.register_zone(zone).await;

        for (id, kind) in [(1u32, ActorKindTag::Ally), (2u32, ActorKindTag::BattleNpc)] {
            let mut c = Character::new(id);
            c.chara.hp = 100;
            c.chara.max_hp = 100;
            registry
                .insert(crate::runtime::actor_registry::ActorHandle::new(
                    id, kind, 166, 0, c,
                ))
                .await;
        }

        // Script-driven engage (the `allyGlobal.EngageTarget` path).
        apply_actor_engage(1, 2, &registry, &world).await;

        let handle = registry.get(1).await.unwrap();
        let delay = { handle.character.read().await.get_attack_delay_ms() };
        // One AI update past the swing window, in the shared domain.
        let now_ms = crate::runtime::clock::server_now_ms() + delay as u64 + 10;
        let zone_arc = world.zone(166).await.unwrap();
        let mut outbox = BattleOutbox::new();
        {
            let zone_read = zone_arc.read().await;
            let mut c = handle.character.write().await;
            let view = crate::runtime::ticker::build_owner_view(&c, 1, 166);
            c.ai_container
                .update(now_ms, view, &*zone_read, &mut outbox);
        }
        let events = outbox.drain();
        assert!(
            events.iter().any(|e| matches!(
                e,
                BattleEvent::ResolveAutoAttack {
                    attacker_actor_id: 1,
                    defender_actor_id: 2,
                }
            )),
            "engaged ally must emit ResolveAutoAttack on the first ready tick; got {events:?}",
        );
    }
}

#[cfg(test)]
mod move_actor_grid_sync_tests {
    use super::*;
    use crate::actor::Character;
    use crate::runtime::actor_registry::ActorKindTag;
    use crate::zone::area::StoredActor;
    use crate::zone::navmesh::StubNavmeshLoader;
    use crate::zone::{ActorKind, Zone};
    use common::Vector3;

    /// `apply_move_actor_to_position` must re-insert the actor into the
    /// zone's spatial grid — `actors_around*` (the AI arena) reads the
    /// grid, and without the sync it diverges from the authoritative
    /// `Character.base.position_*` the moment anything moves. (#28 S0.3.)
    #[tokio::test]
    async fn move_actor_updates_the_spatial_grid() {
        let world = WorldManager::new();
        let registry = ActorRegistry::new();

        let mut zone = Zone::new(
            166,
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
            StoredActor {
                actor_id: 9,
                kind: ActorKind::BattleNpc,
                position: Vector3::ZERO,
                grid: (0, 0),
                is_alive: true,
            },
            &mut ob,
        );
        world.register_zone(zone).await;
        registry
            .insert(crate::runtime::actor_registry::ActorHandle::new(
                9,
                ActorKindTag::BattleNpc,
                166,
                0,
                Character::new(9),
            ))
            .await;

        // Move far enough to cross grid cells (BOUNDING_GRID_SIZE = 50).
        apply_move_actor_to_position(9, 500.0, 4.0, 500.0, 0.0, 2, &registry, &world).await;

        let zone_arc = world.zone(166).await.unwrap();
        let zone_read = zone_arc.read().await;
        let at_new: Vec<u32> = zone_read
            .core
            .actors_around_point(500.0, 500.0, 10.0)
            .iter()
            .map(|a| a.actor_id)
            .collect();
        let at_old: Vec<u32> = zone_read
            .core
            .actors_around_point(0.0, 0.0, 10.0)
            .iter()
            .map(|a| a.actor_id)
            .collect();
        assert!(at_new.contains(&9), "grid must track the new position");
        assert!(!at_old.contains(&9), "grid must drop the old position");
        // The stored Character position moved too.
        let c = registry.get(9).await.unwrap();
        let c = c.character.read().await;
        assert_eq!(
            (c.base.position_x, c.base.position_z),
            (500.0, 500.0),
            "authoritative position must match the grid",
        );
    }
}

#[cfg(test)]
mod end_event_before_warp_tests {
    use super::hoist_end_events_before_warps;
    use crate::lua::command::LuaCommand;

    fn end_event(player_id: u32) -> LuaCommand {
        LuaCommand::EndEvent {
            player_id,
            event_owner: 0x2200_0001,
            event_name: "commandContent".to_string(),
        }
    }

    fn do_zone_change(player_id: u32) -> LuaCommand {
        LuaCommand::DoZoneChange {
            player_id,
            zone_id: 244,
            private_area: None,
            private_area_type: 0,
            spawn_type: 15,
            x: 0.0,
            y: 0.0,
            z: 0.0,
            rotation: 0.0,
        }
    }

    fn warp_to_private_area(player_id: u32) -> LuaCommand {
        LuaCommand::WarpToPrivateArea {
            player_id,
            area_class: "PrivateAreaMasterPast".to_string(),
            area_index: 3,
            target: None,
        }
    }

    fn do_zone_change_content(player_id: u32) -> LuaCommand {
        LuaCommand::DoZoneChangeContent {
            player_id,
            parent_zone_id: 129,
            area_name: "Man0l101".to_string(),
            director_actor_id: 0x6530_0003,
            spawn_type: 16,
            x: -991.88,
            y: 61.71,
            z: -1120.79,
            rotation: 0.0,
            instance_id: 0,
            with_party: false,
        }
    }

    fn change_music(player_id: u32) -> LuaCommand {
        LuaCommand::ChangeMusic {
            player_id,
            music_id: 7,
        }
    }

    fn send_message(actor_id: u32) -> LuaCommand {
        LuaCommand::SendMessage {
            actor_id,
            message_type: 0x20,
            sender: "test".to_string(),
            text: "hello".to_string(),
        }
    }

    /// `LuaCommand` doesn't derive `PartialEq`; order assertions go
    /// through variant tags instead.
    fn tags(batch: &[LuaCommand]) -> Vec<&'static str> {
        batch
            .iter()
            .map(|cmd| match cmd {
                LuaCommand::EndEvent { .. } => "end_event",
                LuaCommand::DoZoneChange { .. } => "do_zone_change",
                LuaCommand::DoZoneChangeContent { .. } => "do_zone_change_content",
                LuaCommand::WarpToPrivateArea { .. } => "warp_to_private_area",
                LuaCommand::ChangeMusic { .. } => "change_music",
                LuaCommand::SendMessage { .. } => "send_message",
                _ => "other",
            })
            .collect()
    }

    #[test]
    fn already_ordered_batch_stays_identical() {
        // man0l1 Hob hand-off shape: EndEvent already precedes the warp.
        let batch = vec![end_event(13), do_zone_change(13), change_music(13)];
        let out = hoist_end_events_before_warps(batch);
        assert_eq!(tags(&out), ["end_event", "do_zone_change", "change_music"]);
    }

    #[test]
    fn warp_then_end_event_becomes_end_event_then_warp() {
        // TeleportCommand.lua shape: DoZoneChange fires before
        // player:EndEvent() — the hoist must flip them.
        let batch = vec![do_zone_change(13), end_event(13)];
        let out = hoist_end_events_before_warps(batch);
        assert_eq!(tags(&out), ["end_event", "do_zone_change"]);
        // The hoisted command keeps its payload.
        assert!(
            matches!(&out[0], LuaCommand::EndEvent { player_id: 13, .. }),
            "hoisted EndEvent must keep its player id",
        );
    }

    #[test]
    fn non_warp_commands_keep_relative_order() {
        let batch = vec![
            send_message(13),
            do_zone_change(13),
            change_music(13),
            end_event(13),
            send_message(13),
        ];
        let out = hoist_end_events_before_warps(batch);
        assert_eq!(
            tags(&out),
            [
                "send_message",
                "end_event",
                "do_zone_change",
                "change_music",
                "send_message",
            ],
        );
    }

    #[test]
    fn warp_to_private_area_counts_as_warp_family() {
        // man0l1 SEQ_007 Isandorel shape, but with the closes inverted.
        let batch = vec![warp_to_private_area(13), end_event(13)];
        let out = hoist_end_events_before_warps(batch);
        assert_eq!(tags(&out), ["end_event", "warp_to_private_area"]);
    }

    #[test]
    fn content_warp_then_end_event_becomes_end_event_then_content_warp() {
        // startMan0l1Content escort shape (session 53943):
        // `GetWorldManager():DoZoneChangeContent(...)` followed by
        // `player:EndEvent()` — the 0x0131 must reach the wire before
        // the wipe pair or the client loses the `_onPostEvent`
        // teardown inside the Now-Loading window. (#46 escort R2.)
        let batch = vec![do_zone_change_content(13), end_event(13)];
        let out = hoist_end_events_before_warps(batch);
        assert_eq!(tags(&out), ["end_event", "do_zone_change_content"]);
    }

    #[test]
    fn end_event_for_a_different_player_is_not_moved() {
        let batch = vec![do_zone_change(13), end_event(14)];
        let out = hoist_end_events_before_warps(batch);
        assert_eq!(tags(&out), ["do_zone_change", "end_event"]);
        assert!(matches!(
            &out[1],
            LuaCommand::EndEvent { player_id: 14, .. }
        ));
    }
}

// ---------------------------------------------------------------------------
// Garlemald-Server #46 — idempotent quest turn-in (infinite gil/EXP).
// man0l1.lua (and ~20 siblings) call `player:CompleteQuest(quest)` with
// the LuaQuestHandle userdata; the old `u32`-typed binding failed mlua
// conversion, killed the onTalk coroutine mid-arm, and the rewards
// queued before the error still drained — while the quest never left
// the journal, so the turn-in repeated forever.
// ---------------------------------------------------------------------------
#[cfg(test)]
mod complete_quest_turn_in_tests {
    use super::tests::{tempdb, tmpdir};
    use super::*;
    use crate::actor::Character;
    use crate::actor::quest::{Quest, quest_actor_id};
    use crate::runtime::actor_registry::ActorKindTag;

    /// wld0l4.lua (and nine other side quests) ask `player:HasQuest(quest)`
    /// in the offer arm; the old `u32`-typed binding raised, so the offer
    /// never opened. Both forms must answer.
    #[tokio::test]
    async fn has_quest_binding_accepts_userdata_and_integer() {
        use crate::lua::command::{CommandQueue, LuaCommand};
        use crate::lua::userdata::{LuaQuestHandle, PlayerSnapshot};

        let root = tmpdir();
        let script = root.join("quests/wld/wld0l4.lua");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(
            &script,
            r#"
                function onTalk(player, quest, npc)
                    if player:HasQuest(quest) then player:CompleteQuest(110010) end
                    if player:HasQuest(110003) then player:CompleteQuest(110011) end
                    if not player:HasQuest(110004) then player:CompleteQuest(110012) end
                    if player:IsQuestCompleted(quest) then player:CompleteQuest(110013) end
                    if player:IsQuestCompleted(110005) then player:CompleteQuest(110014) end
                end
            "#,
        )
        .unwrap();
        let lua = LuaEngine::new(&root);

        const PLAYER_ID: u32 = 0x0246_0001;
        let snapshot = PlayerSnapshot {
            actor_id: PLAYER_ID,
            active_quests: vec![110_774, 110_003],
            completed_quests: vec![110_005],
            ..Default::default()
        };
        let quest_handle = LuaQuestHandle {
            player_id: PLAYER_ID,
            quest_id: 110_774,
            has_quest: true,
            sequence: 0,
            flags: 0,
            counters: [0; 4],
            npc_ls_from: 0,
            npc_ls_msg_step: 0,
            queue: CommandQueue::new(),
        };
        let result = lua.call_quest_hook(&script, "onTalk", snapshot, quest_handle, Vec::new());
        assert!(result.error.is_none(), "onTalk errored: {:?}", result.error);
        let completed: Vec<u32> = result
            .commands
            .iter()
            .filter_map(|c| match c {
                LuaCommand::CompleteQuest { quest_id, .. } => Some(*quest_id),
                _ => None,
            })
            .collect();
        assert_eq!(completed, vec![110_010, 110_011, 110_012, 110_014]);
    }

    /// RED case on the old binding: the userdata form raised a runtime
    /// error and `LuaCommand::CompleteQuest` was never enqueued.
    #[tokio::test]
    async fn complete_quest_binding_accepts_userdata_and_integer() {
        use crate::lua::command::{CommandQueue, LuaCommand};
        use crate::lua::userdata::{LuaQuestHandle, PlayerSnapshot};

        let root = tmpdir();
        let script = root.join("quests/man/man0l1.lua");
        std::fs::write(
            &script,
            r#"
                function onTalk(player, quest, npc)
                    player:CompleteQuest(quest)
                    player:CompleteQuest(110003)
                    player:AbandonQuest(quest)
                    player:AbandonQuestFromJournal(110004)
                end
            "#,
        )
        .unwrap();
        let lua = LuaEngine::new(&root);

        const PLAYER_ID: u32 = 0x0246_0001;
        let snapshot = PlayerSnapshot {
            actor_id: PLAYER_ID,
            active_quests: vec![110_002],
            ..Default::default()
        };
        let quest_handle = LuaQuestHandle {
            player_id: PLAYER_ID,
            quest_id: 110_002,
            has_quest: true,
            sequence: 92,
            flags: 0,
            counters: [0; 4],
            npc_ls_from: 0,
            npc_ls_msg_step: 0,
            queue: CommandQueue::new(),
        };
        let result = lua.call_quest_hook(&script, "onTalk", snapshot, quest_handle, Vec::new());
        assert!(result.error.is_none(), "onTalk errored: {:?}", result.error);
        assert!(
            result.commands.iter().any(|c| matches!(
                c,
                LuaCommand::CompleteQuest {
                    quest_id: 110_002,
                    ..
                }
            )),
            "userdata form must resolve to the handle's quest id; got {:?}",
            result.commands,
        );
        assert!(
            result.commands.iter().any(|c| matches!(
                c,
                LuaCommand::CompleteQuest {
                    quest_id: 110_003,
                    ..
                }
            )),
            "integer form must pass through unchanged; got {:?}",
            result.commands,
        );
        assert!(
            result.commands.iter().any(|c| matches!(
                c,
                LuaCommand::AbandonQuest {
                    quest_id: 110_002,
                    from_journal: false,
                    ..
                }
            )),
            "AbandonQuest must accept the userdata form too; got {:?}",
            result.commands,
        );
        // The player's own Abandon is marked, so only it can be refused.
        assert!(
            result.commands.iter().any(|c| matches!(
                c,
                LuaCommand::AbandonQuest {
                    quest_id: 110_004,
                    from_journal: true,
                    ..
                }
            )),
            "AbandonQuestFromJournal must mark the drop as the player's own; got {:?}",
            result.commands,
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// Accepting and dropping on the runtime path update the open journal
    /// (the slot's quest, then 0) with the accepted / abandoned lines, and
    /// mark the offers stale so the giver offers the quest again.
    #[tokio::test]
    async fn runtime_accept_and_drop_update_the_open_journal() {
        use crate::data::ClientHandle;
        use common::db::ConnCallExt;

        const PLAYER_ID: u32 = 62;
        const SESSION_ID: u32 = 43;
        const QUEST_ID: u32 = 110_668;

        let db = crate::database::Database::open(tempdb()).await.unwrap();
        db.conn_for_test()
            .call_db(|c| {
                c.execute(
                    r"INSERT INTO characters (id, userId, slot, serverId, name)
                      VALUES (62, 0, 0, 0, 'Journal')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let registry = ActorRegistry::new();
        let mut character = Character::new(PLAYER_ID);
        // Two quests held already, so the new one lands in slot 2.
        for id in [110_002, 110_003] {
            character
                .quest_journal
                .add(Quest::new(quest_actor_id(id), String::new()));
        }
        character.quest_offers_level = Some(1);
        let handle = ActorHandle::new(PLAYER_ID, ActorKindTag::Player, 100, SESSION_ID, character);
        registry.insert(handle.clone()).await;
        let world = WorldManager::new();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
        world
            .register_client(SESSION_ID, ClientHandle::new(SESSION_ID, tx))
            .await;
        let slot_id = common::utils::murmur_hash2("playerWork.questScenario[2]", 0);
        let journal_slot = |packets: &[Vec<u8>], value: u32| {
            packets.iter().any(|p| {
                p.windows(b"playerWork/journal".len())
                    .any(|w| w == b"playerWork/journal")
                    && p.windows(8)
                        .any(|w| w[..4] == slot_id.to_le_bytes() && w[4..] == value.to_le_bytes())
            })
        };
        let drain = |rx: &mut tokio::sync::mpsc::Receiver<Vec<u8>>| {
            let mut v = Vec::new();
            while let Ok(p) = rx.try_recv() {
                v.push(p);
            }
            v
        };
        let wm = crate::packets::send::misc::WORLD_MASTER_ACTOR_ID.to_le_bytes();

        apply_add_quest(PLAYER_ID, QUEST_ID, &registry, &db, &world, None).await;
        let packets = drain(&mut rx);
        assert!(
            journal_slot(&packets, quest_actor_id(QUEST_ID)),
            "accept must put the quest in the client's journal slot 2",
        );
        assert!(packets.iter().any(|p| p.len() >= 8 && p[4..8] == wm));
        assert!(handle.character.read().await.quest_offers_stale);

        handle.character.write().await.quest_offers_stale = false;
        apply_abandon_quest(PLAYER_ID, QUEST_ID, true, &registry, &db, &world, None).await;
        let packets = drain(&mut rx);
        assert!(
            journal_slot(&packets, 0),
            "a drop must empty the client's journal slot 2",
        );
        assert!(packets.iter().any(|p| p.len() >= 8 && p[4..8] == wm));
        let c = handle.character.read().await;
        assert!(!c.quest_journal.has(QUEST_ID));
        assert!(c.quest_offers_stale);
    }

    /// Completion must clear the journal slot (questScenario wire-clear),
    /// write the durable completion record, and clear the ENPC "!"
    /// quest-graphic so the next talk falls through to the default script.
    #[tokio::test]
    async fn complete_quest_clears_slot_record_and_enpc_icon() {
        use crate::data::ClientHandle;
        use common::db::ConnCallExt;

        const PLAYER_ID: u32 = 61;
        const SESSION_ID: u32 = 42;
        const QUEST_ID: u32 = 110_002;
        const NPC_CLASS_ID: u32 = 1_000_154;
        const NPC_ACTOR_ID: u32 = 0x46B0_0001;

        let db = crate::database::Database::open(tempdb()).await.unwrap();
        db.conn_for_test()
            .call_db(|c| {
                c.execute(
                    r"INSERT INTO characters (id, userId, slot, serverId, name)
                      VALUES (61, 0, 0, 0, 'TurnIn')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        let registry = ActorRegistry::new();
        let mut character = Character::new(PLAYER_ID);
        let mut quest = Quest::new(quest_actor_id(QUEST_ID), "Man0l1".to_string());
        // Register a turn-in ENPC (Baderon shape) so completion has an
        // icon to clear.
        let _ = quest.state.add_enpc(crate::actor::quest::QuestEnpc::new(
            NPC_CLASS_ID,
            2,
            true,
            true,
            false,
            false,
        ));
        quest.clear_dirty();
        character.quest_journal.add(quest);
        let handle = ActorHandle::new(PLAYER_ID, ActorKindTag::Player, 100, SESSION_ID, character);
        registry.insert(handle.clone()).await;

        // Live NPC in the player's zone under the quest's class id.
        let mut npc = Character::new(NPC_ACTOR_ID);
        npc.chara.actor_class_id = NPC_CLASS_ID;
        registry
            .insert(ActorHandle::new(
                NPC_ACTOR_ID,
                ActorKindTag::Npc,
                100,
                0,
                npc,
            ))
            .await;

        let world = WorldManager::new();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(32);
        world
            .register_client(SESSION_ID, ClientHandle::new(SESSION_ID, tx))
            .await;
        // The client has the NPC (the clear goes only to actors it has).
        let mut session = crate::data::Session::new(SESSION_ID);
        session.current_zone_id = 100;
        session.actor_instance_list.insert(NPC_ACTOR_ID);
        world.upsert_session(session).await;

        apply_complete_quest(PLAYER_ID, QUEST_ID, &registry, &db, &world, None).await;

        // Journal slot gone + completion bit set + durable record written.
        {
            let c = handle.character.read().await;
            assert!(
                c.quest_journal.get(QUEST_ID).is_none(),
                "journal slot must be cleared",
            );
            assert!(c.quest_journal.is_completed(QUEST_ID));
        }
        assert!(db.is_quest_completed(PLAYER_ID, QUEST_ID).await.unwrap());

        let mut packets = Vec::new();
        while let Ok(p) = rx.try_recv() {
            packets.push(p);
        }
        // playerWork.questScenario[0] = 0 journal wire-clear (pmeteor
        // SendQuestClientUpdate) — the packet carries the target string
        // and the murmur2 property id.
        let scenario_id = common::utils::murmur_hash2("playerWork.questScenario[0]", 0);
        assert!(
            packets.iter().any(|p| {
                p.windows(b"playerWork/journal".len())
                    .any(|w| w == b"playerWork/journal")
                    && p.windows(4).any(|w| w == scenario_id.to_le_bytes())
            }),
            "burst must carry the playerWork/journal questScenario[0] clear",
        );
        // 25086 toast rides a WorldMaster-sourced subpacket (header
        // source_id at offset 4).
        let wm = crate::packets::send::misc::WORLD_MASTER_ACTOR_ID.to_le_bytes();
        assert!(
            packets.iter().any(|p| p.len() >= 8 && p[4..8] == wm),
            "burst must carry the WorldMaster 25086 toast",
        );
        // Quest-graphic clear is the only NPC-sourced subpacket here (the
        // seeded NPC has no event conditions, so no SetEventStatus fan-out).
        let npc_src = NPC_ACTOR_ID.to_le_bytes();
        assert!(
            packets.iter().any(|p| p.len() >= 12
                && p[4..8] == npc_src
                && p[8..12] == PLAYER_ID.to_le_bytes()),
            "burst must carry the target-stamped quest-graphic clear for the ENPC",
        );
    }

    /// The HasQuest guard (pmeteor Player.cs:1804): a second turn-in after
    /// completion must not re-fire onFinish (no re-award) and must emit
    /// nothing on the wire.
    #[tokio::test]
    async fn second_complete_quest_does_not_refire_onfinish_or_reaward() {
        use crate::data::ClientHandle;
        use common::db::ConnCallExt;

        const PLAYER_ID: u32 = 62;
        const SESSION_ID: u32 = 43;
        const QUEST_ID: u32 = 110_002;

        let root = tmpdir();
        std::fs::write(
            root.join("quests/man/man0l1.lua"),
            r#"
                function onFinish(player, quest, completed)
                    player:AddGil(6000)
                end
            "#,
        )
        .unwrap();
        let lua = Arc::new(LuaEngine::new(&root));
        {
            let mut quests = std::collections::HashMap::new();
            quests.insert(
                QUEST_ID,
                crate::gamedata::QuestMeta {
                    id: QUEST_ID,
                    quest_name: "Treasures of the Main".to_string(),
                    class_name: "Man0l1".to_string(),
                    prerequisite: 0,
                    min_level: 1,
                },
            );
            lua.catalogs().install_quests(quests);
        }

        let db = crate::database::Database::open(tempdb()).await.unwrap();
        db.conn_for_test()
            .call_db(|c| {
                c.execute(
                    r"INSERT INTO characters (id, userId, slot, serverId, name)
                      VALUES (62, 0, 0, 0, 'Guard')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        let registry = ActorRegistry::new();
        let mut character = Character::new(PLAYER_ID);
        let mut quest = Quest::new(quest_actor_id(QUEST_ID), "Man0l1".to_string());
        quest.clear_dirty();
        character.quest_journal.add(quest);
        let handle = ActorHandle::new(PLAYER_ID, ActorKindTag::Player, 100, SESSION_ID, character);
        registry.insert(handle.clone()).await;

        let world = WorldManager::new();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(32);
        world
            .register_client(SESSION_ID, ClientHandle::new(SESSION_ID, tx))
            .await;

        // First turn-in: onFinish fires once and its AddGil drains.
        apply_complete_quest(PLAYER_ID, QUEST_ID, &registry, &db, &world, Some(&lua)).await;
        assert_eq!(
            db.add_gil(PLAYER_ID, 0).await.unwrap(),
            6000,
            "first turn-in awards the onFinish gil exactly once",
        );
        assert!(db.is_quest_completed(PLAYER_ID, QUEST_ID).await.unwrap());
        while rx.try_recv().is_ok() {} // drain the first burst

        // Second turn-in: guard trips before onFinish — no re-award, no
        // wire traffic, state unchanged.
        apply_complete_quest(PLAYER_ID, QUEST_ID, &registry, &db, &world, Some(&lua)).await;
        assert_eq!(
            db.add_gil(PLAYER_ID, 0).await.unwrap(),
            6000,
            "second turn-in must not re-award",
        );
        assert!(
            rx.try_recv().is_err(),
            "second turn-in must emit no packets",
        );
        assert!(db.is_quest_completed(PLAYER_ID, QUEST_ID).await.unwrap());

        let _ = std::fs::remove_dir_all(root);
    }

    /// A journal drop runs `onFinish(false)`'s commands (#980): the quest
    /// takes its story item back. They used to be logged and dropped.
    #[tokio::test]
    async fn abandon_runs_onfinish_commands_and_takes_the_item_back() {
        use common::db::ConnCallExt;

        const PLAYER_ID: u32 = 63;
        const QUEST_ID: u32 = 110_002;
        const FEED: u32 = 11_000_025;

        let root = tmpdir();
        std::fs::write(
            root.join("quests/man/man0l1.lua"),
            r#"
                function onFinish(player, quest, completed)
                    if (not completed) then
                        player:TakeBackItem(11000025, 1)
                    end
                end
            "#,
        )
        .unwrap();
        let lua = Arc::new(LuaEngine::new(&root));
        {
            let mut quests = std::collections::HashMap::new();
            quests.insert(
                QUEST_ID,
                crate::gamedata::QuestMeta {
                    id: QUEST_ID,
                    quest_name: "Treasures of the Main".to_string(),
                    class_name: "Man0l1".to_string(),
                    prerequisite: 0,
                    min_level: 1,
                },
            );
            lua.catalogs().install_quests(quests);
        }
        let db = crate::database::Database::open(tempdb()).await.unwrap();
        db.conn_for_test()
            .call_db(|c| {
                c.execute(
                    r"INSERT INTO characters (id, userId, slot, serverId, name)
                      VALUES (63, 0, 0, 0, 'Dropper')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let registry = ActorRegistry::new();
        let mut character = Character::new(PLAYER_ID);
        let mut quest = Quest::new(quest_actor_id(QUEST_ID), "Man0l1".to_string());
        quest.clear_dirty();
        character.quest_journal.add(quest);
        registry
            .insert(ActorHandle::new(
                PLAYER_ID,
                ActorKindTag::Player,
                100,
                44,
                character,
            ))
            .await;
        let world = WorldManager::new();
        apply_add_item(
            PLAYER_ID,
            crate::inventory::PKG_KEYITEMS,
            FEED,
            1,
            &registry,
            None,
            &db,
        )
        .await;

        apply_abandon_quest(
            PLAYER_ID,
            QUEST_ID,
            false,
            &registry,
            &db,
            &world,
            Some(&lua),
        )
        .await;

        assert_eq!(
            db.item_count(PLAYER_ID, crate::inventory::PKG_KEYITEMS, FEED)
                .await
                .unwrap(),
            0,
            "the drop takes the feed back",
        );
        assert!(
            !registry
                .get(PLAYER_ID)
                .await
                .unwrap()
                .character
                .read()
                .await
                .quest_journal
                .has(QUEST_ID)
        );
        let _ = std::fs::remove_dir_all(root);
    }
}

/// Writes one HP/MP/TP pool on an actor and broadcasts the
/// `stateAtQuicklyForAll` bundle. Shared by the packet processor and the
/// runtime drain (content-area ticks, e.g. the Man0u1 Coliseum heal).
pub(crate) async fn apply_set_pool(
    registry: &ActorRegistry,
    world: &WorldManager,
    actor_id: u32,
    kind: crate::lua::command::SetPoolKind,
    value: i32,
) {
    use crate::lua::command::SetPoolKind;
    let Some(handle) = registry.get(actor_id).await else {
        tracing::debug!(actor = actor_id, "SetPool: actor not in registry");
        return;
    };
    let value_i16 = value.clamp(0, i16::MAX as i32) as i16;
    let value_u16 = value.clamp(0, u16::MAX as i32) as u16;
    let post_pools = {
        let mut c = handle.character.write().await;
        match kind {
            SetPoolKind::Hp => {
                c.chara.hp = value_i16.min(c.chara.max_hp);
            }
            SetPoolKind::MaxHp => {
                let old_max = c.chara.max_hp;
                c.chara.max_hp = value_i16;
                // Heal-to-full when the player was at/under the
                // old cap — Meteor's setmaxhp behaviour.
                if c.chara.hp >= old_max || c.chara.hp == 0 {
                    c.chara.hp = value_i16;
                } else {
                    c.chara.hp = c.chara.hp.min(value_i16);
                }
            }
            SetPoolKind::Mp => {
                c.chara.mp = value_i16.min(c.chara.max_mp);
            }
            SetPoolKind::MaxMp => {
                let old_max = c.chara.max_mp;
                c.chara.max_mp = value_i16;
                if c.chara.mp >= old_max || c.chara.mp == 0 {
                    c.chara.mp = value_i16;
                } else {
                    c.chara.mp = c.chara.mp.min(value_i16);
                }
            }
            SetPoolKind::Tp => {
                c.chara.tp = value_u16;
            }
        }
        (
            c.chara.hp.max(0) as u16,
            c.chara.max_hp.max(0) as u16,
            c.chara.mp.max(0) as u16,
            c.chara.max_mp.max(0) as u16,
            c.chara.tp,
        )
    };
    let (hp, hp_max, mp, mp_max, tp) = post_pools;
    let mut subs = crate::packets::send::actor::build_chara_state_at_quickly_for_all(
        actor_id, hp, hp_max, mp, mp_max, tp,
    );
    // Players also get the player-variant bundle (extra fields:
    // class slot + main-skill level). Bnpcs don't need it; the
    // chara variant alone updates their nameplate HP bar.
    if handle.is_player() {
        let (class_slot, main_skill_level) = {
            let c = handle.character.read().await;
            (c.chara.class.max(0) as u8, c.chara.level.max(1) as u16)
        };
        subs.extend(
            crate::packets::send::actor::build_player_state_at_quickly_for_all(
                actor_id,
                hp,
                hp_max,
                class_slot,
                main_skill_level,
            ),
        );
    }
    for sub in subs {
        let bytes = sub.to_bytes();
        crate::runtime::dispatcher::send_to_self_if_player(
            registry,
            world,
            actor_id,
            bytes.clone(),
        )
        .await;
        crate::runtime::dispatcher::broadcast_to_neighbours(world, registry, actor_id, bytes).await;
    }
    tracing::info!(
        actor = actor_id,
        ?kind,
        value,
        hp,
        hp_max,
        mp,
        mp_max,
        tp,
        "SetPool applied + broadcast"
    );
}

#[cfg(test)]
mod realign_after_remove_tests {
    use super::realign_after_remove;
    use crate::data::InventoryItem;

    fn stack(unique_id: u64, item_id: u32, quantity: i32, slot: u16) -> InventoryItem {
        InventoryItem {
            unique_id,
            item_id,
            quantity,
            slot,
            ..Default::default()
        }
    }

    fn slots(items: &[InventoryItem]) -> Vec<(u64, u16, i32)> {
        items
            .iter()
            .map(|i| (i.unique_id, i.slot, i.quantity))
            .collect()
    }

    // Two stacks emptied in the middle of the bag (an egg set handed in):
    // the stacks after them move down and the two last slots are cleared.
    #[test]
    fn emptied_stacks_close_up() {
        let rows = vec![
            stack(1, 10, 2, 0),
            stack(2, 11, 3, 1),
            stack(3, 12, 1, 2),
            stack(4, 13, 1, 3),
            stack(5, 14, 3, 4),
        ];
        let updated = vec![stack(5, 14, 2, 4)];
        let packed = realign_after_remove(&rows, &updated, &[2, 4]);
        assert_eq!(slots(&packed.moved), vec![(3, 1, 1), (5, 2, 2)]);
        assert_eq!(slots(&packed.changed), vec![(3, 1, 1), (5, 2, 2)]);
        assert_eq!(packed.tail_slots, vec![3, 4]);
    }

    // A stack only shrinks: nothing moves, the client hears the new count.
    #[test]
    fn a_shrunk_stack_stays_put() {
        let rows = vec![stack(1, 10, 4, 0), stack(2, 11, 3, 1)];
        let updated = vec![stack(1, 10, 2, 0)];
        let packed = realign_after_remove(&rows, &updated, &[]);
        assert!(packed.moved.is_empty());
        assert_eq!(slots(&packed.changed), vec![(1, 0, 2)]);
        assert!(packed.tail_slots.is_empty());
    }

    // The last stack emptied: no move, only its slot cleared.
    #[test]
    fn the_last_stack_emptied() {
        let rows = vec![stack(1, 10, 4, 0), stack(2, 11, 3, 1)];
        let packed = realign_after_remove(&rows, &[], &[2]);
        assert!(packed.moved.is_empty());
        assert!(packed.changed.is_empty());
        assert_eq!(packed.tail_slots, vec![1]);
    }

    // A bag that already has holes (left by the old code) is packed too.
    #[test]
    fn old_holes_close_as_well() {
        let rows = vec![stack(1, 10, 1, 0), stack(2, 11, 1, 2), stack(3, 12, 2, 5)];
        let packed = realign_after_remove(&rows, &[], &[1]);
        assert_eq!(slots(&packed.moved), vec![(2, 0, 1), (3, 1, 2)]);
        assert_eq!(packed.tail_slots, vec![2, 5]);
    }
}

#[cfg(test)]
mod zone_in_deferred_tests {
    use super::broadcast_quest_enpc_update;
    use crate::actor::Character;
    use crate::actor::quest::QuestEnpc;
    use crate::runtime::actor_registry::{ActorHandle, ActorKindTag, ActorRegistry};
    use crate::world_manager::WorldManager;

    /// #348: a quest NPC update sent while a deferred zone-in bundle is
    /// parked names destination actors the client has not spawned, and
    /// the client hangs on Now Loading (Man0g1's Fane exit: IncCounter's
    /// onStateChange drained right after DoZoneChange). It is held; the
    /// bundle carries the state. Once the bundle is out it goes through.
    #[tokio::test]
    async fn quest_enpc_update_is_held_while_zone_in_is_deferred() {
        use crate::data::ClientHandle;

        const PLAYER_ID: u32 = 71;
        const SESSION_ID: u32 = 48;
        const NPC_CLASS_ID: u32 = 1_000_009;
        const NPC_ACTOR_ID: u32 = 0x4670_0001;

        let registry = ActorRegistry::new();
        registry
            .insert(ActorHandle::new(
                PLAYER_ID,
                ActorKindTag::Player,
                206,
                SESSION_ID,
                Character::new(PLAYER_ID),
            ))
            .await;
        let mut npc = Character::new(NPC_ACTOR_ID);
        npc.chara.actor_class_id = NPC_CLASS_ID;
        registry
            .insert(ActorHandle::new(
                NPC_ACTOR_ID,
                ActorKindTag::Npc,
                206,
                0,
                npc,
            ))
            .await;

        let world = WorldManager::new();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(32);
        world
            .register_client(SESSION_ID, ClientHandle::new(SESSION_ID, tx))
            .await;
        let mut session = crate::data::Session::new(SESSION_ID);
        session.current_zone_id = 206;
        session.pending_zone_in = Some(crate::data::PendingZoneIn {
            fire_at_unix_ms: u64::MAX,
            spawn_type: 15,
            commit_keep_list: true,
            notify_private_area: false,
        });
        world.upsert_session(session.clone()).await;

        let enpc = QuestEnpc::new(NPC_CLASS_ID, 2, true, true, false, false);
        broadcast_quest_enpc_update(PLAYER_ID, enpc, &registry, &world).await;
        assert!(
            rx.try_recv().is_err(),
            "held while the zone-in bundle is parked"
        );

        session.pending_zone_in = None;
        world.upsert_session(session).await;
        broadcast_quest_enpc_update(PLAYER_ID, enpc, &registry, &world).await;
        assert!(rx.try_recv().is_ok(), "sent once the bundle is out");
    }
}

#[cfg(test)]
mod man0g1_gate_trigger_tests {
    /// Man0g1's GATE_TRIGGER (class 1090202) stands on the road past the
    /// White Wolf Gate. A player can be there in either town zone (the
    /// road is walkable before any seam) or in zone 150 itself: a timed-
    /// out or abandoned escort duty drops the player back at the trigger
    /// in public Central Shroud, and with no copy in 150 the duty could
    /// never be started again (#350).
    #[test]
    fn gate_trigger_spawns_in_both_towns_and_the_central_shroud() {
        let sql = include_str!("../../../common/sql/data/server_spawn_locations.sql");
        let mut zones: Vec<u32> = sql
            .lines()
            .filter(|l| l.starts_with('(') && l.contains(", 1090202, "))
            .map(|l| {
                let f: Vec<&str> = l.trim_start_matches('(').split(", ").collect();
                assert_eq!(&f[6..9], &["-194.73", "3.5", "-1021.33"], "{l}");
                f[3].parse().unwrap()
            })
            .collect();
        zones.sort_unstable();
        assert_eq!(zones, vec![150, 155, 206]);
    }
}

#[cfg(test)]
mod equipped_message_tests {
    use super::equipped_by_message;
    use crate::runtime::class_level::class_by_name;

    /// The refusal names every class whose gear set holds the item (#907).
    #[test]
    fn names_each_class_that_has_it_equipped() {
        let gla = class_by_name("Gladiator").unwrap();
        let lnc = class_by_name("Lancer").unwrap();
        let mrd = class_by_name("Marauder").unwrap();
        assert_eq!(
            equipped_by_message(&[gla], "sold"),
            "That item is equipped by your Gladiator and can't be sold."
        );
        assert_eq!(
            equipped_by_message(&[gla, lnc], "discarded"),
            "That item is equipped by your Gladiator and Lancer and can't be discarded."
        );
        assert_eq!(
            equipped_by_message(&[gla, mrd, lnc], "sold"),
            "That item is equipped by your Gladiator, Marauder and Lancer and can't be sold."
        );
    }
}

/// #1027: an NPC a quest lets go of (completion, drop, or a step that no
/// longer uses it) goes back to exactly what a fresh spawn gives it, so its
/// own line, shop or guild menu still answers.
#[cfg(test)]
mod enpc_clear_talk_tests {
    use super::*;
    use crate::actor::Character;
    use crate::actor::event_conditions::parse_event_conditions;
    use crate::actor::quest::{Quest, quest_actor_id};
    use crate::data::ClientHandle;
    use common::db::ConnCallExt;

    const PLAYER_ID: u32 = 71;
    const SESSION_ID: u32 = 52;
    const QUEST_ID: u32 = 110_726;
    const NPC_ACTOR_ID: u32 = 0x4688_004B;

    /// Peneli Zuneli's conditions (PopulaceStandard with a DftWil line).
    const DEFAULT_LINE: &str = r#"{"talkEventConditions":[{"unknown1":4,"unknown2":0,"conditionName":"talkDefault"}],"noticeEventConditions":[{"unknown1":0,"unknown2":1,"conditionName":"noticeEvent"}]}"#;
    /// A Grand Company officer (rank-up, seals): talk, notice and an emote.
    const OFFICER: &str = r#"{"talkEventConditions":[{"unknown1":4,"unknown2":0,"conditionName":"talkDefault"}],"noticeEventConditions":[{"unknown1":0,"unknown2":1,"conditionName":"noticeEvent"}],"emoteEventConditions":[{"unknown1":4,"unknown2":0,"emoteId":146,"conditionName":"emoteDefault1"}]}"#;

    /// `(ty, enabled, condition)` of every 0x0136 SetEventStatus the NPC
    /// got, in order.
    fn statuses(packets: &[Vec<u8>]) -> Vec<(u8, bool, String)> {
        packets
            .iter()
            .filter(|p| {
                p.len() >= 0x45
                    && p[4..8] == NPC_ACTOR_ID.to_le_bytes()
                    && u16::from_le_bytes([p[0x12], p[0x13]])
                        == crate::packets::opcodes::OP_SET_EVENT_STATUS
            })
            .map(|p| {
                let name = p[0x25..0x45].split(|b| *b == 0).next().unwrap_or(&[]);
                (
                    p[0x24],
                    u32::from_le_bytes([p[0x20], p[0x21], p[0x22], p[0x23]]) != 0,
                    String::from_utf8_lossy(name).into_owned(),
                )
            })
            .collect()
    }

    /// What a fresh spawn of the NPC sends when it is no quest's ENPC.
    fn spawn_statuses(npc: &Character) -> Vec<(u8, bool, String)> {
        let bundle = crate::world_manager::build_retainer_spawn_bundle(npc, "wil0Town01a");
        let bytes: Vec<Vec<u8>> = bundle.iter().map(|s| s.to_bytes()).collect();
        statuses(&bytes)
    }

    fn npc(conditions: &str) -> Character {
        let mut npc = Character::new(NPC_ACTOR_ID);
        npc.chara.actor_class_id = 1_001_421;
        npc.base.actor_id = NPC_ACTOR_ID;
        npc.base.event_conditions = parse_event_conditions(conditions).unwrap();
        npc
    }

    struct Rig {
        registry: ActorRegistry,
        world: WorldManager,
        db: Database,
        rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
        handle: ActorHandle,
    }

    async fn rig(conditions: &str) -> Rig {
        let db = Database::open(super::tests::tempdb()).await.unwrap();
        db.conn_for_test()
            .call_db(|c| {
                c.execute(
                    r"INSERT INTO characters (id, userId, slot, serverId, name)
                      VALUES (71, 0, 0, 0, 'Talker')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let registry = ActorRegistry::new();
        let mut character = Character::new(PLAYER_ID);
        let mut quest = Quest::new(quest_actor_id(QUEST_ID), "Etc3u1".to_string());
        // The quest's turn-in marker is on the NPC, talk on.
        let _ = quest
            .state
            .add_enpc(QuestEnpc::new(1_001_421, 4, true, true, false, false));
        quest.clear_dirty();
        character.quest_journal.add(quest);
        let handle = ActorHandle::new(PLAYER_ID, ActorKindTag::Player, 100, SESSION_ID, character);
        registry.insert(handle.clone()).await;
        registry
            .insert(ActorHandle::new(
                NPC_ACTOR_ID,
                ActorKindTag::Npc,
                100,
                0,
                npc(conditions),
            ))
            .await;
        let world = WorldManager::new();
        let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(256);
        world
            .register_client(SESSION_ID, ClientHandle::new(SESSION_ID, tx))
            .await;
        // The client has the NPC (zone-in bundle or stream).
        let mut session = crate::data::Session::new(SESSION_ID);
        session.current_zone_id = 100;
        session.actor_instance_list.insert(NPC_ACTOR_ID);
        world.upsert_session(session).await;
        Rig {
            registry,
            world,
            db,
            rx,
            handle,
        }
    }

    fn drain(rx: &mut tokio::sync::mpsc::Receiver<Vec<u8>>) -> Vec<Vec<u8>> {
        let mut v = Vec::new();
        while let Ok(p) = rx.try_recv() {
            v.push(p);
        }
        v
    }

    fn assert_spawn_state(got: Vec<(u8, bool, String)>, conditions: &str) {
        let want = spawn_statuses(&npc(conditions));
        assert!(!want.is_empty());
        assert!(
            want.iter().filter(|s| s.0 == 1).all(|s| s.1),
            "a spawn gives talk on: {want:?}"
        );
        assert_eq!(
            got, want,
            "the clear must leave the NPC as a fresh spawn does"
        );
    }

    #[tokio::test]
    async fn completion_leaves_the_giver_talkable() {
        let mut r = rig(DEFAULT_LINE).await;
        apply_complete_quest(PLAYER_ID, QUEST_ID, &r.registry, &r.db, &r.world, None).await;
        assert!(
            r.handle
                .character
                .read()
                .await
                .quest_journal
                .is_completed(QUEST_ID)
        );
        assert_spawn_state(statuses(&drain(&mut r.rx)), DEFAULT_LINE);
    }

    #[tokio::test]
    async fn a_drop_leaves_the_giver_talkable() {
        let mut r = rig(DEFAULT_LINE).await;
        apply_abandon_quest(
            PLAYER_ID,
            QUEST_ID,
            true,
            &r.registry,
            &r.db,
            &r.world,
            None,
        )
        .await;
        assert!(!r.handle.character.read().await.quest_journal.has(QUEST_ID));
        assert_spawn_state(statuses(&drain(&mut r.rx)), DEFAULT_LINE);
    }

    #[tokio::test]
    async fn a_step_that_drops_the_npc_leaves_it_talkable() {
        let mut r = rig(OFFICER).await;
        // The next step no longer sets the NPC: it moves to `old` and is
        // drained as stale.
        {
            let mut c = r.handle.character.write().await;
            c.quest_journal
                .get_mut(QUEST_ID)
                .unwrap()
                .state
                .begin_sequence_swap();
        }
        apply_quest_update_enpcs(PLAYER_ID, QUEST_ID, &r.registry, &r.db, &r.world, None).await;
        assert!(r.handle.character.read().await.quest_journal.has(QUEST_ID));
        assert_spawn_state(statuses(&drain(&mut r.rx)), OFFICER);
    }

    /// `(actor, icon)` of every 0x00E3 quest graphic sent.
    fn graphics(packets: &[Vec<u8>]) -> Vec<(u32, i32)> {
        packets
            .iter()
            .filter(|p| {
                p.len() >= 0x24
                    && u16::from_le_bytes([p[0x12], p[0x13]])
                        == crate::packets::opcodes::OP_ACTOR_SPECIAL_GRAPHIC
            })
            .map(|p| {
                (
                    u32::from_le_bytes([p[4], p[5], p[6], p[7]]),
                    i32::from_le_bytes([p[0x20], p[0x21], p[0x22], p[0x23]]),
                )
            })
            .collect()
    }

    /// Make the rig's NPC quest cast that only this quest's step opens
    /// (`server_spawn_location_quests` gate 'step'). `tag` keeps the tag
    /// alive for the test and forgets it after.
    struct Tag(Vec<u32>);
    impl Drop for Tag {
        fn drop(&mut self) {
            for id in &self.0 {
                crate::quest_cast::tag_actor(*id, 1_001_421, &[]);
            }
        }
    }
    fn tag(ids: &[u32]) -> Tag {
        for id in ids {
            crate::quest_cast::tag_actor(
                *id,
                1_001_421,
                &crate::quest_cast::parse_gates(&format!("{QUEST_ID}:step")),
            );
        }
        Tag(ids.to_vec())
    }

    async fn drop_from_step(r: &Rig) {
        let mut c = r.handle.character.write().await;
        c.quest_journal
            .get_mut(QUEST_ID)
            .unwrap()
            .state
            .begin_sequence_swap();
    }

    /// #1042: the step that named a quest-only NPC is over, so the quest
    /// view no longer opens him, but he is still on the client beside the
    /// player. He gets the clear: no marker, spawn event status.
    #[tokio::test]
    async fn a_step_that_drops_quest_cast_clears_it_on_the_client() {
        let mut r = rig(OFFICER).await;
        let _t = tag(&[NPC_ACTOR_ID]);
        drop_from_step(&r).await;
        apply_quest_update_enpcs(PLAYER_ID, QUEST_ID, &r.registry, &r.db, &r.world, None).await;
        let got = drain(&mut r.rx);
        assert_eq!(graphics(&got), vec![(NPC_ACTOR_ID, 0)]);
        assert_spawn_state(statuses(&got), OFFICER);
    }

    /// #1042: the same when the quest is completed (the journal slot is
    /// emptied before the clear).
    #[tokio::test]
    async fn completing_the_quest_clears_its_quest_cast_on_the_client() {
        let mut r = rig(DEFAULT_LINE).await;
        let _t = tag(&[NPC_ACTOR_ID]);
        apply_complete_quest(PLAYER_ID, QUEST_ID, &r.registry, &r.db, &r.world, None).await;
        let got = drain(&mut r.rx);
        assert_eq!(graphics(&got), vec![(NPC_ACTOR_ID, 0)]);
        assert_spawn_state(statuses(&got), DEFAULT_LINE);
    }

    /// #1042: the clear goes by what the client has. A nearer hidden copy
    /// the client was never sent gets nothing (launcher #71); the copy it
    /// has is cleared.
    #[tokio::test]
    async fn a_hidden_copy_the_client_never_had_gets_no_clear() {
        const NEVER_SENT: u32 = 0x4688_004C;
        let mut r = rig(DEFAULT_LINE).await;
        let mut far = npc(DEFAULT_LINE);
        far.base.actor_id = NEVER_SENT;
        // the listed copy stands 5 away, this one on top of the player
        r.registry
            .get(NPC_ACTOR_ID)
            .await
            .unwrap()
            .character
            .write()
            .await
            .base
            .position_x = 5.0;
        r.registry
            .insert(ActorHandle::new(NEVER_SENT, ActorKindTag::Npc, 100, 0, far))
            .await;
        let _t = tag(&[NPC_ACTOR_ID, NEVER_SENT]);
        drop_from_step(&r).await;
        apply_quest_update_enpcs(PLAYER_ID, QUEST_ID, &r.registry, &r.db, &r.world, None).await;
        let got = drain(&mut r.rx);
        assert_eq!(graphics(&got), vec![(NPC_ACTOR_ID, 0)]);
        assert!(
            !got.iter()
                .any(|p| p.len() >= 8 && p[4..8] == NEVER_SENT.to_le_bytes()),
            "nothing for an actor the client doesn't have"
        );
    }

    /// #1042: another quest still sets the class. Its state goes to the
    /// copy that quest opens, and a copy on the client that is now hidden
    /// is cleared.
    #[tokio::test]
    async fn a_still_set_class_clears_the_hidden_copy_on_the_client() {
        const OTHER_QUEST: u32 = 110_727;
        const OTHERS_COPY: u32 = 0x4688_004D;
        let mut r = rig(DEFAULT_LINE).await;
        r.registry
            .insert(ActorHandle::new(OTHERS_COPY, ActorKindTag::Npc, 100, 0, {
                let mut n = npc(DEFAULT_LINE);
                n.base.actor_id = OTHERS_COPY;
                n.base.position_x = 8.0;
                n
            }))
            .await;
        {
            let mut c = r.handle.character.write().await;
            let mut q = Quest::new(quest_actor_id(OTHER_QUEST), "Etc3u2".to_string());
            let _ = q
                .state
                .add_enpc(QuestEnpc::new(1_001_421, 2, true, false, false, false));
            q.clear_dirty();
            c.quest_journal.add(q);
        }
        let mut s = r.world.session(SESSION_ID).await.unwrap();
        s.actor_instance_list.insert(OTHERS_COPY);
        r.world.upsert_session(s).await;
        let _t = tag(&[NPC_ACTOR_ID]);
        crate::quest_cast::tag_actor(
            OTHERS_COPY,
            1_001_421,
            &crate::quest_cast::parse_gates(&format!("{OTHER_QUEST}:step")),
        );
        let _t2 = Tag(vec![OTHERS_COPY]);
        drop_from_step(&r).await;
        apply_quest_update_enpcs(PLAYER_ID, QUEST_ID, &r.registry, &r.db, &r.world, None).await;
        let got = graphics(&drain(&mut r.rx));
        assert!(got.contains(&(OTHERS_COPY, 2)), "{got:?}");
        assert!(got.contains(&(NPC_ACTOR_ID, 0)), "{got:?}");
    }

    /// One NPC of each kind: a default line, a shop (same conditions as
    /// PopulaceShopSalesman / PopulaceGuildShop rows), an officer with an
    /// emote, and an NPC with no conditions at all, which gets nothing.
    #[test]
    fn the_clear_set_matches_the_spawn_set_for_every_kind() {
        const SHOP: &str = DEFAULT_LINE;
        for conditions in [DEFAULT_LINE, SHOP, OFFICER] {
            let n = npc(conditions);
            let clear: Vec<Vec<u8>> =
                crate::packets::send::actor::build_actor_default_event_status_packets(
                    NPC_ACTOR_ID,
                    &n.base.event_conditions,
                )
                .iter()
                .map(|s| s.to_bytes())
                .collect();
            assert_spawn_state(statuses(&clear), conditions);
        }
        let nothing = npc("{}");
        assert!(
            crate::packets::send::actor::build_actor_default_event_status_packets(
                NPC_ACTOR_ID,
                &nothing.base.event_conditions,
            )
            .is_empty()
        );
        assert!(spawn_statuses(&nothing).is_empty());
    }
}
