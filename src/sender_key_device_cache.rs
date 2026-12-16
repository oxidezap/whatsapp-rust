//! In-memory cache for per-group sender key device tracking.
//! Avoids DB round-trips on group sends after the first.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use portable_atomic::AtomicU64;

use crate::cache::Cache;
use crate::cache_config::CacheEntryConfig;
use wacore::stats::hash_table_bytes;
use wacore_binary::Jid;

/// One tracked device of a user: which device it is, and whether it holds the
/// group's sender key.
///
/// `has_key` is an [`AtomicBool`] so `markForgetSenderKey` can flip one device
/// cold in place, matching WA Web's per-device participant-record update,
/// instead of invalidating the whole group and forcing the next send to re-read
/// and re-parse every row from the DB.
#[derive(Debug)]
struct DeviceWarmState {
    device_id: u16,
    has_key: AtomicBool,
}

#[derive(Debug)]
enum DeviceBucket<Many> {
    One(DeviceWarmState),
    Many(Many),
}

type StoredDevices = DeviceBucket<Box<[DeviceWarmState]>>;
type BuildingDevices = DeviceBucket<Vec<DeviceWarmState>>;

impl<Many: AsRef<[DeviceWarmState]>> DeviceBucket<Many> {
    fn as_slice(&self) -> &[DeviceWarmState] {
        match self {
            Self::One(state) => std::slice::from_ref(state),
            Self::Many(states) => states.as_ref(),
        }
    }
}

impl StoredDevices {
    fn heap_bytes(&self) -> usize {
        match self {
            Self::One(_) => 0,
            Self::Many(states) => size_of_val(states.as_ref()),
        }
    }
}

impl BuildingDevices {
    fn record(&mut self, device_id: u16, has_key: bool) {
        if let Some(existing) = device_state(self.as_slice(), device_id) {
            // PN/LID aliases can repeat (user, device). A conflicting row
            // counts as cold regardless of the order returned by the backend.
            if !has_key {
                existing.has_key.store(false, Ordering::Relaxed);
            }
            return;
        }

        let state = DeviceWarmState {
            device_id,
            has_key: AtomicBool::new(has_key),
        };
        match self {
            Self::One(existing) => {
                let first = DeviceWarmState {
                    device_id: existing.device_id,
                    has_key: AtomicBool::new(*existing.has_key.get_mut()),
                };
                let mut states = Vec::with_capacity(4);
                states.extend([first, state]);
                *self = Self::Many(states);
            }
            Self::Many(states) => states.push(state),
        }
    }

    fn finish(self) -> StoredDevices {
        match self {
            Self::One(state) => StoredDevices::One(state),
            Self::Many(mut states) => {
                sort_by_device_id(&mut states);
                StoredDevices::Many(states.into_boxed_slice())
            }
        }
    }
}

/// Pre-parsed, pre-indexed sender key device map for one group.
///
/// A single device lives inside its user bucket. Multiple devices form a
/// compact slice sorted by device id, which keeps the primary first without
/// a second hash table for the handful of devices each user can hold.
///
/// An in-place flip keeps the same `Arc`, so `generation` is the version stamp
/// the `skdm_warm_memo` compares to notice the change (pointer identity alone
/// cannot).
#[derive(Debug)]
pub(crate) struct SenderKeyDeviceMap {
    /// user → its devices, sorted by device id.
    ///
    /// Plain `Box<str>` keys: the sharing this map needs lives one level up
    /// (`Arc<SenderKeyDeviceMap>` in the cache), so per-user reference counts
    /// would buy nothing.
    devices: HashMap<Box<str>, StoredDevices>,
    /// Bumped on every in-place warm-state change. Same freshness contract the
    /// device-registry generation gives membership.
    generation: AtomicU64,
}

/// The state of `device_id` within one user's devices.
///
/// A linear scan, not a binary search: a user has a handful of devices, and at
/// that size the branch-free walk over 4-byte entries wins outright — the sort
/// is there for the primary shortcut below, not for this.
fn device_state(states: &[DeviceWarmState], device_id: u16) -> Option<&DeviceWarmState> {
    states.iter().find(|state| state.device_id == device_id)
}

/// Order a user's devices by id. Insertion sort because the slice is a handful
/// of entries built once per group load; a generic `sort_unstable_by` here
/// would instantiate pdqsort for a new element type, which #1353 measured at
/// 15.6 KiB of `.text`.
fn sort_by_device_id(states: &mut [DeviceWarmState]) {
    for i in 1..states.len() {
        let mut j = i;
        while j > 0 && states[j - 1].device_id > states[j].device_id {
            states.swap(j - 1, j);
            j -= 1;
        }
    }
}

impl SenderKeyDeviceMap {
    pub fn from_db_rows(rows: &[(String, bool)]) -> Self {
        // Deliberately unsized: `rows` counts devices, not users, so reserving
        // by it over-allocates the outer table by however many devices a user
        // averages — three, in a group whose members carry companions.
        let mut by_user: HashMap<Box<str>, BuildingDevices> = HashMap::new();

        for (jid_str, has_key) in rows {
            match jid_str.parse::<Jid>() {
                Ok(jid) => {
                    // `Box<str>: Borrow<str>`, so the repeat rows of a user
                    // that already has an entry cost a lookup instead of a
                    // fresh allocation per device.
                    match by_user.get_mut(jid.user.as_str()) {
                        Some(states) => states.record(jid.device, *has_key),
                        None => {
                            by_user.insert(
                                Box::from(jid.user.as_str()),
                                BuildingDevices::One(DeviceWarmState {
                                    device_id: jid.device,
                                    has_key: AtomicBool::new(*has_key),
                                }),
                            );
                        }
                    }
                }
                Err(e) => {
                    log::warn!("Skipping malformed device JID '{}': {}", jid_str, e);
                }
            }
        }

        let devices = by_user
            .into_iter()
            .map(|(user, states)| (user, states.finish()))
            .collect();

        Self {
            devices,
            generation: AtomicU64::new(0),
        }
    }

