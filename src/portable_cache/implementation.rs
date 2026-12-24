//! Portable in-process cache: the client's sole cache backend, on every target
//! including wasm32.
//!
//! TTL/TTI use the monotonic [`wacore::time::Instant`] (not the wall clock),
//! so expiry is immune to system-clock jumps. Provides capacity + TTL/TTI
//! eviction and an async, single-flight `get_with`.
//!
//! `get_with` / `get_with_by_ref` are single-flight: concurrent inits for the
//! same missing key run the initializer once.

use async_lock::{Mutex as AsyncMutex, RwLock};
use hashbrown::HashTable;
use hashbrown::hash_table::OccupiedEntry;
use std::borrow::Borrow;
use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasher, Hash, RandomState};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use wacore::runtime::BoxFuture;
use wacore::sync_marker::MaybeSend;
use wacore::time::Instant;

/// How far an entry's recorded access time may lag the real access before
/// [`PortableCache::get`] renews it under the write lock, as a divisor of the
/// TTI.
///
/// Renewal only exists to keep an in-use entry from idling out, so it does not
/// have to be exact. Skipping it leaves the stamp at most `tti / this` behind,
/// which can only expire an entry that much *early*, never keep an expired one
/// alive. In exchange a hot key leaves the read path only at a window boundary
/// rather than on every lookup, so a read-saturated cache no longer serialises
/// behind a writer.
const TTI_RENEWAL_DIVISOR: u32 = 16;

/// Coordination entries may all be pinned. Bound each insertion's scan work
/// rather than repeatedly walking the growing map without finding a victim.
const GUARDED_EVICTION_PROBES: usize = 64;
fn expiry_cutoff(now: Instant, duration: Option<Duration>) -> Option<Instant> {
    let duration = duration?;
    if duration.is_zero() {
        // Zero also expires stamps ahead of the clock because elapsed time saturates.
        return Some(Instant::ZERO + Duration::MAX);
    }
    (now.saturating_duration_since(Instant::ZERO) >= duration).then(|| now - duration)
}

/// One table slot: the key, its hash, and the entry fields inline.
///
/// Flattened from a `Slot { key, hash, entry: CacheEntry }` nest so a narrow
/// key reuses the entry tail padding: `referenced` (1 byte) plus `key: u32`
/// pack into one word ahead of `hash`. Field order matters; moving `key` or
/// `hash` ahead of the 8-byte fields reopens the gap.
///
/// The hash is kept so the table can grow without re-hashing every key and so
/// the FIFO side can address a slot by `(hash, seq)` instead of holding a
/// second copy of the key. Before this, `order` was a `BTreeMap<u64, K>`: every
/// entry carried its key twice, and for a `String`, `Jid` or `SenderMessageId`
/// key that second copy was a second heap allocation held for the entry's
/// whole lifetime, across every cache the client keeps.
struct Slot<K, V> {
    value: V,
    // Monotonic instants (not wall-clock) so TTL/TTI are immune to clock jumps,
    // matching moka's timer semantics.
    inserted_at: Instant,
    last_accessed_at: Instant,
    /// Eviction sequence number; the key for this entry in `CacheInner::order`.
    seq: u64,
    /// Set by every hit, cleared by the eviction scan: the second-chance bit
    /// of CLOCK. A hit costs one relaxed store under the read lock; the
    /// reordering it earns is paid by the eviction that would have dropped
    /// the entry, which re-queues it at the back instead. Moving the entry
    /// on the hit itself needed the write lock, and once every entry was
    /// being moved on every pass a warm read cost three times what it had.
    referenced: portable_atomic::AtomicBool,
    key: K,
    hash: u64,
}

// Sharing the generated lookup code across the write paths keeps the
// release binary smaller than inlining it into each caller.
#[inline(never)]
fn entry_by_hash<'a, K, V, Q>(
    table: &'a mut HashTable<Slot<K, V>>,
    hash: u64,
    key: &Q,
) -> Option<OccupiedEntry<'a, Slot<K, V>>>
where
    K: Borrow<Q>,
    Q: Eq + ?Sized,
{
    table.find_entry(hash, |slot| slot.key.borrow() == key).ok()
}

fn remove_occupied<K, V>(
    entry: OccupiedEntry<'_, Slot<K, V>>,
    order: &mut BTreeMap<u64, u64>,
) -> Slot<K, V> {
    let (slot, _) = entry.remove();
    order.remove(&slot.seq);
    slot
}

/// An unbounded cache needs neither eviction metadata nor stored hashes.
/// HashMap rehashes existing keys when rebuilding its table.
struct PlainInner<K, V, S> {
    table: HashMap<K, V, S>,
}

impl<K, V, S> PlainInner<K, V, S> {
    fn new(hasher: S) -> Self {
        Self {
            table: HashMap::with_hasher(hasher),
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.table.len()
    }

    fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.table.iter()
    }

    fn structural_bytes(&self) -> usize {
        wacore::stats::hash_table_bytes(self.table.capacity(), size_of::<(K, V)>())
    }

    fn clear(&mut self) {
        self.table.clear();
    }
}

impl<K, V, S> PlainInner<K, V, S>
where
    K: Hash + Eq,
    S: BuildHasher,
{
    // Leave each table probe out of line so fat LTO does not stamp it into
    // every PortableCache future that dispatches on Storage.
    #[inline(never)]
    fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.table.get(key)
    }

    #[inline(never)]
    fn get_mut<Q>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.table.get_mut(key)
    }

    #[inline(never)]
    fn remove_key<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.table.remove(key)
    }

    #[inline(never)]
    fn insert(&mut self, key: K, value: V) {
        self.table.insert(key, value);
    }
}

/// Container-level representation, fixed at construction. The unbounded,
/// non-expiring, guard-free cache (the default LID/PN maps) holds plain
/// key/value slots; every other configuration keeps the managed table with
/// timestamps, order, and CLOCK bits.
enum Storage<K, V, S> {
    Plain(PlainInner<K, V, S>),
    Managed(CacheInner<K, V, S>),
}

impl<K, V, S> Storage<K, V, S>
where
    K: Hash + Eq + Clone,
    S: BuildHasher,
{
    /// Out of line so the discriminant check compiles once per table instead
    /// of inlining into every diagnostic caller (`entry_count`,
    /// `structural_stats`, `clear`, ...). Hot paths match on the variants
    /// directly and never come through here.
    #[inline(never)]
    fn len(&self) -> usize {
        match self {
            Storage::Plain(inner) => inner.len(),
            Storage::Managed(inner) => inner.len(),
        }
    }

    #[inline(never)]
    fn clear(&mut self) {
        match self {
            Storage::Plain(inner) => inner.clear(),
            Storage::Managed(inner) => inner.clear(),
        }
    }

    #[inline(never)]
    fn structural_bytes(&self) -> usize {
        match self {
            Storage::Plain(inner) => inner.structural_bytes(),
            Storage::Managed(inner) => inner.structural_bytes(),
        }
    }
}

// Keep the hashbrown growth path out of each managed insert call site.
#[inline(never)]
fn insert_slot<K, V>(table: &mut HashTable<Slot<K, V>>, hash: u64, slot: Slot<K, V>) {
    table.insert_unique(hash, slot, |existing| existing.hash);
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CapacityStats {
    pub entries: u64,
    pub evictions: u64,
    pub eviction_blocks: u64,
}

/// Portable, runtime-agnostic in-process cache.
///
/// - Max capacity with second-chance (CLOCK) eviction: least recently used
///   leaves first, and a hit costs one atomic store
/// - TTL (time-to-live) and TTI (time-to-idle)
/// - Single-flight `get_with`
///
/// Uses `async_lock::RwLock` (runtime-agnostic, works on wasm32), so this
/// compiles and runs on every target.
///
/// Both lazy and best-effort: expired entries are only removed lazily on
/// access or in `run_pending_tasks`. `entry_count` may include
/// expired-but-not-yet-evicted entries.
pub struct PortableCache<K, V, S = RandomState> {
    inner: Arc<RwLock<Storage<K, V, S>>>,
    /// Shared single-flight init-lock registry (see `InitLocks`), built on the
    /// first [`get_with`](Self::get_with) rather than at construction: a client
    /// builds ~20 of these caches and most of them are only ever `get`/`insert`ed,
    /// so an eager registry was 20 allocations of pure structure per client for a
    /// single-flight path they never take. [`Clone`] forces it, so clones of one
    /// cache still share one registry — which is what makes the flight single.
    init_locks: OnceLock<Arc<InitLocks>>,
    #[cfg(not(feature = "instance-clock"))]
    max_capacity: Option<u64>,
    ttl: Option<Duration>,
    tti: Option<Duration>,
    /// See [`PortableCacheBuilder::evict_guard`].
    #[cfg(not(feature = "instance-clock"))]
    evict_guard: Option<fn(&V) -> bool>,
    #[cfg(feature = "instance-clock")]
    policy: CachePolicy<V>,
    #[cfg(test)]
    tti_renewals: Arc<portable_atomic::AtomicU64>,
}

/// What the eviction walk asks the slot table, through one `dyn` hook so the
/// walk itself is compiled once. The walk is the bulk of the eviction code
/// and every `K`/`V` pair would otherwise carry its own copy; the table
/// probes it wraps are small.
enum ClockOp {
    /// Is the entry held, hit since the last pass, or a victim?
    Classify { seq: u64, hash: u64 },
    /// Re-key the entry to `fresh`. Answers `Victim` when found, `Skip` when
    /// the slot is gone.
    Reseq { seq: u64, hash: u64, fresh: u64 },
}

enum ClockVerdict {
    Skip,
    SecondChance,
    Victim,
}

enum ClockWalk {
    Victim {
        seq: u64,
        hash: u64,
    },
    /// No victim, but at least one entry spent its second chance; the next
    /// pass over the same entries finds them unreferenced.
    Requeued,
    /// No victim found within this pass's probe budget.
    Blocked,
}

/// The `(seq, hash)` pairs in `order` whose entry `probe` reports expired.
/// Same shape as [`clock_walk`], and for the same reason: the walk is
/// compiled once, and each `<K, V>` cache contributes only the probe, which
/// is the `find` its eviction hook already carries. A `retain` over the
/// table and the order map would be a second full walk per instantiation.
/// `inline(never)`: under fat LTO the optimizer would otherwise inline this
/// into every instantiation of the caller, which is the duplication it exists
/// to avoid.
#[inline(never)]
fn expiry_walk(
    order: &BTreeMap<u64, u64>,
    probe: &mut dyn FnMut(u64, u64) -> bool,
) -> Vec<(u64, u64)> {
    let mut expired = Vec::new();
    for (&seq, &hash) in order.iter() {
        if probe(seq, hash) {
            expired.push((seq, hash));
        }
    }
    expired
}

/// One resumable pass of the second-chance walk over `order`: the first
/// unreferenced, unheld entry is the victim; entries hit since the last pass
/// have their bit cleared (by `probe`) and re-queue behind everything
/// inserted so far, so each can earn at most one more pass per hit and the
/// scan cannot cycle. Coordination caches resume at the cursor when the
/// insertion exhausts its budget; ordinary caches start at the oldest entry.
fn guarded_clock_walk(
    order: &mut BTreeMap<u64, u64>,
    next_seq: &mut u64,
    cursor: &mut u64,
    remaining: &mut usize,
    probe: &mut dyn FnMut(ClockOp) -> ClockVerdict,
) -> ClockWalk {
    let mut victim = None;
    let mut second_chance = Vec::new();
    let start = *cursor;
    for (&seq, &hash) in order.range(start..) {
        if *remaining == 0 {
            break;
        }
        *remaining -= 1;
        *cursor = seq.saturating_add(1);
        match probe(ClockOp::Classify { seq, hash }) {
            ClockVerdict::Skip => continue,
            ClockVerdict::SecondChance => second_chance.push((seq, hash)),
            ClockVerdict::Victim => {
                victim = Some((seq, hash));
                break;
            }
        }
    }
    if victim.is_none() && *remaining != 0 {
        *cursor = 0;
    }
    finish_clock_walk(order, next_seq, probe, victim, second_chance)
}

// Ordinary data caches keep the linear iterator: seeking a resumable range
// on every eviction penalizes the common single-victim case.
fn clock_walk(
    order: &mut BTreeMap<u64, u64>,
    next_seq: &mut u64,
    probe: &mut dyn FnMut(ClockOp) -> ClockVerdict,
) -> ClockWalk {
    let mut victim = None;
    let mut second_chance = Vec::new();
    for (&seq, &hash) in order.iter() {
        match probe(ClockOp::Classify { seq, hash }) {
            ClockVerdict::Skip => continue,
            ClockVerdict::SecondChance => second_chance.push((seq, hash)),
            ClockVerdict::Victim => {
                victim = Some((seq, hash));
                break;
            }
        }
    }
    finish_clock_walk(order, next_seq, probe, victim, second_chance)
}

fn finish_clock_walk(
    order: &mut BTreeMap<u64, u64>,
    next_seq: &mut u64,
    probe: &mut dyn FnMut(ClockOp) -> ClockVerdict,
    victim: Option<(u64, u64)>,
    second_chance: Vec<(u64, u64)>,
) -> ClockWalk {
    let requeued = !second_chance.is_empty();
    for (seq, hash) in second_chance {
        let fresh = *next_seq;
        *next_seq += 1;
        order.remove(&seq);
        if matches!(
            probe(ClockOp::Reseq { seq, hash, fresh }),
            ClockVerdict::Victim
        ) {
            order.insert(fresh, hash);
        }
    }
    match victim {
        Some((seq, hash)) => ClockWalk::Victim { seq, hash },
        None if requeued => ClockWalk::Requeued,
        None => ClockWalk::Blocked,
    }
}

struct CacheInner<K, V, S> {
    /// Hashes keys once at insert; lookups with a borrowed `Q` hash through
    /// the same state, which the `Borrow` contract keeps consistent with `K`.
    hasher: S,
    table: HashTable<Slot<K, V>>,
    /// Eviction order, `seq -> hash`, oldest first; an entry given a second
    /// chance is re-keyed to the back. Eviction walks from the front (O(log n)
    /// per step) and a targeted `remove_key` is O(log n) via the entry's
    /// stored `seq`. The hash plus the seq find the slot in `table`, so no key
    /// is stored here.
    ///
    /// Left empty for a cache that has neither a capacity bound nor a time
    /// bound: nothing could ever pop or expire an entry, so maintaining it
    /// would spend a `BTreeMap` node per entry on a structure that is never
    /// read. The unbounded LID↔PN caches hold tens of thousands of entries
    /// for the life of the process.
    order: BTreeMap<u64, u64>,
    track_order: bool,
    /// Next FIFO sequence to assign.
    next_seq: u64,
    eviction_cursor: u64,
    capacity_evictions: u64,
    capacity_eviction_blocks: u64,
}

/// Synchronous TTL admission for publication paths that cannot yield after commit.
pub(crate) struct SyncTtlCache<K, V> {
    inner: std::sync::Mutex<CacheInner<K, V, RandomState>>,
    capacity: u64,
    ttl: Option<Duration>,
    #[cfg(feature = "instance-clock")]
    clock: Option<Arc<dyn wacore::time::Clock>>,
}

pub(crate) struct SyncTtlMetadataGuard<'a, K, V> {
    inner: std::sync::MutexGuard<'a, CacheInner<K, V, RandomState>>,
}

impl<K: Hash + Eq + Clone, V> SyncTtlMetadataGuard<'_, K, V> {
    pub(crate) fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.inner.get_mut(key).map(|entry| &mut entry.value)
    }

    pub(crate) fn for_each_mut(&mut self, mut update: impl FnMut(&K, &mut V)) {
        for entry in self.inner.table.iter_mut() {
            update(&entry.key, &mut entry.value);
        }
    }
}

pub(crate) struct SyncTtlGuard<'a, K, V> {
    inner: std::sync::MutexGuard<'a, CacheInner<K, V, RandomState>>,
    capacity: u64,
    ttl: Option<Duration>,
    now: Instant,
}

impl<K: Hash + Eq + Clone, V> SyncTtlGuard<'_, K, V> {
    pub(crate) fn get(&mut self, key: &K) -> Option<&mut V> {
        let hash = self.inner.hash_of(key);
        let ttl = self.ttl;
        let now = self.now;
        // An empty table releases its buckets here instead of in the expired
        // branch below. That branch removes through the same table borrow
        // the live branch returns from, so the table cannot be borrowed again
        // in this call. The next lookup, removal or maintenance pass shrinks.
        self.inner.shrink_if_empty();
        let CacheInner { table, order, .. } = &mut *self.inner;
        // One probe serves the expiry check and the live reference. The
        // previous shape probed with find to read the timestamp, dropped the
        // shared reference, and probed again with find_mut for the value.
        match table.find_entry(hash, |slot| &slot.key == key) {
            Ok(entry) => {
                if ttl.is_some_and(|ttl| {
                    now.saturating_duration_since(entry.get().inserted_at) >= ttl
                }) {
                    remove_occupied(entry, order);
                    None
                } else {
                    let slot = entry.into_mut();
                    slot.referenced
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    Some(&mut slot.value)
                }
            }
            Err(_) => None,
        }
    }

    /// The caller must have observed a miss under this same exclusive guard.
    pub(crate) fn insert_absent(&mut self, key: K, value: V) {
        debug_assert!(self.inner.get(&key).is_none());
        if self.capacity != 0 {
            self.inner
                .insert_new(key, value, self.now, Some(self.capacity), None);
        }
    }

    #[cfg(test)]
    pub(crate) fn insert(&mut self, key: K, value: V) {
        if let Some(entry) = self.inner.get_mut(&key) {
            entry.value = value;
            entry.inserted_at = self.now;
            entry.last_accessed_at = self.now;
        } else if self.capacity != 0 {
            self.inner
                .insert_new(key, value, self.now, Some(self.capacity), None);
        }
    }

    pub(crate) fn remove(&mut self, key: &K) {
        self.inner.remove_key(key);
        self.inner.shrink_if_empty();
    }

    pub(crate) fn prune_expired_if_full(&mut self) {
        if self.inner.len() as u64 >= self.capacity
            && let Some(cutoff) = expiry_cutoff(self.now, self.ttl)
        {
            self.inner
                .retain_unexpired(|entry| entry.inserted_at <= cutoff);
        }
    }

    pub(crate) fn find_unique_key(&self, matches: impl Fn(&K, &V) -> bool) -> Option<K> {
        let mut found = self.inner.iter().filter_map(|(key, entry)| {
            if self
                .ttl
                .is_some_and(|ttl| self.now.saturating_duration_since(entry.inserted_at) >= ttl)
                || !matches(key, &entry.value)
            {
                None
            } else {
                Some((key, entry))
            }
        });
        let first = found.next()?;
        if found.next().is_some() {
            return None;
        }
        first
            .1
            .referenced
            .store(true, std::sync::atomic::Ordering::Relaxed);
        Some(first.0.clone())
    }
}

impl<K: Hash + Eq + Clone, V: Clone> SyncTtlCache<K, V> {
    pub(crate) fn new(capacity: u64, ttl: Option<Duration>) -> Self {
        Self {
            inner: std::sync::Mutex::new(CacheInner::new(true, RandomState::new())),
            capacity,
            ttl,
            #[cfg(feature = "instance-clock")]
            clock: None,
        }
    }

