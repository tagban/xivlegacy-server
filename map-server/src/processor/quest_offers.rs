// XIVLegacy Server — FINAL FANTASY XIV v1.23b server (lobby/world/map)
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Quest offers: quests a player can take but hasn't, shown on the NPC who
//! gives them.
//!
//! pmeteor keeps every available quest at `SEQ_ACCEPT` (65535). Its
//! `onStateChange(SEQ_ACCEPT)` names the giver (`quest:SetENpc(giver,
//! QFLAG_TALK)`), the marker goes up on that NPC, and talking to them runs
//! the quest's `onTalk` at `SEQ_ACCEPT`, which shows the offer and calls
//! `player:AcceptQuest(quest)` on a yes. Here the offers live on the
//! character (`Character::quest_offers`), rebuilt at zone-in, whenever
//! the journal changes and when the player's level changes.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use super::PacketProcessor;
#[cfg(test)]
use crate::actor::quest::QFLAG_REWARD;
#[cfg(test)]
use crate::actor::quest::offer_beats_claims;
use crate::actor::quest::{QuestEnpc, is_story_quest};
use crate::lua::command::LuaCommand;
use crate::runtime::actor_registry::ActorHandle;

/// pmeteor `SEQ_ACCEPT`: the sequence of a quest that's offered, not taken.
pub(crate) const SEQ_ACCEPT: u32 = 65535;

/// Each quest's offer markers, from its `onStateChange(SEQ_ACCEPT)`. The
/// arm only names the giver, so it's read once per quest and kept.
fn givers() -> &'static Mutex<HashMap<u32, Vec<QuestEnpc>>> {
    static GIVERS: OnceLock<Mutex<HashMap<u32, Vec<QuestEnpc>>>> = OnceLock::new();
    GIVERS.get_or_init(Default::default)
}

/// Whether a quest is offered at its giver. The default-talk carriers
/// (`Dft*`) and the opening tutorials (`Trl*`) never are. The main scenario
/// (`Man*`) is offered only where it follows another quest: the opening
/// quests replace themselves in-script, but from the level 8 quest on, each
/// nation's story is given by its giver once the quest before it is done.
fn is_offerable(script_name: &str, has_prerequisite: bool) -> bool {
    if script_name.starts_with("dft") || script_name.starts_with("trl") {
        return false;
    }
    !script_name.starts_with("man") || has_prerequisite
}

/// Client system text: story quests can't be abandoned.
const TEXT_STORY_NOT_ABANDONED: u16 = 25233;
/// Client system text: this quest (the param) can't be abandoned now.
const TEXT_CANNOT_ABANDON: u16 = 25229;

/// The client text to refuse dropping `quest_id` with, or `None` when it
/// may be dropped. Only a quest its giver would offer again may be
/// dropped (the offers' own rule): dropping an opening quest left the
/// main story unreachable. A quest not in the catalog isn't refused.
pub(crate) fn drop_refusal(engine: &crate::lua::LuaEngine, quest_id: u32) -> Option<u16> {
    let meta = engine
        .catalogs()
        .quests
        .read()
        .ok()?
        .get(&quest_id)
        .cloned()?;
    refusal_text(&meta.class_name, quest_id, meta.prerequisite)
}

/// `drop_refusal` for a quest's script name and prerequisite column.
fn refusal_text(class_name: &str, quest_id: u32, prerequisite: u32) -> Option<u16> {
    let name = class_name.to_lowercase();
    if is_offerable(&name, !prerequisites(quest_id, prerequisite).is_empty()) {
        return None;
    }
    Some(if name.starts_with("man") {
        TEXT_STORY_NOT_ABANDONED
    } else {
        TEXT_CANNOT_ABANDON
    })
}

/// Refuse dropping `quest_id` when `drop_refusal` says so, telling the
/// player why. True when refused: the caller then changes nothing (no
/// `onFinish`, the quest stays in the journal).
pub(crate) async fn refuse_drop(
    handle: &ActorHandle,
    quest_id: u32,
    engine: &crate::lua::LuaEngine,
    world: &crate::world_manager::WorldManager,
) -> bool {
    let Some(text_id) = drop_refusal(engine, quest_id) else {
        return false;
    };
    tracing::info!(
        player = handle.actor_id,
        quest = quest_id,
        text_id,
        "AbandonQuest refused: the quest would not be offered again",
    );
    if let Some(client) = world.client(handle.session_id).await {
        let mut pkt = crate::packets::send::misc::build_text_sheet_no_source_auto(
            crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
            crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
            text_id,
            crate::packets::send::misc::MESSAGE_TYPE_SYSTEM,
            &[common::luaparam::LuaParam::UInt32(quest_id)],
            false,
        );
        pkt.set_target_id(handle.session_id);
        client.send_bytes(pkt.to_bytes()).await;
    }
    true
}

