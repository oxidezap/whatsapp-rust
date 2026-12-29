//! Short-lived offer liveness across concurrent signaling stanzas, including
//! builds without the VoIP call registry.
//!
//! All state sits behind one mutex in an optional box, so an idle client
//! retains no map, set, or queue storage for offers that never arrive.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use wacore::stanza::call::elsewhere_outcome;
use wacore::types::call::{CallActionTag, ElsewhereOutcome, OfferState};
use wacore_binary::{Jid, NodeRef};

/// WA Web bounds its stale-offer fingerprint set at 1000 entries.
const MAX_STALE_OFFER_CLAIMS: usize = 1000;

#[cfg(test)]
pub(super) const TRACKS_ANNOUNCEMENTS: bool = !cfg!(feature = "voip-control");

/// Which stale notice a delivery would surface. Part of the dedup key, so a
/// delivery whose outcome differs stays distinct and surfaces.
#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub(crate) enum StaleNoticeOutcome {
    MissedEnded,
    MissedOffline,
    EndedElsewhereAccepted,
    EndedElsewhereRejected,
}

/// The outcome a stale delivery surfaces, mirroring the notice match in both
/// stale branches.
pub(crate) fn stale_notice_outcome(offer_state: &OfferState) -> StaleNoticeOutcome {
    match (
        elsewhere_outcome(offer_state.terminate_reason()),
        offer_state.is_ended(),
    ) {
        (Some(ElsewhereOutcome::Accepted), true) => StaleNoticeOutcome::EndedElsewhereAccepted,
        (Some(ElsewhereOutcome::Rejected), true) => StaleNoticeOutcome::EndedElsewhereRejected,
        (_, true) => StaleNoticeOutcome::MissedEnded,
        _ => StaleNoticeOutcome::MissedOffline,
    }
}

/// The enc bytes WA Web fingerprints for a stale offer: the direct `<enc>`
/// child of the dispatched payload node. Borrowed only to hash.
pub(crate) fn stale_offer_enc_bytes<'a>(wrapper: &'a NodeRef<'a>) -> Option<&'a [u8]> {
    let payload = wrapper
        .children()?
        .iter()
        .find(|child| CallActionTag::try_from(child.tag.as_ref()).is_ok())?;
    payload.get_optional_child("enc")?.content_bytes()
}

/// Digest key for one stale notice, or None when the offer carries no
/// nonempty enc to fingerprint. Computed before any lock is taken; the
/// digest is only compared in memory and no ciphertext is kept.
pub(crate) fn stale_claim_key(
    creator: &Jid,
    call_id: &str,
    enc: Option<&[u8]>,
    outcome: StaleNoticeOutcome,
) -> Option<u64> {
    let enc = enc.filter(|bytes| !bytes.is_empty())?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    creator.to_non_ad().hash(&mut hasher);
    call_id.hash(&mut hasher);
    outcome.hash(&mut hasher);
    enc.hash(&mut hasher);
    Some(hasher.finish())
}

/// Delivery digests, evicted oldest first at the bound.
#[derive(Default)]
pub(crate) struct StaleOfferClaims {
    keys: HashSet<u64>,
    order: VecDeque<u64>,
}

