use super::target;
use super::{Presence, RESUBSCRIBE_WINDOW};
use crate::client::{Client, ClientError};
use log::{debug, warn};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use wacore_binary::{Jid, Node};

/// Tracked presence subscriptions plus the lock ordering alias
/// subscribe/unsubscribe/retry sends against tracking updates.
#[derive(Default)]
pub(crate) struct PresenceState {
    pub(super) map: std::sync::Mutex<HashMap<Jid, Jid>>,
    pub(super) ops: async_lock::Mutex<()>,
}

/// What a presence send must record once the sender has accepted it.
#[derive(Clone, Copy)]
pub(super) enum PresenceClaimAction {
    Track,
    Update,
    Restore,
}

/// Tracking update owed by an in-flight presence send. Dropping the
/// future after the sender accepted the stanza does not stop its
/// transmission, so a cancelled subscribe/retry still records its
/// addressee and a cancelled unsubscribe does not resurrect tracking;
/// a send cancelled before acceptance records nothing (and restores a
/// claimed unsubscribe, whose stanza never queued).
pub(super) struct PresenceSendClaim<'a> {
    client: &'a Client,
    caller: Option<Jid>,
    target: Jid,
    action: PresenceClaimAction,
    accepted: Arc<AtomicBool>,
}

impl<'a> PresenceSendClaim<'a> {
    pub(super) fn new(
        client: &'a Client,
        caller: Jid,
        target: Jid,
        action: PresenceClaimAction,
    ) -> Self {
        Self {
            client,
            caller: Some(caller),
            target,
            action,
            accepted: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(super) fn accepted(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.accepted)
    }

    pub(super) fn disarm(&mut self) {
        self.caller = None;
    }

    /// A claimed unsubscribe whose send reported an error: the stanza
    /// may never have transmitted, so the subscription stays ours.
    pub(super) fn restore_now(&mut self) {
        if let Some(caller) = self.caller.take() {
            self.client
                .restore_presence_subscription(caller, self.target.clone());
        }
    }
}

impl Drop for PresenceSendClaim<'_> {
    fn drop(&mut self) {
        let Some(caller) = self.caller.take() else {
            return;
        };
        let accepted = self.accepted.load(Ordering::Acquire);
        match self.action {
            PresenceClaimAction::Track if accepted => {
                self.client
                    .track_presence_subscription(caller, self.target.clone());
            }
            PresenceClaimAction::Update if accepted => {
                self.client
                    .update_presence_subscription_target(&caller, self.target.clone());
            }
            PresenceClaimAction::Restore if !accepted => {
                self.client
                    .restore_presence_subscription(caller, self.target.clone());
            }
            _ => {}
        }
    }
}

impl Client {
    /// Send a presence stanza, setting `accepted` once the sender has
    /// taken the job (see [`PresenceSendClaim`]).
    pub(super) async fn send_presence_node(
        &self,
        node: Node,
        accepted: &AtomicBool,
    ) -> Result<(), ClientError> {
        let socket = self.get_noise_socket()?;
        self.send_node_on_socket_observed_accepted(node, None, socket, Some(accepted), None)
            .await
    }

    /// Send under a claim: success disarms it, an error restores a
    /// claimed unsubscribe and disarms the rest. Cancellation drops
    /// the claim, which settles tracking from the accepted flag.
    pub(super) async fn send_presence_claimed(
        &self,
        node: Node,
        claim: &mut PresenceSendClaim<'_>,
    ) -> Result<(), ClientError> {
        let accepted = claim.accepted();
        match self.send_presence_node(node, &accepted).await {
            Ok(()) => {
                claim.disarm();
                Ok(())
            }
            Err(err) => {
                if matches!(claim.action, PresenceClaimAction::Restore) {
                    claim.restore_now();
                } else {
                    claim.disarm();
                }
                Err(err)
            }
        }
    }

    /// Caller JID -> addressee actually subscribed. Recording the sent
    /// target is what lets unsubscribe cancel the right address after a
    /// mapping change, and lets PN/LID aliases of one contact share a
    /// single server subscription instead of cancelling each other.
    fn lock_presence_subscriptions(&self) -> std::sync::MutexGuard<'_, HashMap<Jid, Jid>> {
        self.presence_state
            .map
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn track_presence_subscription(&self, jid: Jid, target: Jid) {
        self.lock_presence_subscriptions().insert(jid, target);
    }

    pub(crate) fn is_presence_subscription_tracked(&self, jid: &Jid) -> bool {
        self.lock_presence_subscriptions().contains_key(jid)
    }

    pub(crate) fn presence_subscription_target(&self, jid: &Jid) -> Option<Jid> {
        self.lock_presence_subscriptions().get(jid).cloned()
    }

    /// Remove `jid`'s entry and report its target plus whether another
    /// alias still holds that server subscription. Atomic under the lock,
    /// so concurrent alias unsubscribes elect exactly one sender.
    pub(crate) fn claim_presence_unsubscribe(&self, jid: &Jid) -> Option<(Jid, bool)> {
        let mut subscriptions = self.lock_presence_subscriptions();
        let target = subscriptions.remove(jid)?;
        let shared = subscriptions
            .values()
            .any(|subscribed| *subscribed == target);
        Some((target, shared))
    }

    /// Undo a claim whose unsubscribe stanza failed to send, without
    /// overwriting a subscription made in the meantime.
    pub(crate) fn restore_presence_subscription(&self, jid: Jid, target: Jid) {
        self.lock_presence_subscriptions()
            .entry(jid)
            .or_insert(target);
    }