/// Quests that follow any one of several others, which the single
/// `prerequisite` column can't say: Fade to White follows whichever
/// nation's level 13 quest the player finished, and The Usual Suspect
/// (Hildibrand's first case, Etc5u1) follows whichever nation's Etc5?0.
/// Louisoix's level 45 primal battles follow the Grand Company battle
/// against the same foe in any company: Ifrit Bleeds, We Can Kill It
/// (Sum6a0) follows It Kills with Fire (Gc?101), and Taming the Tempest
/// (Sum6g0) follows In for Garuda Wakening (Gc?104). A Feast of Fools
/// (Sum6m0), the moogle king, also follows It Kills with Fire.
/// Hatching-tide: each city's Dreamer's Dilemma (Spl0u2, Spl0g2, Spl0l2)
/// follows any city's Dreamer's Gospel, and Scrambled Eggs (Spl101, the
/// next year's quest) follows any city's Dreamer's Dilemma. Moonfire
/// Faire's Bombard Backlash (Spl102) follows The Heat Is On (Spl0i1).
/// Call of Booty (Etc303) follows whichever nation's pirate quest the
/// player finished: Cutthroat Prices (Etc3u3), A Slippery Stone (Etc3g3)
/// or What a Pirate Wants (Etc3l3).
const ANY_OF_PREREQUISITES: &[(u32, &[u32])] = &[
    (110013, &[110004, 110008, 110012]),
    (110849, &[110828, 110838, 110848]),
    (110627, &[111416, 111616, 111816]),
    (110867, &[111430, 111630, 111830]),
    (110816, &[111416, 111616, 111816]),
    (110790, HATCHING_GOSPELS),
    (110795, HATCHING_GOSPELS),
    (110805, HATCHING_GOSPELS),
    (110859, HATCHING_DILEMMAS),
    (110860, &[110799]),
    (110810, &[110728, 110737, 110746]),
    (110869, &[111433, 111633, 111833]),
];

/// The Dreamer's Gospel in Ul'dah, Gridania and Limsa Lominsa.
const HATCHING_GOSPELS: &[u32] = &[110789, 110794, 110804];

/// Quests of which an adventurer does one: the same seasonal quest in
/// each city (one Dreamer's Gospel, one Dreamer's Dilemma). Once one is
/// taken or done, the others aren't offered.
const ONE_OF: &[&[u32]] = &[HATCHING_GOSPELS, HATCHING_DILEMMAS];

/// The Dreamer's Dilemma in Ul'dah, Gridania and Limsa Lominsa.
const HATCHING_DILEMMAS: &[u32] = &[110790, 110795, 110805];

/// Whether `quest_id` is kept back because the player took (`has`) or
/// finished (`done`) another quest of its `ONE_OF` set.
fn one_of_taken(quest_id: u32, has: impl Fn(u32) -> bool, done: impl Fn(u32) -> bool) -> bool {
    ONE_OF
        .iter()
        .filter(|set| set.contains(&quest_id))
        .flat_map(|set| set.iter())
        .any(|&other| other != quest_id && (has(other) || done(other)))
}

/// The quests any one of which unlocks this one (empty: none needed).
fn prerequisites(quest_id: u32, prerequisite: u32) -> Vec<u32> {
    match ANY_OF_PREREQUISITES.iter().find(|(id, _)| *id == quest_id) {
        Some((_, any)) => any.to_vec(),
        None if prerequisite != 0 => vec![prerequisite],
        None => Vec::new(),
    }
}

/// Whether offers built at `built_at` are out of date for a player now at
/// `level`. Offers never built (before the zone-in builds them) aren't
/// rebuilt here.
fn offers_stale(built_at: Option<i16>, level: i16) -> bool {
    built_at.is_some_and(|built| built != level)
}

/// Grand Company quests by the company's standing. `com0x1`-`com0x6` and
/// the oath `com0x7` are the recruits' arc (their prerequisites chain from
/// the test quest); `com5*` and `gc*` are for sworn members. Anyone sworn
/// to another company is offered none of this one's, and the oath isn't
/// offered twice.
/// The class a guild quest belongs to (Thm200 -> thaumaturge), by script
/// prefix. Each guild offers its quests only to players on that class.
const CLASS_QUESTS: &[(&str, i16)] = &[
    ("pgl", 2),
    ("gla", 3),
    ("exc", 4),
    ("arc", 7),
    ("lnc", 8),
    ("thm", 22),
    ("cnj", 23),
    ("wdk", 29),
    ("bsm", 30),
    ("gld", 32),
    ("tan", 33),
    ("wvr", 34),
    ("alc", 35),
    ("cul", 36),
    ("min", 39),
    ("hrv", 40),
    ("fsh", 41),
];

fn class_gate(script_name: &str, class: i16) -> bool {
    match CLASS_QUESTS
        .iter()
        .find(|(prefix, _)| script_name.starts_with(prefix) && script_name.len() == 6)
    {
        Some((_, needed)) => *needed == class,
        None => true,
    }
}

/// Job quests (`war0j1`-`war0j6` ...): the job, its class and the second
/// class Job 1 asks for at level 15 (the client's own hint,
/// processEventStart_Hint: Marauder 30 and Gladiator 15 for the warrior).
const JOB_QUESTS: &[(&str, i16, u16, usize)] = &[
    ("war0j", 4, 17, 3),
    ("mnk0j", 2, 15, 8),
    ("whm0j", 23, 27, 3),
    ("blm0j", 22, 26, 2),
    ("pld0j", 3, 16, 23),
    ("brd0j", 7, 18, 23),
    ("drg0j", 8, 19, 2),
];