impl StaleOfferClaims {
    /// True the first time a digest is claimed, false on a redelivery.
    pub(crate) fn claim(&mut self, key: u64) -> bool {
        if !self.keys.insert(key) {
            return false;
        }
        self.order.push_back(key);
        while self.order.len() > MAX_STALE_OFFER_CLAIMS {
            match self.order.pop_front() {
                Some(oldest) => {
                    self.keys.remove(&oldest);
                }
                None => break,
            }
        }
        true
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Slot {
    Invite,
    Announcement(u64),
    Anonymous(u64),
}

impl Slot {
    fn announcement(
        call_id: &str,
        creator: &Jid,
        from: &Jid,
        stanza_id: &str,
        reason: Option<&str>,
    ) -> Self {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (call_id, creator, from, stanza_id, reason).hash(&mut hasher);
        if stanza_id.is_empty() {
            Self::Anonymous(hasher.finish())
        } else {
            Self::Announcement(hasher.finish())
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dispatch {
    Open,

    Dispatching,
    Ending,
    Retained(u64),
    Closed,
}

struct Delivery {
    state: Arc<Mutex<Dispatch>>,
    handlers: usize,
}

impl Delivery {
    fn keep(&self, state: Dispatch, slot: Slot, delivered: &mut StaleOfferClaims) -> bool {
        if self.handlers != 0 {
            return true;
        }
        // Another event can cost the section its ACK even after this one reached every listener.
        if state == Dispatch::Closed
            && let Slot::Announcement(key) = slot
        {
            delivered.claim(key);
        }
        matches!(state, Dispatch::Retained(_))
    }
}

#[derive(Default)]
struct PendingOffersInner {
    delivered: StaleOfferClaims,
    // A silent wave and a ringing offer may be in flight under the same id.
    entries: HashMap<String, HashMap<Slot, Delivery>>,
    // Only the signal-only handler claims here. VoIP builds claim in the
    // shared ingress on the host's own call state instead.
    #[cfg(not(feature = "voip-control"))]
    stale_claims: Option<Box<StaleOfferClaims>>,
}

/// Completed announcements leave only a bounded replay fingerprint.
#[derive(Default)]
pub(crate) struct PendingOffers {
    inner: Mutex<Option<Box<PendingOffersInner>>>,
}

impl PendingOffers {
    pub(crate) fn register(&self, call_id: &str) -> PendingOffer<'_> {
        self.register_delivery(call_id, Slot::Invite)
    }

    pub(crate) fn register_announcement(
        &self,
        call: &wacore::types::call::IncomingCall,
    ) -> PendingOffer<'_> {
        self.register_delivery(
            call.action.call_id(),
            Slot::announcement(
                call.action.call_id(),
                call.action.call_creator(),
                &call.from,
                &call.stanza_id,
                call.silence_reason.as_deref(),
            ),
        )
    }

    fn register_delivery(&self, call_id: &str, slot: Slot) -> PendingOffer<'_> {
        let state = {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let inner = guard.get_or_insert_with(Box::default);
            let slots = inner.entries.entry(call_id.to_owned()).or_default();
            // Only the latest invite is answerable. Duplicate announcements instead
            // share one claim so cancelling either handler leaves the other eligible.
            if slot == Slot::Invite
                && let Some(previous) = slots.remove(&slot)
            {
                *previous.state.lock().unwrap_or_else(|p| p.into_inner()) = Dispatch::Closed;
            }
            let delivery = slots.entry(slot).or_insert_with(|| {
                let state = if let Slot::Announcement(key) = slot
                    && inner.delivered.keys.contains(&key)
                {
                    Dispatch::Closed
                } else {
                    Dispatch::Open
                };
                Delivery {
                    state: Arc::new(Mutex::new(state)),
                    handlers: 0,
                }
            });
            delivery.handlers += 1;
            delivery.state.clone()
        };
        PendingOffer {
            tracker: self,
            call_id: call_id.to_owned(),
            state,
            slot,
        }
    }

    /// Cancel an in-flight offer when a terminate for that call is processed.
    pub(crate) fn terminate(&self, call_id: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(inner) = guard.as_mut()
            && let Some(slots) = inner.entries.get_mut(call_id)
        {
            // Once fan-out starts, termination cannot retract the event from the bus.
            // Keep its claim until dispatch or the retained drain records delivery.
            slots.retain(|_, delivery| {
                let mut state = delivery.state.lock().unwrap_or_else(|p| p.into_inner());
                match *state {
                    Dispatch::Open => {
                        *state = Dispatch::Closed;
                        return false;
                    }
                    Dispatch::Dispatching => *state = Dispatch::Ending,
                    _ => {}
                }
                true
            });
            if slots.is_empty() {
                inner.entries.remove(call_id);
                crate::client::release_after_burst_map(&mut inner.entries);
            }
        }
    }

    /// Claim one stale-notice digest on this client. Retained across
    /// reconnects, matching WA Web's module-level set.
    #[cfg(not(feature = "voip-control"))]
    pub(crate) fn claim_stale_offer_notice(&self, key: u64) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let inner = guard.get_or_insert_with(Box::default);
        inner
            .stale_claims
            .get_or_insert_with(Box::default)
            .claim(key)
    }

    pub(crate) fn release_delivered(&self, bus: &wacore::types::events::CoreEventBus) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(inner) = guard.as_mut() else { return };
        // Captures drain in FIFO order. Sample under the tracker lock so a
        // newly registered delivery cannot be retired by an older snapshot.
        let oldest = bus.oldest_captured_seq();
        inner.entries.retain(|_, slots| {
            slots.retain(|slot, delivery| {
                let mut state = delivery.state.lock().unwrap_or_else(|p| p.into_inner());
                if let Dispatch::Retained(seq) = *state
                    && oldest.is_none_or(|head| seq < head)
                {
                    *state = Dispatch::Closed;
                }
                delivery.keep(*state, *slot, &mut inner.delivered)
            });
            !slots.is_empty()
        });
        crate::client::release_after_burst_map(&mut inner.entries);
    }

