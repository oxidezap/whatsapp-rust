//! Device-topology change tracking for the per-group device-list memo.
//!
//! "Topology" here means anything that can change a device-list answer:
//! registry record writes/invalidations and LID-PN mapping changes. Instead of
//! trusting every write path to remember a manual generation bump, the bump
//! lives INSIDE the write chokepoints ([`DeviceRegistryCache`] and
//! `LidPnCache::add`), so a writer cannot forget it by construction.
//!
//! Each change also logs WHICH canonical users it touched (both namespaces),
//! so a memo whose generation went stale can prove "none of the changed users
//! are in my group" and re-stamp itself instead of recomputing. Every doubtful
//! case (log overflow, global events) degrades to a recompute, never to
//! serving stale data.

use std::collections::VecDeque;
use std::num::NonZeroU64;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

use portable_atomic::AtomicU64;
use wacore_binary::Jid;

use super::member_index::{ChangedMembers, MemberIndex};

/// Bound on the fingerprints the log retains, summed over every change still
/// in it. Fingerprints cost 8 bytes per touched user. Large changes add a Bloom
/// filter with 2 to 4 bytes per fingerprint. A single mapping or registry write
/// is one to three fingerprints, and the fingerprint array for a
/// 256-member group (three identifiers per member, recorded as ONE change)
/// is ~6 KiB, so the log holds several such refreshes before it overflows.
/// Overflow just disables the scoped-revalidation fast path for memos older
/// than the evicted change, which then recompute once.
///
/// Fingerprints rather than the identifiers themselves for the same reason
/// `MemberIndex` uses them: the only question ever asked is "did a change
/// touch this memo's members", and a collision can only force a recompute.
/// As a ring of strings the log overflowed on any refresh past ~85 members,
/// which made every other group's memo recompute for a refresh that touched
/// one group.
///
/// A bound, not a preallocation: the deque grows into it, because a session
/// that never touches a group never writes an entry.
pub(crate) const TOPOLOGY_LOG_CAPACITY: usize = 4096;

/// Whether a topology entry is a data change or a verdict-only forget.
/// Forget entries stale miss snapshots through `unchanged_for` but must
/// not invalidate a group apply's compare-and-publish, whose response
/// predates the forget by construction.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TouchKind {
    Data,
    Forget,
}

// Generation zero is the initial snapshot. Its niche lets a data entry keep
// the same size as (u64, ChangedMembers). A forget names at most four aliases
// and logs each fingerprint inline under the same generation.
enum LogEntry {
    Data(NonZeroU64, ChangedMembers),
    Forget(NonZeroU64, u64),
}

impl LogEntry {
    fn generation(&self) -> u64 {
        match self {
            Self::Data(generation, _) | Self::Forget(generation, _) => generation.get(),
        }
    }

    fn intersects(&self, members: &MemberIndex) -> bool {
        match self {
            Self::Data(_, touched) => touched.intersects(members),
            Self::Forget(_, fingerprint) => members.contains_fingerprint(*fingerprint),
        }
    }
}

struct TopologyLog {
    entries: VecDeque<LogEntry>,
    /// Fingerprints held across `entries`, the quantity the bound is on.
    fingerprints: usize,
    /// Highest generation evicted from `entries` (0 = nothing evicted).
    /// A memo older than this cannot be proven clean and must recompute.
    floor: u64,
    /// Weak handle to the shared registry mutex allocation, admitted
    /// under this log's mutex. The allocation retires when the last
    /// queued operation drops its lease.
    registry: Weak<async_lock::Mutex<()>>,
    /// Allocated only while either cache needs to retain publication evidence.
    pending: Option<Box<PendingTopology>>,
}

#[derive(Default)]
struct PendingTopology {
    sender_keys: Option<Arc<crate::sender_key_device_cache::PendingColdState>>,
    paired_roster: Option<Box<PendingPairedRoster>>,
}

struct PendingPairedRoster {
    proposed: Weak<wacore::store::traits::DeviceListRecord>,
    basis: PairedRosterBasis,
}

enum PairedRosterBasis {
    Observed(PairedRosterSnapshot),
    Replaced,
}

pub(super) enum PairedRosterSnapshot {
    Rows(Box<[wacore::store::traits::DeviceListRecord]>),
    Selected(Option<Box<wacore::store::traits::DeviceListRecord>>),
}

pub(super) enum PairedRosterPrecedence {
    DurableFirst,
    PendingFirst,
    IgnoreCached,
}

impl TopologyLog {
    fn retire_paired_roster_where(&mut self, retire: impl FnOnce(&PendingPairedRoster) -> bool) {
        if let Some(pending) = &mut self.pending
            && pending.paired_roster.as_deref().is_some_and(retire)
        {
            pending.paired_roster = None;
            if pending.sender_keys.is_none() {
                self.pending = None;
            }
        }
    }

    fn evict_oldest(&mut self) {
        let oldest = self.entries.pop_front().expect("nonempty topology log");
        self.floor = oldest.generation();
        match oldest {
            LogEntry::Data(_, touched) => self.fingerprints -= touched.len(),
            LogEntry::Forget(generation, _) => {
                self.fingerprints -= 1;
                // No snapshot can refer to only part of a forget.
                while matches!(self.entries.front(), Some(LogEntry::Forget(at, _)) if *at == generation)
                {
                    self.entries.pop_front();
                    self.fingerprints -= 1;
                }
            }
        }
    }
}

/// Shared tracker: a monotonic generation plus the bounded changed-users log.
/// Outcome of a guarded batch publish whose durable write landed.
/// `CacheFailedAfterDurable` means the rows are committed but at
/// least one cache insert failed, so the caller still owes its
/// post-commit cleanup before reporting the failure for retry. The
/// bool reports whether every stale alias eviction was confirmed:
/// only then is the durable row guaranteed to be what later reads
/// see, which an unscoped caller needs before it may treat the
/// durable result as the answer. A real backend failure stays `Err`
/// on the publish call itself and never reaches this type.
pub(crate) enum DeviceListBatchPublishOutcome {
    Published,
    CacheFailedAfterDurable(wacore::store::error::StoreError, bool),
}

pub(crate) struct DeviceTopology {
    generation: AtomicU64,
    log: std::sync::Mutex<TopologyLog>,
}

/// Keep one mutex shared by every holder and queued acquisition, and release
/// its weak allocation header when the last operation retires. A permanently
/// stored async mutex retains its 72-byte event after even an uncontended use.
struct RegistryMutexLease<'a> {
    log: &'a std::sync::Mutex<TopologyLog>,
    mutex: Option<Arc<async_lock::Mutex<()>>>,
}