    /// Whether a different tracked caller holds the same server
    /// subscription, so dropping `jid` must not cancel it.
    pub(crate) fn presence_subscription_shared_with_alias(&self, jid: &Jid, target: &Jid) -> bool {
        self.lock_presence_subscriptions()
            .iter()
            .any(|(caller, subscribed)| caller != jid && subscribed == target)
    }

    /// Record a re-subscription's addressee, without resurrecting a caller
    /// that unsubscribed while the stanza was in flight.
    pub(crate) fn update_presence_subscription_target(&self, jid: &Jid, target: Jid) {
        if let Some(recorded) = self.lock_presence_subscriptions().get_mut(jid) {
            *recorded = target;
        }
    }

    pub(crate) fn presence_subscription_count(&self) -> usize {
        self.lock_presence_subscriptions().len()
    }

    pub(crate) fn tracked_presence_subscriptions(&self) -> Vec<Jid> {
        self.lock_presence_subscriptions().keys().cloned().collect()
    }

    /// Re-subscribe to every tracked contact's presence, a window at a time.
    ///
    /// Two things make the window the right unit rather than the JID. The
    /// tcToken lookup is one store read per contact, and the whole window's
    /// worth collapses into a single backend call. And awaiting each
    /// `send_node` in turn guarantees the noise sender never has more than one
    /// job queued, so every stanza became its own transport write — one TLS
    /// record, one WebSocket frame and one syscall per contact; issuing a
    /// window at once is what lets the sender coalesce them, exactly as the
    /// transport-ack worker does.
    ///
    /// The window is what bounds it: a client tracking hundreds of contacts
    /// still has at most [`RESUBSCRIBE_WINDOW`] stanzas in flight, and the
    /// generation / connection checks run per window, so a reconnect landing
    /// mid-walk still stops it within one window rather than after the lot.
    ///
    /// Aliases of one contact are grouped by addressee before windowing,
    /// so they share one stanza even when they would fall in different
    /// windows.
    pub(crate) async fn resubscribe_presence_subscriptions(&self, expected_generation: u64) {
        let subscribed_jids = self.tracked_presence_subscriptions();
        if subscribed_jids.is_empty() {
            return;
        }

        debug!(
            "Re-subscribing to {} tracked presence subscriptions",
            subscribed_jids.len()
        );

        // Resolve and group every caller first: alias grouping must not
        // depend on where a window boundary happens to fall.
        let mut entries: Vec<(Vec<Jid>, target::PresenceTarget)> = Vec::new();
        for jid in subscribed_jids
            .iter()
            .filter(|jid| self.is_presence_subscription_tracked(jid))
        {
            let target = self.presence_target(jid, false).await;
            match entries
                .iter_mut()
                .find(|(_, known)| known.addressee == target.addressee)
            {
                // Prefer the alias whose token keys include the legacy
                // PN-row fallback, so sharing a stanza loses no token.
                Some((callers, known)) => {
                    callers.push(jid.clone());
                    if known.token_keys().count() < target.token_keys().count() {
                        *known = target;
                    }
                }
                None => entries.push((vec![jid.clone()], target)),
            }
        }

        while !entries.is_empty() {
            if self
                .connection_generation
                .load(std::sync::atomic::Ordering::SeqCst)
                != expected_generation
            {
                debug!("Stopping presence re-subscribe: connection generation changed");
                return;
            }

            if !self.is_socket_connected() {
                debug!("Stopping presence re-subscribe: connection closed");
                return;
            }

            let window: Vec<_> = entries
                .drain(..RESUBSCRIBE_WINDOW.min(entries.len()))
                .collect();
            let tokens = self.presence_tokens(&window).await;
            let sends = window
                .into_iter()
                .zip(tokens)
                .filter_map(|((callers, target), token)| {
                    // Re-read after the lookups, which awaited. An
                    // `unsubscribe` landing in that window has already sent
                    // its own stanza, so subscribing now would leave the
                    // peer subscribed while we no longer track it. The
                    // stanza is due while any alias remains tracked.
                    let active: Vec<Jid> = callers
                        .into_iter()
                        .filter(|jid| self.is_presence_subscription_tracked(jid))
                        .collect();
                    (!active.is_empty()).then(|| {
                        let node = Presence::subscription_node_with_token(&target.addressee, token);
                        async move {
                            match self.send_node(node).await {
                                Ok(()) => {
                                    for caller in &active {
                                        self.update_presence_subscription_target(
                                            caller,
                                            target.addressee.clone(),
                                        );
                                    }
                                }
                                Err(err) => {
                                    warn!(
                                        "Failed to re-subscribe to presence for {}: {err:?}",
                                        target.addressee.observe()
                                    );
                                }
                            }
                        }
                    })
                });
            futures::future::join_all(sends).await;
        }
    }

    /// Batch-read the token for each resolved target: primary keys in one
    /// backend call, then legacy PN-row fallbacks for the misses in another.
    async fn presence_tokens(
        &self,
        entries: &[(Vec<Jid>, target::PresenceTarget)],
    ) -> Vec<Option<wacore::types::byte_roles::TcToken>> {
        let mut tokens: Vec<Option<wacore::types::byte_roles::TcToken>> = vec![None; entries.len()];
        for round in 0..2 {
            let mut indices = Vec::new();
            let mut keys = Vec::new();
            for (index, (_, target)) in entries.iter().enumerate() {
                if tokens[index].is_none()
                    && let Some(key) = target.token_keys().nth(round)
                {
                    indices.push(index);
                    keys.push(key.to_string());
                }
            }
            if keys.is_empty() {
                break;
            }
            for (index, token) in indices
                .into_iter()
                .zip(self.lookup_tc_tokens_for_keys(&keys).await)
            {
                tokens[index] = token;
            }
        }
        tokens
    }
}
