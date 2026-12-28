//! Batches unknown-device users during offline sync for deferred usync.
//! WA Web: `OfflinePendingDeviceCache` + `doPendingDeviceSync()`.
//!
//! `MemoryReport.pending_device_sync` adds up queued offline users, online
//! refresh claims and retained cleanup records. Each collection deduplicates
//! by user independently. A user with a queued refresh and unfinished cleanup
//! contributes two entries. Offline claims remain counted until the flush
//! retires or requeues them.
//!
//! Offline work and unfinished cleanup survive an ordinary disconnect.
//! Online claims belong to one connection generation and binding epoch.
//! A retired task can only release its own claim, and queued offline work
//! never suppresses an online refresh.
//!
//! The offline queue is bound to one account identity, the own bare Jid
//! (PN server or LID server, so the same digit string under the other
//! server is a different account). Binding a different identity, including
//! losing the identity entirely, drops the queue and advances the binding
//! epoch. A flush carries the epoch and revision it took its entries
//! under. Only a requeue whose stored epoch and revision still match
//! and whose live identity still matches the stored account and
//! revision may put entries back, so work taken for one account can
//! never land in another account's queue or resurrect after terminal
//! shutdown, even if the identity later returns to the first account.
//! Ordinary reconnects keep the identity, revision, and epoch, so
//! their work carries over.
//!
//! A flush splits the offline set into bounded USync requests and requeues
//! unresolved users. The set itself has no cap. Repeated failures can grow
//! it as new users arrive, but retries for the same user share one entry.

use std::collections::{HashMap, HashSet};
use wacore_binary::Jid;

/// Cleanup owed by a device-list commit whose replacement roster is
/// already durable: companion sender-key/session removals and a raw-ID
/// identity reset that replanning from the committed roster can no
/// longer derive. Retained under the originating account binding and
/// drained before the next scoped refresh for the user may succeed,
/// so a failed deletion is retried as itself, not rediscovered.
#[derive(Clone)]
pub(crate) struct RetainedDeviceCleanup {
    pub(crate) user: Jid,
    /// `(device id, key index the removal was planned against)`.
    /// A reused id with a different key index is a different
    /// device incarnation; its cleanup must not be dropped just
    /// because the id is listed again.
    pub(crate) removals: Vec<(u16, Option<u32>)>,
    pub(crate) reset: Option<RetainedIdentityReset>,
    /// Registry invalidation still owed after the reset's Signal
    /// cleanup landed, carrying the consumed reset as evidence.
    /// Tracked apart from `reset` so a failed or cancelled
    /// invalidation is retained as itself instead of being dropped
    /// with the consumed reset, and so the retry can still tell the
    /// roster the invalidation was planned against from a successor
    /// roster that landed since.
    pub(crate) pending_registry_invalidation: Option<RetainedIdentityReset>,
    /// A drain currently owns this entry. It stays visible while in
    /// flight so a concurrent refresh cannot mistake cleanup in
    /// progress for cleanup completed; only the drain's settle
    /// removes or re-retains it.
    pub(crate) in_flight: bool,
}

#[derive(Clone)]
pub(crate) struct RetainedIdentityReset {
    /// Roster from before the reset; the retry needs its device list
    /// to know which companion state to clear.
    pub(crate) previous: wacore::store::traits::DeviceListRecord,
    /// Replacement roster the reset was planned with, when one was
    /// written. Seeing it on retry proves the reset's own commit
    /// landed, not that its cleanup finished; a roster matching
    /// neither side is a later update that supersedes the reset.
    pub(crate) replacement: Option<wacore::store::traits::DeviceListRecord>,
    pub(crate) invalidate_registry: bool,
}

#[derive(Default)]
struct PendingQueueState {
    offline: HashSet<Jid>,
    offline_in_flight: HashSet<Jid>,
    /// One claim per user, storing its `(connection generation,
    /// binding epoch)`. A claim from a newer generation replaces the
    /// stored one in place; a caller whose sampled generation has
    /// retired is rejected at admission, after the live generation
    /// is re-read under the lock, so it cannot overwrite the newer
    /// claim. A stale guard's removal checks both numbers before
    /// deleting, so it cannot release the newer claim.
    online: HashMap<Jid, (u64, u64)>,
    /// Account the offline queue was built under. `None` until an
    /// identified client queues work, and after terminal clearing.
    account: Option<Jid>,
    /// Ownership generation of the queue. Advances on every account
    /// rebinding and on terminal clearing. Flush requeues must carry the
    /// epoch they took their entries under.
    epoch: u64,
    /// Manager account revision the queue was last bound under. A
    /// managed A to B to A round trip advances the manager revision
    /// without any queue call, so the epoch alone cannot tell the
    /// second A binding from the first.
    account_revision: u64,
    /// Unfinished post-commit cleanup, one entry per user, bound to
    /// the same account and epoch as the offline queue. Cleared with
    /// the queue on rebind and terminal clearing: the state it would
    /// delete belongs to the old account's store.
    cleanup: Vec<RetainedDeviceCleanup>,
    /// First position of each cleanup user in `cleanup`. The vec
    /// keeps stored order for drains; this index turns the per-entry
    /// merge lookups in retain/settle from scans of the whole vec
    /// into one hash lookup each, so repeated failures over a large
    /// retained set stay linear per batch instead of quadratic.
    /// Rebuilt after settle removals shift positions. Settle can
    /// still push a second entry for a user whose first entry is in
    /// flight under another drain; the index keeps pointing at the
    /// first entry, and merges scan past it only in that case.
    cleanup_index: HashMap<Jid, usize>,
}

/// Push the removals `kept` does not have yet, in incoming order.
/// Small lists scan linearly; once the stored list grows, a set
/// keeps each merge linear in the sizes presented instead of their
/// product, which a removal re-retained on every failed flush
/// would otherwise pay per retry.
fn merge_removals(kept: &mut Vec<(u16, Option<u32>)>, incoming: Vec<(u16, Option<u32>)>) {
    if incoming.is_empty() {
        return;
    }
    if incoming.len() == 1 || kept.len() + incoming.len() <= 16 {
        for removal in incoming {
            if !kept.contains(&removal) {
                kept.push(removal);
            }
        }
        return;
    }
    let mut seen: HashSet<(u16, Option<u32>)> = kept.iter().copied().collect();
    for removal in incoming {
        if seen.insert(removal) {
            kept.push(removal);
        }
    }
}

/// Each `current_identity` callback runs under the queue mutex. Read only
/// the current snapshot and generation. Do not perform I/O or reenter this queue.
pub(crate) struct PendingDeviceSync {
    /// Sync lock: critical sections do set operations and cheap
    /// identity/binding checks only — no I/O, no callbacks into this
    /// queue, short holds.
    state: std::sync::Mutex<Option<Box<PendingQueueState>>>,
    /// Terminal seal, set under the lock by [`Self::clear_all`] even
    /// when no state was ever allocated. Admission checks it under the
    /// same lock, so work arriving after shutdown is rejected instead
    /// of resurrecting state a dead client will never flush.
    sealed: std::sync::atomic::AtomicBool,
    offline_flush_started: portable_atomic::AtomicU64,
}

