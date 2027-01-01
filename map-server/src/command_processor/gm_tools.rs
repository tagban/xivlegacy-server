// XIVLegacy Server — FINAL FANTASY XIV v1.23b server (lobby/world/map)
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GM tools brought over from the FFXI server's command set (LandSandBoat,
//! as moghouse.cc runs it) where 1.23b has the same idea: moving players,
//! the gaol, the GM tag, items and gil, quests, music and weather. Character
//! names in 1.23b are always two words, which is how a name is told apart
//! from the arguments after it.

use super::{Args, CommandProcessor};
use crate::inventory::{PKG_KEYITEMS, PKG_NORMAL};
use crate::lua::LuaCommandKind as LC;

/// Where each character stood before their last command teleport (`return`):
/// character id → (zone, x, y, z).
type Spots = std::sync::Mutex<std::collections::HashMap<u32, (u32, f32, f32, f32)>>;

fn last_spots() -> &'static Spots {
    static SPOTS: std::sync::OnceLock<Spots> = std::sync::OnceLock::new();
    SPOTS.get_or_init(Default::default)
}

pub(super) fn remember_spot(chara_id: u32, zone: u32, x: f32, y: f32, z: f32) {
    if let Ok(mut m) = last_spots().lock() {
        m.insert(chara_id, (zone, x, y, z));
    }
}

/// The home city of a starting town (characters.initialTown) and its zone.
fn home_city(town: u32) -> u32 {
    match town {
        2 => 155,
        3 => 175,
        _ => 133,
    }
}

impl CommandProcessor {
    /// The private area (name, type) an actor is in: a player's from their
    /// session, an NPC's from the area it was spawned into. `None` in the
    /// public zone. A warp to an actor's spot needs it as well as the zone:
    /// an area's actors carry the area's zone id, so without the area a
    /// `goto` to an NPC there sent the player to the public zone at the
    /// area's coordinates, and the client hung on Now Loading.
    pub(super) async fn area_of(&self, actor_id: u32) -> Option<(String, u32)> {
        let h = self.registry.get(actor_id).await?;
        if h.session_id == 0 {
            return h.private_area.as_ref().map(|a| (a.0.clone(), a.1));
        }
        let s = self.world.session(h.session_id).await?;
        s.current_private_area_name
            .filter(|n| !n.is_empty())
            .map(|n| (n, s.current_private_area_level))
    }

    /// (zone, x, y, z, rotation) of an online character.
    pub(super) async fn spot_of(&self, chara_id: u32) -> Option<(u32, f32, f32, f32, f32)> {
        let handle = self.registry.get(chara_id).await?;
        let c = handle.character.read().await;
        Some((
            c.base.zone_id,
            c.base.position_x,
            c.base.position_y,
            c.base.position_z,
            c.base.rotation,
        ))
    }

    /// The invoker's character id (chat commands only).
    pub(super) async fn invoker_id(&self, args: &Args<'_>) -> Result<u32, String> {
        let me = args
            .invoker
            .ok_or("this command needs a character: use it in game")?;
        self.lookup_character_id(me)
            .await
            .ok_or_else(|| format!("unknown character: {me}"))
    }

    pub(super) async fn run_lua(&self, cmds: Vec<LC>) {
        crate::runtime::quest_apply::apply_runtime_lua_commands(
            cmds,
            &self.registry,
            &self.db,
            &self.world,
            Some(&self.lua),
        )
        .await;
    }

    pub(super) async fn online_id(&self, name: &str) -> Result<u32, String> {
        let id = self
            .lookup_character_id(name)
            .await
            .ok_or_else(|| format!("unknown character: {name}"))?;
        if self.registry.get(id).await.is_none() {
            return Err(format!("{name} is not online"));
        }
        Ok(id)
    }

    /// A system message in one player's chat log.
    pub(super) async fn tell_player(&self, actor_id: u32, message: String) {
        use crate::social::{ChatKind, SocialEvent, SocialOutbox, dispatch_social_event};
        let mut ob = SocialOutbox::new();
        ob.push(SocialEvent::ChatSystemToPlayer {
            target_actor_id: actor_id,
            kind: ChatKind::System,
            message,
        });
        for e in ob.drain() {
            dispatch_social_event(&e, &self.registry, &self.world, &self.db).await;
        }
    }

    // --- moving players ------------------------------------------------------------------------

    /// The invoker's current target, or an error line.
    pub(super) async fn my_target(&self, me: u32) -> Result<u32, String> {
        let handle = self
            .registry
            .get(me)
            .await
            .ok_or("you are not in the world")?;
        let target = handle.character.read().await.chara.current_target;
        if target == 0 || target == crate::actor::INVALID_ACTORID || target == me {
            return Err("nothing targeted".into());
        }
        Ok(target)
    }

    /// An NPC or monster in `me`'s zone by name (case-insensitive: the start
    /// of its display name, or part of its spawn name or class path, such as
    /// "dodo"), actor class id or actor id: the nearest living match.
    async fn find_npc(&self, me: u32, what: &str) -> Option<u32> {
        let (zone, mx, mz) = {
            let h = self.registry.get(me).await?;
            let c = h.character.read().await;
            (c.base.zone_id, c.base.position_x, c.base.position_z)
        };
        let number = what
            .strip_prefix("0x")
            .and_then(|h| u32::from_str_radix(h, 16).ok())
            .or_else(|| what.parse::<u32>().ok());
        let want = what.to_lowercase();
        // A quest's private-area copy of an NPC often stands on the public
        // one's exact spot; prefer the copy in the caller's own area, or a
        // `goto` from the public zone lands in the private area instead.
        let my_area = self.area_of(me).await.map(|a| a.0);
        let mut best: Option<(bool, f32, u32)> = None;
        for h in self.registry.actors_in_zone(zone).await {
            if h.session_id != 0 || h.actor_id == me {
                continue;
            }
            let c = h.character.read().await;
            let hit = match number {
                Some(n) => n == h.actor_id || n == c.chara.actor_class_id,
                // monster names are client text, so the class path
                // (".../Monster/Dodo/...") and spawn name stand in for them
                None => {
                    c.base.display_name().to_lowercase().starts_with(&want)
                        || c.base.unique_id.to_lowercase().contains(&want)
                        || c.base.class_path.to_lowercase().contains(&want)
                }
            };
            // a felled monster waiting to respawn is no use to bring or go to
            if !hit || c.is_dead() {
                continue;
            }
            let d = (c.base.position_x - mx).powi(2) + (c.base.position_z - mz).powi(2);
            let elsewhere = h.private_area.as_ref().map(|a| &a.0) != my_area.as_ref();
            if best.is_none_or(|(be, bd, _)| (elsewhere, d) < (be, bd)) {
                best = Some((elsewhere, d, h.actor_id));
            }
        }
        best.map(|(_, _, id)| id)
    }

