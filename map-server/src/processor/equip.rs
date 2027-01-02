// XIVLegacy Server — FINAL FANTASY XIV v1.23b server (lobby/world/map)
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `EquipCommand`: equipping and removing gear from the Gear window.
//!
//! Meteor runs this in `commands/EquipCommand.lua` on top of its live
//! `ReferencedItemPackage`. Most of what that script calls has no binding
//! here, so it's done natively against the database: equip or clear the
//! gear slot, switch class when a main hand of another class goes on,
//! re-link the client's equipment package, and redraw the gear graphics.

use common::luaparam::LuaParam;

use super::PacketProcessor;
use crate::actor::player::{
    SLOT_BODY, SLOT_EARS, SLOT_FEET, SLOT_FINGER_LEFT, SLOT_FINGER_RIGHT, SLOT_HANDS, SLOT_HEAD,
    SLOT_LEGS, SLOT_MAINHAND, SLOT_NECK, SLOT_OFFHAND, SLOT_PACK, SLOT_THROWINGWEAPON,
    SLOT_UNDERGARMENT, SLOT_UNDERSHIRT, SLOT_WAIST, SLOT_WRISTS, gear_locked_slots, gear_slot_fits,
};
use crate::lua::command::LuaCommand;
use crate::packets::send as tx;
use crate::runtime::actor_registry::ActorHandle;

const WORLD_MASTER: u32 = 0x5FF8_0001;
/// "You equip <item>." / "You remove <item>." / "<item> cannot be removed."
const MSG_EQUIPPED: u32 = 30601;
const MSG_REMOVED: u32 = 30602;
const MSG_CANNOT_REMOVE: u32 = 30730;
const LOG_SYSTEM: u8 = 0x20;
/// The bag: 200 slots, code 0.
const NORMAL_CAPACITY: u16 = 200;
const NORMAL_CODE: u16 = 0;
/// The equipment package: 35 gear slots, code 0x00FE.
const EQUIPMENT_CAPACITY: u16 = 35;
const EQUIPMENT_CODE: u16 = 0x00FE;
/// Bare hands and feet (Meteor `GraphicChange(slot, 0, 1, 0, 0)`).
const BARE_GRAPHIC: u32 = 1 << 10;

/// Every gear slot that draws something.
const DRAWN_SLOTS: [u16; 16] = [
    SLOT_MAINHAND,
    SLOT_OFFHAND,
    SLOT_THROWINGWEAPON,
    SLOT_PACK,
    SLOT_HEAD,
    SLOT_BODY,
    SLOT_LEGS,
    SLOT_HANDS,
    SLOT_FEET,
    SLOT_WAIST,
    SLOT_NECK,
    SLOT_EARS,
    SLOT_WRISTS,
    SLOT_FINGER_RIGHT,
    SLOT_FINGER_LEFT,
    SLOT_UNDERSHIRT,
];

/// Whether a main hand of `new_class` changes the class of a player whose
/// gear is worn as `current` (the class, or the job while one is on). A
/// weapon of the job's own class is a weapon swap and keeps the job (#866).
pub(crate) fn is_class_change(current: u8, new_class: u8) -> bool {
    new_class != current && crate::runtime::class_level::class_of_job(current) != Some(new_class)
}

/// Whether a class at `level` may put on gear locked behind `required`
/// (`None`: no required level, only an optimal one) (#875).
pub(crate) fn meets_required_level(required: Option<i16>, level: i16) -> bool {
    required.is_none_or(|r| level >= r)
}

/// The class whose level counts for gear put on in `equip_slot` while worn
/// as `current` (the class, or the job while one is on): the new class when
/// a main hand switches class, else the class itself (a job's level is its
/// class's).
pub(crate) fn gear_level_class(current: u8, equip_slot: u16, catalog_id: u32) -> u8 {
    match weapon_class(catalog_id) {
        Some(new_class) if equip_slot == SLOT_MAINHAND && is_class_change(current, new_class) => {
            new_class
        }
        _ => crate::runtime::class_level::class_of_job(current).unwrap_or(current),
    }
}

/// Who wears gear put on in `equip_slot` while worn as `current` (the
/// class, or the job while one is on): the new class when a main hand
/// switches class, else `current` itself.
pub(crate) fn gear_wearer(current: u8, equip_slot: u16, catalog_id: u32) -> u8 {
    match weapon_class(catalog_id) {
        Some(new_class) if equip_slot == SLOT_MAINHAND && is_class_change(current, new_class) => {
            new_class
        }
        _ => current,
    }
}

/// Logs, once per id, a compatibility id the class table doesn't know; the
/// piece still goes on (a gap in the table never takes gear away).
fn warn_unknown_compatibility(compatibility: u32, catalog_id: u32) {
    static SEEN: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&compatibility) {
        seen.push(compatibility);
        tracing::warn!(
            compatibility,
            item = catalog_id,
            "EquipCommand: class line id not in the gear table; letting the piece on"
        );
    }
}

