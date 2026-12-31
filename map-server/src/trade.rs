//! Player-to-player trading (#914): who is trading with whom, what each
//! side offers, and when both have accepted.
//!
//! Only in memory. Nothing leaves a bag until both sides accept the same
//! offers; the swap itself is one DB transaction
//! (`Database::complete_trade`). A crash, relog or zone change ends the
//! trade with both bags as they were.
//!
//! Accepting: every change by either side bumps `revision` and clears both
//! accepts. A player's OK counts only when it answers a window poll sent at
//! the current revision, and the poll before it was too, so an offer that
//! changed in the last moment before an OK never swaps unseen.

use std::collections::HashMap;

/// Trade slots per player (the client's trade tray).
pub const TRADE_SLOTS: usize = 4;

/// Gil's catalog id; gil is offered like an item.
pub const GIL_ITEM_ID: u32 = 1_000_001;

/// One offered stack: a reference into the owner's bag, never a copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub server_item_id: u64,
    pub item_id: u32,
    pub quality: u8,
    pub quantity: i32,
    /// The owner's package (0 = bag, 99 = currency for gil).
    pub item_package: u16,
    pub slot: u16,
}

#[derive(Debug, Clone, Default)]
struct Side {
    offers: [Option<Offer>; TRADE_SLOTS],
    /// Revision this side's OK was given at.
    accepted_at: Option<u64>,
    /// Revisions of the last two window polls sent to this side, newest
    /// first.
    polls: [Option<u64>; 2],
}

#[derive(Debug, Clone)]
pub struct Trade {
    pub id: u64,
    pub inviter: u32,
    pub invitee: u32,
    /// The window is open (the invitee accepted).
    pub open: bool,
    pub revision: u64,
    /// Both accepted and the swap is running: no change is taken until it
    /// ends ([`TradeManager::swap_refused`] or `end`).
    pub swapping: bool,
    sides: [Side; 2],
}

/// What a player's window sees on a resume.
#[derive(Debug, Clone, PartialEq)]
pub struct TradeView {
    pub trade_id: u64,
    pub partner: u32,
    pub revision: u64,
    pub open: bool,
    pub i_accepted: bool,
    pub partner_accepted: bool,
    pub mine: [Option<Offer>; TRADE_SLOTS],
    pub theirs: [Option<Offer>; TRADE_SLOTS],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InviteRefusal {
    /// 25043
    Yourself,
    /// 25045: the inviter is already in a trade.
    InviterBusy,
    /// 25044: the invitee is already in a trade.
    InviteeBusy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfferRefusal {
    NoTrade,
    BadSlot,
    /// The same bag row is already offered in another slot.
    AlreadyOffered,
    BadQuantity,
}

/// What an OK did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptOutcome {
    /// Counted; the partner hasn't accepted (yet).
    Waiting,
    /// Both have accepted the current revision: swap now.
    Both,
    /// Not counted: the offers changed since the polls it answers.
    Stale,
    NoTrade,
}

#[derive(Debug, Default)]
pub struct TradeManager {
    next_id: u64,
    trades: HashMap<u64, Trade>,
    by_player: HashMap<u32, u64>,
}

impl Trade {
    fn side_index(&self, player: u32) -> Option<usize> {
        if player == self.inviter {
            Some(0)
        } else if player == self.invitee {
            Some(1)
        } else {
            None
        }
    }

    pub fn partner_of(&self, player: u32) -> Option<u32> {
        match self.side_index(player)? {
            0 => Some(self.invitee),
            _ => Some(self.inviter),
        }
    }

    pub fn offers_of(&self, player: u32) -> Vec<Offer> {
        self.side_index(player)
            .map(|i| self.sides[i].offers.iter().flatten().cloned().collect())
            .unwrap_or_default()
    }

    /// `player`'s four trade slots.
    pub fn slots_of(&self, player: u32) -> [Option<Offer>; TRADE_SLOTS] {
        self.side_index(player)
            .map(|i| self.sides[i].offers.clone())
            .unwrap_or_default()
    }

    fn changed(&mut self) {
        self.revision += 1;
        for s in &mut self.sides {
            s.accepted_at = None;
        }
    }
}

impl TradeManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn trade_of(&self, player: u32) -> Option<&Trade> {
        self.by_player
            .get(&player)
            .and_then(|id| self.trades.get(id))
    }

    pub fn is_trading(&self, player: u32) -> bool {
        self.by_player.contains_key(&player)
    }