    /// "name (actor 0x…)" for replies; a monster's class (its name is
    /// client text).
    pub(super) async fn actor_label(&self, actor_id: u32) -> String {
        let Some(h) = self.registry.get(actor_id).await else {
            return format!("actor 0x{actor_id:08X}");
        };
        let c = h.character.read().await;
        let name = match c.base.display_name() {
            "" => c.base.class_name.as_str(),
            n => n,
        };
        format!("{name} (actor 0x{actor_id:08X})")
    }

    /// `leve <id> [stars 1-5]`: take battle leve `id` if you don't hold it
    /// and start it where you stand, as the camp aetheryte's menu does;
    /// `leve abandon` gives up the running one.
    pub(super) async fn handle_leve(&self, args: &Args<'_>) -> String {
        let usage = "usage: leve <guildleve id> [stars 1-5] | leve abandon | leve status | leve go | leve poke | leve open | leve camp <id>";
        let me = match self.invoker_id(args).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        match args.rest().first().copied() {
            Some("abandon") => {
                self.run_lua(vec![LC::AbandonBattleleve { player_id: me }])
                    .await;
                return "leve abandoned".into();
            }
            Some("status") => return self.leve_status(me),
            Some("go") => return self.leve_go(me, args).await,
            Some("camp") => return self.leve_camp(args).await,
            Some("open") => return self.leve_open(me).await,
            Some("poke") => {
                let n = crate::leve::battle::poke_all(
                    me,
                    &self.registry,
                    &self.world,
                    &self.db,
                    Some(&self.lua),
                )
                .await;
                return format!("leve poke: {n} hiding beast(s) poked");
            }
            _ => {}
        }
        let Ok(guildleve_id) = args.parse_u32(0) else {
            return usage.into();
        };
        let difficulty = args.parse_u8(1).unwrap_or(1).clamp(1, 5);
        let held = match self.registry.get(me).await {
            Some(h) => h
                .character
                .read()
                .await
                .chara
                .guildleves_regional
                .iter()
                .any(|e| u32::from(e.guildleve_id) == guildleve_id),
            None => return "you are not online".into(),
        };
        let mut cmds = Vec::new();
        if !held {
            cmds.push(LC::AddGuildleve {
                player_id: me,
                guildleve_id,
                spend: false,
            });
        }
        cmds.push(LC::StartBattleleve {
            player_id: me,
            guildleve_id,
            difficulty,
        });
        self.run_lua(cmds).await;
        format!("leve {guildleve_id} at {difficulty} star(s)")
    }

    /// `leve status`: the running leve's counts and live monsters, one
    /// line (the leve sweep reads it).
    fn leve_status(&self, me: u32) -> String {
        match crate::leve::battle::sweep_view(me) {
            None => "leve status: none".into(),
            Some(v) => format!(
                "leve status: {} running now={:?} aim={:?} targets={} others={} disguises={} holding={} rescuee={} marker={},{:.2},{:.2},{:.2} crates={} guide={}",
                v.guildleve_id,
                v.now,
                v.aim,
                v.targets.len(),
                v.others.len(),
                v.disguises.len(),
                v.holding,
                v.rescuee.is_some(),
                v.zone_id,
                v.marker.0,
                v.marker.1,
                v.marker.2,
                v.crates.len(),
                v.guide.is_some(),
            ),
        }
    }

    /// `leve go`: to the nearest live target of your running leve, else a
    /// beast hiding one, else the leve's spot (a Survive hold, a rescue).
    async fn leve_go(&self, me: u32, args: &Args<'_>) -> String {
        let Some(v) = crate::leve::battle::sweep_view(me) else {
            return "leve go: no running leve".into();
        };
        let Some((zone, mx, _, mz, _)) = self.spot_of(me).await else {
            return "you are not online".into();
        };
        let mut best: Option<(f32, (f32, f32, f32), &str)> = None;
        for (list, what) in [(&v.targets, "target"), (&v.disguises, "hiding beast")] {
            for &a in list {
                let Some(h) = self.registry.get(a).await else {
                    continue;
                };
                let c = h.character.read().await;
                if c.chara.hp <= 0 {
                    continue;
                }
                let p = (c.base.position_x, c.base.position_y, c.base.position_z);
                let d = (p.0 - mx).powi(2) + (p.2 - mz).powi(2);
                if best.is_none_or(|b| d < b.0) {
                    best = Some((d, p, what));
                }
            }
            if best.is_some() {
                break;
            }
        }
        // an errand: the nearest crate, else a little behind the beast to
        // follow (out of its sight)
        if best.is_none() {
            for &a in &v.crates {
                if let Some(h) = self.registry.get(a).await {
                    let c = h.character.read().await;
                    let p = (c.base.position_x, c.base.position_y, c.base.position_z);
                    let d = (p.0 - mx).powi(2) + (p.2 - mz).powi(2);
                    if best.is_none_or(|b| d < b.0) {
                        best = Some((d, p, "crate"));
                    }
                }
            }
        }
        if best.is_none()
            && let Some(g) = v.guide
            && let Some(h) = self.registry.get(g).await
        {
            let c = h.character.read().await;
            let p = (c.base.position_x, c.base.position_y, c.base.position_z);
            // 10 yalms behind it (away from the spot it heads for, the
            // marker): between the spotting and the following range, and
            // out of its way
            let (mut dx, mut dz) = (p.0 - v.marker.0, p.2 - v.marker.2);
            if dx * dx + dz * dz < 1.0 {
                (dx, dz) = (mx - p.0, mz - p.2);
            }
            let len = (dx * dx + dz * dz).sqrt().max(0.01);
            let back = (p.0 + dx / len * 10.0, p.1, p.2 + dz / len * 10.0);
            best = Some((0.0, back, "beast to follow"));
        }
        let (pos, what) = match best {
            Some((_, p, w)) => (p, w),
            None => (v.marker, "leve spot"),
        };
        if v.zone_id != zone {
            return format!(
                "leve go: the leve is in zone {}, you are in {zone}",
                v.zone_id
            );
        }
        let name = args.invoker.unwrap_or_default().to_string();
        // a couple of yalms off, so you don't stand inside it
        self.teleport(&name, Some(zone), None, 0, (pos.0 + 2.0, pos.1, pos.2))
            .await;
        format!(
            "leve go: to {what} at ({:.0}, {:.0}, {:.0})",
            pos.0, pos.1, pos.2
        )
    }

