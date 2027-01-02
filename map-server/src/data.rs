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

//! Map-server data objects. Ported from `DataObjects/` with pragmatic
//! trimming: this Phase-4 scaffold keeps the shape (fields) the rest of the
//! code needs; full logic on each struct lives in dedicated modules where
//! it's non-trivial (inventory, events, trades, search).

#![allow(dead_code)]

use tokio::sync::mpsc;

/// Per-client connection state.
#[derive(Clone)]
pub struct ClientHandle {
    pub session_id: u32,
    pub out: mpsc::Sender<Vec<u8>>,
}

impl ClientHandle {
    pub fn new(session_id: u32, out: mpsc::Sender<Vec<u8>>) -> Self {
        Self { session_id, out }
    }

    pub async fn send_bytes(&self, bytes: Vec<u8>) {
        crate::zone_in_trace::observe(&bytes);
        let _ = self.out.send(bytes).await;
    }
}

/// Ported from DataObjects/Session.cs. Mutable player-session scratchpad
/// used by the packet processor.
#[derive(Debug, Clone, Default)]
pub struct Session {
    pub id: u32,
    pub language_code: u32,
    pub is_updates_locked: bool,
    pub error_message: String,
    pub current_zone_id: u32,
    /// Active private-area routing within `current_zone_id`. C# Meteor's
    /// `WorldManager::GetArea(zoneId, privateAreaName, privateAreaType)`
    /// returns the parent `Zone` when `privateAreaName == ""` else the
    /// matching `PrivateArea` sub-instance. Garlemald mirrors that
    /// behavior at zone-change time: when `current_private_area_name`
    /// is `Some`, the player is in the corresponding `PrivateArea.core`
    /// actor pool (filtered visibility — they see only NPCs in that
    /// instance); `None` puts them in the parent zone's `core` pool.
    /// No dedicated wire packet — the differentiation is purely
    /// server-side actor-list bookkeeping; the client receives the
    /// same SetMap (region + zone_id) regardless. Set by
    /// `WorldManager::do_zone_change`'s extended path.
    pub current_private_area_name: Option<String>,
    pub current_private_area_level: u32,
    pub destination_zone_id: u32,
    pub destination_spawn_type: u8,
    pub destination_x: f32,
    pub destination_y: f32,
    pub destination_z: f32,
    pub destination_rot: f32,
    /// Pending login director captured during `onBeginLogin`'s
    /// `zone:CreateDirector(...)` call. `zone_in_bundle` reads this to
    /// decide whether to emit the director's 7-packet spawn sequence
    /// and which actor id to reference in the player's ScriptBind
    /// LuaParam list. `None` → no director (non-tutorial login).
    pub login_director: Option<LoginDirectorSpec>,
    /// Pending `KickEvent` captured during `onBeginLogin`. The tutorial
    /// flow calls `player:KickEvent(director, "noticeEvent", true)`
    /// AFTER the director is spawned — `zone_in_bundle` emits the
    /// corresponding `KickEventPacket` as the final step so the client
    /// dispatches the event on the freshly-spawned director actor.
    pub pending_kick_event: Option<PendingKickEvent>,
    /// Content-warp sibling of `pending_kick_event` — a director
    /// `noticeEvent` kick parked because it would otherwise TX into an
    /// unacked wipe+0x10 content-reload window. Wire-proven (man0l1
    /// escort, session 53943): a `KickEvent (0x012F)` that rides the
    /// content-warp flush AFTER `DeleteAllActors (0x0007)` is silently
    /// dropped by the client (the owner actor was just wiped; decomp:
    /// `KickClientOrderEventReceiver` gates on `actor[+0x5c] != 0`),
    /// so the director's `onEventStarted` never runs and the duty can
    /// never complete. Parked by the KickEvent appliers while
    /// `reload_in_flight` is set (or the pre-ack content window is
    /// open); released — TX'd as a normal 0x012F — by the client's
    /// `RX 0x0007` zone-in-complete ack (`handle_zone_in_complete`),
    /// at which point the director actor rode the zone-in bundle and
    /// is client-known. Cleared defensively by the `ContentFinished`
    /// teardown so a stale kick can't fire on a later ack.
    /// (Garlemald-Server #46, escort leg.)
    pub pending_content_kick_event: Option<PendingKickEvent>,
    /// Deferred zone-in bundle for SAME-REGION warps — retail pacing:
    /// retail leaves ~6 s between the 0x00E2 force-reload latch and
    /// the zone-in bundle (bundle-silent, never session-silent; pongs
    /// keep flowing). Decomp (2026-06-12): the client's teardown is
    /// asynchronous and does NOT require this gap — it ships as
    /// retail parity within the fix stack for the same-region
    /// 230 → 133 warp crash. Parked by `apply_do_zone_change`,
    /// dispatched by the game ticker once due; while parked, inbound
    /// position updates are ignored so the client's stale old-zone
    /// coordinate reports can't relocate the warp destination.
    pub pending_zone_in: Option<PendingZoneIn>,
    /// Retainer currently summoned by this session. Mirrors
    /// `Player.currentSpawnedRetainer` in C#. `None` means no
    /// retainer is in the world for this player right now; on
    /// `SpawnMyRetainer` the processor writes a snapshot here that
    /// Lua can inspect via `player:GetSpawnedRetainer()` / the
    /// bell-NPC scripts can address directly.
    pub spawned_retainer: Option<SpawnedRetainer>,
    /// Set by `ObjectBed.lua`'s `player:SetSleeping()` binding right
    /// before the script calls `QuitGame`/`Logout`. The zone-in
    /// packet bundle reads this back on the next session to emit the
    /// right `SetPlayerDreamPacket` arm, and the processor's logout
    /// path persists the snap position so the re-login puts the
    /// player at the bed rather than at the last free-movement
    /// position. Cleared by the next zone-out / wake event.
    pub is_sleeping: bool,
    /// Scripted dream state — `player:StartDream(dreamId)` sets this
    /// to `Some(dreamId)` and emits the fade-in packet; `EndDream()`
    /// clears it. `IsDreaming()` reads this via the snapshot.
    pub current_dream_id: Option<u8>,
    /// The music the player picked with `!setmusic`, played in place of
    /// their area's own wherever the server would play that (zone-in,
    /// zone border crossings, after a ride or a craft) until `!setmusic
    /// off` or logout. Scripted tracks (mount, craft, leve, duty) still
    /// play over it while they run.
    pub music_choice: Option<u16>,
    /// The Dalamud stage this player's sky shows (`crate::dalamud`),
    /// worked out at each full zone-in and re-sent on border crossings.
    /// `None` until the first zone-in: the world's `dalamud_phase` then.
    pub dalamud_stage: Option<u8>,
    /// Per-session transient party-member list — accumulates as
    /// `currentParty:AddMember(actor_id)` fires from content scripts
    /// (e.g. `SimpleContent30010.lua::onCreate` adds the tutorial
    /// allies Yda + Papalymo). The map-server re-emits the full
    /// GroupHeader / GroupMembersBegin / X08 / End sequence with
    /// this list every time it changes so the player's party-list
    /// UI stays in sync. Excludes the leader (player) — they're
    /// added at broadcast time so the slot[0]=requester convention
    /// stays consistent. B2 of the SEQ_005 unblock plan.
    pub transient_party_members: Vec<u32>,
    /// Party-composition ordinal — bumped every time
    /// `transient_party_members` changes (member push in the
    /// `PartyAddMember` appliers, roster clear in the
    /// `ContentFinished` teardown). Feeds
    /// `packets::send::groups::party_group_index`: the retail wire
    /// finding (#46 round 5, vs `invite_join_party.pcapng`) is that
    /// the 1.x client registers a party group id ONCE and ignores
    /// roster changes re-sent under an id it already holds — so every
    /// multi-member composition must ship the trio under a FRESH
    /// group_index. Solo emissions ignore this and keep the immutable
    /// login id.
    pub party_group_ordinal: u32,
    /// Per-director transient roster, keyed by `director_actor_id`.
    /// Same idea as `transient_party_members` but for directors —
    /// accumulates as `director:AddMember(actor)` fires (combat
    /// tutorial adds player + papalymo + yda + 3 wolves to the
    /// `QuestDirectorMan0g001` instance). The map-server re-emits
    /// the GroupHeader / Begin / X08 / End sequence keyed by the
    /// director's group id every time the roster changes. B4 of the
    /// SEQ_005 unblock plan.
    pub transient_director_members: std::collections::HashMap<u32, Vec<u32>>,
    /// Active content-script for the player's current scripted
    /// instance (`SimpleContent30010`, etc.). Set by
    /// `apply_create_content_area` when the player enters a content
    /// area; cleared on logout / `ContentFinished`. The ticker
    /// reads this to fire the script's `onUpdate(tick, area)` hook
    /// periodically — that's what drives ally engagement AI in the
    /// combat tutorial. B6 of the SEQ_005 unblock plan.
    pub active_content_script: Option<ActiveContentScript>,
    /// `true` once the client has acknowledged the content-warp's post-warp
    /// zone-in (an `RX 0x0007` arriving while `active_content_script` is set
    /// with `warp_complete`). Gates the content `onUpdate` driver: until the
    /// client has actually finished loading into the instance, driving the
    /// content (moving escort NPCs, starting combat) fires actor packets at a
    /// still-loading client, which crashes it (man0l1 #46 — the escort walks
    /// Sisipu immediately, unlike SEQ_005 which waits for input). Reset to
    /// `false` when a new content warp dispatches. (Garlemald-Server #46.)
    pub content_warp_acked: bool,
    /// `true` from the moment an IMMEDIATE wipe+0x10 reload recipe hits
    /// the wire (`quest_apply::apply_do_zone_change`'s resident-geometry
    /// branch / `processor::apply_do_zone_change_content`) until the
    /// client echoes `RX 0x0007` zone-in-complete. While set, inbound
    /// `0x00CA` position reports are dropped — the client keeps
    /// reporting OLD-zone coordinates through the reload window, and
    /// writing them (a) relocated the just-warped character back to the
    /// origin coords and (b) pointed `send_instance_update`'s
    /// partner-zone scan at the origin, streaming the old zone's NPC
    /// set as "new" (wire 23:44:06: teleport 133→128 followed 8 ms
    /// later by 34 phantom Drowning Wench NPCs in the camp view). The
    /// DEFERRED warp path already had this guard via
    /// `pending_zone_in`; this latch covers the immediate recipes.
    /// Cleared by the `RX 0x0007` arm; a relog can't inherit a stale
    /// latch because `handle_session_begin` upserts a fresh default
    /// `Session`. (Garlemald-Server #46, round 4.)
    pub reload_in_flight: bool,
    /// `true` from every `apply_do_zone_change` until the client's
    /// `RX 0x0007`. The cross-region warp sends its bundle at once and
    /// sets neither `pending_zone_in` nor `reload_in_flight`, so a
    /// 0x00CA the client sent from the old zone could land after the
    /// warp and overwrite the destination; a crash right then made
    /// `leave` save the new zone with the old coordinates, a void login
    /// (#503). Only position handling reads it: reports are dropped and
    /// `leave` keeps the destination the warp already saved.
    pub warp_position_pending: bool,
    /// `true` from `handle_session_begin` until the client's FIRST
    /// `RX 0x0007` of the login. While set, `apply_do_zone_change`
    /// parks any warp on `deferred_login_warp` instead of applying it:
    /// the login arm re-runs quest `onStateChange` AFTER dispatching
    /// zone-in bundle #1, and a rescue warp drained there (man0l1's
    /// PrivateAreaMasterPast/3 relog arm) used to fire its wipe pair +
    /// bundle #2 + kick 6-15 ms behind bundle #1 — the client's
    /// UI/event layer never finished initializing and every menu/talk
    /// was dead for the session (wire 00:09:23.876-.891). Cleared by
    /// the `RX 0x0007` arm, which then applies the parked warp as a
    /// normal in-session warp against a fully-loaded client.
    /// (Garlemald-Server #46, round 4.)
    pub defer_warps_until_zone_in_ack: bool,
    /// Warp parked by `apply_do_zone_change` while
    /// `defer_warps_until_zone_in_ack` is set. Last writer wins (the
    /// final drained warp names the real destination). Applied — with
    /// the full position/zone persistence a live warp performs — from
    /// the `RX 0x0007` arm. (Garlemald-Server #46, round 4.)
    pub deferred_login_warp: Option<DeferredWarp>,
    /// The login window (`defer_warps_until_zone_in_ack`) stays open past
    /// the client's first `RX 0x0007` burst: the client is still loading
    /// until it has had the content group's `/_init` (its `RX 0x0133`) and
    /// answered with a second 0x0007 burst about 4 s in. A zone change in
    /// that gap (an exit line the player logged in on) left the client on
    /// Now Loading for good (#585). Server clock ms when the window closes
    /// anyway (0: no login window).
    pub login_settle_deadline_ms: u64,
    /// The client's `/_init` group-created (`RX 0x0133`) has arrived since
    /// login: its next 0x0007 closes the login window.
    pub login_init_seen: bool,
    /// Server clock ms of the last `RX 0x0007` after `/_init` (0: none
    /// yet); the login window closes once these have gone quiet.
    pub login_last_ack_ms: u64,
    /// Secondary zone the player is currently *merged* with at a
    /// seamless boundary strip (C# `Player.zone2`). `Some(z)` while
    /// straddling the merge box of the `current_zone_id`↔`z` boundary;
    /// the seamless check uses it as the "already merged" early-out so
    /// `merge_zones` doesn't re-fire every position tick. (Garlemald-
    /// Server #46 live test.)
    pub merged_zone_id: Option<u32>,
    /// In a duty copy run in a field zone: the player's last spot that
    /// wasn't in a neighbouring zone's seamless box (x, y, z, rotation).
    /// A step into such a box puts them back here (#708). `None` outside
    /// duties, and until a duty that starts inside a box (the Zephyr Gate
    /// escort) has been walked out of it.
    pub duty_inside_position: Option<(f32, f32, f32, f32)>,
    /// When the player was last told they're about to leave the duty
    /// (server clock ms), so holding forward at the edge isn't a flood.
    pub duty_edge_told_ms: u64,
    /// Actor ids the client currently holds in its instance view (C#
    /// `Session.actorInstanceList`). Seeded by `send_zone_in_bundle`
    /// from the zone-in spawn set; grown by `send_instance_update` as
    /// the player walks new actors into range. Lets the continuous
    /// instance update avoid re-AddActor'ing actors the client already
    /// has — the fix for "NPCs only appear within 50y of a warp point".
    /// (Garlemald-Server #46 live test.)
    pub actor_instance_list: std::collections::HashSet<u32>,
    /// Other players this client currently has spawned (kept apart from
    /// `actor_instance_list`, whose NPC rules — add-only populace, the
    /// warp keep-list — don't fit players who walk away and log off).
    /// Reset by every zone-in bundle (its wipe drops them client-side);
    /// filled and pruned by `send_instance_update`.
    pub known_players: std::collections::HashSet<u32>,
    /// Actors a quest hid from this player (`player:HideActor`). The
    /// zone-in bundle skips them, so a same-zone warp right after the
    /// hide (an Echo's fade-in) doesn't send the NPC back. Actor ids
    /// carry their zone, and the set ends with the session.
    pub hidden_actors: std::collections::HashSet<u32>,
}

