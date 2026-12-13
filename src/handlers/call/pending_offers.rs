//! Short-lived offer liveness across concurrent signaling stanzas, including
//! builds without the VoIP call registry.
//!
//! All state sits behind one mutex in an optional box, so an idle client
//! retains no map, set, or queue storage for offers that never arrive.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use wacore::stanza::call::elsewhere_outcome;
use wacore::types::call::{CallActionTag, ElsewhereOutcome};
use wacore_binary::{Jid, NodeRef};

/// WA Web bounds its stale-offer fingerprint set at 1000 entries.
const MAX_STALE_OFFER_CLAIMS: usize = 1000;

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
pub(crate) fn stale_notice_outcome(
    call_ended: bool,
    terminate_reason: Option<&str>,
) -> StaleNoticeOutcome {
    match (elsewhere_outcome(terminate_reason), call_ended) {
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

/// Claimed stale-notice digests, evicted oldest first at the bound.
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

#[derive(Default)]
struct PendingOffersInner {
    entries: HashMap<String, Arc<AtomicBool>>,
    // Only the signal-only handler claims here. VoIP builds claim in the
    // shared ingress on the host's own call state instead.
    #[cfg(not(feature = "voip-control"))]
    stale_claims: Option<Box<StaleOfferClaims>>,
}

/// Tracks only offers still inside the handler; completed offers retain no entry.
#[derive(Default)]
pub(crate) struct PendingOffers {
    inner: Mutex<Option<Box<PendingOffersInner>>>,
}

impl PendingOffers {
    /// Register an offer before any receipt or identity-learning await.
    pub(crate) fn register(&self, call_id: &str) -> PendingOffer<'_> {
        let alive = Arc::new(AtomicBool::new(true));
        {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let inner = guard.get_or_insert_with(Box::default);
            if let Some(previous) = inner.entries.insert(call_id.to_owned(), alive.clone()) {
                previous.store(false, Ordering::Release);
            }
        }
        PendingOffer {
            tracker: self,
            call_id: call_id.to_owned(),
            alive,
        }
    }

    /// Cancel an in-flight offer when a terminate for that call is processed.
    pub(crate) fn terminate(&self, call_id: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(inner) = guard.as_mut()
            && let Some(alive) = inner.entries.remove(call_id)
        {
            alive.store(false, Ordering::Release);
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
    alive: Arc<AtomicBool>,
}

impl PendingOffer<'_> {
    pub(crate) fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }
}

impl Drop for PendingOffer<'_> {
    fn drop(&mut self) {
        let mut guard = self.tracker.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(inner) = guard.as_mut() {
            let current = inner
                .entries
                .get(&self.call_id)
                .is_some_and(|current| Arc::ptr_eq(current, &self.alive));
            if current {
                inner.entries.remove(&self.call_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