/// Job 1 is offered on the job's class, with the second class at 15 and
/// no job taken up; the later job quests only to the job itself.
fn job_gate(script_name: &str, class: i16, current_job: u16, skill_level: &[i16]) -> bool {
    let Some((prefix, base_class, job, second)) = JOB_QUESTS
        .iter()
        .find(|(prefix, ..)| script_name.starts_with(prefix) && script_name.len() == 6)
    else {
        return true;
    };
    if script_name == format!("{prefix}1") {
        current_job == 0
            && class == *base_class
            && skill_level.get(*second).copied().unwrap_or(0) >= 15
    } else {
        current_job == *job
    }
}

/// Grand Company promotion quests (`gc?701`, `gc?702`) wait behind every
/// other quest their officer gives. Below the rank they need, their talk only
/// plays a "come back later" hint, so offering them first (they have the
/// lower id) hid the company's story quests (`gc?103`, `gc?105`, `gc?107`)
/// from anyone not yet a Corporal. The hint still plays when nothing else
/// is open.
fn offer_rank(script_name: &str) -> u8 {
    let promotion = script_name.len() == 6
        && script_name.starts_with("gc")
        && script_name[3..].starts_with('7');
    u8::from(promotion)
}

/// The quest an NPC offers out of `ids` (its quests, in offer order): the
/// first one the player hasn't refused there. Once every one is refused the
/// refusals are forgotten and the list starts over from the first, so a
/// player who turns down a quest they don't want (the company's dungeon
/// quests before Gc?105) reaches the next one, and an NPC with a single
/// quest still offers it again.
fn pick_offer(ids: &[u32], refused: &mut std::collections::HashSet<u32>) -> u32 {
    refused.retain(|id| ids.contains(id));
    if let Some(id) = ids.iter().find(|id| !refused.contains(id)) {
        return *id;
    }
    refused.clear();
    ids[0]
}

fn company_gate(script_name: &str, chara: &crate::actor::CharaState) -> bool {
    use crate::actor::gc;
    let (nation, kind) = if let Some(rest) = script_name.strip_prefix("com") {
        (
            rest.chars().nth(1),
            rest.get(0..1).unwrap_or("").to_string() + rest.get(2..3).unwrap_or(""),
        )
    } else if let Some(rest) = script_name.strip_prefix("gc") {
        (rest.chars().next(), "gc".to_string())
    } else {
        return true;
    };
    let company = match nation {
        Some('l') => gc::GC_MAELSTROM,
        Some('g') => gc::GC_TWIN_ADDER,
        Some('u') => gc::GC_IMMORTAL_FLAMES,
        _ => return true,
    };
    let rank_in = |g: u8| match g {
        gc::GC_MAELSTROM => chara.gc_rank_limsa,
        gc::GC_TWIN_ADDER => chara.gc_rank_gridania,
        gc::GC_IMMORTAL_FLAMES => chara.gc_rank_uldah,
        _ => 0,
    };
    let sworn_to =
        if gc::is_valid_gc(chara.gc_current) && gc::is_sworn_rank(rank_in(chara.gc_current)) {
            chara.gc_current
        } else {
            gc::GC_NONE
        };
    if sworn_to != gc::GC_NONE && sworn_to != company {
        return false;
    }
    let sworn_here = sworn_to == company;
    match kind.as_str() {
        "07" => !sworn_here,
        "gc" => sworn_here,
        k if k.starts_with('5') => sworn_here,
        _ => true,
    }
}

/// The promotion gates Gc?701 (Corporal, 17) and Gc?702 (Chief Sergeant,
/// 27) are offered below their rank so the officer can say what it takes,
/// but they can't be taken there. True while the player is below the gate's
/// rank in its company.
fn rank_gate_hint_only(script_name: &str, chara: &crate::actor::CharaState) -> bool {
    use crate::actor::gc;
    let Some(rest) = script_name.strip_prefix("gc") else {
        return false;
    };
    let rank = match rest.chars().next() {
        Some('l') => chara.gc_rank_limsa,
        Some('g') => chara.gc_rank_gridania,
        Some('u') => chara.gc_rank_uldah,
        _ => return false,
    };
    let gate = match rest.get(1..) {
        Some("701") => 17,
        Some("702") => 27,
        _ => return false,
    };
    !gc::is_sworn_rank(rank) || rank < gate
}

/// An offer's NPC that lost its offer, with what the taken quests show
/// there (if any use it).
type RemovedOffer = (QuestEnpc, Option<QuestEnpc>);