/// Snapshot of a player's currently-active scripted content area.
/// Carries enough state for the ticker to rebuild the
/// `LuaContentArea` userdata + invoke `onUpdate(tick, area)` without
/// needing to look anything else up.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveContentScript {
    pub parent_zone_id: u32,
    pub area_name: String,
    pub area_class_path: String,
    pub director_name: String,
    pub director_actor_id: u32,
    /// Actor id of the private-area `AreaMaster` (distinct from the
    /// content director). `send_zone_in_bundle` presents this as the
    /// zone-in area master + SetMap target so the 1.x client sees a
    /// NEW area on the content warp and re-runs its zone-in bootstrap.
    /// Without it the same-zone warp keeps zone 166's area master and
    /// the client never completes loading (SEQ_005 "Now Loading" hang).
    pub content_area_actor_id: u32,
    /// Script name (e.g. `"SimpleContent30010"`); resolves to
    /// `scripts/lua/content/<name>.lua`.
    pub content_script: String,
    /// `false` between `CreateContentArea` and the completion of the
    /// `DoZoneChangeContent` warp bundle. During this pre-warp window the
    /// content NPCs spawned by the script's `onCreate` exist server-side
    /// but have deliberately NOT been `AddActor`'d to the client (the
    /// pre-kick packet window must stay byte-clean — pmeteor's reference
    /// capture shows zero actor packets there), so per-actor broadcasts
    /// for roster members (e.g. the `ChangeState(2)` poses) are
    /// suppressed until the warp bundle has spawned them client-side.
    pub warp_complete: bool,
    /// Every actor id materialised by this content's spawn appliers
    /// (`SpawnBattleNpcById` + `SpawnActor`) while the script was
    /// active. The `ContentFinished` teardown despawns these — the
    /// director roster alone misses actors the script spawned but
    /// never `AddMember`'d (SEQ_005's `openingstoper` event trigger).
    /// (#28 S1.3.)
    pub spawned_actor_ids: Vec<u32>,
    /// The copy this session is in (`crate::content_instance`); its actors
    /// and players carry it as their zone-core instance tag. 0 = none.
    pub instance_id: u32,
    /// A party member who entered someone else's copy: the content's hooks
    /// (`onUpdate`, the teardown) run on the owner's session only.
    pub party_member: bool,
}