    /// Start a trade (the invite is out; the window opens on `accept`).
    pub fn invite(&mut self, inviter: u32, invitee: u32) -> Result<u64, InviteRefusal> {
        if inviter == invitee {
            return Err(InviteRefusal::Yourself);
        }
        if self.is_trading(inviter) {
            return Err(InviteRefusal::InviterBusy);
        }
        if self.is_trading(invitee) {
            return Err(InviteRefusal::InviteeBusy);
        }
        self.next_id += 1;
        let id = self.next_id;
        self.trades.insert(
            id,
            Trade {
                id,
                inviter,
                invitee,
                open: false,
                revision: 0,
                swapping: false,
                sides: Default::default(),
            },
        );
        self.by_player.insert(inviter, id);
        self.by_player.insert(invitee, id);
        Ok(id)
    }

    /// The invitee said yes: the window opens for both. Returns the trade.
    pub fn accept_invite(&mut self, invitee: u32) -> Option<&Trade> {
        let id = *self.by_player.get(&invitee)?;
        let t = self.trades.get_mut(&id)?;
        if t.invitee != invitee || t.open {
            return None;
        }
        t.open = true;
        Some(t)
    }

    /// End `player`'s trade (refuse, cancel, zone out, logout, swap done).
    /// Returns the ended trade.
    pub fn end(&mut self, player: u32) -> Option<Trade> {
        let id = *self.by_player.get(&player)?;
        self.end_id(id)
    }

    /// End trade `id`, if it still exists. The swap works by id: if its
    /// trade was dropped meanwhile (a logout) and a player started a new
    /// one, the old swap's end must not touch the new trade.
    pub fn end_id(&mut self, id: u64) -> Option<Trade> {
        let t = self.trades.remove(&id)?;
        for p in [t.inviter, t.invitee] {
            if self.by_player.get(&p) == Some(&id) {
                self.by_player.remove(&p);
            }
        }
        Some(t)
    }

    /// A player's own cancel (or the one their client sends on a zone
    /// change): nothing while the swap runs, which ends the trade itself.
    pub fn cancel(&mut self, player: u32) -> Option<Trade> {
        if self.is_swapping(player) {
            return None;
        }
        self.end(player)
    }

    /// Whether `player`'s trade is in its swap.
    pub fn is_swapping(&self, player: u32) -> bool {
        self.trade_of(player).is_some_and(|t| t.swapping)
    }

    pub fn view(&self, player: u32) -> Option<TradeView> {
        let t = self.trade_of(player)?;
        let me = t.side_index(player)?;
        let them = 1 - me;
        Some(TradeView {
            trade_id: t.id,
            partner: t.partner_of(player)?,
            revision: t.revision,
            open: t.open,
            i_accepted: t.sides[me].accepted_at == Some(t.revision),
            partner_accepted: t.sides[them].accepted_at == Some(t.revision),
            mine: t.sides[me].offers.clone(),
            theirs: t.sides[them].offers.clone(),
        })
    }

    fn open_trade_mut(&mut self, player: u32) -> Option<(&mut Trade, usize)> {
        let id = *self.by_player.get(&player)?;
        let t = self.trades.get_mut(&id)?;
        if !t.open {
            return None;
        }
        if t.swapping {
            return None;
        }
        let i = t.side_index(player)?;
        Some((t, i))
    }

    /// Put `offer` in trade slot `slot` (0-based), replacing what was there.
    /// Returns the new revision and the offer it replaced.
    pub fn set_offer(
        &mut self,
        player: u32,
        slot: usize,
        offer: Offer,
    ) -> Result<(u64, Option<Offer>), OfferRefusal> {
        let (t, i) = self.open_trade_mut(player).ok_or(OfferRefusal::NoTrade)?;
        if slot >= TRADE_SLOTS {
            return Err(OfferRefusal::BadSlot);
        }
        if offer.quantity <= 0 {
            return Err(OfferRefusal::BadQuantity);
        }
        let dup = t.sides[i].offers.iter().enumerate().any(|(n, o)| {
            n != slot
                && o.as_ref()
                    .is_some_and(|o| o.server_item_id == offer.server_item_id)
        });
        if dup {
            return Err(OfferRefusal::AlreadyOffered);
        }
        let old = t.sides[i].offers[slot].replace(offer);
        t.changed();
        Ok((t.revision, old))
    }

    /// Clear trade slot `slot`, or all slots with `None`. Returns the new
    /// revision and the offers taken out.
    pub fn clear_offer(
        &mut self,
        player: u32,
        slot: Option<usize>,
    ) -> Result<(u64, Vec<Offer>), OfferRefusal> {
        let (t, i) = self.open_trade_mut(player).ok_or(OfferRefusal::NoTrade)?;
        let removed: Vec<Offer> = match slot {
            Some(s) if s >= TRADE_SLOTS => return Err(OfferRefusal::BadSlot),
            Some(s) => t.sides[i].offers[s].take().into_iter().collect(),
            None => std::mem::take(&mut t.sides[i].offers)
                .into_iter()
                .flatten()
                .collect(),
        };
        t.changed();
        Ok((t.revision, removed))
    }