    /// `leve open`: open the errand crate you stand by (within 5 yalms), as
    /// talking to it does.
    async fn leve_open(&self, me: u32) -> String {
        let Some(v) = crate::leve::battle::sweep_view(me) else {
            return "leve open: no running leve".into();
        };
        let Some((_, mx, _, mz, _)) = self.spot_of(me).await else {
            return "you are not online".into();
        };
        for &a in &v.crates {
            let Some(h) = self.registry.get(a).await else {
                continue;
            };
            let p = {
                let c = h.character.read().await;
                (c.base.position_x, c.base.position_z)
            };
            if (p.0 - mx).powi(2) + (p.1 - mz).powi(2) <= 25.0 {
                crate::leve::battle::on_crate(
                    me,
                    a,
                    &self.registry,
                    &self.world,
                    &self.db,
                    crate::runtime::clock::server_now_ms(),
                )
                .await;
                return format!("leve open: crate 0x{a:08X} opened");
            }
        }
        "leve open: no crate within 5 yalms".into()
    }

    /// `leve camp <id>`: to the camp aetheryte leve `id` starts from.
    async fn leve_camp(&self, args: &Args<'_>) -> String {
        let Ok(id) = args.parse_u32(1) else {
            return "usage: leve camp <guildleve id>".into();
        };
        let Some(gd) = crate::leve::battle::gamedata(Some(&self.lua), id) else {
            return format!("leve camp: no leve {id}");
        };
        let Ok(Some((zone, x, y, z))) = self.db.aetheryte_spot(gd.aetheryte).await else {
            return format!("leve camp: no spot for aetheryte {}", gd.aetheryte);
        };
        let name = args.invoker.unwrap_or_default().to_string();
        self.teleport(&name, Some(zone), None, 0, (x + 4.0, y, z + 4.0))
            .await;
        format!(
            "leve camp: {id} at aetheryte {} (zone {zone})",
            gd.aetheryte
        )
    }

    /// `factioncredit <faction> <amount>`: add (or, negative, take away)
    /// credits with faction 1 Broken Blade, 2 Azeyma's Shields, 3 Horn and
    /// Hand (crate::leve::faction).
    pub(super) async fn handle_faction_credit(&self, args: &Args<'_>) -> String {
        let usage = "usage: factioncredit <faction 1-3> <amount>";
        let me = match self.invoker_id(args).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let (Ok(faction), Ok(amount)) = (args.parse_u8(0), args.parse_i32(1)) else {
            return usage.into();
        };
        if !(1..=3).contains(&faction) {
            return usage.into();
        }
        self.run_lua(vec![LC::AddFactionCredits {
            player_id: me,
            faction,
            amount,
        }])
        .await;
        format!("faction {faction} credits {amount:+}")
    }

    /// `goto [name]`: to your target, a player, or an NPC or monster in your
    /// zone (by name, class id or actor id).
    pub(super) async fn handle_goto(&self, args: &Args<'_>) -> String {
        let me = match self.invoker_id(args).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let what = args.tokens.join(" ");
        let tid = if what.is_empty() {
            match self.my_target(me).await {
                Ok(t) => t,
                Err(e) => return format!("{e} (usage: goto [name | npc name | class id])"),
            }
        } else if let Ok(id) = self.online_id(&what).await {
            id
        } else if let Some(id) = self.find_npc(me, &what).await {
            id
        } else {
            return format!("no player online or NPC in your zone called {what}");
        };
        let Some((zone, x, y, z, _)) = self.spot_of(tid).await else {
            return "that actor is gone".into();
        };
        let my_name = args.invoker.unwrap_or_default().to_string();
        let area = self.area_of(tid).await;
        let (pa, pa_type) = area.clone().unzip();
        self.teleport(&my_name, Some(zone), pa, pa_type.unwrap_or(0), (x, y, z))
            .await;
        match area {
            Some((name, _)) => format!(
                "went to {} (zone {zone}, {name})",
                self.actor_label(tid).await
            ),
            None => format!("went to {} (zone {zone})", self.actor_label(tid).await),
        }
    }

    /// `side <front|rear|left|right> [yalms]`: stand on that side of your
    /// target, as its hit-direction rule sees it (for positional tests).
    pub(super) async fn handle_side(&self, args: &Args<'_>) -> String {
        let usage = "usage: side <front|rear|left|right> [yalms]";
        let want: u8 = match args.tokens.first().map(|t| t.to_ascii_lowercase()) {
            Some(t) if t == "front" => 1,
            Some(t) if t == "right" => 2,
            Some(t) if t == "rear" => 4,
            Some(t) if t == "left" => 8,
            _ => return usage.into(),
        };
        let dist = args
            .tokens
            .get(1)
            .and_then(|t| t.parse::<f32>().ok())
            .unwrap_or(2.0);
        let me = match self.invoker_id(args).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let tid = match self.my_target(me).await {
            Ok(t) => t,
            Err(e) => return format!("{e} ({usage})"),
        };
        let Some((zone, x, y, z, rot)) = self.spot_of(tid).await else {
            return "that actor is gone".into();
        };
        let centre = common::Vector3::new(x, y, z);
        let at = |i: usize| {
            let a = i as f32 / 64.0 * std::f32::consts::TAU;
            common::Vector3::new(x + dist * a.cos(), y, z + dist * a.sin())
        };
        let hits: Vec<bool> = (0..64)
            .map(|i| crate::status::hooks::hit_direction(centre, rot, at(i)) == want)
            .collect();
        // The middle of the run of matching angles (the run may wrap).
        let Some(start) = (0..64).find(|&i| !hits[i] && hits[(i + 1) % 64]) else {
            return "no such side".into();
        };
        let len = (1..=64).take_while(|k| hits[(start + k) % 64]).count();
        let p = at((start + 1 + len / 2) % 64);
        let my_name = args.invoker.unwrap_or_default().to_string();
        let area = self.area_of(tid).await;
        let (pa, pa_type) = area.unzip();
        self.teleport(
            &my_name,
            Some(zone),
            pa,
            pa_type.unwrap_or(0),
            (p.x, p.y, p.z),
        )
        .await;
        format!(
            "went to the {} of {} ({:.1} yalms; it is at {:.2},{:.2} facing {:.2}, you at {:.2},{:.2})",
            args.tokens[0],
            self.actor_label(tid).await,
            dist,
            x,
            z,
            rot,
            p.x,
            p.z
        )
    }