impl PacketProcessor {
    /// Rebuild the player's offers and put the markers up (or take stale
    /// ones down).
    pub(super) async fn refresh_quest_offers(&self, handle: &ActorHandle) {
        let Some(engine) = self.lua.as_ref() else {
            return;
        };
        let metas: Vec<crate::gamedata::QuestMeta> = match engine.catalogs().quests.read() {
            Ok(m) => m.values().cloned().collect(),
            Err(_) => return,
        };
        let eligible: Vec<(u8, u32)> = {
            let c = handle.character.read().await;
            let level = c.chara.level.max(0) as u16;
            let journal = &c.quest_journal;
            metas
                .iter()
                .filter(|m| {
                    let name = m.class_name.to_lowercase();
                    let needs = prerequisites(m.id, m.prerequisite);
                    is_offerable(&name, !needs.is_empty())
                        && company_gate(&name, &c.chara)
                        && class_gate(&name, c.chara.class)
                        && job_gate(
                            &name,
                            c.chara.class,
                            c.chara.current_job,
                            &c.battle_save.skill_level,
                        )
                        && !journal.has(m.id)
                        && !journal.is_completed(m.id)
                        && level >= m.min_level
                        && (needs.is_empty() || needs.iter().any(|p| journal.is_completed(*p)))
                        && !one_of_taken(m.id, |q| journal.has(q), |q| journal.is_completed(q))
                        && crate::seasonal::quest_open(m.id)
                        && engine.resolver().quest(&name).exists()
                })
                .map(|m| (offer_rank(&m.class_name.to_lowercase()), m.id))
                .collect()
        };

        // One offer per NPC: when several quests share a giver, a story
        // quest goes first, then the lowest id (the earlier quest), every
        // time, with promotion quests after the rest of the story (see
        // `offer_rank`). A rank gate the player hasn't reached yet only
        // gives its hint, so it goes last and doesn't hide the officer's
        // other quests.
        let mut eligible: Vec<(bool, bool, u8, u32)> = {
            let c = handle.character.read().await;
            let names: HashMap<u32, String> = metas
                .iter()
                .map(|m| (m.id, m.class_name.to_lowercase()))
                .collect();
            eligible
                .into_iter()
                .map(|(rank, id)| {
                    let name = names.get(&id);
                    let hint_only = name.is_some_and(|name| rank_gate_hint_only(name, &c.chara));
                    let side = name.is_none_or(|name| !is_story_quest(name));
                    (hint_only, side, rank, id)
                })
                .collect()
        };
        eligible.sort_unstable();
        let eligible = eligible.into_iter().map(|(_, _, _, id)| id);
        let story_ids: std::collections::HashSet<u32> = metas
            .iter()
            .filter(|m| is_story_quest(&m.class_name))
            .map(|m| m.id)
            .collect();
        // Each NPC's quests in offer order, then one of them: the first the
        // player hasn't refused there (`pick_offer`).
        let mut lists: HashMap<u32, Vec<(u32, QuestEnpc)>> = HashMap::new();
        for quest_id in eligible {
            for enpc in self.quest_givers(handle, quest_id).await {
                lists
                    .entry(enpc.actor_class_id)
                    .or_default()
                    .push((quest_id, enpc));
            }
        }
        let offers: HashMap<u32, (u32, QuestEnpc)> = {
            let mut c = handle.character.write().await;
            let refused = &mut c.quest_offers_refused;
            refused.retain(|class, _| lists.contains_key(class));
            lists
                .into_iter()
                .map(|(class, list)| {
                    let ids: Vec<u32> = list.iter().map(|(id, _)| *id).collect();
                    let chosen = pick_offer(&ids, refused.entry(class).or_default());
                    if ids.len() > 1 {
                        tracing::debug!(
                            player = handle.actor_id,
                            npc_class = class,
                            quests = ?ids,
                            offered = chosen,
                            "quest offers at one NPC"
                        );
                    }
                    let pick = list
                        .into_iter()
                        .find(|(id, _)| *id == chosen)
                        .expect("pick_offer returns one of the ids");
                    (class, pick)
                })
                .collect()
        };

        // (NPC, what the taken quests show there) for offers that went away,
        // and the offers each with whether it shows over the taken quests
        // that use its NPC.
        let (removed, shown): (Vec<RemovedOffer>, Vec<(QuestEnpc, bool)>) = {
            let mut c = handle.character.write().await;
            c.quest_offers_story = offers
                .values()
                .map(|(id, _)| *id)
                .filter(|id| story_ids.contains(id))
                .collect();
            let removed = c
                .quest_offers
                .iter()
                .filter(|(class, _)| !offers.contains_key(class))
                .map(|(class, (_, enpc))| (*enpc, c.quest_journal.merged_enpc(*class)))
                .collect();
            c.quest_offers = offers.clone();
            c.quest_offers_level = Some(c.chara.level);
            c.quest_offers_stale = false;
            let shown = offers
                .iter()
                .map(|(class, (_, enpc))| (*enpc, c.offer_shows_at(*class)))
                .collect();
            (removed, shown)
        };
        // An NPC a taken quest uses keeps that quest's marker, unless a
        // story offer goes ahead of it there (`offer_beats_claims`).
        for (enpc, claim) in removed {
            match claim {
                None => self.broadcast_quest_enpc_clear(handle.actor_id, enpc).await,
                Some(claim) => {
                    self.broadcast_quest_enpc_update(handle.actor_id, claim)
                        .await
                }
            }
        }
        for (enpc, shows) in shown {
            if shows {
                self.broadcast_quest_enpc_update(handle.actor_id, enpc)
                    .await;
            }
        }
        tracing::debug!(
            player = handle.actor_id,
            offers = offers.len(),
            "quest offers refreshed"
        );
    }

    /// Rebuild the offers if the player's level moved since they were
    /// built, or the journal changed on a runtime drain. Both happen on
    /// paths that can't reach the processor (a kill's EXP in the battle
    /// runtime, `!giveexp`, a command script's drop), so the processor
    /// checks after the player's next position update or event packet.
    pub(super) async fn refresh_quest_offers_if_stale(&self, handle: &ActorHandle) {
        let stale = {
            let c = handle.character.read().await;
            offers_stale(c.quest_offers_level, c.chara.level)
                || (c.quest_offers_stale && c.quest_offers_level.is_some())
        };
        if stale {
            self.refresh_quest_offers(handle).await;
        }
    }