    pub(crate) fn on_runtime(self, runtime: &Arc<dyn wacore::runtime::Runtime>) -> Self {
        #[cfg(feature = "instance-clock")]
        {
            let mut this = self;
            if this.ttl.is_some() {
                this.clock = runtime.clock().cloned();
            }
            this
        }
        #[cfg(not(feature = "instance-clock"))]
        {
            let _ = runtime;
            self
        }
    }

    fn entry_time(&self) -> Instant {
        #[cfg(feature = "instance-clock")]
        if let Some(clock) = &self.clock {
            return clock.monotonic_time();
        }
        Instant::now()
    }

    pub(crate) fn configured_capacity(&self) -> Option<u64> {
        Some(self.capacity)
    }

    pub(crate) fn with<R>(&self, access: impl FnOnce(&mut SyncTtlGuard<'_, K, V>) -> R) -> R {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        access(&mut SyncTtlGuard {
            inner,
            capacity: self.capacity,
            ttl: self.ttl,
            now: self.entry_time(),
        })
    }

    /// Internal state transitions must not refresh TTL or CLOCK reference bits.
    pub(crate) fn with_metadata<R>(
        &self,
        update: impl FnOnce(&mut SyncTtlMetadataGuard<'_, K, V>) -> R,
    ) -> R {
        let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        update(&mut SyncTtlMetadataGuard { inner })
    }

    /// Entry count plus estimated retained bytes: the table the cache itself
    /// holds, plus `per_entry` summed over the entries, under the single guard
    /// so the pair is consistent. Mirrors [`Cache::memory_stats`] without the
    /// async lock.
    pub(crate) fn memory_stats(
        &self,
        mut per_entry: impl FnMut(&K, &V) -> usize,
    ) -> wacore::stats::CollectionStats {
        self.with(|cache| {
            let bytes: usize = cache
                .inner
                .iter()
                .map(|(key, entry)| per_entry(key, &entry.value))
                .sum();
            wacore::stats::CollectionStats::new(
                cache.inner.len() as u64,
                (bytes + cache.inner.structural_bytes()) as u64,
            )
        })
    }

    #[cfg(test)]
    pub(crate) fn upsert(&self, key: &K, update: impl FnOnce(Option<&V>) -> Option<V>) {
        self.with(|cache| {
            if let Some(value) = update(cache.get(key).as_deref()) {
                cache.insert(key.clone(), value);
            }
        });
    }

    #[cfg(test)]
    pub(crate) fn get(&self, key: &K) -> Option<V> {
        self.with(|cache| cache.get(key).cloned())
    }

    #[cfg(test)]
    pub(crate) fn insert(&self, key: K, value: V) {
        self.upsert(&key, |_| Some(value));
    }

    pub(crate) fn run_pending_tasks(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(cutoff) = expiry_cutoff(self.entry_time(), self.ttl) {
            let CacheInner { table, order, .. } = &mut *inner;
            table.retain(|slot| {
                if slot.inserted_at > cutoff {
                    return true;
                }
                order.remove(&slot.seq);
                false
            });
        }
        inner.shrink_if_empty();
    }

    pub(crate) fn entry_count(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).len() as u64
    }

    /// Hash-table buckets currently allocated. Test-only: lets the
    /// shrink-on-empty test observe the table itself, not just entry counts.
    #[cfg(test)]
    pub(crate) fn table_capacity(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .table
            .capacity()
    }
}

impl<K, V, S> CacheInner<K, V, S>
where
    K: Hash + Eq + Clone,
    S: BuildHasher,
{
    fn new(track_order: bool, hasher: S) -> Self {
        Self {
            hasher,
            table: HashTable::new(),
            order: BTreeMap::new(),
            track_order,
            next_seq: 0,
            eviction_cursor: 0,
            capacity_evictions: 0,
            capacity_eviction_blocks: 0,
        }
    }

    #[inline]
    fn hash_of<Q: Hash + ?Sized>(&self, key: &Q) -> u64 {
        self.hasher.hash_one(key)
    }

    #[inline]
    fn len(&self) -> usize {
        self.table.len()
    }

    fn get<Q>(&self, key: &Q) -> Option<&Slot<K, V>>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.get_by_hash(self.hash_of(key), key)
    }

    fn get_by_hash<Q>(&self, hash: u64, key: &Q) -> Option<&Slot<K, V>>
    where
        K: Borrow<Q>,
        Q: Eq + ?Sized,
    {
        self.table.find(hash, |slot| slot.key.borrow() == key)
    }

    fn get_mut_by_hash<Q>(&mut self, hash: u64, key: &Q) -> Option<&mut Slot<K, V>>
    where
        K: Borrow<Q>,
        Q: Eq + ?Sized,
    {
        self.table.find_mut(hash, |slot| slot.key.borrow() == key)
    }

    fn get_mut<Q>(&mut self, key: &Q) -> Option<&mut Slot<K, V>>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.get_mut_with_hash(key).1
    }

    /// Like `get_mut`, but also returns the hash computed for the probe so a
    /// following insert or removal can reuse it instead of hashing the key a
    /// second time. The borrowed-query hash must already match the owned key
    /// hash for the probe to work, which is the same assumption `get` makes.
    /// Always inline: the previous `get_mut` body was inlined into its
    /// callers, and leaving this variant out of line regressed the hit paths.
    #[inline(always)]
    fn get_mut_with_hash<Q>(&mut self, key: &Q) -> (u64, Option<&mut Slot<K, V>>)
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let hash = self.hash_of(key);
        (hash, self.get_mut_by_hash(hash, key))
    }

    fn iter(&self) -> impl Iterator<Item = (&K, &Slot<K, V>)> {
        self.table.iter().map(|slot| (&slot.key, slot))
    }

    /// Bytes the table and the eviction order themselves hold, on top of the
    /// entries: hashbrown's buckets (a slot plus a control byte each, at its
    /// power-of-two capacity) and one B-tree node share per ordered entry.
    fn structural_bytes(&self) -> usize {
        // A `BTreeMap<u64, u64>` leaf holds up to 11 pairs and averages
        // roughly two thirds full, so the per-entry share is a little over
        // the pair itself; 8 bytes of overhead is the conservative round-up.
        const ORDER_NODE_SHARE: usize = 2 * size_of::<u64>() + 8;
        let order = if self.track_order {
            self.order.len() * ORDER_NODE_SHARE
        } else {
            0
        };
        wacore::stats::hash_table_bytes(self.table.capacity(), size_of::<Slot<K, V>>()) + order
    }

    fn clear(&mut self) {
        self.table.clear();
        self.order.clear();
    }

    /// Release the slot table's buckets once it holds nothing.
    ///
    /// Called only from the synchronous TTL cache (the dispatch-once dedup
    /// table): hashbrown never shrinks on remove, so a burst that grew the
    /// table to thousands of buckets kept them with zero entries until the
    /// next burst. The threshold is empty, not a low-water mark: any
    /// non-empty table may regrow on the very next insert, paying a realloc
    /// per dip, while an empty table serves no lookup and frees one
    /// allocation with no entries to rehash.
    fn shrink_if_empty(&mut self) {
        if self.table.is_empty() {
            self.table.shrink_to(0, |slot| slot.hash);
        }
    }

    /// Borrowed removal: the `order` side is keyed by the entry's own `seq`,
    /// so nothing here ever needs an owned `K`, and callers with a `&str` or
    /// `&Jid` need not clone the key just to delete it.
    fn remove_key<Q>(&mut self, key: &Q) -> Option<Slot<K, V>>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.remove_key_with_hash(key, self.hash_of(key))
    }

    fn remove_key_with_hash<Q>(&mut self, key: &Q, hash: u64) -> Option<Slot<K, V>>
    where
        K: Borrow<Q>,
        Q: Eq + ?Sized,
    {
        let entry = entry_by_hash(&mut self.table, hash, key)?;
        Some(remove_occupied(entry, &mut self.order))
    }

    /// Remove the slot the FIFO side named by `(hash, seq)`.
    fn remove_by_seq(&mut self, hash: u64, seq: u64) -> bool {
        self.table
            .find_entry(hash, |slot| slot.seq == seq)
            .ok()
            .map(|occupied| occupied.remove())
            .is_some()
    }

    /// Evict until below `cap`: oldest first, except that an entry hit since
    /// it was last considered gets a second chance (its bit is cleared and it
    /// re-queues at the back), so what leaves is the least recently *used*
    /// entry rather than the least recently inserted. With an `evict_guard`,
    /// entries the guard reports as held are skipped so a later lookup cannot
    /// mint a duplicate; if every entry is held, the cache runs over capacity
    /// for a while rather than dropping a live one (see
    /// [`PortableCacheBuilder::evict_guard`]).
    fn evict_to_capacity(&mut self, cap: u64, evict_guard: Option<fn(&V) -> bool>) {
        let mut remaining = if evict_guard.is_some() {
            GUARDED_EVICTION_PROBES
        } else {
            usize::MAX
        };
        let mut cursor = if evict_guard.is_some() {
            self.eviction_cursor
        } else {
            0
        };
        while self.table.len() as u64 >= cap && remaining != 0 {
            let table = &mut self.table;
            let mut probe = |op| match op {
                ClockOp::Classify { seq, hash } => match table.find(hash, |slot| slot.seq == seq) {
                    None => ClockVerdict::Skip,
                    Some(slot)
                        if evict_guard.is_some_and(|is_evictable| !is_evictable(&slot.value)) =>
                    {
                        ClockVerdict::Skip
                    }
                    Some(slot)
                        if slot
                            .referenced
                            .swap(false, std::sync::atomic::Ordering::Relaxed) =>
                    {
                        ClockVerdict::SecondChance
                    }
                    Some(_) => ClockVerdict::Victim,
                },
                ClockOp::Reseq { seq, hash, fresh } => {
                    match table.find_mut(hash, |slot| slot.seq == seq) {
                        Some(slot) => {
                            slot.seq = fresh;
                            ClockVerdict::Victim
                        }
                        None => ClockVerdict::Skip,
                    }
                }
            };
            let walk = if evict_guard.is_some() {
                guarded_clock_walk(
                    &mut self.order,
                    &mut self.next_seq,
                    &mut cursor,
                    &mut remaining,
                    &mut probe,
                )
            } else {
                clock_walk(&mut self.order, &mut self.next_seq, &mut probe)
            };
            match walk {
                ClockWalk::Victim { seq, hash } => {
                    self.order.remove(&seq);
                    if self.remove_by_seq(hash, seq) {
                        self.capacity_evictions = self.capacity_evictions.saturating_add(1);
                    }
                }
                // Every candidate had a chance to spend; the next pass over
                // the same entries finds them unreferenced.
                ClockWalk::Requeued => continue,
                ClockWalk::Blocked => break,
            }
        }
        if self.table.len() as u64 >= cap {
            self.capacity_eviction_blocks = self.capacity_eviction_blocks.saturating_add(1);
        }
        self.eviction_cursor = cursor;
    }

    /// Insert a brand-new entry (the caller has already confirmed the key is
    /// absent), evicting the oldest entries first if at capacity. Assigns and
    /// records the FIFO sequence.
    ///
    /// Keep this out of line under fat LTO so the eviction code and hashbrown
    /// growth call compile once per table.
    #[inline(never)]
    fn insert_new(
        &mut self,
        key: K,
        value: V,
        now: Instant,
        max_capacity: Option<u64>,
        evict_guard: Option<fn(&V) -> bool>,
    ) {
        let hash = self.hash_of(&key);
        self.insert_new_with_hash(key, value, now, max_capacity, evict_guard, hash);
    }

    #[inline(never)]
    fn insert_new_with_hash(
        &mut self,
        key: K,
        value: V,
        now: Instant,
        max_capacity: Option<u64>,
        evict_guard: Option<fn(&V) -> bool>,
        hash: u64,
    ) {
        if let Some(cap) = max_capacity {
            self.evict_to_capacity(cap, evict_guard);
        }

        let seq = self.next_seq;
        self.next_seq += 1;
        if self.track_order {
            self.order.insert(seq, hash);
        }
        insert_slot(
            &mut self.table,
            hash,
            Slot {
                value,
                inserted_at: now,
                last_accessed_at: now,
                seq,
                referenced: portable_atomic::AtomicBool::new(false),
                key,
                hash,
            },
        );
    }

    /// Drop expired entries and the FIFO records that named them. Driven by
    /// `order`, which every cache that expires by time maintains (see
    /// `PortableCacheBuilder::build`), so the walk itself is [`expiry_walk`].
    fn retain_unexpired(&mut self, mut is_expired: impl FnMut(&Slot<K, V>) -> bool) {
        debug_assert!(
            self.track_order,
            "a cache that expires by time tracks order; the sweep walks it"
        );
        let table = &self.table;
        let expired = expiry_walk(&self.order, &mut |seq, hash| {
            table
                .find(hash, |slot| slot.seq == seq)
                .is_some_and(&mut is_expired)
        });
        for (seq, hash) in expired {
            self.order.remove(&seq);
            self.remove_by_seq(hash, seq);
        }
    }
}

/// Single-flight init-lock registry, keyed by key hash instead of the key
/// itself so it is compiled once for every `<K, V>` cache in the binary. A
/// hash collision only makes two distinct keys share one init lock — they
/// serialize their initializers, and the double-checked `get` inside
/// `get_with_slow` keeps the result correct — so the key never needs to be
/// stored or cloned here.
struct InitLocks {
    /// Shared across cache clones so a key hashes identically everywhere.
    hasher: RandomState,
    map: AsyncMutex<HashMap<u64, Arc<AsyncMutex<()>>>>,
}

impl InitLocks {
    fn new() -> Self {
        Self {
            hasher: RandomState::new(),
            map: AsyncMutex::new(HashMap::new()),
        }
    }

    fn hash_of<Q: Hash + ?Sized>(&self, key: &Q) -> u64 {
        self.hasher.hash_one(key)
    }

    async fn acquire(&self, hash: u64) -> Arc<AsyncMutex<()>> {
        let mut locks = self.map.lock().await;
        locks
            .entry(hash)
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    /// Drop a single-flight init lock once no other caller is using it, so the
    /// registry can't grow without bound across distinct keys (it is otherwise
    /// only reclaimed by `run_pending_tasks`, which several hot `get_with`
    /// caches never call). `strong_count <= 2` means only this caller's clone
    /// and the map entry remain; the `ptr_eq` guard avoids dropping a newer
    /// lock a racing caller may have inserted.
    async fn reclaim(&self, hash: u64, init_mutex: &Arc<AsyncMutex<()>>) {
        let mut locks = self.map.lock().await;
        if Arc::strong_count(init_mutex) <= 2
            && let Some(existing) = locks.get(&hash)
            && Arc::ptr_eq(existing, init_mutex)
        {
            locks.remove(&hash);
        }
    }

    /// Best-effort synchronous reclaim for cancellation paths: `try_lock` so it
    /// can run inside `Drop`. Contention here only defers cleanup to the next
    /// reclaim on this hash or to `run_pending_tasks`.
    fn reclaim_now(&self, hash: u64, init_mutex: &Arc<AsyncMutex<()>>) {
        if let Some(mut locks) = self.map.try_lock()
            && Arc::strong_count(init_mutex) <= 2
            && let Some(existing) = locks.get(&hash)
            && Arc::ptr_eq(existing, init_mutex)
        {
            locks.remove(&hash);
        }
    }

    async fn retain_active(&self) {
        let mut locks = self.map.lock().await;
        locks.retain(|_, v| Arc::strong_count(v) > 1);
    }
}

/// Reclaims a single-flight init lock if `get_with_slow` is cancelled mid-init
/// (caller timeout/abort), so cancelled fills can't grow the registry until
/// `run_pending_tasks`. The success path disarms it and runs the awaited
/// (guaranteed) reclaim instead.
struct InitLockCleanup<'a> {
    registry: &'a InitLocks,
    hash: u64,
    lock: Option<Arc<AsyncMutex<()>>>,
}

impl InitLockCleanup<'_> {
    fn disarm(&mut self) -> Arc<AsyncMutex<()>> {
        self.lock.take().expect("init-lock cleanup disarmed twice")
    }
}

impl Drop for InitLockCleanup<'_> {
    fn drop(&mut self) {
        if let Some(lock) = self.lock.take() {
            self.registry.reclaim_now(self.hash, &lock);
        }
    }
}

// -- Builder --

pub struct PortableCacheBuilder<K, V, S = RandomState> {
    max_capacity: Option<u64>,
    ttl: Option<Duration>,
    tti: Option<Duration>,
    evict_guard: Option<fn(&V) -> bool>,
    _marker: std::marker::PhantomData<fn(K, V) -> S>,
}

impl<K, V> PortableCacheBuilder<K, V, RandomState> {
    fn new() -> Self {
        Self {
            max_capacity: None,
            ttl: None,
            tti: None,
            evict_guard: None,
            _marker: std::marker::PhantomData,
        }
    }
}

impl<K, V, S> PortableCacheBuilder<K, V, S>
where
    K: Hash + Eq + Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
    S: BuildHasher,
{
    /// Protect entries a live task still holds from capacity eviction: `guard`
    /// returns `true` when a value is safe to evict. For an `Arc<Mutex>` lock cache,
    /// pass `|v| Arc::strong_count(v) <= 1`, so an entry held elsewhere is never
    /// FIFO-evicted and re-minted (which would let two writers race the resource).
    ///
    /// Capacity is soft for these entries: insertion scans a bounded number of
    /// candidates, resuming on the next insertion. After holders release their
    /// entries, subsequent inserts reclaim the overflow incrementally.
    pub fn evict_guard(mut self, guard: fn(&V) -> bool) -> Self {
        self.evict_guard = Some(guard);
        self
    }

    /// Fix the slot table's hash seed instead of drawing a per-process one.
    ///
    /// Whether an evict-then-insert cycle spends or restores the table's
    /// growth budget — and so whether a mid-run table growth fires inside a
    /// measurement — follows the bucket layout, which follows this seed.
    /// Benchmarks pin it so every process measures the same layout.
    /// Everything else keeps the default: a process-wide fixed seed would
    /// re-open HashDoS.
    ///
    /// Returns a [`SeededCacheBuilder`]: unlike [`PortableCacheBuilder::build`],
    /// building it needs no `Default` from the hasher, so an explicitly
    /// supplied hasher without one still builds.
    #[cfg_attr(not(any(test, feature = "bench-harness")), allow(dead_code))]
    pub fn hash_builder<H>(self, hash_builder: H) -> SeededCacheBuilder<K, V, H>
    where
        H: BuildHasher,
    {
        SeededCacheBuilder {
            max_capacity: self.max_capacity,
            ttl: self.ttl,
            tti: self.tti,
            evict_guard: self.evict_guard,
            hash_builder,
            _marker: std::marker::PhantomData,
        }
    }

    pub fn max_capacity(mut self, cap: u64) -> Self {
        self.max_capacity = Some(cap);
        self
    }

    pub fn time_to_live(mut self, ttl: Duration) -> Self {
        self.ttl = Some(ttl);
        self
    }

    /// Expire an entry once it has gone this long without a lookup.
    ///
    /// Approximate: a lookup refreshes the idle deadline lazily, so an entry can
    /// expire up to a sixteenth of `tti` early. It is never served late.
    pub fn time_to_idle(mut self, tti: Duration) -> Self {
        self.tti = Some(tti);
        self
    }

    /// # Panics
    ///
    /// If an [`evict_guard`](Self::evict_guard) is combined with a TTL or TTI.
    pub fn build(self) -> PortableCache<K, V, S>
    where
        S: Default,
    {
        // A builder that never pinned a seed hashes like every other
        // cache: `RandomState::default()` draws per-process.
        assemble(
            self.max_capacity,
            self.ttl,
            self.tti,
            self.evict_guard,
            S::default(),
        )
    }
}