    /// Monotonic version stamp for the warm state. The `skdm_warm_memo` records
    /// this value and rejects its skip once it advances, so an in-place cold
    /// flip (which does not swap the `Arc`) is still detected. Load this BEFORE
    /// reading device state, so a racing flip stamps the memo as already stale.
    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    /// Single (user, device) lookup. Production resolves both lookups
    /// via `device_and_primary_warm`; tests read this per-device truth.
    #[cfg(test)]
    pub fn device_has_key(&self, user: &str, device: u16) -> Option<bool> {
        Some(
            device_state(self.devices.get(user)?.as_slice(), device)?
                .has_key
                .load(Ordering::Relaxed),
        )
    }

    /// WA Web warm gate (ParticipantStore.js): a device is warm only when it AND
    /// its primary (device 0) hold the key. Resolves the per-user inner map once
    /// so the two device lookups share a single outer (user-string) hash instead
    /// of re-hashing the user per call. A missing entry counts as cold.
    pub fn device_and_primary_warm(&self, user: &str, device: u16) -> bool {
        Self::bucket_device_and_primary_warm(self.devices.get(user), device)
    }

    pub(crate) fn consecutive_warm_device_lookup<'a>(&'a self) -> impl FnMut(&'a str, u16) -> bool {
        let mut previous: Option<(&str, Option<&StoredDevices>)> = None;
        move |user, device| {
            let bucket = match previous {
                Some((last, bucket)) if device != 0 && last == user => bucket,
                _ => {
                    let bucket = self.devices.get(user);
                    previous = Some((user, bucket));
                    bucket
                }
            };
            Self::bucket_device_and_primary_warm(bucket, device)
        }
    }

    fn bucket_device_and_primary_warm(bucket: Option<&StoredDevices>, device: u16) -> bool {
        let states = match bucket {
            Some(DeviceBucket::One(state)) => {
                return device == 0
                    && state.device_id == 0
                    && state.has_key.load(Ordering::Relaxed);
            }
            Some(DeviceBucket::Many(states)) => states,
            None => return false,
        };
        // Sorted by device id, so the primary is the first entry when it is
        // present at all — the check every warm device pays is a single load.
        let primary_warm = states
            .first()
            .is_some_and(|state| state.device_id == 0 && state.has_key.load(Ordering::Relaxed));
        primary_warm
            && (device == 0
                || device_state(states, device)
                    .is_some_and(|state| state.has_key.load(Ordering::Relaxed)))
    }

    /// Estimated bytes retained beyond this struct, including the hash table,
    /// boxed user strings, and device slices.
    ///
    /// One definition, shared by the cache's `memory_stats` and by the test
    /// that pins the per-device bound — a second copy would let the report and
    /// the bound drift apart, and the bound is the only thing standing between
    /// a layout change and a silent regression.
    #[inline(never)]
    pub(crate) fn retained_bytes(&self) -> usize {
        // The one table left goes through `hash_table_bytes`, which accounts
        // for the buckets hashbrown really owns rather than the entries that
        // fit in them; the per-user slices are exact, so they are summed by
        // iteration.
        hash_table_bytes(
            self.devices.capacity(),
            size_of::<(Box<str>, StoredDevices)>(),
        ) + self
            .devices
            .iter()
            .map(|(user, states)| user.len() + states.heap_bytes())
            .sum::<usize>()
    }
}

/// One rollback owed a completion signal once its cleanup settles.
/// The signal fires only while its connection generation is still
/// current; a stale-generation waiter is dropped (closing its
/// channel) when the generation retires, at the next pend or confirm
/// touch for its group, so error-only state cannot accumulate in
/// this registry forever.
struct PendingWaiter {
    generation: u64,
    counter: Arc<AtomicU64>,
    devices: Vec<Jid>,
    notify: futures::channel::oneshot::Sender<()>,
}

/// Why one device is pending. The two debts settle differently, so
/// they are separate flags rather than one state: a device can owe a
/// cold write from a rejected publish while a newer marking pass is
/// also reconciling it, and neither settlement may clear the other.
struct PendingDevice {
    jid: Jid,
    /// A confirmed cold write is owed: storage still calls the
    /// device warm for a stanza the server rejected, so the next
    /// send retries the write and redistributes meanwhile. Settled
    /// by that cold write landing, or by a replacement delivery the
    /// server acked — never by an optimistic warm mark, which a
    /// later nack can still undo.
    owed: bool,
    /// A warm marking write for this device is in flight and its
    /// topology reconciliation has not decided yet. Warm reads
    /// treat the device as cold until the pass settles, so a
    /// replacement companion registering at a removed device's id
    /// cannot inherit the in-flight mark. Settled only by that
    /// pass (or by a cold write serialized after it).
    reconciling: bool,
    /// The sending chain the debt belongs to. A rotation clears
    /// every mark and redistributes under a new chain, which makes
    /// an older debt moot and its cold retry actively wrong (it
    /// would erase the new chain's legitimate marks), so the retry
    /// drops debts whose chain is no longer current. `None` when
    /// the chain could not be read; those retry unconditionally.
    chain: Option<wacore::send::SenderChainIdentity>,
    /// Sequence of the pend that (re)asserted this owed debt. A
    /// delivery settles only debt pended before that delivery was
    /// sent: a forget requested after the send must survive its
    /// ack, however late the ack's warm write lands.
    owed_seq: u64,
}

#[derive(Default)]
struct PendingColdGroup {
    // Deduplicated on pend. Rollback device lists are one group's
    // failed targets, touched only on the error path, so a vec scan
    // beats hashing machinery here too.
    devices: Vec<PendingDevice>,
    waiters: Vec<PendingWaiter>,
}

