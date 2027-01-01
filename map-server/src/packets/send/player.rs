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

//! Player-specific state packets. Most carry a tiny payload (one u32, a bool,
//! or a fixed-size name). The bigger ones (SetCutsceneBook,
//! SetPlayerItemStorage, SetCompletedAchievements) carry structured blobs.

use std::io::Cursor;

use byteorder::{LittleEndian, WriteBytesExt};
use common::luaparam::{self, LuaParam};
use common::subpacket::SubPacket;

use super::super::opcodes::*;
use super::{body, write_padded_ascii};

// --- Achievements -----------------------------------------------------------

/// 0x019E AchievementEarnedPacket.
pub fn build_achievement_earned(actor_id: u32, achievement_id: u32) -> SubPacket {
    let mut data = body(0x28);
    data[..4].copy_from_slice(&achievement_id.to_le_bytes());
    SubPacket::new(OP_ACHIEVEMENT_EARNED, actor_id, data)
}

/// 0x019C SetAchievementPoints.
pub fn build_set_achievement_points(actor_id: u32, num_points: u32) -> SubPacket {
    let mut data = body(0x28);
    data[..4].copy_from_slice(&num_points.to_le_bytes());
    SubPacket::new(OP_SET_ACHIEVEMENT_POINTS, actor_id, data)
}

/// 0x019F SendAchievementRate.
pub fn build_send_achievement_rate(
    actor_id: u32,
    achievement_id: u32,
    progress_count: u32,
    progress_flags: u32,
) -> SubPacket {
    let mut data = body(0x30);
    let mut c = Cursor::new(&mut data[..]);
    c.write_u32::<LittleEndian>(achievement_id).unwrap();
    c.write_u32::<LittleEndian>(progress_count).unwrap();
    c.write_u32::<LittleEndian>(progress_flags).unwrap();
    SubPacket::new(OP_SEND_ACHIEVEMENT_RATE, actor_id, data)
}

/// 0x019B SetLatestAchievements — 5 recent IDs.
pub fn build_set_latest_achievements(actor_id: u32, latest: &[u32; 5]) -> SubPacket {
    let mut data = body(0x40);
    let mut c = Cursor::new(&mut data[..]);
    for id in latest {
        c.write_u32::<LittleEndian>(*id).unwrap();
    }
    SubPacket::new(OP_SET_LATEST_ACHIEVEMENTS, actor_id, data)
}

/// 0x019A SetCompletedAchievements — packed bitfield of completed-offsets.
/// The C# container struct tracks a `bool[]` of length 0x240.
pub fn build_set_completed_achievements(actor_id: u32, bits: &[bool]) -> SubPacket {
    let mut data = body(0xA0);
    for (i, bit) in bits.iter().take(8 * (data.len())).enumerate() {
        if *bit {
            data[i / 8] |= 1 << (i % 8);
        }
    }
    SubPacket::new(OP_SET_COMPLETED_ACHIEVEMENTS, actor_id, data)
}

// --- Mounts / Chocobo -------------------------------------------------------

/// 0x0197 SetCurrentMountChocobo. Matches Meteor's commit `8687e431`
/// body layout exactly: u32 rentalExpireTime at 0, u8 rentalMinLeft at
/// 4, u8 chocoboAppearance at 5. The earlier `appearance, minLeft,
/// u16 0, expire` ordering in garlemald was out-of-order vs. Meteor and
/// the client would have rendered a garbled mount + timer.
pub fn build_set_current_mount_chocobo(
    actor_id: u32,
    chocobo_appearance: u8,
    rental_expire_time: u32,
    rental_min_left: u8,
) -> SubPacket {
    let mut data = body(0x28);
    let mut c = Cursor::new(&mut data[..]);
    c.write_u32::<LittleEndian>(rental_expire_time).unwrap();
    c.write_u8(rental_min_left).unwrap();
    c.write_u8(chocobo_appearance).unwrap();
    SubPacket::new(OP_SET_CURRENT_MOUNT_CHOCOBO, actor_id, data)
}

/// 0x01A0 SetCurrentMountGoobbue.
pub fn build_set_current_mount_goobbue(actor_id: u32, appearance_id: i32) -> SubPacket {
    let mut data = body(0x28);
    data[..4].copy_from_slice(&appearance_id.to_le_bytes());
    SubPacket::new(OP_SET_CURRENT_MOUNT_GOOBBUE, actor_id, data)
}

