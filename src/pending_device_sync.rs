//! Batches unknown-device users during offline sync for deferred usync.
//! WA Web: `OfflinePendingDeviceCache` + `doPendingDeviceSync()`.
//!
//! Two kinds of entries live here with different lifetimes. Offline entries
//! are queued work: they survive an ordinary disconnect and leave only
//! through a successful flush, an account change, or terminal shutdown.
//! Online entries are claims held while one refresh is in flight, keyed by
//! connection generation and binding epoch so a guard from a dead
//! connection or a replaced account can only release its own claim.
//! Keeping the two apart stops a failed flush from suppressing later
//! online refreshes for the same user.
//!
//! The offline queue is bound to one account identity, the own bare Jid
//! (PN server or LID server, so the same digit string under the other
//! server is a different account). Binding a different identity, including
//! losing the identity entirely, drops the queue and advances the binding
//! epoch. A flush carries the epoch it took its entries under. Only a
//! requeue still carrying the current epoch may put entries back, so work
//! taken for one account can never land in another account's queue or
//! resurrect after terminal shutdown, even if the identity later returns
//! to the first account. Ordinary reconnects keep the identity and the
//! epoch, so their work carries over.
//!
//! The bound on the offline set is the number of distinct users queued
//! since the last successful flush. Retries insert into a set, so repeated
//! failed flushes cannot duplicate entries, and each successful flush
//! drains the set in one batched query. Only new distinct users from
//! later drains can grow it, and `memory_report()` exposes the count. If
//! flushes keep failing while drains add distinct users, the set grows by
//! one entry per distinct sender until a flush succeeds. A future cap
//! would need a stated drop policy rather than silent loss. No cap today.
//!
//! State sits behind a lazy box: an untouched client carries one pointer
//! here, and the set tables are released by the take on drain and by
//! shrinking after bursts.

use std::collections::HashSet;
use wacore_binary::Jid;

#[derive(Default)]
struct PendingQueueState {
    offline: HashSet<Jid>,
    online: HashSet<(u64, u64, Jid)>,
    /// Account the offline queue was built under. `None` until an
    /// identified client queues work, and after terminal clearing.
    account: Option<Jid>,
    /// Ownership generation of the queue. Advances on every account
    /// rebinding and on terminal clearing. Flush requeues must carry the
    /// epoch they took their entries under.
    epoch: u64,
}

pub(crate) struct PendingDeviceSync {
    /// Sync lock: no critical section here does anything but set operations.
    state: std::sync::Mutex<Option<Box<PendingQueueState>>>,
}

impl PendingDeviceSync {
    pub(crate) fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(None),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Box<PendingQueueState>>> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Bind the queue to `current`. Any change of identity, including to
    /// or from no identity, drops queued work and advances the epoch so
    /// entries taken under the old binding can no longer be requeued.
    /// Returns the binding epoch after the bind.
    fn bind(state: &mut PendingQueueState, current: Option<&Jid>) -> u64 {
        if state.account.as_ref() != current {
            state.offline.clear();
            state.account = current.cloned();
            state.epoch += 1;
        }
        state.epoch
    }