    /// After an event packet: a script drained on the runtime path (the
    /// journal's Abandon, a talk's accept) may have changed the journal.
    pub(super) async fn refresh_quest_offers_after_event(&self, session_id: u32) {
        if let Some(handle) = self.registry.by_session(session_id).await {
            self.refresh_quest_offers_if_stale(&handle).await;
        }
    }

    pub(super) async fn refresh_quest_offers_for(&self, player_id: u32) {
        if let Some(handle) = self.registry.get(player_id).await {
            self.refresh_quest_offers(&handle).await;
        }
    }

    /// The givers `onStateChange(SEQ_ACCEPT)` names for a quest (cached).
    async fn quest_givers(&self, handle: &ActorHandle, quest_id: u32) -> Vec<QuestEnpc> {
        if let Some(found) = givers().lock().ok().and_then(|g| g.get(&quest_id).cloned()) {
            return found;
        }
        let Some(engine) = self.lua.as_ref() else {
            return Vec::new();
        };
        let Some(script_name) = engine.catalogs().quest_script_name(quest_id) else {
            return Vec::new();
        };
        let script_path = engine.resolver().quest(&script_name);
        let snapshot = {
            let c = handle.character.read().await;
            super::build_player_snapshot_from_character(&c)
        };
        let quest_handle = offer_handle(snapshot.actor_id, quest_id);
        let engine_clone = engine.clone();
        let result = tokio::task::spawn_blocking(move || {
            engine_clone.call_quest_hook(
                &script_path,
                "onStateChange",
                snapshot,
                quest_handle,
                vec![crate::lua::QuestHookArg::Int(SEQ_ACCEPT as i64)],
            )
        })
        .await;
        let found: Vec<QuestEnpc> = match result {
            Ok(r) => r
                .commands
                .into_iter()
                .filter_map(|cmd| match cmd {
                    LuaCommand::QuestSetEnpc {
                        actor_class_id,
                        quest_flag_type,
                        is_talk_enabled,
                        is_push_enabled,
                        is_emote_enabled,
                        is_spawned,
                        ..
                    } if quest_flag_type != 0 => Some(QuestEnpc::new(
                        actor_class_id,
                        quest_flag_type,
                        is_spawned,
                        is_talk_enabled,
                        is_emote_enabled,
                        is_push_enabled,
                    )),
                    _ => None,
                })
                .collect(),
            Err(e) => {
                tracing::warn!(quest = quest_id, error = %e, "quest offer: SEQ_ACCEPT hook panicked");
                Vec::new()
            }
        };
        if let Ok(mut g) = givers().lock() {
            g.insert(quest_id, found.clone());
        }
        found
    }

    /// Called as an offer talk starts. If this NPC's last offer talk showed
    /// the quest that is still on offer here, the player turned it down
    /// (accepting takes it off the list): note the refusal and rebuild the
    /// offers, so this talk shows the NPC's next quest. Then remember what
    /// this talk shows.
    pub(super) async fn note_offer_talk(&self, handle: &ActorHandle, npc_class_id: u32) {
        let refused = {
            let mut c = handle.character.write().await;
            let current = c.quest_offers.get(&npc_class_id).map(|(id, _)| *id);
            match (
                current,
                c.quest_offer_last_shown.get(&npc_class_id).copied(),
            ) {
                (Some(now), Some(last)) if now == last && !c.quest_journal.has(now) => {
                    c.quest_offers_refused
                        .entry(npc_class_id)
                        .or_default()
                        .insert(now);
                    true
                }
                _ => false,
            }
        };
        if refused {
            self.refresh_quest_offers(handle).await;
        }
        let mut c = handle.character.write().await;
        match c.quest_offers.get(&npc_class_id).map(|(id, _)| *id) {
            Some(id) => {
                c.quest_offer_last_shown.insert(npc_class_id, id);
            }
            None => {
                c.quest_offer_last_shown.remove(&npc_class_id);
            }
        }
    }

    /// The quest offered by an NPC of this class, unless a taken quest has
    /// claimed the NPC (that quest's talk wins). A story offer still wins
    /// over taken side quests that aren't handing in there: with Ifrit
    /// Bleeds (Sum6a0) taken, every talk to Louisoix played its reminder and
    /// In for Garuda Wakening (Gc?104) could not be offered until it was
    /// done.
    pub(super) async fn offered_quest_at(
        &self,
        handle: &ActorHandle,
        npc_class_id: u32,
    ) -> Option<u32> {
        let c = handle.character.read().await;
        let offer = c
            .quest_offers
            .get(&npc_class_id)
            .map(|(quest_id, _)| *quest_id)?;
        c.offer_shows_at(npc_class_id).then_some(offer)
    }