/// The gear slots `old` had filled that `new` leaves empty: after a class
/// switch the client still shows the old class's pieces there until it is
/// told to clear them (#890).
pub(crate) fn slots_left_empty(old: &[u16], new: &[u16]) -> Vec<u16> {
    let mut out: Vec<u16> = old.iter().copied().filter(|s| !new.contains(s)).collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The class a main hand makes you (Meteor `ItemData.Is*Weapon`).
pub(crate) fn weapon_class(catalog_id: u32) -> Option<u8> {
    Some(match catalog_id / 10_000 {
        402 => 2,  // pugilist
        403 => 3,  // gladiator
        404 => 4,  // marauder
        407 => 7,  // archer
        408 => 8,  // lancer
        502 => 22, // thaumaturge
        503 => 23, // conjurer
        601 => 29, // carpenter
        602 => 30, // blacksmith
        603 => 31, // armorer
        604 => 32, // goldsmith
        605 => 33, // leatherworker
        606 => 34, // weaver
        607 => 35, // alchemist
        608 => 36, // culinarian
        701 => 39, // miner
        702 => 40, // botanist
        703 => 41, // fisher
        _ => return None,
    })
}

/// Appearance slots (0x00D6 indices) a gear slot draws into, with the
/// `characters_appearance` column that keeps each, if any.
fn graphic_slots(equip_slot: u16) -> &'static [(usize, Option<&'static str>)] {
    match equip_slot {
        SLOT_MAINHAND => &[(5, Some("mainhand"))],
        SLOT_OFFHAND => &[(6, Some("offhand"))],
        SLOT_THROWINGWEAPON => &[(9, None)],
        SLOT_PACK => &[(10, None)],
        SLOT_HEAD => &[(12, Some("head"))],
        SLOT_BODY => &[(13, Some("body"))],
        SLOT_LEGS => &[(14, Some("legs"))],
        SLOT_HANDS => &[(15, Some("hands"))],
        SLOT_FEET => &[(16, Some("feet"))],
        SLOT_WAIST => &[(17, Some("waist"))],
        SLOT_NECK => &[(18, Some("neck"))],
        SLOT_EARS => &[(19, Some("leftEar")), (20, Some("rightEar"))],
        SLOT_WRISTS => &[(21, None), (22, None)],
        SLOT_FINGER_RIGHT => &[(23, Some("rightFinger"))],
        SLOT_FINGER_LEFT => &[(24, Some("leftFinger"))],
        _ => &[],
    }
}

/// The gear slots to redraw for changed ones. The off hand goes with the main
/// hand: its model can be the main hand's second one.
fn slots_to_redraw(changed: &[u16]) -> Vec<u16> {
    let mut slots = changed.to_vec();
    if slots.contains(&SLOT_MAINHAND) && !slots.contains(&SLOT_OFFHAND) {
        slots.push(SLOT_OFFHAND);
    }
    slots
}

/// Pack item graphics into an appearance id (Meteor `Player.GraphicChange`).
fn pack_graphic((weapon, equipment, variant, color): (u32, u32, u32, u32)) -> u32 {
    let mixed = if weapon == 0 {
        ((variant & 0x1F) << 5) | color
    } else {
        variant
    };
    (weapon & 0x3FF) << 20 | (equipment & 0x3FF) << 10 | (mixed & 0x3FF)
}

impl PacketProcessor {
    /// `EquipCommand` from the Gear window. Params after the trigger name:
    /// the bag item (Type7, nil to remove), seven unused, the 1-based gear
    /// slot, and the item ids (Type9).
    pub(super) async fn apply_equip_command(
        &self,
        handle: &ActorHandle,
        command_actor_id: u32,
        event_name: String,
        params: &[LuaParam],
    ) {
        let player_id = handle.actor_id;
        // Changing gear or class ends Monster Mode first, so the change
        // lands on the player's own body.
        if crate::runtime::monster_mode::release(player_id, "gear")
            .await
            .is_some()
        {
            crate::runtime::monster_mode::refresh_client(&self.registry, &self.world, player_id)
                .await;
        }
        let item_ref = match params.first() {
            Some(LuaParam::Type7 {
                slot,
                inventory_type,
                ..
            }) => Some((*inventory_type as u16, *slot as u16)),
            _ => None,
        };
        let equip_slot = match params.get(8) {
            Some(LuaParam::Int32(v)) => (*v as i64) - 1,
            Some(LuaParam::UInt32(v)) => (*v as i64) - 1,
            Some(LuaParam::Short(v)) => (*v as i64) - 1,
            Some(LuaParam::Byte(v)) => (*v as i64) - 1,
            _ => -1,
        };
        if (0..EQUIPMENT_CAPACITY as i64).contains(&equip_slot) {
            let equip_slot = equip_slot as u16;
            match item_ref {
                Some((package, slot)) => {
                    self.equip_gear(player_id, equip_slot, package, slot).await
                }
                None => self.remove_gear(player_id, equip_slot).await,
            }
        } else {
            tracing::warn!(
                player = player_id,
                ?params,
                "EquipCommand: no gear slot in params"
            );
        }
        let end = LuaCommand::EndEvent {
            player_id,
            event_owner: command_actor_id,
            event_name,
        };
        Box::pin(self.apply_event_script_commands(handle, vec![end])).await;
    }

