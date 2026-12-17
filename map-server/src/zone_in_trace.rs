// XIVLegacy Server — FINAL FANTASY XIV v1.23b server (lobby/world/map)
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What the server sends a client between a zone change's 0x00E2 latch
//! and the client's RX 0x0007 zone-in-complete (#585).
//!
//! A client that is sent the wrong thing in that window sits on "Now
//! Loading" for good (#348: a quest NPC update for an actor the client
//! had not spawned yet). The map log shows the bundle going out but not
//! what else went out next to it, so a hang and a good entry look the
//! same. While a window is open, every subpacket sent to that session
//! that is NOT part of its zone-in bundle is logged with its opcode and
//! source actor, the bundle is counted, and a window that is still open
//! 30 s later gets one warning, so a hang can be found by grepping.
//!
//! With no window open, [`observe`] is a single atomic load.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// After this long without RX 0x0007 the window is reported as stuck.
pub const STUCK_AFTER: Duration = Duration::from_secs(30);

/// The 0x0001 ping reply: it flows every second through every load, so it
/// is counted, not logged.
const OPCODE_PONG: u16 = 0x0001;

/// How many non-bundle subpackets a window remembers for its stuck warning.
const KEEP_OTHERS: usize = 48;

/// How many runs of the player's own bundle opcodes a window remembers.
const KEEP_SELF_RUNS: usize = 64;

const SUBPACKET_HEADER: usize = 0x10;
const GAME_MESSAGE_HEADER: usize = 0x10;
const SUBPACKET_TYPE_GAME_MESSAGE: u16 = 0x03;

static OPEN: AtomicUsize = AtomicUsize::new(0);
static WINDOWS: Mutex<Option<HashMap<u32, Window>>> = Mutex::new(None);

tokio::task_local! {
    /// Set while `WorldManager::send_zone_in_bundle` runs for a session.
    static IN_BUNDLE: u32;
}

#[derive(Debug, Clone)]
struct Window {
    opened: Instant,
    zone: u32,
    old_zone: u32,
    recipe: &'static str,
    bundle_started_ms: Option<u128>,
    bundle_subpackets: u32,
    /// Bundle subpackets per opcode (#777: a hung bundle and a good one
    /// to the same spot differed only in their counts).
    bundle_opcodes: BTreeMap<u16, u32>,
    /// The opcodes of the bundle subpackets the player's own actor sends
    /// itself, in order, as runs of (opcode, count).
    bundle_self: Vec<(u16, u32)>,
    other_subpackets: u32,
    pongs: u32,
    reported_stuck: bool,
    /// The first [`KEEP_OTHERS`] non-bundle subpackets: (ms after the
    /// latch, opcode, source actor).
    others: Vec<(u64, u16, u32)>,
}