    /// `!talkto <class> [name]` aimed at the typing player's own giver of a
    /// quest on offer. The command (`CommandProcessor::handle_talkto`) only
    /// fans `onTalk` out to the journal's quests, so an offer never ran and
    /// the quest could not be accepted through it. Here the talk starts as
    /// a click on the NPC would and goes through the same hook, offer
    /// included. `None` leaves every other `talkto` to the command.
    pub(super) async fn gm_talkto_offer(
        &self,
        handle: &ActorHandle,
        line: &str,
        level: u8,
    ) -> Option<Result<String, String>> {
        let mut words = line.split_whitespace();
        if !words.next()?.eq_ignore_ascii_case("talkto")
            || level < crate::command_permissions::get().required("talkto")
        {
            return None;
        }
        let class_id: u32 = words.next()?.parse().ok()?;
        let named = words.collect::<Vec<_>>().join(" ");
        let me = {
            let c = handle.character.read().await;
            c.base.display_name().to_string()
        };
        if !named.is_empty() && !named.eq_ignore_ascii_case(&me) {
            return None;
        }
        let quest_id = self.offered_quest_at(handle, class_id).await?;
        let (zone_id, requester_area) = match self.world.session(handle.session_id).await {
            Some(s) if s.current_zone_id != 0 => (
                s.current_zone_id,
                s.current_private_area_name
                    .clone()
                    .map(|n| (n, s.current_private_area_level)),
            ),
            _ => (handle.zone_id, None),
        };
        let near = crate::runtime::quest_apply::player_xz(handle).await;
        let npc = self
            .find_npc_by_class_id(
                zone_id,
                class_id,
                requester_area.as_ref(),
                Some(near),
                crate::runtime::quest_apply::quest_view(handle)
                    .await
                    .as_ref(),
            )
            .await?;
        let mut outbox = crate::event::outbox::EventOutbox::new();
        {
            let mut c = handle.character.write().await;
            c.event_session.start_event(
                handle.actor_id,
                npc.actor_id,
                "talkDefault".to_string(),
                1,
                Vec::new(),
                &mut outbox,
            );
        }
        for e in outbox.drain() {
            crate::event::dispatcher::dispatch_event_event(
                &e,
                &self.registry,
                &self.world,
                &self.db,
                self.lua.as_ref(),
            )
            .await;
        }
        self.fire_quest_hook_for_active_quests(handle, npc.actor_id, "onTalk", "talkDefault")
            .await;
        Some(Ok(format!(
            "talkto ran the offer of quest {quest_id} at NPC {:#X} (class {class_id})",
            npc.actor_id
        )))
    }
}