/// Which settlement a confirm carries; each clears only the debt
/// it actually proves gone.
#[derive(Clone, Copy)]
pub(crate) enum PendingSettle {
    /// A cold write landed: both debts are gone.
    ColdWrite,
    /// The server acked a replacement delivery under this chain:
    /// owed cleanup stamped with the same chain (or unstamped) is
    /// moot; another chain's debt and in-flight reconciliation
    /// are not settled by it.
    Delivery(Option<wacore::send::SenderChainIdentity>, u64),
    /// The marking pass reconciled cleanly: only its own debt.
    Reconciled,
}

/// Per-client registry of sender-key marks that are not yet proven
/// truthful. A rollback whose targeted cold write failed registers
/// its devices as owed so the next send for the group retries the
/// write and treats the devices as cold meanwhile, instead of the
/// warm storage rows skipping their SKDM forever. A marking pass
/// registers its devices as reconciling before its warm write, so
/// no concurrent send reads the not-yet-reconciled mark as warm.
/// Hosted lazily on `DeviceTopology` (see there) so idle clients
/// allocate nothing for it and this inline cache type keeps its
/// exact size. In-memory only, like the undeleted-blob quarantine:
/// a restart loses the entries, and the surviving warm rows then
/// need the ordinary rediscovery paths.
pub(crate) struct PendingColdState {
    // Groups with pended cleanups are rare and few, and the vec is
    // absent on the ordinary path. A linear scan over that short vec
    // keeps hashing machinery for this registry out of the binary.
    groups: std::sync::Mutex<Option<Vec<(String, PendingColdGroup)>>>,
    /// Pend sequence source, global across groups and never reset
    /// when a group entry empties: a send's captured sequence must
    /// stay older than every debt pended after it, even one that
    /// recreates a removed entry.
    next_seq: AtomicU64,
}

impl PendingColdState {
    pub(crate) fn new() -> Self {
        Self {
            groups: std::sync::Mutex::new(None),
            next_seq: AtomicU64::new(0),
        }
    }