impl Drop for RegistryMutexLease<'_> {
    /// Retire idle state under the same admission lock used by new operations.
    fn drop(&mut self) {
        let mut log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        // Decrement under admission too: concurrent final cancellations must
        // not both observe the other's lease and leave a dead weak header.
        drop(self.mutex.take());
        if log.registry.strong_count() == 0 {
            log.registry = Weak::new();
        }
    }
}

/// Proof that a device-registry mutation is serialized with authoritative
/// refresh publication. The cache write API requires this token so new write
/// paths cannot accidentally bypass the ordering invariant.
pub(crate) struct DeviceRegistryMutationGuard<'a> {
    // Release the actual lock before the lease can retire its allocation.
    _guard: async_lock::MutexGuardArc<()>,
    _lease: RegistryMutexLease<'a>,
}

impl DeviceTopology {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            generation: AtomicU64::new(0),
            log: std::sync::Mutex::new(TopologyLog {
                entries: VecDeque::new(),
                fingerprints: 0,
                floor: 0,
                registry: Weak::new(),
                pending: None,
            }),
        })
    }

    pub(crate) fn current(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// The pending sender-key cold-cleanup registry, once any rollback
    /// has needed it on this client. Cloned out from under the log lock
    /// so callers never hold topology admission while the registry's
    /// own lock runs.
    fn sender_key_pending_arc(
        &self,
    ) -> Option<Arc<crate::sender_key_device_cache::PendingColdState>> {
        self.log
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pending
            .as_ref()
            .and_then(|pending| pending.sender_keys.clone())
    }

    fn sender_key_pending_or_init(&self) -> Arc<crate::sender_key_device_cache::PendingColdState> {
        self.log
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pending
            .get_or_insert_with(Box::default)
            .sender_keys
            .get_or_insert_with(
                || Arc::new(crate::sender_key_device_cache::PendingColdState::new()),
            )
            .clone()
    }

    #[inline(never)]
    pub(crate) fn pend_sender_key_cold(
        &self,
        group_jid: &str,
        devices: &[Jid],
        generation: u64,
        counter: Arc<AtomicU64>,
        notify: Option<futures::channel::oneshot::Sender<()>>,
        chain: Option<wacore::send::SenderChainIdentity>,
    ) {
        self.sender_key_pending_or_init()
            .pend(group_jid, devices, generation, counter, notify, chain);
    }

    #[inline(never)]
    pub(crate) fn pend_sender_key_reconciling(
        &self,
        group_jid: &str,
        devices: &[Jid],
        chain: Option<wacore::send::SenderChainIdentity>,
    ) {
        self.sender_key_pending_or_init()
            .pend_reconciling(group_jid, devices, chain);
    }

    #[inline(never)]
    pub(crate) fn owed_sender_key_devices(
        &self,
        group_jid: &str,
    ) -> Vec<(Jid, Option<wacore::send::SenderChainIdentity>)> {
        self.sender_key_pending_arc()
            .map_or_else(Vec::new, |state| state.owed_devices(group_jid))
    }

    #[inline(never)]
    pub(crate) fn retire_sender_key_waiters(&self) {
        if let Some(state) = self.sender_key_pending_arc() {
            state.retire_stale_waiters();
        }
    }

    #[cfg(test)]
    pub(crate) fn pending_sender_key_devices(&self, group_jid: &str) -> Vec<Jid> {
        self.sender_key_pending_arc()
            .map_or_else(Vec::new, |state| state.pending_devices(group_jid))
    }

    #[inline(never)]
    pub(crate) fn sender_key_pending_seq(&self) -> u64 {
        self.sender_key_pending_arc()
            .map_or(0, |state| state.global_pending_seq())
    }

    pub(crate) fn has_pending_sender_key(&self, group_jid: &str) -> bool {
        self.sender_key_pending_arc()
            .is_some_and(|state| state.has_pending(group_jid))
    }

    #[inline(never)]
    pub(crate) fn confirm_sender_key_pending(
        &self,
        group_jid: &str,
        done: &[Jid],
        settle: crate::sender_key_device_cache::PendingSettle,
    ) {
        if let Some(state) = self.sender_key_pending_arc() {
            state.confirm(group_jid, done, settle);
        }
    }

    #[inline(never)]
    pub(crate) fn apply_sender_key_pending(
        &self,
        group_jid: &str,
        map: &crate::sender_key_device_cache::SenderKeyDeviceMap,
    ) {
        if let Some(state) = self.sender_key_pending_arc() {
            state.apply_pending(group_jid, map);
        }
    }

    /// Retained bytes of pending cold-cleanup state, for the memory
    /// report. Zero until the registry exists.
    #[inline(never)]
    pub(crate) fn sender_key_pending_bytes(&self) -> u64 {
        self.sender_key_pending_arc()
            .map_or(0, |state| state.retained_bytes())
    }

    pub(super) fn mark_paired_roster_write(
        &self,
        _guard: &DeviceRegistryMutationGuard<'_>,
        proposed: Weak<wacore::store::traits::DeviceListRecord>,
        basis: PairedRosterSnapshot,
    ) {
        let mut log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        log.pending.get_or_insert_with(Box::default).paired_roster =
            Some(Box::new(PendingPairedRoster {
                proposed,
                basis: PairedRosterBasis::Observed(basis),
            }));
    }

    pub(crate) fn confirm_paired_roster_write(
        &self,
        _guard: &DeviceRegistryMutationGuard<'_>,
        roster: &Weak<wacore::store::traits::DeviceListRecord>,
    ) {
        self.log
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retire_paired_roster_where(|entry| Weak::ptr_eq(&entry.proposed, roster));
    }

    pub(super) fn paired_roster_precedence<'a>(
        &self,
        roster: &Arc<wacore::store::traits::DeviceListRecord>,
        durable: Option<&'a [wacore::store::traits::DeviceListRecord]>,
        select: impl FnOnce(
            &'a [wacore::store::traits::DeviceListRecord],
        ) -> Option<&'a wacore::store::traits::DeviceListRecord>,
    ) -> PairedRosterPrecedence {
        let mut log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        let Some(entry) = log
            .pending
            .as_mut()
            .and_then(|pending| pending.paired_roster.as_deref_mut())
            .filter(|entry| std::ptr::eq(entry.proposed.as_ptr(), Arc::as_ptr(roster)))
        else {
            return PairedRosterPrecedence::DurableFirst;
        };

        let PairedRosterBasis::Observed(basis) = &entry.basis else {
            return PairedRosterPrecedence::IgnoreCached;
        };
        use super::device_registry::same_device_record;

        let unchanged = durable.is_none_or(|durable| match basis {
            PairedRosterSnapshot::Rows(rows) => {
                rows.len() == durable.len()
                    && rows
                        .iter()
                        .all(|prior| durable.iter().any(|row| same_device_record(prior, row)))
            }
            PairedRosterSnapshot::Selected(prior) => match (prior.as_deref(), select(durable)) {
                (Some(prior), Some(row)) => same_device_record(prior, row),
                (None, None) => true,
                _ => false,
            },
        });
        if !unchanged {
            // A different saved row retired this proposal, including writes
            // that preserve the signed timestamp. Do not revive it on a later read.
            entry.basis = PairedRosterBasis::Replaced;
            return PairedRosterPrecedence::IgnoreCached;
        }
        PairedRosterPrecedence::PendingFirst
    }

    fn retire_expired_paired_roster(&self) {
        self.log
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retire_paired_roster_where(|entry| entry.proposed.strong_count() == 0);
    }

    pub(super) fn pending_topology_bytes(&self) -> u64 {
        use wacore::stats::HeapSize;

        let log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        let Some(pending) = &log.pending else {
            return 0;
        };
        let paired_bytes = pending.paired_roster.as_deref().map_or(0, |entry| {
            let basis_bytes = match &entry.basis {
                PairedRosterBasis::Observed(PairedRosterSnapshot::Rows(rows)) => {
                    size_of_val(&**rows) + rows.iter().map(HeapSize::heap_bytes).sum::<usize>()
                }
                PairedRosterBasis::Observed(PairedRosterSnapshot::Selected(row)) => row
                    .as_deref()
                    .map_or(0, |row| size_of_val(row) + row.heap_bytes()),
                PairedRosterBasis::Replaced => 0,
            };
            let expired_allocation = usize::from(entry.proposed.strong_count() == 0)
                * (size_of::<wacore::store::traits::DeviceListRecord>() + 2 * size_of::<usize>());
            size_of::<PendingPairedRoster>() + basis_bytes + expired_allocation
        });
        (size_of::<PendingTopology>() + paired_bytes) as u64
    }

    /// Share one mutex across holders and queued acquisitions, retaining
    /// publication ordering through ACK and retiring its allocation when idle.
    /// Strong refs on the shared registry mutex (holder lease, guard,
    /// and every queued acquisition). Tests poll this to witness a
    /// worker actually waiting on `lock_registry` instead of guessing
    /// with yields.
    #[cfg(test)]
    pub(crate) fn registry_lock_refs_for_test(&self) -> usize {
        let slot = self.log.lock().unwrap_or_else(|p| p.into_inner());
        slot.registry
            .upgrade()
            .map(|mutex| Arc::strong_count(&mutex))
            .unwrap_or(0)
    }

    pub(crate) async fn lock_registry(&self) -> DeviceRegistryMutationGuard<'_> {
        let lease = {
            let mut log = self.log.lock().unwrap_or_else(|p| p.into_inner());
            let mutex = log.registry.upgrade().unwrap_or_else(|| {
                let mutex = Arc::new(async_lock::Mutex::new(()));
                log.registry = Arc::downgrade(&mutex);
                mutex
            });
            RegistryMutexLease {
                log: &self.log,
                mutex: Some(mutex),
            }
        };
        // Cancellation drops the acquisition future before its earlier lease,
        // so queued users also participate in allocation retirement.
        let guard = lease
            .mutex
            .as_ref()
            .expect("registry lease owns its mutex until release")
            .lock_arc()
            .await;
        DeviceRegistryMutationGuard {
            _guard: guard,
            _lease: lease,
        }
    }

    /// Non-blocking [`lock_registry`](Self::lock_registry) for a
    /// caller already holding the mapping guard: waiting there could
    /// deadlock against a registry writer paused in a host cache
    /// callback that reenters a mapping learn, so contention is
    /// reported and the caller degrades conservatively instead.
    pub(crate) fn try_lock_registry(&self) -> Option<DeviceRegistryMutationGuard<'_>> {
        let lease = {
            let mut log = self.log.lock().unwrap_or_else(|p| p.into_inner());
            let mutex = log.registry.upgrade().unwrap_or_else(|| {
                let mutex = Arc::new(async_lock::Mutex::new(()));
                log.registry = Arc::downgrade(&mutex);
                mutex
            });
            RegistryMutexLease {
                log: &self.log,
                mutex: Some(mutex),
            }
        };
        let guard = lease
            .mutex
            .as_ref()
            .expect("registry lease owns its mutex until release")
            .try_lock_arc()?;
        Some(DeviceRegistryMutationGuard {
            _guard: guard,
            _lease: lease,
        })
    }

    /// Record one topology change touching the given users (pass BOTH
    /// namespaces of an identity when known: a mapping change alters which
    /// canonical record either key resolves to).
    pub(crate) fn record<'a>(&self, users: impl IntoIterator<Item = &'a str>) {
        self.record_change(users);
    }

    fn record_change<'a>(&self, users: impl IntoIterator<Item = &'a str>) {
        self.record_change_kind(users, TouchKind::Data);
    }

    fn record_change_kind<'a>(&self, users: impl IntoIterator<Item = &'a str>, kind: TouchKind) {
        // Fingerprinted before taking the lock: a refresh for a large group
        // records hundreds of identifiers in one change, and hashing them is
        // the bulk of the work.
        self.record_index_kind(MemberIndex::from_users(users), kind);
    }

    pub(crate) fn record_index(&self, touched: MemberIndex) {
        self.record_index_kind(touched, TouchKind::Data);
    }

    fn record_index_kind(&self, touched: MemberIndex, kind: TouchKind) {
        if touched.len() > TOPOLOGY_LOG_CAPACITY {
            self.record_global();
            return;
        }
        let touched = (!touched.is_empty()).then(|| ChangedMembers::new(touched));
        let mut log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        let generation = self.generation.load(Ordering::Acquire) + 1;
        // A change that touched nobody cannot invalidate a memo, so it needs
        // no entry; the generation still moves so its writer's snapshot
        // ordering is unchanged.
        if let Some(touched) = touched {
            let generation = NonZeroU64::new(generation).expect("topology generation exhausted");
            while log.fingerprints + touched.len() > TOPOLOGY_LOG_CAPACITY {
                log.evict_oldest();
            }
            log.fingerprints += touched.len();
            match kind {
                TouchKind::Data => log.entries.push_back(LogEntry::Data(generation, touched)),
                TouchKind::Forget => {
                    for &fingerprint in touched.fingerprints() {
                        log.entries
                            .push_back(LogEntry::Forget(generation, fingerprint));
                    }
                }
            }
        }
        // Publish the generation only after the log holds the users, so a
        // reader that observes the new generation can always find (or rule
        // out) the corresponding entries.
        self.generation.store(generation, Ordering::Release);
    }

    /// Record a verdict-only forget while holding the registry guard.
    /// Counts for miss-snapshot validity (`unchanged_for`) but is
    /// invisible to apply-time partitioning (`touched_since`).
    pub(crate) fn record_forget_registry<'a>(
        &self,
        _guard: &DeviceRegistryMutationGuard<'_>,
        users: impl IntoIterator<Item = &'a str>,
    ) {
        self.record_change_kind(users, TouchKind::Forget);
    }

    /// Record a registry mutation while holding its serialization guard, so a
    /// refresh can compare-and-publish without a check/write race.
    pub(crate) fn record_registry<'a>(
        &self,
        _guard: &DeviceRegistryMutationGuard<'_>,
        users: impl IntoIterator<Item = &'a str>,
    ) {
        self.record_change(users);
    }

    /// Record a change whose blast radius is unknown (bulk warm-up, cache
    /// clear): bumps and poisons the scoped fast path so every memo
    /// recomputes once.
    pub(crate) fn record_global(&self) {
        let mut log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        let generation = self.generation.load(Ordering::Acquire) + 1;
        log.entries.clear();
        log.fingerprints = 0;
        log.floor = generation;
        self.generation.store(generation, Ordering::Release);
    }

    /// Per-candidate form of [`unchanged_for`](Self::unchanged_for) for a
    /// caller that can keep the untouched candidates and drop only the rest:
    /// one lock acquisition answers every candidate, with `true` marking the
    /// candidates a change after `since` touched. `None` means the log floor
    /// passed `since`, so the touched set cannot be proven complete and the
    /// caller must fail closed for the whole batch. Fingerprint collisions
    /// only ever mark an extra candidate touched.
    pub(crate) fn touched_since(
        &self,
        since: u64,
        candidates: &[MemberIndex],
    ) -> Option<Vec<bool>> {
        let log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        if log.floor > since {
            return None;
        }
        let mut touched_fingerprints = Vec::new();
        for entry in log
            .entries
            .iter()
            .rev()
            .take_while(|entry| entry.generation() > since)
        {
            if let LogEntry::Data(_, touched) = entry {
                touched_fingerprints.extend_from_slice(touched.fingerprints());
            }
        }
        let touched = MemberIndex::from_fingerprints(touched_fingerprints);
        Some(
            candidates
                .iter()
                .map(|candidate| {
                    candidate
                        .fingerprints()
                        .iter()
                        .any(|&value| touched.contains_fingerprint(value))
                })
                .collect(),
        )
    }

    /// How many changes after `since` touched `members`, or `None`
    /// when the log floor passed `since` and the count is unprovable.
    /// Fingerprint collisions only ever inflate the count.
    pub(crate) fn touch_count_since(&self, since: u64, members: &MemberIndex) -> Option<usize> {
        let log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        if log.floor > since {
            return None;
        }
        Some(
            log.entries
                .iter()
                .rev()
                .take_while(|entry| entry.generation() > since)
                .filter(|entry| entry.intersects(members))
                .count(),
        )
    }

    /// Whether every change after `since` only touched users outside
    /// `members`. `false` on any doubt (log overflow past `since`, a
    /// fingerprint collision), so callers recompute.
    pub(crate) fn unchanged_for(&self, since: u64, members: &MemberIndex) -> bool {
        let log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        if log.floor > since {
            return false;
        }
        // Entries are in generation order, so the changes after `since` are
        // a suffix.
        log.entries
            .iter()
            .rev()
            .take_while(|entry| entry.generation() > since)
            .all(|entry| !entry.intersects(members))
    }
}