/// Runtime-only snapshot of an in-world retainer. Holds the minimal
/// fields the bell NPC scripts + item-trade path need; the full
/// [`crate::npc::Retainer`] object (with `ItemPackage` map) is built
/// on demand when the client wants to exchange items.
#[derive(Debug, Clone, PartialEq)]
pub struct SpawnedRetainer {
    /// `server_retainers.id` — primary key into the retainer catalog.
    pub retainer_id: u32,
    /// `server_retainers.actorClassId` — drives the 3D model / race.
    pub actor_class_id: u32,
    /// `gamedata_actor_class.classPath` for the spawned retainer.
    /// Cached on the spawn snapshot so the despawn-side code (and
    /// any future event-route lookup) doesn't need a second DB round-
    /// trip per summon.
    pub class_path: String,
    /// `server_retainers.name` — display name over the retainer's head.
    pub name: String,
    /// Composite actor id allocated by `apply_spawn_my_retainer` —
    /// `(4 << 28) | (zone << 19) | local_id` where `local_id` is
    /// derived from the owning player's actor id (top bit set so the
    /// boot spawn pass's sequential ids never collide). Routes the
    /// despawn `RemoveActor` and lets `EventStart` handlers detect
    /// "this is my retainer" by id-matching against the session
    /// snapshot, mirroring Meteor's `playerActor.currentSpawnedRetainer.actorId`
    /// check at `Map Server/PacketProcessor.cs:205`.
    pub actor_id: u32,
    /// Position in the zone, relative to the retainer bell the player
    /// clicked. Matches the `SpawnMyRetainer(bell, idx)` math in C#.
    pub position: (f32, f32, f32),
    pub rotation: f32,
    /// Mirror of `Player.sentRetainerSpawn` — flip true once the
    /// zone's tick loop sends the spawn/init/event-status packet
    /// trio to the owning player. Allocated here so the processor
    /// can keep the flag alongside the other summon state without a
    /// second HashMap.
    pub sent_spawn_packets: bool,
    /// ID of the `RetainerMeetingRelationGroup` that binds the
    /// player + retainer for the duration of the summon. `0` when
    /// the group hasn't been instantiated yet (processor sets it on
    /// a successful spawn; despawn reads it back to emit the
    /// matching `GroupDeleted` event). Tier 4 #14 B.
    pub group_id: u64,
}

