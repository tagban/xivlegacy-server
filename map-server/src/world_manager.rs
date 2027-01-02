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

//! Zone + session registry and transition orchestrator. Port of the
//! `WorldManager.cs` surface that deals with zones + boundaries +
//! session handoff. Heavy sub-systems (Director, Group, Party) live in
//! their own modules.
//!
//! Character state (Players, Npcs, BattleNpcs) lives in
//! `runtime::actor_registry::ActorRegistry`. WorldManager only owns:
//!
//! * `zones` — canonical `zone::Zone` instances keyed by zone id.
//! * `zone_entrances` — named warp points keyed by entrance id.
//! * `seamless_boundaries` — per-region boundary boxes for seamless
//!   zone transitions.
//! * `sessions` / `clients` — per-socket state.
//!
//! All `RwLock<HashMap>` so independent zones / sessions don't contend.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::Result;
use tokio::sync::RwLock;

use common::Vector3;

use crate::data::{ClientHandle, SeamlessBoundary, Session, ZoneEntrance, check_pos_in_bounds};
use crate::database::{Database, PrivateAreaRow, ZoneRow};
use crate::packets::send as tx;
use crate::runtime::actor_registry::ActorRegistry;
use crate::zone::navmesh::StubNavmeshLoader;
use crate::zone::private_area::PrivateArea;
use crate::zone::zone::Zone;

/// Empty `/_init` SetActorProperty for a director. Mirrors C#
/// `Director.GetInitPackets` which builds a `SetActorPropetyPacket`
/// with only an `AddTarget()` call — no actual properties. On the wire
/// this is the 0x0137 SetActorProperty body with:
///   - byte 0: runningByteTotal = 1 + target.len()
///   - byte 1: target marker = 0x82 + target.len()
///   - byte 2..: target path ("/_init")
///     Body is zero-filled to the 0xA8 packet size and wrapped as a
///     game-message subpacket (opcode 0x0137).
fn build_director_init_packet(actor_id: u32) -> common::subpacket::SubPacket {
    use std::io::Write as _;
    let mut data = vec![0u8; 0xA8 - 0x20];
    let target = b"/_init";
    let running_total = (1 + target.len()) as u8;
    data[0] = running_total;
    // Write at offset 1: marker byte, then target bytes.
    let mut c = std::io::Cursor::new(&mut data[..]);
    c.set_position(1);
    c.write_all(&[0x82u8 + target.len() as u8]).unwrap();
    c.write_all(target).unwrap();
    common::subpacket::SubPacket::new(
        crate::packets::opcodes::OP_SET_ACTOR_PROPERTY,
        actor_id,
        data,
    )
}

/// Mirror of C# `Director.GenerateActorName` zone-name abbreviation:
/// `Field→Fld, Dungeon→Dgn, Town→Twn, Battle→Btl, Test→Tes,
/// Event→Evt, Ship→Shp, Office→Ofc`. Used when building the director's
/// actor-name field so it matches the format the client expects (e.g.
/// `ocn0Battle02` → `ocn0Btl02`).
fn shorten_zone_name(zone_name: &str) -> String {
    zone_name
        .replace("Field", "Fld")
        .replace("Dungeon", "Dgn")
        .replace("Town", "Twn")
        .replace("Battle", "Btl")
        .replace("Test", "Tes")
        .replace("Event", "Evt")
        .replace("Ship", "Shp")
        .replace("Office", "Ofc")
}

/// Build the canonical 11-packet director spawn sequence — used for
/// both the LOGIN director (e.g. `OpeningDirector` at character-create)
/// and the active CONTENT director (e.g. SEQ_005's `SimpleContentDirector`
/// after `apply_create_content_area`).
///
/// Mirrors C# `Director.GetSpawnPackets` + `Director.GetInitPackets`:
/// `AddActor(flag=0)` + 3 `SetNoticeEventCondition` (noticeEvent /
/// noticeRequest / reqForChild) + Speed + Position(0,0,0) + Name +
/// State(passive,0) + IsZoning(false) + `ActorInstantiate` (with the
/// 6-param director bind) + the empty `/_init` SetActorProperty.
///
/// Without these packets on the client, any KickEvent /
/// RunEventFunction targeting the director silently drops at the
/// receiver's `+0x5c` gate (see meteor-decomp's
/// `event_kick_receiver_decomp.md` / `reference_ffxiv_1x_actor_event_flags.md`).
pub fn build_director_spawn_subpackets(
    actor_id: u32,
    zone_actor_id: u32,
    class_path: &str,
    class_name: &str,
    zone_name: &str,
) -> Vec<common::subpacket::SubPacket> {
    build_director_spawn_subpackets_with(
        actor_id,
        zone_actor_id,
        class_path,
        class_name,
        zone_name,
        &[],
    )
}

/// [`build_director_spawn_subpackets`] with the values the director
/// script's `init` returns after its class path (Meteor appends them to
/// the ActorInstantiate params), e.g. a guildleve director's leve id.
pub fn build_director_spawn_subpackets_with(
    actor_id: u32,
    zone_actor_id: u32,
    class_path: &str,
    class_name: &str,
    zone_name: &str,
    init_params: &[common::luaparam::LuaParam],
) -> Vec<common::subpacket::SubPacket> {
    // Strip the path portion to the leaf class name. Mirror of pmeteor
    // `Director.cs`:
    //   className = classPath.Substring(classPath.LastIndexOf("/") + 1)
    // Login directors normally have leaf-only names ("OpeningDirector"),
    // but content directors created mid-session via Lua sometimes carry
    // path-style names like "Quest/QuestDirectorMan0g001". Without
    // stripping, the actor-name format below embeds a slash which
    // breaks the 1.x client's actor-table lookup → ActorInstantiate
    // fails to construct the Lua object → downstream code that writes
    // `actor[+0x5c]` faults on NULL, crashing Wine with a page-fault
    // at address 0x5D (= 0x5C + 1). Same leaf is also used as the
    // ActorInstantiate `className` param (the full path stays in
    // `director_bind_params[0]` for the client's class loader).
    let class_leaf = class_name.rsplit('/').next().unwrap_or(class_name);
    let zone_short = shorten_zone_name(zone_name);
    let mut class_lower = class_leaf.to_string();
    if let Some(first) = class_lower.chars().next() {
        let mut lowered = first.to_lowercase().to_string();
        lowered.push_str(&class_lower[first.len_utf8()..]);
        class_lower = lowered;
    }
    let max_class_len = 20usize.saturating_sub(zone_short.len());
    if class_lower.len() > max_class_len {
        class_lower.truncate(max_class_len);
    }
    let director_actor_name = format!("{class_lower}_{zone_short}_0@{zone_actor_id:03X}00");
    let mut director_bind_params = vec![
        common::luaparam::LuaParam::String(class_path.to_string()),
        common::luaparam::LuaParam::False,
        common::luaparam::LuaParam::False,
        common::luaparam::LuaParam::False,
        common::luaparam::LuaParam::False,
        common::luaparam::LuaParam::False,
    ];
    director_bind_params.extend_from_slice(init_params);
    vec![
        tx::actor::build_add_actor(actor_id, 0),
        // C# `Director` ctor registers three notice-event conditions:
        //   ("noticeEvent",   0xE, 0x0)   ← event the director fires
        //   ("noticeRequest", 0x0, 0x1)
        //   ("reqForChild",   0x0, 0x1)
        // `Director.GetSpawnPackets` emits them right after `AddActor`
        // via `SetNoticeEventCondition` (opcode 0x016B). Without these,
        // the `KickEventPacket("noticeEvent")` a few packets later
        // can't resolve to any registered condition on the director and
        // the client silently drops it.
        tx::actor_events::build_set_notice_event_condition_raw(actor_id, 0x0E, 0x00, "noticeEvent"),
        tx::actor_events::build_set_notice_event_condition_raw(
            actor_id,
            0x00,
            0x01,
            "noticeRequest",
        ),
        tx::actor_events::build_set_notice_event_condition_raw(actor_id, 0x00, 0x01, "reqForChild"),
        tx::actor::build_set_actor_speed_default(actor_id),
        tx::actor::build_set_actor_position(
            actor_id,
            actor_id as i32,
            0.0,
            0.0,
            0.0,
            0.0,
            0x0,
            false,
        ),
        tx::actor::build_set_actor_name(actor_id, 0, &director_actor_name),
        tx::actor::build_set_actor_state(actor_id, 0, 0),
        tx::actor::build_set_actor_is_zoning(actor_id, false),
        tx::actor::build_actor_instantiate(
            actor_id,
            0,
            0x3040,
            &director_actor_name,
            class_leaf,
            &director_bind_params,
        ),
        // C# `Director.GetInitPackets` emits a single empty
        // `SetActorProperty` with `/_init` target after the spawn —
        // signals to the client that the director is initialised and
        // safe to fire events against. Empty body (just the target
        // marker); our existing `build_actor_property_init` emits three
        // flag entries which is fine for a player but C# emits zero
        // for a director.
        build_director_init_packet(actor_id),
        // 0x0136 SetEventStatus — ENABLE the three conditions
        // SetNoticeEventCondition (0x016B) registered above. Pmeteor's
        // `Session.UpdateInstance` (`Map Server/DataObjects/Session.cs:139,
        // 161`) emits `actor.GetSetEventStatusPackets()` immediately after
        // every spawn+init pair; for a director that pulls the three
        // notice-event conditions from `eventConditions` and emits one
        // `SetEventStatusPacket(enabled=true, type=5, condition_name)`
        // per condition. Without this enable, the conditions stay
        // *registered but disabled* on the client and `KickEvent
        // ("noticeEvent")` silently drops at the receiver's `+0x5c` gate
        // — directly observed in the SEQ_005 post-warp packet diff
        // against `captures/pmeteor-quest/20260426-160210-gridania-manual3/`:
        // pmeteor sends the 0x0136 trio, garlemald did not, and the
        // client never echoed `EventStart` for the director's
        // noticeEvent. `type=5` (notice) matches pmeteor's
        // `noticeEnabled` branch in `GetSetEventStatusPackets`.
        tx::actor::build_set_event_status(actor_id, true, 5, "noticeEvent"),
        tx::actor::build_set_event_status(actor_id, true, 5, "noticeRequest"),
        tx::actor::build_set_event_status(actor_id, true, 5, "reqForChild"),
    ]
}

/// Append the full 7-packet spawn sequence for a zone-resident "master"
/// actor (area master, debug, or world master) — matches C# `Actor.
/// GetSpawnPackets`: AddActor(0), Speed, SpawnPosition(spawnType=1),
/// Name, State(passive), IsZoning(false), ScriptBind. All three master
/// actors share this shape; the only thing that varies is the actor id,
/// name, class name, and the LuaParam list that goes into the
/// `ActorInstantiate` script-bind packet.
///
/// Re-enabled after rebuilding ScriptBind LuaParams to match Project
/// Meteor's `Zone.CreateScriptBindPacket` / `DebugProg.
/// CreateScriptBindPacket` / `WorldMaster.CreateScriptBindPacket`
/// verbatim. The earlier STATUS_INVALID_PARAMETER crash traced to a
/// param list the client couldn't resolve; the current call sites in
/// `send_zone_in_bundle` build the full 15/9/7-param lists the C#
/// reference ships.
fn push_master_spawn(
    subpackets: &mut Vec<common::subpacket::SubPacket>,
    actor_id: u32,
    actor_name: String,
    class_name: String,
    script_bind_params: Vec<common::luaparam::LuaParam>,
) {
    subpackets.push(tx::actor::build_add_actor(actor_id, 0));
    subpackets.push(tx::actor::build_set_actor_speed_default(actor_id));
    // C# `Actor.CreateSpawnPositonPacket` passes `actorId` as the second
    // (target) arg for plain actors. The `-1` sentinel is player-self only
    // — using it for NPCs trips STATUS_INVALID_PARAMETER inside the client's
    // actor-resolve path and raises 0xc000000d a couple seconds after the
    // zone-in packets are consumed.
    subpackets.push(tx::actor::build_set_actor_position(
        actor_id,
        actor_id as i32,
        0.0,
        0.0,
        0.0,
        0.0,
        0x1,
        false,
    ));
    // C# `CreateNamePacket` uses displayNameId=0 when a customDisplayName
    // is set; all three masters ship with names ("debug", "worldMaster",
    // "_areaMaster@…"). The area master's displayNameId is technically
    // 0xFFFFFFFF in C# but the packet skips that branch when a custom
    // name is present, so 0 here is fine.
    subpackets.push(tx::actor::build_set_actor_name(actor_id, 0, &actor_name));
    subpackets.push(tx::actor::build_set_actor_state(actor_id, 0, 0));
    subpackets.push(tx::actor::build_set_actor_is_zoning(actor_id, false));
    subpackets.push(tx::actor::build_actor_instantiate(
        actor_id,
        0,
        0x3040,
        &actor_name,
        &class_name,
        &script_bind_params,
    ));
}

fn lp_bool(b: bool) -> common::luaparam::LuaParam {
    if b {
        common::luaparam::LuaParam::True
    } else {
        common::luaparam::LuaParam::False
    }
}

/// The destination-zone wire header the client needs before it will
/// treat a zone's actors as addressable: 0x0010 SetDalamud + 0x000C
/// SetMusic + 0x000D SetWeather + 0x0005 SetMap, in the login bundle's
/// order. Shared by `send_zone_in_bundle` (every login/warp) and
/// `do_seamless_zone_change` (boundary flips) — a flip that moved only
/// server-side bookkeeping left the client crossing into the
/// destination's geometry while still holding the ORIGIN zone's SetMap
/// context, and its talk sender (decomp `PlayerBaseClass.lua:98-160`
/// gate) silently refused to start events against the new zone's
/// actors (the Limsa seamless softlock: repeated RX 0x00CD
/// target-selects on Baderon with ZERO 0x012D EventStart, 23:48 +
/// 00:11-00:12 wire windows). (Garlemald-Server #46, round 4.)
#[allow(clippy::too_many_arguments)]
fn push_zone_header_packets(
    subpackets: &mut Vec<common::subpacket::SubPacket>,
    actor_id: u32,
    dalamud_stage: u8,
    music_id: u16,
    music_mode: u16,
    weather_id: u16,
    weather_transition: u16,
    region_id: u32,
    zone_actor_id: u32,
) {
    subpackets.extend([
        tx::misc::build_set_dalamud(actor_id, dalamud_stage),
        tx::misc::build_set_music(actor_id, music_id, music_mode),
        tx::misc::build_set_weather(actor_id, weather_id, weather_transition),
        tx::misc::build_set_map(actor_id, region_id, zone_actor_id),
    ]);
}

/// The 15 LuaParams of the PUBLIC-zone `Zone.CreateScriptBindPacket`
/// (pmeteor Zone.cs):
///   classPath, false, true, zoneName, "", -1,
///   canRideChocobo?1:0 (byte), canStealth, isInn,
///   false, false, false, true, isInstanceRaid, isEntranceDesion
/// We don't track `isEntranceDesion` per-session so pass false (the
/// C# default — the flag only flips during seamless boundary
/// crossings). Shared by `send_zone_in_bundle`'s public arm and the
/// seamless-flip area-master emission in `do_seamless_zone_change`
/// (the private-area variant stays inline in the bundle — flips are
/// public↔public by construction). (Garlemald-Server #46, round 4.)
fn public_zone_bind_params(
    class_path: &str,
    zone_name: &str,
    can_ride_chocobo: bool,
    can_stealth: bool,
    is_inn: bool,
    is_instance_raid: bool,
) -> Vec<common::luaparam::LuaParam> {
    vec![
        common::luaparam::LuaParam::String(class_path.to_string()),
        common::luaparam::LuaParam::False,
        common::luaparam::LuaParam::True,
        common::luaparam::LuaParam::String(zone_name.to_string()),
        common::luaparam::LuaParam::String(String::new()),
        common::luaparam::LuaParam::Int32(-1),
        // C# `Zone.CreateScriptBindPacket` passes
        // `canRideChocobo ? (byte)1 : (byte)0` — explicit byte cast,
        // LuaParam type 0xC (1 payload byte) on the wire. Emitting
        // this as UInt32 would inject three extra zero bytes into
        // the param stream and shift every following param out of
        // alignment. The 1.23b client's Lua reads the parsed params
        // positionally; a misaligned stream is read as `nil` where
        // a value was expected, which surfaces as the Client Script
        // ERROR "attempt to index a nil value" the client reports
        // back to us wrapped in an EventStart packet.
        common::luaparam::LuaParam::Byte(if can_ride_chocobo { 1 } else { 0 }),
        lp_bool(can_stealth),
        lp_bool(is_inn),
        common::luaparam::LuaParam::False,
        common::luaparam::LuaParam::False,
        common::luaparam::LuaParam::False,
        common::luaparam::LuaParam::True,
        lp_bool(is_instance_raid),
        common::luaparam::LuaParam::False,
    ]
}

/// Emit the 11-packet NPC spawn bundle a single visible actor needs on
/// a client's zone-in. Mirrors C# `Npc.GetSpawnPackets`:
///   AddActor + Speed + SpawnPosition + Appearance + Name + State +
///   SubState + InitStatus + Icon + IsZoning + ScriptBind(0x00CC).
///
/// `GetEventConditionPackets` (0x016B) / `GetSetEventStatusPackets`
/// (0x0136) are still omitted — Meteor only emits them when the NPC
/// has parsed event-condition entries, and we'll wire that once the
/// event-table parser lands. The 11-packet bundle alone is enough to
/// give the client a renderable nameplate.
/// Lowercase every path segment except the final (class) component.
/// Turns `/Chara/Npc/Populace/PopulaceStandard` (what our gamedata
/// stores) into `/chara/npc/populace/PopulaceStandard` (what Meteor
/// sends on the wire and the 1.x client's script loader expects).
pub(crate) fn lowercase_class_path(path: &str) -> String {
    if let Some(last_slash) = path.rfind('/') {
        let prefix = &path[..last_slash];
        let tail = &path[last_slash..];
        format!("{}{}", prefix.to_lowercase(), tail)
    } else {
        path.to_string()
    }
}

/// Format an NPC's actor name the way Meteor's
/// `Actor.GenerateActorName` (Map Server/Actors/Actor.cs:501) does:
///   "<classAbbrev>_<zoneAbbrev>_<numBase63>@<zoneId:X3><privLevel:X2>"
/// Example for tribe Miqo'te populace #1 in zone 193 ocn0Battle02:
///   "pplStd_ocn0Btl02_01@0C100"
fn generate_npc_actor_name(
    class_name: &str,
    zone_name: &str,
    actor_number: u32,
    zone_id: u32,
    priv_level: u32,
    in_private_area: bool,
) -> String {
    fn lowercase_first(s: &str) -> String {
        let mut c = s.chars();
        match c.next() {
            Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
            None => String::new(),
        }
    }
    fn replace_all(s: &str, subs: &[(&str, &str)]) -> String {
        let mut out = s.to_string();
        for (a, b) in subs {
            out = out.replace(a, b);
        }
        out
    }
    let class_short = replace_all(
        class_name,
        &[
            ("Populace", "Ppl"),
            ("Monster", "Mon"),
            ("Crowd", "Crd"),
            ("MapObj", "Map"),
            ("Object", "Obj"),
            ("Retainer", "Rtn"),
            ("Standard", "Std"),
        ],
    );
    let mut zone_short = replace_all(
        zone_name,
        &[
            ("Field", "Fld"),
            ("Dungeon", "Dgn"),
            ("Town", "Twn"),
            ("Battle", "Btl"),
            ("Test", "Tes"),
            ("Event", "Evt"),
            ("Ship", "Shp"),
            ("Office", "Ofc"),
        ],
    );
    // Private-area spawns replace the zone segment's last char with
    // 'P' (pmeteor Actor.cs:521-523) — e.g. "sea0Twn01" → "sea0Twn0P".
    // The client binds the actor to the private layout through this
    // marker plus the priv-level digits in the name suffix.
    if in_private_area && !zone_short.is_empty() {
        zone_short.pop();
        zone_short.push('P');
    }
    let class_lower = lowercase_first(&class_short);
    let zone_lower = lowercase_first(&zone_short);
    // Truncate class to fit under 20 chars combined; mirrors Meteor's
    // `className.Substring(0, 20 - zoneName.Length)`.
    let max_class_len = 20usize.saturating_sub(zone_lower.len());
    let class_trunc: String = class_lower.chars().take(max_class_len).collect();
    // Base-63 is Meteor's custom alphabet. For actor numbers <= 62 we
    // emit a 2-char zero-padded decimal string, which matches what
    // Meteor's `pplStd_ocn0Btl02_01@0C100` capture shows for actor #1.
    // Above 62 we fall back to decimal — the server doesn't spawn enough
    // NPCs per zone today for that path to matter.
    let num_str = if actor_number < 100 {
        format!("{:02}", actor_number)
    } else {
        format!("{}", actor_number)
    };
    format!(
        "{}_{}_{}@{:03X}{:02X}",
        class_trunc, zone_lower, num_str, zone_id, priv_level
    )
}

/// Public entry for the retainer-spawn path
/// (`processor::apply_spawn_my_retainer`). Wraps `push_npc_spawn` so
/// the processor can build a session-targeted spawn bundle for a
/// session-private retainer without taking a hard dep on the private
/// helper. `priv_level=0` matches a root-zone spawn (retainers always
/// spawn in the player's current zone, never in a private area
/// instance).
pub fn build_retainer_spawn_bundle(
    character: &crate::actor::Character,
    zone_name: &str,
) -> Vec<common::subpacket::SubPacket> {
    let mut out = Vec::new();
    push_npc_spawn(&mut out, character, zone_name, 0, false, None, None, None);
    out
}

/// Radius (yalms) of the continuous actor-streaming scan around the
/// player. pmeteor `Player.SendInstanceUpdate` scans
/// `GetActorsAroundActor(this, 50)`; at 50 NPCs (the Gridania chocobo
/// lender) popped in only up close and fields looked empty, so the stream
/// reaches twice as far. Open-world monsters are removed again past
/// [`MONSTER_DESPAWN_RADIUS`], so their number on the client stays bounded.
pub(crate) const INSTANCE_STREAM_RADIUS: f32 = 100.0;

/// Whether a quest ENPC update (0x0136 SetEventStatus + 0x00E3 quest
/// graphic) for `npc` must wait: the client has not been sent the actor
/// (`listed` false) and it is beyond the streaming radius, so it can't
/// have spawned it. The 1.23b client crashes on those packets for an actor
/// it doesn't have (launcher #71: the Paglth'an approach trigger, 430
/// yalms off, right on the 171 -> 174 seam). When the actor streams in,
/// `send_instance_update` sends it with the quest override applied.
pub(crate) fn enpc_update_must_wait(
    listed: bool,
    player_xz: (f32, f32),
    npc_xz: (f32, f32),
) -> bool {
    let (dx, dz) = (npc_xz.0 - player_xz.0, npc_xz.1 - player_xz.1);
    !listed && (dx * dx + dz * dz).sqrt() > INSTANCE_STREAM_RADIUS
}

/// What `send_instance_update` gathers under the zone lock: actors to spawn,
/// actors gone out of range, the player's position and region, the zone
/// name, and players who came into or left range.
/// `(zone_id, unique_id)` of a quest-only gathering point -> the
/// `(quest_id, sequence)` steps it is open on.
type GatherQuestGates = HashMap<(u32, String), Vec<(u32, u32)>>;

type StreamScan = (
    Vec<u32>,
    Vec<u32>,
    Option<Vector3>,
    u32,
    String,
    Vec<u32>,
    Vec<u32>,
);

/// Radius of `send_zone_in_bundle`'s warp-time neighbour scan: pmeteor's
/// 50, keeping warp bundles the size the client is known to take. The
/// instance stream fills in the rest on the first position update.
pub(crate) const ZONE_IN_BUNDLE_RADIUS: f32 = 50.0;

/// An open-world monster the client has is removed from it (0x00CB, this
/// client only) once it is this far from the player — the streaming
/// radius plus a margin so an actor near the edge doesn't flicker.
pub(crate) const MONSTER_DESPAWN_RADIUS: f32 = 130.0;

/// A town NPC the client has is removed from it (0x00CB, this client
/// only) once it is this far from the player: the streaming radius plus
/// a margin so one at the edge doesn't flicker. Without it a walk through
/// Ul'dah, whose two seamless zones hold over 400 NPCs, left the client
/// holding every NPC it had passed (about 200 by the Gold Court), and a
/// cutscene started there found no room for its cast: Man308's pE01
/// faded to black and never played (#494).
pub(crate) const POPULACE_DESPAWN_RADIUS: f32 = 110.0;

/// Quest cast a player's quests are done with leaves their client once
/// they are this far from it, so it doesn't vanish mid-scene or under
/// their nose. Within it the NPC stays until they walk off.
pub(crate) const QUEST_CAST_LEAVE_RADIUS: f32 = 20.0;

/// Actor-number bit that marks a content-script-spawned actor.
/// Content spawn appliers set bit 18 in the composite actor id
/// (`SpawnBattleNpcById` = 0x40000|id, `SpawnActor` = 0x60000|suffix)
/// while base-zone populace use small actor-numbers (1, 2, 3, …).
/// garlemald keeps ALL actors in the parent zone's single `core` pool
/// (see the project_garlemald_seq005_b1 note — a separate pool empties
/// the combat-AI arena), so this bit is how the wire-side fan-outs
/// (`send_zone_in_bundle`'s keep-predicate, `send_instance_update`'s
/// content arm) emulate pmeteor's per-Area actor pool: inside a content
/// instance only content-band actors are streamed. (Garlemald #28/#46.)
pub(crate) const CONTENT_ACTOR_BAND_BIT: u32 = 0x0004_0000;

/// `0x00CE SetActorPosition` spawn_type that makes the 1.23b client
/// complete zone-in INSTANTLY: a 0x00CE carrying 0x16 (with
/// `isZoningPlayer = 0`) makes the client treat the arrival as
/// in-place — it emits RX 0x0007 zone-in-complete immediately instead
/// of waiting on a scene reload that a same-resident-geometry warp can
/// never finish (the 0x00E2-armed scheduled reload of
/// captures/issue28-rca/03-decomp-reload.md; the escort recipe sends
/// no 0x00E2 at all). Wire-proven precedent: the man0l1 same-map
/// escort (commit bcfc0aa); now also the same-seamless-family public
/// warp path in `apply_do_zone_change`. (Garlemald-Server #46.)
pub(crate) const SPAWN_TYPE_INSTANT_ZONE_IN: u16 = 0x16;

/// pmeteor's content-group index: `0x3000_0000_0000_0000 | counter`
/// (WorldManager.cs:1077) — high nibble 0x3 is the content-group
/// bitfield marker the client uses to pick the group index table;
/// counter is a per-process sequence starting at 1. Garlemald only
/// ever runs one content group per session (the tutorial flows), so
/// counter is hard-coded to 1 — the same value the pre-warp trio in
/// `PacketProcessor` emits, which matters: the zone-in re-send below
/// must address the SAME group or the client registers a second one.
pub(crate) const CONTENT_GROUP_INDEX: u64 = 0x3000_0000_0000_0001;

/// C# Group.cs:49 — `ContentGroup_SimpleContentGroup24B = 30006`, the
/// GroupHeader type_id pmeteor sends for a content director's group
/// (byte-verified vs captures/pmeteor-quest/20260426-160210-gridania-
/// manual3 line 31878).
pub(crate) const GROUP_TYPE_CONTENT_GROUP: u32 = 30006;

/// Build the CONTENT group trio — GroupHeader (0x017C) + Begin
/// (0x017D) + the 12-byte-stride content-members X08 (0x0183) + End
/// (0x017E) — for [`CONTENT_GROUP_INDEX`] / type
/// [`GROUP_TYPE_CONTENT_GROUP`]. Shared shape between the pre-warp
/// emission in `PacketProcessor::apply_do_zone_change_content` (which
/// registers the group ahead of the director kick) and the zone-in
/// bundle's post-warp RE-send (MeteorReborn Player.cs:625-629:
/// `currentContentGroup.SendGroupPackets` then
/// `currentParty.SendGroupPackets` inside SendZoneInPackets — the
/// content trio rides EVERY content-warp zone-in bundle, not just the
/// pre-warp burst). Subpackets are returned untargeted; callers stamp
/// `target_id` before sending (world-server proxy drops untargeted
/// subpackets). (Garlemald-Server #46.)
pub(crate) fn build_content_group_trio(
    player_actor_id: u32,
    location_code: u64,
    sequence_id: u64,
    members: &[tx::groups::GroupMember],
) -> Vec<common::subpacket::SubPacket> {
    let mut offset = 0usize;
    vec![
        tx::groups::build_group_header(
            player_actor_id,
            location_code,
            sequence_id,
            CONTENT_GROUP_INDEX,
            GROUP_TYPE_CONTENT_GROUP,
            -1,
            "",
            members.len() as u32,
        ),
        tx::groups::build_group_members_begin(
            player_actor_id,
            location_code,
            sequence_id,
            CONTENT_GROUP_INDEX,
            members.len() as u32,
        ),
        tx::groups::build_content_members_x08(
            player_actor_id,
            location_code,
            sequence_id,
            members,
            &mut offset,
        ),
        tx::groups::build_group_members_end(
            player_actor_id,
            location_code,
            sequence_id,
            CONTENT_GROUP_INDEX,
        ),
    ]
}