/// The device registry cache plus its topology tracker, fused so every write
/// records the change. Reads are pass-through; the only write entry points
/// are [`try_insert`](Self::try_insert), [`invalidate`](Self::invalidate) and the
/// non-recording [`promote_guarded`](Self::promote_guarded), whose caller
/// orders the DB fallback under the registry guard.
pub(crate) struct DeviceRegistryCache {
    cache: crate::cache_store::TypedCache<Arc<str>, Arc<wacore::store::traits::DeviceListRecord>>,
    topology: Arc<DeviceTopology>,
}

impl DeviceRegistryCache {
    #[cfg(test)]
    pub(crate) fn local_for_tests(
        &self,
    ) -> Option<&crate::cache::Cache<Arc<str>, Arc<wacore::store::traits::DeviceListRecord>>> {
        self.cache.local_for_tests()
    }

    pub(crate) fn new(
        cache: crate::cache_store::TypedCache<
            Arc<str>,
            Arc<wacore::store::traits::DeviceListRecord>,
        >,
        topology: Arc<DeviceTopology>,
    ) -> Self {
        Self { cache, topology }
    }

    pub(crate) fn is_custom(&self) -> bool {
        self.cache.is_custom()
    }

    pub(crate) async fn get(
        &self,
        key: &str,
    ) -> Option<Arc<wacore::store::traits::DeviceListRecord>> {
        self.cache.get(key).await
    }