#[derive(Debug, Clone)]
pub struct LoginDirectorSpec {
    pub actor_id: u32,
    pub zone_actor_id: u32,
    pub class_path: String,
    pub class_name: String,
}

#[derive(Debug, Clone)]
pub struct PendingKickEvent {
    pub trigger_actor_id: u32,
    pub owner_actor_id: u32,
    pub event_name: String,
    /// LuaParams passed from the script's `player:KickEvent(actor,
    /// "eventName", …args)` call. C# propagates these verbatim into
    /// the `KickEventPacket` body at offset 0x30; without them the
    /// client's event dispatcher doesn't have the arguments the
    /// tutorial opening event expects and silently no-ops.
    pub args: Vec<common::luaparam::LuaParam>,
}

/// A zone-in bundle parked for retail-paced dispatch — see
/// `Session::pending_zone_in`.
#[derive(Debug, Clone)]
pub struct PendingZoneIn {
    /// Unix milliseconds at which the ticker dispatches the bundle.
    pub fire_at_unix_ms: u64,
    pub spawn_type: u16,
    /// Forward to `send_zone_in_bundle` — true for warps (the trailing
    /// Mass Delete keep-list commit cleans the old zone's actors).
    pub commit_keep_list: bool,
    /// Emit the 34108 "instance" message after the bundle (pmeteor
    /// sends it when the destination is a PrivateArea).
    pub notify_private_area: bool,
}

/// Full argument set of a `quest_apply::apply_do_zone_change` call,
/// parked on `Session::deferred_login_warp` while the login zone-in is
/// still un-acked (see `Session::defer_warps_until_zone_in_ack`). The
/// `RX 0x0007` arm replays it verbatim, so the deferred path applies
/// exactly the persistence + wire recipe a live warp would have.
#[derive(Debug, Clone)]
pub struct DeferredWarp {
    pub player_id: u32,
    pub zone_id: u32,
    pub private_area: Option<String>,
    pub private_area_type: u32,
    pub spawn_type: u8,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub rotation: f32,
}

impl Session {
    pub fn new(id: u32) -> Self {
        Self {
            id,
            language_code: 1,
            is_updates_locked: true,
            ..Default::default()
        }
    }
}

/// Inventory row. Fields mirror `DataObjects/InventoryItem.cs` so the packet
/// builders can dump a contiguous blob.
#[derive(Debug, Clone, Default)]
pub struct InventoryItem {
    pub unique_id: u64,
    pub item_id: u32,
    pub quantity: i32,
    pub quality: u8,
    pub slot: u16,
    pub link_slot: u16,
    pub item_package: u16,

    pub tag: ItemTag,
}

/// Per-item modifier set, mirrors `DataObjects/InventoryItem.cs::ItemModifier`
/// plus the fields needed by the 0x0190 `MassSetItemModifier` packet (which
/// the C# fork never emits but retail does — see
/// `captures/retail_pcap_gap_analysis.md`).
///
/// Wire format is 0x2E (46) bytes — wiki says 0x2A but Meteor's
/// `WriteBytes` and the actual retail captures show 0x2E. The discrepancy
/// is the wiki collapsing the `materiaType[5]` + `materiaGrade[5]` arrays.
#[derive(Debug, Clone, Default)]
pub struct ItemTag {
    /// The item has a `server_items_modifiers` row, so these values are
    /// its own. Without one, gear goes out at full condition (#913).
    pub stored: bool,
    pub durability: u32,
    pub use_count: u16,
    pub materia_id: u32,
    pub materia_life: u32,
    pub main_quality: u8,
    /// Three sub-quality channels (1.x's per-stat NQ/HQ tier). Retail
    /// captures show `[1, 1, 1]` as the NQ-default state, not all-zero.
    pub sub_quality: [u8; 3],
    pub polish: u32,
    pub param1: u32,
    pub param2: u32,
    pub param3: u32,
    pub spiritbind: u16,
    /// Up to 5 materia slots: type id at index `i`, grade at index `i`.
    pub materia_type: [u8; 5],
    pub materia_grade: [u8; 5],
    /// How many of the stack are offered in a trade window; goes out in
    /// the item's third dealing field (Meteor's `SetTradeQuantity`). 0
    /// everywhere but the trade package (#914).
    pub trade_quantity: i32,
    /// A bazaar listing (bag 7): the client's bazaar kind (11 single,
    /// 12 sold one by one at a unit price, 13 sold as a set at a total
    /// price) and that price. 0 when the item isn't listed.
    pub bazaar_mode: u8,
    pub bazaar_price: u32,
    /// A wanted listing's reward (#914 stage 2): the bazaar row of the item
    /// wanted in return, as `(package << 16) | slot`, sent as Meteor's
    /// `SetAsOfferTo` (dealing mode 1, referenced). 0 for a gil listing.
    /// Set on the wire copy only, never stored.
    pub bazaar_attached: u32,
    /// The wanted item of a wanted listing, sent as Meteor's `SetSeeking`
    /// (tag 0xCA, attached). A wire-only row: it has no item row anywhere.
    pub bazaar_wanted: bool,
    /// Both rows of a wanted listing: the listing's id, so a fill names
    /// the very listing the filler was shown (a row id can be listed
    /// again with another count). Server-side only, never sent.
    pub bazaar_listing: u64,
}

/// Mainhand/offhand weapon stats ported from `gamedata_items_weapon`.
/// `None` on non-weapon items (the JOIN yields NULLs, parsed as None).
///
/// Loaded once at boot and read by `apply_player_weapon_stats` — unlike
/// `gear_bonuses` which sums across all slots, weapon attributes come
/// from the main-hand only (+ offhand for dual-wield / shield), and
/// they're `set` into modifiers (replacing the previous weapon's
/// values) rather than added.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WeaponAttributes {
    /// Auto-attack delay in milliseconds. DB stores `damageInterval`
    /// as REAL seconds (typical: 2.5–4.0) — loader multiplies by 1000
    /// and rounds to u32.
    pub delay_ms: u32,
    /// `damageAttributeType1` — hit type (Slashing / Piercing / Blunt /
    /// etc.). Raw enum value as stored; feeds
    /// [`Modifier::AttackType`].
    pub attack_type: u16,
    /// `frequency` — number of hits per swing. 1 = single-hit melee,
    /// 2 = dual-wield / paired daggers, etc. Baseline is 1; populated
    /// by the equipped weapon.
    pub hit_count: u16,
    /// `damagePower` — the raw weapon-damage component of auto-attacks.
    /// Not a Modifier because nothing on the wire cares; stored on
    /// ItemData and read by `attack_calculate_base_damage` directly
    /// off the equipped item.
    pub damage_power: u16,
    /// `attack` — flat Attack stat bonus the weapon confers. Added to
    /// [`Modifier::Attack`] on equip alongside paramBonus deltas.
    pub attack: u16,
    /// `parry` — flat Parry stat bonus. Added to [`Modifier::Parry`]
    /// on equip.
    pub parry: u16,
}