/// A quest handle for a quest that isn't in the journal: `SEQ_ACCEPT`, no
/// flags or counters.
pub(crate) fn offer_handle(player_id: u32, quest_id: u32) -> crate::lua::LuaQuestHandle {
    crate::lua::LuaQuestHandle {
        player_id,
        quest_id,
        has_quest: false,
        sequence: SEQ_ACCEPT,
        flags: 0,
        counters: [0; 4],
        npc_ls_from: 0,
        npc_ls_msg_step: 0,
        queue: crate::lua::command::CommandQueue::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn story_offer_beats_a_taken_side_quest_reminder() {
        // Gc?104 at Louisoix with Sum6a0 taken at SEQ_000 (talk) or SEQ_010 (no flag).
        assert!(offer_beats_claims(true, &[(false, 2)]));
        assert!(offer_beats_claims(true, &[(false, 0)]));
    }

    #[test]
    fn story_offer_beats_a_taken_story_quest_reminder() {
        // Gcg702 at Fulke with Gcg105 taken: Gcg105 leaves Fulke at
        // QFLAG_NONE (a follow line only), so the promotion quest goes
        // ahead of it (#725).
        assert!(offer_beats_claims(true, &[(true, 0)]));
        assert!(offer_beats_claims(true, &[(true, 0), (false, 2)]));
        assert!(!offer_beats_claims(true, &[(true, 0), (true, 2)]));
        assert!(!offer_beats_claims(false, &[(true, 0)]));
    }

    #[test]
    fn claims_keep_the_npc_otherwise() {
        // Sum6a0 at SEQ_020 hands in to Louisoix: the reward goes first.
        assert!(!offer_beats_claims(true, &[(false, QFLAG_REWARD)]));
        // A taken story quest keeps its NPC.
        assert!(!offer_beats_claims(true, &[(true, 2)]));
        assert!(!offer_beats_claims(true, &[(true, QFLAG_REWARD)]));
        // A side offer never beats a claim.
        assert!(!offer_beats_claims(false, &[(false, 0)]));
    }

    #[test]
    fn story_quests_are_offered_only_after_a_prerequisite() {
        assert!(!is_offerable("man0l1", false));
        assert!(is_offerable("man1u0", true));
        assert!(!is_offerable("dftsea", false));
        assert!(!is_offerable("dftsea", true));
        assert!(!is_offerable("trl0l1", false));
        assert!(is_offerable("etc1l1", false));
        assert!(is_offerable("wld0l1", false));
    }

    #[test]
    fn only_quests_offered_again_can_be_dropped() {
        // The opening story quests are never offered: refused, with the
        // client's main-scenario text.
        assert_eq!(refusal_text("Man0l1", 110002, 0), Some(25233));
        assert_eq!(refusal_text("Man0u0", 110009, 0), Some(25233));
        // Default-talk carriers and tutorials: the plain refusal.
        assert_eq!(refusal_text("DftSea", 110000, 0), Some(25229));
        assert_eq!(refusal_text("Trl0g1", 110000, 0), Some(25229));
        // The story from level 8 on, and other quests, are offered again.
        assert_eq!(refusal_text("Man1l0", 110003, 110002), None);
        assert_eq!(refusal_text("Fsh306", 110502, 0), None);
        // A story quest whose prerequisite is "any one of" (Fade to White).
        assert_eq!(refusal_text("Man200", 110013, 0), None);
    }

    #[test]
    fn promotion_quests_are_offered_after_story_quests() {
        for name in ["gcl701", "gcg702", "gcu701"] {
            assert_eq!(offer_rank(name), 1, "{name}");
        }
        for name in ["gcl103", "gcu107", "gcl301", "com0l7", "etc1l7", "gc"] {
            assert_eq!(offer_rank(name), 0, "{name}");
        }
        // Guincum: Gcl103 (111429) wins over Gcl701 (111428).
        let mut eligible = [
            (offer_rank("gcl701"), 111428),
            (offer_rank("gcl103"), 111429),
        ];
        eligible.sort_unstable();
        assert_eq!(eligible[0].1, 111429);
    }

    #[test]
    fn call_of_booty_follows_any_nations_pirate_quest() {
        // the column names only Gridania's Etc3g3; Limsa and Ul'dah finish their own
        assert_eq!(prerequisites(110810, 110737), vec![110728, 110737, 110746]);
    }

    #[test]
    fn hatching_tide_quests_are_one_per_adventurer() {
        let none = |_| false;
        assert!(!one_of_taken(110789, none, none));
        // the Ul'dah Gospel done: Gridania's isn't offered, nor Ul'dah's again
        assert!(one_of_taken(110794, none, |q| q == 110789));
        assert!(one_of_taken(110804, |q| q == 110794, none));
        // the Dilemmas follow any Gospel, and are one per adventurer too
        assert_eq!(prerequisites(110795, 0), vec![110789, 110794, 110804]);
        assert!(one_of_taken(110805, none, |q| q == 110790));
        assert!(!one_of_taken(110805, none, |q| q == 110789));
        assert_eq!(prerequisites(110859, 0), vec![110790, 110795, 110805]);
        assert_eq!(prerequisites(110860, 0), vec![110799]);
        // quests in no set are never kept back
        assert!(!one_of_taken(110801, |_| true, |_| true));
    }

    #[test]
    fn offers_rebuild_after_a_level_change() {
        assert!(!offers_stale(None, 8));
        assert!(!offers_stale(Some(8), 8));
        assert!(offers_stale(Some(7), 8));
    }

    #[test]
    fn guild_quests_need_their_class() {
        assert!(class_gate("thm200", 22));
        assert!(!class_gate("thm200", 23));
        assert!(!class_gate("exc306", 2));
        assert!(class_gate("hrv200", 40));
        assert!(class_gate("man200", 2));
        assert!(class_gate("etc1l1", 22));
    }

    #[test]
    fn fade_to_white_follows_any_nations_level_13_quest() {
        assert_eq!(prerequisites(110013, 0), vec![110004, 110008, 110012]);
        assert_eq!(prerequisites(110011, 110010), vec![110010]);
        assert!(prerequisites(110001, 0).is_empty());
    }

    #[test]
    fn ifrit_bleeds_follows_any_companys_it_kills_with_fire() {
        assert_eq!(prerequisites(110627, 0), vec![111416, 111616, 111816]);
    }

    #[test]
    fn taming_the_tempest_follows_any_companys_garuda_wakening() {
        assert_eq!(prerequisites(110867, 0), vec![111430, 111630, 111830]);
    }

    #[test]
    fn a_feast_of_fools_follows_any_companys_it_kills_with_fire() {
        assert_eq!(prerequisites(110816, 0), vec![111416, 111616, 111816]);
    }

    #[test]
    fn living_on_a_prayer_follows_any_companys_to_kill_a_raven() {
        assert_eq!(prerequisites(110869, 0), vec![111433, 111633, 111833]);
    }

    #[test]
    fn the_usual_suspect_follows_any_nations_first_hildibrand_quest() {
        assert_eq!(prerequisites(110849, 0), vec![110828, 110838, 110848]);
    }

    #[test]
    fn story_quests_go_before_side_quests_at_a_shared_giver() {
        assert!(is_story_quest("Gcu104"));
        assert!(is_story_quest("gcl701"));
        assert!(is_story_quest("Com0u7"));
        assert!(is_story_quest("Man0u0"));
        assert!(!is_story_quest("Sum6a0"));
        assert!(!is_story_quest("Etc1u9"));
        assert!(!is_story_quest("Pgl200"));
        assert!(is_story_quest("Etc304"));
        assert!(!is_story_quest("Etc303"));
        // The sort key: story first, then the lowest id.
        let mut keys = [
            (!is_story_quest("Sum6a0"), 110627),
            (!is_story_quest("Sum6m0"), 110816),
            (!is_story_quest("Gcu104"), 111830),
        ];
        keys.sort_unstable();
        assert_eq!(keys[0].1, 111830);
        assert_eq!(keys[1].1, 110627);
    }

    fn standing(gc: u8, limsa: u8, gridania: u8, uldah: u8) -> crate::actor::CharaState {
        crate::actor::CharaState {
            gc_current: gc,
            gc_rank_limsa: limsa,
            gc_rank_gridania: gridania,
            gc_rank_uldah: uldah,
            ..Default::default()
        }
    }

    #[test]
    fn company_quests_follow_the_players_standing() {
        // No company yet: the test quests and the recruit arc, not the
        // members' quests.
        let none = standing(0, 127, 127, 127);
        assert!(company_gate("com0l1", &none));
        assert!(company_gate("com0g2", &none));
        assert!(company_gate("com0u7", &none));
        assert!(company_gate("com0l5", &none));
        assert!(!company_gate("com5g0", &none));
        assert!(!company_gate("gcu101", &none));
        // A recruit (127) of one company may still try the others.
        let recruit = standing(1, 127, 127, 127);
        assert!(company_gate("com0g1", &recruit));
        assert!(company_gate("com0l7", &recruit));
        // Sworn to the Maelstrom as a Corporal (17).
        let sworn = standing(1, 17, 127, 127);
        assert!(company_gate("com5l0", &sworn));
        assert!(company_gate("gcl101", &sworn));
        assert!(!company_gate("com0l7", &sworn));
        assert!(!company_gate("com0g1", &sworn));
        assert!(!company_gate("gcu101", &sworn));
        // Other quests are untouched.
        assert!(company_gate("man300", &sworn));
    }

    #[test]
    fn promotion_gates_below_their_rank_only_give_a_hint() {
        // A Private Third Class of the Flames: Gcu701 can't be taken yet,
        // so it must not hide Gcu103 at Aubrey.
        let private = standing(3, 127, 127, 11);
        assert!(rank_gate_hint_only("gcu701", &private));
        assert!(rank_gate_hint_only("gcu702", &private));
        assert!(!rank_gate_hint_only("gcu103", &private));
        assert!(!rank_gate_hint_only("com0u7", &private));
        // A Corporal (17) may take the sergeant gate, not yet the commission.
        let corporal = standing(3, 127, 127, 17);
        assert!(!rank_gate_hint_only("gcu701", &corporal));
        assert!(rank_gate_hint_only("gcu702", &corporal));
        // Chief Sergeant (27) and up: both are takeable.
        let chief = standing(3, 127, 127, 27);
        assert!(!rank_gate_hint_only("gcu702", &chief));
        // Each nation reads its own company's rank.
        let storm = standing(1, 17, 127, 127);
        assert!(!rank_gate_hint_only("gcl701", &storm));
        assert!(rank_gate_hint_only("gcg701", &storm));
    }

    #[test]
    fn a_refused_offer_gives_way_to_the_next_quest_at_that_npc() {
        use std::collections::HashSet;
        // Guincum after Gcl104: Com5l0, Com5l1, then Gcl105 (lowest id first).
        let ids = [111410, 111411, 111431];
        let mut refused = HashSet::new();
        assert_eq!(pick_offer(&ids, &mut refused), 111410);
        refused.insert(111410);
        assert_eq!(pick_offer(&ids, &mut refused), 111411);
        refused.insert(111411);
        assert_eq!(pick_offer(&ids, &mut refused), 111431);
        // Every one refused: back to the first, refusals forgotten.
        refused.insert(111431);
        assert_eq!(pick_offer(&ids, &mut refused), 111410);
        assert!(refused.is_empty());
    }

    #[test]
    fn a_single_quest_npc_offers_again_after_a_refusal() {
        let mut refused = std::collections::HashSet::from([110001]);
        assert_eq!(pick_offer(&[110001], &mut refused), 110001);
        assert!(refused.is_empty());
    }

    #[test]
    fn refusals_of_quests_no_longer_on_offer_are_dropped() {
        // Com5l0 was taken after a refusal elsewhere: only Com5l1 and
        // Gcl105 remain, and the refusal of Com5l1 still counts.
        let mut refused = std::collections::HashSet::from([111410, 111411]);
        assert_eq!(pick_offer(&[111411, 111431], &mut refused), 111431);
        assert_eq!(refused, std::collections::HashSet::from([111411]));
    }

    #[test]
    fn with_nothing_refused_the_first_offer_is_unchanged() {
        let mut refused = std::collections::HashSet::new();
        assert_eq!(pick_offer(&[110540, 110600, 110700], &mut refused), 110540);
    }
}

#[cfg(test)]
mod job_gate_tests {
    use super::job_gate;

    #[test]
    fn job_one_needs_the_class_and_a_second_class_at_15() {
        let mut levels = vec![0i16; 64];
        levels[4] = 30;
        assert!(!job_gate("war0j1", 4, 0, &levels), "no gladiator 15");
        levels[3] = 15;
        assert!(job_gate("war0j1", 4, 0, &levels));
        assert!(!job_gate("war0j1", 3, 0, &levels), "on another class");
        assert!(!job_gate("war0j1", 4, 17, &levels), "already the warrior");
    }

    #[test]
    fn later_job_quests_need_the_job() {
        let levels = vec![50i16; 64];
        assert!(job_gate("war0j2", 4, 17, &levels));
        assert!(!job_gate("war0j2", 4, 0, &levels));
        assert!(!job_gate("mnk0j3", 2, 17, &levels));
        assert!(job_gate("gla306", 3, 0, &levels), "other quests pass");
    }
}