/// Snapshot the receiving player's quest-driven ENPC overlay states:
/// `actor_class_id → QuestEnpc` across every active quest's current
/// ENPC set. A spawned/streamed actor whose class is in this map is a
/// quest ENPC the player's journal already has explicit talk/emote/push
/// enables and a quest-graphic marker for, so the spawn bundle should
/// carry that state rather than the actor-class defaults — this is what
/// lets a trigger enabled by a far-away `onStateChange` still arrive
/// enabled when the player finally walks into streaming range (e.g.
/// man0l1's Zephyr Gate), keeps a quest-disabled trigger (man0l1's
/// ECHO_EXIT before its sequence) silent, and puts the quest form +
/// journal marker on an ENPC the moment it spawns (Baderon streaming in
/// from the seamless partner zone, Isaudorel at login). (#46.)
///
/// Quest offers count too: an offer's giver or walk-in trigger (Man308's
/// Gold Court push) gets its enable from the offer broadcast at zone-in,
/// which the client drops for an actor it hasn't spawned yet. Without the
/// offer here, a trigger that streamed in later (or came in a 175 login
/// bundle as a 209 partner actor) arrived at its class default, push off,
/// and never fired until a relog near it (#521). A taken quest's own
/// state wins over an offer on the same NPC, as in `refresh_quest_offers`,
/// unless the offer goes ahead of it (`Character::offer_shows_at`).
fn quest_enpc_overrides(
    character: &crate::actor::Character,
) -> HashMap<u32, crate::actor::quest::QuestEnpc> {
    let mut map: HashMap<u32, crate::actor::quest::QuestEnpc> = character
        .quest_offers
        .iter()
        .map(|(class_id, (_, enpc))| (*class_id, *enpc))
        .collect();
    // Several quests on one NPC: all of them, merged (#716), unless a story
    // offer goes ahead of them there (#725).
    for quest in character.quest_journal.slots.iter().flatten() {
        for class_id in quest.state.current.keys() {
            if character.offer_shows_at(*class_id) {
                continue;
            }
            if let Some(merged) = character.quest_journal.merged_enpc(*class_id) {
                map.insert(*class_id, merged);
            }
        }
    }
    map
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn push_npc_spawn(
    subpackets: &mut Vec<common::subpacket::SubPacket>,
    character: &crate::actor::Character,
    zone_name: &str,
    priv_level: u32,
    in_private_area: bool,
    // Lua engine for the per-class `init()` bind tail (pmeteor
    // `Npc.CreateScriptBindPacket` parity); `None` falls back to the
    // populace-shaped default.
    lua: Option<&std::sync::Arc<crate::lua::LuaEngine>>,
    // Registry kind of the actor, when known. `Some(BattleNpc)` /
    // `Some(Ally)` means the actor went through the REAL BattleNpc
    // pipeline (stats, state_mainSkill, battleSave populated) and gets
    // the forced 0x13 render bits + the `npcWork/hate` tail; `None`
    // keeps the legacy populace-pipeline behavior (bit-2 mask for
    // `/Monster/` class paths). hateType itself is 1 (passive white)
    // for everyone at spawn — see the spawn_hate_type note below.
    battle_kind: Option<crate::runtime::actor_registry::ActorKindTag>,
    // The receiving player's quest state for this actor, when it is a
    // current quest ENPC or quest-offer NPC for them (the owning quest's
    // `quest:SetENpc(..)` state, see `quest_enpc_overrides`). Its talk /
    // emote / push enables win over the defaults in the one SetEventStatus
    // set the spawn sends, and its quest graphic goes at the end. `None`
    // for plain populace / objects: talk / emote on, each push condition
    // at its actor-class `isEnabled` default (disabled for quest triggers).
    quest_enpc: Option<&crate::actor::quest::QuestEnpc>,
) {
    let actor_id = character.base.actor_id;
    // Meteor's `Actor.CreateNamePacket` (Map Server/Actors/Actor.cs:153)
    // branches on `customDisplayName`:
    //   * customDisplayName != null     → emit (displayNameId=0, name=custom)
    //   * displayNameId in {0, 0xFFFFFFFF} or customDisplayName != null
    //                                   → emit custom (possibly "")
    //   * otherwise                     → emit (displayNameId, "") so the
    //                                     client looks the name up in
    //                                     its localized string table.
    // Our `display_name()` helper falls back to `actor_name` when there is
    // no custom name, which sent garbage like "_npc@00001" as the custom
    // override and made the client ignore the valid displayNameId. For
    // NPCs with a valid displayNameId and no custom name we must emit an
    // empty custom string so the client pulls the name from its table.
    let custom_display_name = character.base.custom_display_name.clone();
    let display_name_id = character.base.display_name_id;
    let (packet_name_id, packet_name) = if !custom_display_name.is_empty() {
        (0u32, custom_display_name.clone())
    } else {
        (display_name_id, String::new())
    };
    let position = character.base.position();
    let rotation = character.base.rotation;
    let state = character.base.current_main_state as u8;
    let model_id = character.chara.model_id;
    let appearance_ids = character.chara.appearance_ids;
    // Meteor stashes the seed's animationId into `currentSubState.motionPack`
    // (Npc.cs:79), which CreateSubStatePacket then writes at offset 0x06.
    // We don't have a separate SubState struct; the animation_id lives on
    // CharaState directly. Truncate to u16 to match the wire (the Meteor
    // table values 1000..1109 all fit). Missing this was the reason NPCs
    // rendered in their T-pose instead of their populace motion loop.
    let motion_pack = character.chara.animation_id as u16;
    // Meteor lowercases the class-path parent segments before sending
    // (`/chara/npc/populace/PopulaceStandard` — only the final class
    // name keeps its CamelCase). The 1.x `require` path is case-
    // sensitive, so sending `/Chara/Npc/...` makes the client's script
    // loader fail and the NPC never renders.
    let class_path_lower = lowercase_class_path(&character.base.class_path);
    let class_name = character.base.class_name.clone();
    let actor_class_id = character.chara.actor_class_id;
    // Derive the actor_number from the composite id
    // `(4<<28 | zone<<19 | num&0x7FFFF)` set by `Npc::new`.
    let actor_number = actor_id & 0x7FFFF;
    let zone_id = character.base.zone_id;
    let actor_name = generate_npc_actor_name(
        &class_name,
        zone_name,
        actor_number,
        zone_id,
        priv_level,
        in_private_area,
    );

    // pmeteor `Npc.CreateScriptBindPacket`: a fixed 7-param prefix
    // followed by the class's own `init()` returns — DoorStandard needs
    // `(false, false, 0, 0, 0, 0)` (the trailing ints feed the client's
    // push-trigger-box init), PopulaceStandard `(false, false, 0, 0)`.
    // The old universal populace-shaped tail made every door's
    // `initForEvent` error client-side (40000 dialog → kicked to login)
    // the moment a quest enabled its event condition.
    // `DoorServer` doors and barriers take their own unique script's
    // `init`: it carries the background object they move (pmeteor
    // `CreateScriptBindPacket` resolves the unique script first). A
    // dungeon copy's gate also carries its current state in the trailing
    // `isOpen` (`crate::dungeon_gates`). Other map objects keep the base
    // class tail (`DoorStandard`'s trailing ints are its trigger box).
    let map_object_init = if class_name == "DoorServer" {
        lua.and_then(|l| l.call_unique_npc_init(zone_name, &class_name, &character.base.unique_id))
            .map(|mut tail| {
                if let Some(open) = crate::dungeon_gates::is_open(actor_id)
                    && let Some(last) = tail.get_mut(6)
                {
                    *last = if open {
                        common::luaparam::LuaParam::True
                    } else {
                        common::luaparam::LuaParam::False
                    };
                }
                tail
            })
    } else {
        None
    };
    // `DoorServer` objects without a `server_eventnpc_mapobj` row bind to
    // the layout and instance ids their `init` returns.
    let (mapobj_layout_id, mapobj_instance_id) = match (
        character.base.mapobj_layout_id,
        character.base.mapobj_instance_id,
        map_object_init.as_deref(),
    ) {
        (0, 0, Some([_, _, _, _, layout, instance, ..])) if class_name == "DoorServer" => {
            match (layout, instance) {
                (common::luaparam::LuaParam::Int32(l), common::luaparam::LuaParam::Int32(i)) => {
                    (*l as u32, *i as u32)
                }
                _ => (0, 0),
            }
        }
        (l, i, _) => (l, i),
    };
    let script_bind_params = {
        let mut p = vec![
            common::luaparam::LuaParam::String(class_path_lower.clone()),
            common::luaparam::LuaParam::False,
            common::luaparam::LuaParam::False,
            common::luaparam::LuaParam::False,
            common::luaparam::LuaParam::False,
            common::luaparam::LuaParam::False,
            common::luaparam::LuaParam::Int32(actor_class_id as i32),
        ];
        match map_object_init
            .clone()
            .or_else(|| lua.and_then(|l| l.call_npc_init(&class_path_lower, actor_class_id)))
        {
            Some(tail) if !tail.is_empty() => p.extend(tail),
            // Monster classes without a base script (most open-world
            // families) take the tail every shipped `*Standard` monster
            // script returns — `WolfStandard`, `ChigoeLesserStandard`,
            // `LemmingStandard`, … are all `(true, true, 10, 0, 1, true,
            // false ×7, 0)`. The populace tail below crashes the client
            // the moment such a monster streams in (RaiseException in
            // DepictionJudge).
            _ if class_path_lower.contains("/monster/") => {
                use common::luaparam::LuaParam;
                p.extend([
                    LuaParam::True,
                    LuaParam::True,
                    LuaParam::Int32(10),
                    LuaParam::Int32(0),
                ]);
                p.extend([LuaParam::Int32(1), LuaParam::True]);
                p.extend(std::iter::repeat_n(LuaParam::False, 7));
                p.push(LuaParam::Int32(0));
            }
            _ => {
                p.extend([
                    common::luaparam::LuaParam::False,
                    common::luaparam::LuaParam::False,
                    common::luaparam::LuaParam::Int32(0),
                    common::luaparam::LuaParam::Int32(0),
                ]);
            }
        }
        p
    };

    let is_monster = class_path_lower.contains("/monster/");

    // Meteor's `Npc.CreateAddActorPacket()` hardcodes flag=8 (see
    // Map Server/Actors/Chara/Npc/Npc.cs:162). Passing 0 here — as
    // Area/Director/WorldMaster do — made the client route the
    // AddActor through the non-actor slot path and mis-bucket every
    // following NPC subpacket. The previous zero-flag port is the
    // last-known crash source after Now-Loading with a single
    // populace spawn bundle: strip just the ActorInstantiate and
    // the client survived, add it back with flag=0 and Wine dies.
    subpackets.push(tx::actor::build_add_actor(actor_id, 8));
    // Meteor's `Actor.GetSpawnPackets` (Actor.cs:321-333) emits
    // `GetEventConditionPackets()` immediately after `AddActor`, before
    // `Speed`/`Position`. Without these writes, a later
    // `KickEventPacket(conditionName)` is ignored by the 1.23b client —
    // for the 3 Limsa-opening monsters that means their
    // `noticeEvent` trigger fires unbound and the client tunnels an
    // error EventStart that we have no handler for, surfacing as
    // "An error has occurred" popups on zone-in.
    subpackets.extend(tx::actor_events::build_event_condition_packets(
        actor_id,
        &character.base.event_conditions,
    ));
    subpackets.push(tx::actor::build_set_actor_speed_default(actor_id));
    // Meteor's `Npc.GetSpawnPackets` (Actors/Chara/Npc/Npc.cs:210)
    // passes `CreateSpawnPositonPacket(0x0)` — spawn type `FADEIN`,
    // meaning the actor has always been in the zone and should
    // fade in place with full capsule collider attached. The prior
    // port used `0x1` (PLAYERWAKE), which is a warp-in animation
    // intended for the player's own avatar; under that spawn type
    // the client skips the collider init path for the actor so the
    // player walks right through the NPC. SPAWNTYPE constants live
    // in `SetActorPositionPacket.cs:34-41`.
    subpackets.push(tx::actor::build_set_actor_position(
        actor_id,
        actor_id as i32,
        position.x,
        position.y,
        position.z,
        rotation,
        0x0,
        false,
    ));
    if mapobj_layout_id != 0 && mapobj_instance_id != 0 {
        // MapObj actor (door/gate) — Meteor's `Npc.GetSpawnPackets` sends
        // `SetActorBGProperties` INSTEAD of an appearance packet, binding
        // the actor to a background layout object whose mesh + collision
        // are baked into the zone (e.g. man0u0's closed doors that seal
        // the Merchant Strip's north/south/east exits). Wire order per
        // `SetActorBGPropertiesPacket.cs`: instanceId first, layoutId
        // second.
        subpackets.push(tx::actor::build_set_actor_bg_properties(
            actor_id,
            mapobj_instance_id,
            mapobj_layout_id,
        ));
    } else {
        subpackets.push(tx::actor::build_set_actor_appearance(
            actor_id,
            model_id,
            &appearance_ids,
        ));
    }
    let _ = display_name_id;
    subpackets.push(tx::actor::build_set_actor_name(
        actor_id,
        packet_name_id,
        &packet_name,
    ));
    subpackets.push(tx::actor::build_set_actor_state(actor_id, state, 0));
    subpackets.push(tx::actor::build_set_actor_sub_state(
        actor_id,
        0,
        0,
        0,
        0,
        0,
        motion_pack,
    ));
    subpackets.push(tx::actor::build_set_actor_status_all(actor_id, &[0u16; 20]));
    subpackets.push(tx::actor::build_set_actor_icon(
        actor_id,
        crate::gm_tags::icon(actor_id),
    ));
    subpackets.push(tx::actor::build_set_actor_is_zoning(actor_id, false));
    subpackets.push(tx::actor::build_actor_instantiate(
        actor_id,
        0,
        0x3040,
        &actor_name,
        &class_name,
        &script_bind_params,
    ));
    // Meteor's `Session.UpdateInstance` fires `GetInitPackets()` for each
    // new actor immediately after the spawn bundle (DataObjects/
    // Session.cs:161). For populace NPCs that init dump is a series of
    // `SetActorProperty` (0x0137) writes to `charaWork.property[i]` for
    // every non-zero bit of `actorClass.propertyFlags`, plus baseline
    // HP/MP/TP and state_mainSkill. Without those writes the 1.x client
    // keeps the actor's nameplate hidden and treats it as non-collidable
    // regardless of what SetActorName carries. Populace class 1000438
    // has propertyFlags = 0x13 (bits 0/1/4) — bit 1 is the nameplate
    // flag; without it the server's valid displayNameId never surfaces.
    //
    // Monster-path actors (class 2205403 jellyfish / 2290001/2 fighter
    // openings etc.) ship `propertyFlags = 0x17` — populace bits plus
    // bit 2 (PROPERTY_TARGETABLE / solid-collision). When we spawn them
    // through the populace pipeline (no BattleNpc stat backing), the
    // client's `DepictionJudge:judgeNameplate()` takes its BattleNpc-
    // aware branch on bit 2 and then tries to compare numbers against
    // fields that a real BattleNpc spawn would populate — but we only
    // sent populace init state. Observed error dump (2026-04-21):
    //   attempt to compare number with nil
    //   01>DepictionJudge:judgeNameplate() [?:900]
    //     program => CharaBaseClass:_onUpdateWork() [?:5685]
    // Masking bit 2 off for populace-pipeline `/monster/` actors routes
    // the client through the populace nameplate path and suppresses the
    // "An error has occurred" popups. For REAL-pipeline BattleNpc/Ally
    // spawns the mask is now LIFTED (round 3, 2026-07-02): retail
    // shutdown-day screenshots + tutorial videos prove the overhead HP
    // gauge exists and rides the bit-2 battle nameplate branch. The
    // 2026-06-11 A/B crash ("attempt to index field 'parameterTemp'
    // (a nil value)" in NpcBaseClass:_onUpdateWork) that justified the
    // unconditional mask was mis-attributed to bit 2 itself — the init
    // tail of that era typed state_mainSkillLevel as a BYTE where the
    // wire type is SHORT, corrupting the work-struct parse (fixed
    // together with this change in `build_npc_property_init`). If a
    // live retest still crashes, the next retail-shape delta to try is
    // dropping `charaWork.parameterTemp.tp` from the mob init (retail
    // omits it for mobs; garlemald and pmeteor send it).
    // (Garlemald-Server #28/#46, round 3.)
    use crate::runtime::actor_registry::ActorKindTag;
    let is_real_battle_npc = matches!(
        battle_kind,
        Some(ActorKindTag::BattleNpc) | Some(ActorKindTag::Ally)
    );
    let property_flags = if is_monster {
        // A real-pipeline BattleNpc/Ally (spawned via SpawnBattleNpcById) MUST
        // carry the FULL battle nameplate/render bits 0x17 (charaWork.
        // property[0]/[1]/[2]/[4]): bit 1 is the targetable-nameplate flag and
        // bit 2 gates the client's BATTLE nameplate branch — without it the
        // 1.x client keeps the actor on the populace nameplate path and the
        // overhead HP gauge never initializes (only a degenerate sliver of the
        // gauge element renders when hateType flips restyle the plate).
        // Retail 1.23b screenshots + pcaps show the gauge on engaged mobs, so
        // bit 2 must ship (round-3 nameplate RCA, 2026-07-02). The earlier
        // "bit 2 crashes NpcBase:_onUpdateWork" A/B (2026-06-11) was
        // mis-attributed: the crash rode the then-malformed init tail
        // (state_mainSkillLevel typed byte instead of short — fixed together
        // with this change in `build_npc_property_init`). The gamedata table
        // has DUPLICATE classPath rows at propertyFlags 0 and 0x17 and content
        // pools sometimes resolve the pf=0 variant (man0l1's escort: Chigoe
        // 2205603 + FighterAlly 2290007), so the bits are forced here.
        // Populace-pipeline `/monster/` actors (no battle-stat backing) keep
        // bit 2 masked as before. (Garlemald-Server #46, round 3.)
        if is_real_battle_npc {
            character.chara.property_flags | 0x17
        } else {
            character.chara.property_flags & !(1u32 << 2)
        }
    } else {
        character.chara.property_flags
    };
    let hp = character.chara.hp.max(0) as u16;
    let hp_max = character.chara.max_hp.max(0) as u16;
    let mp = character.chara.mp.max(0) as u16;
    let mp_max = character.chara.max_mp.max(0) as u16;
    let tp = character.chara.tp;
    // hateType at spawn is 1 — passive white — for EVERY actor,
    // hostile BattleNpcs included. Round-2 decomp of the client's
    // DepictionJudge corrected two earlier premises:
    //
    //   * There is NO latch: `judgeNameplate` RE-RUNS on every
    //     WorkSync (`CharaBaseClass:_onUpdateWork`), so an engage-time
    //     `npcWork/hate` flip re-colors the nameplate live. The
    //     round-1 "non-retroactive latch" reading (which pushed 3 into
    //     the `/_init` dump) was wrong.
    //   * hateType drives nameplate COLOR only: 1 = white passive,
    //     2 = engaged orange (no party deref), 3 = red ONLY when the
    //     mob's party is the player party's occupancy group (0x0187
    //     claim) — ELSE the purple "claimed by another party" tint,
    //     which is exactly what the retest showed on unengaged
    //     spawn-3 hostiles. Retail spawns unengaged hostiles WHITE;
    //     the 2/3 transitions belong to the engage/claim path
    //     (`dispatcher.rs` BattleEvent arms), not the spawn tables.
    //   * The overhead HP gauge exists in 1.23b (retail screenshots;
    //     the round-2 "RET 0x8 stub" claim was disproven) and belongs
    //     to the bit-2 battle nameplate branch (see the property_flags
    //     note above) — hateType still only styles the plate; fill
    //     comes from charaWork battle state client-side.
    //
    // One value feeds both the `/_init` dump and the `npcWork/hate`
    // tail below. (Garlemald-Server #46, round 3.)
    let spawn_hate_type: u8 = 1;
    let npc_init = tx::actor::build_npc_property_init(
        actor_id,
        property_flags,
        hp,
        hp_max,
        mp,
        mp_max,
        tp,
        spawn_hate_type,
        character.chara.level.max(1) as u16,
        character.chara.push_command,
    );
    subpackets.extend(npc_init);

    // SetEventStatus enable-flags for every condition the spawn bundle
    // just registered. Mirrors Meteor's `Session.UpdateInstance` order:
    // `GetSpawnPackets()` (which is where EventConditionPackets lived) →
    // `GetInitPackets()` → `GetSetEventStatusPackets()` (Session.cs:159-161).
    // The condition packets alone register the trigger client-side (radius,
    // condition name, etc.) but it stays *disabled* until a SetEventStatus
    // says otherwise — so without these the 1.x client never fires
    // `EventStart(eventType=2, owner=npc, eventName="pushDefault")` when the
    // player walks into the circle, and proximity-driven cinematics like
    // `man0g0::onPush(YDA)` never reach the player.
    //
    // talk / emote / notice match Meteor's `(talkEnabled=true,
    // emoteEnabled=true, noticeEnabled=true)`. Push is `push_enabled`:
    // `Some(b)` when this actor is a current quest ENPC
    // for the receiving player (so a stream-after-enable trigger arrives in
    // the state the quest already chose), otherwise `None` so each push
    // condition falls back to its actor-class `isEnabled` default (disabled
    // for quest triggers). A later `quest:SetENpc(...)` broadcast still
    // overrides for already-streamed actors.
    //
    // A quest ENPC gets this set once, with its quest enables, not the
    // defaults followed by a second override set: two SetEventStatus sets
    // and a quest graphic for one actor in one zone-in bundle were on the
    // wire at the launcher #71 crash (#601).
    let (talk_enabled, emote_enabled, push_enabled) = match quest_enpc {
        Some(e) => (
            e.is_talk_enabled,
            e.is_emote_enabled,
            Some(e.is_push_enabled),
        ),
        None => (
            crate::packets::send::actor::NPC_SPAWN_TALK_ENABLED,
            crate::packets::send::actor::NPC_SPAWN_EMOTE_ENABLED,
            None,
        ),
    };
    subpackets.extend(crate::packets::send::build_actor_event_status_packets(
        actor_id,
        &character.base.event_conditions,
        talk_enabled,
        emote_enabled,
        push_enabled,
        crate::packets::send::actor::NPC_SPAWN_NOTICE_ENABLED,
    ));

    // BattleNpc `/npcWork/hate` tail is load-bearing — omitting it
    // for monster-path actors Wine-hard-crashes on zone-in (confirmed
    // 2026-04-21) — so the EMISSION stays for every monster-path /
    // real-BattleNpc actor. The VALUE is the same passive 1 as the
    // `/_init` dump (see the spawn_hate_type note above): unengaged
    // hostiles are white in retail, and the judge re-runs on every
    // WorkSync, so the engage-time `npcWork/hate` flips
    // (`dispatcher.rs` Engage → 2/3, Disengage → 1) re-color live.
    // See `build_npc_hate_type_packet` for the corrected value table.
    // (Garlemald-Server #46, round 2.)
    if is_monster || is_real_battle_npc {
        subpackets.push(tx::actor::build_npc_hate_type_packet(
            actor_id,
            spawn_hate_type,
        ));
    }

    // The quest graphic (journal / map marker) for a quest ENPC, once.
    if let Some(e) = quest_enpc {
        subpackets.push(crate::packets::send::build_set_actor_quest_graphic(
            actor_id,
            e.quest_flag_type,
        ));
    }
}

/// The spawn bundle for ANOTHER player, as this client sees them: Meteor
/// `Player.GetSpawnPackets` for a requester who isn't the player (no
/// 0x132 command registrations, no achievements, no inventory) plus the
/// battle-state `/_init`. Two deliberate differences from Meteor:
/// - SetActorPosition targets the actor's own id with spawn type 0
///   (FADEIN), as every NPC spawn does here. Meteor sent target 0 and
///   type 1 (PLAYERWAKE, the own-avatar inn wake-up); -1 is reserved
///   for the receiving player's OWN avatar.
/// - The ScriptBind is Meteor's non-self Player_work list:
///   `[classPath, false, false, false, false, false, true]`.
pub(crate) fn push_other_player_spawn(
    subpackets: &mut Vec<common::subpacket::SubPacket>,
    character: &crate::actor::Character,
) {
    let actor_id = character.base.actor_id;
    let position = character.base.position();
    let chara = &character.chara;
    // A job has its base class's level: levels are kept per class only.
    let active = chara.class.max(0) as usize;
    let level = character
        .battle_save
        .skill_level
        .get(active)
        .copied()
        .unwrap_or(1)
        .max(1) as u16;
    subpackets.extend([
        tx::actor::build_add_actor(actor_id, 8),
        if chara.mount_state != 0 {
            // ChocoboRideCommand / PopulaceChocoboLender riding speeds.
            tx::actor::build_set_actor_speed(actor_id, 0.0, 5.0, 10.0, 10.0)
        } else {
            tx::actor::build_set_actor_speed_default(actor_id)
        },
        tx::actor::build_set_actor_position(
            actor_id,
            actor_id as i32,
            position.x,
            position.y,
            position.z,
            character.base.rotation,
            0,
            false,
        ),
        tx::actor::build_set_actor_appearance(actor_id, chara.model_id, &chara.appearance_ids),
        tx::actor::build_set_actor_name_sexed(
            actor_id,
            character.base.display_name_id,
            character.base.display_name(),
            crate::gamedata::tribe_is_female(chara.tribe),
        ),
        tx::handshake::build_0xf(actor_id),
        tx::actor::build_set_actor_state(actor_id, character.base.current_main_state as u8, 0),
        tx::actor::build_set_actor_sub_state(actor_id, 0, 0, 0, 0, 0, 0),
        tx::actor::build_set_actor_status_all(actor_id, &[0u16; 20]),
        tx::actor::build_set_actor_icon(actor_id, crate::gm_tags::icon(actor_id)),
        tx::actor::build_set_actor_is_zoning(actor_id, false),
    ]);
    // Meteor's `CreatePlayerRelatedPackets` order: grand company,
    // title, job, then the mount the player is riding.
    if chara.gc_current != 0 {
        subpackets.push(tx::player::build_set_grand_company(
            actor_id,
            chara.gc_current,
            chara.gc_rank_limsa,
            chara.gc_rank_gridania,
            chara.gc_rank_uldah,
        ));
    }
    if chara.current_title != 0 {
        subpackets.push(tx::player::build_set_player_title(
            actor_id,
            chara.current_title,
        ));
    }
    if chara.current_job != 0 {
        subpackets.push(tx::player::build_set_current_job(
            actor_id,
            chara.current_job as u32,
        ));
    }
    match chara.mount_state {
        1 => subpackets.push(tx::player::build_set_current_mount_chocobo(
            actor_id,
            chara.chocobo_appearance,
            chara.rental_expire_time,
            chara.rental_min_left,
        )),
        2 => subpackets.push(tx::player::build_set_current_mount_goobbue(actor_id, 1)),
        _ => {}
    }
    use common::luaparam::LuaParam;
    subpackets.push(tx::actor::build_actor_instantiate(
        actor_id,
        0,
        0x3040,
        &format!("_pc{:08}", actor_id),
        "Player",
        &[
            LuaParam::String("/Chara/Player/Player_work".to_string()),
            LuaParam::False,
            LuaParam::False,
            LuaParam::False,
            LuaParam::False,
            LuaParam::False,
            LuaParam::True,
        ],
    ));
    subpackets.extend(tx::actor::build_other_player_property_init(
        actor_id,
        chara.hp.max(0) as u16,
        chara.max_hp.max(0) as u16,
        chara.mp.max(0) as u16,
        chara.max_mp.max(0) as u16,
        chara.tp,
        active as u8,
        level,
    ));
}

/// Outcome of a single `seamless_check` call. Describes what, if anything,
/// the player's position change triggered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeamlessResult {
    /// Inside the main zone-1 box, not near a boundary — nothing to do.
    InsideZoneOne,
    /// Inside the main zone-2 box, not near a boundary — nothing to do.
    InsideZoneTwo,
    /// The player crossed into a zone they weren't tracked in — we fired
    /// a seamless zone change. The `u32` is the new primary zone id.
    ZoneChanged(u32),
    /// Player entered the merge strip; a secondary zone was merged in.
    /// The `u32` is the merged (secondary) zone id.
    ZoneMerged(u32),
    /// Position isn't inside any boundary — fully inside a single zone.
    None,
}

/// Metadata carried alongside a live gather-node actor. Keyed by
/// `(zone_id, unique_id)` on [`WorldManager::gather_node_metadata`]
/// so `DummyCommand.lua` can resolve "the node the player clicked"
/// back to its template id + harvest action without baking those
/// fields onto the generic [`SpawnLocation`] / [`ActorClass`] shape.
///
/// The key mirrors how the spawner threads `unique_id` through from
/// seed → live actor (see `Npc::new(… seed.unique_id …)` in
/// `npc/spawner.rs`), so lookups from a targeted actor's
/// `(zone_id, unique_id)` resolve in one map read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GatherNodeMetadata {
    pub harvest_node_id: u32,
    pub harvest_type: u32,
}

/// Top-level zone + session registry.
/// Server-global world tunables sourced from `[world]` in `map.toml`,
/// emitted verbatim in the zone-in bundle. Defaults reproduce the prior
/// hardcoded values (weather 1 = clear); Dalamud follows each player's
/// story unless `dalamud_by_story` is off.
#[derive(Debug, Clone, Copy)]
pub struct WorldSettings {
    pub dalamud_phase: i8,
    pub dalamud_by_story: bool,
    pub weather_id: u16,
    pub weather_transition: u16,
}

impl Default for WorldSettings {
    fn default() -> Self {
        Self {
            dalamud_phase: 0,
            dalamud_by_story: true,
            weather_id: 1,
            weather_transition: 1,
        }
    }
}

/// Weather transition when the sky changes in place (as `!worldend`).
const WEATHER_FADE: u16 = 5;
/// `SetMusic` mode 0x02, EFFECT_CROSSFADE (pmeteor `SetMusicPacket`).
const MUSIC_CROSSFADE: u16 = 0x02;

pub struct WorldManager {
    /// Server-global world tunables (Dalamud phase, weather) from config.
    world_settings: WorldSettings,
    /// Weather every zone shows in place of `world_settings.weather_id`
    /// while an event holds it (0 = none), e.g. `!worldend`'s Dalamud sky.
    weather_override: std::sync::atomic::AtomicU16,
    /// Seasonal events running at the last `refresh_seasonal_looks`.
    seasonal_running: std::sync::Mutex<Option<Vec<String>>>,
    /// Special event work 9 at the last `refresh_special_event_work`.
    special_event_work: std::sync::Mutex<Option<u16>>,
    /// Player-to-player trades in progress (#914).
    pub trades: std::sync::Mutex<crate::trade::TradeManager>,

    zones: RwLock<HashMap<u32, Arc<RwLock<Zone>>>>,

    /// Named entrance points (`server_zones_spawnlocations`) keyed by id.
    zone_entrances: RwLock<HashMap<u32, ZoneEntrance>>,

    /// Seamless boundary boxes keyed by region id.
    seamless_boundaries: RwLock<HashMap<u32, Vec<SeamlessBoundary>>>,

    /// Per-gather-spawn metadata keyed by `(zone_id, unique_id)`. Lets
    /// runtime code resolve a targeted actor (via its own
    /// `unique_id`) to the `(harvest_node_id, harvest_type)` pair it
    /// was seeded with without plumbing those fields through the
    /// generic spawn pipeline.
    gather_node_metadata: RwLock<HashMap<(u32, String), GatherNodeMetadata>>,

    /// Reverse index `live actor_id → (zone_id, unique_id)` for the
    /// spawned gather-node actors. The metadata map above is keyed by
    /// `(zone_id, unique_id)` because those are the identity fields a
    /// seed carries at boot, but a player's *current target* is an
    /// `actor_id` (the client's `SetTarget`/`checkedActorId`). The
    /// generic spawner assigns that composite id late (running actor
    /// counter), so it can't be derived from the seed — instead the
    /// spawn pass calls [`WorldManager::note_gather_node_actor`] once it
    /// knows the id, letting the harvest-command dispatch turn "the node
    /// the player clicked" into the `(zoneId, uniqueId)` key
    /// `GetGatherNodeMetadata` needs. Only gather-node spawns land here
    /// (the note method no-ops for any `(zone_id, unique_id)` absent from
    /// `gather_node_metadata`), so BattleNpc/populace ids never pollute
    /// this map.
    gather_node_actors: RwLock<HashMap<u32, (u32, String)>>,

    /// Quest-only gathering points (`server_gather_node_quests`), keyed by
    /// `(zone_id, unique_id)`: the `(quest_id, sequence)` steps a player must
    /// be on to see and use the point. A point not listed is for everyone.
    gather_node_quest_gates: RwLock<GatherQuestGates>,

    /// Gathering points that were picked clean, by live actor id, with
    /// the unix time they come back. A resting point is left out of the
    /// zone-in bundle and the spawn stream, so clients drop it until the
    /// time passes and streaming brings it back. A std lock: the spawn
    /// filters read it while holding a session snapshot.
    gather_nodes_resting: std::sync::RwLock<HashMap<u32, u64>>,

    /// Gathering points one player used up, keyed by `(point actor id,
    /// player actor id)`, with the unix time the point comes back for
    /// that player. Only that player loses the point; everyone else
    /// still sees it and can gather there.
    gather_nodes_resting_for: std::sync::RwLock<HashMap<(u32, u32), u64>>,

    /// Player state indexed by session id — zone membership, player
    /// position snapshot, etc. Updated by movement handlers.
    sessions: RwLock<HashMap<u32, Session>>,

    /// Live socket handles. Used by packet dispatchers to fan outbound
    /// SubPackets to the right clients.
    clients: RwLock<HashMap<u32, ClientHandle>>,
}

impl WorldManager {
    pub fn new() -> Self {
        Self {
            world_settings: WorldSettings::default(),
            weather_override: std::sync::atomic::AtomicU16::new(0),
            seasonal_running: std::sync::Mutex::new(None),
            trades: std::sync::Mutex::new(crate::trade::TradeManager::new()),
            special_event_work: std::sync::Mutex::new(None),
            zones: RwLock::new(HashMap::new()),
            zone_entrances: RwLock::new(HashMap::new()),
            seamless_boundaries: RwLock::new(HashMap::new()),
            gather_node_metadata: RwLock::new(HashMap::new()),
            gather_node_actors: RwLock::new(HashMap::new()),
            gather_node_quest_gates: RwLock::new(HashMap::new()),
            gather_nodes_resting: std::sync::RwLock::new(HashMap::new()),
            gather_nodes_resting_for: std::sync::RwLock::new(HashMap::new()),
            sessions: RwLock::new(HashMap::new()),
            clients: RwLock::new(HashMap::new()),
        }
    }