    async fn current_class(&self, player_id: u32) -> u8 {
        let Some(handle) = self.registry.get(player_id).await else {
            return 0;
        };
        let c = handle.character.read().await;
        if c.chara.current_job != 0 {
            c.chara.current_job as u8
        } else {
            c.chara.class.max(0) as u8
        }
    }

    /// `class_id`'s level for a player in the world (0 if not found).
    async fn player_class_level(&self, player_id: u32, class_id: u8) -> i16 {
        let Some(handle) = self.registry.get(player_id).await else {
            return 0;
        };
        let c = handle.character.read().await;
        c.battle_save
            .skill_level
            .get(class_id as usize)
            .copied()
            .unwrap_or(0)
    }

    pub(super) async fn equip_gear(
        &self,
        player_id: u32,
        equip_slot: u16,
        package: u16,
        slot: u16,
    ) {
        let Ok(Some((server_item_id, catalog_id))) = self
            .db
            .resolve_bag_slot_item_id(player_id, package, slot)
            .await
        else {
            tracing::debug!(
                player = player_id,
                package,
                slot,
                "EquipCommand: bag slot empty"
            );
            return;
        };
        // The client sends whatever slot the item was dropped on; gear that
        // doesn't go there is refused (a robe on the head draws white).
        let point = self.db.item_equip_point(catalog_id).await.ok().flatten();
        if let Some(point) = point
            && gear_slot_fits(point, equip_slot) == Some(false)
        {
            tracing::warn!(
                player = player_id,
                item = catalog_id,
                point,
                equip_slot,
                "EquipCommand: item doesn't go in that gear slot"
            );
            return;
        }
        let mut class_id = self.current_class(player_id).await;
        // Gear with a required level stays in the bag below that level, like
        // gear dropped on the wrong slot (#875).
        let required = self.db.item_required_level(catalog_id).await.ok().flatten();
        let level_class = gear_level_class(class_id, equip_slot, catalog_id);
        let level = self.player_class_level(player_id, level_class).await;
        if !meets_required_level(required, level) {
            tracing::warn!(
                player = player_id,
                item = catalog_id,
                required,
                level_class,
                level,
                "EquipCommand: below the item's required level"
            );
            return;
        }
        // Gear whose "Requires" line doesn't hold the class or job stays in
        // the bag too; "Favors" and "Suits" lines never stop it (#886).
        let wearer = gear_wearer(class_id, equip_slot, catalog_id);
        let compatibility = self.db.item_compatibility(catalog_id).await.unwrap_or(0);
        if !crate::actor::gear_rule::is_known(compatibility) {
            warn_unknown_compatibility(compatibility, catalog_id);
        }
        if !crate::actor::gear_rule::class_can_wear(compatibility, wearer) {
            tracing::warn!(
                player = player_id,
                item = catalog_id,
                compatibility,
                wearer,
                "EquipCommand: the item's class line doesn't hold this class"
            );
            return;
        }
        let mut redraw: Vec<u16> = vec![equip_slot];
        let mut switched = false;
        // A main hand of another class switches to that class; a class with
        // no outfit of its own yet keeps the one being worn. With a job on,
        // `class_id` is the job: a weapon of the job's own class is a swap,
        // not a class change, which would take the job away (#866).
        // Slots the class being left had filled: those the new class leaves
        // empty must be cleared on the client too (#890).
        let mut old_slots: Vec<u16> = Vec::new();
        if equip_slot == SLOT_MAINHAND
            && let Some(new_class) = weapon_class(catalog_id)
            && is_class_change(class_id, new_class)
        {
            old_slots = crate::runtime::quest_apply::load_initial_equipment_pairs(
                &self.db, player_id, class_id,
            )
            .await
            .into_iter()
            .map(|(slot, _)| slot)
            .collect();
            let new_level = self.player_class_level(player_id, new_class).await;
            if let Err(e) = self
                .db
                .copy_class_equipment(player_id, class_id, new_class, new_level)
                .await
            {
                tracing::warn!(player = player_id, err = %e, "EquipCommand: copying gear to new class failed");
            }
            self.apply_prepare_class_change(player_id, new_class).await;
            self.apply_do_class_change(player_id, new_class).await;
            class_id = new_class;
            redraw = DRAWN_SLOTS.to_vec();
            switched = true;
        }
        if equip_slot == SLOT_UNDERSHIRT {
            redraw.push(SLOT_BODY);
        } else if equip_slot == SLOT_UNDERGARMENT {
            redraw.push(SLOT_LEGS);
        }
        // Gear that covers more than its own slot (a cowl's hood, the
        // Reindeer Suit) can't share: what is worn over this slot comes off,
        // and so does what is in the slots the new piece covers.
        if !switched {
            self.remove_covering_gear(player_id, class_id, equip_slot)
                .await;
            for &locked in point.map(gear_locked_slots).unwrap_or(&[]) {
                self.remove_gear(player_id, locked).await;
            }
        }
        let replaced = match self.db.equipped_item(player_id, class_id, equip_slot).await {
            Ok(Some((old, _, _))) => Some(old),
            _ => None,
        };
        self.store_gear(player_id, equip_slot, Some(server_item_id))
            .await;
        let quality = match self.db.equipped_item(player_id, class_id, equip_slot).await {
            Ok(Some((_, _, q))) => q.max(1),
            _ => 1,
        };
        self.gear_message(player_id, MSG_EQUIPPED, equip_slot, catalog_id, quality)
            .await;
        if switched {
            self.send_class_state(player_id).await;
        }
        let changed: Vec<u64> = std::iter::once(server_item_id).chain(replaced).collect();
        let cleared = if switched {
            let new_slots: Vec<u16> = crate::runtime::quest_apply::load_initial_equipment_pairs(
                &self.db, player_id, class_id,
            )
            .await
            .into_iter()
            .map(|(slot, _)| slot)
            .collect();
            slots_left_empty(&old_slots, &new_slots)
        } else {
            Vec::new()
        };
        self.send_gear_update(player_id, class_id, &changed, &cleared)
            .await;
        self.redraw_gear(player_id, class_id, &redraw).await;
    }