    /// Number of in-flight offers retained by this client.
    pub(crate) fn len(&self) -> usize {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        match guard.as_deref() {
            Some(inner) => inner.entries.len(),
            None => 0,
        }
    }
}

/// Removing only our own entry prevents an older offer from erasing a retry.
pub(crate) struct PendingOffer<'a> {
    tracker: &'a PendingOffers,
    call_id: String,
    slot: Slot,
    state: Arc<Mutex<Dispatch>>,
}

impl PendingOffer<'_> {
    fn claim_dispatch(&self) -> Result<(), Dispatch> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if *state != Dispatch::Open {
            return Err(*state);
        }
        *state = Dispatch::Dispatching;
        Ok(())
    }

    fn finish_dispatch(&self, next: Dispatch) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        *state = match (*state, next) {
            (Dispatch::Ending, Dispatch::Open) => Dispatch::Closed,
            (Dispatch::Dispatching | Dispatch::Ending, _) => next,
            (current, _) => current,
        };
    }

    /// Whether this copy may proceed to the router's generic ACK gate.
    pub(crate) fn dispatch_announcement(
        &self,
        client: &crate::client::Client,
        event: wacore::types::events::Event,
    ) -> bool {
        use wacore::types::events::GuaranteedDispatch;
        let bus = &client.core.event_bus;
        if let Err(state) = self.claim_dispatch() {
            // A replay has its own empty router section, so it must check the
            // original event before acknowledging on that section's strength.
            return match state {
                Dispatch::Retained(seq) => !bus.captured_contains(seq),
                Dispatch::Closed => true,
                _ => false,
            };
        }
        let next = match bus.try_dispatch_guaranteed(event) {
            GuaranteedDispatch::Accepted => Dispatch::Closed,
            GuaranteedDispatch::Full => {
                client.spawn_detached_retained_drain();
                Dispatch::Open
            }
            GuaranteedDispatch::Retained(seq) => Dispatch::Retained(seq),
        };
        self.finish_dispatch(next);
        if let Dispatch::Retained(seq) = next {
            client.spawn_detached_retained_drain();
            if !bus.captured_contains(seq) {
                self.tracker.release_delivered(bus);
            }
        }
        next != Dispatch::Open
    }

    pub(crate) fn is_alive(&self) -> bool {
        *self.state.lock().unwrap_or_else(|p| p.into_inner()) == Dispatch::Open
    }
}