/// A builder with an explicitly supplied hash seed (see
/// [`PortableCacheBuilder::hash_builder`]). Building it needs nothing from
/// the hasher beyond [`BuildHasher`], so a supplied hasher without `Default`
/// builds exactly like one with it.
#[cfg_attr(not(any(test, feature = "bench-harness")), allow(dead_code))]
pub struct SeededCacheBuilder<K, V, H> {
    max_capacity: Option<u64>,
    ttl: Option<Duration>,
    tti: Option<Duration>,
    evict_guard: Option<fn(&V) -> bool>,
    hash_builder: H,
    _marker: std::marker::PhantomData<fn(K, V)>,
}

#[cfg_attr(not(any(test, feature = "bench-harness")), allow(dead_code))]
impl<K, V, H> SeededCacheBuilder<K, V, H>
where
    K: Hash + Eq + Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
    H: BuildHasher,
{
    #[cfg(feature = "bench-harness")]
    pub fn max_capacity(mut self, cap: u64) -> Self {
        self.max_capacity = Some(cap);
        self
    }

    #[cfg(feature = "bench-harness")]
    pub fn time_to_live(mut self, ttl: Duration) -> Self {
        self.ttl = Some(ttl);
        self
    }

    #[cfg(feature = "bench-harness")]
    pub fn time_to_idle(mut self, tti: Duration) -> Self {
        self.tti = Some(tti);
        self
    }

    #[cfg(feature = "bench-harness")]
    pub fn evict_guard(mut self, guard: fn(&V) -> bool) -> Self {
        self.evict_guard = Some(guard);
        self
    }

    /// # Panics
    ///
    /// If an evict guard is combined with a TTL or TTI (same rule as
    /// [`PortableCacheBuilder::build`]).
    pub fn build(self) -> PortableCache<K, V, H> {
        assemble(
            self.max_capacity,
            self.ttl,
            self.tti,
            self.evict_guard,
            self.hash_builder,
        )
    }
}

/// Shared assembly for both builders: the evict-guard rule and the order
/// tracking live once, so the two `build` paths cannot drift apart.
fn assemble<K, V, S>(
    max_capacity: Option<u64>,
    ttl: Option<Duration>,
    tti: Option<Duration>,
    evict_guard: Option<fn(&V) -> bool>,
    hash_builder: S,
) -> PortableCache<K, V, S>
where
    K: Hash + Eq + Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
    S: BuildHasher,
{
    // An evict_guard marks a cache of live coordination objects. Expiry
    // does not consult the guard, so a timeout would drop an entry a task
    // still holds and let the next lookup mint a duplicate of it.
    assert!(
        evict_guard.is_none() || (ttl.is_none() && tti.is_none()),
        "a cache with an evict_guard holds live coordination objects and must not expire by time"
    );

    // Order is what eviction pops and what the expiry sweep walks, so a
    // cache with either a capacity bound or a time bound keeps it. A cache
    // with neither (the default LID/PN maps) is never swept and skips the
    // BTreeMap node per entry.
    let track_order =
        max_capacity.is_some_and(|cap| cap != u64::MAX) || ttl.is_some() || tti.is_some();
    // Container-level choice: only a guard-free cache with no capacity bound
    // (None or u64::MAX), no TTL/TTI, and no order to track drops its
    // per-entry metadata. Every other configuration keeps the managed table.
    let unbounded = (max_capacity.is_none() || max_capacity == Some(u64::MAX))
        && ttl.is_none()
        && tti.is_none();
    let inner = if unbounded && evict_guard.is_none() {
        Storage::Plain(PlainInner::new(hash_builder))
    } else {
        Storage::Managed(CacheInner::new(track_order, hash_builder))
    };
    PortableCache {
        inner: Arc::new(RwLock::new(inner)),
        init_locks: OnceLock::new(),
        #[cfg(not(feature = "instance-clock"))]
        max_capacity,
        ttl,
        tti,
        #[cfg(not(feature = "instance-clock"))]
        evict_guard,
        #[cfg(feature = "instance-clock")]
        policy: CachePolicy::Global {
            max_capacity,
            evict_guard,
        },
        #[cfg(test)]
        tti_renewals: Arc::new(portable_atomic::AtomicU64::new(0)),
    }
}

#[cfg(feature = "instance-clock")]
enum CachePolicy<V> {
    Global {
        max_capacity: Option<u64>,
        evict_guard: Option<fn(&V) -> bool>,
    },
    Instance(Arc<InstanceCachePolicy<V>>),
}

#[cfg(feature = "instance-clock")]
struct InstanceCachePolicy<V> {
    max_capacity: Option<u64>,
    evict_guard: Option<fn(&V) -> bool>,
    clock: Arc<dyn wacore::time::Clock>,
}

#[cfg(feature = "instance-clock")]
impl<V> Clone for CachePolicy<V> {
    fn clone(&self) -> Self {
        match self {
            Self::Global {
                max_capacity,
                evict_guard,
            } => Self::Global {
                max_capacity: *max_capacity,
                evict_guard: *evict_guard,
            },
            Self::Instance(policy) => Self::Instance(Arc::clone(policy)),
        }
    }
}

// -- PortableCache impl --

impl<K, V, S> PortableCache<K, V, S> {
    #[inline]
    fn capacity_limit(&self) -> Option<u64> {
        #[cfg(feature = "instance-clock")]
        return match &self.policy {
            CachePolicy::Global { max_capacity, .. } => *max_capacity,
            CachePolicy::Instance(policy) => policy.max_capacity,
        };
        #[cfg(not(feature = "instance-clock"))]
        self.max_capacity
    }

    #[inline]
    fn eviction_guard(&self) -> Option<fn(&V) -> bool> {
        #[cfg(feature = "instance-clock")]
        return match &self.policy {
            CachePolicy::Global { evict_guard, .. } => *evict_guard,
            CachePolicy::Instance(policy) => policy.evict_guard,
        };
        #[cfg(not(feature = "instance-clock"))]
        self.evict_guard
    }

    #[cfg(feature = "instance-clock")]
    pub(crate) fn with_clock(mut self, clock: Option<Arc<dyn wacore::time::Clock>>) -> Self {
        if (self.ttl.is_some() || self.tti.is_some())
            && let Some(clock) = clock
        {
            self.policy = CachePolicy::Instance(Arc::new(InstanceCachePolicy {
                max_capacity: self.capacity_limit(),
                evict_guard: self.eviction_guard(),
                clock,
            }));
        }
        self
    }

    #[inline]
    pub(crate) fn on_runtime(self, runtime: &Arc<dyn wacore::runtime::Runtime>) -> Self {
        #[cfg(feature = "instance-clock")]
        return self.with_clock(runtime.clock().cloned());
        #[cfg(not(feature = "instance-clock"))]
        {
            let _ = runtime;
            self
        }
    }

    /// The single-flight registry, built on first use. Unbounded impl block so
    /// [`Clone`] can force it too, keeping every clone on one registry.
    fn init_locks(&self) -> &Arc<InitLocks> {
        self.init_locks.get_or_init(|| Arc::new(InitLocks::new()))
    }

    #[cfg(test)]
    pub(crate) async fn hold_read_for_test(&self) -> impl Drop + '_ {
        self.inner.read().await
    }

    #[cfg(test)]
    pub(crate) async fn hold_write_for_test(&self) -> impl Drop + '_ {
        self.inner.write().await
    }

    #[cfg(test)]
    pub(crate) async fn hold_reclaim_after_init_for_test(&self, key: &K) -> impl Drop + '_
    where
        K: Hash,
    {
        let registry = self.init_locks();
        let hash = registry.hash_of(key);
        loop {
            let guard = registry.map.lock().await;
            if guard
                .get(&hash)
                .is_some_and(|mutex| mutex.try_lock().is_none())
            {
                return guard;
            }
            drop(guard);
            tokio::task::yield_now().await;
        }
    }
}

impl<K, V> PortableCache<K, V, RandomState> {
    /// Start a builder for a cache that draws its hash seed per process.
    /// Unbounded impl block so existing `Cache::builder()` call sites keep
    /// inferring the default hasher; pinning a seed is opt-in through
    /// [`PortableCacheBuilder::hash_builder`].
    pub fn builder() -> PortableCacheBuilder<K, V, RandomState> {
        PortableCacheBuilder::new()
    }
}

impl<K, V, S> PortableCache<K, V, S>
where
    K: Hash + Eq + Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
    S: BuildHasher,
{
    /// Read the monotonic clock only for caches that can expire entries.
    /// Non-expiring caches use a stable sentinel because their timestamps are
    /// never observed, avoiding unnecessary clock reads on every operation.
    #[inline]
    fn entry_time(&self) -> Instant {
        if self.ttl.is_some() || self.tti.is_some() {
            #[cfg(feature = "instance-clock")]
            if let CachePolicy::Instance(policy) = &self.policy {
                return policy.clock.monotonic_time();
            }
            Instant::now()
        } else {
            Instant::ZERO
        }
    }

    fn is_expired(&self, entry: &Slot<K, V>, now: Instant) -> bool {
        if let Some(ttl) = self.ttl
            && now.saturating_duration_since(entry.inserted_at) >= ttl
        {
            return true;
        }
        if let Some(tti) = self.tti
            && now.saturating_duration_since(entry.last_accessed_at) >= tti
        {
            return true;
        }
        false
    }

    /// Whether `entry`'s access stamp has aged past [`TTI_RENEWAL_DIVISOR`]'s
    /// tolerance and is worth pushing forward under the write lock. A cache
    /// without TTI never renews.
    fn needs_tti_renewal(&self, entry: &Slot<K, V>, now: Instant) -> bool {
        self.tti.is_some_and(|tti| {
            now.saturating_duration_since(entry.last_accessed_at) >= tti / TTI_RENEWAL_DIVISOR
        })
    }

    pub fn get<Q>(&self, key: &Q) -> impl Future<Output = Option<V>>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.get_inner(key, None)
    }

    // Only single-flight callers carry a hash across awaits. Ordinary reads
    // return this future directly so they never copy an extra future or result.
    async fn get_inner<Q>(&self, key: &Q, probe: Option<&mut Option<u64>>) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        enum Update {
            Expire { seq: u64, inserted_at: Instant },
            Renew,
        }

        let (hash, value, update) = {
            let guard = match self.inner.try_read() {
                Some(guard) => guard,
                None => self.inner.read().await,
            };
            let inner = match &*guard {
                Storage::Plain(inner) => return inner.get(key).cloned(),
                Storage::Managed(inner) => inner,
            };
            let hash = match probe {
                Some(saved) => *saved.get_or_insert_with(|| inner.hash_of(key)),
                None => inner.hash_of(key),
            };
            let entry = inner.get_by_hash(hash, key)?;
            let now = self.entry_time();
            if self.is_expired(entry, now) {
                (
                    hash,
                    None,
                    Some((
                        now,
                        Update::Expire {
                            seq: entry.seq,
                            inserted_at: entry.inserted_at,
                        },
                    )),
                )
            } else {
                if inner.track_order {
                    entry
                        .referenced
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                }
                (
                    hash,
                    Some(entry.value.clone()),
                    self.needs_tti_renewal(entry, now)
                        .then_some((now, Update::Renew)),
                )
            }
        };

        if let Some((now, update)) = update {
            let mut guard = self.inner.write().await;
            let Storage::Managed(managed) = &mut *guard else {
                return value;
            };
            // The hash survives the lock handoff, but another writer can
            // replace or remove the slot before we acquire the write lock.
            let Some(mut occupied) = entry_by_hash(&mut managed.table, hash, key) else {
                return value;
            };
            let entry = occupied.get_mut();
            match update {
                Update::Expire { seq, inserted_at } => {
                    if (entry.seq, entry.inserted_at) == (seq, inserted_at)
                        && self.is_expired(entry, now)
                    {
                        remove_occupied(occupied, &mut managed.order);
                    }
                }
                Update::Renew => {
                    if self.needs_tti_renewal(entry, now) {
                        entry.last_accessed_at = now;
                        #[cfg(test)]
                        self.tti_renewals
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
        }

        value
    }

    pub async fn insert(&self, key: K, value: V) {
        if self.capacity_limit() == Some(0) {
            return;
        }
        let now = self.entry_time();
        // `write()` registers a heap-allocated listener even when there are
        // no readers. Avoid that allocation for uncontended publication and
        // retain the asynchronous wait when the same lock cannot be acquired.
        let mut guard = match self.inner.try_write() {
            Some(guard) => guard,
            None => self.inner.write().await,
        };
        match &mut *guard {
            Storage::Plain(inner) => {
                inner.insert(key, value);
            }
            Storage::Managed(inner) => {
                let (hash, entry) = inner.get_mut_with_hash(&key);
                if let Some(entry) = entry {
                    entry.value = value;
                    entry.inserted_at = now;
                    entry.last_accessed_at = now;
                    return;
                }
                inner.insert_new_with_hash(
                    key,
                    value,
                    now,
                    self.capacity_limit(),
                    self.eviction_guard(),
                    hash,
                );
            }
        }
    }

    /// Atomically derive and optionally store a value from the current entry.
    ///
    /// The closure runs synchronously under the cache's existing write lock.
    /// Returning `None` leaves an existing value unchanged and keeps a missing
    /// key absent. The key is cloned only when the operation inserts a new
    /// entry.
    pub async fn upsert_with_by_ref<Q, R>(
        &self,
        key: &Q,
        update: impl FnOnce(Option<&V>) -> (Option<V>, R),
    ) -> R
    where
        K: Borrow<Q>,
        Q: ToOwned<Owned = K> + Hash + Eq + ?Sized,
    {
        let now = self.entry_time();
        let mut guard = self.inner.write().await;
        match &mut *guard {
            Storage::Plain(inner) => {
                // The closure cannot yield while this write guard is held,
                // so the entry stays valid through publication.
                let current = inner.get_mut(key);
                let (next, result) = update(current.as_deref());
                let Some(next) = next else {
                    return result;
                };
                if let Some(slot) = current {
                    *slot = next;
                } else if self.capacity_limit() != Some(0) {
                    inner.insert(key.to_owned(), next);
                }
                result
            }
            Storage::Managed(inner) => {
                let (hash, mut current) = inner.get_mut_with_hash(key);
                if current
                    .as_ref()
                    .is_some_and(|entry| self.is_expired(entry, now))
                {
                    current = None;
                    inner.remove_key_with_hash(key, hash);
                }

                let (next, result) = update(current.as_ref().map(|entry| &entry.value));
                let Some(next) = next else {
                    return result;
                };

                if let Some(entry) = current {
                    entry.value = next;
                    entry.inserted_at = now;
                    entry.last_accessed_at = now;
                } else if self.capacity_limit() != Some(0) {
                    inner.insert_new_with_hash(
                        key.to_owned(),
                        next,
                        now,
                        self.capacity_limit(),
                        self.eviction_guard(),
                        hash,
                    );
                }

                result
            }
        }
    }

    /// Insert and return a clone of the value in one write lock. A caller
    /// that already probed this key passes that hash, so the Managed path
    /// neither rehashes to probe nor to place. Plain storage ignores the
    /// hash and hashes inside its own table.
    async fn insert_and_return_with_hash(&self, key: K, value: V, hash: Option<u64>) -> V {
        if self.capacity_limit() == Some(0) {
            return value;
        }
        let now = self.entry_time();
        let mut guard = self.inner.write().await;
        match &mut *guard {
            Storage::Plain(inner) => {
                let ret = value.clone();
                inner.insert(key, value);
                ret
            }
            Storage::Managed(inner) => {
                let hash = hash.unwrap_or_else(|| inner.hash_of(&key));
                if let Some(entry) = inner.get_mut_by_hash(hash, &key) {
                    let ret = value.clone();
                    entry.value = value;
                    entry.inserted_at = now;
                    entry.last_accessed_at = now;
                    return ret;
                }

                let ret = value.clone();
                inner.insert_new_with_hash(
                    key,
                    value,
                    now,
                    self.capacity_limit(),
                    self.eviction_guard(),
                    hash,
                );
                ret
            }
        }
    }

    pub async fn remove<Q>(&self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.remove_if(key, &|_| true).await
    }

    /// Remove a live entry only when its value matches, under the write lock.
    /// Borrowing the predicate lets call sites share one async state machine.
    pub(crate) async fn remove_if<Q>(
        &self,
        key: &Q,
        matches: &(dyn Fn(&V) -> bool + Sync),
    ) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let mut guard = self.inner.write().await;
        match &mut *guard {
            Storage::Plain(inner) => {
                if matches(inner.get(key)?) {
                    inner.remove_key(key)
                } else {
                    None
                }
            }
            Storage::Managed(inner) => {
                let hash = inner.hash_of(key);
                let occupied = entry_by_hash(&mut inner.table, hash, key)?;
                let entry = occupied.get();
                let expired = self.is_expired(entry, self.entry_time());
                if !expired && !matches(&entry.value) {
                    return None;
                }
                let slot = remove_occupied(occupied, &mut inner.order);
                (!expired).then_some(slot.value)
            }
        }
    }

    pub async fn invalidate<Q>(&self, key: &Q)
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        // Match insert: avoid an allocated listener when uncontended, but
        // await the same exclusive lock before removing a contended entry.
        let mut guard = match self.inner.try_write() {
            Some(guard) => guard,
            None => self.inner.write().await,
        };
        match &mut *guard {
            Storage::Plain(inner) => {
                inner.remove_key(key);
            }
            Storage::Managed(inner) => {
                inner.remove_key(key);
            }
        }
    }

    /// Reliably remove all entries, awaiting the write lock. Prefer this in
    /// async contexts over [`invalidate_all`](Self::invalidate_all), whose
    /// best-effort sync spin can skip the clear under sustained write
    /// contention.
    pub async fn clear(&self) {
        let mut guard = self.inner.write().await;
        guard.clear();
    }

    /// Sync invalidate. Spins briefly if the lock is held; kept for moka API
    /// parity. In async contexts prefer [`clear`](Self::clear), which can't
    /// silently skip the clear.
    #[cfg_attr(not(any(test, feature = "bench-harness")), allow(dead_code))]
    pub fn invalidate_all(&self) {
        for _ in 0..64 {
            if let Some(mut guard) = self.inner.try_write() {
                guard.clear();
                return;
            }
            std::hint::spin_loop();
        }
        log::warn!("PortableCache::invalidate_all: could not acquire write lock after retries");
    }

    /// The configured capacity, or `None` when unbounded. `Some(0)` is the
    /// off switch: `insert` short-circuits, so the cache never holds anything
    /// and a caller can skip work that only makes sense when it does.
    #[cfg(feature = "bench-harness")]
    pub fn configured_capacity(&self) -> Option<u64> {
        self.capacity_limit()
    }

    /// Best-effort entry count: a `try_read` that answers `0` while a writer
    /// holds the lock. Fine on a hot path that only needs a hint; a report
    /// wants [`entry_count_async`](Self::entry_count_async), which cannot
    /// under-read a cache that is being written to.
    #[cfg_attr(not(any(test, feature = "bench-harness")), allow(dead_code))]
    pub fn entry_count(&self) -> u64 {
        self.inner.try_read().map(|g| g.len() as u64).unwrap_or(0)
    }

    /// Entry count under an awaited read guard. Includes expired entries not
    /// yet swept, like [`entry_count`](Self::entry_count).
    pub async fn entry_count_async(&self) -> u64 {
        self.inner.read().await.len() as u64
    }

    pub(crate) async fn capacity_stats(&self) -> CapacityStats {
        let guard = self.inner.read().await;
        match &*guard {
            Storage::Plain(inner) => CapacityStats {
                entries: inner.len() as u64,
                evictions: 0,
                eviction_blocks: 0,
            },
            Storage::Managed(inner) => CapacityStats {
                entries: inner.len() as u64,
                evictions: inner.capacity_evictions,
                eviction_blocks: inner.capacity_eviction_blocks,
            },
        }
    }

    /// Reliable awaited snapshot of `(Arc<K>, V)` pairs. Prefer this over
    /// [`iter`](Self::iter) in async contexts: `iter` is best-effort (a
    /// `try_read` spin that yields an empty snapshot under write contention),
    /// which would silently skip entries an invalidation pass must see.
    pub async fn snapshot_entries(&self) -> Vec<(Arc<K>, V)> {
        let guard = self.inner.read().await;
        Self::snapshot(&guard)
    }

    /// Reliable awaited fold over `(&K, &V)`. Unlike the snapshot walks this
    /// clones nothing — memory reports must not themselves allocate in
    /// proportion to the cache — and unlike [`iter`](Self::iter) it cannot
    /// degrade to an empty walk under write contention.
    pub async fn fold_entries<A>(&self, init: A, mut f: impl FnMut(A, &K, &V) -> A) -> A {
        let guard = self.inner.read().await;
        match &*guard {
            Storage::Plain(inner) => inner.iter().fold(init, |acc, (k, v)| f(acc, k, v)),
            Storage::Managed(inner) => inner.iter().fold(init, |acc, (k, e)| f(acc, k, &e.value)),
        }
    }

    /// Entry count plus the bytes of the table and eviction order alone, for
    /// a cache whose payload is already charged elsewhere. No per-entry walk,
    /// so nothing is instantiated per `<K, V>` beyond the size arithmetic.
    pub async fn structural_stats(&self) -> wacore::stats::CollectionStats {
        let guard = self.inner.read().await;
        wacore::stats::CollectionStats::new(guard.len() as u64, guard.structural_bytes() as u64)
    }

    /// Entry count plus estimated retained bytes: the table and eviction
    /// order the cache itself holds, plus `per_entry` summed over the entries,
    /// under a single awaited read guard so the pair is mutually consistent
    /// (and never the empty best-effort snapshot [`iter`](Self::iter) can
    /// degrade to). Callers charge only what their entries point at; the
    /// slots and order nodes are charged here, once, for every cache.
    pub async fn memory_stats(
        &self,
        mut per_entry: impl FnMut(&K, &V) -> usize,
    ) -> wacore::stats::CollectionStats {
        let guard = self.inner.read().await;
        match &*guard {
            Storage::Plain(inner) => {
                let bytes: usize = inner.iter().map(|(k, v)| per_entry(k, v)).sum();
                wacore::stats::CollectionStats::new(
                    inner.len() as u64,
                    (bytes + inner.structural_bytes()) as u64,
                )
            }
            Storage::Managed(inner) => {
                let bytes: usize = inner.iter().map(|(k, e)| per_entry(k, &e.value)).sum();
                wacore::stats::CollectionStats::new(
                    inner.len() as u64,
                    (bytes + inner.structural_bytes()) as u64,
                )
            }
        }
    }

    /// Eager snapshot iterator over `(Arc<K>, V)`: snapshot, not lazy. Includes
    /// expired-but-not-yet-evicted entries (consistent with `entry_count`).
    /// Best-effort (`try_read` spin); use [`snapshot_entries`](Self::snapshot_entries)
    /// when missing an entry would be a correctness bug. Caller must not `.await`
    /// with the writer guard held from the same task — would deadlock on
    /// single-threaded runtimes.
    #[cfg_attr(not(any(test, feature = "bench-harness")), allow(dead_code))]
    pub fn iter(&self) -> std::vec::IntoIter<(Arc<K>, V)> {
        for _ in 0..1024 {
            if let Some(guard) = self.inner.try_read() {
                return Self::snapshot(&guard).into_iter();
            }
            std::hint::spin_loop();
        }
        log::warn!(
            "PortableCache::iter: could not acquire read lock after retries; \
             returning empty snapshot"
        );
        Vec::new().into_iter()
    }

    fn snapshot(guard: &Storage<K, V, S>) -> Vec<(Arc<K>, V)> {
        match guard {
            Storage::Plain(inner) => inner
                .iter()
                .map(|(k, v)| (Arc::new(k.clone()), v.clone()))
                .collect(),
            Storage::Managed(inner) => inner
                .iter()
                .map(|(k, e)| (Arc::new(k.clone()), e.value.clone()))
                .collect(),
        }
    }

    #[cfg(test)]
    fn is_plain(&self) -> bool {
        self.inner
            .try_read()
            .is_some_and(|guard| matches!(&*guard, Storage::Plain(_)))
    }

    /// Get or insert (single-flight). Takes key by value.
    ///
    /// The initializer is boxed only on cache miss — a hit returns without
    /// allocating. The boxing keeps the slow path monomorphic per `<K, V>`
    /// instead of per call-site future type. A racer that loses the
    /// double-check inside `get_with_slow` pays one
    /// spare box; deferring the box past the double-check would drag the
    /// future type parameter back into the slow path, re-stamping it per
    /// call site.
    #[inline]
    pub async fn get_with<F>(&self, key: K, init: F) -> V
    where
        F: Future<Output = V> + MaybeSend,
    {
        let mut hash = None;
        if let Some(v) = self.get_inner(&key, Some(&mut hash)).await {
            return v;
        }
        self.get_with_slow(key, Box::pin(init), hash).await
    }

    /// Get or insert (single-flight). Takes key by reference — only allocates
    /// the owned key (and the boxed initializer) on cache miss.
    #[inline]
    pub async fn get_with_by_ref<Q, F>(&self, key: &Q, init: F) -> V
    where
        K: Borrow<Q>,
        Q: ToOwned<Owned = K> + Hash + Eq + ?Sized,
        F: Future<Output = V> + MaybeSend,
    {
        let mut hash = None;
        if let Some(v) = self.get_inner(key, Some(&mut hash)).await {
            return v;
        }
        self.get_with_slow(key.to_owned(), Box::pin(init), hash)
            .await
    }

    /// Miss path shared by [`get_with`](Self::get_with) and
    /// [`get_with_by_ref`](Self::get_with_by_ref): single-flight init under the
    /// per-key lock, with a double-checked `get` so a collided or racing key
    /// still resolves to the first inserted value.
    async fn get_with_slow(
        &self,
        key: K,
        init: BoxFuture<'_, V>,
        mut probe_hash: Option<u64>,
    ) -> V {
        let registry = self.init_locks();
        let hash = registry.hash_of(&key);
        // The cleanup guard holds the sole long-lived Arc so its Drop sees an
        // exact strong count if this future is cancelled at any await below.
        let mut cleanup = InitLockCleanup {
            registry,
            hash,
            lock: Some(registry.acquire(hash).await),
        };

        let value = {
            let _init_guard = cleanup
                .lock
                .as_ref()
                .expect("init-lock cleanup still armed")
                .lock()
                .await;
            // Double-check after acquiring the per-key lock, by the probe
            // hash the fast path already computed for this key.
            if let Some(v) = self.get_inner(&key, Some(&mut probe_hash)).await {
                v
            } else {
                let value = init.await;
                self.insert_and_return_with_hash(key, value, probe_hash)
                    .await
            }
        };

        let init_mutex = cleanup.disarm();
        drop(cleanup);
        registry.reclaim(hash, &init_mutex).await;
        value
    }

    /// Stores made by the TTI renewal path since construction.
    #[cfg(test)]
    fn tti_renewals(&self) -> u64 {
        self.tti_renewals.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(test)]
    async fn debug_seq<Q>(&self, key: &Q) -> Option<u64>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let guard = self.inner.read().await;
        let Storage::Managed(inner) = &*guard else {
            return None;
        };
        inner.get(key).map(|e| e.seq)
    }

    #[cfg(test)]
    async fn debug_stamps<Q>(&self, key: &Q) -> Option<(Instant, Instant)>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let guard = self.inner.read().await;
        let Storage::Managed(inner) = &*guard else {
            return None;
        };
        inner.get(key).map(|e| (e.inserted_at, e.last_accessed_at))
    }

    #[cfg(test)]
    async fn debug_order_len(&self) -> usize {
        let guard = self.inner.read().await;
        match &*guard {
            Storage::Plain(_) => 0,
            Storage::Managed(inner) => inner.order.len(),
        }
    }

    /// Test-only read that leaves the second-chance bit alone, so a test can
    /// observe eviction order without feeding it.
    #[cfg(test)]
    async fn get_no_touch<Q>(&self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let guard = self.inner.read().await;
        match &*guard {
            Storage::Plain(inner) => inner.get(key).cloned(),
            Storage::Managed(inner) => inner.get(key).map(|e| e.value.clone()),
        }
    }

    /// Evict expired entries and clean up unused init locks.
    pub async fn run_pending_tasks(&self) {
        // Nothing can be expired without a TTL or TTI, so a cache configured
        // with neither (the coordination caches, the default LID/PN maps)
        // skips the write lock and the table walk; only the init-lock sweep
        // below applies to it.
        if self.ttl.is_some() || self.tti.is_some() {
            let now = self.entry_time();
            let mut guard = self.inner.write().await;
            let Storage::Managed(managed) = &mut *guard else {
                return;
            };
            let ttl_cutoff = expiry_cutoff(now, self.ttl);
            let tti_cutoff = expiry_cutoff(now, self.tti);
            if ttl_cutoff.is_some() || tti_cutoff.is_some() {
                managed.retain_unexpired(|entry| {
                    ttl_cutoff.is_some_and(|cutoff| entry.inserted_at <= cutoff)
                        || tti_cutoff.is_some_and(|cutoff| entry.last_accessed_at <= cutoff)
                });
            }
        }

        // Clean up init locks not actively held. `get()`, not `init_locks()`: a
        // cache that never single-flighted has no registry to sweep, and building
        // one here would undo the lazy construction.
        if let Some(registry) = self.init_locks.get() {
            registry.retain_active().await;
        }
    }
}