    /// After a class switch: HP, the class and its level for the HUD's
    /// class line and the nameplate (`stateAtQuicklyForAll`, the packet the
    /// stat recalc sends only when the pools moved).
    async fn send_class_state(&self, player_id: u32) {
        let Some(handle) = self.registry.get(player_id).await else {
            return;
        };
        let (hp, hp_max, class, level) = {
            let c = handle.character.read().await;
            (
                c.chara.hp.max(0) as u16,
                c.chara.max_hp.max(0) as u16,
                c.chara.class.max(0) as u8,
                c.chara.level.max(1) as u16,
            )
        };
        for sub in
            tx::actor::build_player_state_at_quickly_for_all(player_id, hp, hp_max, class, level)
        {
            let bytes = sub.to_bytes();
            crate::runtime::dispatcher::send_to_self_if_player(
                &self.registry,
                &self.world,
                player_id,
                bytes.clone(),
            )
            .await;
            crate::runtime::dispatcher::broadcast_to_neighbours(
                &self.world,
                &self.registry,
                player_id,
                bytes,
            )
            .await;
        }
    }

    /// Take off a worn body or legs piece that covers `equip_slot` (a cowl
    /// before a hat goes on, flanchards before boots).
    async fn remove_covering_gear(&self, player_id: u32, class_id: u8, equip_slot: u16) {
        for worn_slot in [SLOT_BODY, SLOT_LEGS] {
            if worn_slot == equip_slot {
                continue;
            }
            let Ok(Some((_, worn, _))) =
                self.db.equipped_item(player_id, class_id, worn_slot).await
            else {
                continue;
            };
            if let Ok(Some(point)) = self.db.item_equip_point(worn).await
                && gear_locked_slots(point).contains(&equip_slot)
            {
                self.remove_gear(player_id, worn_slot).await;
            }
        }
    }

    pub(super) async fn remove_gear(&self, player_id: u32, equip_slot: u16) {
        let class_id = self.current_class(player_id).await;
        let Ok(Some((server_item_id, catalog_id, quality))) =
            self.db.equipped_item(player_id, class_id, equip_slot).await
        else {
            return;
        };
        let quality = quality.max(1);
        if matches!(
            equip_slot,
            SLOT_MAINHAND | SLOT_UNDERSHIRT | SLOT_UNDERGARMENT
        ) {
            self.gear_message(
                player_id,
                MSG_CANNOT_REMOVE,
                equip_slot,
                catalog_id,
                quality,
            )
            .await;
            return;
        }
        self.store_gear(player_id, equip_slot, None).await;
        self.gear_message(player_id, MSG_REMOVED, equip_slot, catalog_id, quality)
            .await;
        self.send_gear_update(player_id, class_id, &[server_item_id], &[equip_slot])
            .await;
        self.redraw_gear(player_id, class_id, &[equip_slot]).await;
    }