/// Reference data for an item, keyed by `item_id`. Populated from the
/// `server_items` table on startup.
#[derive(Debug, Clone, Default)]
pub struct ItemData {
    pub id: u32,
    pub name: String,
    pub singular: String,
    pub plural: String,
    pub start_with_vowel: bool,
    pub kana: String,
    pub description: String,
    pub icon: u16,
    pub rarity: u16,
    pub item_ui_category: u16,
    /// Most of this item one bag slot holds (`gamedata_items.maxStack`; the
    /// `stackSize` column is empty). 99 when the data has none (#909).
    pub stack_size: u32,
    pub item_level: u16,
    pub equip_level: u16,
    pub price: u32,
    pub buy_price: u32,
    pub sell_price: u32,
    pub bazaar_category: u8,
    pub unknown1: u8,
    pub unknown2: u8,
    pub is_exclusive: bool,
    pub is_rare: bool,
    pub is_ex: bool,
    pub is_dyeable: bool,
    pub is_tradable: bool,
    pub is_untradable: bool,
    pub is_soldable: bool,
    /// Pre-parsed stat bonuses from `gamedata_items_equipment.paramBonus`.
    /// Each pair is `(modifier_id, delta)` — add `delta` to
    /// `Modifier::from_u32(modifier_id)` when this item is equipped.
    ///
    /// Decoding rule: `modifier_id = paramBonusType - 15001` for types
    /// in `15001..=15100`. Other ranges are ignored — `16xxx` are item
    /// class-kind flags (what job can equip), `20xxx` sit in an
    /// unmapped Meteor-side namespace (possibly `ParamGrow`-class
    /// effects), `1015xxx` is a `1_000_000`-offset conditional/HQ
    /// variant of `15xxx` that never landed in Meteor's C# loader
    /// either, and `-1` is the empty-slot sentinel. Bogus rows (e.g.
    /// non-zero value at `-1` type) get dropped silently.
    ///
    /// Empty on non-equipment items (consumables, crafting materials,
    /// crystal stacks) because `gamedata_items_equipment` has no row —
    /// the loader's LEFT JOIN fills with `NULL` and we skip.
    pub gear_bonuses: Vec<(u32, i32)>,
    /// Defense of an armor piece (`gamedata_items_armor.defense`, shields
    /// included); 0 for anything else. Summed into
    /// [`Modifier::ArmorDefense`](crate::actor::modifier::Modifier::ArmorDefense)
    /// while worn (#863).
    pub armor_defense: u16,
    /// The high-quality bonus: paramBonus slot 4 of a crafted piece, worn
    /// on top of [`Self::gear_bonuses`] only when the item is HQ (quality
    /// 2-4). Archived NQ tooltips never list it (841 crafted items
    /// checked), and only crafted gear has one.
    pub hq_bonuses: Vec<(u32, i32)>,
    /// `Some` for weapons (main-hand / offhand / shields), `None`
    /// otherwise. Read by `apply_player_weapon_stats` during recalc —
    /// the main-hand entry drives Delay / HitCount / AttackType; both
    /// hands contribute their `attack`/`parry` flats.
    pub weapon: Option<WeaponAttributes>,
}

/// Seamless zone boundary. Port of `DataObjects/SeamlessBoundry.cs`. Each
/// row represents a pair of zones that share a border:
///
/// * `zone1_*` — bounding box inside which the player is in `zone_id_1`.
/// * `zone2_*` — bounding box inside which the player is in `zone_id_2`.
/// * `merge_*` — the narrow "both zones are visible" strip where the
///   WorldManager calls `MergeZones` to pull in the adjacent zone's actors.
#[derive(Debug, Clone, Copy)]
pub struct SeamlessBoundary {
    pub id: u32,
    pub region_id: u32,
    pub zone_id_1: u32,
    pub zone_id_2: u32,

    pub zone1_x1: f32,
    pub zone1_y1: f32,
    pub zone1_x2: f32,
    pub zone1_y2: f32,

    pub zone2_x1: f32,
    pub zone2_y1: f32,
    pub zone2_x2: f32,
    pub zone2_y2: f32,

    pub merge_x1: f32,
    pub merge_y1: f32,
    pub merge_x2: f32,
    pub merge_y2: f32,
}

/// `CheckPosInBounds(x, y, x1, y1, x2, y2)` — matches the C# axis-order-
/// agnostic bounding-box check (either `x1 < x < x2` or `x1 > x > x2`).
/// Whether (x, z) stands in a neighbouring zone's box of one of `zone`'s
/// seamless boundaries: the step that would move a player in the open
/// world into that zone. Merge strips don't count (they keep the player in
/// `zone`), nor other zones' boundaries.
pub fn in_neighbouring_zone_box(bounds: &[SeamlessBoundary], zone: u32, x: f32, z: f32) -> bool {
    bounds.iter().any(|b| {
        (b.zone_id_1 == zone
            && b.zone_id_2 != zone
            && check_pos_in_bounds(x, z, b.zone2_x1, b.zone2_y1, b.zone2_x2, b.zone2_y2))
            || (b.zone_id_2 == zone
                && b.zone_id_1 != zone
                && check_pos_in_bounds(x, z, b.zone1_x1, b.zone1_y1, b.zone1_x2, b.zone1_y2))
    })
}

pub fn check_pos_in_bounds(x: f32, y: f32, x1: f32, y1: f32, x2: f32, y2: f32) -> bool {
    let x_ok = (x1 < x && x < x2) || (x1 > x && x > x2);
    let y_ok = (y1 < y && y < y2) || (y1 > y && y > y2);
    x_ok && y_ok
}

/// One row in `server_zones_spawnlocations` — a named entry point that
/// `DoZoneChange(player, zoneEntrance)` warps to.
#[derive(Debug, Clone)]
pub struct ZoneEntrance {
    pub id: u32,
    pub zone_id: u32,
    pub private_area_name: Option<String>,
    pub private_area_level: i32,
    pub spawn_type: u8,
    pub spawn_x: f32,
    pub spawn_y: f32,
    pub spawn_z: f32,
    pub spawn_rotation: f32,
}