    /// `bring [name]`: someone to where you are; with no name, your target;
    /// or an NPC or monster in your zone by name, class id or actor id (it
    /// runs over and stays until a restart; `setpos` saves the spot).
    pub(super) async fn handle_bring(&self, args: &Args<'_>) -> String {
        let me = match self.invoker_id(args).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let Some((zone, x, y, z, rot)) = self.spot_of(me).await else {
            return "you are not in the world".into();
        };
        let what = args.tokens.join(" ");
        let npc = if what.is_empty() {
            match self.my_target(me).await {
                Ok(t) => Some(t),
                Err(e) => return format!("{e} (usage: bring [name | npc name | class id])"),
            }
        } else if self.online_id(&what).await.is_err() {
            match self.find_npc(me, &what).await {
                Some(t) => Some(t),
                None => return format!("no player online or NPC in your zone called {what}"),
            }
        } else {
            None
        };
        if let Some(tid) = npc {
            let Some(h) = self.registry.get(tid).await else {
                return "that actor is gone".into();
            };
            if h.session_id != 0 {
                let name = h.character.read().await.base.display_name().to_string();
                let (pa, pa_type) = self.area_of(me).await.unzip();
                return self
                    .teleport(&name, Some(zone), pa, pa_type.unwrap_or(0), (x, y, z))
                    .await;
            }
            if h.zone_id != zone {
                return "your target is in another zone".into();
            }
            // a monster's AI and respawn go back to its spawn point, so move
            // that too (until a restart; `setpos` saves it)
            {
                let mut c = h.character.write().await;
                if c.chara.bnpc_id != 0 {
                    c.chara.spawn_x = x;
                    c.chara.spawn_y = y;
                    c.chara.spawn_z = z;
                }
            }
            crate::runtime::quest_apply::apply_move_actor_to_position(
                tid,
                x,
                y,
                z,
                rot,
                2,
                &self.registry,
                &self.world,
            )
            .await;
            return format!(
                "brought {} to {x:.2} {y:.2} {z:.2} (!setpos saves it)",
                self.actor_label(tid).await
            );
        }
        let (pa, pa_type) = self.area_of(me).await.unzip();
        let r = self
            .teleport(&what, Some(zone), pa, pa_type.unwrap_or(0), (x, y, z))
            .await;
        if r.starts_with("warped") {
            format!("brought {what} to you")
        } else {
            r
        }
    }

    /// `bringall`: every player online to where you are.
    pub(super) async fn handle_bringall(&self, args: &Args<'_>) -> String {
        let me = match self.invoker_id(args).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let Some((zone, x, y, z, _)) = self.spot_of(me).await else {
            return "you are not in the world".into();
        };
        let mut n = 0;
        for s in self.world.all_sessions().await {
            if s.id == me {
                continue;
            }
            if let Ok(Some(name)) = self.db.character_name(s.id).await
                && self
                    .teleport(&name, Some(zone), None, 0, (x, y, z))
                    .await
                    .starts_with("warped")
            {
                n += 1;
            }
        }
        format!("brought {n} player(s) to you")
    }

    /// `send <name> to <name>`: one player to another.
    pub(super) async fn handle_send(&self, args: &Args<'_>) -> String {
        const USAGE: &str = "usage: send <name> to <name>";
        let Some(at) = args
            .tokens
            .iter()
            .position(|t| t.eq_ignore_ascii_case("to"))
        else {
            return USAGE.into();
        };
        let (who, to) = (args.tokens[..at].join(" "), args.tokens[at + 1..].join(" "));
        if who.is_empty() || to.is_empty() {
            return USAGE.into();
        }
        let Ok(tid) = self.online_id(&to).await else {
            return format!("{to} is not online");
        };
        let Some((zone, x, y, z, _)) = self.spot_of(tid).await else {
            return format!("{to} is not online");
        };
        let (pa, pa_type) = self.area_of(tid).await.unzip();
        let r = self
            .teleport(&who, Some(zone), pa, pa_type.unwrap_or(0), (x, y, z))
            .await;
        if r.starts_with("warped") {
            format!("sent {who} to {to}")
        } else {
            r
        }
    }

    /// `return [name]`: back to where they were before their last command
    /// teleport.
    pub(super) async fn handle_return(&self, args: &Args<'_>) -> String {
        let Some(name) = args.rest_joined(0) else {
            return if args.was_refused() {
                String::new()
            } else {
                "usage: return <name>".into()
            };
        };
        let Some(id) = self.lookup_character_id(&name).await else {
            return format!("unknown character: {name}");
        };
        let spot = last_spots().lock().ok().and_then(|m| m.get(&id).copied());
        let Some((zone, x, y, z)) = spot else {
            return format!("{name} hasn't been moved by a command since the server started");
        };
        let r = self.teleport(&name, Some(zone), None, 0, (x, y, z)).await;
        if r.starts_with("warped") {
            format!("returned {name} to zone {zone}")
        } else {
            r
        }
    }