    /// Equip or clear through the inventory dispatcher: the DB row plus the
    /// stat recalculation.
    async fn store_gear(&self, player_id: u32, equip_slot: u16, server_item_id: Option<u64>) {
        let event = match server_item_id {
            Some(unique_item_id) => crate::inventory::InventoryEvent::DbEquip {
                owner_actor_id: player_id,
                equip_slot,
                unique_item_id,
            },
            None => crate::inventory::InventoryEvent::DbUnequip {
                owner_actor_id: player_id,
                equip_slot,
            },
        };
        match self.lua.as_ref() {
            Some(lua) => {
                crate::runtime::dispatcher::dispatch_inventory_event(
                    &event,
                    &self.registry,
                    &self.world,
                    &self.db,
                    lua.catalogs(),
                )
                .await
            }
            None => tracing::warn!(
                player = player_id,
                "EquipCommand: no Lua engine for the stat recalc"
            ),
        }
    }

    async fn gear_message(
        &self,
        player_id: u32,
        text_id: u32,
        equip_slot: u16,
        catalog_id: u32,
        quality: u8,
    ) {
        let params = [
            equip_slot as i64 + 1,
            catalog_id as i64,
            quality as i64,
            0,
            0,
            1,
        ];
        crate::runtime::quest_apply::apply_send_game_message(
            player_id,
            WORLD_MASTER,
            text_id,
            LOG_SYSTEM,
            &params,
            &self.registry,
            &self.world,
        )
        .await;
    }

    async fn send_to_player(&self, player_id: u32, subs: Vec<common::subpacket::SubPacket>) {
        let Some(handle) = self.registry.get(player_id).await else {
            return;
        };
        let Some(client) = self.world.client(handle.session_id).await else {
            return;
        };
        for mut sub in subs {
            sub.set_target_id(handle.session_id);
            client.send_bytes(sub.to_bytes()).await;
        }
    }

    /// Tell the client what changed, the way Meteor's `ReferencedItemPackage`
    /// `Set` / `Clear` do: the changed bag items again (their equipped
    /// marks), the whole equipment package re-linked, and a cleared gear
    /// slot unlinked. A lone link packet mid-session doesn't refresh the
    /// Gear window.
    async fn send_gear_update(
        &self,
        player_id: u32,
        class_id: u8,
        changed_items: &[u64],
        cleared_slots: &[u16],
    ) {
        let bag = self
            .db
            .get_item_package(player_id, NORMAL_CODE as u32)
            .await
            .unwrap_or_default();
        let links = crate::runtime::quest_apply::load_initial_equipment_pairs(
            &self.db, player_id, class_id,
        )
        .await;
        let mut subs = vec![
            tx::actor_inventory::build_inventory_begin_change(player_id, false),
            tx::actor_inventory::build_inventory_set_begin(player_id, NORMAL_CAPACITY, NORMAL_CODE),
        ];
        subs.extend(
            bag.iter()
                .filter(|item| changed_items.contains(&item.unique_id))
                .map(|item| tx::actor_inventory::build_inventory_list_x01(player_id, item)),
        );
        subs.push(tx::actor_inventory::build_inventory_set_end(player_id));
        subs.push(tx::actor_inventory::build_inventory_set_begin(
            player_id,
            EQUIPMENT_CAPACITY,
            EQUIPMENT_CODE,
        ));
        subs.extend(tx::actor_inventory::build_set_initial_equipment(
            player_id, &links,
        ));
        subs.push(tx::actor_inventory::build_inventory_set_end(player_id));
        if !cleared_slots.is_empty() {
            subs.push(tx::actor_inventory::build_inventory_set_begin(
                player_id,
                EQUIPMENT_CAPACITY,
                EQUIPMENT_CODE,
            ));
            for &slot in cleared_slots {
                subs.push(tx::actor_inventory::build_inventory_remove_x01(
                    player_id, slot,
                ));
            }
            subs.push(tx::actor_inventory::build_inventory_set_end(player_id));
        }
        subs.push(tx::actor_inventory::build_inventory_end_change(player_id));
        self.send_to_player(player_id, subs).await;
    }