impl<K, V, S> Clone for PortableCache<K, V, S> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            init_locks: OnceLock::from(Arc::clone(self.init_locks())),
            #[cfg(not(feature = "instance-clock"))]
            max_capacity: self.capacity_limit(),
            ttl: self.ttl,
            tti: self.tti,
            #[cfg(not(feature = "instance-clock"))]
            evict_guard: self.eviction_guard(),
            #[cfg(feature = "instance-clock")]
            policy: self.policy.clone(),
            #[cfg(test)]
            tti_renewals: Arc::clone(&self.tti_renewals),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[tokio::test]
    async fn invalidation_waits_for_readers_and_cancellation_keeps_the_entry() {
        for capacity in [u64::MAX, 2] {
            let cache = PortableCache::builder().max_capacity(capacity).build();
            cache.insert(1, 10).await;
            let reader = cache.inner.read().await;
            {
                let mut cancelled = std::pin::pin!(cache.invalidate(&1));
                assert!(futures::poll!(&mut cancelled).is_pending());
            }
            drop(reader);
            assert_eq!(cache.get(&1).await, Some(10));

            let reader = cache.inner.read().await;
            let mut waiting = std::pin::pin!(cache.invalidate(&1));
            assert!(futures::poll!(&mut waiting).is_pending());
            drop(reader);
            waiting.await;
            assert_eq!(cache.get(&1).await, None);
        }
    }

    #[tokio::test]
    async fn invalidation_cannot_bypass_a_writer_waiting_for_readers() {
        for capacity in [u64::MAX, 2] {
            for queued_before_release in [false, true] {
                let cache = PortableCache::builder().max_capacity(capacity).build();
                cache.insert(1, 0).await;
                let reader = cache.inner.read().await;
                let mut writer = std::pin::pin!(cache.insert(1, 10));
                assert!(futures::poll!(&mut writer).is_pending());
                let mut invalidation = std::pin::pin!(cache.invalidate(&1));
                if queued_before_release {
                    assert!(futures::poll!(&mut invalidation).is_pending());
                }
                drop(reader);
                // Also exercise a fresh invalidator whose first poll lands
                // after release, before the older writer is driven again.
                assert!(futures::poll!(&mut invalidation).is_pending());
                writer.await;
                invalidation.await;
                assert_eq!(cache.get(&1).await, None);
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn invalidation_on_another_worker_waits_for_the_queued_writer() {
        for capacity in [u64::MAX, 2] {
            let cache = Arc::new(PortableCache::builder().max_capacity(capacity).build());
            cache.insert(1, 10).await;
            let reader = cache.inner.read().await;
            let mut writer = std::pin::pin!(cache.insert(1, 20));
            assert!(futures::poll!(&mut writer).is_pending());
            let release = Arc::new(tokio::sync::Barrier::new(2));
            let (entered, arrived) = tokio::sync::oneshot::channel();
            let invalidator = {
                let cache = Arc::clone(&cache);
                let release = Arc::clone(&release);
                tokio::spawn(async move {
                    release.wait().await;
                    let mut waiting = std::pin::pin!(cache.invalidate(&1));
                    assert!(futures::poll!(&mut waiting).is_pending());
                    entered.send(()).unwrap();
                    waiting.await;
                })
            };
            // The other worker's first invalidation attempt races this reader
            // release, while the earlier writer still owns queue admission.
            release.wait().await;
            drop(reader);
            tokio::time::timeout(Duration::from_secs(5), arrived)
                .await
                .unwrap()
                .unwrap();
            writer.await;
            tokio::time::timeout(Duration::from_secs(5), invalidator)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(cache.get(&1).await, None);
        }
    }

    #[tokio::test]
    async fn insert_waits_for_readers_and_cancelled_wait_does_not_publish() {
        for capacity in [u64::MAX, 2] {
            let cache = PortableCache::builder().max_capacity(capacity).build();
            cache.insert(1, 10).await;
            let reader = cache.inner.read().await;
            {
                let mut cancelled = std::pin::pin!(cache.insert(1, 20));
                assert!(futures::poll!(&mut cancelled).is_pending());
            }
            let mut waiting = std::pin::pin!(cache.insert(2, 30));
            assert!(futures::poll!(&mut waiting).is_pending());
            drop(reader);
            waiting.await;
            assert_eq!(cache.get(&1).await, Some(10));
            assert_eq!(cache.get(&2).await, Some(30));
        }
    }

    #[tokio::test]
    async fn insert_fast_attempts_cannot_bypass_a_writer_waiting_for_readers() {
        for capacity in [u64::MAX, 2] {
            let cache = PortableCache::builder().max_capacity(capacity).build();
            cache.insert(1, 0).await;
            let reader = cache.inner.read().await;
            let mut first = std::pin::pin!(cache.insert(1, 10));
            assert!(futures::poll!(&mut first).is_pending());
            drop(reader);

            // The earlier writer owns the writer mutex while waiting for the
            // reader to leave. Fresh fast attempts must not steal that grant,
            // even after the reader has left and before the waiter is polled.
            for _ in 0..64 {
                let mut barger = std::pin::pin!(cache.insert(1, 99));
                assert!(futures::poll!(&mut barger).is_pending());
            }
            let mut successor = std::pin::pin!(cache.insert(1, 20));
            assert!(futures::poll!(&mut successor).is_pending());
            first.await;
            assert_eq!(cache.get(&1).await, Some(10));
            successor.await;
            assert_eq!(cache.get(&1).await, Some(20));
        }
    }

    #[test]
    fn sync_ttl_admission_is_atomic_and_bounded() {
        let cache = Arc::new(SyncTtlCache::new(2, None));
        let admitted = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    cache.upsert(&1, |entry| {
                        if entry.is_none() {
                            admitted.fetch_add(1, Ordering::Relaxed);
                            Some(1)
                        } else {
                            None
                        }
                    })
                });
            }
        });
        assert_eq!(admitted.load(Ordering::Relaxed), 1);
        for key in 2..10 {
            cache.insert(key, key);
            assert_eq!(cache.entry_count(), 2);
            assert_eq!(cache.get(&key), Some(key));
        }
    }

    #[test]
    fn sync_ttl_expiry_and_disabled_capacity() {
        let expired = SyncTtlCache::new(2, Some(Duration::ZERO));
        expired.insert(1, 1);
        assert_eq!(expired.get(&1), None);
        expired.insert(2, 2);
        expired.run_pending_tasks();
        assert_eq!(expired.entry_count(), 0);

        let disabled = SyncTtlCache::new(0, None);
        disabled.insert(1, 1);
        assert_eq!(disabled.get(&1), None);
        assert_eq!(disabled.entry_count(), 0);
    }

    #[test]
    fn empty_dedup_table_releases_its_buckets_and_serves_the_next_burst() {
        const BURST: u32 = 4_000;
        let cache = SyncTtlCache::new(u64::from(BURST) * 4, None);
        let cold_start = Instant::now();
        for key in 0..BURST {
            cache.insert(key, key);
        }
        let cold_fill = cold_start.elapsed();
        let grown = cache.table_capacity();
        assert!(
            grown >= 4096,
            "churn must grow the table to production size, got {grown} buckets"
        );
        let grown_bytes = cache.memory_stats(|_, _| 0).bytes;

        for key in 0..BURST {
            cache.with(|guard| guard.remove(&key));
        }
        assert_eq!(cache.entry_count(), 0);
        let shrunk = cache.table_capacity();
        assert!(
            shrunk < grown,
            "empty table must release its buckets: {grown} -> {shrunk}"
        );
        assert_eq!(
            shrunk, 0,
            "empty table must release all buckets: {grown} -> {shrunk}"
        );
        let shrunk_bytes = cache.memory_stats(|_, _| 0).bytes;
        assert_eq!(
            shrunk_bytes, 0,
            "empty table must retain no structural bytes"
        );
        eprintln!(
            "dedup shrink: {grown} -> {shrunk} buckets, {grown_bytes} -> {shrunk_bytes} structural bytes (cold fill took {cold_fill:?})"
        );

        let start = Instant::now();
        for key in 0..BURST {
            cache.insert(key, key);
        }
        let regrow_fill = start.elapsed();
        for key in 0..BURST {
            assert_eq!(cache.get(&key), Some(key));
        }
        eprintln!(
            "dedup regrow: {BURST} inserts in {regrow_fill:?} (cold fill took {cold_fill:?})"
        );
        assert_eq!(cache.entry_count(), u64::from(BURST));
    }

    #[tokio::test]
    async fn pinned_eviction_has_bounded_probe_work() {
        for count in [64usize, 128, 256, 4096] {
            let probes = Arc::new(AtomicUsize::new(0));
            let cache = PortableCache::builder()
                .max_capacity(2)
                .evict_guard(|value: &Arc<AtomicUsize>| {
                    value.fetch_add(1, Ordering::Relaxed);
                    Arc::strong_count(value) <= 1
                })
                .build();
            for key in 0..count {
                cache.insert(key, Arc::clone(&probes)).await;
            }
            let visits = probes.load(Ordering::Relaxed);
            assert_eq!(cache.entry_count(), count as u64);
            assert!(visits <= count * 64, "unbounded scan work: {visits}");
            eprintln!("audit: {count} pinned entries, {visits} eviction probes");
        }
    }

    #[tokio::test]
    async fn bounded_eviction_eventually_reclaims_released_locks() {
        let cache = PortableCache::builder()
            .max_capacity(2)
            .evict_guard(|value: &Arc<()>| Arc::strong_count(value) <= 1)
            .build();
        let mut held = Vec::new();
        for key in 0..256usize {
            let value = Arc::new(());
            held.push(value.clone());
            cache.insert(key, value).await;
        }
        for (key, value) in held.iter().enumerate() {
            assert!(Arc::ptr_eq(&cache.get(&key).await.unwrap(), value));
        }
        drop(held);
        for key in 256..288 {
            cache.insert(key, Arc::new(())).await;
        }
        assert_eq!(cache.entry_count(), 2);
    }

    #[tokio::test]
    async fn bounded_second_chances_report_and_reclaim_deferred_capacity() {
        let cache = PortableCache::builder()
            .max_capacity(128)
            .evict_guard(|_: &()| true)
            .build();
        for key in 0..128usize {
            cache.insert(key, ()).await;
            cache.get(&key).await.unwrap();
        }
        cache.insert(128, ()).await;
        assert_eq!(cache.entry_count(), 129);
        assert_eq!(cache.capacity_stats().await.eviction_blocks, 1);
        for key in 129..133 {
            cache.insert(key, ()).await;
        }
        assert_eq!(cache.entry_count(), 128);
    }

    fn build_cache<K, V>() -> PortableCache<K, V>
    where
        K: Hash + Eq + Clone + Send + Sync + 'static,
        V: Clone + Send + Sync + 'static,
    {
        PortableCache::builder().max_capacity(100).build()
    }

    #[tokio::test]
    async fn test_basic_insert_and_get() {
        let cache = build_cache::<String, String>();

        assert!(cache.get("key1").await.is_none());

        cache.insert("key1".to_string(), "value1".to_string()).await;
        assert_eq!(cache.get("key1").await, Some("value1".to_string()));
    }

    #[tokio::test]
    async fn capacity_only_cache_uses_clock_free_timestamps() {
        let cache = build_cache::<String, String>();
        assert_eq!(cache.entry_time(), Instant::ZERO);

        cache.insert("key".into(), "value".into()).await;
        assert_eq!(cache.get("key").await.as_deref(), Some("value"));

        let stamps = cache
            .debug_stamps("key")
            .await
            .expect("inserted cache entry");
        assert_eq!(stamps.0, Instant::ZERO);
        assert_eq!(stamps.1, Instant::ZERO);
    }

    #[tokio::test]
    async fn test_update_existing_key() {
        let cache = build_cache::<String, String>();

        cache.insert("key1".to_string(), "v1".to_string()).await;
        cache.insert("key1".to_string(), "v2".to_string()).await;
        assert_eq!(cache.get("key1").await, Some("v2".to_string()));
        assert_eq!(cache.entry_count(), 1);
    }

    #[tokio::test]
    async fn conditional_removal_preserves_mismatches_and_has_one_winner() {
        for cache in [
            build_cache::<String, u32>(),
            PortableCache::builder().build(),
        ] {
            cache.insert("key".into(), 7).await;
            assert_eq!(cache.remove_if("key", &|value| *value == 6).await, None);
            assert_eq!(cache.get("key").await, Some(7));
            let (first, second) = tokio::join!(
                cache.remove_if("key", &|value| *value == 7),
                cache.remove_if("key", &|value| *value == 7),
            );
            assert_eq!(
                usize::from(first.is_some()) + usize::from(second.is_some()),
                1
            );
            assert_eq!(first.or(second), Some(7));
            assert_eq!(cache.get("key").await, None);
        }
    }

    #[tokio::test]
    async fn upsert_with_by_ref_serializes_read_modify_write() {
        let caches: [PortableCache<String, u32>; 2] =
            [PortableCache::builder().build(), build_cache()];
        for cache in caches {
            let cache = Arc::new(cache);
            let mut tasks = Vec::new();
            for _ in 0..32 {
                let cache = Arc::clone(&cache);
                tasks.push(tokio::spawn(async move {
                    cache
                        .upsert_with_by_ref("counter", |current| {
                            let next = current.copied().unwrap_or_default() + 1;
                            (Some(next), next)
                        })
                        .await
                }));
            }

            let mut results = Vec::with_capacity(tasks.len());
            for task in tasks {
                results.push(task.await.unwrap());
            }
            results.sort_unstable();

            assert_eq!(results, (1..=32).collect::<Vec<_>>());
            assert_eq!(cache.get("counter").await, Some(32));

            let unchanged = cache
                .upsert_with_by_ref("counter", |current| (None, current.copied()))
                .await;
            assert_eq!(unchanged, Some(32));
            assert_eq!(cache.get("counter").await, Some(32));
        }
    }

    #[tokio::test]
    async fn upsert_without_replacement_preserves_live_metadata() {
        let cache = PortableCache::builder()
            .max_capacity(2)
            .time_to_live(Duration::from_secs(3600))
            .time_to_idle(Duration::from_secs(3600))
            .build();
        cache.insert("key".to_owned(), 7).await;
        let stamps = cache.debug_stamps("key").await;
        let seq = cache.debug_seq("key").await;
        let result = cache
            .upsert_with_by_ref("key", |current| {
                assert_eq!(current, Some(&7));
                (None, 123)
            })
            .await;
        assert_eq!(result, 123);
        assert_eq!(cache.debug_stamps("key").await, stamps);
        assert_eq!(cache.debug_seq("key").await, seq);
        let guard = cache.inner.read().await;
        let Storage::Managed(inner) = &*guard else {
            panic!("time-bounded cache must be managed");
        };
        let entry = inner.get("key").unwrap();
        assert_eq!(entry.value, 7);
        assert!(!entry.referenced.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn upsert_without_replacement_removes_expired_entries() {
        for idle in [false, true] {
            let builder = PortableCache::builder().max_capacity(2);
            let cache = if idle {
                builder.time_to_idle(Duration::ZERO).build()
            } else {
                builder.time_to_live(Duration::ZERO).build()
            };
            cache.insert("expired".to_owned(), 7).await;
            assert_eq!(cache.entry_count(), 1);
            let result = cache
                .upsert_with_by_ref("expired", |current| {
                    assert_eq!(current, None);
                    (None, 123)
                })
                .await;
            assert_eq!(result, 123);
            assert_eq!(cache.entry_count(), 0);
            assert_eq!(cache.debug_order_len().await, 0);
        }
        let disabled: PortableCache<String, u32> = PortableCache::builder().max_capacity(0).build();
        let result = disabled
            .upsert_with_by_ref("absent", |current| {
                assert_eq!(current, None);
                (Some(7), 123)
            })
            .await;
        assert_eq!(result, 123);
        assert_eq!(disabled.entry_count(), 0);
    }

    #[tokio::test]
    async fn test_capacity_eviction() {
        let cache: PortableCache<String, u32> = PortableCache::builder().max_capacity(3).build();

        cache.insert("a".into(), 1).await;
        cache.insert("b".into(), 2).await;
        cache.insert("c".into(), 3).await;
        assert_eq!(cache.entry_count(), 3);

        cache.insert("d".into(), 4).await;
        assert_eq!(cache.entry_count(), 3);
        assert!(cache.get("a").await.is_none());
        assert_eq!(cache.get("b").await, Some(2));
        assert_eq!(cache.get("d").await, Some(4));
        assert_eq!(
            cache.capacity_stats().await,
            CapacityStats {
                entries: 3,
                evictions: 1,
                eviction_blocks: 0,
            }
        );
    }

    #[tokio::test]
    async fn fixed_hash_seed_cache_evicts_like_default() {
        type DetState = std::hash::BuildHasherDefault<std::hash::DefaultHasher>;
        let cache: PortableCache<String, u32, DetState> = PortableCache::builder()
            .max_capacity(2)
            .hash_builder(DetState::default())
            .build();

        cache.insert("a".into(), 1).await;
        cache.insert("b".into(), 2).await;
        cache.insert("c".into(), 3).await;
        assert_eq!(cache.entry_count(), 2);
        assert!(cache.get("a").await.is_none());
        assert_eq!(cache.get("c").await, Some(3));
    }

    /// A supplied hasher without `Default` still builds: only the
    /// unseeded path draws a fresh seed, never the explicit one.
    #[tokio::test]
    async fn supplied_hasher_without_default_builds() {
        use std::hash::{BuildHasher, Hasher};

        #[derive(Clone, Copy)]
        struct FixedSeed(u64);
        struct FixedHasher(u64);
        impl Hasher for FixedHasher {
            fn write(&mut self, bytes: &[u8]) {
                for b in bytes {
                    self.0 = self.0.wrapping_mul(0x100000001b3).wrapping_add(*b as u64);
                }
            }
            fn finish(&self) -> u64 {
                self.0
            }
        }
        impl BuildHasher for FixedSeed {
            type Hasher = FixedHasher;
            fn build_hasher(&self) -> FixedHasher {
                FixedHasher(self.0)
            }
        }

        let cache: PortableCache<String, u32, FixedSeed> = PortableCache::builder()
            .max_capacity(2)
            .hash_builder(FixedSeed(0x9E3779B97F4A7C15))
            .build();

        cache.insert("a".into(), 1).await;
        cache.insert("b".into(), 2).await;
        cache.insert("c".into(), 3).await;
        assert_eq!(cache.entry_count(), 2);
    }

    #[tokio::test]
    async fn evict_guard_protects_held_entries() {
        type Lock = Arc<AsyncMutex<()>>;
        let guarded: PortableCache<String, Lock> = PortableCache::builder()
            .max_capacity(2)
            .evict_guard(|m| Arc::strong_count(m) <= 1)
            .build();

        // Insert an entry and keep an external clone — a live task holding the lock.
        let held: Lock = Arc::new(AsyncMutex::new(()));
        guarded.insert("held".into(), held.clone()).await;

        // Churn far past capacity with fresh, unheld entries.
        for i in 0..5 {
            guarded
                .insert(format!("k{i}"), Arc::new(AsyncMutex::new(())))
                .await;
        }

        // The held entry survives (protected) and is the SAME mutex instance, so a
        // later lookup can't mint a duplicate that two writers would race.
        let again = guarded
            .get("held")
            .await
            .expect("held entry must not be FIFO-evicted");
        assert!(Arc::ptr_eq(&held, &again), "same mutex instance preserved");

        // Contrast: with no guard the identical churn FIFO-evicts the held entry.
        let unguarded: PortableCache<String, Lock> =
            PortableCache::builder().max_capacity(2).build();
        unguarded.insert("held".into(), held.clone()).await;
        for i in 0..5 {
            unguarded
                .insert(format!("k{i}"), Arc::new(AsyncMutex::new(())))
                .await;
        }
        assert!(
            unguarded.get("held").await.is_none(),
            "an unguarded cache FIFO-evicts the held entry (the bug this guards)"
        );
    }

    #[tokio::test]
    async fn evict_guard_allows_temporary_over_capacity_when_all_held() {
        type Lock = Arc<AsyncMutex<()>>;
        let cache: PortableCache<String, Lock> = PortableCache::builder()
            .max_capacity(2)
            .evict_guard(|m| Arc::strong_count(m) <= 1)
            .build();

        // Hold every entry, then insert one more: with nothing evictable the cache
        // grows past capacity rather than dropping a live lock.
        let mut held = Vec::new();
        for i in 0..3 {
            let lock: Lock = Arc::new(AsyncMutex::new(()));
            held.push(lock.clone());
            cache.insert(format!("k{i}"), lock).await;
        }
        assert_eq!(
            cache.entry_count(),
            3,
            "all entries held -> cache exceeds capacity instead of evicting a live lock"
        );
        assert_eq!(
            cache.capacity_stats().await,
            CapacityStats {
                entries: 3,
                evictions: 0,
                eviction_blocks: 1,
            }
        );

        // Drop the external refs; the next insert now evicts back down to capacity.
        drop(held);
        cache
            .insert("fresh".into(), Arc::new(AsyncMutex::new(())))
            .await;
        assert_eq!(
            cache.entry_count(),
            2,
            "once entries are released, eviction resumes down to capacity"
        );
        assert_eq!(
            cache.capacity_stats().await,
            CapacityStats {
                entries: 2,
                evictions: 2,
                eviction_blocks: 1,
            }
        );
    }

    /// A bounded cache is least-recently-used, not first-in-first-out: an
    /// entry that keeps being read outlives everything inserted after it,
    /// while an entry never read again is evicted in insertion order.
    #[tokio::test]
    async fn a_read_entry_outlives_entries_inserted_after_it() {
        let cache: PortableCache<String, u32> = PortableCache::builder().max_capacity(8).build();
        cache.insert("hot".to_string(), 1).await;
        cache.insert("cold".to_string(), 2).await;
        for i in 0..64u32 {
            cache.insert(format!("filler-{i}"), i).await;
            assert_eq!(
                cache.get("hot").await,
                Some(1),
                "hot entry evicted after {i} inserts"
            );
        }
        assert_eq!(
            cache.get("cold").await,
            None,
            "an unread entry must age out"
        );
        assert_eq!(cache.entry_count(), 8);
    }

    /// A hit never takes the write lock or moves the entry: the second
    /// chance is spent by the eviction that reaches it, which re-queues it
    /// once and drops it the next time round if nothing read it again.
    #[tokio::test]
    async fn a_hit_is_spent_by_one_eviction_pass() {
        let cache: PortableCache<String, u32> = PortableCache::builder().max_capacity(4).build();
        cache.insert("a".to_string(), 1).await;
        let seq_before = cache.debug_seq("a").await;
        cache.get("a").await;
        assert_eq!(
            cache.debug_seq("a").await,
            seq_before,
            "a hit must not reorder under the read lock"
        );
        // Filling past capacity reaches `a` first; the hit re-queues it
        // behind the fillers instead of evicting it.
        for i in 0..4u32 {
            cache.insert(format!("b{i}"), i).await;
        }
        assert_eq!(cache.get_no_touch("a").await, Some(1));
        assert!(cache.debug_seq("a").await > seq_before);
        // Not read since: the next pass over it evicts.
        for i in 4..8u32 {
            cache.insert(format!("b{i}"), i).await;
        }
        assert_eq!(cache.get_no_touch("a").await, None);
    }

    /// When every entry has been hit since the last pass, the pass that spends
    /// their chances must not end the eviction: the cache stays at capacity.
    #[tokio::test]
    async fn an_all_referenced_pass_still_evicts() {
        let cache: PortableCache<String, u32> = PortableCache::builder().max_capacity(1).build();
        cache.insert("a".to_string(), 1).await;
        cache.get("a").await;
        cache.insert("b".to_string(), 2).await;
        let stats = cache.capacity_stats().await;
        assert_eq!(stats.entries, 1);
        assert_eq!(stats.eviction_blocks, 0);
        assert_eq!(cache.get_no_touch("a").await, None);
        assert_eq!(cache.get_no_touch("b").await, Some(2));
    }

    #[tokio::test]
    async fn test_remove_then_eviction_preserves_fifo_order() {
        // A removed key must leave the FIFO `order` consistent: eviction must skip
        // it (no stale order entry) and still evict the genuinely-oldest survivor.
        let cache: PortableCache<String, u32> = PortableCache::builder().max_capacity(3).build();
        cache.insert("a".into(), 1).await;
        cache.insert("b".into(), 2).await;
        cache.insert("c".into(), 3).await;

        // Remove the oldest, then fill back to capacity.
        assert_eq!(cache.remove("a").await, Some(1));
        cache.insert("d".into(), 4).await; // count = 3 (b, c, d), no eviction
        assert_eq!(cache.entry_count(), 3);

        // Next insert evicts the now-oldest survivor (b), not the removed "a".
        cache.insert("e".into(), 5).await;
        assert_eq!(cache.entry_count(), 3);
        assert!(cache.get("b").await.is_none(), "b was the oldest survivor");
        assert_eq!(cache.get("c").await, Some(3));
        assert_eq!(cache.get("d").await, Some(4));
        assert_eq!(cache.get("e").await, Some(5));
    }

    #[tokio::test]
    async fn test_zero_capacity_disables_caching() {
        let cache: PortableCache<String, u32> = PortableCache::builder().max_capacity(0).build();

        cache.insert("a".into(), 1).await;
        assert!(cache.get("a").await.is_none());
        assert_eq!(cache.entry_count(), 0);
    }

    /// Expiry decided against a supplied instant, so the boundary (exactly at
    /// the deadline, which counts as expired) is pinned without depending on
    /// wall-clock timing.
    #[test]
    fn expiry_boundary_is_exact_under_a_controlled_clock() {
        let ttl = Duration::from_secs(60);
        let tti = Duration::from_secs(10);
        let cache: PortableCache<String, u32> = PortableCache::builder()
            .max_capacity(100)
            .time_to_live(ttl)
            .time_to_idle(tti)
            .build();

        let inserted = Instant::ZERO + Duration::from_secs(1_000);
        let entry = Slot {
            value: 1,
            inserted_at: inserted,
            last_accessed_at: inserted,
            seq: 0,
            referenced: portable_atomic::AtomicBool::new(false),
            key: String::new(),
            hash: 0,
        };

        assert!(!cache.is_expired(&entry, inserted + tti - Duration::from_nanos(1)));
        assert!(cache.is_expired(&entry, inserted + tti), "TTI is inclusive");

        let idle_free: PortableCache<String, u32> = PortableCache::builder()
            .max_capacity(100)
            .time_to_live(ttl)
            .build();
        assert!(!idle_free.is_expired(&entry, inserted + ttl - Duration::from_nanos(1)));
        assert!(
            idle_free.is_expired(&entry, inserted + ttl),
            "TTL is inclusive"
        );
    }

    #[test]
    fn sweep_cutoff_matches_elapsed_expiry() {
        let ns = Duration::from_nanos;
        let stamps = [
            Instant::ZERO,
            Instant::ZERO + ns(1),
            Instant::ZERO + ns(100),
            Instant::ZERO + Duration::MAX,
        ];
        let durations = [
            None,
            Some(Duration::ZERO),
            Some(ns(1)),
            Some(ns(99)),
            Some(ns(100)),
            Some(ns(u64::MAX)),
            Some(Duration::MAX),
        ];

        for now in stamps {
            for duration in durations {
                let cutoff = expiry_cutoff(now, duration);
                for stamp in stamps {
                    assert_eq!(
                        cutoff.is_some_and(|cutoff| stamp <= cutoff),
                        duration.is_some_and(|duration| {
                            now.saturating_duration_since(stamp) >= duration
                        }),
                        "{now:?} {stamp:?} {duration:?}",
                    );
                }
            }
        }
    }

    /// The renewal tolerance is a hard boundary, pinned against a supplied
    /// instant so it does not depend on wall-clock timing.
    #[test]
    fn tti_renewal_tolerance_is_exact_under_a_controlled_clock() {
        let tti = Duration::from_secs(3600);
        let tolerance = tti / TTI_RENEWAL_DIVISOR;
        let cache: PortableCache<String, u32> = PortableCache::builder()
            .max_capacity(100)
            .time_to_idle(tti)
            .build();

        let stamped = Instant::ZERO + Duration::from_secs(1_000);
        let entry = Slot {
            value: 1,
            inserted_at: stamped,
            last_accessed_at: stamped,
            seq: 0,
            referenced: portable_atomic::AtomicBool::new(false),
            key: String::new(),
            hash: 0,
        };

        assert!(!cache.needs_tti_renewal(&entry, stamped));
        assert!(!cache.needs_tti_renewal(&entry, stamped + tolerance - Duration::from_nanos(1)));
        assert!(
            cache.needs_tti_renewal(&entry, stamped + tolerance),
            "the renewal tolerance is inclusive, like the expiry boundary"
        );

        // Without TTI there is nothing to renew, so `get` never leaves the read
        // path however stale the stamp is.
        let ttl_only: PortableCache<String, u32> = PortableCache::builder()
            .max_capacity(100)
            .time_to_live(tti)
            .build();
        assert!(!ttl_only.needs_tti_renewal(&entry, stamped + tti * 100));
    }

    /// The declared contract of the tolerance: a skipped renewal leaves the
    /// stamp behind the real access, so an entry can expire up to one tolerance
    /// window EARLY, and never a nanosecond late. Serving a long-expired entry
    /// is the error direction this design must not have.
    #[test]
    fn a_skipped_renewal_expires_early_never_late() {
        let tti = Duration::from_secs(3600);
        let tolerance = tti / TTI_RENEWAL_DIVISOR;
        let cache: PortableCache<String, u32> = PortableCache::builder()
            .max_capacity(100)
            .time_to_idle(tti)
            .build();

        // Worst case: the real access landed a hair before the tolerance
        // elapsed, so the recorded stamp lags it by (almost) a full window.
        let stamped = Instant::ZERO + Duration::from_secs(1_000);
        let real_access = stamped + tolerance - Duration::from_nanos(1);
        let entry = Slot {
            value: 1,
            inserted_at: stamped,
            last_accessed_at: stamped,
            seq: 0,
            referenced: portable_atomic::AtomicBool::new(false),
            key: String::new(),
            hash: 0,
        };

        // Never late: gone by `real_access + tti` at the very latest.
        assert!(cache.is_expired(&entry, real_access + tti));
        // At most one tolerance window early, never more.
        assert!(cache.is_expired(&entry, stamped + tti));
        assert!(!cache.is_expired(&entry, real_access + tti - tolerance));

        // A key used at least once per window is restamped well inside the
        // TTI, so continuous use still keeps it alive indefinitely.
        assert!(tolerance < tti);
    }

    /// The point of the design: repeated lookups of a hot key stay on the read
    /// lock. Observed through the stamp, which only a write-lock renewal moves.
    #[tokio::test]
    async fn a_hot_key_is_not_restamped_on_every_get() {
        // TTI far longer than this test runs, so no lookup comes near the
        // renewal tolerance.
        let cache: PortableCache<String, u32> = PortableCache::builder()
            .max_capacity(100)
            .time_to_idle(Duration::from_secs(3600))
            .build();
        cache.insert("k".into(), 1).await;

        let stamp = |cache: PortableCache<String, u32>| async move {
            cache.debug_stamps("k").await.expect("entry").1
        };
        let before = stamp(cache.clone()).await;

        for _ in 0..1_000 {
            assert_eq!(cache.get("k").await, Some(1));
        }

        assert_eq!(
            stamp(cache.clone()).await,
            before,
            "a lookup inside the renewal tolerance must not take the write lock"
        );
        assert_eq!(cache.tti_renewals(), 0, "no lookup reached the write path");
    }

    /// The other half of the contract: once the stamp ages past the tolerance,
    /// a lookup does promote to the write lock and renew it, so a continuously
    /// used entry never idles out.
    #[tokio::test]
    async fn a_get_past_the_tolerance_renews_the_stamp() {
        // 4s TTI => 250ms tolerance. Polling every 25ms renews long before the
        // entry could idle out.
        let cache: PortableCache<String, u32> = PortableCache::builder()
            .max_capacity(100)
            .time_to_idle(Duration::from_secs(4))
            .build();
        cache.insert("k".into(), 1).await;

        let stamp = |cache: PortableCache<String, u32>| async move {
            cache.debug_stamps("k").await.expect("entry").1
        };
        let before = stamp(cache.clone()).await;

        let mut renewed = false;
        for _ in 0..400 {
            assert_eq!(cache.get("k").await, Some(1), "polling must keep it alive");
            if stamp(cache.clone()).await > before {
                renewed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(renewed, "a lookup past the tolerance must renew the stamp");
    }

    /// The expiry-removal path drops the guard before taking the write lock, so
    /// it removes only the entry it judged, identified by `(seq, inserted_at)`.
    /// That is sound only while every write path moves one of the two, so pin
    /// which one each moves.
    #[tokio::test]
    async fn a_rewritten_entry_gets_a_new_identity() {
        let cache: PortableCache<String, u32> = PortableCache::builder()
            .max_capacity(100)
            .time_to_live(Duration::from_secs(3600))
            .build();

        let identity = |cache: PortableCache<String, u32>| async move {
            let stamps = cache.debug_stamps("k").await.expect("entry");
            (cache.debug_seq("k").await.expect("entry"), stamps.0)
        };

        cache.insert("k".into(), 1).await;
        let first = identity(cache.clone()).await;

        // Rewrite in place until the clock has visibly advanced, so this does
        // not depend on the monotonic provider's granularity.
        let mut rewritten = first;
        for i in 0..400 {
            cache.insert("k".into(), i).await;
            rewritten = identity(cache.clone()).await;
            if rewritten.1 != first.1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(rewritten.0, first.0, "an in-place rewrite keeps the slot");
        assert_ne!(
            rewritten.1, first.1,
            "an in-place rewrite must move inserted_at, or an expiring lookup \
             could remove the value it wrote"
        );

        // A removal plus a fresh insert takes a new slot instead.
        cache.invalidate("k").await;
        cache.insert("k".into(), 3).await;
        assert_ne!(
            identity(cache.clone()).await.0,
            rewritten.0,
            "a reinsert must take a new seq"
        );
    }

    /// A burst of lookups crossing the tolerance together all decide to renew
    /// under their read guards. Each re-decides under the write lock, so the
    /// ones queued behind the first find the entry already fresh and leave its
    /// stamp alone instead of each pushing it further forward.
    ///
    /// The pileup itself cannot be forced: the lock is writer-preferring, so
    /// the window between the read-side decision and the first store closes as
    /// soon as one writer registers. The count assertion is exact for correct
    /// code and catches a regression only when the race does occur; what makes
    /// the property hold is the write-lock re-check plus the exact tolerance
    /// boundary pinned in `tti_renewal_tolerance_is_exact_under_a_controlled_clock`.
    #[tokio::test]
    async fn a_concurrent_burst_past_the_tolerance_renews_once() {
        // 4s TTI => 250ms tolerance.
        let cache: PortableCache<String, u32> = PortableCache::builder()
            .max_capacity(100)
            .time_to_idle(Duration::from_secs(4))
            .build();
        cache.insert("k".into(), 1).await;

        let stamp = |cache: PortableCache<String, u32>| async move {
            cache.debug_stamps("k").await.expect("entry").1
        };
        let before = stamp(cache.clone()).await;
        assert_eq!(cache.tti_renewals(), 0);

        // Idle past the tolerance without touching the cache, so the whole
        // burst observes the same stale stamp.
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let barrier = Arc::new(tokio::sync::Barrier::new(32));
        let mut handles = Vec::new();
        for _ in 0..32 {
            let cache = cache.clone();
            let barrier = barrier.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                cache.get("k").await
            }));
        }
        for h in handles {
            assert_eq!(h.await.unwrap(), Some(1), "every lookup is still served");
        }

        assert!(stamp(cache.clone()).await > before, "the stamp was renewed");
        // The whole burst lands far inside the 250ms tolerance, so whichever
        // writer stores first leaves the rest nothing to do. Comparing raw
        // stamps instead would let every queued writer store in turn.
        assert_eq!(
            cache.tti_renewals(),
            1,
            "a burst must renew once, not once per queued writer"
        );

        // And the next lookup is back on the read path entirely.
        assert_eq!(cache.get("k").await, Some(1));
        assert_eq!(
            cache.tti_renewals(),
            1,
            "a lookup inside the tolerance must not renew again"
        );
    }

    /// Failure case: an entry that idled past its TTI must be removed and never
    /// served, including when the burst of lookups that would have renewed it
    /// arrives concurrently right at the boundary.
    #[tokio::test]
    async fn an_expired_entry_is_never_served_to_a_concurrent_burst() {
        let tti = Duration::from_millis(120);
        let cache: PortableCache<String, u32> = PortableCache::builder()
            .max_capacity(100)
            .time_to_idle(tti)
            .build();
        cache.insert("k".into(), 1).await;

        // Idle it out without touching the cache, so nothing renews the stamp.
        let deadline = Instant::now() + tti + Duration::from_millis(20);
        while Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let barrier = Arc::new(tokio::sync::Barrier::new(32));
        let mut handles = Vec::new();
        for _ in 0..32 {
            let cache = cache.clone();
            let barrier = barrier.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                cache.get("k").await
            }));
        }
        for h in handles {
            assert_eq!(
                h.await.unwrap(),
                None,
                "an entry past its TTI must never be served"
            );
        }
        assert!(
            cache.get("k").await.is_none(),
            "the expired entry must stay removed, not be resurrected by a renewal"
        );
    }

    /// Failure case: `get` racing `insert` and `invalidate` on one key must
    /// never observe a torn value, and its renewal write must never undo an
    /// invalidation.
    #[tokio::test]
    async fn concurrent_get_insert_and_invalidate_never_tear_or_resurrect() {
        // A short TTI makes the tolerance ~3ms, so nearly every lookup takes
        // the renewal write path: maximum pressure on the race.
        let cache: PortableCache<String, (u64, u64)> = PortableCache::builder()
            .max_capacity(100)
            .time_to_idle(Duration::from_millis(50))
            .build();
        cache.insert("k".into(), (0, 0)).await;

        // Both halves of the value carry the same generation, so a torn read
        // would show a mismatched pair.
        let stop = Arc::new(AtomicBool::new(false));
        let mut readers = Vec::new();
        for _ in 0..8 {
            let cache = cache.clone();
            let stop = stop.clone();
            readers.push(tokio::spawn(async move {
                while !stop.load(Ordering::Relaxed) {
                    if let Some((a, b)) = cache.get("k").await {
                        assert_eq!(a, b, "get returned a torn value");
                    }
                    tokio::task::yield_now().await;
                }
            }));
        }

        let writer = tokio::spawn({
            let cache = cache.clone();
            async move {
                for i in 1..=2_000u64 {
                    cache.insert("k".into(), (i, i)).await;
                    tokio::task::yield_now().await;
                }
            }
        });
        let invalidator = tokio::spawn({
            let cache = cache.clone();
            async move {
                for _ in 0..2_000 {
                    cache.invalidate("k").await;
                    tokio::task::yield_now().await;
                }
            }
        });
        writer.await.unwrap();
        invalidator.await.unwrap();

        // Nothing inserts any more, so the key must stay gone while the readers
        // keep hammering it; a renewal that re-inserted would bring it back.
        cache.invalidate("k").await;
        for _ in 0..200 {
            assert!(
                cache.get("k").await.is_none(),
                "a get's renewal resurrected an invalidated entry"
            );
            tokio::task::yield_now().await;
        }

        stop.store(true, Ordering::Relaxed);
        for r in readers {
            r.await.unwrap();
        }
    }

    /// Named regression for the coordination caches (`session_locks`,
    /// `chat_lanes`, `group_distribution_locks`): they are marked by their
    /// `evict_guard`, and expiry does not consult it, so a timeout would drop a
    /// lock a task still holds and let the next lookup mint a second one.
    #[test]
    #[should_panic(expected = "must not expire by time")]
    fn a_coordination_cache_cannot_be_given_a_tti() {
        let _: PortableCache<String, Arc<AsyncMutex<()>>> = PortableCache::builder()
            .max_capacity(16)
            .evict_guard(|m| Arc::strong_count(m) <= 1)
            .time_to_idle(Duration::from_secs(60))
            .build();
    }

    #[test]
    #[should_panic(expected = "must not expire by time")]
    fn a_coordination_cache_cannot_be_given_a_ttl() {
        let _: PortableCache<String, Arc<AsyncMutex<()>>> = PortableCache::builder()
            .max_capacity(16)
            .evict_guard(|m| Arc::strong_count(m) <= 1)
            .time_to_live(Duration::from_secs(60))
            .build();
    }

    /// A lookup that finds nothing has no timestamp to compare, so it must not
    /// pay for one. Every negative registry probe goes through here.
    #[tokio::test]
    async fn a_miss_does_not_read_the_clock() {
        use wacore::time::clock_reads;

        for cache in [
            PortableCache::<String, u32>::builder()
                .max_capacity(100)
                .time_to_live(Duration::from_secs(60))
                .build(),
            PortableCache::<String, u32>::builder()
                .max_capacity(100)
                .time_to_idle(Duration::from_secs(60))
                .build(),
        ] {
            cache.insert("present".into(), 1).await;

            let base = clock_reads::snapshot();
            assert!(cache.get("absent").await.is_none());
            assert!(cache.remove("absent").await.is_none());
            assert_eq!(
                clock_reads::since(base).monotonic,
                0,
                "a miss must not read the monotonic clock"
            );

            let hit = clock_reads::snapshot();
            assert_eq!(cache.get("present").await, Some(1));
            assert_eq!(
                clock_reads::since(hit).monotonic,
                1,
                "a hit reads once, to decide expiry"
            );
        }
    }

    /// A key wrapper that counts its clones. The cache used to clone every
    /// key into its FIFO index, a second heap allocation per entry for the
    /// life of the entry; the FIFO side now addresses slots by `(hash, seq)`.
    #[derive(Debug)]
    struct CountingKey(String, Arc<AtomicUsize>);

    impl PartialEq for CountingKey {
        fn eq(&self, other: &Self) -> bool {
            self.0 == other.0
        }
    }
    impl Eq for CountingKey {}
    impl Hash for CountingKey {
        fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
            self.0.hash(state);
        }
    }

    impl Clone for CountingKey {
        fn clone(&self) -> Self {
            self.1.fetch_add(1, Ordering::Relaxed);
            Self(self.0.clone(), Arc::clone(&self.1))
        }
    }

    #[tokio::test]
    async fn an_insert_stores_the_key_once_and_never_clones_it() {
        let clones = Arc::new(AtomicUsize::new(0));
        let cache: PortableCache<CountingKey, u32> =
            PortableCache::builder().max_capacity(8).build();
        for i in 0..16u32 {
            cache
                .insert(CountingKey(format!("k{i}"), Arc::clone(&clones)), i)
                .await;
        }
        assert_eq!(
            cache.entry_count(),
            8,
            "FIFO eviction still bounds the cache"
        );
        assert_eq!(
            clones.load(Ordering::Relaxed),
            0,
            "insert, eviction and the FIFO index must not clone the key"
        );
        cache
            .remove(&CountingKey("k12".into(), Arc::clone(&clones)))
            .await;
        cache
            .invalidate(&CountingKey("k13".into(), Arc::clone(&clones)))
            .await;
        assert_eq!(clones.load(Ordering::Relaxed), 0);
        assert_eq!(cache.entry_count(), 6);
    }

    #[tokio::test]
    async fn an_unbounded_cache_keeps_no_fifo_index() {
        let unbounded: PortableCache<String, u32> = PortableCache::builder().build();
        let effectively_unbounded: PortableCache<String, u32> =
            PortableCache::builder().max_capacity(u64::MAX).build();
        let bounded: PortableCache<String, u32> = PortableCache::builder().max_capacity(8).build();
        for cache in [&unbounded, &effectively_unbounded, &bounded] {
            for i in 0..4u32 {
                cache.insert(format!("k{i}"), i).await;
            }
            assert_eq!(cache.get("k2").await, Some(2));
        }
        assert!(unbounded.is_plain());
        assert!(effectively_unbounded.is_plain());
        assert!(!bounded.is_plain());
        assert_eq!(unbounded.debug_order_len().await, 0);
        assert_eq!(effectively_unbounded.debug_order_len().await, 0);
        assert_eq!(bounded.debug_order_len().await, 4);
        // Removal on the unbounded caches still works without the index.
        assert_eq!(unbounded.remove("k1").await, Some(1));
        assert_eq!(unbounded.entry_count(), 3);
    }

    #[tokio::test]
    async fn an_unbounded_cache_stores_plain_slots_without_metadata() {
        let plain: PortableCache<String, u32> = PortableCache::builder().build();
        let managed: PortableCache<String, u32> = PortableCache::builder().max_capacity(8).build();
        assert!(plain.is_plain());
        assert!(!managed.is_plain());
        for i in 0..8u32 {
            plain.insert(format!("k{i}"), i).await;
            managed.insert(format!("k{i}"), i).await;
        }
        for i in 0..8u32 {
            assert_eq!(plain.get(&format!("k{i}")).await, Some(i));
        }
        plain.insert("k0".to_string(), 100).await;
        assert_eq!(plain.get("k0").await, Some(100));
        assert_eq!(plain.entry_count(), 8);
        assert_eq!(
            plain.remove("k0").await,
            Some(100),
            "plain removal returns the value with no expiry to consult"
        );
        plain.invalidate("k1").await;
        assert!(plain.get("k1").await.is_none());
        plain.clear().await;
        assert_eq!(plain.entry_count(), 0);
        // Budget: key and value with no stored hash or metadata tail. Smaller still
        // satisfies that; larger means metadata crept in. Rebaseline per
        // [layout asserts](../agent_docs/testing.md).
        assert!(
            size_of::<(String, u32)>() <= 32,
            "plain slot grew to {} B (budget 32)",
            size_of::<(String, u32)>()
        );
        assert!(
            size_of::<Slot<String, u32>>() > size_of::<(String, u32)>(),
            "managed slot must cost more than the plain slot"
        );
    }

    #[tokio::test]
    async fn an_unbounded_cache_supports_upsert_and_singleflight() {
        let cache: PortableCache<String, u32> = PortableCache::builder().build();
        let first = cache
            .upsert_with_by_ref("counter", |current| {
                let next = current.copied().unwrap_or_default() + 1;
                (Some(next), next)
            })
            .await;
        assert_eq!(first, 1);
        let second = cache
            .upsert_with_by_ref("counter", |current| {
                let next = current.copied().unwrap_or_default() + 1;
                (Some(next), next)
            })
            .await;
        assert_eq!(second, 2);
        assert_eq!(cache.get("counter").await, Some(2));
        let single = cache.get_with("fresh".to_string(), async { 7 }).await;
        assert_eq!(single, 7);
        assert_eq!(cache.get("fresh").await, Some(7));
        cache.run_pending_tasks().await;
        assert_eq!(cache.entry_count(), 2);
        let stats = cache.capacity_stats().await;
        assert_eq!(stats.evictions, 0);
        assert_eq!(stats.eviction_blocks, 0);
    }

    #[tokio::test]
    async fn test_ttl_expiry() {
        let cache: PortableCache<String, String> = PortableCache::builder()
            .max_capacity(100)
            .time_to_live(Duration::from_millis(50))
            .build();

        cache.insert("key1".to_string(), "value1".to_string()).await;
        assert_eq!(cache.get("key1").await, Some("value1".to_string()));

        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(cache.get("key1").await.is_none());
    }

    #[tokio::test]
    async fn test_invalidate() {
        let cache = build_cache::<String, String>();

        cache.insert("key1".to_string(), "value1".to_string()).await;
        cache.invalidate("key1").await;
        assert!(cache.get("key1").await.is_none());
    }

    #[tokio::test]
    async fn test_invalidate_all() {
        let cache = build_cache::<String, u32>();

        cache.insert("a".into(), 1).await;
        cache.insert("b".into(), 2).await;
        cache.invalidate_all();
        assert_eq!(cache.entry_count(), 0);
        assert!(cache.get("a").await.is_none());
    }

    #[tokio::test]
    async fn test_remove() {
        let cache = build_cache::<String, String>();

        cache.insert("key1".to_string(), "v1".to_string()).await;
        let removed = cache.remove("key1").await;
        assert_eq!(removed, Some("v1".to_string()));
        assert!(cache.get("key1").await.is_none());
    }

    #[tokio::test]
    async fn test_iter_snapshot_includes_expired() {
        // Snapshot semantics: iter returns all map entries, including ones
        // past TTL that haven't been evicted yet. Pin this so the call site
        // (invalidate_entries_for_device) keeps idempotent invalidation.
        let cache: PortableCache<String, u32> = PortableCache::builder()
            .max_capacity(100)
            .time_to_live(Duration::from_millis(10))
            .build();
        cache.insert("a".to_string(), 1).await;
        cache.insert("b".to_string(), 2).await;
        tokio::time::sleep(Duration::from_millis(20)).await;

        let mut keys: Vec<String> = cache.iter().map(|(k, _)| k.as_ref().clone()).collect();
        keys.sort();
        assert_eq!(keys, vec!["a".to_string(), "b".to_string()]);
    }

    #[tokio::test]
    async fn test_get_with_basic() {
        let cache = build_cache::<String, u32>();

        let v = cache.get_with("key1".to_string(), async { 42 }).await;
        assert_eq!(v, 42);

        let v = cache.get_with("key1".to_string(), async { 99 }).await;
        assert_eq!(v, 42);
    }

    #[tokio::test]
    async fn test_get_with_by_ref_basic() {
        let cache = build_cache::<String, u32>();
        let key = "key1".to_string();

        let v = cache.get_with_by_ref(&key, async { 42 }).await;
        assert_eq!(v, 42);

        let v = cache.get_with_by_ref(&key, async { 99 }).await;
        assert_eq!(v, 42);
    }

    #[tokio::test]
    async fn test_get_with_single_flight() {
        let cache: PortableCache<String, Arc<AtomicUsize>> =
            PortableCache::builder().max_capacity(100).build();

        let init_count = Arc::new(AtomicUsize::new(0));
        let num_tasks = 20;
        let barrier = Arc::new(tokio::sync::Barrier::new(num_tasks));

        let mut handles = Vec::new();
        for _ in 0..num_tasks {
            let cache = cache.clone();
            let init_count = init_count.clone();
            let barrier = barrier.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                cache
                    .get_with("shared_key".to_string(), async {
                        init_count.fetch_add(1, Ordering::SeqCst);
                        tokio::task::yield_now().await;
                        Arc::new(AtomicUsize::new(0))
                    })
                    .await
            }));
        }

        let mut results = Vec::new();
        for h in handles {
            results.push(h.await.unwrap());
        }

        assert_eq!(init_count.load(Ordering::SeqCst), 1);
        let first = &results[0];
        for r in &results[1..] {
            assert!(Arc::ptr_eq(first, r));
        }
    }

    #[tokio::test]
    async fn test_get_with_by_ref_single_flight() {
        let cache: PortableCache<String, Arc<AtomicUsize>> =
            PortableCache::builder().max_capacity(100).build();

        let init_count = Arc::new(AtomicUsize::new(0));
        let num_tasks = 20;
        let barrier = Arc::new(tokio::sync::Barrier::new(num_tasks));

        let mut handles = Vec::new();
        for _ in 0..num_tasks {
            let cache = cache.clone();
            let init_count = init_count.clone();
            let barrier = barrier.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                let key = "shared_key".to_string();
                cache
                    .get_with_by_ref(&key, async {
                        init_count.fetch_add(1, Ordering::SeqCst);
                        tokio::task::yield_now().await;
                        Arc::new(AtomicUsize::new(0))
                    })
                    .await
            }));
        }

        let mut results = Vec::new();
        for h in handles {
            results.push(h.await.unwrap());
        }

        assert_eq!(init_count.load(Ordering::SeqCst), 1);
        let first = &results[0];
        for r in &results[1..] {
            assert!(Arc::ptr_eq(first, r));
        }
    }

    const COMPLETION_GUARD: Duration = Duration::from_secs(5);

    async fn assert_init_registry_empty(cache: &PortableCache<String, u32>) {
        assert!(
            cache.init_locks().map.lock().await.is_empty(),
            "init-lock registry leaked an entry"
        );
    }

    #[tokio::test]
    async fn test_get_with_different_keys_parallel() {
        let cache = build_cache::<String, u32>();
        // Ten keys with distinct init-lock hashes, sampled from a finite
        // range so the premise cannot flake on a random collision.
        let mut keys = Vec::new();
        let mut hashes = std::collections::HashSet::new();
        for candidate in 0..64u32 {
            if keys.len() == 10 {
                break;
            }
            let key = format!("key_{candidate}");
            if hashes.insert(cache.init_locks().hash_of(&key)) {
                keys.push(key);
            }
        }
        assert_eq!(keys.len(), 10);

        let entered = AtomicBool::new(false);
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let entered = &entered;
        let mut leader = Box::pin(cache.get_with(keys[0].clone(), async move {
            entered.store(true, Ordering::SeqCst);
            let _ = release_rx.await;
            0u32
        }));
        assert!(futures::poll!(&mut leader).is_pending());
        assert!(entered.load(Ordering::SeqCst));

        for (idx, key) in keys.iter().enumerate().skip(1) {
            let value = tokio::time::timeout(
                COMPLETION_GUARD,
                cache.get_with(key.clone(), async move { idx as u32 }),
            )
            .await
            .expect("unrelated key blocked behind the parked leader");
            assert_eq!(value, idx as u32);
        }
        assert!(futures::poll!(&mut leader).is_pending());

        release_tx.send(()).unwrap();
        assert_eq!(
            tokio::time::timeout(COMPLETION_GUARD, leader.as_mut())
                .await
                .expect("leader never finished after release"),
            0
        );
        for (idx, key) in keys.iter().enumerate() {
            assert_eq!(cache.get(key).await, Some(idx as u32));
        }
        assert_init_registry_empty(&cache).await;
    }

    #[tokio::test]
    async fn get_with_cancellation_in_both_directions() {
        for cancel_waiter in [true, false] {
            let cache = build_cache::<String, u32>();
            let entered = AtomicBool::new(false);
            let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
            let entered = &entered;
            let mut leader = Box::pin(cache.get_with("shared".to_string(), async move {
                entered.store(true, Ordering::SeqCst);
                let _ = release_rx.await;
                42u32
            }));
            assert!(futures::poll!(&mut leader).is_pending());
            assert!(entered.load(Ordering::SeqCst));

            let waiter_runs = AtomicUsize::new(0);
            let waiter_runs = &waiter_runs;
            let mut waiter = Box::pin(cache.get_with("shared".to_string(), async move {
                waiter_runs.fetch_add(1, Ordering::SeqCst);
                7u32
            }));
            // One poll reaches the per-key lock. The registry lock is
            // uncontended and the leader holds the per-key lock.
            assert!(futures::poll!(&mut waiter).is_pending());

            if cancel_waiter {
                drop(waiter);
                assert!(futures::poll!(&mut leader).is_pending());
                release_tx.send(()).unwrap();
                assert_eq!(
                    tokio::time::timeout(COMPLETION_GUARD, leader.as_mut())
                        .await
                        .expect("leader never finished after release"),
                    42
                );
                assert_eq!(waiter_runs.load(Ordering::SeqCst), 0);
                assert_eq!(cache.get("shared").await, Some(42));
            } else {
                drop(leader);
                drop(release_tx);
                assert_eq!(
                    tokio::time::timeout(COMPLETION_GUARD, waiter.as_mut())
                        .await
                        .expect("waiter stranded by the cancelled leader"),
                    7
                );
                assert_eq!(waiter_runs.load(Ordering::SeqCst), 1);
                assert_eq!(cache.get("shared").await, Some(7));
            }
            assert_init_registry_empty(&cache).await;
        }
    }

    #[tokio::test]
    async fn test_session_lock_pattern() {
        let cache: PortableCache<String, Arc<async_lock::Mutex<()>>> =
            PortableCache::builder().max_capacity(100).build();

        let counter = Arc::new(AtomicUsize::new(0));
        let num_tasks = 50;
        let barrier = Arc::new(tokio::sync::Barrier::new(num_tasks));

        let mut handles = Vec::new();
        for _ in 0..num_tasks {
            let cache = cache.clone();
            let counter = counter.clone();
            let barrier = barrier.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                let mutex = cache
                    .get_with("sender_123".to_string(), async {
                        Arc::new(async_lock::Mutex::new(()))
                    })
                    .await;
                let _guard = mutex.lock().await;
                let val = counter.load(Ordering::SeqCst);
                tokio::task::yield_now().await;
                counter.store(val + 1, Ordering::SeqCst);
            }));
        }

        for h in handles {
            h.await.unwrap();
        }

        assert_eq!(counter.load(Ordering::SeqCst), num_tasks);
    }

    async fn managed_footprint<S: BuildHasher>(
        cache: &PortableCache<u32, u32, S>,
    ) -> (usize, usize) {
        let guard = cache.inner.read().await;
        let Storage::Managed(inner) = &*guard else {
            panic!("expected managed storage");
        };
        (inner.table.capacity(), inner.structural_bytes())
    }

    #[tokio::test]
    async fn async_maintenance_retains_empty_buckets_and_refills() {
        const BURST: u32 = 4_000;
        let cache = PortableCache::builder()
            .time_to_live(Duration::ZERO)
            .build();
        for _ in 0..3 {
            for key in 0..BURST {
                cache.insert(key, key).await;
            }
            let grown = managed_footprint(&cache).await;
            assert!(grown.0 >= BURST as usize);
            let table_bytes =
                |capacity| wacore::stats::hash_table_bytes(capacity, size_of::<Slot<u32, u32>>());
            cache.run_pending_tasks().await;
            assert_eq!(cache.entry_count(), 0);
            let retained = managed_footprint(&cache).await;
            // Tombstones can change usable capacity, but not allocated buckets.
            assert_eq!(table_bytes(retained.0), table_bytes(grown.0));
            assert!(retained.1 > 0);
            for _ in 0..10 {
                cache.run_pending_tasks().await;
                assert_eq!(managed_footprint(&cache).await, retained);
            }
        }
    }

    #[tokio::test]
    async fn async_maintenance_keeps_nonempty_ttl_and_tti_tables() {
        for idle in [false, true] {
            let builder = PortableCache::builder();
            // A positive renewal window keeps `get` from renewing the
            // future-stamped survivor while we inspect it below.
            let expiry = Duration::from_nanos(u64::from(TTI_RENEWAL_DIVISOR));
            let cache = if idle {
                builder.time_to_idle(expiry).build()
            } else {
                builder.time_to_live(expiry).build()
            };
            for key in 0..4_000 {
                cache.insert(key, key).await;
            }
            // Deterministic expiry without sleeps or a process-wide test clock:
            // age the burst to the origin, keep one entry beyond this test's run.
            {
                let mut guard = cache.inner.write().await;
                let Storage::Managed(inner) = &mut *guard else {
                    unreachable!();
                };
                let future = Instant::now() + Duration::from_secs(3600);
                for slot in inner.table.iter_mut() {
                    let stamp = if slot.key == 0 { future } else { Instant::ZERO };
                    slot.inserted_at = stamp;
                    slot.last_accessed_at = stamp;
                }
            }
            let table_bytes =
                |capacity| wacore::stats::hash_table_bytes(capacity, size_of::<Slot<u32, u32>>());
            let before = table_bytes(managed_footprint(&cache).await.0);
            cache.run_pending_tasks().await;
            assert_eq!(cache.entry_count(), 1);
            assert_eq!(cache.get(&0).await, Some(0));
            let retained = managed_footprint(&cache).await;
            // Removal can reduce usable capacity via tombstones; compare bucket
            // bytes, independent of the order map's now-smaller estimate.
            assert_eq!(table_bytes(retained.0), before);
            for _ in 0..10 {
                cache.run_pending_tasks().await;
                assert_eq!(managed_footprint(&cache).await, retained);
            }
            cache.invalidate(&0).await;
            cache.run_pending_tasks().await;
            assert_eq!(cache.entry_count(), 0);
            assert_eq!(table_bytes(managed_footprint(&cache).await.0), before);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_maintenance_serializes_with_refill() {
        let cache = PortableCache::builder()
            .time_to_live(Duration::from_secs(3600))
            .build();
        for round in 0..16 {
            for key in 0..256 {
                cache.insert(key, key).await;
            }
            cache.clear().await;
            assert!(managed_footprint(&cache).await.0 > 0);
            let barrier = Arc::new(tokio::sync::Barrier::new(2));
            let writer_cache = cache.clone();
            let writer_barrier = barrier.clone();
            let writer = tokio::spawn(async move {
                writer_barrier.wait().await;
                for key in 0..256 {
                    writer_cache.insert(key, round).await;
                    tokio::task::yield_now().await;
                }
            });
            barrier.wait().await;
            for _ in 0..256 {
                cache.run_pending_tasks().await;
                tokio::task::yield_now().await;
            }
            writer.await.unwrap();
            assert_eq!(cache.entry_count(), 256);
            for key in 0..256 {
                assert_eq!(cache.get(&key).await, Some(round));
            }
        }
    }

    /// Run alone with `--ignored --nocapture --test-threads=1`: the allocation
    /// counters are process-wide. Timing is walltime, not a CI performance gate.
    #[tokio::test]
    #[ignore = "manual retained-heap and maintenance/refill walltime measurement"]
    async fn measure_async_empty_maintenance() {
        use crate::test_alloc::{ALLOCS, LIVE_BYTES};
        use std::collections::hash_map::DefaultHasher;
        use std::hash::BuildHasherDefault;

        const BURST: u32 = 4_000;
        // Keep the monotonic provider's one-time allocation outside the cache
        // windows so even the first sample measures only the burst.
        let _ = Instant::now();
        for sample in 0..21 {
            let cache = PortableCache::builder()
                .time_to_live(Duration::ZERO)
                .hash_builder(BuildHasherDefault::<DefaultHasher>::default())
                .build();
            let base = LIVE_BYTES.load(Ordering::Relaxed);
            let start = Instant::now();
            for key in 0..BURST {
                cache.insert(key, key).await;
            }
            let fill = start.elapsed();
            let grown = managed_footprint(&cache).await;
            let grown_heap = LIVE_BYTES.load(Ordering::Relaxed) - base;
            let start = Instant::now();
            cache.run_pending_tasks().await;
            let maintenance = start.elapsed();
            let empty = managed_footprint(&cache).await;
            let empty_heap = LIVE_BYTES.load(Ordering::Relaxed) - base;
            let allocs = ALLOCS.load(Ordering::Relaxed);
            for _ in 0..10 {
                cache.run_pending_tasks().await;
            }
            let empty_allocs = ALLOCS.load(Ordering::Relaxed) - allocs;
            let refill_allocs_before = ALLOCS.load(Ordering::Relaxed);
            let start = Instant::now();
            for key in 0..BURST {
                cache.insert(key, key).await;
            }
            let refill = start.elapsed();
            let refill_allocs = ALLOCS.load(Ordering::Relaxed) - refill_allocs_before;
            assert_eq!(cache.entry_count(), u64::from(BURST));
            for key in 0..BURST {
                assert_eq!(cache.get_no_touch(&key).await, Some(key));
            }
            eprintln!(
                "sample={sample} grown_capacity={} grown_structural={} grown_heap={grown_heap} empty_capacity={} empty_structural={} empty_heap={empty_heap} repeated_empty_allocs={empty_allocs} refill_allocs={refill_allocs} fill_ns={} maintenance_ns={} refill_ns={}",
                grown.0,
                grown.1,
                empty.0,
                empty.1,
                fill.as_nanos(),
                maintenance.as_nanos(),
                refill.as_nanos(),
            );
        }
    }

    #[tokio::test]
    async fn test_run_pending_tasks_cleans_expired() {
        let cache: PortableCache<String, u32> = PortableCache::builder()
            .max_capacity(100)
            .time_to_live(Duration::from_millis(50))
            .build();

        cache.insert("a".into(), 1).await;
        cache.insert("b".into(), 2).await;
        assert_eq!(cache.entry_count(), 2);

        tokio::time::sleep(Duration::from_millis(60)).await;
        cache.run_pending_tasks().await;
        assert_eq!(cache.entry_count(), 0);
    }

    #[tokio::test]
    async fn test_get_with_reclaims_init_lock_eagerly() {
        // A completed single-flight `get_with` must not leave its per-key init
        // lock behind — otherwise high-cardinality caches (session locks, chat
        // lanes, dedup) that never call run_pending_tasks leak one lock per key.
        let cache: PortableCache<String, u32> = PortableCache::builder().max_capacity(100).build();

        let _ = cache.get_with("key1".to_string(), async { 1 }).await;
        let _ = cache.get_with_by_ref("key2", async { 2 }).await;

        let locks = cache.init_locks().map.lock().await;
        assert!(
            locks.is_empty(),
            "init locks must be reclaimed after get_with"
        );
    }

    #[tokio::test]
    async fn cancelled_get_with_reclaims_init_lock() {
        // A get_with whose caller is aborted mid-init must not leave its
        // per-key init lock behind: hot caches never call run_pending_tasks.
        let cache = build_cache::<String, u32>();
        let task = tokio::spawn({
            let cache = cache.clone();
            async move {
                cache
                    .get_with("stuck".to_string(), std::future::pending::<u32>())
                    .await
            }
        });

        // Poll (bounded) until the in-flight init registers its lock.
        let mut registered = false;
        for _ in 0..400 {
            if !cache.init_locks().map.lock().await.is_empty() {
                registered = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(registered, "in-flight get_with never registered its lock");

        task.abort();
        let _ = task.await;

        // Poll (bounded): the cleanup guard reclaims on cancellation, without
        // any run_pending_tasks call.
        let mut reclaimed = false;
        for _ in 0..400 {
            if cache.init_locks().map.lock().await.is_empty() {
                reclaimed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(reclaimed, "cancelled get_with leaked its init lock");
    }

    #[tokio::test]
    async fn init_locks_collision_shares_one_lock() {
        // Two keys that hash to the same slot must share the lock (they
        // serialize) and both resolve correctly through the double-checked get.
        let registry = InitLocks::new();
        let first = registry.acquire(42).await;
        let second = registry.acquire(42).await;
        assert!(
            Arc::ptr_eq(&first, &second),
            "same hash must yield the same init lock"
        );

        // While another caller still holds a clone, reclaim must keep the entry.
        registry.reclaim(42, &first).await;
        assert!(
            registry.map.lock().await.contains_key(&42),
            "reclaim must not drop a lock another caller still holds"
        );

        // Once the other caller is done, the entry is removed.
        drop(second);
        registry.reclaim(42, &first).await;
        assert!(
            registry.map.lock().await.is_empty(),
            "last reclaim must drop the registry entry"
        );
    }

    /// Key whose hash is a constant, so any two instances collide in the
    /// hash-keyed init-lock registry while remaining distinct map keys.
    #[derive(Clone, PartialEq, Eq, Debug)]
    struct CollidingKey(&'static str);

    impl Hash for CollidingKey {
        fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
            state.write_u64(0);
        }
    }

    #[tokio::test]
    async fn expiry_removes_only_the_matching_key_on_a_hash_collision() {
        let cache = PortableCache::builder()
            .time_to_live(Duration::ZERO)
            .build();
        let (a, b) = (CollidingKey("a"), CollidingKey("b"));
        cache.insert(a.clone(), 1).await;
        cache.insert(b.clone(), 2).await;

        // Both entries have expired. Check which slots remain without expiring a on read.
        let original = cache.debug_seq(&a).await.expect("first slot is resident");
        assert_eq!(cache.get(&b).await, None);
        assert_eq!(cache.debug_seq(&a).await, Some(original));
        assert_eq!(cache.debug_seq(&b).await, None);
        assert_eq!(cache.debug_order_len().await, 1);
    }

    #[tokio::test]
    async fn upsert_uses_equality_for_colliding_keys() {
        for cache in [
            PortableCache::builder().build(),
            PortableCache::builder().max_capacity(16).build(),
        ] {
            let (a, b) = (CollidingKey("a"), CollidingKey("b"));
            cache.insert(a.clone(), 7u32).await;
            cache
                .upsert_with_by_ref(&b, |current| {
                    assert_eq!(current, None);
                    (Some(9), ())
                })
                .await;
            cache
                .upsert_with_by_ref(&a, |current| {
                    assert_eq!(current, Some(&7));
                    (Some(11), ())
                })
                .await;
            assert_eq!(cache.get(&a).await, Some(11));
            assert_eq!(cache.get(&b).await, Some(9));
            assert_eq!(cache.entry_count(), 2);
        }
    }

    #[tokio::test]
    async fn colliding_keys_keep_distinct_values() {
        let cache: PortableCache<CollidingKey, u32> =
            PortableCache::builder().max_capacity(16).build();
        let (a, b) = (CollidingKey("a"), CollidingKey("b"));
        assert_eq!(
            cache.init_locks().hash_of(&a),
            cache.init_locks().hash_of(&b),
            "test premise: both keys must share one init-lock slot"
        );

        // Rendezvous BEFORE get_with: colliding keys share one init lock, so
        // their initializers serialize and must never wait on each other.
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let mut tasks = Vec::new();
        for (key, value) in [(a.clone(), 1u32), (b.clone(), 2u32)] {
            let cache = cache.clone();
            let barrier = barrier.clone();
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                cache
                    .get_with(key, async {
                        tokio::task::yield_now().await;
                        value
                    })
                    .await
            }));
        }
        let mut results = Vec::new();
        for task in tasks {
            results.push(task.await.unwrap());
        }
        assert_eq!(results, vec![1, 2], "each key must get its own init value");
        assert_eq!(cache.get(&a).await, Some(1));
        assert_eq!(cache.get(&b).await, Some(2));
    }

    #[tokio::test]
    async fn get_with_distinct_keys_share_registry_correctly() {
        // Same value type, distinct keys: each key keeps its own value even
        // though the init-lock registry is keyed by hash rather than by key.
        let cache = build_cache::<String, u32>();
        let a = cache.get_with("a".to_string(), async { 1 }).await;
        let b = cache.get_with("b".to_string(), async { 2 }).await;
        assert_eq!((a, b), (1, 2));
        assert_eq!(cache.get("a").await, Some(1));
        assert_eq!(cache.get("b").await, Some(2));
    }

    /// The flattened slot packs the 4-byte contact-hash key into the entry
    /// tail padding, so `Slot<u32, Arc<str>>` is one word smaller than the
    /// nested `Slot { key, hash, entry }` it replaces. Wide keys already
    /// align, so the dispatched slot keeps its size. Budgets, not contracts:
    /// a smaller slot is never a failure. Rebaseline per
    /// [layout asserts](../agent_docs/testing.md).
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn flattened_slot_reuses_entry_tail_padding() {
        assert!(
            size_of::<Slot<u32, Arc<str>>>() <= 56,
            "flat slot grew to {} B (budget 56)",
            size_of::<Slot<u32, Arc<str>>>()
        );
        assert!(
            size_of::<Slot<wacore::types::message::SenderMessageId, ()>>() <= 128,
            "wide slot grew to {} B (budget 128)",
            size_of::<Slot<wacore::types::message::SenderMessageId, ()>>()
        );
    }

    /// The dispatch gate inserts one slot per message the client delivers and
    /// keeps it for the whole TTL, so this slot is what the `client_receive`
    /// memory rows read: a burst reports the peak of the growth allocation
    /// that doubles this table, which scales with the slot. The bound is the
    /// slot of the `SenderMessageId -> ()` marker this gate replaced: keying
    /// by a digest instead of the spelled-out identity took it from 208 bytes
    /// to under that, and it must not drift back. Relational: the comparison
    /// type carries the budget, so widths and repacks do not matter.
    /// Rebaseline per [layout asserts](../agent_docs/testing.md).
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn dispatch_gate_slot_stays_below_the_spelled_out_identity() {
        let slot = size_of::<Slot<crate::message::DispatchKey, crate::message::DispatchClaim>>();
        assert!(
            slot <= size_of::<Slot<wacore::types::message::SenderMessageId, ()>>(),
            "a dispatch-gate slot grew to {slot} bytes; the gate keeps one per delivered message"
        );
    }
}

#[cfg(all(test, feature = "instance-clock", target_pointer_width = "64"))]
#[test]
fn instance_clock_policy_keeps_default_config_footprint() {
    assert_eq!(
        size_of::<CachePolicy<u8>>(),
        size_of::<Option<u64>>() + size_of::<Option<fn(&u8) -> bool>>()
    );
}

#[cfg(all(test, feature = "instance-clock"))]
mod instance_clock_tests {
    use super::*;
    use wacore::time::{Clock, VirtualClock};

    #[test]
    fn sync_ttl_sweep_keeps_live_order_records() {
        let clock = Arc::new(VirtualClock::new(0, Instant::ZERO).unwrap());
        let mut cache = SyncTtlCache::new(256, Some(Duration::from_secs(5)));
        cache.clock = Some(clock.clone());
        for key in 0..224 {
            cache.insert(key, key);
        }
        clock.advance(Duration::from_secs(4)).unwrap();
        for key in 224..256 {
            cache.insert(key, key);
        }

        clock.advance(Duration::from_secs(1)).unwrap();
        cache.run_pending_tasks();
        let inner = cache.inner.lock().unwrap();
        assert_eq!(inner.table.len(), 32);
        assert_eq!(inner.order.len(), 32);
        for key in 224..256 {
            let slot = inner.get(&key).unwrap();
            assert_eq!(inner.order.get(&slot.seq), Some(&slot.hash));
        }
    }

    #[tokio::test]
    async fn independent_cache_clocks_expire_only_their_own_entries() {
        let a = Arc::new(VirtualClock::new(0, Instant::ZERO).unwrap());
        let b = Arc::new(VirtualClock::new(0, Instant::ZERO).unwrap());
        let ca = PortableCache::builder()
            .time_to_live(Duration::from_secs(5))
            .build()
            .with_clock(Some(a.clone()));
        let cb = PortableCache::builder()
            .time_to_live(Duration::from_secs(5))
            .build()
            .with_clock(Some(b.clone()));
        ca.insert(1, 10).await;
        cb.insert(1, 20).await;
        a.advance(Duration::from_secs(5)).unwrap();
        assert_eq!(ca.get(&1).await, None);
        assert_eq!(cb.get(&1).await, Some(20));
        assert_eq!(b.monotonic_time(), Instant::ZERO);
    }

    #[tokio::test]
    async fn a_fill_stamps_completion_time_after_virtual_time_advanced() {
        let clock = Arc::new(VirtualClock::new(0, Instant::ZERO).unwrap());
        let cache = Arc::new(
            PortableCache::builder()
                .time_to_live(Duration::from_secs(5))
                .build()
                .with_clock(Some(clock.clone())),
        );
        let (entered, notified) = futures::channel::oneshot::channel();
        let (finish, release) = futures::channel::oneshot::channel();
        let task = tokio::spawn({
            let cache = cache.clone();
            async move {
                cache
                    .get_with(1, async {
                        entered.send(()).unwrap();
                        release.await.unwrap();
                        10
                    })
                    .await
            }
        });
        notified.await.unwrap();
        clock.advance(Duration::from_secs(20)).unwrap();
        finish.send(()).unwrap();
        assert_eq!(task.await.unwrap(), 10);
        assert_eq!(cache.get(&1).await, Some(10));
        clock.advance(Duration::from_secs(5)).unwrap();
        assert_eq!(cache.get(&1).await, None);
    }
}

#[cfg(test)]
mod sync_hash_budget {
    use super::*;

    #[derive(Clone)]
    struct Key {
        value: u64,
        hashes: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl PartialEq for Key {
        fn eq(&self, other: &Self) -> bool {
            self.value == other.value
        }
    }
    impl Eq for Key {}
    impl Hash for Key {
        fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
            self.hashes
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.value.hash(state);
        }
    }

    #[test]
    fn synchronous_lookup_hashes_a_key_once_on_hit_and_miss() {
        let hashes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let key = Key {
            value: 1,
            hashes: Arc::clone(&hashes),
        };
        let cache = SyncTtlCache::new(2, None);
        cache.with(|guard| guard.insert(key.clone(), 7));
        hashes.store(0, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(cache.get(&key), Some(7));
        assert_eq!(hashes.load(std::sync::atomic::Ordering::Relaxed), 1);
        hashes.store(0, std::sync::atomic::Ordering::Relaxed);
        let missing = Key {
            value: 2,
            hashes: Arc::clone(&hashes),
        };
        assert_eq!(cache.get(&missing), None);
        assert_eq!(hashes.load(std::sync::atomic::Ordering::Relaxed), 1);
    }
}

#[cfg(test)]
mod managed_hash_budget {
    use super::*;
    use std::time::Duration;

    #[derive(Clone)]
    struct Key {
        value: u64,
        hashes: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl PartialEq for Key {
        fn eq(&self, other: &Self) -> bool {
            self.value == other.value
        }
    }
    impl Eq for Key {}
    impl Hash for Key {
        fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
            self.hashes
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.value.hash(state);
        }
    }

    fn counting_key(value: u64, hashes: &Arc<std::sync::atomic::AtomicUsize>) -> Key {
        Key {
            value,
            hashes: Arc::clone(hashes),
        }
    }

    fn hash_count(hashes: &Arc<std::sync::atomic::AtomicUsize>) -> usize {
        hashes.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn reset_hashes(hashes: &Arc<std::sync::atomic::AtomicUsize>) {
        hashes.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    #[tokio::test]
    async fn managed_insert_hashes_a_missed_key_once() {
        let hashes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cache: PortableCache<Key, u32> = PortableCache::builder().max_capacity(4).build();
        cache.insert(counting_key(1, &hashes), 7).await;
        assert_eq!(hash_count(&hashes), 1, "insert miss reuses the probe hash");
        reset_hashes(&hashes);
        cache.insert(counting_key(1, &hashes), 8).await;
        assert_eq!(hash_count(&hashes), 1, "insert hit hashes once");
        reset_hashes(&hashes);
        assert_eq!(cache.get(&counting_key(1, &hashes)).await, Some(8));
    }

    #[tokio::test]
    async fn managed_insert_and_return_hashes_a_missed_key_once() {
        let hashes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cache: PortableCache<Key, u32> = PortableCache::builder().max_capacity(4).build();
        assert_eq!(
            cache
                .insert_and_return_with_hash(counting_key(1, &hashes), 7, None)
                .await,
            7
        );
        assert_eq!(
            hash_count(&hashes),
            1,
            "insert_and_return miss reuses the probe hash"
        );
        reset_hashes(&hashes);
        assert_eq!(
            cache
                .insert_and_return_with_hash(counting_key(1, &hashes), 8, None)
                .await,
            8
        );
        assert_eq!(hash_count(&hashes), 1, "insert_and_return hit hashes once");
    }

    #[tokio::test]
    async fn managed_upsert_hashes_once_on_miss_hit_and_expired_hit() {
        let hashes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cache: PortableCache<Key, u32> = PortableCache::builder().max_capacity(4).build();
        let seen = cache
            .upsert_with_by_ref(&counting_key(1, &hashes), |current| {
                (Some(7), current.is_some())
            })
            .await;
        assert!(!seen, "upsert miss observes no current value");
        assert_eq!(hash_count(&hashes), 1, "upsert miss reuses the probe hash");
        reset_hashes(&hashes);
        let seen = cache
            .upsert_with_by_ref(&counting_key(1, &hashes), |current| {
                (Some(8), current.is_some())
            })
            .await;
        assert!(seen, "upsert hit observes the current value");
        assert_eq!(hash_count(&hashes), 1, "upsert hit hashes once");

        // Zero TTL makes the stored entry expired on the next probe with no
        // clock involved. The replacement is read back raw below because a
        // public get would expire it again in the same instant.
        let expired: PortableCache<Key, u32> = PortableCache::builder()
            .max_capacity(4)
            .time_to_live(Duration::ZERO)
            .build();
        expired.insert(counting_key(2, &hashes), 7).await;
        reset_hashes(&hashes);
        let seen = expired
            .upsert_with_by_ref(&counting_key(2, &hashes), |current| {
                (Some(9), current.is_some())
            })
            .await;
        assert!(!seen, "expired entry reads as absent");
        assert_eq!(
            hash_count(&hashes),
            1,
            "expired upsert reuses the probe hash for removal and placement"
        );
        let guard = expired.inner.read().await;
        let stored = match &*guard {
            Storage::Managed(inner) => inner.get(&counting_key(2, &hashes)).map(|slot| slot.value),
            Storage::Plain(_) => None,
        };
        assert_eq!(stored, Some(9), "replacement entry is stored");
    }

    #[tokio::test]
    async fn warm_get_hashes_once_without_allocating_on_hit_or_miss() {
        use futures::FutureExt as _;

        let hashes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cache: PortableCache<Key, u32> = PortableCache::builder().max_capacity(4).build();
        cache.insert(counting_key(1, &hashes), 7).await;
        // The first read guard to drop initializes async-lock's no_readers event.
        drop(cache.inner.read().await);

        let get = PortableCache::get;
        for (value, expected) in [(1, Some(7)), (2, None)] {
            let key = counting_key(value, &hashes);
            reset_hashes(&hashes);
            let (heap, result) = crate::test_alloc::heap_sample(|| {
                let lookup = get(&cache, &key);
                assert_eq!(hash_count(&hashes), 0, "unpolled read hashed the key");
                lookup.now_or_never()
            });
            assert_eq!(result, Some(expected));
            assert_eq!(hash_count(&hashes), 1);
            assert_eq!(heap.allocations, 0);
        }
    }

    #[tokio::test]
    async fn managed_removal_hashes_once_and_unlinks_only_removed_entries() {
        let hashes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let key = counting_key(1, &hashes);
        let cache = PortableCache::builder().max_capacity(4).build();
        cache.insert(key.clone(), 7).await;
        reset_hashes(&hashes);
        assert_eq!(cache.remove_if(&key, &|_| false).await, None);
        assert_eq!(hash_count(&hashes), 1);
        assert_eq!(cache.debug_order_len().await, 1);

        reset_hashes(&hashes);
        assert_eq!(cache.remove(&key).await, Some(7));
        assert_eq!(hash_count(&hashes), 1);
        assert_eq!(cache.debug_order_len().await, 0);

        let expired = PortableCache::builder()
            .time_to_live(Duration::ZERO)
            .build();
        expired.insert(key.clone(), 7).await;
        reset_hashes(&hashes);
        assert_eq!(
            expired.remove_if(&key, &|_| panic!("expired value")).await,
            None
        );
        assert_eq!(hash_count(&hashes), 1);
        assert_eq!(expired.entry_count_async().await, 0);
        assert_eq!(expired.debug_order_len().await, 0);
    }

    #[tokio::test]
    async fn managed_get_reuses_the_hash_when_expiring_an_entry() {
        let hashes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let key = counting_key(1, &hashes);
        let cache = PortableCache::builder()
            .time_to_live(Duration::ZERO)
            .build();
        cache.insert(key.clone(), 7).await;
        reset_hashes(&hashes);

        assert_eq!(cache.get(&key).await, None);
        assert_eq!(hash_count(&hashes), 1);
        assert_eq!(cache.entry_count_async().await, 0);
        assert_eq!(cache.debug_order_len().await, 0);
    }

    #[cfg(feature = "instance-clock")]
    #[tokio::test]
    async fn managed_get_reuses_the_hash_when_renewing_an_entry() {
        let clock = Arc::new(wacore::time::VirtualClock::new(0, Instant::ZERO).unwrap());
        let hashes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let key = counting_key(1, &hashes);
        let tti = Duration::from_secs(16);
        let cache = PortableCache::builder()
            .time_to_idle(tti)
            .build()
            .with_clock(Some(clock.clone()));
        cache.insert(key.clone(), 7).await;
        clock.advance(tti / TTI_RENEWAL_DIVISOR).unwrap();
        reset_hashes(&hashes);

        assert_eq!(cache.get(&key).await, Some(7));
        assert_eq!(hash_count(&hashes), 1);
        assert_eq!(cache.tti_renewals(), 1);
    }

    #[tokio::test]
    async fn managed_get_with_reuses_the_fast_probe_hash() {
        let hashes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cache: PortableCache<Key, u32> = PortableCache::builder().max_capacity(4).build();
        let value = cache.get_with(counting_key(1, &hashes), async { 7 }).await;
        assert_eq!(value, 7);
        assert_eq!(
            hash_count(&hashes),
            2,
            "fast probe hash reused for double-check and placement, plus the init-lock registry hash"
        );
        reset_hashes(&hashes);
        let value = cache.get_with(counting_key(1, &hashes), async { 99 }).await;
        assert_eq!(value, 7, "hit returns the stored value");
        assert_eq!(hash_count(&hashes), 1, "get_with hit hashes once");
        reset_hashes(&hashes);
        let value = cache
            .get_with_by_ref(&counting_key(2, &hashes), async { 8 })
            .await;
        assert_eq!(value, 8);
        assert_eq!(
            hash_count(&hashes),
            2,
            "borrowed miss reuses the probe hash the same way"
        );
    }
}

#[cfg(test)]
mod sync_metadata_tests {
    use super::*;

    #[test]
    fn metadata_updates_preserve_expiry_and_eviction_reference_state() {
        let cache = SyncTtlCache::new(2, Some(Duration::from_secs(10)));
        cache.with(|guard| guard.insert_absent(1, 7));
        let inserted = cache.inner.lock().unwrap().get(&1).unwrap().inserted_at;
        cache.with_metadata(|guard| *guard.get_mut(&1).unwrap() = 9);
        let inner = cache.inner.lock().unwrap();
        let entry = inner.get(&1).unwrap();
        assert_eq!(entry.value, 9);
        assert_eq!(entry.inserted_at, inserted);
        assert!(!entry.referenced.load(std::sync::atomic::Ordering::Relaxed));
    }
}