/// 0x0198 SetChocoboName — padded 0x20 ASCII.
pub fn build_set_chocobo_name(actor_id: u32, name: &str) -> SubPacket {
    let mut data = body(0x40);
    let mut c = Cursor::new(&mut data[..]);
    write_padded_ascii(&mut c, name, 0x20);
    SubPacket::new(OP_SET_CHOCOBO_NAME, actor_id, data)
}

/// 0x0199 SetHasChocobo.
pub fn build_set_has_chocobo(actor_id: u32, has_chocobo: bool) -> SubPacket {
    let mut data = body(0x28);
    data[0] = has_chocobo as u8;
    SubPacket::new(OP_SET_HAS_CHOCOBO, actor_id, data)
}

/// 0x01A1 SetHasGoobbue.
pub fn build_set_has_goobbue(actor_id: u32, has_goobbue: bool) -> SubPacket {
    let mut data = body(0x28);
    data[0] = has_goobbue as u8;
    SubPacket::new(OP_SET_HAS_GOOBBUE, actor_id, data)
}

// --- Grand Company / Titles / Misc ------------------------------------------

/// 0x0194 SetGrandCompany. 4 bytes: currentAllegiance, rank_limsa,
/// rank_gridania, rank_uldah — each a single byte, matching Meteor's
/// `Byte()` writes. The prior u16 variant would have stuffed the
/// rank_uldah byte into the low half of a misaligned u16 and left
/// garbage in every nibble past the first byte.
pub fn build_set_grand_company(
    actor_id: u32,
    current_allegiance: u8,
    rank_limsa: u8,
    rank_gridania: u8,
    rank_uldah: u8,
) -> SubPacket {
    // Only the current company's rank goes to the client; the others are
    // sent as 127 (no rank). The client's text macros print the rank of
    // every company whose value is 1-126 (the Gc?107 lines check all
    // three), so a player who switched companies and keeps a rank in the
    // old one would see two titles in a row (#841). The server still keeps
    // every company's rank; this only changes what the client is told.
    let shown = |company: u8, rank: u8| {
        if company == current_allegiance {
            rank
        } else {
            crate::actor::gc::RANK_RECRUIT
        }
    };
    let mut data = body(0x28);
    data[0] = current_allegiance;
    data[1] = shown(crate::actor::gc::GC_MAELSTROM, rank_limsa);
    data[2] = shown(crate::actor::gc::GC_TWIN_ADDER, rank_gridania);
    data[3] = shown(crate::actor::gc::GC_IMMORTAL_FLAMES, rank_uldah);
    SubPacket::new(OP_SET_GRAND_COMPANY, actor_id, data)
}

/// 0x019D SetPlayerTitle.
pub fn build_set_player_title(actor_id: u32, title_id: u32) -> SubPacket {
    let mut data = body(0x28);
    data[..4].copy_from_slice(&title_id.to_le_bytes());
    SubPacket::new(OP_SET_PLAYER_TITLE, actor_id, data)
}

/// 0x01A4 SetCurrentJob.
pub fn build_set_current_job(actor_id: u32, job_id: u32) -> SubPacket {
    let mut data = body(0x28);
    data[..4].copy_from_slice(&job_id.to_le_bytes());
    SubPacket::new(OP_SET_CURRENT_JOB, actor_id, data)
}

/// 0x01A7 SetPlayerDream.
pub fn build_set_player_dream(actor_id: u32, dream_id: u8, inn_id: u8) -> SubPacket {
    let mut data = body(0x28);
    data[0] = dream_id;
    data[1] = inn_id;
    SubPacket::new(OP_SET_PLAYER_DREAM, actor_id, data)
}