    /// Write a record and log the touched users only after the cache
    /// write confirms. `touched` carries the keys whose answers change
    /// (canonical key, plus the original alias when the canonical
    /// flipped).
    pub(crate) async fn try_insert<'a>(
        &self,
        guard: &DeviceRegistryMutationGuard<'_>,
        key: Arc<str>,
        record: Arc<wacore::store::traits::DeviceListRecord>,
        touched: impl IntoIterator<Item = &'a str>,
    ) -> crate::cache_store::CacheResult<()> {
        self.cache.try_insert(key, record).await?;
        self.topology.record_registry(guard, touched);
        Ok(())
    }

    /// Fallible batch insert: writes every row and returns the failed
    /// row positions (empty on full success, so the common path
    /// allocates no failure list) plus the first failure. Topology
    /// recording stays with the caller, which records successful rows
    /// before the durable write and failed aliases only after their
    /// eviction, so a memo can never restamp a stale failed entry.
    pub(crate) async fn try_insert_batch(
        &self,
        records: impl IntoIterator<Item = (Arc<str>, Arc<wacore::store::traits::DeviceListRecord>)>,
    ) -> (Vec<usize>, Option<crate::cache_store::CacheError>) {
        let mut failed = Vec::new();
        let mut failure = None;
        for (index, (key, record)) in records.into_iter().enumerate() {
            if let Err(error) = self.cache.try_insert(key, record).await {
                failed.push(index);
                failure.get_or_insert(error);
            }
        }
        (failed, failure)
    }

    /// Cache-only eviction with no topology record, for clearing stale
    /// aliases after a cache write failed on a row whose durable write
    /// landed. A database failure deliberately leaves the published
    /// cache row in place, so callers do not use this for that case.
    pub(crate) async fn try_evict(&self, key: &str) -> crate::cache_store::CacheResult<()> {
        let result = self.cache.try_invalidate(key).await;
        if result.is_err() {
            self.cache.suppress_key(key);
        }
        result
    }

    pub(crate) async fn invalidate(&self, guard: &DeviceRegistryMutationGuard<'_>, key: &str) {
        self.cache.invalidate(key).await;
        self.topology.record_registry(guard, [key]);
    }

    /// Fallible [`invalidate`](Self::invalidate): topology is recorded
    /// only after the cache removal is confirmed, so a failing custom
    /// store leaves both the entry and the topology untouched for the
    /// caller to retry or abort.
    pub(crate) async fn try_invalidate(
        &self,
        guard: &DeviceRegistryMutationGuard<'_>,
        key: &str,
    ) -> crate::cache_store::CacheResult<()> {
        self.cache.try_invalidate(key).await?;
        self.record_invalidation(guard, key);
        Ok(())
    }

    /// Record one invalidation in topology without touching the cache.
    /// For callers whose durable delete succeeded while the cache
    /// removal stayed unconfirmed: memos must not survive the mutation
    /// even though the stale entry itself may remain.
    pub(crate) fn record_invalidation(&self, guard: &DeviceRegistryMutationGuard<'_>, key: &str) {
        self.topology.record_registry(guard, [key]);
    }

    /// Cache publication with no publication guards held. The custom
    /// store `set` callback runs host code that may reenter mapping
    /// learns and registry migrations, so callers that already hold
    /// those guards must publish through here after releasing them
    /// and revalidate before any durable write.
    /// Checked unguarded publication. A failed host set evicts the
    /// key so reads miss and fall back to the durable row, and
    /// suppresses the key when that eviction also fails. Returns
    /// whether the host store confirmed the write.
    #[cfg(test)]
    pub(crate) async fn insert_published<'a>(
        &self,
        key: Arc<str>,
        record: Arc<wacore::store::traits::DeviceListRecord>,
        touched: impl IntoIterator<Item = &'a str>,
    ) -> bool {
        self.insert_published_with_watermark(
            key,
            record,
            touched,
            crate::cache_store::suppression_watermark(),
        )
        .await
    }

    /// `watermark` is suppression evidence sampled before the
    /// record snapshot was read, so this confirmation cannot clear
    /// a suppression a newer writer recorded after that snapshot.
    pub(crate) async fn insert_published_with_watermark<'a>(
        &self,
        key: Arc<str>,
        record: Arc<wacore::store::traits::DeviceListRecord>,
        touched: impl IntoIterator<Item = &'a str>,
        watermark: u64,
    ) -> bool {
        let confirmed = match self
            .cache
            .try_insert_with_watermark(Arc::clone(&key), record, watermark)
            .await
        {
            Ok(()) => true,
            Err(_) => {
                // Host error text is arbitrary and can carry the key;
                // the observed key is the only identifier logged.
                log::warn!(
                    "device registry cache set failed for {}",
                    wacore_binary::jid::ObservedJid::from(key.as_ref())
                );
                if self.cache.try_invalidate(key.as_ref()).await.is_err() {
                    log::warn!(
                        "device registry cache eviction after failed set failed for {}",
                        wacore_binary::jid::ObservedJid::from(key.as_ref())
                    );
                    // The old entry is still in the host store and
                    // must not be served until a confirmed replacement
                    // or deletion lands.
                    self.cache.suppress_key(key.as_ref());
                }
                false
            }
        };
        self.topology.record(touched);
        confirmed
    }

    /// Checked unguarded counterpart of [`invalidate`](Self::invalidate)
    /// for cache effects deferred until after guarded publication.
    /// Returns whether the host store confirmed deletion.
    pub(crate) async fn invalidate_published(&self, key: &str) -> bool {
        self.invalidate_published_with_watermark(key, crate::cache_store::suppression_watermark())
            .await
    }

    pub(crate) async fn invalidate_published_with_watermark(
        &self,
        key: &str,
        watermark: u64,
    ) -> bool {
        let confirmed = match self
            .cache
            .try_invalidate_with_watermark(key, watermark)
            .await
        {
            Ok(()) => true,
            Err(_) => {
                log::warn!(
                    "device registry cache delete failed for {}",
                    wacore_binary::jid::ObservedJid::from(key)
                );
                // The undeleted entry must not be served as current
                // until a confirmed replacement or deletion lands.
                self.cache.suppress_key(key);
                false
            }
        };
        self.topology.record([key]);
        confirmed
    }

    /// Batched [`invalidate`](Self::invalidate): every key is evicted
    /// before the batch is logged as ONE topology change.
    pub(crate) async fn invalidate_batch(
        &self,
        guard: &DeviceRegistryMutationGuard<'_>,
        keys: &[&str],
    ) {
        for key in keys {
            self.cache.invalidate(*key).await;
        }
        self.topology.record_registry(guard, keys.iter().copied());
    }

    /// The publication worker releases all guards before invoking host code,
    /// then revalidates cache absence and records the eviction under Registry.
    pub(crate) async fn evict_before_identity_update(
        &self,
        key: &str,
    ) -> crate::cache_store::CacheResult<()> {
        self.cache.try_invalidate(key).await
    }

    /// Require confirmed raw absence, propagating host failures and counting
    /// malformed stored bytes as present.
    pub(crate) async fn is_absent_after_eviction(
        &self,
        key: &str,
    ) -> crate::cache_store::CacheResult<bool> {
        Ok(!self.cache.contains_key_checked(key).await?)
    }

    /// Fill the local tier from the durable row without changing topology.
    /// Custom stores receive authoritative writes only: invoking their set
    /// callback here can reenter an uncached read and wait on our Registry guard.
    pub(crate) async fn promote_guarded(
        &self,
        _guard: &DeviceRegistryMutationGuard<'_>,
        key: Arc<str>,
        record: Arc<wacore::store::traits::DeviceListRecord>,
    ) {
        self.cache.insert_local(key, record).await;
    }

    /// Preserve the original fixture seed, which bypasses publication admission.
    /// Keep benchmark setup independent of registry admission and its allocation.
    /// Production DB fills use the guarded, ordered path.
    #[cfg(feature = "bench-harness")]
    pub(crate) async fn promote(
        &self,
        key: Arc<str>,
        record: Arc<wacore::store::traits::DeviceListRecord>,
    ) {
        self.cache.insert(key, record).await;
    }

    /// Approximate entry count plus estimated retained bytes. Bytes are `0`
    /// when backed by a custom store (entries live outside this process).
    pub(crate) async fn memory_stats(&self) -> wacore::stats::CollectionStats {
        use wacore::stats::HeapSize;
        // The key is the record's own `user` string, one allocation shared
        // between them, so only `heap_bytes` counts it.
        let mut stats = self.cache.memory_stats(|_k, v| v.heap_bytes()).await;
        stats.bytes += self.topology.pending_topology_bytes();
        stats
    }

    /// Sweep expired records (in-process backend only; a custom store expires
    /// its own). Driven by [`Client::run_cache_maintenance`].
    ///
    /// [`Client::run_cache_maintenance`]: crate::client::Client::run_cache_maintenance
    pub(crate) async fn run_pending_tasks(&self) {
        self.cache.run_pending_tasks().await;
        self.topology.retire_expired_paired_roster();
    }

    /// Test-only clone of the backing custom store.
    #[cfg(test)]
    pub(crate) fn custom_store_for_tests(
        &self,
    ) -> Option<Arc<dyn wacore::store::cache::CacheStore>> {
        self.cache.custom_store_for_tests()
    }

    /// Test-only raw write that bypasses topology recording, for fixture
    /// seeding and for proving that memo hits really are hits (a raw change
    /// must be served stale).
    #[cfg(test)]
    pub(crate) async fn raw_insert_for_tests(
        &self,
        key: Arc<str>,
        record: Arc<wacore::store::traits::DeviceListRecord>,
    ) {
        self.cache.insert(key, record).await;
    }

    #[cfg(test)]
    pub(crate) async fn raw_invalidate_for_tests(&self, key: &str) {
        self.cache.invalidate(key).await;
    }
}