    /// A window poll went out to `player` at `revision`.
    pub fn poll_sent(&mut self, player: u32, revision: u64) {
        if let Some((t, i)) = self.open_trade_mut(player) {
            let p = &mut t.sides[i].polls;
            p[1] = p[0];
            p[0] = Some(revision);
        }
    }

    /// `player` pressed OK. It counts only if the last two polls sent to
    /// them were at the current revision.
    pub fn accept(&mut self, player: u32) -> AcceptOutcome {
        let Some((t, i)) = self.open_trade_mut(player) else {
            return AcceptOutcome::NoTrade;
        };
        let rev = t.revision;
        if t.sides[i].polls != [Some(rev), Some(rev)] {
            return AcceptOutcome::Stale;
        }
        t.sides[i].accepted_at = Some(rev);
        if t.sides[1 - i].accepted_at == Some(rev) {
            t.swapping = true;
            AcceptOutcome::Both
        } else {
            AcceptOutcome::Waiting
        }
    }

    /// `player` took back their OK (re-edit). Not a change to the offers.
    pub fn unaccept(&mut self, player: u32) {
        if let Some((t, i)) = self.open_trade_mut(player) {
            t.sides[i].accepted_at = None;
        }
    }

    /// The swap was refused or failed with nothing changed: the trade goes
    /// on with both accepts cleared (a new revision) and the offers kept.
    pub fn swap_refused(&mut self, id: u64) {
        if let Some(t) = self.trades.get_mut(&id) {
            t.swapping = false;
            t.changed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: u32 = 1;
    const B: u32 = 2;

    /// Open a trade between A and B with both accepted (swapping).
    fn swapping_trade(m: &mut TradeManager) -> u64 {
        let id = m.invite(A, B).unwrap();
        m.accept_invite(B).unwrap();
        for p in [A, B] {
            m.poll_sent(p, 0);
            m.poll_sent(p, 0);
        }
        assert_eq!(m.accept(A), AcceptOutcome::Waiting);
        assert_eq!(m.accept(B), AcceptOutcome::Both);
        id
    }

    #[test]
    fn a_cancel_during_the_swap_does_nothing() {
        let mut m = TradeManager::new();
        let id = swapping_trade(&mut m);
        assert!(m.is_swapping(A));
        assert!(m.cancel(A).is_none());
        assert!(m.cancel(B).is_none());
        assert_eq!(m.trade_of(A).map(|t| t.id), Some(id));
        // The swap ends it.
        assert!(m.end_id(id).is_some());
        assert!(!m.is_trading(A) && !m.is_trading(B));
    }

    #[test]
    fn an_old_swap_never_ends_or_reopens_a_newer_trade() {
        let mut m = TradeManager::new();
        let old = swapping_trade(&mut m);
        // B logs out mid-swap: the trade is dropped.
        assert!(m.end(B).is_some());
        // A starts a new trade with C.
        const C: u32 = 3;
        let new = m.invite(A, C).unwrap();
        assert_ne!(old, new);
        // The old swap finishes: by id, it touches nothing.
        m.swap_refused(old);
        assert!(m.end_id(old).is_none());
        let t = m.trade_of(A).expect("A's new trade is still there");
        assert_eq!((t.id, t.invitee, t.swapping), (new, C, false));
        assert!(m.is_trading(C));
    }

    fn offer(id: u64, qty: i32) -> Offer {
        Offer {
            server_item_id: id,
            item_id: 4_040_007,
            quality: 1,
            quantity: qty,
            item_package: 0,
            slot: id as u16,
        }
    }

    fn open() -> TradeManager {
        let mut m = TradeManager::new();
        m.invite(A, B).unwrap();
        m.accept_invite(B).unwrap();
        m
    }

    fn poll_twice(m: &mut TradeManager, p: u32) {
        let rev = m.view(p).unwrap().revision;
        m.poll_sent(p, rev);
        m.poll_sent(p, rev);
    }

    #[test]
    fn invite_refusals() {
        let mut m = TradeManager::new();
        assert_eq!(m.invite(A, A), Err(InviteRefusal::Yourself));
        m.invite(A, B).unwrap();
        assert_eq!(m.invite(A, 3), Err(InviteRefusal::InviterBusy));
        assert_eq!(m.invite(3, B), Err(InviteRefusal::InviteeBusy));
        // Only the invitee opens it; offers wait for the window.
        assert!(m.accept_invite(A).is_none());
        assert_eq!(m.set_offer(A, 0, offer(10, 1)), Err(OfferRefusal::NoTrade));
        assert!(m.accept_invite(B).is_some());
        assert!(m.set_offer(A, 0, offer(10, 1)).is_ok());
    }

    #[test]
    fn both_accepts_at_the_current_revision_swap() {
        let mut m = open();
        m.set_offer(A, 0, offer(10, 1)).unwrap();
        poll_twice(&mut m, A);
        poll_twice(&mut m, B);
        assert_eq!(m.accept(A), AcceptOutcome::Waiting);
        assert!(m.view(B).unwrap().partner_accepted);
        assert_eq!(m.accept(B), AcceptOutcome::Both);
    }

    #[test]
    fn a_change_after_an_accept_clears_both() {
        let mut m = open();
        m.set_offer(A, 0, offer(10, 1)).unwrap();
        poll_twice(&mut m, A);
        poll_twice(&mut m, B);
        assert_eq!(m.accept(A), AcceptOutcome::Waiting);
        m.set_offer(A, 0, offer(10, 2)).unwrap();
        let v = m.view(B).unwrap();
        assert!(!v.partner_accepted && !v.i_accepted);
        // B's polls were at the old revision: B's OK doesn't count.
        assert_eq!(m.accept(B), AcceptOutcome::Stale);
    }

    /// The change lands between the poll that returns B's OK and the one
    /// before it: B saw the new offer only once, so the OK is ignored.
    #[test]
    fn an_ok_right_after_a_last_second_change_is_ignored() {
        let mut m = open();
        m.set_offer(A, 0, offer(10, 1)).unwrap();
        poll_twice(&mut m, A);
        let old = m.view(B).unwrap().revision;
        m.poll_sent(B, old);
        m.set_offer(A, 0, offer(11, 1)).unwrap();
        let new = m.view(B).unwrap().revision;
        m.poll_sent(B, new);
        assert_eq!(m.accept(B), AcceptOutcome::Stale);
        // A second poll at the new revision, then the OK counts.
        m.poll_sent(B, new);
        assert_eq!(m.accept(B), AcceptOutcome::Waiting);
    }

    /// Same, the other order: A accepts first, then B's OK arrives on a
    /// poll sent before A's last change.
    #[test]
    fn an_ok_on_a_poll_sent_before_the_change_is_ignored() {
        let mut m = open();
        m.set_offer(A, 0, offer(10, 1)).unwrap();
        poll_twice(&mut m, B);
        m.set_offer(A, 0, offer(10, 2)).unwrap();
        poll_twice(&mut m, A);
        assert_eq!(m.accept(A), AcceptOutcome::Waiting);
        assert_eq!(m.accept(B), AcceptOutcome::Stale);
        assert!(m.view(A).unwrap().i_accepted);
    }

    #[test]
    fn the_same_row_cannot_sit_in_two_slots() {
        let mut m = open();
        m.set_offer(A, 0, offer(10, 1)).unwrap();
        assert_eq!(
            m.set_offer(A, 1, offer(10, 1)),
            Err(OfferRefusal::AlreadyOffered)
        );
        // Replacing it in its own slot is fine.
        assert!(m.set_offer(A, 0, offer(10, 2)).is_ok());
        assert_eq!(m.set_offer(A, 4, offer(12, 1)), Err(OfferRefusal::BadSlot));
        assert_eq!(
            m.set_offer(A, 2, offer(12, 0)),
            Err(OfferRefusal::BadQuantity)
        );
    }

    #[test]
    fn ending_frees_both_players() {
        let mut m = open();
        let t = m.end(B).unwrap();
        assert_eq!((t.inviter, t.invitee), (A, B));
        assert!(!m.is_trading(A) && !m.is_trading(B));
        assert!(m.invite(B, A).is_ok());
    }

    #[test]
    fn unaccept_and_clear() {
        let mut m = open();
        m.set_offer(A, 0, offer(10, 1)).unwrap();
        m.set_offer(A, 1, offer(11, 1)).unwrap();
        poll_twice(&mut m, A);
        assert_eq!(m.accept(A), AcceptOutcome::Waiting);
        m.unaccept(A);
        assert!(!m.view(A).unwrap().i_accepted);
        m.clear_offer(A, Some(0)).unwrap();
        assert_eq!(m.view(A).unwrap().mine.iter().flatten().count(), 1);
        m.clear_offer(A, None).unwrap();
        assert!(m.view(B).unwrap().theirs.iter().all(Option::is_none));
    }
}