/// 0x0196 SetSpecialEventWork. C#
/// `Packets/Send/Player/SetSpecialEventWorkPacket.cs` writes two `UInt16`
/// values at offsets 0x00 and 0x02: `0` (unknown) and `18` (a comment in
/// the C# source notes this is the "Bomb Festival" event code, which
/// unlocks the Bombdance emote). Our earlier builder emitted an empty
/// body, which Project Meteor never does — omitting the 18 leaves the
/// client without a baseline special-event state and its player-init
/// code path waits for this packet before clearing the loading screen.
///
/// `work` is the value the client's scripts read back as
/// `worldMaster:_getSpecialEventWork(9)`: 18 lets the Bombdance emote
/// (156) through, 20 is the 1.23b Atomos event (the Teleport menu's free
/// [dev1485] camps). `crate::seasonal::special_event_work` picks it.
pub fn build_set_special_event_work(actor_id: u32, work: u16) -> SubPacket {
    let mut data = body(0x38);
    let mut c = Cursor::new(&mut data[..]);
    c.write_u16::<LittleEndian>(0).unwrap();
    c.write_u16::<LittleEndian>(work).unwrap();
    SubPacket::new(OP_SET_SPECIAL_EVENT_WORK, actor_id, data)
}

/// 0x01A5 SetPlayerItemStorage — empty marker used at login.
pub fn build_set_player_item_storage(actor_id: u32) -> SubPacket {
    SubPacket::new(OP_SET_PLAYER_ITEM_STORAGE, actor_id, body(0x50))
}

/// 0x01A3 SetCutsceneBook — "rewatch-cutscene" inventory the Path
/// Companion NPC uses at inns. Matches Meteor's wire layout exactly:
///
///   offset 0x01  Int16 magic `2`
///   offset 0x03  Byte  padding
///   offset 0x04  Int16 npcActorIdOffset
///   offset 0x06  Byte  npcSkin
///   offset 0x07  Byte  npcPersonality
///   offset 0x08  256 bytes of packed cutscene flags (2048 bits)
///   offset 0x109 null-terminated ASCII npcName
///
/// `cutscene_flags` is `Some(&bits)` with up to 2048 entries (MSB-first
/// per byte, matching `Utils.ConvertBoolArrayToBinaryStream`). Passing
/// `None` leaves the flag region zeroed — used when we just want to
/// refresh the NPC name.
pub fn build_set_cutscene_book(
    actor_id: u32,
    npc_name: &str,
    npc_actor_id_offset: i16,
    npc_skin: u8,
    npc_personality: u8,
    cutscene_flags: Option<&[bool]>,
) -> SubPacket {
    let mut data = body(0x150);
    // Header triple at 0x01.
    data[0x01] = 2;
    data[0x02] = 0;
    data[0x03] = 0;
    let offset_bytes = npc_actor_id_offset.to_le_bytes();
    data[0x04] = offset_bytes[0];
    data[0x05] = offset_bytes[1];
    data[0x06] = npc_skin;
    data[0x07] = npc_personality;
    // Packed flag bitstream at 0x08. 2048 bits / 8 = 256 bytes; clamp
    // if the caller passes fewer.
    if let Some(flags) = cutscene_flags {
        let mut bytes = [0u8; 256];
        for (i, flag) in flags.iter().enumerate().take(2048) {
            if *flag {
                // MSB-first within each byte (matches C# `ConvertBoolArrayToBinaryStream`).
                bytes[i >> 3] |= 0x80 >> (i & 7);
            }
        }
        data[0x08..0x08 + 256].copy_from_slice(&bytes);
    }
    // NPC name at 0x109, null-terminated.
    let bytes = npc_name.as_bytes();
    let max = (data.len().saturating_sub(0x109)).saturating_sub(1); // leave room for null
    let copy = bytes.len().min(max);
    data[0x109..0x109 + copy].copy_from_slice(&bytes[..copy]);
    // Terminator is already 0.
    SubPacket::new(OP_SET_CUTSCENE_BOOK, actor_id, data)
}

// --- Generic data ----------------------------------------------------------

/// 0x0133 GenericDataPacket — free-form lua-param payload.
pub fn build_generic_data(actor_id: u32, params: &[LuaParam]) -> SubPacket {
    let mut data = body(0xE0);
    {
        let mut c = Cursor::new(&mut data[..]);
        let _ = luaparam::write_lua_params(&mut c, params);
    }
    SubPacket::new(OP_GENERIC_DATA, actor_id, data)
}

#[cfg(test)]
mod grand_company_tests {
    use super::build_set_grand_company;