    /// `up [yalms] [name]` / `down [yalms] [name]`: straight up or down
    /// (default 5 yalms), to get over or under something.
    pub(super) async fn handle_updown(&self, args: &Args<'_>, sign: f32) -> String {
        let (dist, from) = match args.tokens.first().and_then(|t| t.parse::<f32>().ok()) {
            Some(d) => (d, 1),
            None => (5.0, 0),
        };
        let Some(name) = args.rest_joined(from) else {
            return if args.was_refused() {
                String::new()
            } else {
                "usage: up|down [yalms] <name>".into()
            };
        };
        let Ok(id) = self.online_id(&name).await else {
            return format!("{name} is not online");
        };
        let Some((zone, x, y, z, _)) = self.spot_of(id).await else {
            return format!("{name} is not online");
        };
        let (pa, pa_type) = self.area_of(id).await.unzip();
        self.teleport(
            &name,
            Some(zone),
            pa,
            pa_type.unwrap_or(0),
            (x, y + sign * dist, z),
        )
        .await
    }

    /// `posfix <name>`: to their home city's spawn point; works offline too
    /// (for a character who can't log in where they are). Below
    /// `target_others` only a character of the invoker's own account (the
    /// same `users` row), and never one held in Mordion Gaol.
    pub(super) async fn handle_posfix(&self, args: &Args<'_>) -> String {
        let name = if args.self_only {
            // a player may name their other characters, not just themself
            match args.invoker {
                Some(me) if args.len() == 0 => me.to_string(),
                Some(_) => args.tokens.join(" "),
                None => return "usage: posfix <name>".into(),
            }
        } else {
            match args.rest_joined(0) {
                Some(name) => name,
                None => return "usage: posfix <name>".into(),
            }
        };
        let Some(id) = self.lookup_character_id(&name).await else {
            return format!("unknown character: {name}");
        };
        if args.self_only {
            let mine = match self.invoker_id(args).await {
                Ok(me) => self.db.user_of_character(me).await.ok().flatten(),
                Err(e) => return e,
            };
            let theirs = self.db.user_of_character(id).await.ok().flatten();
            if mine.is_none() || mine != theirs {
                return format!(
                    "!posfix works only on characters of your own account; {name} isn't one"
                );
            }
            if matches!(self.db.jail_of_character(id).await, Ok(Some(_))) {
                return format!("{name} is in Mordion Gaol: only a GM can move them");
            }
        }
        let zone = home_city(self.db.initial_town_of_character(id).await.unwrap_or(0));
        let Ok(Some((x, y, z))) = self.db.zone_landing(zone).await else {
            return format!("no spawn point known in zone {zone}");
        };
        if self.registry.get(id).await.is_some() {
            return self.teleport(&name, Some(zone), None, 0, (x, y, z)).await;
        }
        match self.db.set_character_position(id, zone, x, y, z).await {
            Ok(true) => format!("{name} will log in at their home city (zone {zone})"),
            Ok(false) => format!("unknown character: {name}"),
            Err(e) => format!("posfix failed: {e}"),
        }
    }

    // --- the gaol and the GM tag ----------------------------------------------------------------

    /// `jail <name> [cell] [reason]`: hold someone in a Mordion Gaol cell.
    pub(super) async fn handle_jail(&self, args: &Args<'_>) -> String {
        const USAGE: &str = "usage: jail <First Last> [cell number] [reason]";
        if args.len() < 2 {
            return USAGE.into();
        }
        let name = args.tokens[..2].join(" ");
        let (cell, reason_from) = match args.tokens.get(2).and_then(|t| t.parse::<u32>().ok()) {
            Some(n) if n >= 1 => (n, 3),
            _ => (1, 2),
        };
        let cells = crate::jail::get().cells.len() as u32;
        if cell > cells {
            return format!("there are {cells} cell(s) in settings/jail.toml");
        }
        let reason = args
            .tokens
            .get(reason_from..)
            .map(|r| r.join(" "))
            .unwrap_or_default();
        let Some(id) = self.lookup_character_id(&name).await else {
            return format!("unknown character: {name}");
        };
        if let Err(e) = self
            .db
            .set_jail_of_character(id, Some((cell, reason.clone())))
            .await
        {
            return format!("jail failed: {e}");
        }
        tracing::info!(character = %name, cell, %reason, by = ?args.invoker, "jailed");
        let c = crate::jail::cell(cell);
        let zone = crate::jail::get().zone;
        if self.registry.get(id).await.is_some() {
            self.teleport(&name, Some(zone), None, 0, (c.x, c.y, c.z))
                .await;
            format!("{name} is in Mordion Gaol, cell {cell}")
        } else {
            let _ = self
                .db
                .set_character_position(id, zone, c.x, c.y, c.z)
                .await;
            format!("{name} will be in Mordion Gaol, cell {cell}, at their next login")
        }
    }

    /// `pardon <name>`: release someone from the gaol, to their home city.
    pub(super) async fn handle_pardon(&self, args: &Args<'_>) -> String {
        let Some(name) = args.rest_joined(0).filter(|_| args.len() > 0) else {
            return "usage: pardon <name>".into();
        };
        let Some(id) = self.lookup_character_id(&name).await else {
            return format!("unknown character: {name}");
        };
        match self.db.jail_of_character(id).await {
            Ok(Some(_)) => {}
            Ok(None) => return format!("{name} isn't jailed"),
            Err(e) => return format!("pardon failed: {e}"),
        }
        if let Err(e) = self.db.set_jail_of_character(id, None).await {
            return format!("pardon failed: {e}");
        }
        tracing::info!(character = %name, by = ?args.invoker, "pardoned");
        let r = self
            .handle_posfix(&Args::new(name.split_whitespace().collect(), args.invoker))
            .await;
        format!("released {name}: {r}")
    }