#[cfg(test)]
mod tests {
    use super::{DeviceTopology, MemberIndex, TOPOLOGY_LOG_CAPACITY};

    /// Concurrent cancellation of the final queued users must clear the weak
    /// header after their strong references disappear under admission.
    #[test]
    fn registry_mutex_concurrent_lease_retirement_releases_the_header() {
        for _ in 0..16 {
            let slot = std::sync::Mutex::new(super::TopologyLog {
                entries: std::collections::VecDeque::new(),
                fingerprints: 0,
                floor: 0,
                registry: std::sync::Weak::new(),
                pending: None,
            });
            let mutex = std::sync::Arc::new(async_lock::Mutex::new(()));
            slot.lock().unwrap().registry = std::sync::Arc::downgrade(&mutex);
            let leases: Vec<_> = (0..8)
                .map(|_| super::RegistryMutexLease {
                    log: &slot,
                    mutex: Some(mutex.clone()),
                })
                .collect();
            drop(mutex);
            let start = std::sync::Barrier::new(leases.len());
            std::thread::scope(|scope| {
                for lease in leases {
                    let start = &start;
                    scope.spawn(move || {
                        start.wait();
                        drop(lease);
                    });
                }
            });
            assert!(std::sync::Weak::ptr_eq(
                &slot.lock().unwrap().registry,
                &std::sync::Weak::new()
            ));
        }
    }