    /// #841: a rank kept in a company the player left must not reach the
    /// client, or the Gc?107 text macros print two rank titles.
    #[test]
    fn only_current_company_rank_is_sent() {
        let p = build_set_grand_company(1, 1, 11, 11, 127);
        assert_eq!(&p.data[..4], &[1, 11, 127, 127]);
        let p = build_set_grand_company(1, 2, 21, 13, 15);
        assert_eq!(&p.data[..4], &[2, 127, 13, 127]);
        let p = build_set_grand_company(1, 3, 11, 11, 31);
        assert_eq!(&p.data[..4], &[3, 127, 127, 31]);
    }
}

// --- Finished quests (journal History) --------------------------------------

/// The client's work-sync group for `playerWork.questScenarioComplete`
/// (a 2048-entry boolean array, one per quest id 110001-112048). The
/// journal's History categories ask for it through a 0x012F bitfield
/// request with this path and a window of indexes (#1024).
pub const QUEST_COMPLETE_TARGET: &str = "playerWork/questCompleteS";
/// The property the window's bits land in.
pub const QUEST_COMPLETE_PROPERTY: &str = "playerWork.questScenarioComplete";
/// On the wire the window is 0-based: index `w` is quest `110001 + w`, the
/// same as bit `w` of the completion bitstream. (The client's Lua array is
/// 1-based, `questScenarioComplete[q - 110000]`; the client converts.)
/// Seen in the client: Main Scenario asks for 0-58, Maelstrom 1400-1598,
/// side quests 599-970. The client lays a reply's slice down from the
/// start of the byte holding `from` (bit `from & !7`), not from `from`
/// itself, so replies are cut on whole bytes.
pub const QUEST_COMPLETE_FIRST_INDEX: u16 = 0;
pub const QUEST_COMPLETE_LAST_INDEX: u16 = 2047;
/// The widest window one reply carries (96 bytes of bits): the slice, its
/// 6-byte header and the 31-byte target tail have to fit the 136-byte
/// 0xA8 body. The client's widest History category (side quests,
/// 110600-110971) is 372 entries.
pub const QUEST_COMPLETE_MAX_SPAN: u16 = 767;

/// The window a reply answers: `from..=to` clamped to the client's
/// indexes, a reversed window swapped, widened to whole bytes (`from`
/// down to a multiple of 8, `to` up to the end of its byte) and no wider
/// than [`QUEST_COMPLETE_MAX_SPAN`]. The extra bits are real completion
/// data for the neighbouring quests.
pub fn quest_complete_window(from: u16, to: u16) -> (u16, u16) {
    let clamp = |v: u16| v.clamp(QUEST_COMPLETE_FIRST_INDEX, QUEST_COMPLETE_LAST_INDEX);
    let (a, b) = (clamp(from), clamp(to));
    let (from, to) = if a <= b { (a, b) } else { (b, a) };
    let from = from & !7;
    let to = (to | 7).min(QUEST_COMPLETE_LAST_INDEX);
    (from, to.min(from + QUEST_COMPLETE_MAX_SPAN))
}

/// The slice for the window `from..=to` (from [`quest_complete_window`]):
/// index `from + j` at bit `j % 8` of byte `j / 8`, set when
/// `done(from + j)` says that quest is finished. The length follows
/// `Bitstream.GetSlice`, the shape the client already accepts for the
/// aetheryte reply: `(to - from) / 8`, plus one for a partial byte, plus a
/// trailing 0x03 byte. On a whole-byte window that is every byte; on any
/// other window an index past the last data byte is left out.
pub fn quest_complete_slice(from: u16, to: u16, done: impl Fn(usize) -> bool) -> Vec<u8> {
    let span = (to - from) as usize;
    let mut slice = vec![0u8; span / 8 + usize::from(!span.is_multiple_of(8)) + 1];
    let data_bytes = slice.len() - 1;
    for j in 0..=span {
        if j / 8 >= data_bytes {
            break;
        }
        if done(from as usize + j) {
            slice[j / 8] |= 1 << (j % 8);
        }
    }
    slice[data_bytes] = 0x03;
    slice
}

