// XIVLegacy Server — FINAL FANTASY XIV v1.23b server (lobby/world/map)
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GM `!dungeon <name>` / `!dungeon leave`: enter one of the 1.0 dungeons
//! in your own copy (your party comes along), or walk out of it.
//!
//! The dungeons themselves live in Lua (`scripts/lua/dungeon.lua`); this
//! runs `commands/gm/dungeon.lua`'s `enter<Name>(player)` or
//! `leave(player)` for the typer and applies what it queues, the same way
//! the login hooks are applied. Retail entered through queue NPCs by each
//! dungeon; until those are scripted, this is the way in.

use super::PacketProcessor;
use crate::runtime::actor_registry::ActorHandle;

const DUNGEONS: &[(&str, &str)] = &[
    ("totorak", "enterTotorak"),
    ("dzemael", "enterDzemael"),
    ("aurum", "enterAurum"),
    ("cutters", "enterCutters"),
    // The primal and raid battles, for testing their bosses.
    ("embers_hard", "enterEmbersHard"),
    ("embers", "enterEmbers"),
    ("howling_hard", "enterHowlingHard"),
    ("howling", "enterHowling"),
    ("thornmarch", "enterThornmarch"),
    ("castrum", "enterCastrum"),
    ("rivenroad_hard", "enterRivenroadHard"),
    ("rivenroad", "enterRivenroad"),
];

/// The Lua function for a `!dungeon` name: the exact name, else the
/// shortest name that starts with what was typed. So `rivenroad` is the
/// normal copy, `rivenroad_hard` (or `rivenroad_h`) the hard one, and `riv`
/// the normal one (#726).
fn dungeon_function(arg: &str) -> Option<&'static str> {
    DUNGEONS
        .iter()
        .find(|(n, _)| *n == arg)
        .or_else(|| {
            DUNGEONS
                .iter()
                .filter(|(n, _)| n.starts_with(arg))
                .min_by_key(|(n, _)| n.len())
        })
        .map(|(_, f)| *f)
}

impl PacketProcessor {
    pub(super) async fn dungeon_command(
        &self,
        handle: &ActorHandle,
        line: &str,
        level: u8,
    ) -> Option<Result<String, String>> {
        let mut words = line.split_whitespace();
        if !words.next()?.eq_ignore_ascii_case("dungeon") {
            return None;
        }
        if level < crate::command_permissions::get().required("dungeon") {
            return Some(Err("!dungeon needs a higher GM level".into()));
        }
        let usage = || {
            let names: Vec<&str> = DUNGEONS.iter().map(|(n, _)| *n).collect();
            format!(
                "usage: !dungeon <{}> | !dungeon leave | !dungeon gate [<name>|all open|close]",
                names.join("|")
            )
        };
        let arg = match words.next() {
            Some(a) => a.to_ascii_lowercase(),
            None => return Some(Err(usage())),
        };
        if arg == "gate" {
            return Some(self.dungeon_gate_command(handle, words.collect()).await);
        }
        let function = if arg == "leave" {
            "leave"
        } else {
            match dungeon_function(&arg) {
                Some(f) => f,
                None => return Some(Err(usage())),
            }
        };
        let Some(lua) = self.lua.as_ref() else {
            return Some(Err("no Lua engine on this map server".into()));
        };
        let script = lua.resolver().gm_command("dungeon");
        if !script.exists() {
            return Some(Err(format!("{} is missing", script.display())));
        }
        let snapshot = {
            let c = handle.character.read().await;
            super::build_player_snapshot_from_character(&c)
        };
        match lua.call_player_hook(&script, function, snapshot) {
            Ok(result) => {
                for cmd in result.commands {
                    self.apply_login_lua_command(handle, cmd).await;
                }
                Some(Ok(if function == "leave" {
                    "leaving the dungeon".into()
                } else {
                    format!("entering {arg}")
                }))
            }
            Err(e) => Some(Err(format!("!dungeon failed: {e}"))),
        }
    }

    /// `!dungeon gate` lists the copy's doors and barriers;
    /// `!dungeon gate <name|all> <open|close>` moves them.
    async fn dungeon_gate_command(
        &self,
        handle: &ActorHandle,
        args: Vec<&str>,
    ) -> Result<String, String> {
        let zone_id = self
            .world
            .session(handle.session_id)
            .await
            .map_or(handle.zone_id, |s| s.current_zone_id);
        let instance_id = match self.world.zone(zone_id).await {
            Some(z) => z.read().await.core.instance_of(handle.actor_id),
            None => 0,
        };
        if instance_id == 0 {
            return Err("not in a dungeon copy".into());
        }
        let gates = crate::runtime::dungeon_fight::gates_of(instance_id);
        let (name, state) = match args.as_slice() {
            [] => return Ok(format!("gates: {}", gates.join(", "))),
            [name, state] => (*name, *state),
            _ => return Err("usage: !dungeon gate [<name>|all open|close]".into()),
        };
        let open = match state.to_ascii_lowercase().as_str() {
            "open" => true,
            "close" | "closed" => false,
            _ => return Err("open or close".into()),
        };
        let targets: Vec<String> = if name.eq_ignore_ascii_case("all") {
            gates
        } else {
            gates.into_iter().filter(|g| g.contains(name)).collect()
        };
        if targets.is_empty() {
            return Err(format!("no gate matching {name}"));
        }
        for g in &targets {
            crate::runtime::dungeon_fight::set_gate(&self.world, zone_id, instance_id, g, open)
                .await;
        }
        Ok(format!(
            "{} {}",
            if open { "opened" } else { "closed" },
            targets.join(", ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::dungeon_function;

    #[test]
    fn a_plain_name_opens_the_normal_copy_not_the_hard_one() {
        assert_eq!(dungeon_function("rivenroad"), Some("enterRivenroad"));
        assert_eq!(dungeon_function("embers"), Some("enterEmbers"));
        assert_eq!(dungeon_function("howling"), Some("enterHowling"));
        assert_eq!(
            dungeon_function("rivenroad_hard"),
            Some("enterRivenroadHard")
        );
        assert_eq!(dungeon_function("embers_hard"), Some("enterEmbersHard"));
        assert_eq!(dungeon_function("howling_hard"), Some("enterHowlingHard"));
    }

    #[test]
    fn a_short_prefix_picks_the_shortest_match() {
        assert_eq!(dungeon_function("riv"), Some("enterRivenroad"));
        assert_eq!(dungeon_function("rivenroad_h"), Some("enterRivenroadHard"));
        assert_eq!(dungeon_function("toto"), Some("enterTotorak"));
        assert_eq!(dungeon_function("nowhere"), None);
    }
}
