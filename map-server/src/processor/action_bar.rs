// XIVLegacy Server — FINAL FANTASY XIV v1.23b server (lobby/world/map)
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `EquipAbilityCommand`: setting, moving and removing actions from the
//! Actions & Traits menu (#893).
//!
//! Meteor runs this in `commands/EquipAbilityCommand.lua`, which needs a
//! battle-command lookup and a live `charaWork.command` array that the
//! Lua bindings here don't have; the script died on every request and
//! never ended the event. It runs natively instead: the rules are in
//! `runtime::action_bar`, the slot writes reuse the Equip/Unequip/Swap
//! appliers, and the "Additional Actions n/m" count is sent after every
//! change.

use common::luaparam::LuaParam;

use super::PacketProcessor;
use crate::lua::command::LuaCommand;
use crate::runtime::action_bar::{self, ActionInfo, BarChange, BarOwner};
use crate::runtime::actor_registry::ActorHandle;

/// The property group the count lives in on the client.
const COUNT_TARGET: &str = "charaWork/battleStateForSelf";

fn param_u32(p: Option<&LuaParam>) -> u32 {
    match p {
        Some(LuaParam::Int32(v)) => *v as u32,
        Some(LuaParam::UInt32(v)) => *v,
        Some(LuaParam::Short(v)) => *v as u32,
        Some(LuaParam::Byte(v)) => u32::from(*v),
        _ => 0,
    }
}

impl PacketProcessor {
    fn battle_command_info(&self) -> impl Fn(u16) -> Option<ActionInfo> + '_ {
        let commands = self
            .lua
            .as_ref()
            .and_then(|l| l.catalogs().battle_commands.read().ok());
        move |id| {
            commands.as_ref().and_then(|m| {
                m.get(&id).map(|c| ActionInfo {
                    job: c.job,
                    level: c.level,
                })
            })
        }
    }

    pub(super) async fn apply_equip_ability_command(
        &self,
        handle: &ActorHandle,
        command_actor_id: u32,
        event_name: String,
        params: &[LuaParam],
    ) {
        let player_id = handle.actor_id;
        let slot = param_u32(params.first()).min(u32::from(u16::MAX)) as u16;
        let command = param_u32(params.get(1));
        if !crate::runtime::monster_mode::is_transformed(player_id) {
            let (bar, class, job, levels) = {
                let c = handle.character.read().await;
                (
                    c.chara.hotbar.clone(),
                    c.chara.class.max(0) as u8,
                    c.chara.current_job as u8,
                    c.battle_save.skill_level.to_vec(),
                )
            };
            let owner = BarOwner {
                class,
                job,
                skill_levels: &levels,
            };
            let change = action_bar::plan(slot, command, &bar, &owner, self.battle_command_info());
            tracing::info!(
                player = player_id,
                slot,
                command,
                ?change,
                "EquipAbilityCommand"
            );
            let bar_class = if job != 0 { job } else { class };
            const BORDER: u16 = 0x20;
            match change {
                BarChange::Set { slot, command } => {
                    // A newly set action starts on its cooldown (pmeteor
                    // `EquipAbility`), like one learned at a level-up.
                    let recast_end = self.recast_end_from_now(command);
                    self.apply_equip_ability(
                        player_id,
                        bar_class,
                        u32::from(command),
                        slot + BORDER,
                        recast_end,
                    )
                    .await
                }
                BarChange::Swap { from, to } => {
                    self.apply_swap_abilities(player_id, bar_class, from + BORDER, to + BORDER)
                        .await
                }
                BarChange::Remove { slot } => {
                    self.apply_unequip_ability(player_id, bar_class, slot).await
                }
                BarChange::Refuse(text_id) => self.send_world_master_message(handle, text_id).await,
                BarChange::Nothing => {}
            }
            self.send_other_class_ability_count(player_id).await;
        }
        let end = LuaCommand::EndEvent {
            player_id,
            event_owner: command_actor_id,
            event_name,
        };
        Box::pin(self.apply_event_script_commands(handle, vec![end])).await;
    }

    /// `now + command's max recast` in unix seconds (now, when unknown).
    fn recast_end_from_now(&self, command: u16) -> u32 {
        let max_recast = self
            .lua
            .as_ref()
            .and_then(|l| l.catalogs().battle_commands.read().ok())
            .and_then(|m| m.get(&command).map(|c| c.max_recast_time_seconds))
            .unwrap_or(0);
        common::utils::unix_timestamp().saturating_add(max_recast)
    }

    async fn send_world_master_message(&self, handle: &ActorHandle, text_id: u16) {
        let Some(client) = self.world.client(handle.session_id).await else {
            return;
        };
        let mut pkt = crate::packets::send::misc::build_text_sheet_no_source_auto(
            crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
            crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
            text_id,
            crate::packets::send::misc::MESSAGE_TYPE_SYSTEM,
            &[LuaParam::UInt32(0), LuaParam::UInt32(0)],
            false,
        );
        pkt.set_target_id(handle.session_id);
        client.send_bytes(pkt.to_bytes()).await;
    }

    /// The "Additional Actions n/m" numbers for a player in the world.
    pub(crate) async fn other_class_ability_count(&self, player_id: u32) -> Option<(u8, u8)> {
        let handle = self.registry.get(player_id).await?;
        let c = handle.character.read().await;
        let owner = BarOwner {
            class: c.chara.class.max(0) as u8,
            job: c.chara.current_job as u8,
            skill_levels: &c.battle_save.skill_level,
        };
        let count =
            action_bar::other_class_count(&c.chara.hotbar, &owner, self.battle_command_info());
        let cap = action_bar::other_class_cap(owner.level(), owner.job != 0);
        Some((count, cap))
    }

    /// Send the "Additional Actions n/m" numbers to the player's client.
    pub(crate) async fn send_other_class_ability_count(&self, player_id: u32) {
        let Some((count, cap)) = self.other_class_ability_count(player_id).await else {
            return;
        };
        let Some(handle) = self.registry.get(player_id).await else {
            return;
        };
        let Some(client) = self.world.client(handle.session_id).await else {
            return;
        };
        let mut b =
            crate::packets::send::actor::ActorPropertyPacketBuilder::new(player_id, COUNT_TARGET);
        b.add_byte("charaWork.parameterTemp.otherClassAbilityCount[0]", count);
        b.add_byte("charaWork.parameterTemp.otherClassAbilityCount[1]", cap);
        for mut sub in b.done() {
            sub.set_target_id(handle.session_id);
            client.send_bytes(sub.to_bytes()).await;
        }
    }
}