    /// `togglegm [name]`: the GM icon on or off (it shows for GM level 2+).
    pub(super) async fn handle_togglegm(&self, args: &Args<'_>) -> String {
        let Some(name) = args.rest_joined(0) else {
            return if args.was_refused() {
                String::new()
            } else {
                "usage: togglegm <name>".into()
            };
        };
        let Some(id) = self.lookup_character_id(&name).await else {
            return format!("unknown character: {name}");
        };
        let (level, tag) = match self.db.gm_status_of_character(id).await {
            Ok(s) => s,
            Err(e) => return format!("togglegm failed: {e}"),
        };
        let on = !tag;
        if let Err(e) = self.db.set_gm_tag_of_character(id, on).await {
            return format!("togglegm failed: {e}");
        }
        let shows = on && level >= crate::gm_tags::TAG_LEVEL;
        crate::gm_tags::set(id, shows);
        if let Some(handle) = self.registry.get(id).await {
            let icon = crate::gm_tags::icon(id);
            let mut pkt = crate::packets::send::actor::build_set_actor_icon(handle.actor_id, icon);
            if let Some(client) = self.world.client(handle.session_id).await {
                pkt.set_target_id(handle.session_id);
                client.send_bytes(pkt.to_bytes()).await;
            }
            let zone_id = handle.character.read().await.base.zone_id;
            if let Some(zone) = self.world.zone(zone_id).await {
                let bytes =
                    crate::packets::send::actor::build_set_actor_icon(handle.actor_id, icon)
                        .to_bytes();
                crate::runtime::broadcast::broadcast_around_actor(
                    &self.world,
                    &self.registry,
                    &zone,
                    handle.actor_id,
                    bytes,
                )
                .await;
            }
        }
        match (on, shows) {
            (true, true) => format!("{name}'s GM tag is on"),
            (true, false) => format!(
                "{name}'s GM tag is on, but shows only at GM level 2 or above (now {level})"
            ),
            (false, _) => format!("{name}'s GM tag is off"),
        }
    }

    /// `logoff <name>`: disconnect someone.
    pub(super) async fn handle_logoff(&self, args: &Args<'_>) -> String {
        let Some(name) = args.rest_joined(0).filter(|_| args.len() > 0) else {
            return "usage: logoff <name>".into();
        };
        let Ok(id) = self.online_id(&name).await else {
            return format!("{name} is not online");
        };
        let Some(handle) = self.registry.get(id).await else {
            return format!("{name} is not online");
        };
        let Some(client) = self.world.client(handle.session_id).await else {
            return format!("{name} is already disconnecting");
        };
        let mut pkt = crate::packets::send::handshake::build_logout(handle.actor_id);
        pkt.set_target_id(handle.session_id);
        client.send_bytes(pkt.to_bytes()).await;
        tracing::info!(character = %name, by = ?args.invoker, "logged off by command");
        format!("logged {name} off")
    }

    /// `announce <message>`: a message to everyone online.
    pub(super) async fn handle_announce(&self, args: &Args<'_>) -> String {
        if args.len() == 0 {
            return "usage: announce <message>".into();
        }
        let text = format!("[Announcement] {}", args.tokens.join(" "));
        let mut n = 0;
        for s in self.world.all_sessions().await {
            if let Some(h) = self.registry.by_session(s.id).await {
                self.tell_player(h.actor_id, text.clone()).await;
                n += 1;
            }
        }
        format!("announced to {n} player(s)")
    }

    /// `getid`: what you have targeted.
    pub(super) async fn handle_getid(&self, args: &Args<'_>) -> String {
        let me = match self.invoker_id(args).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let Some(handle) = self.registry.get(me).await else {
            return "you are not in the world".into();
        };
        let target = handle.character.read().await.chara.current_target;
        if target == 0 || target == crate::actor::INVALID_ACTORID {
            return "nothing targeted".into();
        }
        match self.registry.get(target).await {
            Some(t) => {
                let c = t.character.read().await;
                let mut out = format!(
                    "target: actor {target} (0x{target:08X}), class {}, \"{}\", at {:.2} {:.2} {:.2}",
                    c.chara.actor_class_id,
                    c.base.display_name(),
                    c.base.position_x,
                    c.base.position_y,
                    c.base.position_z
                );
                // A monster's hate list (actor=enmity), most hated first.
                let mut hate: Vec<_> = c
                    .hate
                    .entries()
                    .map(|e| (e.actor_id, e.cumulative_enmity))
                    .collect();
                if !hate.is_empty() {
                    hate.sort_by_key(|e| std::cmp::Reverse(e.1));
                    out.push_str(", hate:");
                    for (who, n) in hate {
                        out.push_str(&format!(" {who}={n}"));
                    }
                }
                out
            }
            None => format!("target: actor {target} (0x{target:08X})"),
        }
    }

    /// `setpos`: save where your target NPC or monster stands now (after a
    /// `bring`, say) as its spawn point in the world database, and give the
    /// seed SQL for the same change.
    pub(super) async fn handle_setpos(&self, args: &Args<'_>) -> String {
        let me = match self.invoker_id(args).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let tid = match self.my_target(me).await {
            Ok(t) => t,
            Err(e) => return e,
        };
        let Some(h) = self.registry.get(tid).await else {
            return "that actor is gone".into();
        };
        if h.session_id != 0 {
            return "setpos is for NPCs and monsters".into();
        }
        let (bnpc_id, class_id, unique_id, x, y, z, rot) = {
            let c = h.character.read().await;
            (
                c.chara.bnpc_id,
                c.chara.actor_class_id,
                c.base.unique_id.clone(),
                c.base.position_x,
                c.base.position_y,
                c.base.position_z,
                c.base.rotation,
            )
        };
        let label = self.actor_label(tid).await;
        if bnpc_id != 0 {
            {
                let mut c = h.character.write().await;
                c.chara.spawn_x = x;
                c.chara.spawn_y = y;
                c.chara.spawn_z = z;
            }
            return match self
                .db
                .set_battle_npc_spawn_position(bnpc_id, x, y, z, rot)
                .await
            {
                Ok(true) => format!(
                    "saved {label} spawn: UPDATE server_battlenpc_spawn_locations SET positionX = {x:.2}, \
                     positionY = {y:.2}, positionZ = {z:.2}, rotation = {rot:.2} WHERE bnpcId = {bnpc_id};"
                ),
                Ok(false) => format!("{label}: bnpc {bnpc_id} has no spawn row"),
                Err(e) => format!("setpos failed: {e}"),
            };
        }
        if unique_id.is_empty() {
            return format!("{label} has no spawn row (spawned by a script)");
        }
        let area = h.private_area.as_ref().map(|a| a.0.clone());
        match self
            .db
            .set_npc_spawn_position(h.zone_id, class_id, unique_id.clone(), area, x, y, z, rot)
            .await
        {
            Ok(0) => format!(
                "{label}: no spawn row for {unique_id} in zone {}",
                h.zone_id
            ),
            Ok(n) => format!(
                "saved {label} ({n} row): UPDATE server_spawn_locations SET positionX = {x:.2}, \
                 positionY = {y:.2}, positionZ = {z:.2}, rotation = {rot:.2} WHERE zoneId = {} \
                 AND actorClassId = {class_id} AND uniqueId = '{unique_id}';",
                h.zone_id
            ),
            Err(e) => format!("setpos failed: {e}"),
        }
    }

