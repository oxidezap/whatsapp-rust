use super::target;
use super::{Presence, RESUBSCRIBE_WINDOW};
use crate::client::Client;
use log::{debug, warn};
use wacore_binary::Jid;

impl Client {
    /// Caller JID -> addressee actually subscribed. Recording the sent
    /// target is what lets unsubscribe cancel the right address after a
    /// mapping change, and lets PN/LID aliases of one contact share a
    /// single server subscription instead of cancelling each other.
    fn lock_presence_subscriptions(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::HashMap<Jid, Jid>> {
        self.presence_subscriptions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn track_presence_subscription(&self, jid: Jid, target: Jid) {
        self.lock_presence_subscriptions().insert(jid, target);
    }

    pub(crate) fn untrack_presence_subscription(&self, jid: &Jid) {
        self.lock_presence_subscriptions().remove(jid);
    }

    pub(crate) fn is_presence_subscription_tracked(&self, jid: &Jid) -> bool {
        self.lock_presence_subscriptions().contains_key(jid)
    }

    pub(crate) fn presence_subscription_target(&self, jid: &Jid) -> Option<Jid> {
        self.lock_presence_subscriptions().get(jid).cloned()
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
    /// Addressees are resolved before tokens are read, and each token key
    /// comes from that same resolution: a mapping that exists only in
    /// storage still yields its LID token, and a mapping change mid-walk
    /// cannot pair an addressee with another LID's token. Aliases of one
    /// contact resolve to one addressee and share one stanza.
    pub(crate) async fn resubscribe_presence_subscriptions(&self, expected_generation: u64) {
        let subscribed_jids = self.tracked_presence_subscriptions();
        if subscribed_jids.is_empty() {
            return;
        }

        debug!(
            "Re-subscribing to {} tracked presence subscriptions",
            subscribed_jids.len()
        );

        for window in subscribed_jids.chunks(RESUBSCRIBE_WINDOW) {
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

            // An `unsubscribe` may land at any point in the walk, so the
            // tracking set is re-read here and again after the lookups —
            // never taken from the snapshot above, which would let this
            // undo it.
            let mut entries: Vec<(Vec<Jid>, target::PresenceTarget)> = Vec::new();
            for jid in window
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
            if entries.is_empty() {
                continue;
            }

            let tokens = self.presence_tokens(&entries).await;
            let sends = entries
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