enum OfflineTake<'a> {
    Claim(Option<&'a Jid>),
    #[cfg(test)]
    Unclaimed,
}

impl PendingDeviceSync {
    pub(crate) fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(None),
            sealed: std::sync::atomic::AtomicBool::new(false),
            offline_flush_started: portable_atomic::AtomicU64::new(0),
        }
    }

    pub(crate) fn mark_offline_flush_started(&self, generation: u64) {
        self.offline_flush_started.fetch_max(
            generation.saturating_add(1),
            portable_atomic::Ordering::Release,
        );
    }

    pub(crate) fn offline_flush_started(&self, generation: u64) -> bool {
        self.offline_flush_started
            .load(portable_atomic::Ordering::Acquire)
            == generation.saturating_add(1)
    }

    fn is_sealed(&self) -> bool {
        self.sealed.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Box<PendingQueueState>>> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Bind the queue to `current`. Any change of identity, including to
    /// or from no identity, drops queued work and advances the epoch so
    /// entries taken under the old binding can no longer be requeued.
    /// Returns the binding epoch after the bind.
    fn bind(state: &mut PendingQueueState, current: Option<&Jid>, current_revision: u64) -> u64 {
        if state.account.as_ref() != current || state.account_revision != current_revision {
            // Retire online claims even when their tasks still hold release
            // guards. The new epoch protects any replacement claim.
            *state = PendingQueueState {
                account: current.cloned(),
                account_revision: current_revision,
                epoch: state.epoch.saturating_add(1),
                ..Default::default()
            };
        }
        state.epoch
    }

    /// Queue a user for the next `doPendingDeviceSync`. Returns `true` if
    /// newly queued. Takes `&Jid` and clones only on a real insert, so the
    /// dedup path does no allocation.
    #[inline(never)]
    pub(crate) fn add_offline(
        &self,
        jid: &Jid,
        expected_account: Option<&Jid>,
        expected_revision: u64,
        current_identity: impl FnOnce() -> (Option<Jid>, u64),
    ) -> bool {
        let mut guard = self.lock();
        if self.is_sealed() {
            return false;
        }
        // Validate the originating account against the identity read
        // under the lock, before allocating, binding, or inserting. A
        // producer whose account moved while it waited for the lock is
        // rejected outright: its user is never assigned to the new
        // account, and work queued under the new account is untouched.
        // The revision half of the read catches an A to B to A round
        // trip that made no queue call while at B.
        let (current, current_revision) = current_identity();
        if current.as_ref() != expected_account || current_revision != expected_revision {
            return false;
        }
        let state = guard.get_or_insert_with(Box::default);
        Self::bind(state, current.as_ref(), current_revision);
        if state.offline.contains(jid) {
            false
        } else {
            state.offline.insert(jid.clone());
            true
        }
    }

    /// Claim a user for one online refresh on one connection under one
    /// binding. Returns the binding epoch when the claim was taken, `None`
    /// when a refresh for this user is already in flight under the same
    /// generation and binding, or when the caller's sampled generation
    /// has retired. The live generation is read under the lock through
    /// `current_identity`, alongside the account and revision, so a
    /// caller delayed between sampling its generation and taking the
    /// lock cannot overwrite a newer generation's claim. A queued
    /// offline entry never blocks a claim, and a claim from a previous
    /// connection or account never blocks the live generation's claim.
    #[inline(never)]
    pub(crate) fn add_online(
        &self,
        jid: &Jid,
        generation: u64,
        expected_account: Option<&Jid>,
        expected_revision: u64,
        current_identity: impl FnOnce() -> (Option<Jid>, u64, u64),
    ) -> Option<(u64, Option<Jid>, u64)> {
        let mut guard = self.lock();
        if self.is_sealed() {
            return None;
        }
        // Same originating-account validation as add_offline, before
        // allocating, binding, or inserting the claim. The generation
        // half of the read rejects a retired caller outright: checking
        // only the stored claim would still admit a delayed older
        // generation whenever no newer claim is stored yet.
        let (current, current_revision, live_generation) = current_identity();
        if current.as_ref() != expected_account
            || current_revision != expected_revision
            || generation != live_generation
        {
            return None;
        }
        let state = guard.get_or_insert_with(Box::default);
        let epoch = Self::bind(state, current.as_ref(), current_revision);
        match state.online.get(jid) {
            Some(&(existing_generation, existing_epoch))
                if existing_generation == generation && existing_epoch == epoch =>
            {
                None
            }
            _ => {
                state.online.insert(jid.clone(), (generation, epoch));
                Some((epoch, current, current_revision))
            }
        }
    }

    /// Release one online claim. A guard removes only its own stored
    /// `(generation, epoch)` claim for the user, never a claim a later
    /// connection or account took for the same user.
    pub(crate) fn remove_online(&self, jid: &Jid, generation: u64, epoch: u64) {
        let mut guard = self.lock();
        if let Some(state) = guard.as_mut() {
            if state.online.get(jid) == Some(&(generation, epoch)) {
                state.online.remove(jid);
            }
            crate::client::release_after_burst_map(&mut state.online);
        }
    }

    /// Whether `epoch` is still the live binding epoch. The client also
    /// compares the epoch's account against the current device identity,
    /// because a bare identity change advances no epoch until the next
    /// bind. Refresh tasks check both before invalidating or querying, so
    /// work claimed under one account never runs against a replacement.
    pub(crate) fn epoch_current(&self, epoch: u64) -> bool {
        let guard = self.lock();
        match guard.as_deref() {
            Some(state) => state.epoch == epoch,
            None => false,
        }
    }

    /// The queued account and epoch, without allocating state. `None`
    /// when no state exists or the queue is empty. Lets a flush bind
    /// its scope before taking, against the binding the entries were
    /// actually queued under.
    #[inline(never)]
    pub(crate) fn queued_binding(&self) -> Option<(Option<Jid>, u64, u64)> {
        let guard = self.lock();
        match guard.as_deref() {
            Some(state) if !state.offline.is_empty() => {
                Some((state.account.clone(), state.epoch, state.account_revision))
            }
            _ => None,
        }
    }

    /// Take queued entries only if the queue is still bound to
    /// `expected_account` at `expected_epoch` and that account is still
    /// the device identity. On any expected mismatch nothing is
    /// touched: a newer binding owns the queue. After a matching peek,
    /// the identity is read under the lock through `current_identity`;
    /// if the device truly changed since queueing, the queued work is
    /// discarded through the one [`Self::bind`] path and nothing is
    /// taken.
    #[inline(never)]
    #[cfg(test)]
    pub(crate) fn take_offline_scoped(
        &self,
        expected_account: Option<&Jid>,
        expected_epoch: u64,
        expected_revision: u64,
        current_identity: impl FnOnce() -> (Option<Jid>, u64),
    ) -> Option<Vec<Jid>> {
        self.take_offline_work(
            expected_account,
            expected_epoch,
            expected_revision,
            OfflineTake::Unclaimed,
            current_identity,
        )
    }

    pub(crate) fn claim_offline_scoped(
        &self,
        expected_account: Option<&Jid>,
        expected_epoch: u64,
        expected_revision: u64,
        only: Option<&Jid>,
        current_identity: impl FnOnce() -> (Option<Jid>, u64),
    ) -> Option<Vec<Jid>> {
        self.take_offline_work(
            expected_account,
            expected_epoch,
            expected_revision,
            OfflineTake::Claim(only),
            current_identity,
        )
    }

    fn take_offline_work(
        &self,
        expected_account: Option<&Jid>,
        expected_epoch: u64,
        expected_revision: u64,
        mode: OfflineTake<'_>,
        current_identity: impl FnOnce() -> (Option<Jid>, u64),
    ) -> Option<Vec<Jid>> {
        let mut guard = self.lock();
        let state = guard.as_mut()?;
        if state.account.as_ref() != expected_account
            || state.epoch != expected_epoch
            || state.account_revision != expected_revision
        {
            return None;
        }
        let (current, current_revision) = current_identity();
        if expected_account != current.as_ref() || expected_revision != current_revision {
            Self::bind(state, current.as_ref(), current_revision);
            return None;
        }
        let work: Vec<_> = match mode {
            OfflineTake::Claim(Some(user)) if state.offline_in_flight.contains(user) => Vec::new(),
            OfflineTake::Claim(Some(user)) => state.offline.take(user).into_iter().collect(),
            OfflineTake::Claim(None) if state.offline_in_flight.is_empty() => {
                std::mem::take(&mut state.offline).into_iter().collect()
            }
            OfflineTake::Claim(None) => state
                .offline
                .extract_if(|user| !state.offline_in_flight.contains(user))
                .collect(),
            #[cfg(test)]
            OfflineTake::Unclaimed => {
                return Some(std::mem::take(&mut state.offline).into_iter().collect());
            }
        };
        crate::client::release_after_burst(&mut state.offline);
        state.offline_in_flight.extend(work.iter().cloned());
        Some(work)
    }

    pub(crate) fn complete_offline_chunk(
        &self,
        requested: &[Jid],
        resolved: &HashSet<Jid>,
        epoch: u64,
        revision: u64,
    ) -> Vec<Jid> {
        let mut guard = self.lock();
        let mut followups = Vec::new();
        if let Some(state) = guard.as_mut()
            && state.epoch == epoch
            && state.account_revision == revision
        {
            for user in requested.iter().filter(|user| resolved.contains(*user)) {
                state.offline_in_flight.remove(user);
                if state.offline.contains(user) {
                    followups.push(user.clone());
                }
            }
            crate::client::release_after_burst(&mut state.offline_in_flight);
        }
        followups
    }

    #[cfg(test)]
    pub(crate) fn has_allocated_state(&self) -> bool {
        self.lock().is_some()
    }

    #[cfg(test)]
    pub(crate) fn current_epoch_for_test(&self) -> u64 {
        match self.lock().as_deref() {
            Some(state) => state.epoch,
            None => 0,
        }
    }

    /// Test-only membership across both entry kinds. Production paths
    /// check their own set, because queued work and in-flight claims have
    /// different lifetimes.
    #[cfg(test)]
    pub(crate) fn contains_for_test(&self, jid: &Jid) -> bool {
        let guard = self.lock();
        match guard.as_deref() {
            Some(state) => state.offline.contains(jid) || state.online.contains_key(jid),
            None => false,
        }
    }

    /// Return entries a failed or cancelled flush already took. Entries
    /// carrying a stale binding are dropped: their account was rebound or
    /// the client shut down while the flush ran, so putting them back
    /// would queue one account's users under another, or resurrect work
    /// after terminal clearing.
    ///
    /// The stored binding alone cannot prove the flush is still live.
    /// The paired identity can move (including an A to B to A round
    /// trip) while a flush holds its entries and before any queue
    /// call rebinds the stored state, so the epoch and revision the
    /// flush carries can still match the stored copies after the
    /// account moved. Like [`Self::take_offline_scoped`], this reads
    /// the live identity under the lock and accepts the entries only
    /// when the stored epoch and revision still match the flush and
    /// the live account and revision still match the stored binding
    /// (the epoch match pins the stored account to the flush binding,
    /// since every rebind advances it). A mismatch drops the held
    /// entries without rebinding: the queue, whatever binding it now
    /// holds, is left for the next admission or take to bind on its
    /// own path, so a retiring flush cannot clear a replacement
    /// binding's work or wake a replacement connection over dropped
    /// work.
    /// Returns the contacts queued again while the flush held their claim.
    /// `None` means the binding retired and the entries were dropped.
    #[inline(never)]
    pub(crate) fn requeue_offline(
        &self,
        jids: &[Jid],
        epoch: u64,
        revision: u64,
        current_identity: impl FnOnce() -> (Option<Jid>, u64),
    ) -> Option<Vec<Jid>> {
        let mut guard = self.lock();
        if self.is_sealed() {
            return None;
        }
        let state = guard.as_mut()?;
        if state.epoch != epoch || state.account_revision != revision {
            return None;
        }
        // The cached binding alone is not proof the account still
        // stands: a paired-identity change during the flush advances
        // no queue state until the next bind. Validate the live
        // identity like admission does, so a retiring flush cannot
        // report work requeued under a dead binding.
        let (current, current_revision) = current_identity();
        if state.account != current || current_revision != revision {
            return None;
        }
        let mut came_after_claim = Vec::new();
        for jid in jids {
            state.offline_in_flight.remove(jid);
            if !state.offline.insert(jid.clone()) {
                came_after_claim.push(jid.clone());
            }
        }
        crate::client::release_after_burst(&mut state.offline_in_flight);
        Some(came_after_claim)
    }

    /// Retain unfinished post-commit cleanup under its originating
    /// binding and queue each user for the next flush, which drains
    /// the cleanup before it may retire the user. A producer whose
    /// account moved is rejected like [`Self::add_offline`]: its
    /// cleanup belongs to the old account's store. Entries for a user
    /// merge, so repeated failures keep one record per user.
    #[inline(never)]
    pub(crate) fn retain_cleanup(
        &self,
        entries: Vec<RetainedDeviceCleanup>,
        expected_account: Option<&Jid>,
        expected_revision: u64,
        current_identity: impl FnOnce() -> (Option<Jid>, u64),
    ) -> bool {
        if entries.is_empty() {
            return true;
        }
        let mut guard = self.lock();
        if self.is_sealed() {
            return false;
        }
        let (current, current_revision) = current_identity();
        if current.as_ref() != expected_account || current_revision != expected_revision {
            return false;
        }
        let state = guard.get_or_insert_with(Box::default);
        Self::bind(state, current.as_ref(), current_revision);
        for entry in entries {
            state.offline.insert(entry.user.clone());
            match state.cleanup_index.get(&entry.user).copied() {
                Some(position) => {
                    let kept = &mut state.cleanup[position];
                    debug_assert_eq!(kept.user, entry.user, "cleanup index desync");
                    Self::merge_cleanup_entry(kept, entry);
                }
                None => {
                    state
                        .cleanup_index
                        .insert(entry.user.clone(), state.cleanup.len());
                    state.cleanup.push(entry);
                }
            }
        }
        true
    }

    /// Rebuild `cleanup_index` from `cleanup` after removals shifted
    /// positions. First position per user wins, matching the merge
    /// scan this index replaces.
    fn rebuild_cleanup_index(state: &mut PendingQueueState) {
        state.cleanup_index.clear();
        for (position, entry) in state.cleanup.iter().enumerate() {
            state
                .cleanup_index
                .entry(entry.user.clone())
                .or_insert(position);
        }
    }

    /// Merge `entry` into the retained record for the same user:
    /// removals dedup in stored order, and a present reset or
    /// registry invalidation replaces the stored one. Shared by
    /// retain and settle re-retention so the two cannot drift.
    fn merge_cleanup_entry(kept: &mut RetainedDeviceCleanup, entry: RetainedDeviceCleanup) {
        merge_removals(&mut kept.removals, entry.removals);
        if entry.reset.is_some() {
            kept.reset = entry.reset;
        }
        if entry.pending_registry_invalidation.is_some() {
            kept.pending_registry_invalidation = entry.pending_registry_invalidation;
        }
    }

    /// Take retained cleanup for `users` only while the queue is still
    /// bound to the caller's account, epoch, and revision. A mismatch
    /// leaves the entries for their own binding's flush; the rebind
    /// that supersedes them clears them with the queue.
    /// Whether cleanup is retained for any of `users` under exactly
    /// this binding, without removing it. Lets a drain skip the
    /// maintenance/registry waits when nothing is owed, and take the
    /// work only once those waits are done. `users` is the alias
    /// index the caller already built for this drain, passed to all
    /// three cleanup operations so membership stays a set lookup
    /// instead of a scan of the user list per retained entry. The
    /// retained entries keep their stored order in every operation;
    /// only membership consults the set.
    #[inline(never)]
    pub(crate) fn has_cleanup(
        &self,
        users: &HashSet<Jid>,
        expected_account: Option<&Jid>,
        expected_epoch: u64,
        expected_revision: u64,
    ) -> bool {
        let guard = self.lock();
        let Some(state) = guard.as_ref() else {
            return false;
        };
        state.account.as_ref() == expected_account
            && state.epoch == expected_epoch
            && state.account_revision == expected_revision
            && state
                .cleanup
                .iter()
                .any(|entry| users.contains(&entry.user))
    }

    /// Begin draining retained cleanup for `users` under exactly
    /// this binding. Entries stay in place marked in flight: a
    /// concurrent refresh still sees the debt (and its publication
    /// recheck fails) until [`Self::settle_cleanup`] removes the
    /// finished work or re-retains the remainder. An entry already
    /// in flight is not handed out twice.
    #[inline(never)]
    pub(crate) fn begin_cleanup(
        &self,
        users: &HashSet<Jid>,
        expected_account: Option<&Jid>,
        expected_epoch: u64,
        expected_revision: u64,
    ) -> Vec<RetainedDeviceCleanup> {
        let mut guard = self.lock();
        let Some(state) = guard.as_mut() else {
            return Vec::new();
        };
        if state.account.as_ref() != expected_account
            || state.epoch != expected_epoch
            || state.account_revision != expected_revision
        {
            return Vec::new();
        }
        let mut taken = Vec::new();
        for entry in &mut state.cleanup {
            if !entry.in_flight && users.contains(&entry.user) {
                entry.in_flight = true;
                taken.push(entry.clone());
            }
        }
        taken
    }

    /// Settle a drain begun by [`Self::begin_cleanup`]: remove the
    /// in-flight entries for `users`, then merge the unfinished
    /// remainder back as retained work under the same binding. If
    /// the account moved meanwhile the remainder belongs to the old
    /// account's store and is dropped with its in-flight markers,
    /// exactly like a rejected [`Self::retain_cleanup`].
    #[inline(never)]
    pub(crate) fn settle_cleanup(
        &self,
        users: &HashSet<Jid>,
        remaining: Vec<RetainedDeviceCleanup>,
        expected_account: Option<&Jid>,
        expected_epoch: u64,
        expected_revision: u64,
        current_identity: impl FnOnce() -> (Option<Jid>, u64),
    ) {
        let mut guard = self.lock();
        let Some(state) = guard.as_mut() else {
            return;
        };
        if state.account.as_ref() != expected_account
            || state.epoch != expected_epoch
            || state.account_revision != expected_revision
        {
            return;
        }
        state
            .cleanup
            .retain(|entry| !(entry.in_flight && users.contains(&entry.user)));
        if state.cleanup.is_empty() && remaining.is_empty() {
            state.cleanup = Vec::new();
            state.cleanup_index = HashMap::new();
            return;
        }
        Self::rebuild_cleanup_index(state);
        if self.is_sealed() {
            return;
        }
        let (current, current_revision) = current_identity();
        if current.as_ref() != expected_account || current_revision != expected_revision {
            return;
        }
        for mut entry in remaining {
            entry.in_flight = false;
            state.offline.insert(entry.user.clone());
            // The merge target is the first entry for the user that
            // is not in flight. The index points at the first entry
            // overall; only when that entry is in flight under
            // another drain does the scan for a later duplicate run.
            let target = match state.cleanup_index.get(&entry.user).copied() {
                Some(position) if !state.cleanup[position].in_flight => Some(position),
                Some(_) => state
                    .cleanup
                    .iter()
                    .position(|kept| kept.user == entry.user && !kept.in_flight),
                None => None,
            };
            match target {
                Some(position) => {
                    let kept = &mut state.cleanup[position];
                    debug_assert_eq!(kept.user, entry.user, "cleanup index desync");
                    Self::merge_cleanup_entry(kept, entry);
                }
                None => {
                    let position = state.cleanup.len();
                    state
                        .cleanup_index
                        .entry(entry.user.clone())
                        .or_insert(position);
                    state.cleanup.push(entry);
                }
            }
        }
    }

    /// Run `admit` under the queue lock while `epoch` is still the
    /// live binding epoch. Send admission fences its final account
    /// check and nonblocking queue insertion inside this section, so
    /// a bind or terminal clear (which advance the epoch under the
    /// same lock) linearizes wholly before or after the insertion.
    pub(crate) fn admit_under_epoch<T>(&self, epoch: u64, admit: impl FnOnce() -> T) -> Option<T> {
        let guard = self.lock();
        if self.is_sealed() {
            return None;
        }
        match guard.as_deref() {
            Some(state) if state.epoch == epoch => Some(admit()),
            _ => None,
        }
    }

    /// Release every online claim. Ordinary disconnect does this and
    /// nothing more: queued offline work belongs to the next flush, not to
    /// the connection that just ended.
    pub(crate) fn clear_online(&self) {
        let mut guard = self.lock();
        if let Some(state) = guard.as_mut() {
            state.online.clear();
            crate::client::release_after_burst_map(&mut state.online);
        }
    }

    /// Drop everything, queue included, and advance the epoch so no
    /// in-flight flush can requeue into the cleared state. Terminal paths
    /// only (shutdown, which logout ends in): no next connection will
    /// flush this queue.
    pub(crate) fn clear_all(&self) {
        let mut guard = self.lock();
        self.sealed.store(true, std::sync::atomic::Ordering::SeqCst);
        // Terminal: drop the whole state so burst-sized tables are
        // released instead of retained for the process lifetime.
        // Admission checks the seal first, so no state can resurrect.
        *guard = None;
    }

    /// Total queued work, in-flight claims and cleanup records.
    pub(crate) fn len(&self) -> usize {
        let guard = self.lock();
        match guard.as_deref() {
            Some(state) => {
                state.offline.len()
                    + state.offline_in_flight.len()
                    + state.online.len()
                    + state.cleanup.len()
            }
            None => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovered_contact_does_not_take_other_work_or_duplicate_an_active_claim() {
        let queue = PendingDeviceSync::new();
        let recovered = Jid::lid("111111111111111");
        let other = Jid::lid("111111111111112");
        let identity = || (None, 0);
        assert!(queue.add_offline(&recovered, None, 0, identity));
        assert!(queue.add_offline(&other, None, 0, identity));
        assert!(!queue.offline_flush_started(7));
        queue.mark_offline_flush_started(7);
        assert!(queue.offline_flush_started(7));
        assert!(!queue.offline_flush_started(8));
        let (_, epoch, revision) = queue.queued_binding().unwrap();
        let late = queue
            .claim_offline_scoped(None, epoch, revision, Some(&recovered), identity)
            .unwrap();
        assert_eq!(late.as_slice(), std::slice::from_ref(&recovered));
        assert!(queue.add_offline(&recovered, None, revision, identity));
        assert!(!queue.add_offline(&recovered, None, revision, identity));
        assert_eq!(
            queue
                .claim_offline_scoped(None, epoch, revision, None, identity)
                .unwrap()
                .as_slice(),
            std::slice::from_ref(&other)
        );
        assert!(
            queue
                .complete_offline_chunk(
                    std::slice::from_ref(&other),
                    &HashSet::from([other.clone()]),
                    epoch,
                    revision,
                )
                .is_empty()
        );
        let followups = queue.complete_offline_chunk(
            &late,
            &HashSet::from([recovered.clone()]),
            epoch,
            revision,
        );
        assert_eq!(followups.as_slice(), std::slice::from_ref(&recovered));
        assert_eq!(
            queue
                .claim_offline_scoped(None, epoch, revision, Some(&recovered), identity)
                .unwrap(),
            [recovered]
        );
    }

    #[test]
    fn draining_a_large_offline_set_releases_capacity_while_a_contact_is_claimed() {
        let queue = PendingDeviceSync::new();
        let held = Jid::lid("111111111111111");
        let identity = || (None, 0);
        queue.add_offline(&held, None, 0, identity);
        let (_, epoch, revision) = queue.queued_binding().unwrap();
        queue
            .claim_offline_scoped(None, epoch, revision, Some(&held), identity)
            .unwrap();
        for n in 0..256 {
            queue.add_offline(&Jid::lid(format!("11111111112{n:04}")), None, 0, identity);
        }
        assert!(queue.lock().as_ref().unwrap().offline.capacity() >= 256);
        assert_eq!(
            queue
                .claim_offline_scoped(None, epoch, revision, None, identity)
                .unwrap()
                .len(),
            256
        );
        assert_eq!(queue.lock().as_ref().unwrap().offline.capacity(), 0);
    }

    #[test]
    fn stale_scoped_take_preserves_newer_binding_entries() {
        let pending = PendingDeviceSync::new();
        let account_a = Jid::pn("12025550801");
        let account_b = Jid::pn("12025550802");
        let user_a = Jid::pn("12025550811");
        let user_b = Jid::pn("12025550812");
        assert!(pending.add_offline(&user_a, Some(&account_a), 0, || (
            Some(account_a.clone()),
            0
        )));
        let (queued_account, epoch_a, revision_a) =
            pending.queued_binding().expect("queued under A");
        assert_eq!(queued_account.as_ref(), Some(&account_a));

        // B replaces the binding and queues its own work.
        assert!(pending.add_offline(&user_b, Some(&account_b), 0, || (
            Some(account_b.clone()),
            0
        )));

        // The stale A take must not bind back or destroy B's entries. The
        // identity closure reads the authoritative device identity (B
        // now) under the lock, exactly what a production flush passes
        // after B replaced the binding.
        assert!(
            pending
                .take_offline_scoped(queued_account.as_ref(), epoch_a, revision_a, || (
                    Some(account_b.clone()),
                    0
                ))
                .is_none()
        );
        let (kept_account, _epoch_b, _revision_b) =
            pending.queued_binding().expect("B still queued");
        assert_eq!(kept_account.as_ref(), Some(&account_b));
        assert!(pending.contains_for_test(&user_b));
        assert!(!pending.contains_for_test(&user_a));
    }

    #[test]
    fn scoped_take_discards_when_device_truly_changed() {
        let pending = PendingDeviceSync::new();
        let account_a = Jid::pn("12025550801");
        let account_b = Jid::pn("12025550802");
        let user = Jid::pn("12025550811");
        assert!(pending.add_offline(&user, Some(&account_a), 0, || (Some(account_a.clone()), 0)));
        let (queued_account, epoch_a, revision_a) =
            pending.queued_binding().expect("queued under A");

        assert!(
            pending
                .take_offline_scoped(queued_account.as_ref(), epoch_a, revision_a, || (
                    Some(account_b.clone()),
                    0
                ))
                .is_none()
        );
        assert!(
            pending.queued_binding().is_none(),
            "work queued under the old device is discarded"
        );

        assert!(pending.add_offline(&user, Some(&account_b), 0, || (Some(account_b.clone()), 0)));
        let (new_account, epoch_b, revision_b) = pending.queued_binding().expect("queued under B");
        let taken = pending
            .take_offline_scoped(new_account.as_ref(), epoch_b, revision_b, || {
                (Some(account_b.clone()), 0)
            })
            .expect("current binding takes its entries");
        assert_eq!(taken, vec![user]);
    }

    #[test]
    fn queued_binding_on_empty_allocates_no_state() {
        let pending = PendingDeviceSync::new();
        assert!(pending.queued_binding().is_none());
        assert!(!pending.has_allocated_state());
        assert!(
            pending
                .take_offline_scoped(None, 0, 0, || (None, 0))
                .is_none()
        );
        assert!(!pending.has_allocated_state());
    }
    #[test]
    fn sealed_queue_rejects_adds_and_requeues_without_allocating() {
        let pending = PendingDeviceSync::new();
        let account = Jid::pn("12025550801");
        let user = Jid::pn("12025550811");
        pending.clear_all();

        assert!(!pending.add_offline(&user, Some(&account), 0, || (Some(account.clone()), 0)));
        assert!(
            pending
                .add_online(&user, 7, Some(&account), 0, || (
                    Some(account.clone()),
                    0,
                    7
                ))
                .is_none()
        );
        assert!(
            pending
                .requeue_offline(std::slice::from_ref(&user), 0, 0, || {
                    (Some(account.clone()), 0)
                })
                .is_none()
        );
        assert_eq!(pending.len(), 0);
        assert!(
            !pending.has_allocated_state(),
            "sealed admission allocates no state"
        );
    }

    #[test]
    fn stale_add_offline_rejected_before_bind_or_insert() {
        let pending = PendingDeviceSync::new();
        let account_a = Jid::pn("12025550801");
        let account_b = Jid::pn("12025550802");
        let user_a = Jid::pn("12025550811");
        let user_b = Jid::pn("12025550812");
        assert!(pending.add_offline(&user_b, Some(&account_b), 0, || (
            Some(account_b.clone()),
            0
        )));

        // Producer originated under A; the locked read says B now.
        assert!(!pending.add_offline(&user_a, Some(&account_a), 0, || (
            Some(account_b.clone()),
            0
        )));
        let (kept, _epoch, _revision) = pending.queued_binding().expect("B still queued");
        assert_eq!(kept, Some(account_b.clone()));
        assert!(pending.contains_for_test(&user_b));
        assert!(!pending.contains_for_test(&user_a));

        let fresh = PendingDeviceSync::new();
        assert!(!fresh.add_offline(&user_a, Some(&account_a), 0, || (
            Some(account_b.clone()),
            0
        )));
        assert!(
            !fresh.has_allocated_state(),
            "rejected producer allocates no state"
        );
    }

    #[test]
    fn stale_add_online_rejected_before_bind_or_insert() {
        let pending = PendingDeviceSync::new();
        let account_a = Jid::pn("12025550801");
        let account_b = Jid::pn("12025550802");
        let user_a = Jid::pn("12025550811");
        let user_b = Jid::pn("12025550812");
        assert!(pending.add_offline(&user_b, Some(&account_b), 0, || (
            Some(account_b.clone()),
            0
        )));

        assert!(
            pending
                .add_online(&user_a, 7, Some(&account_a), 0, || (
                    Some(account_b.clone()),
                    0,
                    7
                ))
                .is_none()
        );
        assert!(!pending.contains_for_test(&user_a));
        assert!(pending.contains_for_test(&user_b));

        let fresh = PendingDeviceSync::new();
        assert!(
            fresh
                .add_online(&user_a, 7, Some(&account_a), 0, || (
                    Some(account_b.clone()),
                    0,
                    7
                ))
                .is_none()
        );
        assert!(
            !fresh.has_allocated_state(),
            "rejected claim allocates no state"
        );
    }

    #[test]
    fn rebind_retires_online_claims_before_old_guards_drop() {
        let queue = PendingDeviceSync::new();
        let first = Jid::pn("12025550801");
        let second = Jid::pn("12025550802");
        let user = Jid::pn("12025550811");
        let queued = Jid::pn("12025550812");
        let claim = |account: &Jid, revision| {
            queue.add_online(&user, 7, Some(account), revision, || {
                (Some(account.clone()), revision, 7)
            })
        };
        let (old_epoch, ..) = claim(&first, 1).unwrap();
        assert!(queue.add_offline(&queued, Some(&second), 1, || (Some(second.clone()), 1)));
        assert!(!queue.contains_for_test(&user));
        assert_eq!(queue.len(), 1);

        let (new_epoch, ..) = claim(&second, 1).unwrap();
        queue.remove_online(&user, 7, old_epoch);
        assert!(claim(&second, 1).is_none());
        assert_eq!(queue.len(), 2);

        assert!(queue.add_offline(&queued, Some(&second), 2, || (Some(second.clone()), 2)));
        assert_eq!(queue.len(), 1);
        assert!(claim(&second, 2).is_some());
        queue.remove_online(&user, 7, new_epoch);
        assert!(claim(&second, 2).is_none());
    }

    /// A caller delayed between sampling generation 7 and taking the
    /// queue lock must not overwrite generation 8's claim after the
    /// live generation moved. Admission re-reads the live generation
    /// under the lock, so the retired caller is rejected outright;
    /// ownership probes (duplicate 8 still coalesced) prove the
    /// stored claim stayed with 8 throughout.
    #[test]
    fn retired_generation_cannot_overwrite_newer_online_claim() {
        let pending = PendingDeviceSync::new();
        let account = Jid::pn("12025550801");
        let user = Jid::pn("12025550811");

        let (epoch7, _, _) = pending
            .add_online(&user, 7, Some(&account), 0, || {
                (Some(account.clone()), 0, 7)
            })
            .expect("generation 7 claims");
        let (epoch8, _, _) = pending
            .add_online(&user, 8, Some(&account), 0, || {
                (Some(account.clone()), 0, 8)
            })
            .expect("generation 8 claims under the same binding");
        assert_eq!(epoch7, epoch8);
        assert!(
            pending
                .add_online(&user, 8, Some(&account), 0, || {
                    (Some(account.clone()), 0, 8)
                })
                .is_none(),
            "duplicate generation 8 is coalesced"
        );
        assert!(
            pending
                .add_online(&user, 7, Some(&account), 0, || {
                    (Some(account.clone()), 0, 8)
                })
                .is_none(),
            "retired generation 7 is rejected at admission"
        );
        assert!(
            pending
                .add_online(&user, 8, Some(&account), 0, || {
                    (Some(account.clone()), 0, 8)
                })
                .is_none(),
            "generation 8 still owns the claim after the delayed caller"
        );
        pending.remove_online(&user, 7, epoch8);
        assert!(
            pending
                .add_online(&user, 8, Some(&account), 0, || {
                    (Some(account.clone()), 0, 8)
                })
                .is_none(),
            "stale generation 7 release does not delete generation 8"
        );
        assert_eq!(pending.len(), 1);
        pending.remove_online(&user, 8, epoch8);
        assert_eq!(pending.len(), 0);
        assert!(
            pending
                .add_online(&user, 8, Some(&account), 0, || {
                    (Some(account.clone()), 0, 8)
                })
                .is_some(),
            "current release emptied the claim"
        );
    }

    /// A managed A to B to A round trip advances the manager revision
    /// twice without any queue call at B. The account reads A again,
    /// but the revision moved, so the old binding must not act.
    #[test]
    fn aba_account_round_trip_invalidates_old_binding_without_queue_call() {
        let pending = PendingDeviceSync::new();
        let account_a = Jid::pn("12025550801");
        let user = Jid::pn("12025550811");
        assert!(pending.add_offline(&user, Some(&account_a), 0, || (Some(account_a.clone()), 0)));
        let (queued_account, epoch_a, revision_a) =
            pending.queued_binding().expect("queued under A");
        assert_eq!(revision_a, 0);

        // No queue call happened at B or on the way back. The take for
        // the stale A binding observes the moved revision under the
        // lock and discards through the bind path.
        assert!(
            pending
                .take_offline_scoped(queued_account.as_ref(), epoch_a, revision_a, || {
                    (Some(account_a.clone()), 2)
                })
                .is_none()
        );
        assert!(
            pending.queued_binding().is_none(),
            "work queued under the first A binding is discarded"
        );

        // A requeue carrying the old epoch and revision is rejected.
        assert!(
            pending
                .requeue_offline(std::slice::from_ref(&user), epoch_a, revision_a, || (
                    Some(account_a.clone()),
                    2
                ))
                .is_none()
        );
        assert_eq!(pending.len(), 0);

        // A producer that originated under the first binding is
        // rejected outright when the locked read shows the moved
        // revision, even though the account matches again.
        assert!(
            !pending.add_offline(&user, Some(&account_a), revision_a, || (
                Some(account_a.clone()),
                2
            ))
        );
        assert_eq!(pending.len(), 0);

        // Stable-account control: same account and revision takes.
        assert!(pending.add_offline(&user, Some(&account_a), 2, || (Some(account_a.clone()), 2)));
        let (account_now, epoch_now, revision_now) =
            pending.queued_binding().expect("queued under A again");
        let taken = pending
            .take_offline_scoped(account_now.as_ref(), epoch_now, revision_now, || {
                (Some(account_a.clone()), 2)
            })
            .expect("current binding takes its entries");
        assert_eq!(taken, vec![user]);
    }

    #[test]
    fn retained_cleanup_merges_takes_and_clears_on_rebind() {
        let pending = PendingDeviceSync::new();
        let account_a = Jid::pn("12025550821");
        let account_b = Jid::pn("12025550822");
        let user = Jid::pn("12025550831");
        let entry = |removals: Vec<(u16, Option<u32>)>| RetainedDeviceCleanup {
            user: user.clone(),
            removals,
            reset: None,
            pending_registry_invalidation: None,
            in_flight: false,
        };
        assert!(
            pending.retain_cleanup(vec![entry(vec![(7, None)])], Some(&account_a), 0, || {
                (Some(account_a.clone()), 0)
            })
        );
        // Repeated failure merges into one record and queues the user once.
        assert!(pending.retain_cleanup(
            vec![entry(vec![(7, None), (8, None)])],
            Some(&account_a),
            0,
            || { (Some(account_a.clone()), 0) }
        ));
        assert_eq!(pending.len(), 2, "one queued user plus one cleanup record");
        let (_, epoch, revision) = pending.queued_binding().expect("user queued by retain");
        let user_set = HashSet::from([user.clone()]);

        // A take under a foreign binding leaves the entry in place.
        assert!(
            pending
                .begin_cleanup(&user_set, Some(&account_b), epoch, revision)
                .is_empty()
        );
        let taken = pending.begin_cleanup(&user_set, Some(&account_a), epoch, revision);
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].removals, vec![(7, None), (8, None)]);
        // In flight stays visible and is not handed out twice; a
        // concurrent refresh must not read it as completed cleanup.
        assert!(pending.has_cleanup(&user_set, Some(&account_a), epoch, revision));
        assert!(
            pending
                .begin_cleanup(&user_set, Some(&account_a), epoch, revision)
                .is_empty()
        );
        // Settling with a remainder re-retains exactly the remainder.
        pending.settle_cleanup(
            &user_set,
            vec![entry(vec![(8, None)])],
            Some(&account_a),
            epoch,
            revision,
            || (Some(account_a.clone()), 0),
        );
        let retaken = pending.begin_cleanup(&user_set, Some(&account_a), epoch, revision);
        assert_eq!(retaken.len(), 1);
        assert_eq!(retaken[0].removals, vec![(8, None)]);
        pending.settle_cleanup(
            &user_set,
            Vec::new(),
            Some(&account_a),
            epoch,
            revision,
            || (Some(account_a.clone()), 0),
        );
        assert!(!pending.has_cleanup(&user_set, Some(&account_a), epoch, revision));

        // Rebinding to another account drops retained cleanup with the queue.
        assert!(
            pending.retain_cleanup(vec![entry(vec![(9, None)])], Some(&account_a), 0, || {
                (Some(account_a.clone()), 0)
            })
        );
        assert!(pending.add_offline(&user, Some(&account_b), 0, || {
            (Some(account_b.clone()), 0)
        }));
        let (_, epoch_b, revision_b) = pending.queued_binding().expect("queued under B");
        assert!(
            pending
                .begin_cleanup(&user_set, Some(&account_b), epoch_b, revision_b)
                .is_empty(),
            "cleanup from the previous account does not survive the rebind"
        );

        // A producer whose account already moved is rejected outright.
        assert!(!pending.retain_cleanup(
            vec![entry(vec![(10, None)])],
            Some(&account_a),
            0,
            || { (Some(account_b.clone()), 0) }
        ));
    }

    #[test]
    fn cleanup_index_preserves_entry_order_and_empty_set_allocates_nothing() {
        // Empty index on a fresh queue: no state is allocated by any
        // of the three operations.
        let fresh = PendingDeviceSync::new();
        let account = Jid::pn("12025550861");
        let empty: HashSet<Jid> = HashSet::new();
        assert!(!fresh.has_cleanup(&empty, Some(&account), 0, 0));
        assert!(fresh.begin_cleanup(&empty, Some(&account), 0, 0).is_empty());
        fresh.settle_cleanup(&empty, Vec::new(), Some(&account), 0, 0, || {
            (Some(account.clone()), 0)
        });
        assert!(!fresh.has_allocated_state());

        // Entries begin in retained order regardless of set order.
        let pending = PendingDeviceSync::new();
        let users: Vec<Jid> = (0..3).map(|n| Jid::pn(format!("1202555087{n}"))).collect();
        let entries: Vec<RetainedDeviceCleanup> = users
            .iter()
            .enumerate()
            .map(|(n, user)| RetainedDeviceCleanup {
                user: user.clone(),
                removals: vec![(n as u16, None)],
                reset: None,
                pending_registry_invalidation: None,
                in_flight: false,
            })
            .collect();
        assert!(pending.retain_cleanup(entries, Some(&account), 0, || {
            (Some(account.clone()), 0)
        }));
        let (_, epoch, revision) = pending.queued_binding().expect("queued by retain");
        let mut reversed: HashSet<Jid> = HashSet::new();
        for user in users.iter().rev() {
            reversed.insert(user.clone());
        }
        assert!(pending.has_cleanup(&reversed, Some(&account), epoch, revision));
        let taken = pending.begin_cleanup(&reversed, Some(&account), epoch, revision);
        let taken_users: Vec<Jid> = taken.iter().map(|entry| entry.user.clone()).collect();
        assert_eq!(
            taken_users, users,
            "begin follows retained order, not set order"
        );

        // Settling with only the middle remainder keeps exactly it,
        // still ahead of nothing else, and a second begin sees it.
        let middle = taken[1].clone();
        pending.settle_cleanup(
            &reversed,
            vec![middle],
            Some(&account),
            epoch,
            revision,
            || (Some(account.clone()), 0),
        );
        assert!(pending.has_cleanup(&reversed, Some(&account), epoch, revision));
        let retaken = pending.begin_cleanup(&reversed, Some(&account), epoch, revision);
        assert_eq!(retaken.len(), 1);
        assert_eq!(retaken[0].user, users[1]);
        pending.settle_cleanup(
            &reversed,
            Vec::new(),
            Some(&account),
            epoch,
            revision,
            || (Some(account.clone()), 0),
        );
        assert!(!pending.has_cleanup(&reversed, Some(&account), epoch, revision));
    }

    #[test]
    fn cleanup_merge_stays_consistent_after_settle_cycles() {
        let pending = PendingDeviceSync::new();
        let account = Jid::pn("12025550871");
        let users: Vec<Jid> = (0..48)
            .map(|n| Jid::pn(format!("1202555088{n:02}")))
            .collect();
        let make = |user: &Jid, device: u16| RetainedDeviceCleanup {
            user: user.clone(),
            removals: vec![(device, None)],
            reset: None,
            pending_registry_invalidation: None,
            in_flight: false,
        };
        assert!(pending.retain_cleanup(
            users.iter().map(|user| make(user, 7)).collect(),
            Some(&account),
            0,
            || (Some(account.clone()), 0)
        ));
        let (_, epoch, revision) = pending.queued_binding().expect("queued by retain");
        let all: HashSet<Jid> = users.iter().cloned().collect();
        let taken = pending.begin_cleanup(&all, Some(&account), epoch, revision);
        assert_eq!(taken.len(), users.len());

        // Finish odd users; re-retain even ones with an extra removal.
        let remaining: Vec<RetainedDeviceCleanup> = taken
            .iter()
            .enumerate()
            .filter(|(n, _)| n % 2 == 0)
            .map(|(_, entry)| {
                let mut remainder = entry.clone();
                remainder.removals.push((8, None));
                remainder
            })
            .collect();
        pending.settle_cleanup(&all, remaining, Some(&account), epoch, revision, || {
            (Some(account.clone()), 0)
        });

        // Re-retaining merges into the settled records by user: the
        // duplicate removal dedupes, the new one appends in order.
        assert!(pending.retain_cleanup(
            vec![make(&users[0], 8), make(&users[0], 9)],
            Some(&account),
            0,
            || (Some(account.clone()), 0)
        ));
        let late = Jid::pn("12025550899");
        assert!(
            pending.retain_cleanup(vec![make(&late, 7)], Some(&account), 0, || (
                Some(account.clone()),
                0
            ))
        );

        let mut want: Vec<Jid> = users
            .iter()
            .enumerate()
            .filter(|(n, _)| n % 2 == 0)
            .map(|(_, user)| user.clone())
            .collect();
        want.push(late);
        let want_set: HashSet<Jid> = want.iter().cloned().collect();
        let retaken = pending.begin_cleanup(&want_set, Some(&account), epoch, revision);
        let order: Vec<Jid> = retaken.iter().map(|entry| entry.user.clone()).collect();
        assert_eq!(order, want, "survivors keep settle order, late user last");
        assert_eq!(
            retaken[0].removals,
            vec![(7, None), (8, None), (9, None)],
            "re-retained removals merge once, in order"
        );

        pending.settle_cleanup(
            &want_set,
            Vec::new(),
            Some(&account),
            epoch,
            revision,
            || (Some(account.clone()), 0),
        );
        let guard = pending.lock();
        let state = guard.as_ref().unwrap();
        assert_eq!(state.cleanup_index.capacity(), 0);
        assert_eq!(state.cleanup.capacity(), 0);
    }

    #[test]
    fn requeue_rejected_when_account_changed_without_rebind() {
        let pending = PendingDeviceSync::new();
        let account_a = Jid::pn("12025550841");
        let account_b = Jid::pn("12025550842");
        let user = Jid::pn("12025550851");
        let queued_during_flush = Jid::pn("12025550852");
        assert!(pending.add_offline(&user, Some(&account_a), 0, || (Some(account_a.clone()), 0)));
        let (queued_account, epoch, revision) = pending.queued_binding().expect("queued under A");
        let taken = pending
            .take_offline_scoped(queued_account.as_ref(), epoch, revision, || {
                (Some(account_a.clone()), 0)
            })
            .expect("flush takes under A");
        assert_eq!(taken, vec![user.clone()]);
        // Work queued during the flush, still under the A binding.
        assert!(
            pending.add_offline(&queued_during_flush, Some(&account_a), 0, || {
                (Some(account_a.clone()), 0)
            })
        );
        // The paired identity moves to B with no queue call, so no
        // rebind has happened: the stored binding still reads A.
        // The identity closure is the authoritative live read under
        // the lock, exactly what a production flush passes.
        // The cancelled flush must not put its A work back, and must
        // not rebind (queued_during_flush stays put under the stored
        // binding until the next admission binds).
        assert!(
            pending
                .requeue_offline(std::slice::from_ref(&user), epoch, revision, || (
                    Some(account_b.clone()),
                    0
                ))
                .is_none(),
            "requeue under a moved account is rejected even without a rebind"
        );
        assert!(pending.contains_for_test(&queued_during_flush));
        assert!(!pending.contains_for_test(&user));
        let (stored_account, stored_epoch, stored_revision) =
            pending.queued_binding().expect("stored binding untouched");
        assert_eq!(stored_account.as_ref(), Some(&account_a));
        assert_eq!(stored_epoch, epoch);
        assert_eq!(stored_revision, revision);

        // Once B admission rebinds the queue, the same stale requeue
        // is rejected on the stored side too and B work stays put.
        let user_b = Jid::pn("12025550853");
        assert!(pending.add_offline(&user_b, Some(&account_b), 0, || {
            (Some(account_b.clone()), 0)
        }));
        assert!(
            pending
                .requeue_offline(std::slice::from_ref(&user), epoch, revision, || (
                    Some(account_b.clone()),
                    0
                ))
                .is_none()
        );
        assert!(pending.contains_for_test(&user_b));
        assert!(!pending.contains_for_test(&user));
        assert!(!pending.contains_for_test(&queued_during_flush));
    }

    #[test]
    fn requeue_rejected_when_revision_changed_without_rebind() {
        let pending = PendingDeviceSync::new();
        let account_a = Jid::pn("12025550841");
        let user = Jid::pn("12025550851");
        assert!(pending.add_offline(&user, Some(&account_a), 0, || (Some(account_a.clone()), 0)));
        let (queued_account, epoch, revision) =
            pending.queued_binding().expect("queued under Arev0");
        let taken = pending
            .take_offline_scoped(queued_account.as_ref(), epoch, revision, || {
                (Some(account_a.clone()), 0)
            })
            .expect("flush takes under Arev0");
        assert_eq!(taken, vec![user.clone()]);
        // A to B to A round trip advances the manager revision to 2
        // with no queue call. Stored epoch and revision still read
        // the first binding, so only the live read can reject this.
        assert!(
            pending
                .requeue_offline(std::slice::from_ref(&user), epoch, revision, || (
                    Some(account_a.clone()),
                    2
                ))
                .is_none(),
            "requeue under a moved revision is rejected even without a rebind"
        );
        assert_eq!(pending.len(), 0);
    }

    #[test]
    fn requeue_accepted_on_same_account_reconnect() {
        let pending = PendingDeviceSync::new();
        let account_a = Jid::pn("12025550841");
        let user = Jid::pn("12025550851");
        assert!(pending.add_offline(&user, Some(&account_a), 3, || (Some(account_a.clone()), 3)));
        let (queued_account, epoch, revision) = pending.queued_binding().expect("queued under A");
        let taken = pending
            .take_offline_scoped(queued_account.as_ref(), epoch, revision, || {
                (Some(account_a.clone()), 3)
            })
            .expect("flush takes under A");
        assert_eq!(taken, vec![user.clone()]);
        // Ordinary reconnect on the same account and revision: the
        // cancelled flush resumes as queued work for the next flush.
        assert_eq!(
            pending.requeue_offline(&taken, epoch, revision, || (Some(account_a.clone()), 3)),
            Some(Vec::new()),
        );
        assert!(pending.contains_for_test(&user));
        let taken_again = pending
            .take_offline_scoped(queued_account.as_ref(), epoch, revision, || {
                (Some(account_a.clone()), 3)
            })
            .expect("requeued work takes again under the same binding");
        assert_eq!(taken_again, vec![user]);
    }
}