    /// The graphic a gear slot shows now: its item, or what shows through
    /// when it's empty (the undershirt under no body, bare hands and feet,
    /// the second model of a main hand drawn as two).
    async fn gear_graphic(&self, player_id: u32, class_id: u8, equip_slot: u16) -> u32 {
        let item_graphic = |slot: u16| async move {
            match self.db.equipped_item(player_id, class_id, slot).await {
                Ok(Some((_, catalog_id, _))) => self
                    .db
                    .item_graphics(catalog_id)
                    .await
                    .ok()
                    .flatten()
                    .map(pack_graphic),
                _ => None,
            }
        };
        if let Some(g) = item_graphic(equip_slot).await {
            return g;
        }
        match equip_slot {
            SLOT_BODY => item_graphic(SLOT_UNDERSHIRT).await.unwrap_or(0),
            SLOT_LEGS => item_graphic(SLOT_UNDERGARMENT).await.unwrap_or(0),
            SLOT_HANDS | SLOT_FEET => BARE_GRAPHIC,
            // Fist weapons and bows are one item drawn as two models (#777).
            SLOT_OFFHAND => item_graphic(SLOT_MAINHAND)
                .await
                .and_then(common::weapon_model::second_weapon_model)
                .unwrap_or(0),
            _ => 0,
        }
    }