/// Zone-to-zone teleport row (aetheryte destinations, cutscene-driven
/// transitions, `DataObjects/ZoneConnection.cs`).
#[derive(Debug, Clone)]
pub struct ZoneConnection {
    pub id: u32,
    pub zone_id: u32,
    pub destination_zone_id: u32,
    pub destination_spawn_type: u8,
    pub destination_x: f32,
    pub destination_y: f32,
    pub destination_z: f32,
    pub destination_rot: f32,
}

/// Pending trade transaction (ported from TradeTransaction.cs). Both sides of
/// a trade reference the same struct via an `Arc<Mutex<_>>` in the real
/// implementation; Phase 4 keeps just the data shape.
#[derive(Debug, Clone, Default)]
pub struct TradeTransaction {
    pub initiator_id: u32,
    pub target_id: u32,
    pub initiator_items: Vec<InventoryItem>,
    pub target_items: Vec<InventoryItem>,
    pub initiator_gil: u32,
    pub target_gil: u32,
    pub initiator_accepted: bool,
    pub target_accepted: bool,
}

/// Represents a player's search-board entry (`DataObjects/SearchEntry.cs`).
#[derive(Debug, Clone, Default)]
pub struct SearchEntry {
    pub actor_id: u32,
    pub name: String,
    pub message: String,
    pub current_class: u8,
    pub current_level: u8,
    pub zone_id: u32,
}

/// Represents one guildleve (`DataObjects/GuildleveData.cs`).
#[derive(Debug, Clone, Default)]
pub struct GuildleveData {
    pub id: u32,
    pub zone_id: u32,
    pub name: String,
    pub difficulty: u8,
    pub leve_type: u8,
    pub reward_exp: u32,
    pub reward_gil: u32,
}

#[cfg(test)]
mod seamless_data_tests {
    use super::check_pos_in_bounds;

    /// The game-data rows as (zoneId1, zoneId2, zone1 box, zone2 box,
    /// merge box), each box as x1, y1, x2, y2. The INSERT lists zone2's
    /// columns as x1, x2, y1, y2, so they are put back in order here.
    #[allow(clippy::type_complexity)]
    fn seam_rows() -> Vec<(u32, u32, [f32; 4], [f32; 4], [f32; 4])> {
        let sql = include_str!("../../common/sql/data/server_seamless_zonechange_bounds.sql");
        sql.lines()
            .filter(|l| l.starts_with('('))
            .map(|l| {
                let v: Vec<f32> = l
                    .trim_start_matches('(')
                    .trim_end_matches([',', ';', ')'])
                    .split(',')
                    .map(|n| n.trim().parse().unwrap())
                    .collect();
                assert_eq!(v.len(), 16, "row {l}");
                (
                    v[2] as u32,
                    v[3] as u32,
                    [v[4], v[5], v[6], v[7]],
                    [v[8], v[10], v[9], v[11]],
                    [v[12], v[13], v[14], v[15]],
                )
            })
            .collect()
    }

    /// The seam table as the server loads it (region ids aren't needed here).
    fn boundaries() -> Vec<super::SeamlessBoundary> {
        seam_rows()
            .into_iter()
            .enumerate()
            .map(|(i, (z1, z2, b1, b2, m))| super::SeamlessBoundary {
                id: i as u32,
                region_id: 0,
                zone_id_1: z1,
                zone_id_2: z2,
                zone1_x1: b1[0],
                zone1_y1: b1[1],
                zone1_x2: b1[2],
                zone1_y2: b1[3],
                zone2_x1: b2[0],
                zone2_y1: b2[1],
                zone2_x2: b2[2],
                zone2_y2: b2[3],
                merge_x1: m[0],
                merge_y1: m[1],
                merge_x2: m[2],
                merge_y2: m[3],
            })
            .collect()
    }

    /// #708: a field duty in the North Shroud (152) ends at Central
    /// Shroud's (150) box on the road north (x -930 to -870, z -1436 to
    /// -1423: the strip that, in the open world, moves the player into 150); the duty's own ground, 152's
    /// own box and other zones' boundaries don't count.
    #[test]
    fn duty_edge_is_the_neighbouring_zones_box() {
        let b = boundaries();
        let leaves = |zone, x, z| super::in_neighbouring_zone_box(&b, zone, x, z);
        assert_eq!(seam_zone(-900.0, -1430.0), Some(150));
        assert!(
            leaves(152, -900.0, -1430.0),
            "Central Shroud past the road seam"
        );
        assert!(!leaves(152, -1219.0, -2245.0), "Gcg701's Ixal clearing");
        assert!(
            !leaves(150, -900.0, -1400.0),
            "150's own ground, for a 150 duty"
        );
        // A point in 152's own box of that boundary stays inside.
        let own = b
            .iter()
            .find(|r| r.zone_id_1 == 152 || r.zone_id_2 == 152)
            .map(|r| {
                if r.zone_id_1 == 152 {
                    (
                        (r.zone1_x1 + r.zone1_x2) / 2.0,
                        (r.zone1_y1 + r.zone1_y2) / 2.0,
                    )
                } else {
                    (
                        (r.zone2_x1 + r.zone2_x2) / 2.0,
                        (r.zone2_y1 + r.zone2_y2) / 2.0,
                    )
                }
            })
            .unwrap();
        assert!(!leaves(152, own.0, own.1), "152's own box at {own:?}");
    }

    /// Which zone the seam table hands a player at (x, z) to, if any.
    fn seam_zone(x: f32, z: f32) -> Option<u32> {
        for (z1, z2, b1, b2, _) in seam_rows() {
            if check_pos_in_bounds(x, z, b1[0], b1[1], b1[2], b1[3]) {
                return Some(z1);
            }
            if check_pos_in_bounds(x, z, b2[0], b2[1], b2[2], b2[3]) {
                return Some(z2);
            }
        }
        None
    }

    /// Central Shroud (150) and East Shroud (151) meet at x 1058 (z -1052
    /// to -935), z -925 (x 1060 to 1185) and x 1185 (z -925 to -865); the
    /// floors match in height there. Each stretch hands the player across
    /// (#470).
    #[test]
    fn central_and_east_shroud_are_seamed() {
        for (x, z, zone) in [
            (1045.0, -1000.0, 150),
            (1070.0, -1000.0, 151),
            (1100.0, -910.0, 150),
            (1100.0, -940.0, 151),
            (1170.0, -890.0, 150),
            (1195.0, -890.0, 151),
        ] {
            assert_eq!(seam_zone(x, z), Some(zone), "at ({x}, {z})");
        }
    }