impl Window {
    fn bundle_opcodes_text(&self) -> String {
        self.bundle_opcodes
            .iter()
            .map(|(op, n)| format!("0x{op:04X}x{n}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn bundle_self_text(&self) -> String {
        self.bundle_self
            .iter()
            .map(|(op, n)| {
                if *n == 1 {
                    format!("0x{op:04X}")
                } else {
                    format!("0x{op:04X}x{n}")
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn count_bundle(&mut self, sp: &SubpacketInfo) {
        self.bundle_subpackets += 1;
        *self.bundle_opcodes.entry(sp.opcode).or_insert(0) += 1;
        if sp.source == sp.target {
            let room = self.bundle_self.len() < KEEP_SELF_RUNS;
            match self.bundle_self.last_mut() {
                Some((op, n)) if *op == sp.opcode => *n += 1,
                _ if room => self.bundle_self.push((sp.opcode, 1)),
                _ => {}
            }
        }
    }

    fn others_text(&self) -> String {
        self.others
            .iter()
            .map(|(ms, op, src)| format!("{ms}ms 0x{op:04X} from 0x{src:08X}"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn with_windows<R>(f: impl FnOnce(&mut HashMap<u32, Window>) -> R) -> R {
    let mut guard = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(HashMap::new))
}

/// Open the window for `session_id` right after its 0x00E2 latch went out.
/// A window still open from an earlier zone change is replaced.
pub fn open(session_id: u32, zone: u32, old_zone: u32, recipe: &'static str) {
    if session_id == 0 {
        return;
    }
    let replaced = with_windows(|w| {
        let old = w.insert(
            session_id,
            Window {
                opened: Instant::now(),
                zone,
                old_zone,
                recipe,
                bundle_started_ms: None,
                bundle_subpackets: 0,
                bundle_opcodes: BTreeMap::new(),
                bundle_self: Vec::new(),
                other_subpackets: 0,
                pongs: 0,
                reported_stuck: false,
                others: Vec::new(),
            },
        );
        OPEN.store(w.len(), Ordering::Release);
        old
    });
    if let Some(old) = replaced {
        tracing::debug!(
            session = session_id,
            zone = old.zone,
            "zone-in window replaced by a new zone change before RX 0x0007",
        );
    }
}

/// Close the window (RX 0x0007, or the session ended) and log its summary.
pub fn close(session_id: u32, reason: &'static str) {
    if OPEN.load(Ordering::Acquire) == 0 {
        return;
    }
    let closed = with_windows(|w| {
        let c = w.remove(&session_id);
        OPEN.store(w.len(), Ordering::Release);
        c
    });
    if let Some(w) = closed {
        if w.reported_stuck {
            tracing::info!(
                session = session_id,
                reason,
                zone = w.zone,
                open_ms = w.opened.elapsed().as_millis() as u64,
                "zone-in window that was reported stuck closed",
            );
        }
        tracing::debug!(
            session = session_id,
            reason,
            zone = w.zone,
            old_zone = w.old_zone,
            recipe = w.recipe,
            open_ms = w.opened.elapsed().as_millis() as u64,
            bundle_at_ms = w.bundle_started_ms.map(|m| m as u64),
            bundle_subpackets = w.bundle_subpackets,
            other_subpackets = w.other_subpackets,
            pongs = w.pongs,
            bundle_opcodes = %w.bundle_opcodes_text(),
            bundle_self = %w.bundle_self_text(),
            "zone-in window closed",
        );
    }
}

/// Run `fut` (the zone-in bundle for `session_id`) so the subpackets it
/// sends are counted as the bundle instead of being logged one by one.
pub async fn bundle<F: std::future::Future>(session_id: u32, fut: F) -> F::Output {
    if OPEN.load(Ordering::Acquire) != 0 {
        with_windows(|w| {
            if let Some(win) = w.get_mut(&session_id)
                && win.bundle_started_ms.is_none()
            {
                win.bundle_started_ms = Some(win.opened.elapsed().as_millis());
            }
        });
    }
    IN_BUNDLE.scope(session_id, fut).await
}

/// One outbound subpacket, as read from the wire bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SubpacketInfo {
    source: u32,
    target: u32,
    opcode: u16,
}

/// The subpackets in one `ClientHandle::send_bytes` buffer.
fn subpackets(bytes: &[u8]) -> Vec<SubpacketInfo> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + SUBPACKET_HEADER <= bytes.len() {
        let size = u16::from_le_bytes([bytes[off], bytes[off + 1]]) as usize;
        if size < SUBPACKET_HEADER || off + size > bytes.len() {
            break;
        }
        let kind = u16::from_le_bytes([bytes[off + 2], bytes[off + 3]]);
        let u32_at =
            |p: usize| u32::from_le_bytes([bytes[p], bytes[p + 1], bytes[p + 2], bytes[p + 3]]);
        let opcode = if kind == SUBPACKET_TYPE_GAME_MESSAGE
            && size >= SUBPACKET_HEADER + GAME_MESSAGE_HEADER
        {
            u16::from_le_bytes([bytes[off + 0x12], bytes[off + 0x13]])
        } else {
            0
        };
        out.push(SubpacketInfo {
            source: u32_at(off + 4),
            target: u32_at(off + 8),
            opcode,
        });
        off += size;
    }
    out
}

/// Called for every outbound buffer (`ClientHandle::send_bytes`).
pub fn observe(bytes: &[u8]) {
    if OPEN.load(Ordering::Acquire) == 0 {
        return;
    }
    let bundle_of = IN_BUNDLE.try_with(|s| *s).ok();
    for sp in subpackets(bytes) {
        let logged = with_windows(|w| {
            let win = w.get_mut(&sp.target)?;
            if bundle_of == Some(sp.target) {
                win.count_bundle(&sp);
                return None;
            }
            if sp.opcode == OPCODE_PONG {
                win.pongs += 1;
                return None;
            }
            win.other_subpackets += 1;
            if win.others.len() < KEEP_OTHERS {
                win.others.push((
                    win.opened.elapsed().as_millis() as u64,
                    sp.opcode,
                    sp.source,
                ));
            }
            Some((
                win.opened.elapsed().as_millis() as u64,
                win.bundle_started_ms.is_some(),
            ))
        });
        if let Some((ms, bundle_out)) = logged {
            tracing::debug!(
                session = sp.target,
                opcode = format!("0x{:04X}", sp.opcode),
                source = format!("0x{:08X}", sp.source),
                ms_after_latch = ms,
                bundle_out,
                "TX inside zone-in window (not the bundle)",
            );
        }
    }
}

/// Warn once for every window open longer than [`STUCK_AFTER`]. Returns
/// the sessions warned about.
pub fn report_stuck() -> Vec<u32> {
    if OPEN.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    let stuck: Vec<(u32, Window)> = with_windows(|w| {
        w.iter_mut()
            .filter(|(_, win)| !win.reported_stuck && win.opened.elapsed() >= STUCK_AFTER)
            .map(|(id, win)| {
                win.reported_stuck = true;
                (*id, win.clone())
            })
            .collect()
    });
    for (id, w) in &stuck {
        tracing::warn!(
            session = id,
            zone = w.zone,
            old_zone = w.old_zone,
            recipe = w.recipe,
            open_ms = w.opened.elapsed().as_millis() as u64,
            bundle_at_ms = w.bundle_started_ms.map(|m| m as u64),
            bundle_subpackets = w.bundle_subpackets,
            other_subpackets = w.other_subpackets,
            pongs = w.pongs,
            others = %w.others_text(),
            bundle_opcodes = %w.bundle_opcodes_text(),
            bundle_self = %w.bundle_self_text(),
            "no RX 0x0007 since the zone change latch: client may be stuck on Now Loading (#585)",
        );
    }
    stuck.into_iter().map(|(id, _)| id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::subpacket::SubPacket;

    fn game_message(opcode: u16, source: u32, target: u32) -> Vec<u8> {
        let mut sub = SubPacket::new(opcode, source, vec![0u8; 8]);
        sub.set_target_id(target);
        sub.to_bytes()
    }

    #[test]
    fn reads_opcode_source_and_target_of_each_subpacket() {
        let mut buf = game_message(0x00E2, 0x1, 77);
        buf.extend(game_message(0x00CF, 0x4670_0001, 77));
        assert_eq!(
            subpackets(&buf),
            vec![
                SubpacketInfo {
                    source: 0x1,
                    target: 77,
                    opcode: 0x00E2
                },
                SubpacketInfo {
                    source: 0x4670_0001,
                    target: 77,
                    opcode: 0x00CF
                },
            ]
        );
        // A truncated tail is ignored, not misread.
        let short = &buf[..buf.len() - 3];
        assert_eq!(subpackets(short).len(), 1);
    }

    /// The windows are process-wide, so the window tests share one test.
    #[tokio::test]
    async fn counts_the_bundle_logs_the_rest_and_reports_a_stuck_window() {
        const S: u32 = 9_585;
        const OTHER: u32 = 9_586;
        open(S, 157, 152, "deferred");

        // Not the bundle: counted as "other".
        observe(&game_message(0x00CF, 0x44E8_0003, S));
        // A pong: counted apart.
        observe(&game_message(OPCODE_PONG, 0x1, S));
        // Another session's traffic: not ours.
        observe(&game_message(0x00CF, 0x44E8_0003, OTHER));
        // The bundle.
        bundle(S, async {
            observe(&game_message(0x00E2, 0x1, S));
            observe(&game_message(0x00CA, 0x1, S));
            observe(&game_message(0x00CA, S, S));
            observe(&game_message(0x00CA, S, S));
            observe(&game_message(0x0137, S, S));
        })
        .await;

        let w = with_windows(|w| w.get(&S).cloned()).expect("window open");
        assert_eq!(w.bundle_subpackets, 5);
        assert_eq!(w.bundle_opcodes_text(), "0x00CAx3 0x00E2x1 0x0137x1");
        assert_eq!(w.bundle_self_text(), "0x00CAx2 0x0137");
        assert_eq!(w.other_subpackets, 1);
        assert_eq!(w.pongs, 1);
        assert_eq!(w.others.len(), 1);
        assert!(w.others_text().contains("0x00CF from 0x44E80003"));
        assert!(w.bundle_started_ms.is_some());

        // Not stuck yet; then pretend it opened long ago.
        assert!(!report_stuck().contains(&S));
        with_windows(|w| {
            if let Some(win) = w.get_mut(&S) {
                win.opened = Instant::now() - STUCK_AFTER - Duration::from_secs(1);
            }
        });
        assert!(report_stuck().contains(&S));
        assert!(!report_stuck().contains(&S), "reported once");

        close(S, "test");
        assert!(with_windows(|w| w.get(&S).is_none()));
    }
}