    // --- items, gil, quests -----------------------------------------------------------------------

    /// `<id> [qty] [name]` as used by the item commands.
    fn id_qty_name(args: &Args<'_>) -> Option<(u32, i32, usize)> {
        let id = args.tokens.first()?.parse::<u32>().ok()?;
        match args.tokens.get(1).and_then(|t| t.parse::<i32>().ok()) {
            Some(q) => Some((id, q.max(1), 2)),
            None => Some((id, 1, 1)),
        }
    }

    /// `additem` / `addkeyitem <id> [qty] [name]`.
    pub(super) async fn handle_additem(&self, args: &Args<'_>, key_item: bool) -> String {
        let usage = if key_item {
            "usage: addkeyitem <key item id> [name]"
        } else {
            "usage: additem <item id> [quantity] [hq|+1|+2|+3] [name]"
        };
        let Some((item, qty, mut from)) = Self::id_qty_name(args) else {
            return usage.into();
        };
        // high quality: +1 to +3 (quality 2-4; 1 is normal)
        let mut quality = 1;
        if !key_item && let Some(q) = args.tokens.get(from).and_then(|t| item_quality(t)) {
            quality = q;
            from += 1;
        }
        let Some(name) = args.rest_joined(from) else {
            return if args.was_refused() {
                String::new()
            } else {
                usage.into()
            };
        };
        let id = match self.online_id(&name).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let package = if key_item { PKG_KEYITEMS } else { PKG_NORMAL };
        let qty = if key_item { 1 } else { qty };
        self.run_lua(vec![LC::AddItem {
            actor_id: id,
            item_package: package,
            item_id: item,
            quantity: qty,
            quality,
        }])
        .await;
        let hq = match quality {
            2..=4 => format!(" (+{})", quality - 1),
            _ => String::new(),
        };
        format!("gave {name} {qty} × item {item}{hq}")
    }

    /// `gmgear [name]`: the Judge's set, 1.0's GM outfit (wearable by every
    /// race, no level): coif, haubergeon, skirt, vambraces, sollerets.
    pub(super) async fn handle_gmgear(&self, args: &Args<'_>) -> String {
        const JUDGES: [u32; 5] = [8011708, 8031716, 8050808, 8070243, 8081208];
        let Some(name) = args.rest_joined(0) else {
            return if args.was_refused() {
                String::new()
            } else {
                "usage: gmgear <name>".into()
            };
        };
        let id = match self.online_id(&name).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let cmds = JUDGES
            .iter()
            .map(|&item| LC::AddItem {
                actor_id: id,
                item_package: PKG_NORMAL,
                item_id: item,
                quantity: 1,
                quality: 1,
            })
            .collect();
        self.run_lua(cmds).await;
        format!("gave {name} the Judge's set (coif, haubergeon, skirt, vambraces, sollerets)")
    }

    /// `delitem` / `delkeyitem <id> [qty] [name]`.
    pub(super) async fn handle_delitem(&self, args: &Args<'_>, key_item: bool) -> String {
        let usage = if key_item {
            "usage: delkeyitem <key item id> [name]"
        } else {
            "usage: delitem <item id> [quantity] [name]"
        };
        let Some((item, qty, from)) = Self::id_qty_name(args) else {
            return usage.into();
        };
        let Some(name) = args.rest_joined(from) else {
            return if args.was_refused() {
                String::new()
            } else {
                usage.into()
            };
        };
        let id = match self.online_id(&name).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let package = if key_item { PKG_KEYITEMS } else { PKG_NORMAL };
        crate::runtime::quest_apply::apply_remove_item(
            id,
            package,
            item,
            qty,
            &self.registry,
            Some(&self.world),
            &self.db,
        )
        .await;
        format!("took {qty} × item {item} from {name}")
    }

    /// `hasitem` / `haskeyitem <id> [name]`.
    pub(super) async fn handle_hasitem(&self, args: &Args<'_>, key_item: bool) -> String {
        let Some(item) = args.tokens.first().and_then(|t| t.parse::<u32>().ok()) else {
            return "usage: hasitem <item id> [name]".into();
        };
        let Some(name) = args.rest_joined(1) else {
            return if args.was_refused() {
                String::new()
            } else {
                "usage: hasitem <item id> <name>".into()
            };
        };
        let Some(id) = self.lookup_character_id(&name).await else {
            return format!("unknown character: {name}");
        };
        let package = if key_item { PKG_KEYITEMS } else { PKG_NORMAL };
        match self.db.item_count(id, package, item).await {
            Ok(0) => format!("{name} has no item {item}"),
            Ok(n) => format!("{name} has {n} × item {item}"),
            Err(e) => format!("hasitem failed: {e}"),
        }
    }

    /// `setgil <amount> [name]` / `takegil <amount> [name]`.
    pub(super) async fn handle_gil(&self, args: &Args<'_>, set: bool) -> String {
        let usage = if set {
            "usage: setgil <amount> [name]"
        } else {
            "usage: takegil <amount> [name]"
        };
        let Some(amount) = args
            .tokens
            .first()
            .and_then(|t| t.parse::<i32>().ok())
            .filter(|a| *a >= 0)
        else {
            return usage.into();
        };
        let Some(name) = args.rest_joined(1) else {
            return if args.was_refused() {
                String::new()
            } else {
                usage.into()
            };
        };
        let Some(id) = self.lookup_character_id(&name).await else {
            return format!("unknown character: {name}");
        };
        let now = match self.db.get_gil(id).await {
            Ok(g) => g,
            Err(e) => return format!("gil lookup failed: {e}"),
        };
        let delta = if set { amount - now } else { -amount.min(now) };
        if self.registry.get(id).await.is_some() {
            self.run_lua(vec![LC::AddGil {
                actor_id: id,
                amount: delta,
            }])
            .await;
            format!("{name} has {} gil", now + delta)
        } else {
            match self.db.add_gil(id, delta).await {
                Ok(total) => format!("{name} has {total} gil"),
                Err(e) => format!("gil change failed: {e}"),
            }
        }
    }