    /// Leaving the Roost / 206 strip by its east side (toward the Roost
    /// door or the streets east of it) enters Gridania (155), and the
    /// strip's north edge is deep enough that a walk can't step over it.
    /// Before, a player from 206 stayed in 206 on Gridania's streets (#722).
    #[test]
    fn roost_strip_east_side_is_gridania() {
        for (x, z, zone) in [
            (100.0, -1237.0, 155),
            (105.0, -1227.0, 155),
            (130.0, -1280.0, 155),
            (75.0, -1212.0, 155),
            (64.0, -1270.0, 206),
        ] {
            assert_eq!(seam_zone(x, z), Some(zone), "at ({x}, {z})");
        }
        assert_eq!(seam_zone(75.0, -1240.0), None, "the strip itself merges");
    }

    /// Central Shroud (150) and South Shroud (154) meet along z 352, from
    /// x 175 to 480, at matching heights (#477).
    #[test]
    fn central_and_south_shroud_are_seamed() {
        for (x, z, zone) in [
            (180.0, 340.0, 150),
            (180.0, 362.0, 154),
            (400.0, 340.0, 150),
            (400.0, 362.0, 154),
            (470.0, 340.0, 150),
            (470.0, 362.0, 154),
        ] {
            assert_eq!(seam_zone(x, z), Some(zone), "at ({x}, {z})");
        }
    }

    /// Central Thanalan (170) and Eastern Thanalan (171) meet along
    /// x 767.5, from z -760 to -445, at matching heights (#491).
    #[test]
    fn central_and_eastern_thanalan_are_seamed() {
        for (x, z, zone) in [
            (750.0, -750.0, 170),
            (785.0, -750.0, 171),
            (750.0, -600.0, 170),
            (785.0, -600.0, 171),
            (750.0, -460.0, 170),
            (785.0, -460.0, 171),
        ] {
            assert_eq!(seam_zone(x, z), Some(zone), "at ({x}, {z})");
        }
    }

    /// Central Thanalan (170) and Western Thanalan (172) meet along
    /// x -640, from z -585 to -255; the valley road crosses at z -440
    /// (#500).
    #[test]
    fn central_and_western_thanalan_are_seamed() {
        for (x, z, zone) in [
            (-625.0, -575.0, 170),
            (-655.0, -575.0, 172),
            (-625.0, -440.0, 170),
            (-655.0, -440.0, 172),
            (-625.0, -265.0, 170),
            (-655.0, -265.0, 172),
        ] {
            assert_eq!(seam_zone(x, z), Some(zone), "at ({x}, {z})");
        }
    }

    /// Central Thanalan (170) and Northern Thanalan (173) meet along
    /// z -1088, from x -515 to -380 (#500).
    #[test]
    fn central_and_northern_thanalan_are_seamed() {
        for (x, z, zone) in [
            (-505.0, -1072.0, 170),
            (-505.0, -1104.0, 173),
            (-450.0, -1072.0, 170),
            (-450.0, -1104.0, 173),
            (-390.0, -1072.0, 170),
            (-390.0, -1104.0, 173),
        ] {
            assert_eq!(seam_zone(x, z), Some(zone), "at ({x}, {z})");
        }
    }

    /// Central Shroud (150) and North Shroud (152) meet on one road, along
    /// z -1441 from x -912 to -888, at matching heights (y 20). Without it
    /// nothing in the North Shroud could be reached on foot (#569).
    #[test]
    fn central_and_north_shroud_are_seamed() {
        for (x, z, zone) in [
            (-910.0, -1430.0, 150),
            (-910.0, -1452.0, 152),
            (-900.0, -1430.0, 150),
            (-900.0, -1452.0, 152),
            (-890.0, -1430.0, 150),
            (-890.0, -1452.0, 152),
        ] {
            assert_eq!(seam_zone(x, z), Some(zone), "at ({x}, {z})");
        }
    }

    /// Central Shroud (150) and West Shroud (153) meet along x -1121, from
    /// z -518 to -484, at matching heights (y -10 to -12; 150 to the east)
    /// (#569).
    #[test]
    fn central_and_west_shroud_are_seamed() {
        for (x, z, zone) in [
            (-1110.0, -515.0, 150),
            (-1132.0, -515.0, 153),
            (-1110.0, -500.0, 150),
            (-1132.0, -500.0, 153),
            (-1110.0, -485.0, 150),
            (-1132.0, -485.0, 153),
        ] {
            assert_eq!(seam_zone(x, z), Some(zone), "at ({x}, {z})");
        }
    }

    /// Lower La Noscea (128) and Eastern La Noscea (130) meet along two
    /// 64-yalm tile edges at the same height: x 896 from z -384 to -320,
    /// and z -320 from x 896 to 960 (128 to the west and south). Without
    /// them a player walking east stayed in 128 and nothing in 130 fired,
    /// such as the Cassiopeia Hollow entrance (#553).
    #[test]
    fn lower_and_eastern_la_noscea_are_seamed() {
        for (x, z, zone) in [
            (880.0, -380.0, 128),
            (912.0, -380.0, 130),
            (880.0, -350.0, 128),
            (912.0, -350.0, 130),
            (880.0, -324.0, 128),
            (912.0, -324.0, 130),
            (900.0, -305.0, 128),
            (900.0, -335.0, 130),
            (955.0, -305.0, 128),
            (955.0, -335.0, 130),
        ] {
            assert_eq!(seam_zone(x, z), Some(zone), "at ({x}, {z})");
        }
    }

    /// The other La Noscea field borders (#554), where the client floors of
    /// both layouts meet at the same height on a 64-yalm tile edge:
    /// - Lower (128) / Western (129): a corner, x -512 for z -704 to -640
    ///   (129 to the west) and z -640 for x -576 to -512 (129 to the north);
    /// - Eastern (130) / Upper (135): x 896 for z -1728 to -1600 (135 to the
    ///   west);
    /// - Western (129) / Upper (135): z -1472 for x -1088 to -960 (135 to
    ///   the north).
    #[test]
    fn la_noscea_fields_are_seamed() {
        for (x, z, zone) in [
            (-496.0, -700.0, 128),
            (-528.0, -700.0, 129),
            (-496.0, -660.0, 128),
            (-528.0, -660.0, 129),
            (-570.0, -625.0, 128),
            (-570.0, -655.0, 129),
            (-530.0, -625.0, 128),
            (912.0, -1720.0, 130),
            (880.0, -1720.0, 135),
            (912.0, -1610.0, 130),
            (880.0, -1610.0, 135),
            (-1080.0, -1456.0, 129),
            (-1080.0, -1488.0, 135),
            (-970.0, -1456.0, 129),
            (-970.0, -1488.0, 135),
        ] {
            assert_eq!(seam_zone(x, z), Some(zone), "at ({x}, {z})");
        }
    }