impl Drop for PendingOffer<'_> {
    fn drop(&mut self) {
        let mut guard = self.tracker.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(inner) = guard.as_mut()
            && let Some(slots) = inner.entries.get_mut(&self.call_id)
            && let Some(delivery) = slots.get_mut(&self.slot)
            && Arc::ptr_eq(&delivery.state, &self.state)
        {
            delivery.handlers -= 1;
            let state = *delivery.state.lock().unwrap_or_else(|p| p.into_inner());
            if delivery.keep(state, self.slot, &mut inner.delivered) {
                return;
            }
            slots.remove(&self.slot);
            if slots.is_empty() {
                inner.entries.remove(&self.call_id);
                crate::client::release_after_burst_map(&mut inner.entries);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn announcement(reason: &str) -> Slot {
        let sender = Jid::lid("100000000000001");
        Slot::announcement("CALL", &sender, &sender, "STANZA", Some(reason))
    }

    #[test]
    fn termination_during_dispatch_cannot_reopen_an_overflowed_wave() {
        let pending = PendingOffers::default();
        let wave = || pending.register_delivery("CALL", announcement("vc_wave"));
        let first = wave();
        let waiting = wave();
        assert!(first.claim_dispatch().is_ok());
        pending.terminate("CALL");
        first.finish_dispatch(Dispatch::Open);
        assert!(waiting.claim_dispatch().is_err());
        drop((first, waiting));
        assert!(wave().claim_dispatch().is_err());
    }

    #[test]
    fn concurrent_redeliveries_share_a_claim_until_the_last_guard_drops() {
        let pending = PendingOffers::default();
        let wave = || pending.register_delivery("CALL", announcement("vc_wave"));
        let first = wave();
        let second = wave();
        drop(wave());
        assert!(second.claim_dispatch().is_ok());
        drop(second);
        assert!(first.claim_dispatch().is_err());
        assert!(wave().claim_dispatch().is_err());
        drop(first);
        assert_eq!(pending.len(), 0);
        assert!(wave().claim_dispatch().is_ok());
    }

    #[test]
    fn a_wave_and_invitation_share_termination_but_do_not_replace_each_other() {
        let pending = PendingOffers::default();
        let invite = pending.register("CALL");
        let wave = pending.register_delivery("CALL", announcement("vc_wave"));
        assert!(invite.is_alive() && wave.is_alive());
        pending.terminate("CALL");
        assert!(!invite.is_alive() && !wave.is_alive());
        assert_eq!(pending.len(), 0);
    }

    #[test]
    fn overlapping_announcements_live_until_termination_or_the_last_handler_exits() {
        let pending = PendingOffers::default();
        let init = pending.register_delivery("CALL", announcement("vc_init"));
        let wave = pending.register_delivery("CALL", announcement("vc_wave"));
        assert!(init.is_alive() && wave.is_alive());
        drop(wave);
        assert!(init.is_alive());
        let later = pending.register_delivery("CALL", announcement("vc_wave"));
        pending.terminate("CALL");
        assert!(!init.is_alive() && !later.is_alive());

        let retry = pending.register_delivery("CALL", announcement("vc_wave"));
        drop((init, later));
        assert!(retry.is_alive());
        assert_eq!(pending.len(), 1);
        drop(retry);
        assert_eq!(pending.len(), 0);
    }

    #[test]
    fn replacing_an_offer_does_not_let_the_old_guard_remove_the_new_one() {
        let pending = PendingOffers::default();
        let old = pending.register("CALL-TEST");
        let current = pending.register("CALL-TEST");
        assert!(!old.is_alive());
        drop(old);
        assert_eq!(pending.len(), 1);
        assert!(current.is_alive());
        pending.terminate("CALL-TEST");
        assert!(!current.is_alive());
        drop(current);
        assert_eq!(pending.len(), 0);
    }

    #[test]
    fn small_table_is_retained_across_sequential_offers() {
        let pending = PendingOffers::default();
        let first = pending.register("CALL-ONE");
        drop(first);
        let capacity_after_first = {
            let guard = pending.inner.lock().unwrap();
            let inner = guard
                .as_ref()
                .expect("the small drained table is retained, not released");
            inner.entries.capacity()
        };
        assert!(capacity_after_first > 0);

        let second = pending.register("CALL-TWO");
        assert!(second.is_alive());
        pending.terminate("CALL-TWO");
        assert!(!second.is_alive());
        drop(second);

        {
            let guard = pending.inner.lock().unwrap();
            let inner = guard.as_ref().expect("table retained across calls");
            assert_eq!(
                inner.entries.capacity(),
                capacity_after_first,
                "sequential offers reuse the retained small table"
            );
        }
        assert_eq!(pending.len(), 0);
    }

    #[test]
    fn burst_drain_releases_entries_capacity() {
        let pending = PendingOffers::default();
        let guards: Vec<_> = (0..64)
            .map(|index| pending.register(&format!("BURST-{index}")))
            .collect();
        assert_eq!(pending.len(), 64);
        let burst_capacity = {
            let guard = pending.inner.lock().unwrap();
            guard.as_ref().expect("burst table").entries.capacity()
        };
        assert!(burst_capacity >= 64);

        drop(guards);
        assert_eq!(pending.len(), 0);
        let drained_capacity = {
            let guard = pending.inner.lock().unwrap();
            guard.as_ref().expect("table retained").entries.capacity()
        };
        assert!(
            drained_capacity < burst_capacity,
            "burst-grown capacity is released on drain"
        );
        assert!(drained_capacity <= 32);

        let again = pending.register("AFTER-BURST");
        assert!(again.is_alive());
    }

    #[cfg(not(feature = "voip-control"))]
    #[test]
    fn stale_claims_survive_offer_drain() {
        let pending = PendingOffers::default();
        assert!(pending.claim_stale_offer_notice(7));
        let offer = pending.register("CALL-CLAIMS");
        drop(offer);

        assert_eq!(pending.len(), 0);
        assert!(
            !pending.claim_stale_offer_notice(7),
            "live stale claims are preserved across the drain"
        );
        assert!(
            pending.inner.lock().unwrap().is_some(),
            "the retained table keeps live claims"
        );
    }

    #[test]
    fn stale_claim_key_needs_nonempty_enc_and_distinguishes_inputs() {
        let creator = Jid::lid("111111111111111");
        let other = Jid::lid("222222222222222");
        let enc = Some(&b"enc-a"[..]);
        let missed = StaleNoticeOutcome::MissedEnded;
        let key = stale_claim_key(&creator, "CALL-1", enc, missed);
        assert_eq!(
            key,
            stale_claim_key(&creator.with_device(2), "CALL-1", enc, missed)
        );
        assert_ne!(key, stale_claim_key(&other, "CALL-1", enc, missed));
        assert_ne!(key, stale_claim_key(&creator, "CALL-2", enc, missed));
        assert_ne!(
            key,
            stale_claim_key(&creator, "CALL-1", Some(b"enc-b"), missed)
        );
        assert_ne!(
            key,
            stale_claim_key(&creator, "CALL-1", enc, StaleNoticeOutcome::MissedOffline)
        );
        assert_eq!(stale_claim_key(&creator, "CALL-1", None, missed), None);
        assert_eq!(stale_claim_key(&creator, "CALL-1", Some(b""), missed), None);
    }

    #[test]
    fn stale_claims_are_bounded_oldest_first() {
        let creator = Jid::lid("111111111111111");
        let key = |call_id: &str| {
            stale_claim_key(
                &creator,
                call_id,
                Some(b"enc-a"),
                StaleNoticeOutcome::MissedEnded,
            )
            .expect("enc key")
        };
        let mut claims = StaleOfferClaims::default();
        assert!(claims.claim(key("CALL-FIRST")));
        assert!(!claims.claim(key("CALL-FIRST")));
        for index in 0..MAX_STALE_OFFER_CLAIMS - 1 {
            assert!(claims.claim(key(&format!("CALL-{index}"))));
        }
        assert_eq!(claims.keys.len(), MAX_STALE_OFFER_CLAIMS);
        // A duplicate does not renew: the next new claim evicts the oldest.
        assert!(claims.claim(key("CALL-NEW")));
        assert!(claims.claim(key("CALL-FIRST")));
    }
}