    /// `addquest` / `completequest` / `delquest <quest id> [name]`.
    pub(super) async fn handle_quest(&self, args: &Args<'_>, verb: &str) -> String {
        let Some(quest) = args.tokens.first().and_then(|t| t.parse::<u32>().ok()) else {
            return format!("usage: {verb}quest <quest id> [name]");
        };
        let Some(name) = args.rest_joined(1) else {
            return if args.was_refused() {
                String::new()
            } else {
                format!("usage: {verb}quest <quest id> <name>")
            };
        };
        let id = match self.online_id(&name).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let cmd = match verb {
            "add" => LC::AddQuest {
                player_id: id,
                quest_id: quest,
            },
            "complete" => LC::CompleteQuest {
                player_id: id,
                quest_id: quest,
            },
            _ => LC::AbandonQuest {
                player_id: id,
                quest_id: quest,
                from_journal: false,
            },
        };
        self.run_lua(vec![cmd]).await;
        format!("{verb} quest {quest} for {name}: done")
    }

    /// `addtitle <title id> [name]`.
    pub(super) async fn handle_addtitle(&self, args: &Args<'_>) -> String {
        let Some(title) = args.tokens.first().and_then(|t| t.parse::<u32>().ok()) else {
            return "usage: addtitle <title id> [name]".into();
        };
        let Some(name) = args.rest_joined(1) else {
            return if args.was_refused() {
                String::new()
            } else {
                "usage: addtitle <title id> <name>".into()
            };
        };
        let id = match self.online_id(&name).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        self.run_lua(vec![LC::SetTitle {
            actor_id: id,
            title_id: title,
        }])
        .await;
        format!("{name}'s title is now {title}")
    }

    /// `addeffect <status id> [seconds] [magnitude] [name | 0x<actor id>]`.
    /// A `0x` actor id puts the status on any actor, a monster included.
    pub(super) async fn handle_addeffect(&self, args: &Args<'_>) -> String {
        let Some(status) = args.tokens.first().and_then(|t| t.parse::<u32>().ok()) else {
            return "usage: addeffect <status id> [seconds] [magnitude] [name]".into();
        };
        let (secs, from) = match args.tokens.get(1).and_then(|t| t.parse::<u32>().ok()) {
            Some(s) => (s, 2),
            None => (60, 1),
        };
        // Poison, Regen and the like do nothing at magnitude 0.
        let (magnitude, from) = match args.tokens.get(from).and_then(|t| t.parse::<f64>().ok()) {
            Some(m) if from == 2 => (m, 3),
            _ => (0.0, from),
        };
        let Some(name) = args.rest_joined(from) else {
            return if args.was_refused() {
                String::new()
            } else {
                "usage: addeffect <status id> [seconds] [magnitude] <name>".into()
            };
        };
        let actor = name
            .strip_prefix("0x")
            .or_else(|| name.strip_prefix("0X"))
            .and_then(|h| u32::from_str_radix(h, 16).ok());
        let id = match actor {
            Some(id) => id,
            None => match self.online_id(&name).await {
                Ok(id) => id,
                Err(e) => return e,
            },
        };
        self.run_lua(vec![LC::TryStatus {
            source_actor_id: id,
            target_actor_id: id,
            status_id: status,
            duration_s: secs,
            magnitude,
            tick_ms: 3000,
            tier: 0,
        }])
        .await;
        format!("gave {name} status {status} for {secs} s")
    }

    /// `addallaetherytes [name]`: attune to every aetheryte (1.23b's take on
    /// FFXI's !addallmaps).
    pub(super) async fn handle_addallaetherytes(&self, args: &Args<'_>) -> String {
        let Some(name) = args.rest_joined(0) else {
            return if args.was_refused() {
                String::new()
            } else {
                "usage: addallaetherytes <name>".into()
            };
        };
        let id = match self.online_id(&name).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let cmds: Vec<LC> = crate::actor::aetheryte::AETHERYTE_SPAWNS
            .iter()
            .map(|a| LC::UnlockAetheryte {
                player_id: id,
                aetheryte_id: a.aetheryte_id,
            })
            .collect();
        let n = cmds.len();
        self.run_lua(cmds).await;
        format!("{name} is attuned to all {n} aetherytes")
    }

    // --- the world around you -----------------------------------------------------------------------

    /// `setweather <weather id>`: the weather for everyone in your zone.
    pub(super) async fn handle_setweather(&self, args: &Args<'_>) -> String {
        let Some(weather) = args.tokens.first().and_then(|t| t.parse::<u16>().ok()) else {
            return "usage: setweather <weather id>".into();
        };
        let me = match self.invoker_id(args).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let Some((zone, ..)) = self.spot_of(me).await else {
            return "you are not in the world".into();
        };
        let mut n = 0;
        for s in self.world.all_sessions().await {
            if s.current_zone_id != zone {
                continue;
            }
            if let (Some(h), Some(client)) = (
                self.registry.by_session(s.id).await,
                self.world.client(s.id).await,
            ) {
                let mut pkt = crate::packets::send::misc::build_set_weather(h.actor_id, weather, 0);
                pkt.set_target_id(s.id);
                client.send_bytes(pkt.to_bytes()).await;
                n += 1;
            }
        }
        format!("weather {weather} for {n} player(s) in zone {zone}")
    }
}

/// A quality word typed after an item: `nq` is normal (1); `hq` / `+1`,
/// `+2`, `+3` are the high qualities (2-4).
pub(super) fn item_quality(word: &str) -> Option<u8> {
    match word.to_ascii_lowercase().as_str() {
        "nq" => Some(1),
        "hq" | "hq1" | "+1" => Some(2),
        "hq2" | "+2" => Some(3),
        "hq3" | "+3" => Some(4),
        _ => None,
    }
}