    /// Coerthas (region 102): the North Shroud road comes in at 145, and the
    /// Central Highlands (143) join each of the other four fields where a
    /// road runs over the layout edge: 144 at x 768, 145 on the diagonal
    /// road at (800, 700) and the Weeping Vale road at z 320, 147 at x -256
    /// and 148 at x -1280. The floors match in height at each (#610).
    #[test]
    fn coerthas_fields_are_seamed() {
        for (x, z, zone) in [
            (752.0, -324.0, 143),
            (784.0, -324.0, 144),
            (776.0, 684.0, 143),
            (808.0, 716.0, 145),
            (1118.0, 304.0, 143),
            (1118.0, 336.0, 145),
            (-240.0, 924.0, 143),
            (-270.0, 924.0, 147),
            (-1264.0, 0.0, 143),
            (-1296.0, 0.0, 148),
        ] {
            assert_eq!(seam_zone(x, z), Some(zone), "at ({x}, {z})");
        }
    }

    /// Southern Thanalan (174) borders Eastern Thanalan (171), not Central
    /// Thanalan: they meet along z 512, from x 1400 to 1545, where a ledge
    /// road (y 288-291) runs down into the canyon (#500).
    #[test]
    fn eastern_and_southern_thanalan_are_seamed() {
        for (x, z, zone) in [
            (1410.0, 497.0, 171),
            (1410.0, 527.0, 174),
            (1435.0, 497.0, 171),
            (1435.0, 527.0, 174),
            (1535.0, 497.0, 171),
            (1535.0, 527.0, 174),
        ] {
            assert_eq!(seam_zone(x, z), Some(zone), "at ({x}, {z})");
        }
    }
}

#[cfg(test)]
mod region_border_data_tests {
    /// Zone lines between regions: the seam table only joins zones inside
    /// one region, so where a road runs on into another region a push circle
    /// at the road's end loads the other zone (#496). Each entry is the
    /// circle on one side, (unique id, script folder), and its way back.
    /// A circle's unique id and the script folder (its zone's area name).
    type Side = (&'static str, &'static str);

    const BORDERS: &[(Side, Side)] = &[
        (
            ("mor_dhona_border1", "fst0Field02"),
            ("east_shroud_border1", "lak0Field01"),
        ),
        (
            ("coerthas_border1", "fst0Field03"),
            ("north_shroud_border1", "roc0Field03"),
        ),
    ];

    struct Line {
        zone: u32,
        at: (f32, f32, f32),
        radius: f32,
        guard: u32,
        to_zone: u32,
        to: (f32, f32, f32),
        rotation: f32,
    }

    fn line(unique_id: &str, folder: &str) -> Line {
        let spawns = include_str!("../../common/sql/data/server_spawn_locations.sql");
        let classes = include_str!("../../common/sql/data/gamedata_actor_class.sql");
        let row = spawns
            .lines()
            .find(|l| l.contains(&format!("'{unique_id}'")))
            .unwrap_or_else(|| panic!("no spawn row for {unique_id}"));
        let f: Vec<&str> = row.trim_start_matches('(').split(", ").collect();
        let num = |s: &str| s.parse::<f32>().unwrap();
        let class = f[1];
        let start = classes
            .find(&format!("\n({class}, "))
            .unwrap_or_else(|| panic!("no class {class}"));
        let body = &classes[start..start + 400];
        let r = body.split("\"radius\": \"").nth(1).expect("a push circle");
        let radius = num(&r[..r.find('"').unwrap()]);

        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "../scripts/lua/unique/{folder}/PopulaceStandard/{unique_id}.lua"
        ));
        let lua = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
        let g = lua.split("GetZoneID() ~= ").nth(1).expect("a zone guard");
        let guard = g[..g.find(')').unwrap()].trim().parse().unwrap();
        let c = lua
            .split("DoZoneChange(player, ")
            .nth(1)
            .expect("a DoZoneChange");
        let a: Vec<&str> = c[..c.find(')').unwrap()]
            .split(',')
            .map(str::trim)
            .collect();
        assert_eq!(a.len(), 8, "{unique_id}: {a:?}");
        Line {
            zone: f[3].parse().unwrap(),
            at: (num(f[6]), num(f[7]), num(f[8])),
            radius,
            guard,
            to_zone: a[0].parse().unwrap(),
            to: (num(a[4]), num(a[5]), num(a[6])),
            rotation: num(a[7]),
        }
    }

    /// Both sides exist and lead to each other; each script only fires in
    /// its own zone (a push sent while still loading can name the old zone).
    #[test]
    fn region_borders_lead_both_ways() {
        for &((a, fa), (b, fb)) in BORDERS {
            let (there, back) = (line(a, fa), line(b, fb));
            assert_eq!(there.guard, there.zone, "{a} guards its own zone");
            assert_eq!(back.guard, back.zone, "{b} guards its own zone");
            assert_eq!(there.to_zone, back.zone, "{a} leads to {b}'s zone");
            assert_eq!(back.to_zone, there.zone, "{b} leads to {a}'s zone");
        }
    }

    /// The landing spot is well clear of the circle that leads back, and
    /// the player faces away from it, so they don't bounce straight back.
    #[test]
    fn region_border_landings_clear_the_way_back() {
        for &((a, fa), (b, fb)) in BORDERS {
            let (there, back) = (line(a, fa), line(b, fb));
            for (from, to, name) in [(&there, &back, a), (&back, &there, b)] {
                let (dx, dz) = (to.at.0 - from.to.0, to.at.2 - from.to.2);
                let gap = (dx * dx + dz * dz).sqrt();
                assert!(
                    gap >= to.radius + 5.0,
                    "{name} lands {gap} from a {} circle",
                    to.radius
                );
                assert!(
                    (from.to.1 - to.at.1).abs() < 10.0,
                    "{name} lands at the road's height"
                );
                // Facing is atan2(dx, dz); away from the circle is the other way round.
                let away = (-dx).atan2(-dz);
                let off = (from.rotation - away + std::f32::consts::PI)
                    .rem_euclid(2.0 * std::f32::consts::PI)
                    - std::f32::consts::PI;
                assert!(
                    off.abs() < 0.8,
                    "{name} faces {} vs away {away}",
                    from.rotation
                );
            }
        }
    }
}