    /// Override the server-global world tunables (Dalamud phase, weather)
    /// from `[world]` in `map.toml`. Consumed once at boot in `lib::run`.
    pub fn with_world_settings(mut self, settings: WorldSettings) -> Self {
        self.world_settings = settings;
        self
    }

    /// The weather players get when they arrive in a zone.
    pub fn weather_id(&self) -> u16 {
        match self
            .weather_override
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            0 => self.world_settings.weather_id,
            w => w,
        }
    }

    /// The weather players get in `zone_id`: a held sky (`!worldend`)
    /// first, then a running seasonal event's weather for the zone
    /// (`settings/events.toml`), then the configured weather.
    pub fn zone_weather(&self, zone_id: u32) -> u16 {
        match self
            .weather_override
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            0 => crate::seasonal::zone_look(zone_id)
                .0
                .unwrap_or(self.world_settings.weather_id),
            w => w,
        }
    }

    /// Hold every zone at `weather` (or `None` to go back to the
    /// configured weather); returns the weather now in force.
    pub fn set_weather_override(&self, weather: Option<u16>) -> u16 {
        self.weather_override
            .store(weather.unwrap_or(0), std::sync::atomic::Ordering::Relaxed);
        self.weather_id()
    }

    /// Resolve a gather node's `(harvest_node_id, harvest_type)` from
    /// the live actor's `(zone_id, unique_id)` key. Returns `None` if
    /// the targeted actor is not a gather-node spawn (or gather spawns
    /// weren't loaded at boot).
    pub async fn gather_metadata(
        &self,
        zone_id: u32,
        unique_id: &str,
    ) -> Option<GatherNodeMetadata> {
        self.gather_node_metadata
            .read()
            .await
            .get(&(zone_id, unique_id.to_string()))
            .copied()
    }

    #[cfg(test)]
    pub(crate) async fn gather_metadata_count(&self) -> usize {
        self.gather_node_metadata.read().await.len()
    }

    /// Record that the live actor `actor_id` is the gather node seeded as
    /// `(zone_id, unique_id)`. No-op unless that pair is a known gather
    /// node (present in `gather_node_metadata`), so the generic spawn
    /// pass can call this for *every* actor it materialises and only the
    /// real gather nodes are indexed. Called from the boot spawner once
    /// the composite actor id is assigned.
    pub async fn note_gather_node_actor(&self, actor_id: u32, zone_id: u32, unique_id: &str) {
        let is_gather_node = self
            .gather_node_metadata
            .read()
            .await
            .contains_key(&(zone_id, unique_id.to_string()));
        if is_gather_node {
            self.gather_node_actors
                .write()
                .await
                .insert(actor_id, (zone_id, unique_id.to_string()));
        }
    }

    /// Resolve a live gather-node actor id back to the `(zone_id,
    /// unique_id)` key `GetGatherNodeMetadata` is addressed by. Returns
    /// `None` when the actor isn't a gather-node spawn (or gather spawns
    /// weren't loaded). This is the bridge from "the actor the player
    /// clicked/targeted" to the per-node harvest template.
    pub async fn gather_node_identity(&self, actor_id: u32) -> Option<(u32, String)> {
        self.gather_node_actors.read().await.get(&actor_id).cloned()
    }

    /// Live gathering points that are quest-only and closed to a player
    /// holding these `(quest_id, sequence)` steps: they stay out of that
    /// player's world, and the harvest commands skip them.
    pub async fn quest_hidden_gather_nodes(&self, held: &[(u32, u32)]) -> HashSet<u32> {
        let gates = self.gather_node_quest_gates.read().await;
        if gates.is_empty() {
            return HashSet::new();
        }
        self.gather_node_actors
            .read()
            .await
            .iter()
            .filter(|(_, key)| {
                gates
                    .get(*key)
                    .is_some_and(|gate| !crate::gathering::quest_gate_open(gate, held))
            })
            .map(|(id, _)| *id)
            .collect()
    }

    /// [`Self::quest_hidden_gather_nodes`] for a live player, read from
    /// their quest journal.
    pub async fn quest_hidden_gather_nodes_for(
        &self,
        registry: &ActorRegistry,
        player_id: u32,
    ) -> HashSet<u32> {
        if self.gather_node_quest_gates.read().await.is_empty() {
            return HashSet::new();
        }
        let held = match registry.get(player_id).await {
            Some(h) => crate::gathering::held_quest_steps(&h.character.read().await.quest_journal),
            None => Vec::new(),
        };
        self.quest_hidden_gather_nodes(&held).await
    }

    /// Live actor ids of the gathering points in `zone_id`.
    pub async fn gather_node_actors_in_zone(&self, zone_id: u32) -> Vec<u32> {
        self.gather_node_actors
            .read()
            .await
            .iter()
            .filter(|(_, (z, _))| *z == zone_id)
            .map(|(id, _)| *id)
            .collect()
    }

    /// The live actor id of the gather node seeded as `(zone_id, unique_id)`.
    pub async fn gather_node_actor_id(&self, zone_id: u32, unique_id: &str) -> Option<u32> {
        self.gather_node_actors
            .read()
            .await
            .iter()
            .find(|(_, (z, u))| *z == zone_id && u == unique_id)
            .map(|(id, _)| *id)
    }

    /// Take a picked-clean gathering point out of the world for `secs`
    /// seconds: every client that has it drops it now, and the spawn
    /// paths skip it until the time is up.
    pub async fn rest_gather_node(&self, actor_id: u32, secs: u32) {
        let now = common::utils::unix_timestamp() as u64;
        let until = now + secs as u64;
        if let Ok(mut m) = self.gather_nodes_resting.write() {
            m.retain(|_, t| *t > now);
            m.insert(actor_id, until);
        }
        self.forget_actor_for_all_sessions(actor_id).await;
    }

    /// Whether a gathering point is resting (picked clean, not back yet).
    pub fn is_gather_node_resting(&self, actor_id: u32) -> bool {
        let now = common::utils::unix_timestamp() as u64;
        self.gather_nodes_resting
            .read()
            .map(|m| m.get(&actor_id).is_some_and(|t| *t > now))
            .unwrap_or(false)
    }

    /// Take a gathering point out of one player's world for `secs`
    /// seconds: that player's client drops it now and the spawn paths
    /// skip it for that player until the time is up. Other players keep
    /// it. Returns whether the session had the point spawned (and so was
    /// sent a RemoveActor).
    pub async fn rest_gather_node_for_player(
        &self,
        actor_id: u32,
        player_id: u32,
        session_id: u32,
        secs: u32,
    ) -> bool {
        let now = common::utils::unix_timestamp() as u64;
        self.rest_gather_node_for_player_at(actor_id, player_id, now + secs as u64, now);
        let had = {
            let mut sessions = self.sessions.write().await;
            sessions
                .get_mut(&session_id)
                .is_some_and(|s| s.actor_instance_list.remove(&actor_id))
        };
        if had && let Some(client) = self.client(session_id).await {
            let mut sub = crate::packets::send::actor::build_remove_actor(actor_id);
            sub.set_target_id(session_id);
            client.send_bytes(sub.to_bytes()).await;
        }
        had
    }

    fn rest_gather_node_for_player_at(&self, actor_id: u32, player_id: u32, until: u64, now: u64) {
        if let Ok(mut m) = self.gather_nodes_resting_for.write() {
            m.retain(|_, t| *t > now);
            m.insert((actor_id, player_id), until);
        }
    }

    /// Whether a gathering point is out of `player_id`'s world: picked
    /// clean for everyone, or used up by this player and not back yet.
    pub fn is_gather_node_resting_for(&self, actor_id: u32, player_id: u32) -> bool {
        let now = common::utils::unix_timestamp() as u64;
        self.is_gather_node_resting(actor_id)
            || self.is_gather_node_resting_for_player_at(actor_id, player_id, now)
    }

    fn is_gather_node_resting_for_player_at(
        &self,
        actor_id: u32,
        player_id: u32,
        now: u64,
    ) -> bool {
        self.gather_nodes_resting_for
            .read()
            .map(|m| m.get(&(actor_id, player_id)).is_some_and(|t| *t > now))
            .unwrap_or(false)
    }

    // -----------------------------------------------------------------
    // Boot-time loaders — pull from DB, populate in-memory registries.
    // -----------------------------------------------------------------

    /// Full boot-time zone load — port of
    /// `WorldManager.LoadZoneList + LoadZoneEntranceList + LoadSeamlessBoundryList`.
    pub async fn load_from_database(
        &self,
        db: &Database,
        server_ip: &str,
        server_port: u16,
    ) -> Result<()> {
        tracing::info!(server_ip, server_port, "world boot-load starting");
        // 1. Zones
        let zone_rows = db.load_zones(server_ip, server_port).await?;
        tracing::info!(count = zone_rows.len(), "zones fetched from DB");
        for row in zone_rows {
            self.install_zone(row).await;
        }
        // 2. Private areas — attach to already-loaded zones.
        let private_area_rows = db.load_private_areas().await?;
        tracing::info!(count = private_area_rows.len(), "private areas fetched");
        for row in private_area_rows {
            self.install_private_area(row).await;
        }
        // 3. Zone entrances.
        let entrances = db.load_zone_entrances().await?;
        tracing::info!(count = entrances.len(), "zone entrances loaded");
        *self.zone_entrances.write().await = entrances;
        // 4. Seamless boundaries.
        let seamless = db.load_seamless_boundaries().await?;
        let total: usize = seamless.values().map(|v| v.len()).sum();
        tracing::info!(
            regions = seamless.len(),
            boundaries = total,
            "seamless boundaries loaded"
        );
        *self.seamless_boundaries.write().await = seamless;
        // 5. NPC spawn locations — one row per static actor seeded into
        // a zone (or a private area inside that zone). Without this the
        // phase-3 `spawn_all_actors` pass sees an empty seed list on
        // every zone and no NPCs are ever instantiated, which is what
        // we were hitting on Asdf-shape logins (`npc spawn pass
        // complete count=0` in map-server.log even though
        // `SELECT COUNT(*) FROM server_spawn_locations` returned 999).
        let spawn_rows = db.load_npc_spawn_locations().await?;
        let spawn_total = spawn_rows.len();
        let mut attached = 0usize;
        let mut missing_zone = 0usize;
        for row in spawn_rows {
            let Some(zone_arc) = self.zone(row.zone_id).await else {
                missing_zone += 1;
                continue;
            };
            let mut z = zone_arc.write().await;
            if z.add_spawn_location(row).is_ok() {
                attached += 1;
            }
        }
        tracing::info!(
            fetched = spawn_total,
            attached,
            missing_zone,
            "npc spawn locations loaded"
        );
        // 6. Gather-node spawns. Treated as regular NPC seeds so the
        // existing phase-3 spawner materialises them with no extra
        // code path; the `(harvest_node_id, harvest_type)` pair is
        // stashed on `WorldManager` keyed by `(zone_id, unique_id)`
        // for DummyCommand.lua to look up later.
        let gather_rows = db.load_gather_node_spawns().await?;
        let gather_total = gather_rows.len();
        let mut gather_attached = 0usize;
        let mut gather_missing_zone = 0usize;
        let mut gather_invalid_type = 0usize;
        {
            let mut meta = self.gather_node_metadata.write().await;
            meta.clear();
            let mut quest_gates = self.gather_node_quest_gates.write().await;
            quest_gates.clear();
            for row in gather_rows {
                if !crate::gathering::is_valid_harvest_type(row.harvest_type) {
                    gather_invalid_type += 1;
                    continue;
                }
                let Some(zone_arc) = self.zone(row.zone_id).await else {
                    gather_missing_zone += 1;
                    continue;
                };
                let seed = crate::zone::SpawnLocation::new(
                    row.actor_class_id,
                    row.unique_id.clone(),
                    row.zone_id,
                    row.private_area_name.clone(),
                    row.private_area_level.max(0) as u32,
                    row.position.0,
                    row.position.1,
                    row.position.2,
                    row.rotation,
                    0,
                    0,
                );
                let mut z = zone_arc.write().await;
                if z.add_spawn_location(seed).is_ok() {
                    if !row.quest_gates.is_empty() {
                        quest_gates.insert((row.zone_id, row.unique_id.clone()), row.quest_gates);
                    }
                    meta.insert(
                        (row.zone_id, row.unique_id),
                        GatherNodeMetadata {
                            harvest_node_id: row.harvest_node_id,
                            harvest_type: row.harvest_type,
                        },
                    );
                    gather_attached += 1;
                }
            }
        }
        tracing::info!(
            fetched = gather_total,
            attached = gather_attached,
            missing_zone = gather_missing_zone,
            invalid_harvest_type = gather_invalid_type,
            "gather-node spawns loaded"
        );
        tracing::info!("world boot-load complete");
        Ok(())
    }

    async fn install_zone(&self, row: ZoneRow) {
        tracing::debug!(
            id = row.id,
            name = %row.zone_name,
            region = row.region_id,
            navmesh = row.load_nav_mesh,
            "installing zone"
        );
        let navmesh_loader = if row.load_nav_mesh {
            Some(&StubNavmeshLoader as &dyn crate::zone::navmesh::NavmeshLoader)
        } else {
            None
        };
        let zone = Zone::new(
            row.id,
            row.zone_name,
            row.region_id,
            row.class_path,
            row.bgm_day,
            row.bgm_night,
            row.bgm_battle,
            row.is_isolated,
            row.is_inn,
            row.can_ride_chocobo,
            row.can_stealth,
            row.is_instance_raid,
            navmesh_loader,
        );
        self.register_zone(zone).await;
    }

    async fn install_private_area(&self, row: PrivateAreaRow) {
        let Some(parent_arc) = self.zone(row.parent_zone_id).await else {
            tracing::warn!(
                parent = row.parent_zone_id,
                name = %row.private_area_name,
                "private area references missing parent zone"
            );
            return;
        };
        let (zone_name, region_id, is_isolated, is_inn, can_ride_chocobo, can_stealth) = {
            let parent = parent_arc.read().await;
            (
                parent.core.zone_name.clone(),
                parent.core.region_id,
                parent.core.is_isolated,
                parent.core.is_inn,
                parent.core.can_ride_chocobo,
                parent.core.can_stealth,
            )
        };
        let pa = PrivateArea::new(
            row.parent_zone_id,
            zone_name,
            region_id,
            row.id,
            row.class_name,
            row.private_area_name,
            row.private_area_type,
            row.bgm_day,
            row.bgm_night,
            row.bgm_battle,
            is_isolated,
            is_inn,
            can_ride_chocobo,
            can_stealth,
        );
        let mut parent = parent_arc.write().await;
        parent.add_private_area(pa);
    }

    // -----------------------------------------------------------------
    // Zone registry
    // -----------------------------------------------------------------

    /// Register (or replace) a zone. Called once per zone during startup.
    pub async fn register_zone(&self, zone: Zone) {
        let id = zone.core.actor_id;
        self.zones
            .write()
            .await
            .insert(id, Arc::new(RwLock::new(zone)));
    }

    pub async fn zone(&self, zone_id: u32) -> Option<Arc<RwLock<Zone>>> {
        self.zones.read().await.get(&zone_id).cloned()
    }

    /// Snapshot of all zone ids — used by the game ticker.
    pub async fn zone_ids(&self) -> Vec<u32> {
        self.zones.read().await.keys().copied().collect()
    }

    pub async fn zone_count(&self) -> usize {
        self.zones.read().await.len()
    }

    // -----------------------------------------------------------------
    // Zone entrances + seamless boundaries
    // -----------------------------------------------------------------

    pub async fn zone_entrance(&self, id: u32) -> Option<ZoneEntrance> {
        self.zone_entrances.read().await.get(&id).cloned()
    }

    /// Returns every boundary for `region_id`. Empty if the region has
    /// none.
    pub async fn seamless_boundaries_for(&self, region_id: u32) -> Vec<SeamlessBoundary> {
        self.seamless_boundaries
            .read()
            .await
            .get(&region_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Register a single seamless boundary row. Production rows load in
    /// bulk via `load_from_database`; this is the piecemeal entry the
    /// integration tests use to stand up a two-zone seam.
    pub(crate) async fn register_seamless_boundary(&self, boundary: SeamlessBoundary) {
        self.seamless_boundaries
            .write()
            .await
            .entry(boundary.region_id)
            .or_default()
            .push(boundary);
    }

    /// Seamless partner zones of `zone_id` in `region_id` — every zone
    /// paired with it by a boundary row (rows pair `zone_id_1` /
    /// `zone_id_2`). A seamless pair shares ONE world coordinate space
    /// (Limsa: the player roams 230 `sea0Town01a` while the Drowning
    /// Wench population — Baderon et al. — is seeded in 133
    /// `sea0Town01`), so a partner zone's actors are addressable by the
    /// player's live XZ position directly, without a primary-zone flip.
    pub async fn seamless_partner_zones(&self, region_id: u32, zone_id: u32) -> Vec<u32> {
        let mut partners: Vec<u32> = Vec::new();
        for b in self.seamless_boundaries_for(region_id).await {
            let partner = if b.zone_id_1 == zone_id {
                b.zone_id_2
            } else if b.zone_id_2 == zone_id {
                b.zone_id_1
            } else {
                continue;
            };
            if partner != zone_id && !partners.contains(&partner) {
                partners.push(partner);
            }
        }
        partners
    }

    /// Scan the seamless-partner zones of (`region_id`, `zone_id`) for
    /// NPC/BattleNpc/Ally actors within [`INSTANCE_STREAM_RADIUS`] of
    /// the player's live position — the partner half of pmeteor's dual
    /// `zone` + `zone2` scan (Player.cs:2285-2288 `GetActorsAroundActor
    /// (this, 50)` on both). Both sides of a seamless pair share one
    /// world coordinate space, so an XZ point query in the partner core
    /// is well-defined. Returns `(actor_id, kind, partner_zone_name)`
    /// triples; the partner's `zone_name` rides along because the
    /// spawn's generated actor name embeds the OWNING zone's
    /// abbreviation (`generate_npc_actor_name`).
    async fn partner_zone_actors_around(
        &self,
        region_id: u32,
        zone_id: u32,
        position: Vector3,
    ) -> Vec<(u32, crate::zone::area::ActorKind, String)> {
        let mut out = Vec::new();
        for partner_zone_id in self.seamless_partner_zones(region_id, zone_id).await {
            let Some(partner_arc) = self.zone(partner_zone_id).await else {
                tracing::warn!(
                    zone = partner_zone_id,
                    "seamless partner zone not on this map server — stream scan skipped",
                );
                continue;
            };
            let partner = partner_arc.read().await;
            let partner_name = partner.core.zone_name.clone();
            for a in
                partner
                    .core
                    .actors_around_point(position.x, position.z, INSTANCE_STREAM_RADIUS)
            {
                // `actors_around_point` returns whole grid cells (up to
                // ~1.5x the radius); keep the exact radius so the actor
                // stays inside POPULACE_DESPAWN_RADIUS and isn't streamed
                // in and removed again every update.
                let (dx, dz) = (a.position.x - position.x, a.position.z - position.z);
                if dx * dx + dz * dz > INSTANCE_STREAM_RADIUS * INSTANCE_STREAM_RADIUS {
                    continue;
                }
                if !matches!(
                    a.kind,
                    crate::zone::area::ActorKind::Npc
                        | crate::zone::area::ActorKind::BattleNpc
                        | crate::zone::area::ActorKind::Ally
                ) {
                    continue;
                }
                out.push((a.actor_id, a.kind, partner_name.clone()));
            }
        }
        out
    }

    /// The partner-zone NPCs of `held` (the client's actor list) that are
    /// now past [`POPULACE_DESPAWN_RADIUS`] from `position`, to remove
    /// from the client like the player's own zone's far NPCs.
    async fn partner_zone_far_populace(
        &self,
        region_id: u32,
        zone_id: u32,
        position: Vector3,
        held: &std::collections::HashSet<u32>,
    ) -> Vec<u32> {
        let mut out = Vec::new();
        for partner_zone_id in self.seamless_partner_zones(region_id, zone_id).await {
            let Some(partner_arc) = self.zone(partner_zone_id).await else {
                continue;
            };
            let partner = partner_arc.read().await;
            out.extend(held.iter().copied().filter(|id| {
                (id & CONTENT_ACTOR_BAND_BIT) == 0
                    && partner.core.find_actor(*id).is_some_and(|a| {
                        let (dx, dz) = (a.position.x - position.x, a.position.z - position.z);
                        matches!(a.kind, crate::zone::area::ActorKind::Npc)
                            && dx * dx + dz * dz > POPULACE_DESPAWN_RADIUS * POPULACE_DESPAWN_RADIUS
                    })
            }));
        }
        out
    }

    // -----------------------------------------------------------------
    // Session + client registries
    // -----------------------------------------------------------------

    pub async fn upsert_session(&self, session: Session) {
        self.sessions.write().await.insert(session.id, session);
    }

    /// [`enpc_update_must_wait`] for this session: whether its client has
    /// been sent `npc_actor_id`.
    pub(crate) async fn enpc_update_must_wait(
        &self,
        session_id: u32,
        npc_actor_id: u32,
        player_xz: (f32, f32),
        npc_xz: (f32, f32),
    ) -> bool {
        let listed = self
            .sessions
            .read()
            .await
            .get(&session_id)
            .is_some_and(|s| s.actor_instance_list.contains(&npc_actor_id));
        enpc_update_must_wait(listed, player_xz, npc_xz)
    }

    /// Whether this session's zone-in bundle is parked behind the 0x00E2
    /// reload latch (`pending_zone_in`, same-region zone changes). Quest
    /// NPC updates sent in that window name destination actors the
    /// client has not spawned yet, and the client never finishes loading
    /// (Man0g1's Fane exit after Swethyna, #348). The bundle carries the
    /// quest NPC state itself (`push_npc_spawn`'s `quest_enpc` and the
    /// re-emission after the populace), and onStateChange runs again on
    /// RX 0x0007. The immediate wipe+0x10 recipe sends its bundle at
    /// once, so `reload_in_flight` alone does not hold updates back.
    pub async fn zone_in_deferred(&self, session_id: u32) -> bool {
        self.sessions
            .read()
            .await
            .get(&session_id)
            .is_some_and(|s| s.pending_zone_in.is_some())
    }

    /// Remember that a quest hid `actor_id` from this session's player
    /// (see `Session::hidden_actors`).
    pub async fn hide_actor_for_session(&self, session_id: u32, actor_id: u32) {
        if let Some(s) = self.sessions.write().await.get_mut(&session_id) {
            s.hidden_actors.insert(actor_id);
        }
    }

    /// Undo `hide_actor_for_session`: the next zone-in bundle or instance
    /// update sends the actor to the player again.
    pub async fn show_actor_for_session(&self, session_id: u32, actor_id: u32) {
        if let Some(s) = self.sessions.write().await.get_mut(&session_id) {
            s.hidden_actors.remove(&actor_id);
        }
    }

    /// Take seasonal-event NPCs whose event stopped off every client that
    /// has them (`seasonal::actor_hidden`). Turning an event on needs
    /// nothing here: proximity streaming picks its NPCs up.
    pub async fn remove_inactive_seasonal_actors(&self) -> usize {
        let gone: Vec<(u32, Vec<u32>)> = {
            let mut sessions = self.sessions.write().await;
            sessions
                .iter_mut()
                .filter_map(|(sid, s)| {
                    let ids: Vec<u32> = s
                        .actor_instance_list
                        .iter()
                        .copied()
                        .filter(|id| crate::seasonal::actor_hidden(*id))
                        .collect();
                    for id in &ids {
                        s.actor_instance_list.remove(id);
                    }
                    (!ids.is_empty()).then_some((*sid, ids))
                })
                .collect()
        };
        let mut n = 0;
        for (sid, ids) in gone {
            let Some(client) = self.client(sid).await else {
                continue;
            };
            for id in ids {
                // A decoration goes back to its layout state first: the
                // object keeps whatever schedule last ran on it.
                if crate::seasonal::is_show_hide(id) {
                    let mut sub = crate::packets::send::actor::build_play_bg_animation(id, "hide");
                    sub.set_target_id(sid);
                    client.send_bytes(sub.to_bytes()).await;
                }
                let mut sub = crate::packets::send::actor::build_remove_actor(id);
                sub.set_target_id(sid);
                client.send_bytes(sub.to_bytes()).await;
                n += 1;
            }
        }
        n
    }

    /// When the set of running seasonal events changed since the last
    /// call, send every player in a zone some event restyles
    /// (`[[<event>.zone]]`) the weather and music their zone now has
    /// (an event started or ended by date or by `!event`). Returns the
    /// number of players updated.
    pub async fn refresh_seasonal_looks(&self, registry: &ActorRegistry) -> usize {
        let running = crate::seasonal::running();
        {
            let mut last = self
                .seasonal_running
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match last.as_ref() {
                Some(prev) if *prev == running => return 0,
                // The first look at boot: zone-ins already carry it.
                None => {
                    *last = Some(running);
                    return 0;
                }
                _ => *last = Some(running),
            }
        }
        let mut n = 0;
        for s in self.all_sessions().await {
            if s.current_private_area_name.is_some()
                || !crate::seasonal::zone_has_look(s.current_zone_id)
            {
                continue;
            }
            let (Some(h), Some(client)) =
                (registry.by_session(s.id).await, self.client(s.id).await)
            else {
                continue;
            };
            let zone_music = match self.zone(s.current_zone_id).await {
                Some(z) => z.read().await.core.bgm_day,
                None => continue,
            };
            let music = s.music_choice.unwrap_or(
                crate::seasonal::zone_look(s.current_zone_id)
                    .1
                    .unwrap_or(zone_music),
            );
            let weather = self.zone_weather(s.current_zone_id);
            for mut sub in [
                tx::misc::build_set_weather(h.actor_id, weather, WEATHER_FADE),
                tx::misc::build_set_music(h.actor_id, music, MUSIC_CROSSFADE),
            ] {
                sub.set_target_id(s.id);
                client.send_bytes(sub.to_bytes()).await;
            }
            n += 1;
        }
        n
    }

    /// When the special event work 9 the running events give
    /// (`crate::seasonal::special_event_work`) changed since the last call,
    /// send it to every player in the world, so a player already logged in
    /// sees the change (the Atomos event's free camps in the Teleport menu)
    /// without a zone change. Login and zone-in carry the current value.
    /// Returns the number of players sent it.
    pub async fn refresh_special_event_work(&self, registry: &ActorRegistry) -> usize {
        let work = crate::seasonal::special_event_work();
        {
            let mut last = self
                .special_event_work
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            // The first call sends too (players who logged in before it got
            // the value of their login, which a `!event` may have changed).
            if *last == Some(work) {
                return 0;
            }
            *last = Some(work);
        }
        let mut n = 0;
        for s in self.all_sessions().await {
            let (Some(h), Some(client)) =
                (registry.by_session(s.id).await, self.client(s.id).await)
            else {
                continue;
            };
            let mut sub = tx::player::build_set_special_event_work(h.actor_id, work);
            sub.set_target_id(s.id);
            client.send_bytes(sub.to_bytes()).await;
            n += 1;
        }
        tracing::info!(work, players = n, "special event work sent");
        n
    }

    /// The Dalamud stage `session_id`'s sky shows: the one its last
    /// full zone-in worked out, else the world's `dalamud_phase`.
    pub async fn dalamud_stage_for(&self, session_id: u32) -> u8 {
        self.session(session_id)
            .await
            .and_then(|s| s.dalamud_stage)
            .unwrap_or(self.world_settings.dalamud_phase as u8)
    }

    /// Send `session_id` the Dalamud `stage` its story now earns
    /// (`crate::dalamud::stage_for_story`) when that changed, e.g. a main
    /// story quest just completed. Does nothing when `dalamud_by_story`
    /// is off.
    pub async fn refresh_dalamud_stage(&self, session_id: u32, actor_id: u32, stage: u8) {
        if !self.world_settings.dalamud_by_story {
            return;
        }
        {
            let mut sessions = self.sessions.write().await;
            let Some(s) = sessions.get_mut(&session_id) else {
                return;
            };
            if s.dalamud_stage == Some(stage) {
                return;
            }
            s.dalamud_stage = Some(stage);
        }
        if let Some(client) = self.client(session_id).await {
            let mut pkt = tx::misc::build_set_dalamud(actor_id, stage);
            pkt.set_target_id(session_id);
            client.send_bytes(pkt.to_bytes()).await;
        }
    }

    /// Keep (or with `None` drop) `session_id`'s `!setmusic` pick, in
    /// place so nothing else in the session is overwritten; the session
    /// after the change, or `None` when it has ended.
    pub async fn set_music_choice(&self, session_id: u32, choice: Option<u16>) -> Option<Session> {
        let mut sessions = self.sessions.write().await;
        let s = sessions.get_mut(&session_id)?;
        s.music_choice = choice;
        Some(s.clone())
    }

    /// The music `session`'s area plays on its own: a private area's
    /// track, else a running seasonal event's for the zone, else the
    /// zone's day music (0 when the zone isn't loaded).
    pub async fn area_music(&self, session: &Session) -> u16 {
        let Some(zone) = self.zone(session.current_zone_id).await else {
            return 0;
        };
        let z = zone.read().await;
        if let Some(name) = session.current_private_area_name.as_ref()
            && let Some(pa) = z.get_private_area(name, session.current_private_area_level)
        {
            return pa.core.bgm_day;
        }
        crate::seasonal::zone_look(session.current_zone_id)
            .1
            .unwrap_or(z.core.bgm_day)
    }

    /// What `session_id` hears when nothing scripted is playing: their
    /// `!setmusic` pick, else their area's own music.
    pub async fn own_music(&self, session_id: u32) -> Option<u16> {
        let s = self.session(session_id).await?;
        match s.music_choice {
            Some(m) => Some(m),
            None => Some(self.area_music(&s).await),
        }
    }

    pub async fn session(&self, id: u32) -> Option<Session> {
        self.sessions.read().await.get(&id).cloned()
    }

    /// A player leaving the world (session end): take their actor out of
    /// the zone grid — and its private area / merged partner zone — and
    /// remove them from every client that has them spawned. Without it a
    /// logged-off player stayed in the grid: broadcasts and range scans
    /// kept finding the ghost.
    pub async fn detach_player(&self, actor_id: u32, session_id: u32) {
        let Some(session) = self.session(session_id).await else {
            return;
        };
        let mut zones = vec![session.current_zone_id];
        zones.extend(session.merged_zone_id);
        for zone_id in zones {
            if let Some(zone_arc) = self.zone(zone_id).await {
                let mut z = zone_arc.write().await;
                let mut ob = crate::zone::outbox::AreaOutbox::new();
                z.core.remove_actor(actor_id, &mut ob);
                z.core.set_instance(actor_id, 0);
                if let Some(name) = &session.current_private_area_name
                    && let Some(pa) = z
                        .private_areas
                        .get_mut(name)
                        .and_then(|m| m.get_mut(&session.current_private_area_level))
                {
                    pa.core.remove_actor(actor_id, &mut ob);
                }
            }
        }
        let watchers: Vec<u32> = {
            let mut sessions = self.sessions.write().await;
            sessions
                .iter_mut()
                .filter_map(|(id, s)| s.known_players.remove(&actor_id).then_some(*id))
                .collect()
        };
        for watcher in watchers {
            if let Some(client) = self.client(watcher).await {
                let mut sub = crate::packets::send::actor::build_remove_actor(actor_id);
                sub.set_target_id(watcher);
                client.send_bytes(sub.to_bytes()).await;
            }
        }
    }

    pub async fn remove_session(&self, id: u32) -> Option<Session> {
        self.clients.write().await.remove(&id);
        self.sessions.write().await.remove(&id)
    }

    pub async fn register_client(&self, id: u32, handle: ClientHandle) {
        self.clients.write().await.insert(id, handle);
    }

    pub async fn client(&self, id: u32) -> Option<ClientHandle> {
        self.clients.read().await.get(&id).cloned()
    }

    pub async fn all_clients(&self) -> Vec<ClientHandle> {
        self.clients.read().await.values().cloned().collect()
    }

    /// Snapshot every active session. Used by tickers that need to
    /// walk per-player state once a frame (e.g. firing
    /// `onUpdate(tick, area)` on each player's active content
    /// script — B6 of the SEQ_005 unblock plan).
    pub async fn all_sessions(&self) -> Vec<Session> {
        self.sessions.read().await.values().cloned().collect()
    }

    // -----------------------------------------------------------------
    // Zone-change orchestration — port of WorldManager.DoZoneChange /
    // DoSeamlessZoneChange / MergeZones / SeamlessCheck.
    // -----------------------------------------------------------------

    /// Whole-cloth zone transition — removes the player from their old
    /// zone (if any), places them in the new one, updates their session
    /// state. Callers must follow this with `send_zone_in_bundle` once
    /// they are ready to fan the first-render packets to the client;
    /// `do_zone_change` only settles registries.
    pub async fn do_zone_change(
        &self,
        actor_id: u32,
        session_id: u32,
        destination_zone_id: u32,
        spawn: Vector3,
        rotation: f32,
    ) -> Result<()> {
        // Public-area path — convenience wrapper for callers that
        // don't deal with private-area routing.
        self.do_zone_change_with_private_area(
            actor_id,
            session_id,
            destination_zone_id,
            None,
            0,
            spawn,
            rotation,
        )
        .await
    }

    /// Cross-zone migration with optional private-area routing — port
    /// of C# `WorldManager.DoZoneChange(player, destZoneId,
    /// destinationPrivateArea, destinationPrivateAreaType, ...)`
    /// (Map Server/WorldManager.cs:855). When `private_area_name`
    /// is `Some`, route the actor into the matching `PrivateArea`
    /// sub-instance's `core` pool instead of the parent zone's
    /// `core`. The client never sees a dedicated "private area
    /// switch" packet — the SetMap (region + zone_id) is the same
    /// regardless; the differentiation is purely server-side actor
    /// visibility (the player's spawn-broadcast pool now contains
    /// only NPCs / other players in the same private-area instance).
    ///
    /// Falls back to the parent zone if the named private area
    /// doesn't exist on this server (logs at warn — quest sites
    /// reference replicas like `PrivateAreaMasterPast` which may
    /// not be installed for every zone).
    #[allow(clippy::too_many_arguments)]
    pub async fn do_zone_change_with_private_area(
        &self,
        actor_id: u32,
        session_id: u32,
        destination_zone_id: u32,
        private_area_name: Option<String>,
        private_area_level: u32,
        spawn: Vector3,
        rotation: f32,
    ) -> Result<()> {
        // Monster Mode ends at any zone change; the zone-in bundle then
        // draws the player's own body.
        crate::runtime::monster_mode::release_for_zone_change(actor_id).await;
        // 1. Look up the destination zone.
        let Some(dest_zone) = self.zone(destination_zone_id).await else {
            tracing::warn!(
                zone = destination_zone_id,
                "do_zone_change: destination not on this map server"
            );
            return Ok(());
        };

        // 2. Lock the session for updates + update its zone/dest fields.
        {
            let mut sessions = self.sessions.write().await;
            let session = sessions
                .entry(session_id)
                .or_insert_with(|| Session::new(session_id));
            session.is_updates_locked = true;
            let old_zone_id = session.current_zone_id;
            let old_private_area_name = session.current_private_area_name.clone();
            let old_private_area_level = session.current_private_area_level;
            session.current_zone_id = destination_zone_id;
            session.destination_zone_id = destination_zone_id;
            // A warp, teleport, Return or duty entry ends any seamless
            // merge: a latch kept from the old zone would let its boxes
            // pull the player out of where they land (#699, #711).
            session.merged_zone_id = None;
            session.destination_x = spawn.x;
            session.destination_y = spawn.y;
            session.destination_z = spawn.z;
            session.destination_rot = rotation;

            // 3. Detach from old area (parent zone OR old private
            //    area) if it changed. Mirrors C#'s
            //    `oldArea.RemoveActorFromZone(player)` where
            //    `oldArea` is whichever Area the player was in.
            let zone_changed = old_zone_id != 0 && old_zone_id != destination_zone_id;
            let private_area_changed = old_private_area_name != private_area_name
                || old_private_area_level != private_area_level;
            if zone_changed
                && let Some(old_zone) = self.zones.read().await.get(&old_zone_id).cloned()
            {
                let mut old = old_zone.write().await;
                let mut ob = crate::zone::outbox::AreaOutbox::new();
                if let Some(pa_name) = &old_private_area_name {
                    if let Some(pa) = old
                        .private_areas
                        .get_mut(pa_name)
                        .and_then(|m| m.get_mut(&old_private_area_level))
                    {
                        pa.core.remove_actor(actor_id, &mut ob);
                    }
                } else {
                    old.core.remove_actor(actor_id, &mut ob);
                }
            } else if !zone_changed && private_area_changed {
                // Same zone, different private-area routing — drop
                // from the old area within the same zone.
                let mut dest = dest_zone.write().await;
                let mut ob = crate::zone::outbox::AreaOutbox::new();
                if let Some(pa_name) = &old_private_area_name {
                    if let Some(pa) = dest
                        .private_areas
                        .get_mut(pa_name)
                        .and_then(|m| m.get_mut(&old_private_area_level))
                    {
                        pa.core.remove_actor(actor_id, &mut ob);
                    }
                } else {
                    dest.core.remove_actor(actor_id, &mut ob);
                }
            }

            // 4. Attach to new area — either parent `core` or the
            //    matching private area.
            let mut dest = dest_zone.write().await;
            let mut ob = crate::zone::outbox::AreaOutbox::new();
            let attached_to_private = if let Some(pa_name) = &private_area_name {
                if let Some(pa) = dest
                    .private_areas
                    .get_mut(pa_name)
                    .and_then(|m| m.get_mut(&private_area_level))
                {
                    pa.core.add_actor(
                        crate::zone::area::StoredActor {
                            actor_id,
                            kind: crate::zone::area::ActorKind::Player,
                            position: spawn,
                            grid: (0, 0),
                            is_alive: true,
                        },
                        &mut ob,
                    );
                    true
                } else {
                    tracing::warn!(
                        zone = destination_zone_id,
                        private_area = %pa_name,
                        level = private_area_level,
                        "do_zone_change: named private area not found, falling back to parent zone"
                    );
                    false
                }
            } else {
                false
            };
            if !attached_to_private {
                dest.core.add_actor(
                    crate::zone::area::StoredActor {
                        actor_id,
                        kind: crate::zone::area::ActorKind::Player,
                        position: spawn,
                        grid: (0, 0),
                        is_alive: true,
                    },
                    &mut ob,
                );
            }
            // Out of any content copy; `DoZoneChangeContent` re-tags its
            // player after this.
            dest.core.set_instance(actor_id, 0);

            // 5. Update session's private-area routing. `Some` only
            //    if we actually attached to a private area (so the
            //    fallback case clears it).
            if attached_to_private {
                session.current_private_area_name = private_area_name;
                session.current_private_area_level = private_area_level;
            } else {
                session.current_private_area_name = None;
                session.current_private_area_level = 0;
            }

            // Unlock updates.
            session.is_updates_locked = false;
        }
        Ok(())
    }

    /// Port of `Player.SendZoneInPackets(world, spawnType)`. This is the
    /// bundle the client waits on before leaving "Now loading…": zoning
    /// clear, music/weather/map, the player's self-spawn, an empty
    /// inventory bracket, and the `/_init` property flags. Without it the
    /// client has no way to know the server is done placing the actor.
    ///
    /// Inventory dump and area-master/director spawns are intentionally
    /// stubbed — the minimum viable login flow doesn't need them and they
    /// depend on plumbing that's still in progress (item_packages live on
    /// the `Player` shape, the registry only holds `Character`).
    pub async fn send_zone_in_bundle(
        &self,
        registry: &ActorRegistry,
        db: &crate::database::Database,
        lua: Option<&Arc<crate::lua::LuaEngine>>,
        session_id: u32,
        spawn_type: u16,
        commit_keep_list: bool,
    ) {
        // Counted as the bundle by the zone-in trace, apart from anything
        // else sent to the session while it loads (#585).
        // Boxed: the bundle's future is large, and wrapping it in place
        // doubled it on the caller's stack (a test thread overflowed).
        crate::zone_in_trace::bundle(
            session_id,
            Box::pin(self.send_zone_in_bundle_packets(
                registry,
                db,
                lua,
                session_id,
                spawn_type,
                commit_keep_list,
            )),
        )
        .await
    }

    // cap intentionally usize::MAX (disabled); >= kept for when it's lowered.
    #[allow(clippy::absurd_extreme_comparisons)]
    async fn send_zone_in_bundle_packets(
        &self,
        registry: &ActorRegistry,
        db: &crate::database::Database,
        // Lua engine for (a) the battle-command catalog (hotbar
        // `maxCommandRecastTime` resolution, #28 S3.1) and (b) the
        // per-class NPC `init()` returns that shape each NPC's
        // ActorInstantiate params (pmeteor `Npc.CreateScriptBindPacket`
        // parity). `None` (Lua-less test harnesses) emits 0-second
        // recast caps and the populace-shaped default bind tail.
        lua: Option<&Arc<crate::lua::LuaEngine>>,
        session_id: u32,
        spawn_type: u16,
        commit_keep_list: bool,
    ) {
        let catalogs: Option<&Arc<crate::lua::Catalogs>> = lua.map(|l| l.catalogs());
        // Every real zone-in (login, warp, duty, in-place content change)
        // starts unmerged; only the seamless paths, which never send this
        // bundle, keep a merge (#711).
        if let Some(s) = self.sessions.write().await.get_mut(&session_id) {
            s.merged_zone_id = None;
        }
        let Some(session) = self.session(session_id).await else {
            tracing::warn!(session = session_id, "send_zone_in_bundle: no session");
            return;
        };
        let Some(client) = self.client(session_id).await else {
            tracing::warn!(session = session_id, "send_zone_in_bundle: no client");
            return;
        };
        let Some(actor_handle) = registry.by_session(session_id).await else {
            tracing::warn!(session = session_id, "send_zone_in_bundle: no actor");
            return;
        };
        let Some(zone_arc) = self.zone(session.current_zone_id).await else {
            tracing::warn!(
                session = session_id,
                zone = session.current_zone_id,
                "send_zone_in_bundle: no zone",
            );
            return;
        };

        let actor_id = actor_handle.actor_id;
        // The zone-in ends any scene the client had open.
        crate::event::dispatcher::clear_event_awaiting_client(actor_id);
        // A paid rental kept through a relog puts the player back on the
        // bird (#987), only where riding is allowed: not in a town, a
        // private area or a duty copy. There the time keeps running and
        // the next zone-in that allows riding remounts.
        if may_ride_here(zone_arc.read().await.core.can_ride_chocobo, &session) {
            remount_kept_rental(&actor_handle).await;
        }
        let (
            actor_name,
            display_name_id,
            main_state,
            position,
            rotation,
            model_id,
            appearance_ids,
            hp,
            hp_max,
            mp,
            mp_max,
            tp,
            class_slot,
            tribe,
            guardian,
            birthday_day,
            birthday_month,
            initial_town,
            rest_bonus_exp_rate,
            current_job,
            login_director_actor_id,
            active_quests,
            hotbar,
        ) = {
            let c = actor_handle.character.read().await;
            // (slot, quest_actor_id) pairs for `playerWork.questScenario[N]`
            // emission inside the `/_init` bundle. Collected here so the
            // character lock can drop before the long packet-build below.
            let aq: Vec<(u32, u32)> = c
                .quest_journal
                .slots
                .iter()
                .enumerate()
                .filter_map(|(slot, q)| q.as_ref().map(|q| (slot as u32, q.actor_id)))
                .collect();
            (
                c.base.display_name().to_string(),
                c.base.display_name_id,
                c.base.current_main_state as u8,
                c.base.position(),
                c.base.rotation,
                c.chara.model_id,
                c.chara.appearance_ids,
                c.chara.hp.max(0) as u16,
                c.chara.max_hp.max(0) as u16,
                c.chara.mp.max(0) as u16,
                c.chara.max_mp.max(0) as u16,
                c.chara.tp,
                c.chara.class.max(0) as u8,
                c.chara.tribe,
                c.chara.guardian,
                c.chara.birthday_day,
                c.chara.birthday_month,
                c.chara.initial_town,
                c.chara.rest_bonus_exp_rate,
                c.chara.current_job,
                c.chara.login_director_actor_id,
                aq,
                c.chara.hotbar.clone(),
            )
        };
        // Active-class progression for the `/_init` dump. A job has its
        // base class's level and EXP (levels are kept per class only; the
        // job slots of battle_save are never filled), so this always reads
        // the class slot. Reading the job slot sent level 1 for every job.
        // battle_save is indexed by class id; the wire's `[class-1]`
        // shift happens inside the builder. Previously the bundle
        // hardcoded level 1 / 0 SP, so any EXP earned before a warp
        // rendered as a level-down at the next zone-in.
        let (active_level, active_skill_point) = {
            let c = actor_handle.character.read().await;
            let active = c.chara.class.max(0) as usize;
            (
                c.battle_save
                    .skill_level
                    .get(active)
                    .copied()
                    .unwrap_or(1)
                    .max(1) as u8,
                c.battle_save.skill_point.get(active).copied().unwrap_or(0),
            )
        };
        // #28 S3.1 — resolve the equipped hotbar into the pre-masked
        // `(slot0, command, maxRecast, recastEnd)` tuples the `/_init`
        // dump emits. Lobby creation stores RAW command ids, the equip
        // appliers store masked — `| 0xA0F00000` normalises both
        // (pmeteor `Database.LoadHotbar`). The recast cap comes from the
        // battle-command catalog; an unresolvable id ships cap 0 (no
        // spinner) rather than dropping the slot.
        let hotbar_props: Vec<(u16, u32, u16, u32)> = {
            let commands = catalogs.and_then(|c| c.battle_commands.read().ok());
            hotbar
                .iter()
                .filter(|e| e.command_id & 0xFFFF != 0)
                .map(|e| {
                    let raw = (e.command_id & 0xFFFF) as u16;
                    let max_recast_s = commands
                        .as_ref()
                        .and_then(|m| m.get(&raw))
                        .map(|c| c.max_recast_time_seconds as u16)
                        .unwrap_or(0);
                    (
                        e.hotbar_slot,
                        e.command_id | 0xA0F0_0000,
                        max_recast_s,
                        e.recast_time,
                    )
                })
                .collect()
        };
        // "Additional Actions n/m" for the Actions menu (#893).
        let other_class_abilities = {
            let c = actor_handle.character.read().await;
            let commands = catalogs.and_then(|c| c.battle_commands.read().ok());
            let owner = crate::runtime::action_bar::BarOwner {
                class: c.chara.class.max(0) as u8,
                job: c.chara.current_job as u8,
                skill_levels: &c.battle_save.skill_level,
            };
            let lookup = |id: u16| {
                commands.as_ref().and_then(|m| {
                    m.get(&id).map(|bc| crate::runtime::action_bar::ActionInfo {
                        job: bc.job,
                        level: bc.level,
                    })
                })
            };
            (
                crate::runtime::action_bar::other_class_count(&hotbar, &owner, lookup),
                crate::runtime::action_bar::other_class_cap(owner.level(), owner.job != 0),
            )
        };
        let has_login_director = login_director_actor_id != 0;
        let login_director_spec = session.login_director.clone();
        let pending_kick_event = session.pending_kick_event.clone();
        // Grand Company tuple — read cheap from CharaState after
        // the main destructure block, used downstream to conditionally
        // emit `SetGrandCompanyPacket` in the zone-in bundle.
        let (gc_current, gc_rank_limsa, gc_rank_gridania, gc_rank_uldah) = {
            let c = actor_handle.character.read().await;
            (
                c.chara.gc_current,
                c.chara.gc_rank_limsa,
                c.chara.gc_rank_gridania,
                c.chara.gc_rank_uldah,
            )
        };
        // Owned NPC linkshells with a pending/owned state — re-emitted as
        // `playerWork.npcLinkshellChat{Calling,Extra}[N]` below so the
        // flashing-pearl cue survives a relog (Garlemald-Server #46). Ids
        // are stored zero-based (the SetNpcLs apply path decremented).
        let npc_linkshells: Vec<(u16, bool, bool)> = {
            let c = actor_handle.character.read().await;
            c.chara
                .npc_linkshells
                .iter()
                .filter(|e| e.is_calling || e.is_extra)
                .map(|e| (e.npc_ls_id, e.is_calling, e.is_extra))
                .collect()
        };
        // Levequest journal slots — re-emitted in the `/_init` bundle so the
        // leve pane repopulates on relog. Filtered to non-empty, in-range
        // slots (client arrays: local[8], regional[16]). (Kodama parity.)
        let local_leves: Vec<(u16, u32)> = {
            let c = actor_handle.character.read().await;
            c.chara
                .guildleves_local
                .iter()
                .filter(|e| e.quest_id != 0 && e.slot < 8)
                .map(|e| (e.slot, e.quest_id))
                .collect()
        };
        let regional_leves: Vec<(u16, u16, bool, bool)> = {
            let c = actor_handle.character.read().await;
            c.chara
                .guildleves_regional
                .iter()
                .filter(|e| e.guildleve_id != 0 && e.slot < 16)
                .map(|e| (e.slot, e.guildleve_id, e.abandoned, e.completed))
                .collect()
        };
        // Equipped title — emitted as `SetPlayerTitle` in the bundle when
        // nonzero, so a persisted title survives relog. (Kodama parity.)
        let current_title = {
            let c = actor_handle.character.read().await;
            c.chara.current_title
        };
        let (zone_actor_id, region_id, bgm_day, zone_name, zone_class_path, zone_class_name) = {
            let z = zone_arc.read().await;
            (
                z.core.actor_id,
                z.core.region_id as u32,
                z.core.bgm_day,
                z.core.zone_name.clone(),
                z.core.class_path.clone(),
                z.core.class_name.clone(),
            )
        };

        // Private-area script bind — when the session is routed into a
        // private area, the area-master 0x00CC below must carry the
        // PRIVATE area's bind, not the parent zone's. pmeteor virtual-
        // dispatches `CurrentArea.GetSpawnPackets()` (Player.cs:644), so
        // a PrivateArea emits `PrivateArea.CreateScriptBindPacket`
        // (PrivateArea.cs:79) with `(privateAreaName, privateAreaType)`
        // in the param list — the 1.23b client's ONLY signal that it is
        // entering a private layout. Shipping the public Zone bind
        // instead is survivable when the destination's public variant is
        // loadable (sea0Town01a) and FATAL when the zone only exists as
        // the private flashback layout (sea0Town01 — the Hob → inn warp
        // crash, three live runs 2026-06-12; wire-confirmed: the fatal
        // bundle carried privateAreaName="" / type=-1 and the client
        // died mid-scene-mount, never sending zone-in-complete).
        struct PrivateAreaBind {
            class_path: String,
            class_name: String,
            area_name: String,
            area_level: u32,
            bgm_day: u16,
            is_inn: bool,
            can_ride_chocobo: bool,
            can_stealth: bool,
        }
        let private_area_bind: Option<PrivateAreaBind> = {
            let z = zone_arc.read().await;
            session.current_private_area_name.as_ref().and_then(|name| {
                z.get_private_area(name, session.current_private_area_level)
                    .map(|pa| PrivateAreaBind {
                        class_path: pa.core.class_path.clone(),
                        class_name: pa.core.class_name.clone(),
                        area_name: pa.private_area_name.clone(),
                        area_level: pa.private_area_level,
                        bgm_day: pa.core.bgm_day,
                        is_inn: pa.core.is_inn,
                        can_ride_chocobo: pa.core.can_ride_chocobo,
                        can_stealth: pa.core.can_stealth,
                    })
            })
        };
        // The private area's own music row (pmeteor sources the zone-in
        // BGM from `CurrentArea.bgmDay`, Player.cs:622 — the Past areas
        // play their own track, e.g. 40 vs the live town's 59).
        let bgm_day = private_area_bind
            .as_ref()
            .map(|b| b.bgm_day)
            .unwrap_or(bgm_day);
        // A running seasonal event's music for the public zone.
        let bgm_day = match crate::seasonal::zone_look(session.current_zone_id).1 {
            Some(m) if private_area_bind.is_none() => m,
            _ => bgm_day,
        };
        let zone_weather = self.zone_weather(session.current_zone_id);

        // SEQ-005 content-warp — ship the UNMODIFIED parent region.
        //
        // History: a same-zone `DoZoneChangeContent` (man0g01 stays in
        // fst0Battle03 / region 106) used to hang at "Now Loading", and a
        // high-16 "instance region" tag (106 | 0x10000) was added here to
        // force the client's scene reload via the SetMap handler's
        // region-mismatch arm (FUN_0059ced0: reload iff force-latch [+0xbc]
        // != 0 OR region != resident [+0x94]). The tag worked around the real
        // defect — the DeleteAllActors + 0x00E2 pair preceding this bundle
        // was sent untagged (`target_id == 0`) and silently dropped by the
        // world-server proxy fan-out, so the 0x00E2 that sets the client's
        // force-reload latch never arrived. With the pair now delivered
        // (see `apply_do_zone_change_content`), the latch arm fires and the
        // plain same-value region reloads exactly like pmeteor's reference
        // capture (whose u16 RegionId could never carry a tag in the first
        // place). The tag itself was harmful: the reload executor
        // (FUN_0059e3c0) commits the FULL u32 into the client's resident
        // region [+0x94], so 0x1006A left the client registered in a region
        // that doesn't exist. (Garlemald-Server #28.)

        // The "script-bind" for the player — mirrors
        // `Map Server/Actors/Chara/Player/Player.cs` `CreateScriptBindPacket`
        // for the self-view. Two variants depending on whether the
        // `player.lua:onBeginLogin` hook attached a login director (via
        // `player:SetLoginDirector(director)` — fires on the tutorial
        // path in zones 193/166/184).
        //
        // - No director (default): `[classPath, true, false, false, true,
        //   Int(0), false, timers[20], true]` — 28 params.
        // - With director: `[classPath, false, false, true, Actor(dirId),
        //   true, Int(0), false, timers[20], true]` — 29 params, one
        //   extra `Actor` reference for the director.
        //
        // Director spawning is still stubbed, so we send `Actor(0)` as a
        // placeholder; the client's Lua binder receives it as a null
        // actor reference, and the tutorial script-bind path still sees
        // the "Is Init Director = true" flag.
        let player_actor_name = format!("_pc{:08}", actor_id);
        let player_class_name = "Player";
        let mut script_bind_params: Vec<common::luaparam::LuaParam> = if has_login_director {
            vec![
                common::luaparam::LuaParam::String("/Chara/Player/Player_work".to_string()),
                common::luaparam::LuaParam::False,
                common::luaparam::LuaParam::False,
                common::luaparam::LuaParam::True, // "Is Init Director"
                common::luaparam::LuaParam::Actor(login_director_actor_id),
                common::luaparam::LuaParam::True,
                common::luaparam::LuaParam::Int32(0),
                common::luaparam::LuaParam::False,
            ]
        } else {
            vec![
                common::luaparam::LuaParam::String("/Chara/Player/Player_work".to_string()),
                common::luaparam::LuaParam::True,
                common::luaparam::LuaParam::False,
                common::luaparam::LuaParam::False,
                common::luaparam::LuaParam::True,
                common::luaparam::LuaParam::Int32(0),
                common::luaparam::LuaParam::False,
            ]
        };
        // Timers slice — Meteor's `int[20] timers = new int[20]` passes
        // signed Int32 zeroes via `LuaUtils.CreateLuaParamList`'s array
        // expansion, not UInt32. Garlemald was emitting `UInt32(0)` which
        // produces LuaParam type byte 0x1 instead of the expected 0x0;
        // the client's Player_work script reads the timer list by type
        // to distinguish it from other fields.
        script_bind_params.extend((0..20).map(|_| common::luaparam::LuaParam::Int32(0)));
        script_bind_params.push(common::luaparam::LuaParam::True);

        // Every subpacket crosses the world-server proxy; its reader
        // (`world-server/src/server.rs`) drops subpackets whose
        // `target_id == 0`, so tag each one with the session id before
        // serialising.
        //
        // The 8 `_0x132` packets register the client's command / widget /
        // macro system. They fire only for the self-view — mirrors the C#
        // `Player.Create0x132Packets()`. The client needs `widgetCreate`
        // in particular to instantiate the in-game UI; without these the
        // player sits on "Now Loading" indefinitely after an otherwise
        // clean zone-in bundle.
        //
        // Director spawn packets are appended AFTER the player's full
        // self-spawn block (see further down in this function), not
        // prepended. Pmeteor's `Player.SendZoneInPackets`
        // (`Map Server/Actors/Chara/Player/Player.cs:657-661`) emits
        // the player FIRST, then iterates `ownedDirectors` — and even
        // though the player's `ActorInstantiate` references the
        // director via `LuaParam::Actor(loginInitDirector)`, the 1.x
        // client tolerates forward actor-id references (an actor id is
        // just an integer; the client looks it up on first use). The
        // packet-diff vs `captures/pmeteor-quest/20260426-160210-gridania-manual3/`
        // showed garlemald inverted the order — and the SEQ_005 hang
        // appears to need the local player's actor to be fully
        // respawned client-side before any other actor's events can
        // dispatch.
        let mut subpackets: Vec<common::subpacket::SubPacket> = Vec::new();
        // Director spawns (login + content) are appended further below
        // in this function — AFTER the player's own self-spawn block
        // and AFTER any nearby-NPC respawns. See the comment block
        // earlier in this function for the rationale.
        // Mount-music persistence — port of Meteor commit `ea7bf4b8`.
        // When the player zones while mounted, the normal zone BGM is
        // overridden with the mount theme (64 = rental chocobo, 83 =
        // owned chocobo or goobbue). Non-mounted zones use the day BGM.
        let (mount_state_char, rental_expire, speed_multiplier) = {
            let c = actor_handle.character.read().await;
            (
                c.chara.mount_state,
                c.chara.rental_expire_time,
                // Re-derive the zone-in speed bands from the live
                // MovementSpeed mod so any live source of it - the GM
                // `!speed` multiplier, speed status effects - survives
                // zone changes; an unset mod reads back as the default
                // run speed, i.e. exactly the default bands.
                c.get_speed() / tx::actor::SPEED_DEFAULT_RUN,
            )
        };
        let music_id =
            if main_state == crate::actor::MAIN_STATE_MOUNTED as u8 && mount_state_char != 0 {
                if rental_expire != 0 { 64 } else { 83 }
            } else {
                session.music_choice.unwrap_or(bgm_day)
            };
        subpackets.push(tx::actor::build_set_actor_is_zoning(actor_id, false));
        // Dalamud/Music/Weather/SetMap — the shared destination-zone
        // header (also emitted by `do_seamless_zone_change` on a
        // boundary flip; see `push_zone_header_packets`). Music mode
        // 0x01 = EFFECT_IMMEDIATE (pmeteor `SendZoneInPackets`).
        let dalamud_stage = if self.world_settings.dalamud_by_story {
            crate::dalamud::stage_for_story(&actor_handle.character.read().await.quest_journal)
        } else {
            self.world_settings.dalamud_phase as u8
        };
        if let Some(s) = self.sessions.write().await.get_mut(&session_id) {
            s.dalamud_stage = Some(dalamud_stage);
        }
        push_zone_header_packets(
            &mut subpackets,
            actor_id,
            dalamud_stage,
            music_id,
            0x01,
            zone_weather,
            self.world_settings.weather_transition,
            region_id,
            zone_actor_id,
        );
        subpackets.extend(vec![
            tx::actor::build_add_actor(actor_id, 8),
            tx::actor::build_0x132(actor_id, 0x0B, "commandForced"),
            tx::actor::build_0x132(actor_id, 0x0A, "commandDefault"),
            tx::actor::build_0x132(actor_id, 0x06, "commandWeak"),
            tx::actor::build_0x132(actor_id, 0x04, "commandContent"),
            tx::actor::build_0x132(actor_id, 0x06, "commandJudgeMode"),
            tx::actor::build_0x132(actor_id, 0x100, "commandRequest"),
            tx::actor::build_0x132(actor_id, 0x100, "widgetCreate"),
            tx::actor::build_0x132(actor_id, 0x100, "macroRequest"),
            if main_state == crate::actor::MAIN_STATE_MOUNTED as u8 && mount_state_char != 0 {
                // ChocoboRideCommand / PopulaceChocoboLender riding speeds,
                // as the other-player spawn sends them.
                tx::actor::build_set_actor_speed(actor_id, 0.0, 5.0, 10.0, 10.0)
            } else {
                tx::actor::build_set_actor_speed_scaled(actor_id, speed_multiplier)
            },
            // spawn_type 0x16 is the instant zone-in-complete bypass
            // (see `SPAWN_TYPE_INSTANT_ZONE_IN`): it must ship with
            // `isZoningPlayer = 0` — the pair is what makes the client
            // treat the arrival as in-place and echo RX 0x0007
            // immediately. Every other spawn_type keeps the zoning
            // flag set (the reload recipe's shape). (Garlemald #46.)
            tx::actor::build_set_actor_position(
                actor_id,
                -1,
                position.x,
                position.y,
                position.z,
                rotation,
                spawn_type,
                /* is_zoning_player */ spawn_type != SPAWN_TYPE_INSTANT_ZONE_IN,
            ),
            tx::actor::build_set_actor_appearance(actor_id, model_id, &appearance_ids),
            tx::actor::build_set_actor_name_sexed(
                actor_id,
                display_name_id,
                &actor_name,
                crate::gamedata::tribe_is_female(tribe),
            ),
            tx::handshake::build_0xf(actor_id),
            tx::actor::build_set_actor_state(actor_id, main_state, 0),
            tx::actor::build_set_actor_sub_state(actor_id, 0, 0, 0, 0, 0, 0),
            tx::actor::build_set_actor_status_all(actor_id, &[0u16; 20]),
            tx::actor::build_set_actor_icon(actor_id, crate::gm_tags::icon(actor_id)),
            tx::actor::build_set_actor_is_zoning(actor_id, false),
        ]);
        // C# `Player.GetSpawnPackets` order:
        //   AddActor + 0x132×N + Speed + SpawnPosition + Appearance + Name +
        //   0xF + State + SubState + InitStatus + Icon + IsZoning +
        //   **CreatePlayerRelatedPackets** + **ScriptBind (0x00CC)**
        // where CreatePlayerRelatedPackets emits SetSpecialEventWork +
        // 3× achievement packets *before* the ActorInstantiate. We were
        // doing it in the opposite order, which — for the Asdf login —
        // made `DepictionJudge:judgeNameplate` index the achievement
        // tables during the first `_onUpdateWork` after ScriptBind and
        // find them still nil.
        if current_job != 0 {
            subpackets.push(tx::player::build_set_current_job(
                actor_id,
                current_job as u32,
            ));
        }
        // The rider's own mount, as Meteor's `CreatePlayerRelatedPackets`
        // sends it. A zone change right after mounting worked without it
        // (the client kept the mount it was just sent), but after a relog
        // the client knows nothing of the bird (#987).
        let (mount_state_self, mount_appearance, rental_min_left) = {
            let c = actor_handle.character.read().await;
            (
                c.chara.mount_state,
                c.chara.chocobo_appearance,
                c.chara.rental_min_left,
            )
        };
        match mount_state_self {
            1 => subpackets.push(tx::player::build_set_current_mount_chocobo(
                actor_id,
                mount_appearance,
                rental_expire,
                rental_min_left,
            )),
            2 => subpackets.push(tx::player::build_set_current_mount_goobbue(actor_id, 1)),
            _ => {}
        }
        subpackets.push(tx::player::build_set_special_event_work(
            actor_id,
            crate::seasonal::special_event_work(),
        ));
        // The player's own chocobo, as Meteor's `CreatePlayerRelatedPackets`
        // sends it: the client keeps the name and fills it into its own
        // chocobo lines (26001-26003, #981), which were blank without it.
        // The goobbue flag goes with it: without it the client never offers
        // the goobbue from the chocobo icon (#988).
        let (has_chocobo, has_goobbue, chocobo_name) = {
            let c = actor_handle.character.read().await;
            (
                c.chara.has_chocobo,
                c.chara.has_goobbue,
                c.chara.chocobo_name.clone(),
            )
        };
        if has_chocobo && !chocobo_name.is_empty() {
            subpackets.push(tx::player::build_set_chocobo_name(actor_id, &chocobo_name));
            subpackets.push(tx::player::build_set_has_chocobo(actor_id, true));
        }
        if has_goobbue {
            subpackets.push(tx::player::build_set_has_goobbue(actor_id, true));
        }
        // Real achievement state at login/zone-in. `chara_id == session_id`
        // in this server's lobby flow, so the session id keys the DB reads.
        // Empty/failed reads degrade to the previous zero-state instead of
        // dropping the bundle.
        let achievement_points = db.get_achievement_points(session_id).await.unwrap_or(0);
        let latest_achievements = db
            .get_latest_achievements(session_id)
            .await
            .unwrap_or([0u32; 5]);
        let completed_ids = db.get_achievements(session_id).await.unwrap_or_default();
        let mut completed_bits = vec![false; crate::achievement::COMPLETED_ACHIEVEMENTS_BITS];
        for id in completed_ids {
            if (id as usize) < completed_bits.len() {
                completed_bits[id as usize] = true;
            }
        }
        subpackets.push(tx::player::build_set_achievement_points(
            actor_id,
            achievement_points,
        ));
        subpackets.push(tx::player::build_set_latest_achievements(
            actor_id,
            &latest_achievements,
        ));
        subpackets.push(tx::player::build_set_completed_achievements(
            actor_id,
            &completed_bits,
        ));
        // Equipped title (C# `Player.SetPlayerTitle`) — emitted only when the
        // character actually has one set, so a persisted title renders at
        // login and survives relog. No packet for the untitled default.
        if current_title != 0 {
            subpackets.push(tx::player::build_set_player_title(actor_id, current_title));
        }
        subpackets.push(tx::actor::build_actor_instantiate(
            actor_id,
            0,
            0x3040,
            &player_actor_name,
            player_class_name,
            &script_bind_params,
        ));
        // The player's real item packages (Meteor `Player.SendZoneInPackets`
        // → each `ItemPackage.SendFullPackage`): normal items, currency
        // (gil), key items, bazaar, meld requests, loot. Garlemald sent them
        // empty, because filling them crashed the stock client under Wine;
        // an empty package replaces what the client holds, so everything
        // owned (starting gear, gil, items given by GMs) vanished at every
        // login and zone change. The native client takes the full lists.
        subpackets.push(tx::actor_inventory::build_inventory_begin_change(
            actor_id, true,
        ));
        // Listings in the bazaar (bag 7): the seller flag goes out below.
        let mut bazaar_selling = false;
        for (cap, code) in [
            (200u16, 0u16),
            (320, 99),
            (500, 100),
            // Soul crystals: the gear window's job list.
            (10, 101),
            (10, 7),
            (4, 5),
            (10, 4),
        ] {
            // Bag 7 with wanted listings' wire-only rows (#914 stage 2).
            let rows = if code == crate::inventory::PKG_BAZAAR {
                db.bazaar_wire_rows(actor_id).await
            } else {
                db.get_item_package(actor_id, code as u32).await
            }
            .unwrap_or_default();
            if code == crate::inventory::PKG_BAZAAR {
                bazaar_selling = rows
                    .iter()
                    .any(|r| r.tag.bazaar_mode != 0 || r.tag.bazaar_wanted);
            }
            subpackets.push(tx::actor_inventory::build_inventory_set_begin(
                actor_id, cap, code,
            ));
            subpackets.extend(
                rows.iter()
                    .map(|r| tx::actor_inventory::build_inventory_list_x01(actor_id, r)),
            );
            subpackets.push(tx::actor_inventory::build_inventory_set_end(actor_id));
        }
        subpackets.push(tx::actor_inventory::build_inventory_set_begin(
            actor_id, 35, 0x00FE,
        ));
        // Meteor's `equipment.SendUpdate` calls SetInitialEquipmentPacket
        // (0x014E) between the set-begin/set-end brackets, even for a
        // fully-empty equipment set — the client's DepictionJudge Lua
        // indexes into the equipment table during nameplate rendering,
        // and without this packet the table stays nil, which produces
        // the `DepictionJudge:judgeNameplate [?:900] attempt to index a
        // nil value` crash ~10s after zone-in.
        //
        // Garlemald-Server #28: load the player's REAL equipped gear from
        // `characters_inventory_equipment` as `(equip_slot, bag link)`
        // pairs and send them here. Previously this always
        // passed an empty slice, so even a correctly-equipped player got
        // no weapon on the wire at zone-in — the client couldn't enter
        // Active mode and the SEQ_005 combat tutorial softlocked. A
        // player with no equipment still yields an empty slice, which
        // `build_set_initial_equipment` handles by emitting one count=0
        // packet (the prior behaviour) — so the empty-equipment case is
        // unchanged.
        let equip_class_id: u8 = if current_job != 0 {
            current_job as u8
        } else {
            class_slot
        };
        let equip_pairs =
            crate::runtime::quest_apply::load_initial_equipment_pairs(db, actor_id, equip_class_id)
                .await;
        subpackets.extend(tx::actor_inventory::build_set_initial_equipment(
            actor_id,
            &equip_pairs,
        ));
        subpackets.extend([
            tx::actor_inventory::build_inventory_set_end(actor_id),
            tx::actor_inventory::build_inventory_end_change(actor_id),
        ]);
        // `Player.GetInitPackets` can span multiple `SetActorProperty`
        // subpackets when the byte budget is exceeded; the builder emits
        // them in order with the right continuation markers (0x60+len on
        // every packet except the last, which gets 0x82+len). Extend the
        // zone-in bundle with whatever the builder returned.
        // `playerWork/journal`-targeted companion to the `/_init` bundle.
        // EMITTED FIRST (before `/_init`) — pmeteor's
        // `Player.AddQuest` → `SendQuestClientUpdate` fires during
        // `onBeginLogin` lua execution, which lands the journal packet
        // ahead of the player's main zone-in init in the captured
        // outbound stream. The 1.x client appears to require this
        // ordering for the journal pane to render the quest's
        // description/summary text — sending it after `/_init` (as we
        // did originally) leaves the journal entry name-only.
        // Skip the journal packet entirely for a questless character.
        // C# `Player.AddQuest` → `SendQuestClientUpdate` only fires when
        // the player actually holds a quest, so a fresh (or all-openers-
        // complete) character gets no `playerWork/journal` packet at all.
        // Emitting an empty-properties packet here diverges from the
        // reference and was implicated in inconsistent login state; the
        // normal man0g0 opener always has an active quest and dodges it.
        // Mirrors the guarded `npc_linkshells` emission below.
        if !active_quests.is_empty() {
            subpackets.extend(tx::actor::build_player_journal_property(
                actor_id,
                &active_quests,
            ));
        }
        subpackets.extend(tx::actor::build_player_property_init(
            actor_id,
            hp,
            hp_max,
            mp,
            mp_max,
            tp,
            class_slot,
            active_level,
            active_skill_point,
            0x20, // commandBorder: C# CharaWork default is 0x20
            tribe,
            guardian,
            birthday_day,
            birthday_month,
            initial_town,
            rest_bonus_exp_rate,
            &active_quests,
            &local_leves,
            &regional_leves,
            &hotbar_props,
            other_class_abilities,
        ));
        // NPC-linkshell pearl state — re-emit each owned linkshell's
        // `playerWork.npcLinkshellChat{Calling,Extra}[N]` so a pending
        // message's flashing pearl survives a relog (the live SetNpcLs
        // delta only fires in-session). Mirrors C# GetInitPackets'
        // Calling-then-Extra ordering (Player.cs:577-582). Skipped
        // entirely for a player with no owned NPC linkshells (the common
        // case), so this adds nothing to the bundle pre-Baderon.
        // (Garlemald-Server #46.)
        if !npc_linkshells.is_empty() {
            let mut b =
                tx::actor::ActorPropertyPacketBuilder::new(actor_id, "playerWork/npcLinkshellChat");
            for (id, is_calling, is_extra) in &npc_linkshells {
                if *is_calling {
                    b.add_byte(&format!("playerWork.npcLinkshellChatCalling[{id}]"), 1);
                }
                if *is_extra {
                    b.add_byte(&format!("playerWork.npcLinkshellChatExtra[{id}]"), 1);
                }
            }
            subpackets.extend(b.done());
        }
        // A player with listings up shows the bazaar mark (#914), as
        // Meteor's GetInitPackets `charaWork.eventTemp.bazaarRetail`.
        crate::runtime::bazaar_apply::set_selling(actor_id, bazaar_selling);
        if bazaar_selling {
            subpackets.extend(crate::runtime::bazaar_apply::flag_packets(actor_id, true));
        }
        // Post-init property emission — C# `PostUpdate` drives these on
        // the first tick after spawn, but the client's
        // `DepictionJudge:judgeNameplate` runs BEFORE that tick lands
        // and reads both /stateAtQuicklyForAll (for nameplate HP/level
        // bars) and /battleParameter (for nameplate-visibility flags).
        // Emit them inside the zone-in bundle so those tables are live
        // before the first `_onUpdateWork` frame.
        //
        // Meteor's Asdf [OUT] trace shows exactly one /battleParameter
        // (15 bytes of properties) + two /stateAtQuicklyForAll packets
        // — one from `Character.PostUpdate` (hp, hpMax, mp, mpMax, tp)
        // and one from `Player.PostUpdate` (hp, hpMax, mainSkill,
        // mainSkillLevel).
        subpackets.extend(tx::actor::build_chara_state_at_quickly_for_all(
            actor_id, hp, hp_max, mp, mp_max, tp,
        ));
        subpackets.extend(tx::actor::build_player_state_at_quickly_for_all(
            actor_id,
            hp,
            hp_max,
            class_slot,
            active_level as u16,
        ));
        // `battleTemp.generalParameter[0..3] = 1` are the nameplate flags
        // NAMEPLATE_SHOWN (0), TARGETABLE (1), NAMEPLATE_SHOWN2 (2) the
        // client's DepictionJudge reads. Slots 3-34 are the character
        // window's stats (STR .. Perception), worked out by the login
        // stat rebuild (gear included). Before that rebuild has run (no
        // Lua) the old seed goes out: flags and STR 1.
        let mut general_parameter = {
            let c = actor_handle.character.read().await;
            c.battle_temp.general_parameter
        };
        if general_parameter[0] == 0 {
            general_parameter = [0i16; 35];
            general_parameter[0] = 1;
            general_parameter[1] = 1;
            general_parameter[2] = 1;
            general_parameter[3] = 1;
        }
        subpackets.extend(tx::actor::build_battle_parameter(
            actor_id,
            &general_parameter,
        ));
        // Master-actor spawns — C# `Player.SendZoneInPackets` queues
        // `zone.GetSpawnPackets()` + `debugActor.GetSpawnPackets()` +
        // `worldMaster.GetSpawnPackets()` after the player's own init
        // packets. Omitting them leaves the 1.23b client's login state
        // machine waiting on fixed-id actors it expects to resolve
        // before the zone is considered "live". The earlier removal
        // was due to a STATUS_INVALID_PARAMETER crash traced to a bad
        // ScriptBind LuaParam list; we now rebuild those LuaParam sets
        // directly from `Zone.CreateScriptBindPacket` /
        // `DebugProg.CreateScriptBindPacket` /
        // `WorldMaster.CreateScriptBindPacket` in Project Meteor.
        //
        // Actor ids are fixed constants in the C# reference:
        //   WorldMaster = 0x5FF80001   (`/World/WorldMaster_event`)
        //   Debug       = 0x5FF80002   (`/System/Debug.prog`)
        //   AreaMaster  = zone_actor_id (runtime, from `AreaCore`)
        const WORLD_MASTER_ACTOR_ID: u32 = 0x5FF8_0001;
        const DEBUG_ACTOR_ID: u32 = 0x5FF8_0002;

        // AreaMaster — two variants, dispatched on the session's routing
        // exactly like pmeteor's `CurrentArea.GetSpawnPackets()` virtual
        // call (Player.cs:644):
        //
        // Zone (public): 15 LuaParams per `Zone.CreateScriptBindPacket`:
        //   classPath, false, true, zoneName, "", -1,
        //   canRideChocobo?1:0 (byte), canStealth, isInn,
        //   false, false, false, true, isInstanceRaid, isEntranceDesion
        // We don't track `isEntranceDesion` per-session so pass false (the
        // C# default — the flag only flips during seamless boundary crossings).
        //
        // PrivateArea: 15 LuaParams per `PrivateArea.CreateScriptBindPacket`
        // (PrivateArea.cs:79):
        //   classPath, false, true, zoneName, privateAreaName,
        //   privateAreaType, canRideChocobo?1:0 (byte), canStealth, isInn,
        //   false, false, false, false, false, false
        // — six trailing falses; the Zone-only `true` at param 13 and the
        // isInstanceRaid slot are NOT part of the private bind. The wire
        // className becomes the private area's (e.g. "PrivateAreaMasterPast").
        let (can_ride_chocobo, can_stealth, is_inn, is_instance_raid) = {
            let z = zone_arc.read().await;
            (
                z.core.can_ride_chocobo,
                z.core.can_stealth,
                z.core.is_inn,
                z.core.is_instance_raid,
            )
        };
        let (area_master_class_name, area_master_params): (
            String,
            Vec<common::luaparam::LuaParam>,
        ) = if let Some(bind) = &private_area_bind {
            (
                bind.class_name.clone(),
                vec![
                    common::luaparam::LuaParam::String(bind.class_path.clone()),
                    common::luaparam::LuaParam::False,
                    common::luaparam::LuaParam::True,
                    common::luaparam::LuaParam::String(zone_name.clone()),
                    common::luaparam::LuaParam::String(bind.area_name.clone()),
                    common::luaparam::LuaParam::Int32(bind.area_level as i32),
                    // Byte cast as in the Zone variant below — see the
                    // alignment note there.
                    common::luaparam::LuaParam::Byte(if bind.can_ride_chocobo { 1 } else { 0 }),
                    lp_bool(bind.can_stealth),
                    lp_bool(bind.is_inn),
                    common::luaparam::LuaParam::False,
                    common::luaparam::LuaParam::False,
                    common::luaparam::LuaParam::False,
                    common::luaparam::LuaParam::False,
                    common::luaparam::LuaParam::False,
                    common::luaparam::LuaParam::False,
                ],
            )
        } else {
            (
                zone_class_name.clone(),
                // The 15-param public Zone bind — shared with the
                // seamless-flip emission; see `public_zone_bind_params`
                // for the byte-cast alignment note.
                public_zone_bind_params(
                    &zone_class_path,
                    &zone_name,
                    can_ride_chocobo,
                    can_stealth,
                    is_inn,
                    is_instance_raid,
                ),
            )
        };
        let area_master_name = format!("_areaMaster@{:05X}", zone_actor_id << 8);
        push_master_spawn(
            &mut subpackets,
            zone_actor_id,
            area_master_name,
            area_master_class_name,
            area_master_params,
        );

        // Debug. 9 LuaParams per `DebugProg.CreateScriptBindPacket`:
        //   "/System/Debug.prog", false, false, false, false, true,
        //   0xC51F, true, true
        push_master_spawn(
            &mut subpackets,
            DEBUG_ACTOR_ID,
            "debug".to_string(),
            "Debug".to_string(),
            vec![
                common::luaparam::LuaParam::String("/System/Debug.prog".to_string()),
                common::luaparam::LuaParam::False,
                common::luaparam::LuaParam::False,
                common::luaparam::LuaParam::False,
                common::luaparam::LuaParam::False,
                common::luaparam::LuaParam::True,
                common::luaparam::LuaParam::Int32(0xC51F),
                common::luaparam::LuaParam::True,
                common::luaparam::LuaParam::True,
            ],
        );

        // WorldMaster. 7 LuaParams per `WorldMaster.CreateScriptBindPacket`:
        //   "/World/WorldMaster_event", false, false, false, false, false, nil
        push_master_spawn(
            &mut subpackets,
            WORLD_MASTER_ACTOR_ID,
            "worldMaster".to_string(),
            "WorldMaster".to_string(),
            vec![
                common::luaparam::LuaParam::String("/World/WorldMaster_event".to_string()),
                common::luaparam::LuaParam::False,
                common::luaparam::LuaParam::False,
                common::luaparam::LuaParam::False,
                common::luaparam::LuaParam::False,
                common::luaparam::LuaParam::False,
                common::luaparam::LuaParam::Nil,
            ],
        );

        // Grand Company packet — port of `Player.Create0x132Packets`
        // GC arm. Emitted only when the player has enlisted
        // (`gc_current != 0`); sets the client-side allegiance +
        // per-GC rank cache the UI reads for nameplate + menu.
        if gc_current != 0 {
            subpackets.push(crate::packets::send::player::build_set_grand_company(
                actor_id,
                gc_current,
                gc_rank_limsa,
                gc_rank_gridania,
                gc_rank_uldah,
            ));
        }

        // Inn packets — port of `Player.Create0x132Packets` inn arm
        // (Meteor commit `42f0046e`). When the player lands in an inn
        // zone, the client expects:
        //   SetCutsceneBook — unlocks all 2048 "rewatched cutscene"
        //   flags on the Path Companion sNPC so every past cutscene
        //   shows up as rewatchable.
        //   SetPlayerDream  — a pair of bytes (dreamId, innId). `0x16`
        //   is the standard "player asleep" id used during login to
        //   an inn; innId is derived from position via
        //   `inn_code_from_position`.
        if is_inn {
            let inn_code = crate::actor::inn::inn_code_from_position(
                (position.x, position.y, position.z),
                true,
            );
            let all_flags = [true; 2048];
            subpackets.push(crate::packets::send::player::build_set_cutscene_book(
                actor_id,
                "<Path Companion>",
                11,
                1,
                1,
                Some(&all_flags[..]),
            ));
            // Meteor's Create0x132 passes dreamId = 0x16 as the
            // "just logged into an inn" scene and innId = inn code.
            subpackets.push(crate::packets::send::player::build_set_player_dream(
                actor_id, 0x16, inn_code,
            ));
        }

        let _ = &main_state;
        let _ = &login_director_spec;

        // Populace NPC spawns. Mirrors C# `Session.UpdateInstance` which
        // iterates `zone.GetActorsAroundActor(player, 50)` and queues a
        // full `Npc::GetSpawnPackets` bundle for each neighbour. Without
        // these, zone 193 (Ocean Battle) is empty and the client's
        // DepictionJudge iterates an unpopulated nameplate table on its
        // first `_onUpdateWork` tick.
        //
        // We run through the zone's spatial grid, pull each neighbour's
        // Character via the registry, and emit the 10-packet actor
        // bundle (AddActor + Speed + Position + Appearance + Name +
        // State + SubState + StatusAll + Icon + IsZoning) followed by
        // the ScriptBind (0x00CC) ActorInstantiate. Event-condition
        // registration (0x016B / 0x0136) is still deferred — Meteor
        // only emits those for NPCs with parsed event tables, which
        // we'll wire when Lua event-condition parsing lands.
        // When the player is inside a content instance (e.g. the SEQ_005
        // man0g01 tutorial), suppress base-zone populace from the instance
        // view. garlemald keeps ALL actors in the parent zone's single `core`
        // pool so the combat-AI arena can see the content BattleNpcs (see the
        // project_garlemald_seq005_b1 note — moving them to a separate pool
        // empties the arena and breaks aggro). The cost is that the base-zone
        // quest ENPCs (the SEQ_000 intro Yda class 1000009 / Papalymo 1000010
        // placed by `quest:SetENpc`) would otherwise leak into the instance
        // alongside the content fighters, producing TWO Yda + TWO Papalymo.
        // pmeteor's per-Area actor pool makes them structurally invisible; we
        // emulate that on the wire by dropping non-content-band actors from the
        // instance fan-out. Content-script-spawned actors carry bit 18
        // (0x40000) in their actor-number (SpawnBattleNpcById = 0x40000|id,
        // SpawnActor = 0x60000|suffix); base-zone populace use small
        // actor-numbers (1,2,3,…). Players are always kept; masters/directors
        // are sent separately (not in this list). (Garlemald-Server #28.)
        let in_content_instance = session
            .active_content_script
            .as_ref()
            .is_some_and(|active| session.current_zone_id == active.parent_zone_id);
        // Third element: `Some(zone_name)` when the actor lives in a
        // seamless PARTNER zone (its generated actor name must embed the
        // partner's zone abbreviation, not the primary's); `None` for
        // actors in the player's own zone / private area.
        let mut neighbours: Vec<(u32, crate::zone::area::ActorKind, Option<String>)> = {
            let z = zone_arc.read().await;
            // Private-area routing — sessions flagged into a named
            // PrivateArea scan that area's own actor pool (where the
            // private-area spawn seeds now materialise, e.g. the zone-155
            // 'PrivateAreaMasterPast' level-1 SEQ_010 quest NPCs).
            // Content-instance names (the SEQ_005 'man0g01' tutorial) and
            // unknown names miss `private_areas` and fall back to the
            // zone root — same resolution rule as
            // `runtime::broadcast::broadcast_around_actor`. The private
            // pool sees the player too: `do_zone_change_with_private_area`
            // re-inserts the arriving player's StoredActor there before
            // this bundle runs. (Garlemald-Server #28.)
            let private_core = match (
                &session.current_private_area_name,
                session.current_private_area_level,
            ) {
                (Some(name), level) => z
                    .private_areas
                    .get(name)
                    .and_then(|m| m.get(&level))
                    .map(|pa| &pa.core),
                _ => None,
            };
            match private_core {
                // Private areas are small bounded instances (the zone-155
                // 'PrivateAreaMasterPast' level 1 holds 8 NPC seeds) and
                // pmeteor spawns the WHOLE private-area population at
                // zone-in. A radius scan dropped the Carline Canopy
                // exit-push trigger (1099046, ~115y from the warp point)
                // — the quest's pushDefault circle was enabled for an
                // actor the client never received, so finishing the
                // opener was impossible. (Garlemald-Server #28, req 4.)
                Some(core) => core
                    .actors
                    .values()
                    .filter(|a| a.actor_id != actor_id)
                    .map(|a| (a.actor_id, a.kind, None))
                    .collect(),
                None => z
                    .core
                    .actors_around(actor_id, ZONE_IN_BUNDLE_RADIUS)
                    .into_iter()
                    .filter(|a| a.actor_id != actor_id)
                    .filter(|a| {
                        // Content-instance keep-predicate, two independent
                        // rules:
                        //
                        // 1. Base-zone populace (non-content-band, non-player)
                        //    is ALWAYS dropped inside a content instance —
                        //    that's the pmeteor per-Area-pool emulation the
                        //    `in_content_instance` note above describes, and
                        //    what seed 054's header relies on to hide the
                        //    zone-193 deck-dressing trio (031 rows 530-532:
                        //    opening_jelly/yshtola/stahlmann) from the man0l0
                        //    deck tutorial. A #46 regression made the whole
                        //    filter a no-op for non-0x16 warps, leaking all 19
                        //    base rows (duplicate Sthalmann + a 4th enemy)
                        //    alongside the 5 content BattleNpcs.
                        //
                        // 2. Content-band actors (CONTENT_ACTOR_BAND_BIT) are
                        //    kept — but the man0l1 same-map escort (spawnType
                        //    0x16) defers them until `content_warp_acked`: its
                        //    bundle must be the player's reload ONLY, because
                        //    bundling the content NPC spawns into the same
                        //    flush as the order-machine reload crashes the
                        //    client. Mid-duty streaming is owned by
                        //    `send_instance_update`'s content arm: once the
                        //    client echoes its post-warp zone-in (RX 0x0007 →
                        //    `content_warp_acked`) the continuous proximity
                        //    scan AddActors each content NPC as the player
                        //    closes within INSTANCE_STREAM_RADIUS (pmeteor
                        //    Session.UpdateInstance parity). Every OTHER
                        //    content warp (man0l0 deck tutorial, man0g0
                        //    SEQ_005 — spawnType 0x10) does a real scene
                        //    reload behind the 0x00E2 latch and expects its
                        //    content NPCs IN the bundle, the original pre-#46
                        //    behaviour.
                        //
                        // Players are always kept. (Garlemald #46.)
                        !in_content_instance
                            || matches!(a.kind, crate::zone::area::ActorKind::Player)
                            || ((a.actor_id & CONTENT_ACTOR_BAND_BIT) != 0
                                && (session.destination_spawn_type != 0x16
                                    || session.content_warp_acked))
                    })
                    .map(|a| (a.actor_id, a.kind, None))
                    .collect(),
            }
        };
        // Seamless-partner-zone neighbours. pmeteor's Player.
        // SendInstanceUpdate scans BOTH `zone` and `zone2` (Player.cs:
        // 2285-2288); a zone-in near the 133/230 Limsa seam must do the
        // same or relogging by the Drowning Wench entrance produces an
        // empty tavern (its 34 root-zone actors live in partner zone
        // 133 while the session is primary in 230). Root-zone,
        // non-content warps only: private areas ship their full pool
        // above, and content instances hide base populace. (#46.)
        if session.current_private_area_name.is_none() && !in_content_instance {
            let region_id = { zone_arc.read().await.core.region_id as u32 };
            for (partner_id, kind, partner_zone_name) in self
                .partner_zone_actors_around(region_id, session.current_zone_id, position)
                .await
            {
                neighbours.push((partner_id, kind, Some(partner_zone_name)));
            }
        }
        // Actors a quest hid from this player stay hidden through the
        // reload (an Echo's same-zone fade-in warp).
        neighbours.retain(|(id, _, _)| {
            !session.hidden_actors.contains(id) && !crate::runtime::monster_mode::is_hidden(*id)
        });
        // Picked-clean gathering points stay out until they come back
        // (for everyone, or for just this player after they used one up).
        neighbours.retain(|(id, _, _)| !self.is_gather_node_resting_for(*id, actor_id));
        // Quest-only gathering points only for a player on their step.
        let quest_hidden = self.quest_hidden_gather_nodes_for(registry, actor_id).await;
        neighbours.retain(|(id, _, _)| !quest_hidden.contains(id));
        // Seasonal-event NPCs only while their event runs, and not once
        // this player finished the quest that sends them off.
        neighbours.retain(|(id, _, _)| !crate::seasonal::actor_hidden(*id));
        let gone_after = crate::seasonal::gone_after_quests();
        if !gone_after.is_empty() {
            let done = seasonal_quests_done(
                &gone_after,
                &actor_handle.character.read().await.quest_journal,
            );
            neighbours.retain(|(id, _, _)| !crate::seasonal::actor_gone_for(*id, &done));
        }
        // Quest cast (`server_spawn_location_quests`) only for a player
        // whose quest needs them: an Echo's scene in a private area several
        // Echoes share, and a quest's cast standing in the open world.
        if crate::quest_cast::any_tagged() {
            let view = crate::quest_cast::QuestView::of(
                &actor_handle.character.read().await.quest_journal,
            );
            neighbours.retain(|(id, _, _)| !crate::quest_cast::hidden(*id, &view));
        }
        tracing::info!(
            session = session_id,
            actor = format!("0x{actor_id:08X}"),
            zone = zone_actor_id,
            count = neighbours.len(),
            ids = ?neighbours.iter().map(|(id, k, _)| format!("0x{id:08X}:{k:?}")).collect::<Vec<_>>(),
            "send_zone_in_bundle: neighbours found via actors_around(50.0)",
        );
        // Send the main bundle (masters + player packets + inventory +
        // achievements + ActorInstantiate + property_init) FIRST, then
        // the per-neighbour NPC spawns, then the empty group sync.
        for mut sub in std::mem::take(&mut subpackets) {
            sub.set_target_id(session_id);
            client.send_bytes(sub.to_bytes()).await;
        }

        // Diagnostic cap on the number of NPC spawns emitted this
        // fanout. Raised to usize::MAX now that the AddActor flag=8
        // fix unblocked per-NPC rendering.
        let mut emitted: usize = 0;
        const NPC_SPAWN_EMIT_CAP: usize = usize::MAX;

        // NPC spawn fanout.
        //
        // Monsters (`/Chara/Npc/Monster/...`) previously gated here. Re-
        // enabled 2026-04-21 after character-select crash resolution
        // invalidated the 2026-04-20 bisect. In Meteor `server_spawn_
        // locations` rows (even monster-class ones) instantiate as
        // plain `Npc`, not `BattleNpc` — only `server_battlenpc_spawn_
        // locations` routes through `BattleNpc::new` (Area.cs:485 vs
        // WorldManager.cs:622). So the 3 Limsa-opening monster actors
        // (opening_jelly, opening_yshtola, opening_stahlmann) go
        // through the same populace pipeline.
        let mut spawned_npc_ids: Vec<u32> = Vec::new();
        // Quest NPC classes this bundle spawned with the player's quest
        // state already applied (`push_npc_spawn`'s `quest_enpc`), so the
        // re-emission below doesn't send them a second set (#601).
        let mut spawned_quest_classes: HashSet<u32> = HashSet::new();
        // Snapshot the player's quest-driven ENPC states once so each
        // spawned quest ENPC arrives with the enables + quest graphic its
        // owning quest chose (rather than the actor-class defaults) — see
        // `push_npc_spawn`'s `quest_enpc`. (Garlemald-Server #46.)
        let quest_overrides = quest_enpc_overrides(&*actor_handle.character.read().await);
        for (neighbour_id, kind, partner_zone_name) in neighbours {
            use crate::zone::area::ActorKind;
            if !matches!(
                kind,
                ActorKind::Npc | ActorKind::BattleNpc | ActorKind::Ally
            ) {
                continue;
            }
            let Some(handle) = registry.get(neighbour_id).await else {
                continue;
            };
            let character = handle.character.read().await;
            if emitted >= NPC_SPAWN_EMIT_CAP {
                continue;
            }
            emitted += 1;
            spawned_npc_ids.push(neighbour_id);
            let enpc_override = quest_overrides.get(&character.chara.actor_class_id);
            if enpc_override.is_some() {
                spawned_quest_classes.insert(character.chara.actor_class_id);
            }
            let mut npc_bundle = Vec::new();
            push_npc_spawn(
                &mut npc_bundle,
                &character,
                // Seamless-partner actors embed THEIR zone's abbreviation
                // in the generated actor name; everything else uses the
                // player's current zone.
                partner_zone_name.as_deref().unwrap_or(&zone_name),
                // Private-area zone-ins thread the area level (=
                // privateAreaType) into the name suffix and flip the
                // 'P' marker; root-Zone spawns keep (0, false).
                private_area_bind
                    .as_ref()
                    .map(|b| b.area_level)
                    .unwrap_or(0),
                private_area_bind.is_some(),
                lua,
                Some(handle.kind),
                enpc_override,
            );
            for mut sub in npc_bundle {
                sub.set_target_id(session_id);
                client.send_bytes(sub.to_bytes()).await;
            }
        }
        // Seed the session's actor-instance list with everything this
        // bundle just spawned, so the continuous `send_instance_update`
        // (per-movement streaming) doesn't re-AddActor them on the first
        // walk-tick. Reset to exactly the bundle's set: a fresh zone-in
        // is the client's new ground truth. (Garlemald-Server #46.)
        {
            let mut sessions = self.sessions.write().await;
            if let Some(s) = sessions.get_mut(&session_id) {
                s.actor_instance_list = spawned_npc_ids.iter().copied().collect();
                // The zone-in wipe removed every other player client-side;
                // `send_instance_update` re-spawns those still in range.
                s.known_players.clear();
            }
        }

        // Director spawns (login + content) — emitted after the player
        // / NPC spawn packets and BEFORE the group trios, mirroring
        // pmeteor `Player.SendZoneInPackets` (MeteorReborn
        // Player.cs:619-629): the `ownedDirectors` loop runs after the
        // player's self-spawn + the nearby-NPC `UpdateInstance` pass,
        // then `currentContentGroup.SendGroupPackets` and
        // `currentParty.SendGroupPackets` close out the bundle's group
        // section. The 1.x client tolerates the player's
        // `ActorInstantiate` referencing the director's actor id by
        // forward reference (just an integer; resolved on first use
        // post-spawn).
        //
        // Directors still precede the trailing KickEvent at the very
        // end of this bundle, so their `+0x5c` flag (the KickEvent
        // gate per meteor-decomp `event_kick_receiver_decomp.md`) is
        // set by the time the kick fires.
        let mut director_subpackets: Vec<common::subpacket::SubPacket> = Vec::new();
        if let Some(spec) = &login_director_spec {
            director_subpackets.extend(build_director_spawn_subpackets(
                spec.actor_id,
                spec.zone_actor_id,
                &spec.class_path,
                &spec.class_name,
                &zone_name,
            ));
            tracing::info!(
                director = spec.actor_id,
                class_path = %spec.class_path,
                "login director spawn packets appended (after player + NPCs)"
            );
        }
        if let Some(active) = session.active_content_script.as_ref()
            && Some(active.director_actor_id) != login_director_spec.as_ref().map(|s| s.actor_id)
        {
            let content_director_class_path = format!("/Director/{}", active.director_name);
            director_subpackets.extend(build_director_spawn_subpackets(
                active.director_actor_id,
                active.parent_zone_id,
                &content_director_class_path,
                &active.director_name,
                &zone_name,
            ));
            tracing::info!(
                director = active.director_actor_id,
                director_name = %active.director_name,
                "content director spawn packets appended (after player + NPCs)"
            );
        }
        for mut sub in director_subpackets {
            sub.set_target_id(session_id);
            client.send_bytes(sub.to_bytes()).await;
        }

        // CONTENT group trio RE-send — every content-warp zone-in
        // bundle carries the content group again, positioned after the
        // director spawns and before the party trio. pmeteor /
        // MeteorReborn re-send BOTH group trios inside
        // `Player.SendZoneInPackets` (MeteorReborn Player.cs:625-629:
        // `currentContentGroup.SendGroupPackets(...)` then
        // `currentParty.SendGroupPackets(...)`), and the reference
        // capture shows the content trio in the post-warp bundle — the
        // pre-warp trio alone (see
        // `PacketProcessor::apply_do_zone_change_content`) is not what
        // keeps the tutorial allies on the party HUD: the client
        // rebuilds its HUD state from the zone-in bundle, so a bundle
        // without the content trio reverts the ally list. The tutorial
        // allies ride THIS group (type 30006, 12-byte-stride X08 rows)
        // — pmeteor never party-adds them; the party trio below stays
        // the player's real (solo) party. (Garlemald-Server #46.)
        if let Some(active) = session.active_content_script.as_ref() {
            // A party member's comes from the owner's.
            let roster: Vec<u32> =
                crate::runtime::quest_apply::content_group_roster(self, &session, actor_id).await;
            if roster.is_empty() {
                // A content script whose director has no members yet
                // (pre-AddMember). An empty X08 is the malformed shape
                // the client hard-crashes on (see the party-trio note
                // below) — skip rather than emit a zero-member group.
                tracing::debug!(
                    session = session_id,
                    director = format!("0x{:08X}", active.director_actor_id),
                    "content group trio skipped at zone-in: empty director roster",
                );
            } else {
                let mut members: Vec<tx::groups::GroupMember> = Vec::with_capacity(roster.len());
                for &mid in &roster {
                    // Name resolution mirrors the pre-warp emission:
                    // registry display name, synthetic `bnpc_<id>`
                    // fallback for a not-yet-registered member.
                    let name = if let Some(h) = registry.get(mid).await {
                        let c = h.character.read().await;
                        c.base.display_name().to_string()
                    } else {
                        format!("bnpc_{mid:08X}")
                    };
                    members.push(tx::groups::GroupMember {
                        actor_id: mid,
                        localized_name: -1,
                        unknown2: 0,
                        flag1: false,
                        is_online: true,
                        name,
                    });
                }
                let sequence_id = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or_default();
                for mut sub in build_content_group_trio(
                    actor_id,
                    active.parent_zone_id as u64,
                    sequence_id,
                    &members,
                ) {
                    sub.set_target_id(session_id);
                    client.send_bytes(sub.to_bytes()).await;
                }
                tracing::info!(
                    session = session_id,
                    director = format!("0x{:08X}", active.director_actor_id),
                    roster = members.len(),
                    "content group trio re-sent in zone-in bundle (MeteorReborn Player.cs:625-629 parity)",
                );
            }
        }

        // Solo-party group sync. Decompiled
        // `CharaBaseClass:getPlayerParty` (proto[2] of
        // `script/729s9/729s989r57y9rr.le.lpb`) is literally
        //     return self:_getExtendedTemporaryGroup(10001)
        // and 10001 == 0x2711 == TYPEID_PARTY — so the party object
        // the client's `DepictionJudge:judgeNameplate` dereferences
        // is a 0x017C-registered group whose extended-temp key is
        // the party type id. The nameplate renderer assumes
        // getPlayerParty() is non-nil and immediately SELFs
        // `_getOccupancyGroup` on it (proto[0] #7 at line ~907 of
        // `script/0p635/…`).
        //
        // Byte-diff against Meteor's Asdf 0x017C/D/E/F surfaced
        // three field-level misses from the first stab:
        //   1. 0x017C localizedNameId = -1, not 0 (wiki: "-1 if
        //      custom name used", and our custom name is "" so it
        //      still counts).
        //   2. 0x017D numMembers = 1, not 0 (the solo party has
        //      ONE member — the player themselves).
        //   3. 0x017F member[0] populated with actor_id + is_online
        //      + player's name. Empty X08 is what the client treats
        //      as malformed and hard-crashes on.
        {
            let location_code = zone_actor_id as u64;
            let sequence_id = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or_default();
            // Roster: the player/leader row first (localized_name=-1 ⇒
            // use custom name; is_self=true ⇒ row flag 0 — retail flags
            // every NON-self row, see `row_for_actor`'s doc; is_online=
            // true since they're obviously logged in), then one row per
            // `session.transient_party_members` entry — the accumulated
            // `currentParty:AddMember` calls from content scripts (e.g.
            // the man0l0 deck tutorial's Y'shtola + Sthalmann). The
            // script's pre-warp AddMember trio already carried the full
            // roster, but re-emitting the SAME group_index here with a
            // hardcoded single-member roster made the client REPLACE it,
            // emptying the party HUD at zone-in. Name resolution mirrors
            // `quest_apply::emit_party_group_trio`: registry display
            // name, synthetic `bnpc_<id>` fallback for a not-yet-
            // registered member (rare race window). (Garlemald-Server
            // #46.)
            // The player's party (crate::parties) comes before the
            // content allies.
            let roster_ids = crate::parties::roster(actor_id, &session.transient_party_members);
            let mut members = Vec::with_capacity(1 + roster_ids.len());
            members.push(tx::groups::GroupMember::row_for_actor(
                actor_id,
                &actor_name,
                display_name_id,
                true,
            ));
            // (id, name, display_name_id, position) per non-self roster
            // member — position feeds the per-member 0x018D map marker
            // below; `None` when the member isn't in the registry yet;
            // display_name_id feeds the 0x018B row (real id for
            // game-data NPCs, 0xFFFFFFFF for custom-named actors). Row
            // encoding via `GroupMember::row_for_actor`: an NPC ally
            // (empty display name) must ship `localized_name =
            // display_name_id` or the client's PartyParameterWidget
            // draws nothing for the row (see the helper's doc —
            // Garlemald-Server #46, round 4).
            let mut member_details: Vec<(u32, String, u32, Option<common::Vector3>)> = Vec::new();
            for &mid in &roster_ids {
                // Defensive: the transient list excludes the leader by
                // convention (see `Session.transient_party_members`), but
                // slot[0] must stay the requester, so skip a stray self id.
                if mid == actor_id {
                    continue;
                }
                let (row, name, member_display_name_id, member_pos) =
                    if let Some(h) = registry.get(mid).await {
                        let c = h.character.read().await;
                        // 0x018B display-name id follows the X08 row
                        // convention: a game-data NPC (empty display
                        // name) resolves by its localized id; a
                        // custom-named actor ships 0xFFFFFFFF and the
                        // name string wins.
                        let dnid = if c.base.display_name().is_empty() {
                            c.base.display_name_id
                        } else {
                            tx::groups::SET_GROUP_LAYOUT_ID_PLAYER_DISPLAY_NAME
                        };
                        (
                            tx::groups::GroupMember::row_for_actor(
                                mid,
                                c.base.display_name(),
                                c.base.display_name_id,
                                false,
                            ),
                            c.base.display_name().to_string(),
                            dnid,
                            Some(c.base.position()),
                        )
                    } else {
                        tracing::warn!(
                            session = session_id,
                            member = format!("0x{mid:08X}"),
                            "zone-in party roster: member not in registry, using placeholder name",
                        );
                        let placeholder = format!("bnpc_{mid:08X}");
                        (
                            tx::groups::GroupMember::row_for_actor(mid, &placeholder, 0, false),
                            placeholder,
                            tx::groups::SET_GROUP_LAYOUT_ID_PLAYER_DISPLAY_NAME,
                            None,
                        )
                    };
                member_details.push((mid, name, member_display_name_id, member_pos));
                members.push(row);
            }
            // Group id from the shared fresh-per-composition scheme:
            // solo keeps the immutable login id; a multi-member roster
            // ships under a NEW id keyed by the session's composition
            // ordinal — re-sending a changed roster under an id the
            // client already registered is ignored (#46 round 5 wire
            // finding; see `party_group_index`'s doc). The 0x018D/
            // 0x018B companions below MUST carry this same id: retail's
            // `invite_join_party.pcapng` shows one id shared by the
            // party trio (frame#92) and every 0x018D (frames #9..#96).
            let group_index = crate::parties::solo_group(actor_id)
                .filter(|_| members.len() <= 1)
                .unwrap_or_else(|| {
                    tx::groups::party_group_index(
                        actor_id,
                        members.len(),
                        session.party_group_ordinal,
                    )
                });
            let mut offset = 0usize;
            let group_pkts = vec![
                tx::groups::build_group_header(
                    actor_id,
                    location_code,
                    sequence_id,
                    group_index,
                    tx::groups::GROUP_TYPE_PLAYER_PARTY,
                    -1,
                    "",
                    members.len() as u32,
                ),
                tx::groups::build_group_members_begin(
                    actor_id,
                    location_code,
                    sequence_id,
                    group_index,
                    members.len() as u32,
                ),
                tx::groups::build_group_members_x08(
                    actor_id,
                    location_code,
                    sequence_id,
                    &members,
                    &mut offset,
                ),
                tx::groups::build_group_members_end(
                    actor_id,
                    location_code,
                    sequence_id,
                    group_index,
                ),
            ];
            for mut sub in group_pkts {
                sub.set_target_id(session_id);
                client.send_bytes(sub.to_bytes()).await;
            }
            if members.len() > 1 {
                let mut sub = crate::parties::owner_packet(
                    actor_id,
                    group_index,
                    crate::parties::leader_of(actor_id),
                );
                sub.set_target_id(session_id);
                client.send_bytes(sub.to_bytes()).await;
            }
            crate::parties::note_sent(actor_id, group_index);

            // 0x018D PartyMapMarkerUpdate — the "where is each party
            // member on the world map" overlay. Retail emits this on
            // a periodic interval (see wiki note); for now we send a
            // single solo-marker emission as part of the zone-in
            // bundle so the world map starts populated. A periodic
            // resend can be added later via a ticker hook.
            //
            // NOTE: `unknown` per-marker field is seeded as 0; wiki
            // describes it as opaque ("each player has a different
            // value"), and the client doesn't appear to validate it.
            // If a future capture lights up an actual constraint,
            // refine via a per-character salt.
            // One marker per roster member (retail keys the overlay off
            // the whole party). Members without a registry position (the
            // `bnpc_<id>` fallback path above) are skipped — a 0,0,0
            // marker would draw a bogus map dot.
            let mut markers = vec![tx::groups::PartyMapMarker {
                player_id: actor_id,
                unknown: 0,
                x: position.x,
                y: position.y,
                z: position.z,
                orientation: rotation,
            }];
            for (mid, _name, _dnid, member_pos) in &member_details {
                let Some(p) = member_pos else { continue };
                markers.push(tx::groups::PartyMapMarker {
                    player_id: *mid,
                    unknown: 0,
                    x: p.x,
                    y: p.y,
                    z: p.z,
                    orientation: 0.0,
                });
            }
            let mut sub = tx::groups::build_party_map_marker_update(
                actor_id,
                group_index,
                tx::groups::GROUP_TYPE_PLAYER_PARTY,
                &markers,
            );
            sub.set_target_id(session_id);
            client.send_bytes(sub.to_bytes()).await;

            // 0x018B SetGroupLayoutID — the row-level companion to the
            // 0x018D map-marker overlay (same playerGroupID space).
            // Tells the client what name + layout-id to draw in the
            // party-list row for this actor, even when the actor isn't
            // in render range. Retail emits one of these per party
            // member (we have one — the player themselves — for solo).
            //
            // `layout_id = 0` is the safe default for a player not
            // bound to a specific map object; retail captures show
            // this field can be nonzero (combat_skills.pcapng had
            // 0x131) but the exact derivation from zone state is
            // unclear and 0 is what Meteor's `mapObjLayoutId` defaults
            // to for un-bound actors.
            //
            // `unknown1 = 1` because the player is online (wiki
            // suggests 0/1 maps to offline/online — confirmed by
            // captures where the same player flips from 0 → 1 when
            // rolling between captures, but solo-self captures
            // observed value 0 too; pick 1 here since we know the
            // player is logged in).
            let mut sub = tx::groups::build_set_group_layout_id(
                actor_id,
                group_index,
                actor_id,
                tx::groups::SET_GROUP_LAYOUT_ID_PLAYER_DISPLAY_NAME,
                0,
                1,
                &actor_name,
            );
            sub.set_target_id(session_id);
            client.send_bytes(sub.to_bytes()).await;
            // …and one row per transient roster member. Display-name id
            // follows the X08 roster convention above: a game-data NPC
            // ally (empty display name) ships its REAL localized id so
            // the client resolves the row label from its text sheets;
            // custom-named actors ship 0xFFFFFFFF and the name string
            // wins. (#46 round 5 — these rows used to hardcode the
            // player sentinel, leaving NPC rows label-less.)
            for (mid, name, member_display_name_id, _member_pos) in &member_details {
                let mut sub = tx::groups::build_set_group_layout_id(
                    actor_id,
                    group_index,
                    *mid,
                    *member_display_name_id,
                    0,
                    1,
                    name,
                );
                sub.set_target_id(session_id);
                client.send_bytes(sub.to_bytes()).await;
            }
        }

        // Retail actor-cleanup commit — the Mass Delete KEEP-LIST trio.
        // Retail warps (return_to_inn / move_out_of_room /
        // teleport_to_gridania pcaps) never wipe the old zone's actors
        // ahead of the bundle: they populate the destination first,
        // then send 0x0006 (start) + 0x0008 exempt lists naming every
        // just-spawned actor + the 0x0007 commit, which deletes
        // everything NOT listed. Decomp of the commit handler
        // (FUN_004dc690 case 7, 2026-06-12): my-player, the world/debug
        // masters, the event partner, and 0xC0-band ids are protected
        // unconditionally — the trio can never delete the player; the
        // old bare-wipe-first shape stripped the NPC/scene actors
        // mid-reload instead. Retail's login flow carries no trio at
        // all (login.pcapng), so login-style callers pass
        // `commit_keep_list = false`; the same-zone content warp keeps
        // its pmeteor-verified bare-wipe shape and also passes false.
        // Emitted before the quest-ENPC SetEventStatus replay to match
        // retail's ordering (spawns → keep-list → 0x0136 batch).
        if commit_keep_list {
            let mut keep: Vec<u32> = vec![
                actor_id,
                DEBUG_ACTOR_ID,
                WORLD_MASTER_ACTOR_ID,
                zone_actor_id,
            ];
            keep.extend(spawned_npc_ids.iter().copied());
            if let Some(spec) = &login_director_spec {
                keep.push(spec.actor_id);
            }
            if let Some(active) = session.active_content_script.as_ref() {
                keep.push(active.director_actor_id);
            }
            keep.sort_unstable();
            keep.dedup();
            let mut start =
                crate::packets::send::handshake::build_mass_delete_actor_start(actor_id);
            start.set_target_id(session_id);
            client.send_bytes(start.to_bytes()).await;
            // Retail chunks the exempt ids through 0x0008 bodies — ≤8
            // ids per packet observed in every capture (the format's
            // capacity is 11).
            for chunk in keep.chunks(8) {
                let mut sub =
                    crate::packets::send::handshake::build_mass_delete_actor_x11(actor_id, chunk);
                sub.set_target_id(session_id);
                client.send_bytes(sub.to_bytes()).await;
            }
            let mut end = crate::packets::send::handshake::build_delete_all_actors(actor_id);
            end.set_target_id(session_id);
            client.send_bytes(end.to_bytes()).await;
            tracing::info!(
                session = session_id,
                kept = keep.len(),
                "mass-delete keep-list committed (retail warp cleanup)",
            );
        }

        // Quest-ENPC re-emission. SetEventStatus + quest-graphic
        // broadcasts fire when a quest mutates (StartSequence /
        // UpdateENPCs) — but a sequence bump immediately before a warp
        // (man0g0's StartSequence(10) → DoZoneChange) runs while the
        // player's zone holds no matching NPC, so every broadcast is
        // skipped ("no live NPC" ×7 in the live log) and the new zone's
        // quest NPCs render without their talk icons / event statuses.
        // The QuestState mutations themselves landed fine; re-emit the
        // CURRENT registrations now that this zone's populace is in the
        // bundle. NPCs not in this zone skip harmlessly (same lookup the
        // original broadcast uses). (Garlemald-Server #28, req 4.)
        let mut active_enpcs: Vec<crate::actor::quest::QuestEnpc> = {
            let c = actor_handle.character.read().await;
            c.quest_journal
                .slots
                .iter()
                .flatten()
                .flat_map(|q| q.state.current.values().copied())
                .collect()
        };
        // One send per NPC: the broadcast merges every quest on it (#716).
        let mut seen_classes = HashSet::new();
        active_enpcs.retain(|e| seen_classes.insert(e.actor_class_id));
        //
        // NPCs this bundle spawned already carry that state; a second
        // SetEventStatus set + quest graphic for them is a duplicate in the
        // same bundle (#601, launcher #71).
        for enpc in active_enpcs {
            if spawned_quest_classes.contains(&enpc.actor_class_id) {
                continue;
            }
            crate::runtime::quest_apply::broadcast_quest_enpc_update(
                actor_id, enpc, registry, self,
            )
            .await;
        }

        // KickEvent emission — DEFERRED to the very end of the bundle.
        // Per meteor-decomp `event_kick_receiver_decomp.md` slot 2, the
        // client silently drops `KickEvent (0x012F)` if the owner
        // actor's `+0x5c` flag isn't set, which requires the actor's
        // full spawn-packet sequence to have completed. By placing the
        // kick after every other subpacket has been sent (player
        // self-spawn + login director spawn + content director spawn +
        // nearby NPC respawns + group packets + party-marker packets),
        // we guarantee the target actor is fully alive client-side
        // before the kick fires.
        //
        // For OPENING (no warp): the kick still works because all the
        // spawn packets land in the same bundle, in order, and the
        // client processes them in order.
        //
        // For SEQ_005 (with warp): the post-warp `DeleteAllActors`
        // wiped the client's actor list, so the bundle's job is to
        // re-establish every actor; the kick at the end of the bundle
        // sees them all alive.
        if let Some(kick) = pending_kick_event {
            let mut sub = tx::events::build_kick_event(
                kick.trigger_actor_id,
                kick.owner_actor_id,
                &kick.event_name,
                tx::events::script_kick_event_type(kick.owner_actor_id),
                &kick.args,
            );
            sub.set_target_id(session_id);
            client.send_bytes(sub.to_bytes()).await;
            tracing::info!(
                trigger = kick.trigger_actor_id,
                owner = kick.owner_actor_id,
                event = %kick.event_name,
                args = kick.args.len(),
                "KickEventPacket emitted at end of zone-in bundle (after all spawns)"
            );
            // Clear the pending capture so a subsequent `send_zone_in_bundle`
            // (e.g. a future warp without a fresh `LC::KickEvent`) doesn't
            // re-emit a stale kick.
            if let Some(mut snap) = self.session(session_id).await {
                snap.pending_kick_event = None;
                self.upsert_session(snap).await;
            }
        }

        tracing::info!(
            session = session_id,
            actor = actor_id,
            zone = zone_actor_id,
            "zone-in bundle dispatched",
        );
    }

    /// Lightweight port of `DoSeamlessZoneChange`. Used when the player
    /// crosses a seamless boundary into an adjacent zone — the client
    /// doesn't see a full zone-in cutscene; we just move their projection.
    pub async fn do_seamless_zone_change(
        &self,
        actor_id: u32,
        session_id: u32,
        destination_zone_id: u32,
        position: Vector3,
    ) -> Result<()> {
        let Some(dest_zone) = self.zone(destination_zone_id).await else {
            return Ok(());
        };

        // Pop the actor projection out of whatever zone held it, add it
        // to the new one, clear any merged-secondary-zone reference.
        let old_zone_id = {
            let sessions = self.sessions.read().await;
            sessions
                .get(&session_id)
                .map(|s| s.current_zone_id)
                .unwrap_or(0)
        };
        if let Some(old) = self.zone(old_zone_id).await {
            let mut ob = crate::zone::outbox::AreaOutbox::new();
            old.write().await.core.remove_actor(actor_id, &mut ob);
        }
        if let Some(dest) = self.zone(destination_zone_id).await {
            let mut ob = crate::zone::outbox::AreaOutbox::new();
            let mut dest = dest.write().await;
            dest.core.add_actor(
                crate::zone::area::StoredActor {
                    actor_id,
                    kind: crate::zone::area::ActorKind::Player,
                    position,
                    grid: (0, 0),
                    is_alive: true,
                },
                &mut ob,
            );
            // Walking in is always into the open zone. A player keeps the
            // copy tag of a zone they warped out of mid-duty (`remove_actor`
            // leaves it; a warp clears only its destination's), and a stale
            // tag here pairs them with that copy's actors only: the zone's
            // own NPCs and monsters never stream (#705).
            dest.core.set_instance(actor_id, 0);
        }

        // Update session bookkeeping. Clear the merged-zone latch;
        // KEEP `actor_instance_list` — a seamless flip sends no
        // client-side deletes, so the client's actor table survives the
        // crossing intact and wiping the list forced a duplicate full
        // re-stream of actors the client already held. The duplicate
        // re-AddActor left the actor RunEventFunction-unready client-
        // side (the Charlys first-talk softlock; see
        // reference_ffxiv_1x_actor_event_flags — a re-add resets the
        // receiver's +0x5c/+0x7d readiness gates mid-stream). The
        // post-flip `send_instance_update` filters against the retained
        // list, so only genuinely new destination-zone actors stream;
        // the next REAL zone-in (`send_zone_in_bundle`, which does mass-
        // delete + full respawn) still resets the list to its bundle
        // set. (Garlemald-Server #46 / #9.)
        {
            let mut sessions = self.sessions.write().await;
            if let Some(session) = sessions.get_mut(&session_id) {
                session.current_zone_id = destination_zone_id;
                session.merged_zone_id = None;
            }
        }

        // Tell the CLIENT about the crossing. A flip that moved only
        // server-side bookkeeping left the client inside zone-133
        // geometry while still holding zone-230 context, and its talk
        // sender (decomp `PlayerBaseClass.lua:98-160` gate) silently
        // refused to start events against the new zone's actors — the
        // Limsa seamless softlock: repeated RX 0x00CD target-selects on
        // Baderon with ZERO 0x012D EventStart (23:48 / 00:11-00:12 wire
        // windows), re-blocking Baderon after every warp landing.
        // pmeteor's `Player.SendSeamlessZoneInPackets` (Player.cs:637)
        // ships SetMusic + SetWeather + SetMap on every flip
        // (WorldManager.cs:709-737); the decomp additionally shows the
        // client needs the DESTINATION zone's AreaMaster ScriptBind
        // (e.g. src=0x00000085 `_areaMaster@08500` class
        // ZoneMasterSeaS0) — present in every login bundle, previously
        // never sent on a flip. NO actor deletes/re-adds here: the
        // no-delete flip design stands (see the `actor_instance_list`
        // note above — a re-AddActor resets the receiver's +0x5c/+0x7d
        // event-readiness gates mid-stream). The area master's own
        // AddActor is immediately followed by its fresh ScriptBind, so
        // it ends the crossing event-ready even on repeated back-and-
        // forth flips. (Garlemald-Server #46, round 4.)
        // A `!setmusic` pick carries over the border.
        let music_choice = self.session(session_id).await.and_then(|s| s.music_choice);
        // The stage the last full zone-in worked out carries over too.
        let dalamud_stage = self.dalamud_stage_for(session_id).await;
        if let Some(client) = self.client(session_id).await {
            let (
                zone_actor_id,
                region_id,
                bgm_day,
                zone_name,
                class_path,
                class_name,
                can_ride_chocobo,
                can_stealth,
                is_inn,
                is_instance_raid,
            ) = {
                let z = dest_zone.read().await;
                (
                    z.core.actor_id,
                    z.core.region_id as u32,
                    z.core.bgm_day,
                    z.core.zone_name.clone(),
                    z.core.class_path.clone(),
                    z.core.class_name.clone(),
                    z.core.can_ride_chocobo,
                    z.core.can_stealth,
                    z.core.is_inn,
                    z.core.is_instance_raid,
                )
            };
            let mut subpackets: Vec<common::subpacket::SubPacket> = Vec::new();
            // Music mode 0x04 = EFFECT_FADEIN — pmeteor's flip uses the
            // fade (SendSeamlessZoneInPackets), unlike the login
            // bundle's 0x01 EFFECT_IMMEDIATE.
            push_zone_header_packets(
                &mut subpackets,
                actor_id,
                dalamud_stage,
                music_choice.unwrap_or(
                    crate::seasonal::zone_look(destination_zone_id)
                        .1
                        .unwrap_or(bgm_day),
                ),
                0x04,
                self.zone_weather(destination_zone_id),
                self.world_settings.weather_transition,
                region_id,
                zone_actor_id,
            );
            // Destination AreaMaster — full 7-packet master spawn
            // (AddActor + Speed + Position + Name + State + IsZoning +
            // ScriptBind), same shape the login bundle sends. Flips are
            // public↔public by construction, so the PUBLIC Zone bind
            // applies.
            push_master_spawn(
                &mut subpackets,
                zone_actor_id,
                format!("_areaMaster@{:05X}", zone_actor_id << 8),
                class_name,
                public_zone_bind_params(
                    &class_path,
                    &zone_name,
                    can_ride_chocobo,
                    can_stealth,
                    is_inn,
                    is_instance_raid,
                ),
            );
            for mut sub in subpackets {
                // Untargeted subpackets are dropped by the world-server
                // proxy fan-out — stamp every one.
                sub.set_target_id(session_id);
                client.send_bytes(sub.to_bytes()).await;
            }
        } else {
            tracing::debug!(
                session = session_id,
                "seamless zone change: no client handle — crossing packets skipped",
            );
        }

        tracing::info!(
            actor = format!("0x{actor_id:08X}"),
            session = session_id,
            from = old_zone_id,
            to = destination_zone_id,
            "seamless zone change (destination SetMap header + area-master bind emitted)",
        );
        Ok(())
    }

    /// Lightweight port of `MergeZones`. Pulls actors from `mergedZoneId`
    /// into the player's view (logically — the session carries `zoneId2`
    /// so range queries expand to include the secondary zone). No
    /// primary-zone change happens.
    pub async fn merge_zones(
        &self,
        actor_id: u32,
        session_id: u32,
        merged_zone_id: u32,
        position: Vector3,
    ) -> Result<()> {
        let Some(merged) = self.zone(merged_zone_id).await else {
            return Ok(());
        };
        // Add a projection of the player into the merged zone too. The
        // game loop then broadcasts to the merged zone's grid as well.
        let mut ob = crate::zone::outbox::AreaOutbox::new();
        {
            let mut merged = merged.write().await;
            merged.core.add_actor(
                crate::zone::area::StoredActor {
                    actor_id,
                    kind: crate::zone::area::ActorKind::Player,
                    position,
                    grid: (0, 0),
                    is_alive: true,
                },
                &mut ob,
            );
            // Open-zone projection, same as `do_seamless_zone_change` (#705).
            merged.core.set_instance(actor_id, 0);
        }
        // Record the merge so `seamless_check` doesn't re-fire it every
        // position tick (C# `player.zone2` / the `zoneId2 != 0` guard).
        {
            let mut sessions = self.sessions.write().await;
            if let Some(session) = sessions.get_mut(&session_id) {
                session.merged_zone_id = Some(merged_zone_id);
            }
        }
        tracing::info!(
            actor = format!("0x{actor_id:08X}"),
            session = session_id,
            merged = merged_zone_id,
            "seamless zone merge",
        );
        Ok(())
    }

    /// For a player in a duty copy run in a field zone (where
    /// `seamless_check` is skipped): whether `position` stands in a
    /// neighbouring zone's seamless box, i.e. past the edge of the duty's
    /// zone (#708). Read-only.
    pub async fn duty_step_leaves_zone(&self, session_id: u32, position: Vector3) -> bool {
        let Some(s) = self.session(session_id).await else {
            return false;
        };
        let Some(zone) = self.zone(s.current_zone_id).await else {
            return false;
        };
        let region_id = zone.read().await.core.region_id as u32;
        let bounds = self.seamless_boundaries_for(region_id).await;
        crate::data::in_neighbouring_zone_box(&bounds, s.current_zone_id, position.x, position.z)
    }

    /// Records (or clears) the player's last spot inside a field duty's
    /// zone; see `Session::duty_inside_position`.
    pub async fn set_duty_inside_position(
        &self,
        session_id: u32,
        at: Option<(f32, f32, f32, f32)>,
    ) {
        let mut sessions = self.sessions.write().await;
        if let Some(s) = sessions.get_mut(&session_id) {
            s.duty_inside_position = at;
        }
    }

    /// Whether to tell the player again they're about to leave their duty:
    /// once per `DUTY_EDGE_TELL_MS` (#708). Records the time when it says yes.
    pub async fn duty_edge_tell_due(&self, session_id: u32, now_ms: u64) -> bool {
        const DUTY_EDGE_TELL_MS: u64 = 5_000;
        let mut sessions = self.sessions.write().await;
        let Some(s) = sessions.get_mut(&session_id) else {
            return false;
        };
        if s.duty_edge_told_ms != 0 && now_ms < s.duty_edge_told_ms + DUTY_EDGE_TELL_MS {
            return false;
        }
        s.duty_edge_told_ms = now_ms;
        true
    }

    /// `SeamlessCheck(player)` port. Drives all three possible outcomes:
    ///
    /// * Inside zone-1 box but primary zone isn't zone 1 → fire
    ///   `do_seamless_zone_change` to zone 1.
    /// * Inside zone-2 box but primary zone isn't zone 2 → fire to zone 2.
    /// * Inside the merge strip → fire `merge_zones` with whichever zone
    ///   isn't already primary.
    pub async fn seamless_check(
        &self,
        actor_id: u32,
        session_id: u32,
        position: Vector3,
    ) -> SeamlessResult {
        // Which region is this player in? Also read the merged-zone
        // latch so the per-tick check has an "already there" early-out
        // (mirror C# `WorldManager.SeamlessCheck`'s `zoneId2 == 0` /
        // `zoneId2 == merged` guards — without them every position
        // packet in a boundary box re-fires the change/merge).
        let (region_id, current_zone_id, merged_zone_id) = match self.session(session_id).await {
            Some(s) => {
                let zone = self.zone(s.current_zone_id).await;
                let region = match zone {
                    Some(z) => z.read().await.core.region_id as u32,
                    None => return SeamlessResult::None,
                };
                (region, s.current_zone_id, s.merged_zone_id)
            }
            None => return SeamlessResult::None,
        };

        let bounds = self.seamless_boundaries_for(region_id).await;
        for b in &bounds {
            // Only the boundaries of the zone the player stands in. A
            // dungeon or interior shares its region with the field zones
            // (Shposhae is region 101 like Limsa and La Noscea), and its
            // own coordinates can fall inside a field boundary's box: the
            // check then moved the player out of the dungeon (#699).
            if current_zone_id != b.zone_id_1 && current_zone_id != b.zone_id_2 {
                // A boundary of the zone the player is merged with still
                // counts for that zone's own box: walking out of a merge
                // strip past the edge of its boxes (the road north of
                // Eastern / Western La Noscea's strip, #711) leaves the
                // player in the old zone, and the merged zone's next
                // boundary (Western La Noscea into Limsa) is then the
                // first box they meet. Entering the merged zone's box there
                // moves them into it. Other zones' boxes and strips in
                // that row stay ignored, as #699 needs.
                if let Some(merged) = merged_zone_id {
                    let in_merged_box = (b.zone_id_1 == merged
                        && check_pos_in_bounds(
                            position.x, position.z, b.zone1_x1, b.zone1_y1, b.zone1_x2, b.zone1_y2,
                        ))
                        || (b.zone_id_2 == merged
                            && check_pos_in_bounds(
                                position.x, position.z, b.zone2_x1, b.zone2_y1, b.zone2_x2,
                                b.zone2_y2,
                            ));
                    if in_merged_box {
                        let _ = self
                            .do_seamless_zone_change(actor_id, session_id, merged, position)
                            .await;
                        return SeamlessResult::ZoneChanged(merged);
                    }
                }
                continue;
            }
            if check_pos_in_bounds(
                position.x, position.z, b.zone1_x1, b.zone1_y1, b.zone1_x2, b.zone1_y2,
            ) {
                if current_zone_id == b.zone_id_1 && merged_zone_id.is_none() {
                    return SeamlessResult::InsideZoneOne;
                }
                if current_zone_id == b.zone_id_1 {
                    // Primary already correct; just drop the merge latch
                    // (we walked from the strip back into our own box).
                    let mut sessions = self.sessions.write().await;
                    if let Some(s) = sessions.get_mut(&session_id) {
                        s.merged_zone_id = None;
                    }
                    return SeamlessResult::InsideZoneOne;
                }
                let _ = self
                    .do_seamless_zone_change(actor_id, session_id, b.zone_id_1, position)
                    .await;
                return SeamlessResult::ZoneChanged(b.zone_id_1);
            }
            if check_pos_in_bounds(
                position.x, position.z, b.zone2_x1, b.zone2_y1, b.zone2_x2, b.zone2_y2,
            ) {
                if current_zone_id == b.zone_id_2 && merged_zone_id.is_none() {
                    return SeamlessResult::InsideZoneTwo;
                }
                if current_zone_id == b.zone_id_2 {
                    let mut sessions = self.sessions.write().await;
                    if let Some(s) = sessions.get_mut(&session_id) {
                        s.merged_zone_id = None;
                    }
                    return SeamlessResult::InsideZoneTwo;
                }
                let _ = self
                    .do_seamless_zone_change(actor_id, session_id, b.zone_id_2, position)
                    .await;
                return SeamlessResult::ZoneChanged(b.zone_id_2);
            }
            if check_pos_in_bounds(
                position.x, position.z, b.merge_x1, b.merge_y1, b.merge_x2, b.merge_y2,
            ) {
                let merged = if current_zone_id == b.zone_id_1 {
                    b.zone_id_2
                } else {
                    b.zone_id_1
                };
                // Already merged with this neighbour — don't re-fire.
                if merged_zone_id == Some(merged) {
                    return SeamlessResult::ZoneMerged(merged);
                }
                let _ = self
                    .merge_zones(actor_id, session_id, merged, position)
                    .await;
                return SeamlessResult::ZoneMerged(merged);
            }
        }
        SeamlessResult::None
    }

    /// Relay a player's movement (0x00CF MoveActorToPosition) to the
    /// clients that have them spawned — Meteor's per-tick
    /// `CreatePositionUpdatePacket` broadcast for players. Only sessions
    /// whose `known_players` holds the mover get it: a move for an actor
    /// the client never spawned has nothing to land on.
    pub async fn broadcast_player_move(
        &self,
        actor_id: u32,
        session_id: u32,
        position: Vector3,
        rotation: f32,
        move_state: u16,
    ) {
        let Some(zone_id) = self.session(session_id).await.map(|s| s.current_zone_id) else {
            return;
        };
        let Some(zone_arc) = self.zone(zone_id).await else {
            return;
        };
        let watchers: Vec<u32> = {
            let z = zone_arc.read().await;
            z.core
                .actors_around(actor_id, MONSTER_DESPAWN_RADIUS)
                .into_iter()
                .filter(|a| matches!(a.kind, crate::zone::area::ActorKind::Player))
                .map(|a| a.actor_id)
                .collect()
        };
        if watchers.is_empty() {
            return;
        }
        let bytes = crate::packets::send::actor::build_move_actor_to_position(
            actor_id, position.x, position.y, position.z, rotation, move_state,
        );
        for watcher in watchers {
            // A player's actor id is their session id in this server.
            let knows = self
                .session(watcher)
                .await
                .is_some_and(|s| s.known_players.contains(&actor_id));
            if !knows {
                continue;
            }
            if let Some(client) = self.client(watcher).await {
                let mut sub = bytes.clone();
                sub.set_target_id(watcher);
                client.send_bytes(sub.to_bytes()).await;
            }
        }
    }

    /// Spawn `new` other players to this client and remove `gone` ones,
    /// keeping `session.known_players` in step.
    async fn sync_known_players(
        &self,
        registry: &crate::runtime::actor_registry::ActorRegistry,
        client: &ClientHandle,
        session_id: u32,
        new: &[u32],
        gone: &[u32],
    ) {
        if new.is_empty() && gone.is_empty() {
            return;
        }
        for id in gone {
            let mut sub = crate::packets::send::actor::build_remove_actor(*id);
            sub.set_target_id(session_id);
            client.send_bytes(sub.to_bytes()).await;
        }
        let mut spawned = Vec::new();
        for id in new {
            let Some(handle) = registry.get(*id).await else {
                continue;
            };
            let mut bundle = Vec::new();
            push_other_player_spawn(&mut bundle, &*handle.character.read().await);
            // Their bazaar mark (#914).
            if crate::runtime::bazaar_apply::is_selling(*id) {
                bundle.extend(crate::runtime::bazaar_apply::flag_packets(*id, true));
            }
            for mut sub in bundle {
                sub.set_target_id(session_id);
                client.send_bytes(sub.to_bytes()).await;
            }
            spawned.push(*id);
        }
        let mut sessions = self.sessions.write().await;
        if let Some(s) = sessions.get_mut(&session_id) {
            for id in gone {
                s.known_players.remove(id);
            }
            s.known_players.extend(spawned.iter().copied());
        }
        tracing::debug!(
            session = session_id,
            spawned = ?spawned,
            removed = ?gone,
            "send_instance_update: other players",
        );
    }

    /// Removes `actor_id` from every client that has it spawned and from
    /// those sessions' `actor_instance_list`, so the next
    /// [`Self::send_instance_update`] streams it again with fresh spawn
    /// packets. Used when a monster respawns: its corpse has faded on the
    /// client, and the respawn's state change alone leaves it invisible
    /// (and untargetable) until the player relogs.
    pub async fn forget_actor_for_all_sessions(&self, actor_id: u32) {
        // A session whose zone-in bundle is still deferred (`pending_zone_in`)
        // holds its OLD zone's actors until the bundle's mass delete. It
        // forgets the id too, but gets no RemoveActor: the actor belongs to
        // the zone it is leaving, and a packet in the middle of the load is
        // one the bundle would have wiped anyway (#1047).
        let holders: Vec<u32> = {
            let mut sessions = self.sessions.write().await;
            sessions
                .iter_mut()
                .filter_map(|(id, s)| {
                    (s.actor_instance_list.remove(&actor_id) && s.pending_zone_in.is_none())
                        .then_some(*id)
                })
                .collect()
        };
        for session_id in holders {
            if let Some(client) = self.client(session_id).await {
                let mut sub = crate::packets::send::actor::build_remove_actor(actor_id);
                sub.set_target_id(session_id);
                client.send_bytes(sub.to_bytes()).await;
            }
        }
    }

    /// Continuous actor-instance update — the per-movement spawn stream
    /// (port of C# `Session.UpdateInstance` / `Player.SendInstanceUpdate`,
    /// PacketProcessor.cs:163). garlemald previously emitted populace
    /// spawns ONLY once, in `send_zone_in_bundle`'s warp-time
    /// `actors_around(50)` scan — so any actor more than 50y from a warp
    /// point (the whole Camp Bearded Rock approach after the Zephyr Gate
    /// seamless crossing) never reached the client. This fans in the
    /// actors that have walked into range since the last update — in the
    /// player's own zone AND in its seamless partner zones (pmeteor's
    /// dual `zone` + `zone2` scan, Player.cs:2285-2288; the Drowning
    /// Wench population lives in partner zone 133 while the player roams
    /// 230).
    ///
    /// It spawns newly-in-range actors and records them in
    /// `session.actor_instance_list`. Open-world monsters are removed again
    /// past [`MONSTER_DESPAWN_RADIUS`] (pmeteor sends RemoveActor on the
    /// diff). Quest cast (`crate::quest_cast`) comes in when the player's
    /// quest step names them and goes again, once the player is
    /// [`QUEST_CAST_LEAVE_RADIUS`] away, when it no longer does. Town
    /// NPCs, the partner zones' too, are removed past
    /// [`POPULACE_DESPAWN_RADIUS`]: a client holding about 190 actors
    /// had no room left for a cutscene's cast (#494).
    ///
    /// Private-area instances get their full population at zone-in (no
    /// radius scan) and are skipped here. Content instances DO stream:
    /// they are the only path that renders content NPCs the warp bundle
    /// deferred (the man0l1 0x16 escort keeps its bundle to the player's
    /// reload only) — without it the escort's 8 ankle biters never
    /// receive an AddActor and fight invisibly (wire-proven: Sisipu died
    /// to an unrendered mob). Safe by construction: INSTANCE_STREAM_RADIUS
    /// (100) exceeds the escort's ENGAGE_RADIUS (18) + PLAYER_LEASH (15)
    /// and the controller's MAX_DETECT_DISTANCE (20), so a mob always
    /// renders before it can reach or aggro the player. (#46.)
    /// Takes every open-world monster the client has spawned out of its
    /// view (populace and quest NPCs stay, as in [`Self::send_instance_update`]).
    /// For a content instance entered in place, where no zone-in wipe
    /// clears the public zone's monsters first.
    pub async fn remove_open_world_monsters(&self, session_id: u32) {
        let Some(session) = self.session(session_id).await else {
            return;
        };
        let Some(zone_arc) = self.zone(session.current_zone_id).await else {
            return;
        };
        let Some(client) = self.client(session_id).await else {
            return;
        };
        let ids: Vec<u32> = {
            let z = zone_arc.read().await;
            session
                .actor_instance_list
                .iter()
                .copied()
                .filter(|id| (id & CONTENT_ACTOR_BAND_BIT) == 0)
                .filter(|id| {
                    z.core
                        .find_actor(*id)
                        .is_some_and(|a| matches!(a.kind, crate::zone::area::ActorKind::BattleNpc))
                })
                .collect()
        };
        for id in &ids {
            let mut sub = crate::packets::send::actor::build_remove_actor(*id);
            sub.set_target_id(session_id);
            client.send_bytes(sub.to_bytes()).await;
        }
        let mut sessions = self.sessions.write().await;
        if let Some(s) = sessions.get_mut(&session_id) {
            for id in &ids {
                s.actor_instance_list.remove(id);
            }
        }
    }

    pub async fn send_instance_update(
        &self,
        registry: &crate::runtime::actor_registry::ActorRegistry,
        lua: Option<&std::sync::Arc<crate::lua::LuaEngine>>,
        actor_id: u32,
        session_id: u32,
    ) {
        let Some(session) = self.session(session_id).await else {
            return;
        };
        // Skip private-area routing (full population shipped at zone-in).
        if session.current_private_area_name.is_some() {
            return;
        }
        // Content-instance sessions stream too — but only once the client
        // has finished loading into the instance (it echoed its post-warp
        // zone-in, RX 0x0007 → `content_warp_acked`). Same gate as the
        // content onUpdate driver (runtime/ticker.rs:372): firing actor
        // packets at a still-loading client crashes it. (#46.)
        let in_content_instance = session
            .active_content_script
            .as_ref()
            .is_some_and(|a| session.current_zone_id == a.parent_zone_id);
        if in_content_instance && !session.content_warp_acked {
            return;
        }
        let Some(zone_arc) = self.zone(session.current_zone_id).await else {
            return;
        };
        let Some(client) = self.client(session_id).await else {
            return;
        };

        // Collect in-range NPC/Ally/BattleNpc neighbours the client does
        // NOT already have, holding the zone read-lock only for the scan.
        // The player's live grid position + region ride along for the
        // partner-zone point query below.
        // Quest-only gathering points closed to this player: not streamed
        // in, and dropped once their quest step is over.
        let quest_hidden = self.quest_hidden_gather_nodes_for(registry, actor_id).await;
        // Quest cast closed to this player: not streamed in, and taken
        // away once their quest no longer needs them and the player has
        // walked off (`QUEST_CAST_LEAVE_RADIUS`).
        // Seasonal NPCs gone for this player once they finished a quest
        // (`[[<event>.gone_after]]`) go the same way as quest cast.
        let gone_after = crate::seasonal::gone_after_quests();
        let (cast_view, seasonal_done) =
            if crate::quest_cast::any_tagged() || !gone_after.is_empty() {
                match registry.get(actor_id).await {
                    Some(h) => {
                        let c = h.character.read().await;
                        (
                            crate::quest_cast::any_tagged()
                                .then(|| crate::quest_cast::QuestView::of(&c.quest_journal)),
                            seasonal_quests_done(&gone_after, &c.quest_journal),
                        )
                    }
                    None => (None, Vec::new()),
                }
            } else {
                (None, Vec::new())
            };
        let cast_hidden = |id: u32| {
            cast_view
                .as_ref()
                .is_some_and(|v| crate::quest_cast::hidden(id, v))
                || crate::seasonal::actor_gone_for(id, &seasonal_done)
        };
        let (
            new_ids,
            mut far_ids,
            player_position,
            region_id,
            zone_name,
            new_players,
            gone_players,
        ): StreamScan = {
            let z = zone_arc.read().await;
            let center = z.core.find_actor(actor_id).map(|a| a.position);
            let ids = z
                .core
                .actors_around(actor_id, INSTANCE_STREAM_RADIUS)
                .into_iter()
                .filter(|a| a.actor_id != actor_id)
                // `actors_around` returns whole grid cells (up to ~1.5x the
                // radius); keep the exact radius so it stays inside
                // MONSTER_DESPAWN_RADIUS and edge monsters don't flicker
                // between streamed and removed every update.
                .filter(|a| {
                    center.is_none_or(|c| {
                        let (dx, dz) = (a.position.x - c.x, a.position.z - c.z);
                        dx * dx + dz * dz <= INSTANCE_STREAM_RADIUS * INSTANCE_STREAM_RADIUS
                    })
                })
                .filter(|a| {
                    matches!(
                        a.kind,
                        crate::zone::area::ActorKind::Npc
                            | crate::zone::area::ActorKind::BattleNpc
                            | crate::zone::area::ActorKind::Ally
                    )
                })
                // Inside a content instance stream ONLY content-band
                // actors — the same pmeteor per-Area-pool emulation as
                // `send_zone_in_bundle`'s keep-predicate (base-zone
                // populace shares the zone `core` but must stay invisible
                // to the instance view). The bundle's 0x16 /
                // `content_warp_acked` deferral needs no mirroring here:
                // this whole function is already gated on
                // `content_warp_acked` above. (#46.)
                .filter(|a| !in_content_instance || (a.actor_id & CONTENT_ACTOR_BAND_BIT) != 0)
                .map(|a| a.actor_id)
                .filter(|id| !session.actor_instance_list.contains(id))
                .filter(|id| !session.hidden_actors.contains(id))
                .filter(|id| !crate::runtime::monster_mode::is_hidden(*id))
                .filter(|id| !self.is_gather_node_resting_for(*id, actor_id))
                .filter(|id| !quest_hidden.contains(id))
                .filter(|id| !cast_hidden(*id))
                .collect();
            // Other players in range the client hasn't spawned yet. The
            // range query only pairs actors of one content copy, so inside
            // a copy these are the party members who entered with you.
            let players: Vec<u32> = {
                z.core
                    .actors_around(actor_id, INSTANCE_STREAM_RADIUS)
                    .into_iter()
                    .filter(|a| {
                        a.actor_id != actor_id
                            && matches!(a.kind, crate::zone::area::ActorKind::Player)
                            && !session.known_players.contains(&a.actor_id)
                            && center.is_none_or(|c| {
                                let (dx, dz) = (a.position.x - c.x, a.position.z - c.z);
                                dx * dx + dz * dz <= INSTANCE_STREAM_RADIUS * INSTANCE_STREAM_RADIUS
                            })
                    })
                    .map(|a| a.actor_id)
                    .collect()
            };
            // Known players who left: logged off, changed zone, or walked
            // past MONSTER_DESPAWN_RADIUS (the same hysteresis as monsters).
            let gone_players: Vec<u32> = session
                .known_players
                .iter()
                .copied()
                .filter(|id| match (z.core.find_actor(*id), center) {
                    (Some(a), Some(c)) => {
                        let (dx, dz) = (a.position.x - c.x, a.position.z - c.z);
                        !matches!(a.kind, crate::zone::area::ActorKind::Player)
                            || dx * dx + dz * dz > MONSTER_DESPAWN_RADIUS * MONSTER_DESPAWN_RADIUS
                            // went into (or out of) a content copy
                            || z.core.instance_of(*id) != z.core.instance_of(actor_id)
                    }
                    (Some(_), None) => false,
                    (None, _) => true,
                })
                .collect();
            // Open-world monsters and town NPCs the client has that are now
            // far away, and quest cast this player's quests are done with.
            // A quest ENPC update for an NPC that has gone waits until it
            // streams back in (`enpc_update_must_wait`, #522), and the
            // stream-in re-applies the quest's state. Content actors live
            // and die with their instance.
            let player_pos = z.core.find_actor(actor_id).map(|a| a.position);
            let far: Vec<u32> = match player_pos {
                Some(p) => session
                    .actor_instance_list
                    .iter()
                    .copied()
                    .filter(|id| (id & CONTENT_ACTOR_BAND_BIT) == 0)
                    .filter(|id| {
                        z.core.find_actor(*id).is_some_and(|a| {
                            let (dx, dz) = (a.position.x - p.x, a.position.z - p.z);
                            let d2 = dx * dx + dz * dz;
                            match a.kind {
                                crate::zone::area::ActorKind::BattleNpc => {
                                    d2 > MONSTER_DESPAWN_RADIUS * MONSTER_DESPAWN_RADIUS
                                }
                                // Town NPCs past the populace radius, and
                                // quest cast whose quest is done with them
                                // once the player is away: not under their
                                // nose, nor mid-scene with them.
                                crate::zone::area::ActorKind::Npc => {
                                    d2 > POPULACE_DESPAWN_RADIUS * POPULACE_DESPAWN_RADIUS
                                        || (d2 > QUEST_CAST_LEAVE_RADIUS * QUEST_CAST_LEAVE_RADIUS
                                            && cast_hidden(*id))
                                }
                                _ => false,
                            }
                        })
                    })
                    .collect(),
                None => Vec::new(),
            };
            (
                ids,
                far,
                player_pos,
                z.core.region_id as u32,
                z.core.zone_name.clone(),
                players,
                gone_players,
            )
        };
        // Town NPCs of the seamless partner zones (the other half of
        // Ul'dah, Limsa or Gridania) go the same way once they are far.
        if !in_content_instance && let Some(pos) = player_position {
            for id in self
                .partner_zone_far_populace(
                    region_id,
                    session.current_zone_id,
                    pos,
                    &session.actor_instance_list,
                )
                .await
            {
                if !far_ids.contains(&id) {
                    far_ids.push(id);
                }
            }
        }
        self.sync_known_players(registry, &client, session_id, &new_players, &gone_players)
            .await;
        for id in session.actor_instance_list.iter() {
            if quest_hidden.contains(id) && !far_ids.contains(id) {
                far_ids.push(*id);
            }
        }

        if !far_ids.is_empty() {
            for id in &far_ids {
                let mut sub = crate::packets::send::actor::build_remove_actor(*id);
                sub.set_target_id(session_id);
                client.send_bytes(sub.to_bytes()).await;
            }
            let mut sessions = self.sessions.write().await;
            if let Some(s) = sessions.get_mut(&session_id) {
                for id in &far_ids {
                    s.actor_instance_list.remove(id);
                }
            }
            tracing::debug!(
                actor = format!("0x{actor_id:08X}"),
                session = session_id,
                removed = far_ids.len(),
                "send_instance_update: removed out-of-range actors",
            );
        }

        // `(actor_id, owning-zone name)` per streamable actor — the zone
        // name feeds the generated actor name's zone abbreviation, so a
        // partner-zone actor must carry the PARTNER's name.
        let mut stream_list: Vec<(u32, String)> = new_ids
            .into_iter()
            .map(|id| (id, zone_name.clone()))
            .collect();
        // Seamless partner zones. pmeteor scans BOTH `zone` and `zone2`
        // in `Player.SendInstanceUpdate` (Player.cs:2285-2288) and keeps
        // the player's position updated in zone2's grid (Session.cs:
        // 119-120). Our merged-zone latch only flips inside a boundary's
        // merge strip — for Limsa those strips sit at the west bridge/
        // stairs and south stairs, never at the Drowning Wench plaza
        // entrance — so zone 133's 34 root-zone actors (Baderon et al.)
        // previously streamed only after a full primary-zone flip.
        // Deriving the partner set from the boundary table streams them
        // wherever the player stands. (#46 / Drowning Wench.)
        // Root-zone walking only — a content instance hides base
        // populace, so partner-zone actors (which are always base
        // populace) must not leak in either; mirrors the bundle's
        // seamless-scan guard. (#46.)
        if !in_content_instance && let Some(pos) = player_position {
            for (partner_id, _kind, partner_zone_name) in self
                .partner_zone_actors_around(region_id, session.current_zone_id, pos)
                .await
            {
                if !session.actor_instance_list.contains(&partner_id) {
                    stream_list.push((partner_id, partner_zone_name));
                }
            }
        }
        // Seasonal-event NPCs only while their event runs; quest cast only
        // for a player whose quest needs them.
        stream_list.retain(|(id, _)| !crate::seasonal::actor_hidden(*id) && !cast_hidden(*id));
        if stream_list.is_empty() {
            return;
        }

        // Snapshot the player's quest-driven ENPC states so a trigger
        // that streams in AFTER its owning quest enabled it (the player
        // walked into range from afar — e.g. man0l1's Zephyr Gate) still
        // arrives enabled, a quest-disabled trigger near the player
        // (man0l1's ECHO_EXIT before its sequence) stays silent, and a
        // quest ENPC streaming in from the partner zone (Baderon) lands
        // with its quest form + journal marker. (Garlemald-Server #46.)
        let quest_overrides = match registry.get(actor_id).await {
            Some(h) => quest_enpc_overrides(&*h.character.read().await),
            None => HashMap::new(),
        };
        let mut added: Vec<u32> = Vec::new();
        for (neighbour_id, npc_zone_name) in stream_list {
            let Some(handle) = registry.get(neighbour_id).await else {
                continue;
            };
            let character = handle.character.read().await;
            let enpc_override = quest_overrides.get(&character.chara.actor_class_id);
            let mut npc_bundle = Vec::new();
            // push_npc_spawn registers every event condition AND emits the
            // SetEventStatus enable-flags (talk/emote/notice = true; push =
            // the quest override ?? the condition's actor-class `isEnabled`).
            // pmeteor's Session.UpdateInstance does the same right after the
            // spawn bundle (Session.cs:139/161); without the enable the 1.x
            // client treats the NPC as non-talkable and never fires an
            // EventStart. Quest push triggers in the root zone are the one
            // case where the enable must NOT be unconditional — hence the
            // per-player quest override above.
            push_npc_spawn(
                &mut npc_bundle,
                &character,
                &npc_zone_name,
                0,     // root zone: no private-area level suffix
                false, // root zone: not a private-area bind
                lua,
                Some(handle.kind),
                enpc_override,
            );
            drop(character);
            for mut sub in npc_bundle {
                sub.set_target_id(session_id);
                client.send_bytes(sub.to_bytes()).await;
            }
            added.push(neighbour_id);
        }
        if added.is_empty() {
            return;
        }
        // Record the newly-streamed actors so the next tick skips them.
        {
            let mut sessions = self.sessions.write().await;
            if let Some(s) = sessions.get_mut(&session_id) {
                for id in &added {
                    s.actor_instance_list.insert(*id);
                }
            }
        }
        tracing::debug!(
            actor = format!("0x{actor_id:08X}"),
            session = session_id,
            zone = session.current_zone_id,
            streamed = added.len(),
            ids = ?added.iter().map(|id| format!("0x{id:08X}")).collect::<Vec<_>>(),
            "send_instance_update: streamed newly-in-range actors",
        );
    }

    /// Move an actor *within* its current zone — updates the spatial
    /// grid so broadcast fan-out stays accurate. Called from the
    /// packet-processor's `UpdatePlayerPosition` handler.
    pub async fn update_actor_position(
        &self,
        actor_id: u32,
        session_id: u32,
        new_position: Vector3,
    ) {
        let (zone_id, private_area, merged_zone_id) = match self.session(session_id).await {
            Some(s) => (
                s.current_zone_id,
                s.current_private_area_name
                    .clone()
                    .map(|n| (n, s.current_private_area_level)),
                s.merged_zone_id,
            ),
            None => return,
        };
        let Some(zone_arc) = self.zone(zone_id).await else {
            return;
        };
        {
            let mut zone = zone_arc.write().await;
            let mut ob = crate::zone::outbox::AreaOutbox::new();
            // Sessions routed into a named PrivateArea keep their StoredActor
            // in that area's core (`do_zone_change_with_private_area` attach)
            // — updating `zone.core` would silently no-op and the player's
            // grid position would freeze at the warp-in point. Content-
            // instance names (not in `private_areas`) fall back to the zone
            // root, same rule as `broadcast_around_actor`. (Garlemald #28.)
            if let Some((name, level)) = private_area
                && let Some(pa) = zone
                    .private_areas
                    .get_mut(&name)
                    .and_then(|m| m.get_mut(&level))
            {
                pa.core
                    .update_actor_position(actor_id, new_position, &mut ob);
                return;
            }
            zone.core
                .update_actor_position(actor_id, new_position, &mut ob);
        }
        // While straddling a seamless merge strip the player also holds a
        // projection in the merged zone's core (`merge_zones`); keep it
        // moving so merged-zone broadcast fan-out tracks the live
        // position. EchoGate parity: Session.UpdatePlayerActorPosition
        // updates BOTH `zone` and `zone2` grids (Session.cs:119-120).
        // (Garlemald-Server #46.)
        if let Some(mz) = merged_zone_id
            && mz != zone_id
            && let Some(merged_arc) = self.zone(mz).await
        {
            let mut merged = merged_arc.write().await;
            let mut ob = crate::zone::outbox::AreaOutbox::new();
            merged
                .core
                .update_actor_position(actor_id, new_position, &mut ob);
        }
    }
}

impl Default for WorldManager {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zone::navmesh::StubNavmeshLoader;

    fn mk_zone(id: u32, name: &str, region: u16) -> Zone {
        Zone::new(
            id,
            name,
            region,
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

    /// A quest-only gathering point is hidden from a player who doesn't
    /// hold its quest at one of its steps, and open to one who does;
    /// ordinary points are never hidden.
    #[tokio::test]
    async fn quest_gathering_point_shows_only_on_its_quest_step() {
        let wm = WorldManager::new();
        for unique in ["fish_quest", "fish_any"] {
            wm.gather_node_metadata.write().await.insert(
                (135, unique.to_string()),
                GatherNodeMetadata {
                    harvest_node_id: 2001,
                    harvest_type: crate::gathering::HARVEST_TYPE_FISH,
                },
            );
        }
        wm.gather_node_quest_gates
            .write()
            .await
            .insert((135, "fish_quest".to_string()), vec![(110500, 10)]);
        let (quest_point, open_point) = (0x4009_0011, 0x4009_0012);
        wm.note_gather_node_actor(quest_point, 135, "fish_quest")
            .await;
        wm.note_gather_node_actor(open_point, 135, "fish_any").await;

        let hidden = wm.quest_hidden_gather_nodes(&[]).await;
        assert!(hidden.contains(&quest_point), "no quest: hidden");
        assert!(
            !hidden.contains(&open_point),
            "ordinary point: never hidden"
        );
        let hidden = wm.quest_hidden_gather_nodes(&[(110500, 0)]).await;
        assert!(
            hidden.contains(&quest_point),
            "quest held, wrong step: hidden"
        );
        let hidden = wm.quest_hidden_gather_nodes(&[(110500, 10)]).await;
        assert!(hidden.is_empty(), "on the step: shown");
    }

    /// `note_gather_node_actor` only indexes actors whose `(zone_id,
    /// unique_id)` is a known gather node, and `gather_node_identity`
    /// resolves the live actor id back to that key. This is the bridge
    /// from the player's clicked/target actor to the `(zoneId, uniqueId)`
    /// key `GetGatherNodeMetadata` reads. (Wave 3 gather partial.)
    #[tokio::test]
    async fn gather_node_actor_index_round_trips_known_nodes_only() {
        let wm = WorldManager::new();
        // Seed a single known gather node: zone 180, unique "log_1".
        wm.gather_node_metadata.write().await.insert(
            (180, "log_1".to_string()),
            GatherNodeMetadata {
                harvest_node_id: 2001,
                harvest_type: crate::gathering::HARVEST_TYPE_LOG,
            },
        );

        // The gather-node actor (composite id 0x4009_0001) gets indexed.
        wm.note_gather_node_actor(0x4009_0001, 180, "log_1").await;
        // A non-gather actor (a populace NPC seeded as "guard_1") does not,
        // even though the note method is called for every spawned actor.
        wm.note_gather_node_actor(0x4009_0002, 180, "guard_1").await;
        // A gather node's unique_id in the WRONG zone is also rejected.
        wm.note_gather_node_actor(0x4009_0003, 155, "log_1").await;

        assert_eq!(
            wm.gather_node_identity(0x4009_0001).await,
            Some((180, "log_1".to_string())),
            "the clicked gather node must resolve to its (zone, unique) key",
        );
        assert!(
            wm.gather_node_identity(0x4009_0002).await.is_none(),
            "a populace NPC must never be indexed as a gather node",
        );
        assert!(
            wm.gather_node_identity(0x4009_0003).await.is_none(),
            "a matching unique_id in the wrong zone must not resolve",
        );
        assert!(
            wm.gather_node_identity(0xDEAD_BEEF).await.is_none(),
            "an unknown actor id resolves to None",
        );
    }

    /// A mining point one player used up leaves only that player's
    /// world: their session drops it, the spawn filters skip it for them
    /// alone, nobody else loses it, and it comes back when the time is up.
    #[tokio::test]
    async fn gather_node_rest_for_one_player_hides_it_from_that_player_only() {
        let wm = WorldManager::new();
        let (node, miner, other) = (0x4009_0001, 7, 8);
        let mut s = Session::new(70);
        s.actor_instance_list.insert(node);
        wm.upsert_session(s).await;
        let mut s2 = Session::new(80);
        s2.actor_instance_list.insert(node);
        wm.upsert_session(s2).await;

        assert!(wm.rest_gather_node_for_player(node, miner, 70, 300).await);
        assert!(wm.is_gather_node_resting_for(node, miner));
        assert!(!wm.is_gather_node_resting_for(node, other));
        assert!(!wm.is_gather_node_resting(node), "no one else loses it");
        assert!(
            !wm.session(70)
                .await
                .unwrap()
                .actor_instance_list
                .contains(&node)
        );
        assert!(
            wm.session(80)
                .await
                .unwrap()
                .actor_instance_list
                .contains(&node)
        );

        // It comes back for the miner once the rest is over.
        let now = common::utils::unix_timestamp() as u64;
        assert!(wm.is_gather_node_resting_for_player_at(node, miner, now + 299));
        assert!(!wm.is_gather_node_resting_for_player_at(node, miner, now + 301));
        // A rest ending in the past is not a rest.
        wm.rest_gather_node_for_player_at(node, miner, now - 1, now);
        assert!(!wm.is_gather_node_resting_for(node, miner));
    }

    #[tokio::test]
    async fn seamless_check_zone_1_no_change_when_already_primary() {
        let wm = WorldManager::new();
        wm.register_zone(mk_zone(1, "east_thanalan", 103)).await;
        wm.register_zone(mk_zone(2, "central_thanalan", 103)).await;

        // Install a session that's already primary to zone 1.
        let mut s = Session::new(42);
        s.current_zone_id = 1;
        wm.upsert_session(s).await;

        // Install a boundary that wraps (−10..10, −10..10) around origin for
        // zone 1; zone 2 box is elsewhere; merge box is a tiny strip.
        let boundary = SeamlessBoundary {
            id: 1,
            region_id: 103,
            zone_id_1: 1,
            zone_id_2: 2,
            zone1_x1: -10.0,
            zone1_y1: -10.0,
            zone1_x2: 10.0,
            zone1_y2: 10.0,
            zone2_x1: 100.0,
            zone2_y1: 100.0,
            zone2_x2: 110.0,
            zone2_y2: 110.0,
            merge_x1: 20.0,
            merge_y1: 20.0,
            merge_x2: 30.0,
            merge_y2: 30.0,
        };
        wm.seamless_boundaries
            .write()
            .await
            .entry(103)
            .or_default()
            .push(boundary);

        let result = wm
            .seamless_check(100, 42, Vector3::new(0.0, 0.0, 0.0))
            .await;
        assert_eq!(result, SeamlessResult::InsideZoneOne);
    }

    /// Zone 2 as a player left it by warping out of a duty there: their
    /// row is gone but their copy tag stays (`remove_actor` keeps a
    /// player's tag), beside one open-zone NPC at (100, 100).
    async fn zone_left_mid_duty(wm: &WorldManager, player: u32, npc: u32) {
        let zone = wm.zone(2).await.unwrap();
        let mut z = zone.write().await;
        let mut ob = crate::zone::outbox::AreaOutbox::new();
        for (id, kind, x) in [
            (npc, crate::zone::area::ActorKind::Npc, 100.0),
            (player, crate::zone::area::ActorKind::Player, 300.0),
        ] {
            z.core.add_actor(
                crate::zone::area::StoredActor {
                    actor_id: id,
                    kind,
                    position: Vector3::new(x, 0.0, 100.0),
                    grid: (0, 0),
                    is_alive: true,
                },
                &mut ob,
            );
        }
        z.core.set_instance(player, 7);
        z.core.remove_actor(player, &mut ob);
        assert_eq!(z.core.instance_of(player), 7, "the tag outlives the row");
    }

    /// Walking back into a zone you warped out of mid-duty puts you in
    /// the open zone, where its own NPCs are in range (#705: Gcg701 in
    /// the North Shroud, Return, then the road back in streamed nothing).
    #[tokio::test]
    async fn seamless_zone_change_drops_a_stale_copy_tag() {
        let wm = WorldManager::new();
        wm.register_zone(mk_zone(1, "central_shroud", 103)).await;
        wm.register_zone(mk_zone(2, "north_shroud", 103)).await;
        let mut s = Session::new(42);
        s.current_zone_id = 1;
        wm.upsert_session(s).await;
        zone_left_mid_duty(&wm, 100, 0x4400_0001).await;

        wm.do_seamless_zone_change(100, 42, 2, Vector3::new(100.0, 0.0, 104.0))
            .await
            .unwrap();

        let zone = wm.zone(2).await.unwrap();
        let z = zone.read().await;
        assert_eq!(z.core.instance_of(100), 0);
        let near: Vec<u32> = z
            .core
            .actors_around(100, 50.0)
            .iter()
            .map(|a| a.actor_id)
            .collect();
        assert!(
            near.contains(&0x4400_0001),
            "the zone's NPC is in range: {near:?}"
        );
    }

    /// The same for the merged-zone projection on the strip.
    #[tokio::test]
    async fn merge_zones_drops_a_stale_copy_tag() {
        let wm = WorldManager::new();
        wm.register_zone(mk_zone(1, "central_shroud", 103)).await;
        wm.register_zone(mk_zone(2, "north_shroud", 103)).await;
        let mut s = Session::new(42);
        s.current_zone_id = 1;
        wm.upsert_session(s).await;
        zone_left_mid_duty(&wm, 100, 0x4400_0001).await;

        wm.merge_zones(100, 42, 2, Vector3::new(100.0, 0.0, 104.0))
            .await
            .unwrap();

        let zone = wm.zone(2).await.unwrap();
        let z = zone.read().await;
        assert_eq!(z.core.instance_of(100), 0);
        let near: Vec<u32> = z
            .core
            .actors_around(100, 50.0)
            .iter()
            .map(|a| a.actor_id)
            .collect();
        assert!(
            near.contains(&0x4400_0001),
            "the zone's NPC is in range: {near:?}"
        );
    }

    #[tokio::test]
    async fn seamless_check_fires_zone_change_when_entering_zone_2_box() {
        let wm = WorldManager::new();
        wm.register_zone(mk_zone(1, "east", 103)).await;
        wm.register_zone(mk_zone(2, "central", 103)).await;

        let mut s = Session::new(42);
        s.current_zone_id = 1;
        wm.upsert_session(s).await;

        let boundary = SeamlessBoundary {
            id: 1,
            region_id: 103,
            zone_id_1: 1,
            zone_id_2: 2,
            zone1_x1: -10.0,
            zone1_y1: -10.0,
            zone1_x2: 10.0,
            zone1_y2: 10.0,
            zone2_x1: 100.0,
            zone2_y1: 100.0,
            zone2_x2: 110.0,
            zone2_y2: 110.0,
            merge_x1: 20.0,
            merge_y1: 20.0,
            merge_x2: 30.0,
            merge_y2: 30.0,
        };
        wm.seamless_boundaries
            .write()
            .await
            .entry(103)
            .or_default()
            .push(boundary);

        let result = wm
            .seamless_check(100, 42, Vector3::new(105.0, 0.0, 105.0))
            .await;
        assert_eq!(result, SeamlessResult::ZoneChanged(2));
        // And the session now reflects the new primary zone.
        let updated = wm.session(42).await.unwrap();
        assert_eq!(updated.current_zone_id, 2);
    }

    /// A zone sharing the region but not named by a boundary (a dungeon
    /// under the field zones) is never moved by that boundary's boxes
    /// (#699: Shposhae's corridor at x -49, z 149 sat in the Limsa /
    /// La Noscea boundary's zone-2 box).
    #[tokio::test]
    async fn seamless_check_ignores_boundaries_of_other_zones_in_the_region() {
        let wm = WorldManager::new();
        wm.register_zone(mk_zone(1, "east", 103)).await;
        wm.register_zone(mk_zone(2, "central", 103)).await;
        wm.register_zone(mk_zone(3, "dungeon", 103)).await;

        let mut s = Session::new(42);
        s.current_zone_id = 3;
        wm.upsert_session(s).await;

        let boundary = SeamlessBoundary {
            id: 1,
            region_id: 103,
            zone_id_1: 1,
            zone_id_2: 2,
            zone1_x1: -10.0,
            zone1_y1: -10.0,
            zone1_x2: 10.0,
            zone1_y2: 10.0,
            zone2_x1: 100.0,
            zone2_y1: 100.0,
            zone2_x2: 110.0,
            zone2_y2: 110.0,
            merge_x1: 20.0,
            merge_y1: 20.0,
            merge_x2: 30.0,
            merge_y2: 30.0,
        };
        wm.seamless_boundaries
            .write()
            .await
            .entry(103)
            .or_default()
            .push(boundary);

        for (x, z) in [(0.0, 0.0), (105.0, 105.0), (25.0, 25.0)] {
            let result = wm.seamless_check(100, 42, Vector3::new(x, 0.0, z)).await;
            assert_eq!(result, SeamlessResult::None, "at ({x}, {z})");
        }
        let s = wm.session(42).await.unwrap();
        assert_eq!(s.current_zone_id, 3);
        assert_eq!(s.merged_zone_id, None);
    }

    /// #711: a player merged with zone 2 who left the strip without
    /// entering zone 2's box is moved into zone 2 by the first zone-2 box
    /// of another boundary (zone 2 / zone 3), never by zone 3's box or
    /// that boundary's strip.
    #[tokio::test]
    async fn seamless_check_uses_the_merged_zones_boxes() {
        let wm = WorldManager::new();
        wm.register_zone(mk_zone(1, "east", 103)).await;
        wm.register_zone(mk_zone(2, "west", 103)).await;
        wm.register_zone(mk_zone(3, "city", 103)).await;

        let mut s = Session::new(42);
        s.current_zone_id = 1;
        s.merged_zone_id = Some(2);
        wm.upsert_session(s).await;

        // zone 2 / zone 3: zone 3's box at 0..10, zone 2's box at 100..110,
        // the strip at 20..30.
        let boundary = SeamlessBoundary {
            id: 5,
            region_id: 103,
            zone_id_1: 3,
            zone_id_2: 2,
            zone1_x1: 0.0,
            zone1_y1: 0.0,
            zone1_x2: 10.0,
            zone1_y2: 10.0,
            zone2_x1: 100.0,
            zone2_y1: 100.0,
            zone2_x2: 110.0,
            zone2_y2: 110.0,
            merge_x1: 20.0,
            merge_y1: 20.0,
            merge_x2: 30.0,
            merge_y2: 30.0,
        };
        wm.seamless_boundaries
            .write()
            .await
            .entry(103)
            .or_default()
            .push(boundary);

        // zone 3's box and the strip leave the player alone
        for (x, z) in [(5.0, 5.0), (25.0, 25.0)] {
            let result = wm.seamless_check(100, 42, Vector3::new(x, 0.0, z)).await;
            assert_eq!(result, SeamlessResult::None, "at ({x}, {z})");
            assert_eq!(wm.session(42).await.unwrap().current_zone_id, 1);
        }
        // zone 2's own box moves them into zone 2
        let result = wm
            .seamless_check(100, 42, Vector3::new(105.0, 0.0, 105.0))
            .await;
        assert_eq!(result, SeamlessResult::ZoneChanged(2));
        assert_eq!(wm.session(42).await.unwrap().current_zone_id, 2);
    }

    /// A warp ends the merge: a player merged with zone 2 who warps into a
    /// region-mate dungeon whose coordinates sit in zone 2's box stays in
    /// the dungeon (#699 with #711's merged-zone rule).
    #[tokio::test]
    async fn warp_clears_the_merge_so_a_dungeon_stays_put() {
        let wm = WorldManager::new();
        wm.register_zone(mk_zone(1, "east", 103)).await;
        wm.register_zone(mk_zone(2, "west", 103)).await;
        wm.register_zone(mk_zone(3, "dungeon", 103)).await;

        let mut s = Session::new(42);
        s.current_zone_id = 1;
        s.merged_zone_id = Some(2);
        wm.upsert_session(s).await;

        let boundary = SeamlessBoundary {
            id: 1,
            region_id: 103,
            zone_id_1: 1,
            zone_id_2: 2,
            zone1_x1: -10.0,
            zone1_y1: -10.0,
            zone1_x2: 10.0,
            zone1_y2: 10.0,
            zone2_x1: 100.0,
            zone2_y1: 100.0,
            zone2_x2: 110.0,
            zone2_y2: 110.0,
            merge_x1: 20.0,
            merge_y1: 20.0,
            merge_x2: 30.0,
            merge_y2: 30.0,
        };
        wm.seamless_boundaries
            .write()
            .await
            .entry(103)
            .or_default()
            .push(boundary);

        wm.do_zone_change(100, 42, 3, Vector3::new(105.0, 0.0, 105.0), 0.0)
            .await
            .unwrap();
        assert_eq!(wm.session(42).await.unwrap().merged_zone_id, None);

        let result = wm
            .seamless_check(100, 42, Vector3::new(105.0, 0.0, 105.0))
            .await;
        assert_eq!(result, SeamlessResult::None);
        assert_eq!(wm.session(42).await.unwrap().current_zone_id, 3);
    }

    #[tokio::test]
    async fn seamless_check_merges_in_merge_strip() {
        let wm = WorldManager::new();
        wm.register_zone(mk_zone(1, "east", 103)).await;
        wm.register_zone(mk_zone(2, "central", 103)).await;

        let mut s = Session::new(42);
        s.current_zone_id = 1;
        wm.upsert_session(s).await;

        let boundary = SeamlessBoundary {
            id: 1,
            region_id: 103,
            zone_id_1: 1,
            zone_id_2: 2,
            zone1_x1: -10.0,
            zone1_y1: -10.0,
            zone1_x2: 10.0,
            zone1_y2: 10.0,
            zone2_x1: 100.0,
            zone2_y1: 100.0,
            zone2_x2: 110.0,
            zone2_y2: 110.0,
            merge_x1: 20.0,
            merge_y1: 20.0,
            merge_x2: 30.0,
            merge_y2: 30.0,
        };
        wm.seamless_boundaries
            .write()
            .await
            .entry(103)
            .or_default()
            .push(boundary);

        let result = wm
            .seamless_check(100, 42, Vector3::new(25.0, 0.0, 25.0))
            .await;
        assert_eq!(result, SeamlessResult::ZoneMerged(2));
        // Session's primary zone is unchanged; the secondary is merged.
        assert_eq!(wm.session(42).await.unwrap().current_zone_id, 1);
    }

    #[tokio::test]
    async fn do_zone_change_moves_actor_between_zones() {
        let wm = WorldManager::new();
        wm.register_zone(mk_zone(1, "east", 103)).await;
        wm.register_zone(mk_zone(2, "central", 103)).await;
        let mut s = Session::new(42);
        s.current_zone_id = 1;
        wm.upsert_session(s).await;

        // Pre-populate zone 1 with the player projection.
        {
            let z = wm.zone(1).await.unwrap();
            let mut z = z.write().await;
            let mut ob = crate::zone::outbox::AreaOutbox::new();
            z.core.add_actor(
                crate::zone::area::StoredActor {
                    actor_id: 100,
                    kind: crate::zone::area::ActorKind::Player,
                    position: Vector3::ZERO,
                    grid: (0, 0),
                    is_alive: true,
                },
                &mut ob,
            );
        }

        wm.do_zone_change(100, 42, 2, Vector3::new(50.0, 0.0, 50.0), 0.0)
            .await
            .unwrap();

        assert!(!wm.zone(1).await.unwrap().read().await.core.contains(100));
        assert!(wm.zone(2).await.unwrap().read().await.core.contains(100));
    }
}

#[cfg(test)]
mod quest_enpc_override_tests {
    use super::quest_enpc_overrides;
    use crate::actor::quest::QuestEnpc;

    /// An offered quest's walk-in trigger (Man308's Gold Court) keeps its
    /// push enable when it spawns or streams in later (#521).
    #[test]
    fn offers_reach_spawned_triggers() {
        let mut c = crate::actor::Character::new(1);
        let gold_court = QuestEnpc::new(1090363, 3, true, false, false, true);
        c.quest_offers.insert(1090363, (110017, gold_court));
        let map = quest_enpc_overrides(&c);
        let enpc = map.get(&1090363).expect("offer trigger in the overrides");
        assert!(enpc.is_push_enabled);
        assert_eq!(enpc.quest_flag_type, 3);
    }
}

#[cfg(test)]
mod quest_enpc_spawn_tests {
    use super::push_npc_spawn;
    use crate::actor::quest::QuestEnpc;
    use crate::packets::opcodes::*;

    fn quest_giver() -> crate::actor::Character {
        let mut c = crate::actor::Character::new(0x4560_002A);
        c.base.class_name = "PopulaceStandard".into();
        c.base.class_path = "/Chara/Npc/Populace/PopulaceStandard".into();
        c.base.zone_id = 172;
        c.chara.actor_class_id = 1060038;
        c.base.event_conditions = crate::actor::event_conditions::parse_event_conditions(
            r#"{
                "talkEventConditions": [
                    {"unknown1": 4, "unknown2": 0, "conditionName": "talkDefault"}
                ],
                "noticeEventConditions": [
                    {"unknown1": 0, "unknown2": 1, "conditionName": "noticeEvent"}
                ],
                "emoteEventConditions": [],
                "pushWithCircleEventConditions": []
            }"#,
        )
        .unwrap();
        c
    }

    fn count(out: &[common::subpacket::SubPacket], op: u16) -> usize {
        out.iter().filter(|p| p.game_message.opcode == op).count()
    }

    /// A quest ENPC or offer giver in a zone-in bundle gets one
    /// SetEventStatus per event condition and one quest graphic, not the
    /// default set followed by an override set (launcher #71: Da Za in the
    /// 172 zone-in carried talkDefault + noticeEvent twice, then 0x00E3).
    #[test]
    fn quest_enpc_spawn_sends_each_status_and_the_graphic_once() {
        let c = quest_giver();
        let offer = QuestEnpc::new(1060038, 2, true, true, false, false);
        let mut out = Vec::new();
        push_npc_spawn(
            &mut out,
            &c,
            "wil0Field01",
            0,
            false,
            None,
            None,
            Some(&offer),
        );
        assert_eq!(count(&out, OP_SET_EVENT_STATUS), 2);
        assert_eq!(count(&out, OP_ACTOR_SPECIAL_GRAPHIC), 1);
        let graphic = out
            .iter()
            .find(|p| p.game_message.opcode == OP_ACTOR_SPECIAL_GRAPHIC)
            .unwrap();
        assert_eq!(&graphic.data[..4], &2i32.to_le_bytes());
        // The graphic comes after the status set.
        let last_status = out
            .iter()
            .rposition(|p| p.game_message.opcode == OP_SET_EVENT_STATUS)
            .unwrap();
        let graphic_at = out
            .iter()
            .position(|p| p.game_message.opcode == OP_ACTOR_SPECIAL_GRAPHIC)
            .unwrap();
        assert!(graphic_at > last_status);

        // Plain populace: the one default set, no graphic.
        let mut out = Vec::new();
        push_npc_spawn(&mut out, &c, "wil0Field01", 0, false, None, None, None);
        assert_eq!(count(&out, OP_SET_EVENT_STATUS), 2);
        assert_eq!(count(&out, OP_ACTOR_SPECIAL_GRAPHIC), 0);
    }

    /// The quest's own enables are the ones sent: a quest that turned talk
    /// off for its NPC must not have it sent on.
    #[test]
    fn quest_enpc_spawn_uses_the_quest_talk_enable() {
        let c = quest_giver();
        let silent = QuestEnpc::new(1060038, 0, true, false, false, false);
        let mut out = Vec::new();
        push_npc_spawn(
            &mut out,
            &c,
            "wil0Field01",
            0,
            false,
            None,
            None,
            Some(&silent),
        );
        let talk = out
            .iter()
            .find(|p| p.game_message.opcode == OP_SET_EVENT_STATUS && p.data[4] == 1)
            .expect("talk status");
        assert_eq!(&talk.data[..4], &0u32.to_le_bytes());
    }
}

/// Riding is allowed where the zone says so, outside private areas and
/// duties. Shared by the zone-in remount and the ticker's (#987), and by
/// nothing else on purpose: the two must agree.
pub(crate) fn may_ride_here(zone_can_ride: bool, session: &Session) -> bool {
    zone_can_ride
        && session.current_private_area_name.is_none()
        && session.active_content_script.is_none()
}

/// Back on a rented bird at zone-in (#987): the rental's time is left, the
/// player is alive and on foot. Sets what the zone-in bundle reads (mount
/// state, main state), so the player spawns riding at riding speed with the
/// rental music. Returns whether it remounted.
pub(crate) async fn remount_kept_rental(
    handle: &crate::runtime::actor_registry::ActorHandle,
) -> bool {
    let now = common::utils::unix_timestamp() as u32;
    let mut c = handle.character.write().await;
    if c.chara.rental_expire_time <= now
        || c.chara.mount_state != 0
        || c.base.current_main_state == crate::actor::MAIN_STATE_DEAD
    {
        return false;
    }
    c.chara.mount_state = 1;
    c.chara.rental_min_left =
        crate::runtime::ticker::rental_minutes_left(c.chara.rental_expire_time, now);
    c.base.current_main_state = crate::actor::MAIN_STATE_MOUNTED;
    c.chara.new_main_state = crate::actor::MAIN_STATE_MOUNTED;
    tracing::info!(
        player = handle.actor_id,
        minutes_left = c.chara.rental_min_left,
        "kept rental: back on the bird",
    );
    true
}

#[cfg(test)]
mod other_player_spawn_tests {
    use super::push_other_player_spawn;
    use crate::packets::opcodes::*;

    #[test]
    fn carries_sex_grand_company_and_mount() {
        let mut c = crate::actor::Character::new(7);
        c.chara.tribe = 12; // Seeker of the Sun: female
        c.chara.gc_current = 2;
        c.chara.gc_rank_gridania = 11;
        c.chara.mount_state = 1;
        c.chara.chocobo_appearance = 1;
        let mut out = Vec::new();
        push_other_player_spawn(&mut out, &c);
        let find = |op: u16| out.iter().find(|p| p.game_message.opcode == op);
        assert_eq!(
            &find(OP_SET_ACTOR_NAME).unwrap().data[0x24..0x28],
            &[1, 0, 0, 0]
        );
        assert_eq!(
            &find(OP_SET_GRAND_COMPANY).unwrap().data[..4],
            &[2, 127, 11, 127]
        );
        assert_eq!(find(OP_SET_CURRENT_MOUNT_CHOCOBO).unwrap().data[5], 1);
        let speed = find(OP_SET_ACTOR_SPEED).unwrap();
        assert!(speed.data.windows(4).any(|w| w == 10.0f32.to_le_bytes()));

        let mut out = Vec::new();
        push_other_player_spawn(&mut out, &crate::actor::Character::new(8));
        assert!(
            !out.iter()
                .any(|p| p.game_message.opcode == OP_SET_GRAND_COMPANY)
        );
        assert!(
            !out.iter()
                .any(|p| p.game_message.opcode == OP_SET_CURRENT_MOUNT_CHOCOBO)
        );
    }
}

#[cfg(test)]
mod uldah_gate_tests {
    use super::push_npc_spawn;
    use crate::packets::opcodes::*;
    use common::luaparam::LuaParam;
    use std::sync::Arc;

    /// The Gate of Nald is Ul'dah's way out to Central Thanalan. The town
    /// layout (wil_w0_twn01, layout 421) bakes it in as isgrp_002836 and
    /// draws it shut, with collision, until a DoorServer actor binds to it
    /// with isOpen. Without that actor no one could walk out of the city
    /// and Man0u1 stopped at SEQ 5 (#356).
    #[test]
    fn gate_of_nald_spawns_as_an_open_door_server() {
        let sql = include_str!("../../common/sql/data/server_spawn_locations.sql");
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/lua");
        let lua = Arc::new(crate::lua::LuaEngine::new(root));
        let row = sql
            .lines()
            .find(|l| l.contains("'uldah_gate_of_nald'"))
            .expect("Gate of Nald spawn row");
        let f: Vec<&str> = row.trim_start_matches('(').split(", ").collect();
        assert_eq!(f[1], crate::dungeon_gates::DOOR_CLASS.to_string(), "{row}");
        assert_eq!(f[3], "175", "{row}");
        assert_eq!(&f[6..9], &["-52.5", "192.0", "-2.3"], "{row}");
        let tail = lua
            .call_unique_npc_init("wil0Town01", "DoorServer", "uldah_gate_of_nald")
            .expect("unique init");
        assert!(
            matches!(tail.get(4), Some(LuaParam::Int32(421))),
            "{tail:?}"
        );
        assert!(
            matches!(tail.get(5), Some(LuaParam::Int32(2836))),
            "{tail:?}"
        );
        assert!(matches!(tail.get(6), Some(LuaParam::True)), "{tail:?}");

        let mut c = crate::actor::Character::new((4 << 28) | (175 << 19) | 0x60001);
        c.base.class_name = "DoorServer".into();
        c.base.class_path = "/Chara/Npc/MapObj/DoorServer".into();
        c.base.unique_id = "uldah_gate_of_nald".into();
        c.base.zone_id = 175;
        c.chara.actor_class_id = crate::dungeon_gates::DOOR_CLASS;
        let mut out = Vec::new();
        push_npc_spawn(&mut out, &c, "wil0Town01", 0, false, Some(&lua), None, None);
        let bg = out
            .iter()
            .find(|p| p.game_message.opcode == OP_SET_ACTOR_BG_PROPERTIES)
            .expect("bound to its background object");
        assert_eq!(&bg.data[..4], &2836u32.to_le_bytes());
        assert_eq!(&bg.data[4..8], &421u32.to_le_bytes());
    }

    /// Walking back in through the gate must hand the player to zone 175
    /// (Momodi and the rest of the city live there). The old 170/175 rows
    /// only switch to 170 on the way out; row 15 adds the city side.
    #[test]
    fn gate_of_nald_has_a_seam_on_both_sides() {
        let sql = include_str!("../../common/sql/data/server_seamless_zonechange_bounds.sql");
        let row = sql
            .lines()
            .find(|l| l.starts_with("(15, "))
            .expect("row 15");
        let v: Vec<f32> = row
            .trim_start_matches('(')
            .trim_end_matches([',', ';', ')'])
            .split(", ")
            .map(|x| x.parse().unwrap())
            .collect();
        assert_eq!(&v[1..4], &[104.0, 170.0, 175.0], "{row}");
        let inside = crate::data::check_pos_in_bounds;
        // Columns: zone1 x1 y1 x2 y2, zone2 x1 x2 y1 y2, merge x1 y1 x2 y2.
        assert!(
            inside(-52.5, -28.0, v[4], v[5], v[6], v[7]),
            "the ramp below is 170"
        );
        assert!(
            inside(-52.5, -6.0, v[8], v[10], v[9], v[11]),
            "the arch is 175"
        );
        assert!(
            inside(-52.5, 4.0, v[8], v[10], v[9], v[11]),
            "inside is 175"
        );
        assert!(
            inside(-52.5, -18.0, v[12], v[13], v[14], v[15]),
            "in between merges"
        );
    }
}

#[cfg(test)]
mod enpc_update_wait_tests {
    use super::enpc_update_must_wait;

    /// Launcher #71: the Paglth'an approach trigger, 430 yalms off and never
    /// sent, must wait for the stream; anything the client has, or that is
    /// within the stream radius, is updated as before.
    #[test]
    fn far_unsent_actor_waits_for_the_stream() {
        let player = (1437.9, 520.4);
        let paglthan = (1141.0, 830.0);
        assert!(enpc_update_must_wait(false, player, paglthan));
        assert!(!enpc_update_must_wait(true, player, paglthan));
        assert!(!enpc_update_must_wait(
            false,
            player,
            (1437.9 + 60.0, 520.4)
        ));
        assert!(!enpc_update_must_wait(true, player, (1437.9 + 60.0, 520.4)));
    }
}

/// Which of the `gone_after` quests (`seasonal::gone_after_quests`) this
/// player has completed.
fn seasonal_quests_done(
    gone_after: &[u32],
    journal: &crate::actor::quest::QuestJournal,
) -> Vec<u32> {
    gone_after
        .iter()
        .copied()
        .filter(|q| journal.is_completed(*q))
        .collect()
}

#[cfg(test)]
mod mine_door_tests {
    use common::luaparam::LuaParam;
    use std::sync::Arc;

    /// Every `<prefix><isgrp>` DoorServer row in `zone` binds `layout` and
    /// its own isgrp open; returns the isgrp numbers, sorted.
    fn bound_open_doors(zone: &str, zone_name: &str, prefix: &str, layout: i32) -> Vec<i32> {
        let sql = include_str!("../../common/sql/data/server_spawn_locations.sql");
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/lua");
        let lua = Arc::new(crate::lua::LuaEngine::new(root));
        let mut groups = Vec::new();
        for row in sql.lines().filter(|l| l.contains(&format!("'{prefix}"))) {
            let f: Vec<&str> = row.trim_start_matches('(').split(", ").collect();
            assert_eq!(f[1], crate::dungeon_gates::DOOR_CLASS.to_string(), "{row}");
            assert_eq!(f[3], zone, "{row}");
            let unique = f[2].trim_matches('\'');
            let group: i32 = unique.trim_start_matches(prefix).parse().unwrap();
            let tail = lua
                .call_unique_npc_init(zone_name, "DoorServer", unique)
                .expect("unique init");
            assert!(
                matches!(tail.get(4), Some(LuaParam::Int32(l)) if *l == layout),
                "{tail:?}"
            );
            assert!(
                matches!(tail.get(5), Some(LuaParam::Int32(g)) if *g == group),
                "{tail:?}"
            );
            assert!(matches!(tail.get(6), Some(LuaParam::True)), "{tail:?}");
            groups.push(group);
        }
        groups.sort();
        groups
    }

    /// Nanawa Mines (zone 176, layout 412 wil_w0_dun02) has 15 door groups
    /// that the client draws shut, with collision, until a DoorServer binds
    /// to them. The one west of the aetheryte cut off the western mine,
    /// Etc1u0's cursed eyes and Brd0j2's trigger (#544).
    #[test]
    fn every_nanawa_door_spawns_bound_open() {
        let groups = bound_open_doors("176", "wil0Dungeon02", "nanawa_door_", 412);
        assert_eq!(groups, (2717..=2731).collect::<Vec<_>>());
    }

    /// Copperbell Mines (zone 178, layout 414 wil_w0_dun04): same gap; door
    /// 2655 stood across the way to Etc1u2's dapper cadavers (#550).
    #[test]
    fn every_copperbell_door_spawns_bound_open() {
        let groups = bound_open_doors("178", "wil0Dungeon04", "copperbell_door_", 414);
        let mut want = vec![1822, 2645];
        want.extend(2652..=2661);
        assert_eq!(groups, want);
    }

    /// Mistbeard Cove (zone 131, layout 111 sea_s0_dun01): door 3627 by the
    /// entrance and the doors behind it walled off the cove's west wing
    /// (#552). The gates 3619 and 3620 stay shut: the ways around them
    /// reach everything behind them.
    #[test]
    fn every_mistbeard_west_door_spawns_bound_open() {
        let groups = bound_open_doors("131", "sea0Dungeon01", "mistbeard_door_", 111);
        let mut want = vec![3616, 3617];
        want.extend(3621..=3627);
        assert_eq!(groups, want);
    }
}
