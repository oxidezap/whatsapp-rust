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
/// Allocated on the first presence operation: a client that never
/// subscribes carries only this cell, and reconnect/diagnostic reads
/// of an unused state stay allocation-free.
#[derive(Default)]
pub(crate) struct PresenceState {
    inner: std::sync::OnceLock<Box<PresenceInner>>,
}

#[derive(Default)]
struct PresenceInner {
    map: std::sync::Mutex<HashMap<Jid, PresenceSubscription>>,
    ops: async_lock::Mutex<()>,
}

impl PresenceState {
    pub(super) fn ops(&self) -> &async_lock::Mutex<()> {
        &self.inner().ops
    }

    fn inner(&self) -> &PresenceInner {
        self.inner.get_or_init(Box::default)
    }

    fn existing(&self) -> Option<&PresenceInner> {
        self.inner.get().map(|inner| &**inner)
    }

    /// Active subscription count plus estimated retained bytes, for
    /// `memory_report`. An unused state reports zero and stays
    /// unallocated.
    #[inline(never)]
    pub(crate) fn memory_stats(&self) -> (usize, u64) {
        use wacore::stats::HeapSize;
        let Some(inner) = self.existing() else {
            return (0, 0);
        };
        let subscriptions = inner.map.lock().unwrap_or_else(|p| p.into_inner());
        let count = subscriptions
            .values()
            .filter(|entry| entry.state == PresenceSubscriptionState::Active)
            .count();
        let bytes = size_of::<PresenceInner>()
            + subscriptions.capacity() * (size_of::<(Jid, PresenceSubscription)>() + 1)
            + subscriptions
                .iter()
                .map(|(jid, entry)| {
                    jid.heap_bytes()
                        + entry.targets.capacity() * size_of::<Jid>()
                        + entry
                            .targets
                            .iter()
                            .map(|target| target.heap_bytes())
                            .sum::<usize>()
                })
                .sum::<usize>();
        (count, u64::try_from(bytes).unwrap_or(u64::MAX))
    }
}

/// One caller's server subscriptions: every addressee subscribed on
/// the current connection generation. A remap can leave two addressees
/// subscribed for one caller; both stay owned here until unsubscribe
/// cancels them or a new generation makes them moot.
pub(super) struct PresenceSubscription {
    // One addressee, two across a remap: a deduped Vec beats a
    // per-caller hash table in code and retained bytes.
    targets: Vec<Jid>,
    generation: u64,
    state: PresenceSubscriptionState,
}

/// One reconnect-walk group: aliases sharing an addressee, with the
/// recorded targets each alias had at snapshot time.
type PresenceWalkEntry = (Vec<(Jid, Vec<Jid>, u64)>, target::PresenceTarget);

impl PresenceSubscription {
    fn new(generation: u64) -> Self {
        Self {
            targets: Vec::new(),
            generation,
            state: PresenceSubscriptionState::Active,
        }
    }