    /// Queue a user for the next `doPendingDeviceSync`. Returns `true` if
    /// newly queued. Takes `&Jid` and clones only on a real insert, so the
    /// dedup path does no allocation.
    pub(crate) fn add_offline(&self, jid: &Jid, account: Option<&Jid>) -> bool {
        let mut guard = self.lock();
        let state = guard.get_or_insert_with(Box::default);
        Self::bind(state, account);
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
    /// generation and binding. A queued offline entry never blocks a
    /// claim, and a claim from a previous connection or account never
    /// blocks this one, because both generations are part of the key.
    pub(crate) fn add_online(
        &self,
        jid: &Jid,
        generation: u64,
        account: Option<&Jid>,
    ) -> Option<u64> {
        let mut guard = self.lock();
        let state = guard.get_or_insert_with(Box::default);
        let epoch = Self::bind(state, account);
        state
            .online
            .insert((generation, epoch, jid.clone()))
            .then_some(epoch)
    }

    /// Release one online claim. A guard removes only its own
    /// `(generation, epoch, jid)` key, never a claim a later connection or
    /// account took for the same user.
    pub(crate) fn remove_online(&self, jid: &Jid, generation: u64, epoch: u64) {
        let mut guard = self.lock();
        if let Some(state) = guard.as_mut() {
            state.online.remove(&(generation, epoch, jid.clone()));
            crate::client::release_after_burst(&mut state.online);
        }
    }

    /// Whether `epoch` is still the live binding epoch. The client also
    /// compares the epoch's account against the current device identity,
    /// because a bare identity change advances no epoch until the next
    /// bind. Refresh tasks check both before invalidating or querying, so
    /// work claimed under one account never runs against a replacement.
    pub(crate) fn binding_current(&self, epoch: u64) -> bool {
        let guard = self.lock();
        match guard.as_deref() {
            Some(state) => state.epoch == epoch,
            None => false,
        }
    }

    /// Take every queued offline user for one flush, with the binding
    /// epoch the entries belong to. Takes the set's allocation with it:
    /// the queue fills during an offline drain and is empty the rest of
    /// the process lifetime, so `drain` would pin the high-water table
    /// for nothing. Entries queued during the flush stay queued; the
    /// caller puts the taken ones back on failure, under the epoch check
    /// in [`Self::requeue_offline`].
    ///
    /// An untouched queue takes nothing and allocates nothing. The epoch
    /// in that case is a sentinel the caller ignores, because an empty
    /// take never reaches a requeue.
    pub(crate) fn take_offline(&self, account: Option<&Jid>) -> (Vec<Jid>, u64) {
        let mut guard = self.lock();
        let Some(state) = guard.as_mut() else {
            return (Vec::new(), 0);
        };
        let epoch = Self::bind(state, account);
        let taken = std::mem::take(&mut state.offline).into_iter().collect();
        (taken, epoch)
    }

    #[cfg(test)]
    pub(crate) fn has_allocated_state(&self) -> bool {
        self.lock().is_some()
    }

    /// Test-only membership across both entry kinds. Production paths
    /// check their own set, because queued work and in-flight claims have
    /// different lifetimes.
    #[cfg(test)]
    pub(crate) fn contains_for_test(&self, jid: &Jid) -> bool {
        let guard = self.lock();
        match guard.as_deref() {
            Some(state) => {
                state.offline.contains(jid) || state.online.iter().any(|(_, _, j)| j == jid)
            }
            None => false,
        }
    }

    /// Return entries a failed or cancelled flush already took. Entries
    /// carrying a stale epoch are dropped: their account was rebound or
    /// the client shut down while the flush ran, so putting them back
    /// would queue one account's users under another, or resurrect work
    /// after terminal clearing.
    pub(crate) fn requeue_offline(&self, jids: &[Jid], epoch: u64) {
        let mut guard = self.lock();
        if let Some(state) = guard.as_mut()
            && state.epoch == epoch
        {
            state.offline.extend(jids.iter().cloned());
        }
    }

    /// Release every online claim. Ordinary disconnect does this and
    /// nothing more: queued offline work belongs to the next flush, not to
    /// the connection that just ended.
    pub(crate) fn clear_online(&self) {
        let mut guard = self.lock();
        if let Some(state) = guard.as_mut() {
            state.online.clear();
            crate::client::release_after_burst(&mut state.online);
        }
    }

    /// Drop everything, queue included, and advance the epoch so no
    /// in-flight flush can requeue into the cleared state. Terminal paths
    /// only (shutdown, which logout ends in): no next connection will
    /// flush this queue.
    pub(crate) fn clear_all(&self) {
        let mut guard = self.lock();
        if let Some(state) = guard.as_mut() {
            state.offline.clear();
            state.online.clear();
            crate::client::release_after_burst(&mut state.offline);
            crate::client::release_after_burst(&mut state.online);
            state.account = None;
            state.epoch += 1;
        }
    }

    /// Queued offline users plus online claims in flight, without forcing
    /// lazy state into existence. The set has no capacity cap, and a cap
    /// would be the wrong fix inside one drain: dropping a user silently
    /// skips a device refresh and leaves the next send to them addressed
    /// to a stale device list. The bound is the drain, not a number,
    /// which is why the count belongs in `memory_report()`.
    pub(crate) fn len(&self) -> usize {
        let guard = self.lock();
        match guard.as_deref() {
            Some(state) => state.offline.len() + state.online.len(),
            None => 0,
        }
    }
}