    #[tokio::test]
    async fn try_registry_lock_shares_and_retires_the_registry_slot() {
        let topology = DeviceTopology::new();
        let first = topology.lock_registry().await;
        assert!(topology.try_lock_registry().is_none());
        drop(first);
        let acquired = topology
            .try_lock_registry()
            .expect("idle registry must be available");
        let mut waiting = Box::pin(topology.lock_registry());
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        drop(waiting);
        drop(acquired);
        assert!(std::sync::Weak::ptr_eq(
            &topology.log.lock().unwrap().registry,
            &std::sync::Weak::new()
        ));
    }

    /// A queued read shares the writer's mutex through its ACK; the final
    /// release must retire the mutex and event rather than retain their header.
    #[tokio::test]
    async fn registry_mutex_retires_after_the_last_queued_operation() {
        let topology = DeviceTopology::new();
        let first = topology.lock_registry().await;
        let mut waiting = Box::pin(topology.lock_registry());
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        drop(first);
        let second = tokio::time::timeout(std::time::Duration::from_secs(5), waiting)
            .await
            .unwrap();
        assert!(topology.log.lock().unwrap().registry.upgrade().is_some());
        drop(second);
        assert!(std::sync::Weak::ptr_eq(
            &topology.log.lock().unwrap().registry,
            &std::sync::Weak::new()
        ));
    }

    /// Cancelling the final notified waiter must release its lease and weak
    /// header even when it never polls again after the writer unlocks.
    #[tokio::test]
    async fn registry_mutex_retires_when_a_notified_waiter_is_cancelled() {
        let topology = DeviceTopology::new();
        let first = topology.lock_registry().await;
        let mut waiting = Box::pin(topology.lock_registry());
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        drop(first);
        drop(waiting);
        assert!(std::sync::Weak::ptr_eq(
            &topology.log.lock().unwrap().registry,
            &std::sync::Weak::new()
        ));
        drop(topology.lock_registry().await);
        assert!(std::sync::Weak::ptr_eq(
            &topology.log.lock().unwrap().registry,
            &std::sync::Weak::new()
        ));
    }

    /// A cancelled acquisition must neither retire an active mutex nor consume
    /// the notification needed by another queued operation.
    #[tokio::test]
    async fn registry_mutex_cancellation_preserves_the_remaining_waiter() {
        let topology = DeviceTopology::new();
        let first = topology.lock_registry().await;
        let mut cancelled = Box::pin(topology.lock_registry());
        let mut waiting = Box::pin(topology.lock_registry());
        assert!(futures::poll!(cancelled.as_mut()).is_pending());
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        drop(cancelled);
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        drop(first);
        let last = tokio::time::timeout(std::time::Duration::from_secs(5), waiting)
            .await
            .unwrap();
        drop(last);
        assert!(std::sync::Weak::ptr_eq(
            &topology.log.lock().unwrap().registry,
            &std::sync::Weak::new()
        ));
    }

    /// The pending cold registry is created only after a failed rollback
    /// write, so its slot must not add idle bytes to a connected client.
    /// The budget is the pre-pending topology: the generation, the log
    /// mutex, and the registry slot mutex. The deque element type does not
    /// affect the header size being measured here.
    #[test]
    fn topology_size_pays_for_the_pending_slot() {
        #[allow(dead_code)]
        struct LegacyLog {
            entries: std::collections::VecDeque<(u64, u64)>,
            fingerprints: usize,
            floor: u64,
        }
        let legacy = size_of::<portable_atomic::AtomicU64>()
            + size_of::<std::sync::Mutex<LegacyLog>>()
            + size_of::<std::sync::Mutex<std::sync::Weak<async_lock::Mutex<()>>>>();
        assert!(
            size_of::<DeviceTopology>() <= legacy,
            "DeviceTopology={} B grew past its pre-pending size {legacy} B (log={} B)",
            size_of::<DeviceTopology>(),
            size_of::<std::sync::Mutex<super::TopologyLog>>(),
        );
    }