    fn insert_target(&mut self, target: Jid) {
        if !self.targets.contains(&target) {
            self.targets.push(target);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PresenceSubscriptionState {
    Active,
    /// Claimed by an in-flight unsubscribe; retained so a reconnect
    /// snapshot still sees the caller and settles after the claim.
    Unsubscribing,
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
    /// Other tracked aliases of the same contact: an accepted retry
    /// refreshes their shared server subscription too, so each must
    /// record the addressee or a later alias unsubscribe would cancel
    /// a subscription another alias still holds.
    aliases: Vec<Jid>,
    targets: Vec<Jid>,
    claimed: Vec<Jid>,
    pub(super) generation: u64,
    in_flight: Option<Jid>,
    action: PresenceClaimAction,
    accepted: Arc<AtomicBool>,
}

impl<'a> PresenceSendClaim<'a> {
    pub(super) fn new(
        client: &'a Client,
        caller: Jid,
        targets: Vec<Jid>,
        action: PresenceClaimAction,
    ) -> Self {
        Self {
            client,
            caller: Some(caller),
            aliases: Vec::new(),
            claimed: if matches!(action, PresenceClaimAction::Restore) {
                targets.clone()
            } else {
                Vec::new()
            },
            targets,
            generation: client.presence_generation(),
            in_flight: None,
            action,
            accepted: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(super) fn with_aliases(mut self, aliases: Vec<Jid>) -> Self {
        self.aliases = aliases;
        self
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
            self.client.restore_presence_subscription(
                caller,
                std::mem::take(&mut self.targets),
                std::mem::take(&mut self.claimed),
                self.generation,
            );
        }
    }

    fn mark_sent(&mut self, target: &Jid) {
        self.targets.retain(|known| known != target);
        self.in_flight = None;
        self.accepted.store(false, Ordering::Release);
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
                for target in std::mem::take(&mut self.targets) {
                    self.client.track_presence_subscription_at(
                        caller.clone(),
                        target,
                        self.generation,
                    );
                }
            }
            PresenceClaimAction::Update if accepted => {
                for target in std::mem::take(&mut self.targets) {
                    for alias in std::iter::once(&caller).chain(&self.aliases) {
                        self.client.update_presence_subscription_target_at(
                            alias,
                            target.clone(),
                            self.generation,
                        );
                    }
                }
            }
            PresenceClaimAction::Restore => {
                // The accepted stanza will transmit; targets never
                // attempted stay owned and tracked.
                let mut remaining = std::mem::take(&mut self.targets);
                if accepted && let Some(sent) = &self.in_flight {
                    remaining.retain(|known| known != sent);
                }
                if remaining.is_empty() {
                    self.client.finish_presence_unsubscribe(&caller);
                } else {
                    self.client.restore_presence_subscription(
                        caller,
                        remaining,
                        std::mem::take(&mut self.claimed),
                        self.generation,
                    );
                }
            }
            _ => {}
        }
    }
}

impl Presence<'_> {
    /// Tracked-alias candidates for a retry addressed to `addressee`:
    /// the same contact under its other namespace, hosted forms
    /// included, excluding the caller itself. Recording the addressee
    /// on each active alias keeps one alias's unsubscribe from
    /// cancelling a subscription another alias still holds. The phone
    /// alias is included only while the phone still resolves to this
    /// addressee (or no forward mapping is known, as for a proven
    /// sender): a stale reverse entry after a remap must not make the
    /// phone hold a retired LID, and a mapping that exists only in
    /// storage must still be found.
    #[inline(never)]
    pub(super) fn presence_aliases<'a>(
        &'a self,
        jid: &'a Jid,
        addressee: &'a Jid,
    ) -> wacore::runtime::BoxFuture<'a, Vec<Jid>> {
        Box::pin(self.presence_aliases_inner(jid, addressee))
    }

    async fn presence_aliases_inner(&self, jid: &Jid, addressee: &Jid) -> Vec<Jid> {
        if !addressee.server.is_lid_family() {
            return Vec::new();
        }
        let mut aliases = vec![
            Jid::lid(addressee.user.as_str()),
            Jid::new(addressee.user.as_str(), wacore_binary::Server::HostedLid),
        ];
        let phone = if jid.server.is_pn_family() {
            Some(jid.user.to_string())
        } else {
            self.client
                .get_lid_pn_entry(addressee)
                .await
                .ok()
                .flatten()
                .filter(|entry| &*entry.lid == addressee.user.as_str())
                .map(|entry| entry.phone_number.to_string())
        };
        if let Some(phone) = phone {
            let forward = self
                .client
                .get_lid_pn_entry(&Jid::pn(phone.as_str()))
                .await
                .ok()
                .flatten();
            if forward.is_none_or(|entry| &*entry.lid == addressee.user.as_str()) {
                aliases.push(Jid::pn(phone.as_str()));
                aliases.push(Jid::new(phone.as_str(), wacore_binary::Server::Hosted));
            }
        }
        aliases.retain(|alias| alias != jid);
        aliases
    }
}