/// 0x0137 SetActorProperty in bitfield mode: the finished-quest bits for
/// the window `from..=to` of `playerWork/questCompleteS`. The window is
/// clamped first; the reply names the window it answers, and the client's
/// `processUpdateQuestComplete` redraws the History list for it.
/// `done(bit)` reads the completion bitstream (bit 0 = 110001).
pub fn build_quest_complete_bits(
    actor_id: u32,
    from: u16,
    to: u16,
    done: impl Fn(usize) -> bool,
) -> (SubPacket, u16, u16) {
    let (from, to) = quest_complete_window(from, to);
    let slice = quest_complete_slice(from, to, done);
    let mut data = body(0xA8);
    let id = common::utils::murmur_hash2(QUEST_COMPLETE_PROPERTY, 0);
    data[1] = slice.len() as u8;
    data[2..6].copy_from_slice(&id.to_le_bytes());
    let mut cur = 6usize;
    data[cur..cur + slice.len()].copy_from_slice(&slice);
    cur += slice.len();
    data[cur] = 0x82u8 + 5 + QUEST_COMPLETE_TARGET.len() as u8;
    data[cur + 1] = 0x09;
    data[cur + 2..cur + 4].copy_from_slice(&from.to_le_bytes());
    data[cur + 4..cur + 6].copy_from_slice(&to.to_le_bytes());
    cur += 6;
    data[cur..cur + QUEST_COMPLETE_TARGET.len()].copy_from_slice(QUEST_COMPLETE_TARGET.as_bytes());
    cur += QUEST_COMPLETE_TARGET.len();
    data[0] = (cur - 1) as u8;
    (
        SubPacket::new(OP_SET_ACTOR_PROPERTY, actor_id, data),
        from,
        to,
    )
}

/// The window to push when quest `quest_id` is finished during the
/// session: the byte that holds its index. `None` outside 110001-112048.
pub fn quest_complete_push_window(quest_id: u32) -> Option<(u16, u16)> {
    let idx = quest_id.checked_sub(110_001)?;
    if idx > QUEST_COMPLETE_LAST_INDEX as u32 {
        return None;
    }
    Some(quest_complete_window(idx as u16, idx as u16))
}

#[cfg(test)]
mod quest_complete_tests {
    use super::*;

    fn tail(p: &SubPacket) -> (u8, Vec<u8>, u16, u16, String) {
        let d = &p.data;
        let len = d[1] as usize;
        let slice = d[6..6 + len].to_vec();
        let t = 6 + len;
        assert_eq!(d[t], 0x82 + 5 + QUEST_COMPLETE_TARGET.len() as u8);
        assert_eq!(d[t + 1], 0x09);
        let from = u16::from_le_bytes([d[t + 2], d[t + 3]]);
        let to = u16::from_le_bytes([d[t + 4], d[t + 5]]);
        let path =
            String::from_utf8(d[t + 6..t + 6 + QUEST_COMPLETE_TARGET.len()].to_vec()).unwrap();
        assert_eq!(d[0] as usize, t + 6 + QUEST_COMPLETE_TARGET.len() - 1);
        (d[1], slice, from, to, path)
    }

    /// The indexes a client sets from a reply: slice bit j at `from + j`.
    fn set_indexes(p: &SubPacket) -> Vec<usize> {
        let (_, slice, from, _, _) = tail(p);
        let (_, data) = slice.split_last().unwrap();
        (0..data.len() * 8)
            .filter(|j| data[j / 8] >> (j % 8) & 1 == 1)
            .map(|j| from as usize + j)
            .collect()
    }

    #[test]
    fn main_scenario_window_carries_the_finished_quests() {
        // The client asks for 0-58 (110001-110059); 110001, 110013 and
        // 110059 are finished.
        let done = |b: usize| matches!(b, 0 | 12 | 58);
        let (p, from, to) = build_quest_complete_bits(7, 0, 58, done);
        assert_eq!((from, to), (0, 63));
        let (len, slice, f, t, path) = tail(&p);
        assert_eq!((f, t), (0, 63));
        assert_eq!(path, QUEST_COMPLETE_TARGET);
        // 8 data bytes + the 0x03 byte
        assert_eq!(len, 9);
        assert_eq!(slice[0], 0b0000_0001);
        assert_eq!(slice[1], 0b0001_0000); // 110013 = j 12
        assert_eq!(slice[7], 0b0000_0100); // 110059 = j 58
        assert_eq!(slice[8], 0x03);
        assert_eq!(
            &p.data[2..6],
            &common::utils::murmur_hash2(QUEST_COMPLETE_PROPERTY, 0).to_le_bytes()
        );
        assert_eq!(set_indexes(&p), vec![0, 12, 58]);
    }