    fn group_entry<'a>(
        groups: &'a mut Vec<(String, PendingColdGroup)>,
        group_jid: &str,
    ) -> &'a mut PendingColdGroup {
        let pos = match groups.iter().position(|(group, _)| group == group_jid) {
            Some(pos) => pos,
            None => {
                groups.push((group_jid.to_string(), PendingColdGroup::default()));
                groups.len() - 1
            }
        };
        &mut groups[pos].1
    }

    fn pend_devices(
        entry: &mut PendingColdGroup,
        devices: &[Jid],
        chain: Option<wacore::send::SenderChainIdentity>,
        owed: bool,
        seq: u64,
    ) {
        for device in devices {
            match entry
                .devices
                .iter_mut()
                .find(|pending| &pending.jid == device)
            {
                Some(pending) => {
                    if owed {
                        // Owed is the stronger debt; its cold flip
                        // already covers the reconciling read gate.
                        pending.owed = true;
                        pending.reconciling = false;
                        pending.owed_seq = seq;
                    } else {
                        pending.reconciling = true;
                    }
                    if chain.is_some() && (owed || !pending.owed) {
                        pending.chain = chain;
                    }
                }
                None => entry.devices.push(PendingDevice {
                    jid: device.clone(),
                    owed,
                    reconciling: !owed,
                    chain,
                    owed_seq: seq,
                }),
            }
        }
    }

    /// Register `devices` as owing a confirmed cold write for the
    /// group. `notify`, when present, fires once none of the
    /// waiter's devices remain owed under its generation.
    #[inline(never)]
    pub(crate) fn pend(
        &self,
        group_jid: &str,
        devices: &[Jid],
        generation: u64,
        counter: Arc<AtomicU64>,
        notify: Option<futures::channel::oneshot::Sender<()>>,
        chain: Option<wacore::send::SenderChainIdentity>,
    ) {
        let mut groups = self.groups.lock().unwrap_or_else(|p| p.into_inner());
        let entry = Self::group_entry(groups.get_or_insert_default(), group_jid);
        let seq = self.next_seq.fetch_add(1, Ordering::AcqRel) + 1;
        Self::pend_devices(entry, devices, chain, true, seq);
        entry
            .waiters
            .retain(|waiter| waiter.counter.load(Ordering::Acquire) == waiter.generation);
        // A reconnect may have retired this generation after the
        // caller checked it and before this lock: registering the
        // sender then would strand the settler on a channel no
        // retirement scan will revisit. The debt itself is kept.
        if let Some(notify) = notify
            && counter.load(Ordering::Acquire) == generation
        {
            entry.waiters.push(PendingWaiter {
                generation,
                counter,
                devices: devices.to_vec(),
                notify,
            });
        }
    }

    /// Register `devices` as reconciling for one marking pass. No
    /// waiter rides this debt; the pass itself settles it.
    #[inline(never)]
    pub(crate) fn pend_reconciling(
        &self,
        group_jid: &str,
        devices: &[Jid],
        chain: Option<wacore::send::SenderChainIdentity>,
    ) {
        let mut groups = self.groups.lock().unwrap_or_else(|p| p.into_inner());
        let entry = Self::group_entry(groups.get_or_insert_default(), group_jid);
        Self::pend_devices(entry, devices, chain, false, 0);
    }

    /// Devices of this group still owing a confirmed cold write.
    /// Empty (and unallocated) when nothing is owed.
    #[cfg(test)]
    pub(crate) fn pending_devices(&self, group_jid: &str) -> Vec<Jid> {
        let groups = self.groups.lock().unwrap_or_else(|p| p.into_inner());
        groups
            .as_ref()
            .and_then(|groups| groups.iter().find(|(group, _)| group == group_jid))
            .map(|(_, entry)| {
                entry
                    .devices
                    .iter()
                    .filter(|pending| pending.owed)
                    .map(|pending| pending.jid.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Owed devices with the chain each debt belongs to, for the
    /// retry that must not clear a successor chain's marks.
    #[inline(never)]
    pub(crate) fn owed_devices(
        &self,
        group_jid: &str,
    ) -> Vec<(Jid, Option<wacore::send::SenderChainIdentity>)> {
        let groups = self.groups.lock().unwrap_or_else(|p| p.into_inner());
        groups
            .as_ref()
            .and_then(|groups| groups.iter().find(|(group, _)| group == group_jid))
            .map(|(_, entry)| {
                entry
                    .devices
                    .iter()
                    .filter(|pending| pending.owed)
                    .map(|pending| (pending.jid.clone(), pending.chain))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[inline(never)]
    pub(crate) fn has_pending(&self, group_jid: &str) -> bool {
        let groups = self.groups.lock().unwrap_or_else(|p| p.into_inner());
        groups
            .as_ref()
            .and_then(|groups| groups.iter().find(|(group, _)| group == group_jid))
            .is_some_and(|(_, entry)| entry.devices.iter().any(|pending| pending.owed))
    }

    /// Current global pend sequence: a delivery sent now
    /// settles owed debt through this sequence and no newer.
    #[inline(never)]
    pub(crate) fn global_pending_seq(&self) -> u64 {
        self.next_seq.load(Ordering::Acquire)
    }

    /// Settle `done` devices per `settle`. Waiters whose devices
    /// are no longer owed under their generation fire after the
    /// lock drops; stale waiters are dropped instead of retained.
    #[inline(never)]
    pub(crate) fn confirm(&self, group_jid: &str, done: &[Jid], settle: PendingSettle) {
        let fired: Vec<futures::channel::oneshot::Sender<()>> = {
            let mut groups = self.groups.lock().unwrap_or_else(|p| p.into_inner());
            let Some(entries) = groups.as_mut() else {
                return;
            };
            let Some(pos) = entries.iter().position(|(group, _)| group == group_jid) else {
                return;
            };
            let entry = &mut entries[pos].1;
            // The pending subset is usually a handful of devices, so
            // the linear scan wins; only a group-sized settle pays
            // for a set instead of a quadratic scan under the lock.
            let done_set = (done.len() > 32 && entry.devices.len() > 32)
                .then(|| done.iter().collect::<std::collections::HashSet<_>>());
            for pending in &mut entry.devices {
                if done_set.as_ref().map_or_else(
                    || done.contains(&pending.jid),
                    |set| set.contains(&pending.jid),
                ) {
                    match settle {
                        PendingSettle::ColdWrite => {
                            pending.owed = false;
                            pending.reconciling = false;
                        }
                        PendingSettle::Delivery(chain, through_seq) => {
                            if (pending.chain.is_none() || pending.chain == chain)
                                && pending.owed_seq <= through_seq
                            {
                                pending.owed = false;
                            }
                        }
                        PendingSettle::Reconciled => pending.reconciling = false,
                    }
                }
            }
            entry
                .devices
                .retain(|pending| pending.owed || pending.reconciling);
            let mut fired = Vec::new();
            let mut remaining = Vec::new();
            for waiter in std::mem::take(&mut entry.waiters) {
                if waiter.counter.load(Ordering::Acquire) != waiter.generation {
                    continue;
                }
                if waiter.devices.iter().any(|device| {
                    entry
                        .devices
                        .iter()
                        .any(|pending| pending.owed && &pending.jid == device)
                }) {
                    remaining.push(waiter);
                } else {
                    fired.push(waiter.notify);
                }
            }
            entry.waiters = remaining;
            if entry.devices.is_empty() && entry.waiters.is_empty() {
                entries.remove(pos);
            }
            if entries.is_empty() {
                *groups = None;
            }
            fired
        };
        for tx in fired {
            let _ = tx.send(());
        }
    }

    /// Drop every waiter whose connection generation has retired,
    /// closing its channel so the settler stops retaining the wire
    /// it was holding for a confirmation that can no longer fire.
    /// The owed devices stay: the cleanup debt survives reconnects.
    #[inline(never)]
    pub(crate) fn retire_stale_waiters(&self) {
        let mut groups = self.groups.lock().unwrap_or_else(|p| p.into_inner());
        let Some(entries) = groups.as_mut() else {
            return;
        };
        for (_, entry) in entries.iter_mut() {
            entry
                .waiters
                .retain(|waiter| waiter.counter.load(Ordering::Acquire) == waiter.generation);
        }
        entries.retain(|(_, entry)| !entry.devices.is_empty() || !entry.waiters.is_empty());
        if entries.is_empty() {
            *groups = None;
        }
    }

    /// Flip this group's pending devices cold in a freshly loaded
    /// map, so a reload from still-warm storage rows cannot
    /// resurrect a distribution the pending cleanup already owes
    /// or a mark whose reconciliation has not decided. No-op when
    /// nothing pends for the group.
    #[inline(never)]
    pub(crate) fn apply_pending(&self, group_jid: &str, map: &SenderKeyDeviceMap) {
        let groups = self.groups.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = groups
            .as_ref()
            .and_then(|groups| groups.iter().find(|(group, _)| group == group_jid))
        {
            flip_devices_cold(map, &mut entry.1.devices.iter().map(|pending| &pending.jid));
        }
    }

    /// Retained bytes of the pending devices and waiters, for the
    /// memory report. Zero when nothing pends.
    #[inline(never)]
    pub(crate) fn retained_bytes(&self) -> u64 {
        let groups = self.groups.lock().unwrap_or_else(|p| p.into_inner());
        let Some(groups) = groups.as_ref() else {
            return 0;
        };
        let mut bytes = (groups.capacity() * size_of::<(String, PendingColdGroup)>()) as u64;
        // Heap bytes only: an inline CompactString user already sits
        // inside the Jid counted by the capacity terms above.
        fn user_heap_bytes(jid: &Jid) -> u64 {
            if jid.user.is_heap_allocated() {
                jid.user.capacity() as u64
            } else {
                0
            }
        }
        for (group, entry) in groups {
            bytes += group.capacity() as u64;
            bytes += (entry.devices.capacity() * size_of::<PendingDevice>()) as u64;
            bytes += entry
                .devices
                .iter()
                .map(|pending| user_heap_bytes(&pending.jid))
                .sum::<u64>();
            bytes += (entry.waiters.capacity() * size_of::<PendingWaiter>()) as u64;
            for waiter in &entry.waiters {
                bytes += waiter.devices.capacity() as u64 * size_of::<Jid>() as u64;
                bytes += waiter.devices.iter().map(user_heap_bytes).sum::<u64>();
            }
        }
        bytes
    }
}

/// Flip devices cold in place, advancing the map generation once iff
/// at least one device actually transitioned. A device already cold
/// must not advance the generation, or a retry storm would churn the
/// warm memo with no-op misses.
#[inline(never)]
fn flip_devices_cold(map: &SenderKeyDeviceMap, devices: &mut dyn Iterator<Item = &Jid>) {
    let mut changed = false;
    for jid in devices {
        if let Some(states) = map.devices.get(jid.user.as_str())
            && let Some(state) = device_state(states.as_slice(), jid.device)
            && state.has_key.swap(false, Ordering::Relaxed)
        {
            changed = true;
        }
    }
    if changed {
        // Release publishes the flip(s); the memo's Acquire load of the
        // generation then also observes the cold state.
        map.generation.fetch_add(1, Ordering::Release);
    }
}

pub(crate) struct SenderKeyDeviceCache {
    inner: Cache<String, Arc<SenderKeyDeviceMap>>,
}

impl SenderKeyDeviceCache {
    pub(crate) fn new(config: &CacheEntryConfig) -> Self {
        Self {
            inner: config.build_with_tti(),
        }
    }

    pub(crate) fn new_on(
        config: &CacheEntryConfig,
        runtime: &Arc<dyn wacore::runtime::Runtime>,
    ) -> Self {
        let mut cache = Self::new(config);
        cache.inner = cache.inner.on_runtime(runtime);
        cache
    }

    /// Atomically get-or-init: returns cached value or runs `init` once per key.
    /// Concurrent callers for the same key share the single init result.
    pub(crate) async fn get_or_init<F>(&self, group_jid: &str, init: F) -> Arc<SenderKeyDeviceMap>
    where
        F: Future<Output = Arc<SenderKeyDeviceMap>> + wacore::sync_marker::MaybeSend,
    {
        self.inner.get_with_by_ref(group_jid, init).await
    }

    pub(crate) async fn invalidate(&self, group_jid: &str) {
        self.inner.invalidate(group_jid).await;
    }

    /// Flip the given devices to `has_key=false` in place, if this group's map
    /// is cached, and bump the map's generation so the `skdm_warm_memo` re-runs
    /// its target filter. Matches WA Web's per-device `markForgetSenderKey`: no
    /// whole-group invalidation, so a storm of retry receipts never forces the
    /// next send to re-read every row. A device absent from the map is already
    /// cold, so it is skipped. The DB write is the source of truth; this only
    /// keeps a live cache entry consistent with it. On a cache miss the next
    /// send rebuilds from the DB, which already carries the write.
    #[inline(never)]
    pub(crate) async fn mark_forgotten<'a>(
        &self,
        group_jid: &str,
        mut devices: impl Iterator<Item = &'a Jid> + Send,
    ) {
        let Some(map) = self.inner.get(group_jid).await else {
            return;
        };
        flip_devices_cold(&map, &mut devices);
    }

    /// Drop cache entries whose map indexes the given (user, device_id). Needed
    /// after a device is removed: a future re-add of the same device_id would
    /// otherwise hit a stale `has_key=true` entry and skip SKDM redistribution.
    pub(crate) async fn invalidate_entries_for_device(&self, user: &str, device_id: u16) {
        // Reliable awaited snapshot, not the best-effort `iter()`: a skipped
        // entry here would leave a stale `has_key=true` and drop a later SKDM
        // fanout for a re-added device.
        let to_drop: Vec<String> = self
            .inner
            .snapshot_entries()
            .await
            .into_iter()
            .filter_map(|(group_jid, map)| {
                map.devices
                    .get(user)
                    .and_then(|states| device_state(states.as_slice(), device_id))
                    .map(|_| group_jid.as_ref().clone())
            })
            .collect();
        for g in to_drop {
            self.inner.invalidate(&g).await;
        }
    }

    /// Approximate entry count plus estimated retained bytes.
    pub(crate) async fn memory_stats(&self) -> wacore::stats::CollectionStats {
        self.inner
            .memory_stats(|k, v| k.capacity() + v.retained_bytes())
            .await
    }

    /// Sweep maps idle past their TTI. Driven by
    /// [`Client::run_cache_maintenance`].
    ///
    /// [`Client::run_cache_maintenance`]: crate::client::Client::run_cache_maintenance
    pub(crate) async fn run_pending_tasks(&self) {
        self.inner.run_pending_tasks().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache_config::CacheEntryConfig;

    fn cache() -> SenderKeyDeviceCache {
        SenderKeyDeviceCache::new(&CacheEntryConfig::new(None, 100))
    }

    #[tokio::test]
    async fn mark_forgotten_flips_in_place_without_invalidating() {
        let c = cache();
        let group = "120363000000000001@g.us";
        let map0 = c
            .get_or_init(group, async {
                Arc::new(SenderKeyDeviceMap::from_db_rows(&[
                    ("111:0@lid".to_string(), true),
                    ("111:5@lid".to_string(), true),
                    ("222:0@lid".to_string(), true),
                ]))
            })
            .await;
        let gen_before = map0.generation();

        let dev5: Jid = "111:5@lid".parse().unwrap();
        c.mark_forgotten(group, std::iter::once(&dev5)).await;

        // Still cached (no whole-group invalidation): reading it must not run
        // the init closure.
        let map = c
            .get_or_init(group, async { panic!("group was invalidated") })
            .await;
        // The forgotten device is cold; its sibling and the other user are
        // untouched, which the blunt whole-group invalidate could not preserve.
        assert_eq!(map.device_has_key("111", 5), Some(false));
        assert_eq!(map.device_has_key("111", 0), Some(true));
        assert_eq!(map.device_has_key("222", 0), Some(true));
        assert!(!map.device_and_primary_warm("111", 5));
        assert!(map.device_and_primary_warm("222", 0));
        // Same Arc, advanced generation: the warm memo detects the change.
        assert!(Arc::ptr_eq(&map0, &map));
        assert_ne!(map.generation(), gen_before);

        // A mark for a device the map doesn't hold changes nothing, so the
        // generation must not advance (no spurious memo miss).
        let gen_after = map.generation();
        let absent: Jid = "999:0@lid".parse().unwrap();
        c.mark_forgotten(group, std::iter::once(&absent)).await;
        assert_eq!(
            map.generation(),
            gen_after,
            "no-op mark must not bump generation"
        );

        // Re-marking an already-cold device it DOES hold is also a no-op: the
        // flag is already false, so a retry storm must not churn the generation.
        c.mark_forgotten(group, std::iter::once(&dev5)).await;
        assert_eq!(
            map.generation(),
            gen_after,
            "duplicate cold mark must not bump generation"
        );
    }

    #[tokio::test]
    async fn mark_forgotten_flips_a_mixed_batch_and_bumps_once() {
        let c = cache();
        let group = "120363000000000001@g.us";
        let map = c
            .get_or_init(group, async {
                Arc::new(SenderKeyDeviceMap::from_db_rows(&[
                    ("111:0@lid".to_string(), true),
                    ("111:5@lid".to_string(), true),
                    ("222:0@lid".to_string(), true),
                ]))
            })
            .await;
        let gen_before = map.generation();

        // One receipt naming two present devices and one the map doesn't hold:
        // both present flip cold, the absent one is skipped, and the whole batch
        // advances the generation exactly once (not once per device).
        let d0: Jid = "111:0@lid".parse().unwrap();
        let d5: Jid = "111:5@lid".parse().unwrap();
        let absent: Jid = "333:0@lid".parse().unwrap();
        c.mark_forgotten(group, [&d0, &d5, &absent].into_iter())
            .await;

        assert_eq!(map.device_has_key("111", 0), Some(false));
        assert_eq!(map.device_has_key("111", 5), Some(false));
        assert_eq!(map.device_has_key("222", 0), Some(true));
        assert_eq!(
            map.generation(),
            gen_before + 1,
            "a batch of flips bumps the generation exactly once"
        );
    }

    #[test]
    fn consecutive_lookup_observes_primary_invalidation() {
        let map = SenderKeyDeviceMap::from_db_rows(&[
            ("111:0@lid".to_owned(), true),
            ("111:2@lid".to_owned(), true),
            ("222:0@lid".to_owned(), true),
        ]);
        let mut is_warm = map.consecutive_warm_device_lookup();

        assert!(is_warm("111", 2));
        let primary = device_state(map.devices.get("111").unwrap().as_slice(), 0).unwrap();
        primary.has_key.store(false, Ordering::Relaxed);
        assert!(!is_warm("111", 2));
        assert!(is_warm("222", 0));
        assert!(!is_warm("111", 0));
    }

    #[test]
    fn warm_gate_requires_both_device_and_primary() {
        // WA Web's ParticipantStore gate: a device is warm only when it AND its
        // primary (device 0) both hold the key. This is the per-device SKDM
        // targeting decision, so pin every branch.
        let m = SenderKeyDeviceMap::from_db_rows(&[
            ("111:0@lid".to_string(), true),  // primary warm
            ("111:5@lid".to_string(), true),  // secondary warm
            ("222:0@lid".to_string(), false), // primary cold
            ("222:7@lid".to_string(), true),  // secondary warm, primary cold
            ("333:9@lid".to_string(), true),  // secondary warm, no primary row
        ]);

        // Device and its primary both warm.
        assert!(m.device_and_primary_warm("111", 5));
        assert!(m.device_and_primary_warm("111", 0));
        // Secondary is warm but the primary is cold: the whole user is cold.
        assert!(!m.device_and_primary_warm("222", 7));
        // The primary itself when cold.
        assert!(!m.device_and_primary_warm("222", 0));
        // Secondary present but the primary row is absent: absent counts as cold.
        assert!(!m.device_and_primary_warm("333", 9));
        // A user the map never saw is cold.
        assert!(!m.device_and_primary_warm("999", 0));
    }

    /// The warm gate reads the primary off the front of the slice, so the sort
    /// is load-bearing: rows arrive in whatever order the DB hands them, and an
    /// unsorted slice would report a user with a warm primary as cold and
    /// redistribute their sender key on every single send.
    /// The index keys on the parsed jid's user and device, so rows differing
    /// only in server collapse onto one slot — the shape an addressing-mode
    /// migration leaves behind, with the same member stored under both
    /// `@s.whatsapp.net` and `@lid`. Whichever order they arrive in, the
    /// collapse must land cold: a spurious redistribution costs one SKDM,
    /// while a spurious warm reading skips a distribution the device needed
    /// and leaves it unable to read the message.
    #[test]
    fn conflicting_duplicate_rows_collapse_to_cold() {
        for rows in [
            [
                ("111:0@lid".to_string(), true),
                ("111:0@s.whatsapp.net".to_string(), false),
            ],
            [
                ("111:0@lid".to_string(), false),
                ("111:0@s.whatsapp.net".to_string(), true),
            ],
        ] {
            let m = SenderKeyDeviceMap::from_db_rows(&rows);
            assert_eq!(
                m.device_has_key("111", 0),
                Some(false),
                "conflicting rows {rows:?} must read cold"
            );
            assert!(!m.device_and_primary_warm("111", 0));
        }

        // Agreeing duplicates keep their value — the collapse must not turn a
        // genuinely warm device cold and redistribute on every send.
        let m = SenderKeyDeviceMap::from_db_rows(&[
            ("111:0@lid".to_string(), true),
            ("111:0@s.whatsapp.net".to_string(), true),
        ]);
        assert_eq!(m.device_has_key("111", 0), Some(true));
        assert!(m.device_and_primary_warm("111", 0));
    }

    #[test]
    fn devices_are_ordered_whatever_order_the_rows_arrive_in() {
        let m = SenderKeyDeviceMap::from_db_rows(&[
            ("111:9@lid".to_string(), true),
            ("111:5@lid".to_string(), true),
            ("111:0@lid".to_string(), true),
            ("222:3@lid".to_string(), true),
            ("222:0@lid".to_string(), false),
        ]);

        assert!(m.device_and_primary_warm("111", 9));
        assert!(m.device_and_primary_warm("111", 5));
        assert!(m.device_and_primary_warm("111", 0));
        // Primary cold, and it is not the first row of its user either.
        assert!(!m.device_and_primary_warm("222", 3));
        assert!(!m.device_and_primary_warm("222", 0));
        // Every device is still individually addressable after the reorder.
        assert_eq!(m.device_has_key("111", 9), Some(true));
        assert_eq!(m.device_has_key("222", 3), Some(true));
        assert_eq!(m.device_has_key("222", 0), Some(false));
    }

    /// A user whose primary row is missing entirely: the shortcut must read
    /// that as cold rather than mistaking the lowest device it does have for
    /// the primary.
    #[test]
    fn a_user_without_a_primary_row_is_cold() {
        let m = SenderKeyDeviceMap::from_db_rows(&[
            ("111:5@lid".to_string(), true),
            ("111:9@lid".to_string(), true),
        ]);

        assert!(!m.device_and_primary_warm("111", 5));
        assert!(!m.device_and_primary_warm("111", 9));
        assert_eq!(m.device_has_key("111", 5), Some(true));
    }

    #[test]
    fn from_db_rows_skips_malformed_and_keeps_valid() {
        // A corrupt or partially-migrated row must not poison the whole map: bad
        // JIDs are skipped (logged) and the valid devices still index correctly.
        let m = SenderKeyDeviceMap::from_db_rows(&[
            ("111:0@lid".to_string(), true),
            ("not-a-jid".to_string(), true), // unknown server → skipped
            ("111:xx@lid".to_string(), true), // non-numeric device → skipped
            ("222:0@lid".to_string(), false),
        ]);

        assert_eq!(m.device_has_key("111", 0), Some(true));
        assert_eq!(m.device_has_key("222", 0), Some(false));
        // The malformed rows produced no entries at all.
        assert_eq!(m.device_has_key("not-a-jid", 0), None);
        assert_eq!(m.device_has_key("111", 1), None);
    }

    #[test]
    fn singleton_rows_keep_the_state_inline_after_alias_conflicts() {
        let map = SenderKeyDeviceMap::from_db_rows(&[
            ("12345:0@lid".into(), true),
            ("12345:0@s.whatsapp.net".into(), false),
            ("23456:5@lid".into(), true),
            ("34567:0@lid".into(), true),
        ]);
        assert!(
            map.devices
                .values()
                .all(|bucket| matches!(bucket, DeviceBucket::One(_)))
        );
        assert_eq!(map.device_has_key("12345", 0), Some(false));
        assert!(!map.device_and_primary_warm("12345", 0));
        assert!(!map.device_and_primary_warm("23456", 5));
        assert!(map.device_and_primary_warm("34567", 0));
        assert!(!map.device_and_primary_warm("34567", 5));
        assert_eq!(
            map.retained_bytes(),
            hash_table_bytes(
                map.devices.capacity(),
                size_of::<(Box<str>, StoredDevices)>()
            ) + 15
        );
    }

    /// A group's sender-key map stays resident for as long as the group is
    /// warm, and there is one per group, so its cost per tracked device is a
    /// bound rather than a comment. Uses the same 1024x3 shape as the device
    /// memo test in `device_registry`, since the two sit side by side behind
    /// every group send. Budget: rebaseline per
    /// [layout asserts](../agent_docs/testing.md).
    #[test]
    fn retained_bytes_per_device_stay_bounded() {
        const USERS: usize = 1024;
        const DEVICES_PER_USER: usize = 3;

        let mut rows = Vec::with_capacity(USERS * DEVICES_PER_USER);
        for i in 0..USERS {
            for device in 0..DEVICES_PER_USER {
                rows.push((format!("1000000{i:08}:{device}@lid"), true));
            }
        }
        let map = SenderKeyDeviceMap::from_db_rows(&rows);
        let expected = hash_table_bytes(
            map.devices.capacity(),
            size_of::<(Box<str>, StoredDevices)>(),
        ) + map
            .devices
            .iter()
            .map(|(user, states)| user.len() + size_of_val(states.as_slice()))
            .sum::<usize>();
        assert_eq!(
            map.retained_bytes(),
            expected,
            "sender-key accounting must not retain the removed Arc headers"
        );

        let per_device =
            (size_of::<SenderKeyDeviceMap>() + map.retained_bytes()) / (USERS * DEVICES_PER_USER);
        assert!(
            per_device <= 36,
            "a warm 1024-user sender-key map must stay within 36 B per device, got {per_device}"
        );
    }

    /// The two pending debts settle independently: an acked
    /// delivery clears owed cleanup but not an in-flight
    /// reconciliation, a clean reconciliation clears only itself,
    /// and a cold write clears both. The waiter fires exactly when
    /// its owed debt clears.
    #[test]
    fn reconciling_does_not_relabel_owed_cleanup() {
        use wacore::libsignal::protocol::{KeyPair, SenderKeyRecord};
        fn chain(id: u32) -> wacore::send::SenderChainIdentity {
            let pair = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
            let mut record = SenderKeyRecord::new_empty();
            record
                .add_sender_key_state(
                    3,
                    id,
                    0,
                    &[7u8; 32],
                    pair.public_key,
                    Some(pair.private_key),
                )
                .unwrap();
            wacore::send::SenderChainIdentity::from_record(&record).unwrap()
        }
        let state = PendingColdState::new();
        let group = "120363000000000001@g.us";
        let device: Jid = "111:5@lid".parse().unwrap();
        let old = chain(1);
        let current = chain(2);
        state.pend(
            group,
            std::slice::from_ref(&device),
            1,
            Arc::new(AtomicU64::new(1)),
            None,
            Some(old),
        );
        state.pend_reconciling(group, std::slice::from_ref(&device), Some(current));
        assert_eq!(state.owed_devices(group), vec![(device, Some(old))]);
    }

    #[test]
    fn pending_debts_settle_independently() {
        let state = PendingColdState::new();
        let group = "120363000000000001@g.us";
        let dev: Jid = "111:5@lid".parse().unwrap();
        let counter = Arc::new(AtomicU64::new(3));
        let (tx, mut rx) = futures::channel::oneshot::channel();
        state.pend(
            group,
            std::slice::from_ref(&dev),
            3,
            Arc::clone(&counter),
            Some(tx),
            None,
        );
        state.pend_reconciling(group, std::slice::from_ref(&dev), None);
        assert!(state.has_pending(group));

        // Reconciliation alone does not settle the owed cleanup.
        state.confirm(group, std::slice::from_ref(&dev), PendingSettle::Reconciled);
        assert!(state.has_pending(group));
        assert!(matches!(rx.try_recv(), Ok(None)));

        // Re-pend the reconciliation; delivery settles owed only,
        // so the device still flips cold on map load.
        state.pend_reconciling(group, std::slice::from_ref(&dev), None);
        state.confirm(
            group,
            std::slice::from_ref(&dev),
            PendingSettle::Delivery(None, u64::MAX),
        );
        assert!(!state.has_pending(group));
        assert!(matches!(rx.try_recv(), Ok(Some(()))));
        let map = SenderKeyDeviceMap::from_db_rows(&[("111:5@lid".to_string(), true)]);
        state.apply_pending(group, &map);
        assert_eq!(
            map.device_has_key("111", 5),
            Some(false),
            "a reconciling mark still reads cold after delivery settles owed"
        );

        state.confirm(group, std::slice::from_ref(&dev), PendingSettle::ColdWrite);
        let map = SenderKeyDeviceMap::from_db_rows(&[("111:5@lid".to_string(), true)]);
        state.apply_pending(group, &map);
        assert_eq!(map.device_has_key("111", 5), Some(true));
        assert_eq!(state.retained_bytes(), 0);
    }

    /// A delivery sent before a forget was pended must not settle
    /// that newer debt when its ack lands; a delivery sent after
    /// the pend settles it.
    #[test]
    fn delivery_settles_only_debt_pended_before_it() {
        let state = PendingColdState::new();
        let group = "120363000000000001@g.us";
        let dev: Jid = "111:5@lid".parse().unwrap();
        let counter = Arc::new(AtomicU64::new(3));
        let sent_before_forget = state.global_pending_seq();
        state.pend(
            group,
            std::slice::from_ref(&dev),
            3,
            Arc::clone(&counter),
            None,
            None,
        );
        state.confirm(
            group,
            std::slice::from_ref(&dev),
            PendingSettle::Delivery(None, sent_before_forget),
        );
        assert!(state.has_pending(group), "older ack cleared newer forget");
        let sent_after_forget = state.global_pending_seq();
        state.confirm(
            group,
            std::slice::from_ref(&dev),
            PendingSettle::Delivery(None, sent_after_forget),
        );
        assert!(!state.has_pending(group));

        // The entry emptied and was removed; a recreated entry must
        // not reuse the sequence the older delivery captured.
        state.pend(
            group,
            std::slice::from_ref(&dev),
            3,
            Arc::clone(&counter),
            None,
            None,
        );
        state.confirm(
            group,
            std::slice::from_ref(&dev),
            PendingSettle::Delivery(None, sent_after_forget),
        );
        assert!(
            state.has_pending(group),
            "recreated entry reused a settled sequence"
        );
    }

    /// Retiring a generation drops its waiters (closing their
    /// channels) without discarding the owed devices.
    #[test]
    fn retire_stale_waiters_keeps_owed_devices() {
        let state = PendingColdState::new();
        let group = "120363000000000001@g.us";
        let dev: Jid = "111:5@lid".parse().unwrap();
        let counter = Arc::new(AtomicU64::new(3));
        let (tx, mut rx) = futures::channel::oneshot::channel();
        state.pend(
            group,
            std::slice::from_ref(&dev),
            3,
            Arc::clone(&counter),
            Some(tx),
            None,
        );
        counter.store(4, Ordering::Release);
        state.retire_stale_waiters();
        assert!(
            rx.try_recv().is_err(),
            "the retired waiter's channel closes"
        );
        assert_eq!(state.pending_devices(group), vec![dev]);
        assert!(state.has_pending(group));
    }

    #[tokio::test]
    async fn mark_forgotten_is_noop_on_cache_miss() {
        let c = cache();
        let dev: Jid = "111:0@lid".parse().unwrap();
        // No entry for this group: must not panic or create one.
        c.mark_forgotten("120363000000000009@g.us", std::iter::once(&dev))
            .await;
        let map = c
            .get_or_init("120363000000000009@g.us", async {
                Arc::new(SenderKeyDeviceMap::from_db_rows(&[]))
            })
            .await;
        assert!(map.is_empty());
    }
}