#[inline(never)]
fn held_by_alias(
    subscriptions: &HashMap<Jid, PresenceSubscription>,
    jid: &Jid,
    target: &Jid,
    generation: u64,
) -> bool {
    subscriptions.iter().any(|(caller, entry)| {
        caller != jid
            && entry.state == PresenceSubscriptionState::Active
            && entry.generation == generation
            && entry.targets.contains(target)
    })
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
        target: &Jid,
    ) -> Result<(), ClientError> {
        claim.in_flight = Some(target.clone());
        let accepted = claim.accepted();
        match self.send_presence_node(node, &accepted).await {
            Ok(()) => {
                if matches!(claim.action, PresenceClaimAction::Restore) {
                    claim.mark_sent(target);
                } else {
                    claim.disarm();
                }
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

    /// Existing subscriptions only: reads of a client that never
    /// subscribed must not allocate the state.
    fn lock_presence_subscriptions(
        &self,
    ) -> Option<std::sync::MutexGuard<'_, HashMap<Jid, PresenceSubscription>>> {
        self.presence_state
            .existing()
            .map(|inner| inner.map.lock().unwrap_or_else(|p| p.into_inner()))
    }

    fn lock_presence_subscriptions_or_init(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<Jid, PresenceSubscription>> {
        self.presence_state
            .inner()
            .map
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    fn presence_generation(&self) -> u64 {
        self.connection_generation.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn track_presence_subscription(&self, jid: Jid, target: Jid) {
        self.track_presence_subscription_at(jid, target, self.presence_generation());
    }

    /// Record a subscribe under the generation whose socket accepted
    /// it, so a reconnect landing mid-send still replays it.
    pub(crate) fn track_presence_subscription_at(&self, jid: Jid, target: Jid, generation: u64) {
        let mut subscriptions = self.lock_presence_subscriptions_or_init();
        let entry = subscriptions
            .entry(jid)
            .or_insert_with(|| PresenceSubscription::new(generation));
        if entry.generation != generation {
            entry.targets.clear();
            entry.generation = generation;
        }
        entry.state = PresenceSubscriptionState::Active;
        entry.insert_target(target);
    }

    pub(crate) fn is_presence_subscription_tracked(&self, jid: &Jid) -> bool {
        self.lock_presence_subscriptions()
            .is_some_and(|subscriptions| {
                subscriptions
                    .get(jid)
                    .is_some_and(|entry| entry.state == PresenceSubscriptionState::Active)
            })
    }

    pub(crate) fn presence_subscription_targets(&self, jid: &Jid) -> Option<Vec<Jid>> {
        self.lock_presence_subscriptions()
            .and_then(|subscriptions| {
                subscriptions
                    .get(jid)
                    .filter(|entry| entry.state == PresenceSubscriptionState::Active)
                    .map(|entry| entry.targets.clone())
            })
    }

    /// Claim `jid`'s entry for unsubscribe and report the addressees
    /// no other alias still holds. The entry stays, marked
    /// unsubscribing, so a reconnect snapshot taken mid-claim settles
    /// against the outcome instead of missing the caller.
    pub(crate) fn claim_presence_unsubscribe(&self, jid: &Jid) -> Option<(Vec<Jid>, u64)> {
        let mut subscriptions = self.lock_presence_subscriptions()?;
        let entry = subscriptions.get(jid)?;
        if entry.state != PresenceSubscriptionState::Active {
            return None;
        }
        let generation = self.presence_generation();
        let targets: Vec<Jid> = entry
            .targets
            .iter()
            .filter(|target| !held_by_alias(&subscriptions, jid, target, generation))
            .cloned()
            .collect();
        let entry_generation = entry.generation;
        if targets.is_empty() {
            subscriptions.remove(jid);
        } else if let Some(entry) = subscriptions.get_mut(jid) {
            entry.state = PresenceSubscriptionState::Unsubscribing;
        }
        Some((targets, entry_generation))
    }

    /// Drop a claimed entry whose unsubscribe stanzas all sent.
    pub(crate) fn finish_presence_unsubscribe(&self, jid: &Jid) {
        let Some(mut subscriptions) = self.lock_presence_subscriptions() else {
            return;
        };
        if subscriptions
            .get(jid)
            .is_some_and(|entry| entry.state == PresenceSubscriptionState::Unsubscribing)
        {
            subscriptions.remove(jid);
        }
    }

    /// Undo a claim whose unsubscribe failed or was cancelled before
    /// acceptance, keeping the targets that never transmitted.
    pub(crate) fn restore_presence_subscription(
        &self,
        jid: Jid,
        remaining: Vec<Jid>,
        claimed: Vec<Jid>,
        generation: u64,
    ) {
        let mut subscriptions = self.lock_presence_subscriptions_or_init();
        let entry = subscriptions
            .entry(jid)
            .or_insert_with(|| PresenceSubscription::new(generation));
        entry.state = PresenceSubscriptionState::Active;
        entry.generation = generation;
        // Targets shared with an alias were never claimed; they stay
        // owned alongside the ones that failed to cancel.
        entry.targets.retain(|target| !claimed.contains(target));
        for target in remaining {
            entry.insert_target(target);
        }
    }

    /// Whether a different tracked caller holds the same server
    /// subscription, so dropping `jid` must not cancel it.
    pub(crate) fn presence_subscription_shared_with_alias(&self, jid: &Jid, target: &Jid) -> bool {
        let generation = self.presence_generation();
        self.lock_presence_subscriptions()
            .is_some_and(|subscriptions| held_by_alias(&subscriptions, jid, target, generation))
    }

    /// Record a re-subscription's addressee alongside any previous
    /// ones still subscribed this generation, without resurrecting a
    /// caller that unsubscribed while the stanza was in flight.
    pub(crate) fn update_presence_subscription_target_at(
        &self,
        jid: &Jid,
        target: Jid,
        generation: u64,
    ) {
        self.record_existing_presence_target(jid, target, generation, false);
    }

    /// Record on an existing active entry. A retry replaces targets
    /// from another generation; the reconnect walk only replaces a
    /// previous connection's, adding alongside a newer direct record.
    fn record_existing_presence_target(&self, jid: &Jid, target: Jid, generation: u64, walk: bool) {
        if let Some(mut subscriptions) = self.lock_presence_subscriptions()
            && let Some(entry) = subscriptions.get_mut(jid)
            && entry.state == PresenceSubscriptionState::Active
        {
            if entry.generation != generation && (!walk || generation > entry.generation) {
                entry.targets.clear();
                entry.generation = generation;
            }
            entry.insert_target(target);
        }
    }

    #[cfg(test)]
    pub(crate) fn tracked_presence_subscriptions(&self) -> Vec<Jid> {
        self.lock_presence_subscriptions()
            .map_or_else(Vec::new, |subscriptions| {
                subscriptions
                    .iter()
                    .filter(|(_, entry)| entry.state == PresenceSubscriptionState::Active)
                    .map(|(jid, _)| jid.clone())
                    .collect()
            })
    }

    /// Snapshot for the reconnect walk, claimed entries included with
    /// their recorded targets for the stale-write recheck.
    fn presence_subscription_snapshot(&self) -> Vec<(Jid, Vec<Jid>, u64)> {
        self.lock_presence_subscriptions()
            .map_or_else(Vec::new, |subscriptions| {
                subscriptions
                    .iter()
                    .map(|(jid, entry)| (jid.clone(), entry.targets.clone(), entry.generation))
                    .collect()
            })
    }

    /// Whether the walk stanza is still due for `jid`: active with
    /// exactly the snapshot targets, or with a subset left by a
    /// partially successful unsubscribe rollback that still owns the
    /// resolved addressee. Anything added since the snapshot on the
    /// walk's own generation is a newer direct subscribe the stale
    /// stanza must not overwrite; an older-generation entry that
    /// gained a target after the snapshot (a cancelled remap
    /// subscribe settling) still owns its addressee and must replay.
    pub(super) fn presence_subscription_unchanged(
        &self,
        jid: &Jid,
        targets: &[Jid],
        generation: u64,
        addressee: &Jid,
        expected_generation: u64,
    ) -> bool {
        self.lock_presence_subscriptions()
            .is_some_and(|subscriptions| {
                subscriptions.get(jid).is_some_and(|entry| {
                    entry.state == PresenceSubscriptionState::Active
                        && entry.generation == generation
                        && ((entry.targets.len() == targets.len()
                            && entry.targets.iter().all(|t| targets.contains(t)))
                            || (entry.targets.iter().all(|t| targets.contains(t))
                                && entry.targets.contains(addressee))
                            || (generation < expected_generation
                                && entry.targets.contains(addressee)))
                })
            })
    }

    /// Record the walk's addressee: a newer generation replaces the
    /// previous connection's targets, the same generation adds.
    fn record_walk_presence_target(&self, jid: &Jid, target: Jid, generation: u64) {
        self.record_existing_presence_target(jid, target, generation, true);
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
    #[inline(never)]
    pub(crate) fn resubscribe_presence_subscriptions(
        &self,
        expected_generation: u64,
    ) -> wacore::runtime::BoxFuture<'_, ()> {
        Box::pin(self.resubscribe_presence_subscriptions_inner(expected_generation))
    }

    async fn resubscribe_presence_subscriptions_inner(&self, expected_generation: u64) {
        let snapshot = self.presence_subscription_snapshot();
        if snapshot.is_empty() {
            return;
        }

        debug!(
            "Re-subscribing to {} tracked presence subscriptions",
            snapshot.len()
        );

        let mut entries = self.presence_walk_entries(&snapshot).await;

        while !entries.is_empty() {
            if self.connection_generation.load(Ordering::SeqCst) != expected_generation {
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
            self.send_presence_window(window, tokens, expected_generation)
                .await;
        }
    }

    /// Resolve and group every caller first: alias grouping must not
    /// depend on where a window boundary happens to fall. Boxed:
    /// reconnect-only, keeps the grouping state machine out of the walk.
    #[inline(never)]
    fn presence_walk_entries<'a>(
        &'a self,
        snapshot: &'a [(Jid, Vec<Jid>, u64)],
    ) -> wacore::runtime::BoxFuture<'a, Vec<PresenceWalkEntry>> {
        Box::pin(async move {
            let mut entries: Vec<PresenceWalkEntry> = Vec::new();
            for (jid, recorded, generation) in snapshot {
                let target = self.presence_target(jid, false).await;
                match entries
                    .iter_mut()
                    .find(|(_, known)| known.addressee == target.addressee)
                {
                    // Prefer the alias whose token keys include the legacy
                    // PN-row fallback, so sharing a stanza loses no token.
                    Some((callers, known)) => {
                        callers.push((jid.clone(), recorded.clone(), *generation));
                        if known.token_keys().count() < target.token_keys().count() {
                            *known = target;
                        }
                    }
                    None => {
                        entries.push((vec![(jid.clone(), recorded.clone(), *generation)], target))
                    }
                }
            }
            entries
        })
    }

    /// Settle one window under the op lock: a claimed unsubscribe
    /// either finished (entry gone), restored (active again), or is
    /// still sending and this window waits for it. The snapshot
    /// recheck also keeps a stale walk stanza from overwriting a
    /// newer direct subscribe. Boxed: reconnect-only.
    #[inline(never)]
    fn send_presence_window<'a>(
        &'a self,
        window: Vec<PresenceWalkEntry>,
        tokens: Vec<Option<wacore::types::byte_roles::TcToken>>,
        expected_generation: u64,
    ) -> wacore::runtime::BoxFuture<'a, ()> {
        Box::pin(async move {
            let _op = self.presence_state.ops().lock().await;
            let sends = window
                .into_iter()
                .zip(tokens)
                .filter_map(|((callers, target), token)| {
                    let active: Vec<Jid> = callers
                        .into_iter()
                        .filter(|(jid, recorded, generation)| {
                            self.presence_subscription_unchanged(
                                jid,
                                recorded,
                                *generation,
                                &target.addressee,
                                expected_generation,
                            )
                        })
                        .map(|(jid, _, _)| jid)
                        .collect();
                    (!active.is_empty()).then(|| {
                        let node = Presence::subscription_node_with_token(&target.addressee, token);
                        async move {
                            match self.send_node(node).await {
                                Ok(()) => {
                                    for caller in &active {
                                        self.record_walk_presence_target(
                                            caller,
                                            target.addressee.clone(),
                                            expected_generation,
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
        })
    }

    /// Batch-read the token for each resolved target: primary keys in one
    /// backend call, then legacy PN-row fallbacks for the misses in another.
    async fn presence_tokens(
        &self,
        entries: &[PresenceWalkEntry],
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