    #[test]
    fn an_unaligned_window_starts_at_its_byte() {
        // Side quests 110600-110971 are asked for as 599-970; the client
        // lays the slice down from bit 592. 110633 finished, 110627 not.
        let done = |b: usize| matches!(b, 632 | 969);
        let (p, from, to) = build_quest_complete_bits(7, 599, 970, done);
        assert_eq!((from, to), (592, 975));
        assert_eq!(set_indexes(&p), vec![632, 969]);
    }

    #[test]
    fn maelstrom_window_is_offset() {
        let done = |b: usize| b == 1400 || b == 1409; // 111401, 111410
        let (p, _, _) = build_quest_complete_bits(7, 1400, 1598, done);
        let (_, _, f, t, _) = tail(&p);
        assert_eq!((f, t), (1400, 1599));
        assert_eq!(set_indexes(&p), vec![1400, 1409]);
    }

    #[test]
    fn nothing_finished_sends_no_bits() {
        let (p, _, _) = build_quest_complete_bits(7, 599, 970, |_| false);
        let (_, slice, _, _, _) = tail(&p);
        let (last, data) = slice.split_last().unwrap();
        assert_eq!(*last, 0x03);
        assert!(data.iter().all(|b| *b == 0));
        assert!(set_indexes(&p).is_empty());
    }

    #[test]
    fn the_last_window_reaches_bit_2047() {
        let done = |b: usize| b == 2047;
        let (p, from, to) = build_quest_complete_bits(7, 2041, 2047, done);
        assert_eq!((from, to), (2040, 2047));
        let (_, slice, _, _, _) = tail(&p);
        assert_eq!(slice, vec![0b1000_0000, 0x03]);
    }

    #[test]
    fn every_window_carries_every_finished_bit_it_names() {
        let done = |b: usize| b.is_multiple_of(3);
        for (f, t) in [
            (0, 0),
            (0, 8),
            (7, 16),
            (599, 970),
            (1400, 1598),
            (2040, 2047),
            (1000, 2047),
        ] {
            let (p, from, to) = build_quest_complete_bits(7, f, t, done);
            let want: Vec<usize> = (from as usize..=to as usize).filter(|b| done(*b)).collect();
            assert_eq!(set_indexes(&p), want, "window {f}-{t}");
        }
    }

    #[test]
    fn bad_windows_are_clamped_not_panicking() {
        assert_eq!(quest_complete_window(0, 0), (0, 7));
        assert_eq!(quest_complete_window(58, 0), (0, 63));
        assert_eq!(quest_complete_window(3000, 5000), (2040, 2047));
        assert_eq!(
            quest_complete_window(0, u16::MAX),
            (0, QUEST_COMPLETE_MAX_SPAN)
        );
        for (f, t) in [
            (0, 0),
            (2047, 2047),
            (u16::MAX, 0),
            (1, u16::MAX),
            (5, 5),
            (u16::MAX, u16::MAX),
        ] {
            let (p, from, to) = build_quest_complete_bits(7, f, t, |_| true);
            let (_, _, pf, pt, _) = tail(&p);
            assert_eq!((pf, pt), (from, to));
            assert!(from <= to && to <= QUEST_COMPLETE_LAST_INDEX);
        }
    }

    #[test]
    fn push_window_for_a_finished_quest() {
        assert_eq!(quest_complete_push_window(110_001), Some((0, 7)));
        assert_eq!(quest_complete_push_window(110_013), Some((8, 15)));
        assert_eq!(quest_complete_push_window(112_048), Some((2040, 2047)));
        assert_eq!(quest_complete_push_window(110_000), None);
        assert_eq!(quest_complete_push_window(112_049), None);
        // 110013 finished during the session: its bit goes out with the
        // real bits of its byte (110009 finished earlier, 110010 not).
        let (from, to) = quest_complete_push_window(110_013).unwrap();
        let (p, _, _) = build_quest_complete_bits(7, from, to, |b| b == 12 || b == 8);
        assert_eq!(set_indexes(&p), vec![8, 12]);
    }
}