    /// Redraw gear slots: appearance ids, `characters_appearance`, and the
    /// 0x00D6 appearance broadcast.
    async fn redraw_gear(&self, player_id: u32, class_id: u8, equip_slots: &[u16]) {
        let mut changes: Vec<(usize, Option<&'static str>, u32)> = Vec::new();
        for equip_slot in slots_to_redraw(equip_slots) {
            let targets = match equip_slot {
                SLOT_UNDERSHIRT => graphic_slots(SLOT_BODY),
                SLOT_UNDERGARMENT => graphic_slots(SLOT_LEGS),
                s => graphic_slots(s),
            };
            if targets.is_empty() {
                continue;
            }
            let drawn = match equip_slot {
                SLOT_UNDERSHIRT => SLOT_BODY,
                SLOT_UNDERGARMENT => SLOT_LEGS,
                s => s,
            };
            let graphic = self.gear_graphic(player_id, class_id, drawn).await;
            for &(index, column) in targets {
                changes.push((index, column, graphic));
            }
        }
        if changes.is_empty() {
            return;
        }
        if let Some(handle) = self.registry.get(player_id).await {
            let mut c = handle.character.write().await;
            for &(index, _, graphic) in &changes {
                c.chara.appearance_ids[index] = graphic;
            }
        }
        for &(_, column, graphic) in &changes {
            if let Some(column) = column
                && let Err(e) = self
                    .db
                    .save_appearance_slot(player_id, column, graphic)
                    .await
            {
                tracing::warn!(player = player_id, column, err = %e, "EquipCommand: saving appearance failed");
            }
        }
        self.apply_send_appearance(player_id).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_class_switch_clears_the_slots_the_new_set_leaves_empty() {
        // Gladiator outfit (main, off, head, body, legs, hands, feet) to the
        // Carpenter's saw, gown and belt.
        let gla = [0, 1, 8, 10, 12, 13, 14];
        let crp = [0, 10, 15];
        assert_eq!(slots_left_empty(&gla, &crp), vec![1, 8, 12, 13, 14]);
        assert!(slots_left_empty(&crp, &[0, 10, 15]).is_empty());
        assert!(slots_left_empty(&[], &crp).is_empty());
    }

    #[test]
    fn a_weapon_of_the_jobs_class_keeps_the_job() {
        assert!(!is_class_change(17, 4)); // Warrior, an axe: a swap (#866)
        assert!(!is_class_change(4, 4)); // Marauder, an axe
        assert!(is_class_change(17, 3)); // Warrior, a sword: Gladiator
        assert!(is_class_change(4, 23)); // Marauder, a cane: Conjurer
        assert!(!is_class_change(27, 23)); // White Mage, a cane
    }

    #[test]
    fn required_levels_lock_gear_below_them() {
        assert!(!meets_required_level(Some(49), 45)); // Fighter's Burgeonet at 45
        assert!(meets_required_level(Some(49), 49));
        assert!(meets_required_level(Some(45), 50));
        assert!(meets_required_level(None, 1)); // optimal level only
    }

    #[test]
    fn a_jobs_gear_counts_its_class_level() {
        assert_eq!(gear_level_class(17, SLOT_HEAD, 8013503), 4); // Warrior: Marauder
        assert_eq!(gear_level_class(4, SLOT_HEAD, 8013503), 4);
        assert_eq!(gear_level_class(17, SLOT_MAINHAND, 4040305), 4); // an axe: a swap
        assert_eq!(gear_level_class(17, SLOT_MAINHAND, 4030010), 3); // a sword: Gladiator
        assert_eq!(gear_level_class(27, SLOT_MAINHAND, 5030101), 23); // White Mage, a cane
    }

    #[test]
    fn weapons_pick_their_class() {
        assert_eq!(weapon_class(4030010), Some(3)); // Weathered Gladius
        assert_eq!(weapon_class(4020001), Some(2));
        assert_eq!(weapon_class(5030101), Some(23));
        assert_eq!(weapon_class(7030001), Some(41));
        assert_eq!(weapon_class(8031120), None); // a tabard
        assert_eq!(weapon_class(4100001), None); // a shield
    }

    #[test]
    fn graphics_pack_like_meteor() {
        // weapons keep the variant as is
        assert_eq!(pack_graphic((1, 2, 3, 4)), 1 << 20 | 2 << 10 | 3);
        // gear folds the color into the variant
        assert_eq!(pack_graphic((0, 2, 3, 4)), 2 << 10 | (3 << 5 | 4));
    }

    #[test]
    fn a_new_main_hand_redraws_the_off_hand_too() {
        assert_eq!(
            slots_to_redraw(&[SLOT_MAINHAND]),
            [SLOT_MAINHAND, SLOT_OFFHAND]
        );
        assert_eq!(slots_to_redraw(&[SLOT_HEAD]), [SLOT_HEAD]);
        assert_eq!(slots_to_redraw(&DRAWN_SLOTS), DRAWN_SLOTS);
    }

    /// Every fist weapon in the item table is drawn as a right and a left
    /// model, every bow with a quiver, and no other weapon with a second
    /// model (#777).
    #[tokio::test]
    async fn every_fist_weapon_and_bow_has_its_second_model() {
        use common::weapon_model::second_weapon_model;
        let db = open_db().await;
        let (mut fists, mut bows) = (0, 0);
        for r in db.load_gear_rows().await.expect("gear rows").iter() {
            let Some(graphic) = db.item_graphics(r.catalog_id).await.expect("graphics") else {
                continue;
            };
            let main = pack_graphic(graphic);
            let second = second_weapon_model(main);
            match weapon_class(r.catalog_id) {
                Some(2) => {
                    fists += 1;
                    assert_eq!(second, Some(main + (1 << 20)), "fists {}", r.catalog_id);
                }
                Some(7) => {
                    bows += 1;
                    assert_eq!(second.map(|s| s >> 20), Some(226), "bow {}", r.catalog_id);
                }
                _ => assert_eq!(second, None, "{}", r.catalog_id),
            }
        }
        assert!(fists > 50 && bows > 50, "fists {fists} bows {bows}");
    }

    /// Every class and job (`player.lua` `initClassItems`), with its
    /// starter main hand first.
    const KITS: &[(u8, &[u32])] = &[
        (2, &[4020001, 8030701, 8050728, 8080601, 8090307]),
        (3, &[4030010, 8031120, 8050245, 8080601, 8090307]),
        (4, &[4040001, 8011001, 8050621, 8070346, 8090307]),
        (7, &[4070001, 8030601, 8050622, 8080601, 8090307]),
        (8, &[4080201, 8030801, 8051015, 8080501, 8090307]),
        (22, &[5020001, 8030245, 8050346, 8080346, 8090208]),
        (23, &[5030101, 8030445, 8050031, 8080246, 8090208]),
        (29, &[6010001, 8050621, 8070511, 8080709, 8090007]),
        (30, &[6020001, 8050031, 8070019, 8080016, 8090007]),
        (31, &[6030001, 8031215, 8050030, 8080017, 8090007]),
        (32, &[6040001, 8030032, 8050150, 8080501, 8090007]),
        (33, &[6050003, 8010545, 8030446, 8080816, 8090007]),
        (34, &[6060006, 8030547, 8050347, 8080347, 8090007]),
        (35, &[6070001, 8010838, 8030546, 8050031, 8090007]),
        (36, &[6080001, 8010646, 8031415, 8080602, 8090007]),
        (39, &[7010005, 8050032, 8070401, 8080426, 8090907]),
        (40, &[7020002, 8012009, 8031020, 8050450, 8090907]),
        (41, &[7030002, 8012010, 8050622, 8080425, 8090907]),
    ];
    const JOBS: &[u8] = &[15, 16, 17, 18, 19, 26, 27];

    async fn open_db() -> crate::database::Database {
        crate::database::Database::open(common::test_db::fresh_blocking())
            .await
            .expect("open db")
    }

    /// Picking up any class's starter weapon switches to that class from
    /// every class and job, and is judged as the new class, for its
    /// required level and its class line alike (#886).
    #[tokio::test]
    async fn every_starter_weapon_goes_on_from_every_class_and_job() {
        use crate::actor::gear_rule::class_can_wear;
        let db = open_db().await;
        let froms: Vec<u8> = KITS
            .iter()
            .map(|k| k.0)
            .chain(JOBS.iter().copied())
            .collect();
        for &(to, kit) in KITS {
            let weapon = kit[0];
            let compat = db.item_compatibility(weapon).await.expect("compat");
            for &from in &froms {
                let wearer = gear_wearer(from, SLOT_MAINHAND, weapon);
                let level_class = gear_level_class(from, SLOT_MAINHAND, weapon);
                let own = crate::runtime::class_level::class_of_job(from).unwrap_or(from);
                assert_eq!(level_class, to, "{weapon} from {from}: level class");
                if own != to {
                    assert_eq!(wearer, to, "{weapon} from {from}: wearer");
                }
                assert!(
                    class_can_wear(compat, wearer),
                    "{weapon} ({compat}) from {from}"
                );
            }
        }
    }

    /// Every class and job keeps its whole starter kit and every race's
    /// undergarments under the class rule (#886).
    #[tokio::test]
    async fn starter_kits_and_undergarments_pass_the_class_rule() {
        use crate::actor::gear_rule::class_can_wear;
        let db = open_db().await;
        let under: Vec<u32> = (1..=16)
            .flat_map(|i| [8_040_000 + i, 8_060_000 + i])
            .collect();
        for &(class, kit) in KITS {
            let job = crate::actor::job::job_of_class(class).map(|(j, _)| j);
            for &item in kit.iter().chain(under.iter()) {
                let compat = db.item_compatibility(item).await.expect("compat");
                assert!(
                    class_can_wear(compat, class),
                    "{item} ({compat}) on class {class}"
                );
                if let Some(job) = job {
                    assert!(
                        class_can_wear(compat, job),
                        "{item} ({compat}) on job {job}"
                    );
                }
            }
        }
    }

    /// Off hands are judged by the class or job being played: every shield
    /// goes on a Gladiator and a Paladin, every secondary tool on its own
    /// craft or gathering class, and every off-hand piece on each class its
    /// line lists (#886).
    #[tokio::test]
    async fn shields_and_secondary_tools_go_on_their_classes() {
        use crate::actor::gear_rule::{class_can_wear, is_known, required_classes};
        let db = open_db().await;
        let rows = db.load_gear_rows().await.expect("gear rows");
        let (mut shields, mut tools) = (0, 0);
        for r in rows.iter() {
            assert!(
                is_known(r.compatibility),
                "{} ({})",
                r.catalog_id,
                r.compatibility
            );
            let shield = r.main_skill == 10;
            let tool = r.equip_point == 40;
            if !shield && !tool {
                continue;
            }
            if shield {
                shields += 1;
                // Swords' shields go on a Gladiator and a Paladin; the
                // others (magic off hands, the Holy Shield) go on the
                // classes their line lists, checked below.
                let for_gla = matches!(r.compatibility, 2105 | 2106 | 2117 | 2118);
                for c in [3, 16].into_iter().filter(|_| for_gla) {
                    let w = gear_wearer(c, SLOT_OFFHAND, r.catalog_id);
                    assert!(
                        class_can_wear(r.compatibility, w),
                        "shield {} on {c}",
                        r.catalog_id
                    );
                }
            } else {
                tools += 1;
                let w = gear_wearer(r.main_skill, SLOT_OFFHAND, r.catalog_id);
                assert!(
                    class_can_wear(r.compatibility, w),
                    "tool {} ({}) on {}",
                    r.catalog_id,
                    r.compatibility,
                    r.main_skill
                );
            }
            for &c in required_classes(r.compatibility).unwrap_or(&[]) {
                let w = gear_wearer(c, SLOT_OFFHAND, r.catalog_id);
                assert!(
                    class_can_wear(r.compatibility, w),
                    "{} on listed {c}",
                    r.catalog_id
                );
            }
        }
        assert!(
            shields > 50 && tools > 50,
            "shields {shields} tools {tools}"
        );
    }

    /// `!gearset` (which equips through `equip_gear`, main hand first) still
    /// dresses every class and job at levels 1, 25 and 50: each piece it
    /// picks passes the class rule for whoever wears it (#886).
    #[tokio::test]
    async fn gearset_dresses_every_class_and_job() {
        use crate::actor::gear_rule::class_can_wear;
        use crate::processor::gm_toolkit::pick_gearset;
        let db = open_db().await;
        let rows = db.load_gear_rows().await.expect("gear rows");
        for &(class, _) in KITS {
            let job = crate::actor::job::job_of_class(class).map(|(j, _)| j);
            let start = if class == 2 { 3 } else { 2 };
            for level in [1, 25, 50] {
                let set = pick_gearset(&rows, class, level);
                assert!(!set.is_empty(), "class {class} at {level}: no set");
                for (slot, r) in &set {
                    let current = if *slot == SLOT_MAINHAND { start } else { class };
                    let w = gear_wearer(current, *slot, r.catalog_id);
                    assert!(
                        class_can_wear(r.compatibility, w),
                        "class {class} at {level}: {} ({}) {}",
                        r.catalog_id,
                        r.compatibility,
                        r.name
                    );
                    if let Some(job) = job {
                        assert!(
                            class_can_wear(r.compatibility, job),
                            "job {job} at {level}: {} ({})",
                            r.catalog_id,
                            r.compatibility
                        );
                    }
                }
            }
        }
    }
}
