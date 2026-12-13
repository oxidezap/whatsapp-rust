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
    /// Terminal seal, set under the lock by [`Self::clear_all`] even
    /// when no state was ever allocated. Admission checks it under the
    /// same lock, so work arriving after shutdown is rejected instead
    /// of resurrecting state a dead client will never flush.
    sealed: std::sync::atomic::AtomicBool,
}

impl PendingDeviceSync {
    pub(crate) fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(None),
            sealed: std::sync::atomic::AtomicBool::new(false),
        }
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
    pub(crate) fn add_offline(
        &self,
        jid: &Jid,
        expected_account: Option<&Jid>,
        current_identity: impl FnOnce() -> Option<Jid>,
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
        let current = current_identity();
        if current.as_ref() != expected_account {
            return false;
        }
        let state = guard.get_or_insert_with(Box::default);
        Self::bind(state, current.as_ref());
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
        expected_account: Option<&Jid>,
        current_identity: impl FnOnce() -> Option<Jid>,
    ) -> Option<(u64, Option<Jid>)> {
        let mut guard = self.lock();
        if self.is_sealed() {
            return None;
        }
        // Same originating-account validation as add_offline, before
        // allocating, binding, or inserting the claim.
        let current = current_identity();
        if current.as_ref() != expected_account {
            return None;
        }
        let state = guard.get_or_insert_with(Box::default);
        let epoch = Self::bind(state, current.as_ref());
        state
            .online
            .insert((generation, epoch, jid.clone()))
            .then_some((epoch, current))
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

    /// The queued account and epoch, without allocating state. `None`
    /// when no state exists or the queue is empty. Lets a flush bind
    /// its scope before taking, against the binding the entries were
    /// actually queued under.
    pub(crate) fn queued_binding(&self) -> Option<(Option<Jid>, u64)> {
        let guard = self.lock();
        match guard.as_deref() {
            Some(state) if !state.offline.is_empty() => Some((state.account.clone(), state.epoch)),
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
    pub(crate) fn take_offline_scoped(
        &self,
        expected_account: Option<&Jid>,
        expected_epoch: u64,
        current_identity: impl FnOnce() -> Option<Jid>,
    ) -> Option<Vec<Jid>> {
        let mut guard = self.lock();
        let state = guard.as_mut()?;
        if state.account.as_ref() != expected_account || state.epoch != expected_epoch {
            return None;
        }
        let current = current_identity();
        if expected_account != current.as_ref() {
            Self::bind(state, current.as_ref());
            return None;
        }
        Some(std::mem::take(&mut state.offline).into_iter().collect())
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
        if self.is_sealed() {
            return;
        }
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
        self.sealed.store(true, std::sync::atomic::Ordering::SeqCst);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_scoped_take_preserves_newer_binding_entries() {
        let pending = PendingDeviceSync::new();
        let account_a = Jid::pn("12025550801");
        let account_b = Jid::pn("12025550802");
        let user_a = Jid::pn("12025550811");
        let user_b = Jid::pn("12025550812");
        assert!(pending.add_offline(&user_a, Some(&account_a), || Some(account_a.clone())));
        let (queued_account, epoch_a) = pending.queued_binding().expect("queued under A");
        assert_eq!(queued_account.as_ref(), Some(&account_a));

        // B replaces the binding and queues its own work.
        assert!(pending.add_offline(&user_b, Some(&account_b), || Some(account_b.clone())));

        // The stale A take must not bind back or destroy B's entries. The
        // identity closure reads the authoritative device identity (B
        // now) under the lock, exactly what a production flush passes
        // after B replaced the binding.
        assert!(
            pending
                .take_offline_scoped(queued_account.as_ref(), epoch_a, || Some(account_b.clone()))
                .is_none()
        );
        let (kept_account, _epoch_b) = pending.queued_binding().expect("B still queued");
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
        assert!(pending.add_offline(&user, Some(&account_a), || Some(account_a.clone())));
        let (queued_account, epoch_a) = pending.queued_binding().expect("queued under A");

        assert!(
            pending
                .take_offline_scoped(queued_account.as_ref(), epoch_a, || Some(account_b.clone()))
                .is_none()
        );
        assert!(
            pending.queued_binding().is_none(),
            "work queued under the old device is discarded"
        );

        assert!(pending.add_offline(&user, Some(&account_b), || Some(account_b.clone())));
        let (new_account, epoch_b) = pending.queued_binding().expect("queued under B");
        let taken = pending
            .take_offline_scoped(new_account.as_ref(), epoch_b, || Some(account_b.clone()))
            .expect("current binding takes its entries");
        assert_eq!(taken, vec![user]);
    }

    #[test]
    fn queued_binding_on_empty_allocates_no_state() {
        let pending = PendingDeviceSync::new();
        assert!(pending.queued_binding().is_none());
        assert!(!pending.has_allocated_state());
        assert!(pending.take_offline_scoped(None, 0, || None).is_none());
        assert!(!pending.has_allocated_state());
    }
    #[test]
    fn sealed_queue_rejects_adds_and_requeues_without_allocating() {
        let pending = PendingDeviceSync::new();
        let account = Jid::pn("12025550801");
        let user = Jid::pn("12025550811");
        pending.clear_all();

        assert!(!pending.add_offline(&user, Some(&account), || { Some(account.clone()) }));
        assert!(
            pending
                .add_online(&user, 7, Some(&account), || Some(account.clone()))
                .is_none()
        );
        pending.requeue_offline(std::slice::from_ref(&user), 0);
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
        assert!(pending.add_offline(&user_b, Some(&account_b), || { Some(account_b.clone()) }));

        // Producer originated under A; the locked read says B now.
        assert!(!pending.add_offline(&user_a, Some(&account_a), || { Some(account_b.clone()) }));
        let (kept, _epoch) = pending.queued_binding().expect("B still queued");
        assert_eq!(kept, Some(account_b.clone()));
        assert!(pending.contains_for_test(&user_b));
        assert!(!pending.contains_for_test(&user_a));

        let fresh = PendingDeviceSync::new();
        assert!(!fresh.add_offline(&user_a, Some(&account_a), || Some(account_b.clone())));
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
        assert!(pending.add_offline(&user_b, Some(&account_b), || { Some(account_b.clone()) }));

        assert!(
            pending
                .add_online(&user_a, 7, Some(&account_a), || Some(account_b.clone()))
                .is_none()
        );
        assert!(!pending.contains_for_test(&user_a));
        assert!(pending.contains_for_test(&user_b));

        let fresh = PendingDeviceSync::new();
        assert!(
            fresh
                .add_online(&user_a, 7, Some(&account_a), || Some(account_b.clone()))
                .is_none()
        );
        assert!(
            !fresh.has_allocated_state(),
            "rejected claim allocates no state"
        );
    }
}