    /// Pending cold state is per topology and per group. A waiter fires
    /// only when its own devices settle under its own generation. A
    /// stale-generation waiter is dropped, never fired.
    #[tokio::test]
    async fn pending_cold_state_is_per_topology_and_per_group() {
        use std::sync::Arc;
        use wacore_binary::Jid;

        let topology = DeviceTopology::new();
        let other = DeviceTopology::new();
        let counter = Arc::new(portable_atomic::AtomicU64::new(7));
        let dev_a: Jid = "111:0@lid".parse().unwrap();
        let dev_b: Jid = "222:0@lid".parse().unwrap();
        assert_eq!(topology.sender_key_pending_bytes(), 0);
        assert!(!topology.has_pending_sender_key("group-a@g.us"));

        let (tx, mut rx) = futures::channel::oneshot::channel();
        topology.pend_sender_key_cold(
            "group-a@g.us",
            std::slice::from_ref(&dev_a),
            7,
            Arc::clone(&counter),
            Some(tx),
            None,
        );
        assert!(topology.has_pending_sender_key("group-a@g.us"));
        assert!(!topology.has_pending_sender_key("group-b@g.us"));
        assert!(
            !other.has_pending_sender_key("group-a@g.us"),
            "pending state never crosses topologies"
        );
        assert!(topology.sender_key_pending_bytes() > 0);

        topology.confirm_sender_key_pending(
            "group-b@g.us",
            std::slice::from_ref(&dev_a),
            crate::sender_key_device_cache::PendingSettle::ColdWrite,
        );
        assert!(
            futures::poll!(&mut rx).is_pending(),
            "confirming another group must not fire the waiter"
        );

        let (stale_tx, mut stale_rx) = futures::channel::oneshot::channel();
        topology.pend_sender_key_cold(
            "group-b@g.us",
            std::slice::from_ref(&dev_b),
            6,
            Arc::clone(&counter),
            Some(stale_tx),
            None,
        );
        topology.confirm_sender_key_pending(
            "group-b@g.us",
            std::slice::from_ref(&dev_b),
            crate::sender_key_device_cache::PendingSettle::ColdWrite,
        );
        assert!(
            matches!(
                futures::poll!(&mut stale_rx),
                std::task::Poll::Ready(Err(_))
            ),
            "a stale-generation waiter is dropped, not fired"
        );

        topology.confirm_sender_key_pending(
            "group-a@g.us",
            std::slice::from_ref(&dev_a),
            crate::sender_key_device_cache::PendingSettle::ColdWrite,
        );
        assert!(
            matches!(futures::poll!(&mut rx), std::task::Poll::Ready(Ok(()))),
            "the waiter fires once its devices settle"
        );
        assert!(!topology.has_pending_sender_key("group-a@g.us"));
        assert_eq!(topology.sender_key_pending_bytes(), 0);
    }

    fn members(users: &[&str]) -> MemberIndex {
        MemberIndex::from_users(users.iter().copied())
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn topology_entries_fit_the_original_generation_and_member_index() {
        let topology = DeviceTopology::new();
        topology.record(["a"]);
        let log = topology.log.lock().unwrap();
        let entry = log.entries.front().unwrap();
        assert_eq!(
            size_of_val(entry),
            size_of::<(u64, super::ChangedMembers)>()
        );
    }

    #[tokio::test]
    async fn forgetting_aliases_stales_snapshots_but_does_not_reject_group_data() {
        let topology = DeviceTopology::new();
        let guard = topology.lock_registry().await;
        let before = topology.current();
        topology.record_forget_registry(&guard, ["a", "alias", "a"]);
        let after = topology.current();
        assert_eq!(after, before + 1);
        let users = [members(&["a"]), members(&["alias"]), members(&["b"])];
        for user in &users[..2] {
            assert!(!topology.unchanged_for(before, user));
            assert!(topology.unchanged_for(after, user));
        }
        assert!(topology.unchanged_for(before, &users[2]));
        assert_eq!(topology.touched_since(before, &users).unwrap(), [false; 3]);
        topology.record(["alias"]);
        assert_eq!(
            topology.touched_since(before, &users).unwrap(),
            [false, true, false]
        );
        assert_eq!(topology.log.lock().unwrap().fingerprints, 3);
    }

    /// The whole point of the log: a memo whose generation went stale proves
    /// none of the changed users are in its group and re-stamps itself.
    #[test]
    fn an_unrelated_change_leaves_a_memo_provably_clean() {
        let topology = DeviceTopology::new();
        let stamped = topology.current();
        topology.record(["someone-else"]);

        assert!(topology.current() > stamped, "the generation must advance");
        assert!(topology.unchanged_for(stamped, &members(&["member"])));
        assert!(
            !topology.unchanged_for(stamped, &members(&["someone-else"])),
            "a change touching a member cannot be proven clean"
        );
    }

    #[tokio::test]
    async fn evicting_a_forget_discards_all_its_aliases_at_one_floor() {
        let topology = DeviceTopology::new();
        let guard = topology.lock_registry().await;
        topology.record_forget_registry(&guard, ["a", "b", "c", "d"]);
        let forgotten = topology.current();
        for _ in 0..TOPOLOGY_LOG_CAPACITY - 3 {
            topology.record(["newer"]);
        }
        let log = topology.log.lock().unwrap();
        assert_eq!(log.floor, forgotten);
        assert_eq!(log.fingerprints, TOPOLOGY_LOG_CAPACITY - 3);
        assert!(log.entries.front().unwrap().generation() > forgotten);
        drop(log);
        let candidates = [members(&["a"]), members(&["newer"])];
        assert!(topology.touched_since(forgotten - 1, &candidates).is_none());
        assert_eq!(
            topology.touched_since(forgotten, &candidates).unwrap(),
            [false, true]
        );
    }

    /// Growing into the bound must not raise it: past the cap the log evicts,
    /// and an evicted generation lifts the floor so anything older recomputes.
    #[test]
    fn overflowing_the_bound_evicts_and_poisons_older_generations() {
        let topology = DeviceTopology::new();
        let stamped = topology.current();
        for i in 0..TOPOLOGY_LOG_CAPACITY + 10 {
            topology.record([format!("user-{i}").as_str()]);
        }

        let held = topology.log.lock().unwrap().fingerprints;
        assert!(
            held <= TOPOLOGY_LOG_CAPACITY,
            "the log grew past its bound: {held} fingerprints"
        );
        assert!(
            !topology.unchanged_for(stamped, &members(&[])),
            "a generation behind the floor cannot be proven clean"
        );
        // Everything still in the log stays answerable, which is what the
        // eviction is trading the old entries for.
        let floor = topology.log.lock().unwrap().floor;
        assert!(topology.unchanged_for(floor, &members(&["absent"])));
    }

    /// One change over many users is one log entry costing one fingerprint
    /// per user: a refresh for a large group must fit without evicting the
    /// changes before it, or every memo older than the refresh recomputes.
    #[test]
    fn a_large_batch_is_one_change_and_fits() {
        let topology = DeviceTopology::new();
        topology.record(["earlier"]);
        let stamped = topology.current();
        let refreshed: Vec<String> = (0..768).map(|i| format!("member-{i}")).collect();
        topology.record(refreshed.iter().map(String::as_str));

        assert_eq!(topology.current(), stamped + 1, "one bump for the batch");
        assert_eq!(topology.log.lock().unwrap().entries.len(), 2);
        assert!(topology.unchanged_for(stamped, &members(&["unrelated"])));
        assert!(!topology.unchanged_for(stamped, &members(&["member-500"])));
        // The change before the batch is still in the log, so a memo stamped
        // before it is still provably clean of both.
        assert!(topology.unchanged_for(stamped - 1, &members(&["unrelated"])));
    }

    /// A single change larger than the whole bound cannot be kept: it lifts
    /// the floor to its own generation, so every memo older than it recomputes
    /// and one stamped after it is unaffected.
    #[test]
    fn an_oversized_change_poisons_only_what_precedes_it() {
        let topology = DeviceTopology::new();
        let stamped = topology.current();
        let huge: Vec<String> = (0..TOPOLOGY_LOG_CAPACITY + 1)
            .map(|i| format!("member-{i}"))
            .collect();
        topology.record(huge.iter().map(String::as_str));

        assert!(!topology.unchanged_for(stamped, &members(&[])));
        assert!(topology.unchanged_for(topology.current(), &members(&["member-1"])));
        assert_eq!(topology.log.lock().unwrap().fingerprints, 0);
    }

    /// A global change clears the log, so the generations it published must
    /// still be readable as "recompute" rather than as an empty (clean) log.
    #[test]
    fn a_global_change_poisons_every_earlier_generation() {
        let topology = DeviceTopology::new();
        topology.record(["a"]);
        let stamped = topology.current();
        topology.record_global();

        assert!(topology.log.lock().unwrap().entries.is_empty());
        assert!(
            !topology.unchanged_for(stamped, &members(&[])),
            "an emptied log must not read as nothing having changed"
        );
        assert!(topology.unchanged_for(topology.current(), &members(&["a"])));
    }

    /// The per-candidate form partitions one batch: only the candidates a
    /// change touched report `true`, including one reached through an alias.
    #[test]
    fn touched_since_partitions_candidates_in_one_probe() {
        let topology = DeviceTopology::new();
        let stamped = topology.current();
        topology.record(["changed"]);
        topology.record(["also-changed"]);

        let candidates = [
            members(&["stable"]),
            members(&["changed"]),
            members(&["stable-alias", "also-changed"]),
        ];
        assert_eq!(
            topology.touched_since(stamped, &candidates).unwrap(),
            [false, true, true]
        );
        assert_eq!(
            topology
                .touched_since(topology.current(), &candidates)
                .unwrap(),
            [false, false, false],
            "changes at or before the stamp are not reported"
        );
    }

    /// A floor past the stamp means the touched set is unprovable, so every
    /// candidate fails closed instead of reporting a partial partition.
    #[test]
    fn touched_since_fails_closed_past_the_log_floor() {
        let topology = DeviceTopology::new();
        let stamped = topology.current();
        topology.record(["changed"]);
        topology.record_global();

        assert_eq!(
            topology.touched_since(stamped, &[members(&["stable"])]),
            None
        );
        assert_eq!(
            topology
                .touched_since(topology.current(), &[members(&["stable"])])
                .unwrap(),
            [false]
        );
    }

    /// A published row whose repair delete fails must stop being
    /// served until a confirmed replacement lands, even though the
    /// host store still holds its bytes.
    #[tokio::test]
    async fn failed_repair_delete_suppresses_until_confirmed_replacement() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        struct FailingDeleteStore {
            rows: std::sync::Mutex<std::collections::HashMap<(String, String), Vec<u8>>>,
            fail_delete: AtomicBool,
        }

        #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
        #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
        impl wacore::store::cache::CacheStore for FailingDeleteStore {
            async fn get(
                &self,
                namespace: &str,
                key: &str,
            ) -> crate::cache_store::CacheResult<Option<Vec<u8>>> {
                Ok(self
                    .rows
                    .lock()
                    .unwrap()
                    .get(&(namespace.into(), key.into()))
                    .cloned())
            }

            async fn set(
                &self,
                namespace: &str,
                key: &str,
                value: &[u8],
                _: Option<std::time::Duration>,
            ) -> crate::cache_store::CacheResult<()> {
                self.rows
                    .lock()
                    .unwrap()
                    .insert((namespace.into(), key.into()), value.to_vec());
                Ok(())
            }

            async fn delete(
                &self,
                namespace: &str,
                key: &str,
            ) -> crate::cache_store::CacheResult<()> {
                if self.fail_delete.load(Ordering::Acquire) {
                    return Err(std::io::Error::other("synthetic delete failure").into());
                }
                self.rows
                    .lock()
                    .unwrap()
                    .remove(&(namespace.into(), key.into()));
                Ok(())
            }

            async fn clear(&self, namespace: &str) -> crate::cache_store::CacheResult<()> {
                self.rows
                    .lock()
                    .unwrap()
                    .retain(|(stored, _), _| stored != namespace);
                Ok(())
            }
        }

        let store = Arc::new(FailingDeleteStore {
            rows: std::sync::Mutex::new(Default::default()),
            fail_delete: AtomicBool::new(false),
        });
        let cache = super::DeviceRegistryCache::new(
            crate::cache_store::TypedCache::from_store(store.clone(), "device_registry", None),
            DeviceTopology::new(),
        );
        // A second client over the same host store and namespace
        // serves the same bytes through its own wrapper.
        let other = super::DeviceRegistryCache::new(
            crate::cache_store::TypedCache::from_store(store.clone(), "device_registry", None),
            DeviceTopology::new(),
        );
        let key: Arc<str> = Arc::from("15551234567");
        let record = |timestamp: i64| {
            Arc::new(DeviceListRecord {
                user: Arc::clone(&key),
                devices: [DeviceInfo::new(0, None)].into(),
                timestamp,
                phash: None,
                raw_id: None,
            })
        };

        assert!(
            cache
                .insert_published(key.clone(), record(1), [key.as_ref()])
                .await
        );
        assert!(cache.get(key.as_ref()).await.is_some());

        store.fail_delete.store(true, Ordering::Release);
        assert!(!cache.invalidate_published(key.as_ref()).await);
        assert!(
            cache.get(key.as_ref()).await.is_none(),
            "a failed repair delete must not leave the row readable"
        );
        assert!(
            other.get(key.as_ref()).await.is_none(),
            "suppression is scoped to the shared store, not the wrapper"
        );

        store.fail_delete.store(false, Ordering::Release);
        assert!(
            cache
                .insert_published(key.clone(), record(2), [key.as_ref()])
                .await
        );
        assert_eq!(
            cache.get(key.as_ref()).await.unwrap().timestamp,
            2,
            "a confirmed replacement clears the suppression"
        );
        assert_eq!(
            other.get(key.as_ref()).await.unwrap().timestamp,
            2,
            "the confirmed replacement is readable through every wrapper"
        );
    }
}
