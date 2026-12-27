use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::BuildHasher;
use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::{Arc, Mutex as SyncMutex, MutexGuard as SyncMutexGuard, OnceLock, Weak};

use async_lock::Mutex;
use portable_atomic::{AtomicBool, AtomicU64, Ordering};
use rand::RngExt;

use crate::libsignal::protocol::{
    IdentityChange, IdentityKey, PqIdentityChanges, ProtocolAddress, PublicKey, SenderKeyRecord,
    SessionCheckoutKey, SessionCheckoutStoreResult, SessionRecord, SignalProtocolError,
};
use crate::libsignal::store::sender_key_name::SenderKeyName;
use crate::store::traits::SignalStore;
#[cfg(test)]
use crate::store::traits::{KyberKeyKind, PreKeyUploadState};
use crate::types::byte_roles::IdentityKeyBytes;

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum SessionCheckoutError {
    #[error("session is already checked out")]
    AlreadyCheckedOut,
    #[error("{0}")]
    Store(#[from] crate::store::error::StoreError),
}

/// Outcome of a guarded identity move. `NotApplied` means the validity
/// check under the identities lock refused, so neither entry changed.
/// `ProofFailed` means the live cached anchors did not prove the move.
#[doc(hidden)]
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardedIdentityMove {
    NotApplied,
    Moved,
    Discarded,
    ProofFailed,
}

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum SenderKeyCacheError {
    #[error("{0}")]
    Store(#[from] crate::store::error::StoreError),
    #[error("{0}")]
    Signal(#[from] SignalProtocolError),
}

/// Anchors per `put_identities_batch` call in a batch bootstrap persist,
/// matching the identity-IQ chunk a group refresh already asks in.
const BOOTSTRAP_IDENTITY_BATCH_SIZE: usize = 100;

/// Previous anchor per address a batch bootstrap persist resolved,
/// `None` where no anchor was stored yet.
type PreviousAnchors = Vec<(Arc<str>, Option<Arc<[u8]>>)>;

/// One first-contact anchor in a batch persist: the primary address the
/// key anchors, the alias it was authenticated under when that differs,
/// and the identity epoch authentication started in. The epoch is
/// per-account — a batch shares storage, never a continuity verdict.
pub struct BootstrapIdentityWrite {
    pub address: ProtocolAddress,
    pub alias: Option<ProtocolAddress>,
    pub key: IdentityKeyBytes,
    pub epoch: Option<u64>,
}

impl BootstrapIdentityWrite {
    fn addresses(&self) -> impl Iterator<Item = &ProtocolAddress> {
        std::iter::once(&self.address).chain(self.alias.as_ref())
    }

    #[inline(never)]
    fn epoch_unchanged(&self, continuity: &IdentityContinuity) -> bool {
        continuity.unchanged_primary_for(
            self.epoch,
            self.addresses()
                .map(|address| user_of_protocol_address(address.name())),
        )
    }
}

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum IdentityPersistenceError {
    #[error("invalid bootstrap identity length")]
    InvalidBootstrapIdentity,
    #[error("invalid stored bootstrap identity length")]
    InvalidStoredBootstrapIdentity,
    #[error("identity persistence worker stopped")]
    WorkerStopped,
    #[error("batch identity persistence admission closed")]
    BatchAdmissionClosed,
    #[error("{0}")]
    Store(#[from] crate::store::error::StoreError),
}

#[non_exhaustive]
pub enum SignalCacheFlushError {
    Store(crate::error::BoxedErrorSource<crate::store::error::StoreError>),
    SenderKeyDeletion(crate::error::BoxedErrorSource<crate::store::error::StoreError>),
    InvalidIdentity {
        address: Arc<str>,
        length: usize,
    },
    SenderKeySerialization {
        address: Arc<str>,
        source: crate::error::BoxedErrorSource<SignalProtocolError>,
    },
}

impl std::fmt::Display for SignalCacheFlushError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let source: Option<&(dyn std::error::Error + 'static)> = match self {
            Self::Store(error) => {
                write!(f, "{error}")?;
                Some(error.as_ref())
            }
            Self::SenderKeyDeletion(error) => {
                write!(f, "sender-key deletion failed: {error}")?;
                Some(error.as_ref())
            }
            Self::InvalidIdentity { address, length } => {
                write!(
                    f,
                    "Corrupted identity key for {address}: expected 32 bytes, got {length}"
                )?;
                None
            }
            Self::SenderKeySerialization { address, source } => {
                write!(f, "sender key serialize for {address}: {source}")?;
                Some(source.as_ref())
            }
        };
        if f.alternate() {
            let mut source = source.and_then(std::error::Error::source);
            for _ in 0..16 {
                let Some(error) = source else { break };
                write!(f, ": {error}")?;
                source = error.source();
            }
        }
        Ok(())
    }
}

impl std::error::Error for SignalCacheFlushError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(error) | Self::SenderKeyDeletion(error) => Some(error.as_ref()),
            Self::InvalidIdentity { .. } => None,
            Self::SenderKeySerialization { source, .. } => Some(source.as_ref()),
        }
    }
}

debug_as_display!(
    SessionCheckoutError,
    SenderKeyCacheError,
    IdentityPersistenceError,
    SignalCacheFlushError,
);

impl From<crate::store::error::StoreError> for SignalCacheFlushError {
    fn from(error: crate::store::error::StoreError) -> Self {
        Self::Store(crate::error::BoxedErrorSource::new(error))
    }
}

type StoreIncarnation = [u8; 16];

const IDENTITY_CHANGE_CAPACITY: usize = 1024;
const PRIMARY_CHANGE: u64 = 1 << 63;
// Zero fingerprints are reserved for journal metadata.
const ACTIVE_PRIMARY: u64 = PRIMARY_CHANGE;

/// Process-local account changes for historical sends. Fingerprint collisions
/// only exclude an extra account. Historical sends require the full journal;
/// bootstrap epochs separately retain the floor of lost primary changes.
#[derive(Default)]
pub struct IdentityContinuity {
    state: SyncMutex<IdentityChanges>,
}

#[derive(Default)]
struct IdentityChanges {
    generation: u64,
    floor: u64,
    active: usize,
    active_since: u64,
    users: VecDeque<(u64, u64)>,
}

// Zero tags are journal compaction metadata, never account fingerprints.
fn continuity_fingerprint(hash: u64) -> u64 {
    (hash & !PRIMARY_CHANGE).max(1)
}

impl IdentityChanges {
    fn primary_floor(&self) -> u64 {
        match self.users.front() {
            Some((generation, 0)) => *generation,
            None => self.floor,
            _ => 0,
        }
    }

    fn record(&mut self, generation: u64, fingerprint: u64) {
        if fingerprint != ACTIVE_PRIMARY
            && fingerprint & PRIMARY_CHANGE != 0
            && self
                .users
                .iter()
                .rev()
                .take_while(|(at, _)| *at == generation)
                .any(|(_, tag)| *tag == fingerprint)
        {
            return;
        }
        if self.users.is_empty() && self.floor != 0 {
            // Preserve a global reset before adding the next scoped event.
            self.users.push_front((self.floor, 0));
        }
        while self.users.len() >= IDENTITY_CHANGE_CAPACITY {
            // Active primary guards must survive compaction until their Drop.
            let Some(index) = self
                .users
                .iter()
                .position(|(_, tag)| *tag != 0 && *tag != ACTIVE_PRIMARY)
            else {
                self.generation = u64::MAX;
                return;
            };
            let Some((evicted, tag)) = self.users.remove(index) else {
                self.generation = u64::MAX;
                return;
            };
            let lost = evicted.saturating_add(1);
            self.floor = self.floor.max(lost);
            if tag & PRIMARY_CHANGE != 0 {
                if let Some((floor, 0)) = self.users.front_mut() {
                    *floor = (*floor).max(lost);
                } else {
                    // The next loop makes room for both metadata and event;
                    // no insertion exceeds the existing journal bound.
                    self.users.push_front((lost, 0));
                }
            }
        }
        self.users.push_back((generation, fingerprint));
    }
}

impl IdentityContinuity {
    pub fn unavailable() -> Self {
        Self {
            state: SyncMutex::new(IdentityChanges {
                generation: u64::MAX,
                ..Default::default()
            }),
        }
    }

    /// Raw write generation, including mutations still in progress
    /// (their `changing` guard increments it before any visible
    /// change). Unavailable continuity reports a constant maximum;
    /// readers that need freshness must revalidate what they read.
    pub fn write_generation(&self) -> u64 {
        match self.state.lock() {
            Ok(state) => state.generation,
            Err(_) => u64::MAX,
        }
    }

    pub fn snapshot(&self) -> Option<u64> {
        let state = self.state.lock().ok()?;
        // A send starting during a mutation must include that mutation in its
        // later checks, even if cleanup is cancelled. Pin to before the first
        // overlapping mutation instead of copying or retaining an active set.
        (state.generation != u64::MAX).then_some(if state.active == 0 {
            state.generation
        } else {
            state.active_since
        })
    }

    /// Primary authentication includes active primary mutations, independently
    /// of an unrelated companion guard that may have started much earlier.
    pub fn primary_snapshot(&self) -> Option<u64> {
        let state = self.state.lock().ok()?;
        (state.generation != u64::MAX).then(|| {
            state
                .users
                .iter()
                .find(|(_, tag)| *tag == ACTIVE_PRIMARY)
                .map_or(state.generation, |(generation, _)| {
                    generation.saturating_sub(1)
                })
        })
    }

    pub fn unchanged_for<'a>(
        &self,
        snapshot: Option<u64>,
        users: impl IntoIterator<Item = &'a str>,
    ) -> bool {
        self.unchanged_for_inner(snapshot, users, false)
    }

    /// Bootstrap authentication is revoked by primary retirement, not by
    /// ordinary companion-session cleanup in the same account.
    pub fn unchanged_primary_for<'a>(
        &self,
        snapshot: Option<u64>,
        users: impl IntoIterator<Item = &'a str>,
    ) -> bool {
        self.unchanged_for_inner(snapshot, users, true)
    }

    fn unchanged_for_inner<'a>(
        &self,
        snapshot: Option<u64>,
        users: impl IntoIterator<Item = &'a str>,
        primary_only: bool,
    ) -> bool {
        let Ok(state) = self.state.lock() else {
            return false;
        };
        Self::unchanged_in(&state, snapshot, users, primary_only)
    }

    fn unchanged_in<'a>(
        state: &IdentityChanges,
        snapshot: Option<u64>,
        users: impl IntoIterator<Item = &'a str>,
        primary_only: bool,
    ) -> bool {
        let Some(since) = snapshot else {
            return false;
        };
        let floor = if primary_only {
            state.primary_floor()
        } else {
            state.floor
        };
        if since < floor || since > state.generation || state.generation == u64::MAX {
            return false;
        }
        users.into_iter().all(|user| {
            let fingerprint = continuity_fingerprint(user_fingerprint(user));
            state
                .users
                .iter()
                .rev()
                .take_while(|(generation, _)| *generation > since)
                .all(|(_, changed)| {
                    *changed == 0
                        || *changed == ACTIVE_PRIMARY
                        || (primary_only && changed & PRIMARY_CHANGE == 0)
                        || changed & !PRIMARY_CHANGE != fingerprint
                })
        })
    }

    /// Hold through the entire mutation, including its asynchronous cleanup.
    /// Pass every known alias. An empty set means unknown scope, such as a reset.
    pub fn changing<'a>(
        &self,
        users: impl IntoIterator<Item = &'a str>,
    ) -> IdentityContinuityChange<'_> {
        self.changing_inner(users, false)
    }

    /// Hold through reset persistence, including notifications with no prior key.
    pub fn changing_primary<'a>(
        &self,
        users: impl IntoIterator<Item = &'a str>,
    ) -> IdentityContinuityChange<'_> {
        self.changing_inner(users, true)
    }

    fn changing_inner<'a>(
        &self,
        users: impl IntoIterator<Item = &'a str>,
        primary: bool,
    ) -> IdentityContinuityChange<'_> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        self.changing_in(&mut state, users, primary)
    }

    fn changing_in<'a>(
        &self,
        state: &mut IdentityChanges,
        users: impl IntoIterator<Item = &'a str>,
        primary: bool,
    ) -> IdentityContinuityChange<'_> {
        if state.active == 0 {
            state.active_since = state.generation;
        }
        state.generation = state.generation.saturating_add(1);
        state.active += 1;
        let generation = state.generation;
        if generation == u64::MAX {
            return IdentityContinuityChange(self, primary.then_some(generation));
        }
        if primary {
            state.record(generation, ACTIVE_PRIMARY);
        }
        let mut scoped = false;
        for user in users {
            scoped = true;
            // Keep the shared cache fingerprint unchanged; only this journal
            // reserves a class bit and zero metadata tag. Collisions fail closed.
            let fingerprint = continuity_fingerprint(user_fingerprint(user))
                | if primary { PRIMARY_CHANGE } else { 0 };
            state.record(generation, fingerprint);
        }
        if !scoped {
            state.floor = generation;
            state.users.retain(|(_, tag)| *tag == ACTIVE_PRIMARY);
            if state.users.len() >= IDENTITY_CHANGE_CAPACITY {
                state.generation = u64::MAX;
            } else if !state.users.is_empty() {
                state.users.push_front((generation, 0));
            }
        }
        IdentityContinuityChange(self, primary.then_some(generation))
    }

    /// Validate external authentication and exclude only this writer's own
    /// retirement, atomically. A separately captured checkpoint could absorb a
    /// reset between validation and registering the replacement.
    fn checked_primary_change<'a>(
        &'a self,
        epoch: Option<u64>,
        subjects: &[&str],
        changed: &[&str],
    ) -> Option<(Option<IdentityContinuityChange<'a>>, u64)> {
        let mut state = self.state.lock().ok()?;
        if !Self::unchanged_in(&state, epoch, subjects.iter().copied(), true) {
            return None;
        }
        let change = (!changed.is_empty())
            .then(|| self.changing_in(&mut state, changed.iter().copied(), true));
        let generation = state.generation;
        drop(state);
        // Dropping a guard acquires state again, so do it only after unlocking.
        if generation == u64::MAX {
            drop(change);
            None
        } else {
            Some((change, generation))
        }
    }

    pub fn estimated_heap_bytes(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .users
            .capacity()
            * size_of::<(u64, u64)>()
    }
}

#[must_use]
pub struct IdentityContinuityChange<'a>(&'a IdentityContinuity, Option<u64>);

impl Drop for IdentityContinuityChange<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(generation) = self.1
            && let Some(index) = state
                .users
                .iter()
                .position(|(at, tag)| *at == generation && *tag == ACTIVE_PRIMARY)
        {
            state.users.remove(index);
        }
        state.active -= 1;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PrekeyProbe {
    Needed,
    Durable,
    Deferred,
}

struct FlushRecords<Encoded, Record: ?Sized> {
    batch: Vec<(Arc<str>, Encoded)>,
    versions: Vec<(Arc<str>, Weak<Record>)>,
    deleted: Vec<Arc<str>>,
}

struct SessionFlush {
    records: FlushRecords<bytes::Bytes, SessionRecord>,
    prekeys: Vec<(ConsumedPrekey, Arc<str>, PrekeyProbe)>,
}

// A weak version prevents allocation-address reuse without making ordinary
// checkouts clone their records while the serialized snapshot is in I/O.
fn same_flush_version<T: ?Sized>(record: &Arc<T>, version: &Weak<T>) -> bool {
    std::ptr::eq(Arc::as_ptr(record), version.as_ptr())
}

fn new_store_incarnation() -> StoreIncarnation {
    let mut incarnation = [0; 16];
    rand::make_rng::<rand::rngs::StdRng>().fill(&mut incarnation);
    incarnation
}

struct EvictionCandidates {
    keys: Vec<Arc<str>>,
    negatives: usize,
    limit: usize,
}

impl EvictionCandidates {
    fn new(limit: usize) -> Self {
        Self {
            keys: Vec::new(),
            negatives: 0,
            limit,
        }
    }

    fn consider(&mut self, key: &Arc<str>, negative: bool) -> bool {
        if self.negatives == self.limit {
            return true;
        }
        if self.keys.len() == self.limit {
            if !negative {
                return false;
            }
            // The prefix contains only negatives; replacing the first positive
            // preserves priority without retaining every clean resident key.
            self.keys[self.negatives] = key.clone();
        } else {
            if self.keys.is_empty() {
                self.keys.reserve_exact(self.limit);
            }
            self.keys.push(key.clone());
            if negative {
                let last = self.keys.len() - 1;
                self.keys.swap(self.negatives, last);
            }
        }
        if negative {
            self.negatives += 1;
        }
        self.negatives == self.limit
    }
}

/// Evict clean (non-dirty, non-deleted) entries from a cache HashMap.
/// Negative entries (None values) are evicted first.
///
/// Amortized: the O(n) scan only runs once the map crosses the high watermark
/// (`max_entries + slack`), then it trims to `max_entries` when enough entries
/// are clean. Successful trimming amortizes the scan over `slack` more growth
/// inserts. Call it from every path
/// that grows the map, including read-populate (cache-miss) inserts, so the cache
/// stays bounded even under unique-key read floods; the early-out keeps it cheap.
fn evict_clean_entries<V>(
    cache: &mut UserIndexedCache<Option<V>>,
    dirty: &HashSet<Arc<str>>,
    deleted: Option<&HashSet<Arc<str>>>,
    max_entries: usize,
) {
    compact_users_if_needed(cache, max_entries);
    // Dirty and deleted keys are disjoint subsets of the cache. A stalled
    // backend can pin the whole map above the watermark; scanning it again
    // on every write would be quadratic work that cannot reclaim anything.
    if cache.len() <= high_watermark(max_entries)
        || dirty.len().saturating_add(deleted.map_or(0, HashSet::len)) >= cache.len()
    {
        return;
    }
    let overflow = cache.len().saturating_sub(max_entries);
    let available = cache
        .len()
        .saturating_sub(dirty.len().saturating_add(deleted.map_or(0, HashSet::len)));
    let mut candidates = EvictionCandidates::new(overflow.min(available));
    for (k, v) in cache.iter() {
        if dirty.contains(k.as_ref()) {
            continue;
        }
        if let Some(del) = deleted
            && del.contains(k.as_ref())
        {
            continue;
        }
        if candidates.consider(k, v.is_none()) {
            break;
        }
    }
    for key in candidates.keys {
        cache.remove(&key);
    }
}

/// Rebuild the user superset once eviction has let it drift a whole watermark
/// past the entries backing it. A rebuild leaves it no larger than the live key
/// count, so the next one is that many inserts away.
fn compact_users_if_needed<V>(cache: &mut UserIndexedCache<V>, max_entries: usize) {
    // Both conditions matter. The watermark keeps the rebuild rare; requiring
    // the index to exceed the live key count keeps it self-limiting, since a
    // rebuild always lands at or below that count. Without it, a store holding
    // more distinct users than the watermark — dirty entries that eviction
    // cannot trim, as a run of failing flushes produces — would rebuild on
    // every single update, under the global mutex.
    if cache.users_len() > high_watermark(max_entries) && cache.users_len() > cache.len() {
        cache.compact_users();
    }
}

/// Default max entries per store before clean entry eviction triggers.
const DEFAULT_MAX_CACHE_ENTRIES: usize = 2_000;

/// Removals retained for cold readers to consult. A reader that spans more
/// than this many removals is told its key went, which costs a re-read; the
/// window is what keeps the bookkeeping fixed-size and free of any per-reader
/// state that a cancelled read could strand.
const RECENT_REMOVALS: usize = 64;

/// Unlocked cold reads to try before falling back to reading under the lock.
/// Shared by every store: sessions, identities and sender keys all run the same
/// probe/read/re-check shape. Losing twice means a removal landed in both
/// windows, which needs a flush plus an eviction each time; the fallback keeps
/// that bounded.
const UNLOCKED_COLD_READ_ATTEMPTS: usize = 2;

/// Slack above `max_entries` the cache may grow to before an eviction scan
/// fires, expressed as a divisor of `max_entries` (1/8th here). Trimming back
/// to `max_entries` then amortizes the O(n) scan over this many inserts. A
/// floor keeps the amortization meaningful when `max_entries` is tiny (tests).
const EVICTION_SLACK_DIVISOR: usize = 8;
const EVICTION_SLACK_FLOOR: usize = 16;

/// The size the cache may reach before a scan is allowed to run. Eviction trims
/// back to `max_entries`, so the strict in-memory bound is this value.
fn high_watermark(max_entries: usize) -> usize {
    max_entries.saturating_add((max_entries / EVICTION_SLACK_DIVISOR).max(EVICTION_SLACK_FLOOR))
}

const SESSION_WIRE_GATE: usize = 0;
const SENDER_KEY_WIRE_GATE: usize = 1;
type WireGateFlags = [AtomicBool; 2];

/// The set of addresses whose durability lease has not reached the backend,
/// paired with a lock-free view of "is it non-empty?" so the pre-wire query can
/// answer without taking the mutex that owns the set.
///
/// The two error directions are not symmetric. A flag reading `true` over an
/// empty set costs one redundant flush and is always correct. A flag reading
/// `false` over a non-empty set publishes ciphertext whose lease is only in
/// memory, which is counter reuse after a restart. So the set is private and
/// every mutator recomputes the flag from the set it just changed, under the
/// lock that owns it: lowering the flag is only reachable from an observed
/// empty set.
struct PendingWireGate<const FLAG: usize> {
    addresses: HashSet<Arc<str>>,
    flags: Arc<WireGateFlags>,
}

impl<const FLAG: usize> PendingWireGate<FLAG> {
    fn new(flags: Arc<WireGateFlags>) -> Self {
        Self {
            addresses: HashSet::new(),
            flags,
        }
    }

    fn insert(&mut self, address: Arc<str>) {
        self.addresses.insert(address);
        self.publish();
    }

    fn remove(&mut self, address: &str) {
        self.addresses.remove(address);
        self.publish();
    }

    fn clear(&mut self) {
        self.addresses.clear();
        self.publish();
    }

    fn is_empty(&self) -> bool {
        self.addresses.is_empty()
    }

    fn contains(&self, address: &str) -> bool {
        self.addresses.contains(address)
    }

    #[cfg(test)]
    fn iter(&self) -> impl Iterator<Item = &Arc<str>> {
        self.addresses.iter()
    }

    /// Bytes the gate's table allocates. The addresses themselves are the
    /// cache's own `Arc<str>` keys — the gate is always a subset of `dirty` +
    /// `deleted`, which eviction cannot drop — so charging their payloads here
    /// would count them twice.
    fn table_bytes(&self) -> usize {
        crate::stats::hash_table_bytes(self.addresses.capacity(), size_of::<Arc<str>>())
    }

    /// `Release` so a reader whose `Acquire` load sees the lowered flag also
    /// sees the removals that emptied the set.
    fn publish(&self) {
        self.flags[FLAG].store(!self.addresses.is_empty(), Ordering::Release);
    }
}

fn protocol_address_matches_user(address: &str, user: &str) -> bool {
    address
        .strip_prefix(user)
        .is_some_and(|suffix| suffix.starts_with('@') || suffix.starts_with(':'))
}

fn is_companion_identity_address(address: &ProtocolAddress) -> bool {
    // A scoped identity is session state, never the ordinary account anchor,
    // including when that session's sender is a primary device.
    crate::types::jid::scoped_session_base_name(address.name()).is_some()
        || u32::from(address.device_id()) != 0
        || address.name().contains('@')
            && address
                .name()
                .parse::<wacore_binary::Jid>()
                .is_ok_and(|jid| {
                    (jid.server.is_pn_family() || jid.server.is_lid_family()) && jid.device != 0
                })
}

fn user_of_protocol_address(address: &str) -> &str {
    let address = crate::types::jid::scoped_session_base_name(address).unwrap_or(address);
    match address.find(['@', ':']) {
        Some(end) => &address[..end],
        None => address,
    }
}

/// One `RandomState` for the whole process, drawn once. The user index only
/// ever compares a fingerprint against its own set, so nothing requires a
/// shared seed — but sharing one keeps the hasher out of every cache, and
/// drawing it randomly keeps a peer from choosing identifiers that collide.
fn fingerprint_hasher() -> &'static RandomState {
    static HASHER: OnceLock<RandomState> = OnceLock::new();
    HASHER.get_or_init(RandomState::new)
}

/// The 64-bit stand-in for a user identifier in [`UserIndexedCache::users`].
fn user_fingerprint(user: &str) -> u64 {
    fingerprint_hasher().hash_one(user)
}

/// A cache map that can answer "is any address here owned by this user?"
/// without scanning every key.
///
/// The user set is a deliberate superset: removals leave it untouched, so its
/// only error is a `true` for a user whose last entry is gone, costing one
/// migration pass that finds nothing. It can never answer "no state" for a
/// user that has some, which is the direction that would silently skip a
/// migration. `insert` is the only way in, so an entry cannot reach the map
/// without registering its user.
///
/// Because a false `true` is already the accepted error, the set holds
/// 64-bit fingerprints rather than the identifiers: a hash collision produces
/// exactly that same error and nothing else, and the index stops duplicating
/// every user string the three Signal stores already key on.
struct UserIndexedCache<V> {
    map: HashMap<Arc<str>, V>,
    users: HashSet<u64>,
    /// Counts removal events. A cold reader that saw a slot absent, released
    /// the lock, and finds it absent again cannot otherwise tell "never
    /// written" from "written, flushed, and evicted": a clean removal keeps the
    /// incarnation, so its pre-write bytes would be trusted as an exact reload.
    removal_seq: u64,
    /// Contiguous fingerprints since the last opaque removal, newest last.
    /// A hash collision forces a re-read, just as aging past the window does.
    recent_removals: VecDeque<u64>,
    /// Sequence of the last removal that could not name its keys (`clear`,
    /// `retain`), which invalidates every reader older than it.
    opaque_removal_seq: u64,
}

impl<V> UserIndexedCache<V> {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            users: HashSet::new(),
            removal_seq: 0,
            recent_removals: VecDeque::new(),
            opaque_removal_seq: 0,
        }
    }

    fn insert(&mut self, key: Arc<str>, value: V) -> Option<V> {
        // Overwrites are the common case — every send and decrypt writes its
        // address back — and an address already in the map already has its
        // user in the index, so the fingerprint (a scan for the separator and
        // a hash of the user) is only computed for a new key.
        match self.map.entry(key) {
            std::collections::hash_map::Entry::Occupied(mut occupied) => {
                Some(occupied.insert(value))
            }
            std::collections::hash_map::Entry::Vacant(vacant) => {
                self.users
                    .insert(user_fingerprint(user_of_protocol_address(vacant.key())));
                vacant.insert(value);
                None
            }
        }
    }

    /// Stamp to take before a cold read releases the lock.
    fn removal_seq(&self) -> u64 {
        self.removal_seq
    }

    /// Whether `key` was removed after `since`. Conservative in two places: a
    /// removal that could not name its keys, and a reader older than the
    /// retained window. Both answer "removed", which costs a re-read rather
    /// than admitting bytes that predate a write.
    fn removed_since(&self, key: &str, since: u64) -> bool {
        if self.opaque_removal_seq > since {
            return true;
        }
        let elapsed = self.removal_seq.saturating_sub(since);
        if elapsed > RECENT_REMOVALS as u64 {
            return true;
        }
        if elapsed == 0 {
            return false;
        }
        let fingerprint = fingerprint_hasher().hash_one(key);
        self.recent_removals
            .iter()
            .rev()
            .take(elapsed as usize)
            .any(|&removed| removed == fingerprint)
    }

    fn note_removal(&mut self, key: &str) {
        self.removal_seq += 1;
        if self.recent_removals.len() == RECENT_REMOVALS {
            self.recent_removals.pop_front();
        }
        self.recent_removals
            .push_back(fingerprint_hasher().hash_one(key));
    }

    fn note_opaque_removal(&mut self) {
        self.removal_seq += 1;
        self.opaque_removal_seq = self.removal_seq;
        self.recent_removals.clear();
    }

    fn has_user(&self, user: &str) -> bool {
        // Normalize the query the way the keys were derived. A matching
        // address begins with `user`, so a separator inside `user` is also the
        // address's first one and both collapse to the same key: an addressed
        // `19995551006:5` and a bare `19995551006` are one entry here.
        self.users
            .contains(&user_fingerprint(user_of_protocol_address(user)))
    }

    /// Drop users no longer backed by an entry. Bounds the superset's drift
    /// after eviction; callers gate it on a watermark so it stays amortized.
    fn compact_users(&mut self) {
        self.users.clear();
        // Fingerprints are `Copy`, so the rebuild reads straight off the live
        // keys — no intermediate `Vec` and no `Arc<str>` per surviving user,
        // which is what this used to allocate under the store's global mutex.
        self.users.extend(
            self.map
                .keys()
                .map(|key| user_fingerprint(user_of_protocol_address(key))),
        );
    }

    fn users_len(&self) -> usize {
        self.users.len()
    }

    /// Retained bytes of everything this cache allocates except the entry
    /// payloads: the primary map's buckets, the user index and the removal ring.
    ///
    /// Slots, not entries: a `HashMap` holding n entries owns more buckets than
    /// n (see [`crate::stats::hash_table_bytes`]), and it is the buckets the
    /// allocator is holding. `memory_stats` adds the keys and payloads on top.
    fn overhead_bytes(&self) -> usize {
        crate::stats::hash_table_bytes(self.map.capacity(), size_of::<(Arc<str>, V)>())
            + crate::stats::hash_table_bytes(self.users.capacity(), size_of::<u64>())
            + self.recent_removals.capacity() * size_of::<u64>()
    }

    fn get(&self, key: &str) -> Option<&V> {
        self.map.get(key)
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        self.map.get_mut(key)
    }

    fn get_key_value(&self, key: &str) -> Option<(&Arc<str>, &V)> {
        self.map.get_key_value(key)
    }

    fn contains_key(&self, key: &str) -> bool {
        self.map.contains_key(key)
    }

    fn remove(&mut self, key: &str) -> Option<V> {
        let value = self.map.remove(key)?;
        self.note_removal(key);
        Some(value)
    }

    fn retain(&mut self, keep: impl FnMut(&Arc<str>, &mut V) -> bool) {
        let before = self.map.len();
        self.map.retain(keep);
        if self.map.len() != before {
            // `retain` does not report which keys went.
            self.note_opaque_removal();
        }
    }

    fn clear(&mut self) {
        if !self.map.is_empty() {
            self.note_opaque_removal();
        }
        self.map.clear();
        self.users.clear();
    }

    fn len(&self) -> usize {
        self.map.len()
    }

    fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    fn iter(&self) -> impl Iterator<Item = (&Arc<str>, &V)> {
        self.map.iter()
    }

    #[cfg(test)]
    fn values(&self) -> impl Iterator<Item = &V> {
        self.map.values()
    }
}

/// In-memory write-back cache for Signal protocol state.
/// Keys use `Arc<str>` for O(1) clone. Sessions cached as objects (serialized on flush).
/// Capacity-bounded: every path that grows a store (writes and read-populate
/// misses) evicts non-dirty entries once the high watermark is crossed, trimming
/// back to `max_entries` (amortized O(1) thanks to the slack early-out).
pub struct SignalStoreCache {
    /// Orders persistence and teardown. Cache get/put methods do not acquire it.
    flush_lock: Mutex<()>,
    sessions: Mutex<SessionStoreState>,
    /// The gates' own flags (see `PendingWireGate`), so a send answers
    /// `needs_pre_wire_flush` without queueing behind cache mutations or snapshot
    /// capture.
    wire_gates: Arc<WireGateFlags>,
    session_recovery_generation: AtomicU64,
    has_pending_session_restores: AtomicBool,
    pending_session_restores: SyncMutex<Vec<PendingSessionRestore>>,
    identities: Mutex<ByteStoreState>,
    pub identity_continuity: IdentityContinuity,
    /// The PQ identity tracker, allocated on first PQ use. A raw pointer
    /// keeps the classic-only cache at one word here instead of a lock or
    /// OnceLock cell; the strong reference is reclaimed in Drop.
    pq_identity_changes: std::sync::atomic::AtomicPtr<PqIdentityChanges>,
    sender_keys: Mutex<SenderKeyStoreState>,
    /// Fast-path guard for the normally-empty pending distribution map. Warm
    /// group encrypts avoid a second sender-key mutex acquisition.
    has_pending_sender_key_distributions: AtomicBool,
    /// Per-(group, sender) locks serializing each sender-key chain advance.
    /// Coordination only (like the client session locks): never time-evicted.
    sender_key_locks: Mutex<HashMap<Arc<str>, Arc<Mutex<()>>>>,
    max_entries: usize,
}

impl Drop for SignalStoreCache {
    fn drop(&mut self) {
        let ptr = self.pq_identity_changes.load(Ordering::Acquire);
        if !ptr.is_null() {
            // SAFETY: reclaims the strong reference leaked by
            // Arc::into_raw when the tracker was initialized. Clones held
            // elsewhere keep the allocation alive past this drop.
            unsafe {
                drop(Arc::from_raw(ptr));
            }
        }
    }
}

// === Session object cache (no per-message serialize/deserialize) ===

/// Cache entry tracking whether a session is present, absent, or checked out
/// by an encrypt/decrypt operation.
enum SessionEntry {
    // `Arc` so `peek_session` (retry / LID-migration checks) bumps a refcount
    // instead of deep-cloning the record (KBs with archived states).
    Present(Arc<SessionRecord>),
    Absent,
    CheckedOut {
        had_session: bool,
        token: NonZeroU64,
        /// A prior encrypt can still need this lease durably published while
        /// the next operation owns the mutable record. Retained only until the
        /// lease is persisted; ordinary covered checkouts remain move-only.
        wire_snapshot: Option<Arc<SessionRecord>>,
    },
}

impl SessionEntry {
    fn flushable_record(&self) -> Option<&Arc<SessionRecord>> {
        match self {
            Self::Present(record) => Some(record),
            Self::CheckedOut { wire_snapshot, .. } => wire_snapshot.as_ref(),
            Self::Absent => None,
        }
    }

    fn exists(&self) -> bool {
        matches!(
            self,
            Self::Present(_)
                | Self::CheckedOut {
                    had_session: true,
                    ..
                }
        )
    }
}

/// A transient return value, matched and moved out of by its caller on the
/// per-message decrypt path; boxing the record arm would put an allocation on
/// every checkout to save nothing, since the enum is never stored.
#[allow(clippy::large_enum_variant)]
enum CachedSessionCheckout {
    Missing(SessionCheckoutKey),
    Absent(SessionCheckoutKey),
    Busy,
    Present(SessionRecord, SessionCheckoutKey),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ConsumedPrekey {
    Classic(u32),
    Kyber(u32),
}

struct SessionStoreState {
    incarnation: StoreIncarnation,
    checkout_generation: u64,
    next_checkout_token: u64,
    cache: UserIndexedCache<SessionEntry>,
    dirty: HashSet<Arc<str>>,
    deleted: HashSet<Arc<str>>,
    /// Consumed keys share the session lock so a received session and its
    /// deferred deletion intent become visible as one transition.
    removed_prekeys: HashMap<ConsumedPrekey, Arc<str>>,
    /// Sessions whose raised counter reservation has not reached the backend
    /// yet. While any address is here, an outbound ciphertext may be relying
    /// on a lease that only exists in memory, so the send path must flush
    /// before the wire. Entries leave only when a flush actually persists
    /// them or their tombstone. Always a subset of `dirty` + `deleted`, so
    /// eviction can never drop a pending entry.
    reservation_pending: PendingWireGate<SESSION_WIRE_GATE>,
}

impl SessionStoreState {
    fn has_pending_wire_session(
        &self,
        devices: &[wacore_binary::Jid],
        resolved: &[wacore_binary::Jid],
    ) -> bool {
        use crate::types::jid::{JidExt, make_reusable_protocol_address};

        let mut address = make_reusable_protocol_address();
        devices.iter().chain(resolved).any(|jid| {
            jid.reset_protocol_address(&mut address);
            self.reservation_pending.contains(address.as_str())
                || crate::types::jid::pq_send_address(jid)
                    .is_some_and(|pq| self.reservation_pending.contains(pq.as_str()))
        })
    }

    fn collect_flush_records(&self) -> SessionFlush {
        let mut batch = Vec::with_capacity(self.dirty.len());
        let mut versions = Vec::with_capacity(self.dirty.len());
        for address in &self.dirty {
            if let Some(record) = self
                .cache
                .get(address.as_ref())
                .and_then(SessionEntry::flushable_record)
            {
                let mut bytes = Vec::new();
                record.serialize_into_for_store(&mut bytes, &self.incarnation);
                batch.push((address.clone(), bytes::Bytes::from(bytes)));
                versions.push((address.clone(), Arc::downgrade(record)));
            }
        }
        // Capture consumption together with its session snapshot: a prekey
        // buffered during the I/O must wait for the next snapshot, even if
        // this flush persisted an older session at the same address.
        let prekeys = self
            .removed_prekeys
            .iter()
            .map(|(&id, address)| (id, address.clone(), PrekeyProbe::Needed))
            .collect::<Vec<_>>();
        let deleted = self.deleted.iter().cloned().collect();
        SessionFlush {
            records: FlushRecords {
                batch,
                versions,
                deleted,
            },
            prekeys,
        }
    }

    fn new(incarnation: StoreIncarnation, flags: Arc<WireGateFlags>) -> Self {
        Self {
            incarnation,
            checkout_generation: 0,
            next_checkout_token: 1,
            cache: UserIndexedCache::new(),
            dirty: HashSet::new(),
            deleted: HashSet::new(),
            removed_prekeys: HashMap::new(),
            reservation_pending: PendingWireGate::new(flags),
        }
    }

    /// Reuse the existing Arc<str> key if the address is already in the cache,
    /// avoiding a heap allocation on every call (hot path: key always exists).
    fn key_for(&self, address: &str) -> Arc<str> {
        match self.cache.get_key_value(address) {
            Some((existing, _)) => existing.clone(),
            None => Arc::from(address),
        }
    }

    fn prekey_probe(&self, id: ConsumedPrekey, address: &Arc<str>) -> PrekeyProbe {
        // A deleted session entry is absent, not checked out: once the
        // deletion itself is durable (the flush clears it from `deleted`
        // after landing it) no checkout can depend on the key either, and
        // absence falls through to the backend probe. While the deletion
        // is still pending, defer: retiring first would strand the
        // still-stored session without its prekey if the deletion flush
        // then failed.
        if !self
            .removed_prekeys
            .get(&id)
            .is_some_and(|current| Arc::ptr_eq(current, address))
            || self.dirty.contains(address.as_ref())
            || self.deleted.contains(address.as_ref())
        {
            return PrekeyProbe::Deferred;
        }
        match self.cache.get(address.as_ref()) {
            Some(SessionEntry::Present(_)) => PrekeyProbe::Durable,
            Some(SessionEntry::CheckedOut { .. }) => PrekeyProbe::Deferred,
            Some(SessionEntry::Absent) | None => PrekeyProbe::Needed,
        }
    }

    fn put(&mut self, address: &str, record: SessionRecord) {
        let addr = self.key_for(address);
        self.put_with_key(addr, record);
    }

    fn put_with_key(&mut self, addr: Arc<str>, mut record: SessionRecord) {
        // Take over the record's wire gate: the address stays pending until a
        // flush persists it, regardless of later checkout/put round trips.
        if record.has_pending_reservation() {
            record.clear_pending_reservation();
            self.reservation_pending.insert(addr.clone());
        }
        self.cache
            .insert(addr.clone(), SessionEntry::Present(Arc::new(record)));
        // `deleted` is empty on every ordinary write-back; skip its hash.
        if !self.deleted.is_empty() {
            self.deleted.remove(&addr);
        }
        self.dirty.insert(addr);
    }

    fn checkout(&mut self, address: &str) -> CachedSessionCheckout {
        let token = NonZeroU64::new(self.next_checkout_token).unwrap_or(NonZeroU64::MIN);
        self.next_checkout_token = self.next_checkout_token.wrapping_add(1);
        if self.next_checkout_token == 0 {
            self.next_checkout_token = 1;
        }
        let checkout = SessionCheckoutKey::new(self.checkout_generation, token);
        let Some(entry) = self.cache.get_mut(address) else {
            return CachedSessionCheckout::Missing(checkout);
        };
        match entry {
            SessionEntry::Present(record) => {
                let wire_snapshot = (!self.reservation_pending.is_empty()
                    && self.reservation_pending.contains(address))
                .then(|| Arc::clone(record));
                let SessionEntry::Present(record) = std::mem::replace(
                    entry,
                    SessionEntry::CheckedOut {
                        had_session: true,
                        token,
                        wire_snapshot,
                    },
                ) else {
                    unreachable!()
                };
                CachedSessionCheckout::Present(
                    Arc::try_unwrap(record).unwrap_or_else(|arc| (*arc).clone()),
                    checkout,
                )
            }
            SessionEntry::Absent => {
                *entry = SessionEntry::CheckedOut {
                    had_session: false,
                    token,
                    wire_snapshot: None,
                };
                CachedSessionCheckout::Absent(checkout)
            }
            SessionEntry::CheckedOut { .. } => CachedSessionCheckout::Busy,
        }
    }

    fn delete(&mut self, address: &str) {
        let addr = self.key_for(address);
        self.cache.insert(addr.clone(), SessionEntry::Absent);
        self.deleted.insert(addr.clone());
        self.dirty.remove(&addr);
    }

    fn clear(&mut self) {
        self.cache.clear();
        self.dirty.clear();
        self.deleted.clear();
        // Lossy callers have removed the transport; clean callers require no
        // pending gate before preserving exact-reload trust.
        self.reservation_pending.clear();
    }

    fn clear_clean_entries(&mut self) {
        self.cache
            .retain(|_, entry| matches!(entry, SessionEntry::CheckedOut { .. }));
        // Teardown drops nearly every entry at once and is not a hot path, so
        // settle the user superset here instead of letting it drift until the
        // watermark rebuild.
        self.cache.compact_users();
    }

    fn discard(&mut self, incarnation: StoreIncarnation, generation: u64) {
        self.clear();
        // A discarded volatile session must keep its durable prekey usable.
        self.removed_prekeys.clear();
        self.incarnation = incarnation;
        self.checkout_generation = generation;
    }

    fn evict_if_needed(&mut self, max_entries: usize) {
        compact_users_if_needed(&mut self.cache, max_entries);
        if self.cache.len() <= high_watermark(max_entries)
            || self.dirty.len().saturating_add(self.deleted.len()) >= self.cache.len()
        {
            return;
        }
        let overflow = self.cache.len().saturating_sub(max_entries);
        let available = self
            .cache
            .len()
            .saturating_sub(self.dirty.len().saturating_add(self.deleted.len()));
        let mut candidates = EvictionCandidates::new(overflow.min(available));
        for (k, v) in self.cache.iter() {
            if self.dirty.contains(k.as_ref()) || self.deleted.contains(k.as_ref()) {
                continue;
            }
            let negative = match v {
                SessionEntry::CheckedOut { .. } => continue,
                SessionEntry::Absent => true,
                SessionEntry::Present(_) => false,
            };
            if candidates.consider(k, negative) {
                break;
            }
        }
        for key in candidates.keys {
            self.cache.remove(&key);
        }
    }
}

struct PendingSessionRestore {
    address: Arc<str>,
    record: Option<SessionRecord>,
    checkout: SessionCheckoutKey,
    had_session: bool,
    completion: Option<Arc<AtomicBool>>,
    consumed_prekey: Option<u32>,
    consumed_kyber: Option<u32>,
}

/// Returns a checked-out session to its donor entry if the guarded move
/// future is dropped before the move lands. While the move waits on the
/// sessions lock the restore queues itself, so cancellation cannot strand
/// the CheckedOut marker.
struct CheckedOutSessionRestore<'a> {
    cache: &'a SignalStoreCache,
    address: &'a ProtocolAddress,
    record: Option<SessionRecord>,
    checkout: SessionCheckoutKey,
}

impl Drop for CheckedOutSessionRestore<'_> {
    fn drop(&mut self) {
        if let Some(record) = self.record.take() {
            let _ =
                self.cache
                    .restore_session_from_checkout(self.address, record, self.checkout, true);
        }
    }
}

// === Sender key object cache (same pattern as sessions) ===

struct SenderKeyStoreState {
    incarnation: StoreIncarnation,
    // `Arc`-wrapped so a warm `get_sender_key` (the per-send peek reads and the
    // per-decrypt load) bumps a refcount instead of deep-cloning the record's
    // `VecDeque<SenderKeyState>` with up to `MAX_MESSAGE_KEYS` message keys each.
    cache: UserIndexedCache<Option<Arc<SenderKeyRecord>>>,
    dirty: HashSet<Arc<str>>,
    /// Chains whose outbound iteration lease was raised but not yet persisted;
    /// the send path must flush before the wire while any entry is here.
    /// Decrypt-side dirtiness deliberately does NOT enter this set (it
    /// re-derives forward),
    /// so unrelated group receives never force a sync flush onto a DM send.
    wire_gate_pending: PendingWireGate<SENDER_KEY_WIRE_GATE>,
    /// Distributions created for a new outbound chain but not yet returned by
    /// a successful encryption call. A failed durability gate leaves the
    /// distribution here so a retry cannot emit ciphertext for an
    /// undistributed key.
    pending_distributions: HashMap<Arc<str>, Arc<[u8]>>,
}

impl SenderKeyStoreState {
    fn collect_flush_records(
        &self,
    ) -> Result<FlushRecords<bytes::Bytes, SenderKeyRecord>, SignalCacheFlushError> {
        let mut batch = Vec::with_capacity(self.dirty.len());
        let mut versions = Vec::with_capacity(self.dirty.len());
        let mut deleted = Vec::new();
        for address in &self.dirty {
            match self.cache.get(address.as_ref()) {
                Some(Some(record)) => {
                    let bytes = record
                        .serialize_for_store(&self.incarnation)
                        .map_err(|error| SignalCacheFlushError::SenderKeySerialization {
                            address: Arc::clone(address),
                            source: crate::error::BoxedErrorSource::new(error),
                        })?;
                    batch.push((address.clone(), bytes::Bytes::from(bytes)));
                    versions.push((address.clone(), Arc::downgrade(record)));
                }
                Some(None) => deleted.push(address.clone()),
                None => {}
            }
        }
        Ok(FlushRecords {
            batch,
            versions,
            deleted,
        })
    }

    fn new(incarnation: StoreIncarnation, flags: Arc<WireGateFlags>) -> Self {
        Self {
            incarnation,
            cache: UserIndexedCache::new(),
            dirty: HashSet::new(),
            wire_gate_pending: PendingWireGate::new(flags),
            pending_distributions: HashMap::new(),
        }
    }

    fn key_for(&self, address: &str) -> Arc<str> {
        if let Some((existing, _)) = self.cache.get_key_value(address) {
            return existing.clone();
        }
        // The other place this address may already own an `Arc`: a
        // distribution is retained when its durability gate fails, which can
        // happen before the record itself reaches the cache. Reusing that key
        // keeps one allocation per address instead of two, and keeps
        // `memory_stats` from charging a string the store holds twice.
        if let Some((existing, _)) = self.pending_distributions.get_key_value(address) {
            return existing.clone();
        }
        Arc::from(address)
    }

    fn put(&mut self, address: &str, mut record: SenderKeyRecord) {
        let addr = self.key_for(address);
        if record.is_wire_gated() {
            record.clear_wire_gated();
            self.wire_gate_pending.insert(addr.clone());
        }
        self.cache.insert(addr.clone(), Some(Arc::new(record)));
        self.dirty.insert(addr.clone());
    }

    fn delete(&mut self, address: &str) {
        let addr = self.key_for(address);
        self.cache.insert(addr.clone(), None);
        self.dirty.insert(addr.clone());
        self.pending_distributions.remove(address);
    }

    fn clear(&mut self) {
        self.cache.clear();
        self.dirty.clear();
        self.wire_gate_pending.clear();
        self.pending_distributions.clear();
    }

    fn discard(&mut self, incarnation: StoreIncarnation) {
        self.clear();
        self.incarnation = incarnation;
    }

    fn evict_if_needed(&mut self, max_entries: usize) {
        evict_clean_entries(&mut self.cache, &self.dirty, None, max_entries);
    }
}

// === Byte cache for identities ===

struct ByteStoreState {
    /// Cached entries. `None` value = known-absent (negative cache).
    cache: UserIndexedCache<Option<Arc<[u8]>>>,
    dirty: HashSet<Arc<str>>,
    /// Pending deletions. An absent anchor pinned by an in-flight durable
    /// write also sits here, marked in `dirty`: the one combination a plain
    /// deletion never leaves (`delete` clears dirty), so the writer tells
    /// its rollback tombstone from a later explicit deletion, and the
    /// flush's deleted cleanup clears the marker with the tombstone.
    deleted: HashSet<Arc<str>>,
}

impl ByteStoreState {
    fn collect_flush_records(
        &self,
    ) -> Result<FlushRecords<IdentityKeyBytes, [u8]>, SignalCacheFlushError> {
        let mut batch = Vec::with_capacity(self.dirty.len());
        let mut versions = Vec::with_capacity(self.dirty.len());
        for address in &self.dirty {
            if let Some(Some(data)) = self.cache.get(address.as_ref()) {
                let key = IdentityKeyBytes::from_bytes(data.as_ref().try_into().map_err(|_| {
                    SignalCacheFlushError::InvalidIdentity {
                        address: Arc::clone(address),
                        length: data.len(),
                    }
                })?);
                batch.push((address.clone(), key));
                versions.push((address.clone(), Arc::downgrade(data)));
            }
        }
        let deleted = self.deleted.iter().cloned().collect();
        Ok(FlushRecords {
            batch,
            versions,
            deleted,
        })
    }

    fn new() -> Self {
        Self {
            cache: UserIndexedCache::new(),
            dirty: HashSet::new(),
            deleted: HashSet::new(),
        }
    }

    /// Reuse the existing Arc<str> key if the address is already in the cache.
    fn key_for(&self, address: &str) -> Arc<str> {
        match self.cache.get_key_value(address) {
            Some((existing, _)) => existing.clone(),
            None => Arc::from(address),
        }
    }

    /// Insert data, skipping if bytes are identical (avoids redundant dirty marks).
    /// Use for stores where data rarely changes (identities).
    fn put_dedup(&mut self, address: &str, data: &[u8]) {
        if let Some(Some(existing)) = self.cache.get(address)
            && existing.as_ref() == data
        {
            return;
        }
        self.put(address, data);
    }

    /// Insert data unconditionally. Use for stores where data changes every
    /// message (sender keys) — the byte comparison would always fail.
    fn put(&mut self, address: &str, data: &[u8]) {
        let addr = self.key_for(address);
        self.cache.insert(addr.clone(), Some(Arc::from(data)));
        self.dirty.insert(addr.clone());
        self.deleted.remove(&addr);
    }

    /// Mark an entry as deleted (negative-cached).
    fn delete(&mut self, address: &str) {
        let addr = self.key_for(address);
        self.cache.insert(addr.clone(), None);
        self.deleted.insert(addr.clone());
        self.dirty.remove(&addr);
    }

    fn clear(&mut self) {
        self.cache.clear();
        self.dirty.clear();
        self.deleted.clear();
    }

    fn pinned_absent_contains(&self, address: &str) -> bool {
        self.deleted.contains(address)
            && self.dirty.contains(address)
            && self.cache.get(address).is_some_and(|value| value.is_none())
    }

    fn pin_absent(&mut self, addr: Arc<str>) {
        self.dirty.insert(addr);
    }

    fn evict_if_needed(&mut self, max_entries: usize) {
        evict_clean_entries(
            &mut self.cache,
            &self.dirty,
            Some(&self.deleted),
            max_entries,
        );
    }
}

impl Default for SignalStoreCache {
    fn default() -> Self {
        Self::new()
    }
}

/// Everything the pinned backend write needs beyond the flush guard.
struct PinnedIdentityWrite {
    backend: Arc<dyn SignalStore>,
    address: ProtocolAddress,
    identity: IdentityKey,
    publication_address: ProtocolAddress,
    generation: u64,
    bytes: IdentityKeyBytes,
    previous: Option<Arc<[u8]>>,
    change: IdentityChange,
}

impl SignalStoreCache {
    pub fn new() -> Self {
        Self::with_max_entries(DEFAULT_MAX_CACHE_ENTRIES)
    }

    pub fn with_max_entries(max_entries: usize) -> Self {
        Self::with_max_entries_and_incarnation(max_entries, new_store_incarnation())
    }

    fn with_max_entries_and_incarnation(max_entries: usize, incarnation: StoreIncarnation) -> Self {
        let wire_gates = Arc::new([AtomicBool::new(false), AtomicBool::new(false)]);
        let sessions = SessionStoreState::new(incarnation, wire_gates.clone());
        let sender_keys = SenderKeyStoreState::new(incarnation, wire_gates.clone());
        Self {
            flush_lock: Mutex::new(()),
            wire_gates,
            sessions: Mutex::new(sessions),
            session_recovery_generation: AtomicU64::new(0),
            has_pending_session_restores: AtomicBool::new(false),
            pending_session_restores: SyncMutex::new(Vec::new()),
            identities: Mutex::new(ByteStoreState::new()),
            identity_continuity: IdentityContinuity::default(),
            pq_identity_changes: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            sender_keys: Mutex::new(sender_keys),
            has_pending_sender_key_distributions: AtomicBool::new(false),
            sender_key_locks: Mutex::new(HashMap::new()),
            max_entries,
        }
    }

    pub fn pq_identity_changes_if_initialized(&self) -> Option<Arc<PqIdentityChanges>> {
        let ptr = self.pq_identity_changes.load(Ordering::Acquire);
        if ptr.is_null() {
            None
        } else {
            // SAFETY: the pointer comes from Arc::into_raw below and stays
            // valid while the cache lives; the stored strong reference is
            // reclaimed in Drop, and clones keep the allocation alive past it.
            let tracker = std::mem::ManuallyDrop::new(unsafe { Arc::from_raw(ptr) });
            Some(Arc::clone(&tracker))
        }
    }

    pub fn pq_identity_changes(&self) -> Arc<PqIdentityChanges> {
        if let Some(tracker) = self.pq_identity_changes_if_initialized() {
            return tracker;
        }
        // The eviction target is soft, including zero. Pending identity
        // changes need recovery capacity independently of clean cache entries.
        let limit = self.max_entries.max(DEFAULT_MAX_CACHE_ENTRIES);
        let tracker = Arc::new(PqIdentityChanges::new(
            NonZeroUsize::new(limit).expect("cache limit is nonzero"),
        ));
        let raw = Arc::into_raw(tracker.clone()) as *mut PqIdentityChanges;
        match self.pq_identity_changes.compare_exchange(
            std::ptr::null_mut(),
            raw,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => tracker,
            Err(existing) => {
                // Reclaim our leaked strong reference; the winner stays
                // published for the cache Drop to reclaim.
                drop(unsafe { Arc::from_raw(raw) });
                // SAFETY: `existing` was published by a racing initializer
                // the same way ours was, and outlives the cache.
                let winner = std::mem::ManuallyDrop::new(unsafe { Arc::from_raw(existing) });
                Arc::clone(&winner)
            }
        }
    }

    /// Sizes the session table so that, even at the eviction high watermark,
    /// it is at most half full. When churn tombstones use up its free slots,
    /// hashbrown then rehashes in place instead of doubling the table. Whether
    /// and when that doubling happens depends on where removals leave
    /// tombstones, i.e. on the per-process `RandomState` seed, so a churn
    /// benchmark that allows it reports a seed-dependent heap peak.
    #[cfg(feature = "bench-internals")]
    pub fn reserve_sessions_for_churn(&self) {
        let mut state = self
            .sessions
            .try_lock()
            .expect("sessions lock is free during benchmark setup");
        let peak = high_watermark(self.max_entries).saturating_add(1);
        state.cache.map.reserve(peak.saturating_mul(2));
    }

    fn pending_session_restores(&self) -> SyncMutexGuard<'_, Vec<PendingSessionRestore>> {
        self.pending_session_restores
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn drain_session_restores(&self, state: &mut SessionStoreState) {
        if !self.has_pending_session_restores.load(Ordering::Acquire) {
            return;
        }
        let mut pending = self.pending_session_restores();
        for PendingSessionRestore {
            address,
            record,
            checkout,
            had_session,
            completion,
            consumed_prekey,
            consumed_kyber,
        } in pending.drain(..)
        {
            let key = if checkout.generation() == state.checkout_generation
                && let Some((
                    key,
                    SessionEntry::CheckedOut {
                        had_session: was_present,
                        token,
                        ..
                    },
                )) = state.cache.get_key_value(address.as_ref())
                && *was_present == had_session
                && *token == checkout.token()
            {
                Some(key.clone())
            } else {
                None
            };
            let restored = key.is_some();
            match (key, record) {
                (Some(key), Some(record)) => {
                    if let Some(id) = consumed_prekey {
                        state
                            .removed_prekeys
                            .insert(ConsumedPrekey::Classic(id), address.clone());
                    }
                    if let Some(id) = consumed_kyber {
                        state
                            .removed_prekeys
                            .insert(ConsumedPrekey::Kyber(id), address.clone());
                    }
                    state.put_with_key(key, record);
                }
                (Some(key), None) => {
                    state.cache.insert(key, SessionEntry::Absent);
                }
                (None, _) => {}
            }
            if let Some(completion) = completion {
                completion.store(restored, Ordering::Release);
            }
        }
        self.has_pending_session_restores
            .store(false, Ordering::Release);
        state.evict_if_needed(self.max_entries);
    }

    async fn lock_sessions(&self) -> async_lock::MutexGuard<'_, SessionStoreState> {
        let mut state = self.sessions.lock().await;
        self.drain_session_restores(&mut state);
        state
    }

    fn try_lock_sessions(&self) -> Option<async_lock::MutexGuard<'_, SessionStoreState>> {
        let mut state = self.sessions.try_lock()?;
        self.drain_session_restores(&mut state);
        Some(state)
    }

    /// A cancelled owner must return its record without awaiting the contested cache lock.
    #[doc(hidden)]
    pub fn restore_session_from_checkout(
        &self,
        address: &ProtocolAddress,
        record: SessionRecord,
        checkout: SessionCheckoutKey,
        had_session: bool,
    ) -> SessionCheckoutStoreResult {
        self.restore_session_with_consumed_prekey(address, record, checkout, had_session, None)
    }

    #[doc(hidden)]
    pub fn restore_session_with_consumed_prekey(
        &self,
        address: &ProtocolAddress,
        record: SessionRecord,
        checkout: SessionCheckoutKey,
        had_session: bool,
        consumed_prekey: Option<u32>,
    ) -> SessionCheckoutStoreResult {
        self.restore_session_with_consumed_prekeys(
            address,
            record,
            checkout,
            had_session,
            consumed_prekey,
            None,
        )
    }

    #[doc(hidden)]
    pub fn restore_session_with_consumed_prekeys(
        &self,
        address: &ProtocolAddress,
        record: SessionRecord,
        checkout: SessionCheckoutKey,
        had_session: bool,
        consumed_prekey: Option<u32>,
        consumed_kyber: Option<u32>,
    ) -> SessionCheckoutStoreResult {
        if checkout.generation() != self.session_recovery_generation.load(Ordering::Acquire) {
            return SessionCheckoutStoreResult::Rejected;
        }
        if let Some(mut state) = self.try_lock_sessions() {
            if checkout.generation() != self.session_recovery_generation.load(Ordering::Acquire)
                || checkout.generation() != state.checkout_generation
            {
                return SessionCheckoutStoreResult::Rejected;
            }
            let Some((
                key,
                SessionEntry::CheckedOut {
                    had_session: was_present,
                    token,
                    ..
                },
            )) = state.cache.get_key_value(address.as_str())
            else {
                return SessionCheckoutStoreResult::Rejected;
            };
            if *was_present != had_session || *token != checkout.token() {
                return SessionCheckoutStoreResult::Rejected;
            }
            let key = key.clone();
            if let Some(id) = consumed_prekey {
                // A fresh Arc distinguishes reconsumption from an older flush
                // snapshot even when the logical address is unchanged.
                state
                    .removed_prekeys
                    .insert(ConsumedPrekey::Classic(id), Arc::from(address.as_str()));
            }
            if let Some(id) = consumed_kyber {
                state
                    .removed_prekeys
                    .insert(ConsumedPrekey::Kyber(id), Arc::from(address.as_str()));
            }
            state.put_with_key(key, record);
            state.evict_if_needed(self.max_entries);
            return SessionCheckoutStoreResult::Stored;
        }

        let mut pending = self.pending_session_restores();
        if checkout.generation() != self.session_recovery_generation.load(Ordering::Acquire) {
            return SessionCheckoutStoreResult::Rejected;
        }
        let completion = Arc::new(AtomicBool::new(false));
        pending.push(PendingSessionRestore {
            address: Arc::from(address.as_str()),
            record: Some(record),
            checkout,
            had_session,
            completion: Some(completion.clone()),
            consumed_prekey,
            consumed_kyber,
        });
        self.has_pending_session_restores
            .store(true, Ordering::Release);
        SessionCheckoutStoreResult::Pending(completion)
    }

    /// An empty checkout must release its pinned cache slot even when dropped.
    #[doc(hidden)]
    pub fn cancel_session_checkout(&self, address: &ProtocolAddress, checkout: SessionCheckoutKey) {
        if checkout.generation() != self.session_recovery_generation.load(Ordering::Acquire) {
            return;
        }
        let Some(mut state) = self.try_lock_sessions() else {
            let mut pending = self.pending_session_restores();
            if checkout.generation() == self.session_recovery_generation.load(Ordering::Acquire) {
                pending.push(PendingSessionRestore {
                    address: Arc::from(address.as_str()),
                    record: None,
                    checkout,
                    had_session: false,
                    completion: None,
                    consumed_prekey: None,
                    consumed_kyber: None,
                });
                self.has_pending_session_restores
                    .store(true, Ordering::Release);
            }
            return;
        };
        let key = if checkout.generation()
            == self.session_recovery_generation.load(Ordering::Acquire)
            && checkout.generation() == state.checkout_generation
            && let Some((
                key,
                SessionEntry::CheckedOut {
                    had_session: false,
                    token,
                    ..
                },
            )) = state.cache.get_key_value(address.as_str())
            && *token == checkout.token()
        {
            Some(key.clone())
        } else {
            None
        };
        if let Some(key) = key {
            state.cache.insert(key, SessionEntry::Absent);
            state.evict_if_needed(self.max_entries);
        }
    }

    /// A queued commit drives its own restore; cancellation may leave it for the next cache access.
    #[doc(hidden)]
    pub async fn complete_session_checkout(&self) {
        drop(self.lock_sessions().await);
    }

    /// Model a flush followed by a capacity eviction or `clear_after_flush`:
    /// the chain becomes clean and then leaves the cache outright.
    #[cfg(test)]
    async fn drop_clean_sender_key_for_test(&self, cache_key: &str) {
        let mut state = self.sender_keys.lock().await;
        state.dirty.remove(cache_key);
        state.wire_gate_pending.remove(cache_key);
        state.cache.remove(cache_key);
    }

    /// The session-store twin of [`Self::drop_clean_sender_key_for_test`].
    #[cfg(test)]
    async fn drop_clean_session_for_test(&self, address: &str) {
        let mut state = self.lock_sessions().await;
        state.dirty.remove(address);
        state.deleted.remove(address);
        state.reservation_pending.remove(address);
        state.cache.remove(address);
    }

    /// The identity-store twin of [`Self::drop_clean_sender_key_for_test`].
    #[cfg(test)]
    async fn drop_clean_identity_for_test(&self, address: &str) {
        let mut state = self.identities.lock().await;
        state.dirty.remove(address);
        state.deleted.remove(address);
        state.cache.remove(address);
    }

    /// Whether any session or identity is known for `user` (across device ids),
    /// checking the in-memory cache first, then the durable backend. Lets a
    /// caller skip a per-device migration scan for a user we've never had Signal
    /// state with. Conservative on the cache side: any matching key counts
    /// (even a stale/checked-out marker), so it never reports "none" when state
    /// might exist.
    pub async fn has_state_for_user(
        &self,
        user: &str,
        backend: &dyn SignalStore,
    ) -> crate::store::error::Result<bool> {
        if self.lock_sessions().await.cache.has_user(user) {
            return Ok(true);
        }
        if self.identities.lock().await.cache.has_user(user) {
            return Ok(true);
        }
        backend.has_signal_state_for_user(user).await
    }

    /// Collect cached history before reading durable history, so a concurrent
    /// flush/eviction cannot hide an address from both sources. Addresses may
    /// repeat across sources; recovery folds them into unique device IDs.
    pub async fn signal_addresses_for_user(
        &self,
        user: &str,
        backend: &dyn SignalStore,
    ) -> crate::store::error::Result<Vec<Arc<str>>> {
        let mut addresses = Vec::new();
        addresses.extend(
            self.lock_sessions()
                .await
                .cache
                .iter()
                .filter(|(address, _)| protocol_address_matches_user(address, user))
                .map(|(address, _)| Arc::clone(address)),
        );
        addresses.extend(
            self.identities
                .lock()
                .await
                .cache
                .iter()
                .filter(|(address, _)| protocol_address_matches_user(address, user))
                .map(|(address, _)| Arc::clone(address)),
        );
        addresses.extend(backend.get_signal_addresses_for_user(user).await?);
        Ok(addresses)
    }

    /// Whether this user's pairwise session or identity writes still need a
    /// durability retry. Migration uses this after a failed flush, when the
    /// cache already reflects the move and a second pass makes no new changes.
    pub async fn has_pending_pairwise_writes_for_user(&self, user: &str) -> bool {
        {
            let state = self.lock_sessions().await;
            if state
                .dirty
                .iter()
                .chain(&state.deleted)
                .any(|address| protocol_address_matches_user(address, user))
            {
                return true;
            }
        }
        let state = self.identities.lock().await;
        state
            .dirty
            .iter()
            .chain(&state.deleted)
            .any(|address| protocol_address_matches_user(address, user))
    }

    // === Sessions (object cache — serialize only during flush) ===

    /// Decode a stored session, quarantining a blob this build cannot read.
    ///
    /// Deserialization is a pure function of the bytes, so a row that fails
    /// once fails identically forever — and it fails on *every* path that must
    /// load the address, including the decrypt of the peer's next pre-key
    /// message and the retry repair, which are precisely the paths that would
    /// otherwise replace it. Propagating the error therefore strands the
    /// address until an operator deletes the row by hand. Reporting it as
    /// absent instead lets the ordinary no-session recovery fetch a pre-key
    /// bundle and overwrite it. Nothing is lost: a record we cannot decode can
    /// derive no key material, so it cannot repeat a counter either.
    fn decode_stored_session(
        key: &str,
        bytes: &[u8],
        incarnation: &StoreIncarnation,
    ) -> Option<SessionRecord> {
        match SessionRecord::deserialize_for_store(bytes, incarnation) {
            Ok(record) => Some(record),
            Err(error) => {
                log::error!(
                    "discarding unreadable session row for addr#{:016x}: {error} — recovering with a fresh session",
                    wacore_binary::jid::observe_token(key)
                );
                crate::telemetry::session_record_quarantined();
                None
            }
        }
    }

    /// Takes ownership of the cached session, leaving a `CheckedOut` marker.
    /// Callers must return the record with [`put_session`](Self::put_session) after use.
    pub async fn get_session(
        &self,
        address: &ProtocolAddress,
        backend: &dyn SignalStore,
    ) -> Result<Option<SessionRecord>, SessionCheckoutError> {
        let (record, checkout) = self.checkout_session(address, backend).await?;
        if record.is_none() {
            self.cancel_session_checkout(address, checkout);
        }
        Ok(record)
    }

    /// The checkout key rejects stale owners and owners from before a lossy reset.
    #[doc(hidden)]
    pub async fn checkout_session(
        &self,
        address: &ProtocolAddress,
        backend: &dyn SignalStore,
    ) -> Result<(Option<SessionRecord>, SessionCheckoutKey), SessionCheckoutError> {
        self.complete_pending_discard().await;
        let key = address.as_str();
        for _ in 0..UNLOCKED_COLD_READ_ATTEMPTS {
            let (incarnation, since) = {
                let mut state = self.lock_sessions().await;
                match state.checkout(key) {
                    CachedSessionCheckout::Present(record, checkout) => {
                        return Ok((Some(record), checkout));
                    }
                    CachedSessionCheckout::Absent(checkout) => return Ok((None, checkout)),
                    CachedSessionCheckout::Busy => {
                        return Err(SessionCheckoutError::AlreadyCheckedOut);
                    }
                    CachedSessionCheckout::Missing(_) => {}
                }
                (state.incarnation, state.cache.removal_seq())
            };
            // Backend I/O outside the lock
            let backend_result = backend.get_session(key).await?;
            let mut state = self.lock_sessions().await;
            let checkout = match state.checkout(key) {
                CachedSessionCheckout::Present(record, checkout) => {
                    return Ok((Some(record), checkout));
                }
                CachedSessionCheckout::Absent(checkout) => return Ok((None, checkout)),
                CachedSessionCheckout::Busy => return Err(SessionCheckoutError::AlreadyCheckedOut),
                CachedSessionCheckout::Missing(checkout) => checkout,
            };
            // See `UserIndexedCache::removal_seq`: absence alone cannot rule
            // out a newer record written and dropped behind us, whose chain
            // index this checkout would then rewind past.
            if state.incarnation != incarnation || state.cache.removed_since(key, since) {
                continue;
            }
            return Ok(self.checkout_loaded_session(
                &mut state,
                key,
                backend_result.as_deref(),
                checkout,
            ));
        }

        // Repeatedly raced. Read under the lock, which cannot be raced at all.
        let mut state = self.lock_sessions().await;
        let checkout = match state.checkout(key) {
            CachedSessionCheckout::Present(record, checkout) => {
                return Ok((Some(record), checkout));
            }
            CachedSessionCheckout::Absent(checkout) => return Ok((None, checkout)),
            CachedSessionCheckout::Busy => return Err(SessionCheckoutError::AlreadyCheckedOut),
            CachedSessionCheckout::Missing(checkout) => checkout,
        };
        let backend_result = backend.get_session(key).await?;
        Ok(self.checkout_loaded_session(&mut state, key, backend_result.as_deref(), checkout))
    }

    /// Decode what a cold checkout fetched and leave the address checked out by it.
    fn checkout_loaded_session(
        &self,
        state: &mut SessionStoreState,
        key: &str,
        bytes: Option<&[u8]>,
        checkout: SessionCheckoutKey,
    ) -> (Option<SessionRecord>, SessionCheckoutKey) {
        let record =
            bytes.and_then(|bytes| Self::decode_stored_session(key, bytes, &state.incarnation));
        state.cache.insert(
            Arc::from(key),
            SessionEntry::CheckedOut {
                had_session: record.is_some(),
                token: checkout.token(),
                wire_snapshot: None,
            },
        );
        state.evict_if_needed(self.max_entries);
        (record, checkout)
    }

    /// A warm checkout avoids the device lock and boxed async store future.
    #[doc(hidden)]
    pub fn try_checkout_session(
        &self,
        address: &ProtocolAddress,
    ) -> Option<Result<(Option<SessionRecord>, SessionCheckoutKey), SessionCheckoutError>> {
        let mut state = self.try_lock_sessions()?;
        if state.checkout_generation != self.session_recovery_generation.load(Ordering::Acquire) {
            return None;
        }
        match state.checkout(address.as_str()) {
            CachedSessionCheckout::Present(record, checkout) => Some(Ok((Some(record), checkout))),
            CachedSessionCheckout::Absent(checkout) => Some(Ok((None, checkout))),
            CachedSessionCheckout::Busy => Some(Err(SessionCheckoutError::AlreadyCheckedOut)),
            CachedSessionCheckout::Missing(_) => None,
        }
    }

    /// Non-destructive read. Clones the session without removing it from
    /// cache. Use for inspection-only paths (retry, LID migration checks).
    pub async fn peek_session(
        &self,
        address: &ProtocolAddress,
        backend: &dyn SignalStore,
    ) -> crate::store::error::Result<Option<Arc<SessionRecord>>> {
        let key = address.as_str();
        for _ in 0..UNLOCKED_COLD_READ_ATTEMPTS {
            let (incarnation, since) = {
                let state = self.lock_sessions().await;
                if let Some(entry) = state.cache.get(key) {
                    return match entry {
                        SessionEntry::Present(record) => Ok(Some(record.clone())),
                        SessionEntry::Absent | SessionEntry::CheckedOut { .. } => Ok(None),
                    };
                }
                (state.incarnation, state.cache.removal_seq())
            };
            // Backend I/O outside the lock
            let backend_result = backend.get_session(key).await?;
            let mut state = self.lock_sessions().await;
            if let Some(entry) = state.cache.get(key) {
                return match entry {
                    SessionEntry::Present(record) => Ok(Some(record.clone())),
                    SessionEntry::Absent | SessionEntry::CheckedOut { .. } => Ok(None),
                };
            }
            // Same stamp as the checkout above (`UserIndexedCache::removal_seq`):
            // a stale record cached here is what the next checkout hands over.
            if state.incarnation != incarnation || state.cache.removed_since(key, since) {
                continue;
            }
            return Ok(self.install_loaded_session(&mut state, key, backend_result.as_deref()));
        }

        // Repeatedly raced. Read under the lock, which cannot be raced at all.
        let mut state = self.lock_sessions().await;
        if let Some(entry) = state.cache.get(key) {
            return match entry {
                SessionEntry::Present(record) => Ok(Some(record.clone())),
                SessionEntry::Absent | SessionEntry::CheckedOut { .. } => Ok(None),
            };
        }
        let backend_result = backend.get_session(key).await?;
        Ok(self.install_loaded_session(&mut state, key, backend_result.as_deref()))
    }

    /// Decode what a cold read fetched and cache it, positively or negatively.
    fn install_loaded_session(
        &self,
        state: &mut SessionStoreState,
        key: &str,
        bytes: Option<&[u8]>,
    ) -> Option<Arc<SessionRecord>> {
        let record = bytes
            .and_then(|bytes| Self::decode_stored_session(key, bytes, &state.incarnation))
            .map(Arc::new);
        let entry = match &record {
            Some(record) => SessionEntry::Present(record.clone()),
            None => SessionEntry::Absent,
        };
        state.cache.insert(Arc::from(key), entry);
        state.evict_if_needed(self.max_entries);
        record
    }

    pub async fn put_session(&self, address: &ProtocolAddress, record: SessionRecord) {
        let mut state = self.lock_sessions().await;
        state.put(address.as_str(), record);
        state.evict_if_needed(self.max_entries);
    }

    /// Non-blocking [`Self::put_session`]: completes synchronously when the
    /// sessions lock is free. Returns the record back on contention (e.g. a
    /// flush commit in progress) so the caller can take the async path
    /// without cloning.
    // Err carries the record by value on purpose: boxing it would add the
    // very allocation this fast path exists to avoid.
    #[allow(clippy::result_large_err)]
    pub fn try_put_session(
        &self,
        address: &ProtocolAddress,
        record: SessionRecord,
    ) -> Result<(), SessionRecord> {
        match self.try_lock_sessions() {
            Some(mut state) => {
                state.put(address.as_str(), record);
                state.evict_if_needed(self.max_entries);
                Ok(())
            }
            None => Err(record),
        }
    }

    /// Non-blocking [`Self::has_session`] restricted to what the cache already
    /// knows: `Some` only when the lock is free AND the entry is cached;
    /// `None` sends the caller to the async path (backend consult).
    pub fn try_has_session(&self, address: &ProtocolAddress) -> Option<bool> {
        if self.pq_retirement_pending(address) {
            return Some(false);
        }
        let state = self.try_lock_sessions()?;
        state.cache.get(address.as_str()).map(SessionEntry::exists)
    }

    /// Whether a stale PQ retirement for `address` is still owed. While it
    /// is, the session must not be selected for encryption: the retained
    /// intent is retried by the PQ ensure pass before selection.
    fn pq_retirement_pending(&self, address: &ProtocolAddress) -> bool {
        self.pq_identity_changes_if_initialized()
            .is_some_and(|tracker| tracker.pending_retirement(address).is_some())
    }

    pub async fn delete_session(&self, address: &ProtocolAddress) {
        let mut state = self.lock_sessions().await;
        state.delete(address.as_str());
    }

    /// Move a checked-out session to another address under one sessions-lock
    /// acquisition, destination put and donor delete together. `admit`
    /// runs synchronously after that lock is held; the guard it returns
    /// is held until the mutation lands, so admission and mutation
    /// cannot straddle whatever the guard fences (a paired-identity
    /// publication, for the cold-LID caller). A caller that retired
    /// while waiting for the lock changes nothing and the donor
    /// checkout is restored in place. Dropping the future before the
    /// move lands restores the checkout the same way.
    /// Synchronous constructor: the restore guard is built before
    /// the future exists, so dropping the future before its first
    /// poll restores the checkout exactly like dropping it mid-wait.
    #[doc(hidden)]
    pub fn move_checked_out_session_guarded<'a, G>(
        &'a self,
        from: &'a ProtocolAddress,
        to: &'a ProtocolAddress,
        record: SessionRecord,
        checkout: SessionCheckoutKey,
        admit: impl FnOnce() -> Option<G> + 'a,
    ) -> impl Future<Output = bool> + 'a {
        let mut held = CheckedOutSessionRestore {
            cache: self,
            address: from,
            record: Some(record),
            checkout,
        };
        async move {
            let mut state = self.lock_sessions().await;
            let ownership_current = checkout.generation()
                == self.session_recovery_generation.load(Ordering::Acquire)
                && checkout.generation() == state.checkout_generation
                && matches!(
                    state.cache.get(from.as_str()),
                    Some(SessionEntry::CheckedOut {
                        had_session: true,
                        token,
                        ..
                    }) if *token == checkout.token()
                );
            if !ownership_current {
                drop(held.record.take());
                return false;
            }
            let admission = admit();
            let valid = admission.is_some();
            if !valid || from == to {
                let record = held
                    .record
                    .take()
                    .expect("guarded move holds the record until it lands or restores");
                let donor_key = state
                    .cache
                    .get_key_value(from.as_str())
                    .map(|(key, _)| key.clone());
                match donor_key {
                    Some(key) => state.put_with_key(key, record),
                    None => drop(record),
                }
                state.evict_if_needed(self.max_entries);
                return valid && from == to;
            }
            let record = held
                .record
                .take()
                .expect("guarded move holds the record until it lands");
            // A pending counter reservation is keyed by address, not
            // carried on the record after its first put. Transfer
            // the marker to the destination under this same lock so
            // a send to the new address still flushes synchronously
            // until the destination write is durable; the donor
            // marker stays until its tombstone lands.
            let reservation_pending = state.reservation_pending.contains(from.as_str());
            state.put(to.as_str(), record);
            if reservation_pending {
                let destination = state.key_for(to.as_str());
                state.reservation_pending.insert(destination);
            }
            state.delete(from.as_str());
            state.evict_if_needed(self.max_entries);
            drop(admission);
            true
        }
    }

    /// Non-destructive existence check; an empty checkout remains absent.
    ///
    /// A cold probe reads and decodes the row rather than asking the backend
    /// whether it exists. Row existence alone would report a quarantined
    /// session as present, and this is the probe that decides whether a send
    /// fetches a pre-key bundle: answering `true` for a row that
    /// [`Self::checkout_session`] will then discard skips the recovery, and the
    /// send fails or silently drops that recipient from the fan-out. The decode
    /// is not wasted work either, since the record it produces is cached for
    /// the checkout that follows.
    pub async fn has_session(
        &self,
        address: &ProtocolAddress,
        backend: &dyn SignalStore,
    ) -> crate::store::error::Result<bool> {
        if self.pq_retirement_pending(address) {
            return Ok(false);
        }
        let key = address.as_str();
        for _ in 0..UNLOCKED_COLD_READ_ATTEMPTS {
            let (incarnation, since) = {
                let state = self.lock_sessions().await;
                if let Some(entry) = state.cache.get(key) {
                    return Ok(entry.exists());
                }
                (state.incarnation, state.cache.removal_seq())
            };
            // Backend I/O outside the lock
            let backend_result = backend.get_session(key).await?;
            let mut state = self.lock_sessions().await;
            if let Some(entry) = state.cache.get(key) {
                return Ok(entry.exists());
            }
            // The probe caches the record it decoded, so `peek_session`'s
            // reasoning applies; a negative answer over a session that now
            // exists is the other direction, and replaces a live session.
            if state.incarnation != incarnation || state.cache.removed_since(key, since) {
                continue;
            }
            return Ok(self
                .install_loaded_session(&mut state, key, backend_result.as_deref())
                .is_some());
        }

        // Repeatedly raced. Read under the lock, which cannot be raced at all.
        let mut state = self.lock_sessions().await;
        if let Some(entry) = state.cache.get(key) {
            return Ok(entry.exists());
        }
        let backend_result = backend.get_session(key).await?;
        Ok(self
            .install_loaded_session(&mut state, key, backend_result.as_deref())
            .is_some())
    }

    /// Fault a send's candidate session addresses into the cache in one backend
    /// round-trip instead of one per cold device.
    ///
    /// Only addresses the cache does not already know are read; a warm send
    /// therefore pays a lock scan and no backend call at all. Each row installs
    /// exactly as a cold [`Self::checkout_session`] would have left it —
    /// positively, or negatively when the backend has no row (or this build
    /// cannot decode it) — so a later checkout or probe answers from cache.
    /// An entry that appeared while the batch was in flight is never clobbered:
    /// it is newer than anything the batch could have read.
    pub async fn prefetch_sessions(
        &self,
        addresses: &[ProtocolAddress],
        backend: &dyn SignalStore,
    ) -> crate::store::error::Result<()> {
        let (missing, since) = {
            let state = self.lock_sessions().await;
            let mut missing = Vec::new();
            for address in addresses {
                let key = address.as_str();
                if state.cache.get(key).is_none() {
                    missing.push(state.key_for(key));
                }
            }
            (missing, state.cache.removal_seq())
        };
        if missing.is_empty() {
            return Ok(());
        }
        // Backend I/O outside the lock, like every other cold path.
        let loaded = backend.get_sessions_batch(&missing).await?;
        let aligned = loaded.len() == missing.len()
            && missing.windows(2).all(|keys| keys[0] < keys[1])
            && loaded
                .iter()
                .zip(&missing)
                .all(|((address, _), key)| address == key);
        let by_address = (!aligned).then(|| {
            loaded
                .iter()
                .map(|(address, record)| (address.as_ref(), record.as_ref()))
                .collect::<HashMap<_, _>>()
        });
        let mut state = self.lock_sessions().await;
        for (index, key) in missing.into_iter().enumerate() {
            // Raced with a concurrent install, checkout or eviction: keep the
            // newer entry, or skip a key whose newer write was dropped behind
            // us, rather than rewinding it with the batch's older read. This is
            // the multi-key form of the stamp `checkout_session` re-checks.
            if state.cache.get(key.as_ref()).is_some()
                || state.cache.removed_since(key.as_ref(), since)
            {
                continue;
            }
            // Decoded against the current incarnation, which may have bumped
            // while the batch was in flight; the rows are still the backend's
            // truth either way.
            let bytes = match &by_address {
                Some(rows) => rows.get(key.as_ref()).copied(),
                None => Some(loaded[index].1.as_ref()),
            };
            let record = bytes
                .and_then(|bytes| Self::decode_stored_session(&key, bytes, &state.incarnation));
            let entry = match record {
                Some(record) => SessionEntry::Present(Arc::new(record)),
                None => SessionEntry::Absent,
            };
            state.cache.insert(key, entry);
        }
        state.evict_if_needed(self.max_entries);
        Ok(())
    }

    // === Identities ===

    fn save_identity_locked(
        &self,
        state: &mut ByteStoreState,
        address: &ProtocolAddress,
        identity: &IdentityKey,
    ) -> Result<IdentityChange, SignalProtocolError> {
        let previous = state.cache.get(address.as_str()).and_then(Option::as_deref);
        let change = Self::identity_change(previous, identity)?;
        let data = identity.public_key().public_key_bytes();
        let _change = self.identity_write_change(state, address, data);
        state.put_dedup(address.as_str(), data);
        state.evict_if_needed(self.max_entries);
        Ok(change)
    }

    fn identity_change(
        previous: Option<&[u8]>,
        identity: &IdentityKey,
    ) -> Result<IdentityChange, SignalProtocolError> {
        Ok(match previous.filter(|bytes| !bytes.is_empty()) {
            None => IdentityChange::NewOrUnchanged,
            Some(bytes) => {
                let previous = IdentityKey::new(
                    PublicKey::from_djb_public_key_bytes(bytes).map_err(|error| {
                        SignalProtocolError::BackendError(
                            "stored record",
                            Box::new(SignalProtocolError::from(error)),
                        )
                    })?,
                );
                if previous == *identity {
                    IdentityChange::NewOrUnchanged
                } else {
                    IdentityChange::ReplacedExistingWithKeys {
                        previous,
                        current: *identity,
                    }
                }
            }
        })
    }

    /// Store a verified account anchor before publishing its PQ session.
    /// The caller holds the ordinary account lock.
    ///
    /// `expected_pq_generation` fences the write against a cache clear: it
    /// is re-checked under `flush_lock`, which the clear also takes before
    /// it bumps the generation, so a clear that finished after the caller
    /// captured its generation cannot leave a durable anchor behind a
    /// discarded session.
    ///
    /// `runtime` detaches the backend write so a cancelled caller cannot
    /// release the flush ordering while the write is still in flight;
    /// without one the write runs inline on the caller.
    pub async fn save_identity_durable(
        self: &Arc<Self>,
        address: &ProtocolAddress,
        identity: &IdentityKey,
        backend: Arc<dyn SignalStore>,
        expected_pq_generation: u64,
        publication_address: &ProtocolAddress,
        runtime: Option<Arc<dyn crate::runtime::Runtime>>,
    ) -> Result<IdentityChange, SignalProtocolError> {
        // Take the detached gate before reading the previous anchor or
        // pinning, and move it into the detached write: a queued writer
        // must never read a newer anchor saved after its caller was
        // cancelled and replace it with the older key it observed. The
        // plain flush lock covers the prelude and the write itself; the
        // detached gate only adds transferable ownership across the spawn.
        let tracker = self.pq_identity_changes();
        let detached_guard = tracker.detached_gate().lock_arc().await;
        let flush_guard = self.flush_lock.lock().await;
        if tracker.generation() != expected_pq_generation {
            return Err(SignalProtocolError::InvalidState(
                "PQ identity publication",
                "identity cache was discarded".into(),
            ));
        }
        let previous = self
            .get_identity(address, &*backend)
            .await
            .map_err(|error| {
                SignalProtocolError::BackendError("load account anchor", Box::new(error))
            })?;
        let change = Self::identity_change(previous.as_deref(), identity)?;
        let key = address.as_str();
        let bytes = IdentityKeyBytes::from_bytes(*identity.public_key().public_key_bytes());
        if previous.as_deref() == Some(bytes.as_bytes().as_slice())
            && !self.identities.lock().await.dirty.contains(key)
        {
            return Ok(change);
        }
        // Pin the previous anchor until the backend acknowledges the write.
        // A present anchor pins dirty; an absent one pins as a rollback
        // deletion (marked in `dirty`) so a flush can process the
        // recovery and `clear_after_flush` can proceed once it lands. A
        // write that committed but reported an error, or a caller cancelled
        // mid-write, then leaves the retry comparing against the old anchor
        // instead of reloading the new one as unchanged.
        {
            let mut state = self.identities.lock().await;
            let pin_matches = match state.cache.get(key) {
                Some(current) => current.as_deref() == previous.as_deref(),
                None => true,
            };
            if pin_matches {
                match &previous {
                    Some(old) => {
                        let addr = state.key_for(key);
                        state.cache.insert(addr.clone(), Some(old.clone()));
                        state.dirty.insert(addr.clone());
                        state.deleted.remove(&addr);
                    }
                    None => {
                        // An explicit deletion already pending reads the
                        // same as the absent anchor we loaded. Only mark
                        // the rollback pin when the pending deletion is
                        // not already an explicit one, or the writer would
                        // relabel that deletion as its own and install the
                        // new key over it on acknowledgment.
                        let explicit_delete =
                            state.deleted.contains(key) && !state.pinned_absent_contains(key);
                        state.delete(key);
                        if !explicit_delete {
                            let addr = state.key_for(key);
                            state.pin_absent(addr);
                        }
                    }
                }
            }
        }
        drop(flush_guard);
        let write = PinnedIdentityWrite {
            backend,
            address: address.clone(),
            identity: *identity,
            publication_address: publication_address.clone(),
            generation: expected_pq_generation,
            bytes,
            previous,
            change,
        };
        if let Some(runtime) = runtime {
            let (tx, rx) = async_channel::bounded(1);
            let cache = Arc::clone(self);
            runtime.spawn_detached(Box::pin(async move {
                let result = cache.write_pinned_identity(detached_guard, write).await;
                let _ = tx.send(result).await;
            }));
            rx.recv().await.map_err(|_| {
                SignalProtocolError::InvalidState(
                    "store account anchor",
                    "detached identity write was dropped".into(),
                )
            })?
        } else {
            self.write_pinned_identity(detached_guard, write).await
        }
    }

    /// The backend write behind [`Self::save_identity_durable`], owning
    /// the detached gate for its whole duration so durable writes for an
    /// address commit in order even when the requesting caller is cancelled.
    async fn write_pinned_identity(
        &self,
        _detached_guard: async_lock::MutexGuardArc<()>,
        write: PinnedIdentityWrite,
    ) -> Result<IdentityChange, SignalProtocolError> {
        let PinnedIdentityWrite {
            backend,
            address,
            identity,
            publication_address,
            generation,
            bytes,
            previous,
            change,
        } = write;
        let _flush_guard = self.flush_lock.lock().await;
        if self.pq_identity_changes().generation() != generation {
            return Err(SignalProtocolError::InvalidState(
                "PQ identity publication",
                "identity cache was discarded".into(),
            ));
        }
        // The prelude released the flush lock before this write reacquired
        // it. A classic save (and its flush) in that gap installs a newer
        // anchor clean; writing the captured identity over it would leave
        // storage permanently behind the cache. Abort instead: the newer
        // anchor stands and a retry re-reads it as previous. A cache miss
        // is not supersession by itself: a flush in the gap can persist
        // the pin and evict it clean, so only a backend value that differs
        // from the captured previous anchor proves a newer save landed.
        let cached = {
            let state = self.identities.lock().await;
            state.cache.get(address.as_str()).cloned()
        };
        let still_pinned = match cached {
            Some(current) => current.as_deref() == previous.as_deref(),
            None => {
                let stored = backend
                    .load_identity(address.as_str())
                    .await
                    .map_err(|error| {
                        SignalProtocolError::BackendError("load account anchor", Box::new(error))
                    })?;
                if stored.as_ref().map(|v| v.as_bytes().as_slice()) != previous.as_deref() {
                    false
                } else {
                    // Storage still holds the captured previous anchor, so
                    // the pin was evicted clean rather than superseded.
                    // Restore it before writing: a concurrent cold read
                    // must hit the pin (or the new value on completion),
                    // never cache the old stored key behind this write.
                    let mut state = self.identities.lock().await;
                    match state.cache.get(address.as_str()) {
                        Some(current) => current.as_deref() == previous.as_deref(),
                        None => {
                            match &previous {
                                Some(old) => {
                                    let addr = state.key_for(address.as_str());
                                    state.cache.insert(addr.clone(), Some(old.clone()));
                                    state.dirty.insert(addr.clone());
                                    state.deleted.remove(&addr);
                                }
                                None => {
                                    state.delete(address.as_str());
                                    let addr = state.key_for(address.as_str());
                                    state.pin_absent(addr);
                                }
                            }
                            true
                        }
                    }
                }
            }
        };
        if !still_pinned {
            return Err(SignalProtocolError::InvalidState(
                "PQ identity publication",
                "identity superseded by a newer save".into(),
            ));
        }
        let key = address.as_str();
        // Retain the change under the publication address before the write
        // starts, so a caller cancelled at any later point (during the
        // write, or after the result was sent but before it resumed) still
        // leaves the retry able to report the replacement. The matching
        // publication removes the entry when it commits.
        if change.is_changed() {
            self.pq_identity_changes().retain_change(
                generation,
                &publication_address,
                identity,
                change,
            );
        }
        let _continuity = change
            .is_changed()
            .then(|| self.identity_address_change(&address));
        backend.put_identity(key, bytes).await.map_err(|error| {
            SignalProtocolError::BackendError("store account anchor", Box::new(error))
        })?;
        let mut state = self.identities.lock().await;
        // Preserve a newer identity an independent save installed while the
        // write was in flight, including its dirty marker for the flush. A
        // deletion tombstone recorded after this write pinned its absent
        // anchor is not the pin: the explicit deletion wins and the flush
        // removes the just-written backend row.
        let tombstone = state.deleted.contains(key) && !state.pinned_absent_contains(key);
        let still_pinned = !tombstone
            && match state.cache.get(key) {
                Some(current) => {
                    current.as_deref() == previous.as_deref()
                        || current.as_deref() == Some(bytes.as_bytes().as_slice())
                }
                None => false,
            };
        if still_pinned {
            state.put_dedup(key, bytes.as_bytes());
            state.dirty.remove(key);
            state.deleted.remove(key);
            state.evict_if_needed(self.max_entries);
        }
        drop(state);
        if change.is_changed() {
            // Refresh the retention under the current generation. A clear
            // that advanced the generation while this write was in flight
            // rejected the caller's checkout, but the anchor already
            // committed; retaining under the new generation keeps the
            // replacement reportable on redelivery.
            let tracker = self.pq_identity_changes();
            tracker.retain_change(tracker.generation(), &publication_address, identity, change);
        }
        Ok(change)
    }

    /// Compare and replace under the same lock, including the reported old key.
    /// A cold lookup or contention leaves the cache untouched for the async path.
    pub fn try_save_identity(
        &self,
        address: &ProtocolAddress,
        identity: &IdentityKey,
    ) -> Option<Result<IdentityChange, SignalProtocolError>> {
        let mut state = self.identities.try_lock()?;
        state.cache.get(address.as_str())?;
        Some(self.save_identity_locked(&mut state, address, identity))
    }

    /// Load cold rows outside the cache lock, then compare and replace under
    /// that lock. Removal stamps prevent a flushed and evicted write from
    /// being mistaken for the old row returned by an in-flight read.
    pub async fn save_identity(
        &self,
        address: &ProtocolAddress,
        identity: &IdentityKey,
        backend: &dyn SignalStore,
    ) -> Result<IdentityChange, SignalProtocolError> {
        let key = address.as_str();
        for _ in 0..UNLOCKED_COLD_READ_ATTEMPTS {
            let since = {
                let mut state = self.identities.lock().await;
                if state.cache.get(key).is_some() {
                    return self.save_identity_locked(&mut state, address, identity);
                }
                state.cache.removal_seq()
            };
            let previous = backend.load_identity(key).await;
            let mut state = self.identities.lock().await;
            if state.cache.get(key).is_some() {
                return self.save_identity_locked(&mut state, address, identity);
            }
            if state.cache.removed_since(key, since) {
                continue;
            }
            let previous = previous.map_err(|error| {
                SignalProtocolError::BackendError("backend get_identity", Box::new(error))
            })?;
            state.cache.insert(
                Arc::from(key),
                previous.map(|key| Arc::from(key.as_bytes().as_slice())),
            );
            return self.save_identity_locked(&mut state, address, identity);
        }
        // Bound retries under repeated removals, as on the cold read path.
        let mut state = self.identities.lock().await;
        if state.cache.get(key).is_none() {
            let previous = backend.load_identity(key).await.map_err(|error| {
                SignalProtocolError::BackendError("backend get_identity", Box::new(error))
            })?;
            state.cache.insert(
                Arc::from(key),
                previous.map(|key| Arc::from(key.as_bytes().as_slice())),
            );
        }
        self.save_identity_locked(&mut state, address, identity)
    }

    pub async fn prefetch_identities(
        &self,
        addresses: &[ProtocolAddress],
        backend: &dyn SignalStore,
    ) -> crate::store::error::Result<()> {
        if addresses.len() < 2 {
            return Ok(());
        }
        let (missing, since) = {
            let state = self.identities.lock().await;
            let missing: Vec<_> = addresses
                .iter()
                .map(ProtocolAddress::as_str)
                .filter(|key| state.cache.get(key).is_none())
                .map(Arc::from)
                .collect();
            (missing, state.cache.removal_seq())
        };
        if missing.len() < 2 {
            return Ok(());
        }
        let Some(loaded) = backend.load_identities_batch(&missing).await? else {
            return Ok(());
        };
        let mut found: HashMap<_, _> = loaded.into_iter().collect();
        // A replacement can be flushed and evicted before the read returns.
        let mut state = self.identities.lock().await;
        for key in missing {
            if state.cache.get(key.as_ref()).is_some() || state.cache.removed_since(&key, since) {
                continue;
            }
            let value = found
                .remove(key.as_ref())
                .map(|key| Arc::from(key.as_bytes().as_slice()));
            state.cache.insert(key, value);
        }
        state.evict_if_needed(self.max_entries);
        Ok(())
    }

    pub async fn get_identity(
        &self,
        address: &ProtocolAddress,
        backend: &dyn SignalStore,
    ) -> crate::store::error::Result<Option<Arc<[u8]>>> {
        let key = address.as_str();
        // Cache check inside scoped lock so concurrent callers don't queue on
        // the mutex during the backend roundtrip. Mirrors get_session/has_session.
        for _ in 0..UNLOCKED_COLD_READ_ATTEMPTS {
            let since = {
                let state = self.identities.lock().await;
                if let Some(cached) = state.cache.get(key) {
                    return Ok(cached.clone());
                }
                // No incarnation to pair with the stamp: identities carry no
                // counters, and this store's lossy reset goes through
                // `UserIndexedCache::clear`, which is an opaque removal.
                state.cache.removal_seq()
            };
            // Backend I/O outside the lock.
            let data = backend.load_identity(key).await?;
            let arc_data = data.map(|key| Arc::from(key.as_bytes().as_slice()));
            let mut state = self.identities.lock().await;
            // Re-check: another task may have populated the cache while we awaited.
            if let Some(cached) = state.cache.get(key) {
                return Ok(cached.clone());
            }
            // See `UserIndexedCache::removal_seq`: caching a superseded
            // identity key hides the peer's change from the next comparison.
            if state.cache.removed_since(key, since) {
                continue;
            }
            state.cache.insert(Arc::from(key), arc_data.clone());
            state.evict_if_needed(self.max_entries);
            return Ok(arc_data);
        }

        // Repeatedly raced. Read under the lock, which cannot be raced at all.
        let mut state = self.identities.lock().await;
        if let Some(cached) = state.cache.get(key) {
            return Ok(cached.clone());
        }
        let arc_data = backend
            .load_identity(key)
            .await?
            .map(|key| Arc::from(key.as_bytes().as_slice()));
        state.cache.insert(Arc::from(key), arc_data.clone());
        state.evict_if_needed(self.max_entries);
        Ok(arc_data)
    }

    /// Establish first-contact trust without replacing a concurrently learned
    /// identity. Persists only that identity, without flushing session state.
    /// Unlike a Signal identity rotation, bootstrap must fail closed
    /// when another key is already known, including in the persisted store.
    pub async fn persist_identity_if_absent_or_equal(
        &self,
        address: &ProtocolAddress,
        data: IdentityKeyBytes,
        backend: &dyn SignalStore,
    ) -> Result<bool, IdentityPersistenceError> {
        self.persist_identity_and_alias_if_absent_or_equal(address, None, data, backend)
            .await
    }

    /// Check both live account anchors inside the same cache/write transaction.
    /// An owned caller must keep this future and alias membership alive until
    /// storage acknowledges, even when its original requester is cancelled.
    pub async fn persist_identity_and_alias_if_absent_or_equal(
        &self,
        address: &ProtocolAddress,
        alias: Option<&ProtocolAddress>,
        data: IdentityKeyBytes,
        backend: &dyn SignalStore,
    ) -> Result<bool, IdentityPersistenceError> {
        self.persist_identity_and_alias_in_epoch(
            address,
            alias,
            data,
            backend,
            self.identity_continuity.primary_snapshot(),
        )
        .await
    }

    /// The token must precede authentication, including its network request.
    pub async fn persist_identity_and_alias_in_epoch(
        &self,
        address: &ProtocolAddress,
        alias: Option<&ProtocolAddress>,
        data: IdentityKeyBytes,
        backend: &dyn SignalStore,
        epoch: Option<u64>,
    ) -> Result<bool, IdentityPersistenceError> {
        self.persist_identity_and_alias_in_epoch_guarded(
            address,
            alias,
            data,
            backend,
            epoch,
            &|| true,
        )
        .await
    }

    /// Guarded form of [`Self::persist_identity_and_alias_in_epoch`]:
    /// `admit` is rechecked after the final awaited identity loads
    /// and before any cache staging or backend write, so a caller
    /// whose originating refresh retired while this write waited on
    /// locks or storage observes `false` with nothing mutated. Once
    /// admission passes, the write proceeds through its storage ACK
    /// exactly as the unguarded form does.
    pub async fn persist_identity_and_alias_in_epoch_guarded(
        &self,
        address: &ProtocolAddress,
        alias: Option<&ProtocolAddress>,
        data: IdentityKeyBytes,
        backend: &dyn SignalStore,
        epoch: Option<u64>,
        admit: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<bool, IdentityPersistenceError> {
        let key = data;
        // Serialize with full flushes so an older snapshot cannot overwrite
        // this write. Persist only this identity: session ratchets may belong
        // to an offline batch whose plaintext is not durable yet.
        let _flush = self.flush_lock.lock().await;
        let mut state = self.identities.lock().await;
        let mut matches = true;
        let mut observed = Vec::with_capacity(2);
        for address in std::iter::once(address).chain(alias) {
            let previous = match state.cache.get(address.as_str()) {
                Some(cached) => cached.clone(),
                None => backend
                    .load_identity(address.as_str())
                    .await?
                    .map(|key| Arc::from(key.as_bytes().as_slice())),
            };
            if previous.as_deref().is_some_and(|known| known.len() != 32) {
                return Err(IdentityPersistenceError::InvalidStoredBootstrapIdentity);
            }
            matches &= previous
                .as_deref()
                .is_none_or(|known| known == data.as_bytes() as &[u8]);
            // Preserve the observed absence/equality for change classification.
            // An uncached first write must not retire another request's epoch.
            observed.push((Arc::from(address.as_str()), previous));
        }
        if !admit() {
            return Ok(false);
        }
        for (address, previous) in observed {
            state.cache.insert(address, previous);
        }
        if !matches
            || !self.identity_continuity.unchanged_primary_for(
                epoch,
                std::iter::once(address)
                    .chain(alias)
                    .map(|address| user_of_protocol_address(address.name())),
            )
        {
            state.evict_if_needed(self.max_entries);
            return Ok(false);
        }
        // Pin the authenticated anchor before storage can commit. Dropping its
        // waiter need not stop a host's write; keep this entry dirty on error
        // or cancellation so another bootstrap cannot authorize a different key
        // and a later flush can retry persistence. Dirty entries are not evicted.
        let _change = self.identity_write_change(&state, address, data.as_bytes());
        state.put_dedup(address.as_str(), data.as_bytes());
        // A storage error can follow a commit. Retirement must run on either
        // outcome before an authenticated but revoked anchor can be retried.
        let write_result = backend.put_identity(address.as_str(), key).await;
        if !self.identity_continuity.unchanged_primary_for(
            epoch,
            std::iter::once(address)
                .chain(alias)
                .map(|address| user_of_protocol_address(address.name())),
        ) {
            // The host acknowledged this address even if the reset only knew
            // its alias. Retire our own write before releasing durable ordering;
            // errors/cancellation retain a deletion intent, never the stale key.
            let _retirement = self
                .identity_continuity
                .changing_primary([user_of_protocol_address(address.name())]);
            state.delete(address.as_str());
            backend.delete_identity(address.as_str()).await?;
            state.deleted.remove(address.as_str());
            state.evict_if_needed(self.max_entries);
            write_result?;
            return Ok(false);
        }
        write_result?;
        state.dirty.remove(address.as_str());
        state.deleted.remove(address.as_str());
        state.evict_if_needed(self.max_entries);
        Ok(true)
    }

    /// Batch form of [`Self::persist_identity_and_alias_in_epoch`] for a
    /// group refresh's cold members: the same absent-or-equal CAS and
    /// per-account epoch check per entry, but the accepted anchors land
    /// in chunked `put_identities_batch` calls under one flush lock
    /// instead of one storage transaction per account (#2265 measured
    /// ~13 ms of serial persistence per cold member). An entry whose
    /// stored key conflicts or whose epoch moved is skipped (`false`)
    /// without holding back the rest; the caller falls through to the
    /// per-account bootstrap for it. Outcomes align with `writes`.
    /// `admit` is rechecked under the flush lock before each chunk is
    /// submitted, so a caller scope that ends while waiting for durable
    /// ordering stops the remaining chunks instead of anchoring late.
    #[inline(never)]
    pub async fn persist_bootstrap_identities_batch(
        &self,
        writes: &[BootstrapIdentityWrite],
        backend: &dyn SignalStore,
        admit: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<Vec<bool>, IdentityPersistenceError> {
        let mut outcomes = vec![false; writes.len()];
        if writes.is_empty() {
            return Ok(outcomes);
        }
        // Serialize with full flushes, exactly as the single write does,
        // so an older snapshot cannot overwrite these anchors.
        let _flush = self.flush_lock.lock().await;
        let mut state = self.identities.lock().await;
        // Resolve every previous anchor first — cache, then one batch
        // load for the misses — so a corrupt stored row fails the batch
        // before any anchor is written.
        // Vec, not HashMap: a refresh batch is a few hundred entries
        // and the linear scans stay cheaper than hashing every address.
        let mut previous: PreviousAnchors = Vec::new();
        let mut misses: Vec<Arc<str>> = Vec::new();
        for write in writes {
            for address in write.addresses() {
                if previous
                    .iter()
                    .any(|(known, _)| known.as_ref() == address.as_str())
                {
                    continue;
                }
                match state.cache.get(address.as_str()) {
                    Some(cached) => {
                        previous.push((Arc::from(address.as_str()), cached.clone()));
                    }
                    None => {
                        previous.push((Arc::from(address.as_str()), None));
                        misses.push(Arc::from(address.as_str()));
                    }
                }
            }
        }
        if !misses.is_empty() {
            match backend.load_identities_batch(&misses).await? {
                Some(rows) => {
                    for (address, key) in rows {
                        if let Some((_, slot)) =
                            previous.iter_mut().find(|(known, _)| *known == address)
                        {
                            *slot = Some(Arc::from(key.as_bytes().as_slice()));
                        }
                    }
                }
                None => {
                    for address in &misses {
                        let loaded = backend.load_identity(address).await?;
                        if let Some((_, slot)) =
                            previous.iter_mut().find(|(known, _)| known == address)
                        {
                            *slot = loaded.map(|key| Arc::from(key.as_bytes().as_slice()));
                        }
                    }
                }
            }
        }
        if previous
            .iter()
            .filter_map(|(_, known)| known.as_deref())
            .any(|known| known.len() != 32)
        {
            return Err(IdentityPersistenceError::InvalidStoredBootstrapIdentity);
        }
        for (address, observed) in &previous {
            state.cache.insert(address.clone(), observed.clone());
        }
        let mut accepted: Vec<usize> = Vec::new();
        // One anchor per address per batch, aliases included: a second
        // entry claiming an address with a different key would make the
        // batch's last row win over the first entry's verdict.
        let mut claimed: Vec<(&str, IdentityKeyBytes)> = Vec::new();
        for (index, write) in writes.iter().enumerate() {
            if write.addresses().any(|address| {
                claimed
                    .iter()
                    .find(|(known, _)| *known == address.as_str())
                    .is_some_and(|(_, key)| *key != write.key)
            }) || claimed
                .iter()
                .any(|(known, _)| *known == write.address.as_str())
            {
                continue;
            }
            let matches = write.addresses().all(|address| {
                previous
                    .iter()
                    .find(|(known, _)| known.as_ref() == address.as_str())
                    .is_some_and(|(_, known)| {
                        known
                            .as_deref()
                            .is_none_or(|key| key == write.key.as_bytes())
                    })
            });
            if matches && write.epoch_unchanged(&self.identity_continuity) {
                for address in write.addresses() {
                    claimed.push((address.as_str(), write.key));
                }
                accepted.push(index);
            }
        }
        if accepted.is_empty() {
            state.evict_if_needed(self.max_entries);
            return Ok(outcomes);
        }
        // Pin each chunk dirty immediately before submitting it, as
        // the single write does: a storage error keeps that chunk's
        // intent for a later flush, while chunks never submitted stay
        // unpublished — no warm cache entry, no dirty intent a generic
        // flush could persist unchecked, and any pending deletion for
        // the address survives untouched.
        let mut write_result: Result<(), IdentityPersistenceError> = Ok(());
        let mut attempted: Vec<usize> = Vec::new();
        for chunk in accepted.chunks(BOOTSTRAP_IDENTITY_BATCH_SIZE) {
            if !admit() {
                write_result = Err(IdentityPersistenceError::BatchAdmissionClosed);
                break;
            }
            // An epoch that moved while an earlier chunk was in storage
            // skips its entry here, before it is ever pinned.
            let live: Vec<usize> = chunk
                .iter()
                .copied()
                .filter(|&index| writes[index].epoch_unchanged(&self.identity_continuity))
                .collect();
            if live.is_empty() {
                continue;
            }
            for &index in &live {
                let write = &writes[index];
                state.put_dedup(write.address.as_str(), write.key.as_bytes());
            }
            let rows: Vec<(Arc<str>, IdentityKeyBytes)> = live
                .iter()
                .map(|&index| {
                    let write = &writes[index];
                    (Arc::from(write.address.as_str()), write.key)
                })
                .collect();
            attempted.extend_from_slice(&live);
            if let Err(error) = backend.put_identities_batch(&rows).await {
                write_result = Err(error.into());
                break;
            }
        }
        // An epoch that moved while storage was busy retires only that
        // account's own write, before durable ordering is released.
        // Only attempted rows can have committed; retiring an
        // unattempted entry would delete an anchor this batch never
        // wrote. Retirement itself awaits storage, and a primary can
        // change during that await, so recheck until a pass finds no
        // moved entry: the verdict must still hold when it returns,
        // with no await after the final check.
        for &index in &attempted {
            outcomes[index] = true;
        }
        loop {
            let moved: Vec<usize> = attempted
                .iter()
                .copied()
                .filter(|&index| {
                    outcomes[index] && !writes[index].epoch_unchanged(&self.identity_continuity)
                })
                .collect();
            if moved.is_empty() {
                break;
            }
            let retired: Vec<Arc<str>> = moved
                .iter()
                .map(|&index| {
                    outcomes[index] = false;
                    Arc::from(writes[index].address.as_str())
                })
                .collect();
            let _retirement = self.identity_continuity.changing_primary(
                retired
                    .iter()
                    .map(|address| user_of_protocol_address(address)),
            );
            for address in &retired {
                state.delete(address);
            }
            backend.delete_identities_batch(&retired).await?;
            for address in &retired {
                state.deleted.remove(address.as_ref());
            }
        }
        write_result?;
        for &index in &accepted {
            if outcomes[index] {
                let address = writes[index].address.as_str();
                state.dirty.remove(address);
                state.deleted.remove(address);
            }
        }
        state.evict_if_needed(self.max_entries);
        Ok(outcomes)
    }

    /// Persist verified account aliases only if every previous key still matches.
    /// The worker retains durable write ordering through storage completion,
    /// even if its requester is cancelled. Cache publication follows the entire
    /// write, so a failed batch retains the old keys for retry and reactions.
    /// This writes no unrelated session ratchets.
    pub async fn persist_identities_if_equal(
        self: &Arc<Self>,
        identities: &[(ProtocolAddress, Option<IdentityKeyBytes>)],
        data: IdentityKeyBytes,
        backend: Arc<dyn SignalStore>,
        runtime: &dyn crate::runtime::Runtime,
    ) -> Result<bool, IdentityPersistenceError> {
        self.persist_identities_if_equal_owned(identities, data, backend, runtime, None)
            .await
    }

    /// Carry authentication's pre-request epoch through the owned storage ACK.
    pub async fn persist_identities_if_equal_in_epoch(
        self: &Arc<Self>,
        identities: &[(ProtocolAddress, Option<IdentityKeyBytes>)],
        data: IdentityKeyBytes,
        backend: Arc<dyn SignalStore>,
        runtime: &dyn crate::runtime::Runtime,
        epoch: Option<u64>,
    ) -> Result<bool, IdentityPersistenceError> {
        self.persist_identities_if_equal_owned(identities, data, backend, runtime, Some(epoch))
            .await
    }

    async fn persist_identities_if_equal_owned(
        self: &Arc<Self>,
        identities: &[(ProtocolAddress, Option<IdentityKeyBytes>)],
        data: IdentityKeyBytes,
        backend: Arc<dyn SignalStore>,
        runtime: &dyn crate::runtime::Runtime,
        authentication_epoch: Option<Option<u64>>,
    ) -> Result<bool, IdentityPersistenceError> {
        let cache = Arc::clone(self);
        let identities = identities.to_vec();
        let (send, receive) = futures::channel::oneshot::channel();
        runtime.spawn_detached(Box::pin(async move {
            let result = cache
                .persist_identities_if_equal_inner(
                    &identities,
                    data,
                    backend.as_ref(),
                    authentication_epoch,
                )
                .await;
            let _ = send.send(result);
        }));
        receive
            .await
            .map_err(|_| IdentityPersistenceError::WorkerStopped)?
    }

    /// Serialize the complete alias write while retaining old anchors on errors.
    async fn persist_identities_if_equal_inner(
        &self,
        identities: &[(ProtocolAddress, Option<IdentityKeyBytes>)],
        data: IdentityKeyBytes,
        backend: &dyn SignalStore,
        authentication_epoch: Option<Option<u64>>,
    ) -> Result<bool, IdentityPersistenceError> {
        let mut reloads = 0;
        let (_flush, mut state) = loop {
            // Preloads can be evicted while waiting for an earlier writer.
            // A missing cache entry is not evidence of a trust change.
            for (address, _) in identities {
                self.get_identity(address, backend).await?;
            }
            // Retain durable ordering through acknowledgement, including
            // detached adapter writes. Cache readers/saves do not use this.
            let flush = self.flush_lock.lock().await;
            let mut state = self.identities.lock().await;
            if identities
                .iter()
                .all(|(address, _)| state.cache.get(address.as_str()).is_some())
            {
                break (flush, state);
            }
            if reloads == UNLOCKED_COLD_READ_ATTEMPTS {
                // Match the established cold-read fallback under sustained
                // churn. Do not evict between loading and pinning the batch.
                for (address, _) in identities {
                    if state.cache.get(address.as_str()).is_none() {
                        let previous = backend.load_identity(address.as_str()).await?;
                        state.cache.insert(
                            Arc::from(address.as_str()),
                            previous.map(|key| Arc::from(key.as_bytes().as_slice())),
                        );
                    }
                }
                break (flush, state);
            }
            reloads += 1;
        };
        let matches_expected = |state: &ByteStoreState| {
            identities.iter().all(|(address, expected)| {
                state.cache.get(address.as_str()).is_some_and(|previous| {
                    previous.as_deref() == expected.as_ref().map(|key| key.as_bytes() as &[u8])
                })
            })
        };
        if !matches_expected(&state) {
            return Ok(false);
        }
        // Legacy cache CAS callers have no pre-request token and may queue
        // behind a predecessor whose committed key they explicitly expect.
        // An explicitly supplied unavailable epoch must never take this path.
        let epoch =
            authentication_epoch.unwrap_or_else(|| self.identity_continuity.primary_snapshot());
        let subjects: Vec<_> = identities
            .iter()
            .map(|(address, _)| user_of_protocol_address(address.name()))
            .collect();
        let changed_primary: Vec<_> = identities
            .iter()
            .filter(|(address, previous)| {
                previous.is_some_and(|old| old != data) && !is_companion_identity_address(address)
            })
            .map(|(address, _)| user_of_protocol_address(address.name()))
            .collect();
        let Some((_primary_change, write_epoch)) =
            self.identity_continuity
                .checked_primary_change(epoch, &subjects, &changed_primary)
        else {
            return Ok(false);
        };
        let _companion_changes: Vec<_> = identities
            .iter()
            .filter(|(address, previous)| {
                previous.is_some_and(|old| old != data) && is_companion_identity_address(address)
            })
            .map(|(address, _)| self.identity_address_change(address))
            .collect();
        // Pin every old anchor before an adapter can partially commit. A failed
        // write must not make cache eviction turn an unfinished rotation into
        // an unchanged key. A later flush may restore these old anchors safely.
        for (address, previous) in identities {
            if let Some(previous) = previous {
                state.put(address.as_str(), previous.as_bytes());
            } else {
                state.delete(address.as_str());
            }
        }
        let pinned_versions: Vec<_> = identities
            .iter()
            .map(|(address, _)| {
                state
                    .cache
                    .get(address.as_str())
                    .and_then(|value| value.as_ref().map(Arc::downgrade))
            })
            .collect();
        drop(state);
        let mut write_result = Ok(());
        for (address, _) in identities {
            if let Err(error) = backend.put_identity(address.as_str(), data).await {
                write_result = Err(error);
                break;
            }
        }
        let mut state = self.identities.lock().await;
        // Signal saves/deletes may have changed trust while storage was busy.
        // Their dirty cache entries must survive for the next ordered flush;
        // this verified replacement must not publish over the newer anchors.
        let epoch_current = self
            .identity_continuity
            .unchanged_primary_for(Some(write_epoch), subjects.iter().copied());
        if !matches_expected(&state) || !epoch_current {
            if !epoch_current {
                // Retire only anchors still owned by this transaction. An ABA
                // Signal write has a new allocation and dirty intent; preserve
                // that newer state rather than restoring captured old bytes.
                let retire: Vec<_> = identities
                    .iter()
                    .zip(&pinned_versions)
                    .filter(|((address, _), version)| {
                        match (version, state.cache.get(address.as_str())) {
                            (Some(version), Some(Some(current))) => {
                                same_flush_version(current, version)
                            }
                            (None, Some(None)) => true,
                            _ => false,
                        }
                    })
                    .map(|((address, _), _)| address)
                    .collect();
                let _retirement = (!retire.is_empty()).then(|| {
                    self.identity_continuity.changing_primary(
                        retire
                            .iter()
                            .map(|address| user_of_protocol_address(address.name())),
                    )
                });
                for address in &retire {
                    state.delete(address.as_str());
                }
                for address in retire {
                    backend.delete_identity(address.as_str()).await?;
                    state.deleted.remove(address.as_str());
                }
            }
            write_result?;
            return Ok(false);
        }
        write_result?;
        for (address, _) in identities {
            state.put_dedup(address.as_str(), data.as_bytes());
            state.dirty.remove(address.as_str());
            state.deleted.remove(address.as_str());
        }
        state.evict_if_needed(self.max_entries);
        Ok(true)
    }

    pub async fn put_identity(&self, address: &ProtocolAddress, data: &[u8]) {
        let mut state = self.identities.lock().await;
        let _change = self.identity_write_change(&state, address, data);
        state.put_dedup(address.as_str(), data);
        state.evict_if_needed(self.max_entries);
    }

    /// Non-blocking cached identity read: `Some` only when the lock is free
    /// AND the entry is cached (`Some(None)` = known-absent); `None` sends
    /// the caller to the async path.
    pub fn try_get_identity(&self, address: &ProtocolAddress) -> Option<Option<Arc<[u8]>>> {
        let state = self.identities.try_lock()?;
        state.cache.get(address.as_str()).cloned()
    }

    /// Non-blocking [`Self::put_identity`]; `false` = contended, caller must
    /// take the async path.
    pub fn try_put_identity(&self, address: &ProtocolAddress, data: &[u8]) -> bool {
        match self.identities.try_lock() {
            Some(mut state) => {
                let _change = self.identity_write_change(&state, address, data);
                state.put_dedup(address.as_str(), data);
                state.evict_if_needed(self.max_entries);
                true
            }
            None => false,
        }
    }

    pub async fn delete_identity(&self, address: &ProtocolAddress) {
        let mut state = self.identities.lock().await;
        let _change = self.identity_address_change(address);
        state.delete(address.as_str());
    }

    /// Delete a session, its identity, and any pending identity notification.
    /// The caller holds the session address lock.
    pub async fn delete_pairwise_state(&self, address: &ProtocolAddress) {
        self.delete_session(address).await;
        self.delete_identity(address).await;
        if let Some(pending) = self.pq_identity_changes_if_initialized() {
            pending.discard(address);
        }
    }

    /// Move an unchanged primary between aliases without retiring its authentication.
    /// The caller must hold both session guards and prove current reciprocal alias
    /// ownership under its mapping guard. Cache eviction is not proof of absence.
    pub async fn move_identity_to_known_alias(
        &self,
        from: &ProtocolAddress,
        to: &ProtocolAddress,
        expected: &IdentityKeyBytes,
    ) -> bool {
        matches!(
            self.move_identity_to_known_alias_guarded(from, to, expected, || Some(()))
                .await,
            GuardedIdentityMove::Moved
        )
    }

    /// Guarded form of [`Self::move_identity_to_known_alias`]: `admit`
    /// runs synchronously after the identities lock is held and the
    /// guard it returns is held until both entry changes land, so
    /// admission and mutation cannot straddle whatever the guard
    /// fences (a paired-identity publication, for the cold-LID caller).
    #[doc(hidden)]
    pub async fn move_identity_to_known_alias_guarded<G>(
        &self,
        from: &ProtocolAddress,
        to: &ProtocolAddress,
        expected: &IdentityKeyBytes,
        admit: impl FnOnce() -> Option<G>,
    ) -> GuardedIdentityMove {
        let mut state = self.identities.lock().await;
        let Some(admission) = admit() else {
            return GuardedIdentityMove::NotApplied;
        };
        if from == to
            || state.cache.get(from.as_str()).and_then(Option::as_deref)
                != Some(expected.as_bytes().as_slice())
            || state.cache.get(to.as_str()).is_none()
            || state
                .cache
                .get(to.as_str())
                .and_then(Option::as_deref)
                .is_some_and(|key| key != expected.as_bytes())
        {
            return GuardedIdentityMove::ProofFailed;
        }
        let _change = self.identity_continuity.changing([
            user_of_protocol_address(from.name()),
            user_of_protocol_address(to.name()),
        ]);
        state.put_dedup(to.as_str(), expected.as_bytes());
        state.delete(from.as_str());
        state.evict_if_needed(self.max_entries);
        drop(admission);
        GuardedIdentityMove::Moved
    }

    /// Fallback identity move under one identities-lock acquisition:
    /// destination put (only when `destination` was absent at the caller's
    /// read and no conflicting entry is cached now) and donor delete land
    /// together, after `admit` passes under the lock; its guard is held
    /// until both changes land, so admission and mutation cannot
    /// straddle whatever the guard fences. A destination the caller
    /// already saw, or a conflicting entry cached by now, wins and only
    /// the donor is deleted.
    #[doc(hidden)]
    pub async fn move_identity_guarded<G>(
        &self,
        from: &ProtocolAddress,
        to: &ProtocolAddress,
        data: &[u8],
        destination: Option<&[u8]>,
        admit: impl FnOnce() -> Option<G>,
    ) -> GuardedIdentityMove {
        let mut state = self.identities.lock().await;
        let Some(admission) = admit() else {
            return GuardedIdentityMove::NotApplied;
        };
        if from == to {
            return GuardedIdentityMove::Discarded;
        }
        let destination_conflicts = match destination {
            Some(_) => true,
            None => matches!(
                state.cache.get(to.as_str()),
                Some(Some(existing)) if existing.as_ref() != data
            ),
        };
        let _put_change = (!destination_conflicts)
            .then(|| self.identity_write_change(&state, to, data))
            .flatten();
        let _delete_change = self.identity_address_change(from);
        if !destination_conflicts {
            state.put_dedup(to.as_str(), data);
        }
        state.delete(from.as_str());
        state.evict_if_needed(self.max_entries);
        drop(admission);
        if destination_conflicts {
            GuardedIdentityMove::Discarded
        } else {
            GuardedIdentityMove::Moved
        }
    }

    fn identity_write_change(
        &self,
        state: &ByteStoreState,
        address: &ProtocolAddress,
        data: &[u8],
    ) -> Option<IdentityContinuityChange<'_>> {
        match state.cache.get(address.as_str()) {
            Some(None) => None,
            Some(Some(previous)) if previous.as_ref() == data => None,
            // An uncached write cannot prove this is a first identity. Normal
            // Signal saves load the old row before writing, including absence.
            _ => Some(self.identity_address_change(address)),
        }
    }

    fn identity_address_change(&self, address: &ProtocolAddress) -> IdentityContinuityChange<'_> {
        let users = [user_of_protocol_address(address.name())];
        // WhatsApp JIDs encode the device in the name while Signal's device
        // field remains zero. Unknown names retain conservative retirement.
        if is_companion_identity_address(address) {
            self.identity_continuity.changing(users)
        } else {
            self.identity_continuity.changing_primary(users)
        }
    }

    // === Sender Keys ===

    /// Returns a shared (`Arc`) handle to the cached sender-key record. A warm hit
    /// is a refcount bump, not a deep clone of the message-key backlog. Callers
    /// that need to mutate clone the inner record (e.g. via the trait
    /// `load_sender_key`), so the cache copy is never mutated through this handle.
    pub async fn get_sender_key(
        &self,
        name: &SenderKeyName,
        backend: &dyn SignalStore,
    ) -> Result<Option<Arc<SenderKeyRecord>>, SenderKeyCacheError> {
        let key = name.cache_key();
        for _ in 0..UNLOCKED_COLD_READ_ATTEMPTS {
            let (incarnation, since) = {
                let state = self.sender_keys.lock().await;
                if let Some(cached) = state.cache.get(key) {
                    return Ok(cached.clone());
                }
                (state.incarnation, state.cache.removal_seq())
            };

            // Decoding stays outside the lock too: a cold chain can carry
            // MAX_MESSAGE_KEYS skipped keys, and parsing them is the expensive
            // half of the miss. Errors are held rather than raised, so a
            // concurrent write still wins the re-check below: an unreadable row
            // must not fail an operation the cache can already answer.
            let decoded: Result<Option<Arc<SenderKeyRecord>>, SenderKeyCacheError> =
                match backend.get_sender_key(key).await {
                    Ok(Some(bytes)) => SenderKeyRecord::deserialize_for_store(&bytes, &incarnation)
                        .map(|record| Some(Arc::new(record)))
                        .map_err(SenderKeyCacheError::from),
                    Ok(None) => Ok(None),
                    Err(error) => Err(SenderKeyCacheError::from(error)),
                };

            let mut state = self.sender_keys.lock().await;
            // A put or delete that landed while we awaited describes the chain
            // more recently than the bytes we read, so it wins; we would
            // otherwise resurrect a deleted chain or undo a fresher iteration.
            if let Some(cached) = state.cache.get(key) {
                return Ok(cached.clone());
            }
            // Still absent, but that is only trustworthy if this key was not
            // removed and no lossy clear reset the incarnation meanwhile.
            // Either could mean a newer record was written and then dropped,
            // leaving our older bytes to be adopted as an exact reload and let
            // the chain resume an iteration that has already been published.
            if state.incarnation == incarnation && !state.cache.removed_since(key, since) {
                let record = decoded?;
                // Through `key_for`, not `Arc::from`: a distribution retained
                // for this address while the record was still cold already
                // owns a key, and allocating a second one for the same string
                // is what the canonicalization exists to avoid.
                let addr = state.key_for(key);
                state.cache.insert(addr, record.clone());
                state.evict_if_needed(self.max_entries);
                return Ok(record);
            }
        }

        // Repeatedly raced. Read under the lock, which cannot be raced at all.
        let mut state = self.sender_keys.lock().await;
        if let Some(cached) = state.cache.get(key) {
            return Ok(cached.clone());
        }
        let record = match backend.get_sender_key(key).await? {
            Some(bytes) => Some(Arc::new(SenderKeyRecord::deserialize_for_store(
                &bytes,
                &state.incarnation,
            )?)),
            None => None,
        };
        let addr = state.key_for(key);
        state.cache.insert(addr, record.clone());
        state.evict_if_needed(self.max_entries);
        Ok(record)
    }

    pub async fn put_sender_key(&self, name: &SenderKeyName, record: SenderKeyRecord) {
        let mut state = self.sender_keys.lock().await;
        state.put(name.cache_key(), record);
        state.evict_if_needed(self.max_entries);
    }

    /// Retain a newly created sender-key distribution until the encryption
    /// operation that owns it passes its durability gate.
    pub async fn cache_pending_sender_key_distribution(
        &self,
        name: &SenderKeyName,
        distribution: Arc<[u8]>,
    ) {
        let mut state = self.sender_keys.lock().await;
        let key = state.key_for(name.cache_key());
        state.pending_distributions.insert(key, distribution);
        self.has_pending_sender_key_distributions
            .store(true, Ordering::Release);
    }

    /// Return a retained distribution whose prior encryption attempt did not
    /// complete its durability gate.
    pub async fn pending_sender_key_distribution(&self, name: &SenderKeyName) -> Option<Arc<[u8]>> {
        if !self
            .has_pending_sender_key_distributions
            .load(Ordering::Acquire)
        {
            return None;
        }
        self.sender_keys
            .lock()
            .await
            .pending_distributions
            .get(name.cache_key())
            .cloned()
    }

    /// Clear a retained distribution after a successful encryption, but only
    /// if it is still the distribution observed by that call. This prevents a
    /// concurrent chain replacement from losing its newer distribution.
    pub async fn clear_pending_sender_key_distribution(
        &self,
        name: &SenderKeyName,
        expected: &[u8],
    ) {
        let mut state = self.sender_keys.lock().await;
        if state
            .pending_distributions
            .get(name.cache_key())
            .is_some_and(|distribution| distribution.as_ref() == expected)
        {
            state.pending_distributions.remove(name.cache_key());
            if state.pending_distributions.is_empty() {
                self.has_pending_sender_key_distributions
                    .store(false, Ordering::Release);
            }
        }
    }

    /// Shared lock for the `name` chain. Same name returns the same lock so a
    /// concurrent encrypt can't read a chain iteration another is advancing.
    pub async fn sender_key_lock(&self, name: &SenderKeyName) -> Arc<Mutex<()>> {
        self.shared_named_lock(name.cache_key()).await
    }

    /// Shared per-group session-setup lock (see
    /// `SenderKeyStore::session_setup_lock`). Lives in the chain-lock map
    /// under a suffixed key; chain cache_keys end in a numeric device id, so
    /// the key spaces are disjoint.
    pub async fn session_setup_lock(&self, name: &SenderKeyName) -> Arc<Mutex<()>> {
        let mut key = String::with_capacity(name.cache_key().len() + 8);
        key.push_str(name.cache_key());
        key.push_str("::setup");
        self.shared_named_lock(&key).await
    }

    async fn shared_named_lock(&self, key: &str) -> Arc<Mutex<()>> {
        let mut map = self.sender_key_locks.lock().await;
        if let Some(lock) = map.get(key) {
            return lock.clone();
        }
        // Drop idle locks (held only by the map) once the map grows large.
        if map.len() >= self.max_entries {
            map.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        let lock = Arc::new(Mutex::new(()));
        map.insert(Arc::from(key), lock.clone());
        lock
    }

    /// Prevent an in-flight mutation from storing the retired chain again.
    pub async fn delete_sender_key(&self, cache_key: &str) {
        let lock = self.shared_named_lock(cache_key).await;
        let _guard = lock.lock().await;
        let mut state = self.sender_keys.lock().await;
        state.delete(cache_key);
        if state.pending_distributions.is_empty() {
            self.has_pending_sender_key_distributions
                .store(false, Ordering::Release);
        }
    }

    /// Delete one sender-key chain from the cache and backend while holding its
    /// chain lock. Only this record is persisted, avoiding a global cache flush
    /// while preventing an in-flight mutation from resurrecting the old chain.
    pub async fn delete_sender_key_durable(
        &self,
        name: &SenderKeyName,
        backend: &dyn SignalStore,
    ) -> crate::store::error::Result<()> {
        let lock = self.sender_key_lock(name).await;
        let _guard = lock.lock().await;
        let _flush_guard = self.flush_lock.lock().await;
        let cache_key = name.cache_key();
        {
            let mut state = self.sender_keys.lock().await;
            state.delete(cache_key);
            if state.pending_distributions.is_empty() {
                self.has_pending_sender_key_distributions
                    .store(false, Ordering::Release);
            }
        }

        // The per-chain guard above keeps this record stable; unrelated chains
        // must not queue behind backend latency on the global cache mutex.
        backend.delete_sender_key(cache_key).await?;

        let mut state = self.sender_keys.lock().await;
        if matches!(state.cache.get(cache_key), Some(None)) {
            state.dirty.remove(cache_key);
            state.wire_gate_pending.remove(cache_key);
        } else if state.cache.contains_key(cache_key) {
            // Defensive against a direct cache writer that did not honor the
            // chain lock: the backend delete may have raced its write, so keep
            // the replacement dirty for the next flush.
            let key = state.key_for(cache_key);
            state.dirty.insert(key);
        }
        state.evict_if_needed(self.max_entries);
        Ok(())
    }

    /// Retain a durable empty row so a deleted companion chain cannot borrow
    /// stale counters from an older bare-address row after restart.
    pub async fn clear_sender_key_durable(
        &self,
        name: &SenderKeyName,
        backend: &dyn SignalStore,
    ) -> Result<(), SenderKeyCacheError> {
        let lock = self.sender_key_lock(name).await;
        let _guard = lock.lock().await;
        let _flush_guard = self.flush_lock.lock().await;
        let key = name.cache_key();
        let (bytes, version) = {
            let mut state = self.sender_keys.lock().await;
            let mut record = SenderKeyRecord::new_empty();
            record.disable_legacy_receiver_recovery();
            state.delete(key);
            state.put(key, record);
            if state.pending_distributions.is_empty() {
                self.has_pending_sender_key_distributions
                    .store(false, Ordering::Release);
            }
            let record = state
                .cache
                .get(key)
                .and_then(Option::as_ref)
                .expect("inserted empty sender key");
            (
                record.serialize_for_store(&state.incarnation)?,
                Arc::downgrade(record),
            )
        };
        backend.put_sender_key(key, &bytes).await?;
        let mut state = self.sender_keys.lock().await;
        if matches!(state.cache.get(key), Some(Some(record)) if same_flush_version(record, &version))
        {
            state.dirty.remove(key);
            state.wire_gate_pending.remove(key);
        }
        state.evict_if_needed(self.max_entries);
        Ok(())
    }

    // === Consumed pre-keys ===

    /// Buffer a consumed one-time pre-key for deletion on the next flush, keyed by
    /// the address of the session whose pkmsg promotion consumed it, rather than
    /// deleting it from the backend immediately. The decrypt path promotes that
    /// session into the (volatile) session cache, so deleting the prekey durably
    /// before the session is flushed would lose both on a crash. Flush removes a
    /// buffered prekey only once its own session is durable; a session still
    /// checked out defers just that prekey, not the others.
    pub async fn remove_prekey(&self, prekey_id: u32, session_address: &str) {
        self.lock_sessions().await.removed_prekeys.insert(
            ConsumedPrekey::Classic(prekey_id),
            Arc::from(session_address),
        );
    }

    /// A Kyber prekey belongs to the device, so different sender session
    /// locks cannot serialize its use. Hold through session promotion and
    /// recording the consumption intent.
    pub async fn lock_kyber_receive(&self) -> async_lock::MutexGuardArc<()> {
        self.pq_identity_changes()
            .kyber_receive_lock()
            .lock_arc()
            .await
    }

    pub async fn kyber_prekey_consumed(&self, id: u32) -> bool {
        self.lock_sessions()
            .await
            .removed_prekeys
            .contains_key(&ConsumedPrekey::Kyber(id))
    }

    // === Flush ===

    /// Flush the current dirty snapshots, in backend order. The cache mutexes
    /// cover capture and confirmation of record writes. Consumed-prekey removal
    /// additionally excludes session mutations through its destructive I/O.
    /// A concurrent mutation stays dirty unless that exact record was persisted.
    pub async fn flush(&self, backend: &dyn SignalStore) -> Result<(), SignalCacheFlushError> {
        let _flush_guard = self.flush_lock.lock().await;
        self.flush_sessions(backend).await?;
        self.flush_identities(backend).await?;
        self.flush_sender_keys(backend).await
    }

    async fn flush_sessions(&self, backend: &dyn SignalStore) -> crate::store::error::Result<()> {
        let (snapshot, consumed) = {
            let state = self.lock_sessions().await;
            let snapshot = state.collect_flush_records();
            let consumed: Vec<_> = snapshot
                .prekeys
                .iter()
                .filter_map(|(id, address, _)| {
                    let ConsumedPrekey::Kyber(id) = *id else {
                        return None;
                    };
                    (state.dirty.contains(address.as_ref())
                        && state
                            .cache
                            .get(address.as_ref())
                            .and_then(SessionEntry::flushable_record)
                            .is_some())
                    .then(|| (id, address.clone()))
                })
                .collect();
            (snapshot, consumed)
        };
        let SessionFlush {
            records:
                FlushRecords {
                    batch,
                    versions,
                    deleted,
                },
            mut prekeys,
        } = snapshot;

        if !batch.is_empty() {
            if consumed.is_empty() {
                backend.put_sessions_batch(&batch).await?;
            } else {
                // Pending keys remain reserved while the transaction is in flight.
                // The flush gate orders this commit against later flushes and discards.
                let ids: Vec<_> = consumed.iter().map(|(id, _)| *id).collect();
                backend
                    .put_sessions_and_retire_kyber_prekeys(&batch, &ids)
                    .await?;
            }
            let mut state = self.lock_sessions().await;
            for (id, address) in consumed {
                let key = ConsumedPrekey::Kyber(id);
                if state
                    .removed_prekeys
                    .get(&key)
                    .is_some_and(|current| Arc::ptr_eq(current, &address))
                {
                    state.removed_prekeys.remove(&key);
                }
            }
            for (address, version) in &versions {
                if state
                    .cache
                    .get(address.as_ref())
                    .and_then(SessionEntry::flushable_record)
                    .is_some_and(|record| same_flush_version(record, version))
                {
                    state.dirty.remove(address);
                    state.reservation_pending.remove(address);
                    if let Some(SessionEntry::CheckedOut { wire_snapshot, .. }) =
                        state.cache.get_mut(address.as_ref())
                    {
                        *wire_snapshot = None;
                    }
                }
            }
            state.evict_if_needed(self.max_entries);
        }
        // Deletion acknowledgments whose markers this flush clears. The
        // prekey phase below still needs the proof for a consumed key
        // whose session this flush deleted, even when the clean tombstone
        // is then evicted (a zero-entry cache evicts it ahead of the
        // probe): a cache miss alone proves nothing.
        let mut deleted_acked: HashSet<Arc<str>> = HashSet::new();
        if !deleted.is_empty() {
            backend.delete_sessions_batch(&deleted).await?;
            let mut state = self.lock_sessions().await;
            for address in &deleted {
                if matches!(
                    state.cache.get(address.as_ref()),
                    Some(SessionEntry::Absent)
                ) {
                    state.deleted.remove(address);
                    state.reservation_pending.remove(address);
                    deleted_acked.insert(address.clone());
                }
            }
            state.evict_if_needed(self.max_entries);
        }

        if prekeys.is_empty() {
            return Ok(());
        }
        let prekey_result: Result<(), crate::store::error::StoreError> = async {
            let incarnation = {
                let state = self.lock_sessions().await;
                for (id, address, probe) in &mut prekeys {
                    *probe = state.prekey_probe(*id, address);
                }
                state.incarnation
            };
            // Read-only probes can release the session lock. The outer flush gate keeps
            // backend writes ordered; the destructive phase rechecks live cache
            // state and consumption identity before trusting a probe result.
            for (_, address, probe) in &mut prekeys {
                if *probe == PrekeyProbe::Needed {
                    // An explicitly absent entry (deleted session) with no
                    // stored row needs no durable session to tie the key to:
                    // its deletion flushed ahead of this phase. A merely
                    // uncached entry with no stored row has no durable session
                    // either, and its key must survive — only the backend row
                    // can prove durability there.
                    let explicitly_absent = deleted_acked.contains(address.as_ref()) || {
                        let state = self.lock_sessions().await;
                        matches!(
                            state.cache.get(address.as_ref()),
                            Some(SessionEntry::Absent)
                        )
                    };
                    let row = backend.get_session(address.as_ref()).await?;
                    let durable = row
                        .as_deref()
                        .and_then(|bytes| Self::decode_stored_session(address, bytes, &incarnation))
                        .is_some()
                        || (row.is_none() && explicitly_absent);
                    *probe = if durable {
                        PrekeyProbe::Durable
                    } else {
                        PrekeyProbe::Deferred
                    };
                }
            }
            // Private-key deletion is irreversible: a new checkout could consume
            // the same key before its newer session becomes durable. Exclude that
            // window, including the gap between session return and consumption
            // buffering, rather than merely retaining a newer buffer entry after
            // its private key has already been destroyed.
            let mut state = self.lock_sessions().await;
            let mut classic = Vec::new();
            let mut kyber = Vec::new();
            for (id, address, probe) in prekeys {
                let durable = match state.prekey_probe(id, &address) {
                    PrekeyProbe::Durable => true,
                    PrekeyProbe::Deferred => false,
                    PrekeyProbe::Needed => probe == PrekeyProbe::Durable,
                };
                if durable {
                    match id {
                        ConsumedPrekey::Classic(id) => classic.push(id),
                        ConsumedPrekey::Kyber(id) => kyber.push(id),
                    }
                } else if deleted_acked.contains(address.as_ref()) {
                    // Retirement deferred after this flush consumed the
                    // deletion proof. Restore the marker so the next flush
                    // re-acknowledges the deletion ahead of the probe
                    // instead of losing the proof with the evicted tombstone.
                    match state.cache.get(address.as_ref()) {
                        None => {
                            state.cache.insert(address.clone(), SessionEntry::Absent);
                            state.deleted.insert(address.clone());
                        }
                        Some(SessionEntry::Absent) => {
                            state.deleted.insert(address.clone());
                        }
                        _ => {}
                    }
                }
            }
            if !classic.is_empty() {
                backend.remove_prekeys_batch(&classic).await?;
                for id in classic {
                    state.removed_prekeys.remove(&ConsumedPrekey::Classic(id));
                }
            }
            if !kyber.is_empty() {
                backend.remove_kyber_prekeys(&kyber).await?;
                for id in kyber {
                    state.removed_prekeys.remove(&ConsumedPrekey::Kyber(id));
                }
            }
            Ok(())
        }
        .await;
        if prekey_result.is_err() {
            // A lookup or removal error must not strand the consumption
            // intent without its deletion proof. Restore the marker for
            // every acknowledged address whose intent is still recorded,
            // so the next flush re-acknowledges it ahead of the probe.
            let mut state = self.lock_sessions().await;
            for address in &deleted_acked {
                if state
                    .removed_prekeys
                    .values()
                    .any(|intent| intent.as_ref() == address.as_ref())
                {
                    match state.cache.get(address.as_ref()) {
                        None => {
                            state.cache.insert(address.clone(), SessionEntry::Absent);
                            state.deleted.insert(address.clone());
                        }
                        Some(SessionEntry::Absent) => {
                            state.deleted.insert(address.clone());
                        }
                        _ => {}
                    }
                }
            }
        }
        prekey_result
    }

    async fn flush_identities(
        &self,
        backend: &dyn SignalStore,
    ) -> Result<(), SignalCacheFlushError> {
        let FlushRecords {
            batch,
            versions,
            deleted,
        } = {
            let state = self.identities.lock().await;
            state.collect_flush_records()?
        };
        if !batch.is_empty() {
            backend.put_identities_batch(&batch).await?;
            let mut state = self.identities.lock().await;
            for (address, version) in versions {
                if matches!(state.cache.get(address.as_ref()), Some(Some(record)) if same_flush_version(record, &version))
                {
                    state.dirty.remove(&address);
                }
            }
            state.evict_if_needed(self.max_entries);
        }
        if !deleted.is_empty() {
            backend.delete_identities_batch(&deleted).await?;
            let mut state = self.identities.lock().await;
            for address in deleted {
                if matches!(state.cache.get(address.as_ref()), Some(None)) {
                    state.deleted.remove(&address);
                    state.dirty.remove(&address);
                }
            }
            state.evict_if_needed(self.max_entries);
        }
        Ok(())
    }

    async fn flush_sender_keys(
        &self,
        backend: &dyn SignalStore,
    ) -> Result<(), SignalCacheFlushError> {
        let FlushRecords {
            batch,
            versions,
            deleted,
        } = {
            let state = self.sender_keys.lock().await;
            state.collect_flush_records()?
        };
        // Writes land before deletions, and a failure in one phase does not
        // skip the other: the records are independent keys, and holding a
        // new chain's write behind an unrelated tombstone's failed delete
        // would block that chain's send without making either record safer.
        // The first error still fails the flush, so batch-safe callers keep
        // treating the whole cache as unflushed; whatever landed clears only
        // its own dirty/gate marks, and the failed phase stays dirty for the
        // next flush to retry.
        let mut result = Ok(());
        if !batch.is_empty() {
            match backend.put_sender_keys_batch(&batch).await {
                Ok(()) => {
                    let mut state = self.sender_keys.lock().await;
                    for (address, version) in versions {
                        if matches!(state.cache.get(address.as_ref()), Some(Some(record)) if same_flush_version(record, &version))
                        {
                            state.dirty.remove(&address);
                            state.wire_gate_pending.remove(&address);
                        }
                    }
                    state.evict_if_needed(self.max_entries);
                }
                Err(error) => result = Err(error.into()),
            }
        }
        if !deleted.is_empty() {
            match backend.delete_sender_keys_batch(&deleted).await {
                Ok(()) => {
                    let mut state = self.sender_keys.lock().await;
                    for address in deleted {
                        if matches!(state.cache.get(address.as_ref()), Some(None)) {
                            state.dirty.remove(&address);
                            state.wire_gate_pending.remove(&address);
                        }
                    }
                    state.evict_if_needed(self.max_entries);
                }
                Err(error) => {
                    if result.is_ok() {
                        result = Err(SignalCacheFlushError::SenderKeyDeletion(
                            crate::error::BoxedErrorSource::new(error),
                        ));
                    }
                }
            }
        }
        result
    }

    /// Whether an outbound ciphertext produced since the last flush is still
    /// gated on durability because a session or sender-key counter lease was
    /// raised and has not reached the backend. The send path flushes
    /// synchronously only while this holds;
    /// everything else (decrypt advances, identities) safely rides the
    /// coalesced write-behind.
    ///
    /// Answered from the gates' flags so the common (open) case does not take
    /// either store lock.
    pub async fn needs_pre_wire_flush(&self) -> bool {
        if let Some(needs_flush) = self.try_needs_pre_wire_flush() {
            return needs_flush;
        }
        drop(self.lock_sessions().await);
        self.wire_gates_raised()
    }

    /// Return the global gate decision when no deferred restore needs draining.
    pub fn try_needs_pre_wire_flush(&self) -> Option<bool> {
        if self.wire_gates_raised() {
            return Some(true);
        }
        // A restore that could not take the sessions lock is still holding its
        // record, and with it any lease that record raised. Only the drain in
        // `lock_sessions` moves it into the gate, so a queued restore is the
        // one state the flags cannot describe.
        if self.has_pending_session_restores.load(Ordering::Acquire) {
            return None;
        }
        Some(false)
    }

    /// A memoized DM fanout can encrypt under either the original device
    /// address or its resolved LID. Check both, including own companions,
    /// since a missing LID session can fall back to the original address.
    /// A deferred restore or a contended lock needs the async check.
    pub fn try_needs_pre_wire_flush_for_dm(
        &self,
        devices: &crate::send::ResolvedDmDevices,
    ) -> Option<bool> {
        let resolved = Self::dm_signal_addresses(devices)?;
        let pending_gate = self.wire_gates[SESSION_WIRE_GATE].load(Ordering::Acquire);
        if self.has_pending_session_restores.load(Ordering::Acquire) {
            return None;
        }
        if !pending_gate {
            return Some(false);
        }
        let state = self.sessions.try_lock()?;
        if self.has_pending_session_restores.load(Ordering::Acquire) {
            return None;
        }
        Some(state.has_pending_wire_session(devices.devices(), resolved))
    }

    /// Slow path for a contended session cache, pending restores, or a DM
    /// without memoized addressing.
    pub async fn needs_pre_wire_flush_for_dm(
        &self,
        devices: &crate::send::ResolvedDmDevices,
    ) -> bool {
        let Some(resolved) = Self::dm_signal_addresses(devices) else {
            return self.needs_pre_wire_flush().await;
        };
        self.lock_sessions()
            .await
            .has_pending_wire_session(devices.devices(), resolved)
    }

    /// Whether a publication under one sender-key chain still needs a
    /// pre-wire flush: that chain's lease is not yet durable, or any session
    /// lease is. Sessions stay global here because a cold group send also
    /// encrypts its SKDM under pairwise sessions, and the group device set
    /// does not carry the resolved Signal addresses needed to scope those
    /// the way the DM check is scoped. A dirty tombstone for another chain
    /// therefore does not, by itself, make this return true; a tombstone
    /// for this chain does, because `delete` keeps the chain's gate entry
    /// when the deleted record had an unpersisted lease.
    pub async fn needs_pre_wire_flush_for_sender_key(&self, cache_key: &str) -> bool {
        if !self.wire_gates[SENDER_KEY_WIRE_GATE].load(Ordering::Acquire)
            && !self.wire_gates[SESSION_WIRE_GATE].load(Ordering::Acquire)
            && !self.has_pending_session_restores.load(Ordering::Acquire)
        {
            return false;
        }
        // `lock_sessions` drains queued restores into the set first, so the
        // emptiness read after it cannot miss a lease they carried.
        if !self.lock_sessions().await.reservation_pending.is_empty() {
            return true;
        }
        self.sender_keys
            .lock()
            .await
            .wire_gate_pending
            .contains(cache_key)
    }

    fn dm_signal_addresses(
        devices: &crate::send::ResolvedDmDevices,
    ) -> Option<&[wacore_binary::Jid]> {
        let resolved = devices.signal_addressing()?.encryption();
        (resolved.len() == devices.devices().len()).then_some(resolved)
    }

    /// `Acquire` pairs with the gates' `Release` publish: observing a lowered
    /// flag also observes the set mutation that lowered it. A `Relaxed` load
    /// would let a send read "no lease pending" against a set another task has
    /// not finished emptying, which is the unsafe direction.
    fn wire_gates_raised(&self) -> bool {
        self.wire_gates
            .iter()
            .any(|flag| flag.load(Ordering::Acquire))
    }

    /// Entry counts and estimated retained bytes for each store
    /// (sessions, identities, sender_keys). Sizes walk the records' live
    /// structures (see `SessionRecord::estimated_size`); on-demand only — walks
    /// the caches under their locks.
    ///
    /// Session entry counts include negative (`Absent`) and checked-out slots
    /// — they occupy the map. Byte totals include the key length for every
    /// slot; record payloads cover `Present` entries and retained immutable
    /// lease snapshots in checked-out slots.
    ///
    /// Structural allocations are charged too, through
    /// [`crate::stats::hash_table_bytes`]: each cache's own tables (see
    /// `UserIndexedCache::overhead_bytes`) plus the dirty/deleted sets and the
    /// pre-wire gates beside it. Those sets are charged for their slots only —
    /// their addresses are the cache's `Arc<str>` keys, which eviction cannot
    /// drop while an address is dirty, deleted or pending, so charging the
    /// payloads again would double-count them.
    ///
    /// The sender-key figure additionally covers `pending_distributions`: its
    /// table slots, its distribution payloads, and the key bytes of entries
    /// the cache no longer holds (a pending entry whose record is in the cache
    /// shares that key, which `key_for` canonicalizes, so it is charged once).
    /// Its entry count includes those pending-only addresses.
    ///
    pub async fn memory_stats(
        &self,
    ) -> (
        crate::stats::CollectionStats,
        crate::stats::CollectionStats,
        crate::stats::CollectionStats,
    ) {
        use crate::stats::CollectionStats;

        // Sizing a record walks its whole structure tree, and these mutexes
        // serialize the Signal encrypt/decrypt path — so only key lengths and
        // Arc refcount bumps happen under the locks; the estimated_size walks
        // run after each guard drops. Identities are raw bytes (len is free)
        // and stay fully under their lock.
        let (session_count, session_keys_len, session_recs): (u64, usize, Vec<_>) = {
            let s = self.lock_sessions().await;
            let mut keys_len = 0usize;
            let recs = s
                .cache
                .iter()
                .filter_map(|(k, v)| {
                    keys_len += k.len();
                    v.flushable_record().cloned()
                })
                .collect();
            keys_len += s.cache.overhead_bytes()
                + crate::stats::hash_table_bytes(s.dirty.capacity(), size_of::<Arc<str>>())
                + crate::stats::hash_table_bytes(s.deleted.capacity(), size_of::<Arc<str>>())
                + s.reservation_pending.table_bytes();
            (s.cache.len() as u64, keys_len, recs)
        };
        let session_bytes: usize = session_keys_len
            + session_recs
                .iter()
                .map(|r| r.estimated_size())
                .sum::<usize>();
        let sessions = CollectionStats::new(session_count, session_bytes as u64);

        let identities = {
            let i = self.identities.lock().await;
            let bytes: usize = i
                .cache
                .iter()
                .map(|(k, v)| k.len() + v.as_ref().map_or(0, |b| b.len()))
                .sum::<usize>()
                + i.cache.overhead_bytes()
                + crate::stats::hash_table_bytes(i.dirty.capacity(), size_of::<Arc<str>>())
                + crate::stats::hash_table_bytes(i.deleted.capacity(), size_of::<Arc<str>>())
                + self.identity_continuity.estimated_heap_bytes();
            CollectionStats::new(i.cache.len() as u64, bytes as u64)
        };

        let (sk_count, sk_keys_len, sk_pending_bytes, sk_recs): (u64, usize, usize, Vec<_>) = {
            let sk = self.sender_keys.lock().await;
            let mut keys_len = 0usize;
            let recs = sk
                .cache
                .iter()
                .filter_map(|(k, v)| {
                    keys_len += k.len();
                    v.clone()
                })
                .collect();
            let pending_bytes = sk
                .pending_distributions
                .values()
                .map(|distribution| distribution.len())
                .sum();
            let (pending_only_count, pending_only_key_bytes) = sk
                .pending_distributions
                .keys()
                .filter(|key| !sk.cache.contains_key(key.as_ref()))
                .fold((0usize, 0usize), |(count, bytes), key| {
                    (count + 1, bytes + key.len())
                });
            keys_len += pending_only_key_bytes
                + sk.cache.overhead_bytes()
                + crate::stats::hash_table_bytes(sk.dirty.capacity(), size_of::<Arc<str>>())
                + sk.wire_gate_pending.table_bytes()
                + crate::stats::hash_table_bytes(
                    sk.pending_distributions.capacity(),
                    size_of::<(Arc<str>, Arc<[u8]>)>(),
                );
            (
                (sk.cache.len() + pending_only_count) as u64,
                keys_len,
                pending_bytes,
                recs,
            )
        };
        let sk_bytes: usize = sk_keys_len
            + sk_pending_bytes
            + sk_recs.iter().map(|r| r.estimated_size()).sum::<usize>();
        let sender_keys = CollectionStats::new(sk_count, sk_bytes as u64);

        (sessions, identities, sender_keys)
    }

    /// A lossy discard must invalidate exact-reload trust.
    pub async fn clear(&self) {
        self.clear_with_incarnation(new_store_incarnation()).await;
    }

    async fn clear_with_incarnation(&self, incarnation: StoreIncarnation) {
        let _identity_change = self.identity_continuity.changing([]);
        self.session_recovery_generation
            .fetch_add(1, Ordering::AcqRel);
        // Advance the PQ generation before touching the flush lock. A
        // durable write that already passed its fence and commits while
        // this clear waits re-retains its change under the new generation
        // on completion, so the replacement stays recoverable; writes that
        // have not started are fenced by the generation check.
        if let Some(pending) = self.pq_identity_changes_if_initialized() {
            pending.clear();
        }
        // The flush lock itself is still awaited, so an in-flight flush
        // snapshot always lands before the discard. Callers that need a
        // bounded teardown race this future against their own deadline;
        // the generation bumps above take effect even when it is dropped,
        // and a stalled durable write keeps owning ordering against any
        // successor behind the same gate. A cancelled clear leaves the
        // discard pending: the next checkout completes it before minting
        // a token, so a fresh checkout never carries the stale generation.
        self.finish_discard(incarnation).await;
    }

    /// The discard itself, under the flush lock so an in-flight flush
    /// snapshot lands before it and a stalled durable write stays ordered
    /// ahead of any successor. The sessions discard runs last: it is the
    /// step that re-aligns the checkout generation, so a cancellation at
    /// any earlier store still reads as owed and the next checkout
    /// completes the whole discard instead of leaving identities or
    /// sender keys resident behind a supposedly finished reset.
    async fn finish_discard(&self, incarnation: StoreIncarnation) {
        let _flush_guard = self.flush_lock.lock().await;
        let generation = {
            let sessions = self.lock_sessions().await;
            let generation = self.session_recovery_generation.load(Ordering::Acquire);
            if sessions.checkout_generation == generation {
                // Already discarded: a concurrent completer or the clear
                // itself landed it while this caller waited on the gate.
                // Running the discard again would erase sessions and
                // identities installed since.
                return;
            }
            generation
        };
        self.identities.lock().await.clear();
        self.sender_keys.lock().await.discard(incarnation);
        self.has_pending_sender_key_distributions
            .store(false, Ordering::Release);
        let mut sessions = self.lock_sessions().await;
        let mut pending = self.pending_session_restores();
        pending.clear();
        self.has_pending_session_restores
            .store(false, Ordering::Release);
        sessions.discard(incarnation, generation);
    }

    /// Complete a discard a cancelled clear left pending, under the same
    /// flush gate. The incarnation is fresh: any new one discards the old
    /// state just as the cancelled clear's would have.
    async fn complete_pending_discard(&self) {
        // A discard is owed exactly while the checkout generation trails
        // the recovery generation a clear advanced before waiting. The
        // finish below re-aligns them under the sessions lock.
        let owed = {
            let state = self.lock_sessions().await;
            state.checkout_generation != self.session_recovery_generation.load(Ordering::Acquire)
        };
        if owed {
            self.finish_discard(new_store_incarnation()).await;
        }
    }

    /// Only a discard can make a post-flush write's stale snapshot reloadable.
    #[doc(hidden)]
    pub async fn clear_after_flush(&self) {
        let _flush_guard = self.flush_lock.lock().await;
        let mut sessions = self.lock_sessions().await;
        if sessions.dirty.is_empty()
            && sessions.deleted.is_empty()
            && sessions.reservation_pending.is_empty()
        {
            sessions.clear_clean_entries();
            if sessions.cache.is_empty() {
                sessions.removed_prekeys.clear();
            }
        }
        drop(sessions);

        let mut identities = self.identities.lock().await;
        if identities.dirty.is_empty() && identities.deleted.is_empty() {
            identities.clear();
        }
        drop(identities);

        let mut sender_keys = self.sender_keys.lock().await;
        if sender_keys.dirty.is_empty()
            && sender_keys.wire_gate_pending.is_empty()
            && sender_keys.pending_distributions.is_empty()
        {
            sender_keys.clear();
            self.has_pending_sender_key_distributions
                .store(false, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod sender_key_lock_tests {
    use super::*;
    use crate::libsignal::store::sender_key_name::SenderKeyName;
    use crate::store::error::Result as StoreResult;
    use bytes::Bytes;

    struct BlockingSessionLookup {
        started: async_lock::Barrier,
        release: async_lock::Barrier,
        batch_rows: Vec<(Arc<str>, Bytes)>,
        identity_rows: Vec<(Arc<str>, IdentityKeyBytes)>,
    }

    impl BlockingSessionLookup {
        fn new() -> Self {
            Self {
                started: async_lock::Barrier::new(2),
                release: async_lock::Barrier::new(2),
                batch_rows: Vec::new(),
                identity_rows: Vec::new(),
            }
        }
    }

    #[async_trait::async_trait]
    impl SignalStore for BlockingSessionLookup {
        async fn put_identity(&self, _: &str, _: IdentityKeyBytes) -> StoreResult<()> {
            unreachable!()
        }

        async fn load_identity(&self, _: &str) -> StoreResult<Option<IdentityKeyBytes>> {
            unreachable!()
        }

        async fn load_identities_batch(
            &self,
            _: &[Arc<str>],
        ) -> StoreResult<Option<Vec<(Arc<str>, IdentityKeyBytes)>>> {
            self.started.wait().await;
            self.release.wait().await;
            Ok(Some(self.identity_rows.clone()))
        }

        async fn delete_identity(&self, _: &str) -> StoreResult<()> {
            unreachable!()
        }

        async fn get_session(&self, _: &str) -> StoreResult<Option<Bytes>> {
            self.started.wait().await;
            self.release.wait().await;
            Ok(None)
        }

        async fn get_sessions_batch(&self, _: &[Arc<str>]) -> StoreResult<Vec<(Arc<str>, Bytes)>> {
            Ok(self.batch_rows.clone())
        }

        async fn has_session(&self, _: &str) -> StoreResult<bool> {
            self.started.wait().await;
            self.release.wait().await;
            Ok(false)
        }

        async fn put_session(&self, _: &str, _: &[u8]) -> StoreResult<()> {
            unreachable!()
        }

        async fn delete_session(&self, _: &str) -> StoreResult<()> {
            unreachable!()
        }

        async fn store_prekey(&self, _: u32, _: &[u8], _: PreKeyUploadState) -> StoreResult<()> {
            unreachable!()
        }

        async fn load_prekey(&self, _: u32) -> StoreResult<Option<Bytes>> {
            unreachable!()
        }

        async fn mark_prekeys_uploaded(&self, _: &[u32]) -> StoreResult<()> {
            unreachable!()
        }

        async fn remove_prekey(&self, _: u32) -> StoreResult<()> {
            unreachable!()
        }

        async fn get_max_prekey_id(&self) -> StoreResult<u32> {
            unreachable!()
        }

        async fn store_signed_prekey(&self, _: u32, _: &[u8]) -> StoreResult<()> {
            unreachable!()
        }

        async fn load_signed_prekey(&self, _: u32) -> StoreResult<Option<Vec<u8>>> {
            unreachable!()
        }

        async fn load_all_signed_prekeys(&self) -> StoreResult<Vec<(u32, Vec<u8>)>> {
            unreachable!()
        }

        async fn remove_signed_prekey(&self, _: u32) -> StoreResult<()> {
            unreachable!()
        }

        async fn put_sender_key(&self, _: &str, _: &[u8]) -> StoreResult<()> {
            unreachable!()
        }

        async fn get_sender_key(&self, _: &str) -> StoreResult<Option<Vec<u8>>> {
            unreachable!()
        }

        async fn delete_sender_key(&self, _: &str) -> StoreResult<()> {
            unreachable!()
        }
    }

    /// Sender-key backend whose read parks until every expected reader has
    /// arrived, so a test can prove that N cold readers reach it concurrently
    /// rather than queueing on the global cache mutex.
    struct GatedSenderKeyLookup {
        arrived: async_lock::Barrier,
        release: async_lock::Barrier,
        hits: std::sync::atomic::AtomicUsize,
        gated_reads: usize,
        payload: SyncMutex<Option<Vec<u8>>>,
    }

    impl GatedSenderKeyLookup {
        fn new(readers: usize, payload: Option<Vec<u8>>) -> Self {
            Self::with_rounds(readers, readers, payload)
        }

        /// `readers` sizes the rendezvous (plus the driving test task);
        /// `gated_reads` is how many backend calls park on it, which is a
        /// different number when one reader is made to read repeatedly.
        fn with_rounds(readers: usize, gated_reads: usize, payload: Option<Vec<u8>>) -> Self {
            Self {
                arrived: async_lock::Barrier::new(readers + 1),
                release: async_lock::Barrier::new(readers + 1),
                hits: std::sync::atomic::AtomicUsize::new(0),
                gated_reads,
                payload: SyncMutex::new(payload),
            }
        }

        fn hits(&self) -> usize {
            self.hits.load(Ordering::Relaxed)
        }

        /// Model the flush that makes a concurrent write durable, so a reader
        /// forced to read again sees what a real backend would now hold.
        fn set_payload(&self, payload: Option<Vec<u8>>) {
            *self.payload.lock().unwrap_or_else(|p| p.into_inner()) = payload;
        }
    }

    #[async_trait::async_trait]
    impl SignalStore for GatedSenderKeyLookup {
        async fn get_sender_key(&self, _: &str) -> StoreResult<Option<Vec<u8>>> {
            // Only the first round is gated. A reader whose install loses the
            // epoch check reads again, and that retry must not wait on a
            // rendezvous the test has already passed through.
            let hit = self.hits.fetch_add(1, Ordering::Relaxed);
            // Sampled before parking: these bytes belong to the moment the read
            // started, so a write landing while we are gated is invisible here
            // and visible to the next call, as a real backend behaves.
            let sampled = self
                .payload
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            if hit < self.gated_reads {
                self.arrived.wait().await;
                self.release.wait().await;
            }
            Ok(sampled)
        }

        async fn put_identity(&self, _: &str, _: IdentityKeyBytes) -> StoreResult<()> {
            unreachable!()
        }
        async fn load_identity(&self, _: &str) -> StoreResult<Option<IdentityKeyBytes>> {
            unreachable!()
        }
        async fn delete_identity(&self, _: &str) -> StoreResult<()> {
            unreachable!()
        }
        async fn get_session(&self, _: &str) -> StoreResult<Option<Bytes>> {
            unreachable!()
        }
        async fn put_session(&self, _: &str, _: &[u8]) -> StoreResult<()> {
            unreachable!()
        }
        async fn delete_session(&self, _: &str) -> StoreResult<()> {
            unreachable!()
        }
        async fn store_prekey(&self, _: u32, _: &[u8], _: PreKeyUploadState) -> StoreResult<()> {
            unreachable!()
        }
        async fn load_prekey(&self, _: u32) -> StoreResult<Option<Bytes>> {
            unreachable!()
        }
        async fn mark_prekeys_uploaded(&self, _: &[u32]) -> StoreResult<()> {
            unreachable!()
        }
        async fn remove_prekey(&self, _: u32) -> StoreResult<()> {
            unreachable!()
        }
        async fn get_max_prekey_id(&self) -> StoreResult<u32> {
            unreachable!()
        }
        async fn store_signed_prekey(&self, _: u32, _: &[u8]) -> StoreResult<()> {
            unreachable!()
        }
        async fn load_signed_prekey(&self, _: u32) -> StoreResult<Option<Vec<u8>>> {
            unreachable!()
        }
        async fn load_all_signed_prekeys(&self) -> StoreResult<Vec<(u32, Vec<u8>)>> {
            unreachable!()
        }
        async fn remove_signed_prekey(&self, _: u32) -> StoreResult<()> {
            unreachable!()
        }
        /// A flush writes through here, so the payload a later read samples is
        /// the one the flush persisted, as a real backend behaves.
        async fn put_sender_key(&self, _: &str, record: &[u8]) -> StoreResult<()> {
            self.set_payload(Some(record.to_vec()));
            Ok(())
        }
        async fn delete_sender_key(&self, _: &str) -> StoreResult<()> {
            self.set_payload(None);
            Ok(())
        }
    }

    fn sender_key_record_with_chain(chain_id: u32) -> SenderKeyRecord {
        use crate::libsignal::protocol::KeyPair;
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let kp = KeyPair::generate(&mut rng);
        let mut record = SenderKeyRecord::new_empty();
        record
            .add_sender_key_state(
                3,
                chain_id,
                0,
                &[7u8; 32],
                kp.public_key,
                Some(kp.private_key),
            )
            .expect("valid sender key state");
        record
    }

    fn chain_id_of(record: &SenderKeyRecord) -> u32 {
        record
            .sender_key_state()
            .expect("record must carry a state")
            .chain_id()
    }

    /// The report has to charge what the allocator is holding, not what the
    /// entries measure: a `HashMap` of n identities owns more buckets than n,
    /// and the dirty set, the user index and the pre-wire gate beside it are
    /// allocations too. Before these were counted the identity store reported
    /// only its keys and payloads — which is exactly the figure that stays
    /// quiet while the tables are what is growing.
    #[tokio::test]
    async fn identity_report_charges_the_tables_not_just_the_entries() {
        const IDENTITIES: usize = 200;

        let cache = SignalStoreCache::new();
        let mut entry_bytes = 0usize;
        for i in 0..IDENTITIES {
            let address = format!("1999555{i:04}:0");
            entry_bytes += address.len() + 32;
            cache
                .put_identity(&ProtocolAddress::new(&address, 0.into()), &[7u8; 32])
                .await;
        }

        let (_, identities, _) = cache.memory_stats().await;
        assert_eq!(identities.entries, IDENTITIES as u64);
        assert!(
            identities.bytes > entry_bytes as u64,
            "the report must exceed the {entry_bytes} B of keys and payloads it holds, \
             got {}",
            identities.bytes
        );
    }

    /// A distribution is retained when its durability gate fails, which can
    /// land before the record itself reaches the cache. Both orders must end
    /// up sharing one `Arc<str>`: two allocations for one address is a real
    /// (if small) waste, and it also makes `memory_stats` charge the string
    /// once for storage it holds twice.
    #[tokio::test]
    async fn pending_distribution_and_cache_share_one_key() {
        for pending_first in [true, false] {
            let cache = SignalStoreCache::new();
            let name =
                SenderKeyName::from_parts("19995550001@g.us", "19995550002@s.whatsapp.net:0");

            let retain = || async {
                cache
                    .cache_pending_sender_key_distribution(&name, Arc::from(&[1u8, 2, 3][..]))
                    .await
            };
            let store = || async {
                cache
                    .put_sender_key(&name, sender_key_record_with_chain(3))
                    .await
            };

            if pending_first {
                retain().await;
                store().await;
            } else {
                store().await;
                retain().await;
            }

            let state = cache.sender_keys.lock().await;
            let (cache_key, _) = state
                .cache
                .get_key_value(name.cache_key())
                .expect("record cached");
            let (pending_key, _) = state
                .pending_distributions
                .get_key_value(name.cache_key())
                .expect("distribution retained");
            assert!(
                Arc::ptr_eq(cache_key, pending_key),
                "pending_first={pending_first}: the two sides must share one allocation"
            );
        }
    }

    /// The third way a record reaches the cache: not a `put`, but a cold read
    /// populating it from the backend. It has to canonicalize too, or a
    /// distribution retained while the record was still cold leaves the store
    /// holding two keys for one address.
    #[tokio::test]
    async fn a_cold_load_reuses_a_pending_distribution_key() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let name = SenderKeyName::from_parts("19995550001@g.us", "19995550002@s.whatsapp.net:0");
        backend
            .put_sender_key(
                name.cache_key(),
                &sender_key_record_with_chain(5)
                    .serialize()
                    .expect("serialize record"),
            )
            .await
            .expect("seed backend");

        // Retained first, so the pending map owns the only key for this
        // address when the cold load goes to insert its own.
        cache
            .cache_pending_sender_key_distribution(&name, Arc::from(&[9u8, 8][..]))
            .await;
        cache
            .get_sender_key(&name, &backend)
            .await
            .expect("cold load")
            .expect("record present");

        let state = cache.sender_keys.lock().await;
        let (cache_key, _) = state
            .cache
            .get_key_value(name.cache_key())
            .expect("record cached");
        let (pending_key, _) = state
            .pending_distributions
            .get_key_value(name.cache_key())
            .expect("distribution retained");
        assert!(
            Arc::ptr_eq(cache_key, pending_key),
            "the cold load must adopt the pending key, not allocate a second"
        );
    }

    #[tokio::test]
    async fn cold_sender_key_miss_loads_from_the_backend() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let name = SenderKeyName::from_parts("19995550001@g.us", "19995550002@s.whatsapp.net:0");
        let stored = sender_key_record_with_chain(7);
        backend
            .put_sender_key(
                name.cache_key(),
                &stored.serialize().expect("serialize record"),
            )
            .await
            .expect("seed backend");

        let loaded = cache
            .get_sender_key(&name, &backend)
            .await
            .expect("cold load")
            .expect("record present");
        assert_eq!(chain_id_of(&loaded), 7);

        // Second read is a cache hit and must agree with the first.
        let warm = cache
            .get_sender_key(&name, &backend)
            .await
            .expect("warm load")
            .expect("record present");
        assert_eq!(chain_id_of(&warm), 7);
    }

    #[tokio::test]
    async fn invalid_stored_sender_key_keeps_signal_error() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let name = SenderKeyName::from_parts("19995550003@g.us", "19995550004@s.whatsapp.net:0");
        backend
            .put_sender_key(name.cache_key(), &[0xff])
            .await
            .unwrap();
        assert!(matches!(
            cache.get_sender_key(&name, &backend).await,
            Err(SenderKeyCacheError::Signal(_))
        ));
    }

    #[tokio::test]
    async fn concurrent_cold_sender_key_readers_share_one_cached_value() {
        let cache = Arc::new(SignalStoreCache::new());
        let stored = sender_key_record_with_chain(11);
        let backend = Arc::new(GatedSenderKeyLookup::new(
            2,
            Some(stored.serialize().expect("serialize record")),
        ));
        let name = Arc::new(SenderKeyName::from_parts(
            "19995550003@g.us",
            "19995550004@s.whatsapp.net:0",
        ));

        let readers: Vec<_> = (0..2)
            .map(|_| {
                let (cache, backend, name) = (cache.clone(), backend.clone(), name.clone());
                tokio::spawn(async move { cache.get_sender_key(&name, &*backend).await })
            })
            .collect();

        // Both readers must reach the backend: with the lock held across the
        // round-trip the second would still be queued and this would not
        // rendezvous.
        backend.arrived.wait().await;
        backend.release.wait().await;

        for reader in readers {
            let record = reader
                .await
                .expect("reader task")
                .expect("cold load")
                .expect("record present");
            assert_eq!(chain_id_of(&record), 11);
        }
        assert_eq!(backend.hits(), 2, "both readers should consult the backend");

        let cached = cache
            .get_sender_key(&name, &*backend)
            .await
            .expect("warm load")
            .expect("record present");
        assert_eq!(chain_id_of(&cached), 11, "cache must hold a single value");
    }

    #[tokio::test]
    async fn a_late_sender_key_reader_does_not_overwrite_a_concurrent_put() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedSenderKeyLookup::new(
            1,
            Some(
                sender_key_record_with_chain(1)
                    .serialize()
                    .expect("serialize record"),
            ),
        ));
        let name = Arc::new(SenderKeyName::from_parts(
            "19995550005@g.us",
            "19995550006@s.whatsapp.net:0",
        ));

        let reader = tokio::spawn({
            let (cache, backend, name) = (cache.clone(), backend.clone(), name.clone());
            async move { cache.get_sender_key(&name, &*backend).await }
        });

        backend.arrived.wait().await;
        // The reader is parked inside the backend: a writer must be able to
        // take the cache mutex right now, and must win the re-check.
        cache
            .put_sender_key(&name, sender_key_record_with_chain(2))
            .await;
        backend.release.wait().await;

        let observed = reader
            .await
            .expect("reader task")
            .expect("cold load")
            .expect("record present");
        assert_eq!(chain_id_of(&observed), 2, "reader must yield to the writer");

        let cached = cache
            .get_sender_key(&name, &*backend)
            .await
            .expect("warm load")
            .expect("record present");
        assert_eq!(chain_id_of(&cached), 2, "stale backend read must not land");
    }

    #[tokio::test]
    async fn a_late_sender_key_reader_does_not_resurrect_a_concurrent_delete() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedSenderKeyLookup::new(
            1,
            Some(
                sender_key_record_with_chain(3)
                    .serialize()
                    .expect("serialize record"),
            ),
        ));
        let name = Arc::new(SenderKeyName::from_parts(
            "19995550007@g.us",
            "19995550008@s.whatsapp.net:0",
        ));

        let reader = tokio::spawn({
            let (cache, backend, name) = (cache.clone(), backend.clone(), name.clone());
            async move { cache.get_sender_key(&name, &*backend).await }
        });

        backend.arrived.wait().await;
        cache.delete_sender_key(name.cache_key()).await;
        backend.release.wait().await;

        assert!(
            reader
                .await
                .expect("reader task")
                .expect("cold load")
                .is_none(),
            "reader must observe the delete, not the row it read before it"
        );
        assert!(
            cache
                .get_sender_key(&name, &*backend)
                .await
                .expect("warm load")
                .is_none(),
            "the tombstone must survive the late reader"
        );
    }

    /// The dangerous shape behind a re-check that only looks for an entry: a
    /// newer record is written, flushed and then dropped by a clean removal
    /// while a cold read is in flight. The slot is absent again at re-check,
    /// but the reader's bytes predate the write, and a clean removal keeps the
    /// incarnation, so installing them would be trusted as an exact reload and
    /// could resume an already-published iteration.
    #[tokio::test]
    async fn a_write_dropped_by_eviction_is_not_replaced_by_the_stale_read() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedSenderKeyLookup::new(
            1,
            Some(
                sender_key_record_with_chain(1)
                    .serialize()
                    .expect("serialize record"),
            ),
        ));
        let name = Arc::new(SenderKeyName::from_parts(
            "19995550009@g.us",
            "19995550010@s.whatsapp.net:0",
        ));

        let reader = tokio::spawn({
            let (cache, backend, name) = (cache.clone(), backend.clone(), name.clone());
            async move { cache.get_sender_key(&name, &*backend).await }
        });

        backend.arrived.wait().await;
        // A newer chain lands, is flushed (so the backend now holds it), then
        // leaves the cache entirely as a clean entry.
        cache
            .put_sender_key(&name, sender_key_record_with_chain(2))
            .await;
        backend.set_payload(Some(
            sender_key_record_with_chain(2)
                .serialize()
                .expect("serialize record"),
        ));
        cache.drop_clean_sender_key_for_test(name.cache_key()).await;
        backend.release.wait().await;

        let observed = reader
            .await
            .expect("reader task")
            .expect("cold load")
            .expect("record present");
        assert_eq!(
            chain_id_of(&observed),
            2,
            "the pre-write bytes must not survive a removal that happened after them"
        );
        let cached = cache
            .get_sender_key(&name, &*backend)
            .await
            .expect("warm load")
            .expect("record present");
        assert_eq!(chain_id_of(&cached), 2, "a stale record must not be cached");
    }

    /// A cold read that is cancelled mid-backend must leave no bookkeeping
    /// behind: the removal window is fixed-size and reader-agnostic, so a
    /// dropped future cannot strand state that would pin its chain to the slow
    /// path or grow the cache.
    #[tokio::test]
    async fn a_cancelled_cold_read_leaves_no_bookkeeping() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedSenderKeyLookup::with_rounds(
            1,
            1,
            Some(
                sender_key_record_with_chain(4)
                    .serialize()
                    .expect("serialize record"),
            ),
        ));
        let name = Arc::new(SenderKeyName::from_parts(
            "19995550017@g.us",
            "19995550018@s.whatsapp.net:0",
        ));

        let reader = tokio::spawn({
            let (cache, backend, name) = (cache.clone(), backend.clone(), name.clone());
            async move { cache.get_sender_key(&name, &*backend).await }
        });
        backend.arrived.wait().await;
        // Drop the future while it is parked inside the backend.
        reader.abort();
        let _ = reader.await;

        // A fresh read of the same chain must take the unlocked path and
        // install on its first attempt, exactly as if nothing had happened.
        let hits_before = backend.hits();
        let observed = cache
            .get_sender_key(&name, &*backend)
            .await
            .expect("cold load")
            .expect("record present");
        assert_eq!(chain_id_of(&observed), 4);
        assert_eq!(
            backend.hits() - hits_before,
            1,
            "a cancelled read must not push later reads onto the retry path"
        );
    }

    /// The keyed removal path is what the other race tests drive. `clear` and
    /// `retain` cannot name the keys they drop, so they take a separate branch
    /// that concedes every in-flight reader — and that is the branch where a
    /// missing bump would let pre-write bytes be adopted as an exact reload.
    /// Drives it through the real flush-then-`clear_after_flush` sequence.
    #[tokio::test]
    async fn a_write_dropped_by_clear_after_flush_is_not_replaced_by_the_stale_read() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedSenderKeyLookup::new(
            1,
            Some(
                sender_key_record_with_chain(1)
                    .serialize()
                    .expect("serialize record"),
            ),
        ));
        let name = Arc::new(SenderKeyName::from_parts(
            "19995550019@g.us",
            "19995550020@s.whatsapp.net:0",
        ));

        let reader = tokio::spawn({
            let (cache, backend, name) = (cache.clone(), backend.clone(), name.clone());
            async move { cache.get_sender_key(&name, &*backend).await }
        });

        backend.arrived.wait().await;
        // A newer chain lands, is flushed (which writes it through to the
        // backend), and teardown then drops it from the cache — the opaque
        // removal path, not the keyed one.
        cache
            .put_sender_key(&name, sender_key_record_with_chain(2))
            .await;
        cache.flush(&*backend).await.expect("flush");
        cache.clear_after_flush().await;
        backend.release.wait().await;

        let observed = reader
            .await
            .expect("reader task")
            .expect("cold load")
            .expect("record present");
        assert_eq!(
            chain_id_of(&observed),
            2,
            "an unnamed removal must still reject bytes that predate the write"
        );
    }

    /// The removal signal is per key: churn on other chains, which is the
    /// normal state of a cache at its eviction watermark, must not cost an
    /// unrelated cold reader its unlocked install.
    #[tokio::test]
    async fn churn_on_other_chains_does_not_force_a_reread() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedSenderKeyLookup::new(
            1,
            Some(
                sender_key_record_with_chain(5)
                    .serialize()
                    .expect("serialize record"),
            ),
        ));
        let name = Arc::new(SenderKeyName::from_parts(
            "19995550013@g.us",
            "19995550014@s.whatsapp.net:0",
        ));
        let other = SenderKeyName::from_parts("19995550015@g.us", "19995550016@s.whatsapp.net:0");

        let reader = tokio::spawn({
            let (cache, backend, name) = (cache.clone(), backend.clone(), name.clone());
            async move { cache.get_sender_key(&name, &*backend).await }
        });

        backend.arrived.wait().await;
        // A whole write-and-drop cycle on a different chain.
        cache
            .put_sender_key(&other, sender_key_record_with_chain(9))
            .await;
        cache
            .drop_clean_sender_key_for_test(other.cache_key())
            .await;
        backend.release.wait().await;

        let observed = reader
            .await
            .expect("reader task")
            .expect("cold load")
            .expect("record present");
        assert_eq!(chain_id_of(&observed), 5);
        assert_eq!(
            backend.hits(),
            1,
            "an unrelated chain's removal must not invalidate this read"
        );
    }

    /// Losing the epoch check on every unlocked attempt drops through to the
    /// read taken under the lock, which cannot be raced. That path installs
    /// without an epoch check precisely because nothing can intervene, so it
    /// needs its own coverage rather than inheriting the loop's.
    #[tokio::test]
    async fn a_read_that_loses_every_race_falls_back_to_the_locked_path() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedSenderKeyLookup::with_rounds(
            1,
            // Gate exactly the unlocked attempts; the locked fallback then runs
            // ungated, as a real backend would.
            UNLOCKED_COLD_READ_ATTEMPTS,
            Some(
                sender_key_record_with_chain(1)
                    .serialize()
                    .expect("serialize record"),
            ),
        ));
        let name = Arc::new(SenderKeyName::from_parts(
            "19995550011@g.us",
            "19995550012@s.whatsapp.net:0",
        ));

        let reader = tokio::spawn({
            let (cache, backend, name) = (cache.clone(), backend.clone(), name.clone());
            async move { cache.get_sender_key(&name, &*backend).await }
        });

        // Invalidate this key on every attempt, so no unlocked install survives.
        for chain in 2..=(UNLOCKED_COLD_READ_ATTEMPTS as u32 + 1) {
            backend.arrived.wait().await;
            cache
                .put_sender_key(&name, sender_key_record_with_chain(chain))
                .await;
            backend.set_payload(Some(
                sender_key_record_with_chain(chain)
                    .serialize()
                    .expect("serialize record"),
            ));
            cache.drop_clean_sender_key_for_test(name.cache_key()).await;
            backend.release.wait().await;
        }

        let observed = reader
            .await
            .expect("reader task")
            .expect("cold load")
            .expect("record present");
        let latest = UNLOCKED_COLD_READ_ATTEMPTS as u32 + 1;
        assert_eq!(
            chain_id_of(&observed),
            latest,
            "the locked fallback must return the current record"
        );
        assert!(
            backend.hits() > UNLOCKED_COLD_READ_ATTEMPTS,
            "the locked fallback must have read the backend itself"
        );
    }

    #[tokio::test]
    async fn the_user_index_never_misses_state_across_the_mutation_paths() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();

        // Every public path that can put an address into either scanned store
        // must leave the user answerable without a backend probe.
        let session_user = "19995551001";
        let session_addr =
            ProtocolAddress::new(&format!("{session_user}@s.whatsapp.net"), 0.into());
        cache
            .put_session(&session_addr, SessionRecord::new_fresh())
            .await;
        assert!(
            cache
                .has_state_for_user(session_user, &backend)
                .await
                .unwrap()
        );

        let deleted_user = "19995551002";
        let deleted_addr =
            ProtocolAddress::new(&format!("{deleted_user}@s.whatsapp.net"), 0.into());
        cache.delete_session(&deleted_addr).await;
        assert!(
            cache
                .has_state_for_user(deleted_user, &backend)
                .await
                .unwrap()
        );

        let identity_user = "19995551003";
        let identity_addr =
            ProtocolAddress::new(&format!("{identity_user}@s.whatsapp.net"), 0.into());
        cache.put_identity(&identity_addr, &[3u8; 32]).await;
        assert!(
            cache
                .has_state_for_user(identity_user, &backend)
                .await
                .unwrap()
        );

        let probed_user = "19995551004";
        let probed_addr = ProtocolAddress::new(&format!("{probed_user}@s.whatsapp.net"), 0.into());
        cache.has_session(&probed_addr, &backend).await.unwrap();
        assert!(
            cache
                .has_state_for_user(probed_user, &backend)
                .await
                .unwrap()
        );

        let checked_out_user = "19995551005";
        let checked_out_addr =
            ProtocolAddress::new(&format!("{checked_out_user}@s.whatsapp.net"), 0.into());
        let (_, checkout) = cache
            .checkout_session(&checked_out_addr, &backend)
            .await
            .unwrap();
        assert!(
            cache
                .has_state_for_user(checked_out_user, &backend)
                .await
                .unwrap()
        );
        cache.cancel_session_checkout(&checked_out_addr, checkout);
        assert!(
            cache
                .has_state_for_user(checked_out_user, &backend)
                .await
                .unwrap()
        );

        // A user with no state anywhere still answers false.
        assert!(
            !cache
                .has_state_for_user("19995559999", &backend)
                .await
                .unwrap()
        );

        // An addressed-device JID renders as `user:device@server.N`, so both
        // `user` and `user:device` prefix-match it under the scan predicate.
        // Only the first is an index key; the second must be conceded rather
        // than denied, which is the one false negative available here.
        let device_addr = ProtocolAddress::new("19995551006:5@c.us", 0.into());
        cache
            .put_session(&device_addr, SessionRecord::new_fresh())
            .await;
        assert!(
            cache
                .has_state_for_user("19995551006", &backend)
                .await
                .unwrap()
        );

        let with_device = "19995551006:5";
        assert!(
            protocol_address_matches_user(device_addr.as_str(), with_device),
            "the scan predicate matches this user, so the index must not deny it"
        );
        assert!(
            cache
                .has_state_for_user(with_device, &backend)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn the_user_index_survives_eviction_and_defers_to_the_backend_when_cold() {
        let cache = SignalStoreCache::with_max_entries(8);
        let backend = crate::store::in_memory::InMemoryBackend::new();

        // A dirty entry is never evicted, so this user must stay answerable
        // from the index no matter how much churn follows.
        let pinned_user = "19995552000";
        let pinned_addr = ProtocolAddress::new(&format!("{pinned_user}@s.whatsapp.net"), 0.into());
        cache
            .put_session(&pinned_addr, SessionRecord::new_fresh())
            .await;

        // A user whose only entry is clean, so eviction can drop it. Give it
        // durable state so the probe has something truthful to report.
        let evicted_user = "19995552001";
        let evicted_addr =
            ProtocolAddress::new(&format!("{evicted_user}@s.whatsapp.net"), 0.into());
        backend
            .put_identity(
                evicted_addr.as_str(),
                IdentityKeyBytes::from_bytes([9u8; 32]),
            )
            .await
            .unwrap();
        cache.has_session(&evicted_addr, &backend).await.unwrap();

        // Churn well past the high watermark so eviction and index compaction
        // both run repeatedly.
        for i in 100..400 {
            let addr = ProtocolAddress::new(&format!("1999555{i:04}@s.whatsapp.net"), 0.into());
            cache.has_session(&addr, &backend).await.unwrap();
            assert!(cache.sessions.lock().await.cache.len() <= high_watermark(8));
        }

        assert!(
            cache
                .has_state_for_user(pinned_user, &backend)
                .await
                .unwrap(),
            "a still-cached user must stay answerable from the index"
        );
        assert!(
            cache
                .has_state_for_user(evicted_user, &backend)
                .await
                .unwrap(),
            "an evicted user's durable state must still be found via the probe"
        );
        assert!(
            !cache
                .has_state_for_user("19995559998", &backend)
                .await
                .unwrap(),
            "a user with no state anywhere must answer false"
        );

        // A lossy reset drops the index with the cache; the probe is then the
        // only source of truth, and must still find durable state.
        cache.clear().await;
        assert!(
            cache
                .has_state_for_user(evicted_user, &backend)
                .await
                .unwrap(),
            "durable state must be found through the probe with a cold index"
        );
    }

    async fn wait_for_lock_waiter(lock: &Arc<Mutex<()>>, baseline: usize) {
        for _ in 0..10_000 {
            if Arc::strong_count(lock) > baseline {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("task did not reach the contested lock");
    }

    #[tokio::test]
    async fn same_name_shares_one_lock() {
        let cache = SignalStoreCache::new();
        let a = SenderKeyName::from_parts("g1@g.us", "u1@s.whatsapp.net:0");
        let b = SenderKeyName::from_parts("g2@g.us", "u1@s.whatsapp.net:0");

        let l1 = cache.sender_key_lock(&a).await;
        let l2 = cache.sender_key_lock(&a).await;
        let l3 = cache.sender_key_lock(&b).await;

        assert!(Arc::ptr_eq(&l1, &l2), "same name must share one lock");
        assert!(!Arc::ptr_eq(&l1, &l3), "different names must not share");
    }

    #[tokio::test]
    async fn same_name_lock_is_mutually_exclusive() {
        let cache = SignalStoreCache::new();
        let name = SenderKeyName::from_parts("g@g.us", "u@s.whatsapp.net:0");
        let lock = cache.sender_key_lock(&name).await;

        let guard = lock.lock().await;
        assert!(
            lock.try_lock().is_none(),
            "held lock must block a second acquire"
        );
        drop(guard);
        assert!(lock.try_lock().is_some(), "released lock must reacquire");
    }

    #[tokio::test]
    async fn registry_scan_keeps_contended_lock_and_cancelled_waiter_is_clean() {
        let cache = SignalStoreCache::with_max_entries(2);
        let name = SenderKeyName::from_parts("g", "u");
        let held = cache.sender_key_lock(&name).await;
        let guard = held.lock().await;
        let other = cache.shared_named_lock("b").await;
        let idle = cache.shared_named_lock("c").await;
        let idle_weak = Arc::downgrade(&idle);
        drop(idle);

        // The waiter gets the registry hit and parks on the per-key lock
        // within a single poll. Nothing yields in between.
        let mut waiter = Box::pin(async {
            let lock = cache.sender_key_lock(&name).await;
            {
                let _guard = lock.lock().await;
            }
            lock
        });
        assert!(
            futures::poll!(&mut waiter).is_pending(),
            "waiter did not park on the held per-key lock"
        );

        // One capacity scan while the waiter is contended: the idle entry
        // goes, both held locks keep their identity.
        let trigger = cache.shared_named_lock("z").await;

        assert!(idle_weak.upgrade().is_none());
        assert!(Arc::ptr_eq(&held, &cache.sender_key_lock(&name).await));
        assert!(Arc::ptr_eq(&other, &cache.shared_named_lock("b").await));
        assert!(!Arc::ptr_eq(&trigger, &held));
        assert!(held.try_lock().is_none(), "per-key lock lost exclusion");

        drop(waiter);
        assert!(
            held.try_lock().is_none(),
            "waiter cancellation freed the lock"
        );
        drop(guard);
        assert!(
            held.try_lock().is_some(),
            "per-key lock never became free after release"
        );
    }

    #[tokio::test]
    async fn delete_waits_for_the_chain_lock() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let name = SenderKeyName::from_parts("g@g.us", "u@s.whatsapp.net:0");
        cache
            .put_sender_key(&name, SenderKeyRecord::new_empty())
            .await;

        let lock = cache.sender_key_lock(&name).await;
        let held = lock.lock().await;
        let lock_refs = Arc::strong_count(&lock);
        let started = Arc::new(async_lock::Barrier::new(2));
        let task = tokio::spawn({
            let cache = cache.clone();
            let started = started.clone();
            let cache_key = name.cache_key().to_string();
            async move {
                started.wait().await;
                cache.delete_sender_key(&cache_key).await;
            }
        });

        started.wait().await;
        wait_for_lock_waiter(&lock, lock_refs).await;
        assert!(
            cache
                .get_sender_key(&name, &backend)
                .await
                .unwrap()
                .is_some(),
            "delete must wait for the in-flight chain mutation"
        );

        drop(held);
        task.await.expect("delete task");
        assert!(
            cache
                .get_sender_key(&name, &backend)
                .await
                .unwrap()
                .is_none(),
            "delete must run after the mutation releases the chain"
        );
    }

    #[tokio::test]
    async fn warm_sender_key_hit_shares_arc_not_deep_clone() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let name = SenderKeyName::from_parts("g@g.us", "u@s.whatsapp.net:0");

        cache
            .put_sender_key(&name, SenderKeyRecord::new_empty())
            .await;

        let a = cache
            .get_sender_key(&name, &backend)
            .await
            .unwrap()
            .expect("warm hit");
        let b = cache
            .get_sender_key(&name, &backend)
            .await
            .unwrap()
            .expect("warm hit");

        // A warm sender-key hit returns a refcount bump of the same allocation,
        // not a deep copy of the message-key backlog.
        assert!(Arc::ptr_eq(&a, &b));
    }

    /// The sync fast path must be indistinguishable from `put_session`:
    /// visible to reads AND marked dirty so the flush persists it.
    #[tokio::test]
    async fn try_put_session_marks_dirty_and_flushes() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let addr = ProtocolAddress::new("15550009999", 1.into());

        assert!(
            cache
                .try_put_session(&addr, SessionRecord::new_fresh())
                .is_ok(),
            "uncontended try_put_session must succeed"
        );

        assert_eq!(cache.try_has_session(&addr), Some(true));
        cache.flush(&backend).await.unwrap();
        assert!(
            SignalStore::get_session(&backend, addr.as_str())
                .await
                .unwrap()
                .is_some(),
            "flush must persist a session stored via the fast path"
        );
    }

    #[tokio::test]
    async fn try_session_paths_fall_back_under_contention() {
        let cache = SignalStoreCache::new();
        let addr = ProtocolAddress::new("15550009999", 1.into());

        let guard = cache.sessions.lock().await;
        assert!(
            cache
                .try_put_session(&addr, SessionRecord::new_fresh())
                .is_err(),
            "held sessions lock must reject try_put_session"
        );
        assert_eq!(
            cache.try_has_session(&addr),
            None,
            "held sessions lock must reject try_has_session"
        );
        assert!(
            cache.try_checkout_session(&addr).is_none(),
            "held sessions lock must defer checkout"
        );
        drop(guard);

        assert_eq!(
            cache.try_has_session(&addr),
            None,
            "unknown entry must defer to the async path"
        );
        assert!(cache.try_checkout_session(&addr).is_none());
        assert!(
            cache
                .try_put_session(&addr, SessionRecord::new_fresh())
                .is_ok(),
            "released lock must accept try_put_session"
        );
        assert_eq!(cache.try_has_session(&addr), Some(true));
    }

    #[tokio::test]
    async fn cancelled_checkout_queues_under_contention_and_remains_flushable() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let addr = ProtocolAddress::new("15550008888", 1.into());
        cache.put_session(&addr, SessionRecord::new_fresh()).await;

        let (record, generation) = cache.checkout_session(&addr, &backend).await.unwrap();
        let sessions = cache.sessions.lock().await;
        let SessionCheckoutStoreResult::Pending(completion) = cache.restore_session_from_checkout(
            &addr,
            record.expect("checked-out record"),
            generation,
            true,
        ) else {
            panic!("contended restore must be queued")
        };
        drop(completion);
        assert_eq!(cache.pending_session_restores().len(), 1);
        drop(sessions);

        cache.flush(&backend).await.unwrap();
        assert!(
            SignalStore::get_session(&backend, addr.as_str())
                .await
                .unwrap()
                .is_some(),
            "a queued cancellation restore must not strand dirty state"
        );
    }

    #[tokio::test]
    async fn lossy_clear_rejects_an_older_checkout_generation() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let addr = ProtocolAddress::new("15550007777", 1.into());
        cache.put_session(&addr, SessionRecord::new_fresh()).await;
        let (record, generation) = cache.checkout_session(&addr, &backend).await.unwrap();

        cache.clear().await;
        assert!(matches!(
            cache.restore_session_from_checkout(
                &addr,
                record.expect("checked-out record"),
                generation,
                true,
            ),
            SessionCheckoutStoreResult::Rejected
        ));
        assert!(cache.peek_session(&addr, &backend).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn lossy_clear_invalidates_checkouts_before_waiting_for_the_cache() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let addr = ProtocolAddress::new("15550007776", 1.into());
        cache.put_session(&addr, SessionRecord::new_fresh()).await;
        let (record, checkout) = cache.checkout_session(&addr, &backend).await.unwrap();

        let sessions = cache.sessions.lock().await;
        let clear = tokio::spawn({
            let cache = cache.clone();
            async move { cache.clear().await }
        });
        for _ in 0..10_000 {
            if cache.session_recovery_generation.load(Ordering::Acquire) != checkout.generation() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_ne!(
            cache.session_recovery_generation.load(Ordering::Acquire),
            checkout.generation(),
            "clear must invalidate owners before waiting"
        );
        assert!(matches!(
            cache.restore_session_from_checkout(
                &addr,
                record.expect("checked-out record"),
                checkout,
                true,
            ),
            SessionCheckoutStoreResult::Rejected
        ));

        drop(sessions);
        clear.await.unwrap();
    }

    /// A second discard completion after the generations re-aligned must
    /// not erase sessions installed since the first completion landed.
    #[tokio::test]
    async fn aligned_discard_completion_keeps_fresh_sessions() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let addr = ProtocolAddress::new("15550007775", 1.into());
        cache.put_session(&addr, SessionRecord::new_fresh()).await;
        cache.clear().await;

        let fresh = ProtocolAddress::new("15550007774", 1.into());
        cache.put_session(&fresh, SessionRecord::new_fresh()).await;
        cache.finish_discard([9; 16]).await;
        assert!(
            cache
                .peek_session(&fresh, &backend)
                .await
                .unwrap()
                .is_some(),
            "an already-aligned discard completion is a no-op"
        );
    }

    #[tokio::test]
    async fn stale_checkout_cannot_overwrite_a_new_owner() {
        let cache = SignalStoreCache::new();
        let addr = ProtocolAddress::new("15550007775", 1.into());
        cache.put_session(&addr, SessionRecord::new_fresh()).await;

        let (old_record, old_checkout) = cache
            .try_checkout_session(&addr)
            .expect("warm checkout")
            .expect("old owner");
        cache.put_session(&addr, SessionRecord::new_fresh()).await;
        let (new_record, new_checkout) = cache
            .try_checkout_session(&addr)
            .expect("warm checkout")
            .expect("new owner");
        assert_ne!(old_checkout, new_checkout);

        assert!(matches!(
            cache.restore_session_from_checkout(
                &addr,
                old_record.expect("old record"),
                old_checkout,
                true,
            ),
            SessionCheckoutStoreResult::Rejected
        ));
        assert!(matches!(
            cache.restore_session_from_checkout(
                &addr,
                new_record.expect("new record"),
                new_checkout,
                true,
            ),
            SessionCheckoutStoreResult::Stored
        ));
    }

    #[tokio::test]
    async fn checkout_rejects_a_competing_owner() {
        let cache = SignalStoreCache::new();
        let addr = ProtocolAddress::new("15550007770", 1.into());
        cache.put_session(&addr, SessionRecord::new_fresh()).await;

        let (record, generation) = cache
            .try_checkout_session(&addr)
            .expect("warm checkout")
            .expect("first owner");
        let error = match cache
            .try_checkout_session(&addr)
            .expect("checked-out slots are known")
        {
            Ok(_) => panic!("a second owner must be rejected"),
            Err(error) => error,
        };
        assert!(matches!(error, SessionCheckoutError::AlreadyCheckedOut));
        assert!(matches!(
            cache.restore_session_from_checkout(
                &addr,
                record.expect("first owner"),
                generation,
                true,
            ),
            SessionCheckoutStoreResult::Stored
        ));
    }

    #[tokio::test]
    async fn restore_does_not_resurrect_a_deleted_slot() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let addr = ProtocolAddress::new("15550007771", 1.into());
        cache.put_session(&addr, SessionRecord::new_fresh()).await;

        let (record, generation) = cache.checkout_session(&addr, &backend).await.unwrap();
        cache.delete_session(&addr).await;
        assert!(matches!(
            cache.restore_session_from_checkout(
                &addr,
                record.expect("checked-out record"),
                generation,
                true,
            ),
            SessionCheckoutStoreResult::Rejected
        ));
        assert!(cache.peek_session(&addr, &backend).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn queued_restore_does_not_overwrite_a_delete() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let addr = ProtocolAddress::new("15550007772", 1.into());
        cache.put_session(&addr, SessionRecord::new_fresh()).await;
        let (record, generation) = cache.checkout_session(&addr, &backend).await.unwrap();

        let mut sessions = cache.sessions.lock().await;
        sessions.delete(addr.as_str());
        let SessionCheckoutStoreResult::Pending(completion) = cache.restore_session_from_checkout(
            &addr,
            record.expect("checked-out record"),
            generation,
            true,
        ) else {
            panic!("contended restore must be queued")
        };
        drop(sessions);

        cache.complete_session_checkout().await;
        assert!(!completion.load(Ordering::Acquire));
        assert!(cache.peek_session(&addr, &backend).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn empty_checkout_reserves_and_releases_its_slot() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let addr = ProtocolAddress::new("15550007773", 1.into());

        let (record, generation) = cache.checkout_session(&addr, &backend).await.unwrap();
        assert!(record.is_none());
        assert_eq!(cache.try_has_session(&addr), Some(false));
        assert!(!cache.has_session(&addr, &backend).await.unwrap());
        assert!(cache.checkout_session(&addr, &backend).await.is_err());
        cache.cancel_session_checkout(&addr, generation);

        let (record, generation) = cache.checkout_session(&addr, &backend).await.unwrap();
        assert!(record.is_none());
        let sessions = cache.sessions.lock().await;
        cache.cancel_session_checkout(&addr, generation);
        assert_eq!(cache.pending_session_restores().len(), 1);
        drop(sessions);
        cache.complete_session_checkout().await;
        assert_eq!(cache.try_has_session(&addr), Some(false));
    }

    #[tokio::test]
    async fn peek_prefers_a_cache_write_that_wins_the_backend_race() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(BlockingSessionLookup::new());
        let addr = ProtocolAddress::new("15550007774", 1.into());

        let peek = tokio::spawn({
            let cache = cache.clone();
            let backend = backend.clone();
            let addr = addr.clone();
            async move { cache.peek_session(&addr, backend.as_ref()).await }
        });
        backend.started.wait().await;
        cache.put_session(&addr, SessionRecord::new_fresh()).await;
        backend.release.wait().await;

        assert!(peek.await.unwrap().unwrap().is_some());
    }

    #[tokio::test]
    async fn existence_prefers_a_cache_write_that_wins_the_backend_race() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(BlockingSessionLookup::new());
        let addr = ProtocolAddress::new("15550007772", 2.into());

        let exists = tokio::spawn({
            let cache = cache.clone();
            let backend = backend.clone();
            let addr = addr.clone();
            async move { cache.has_session(&addr, backend.as_ref()).await }
        });
        backend.started.wait().await;
        cache.put_session(&addr, SessionRecord::new_fresh()).await;
        backend.release.wait().await;

        assert!(exists.await.unwrap().unwrap());
    }

    #[tokio::test]
    async fn try_has_session_reports_known_absent() {
        let cache = SignalStoreCache::new();
        let addr = ProtocolAddress::new("15550009999", 1.into());

        cache.delete_session(&addr).await;
        assert_eq!(
            cache.try_has_session(&addr),
            Some(false),
            "negative-cached entry must answer synchronously"
        );
    }

    #[tokio::test]
    async fn pending_pq_retirement_blocks_session_selection_until_cleared() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let addr = ProtocolAddress::new("15550009998@lid_pq", 0.into());
        cache.put_session(&addr, SessionRecord::new_fresh()).await;
        assert_eq!(cache.try_has_session(&addr), Some(true));

        let current = IdentityKey::new(PublicKey::from_djb_public_key_bytes(&[22; 32]).unwrap());
        cache
            .pq_identity_changes()
            .record_pending_retirement(&addr, current);
        assert_eq!(
            cache.try_has_session(&addr),
            Some(false),
            "a pending stale retirement quarantines the PQ scope"
        );
        assert!(!cache.has_session(&addr, &backend).await.unwrap());

        cache.pq_identity_changes().clear_pending_retirement(&addr);
        assert_eq!(cache.try_has_session(&addr), Some(true));
    }

    /// A send faults its whole fan-out with one backend read: hits install as
    /// present, misses as absent, and afterwards every probe and checkout is
    /// served synchronously with no backend consult left to make.
    #[tokio::test]
    async fn prefetch_faults_a_whole_fanout_in_one_backend_read() {
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let writer = SignalStoreCache::with_max_entries_and_incarnation(
            DEFAULT_MAX_CACHE_ENTRIES,
            [0xA1; 16],
        );
        let present: Vec<ProtocolAddress> = (0..4u8)
            .map(|i| ProtocolAddress::new(&format!("199955510{i}@c.us"), 0.into()))
            .collect();
        for addr in &present {
            writer.put_session(addr, SessionRecord::new_fresh()).await;
        }
        writer.flush(&backend).await.expect("seed flush");

        let cache = SignalStoreCache::with_max_entries_and_incarnation(
            DEFAULT_MAX_CACHE_ENTRIES,
            [0xA1; 16],
        );
        let missing = ProtocolAddress::new("19995551999@c.us", 0.into());
        let fanout: Vec<ProtocolAddress> = present
            .iter()
            .cloned()
            .chain(std::iter::once(missing.clone()))
            .collect();
        cache
            .prefetch_sessions(&fanout, &backend)
            .await
            .expect("prefetch");

        for addr in &present {
            assert_eq!(
                cache.try_has_session(addr),
                Some(true),
                "a prefetched hit must answer synchronously"
            );
            let (record, checkout) = cache
                .try_checkout_session(addr)
                .expect("lock free")
                .expect("cached hit checks out");
            assert!(record.is_some(), "the prefetched row must decode");
            cache.cancel_session_checkout(addr, checkout);
        }
        assert_eq!(
            cache.try_has_session(&missing),
            Some(false),
            "a prefetched miss must answer negatively without a backend read"
        );

        // A warm prefetch is only the lock scan: everything is already known.
        cache
            .prefetch_sessions(&fanout, &backend)
            .await
            .expect("warm prefetch");
        assert_eq!(cache.try_has_session(&missing), Some(false));
    }

    #[tokio::test]
    async fn prefetch_preserves_distinct_records_for_ordered_reordered_and_duplicate_rows() {
        let first = ProtocolAddress::new("15550001000", 1.into());
        let second = ProtocolAddress::new("15550001001", 1.into());
        let first_record = lease_reload_tests::leased_session();
        let second_record = lease_reload_tests::leased_session();
        let replacement = lease_reload_tests::leased_session();
        let row = |address: &ProtocolAddress, record: &SessionRecord| {
            (
                Arc::from(address.as_str()),
                Bytes::from(record.serialize().unwrap()),
            )
        };
        let ordered = [row(&first, &first_record), row(&second, &second_record)];
        let first_key = first_record.alice_base_key().unwrap();
        let second_key = second_record.alice_base_key().unwrap();
        let replacement_key = replacement.alice_base_key().unwrap();
        assert_ne!(first_key, second_key);
        assert_ne!(first_key, replacement_key);
        for (request, rows, expected_first) in [
            ([first.clone(), second.clone()], ordered.clone(), &first_key),
            (
                [first.clone(), second.clone()],
                [ordered[1].clone(), ordered[0].clone()],
                &first_key,
            ),
            (
                [first.clone(), first.clone()],
                [ordered[0].clone(), row(&first, &replacement)],
                &replacement_key,
            ),
        ] {
            let cache = SignalStoreCache::new();
            let mut backend = BlockingSessionLookup::new();
            backend.batch_rows = rows.to_vec();
            cache.prefetch_sessions(&request, &backend).await.unwrap();
            let (actual, generation) = cache.try_checkout_session(&first).unwrap().unwrap();
            assert_eq!(&actual.unwrap().alice_base_key().unwrap(), expected_first);
            cache.cancel_session_checkout(&first, generation);
            if request[1] == second {
                let (actual, generation) = cache.try_checkout_session(&second).unwrap().unwrap();
                assert_eq!(actual.unwrap().alice_base_key().unwrap(), second_key);
                cache.cancel_session_checkout(&second, generation);
            }
        }
    }

    #[tokio::test]
    async fn identity_prefetch_leaves_concurrent_replacements_and_evictions_intact() {
        let cache = SignalStoreCache::new();
        let first = ProtocolAddress::new("15550001000", 1.into());
        let second = ProtocolAddress::new("15550001001", 1.into());
        let missing = ProtocolAddress::new("15550001002", 1.into());
        let addresses = [first.clone(), second.clone(), missing.clone()];
        let mut backend = BlockingSessionLookup::new();
        backend.identity_rows = vec![
            (
                Arc::from(first.as_str()),
                IdentityKeyBytes::from_bytes([1; 32]),
            ),
            (
                Arc::from(second.as_str()),
                IdentityKeyBytes::from_bytes([2; 32]),
            ),
        ];
        let (result, ()) = tokio::join!(cache.prefetch_identities(&addresses, &backend), async {
            backend.started.wait().await;
            assert!(cache.try_put_identity(&first, &[3; 32]));
            assert!(cache.try_put_identity(&second, &[4; 32]));
            cache.drop_clean_identity_for_test(second.as_str()).await;
            backend.release.wait().await;
        });
        result.unwrap();
        assert_eq!(
            cache.try_get_identity(&first).flatten().as_deref(),
            Some([3; 32].as_slice())
        );
        assert_eq!(cache.try_get_identity(&second), None);
        assert_eq!(cache.try_get_identity(&missing), Some(None));
    }

    #[tokio::test]
    async fn try_identity_paths_cover_hit_miss_and_contention() {
        let cache = SignalStoreCache::new();
        let addr = ProtocolAddress::new("15550009999", 1.into());
        let key_bytes = [7u8; 32];

        assert_eq!(
            cache.try_get_identity(&addr),
            None,
            "unknown entry must defer to the async path"
        );

        assert!(cache.try_put_identity(&addr, &key_bytes));
        match cache.try_get_identity(&addr) {
            Some(Some(bytes)) => assert_eq!(bytes.as_ref(), &key_bytes),
            other => panic!("expected cached identity, got {other:?}"),
        }

        let guard = cache.identities.lock().await;
        assert_eq!(cache.try_get_identity(&addr), None);
        assert!(!cache.try_put_identity(&addr, &key_bytes));
        drop(guard);

        cache.delete_identity(&addr).await;
        assert_eq!(
            cache.try_get_identity(&addr),
            Some(None),
            "known-absent identity must answer synchronously"
        );
    }
}

#[cfg(test)]
mod identity_save_error_tests {
    use super::*;

    #[tokio::test]
    async fn flush_refuses_corrupt_identity_without_writing_it() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let address = ProtocolAddress::new("15550009999", 0.into());
        cache.put_identity(&address, &[11; 31]).await;
        assert!(matches!(
            cache.flush(&backend).await,
            Err(SignalCacheFlushError::InvalidIdentity { length: 31, .. })
        ));
        assert!(
            backend
                .load_identity(address.as_str())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            cache
                .identities
                .lock()
                .await
                .dirty
                .contains(address.as_str())
        );
    }

    #[tokio::test]
    async fn corrupt_identity_saves_report_storage_failure_without_overwriting() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let address = ProtocolAddress::new("15550009999", 0.into());
        let replacement =
            IdentityKey::new(PublicKey::from_djb_public_key_bytes(&[22; 32]).unwrap());
        cache.put_identity(&address, &[11; 31]).await;

        let synchronous = cache.try_save_identity(&address, &replacement).unwrap();
        let asynchronous = cache.save_identity(&address, &replacement, &backend).await;
        for result in [synchronous, asynchronous] {
            let Err(SignalProtocolError::BackendError("stored record", source)) = result else {
                panic!("a corrupt persisted key must remain a storage failure");
            };
            assert!(source.downcast_ref::<SignalProtocolError>().is_some());
        }
        assert_eq!(
            cache.try_get_identity(&address).unwrap().unwrap().as_ref(),
            &[11; 31],
        );
        assert!(
            backend
                .load_identity(address.as_str())
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[cfg(test)]
mod durable_identity_tests {
    use super::*;
    use crate::store::in_memory::InMemoryBackend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    struct DurableIdentityBackend {
        inner: InMemoryBackend,
        commit_then_error: AtomicBool,
        gate_next_write: AtomicBool,
        entered: async_channel::Sender<()>,
        release: async_channel::Receiver<()>,
    }

    #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl SignalStore for DurableIdentityBackend {
        async fn put_identity(
            &self,
            address: &str,
            key: IdentityKeyBytes,
        ) -> crate::store::error::Result<()> {
            if self.gate_next_write.swap(false, Ordering::SeqCst) {
                self.entered.send(()).await.unwrap();
                self.release.recv().await.unwrap();
            }
            self.inner.put_identity(address, key).await?;
            if self.commit_then_error.load(Ordering::SeqCst) {
                return Err(crate::store::error::StoreError::Io(std::io::Error::other(
                    "synthetic failure after commit",
                )));
            }
            Ok(())
        }
        async fn load_identity(
            &self,
            address: &str,
        ) -> crate::store::error::Result<Option<IdentityKeyBytes>> {
            self.inner.load_identity(address).await
        }
        async fn delete_identity(&self, address: &str) -> crate::store::error::Result<()> {
            self.inner.delete_identity(address).await
        }
        async fn get_session(
            &self,
            address: &str,
        ) -> crate::store::error::Result<Option<bytes::Bytes>> {
            self.inner.get_session(address).await
        }
        async fn put_session(
            &self,
            address: &str,
            session: &[u8],
        ) -> crate::store::error::Result<()> {
            self.inner.put_session(address, session).await
        }
        async fn delete_session(&self, address: &str) -> crate::store::error::Result<()> {
            self.inner.delete_session(address).await
        }
        async fn store_prekey(
            &self,
            id: u32,
            record: &[u8],
            uploaded: PreKeyUploadState,
        ) -> crate::store::error::Result<()> {
            self.inner.store_prekey(id, record, uploaded).await
        }
        async fn load_prekey(&self, id: u32) -> crate::store::error::Result<Option<bytes::Bytes>> {
            self.inner.load_prekey(id).await
        }
        async fn get_max_prekey_id(&self) -> crate::store::error::Result<u32> {
            self.inner.get_max_prekey_id().await
        }
        async fn mark_prekeys_uploaded(&self, ids: &[u32]) -> crate::store::error::Result<()> {
            self.inner.mark_prekeys_uploaded(ids).await
        }
        async fn remove_prekey(&self, id: u32) -> crate::store::error::Result<()> {
            self.inner.remove_prekey(id).await
        }
        async fn store_signed_prekey(
            &self,
            id: u32,
            record: &[u8],
        ) -> crate::store::error::Result<()> {
            self.inner.store_signed_prekey(id, record).await
        }
        async fn load_signed_prekey(
            &self,
            id: u32,
        ) -> crate::store::error::Result<Option<Vec<u8>>> {
            self.inner.load_signed_prekey(id).await
        }
        async fn load_all_signed_prekeys(
            &self,
        ) -> crate::store::error::Result<Vec<(u32, Vec<u8>)>> {
            self.inner.load_all_signed_prekeys().await
        }
        async fn remove_signed_prekey(&self, id: u32) -> crate::store::error::Result<()> {
            self.inner.remove_signed_prekey(id).await
        }
        async fn put_sender_key(
            &self,
            address: &str,
            record: &[u8],
        ) -> crate::store::error::Result<()> {
            self.inner.put_sender_key(address, record).await
        }
        async fn get_sender_key(
            &self,
            address: &str,
        ) -> crate::store::error::Result<Option<Vec<u8>>> {
            self.inner.get_sender_key(address).await
        }
        async fn delete_sender_key(&self, address: &str) -> crate::store::error::Result<()> {
            self.inner.delete_sender_key(address).await
        }
        async fn store_kyber_prekeys(
            &self,
            keys: &[crate::store::traits::KyberPreKeyRow],
        ) -> crate::store::error::Result<()> {
            self.inner.store_kyber_prekeys(keys).await
        }
        async fn load_kyber_prekey(
            &self,
            id: u32,
        ) -> crate::store::error::Result<Option<crate::store::traits::KyberPreKeyRow>> {
            self.inner.load_kyber_prekey(id).await
        }
        async fn remove_kyber_prekeys(&self, ids: &[u32]) -> crate::store::error::Result<()> {
            self.inner.remove_kyber_prekeys(ids).await
        }
    }

    fn identity_key(value: u8) -> IdentityKey {
        IdentityKey::new(PublicKey::from_djb_public_key_bytes(&[value; 32]).unwrap())
    }

    async fn seeded_cache() -> (
        Arc<SignalStoreCache>,
        Arc<DurableIdentityBackend>,
        ProtocolAddress,
        u64,
        async_channel::Receiver<()>,
        async_channel::Sender<()>,
    ) {
        let inner = InMemoryBackend::new();
        let address = ProtocolAddress::new("100000000000007@lid", 0.into());
        inner
            .put_identity(address.as_str(), IdentityKeyBytes::from_bytes([11; 32]))
            .await
            .unwrap();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let backend = Arc::new(DurableIdentityBackend {
            inner,
            commit_then_error: AtomicBool::new(false),
            gate_next_write: AtomicBool::new(false),
            entered: entered_tx,
            release: release_rx,
        });
        let cache = Arc::new(SignalStoreCache::new());
        cache.get_identity(&address, &*backend).await.unwrap();
        let generation = cache.pq_identity_changes().generation();
        (cache, backend, address, generation, entered_rx, release_tx)
    }

    #[tokio::test]
    async fn durable_anchor_write_is_fenced_against_cache_clear() {
        let (cache, backend, address, generation, _entered, _release) = seeded_cache().await;
        cache.clear().await;
        let result = cache
            .save_identity_durable(
                &address,
                &identity_key(22),
                backend.clone() as Arc<dyn SignalStore>,
                generation,
                &address,
                None,
            )
            .await;
        assert!(
            matches!(
                result,
                Err(SignalProtocolError::InvalidState(
                    "PQ identity publication",
                    ref reason
                )) if reason == "identity cache was discarded"
            ),
            "{result:?}"
        );
        assert_eq!(
            backend.load_identity(address.as_str()).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([11; 32]))
        );
    }

    #[tokio::test]
    async fn commit_then_error_anchor_write_keeps_previous_anchor_pinned() {
        let (cache, backend, address, generation, _entered, _release) = seeded_cache().await;
        backend.commit_then_error.store(true, Ordering::SeqCst);
        let result = cache
            .save_identity_durable(
                &address,
                &identity_key(22),
                backend.clone() as Arc<dyn SignalStore>,
                generation,
                &address,
                None,
            )
            .await;
        assert!(matches!(
            result,
            Err(SignalProtocolError::BackendError("store account anchor", _))
        ));
        // The write committed despite the error.
        assert_eq!(
            backend.load_identity(address.as_str()).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([22; 32]))
        );
        cache.clear_after_flush().await;
        assert_eq!(
            cache
                .get_identity(&address, &*backend)
                .await
                .unwrap()
                .as_deref(),
            Some([11; 32].as_slice())
        );

        backend.commit_then_error.store(false, Ordering::SeqCst);
        let change = cache
            .save_identity_durable(
                &address,
                &identity_key(22),
                backend.clone() as Arc<dyn SignalStore>,
                generation,
                &address,
                None,
            )
            .await
            .unwrap();
        assert_eq!(change.keys(), Some((identity_key(11), identity_key(22))));
        assert_eq!(
            backend.load_identity(address.as_str()).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([22; 32]))
        );
    }

    #[tokio::test]
    async fn durable_anchor_write_preserves_concurrent_newer_save() {
        let (cache, backend, address, generation, entered, release) = seeded_cache().await;
        let runtime: Option<Arc<dyn crate::runtime::Runtime>> = Some(Arc::new(IdentityTestRuntime));
        backend.gate_next_write.store(true, Ordering::SeqCst);
        let write_backend = backend.clone() as Arc<dyn SignalStore>;
        let (write_cache, write_address) = (cache.clone(), address.clone());
        let write = tokio::spawn(async move {
            write_cache
                .save_identity_durable(
                    &write_address,
                    &identity_key(22),
                    write_backend,
                    generation,
                    &write_address,
                    runtime.clone(),
                )
                .await
        });
        entered.recv().await.unwrap();
        cache
            .save_identity(&address, &identity_key(33), &*backend)
            .await
            .unwrap();
        release.send(()).await.unwrap();
        let change = write.await.unwrap().unwrap();
        assert_eq!(change.keys(), Some((identity_key(11), identity_key(22))));
        assert_eq!(
            cache
                .get_identity(&address, &*backend)
                .await
                .unwrap()
                .as_deref(),
            Some([33; 32].as_slice())
        );
        cache.flush(&*backend).await.unwrap();
        assert_eq!(
            backend.load_identity(address.as_str()).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([33; 32]))
        );
    }

    #[tokio::test]
    async fn cancelled_durable_anchor_write_still_orders_the_next_write() {
        let (cache, backend, address, generation, entered, release) = seeded_cache().await;
        let runtime: Option<Arc<dyn crate::runtime::Runtime>> = Some(Arc::new(IdentityTestRuntime));
        backend.gate_next_write.store(true, Ordering::SeqCst);
        let (first_cache, first_backend, first_address) = (
            cache.clone(),
            backend.clone() as Arc<dyn SignalStore>,
            address.clone(),
        );
        let first_runtime = runtime.clone();
        let first = tokio::spawn(async move {
            first_cache
                .save_identity_durable(
                    &first_address,
                    &identity_key(22),
                    first_backend,
                    generation,
                    &first_address,
                    first_runtime,
                )
                .await
        });
        entered.recv().await.unwrap();
        first.abort();
        let (second_cache, second_backend, second_address) = (
            cache.clone(),
            backend.clone() as Arc<dyn SignalStore>,
            address.clone(),
        );
        let mut second = tokio::spawn(async move {
            second_cache
                .save_identity_durable(
                    &second_address,
                    &identity_key(33),
                    second_backend,
                    generation,
                    &second_address,
                    runtime.clone(),
                )
                .await
        });
        assert!(
            futures::poll!(&mut second).is_pending(),
            "the next durable write must wait for the cancelled write to terminate"
        );
        release.send(()).await.unwrap();
        assert!(first.await.unwrap_err().is_cancelled());
        let change = second.await.unwrap().unwrap();
        assert_eq!(change.keys(), Some((identity_key(22), identity_key(33))));
        assert_eq!(
            backend.load_identity(address.as_str()).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([33; 32]))
        );
    }

    /// A first-contact write that fails after committing must leave a
    /// rollback deletion the flush can process, not a dirty absent entry
    /// no flush can clear.
    #[tokio::test]
    async fn failed_first_contact_anchor_write_rolls_back_through_flush() {
        let (cache, backend, address, generation, _entered, _release) = seeded_cache().await;
        let absent = ProtocolAddress::new("100000000000009@lid", 0.into());
        backend.commit_then_error.store(true, Ordering::SeqCst);
        let result = cache
            .save_identity_durable(
                &absent,
                &identity_key(22),
                backend.clone() as Arc<dyn SignalStore>,
                generation,
                &absent,
                None,
            )
            .await;
        assert!(result.is_err());
        assert_eq!(
            backend.load_identity(absent.as_str()).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([22; 32])),
            "the failing write committed before reporting the error"
        );

        cache.flush(&*backend).await.unwrap();
        assert_eq!(
            backend.load_identity(absent.as_str()).await.unwrap(),
            None,
            "the rollback deletion removes the committed row"
        );
        {
            let state = cache.identities.lock().await;
            assert!(state.dirty.is_empty() || !state.dirty.contains(absent.as_str()));
            assert!(!state.deleted.contains(absent.as_str()));
            assert!(!state.pinned_absent_contains(absent.as_str()));
        }
        cache.clear_after_flush().await;

        backend.commit_then_error.store(false, Ordering::SeqCst);
        let change = cache
            .save_identity_durable(
                &absent,
                &identity_key(22),
                backend.clone() as Arc<dyn SignalStore>,
                generation,
                &absent,
                None,
            )
            .await
            .unwrap();
        assert_eq!(change, IdentityChange::NewOrUnchanged);
        assert_eq!(
            backend.load_identity(absent.as_str()).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([22; 32]))
        );
        let _ = address;
    }

    /// An explicit deletion already pending when a first-contact write
    /// reads the absent anchor must not be relabeled as the write's
    /// rollback pin: the flush still deletes the written row.
    #[tokio::test]
    async fn explicit_deletion_before_first_contact_pin_survives_the_write() {
        let (cache, backend, _address, generation, _entered, _release) = seeded_cache().await;
        let absent = ProtocolAddress::new("100000000000011@lid", 0.into());
        cache.delete_identity(&absent).await;
        cache
            .save_identity_durable(
                &absent,
                &identity_key(22),
                backend.clone() as Arc<dyn SignalStore>,
                generation,
                &absent,
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            backend.load_identity(absent.as_str()).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([22; 32])),
            "the write itself commits before the flush rolls it back"
        );
        cache.flush(&*backend).await.unwrap();
        assert_eq!(
            backend.load_identity(absent.as_str()).await.unwrap(),
            None,
            "the explicit deletion, not a rollback pin, owns the flush"
        );
        let state = cache.identities.lock().await;
        assert!(!state.deleted.contains(absent.as_str()));
        assert!(!state.pinned_absent_contains(absent.as_str()));
    }

    /// A write captured against an older anchor must abort when a newer
    /// classic save already replaced and flushed it in the hand-off gap,
    /// instead of overwriting storage with the captured key.
    #[tokio::test]
    async fn superseded_anchor_write_aborts_before_backend_put() {
        let (cache, backend, address, generation, _entered, _release) = seeded_cache().await;
        cache
            .save_identity(&address, &identity_key(33), &*backend)
            .await
            .unwrap();
        cache.flush(&*backend).await.unwrap();
        assert_eq!(
            backend.load_identity(address.as_str()).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([33; 32]))
        );

        let tracker = cache.pq_identity_changes();
        let result = cache
            .write_pinned_identity(
                tracker.detached_gate().lock_arc().await,
                PinnedIdentityWrite {
                    backend: backend.clone() as Arc<dyn SignalStore>,
                    address: address.clone(),
                    identity: identity_key(22),
                    publication_address: address.clone(),
                    generation,
                    bytes: IdentityKeyBytes::from_bytes(
                        *identity_key(22).public_key().public_key_bytes(),
                    ),
                    previous: Some(Arc::from([11u8; 32].as_slice())),
                    change: IdentityChange::ReplacedExistingWithKeys {
                        previous: identity_key(11),
                        current: identity_key(22),
                    },
                },
            )
            .await;
        assert!(
            result.is_err(),
            "superseded writes abort instead of overwriting"
        );
        assert_eq!(
            backend.load_identity(address.as_str()).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([33; 32])),
            "storage keeps the newer anchor"
        );
        assert_eq!(
            cache
                .get_identity(&address, &*backend)
                .await
                .unwrap()
                .as_deref(),
            Some([33; 32].as_slice())
        );
    }

    /// A flush in the hand-off gap can persist the pinned anchor and evict
    /// it clean. That is not supersession: the write still lands when the
    /// stored anchor matches the captured previous value.
    #[tokio::test]
    async fn anchor_write_proceeds_after_pin_eviction_when_storage_matches() {
        let backend = Arc::new(InMemoryBackend::new());
        let cache = Arc::new(SignalStoreCache::with_max_entries(0));
        let address = ProtocolAddress::new("100000000000014@lid", 0.into());
        backend
            .put_identity(address.as_str(), IdentityKeyBytes::from_bytes([11; 32]))
            .await
            .unwrap();
        cache
            .save_identity(&address, &identity_key(11), &*backend)
            .await
            .unwrap();
        cache.flush(&*backend).await.unwrap();
        for i in 0..17u8 {
            let other = ProtocolAddress::new(&format!("1000000000001{i:02}@lid"), 0.into());
            cache
                .save_identity(&other, &identity_key(44), &*backend)
                .await
                .unwrap();
        }
        cache.flush(&*backend).await.unwrap();
        {
            let state = cache.identities.lock().await;
            assert!(
                state.cache.get(address.as_str()).is_none(),
                "the flushed pin was evicted from the zero-capacity cache"
            );
        }

        let tracker = cache.pq_identity_changes();
        let generation = tracker.generation();
        let result = cache
            .write_pinned_identity(
                tracker.detached_gate().lock_arc().await,
                PinnedIdentityWrite {
                    backend: backend.clone() as Arc<dyn SignalStore>,
                    address: address.clone(),
                    identity: identity_key(22),
                    publication_address: address.clone(),
                    generation,
                    bytes: IdentityKeyBytes::from_bytes(
                        *identity_key(22).public_key().public_key_bytes(),
                    ),
                    previous: Some(Arc::from([11u8; 32].as_slice())),
                    change: IdentityChange::ReplacedExistingWithKeys {
                        previous: identity_key(11),
                        current: identity_key(22),
                    },
                },
            )
            .await;
        result.unwrap();
        assert_eq!(
            backend.load_identity(address.as_str()).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([22; 32]))
        );
        {
            let state = cache.identities.lock().await;
            assert_eq!(
                state.cache.get(address.as_str()).and_then(|v| v.as_deref()),
                Some([22; 32].as_slice()),
                "the restored pin lets completion publish the new key in cache"
            );
        }
    }

    /// An explicit identity deletion recorded while a first-contact write
    /// is in flight must survive the worker's completion.
    #[tokio::test]
    async fn concurrent_identity_deletion_survives_first_contact_write() {
        let (cache, backend, _address, generation, entered, release) = seeded_cache().await;
        let runtime: Option<Arc<dyn crate::runtime::Runtime>> = Some(Arc::new(IdentityTestRuntime));
        let absent = ProtocolAddress::new("100000000000010@lid", 0.into());
        backend.gate_next_write.store(true, Ordering::SeqCst);
        let write = tokio::spawn({
            let cache = cache.clone();
            let backend = backend.clone() as Arc<dyn SignalStore>;
            let absent = absent.clone();
            async move {
                cache
                    .save_identity_durable(
                        &absent,
                        &identity_key(22),
                        backend,
                        generation,
                        &absent,
                        runtime.clone(),
                    )
                    .await
            }
        });
        entered.recv().await.unwrap();
        cache.delete_identity(&absent).await;
        release.send(()).await.unwrap();
        write.await.unwrap().unwrap();
        {
            let state = cache.identities.lock().await;
            assert!(state.deleted.contains(absent.as_str()));
            assert!(!state.pinned_absent_contains(absent.as_str()));
        }
        cache.flush(&*backend).await.unwrap();
        assert_eq!(backend.load_identity(absent.as_str()).await.unwrap(), None);
    }

    /// Cancelling the caller cannot lose a replacement the detached write
    /// completed: it is retained before the result is sent, under the
    /// publication address rather than the storage anchor.
    #[tokio::test]
    async fn cancelled_durable_write_retains_replacement_under_publication_address() {
        let (cache, backend, address, generation, entered, release) = seeded_cache().await;
        let runtime: Option<Arc<dyn crate::runtime::Runtime>> = Some(Arc::new(IdentityTestRuntime));
        let publication = ProtocolAddress::new("100000000000007@lid_pq", 0.into());
        backend.gate_next_write.store(true, Ordering::SeqCst);
        let write = tokio::spawn({
            let cache = cache.clone();
            let backend = backend.clone() as Arc<dyn SignalStore>;
            let address = address.clone();
            let publication = publication.clone();
            async move {
                cache
                    .save_identity_durable(
                        &address,
                        &identity_key(22),
                        backend,
                        generation,
                        &publication,
                        runtime.clone(),
                    )
                    .await
            }
        });
        entered.recv().await.unwrap();
        write.abort();
        release.send(()).await.unwrap();
        assert!(write.await.unwrap_err().is_cancelled());
        // Joining the aborted requester does not join the detached writer.
        // A flush queues behind the writer's flush guard, so awaiting it
        // proves the worker landed its write and retained the replacement
        // before either is checked.
        cache.flush(&*backend).await.unwrap();
        assert_eq!(
            backend.load_identity(address.as_str()).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([22; 32]))
        );
        let tracker = cache.pq_identity_changes();
        assert_eq!(
            tracker.take_pending(generation, &address, &identity_key(22)),
            None,
            "the storage anchor is not the publication key"
        );
        assert_eq!(
            tracker.take_pending(generation, &publication, &identity_key(22)),
            Some(IdentityChange::ReplacedExistingWithKeys {
                previous: identity_key(11),
                current: identity_key(22),
            })
        );
    }

    /// Clear waits behind a stalled detached write for the flush gate,
    /// but its generation fence lands first, so a caller racing it against
    /// a deadline still gets bounded, fenced teardown; the stalled write
    /// keeps ordering ahead of any successor.
    #[tokio::test]
    async fn clear_fences_generations_before_waiting_on_a_stalled_durable_write() {
        let (cache, backend, address, generation, entered, release) = seeded_cache().await;
        let runtime: Option<Arc<dyn crate::runtime::Runtime>> = Some(Arc::new(IdentityTestRuntime));
        backend.gate_next_write.store(true, Ordering::SeqCst);
        let first = tokio::spawn({
            let cache = cache.clone();
            let backend = backend.clone() as Arc<dyn SignalStore>;
            let address = address.clone();
            let runtime = runtime.clone();
            async move {
                cache
                    .save_identity_durable(
                        &address,
                        &identity_key(22),
                        backend,
                        generation,
                        &address,
                        runtime,
                    )
                    .await
            }
        });
        entered.recv().await.unwrap();
        let mut clear = Box::pin(cache.clear());
        assert!(
            futures::poll!(&mut clear).is_pending(),
            "clear waits for the in-flight write to land before discarding"
        );
        let new_generation = cache.pq_identity_changes().generation();
        assert_ne!(
            new_generation, generation,
            "the fence lands before the wait"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut clear)
                .await
                .is_err(),
            "a deadline-racing caller is not trapped behind the stalled write"
        );
        drop(clear);

        let mut second = tokio::spawn({
            let cache = cache.clone();
            let backend = backend.clone() as Arc<dyn SignalStore>;
            let address = address.clone();
            async move {
                cache
                    .save_identity_durable(
                        &address,
                        &identity_key(33),
                        backend,
                        new_generation,
                        &address,
                        runtime.clone(),
                    )
                    .await
            }
        });
        assert!(
            futures::poll!(&mut second).is_pending(),
            "a successor must not overtake the stalled write"
        );
        release.send(()).await.unwrap();
        assert_eq!(
            first.await.unwrap().unwrap().keys(),
            Some((identity_key(11), identity_key(22)))
        );
        assert_eq!(
            second.await.unwrap().unwrap().keys(),
            Some((identity_key(22), identity_key(33)))
        );
        assert_eq!(
            backend.load_identity(address.as_str()).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([33; 32]))
        );

        // The timed-out clear left its discard pending. The next checkout
        // completes it before minting, so a fresh commit is not rejected
        // as stale against the generation the cancelled clear advanced.
        let (record, checkout) = cache.checkout_session(&address, &*backend).await.unwrap();
        assert!(record.is_none(), "the discard dropped cached sessions");
        assert!(matches!(
            cache.restore_session_from_checkout(
                &address,
                SessionRecord::new_fresh(),
                checkout,
                false,
            ),
            SessionCheckoutStoreResult::Stored | SessionCheckoutStoreResult::Pending(_)
        ));
    }

    /// A clear during an in-flight write does not lose the replacement the
    /// write commits: completion re-retains it under the new generation.
    #[tokio::test]
    async fn clear_during_durable_write_keeps_the_replacement_recoverable() {
        let (cache, backend, address, generation, entered, release) = seeded_cache().await;
        let runtime: Option<Arc<dyn crate::runtime::Runtime>> = Some(Arc::new(IdentityTestRuntime));
        backend.gate_next_write.store(true, Ordering::SeqCst);
        let write = tokio::spawn({
            let cache = cache.clone();
            let backend = backend.clone() as Arc<dyn SignalStore>;
            let address = address.clone();
            async move {
                cache
                    .save_identity_durable(
                        &address,
                        &identity_key(22),
                        backend,
                        generation,
                        &address,
                        runtime.clone(),
                    )
                    .await
            }
        });
        entered.recv().await.unwrap();
        let mut clear = Box::pin(cache.clear());
        assert!(
            futures::poll!(&mut clear).is_pending(),
            "clear waits for the in-flight write to land"
        );
        release.send(()).await.unwrap();
        assert_eq!(
            write.await.unwrap().unwrap().keys(),
            Some((identity_key(11), identity_key(22)))
        );
        clear.await;
        assert_eq!(
            backend.load_identity(address.as_str()).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([22; 32]))
        );
        let tracker = cache.pq_identity_changes();
        let current = tracker.generation();
        assert_ne!(current, generation);
        assert_eq!(
            tracker.take_pending(current, &address, &identity_key(22)),
            Some(IdentityChange::ReplacedExistingWithKeys {
                previous: identity_key(11),
                current: identity_key(22),
            })
        );
    }

    /// Deleting pairwise state must let the flush retire the consumed
    /// Kyber row instead of stranding it loadable again.
    #[tokio::test]
    async fn deleted_pairwise_state_retires_its_consumed_kyber_key_on_flush() {
        use crate::store::traits::KyberPreKeyRow;
        let (cache, backend, _address, _generation, _entered, _release) = seeded_cache().await;
        let peer = ProtocolAddress::new("100000000000011@lid_pq", 0.into());
        backend
            .inner
            .store_kyber_prekeys(&[KyberPreKeyRow {
                id: 7,
                record: bytes::Bytes::from_static(b"kyber-row"),
                kind: KyberKeyKind::OneTime,
                upload_state: PreKeyUploadState::Uploaded,
                created_at_ms: 1,
            }])
            .await
            .unwrap();
        let (_, checkout) = cache.checkout_session(&peer, &*backend).await.unwrap();
        assert!(matches!(
            cache.restore_session_with_consumed_prekeys(
                &peer,
                SessionRecord::new_fresh(),
                checkout,
                false,
                None,
                Some(7),
            ),
            SessionCheckoutStoreResult::Stored
        ));
        assert!(cache.kyber_prekey_consumed(7).await);

        cache.delete_pairwise_state(&peer).await;
        assert!(
            cache.kyber_prekey_consumed(7).await,
            "the reservation stays until the row is removed"
        );
        assert!(backend.load_kyber_prekey(7).await.unwrap().is_some());

        cache.flush(&*backend).await.unwrap();
        assert!(backend.load_kyber_prekey(7).await.unwrap().is_none());
        assert!(!cache.kyber_prekey_consumed(7).await);
    }

    /// At zero capacity the flush evicts the clean deleted tombstone
    /// ahead of the prekey probe. The deletion acknowledgment from the
    /// same flush is the proof that retires the consumed Kyber key; a
    /// bare cache miss must not defer it forever.
    #[tokio::test]
    async fn deleted_session_at_zero_capacity_still_retires_its_kyber_key_on_flush() {
        use crate::store::traits::KyberPreKeyRow;
        let backend = InMemoryBackend::new();
        let cache = Arc::new(SignalStoreCache::with_max_entries(0));
        let peer = ProtocolAddress::new("100000000000012@lid_pq", 0.into());
        backend
            .store_kyber_prekeys(&[KyberPreKeyRow {
                id: 7,
                record: bytes::Bytes::from_static(b"kyber-row"),
                kind: KyberKeyKind::OneTime,
                upload_state: PreKeyUploadState::Uploaded,
                created_at_ms: 1,
            }])
            .await
            .unwrap();
        let (_, checkout) = cache.checkout_session(&peer, &backend).await.unwrap();
        assert!(matches!(
            cache.restore_session_with_consumed_prekeys(
                &peer,
                SessionRecord::new_fresh(),
                checkout,
                false,
                None,
                Some(7),
            ),
            SessionCheckoutStoreResult::Stored
        ));
        cache.delete_pairwise_state(&peer).await;
        // A zero-entry cache still has an eviction watermark of 16, so one
        // tombstone stretches to stay resident. Delete enough other
        // sessions in this flush to push every clean tombstone out,
        // including the peer's.
        for i in 0..17u8 {
            let dummy = ProtocolAddress::new(&format!("1000000000000{i:02}@lid_pq"), 0.into());
            cache.delete_pairwise_state(&dummy).await;
        }
        cache.flush(&backend).await.unwrap();
        {
            let state = cache.sessions.lock().await;
            assert!(
                state.cache.get(peer.as_str()).is_none(),
                "the peer tombstone was evicted before the prekey probe"
            );
        }
        assert!(
            backend.load_kyber_prekey(7).await.unwrap().is_none(),
            "the acknowledged deletion retires the consumed key in the same flush"
        );
        assert!(!cache.kyber_prekey_consumed(7).await);
    }
}

#[cfg(test)]
mod consumed_prekey_atomicity_tests {
    use super::*;
    use crate::store::in_memory::InMemoryBackend;
    #[cfg(test)]
    use crate::store::traits::PreKeyUploadState;
    use crate::store::traits::SignalStore;
    use crate::types::byte_roles::IdentityKeyBytes;

    const PREKEY_ID: u32 = 4242;

    #[tokio::test]
    async fn received_checkout_keeps_consumption_when_queued_completion_is_abandoned() {
        for queued in [false, true] {
            let backend = InMemoryBackend::new();
            let cache = SignalStoreCache::new();
            let address = seed(&backend).await;
            let (_, checkout) = cache.checkout_session(&address, &backend).await.unwrap();
            let guard = if queued {
                Some(cache.sessions.lock().await)
            } else {
                None
            };
            let restored = cache.restore_session_with_consumed_prekey(
                &address,
                SessionRecord::new_fresh(),
                checkout,
                false,
                Some(PREKEY_ID),
            );
            assert!(matches!(
                restored,
                SessionCheckoutStoreResult::Stored | SessionCheckoutStoreResult::Pending(_)
            ));
            // No caller completes the queued handoff or separately buffers an id.
            drop(guard);
            assert!(backend.load_prekey(PREKEY_ID).await.unwrap().is_some());
            cache.flush(&backend).await.unwrap();
            assert!(
                backend
                    .get_session(address.as_str())
                    .await
                    .unwrap()
                    .is_some()
            );
            assert!(backend.load_prekey(PREKEY_ID).await.unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn discarded_received_checkout_keeps_its_durable_prekey() {
        for queued in [false, true] {
            let backend = InMemoryBackend::new();
            let cache = SignalStoreCache::new();
            let address = seed(&backend).await;
            let (_, checkout) = cache.checkout_session(&address, &backend).await.unwrap();
            let guard = if queued {
                Some(cache.sessions.lock().await)
            } else {
                None
            };
            let result = cache.restore_session_with_consumed_prekey(
                &address,
                SessionRecord::new_fresh(),
                checkout,
                false,
                Some(PREKEY_ID),
            );
            assert!(matches!(
                result,
                SessionCheckoutStoreResult::Stored | SessionCheckoutStoreResult::Pending(_)
            ));
            drop(guard);
            cache.clear().await;
            cache.flush(&backend).await.unwrap();
            assert!(backend.load_prekey(PREKEY_ID).await.unwrap().is_some());
            assert!(
                backend
                    .get_session(address.as_str())
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    /// Seed a durable prekey in the backend and return the address the inbound
    /// pkmsg promotes a session for.
    async fn seed(backend: &InMemoryBackend) -> ProtocolAddress {
        backend
            .store_prekey(PREKEY_ID, b"durable-prekey", PreKeyUploadState::Pending)
            .await
            .unwrap();
        ProtocolAddress::new("bob", 1.into())
    }

    /// The inbound pkmsg decrypt promotes the session into the volatile cache and
    /// then "removes" the consumed prekey. The removal must NOT touch the backend
    /// until the session-bearing flush runs, so a crash in the window between
    /// decrypt and flush can never leave the prekey durably deleted while its new
    /// session is still only in memory.
    #[tokio::test]
    async fn consumed_prekey_stays_durable_until_session_flush() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        let addr = seed(&backend).await;

        // Decrypt path: session into cache (volatile), prekey buffered for removal.
        cache.put_session(&addr, SessionRecord::new_fresh()).await;
        cache.remove_prekey(PREKEY_ID, addr.as_str()).await;

        // Pre-flush invariant: the prekey is still durable in the backend, so even
        // if everything volatile is lost the redelivered pkmsg can rebuild.
        assert!(
            backend.load_prekey(PREKEY_ID).await.unwrap().is_some(),
            "consumed prekey must remain in the backend until the session flush"
        );
        assert!(
            backend.get_session(addr.as_str()).await.unwrap().is_none(),
            "session is only volatile before flush"
        );

        // Flush commits the session AND the prekey deletion together.
        cache.flush(&backend).await.unwrap();

        assert!(
            backend.get_session(addr.as_str()).await.unwrap().is_some(),
            "session must be durable after flush"
        );
        assert!(
            backend.load_prekey(PREKEY_ID).await.unwrap().is_none(),
            "prekey must be deleted once the session it produced is durable"
        );
    }

    /// If a dirty (promoted-but-not-yet-durable) session is checked out by a
    /// concurrent reader at flush time, the flush cannot persist it, so the consumed
    /// prekey must be DEFERRED rather than deleted. Deleting it here would recreate
    /// the crash-orphan window. A later flush, once the session is back and durable,
    /// commits both.
    #[tokio::test]
    async fn checked_out_session_defers_prekey_delete_until_durable() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        let addr = seed(&backend).await;

        // Decrypt path: session promoted (dirty, volatile) + prekey buffered.
        cache.put_session(&addr, SessionRecord::new_fresh()).await;
        cache.remove_prekey(PREKEY_ID, addr.as_str()).await;

        // A concurrent reader checks the session out after the per-address lock was
        // released (get_session leaves a CheckedOut marker; the dirty bit stays).
        let taken = cache.get_session(&addr, &backend).await.unwrap();
        assert!(taken.is_some(), "the promoted session should be readable");

        // Flush while the session is checked out: it cannot be persisted, so the
        // prekey must NOT be deleted.
        cache.flush(&backend).await.unwrap();
        assert!(
            backend.get_session(addr.as_str()).await.unwrap().is_none(),
            "a checked-out session is not persisted by this flush"
        );
        assert!(
            backend.load_prekey(PREKEY_ID).await.unwrap().is_some(),
            "prekey must not be deleted while its session is checked out (still volatile)"
        );

        // The reader returns the session; a later flush persists it and now commits
        // the deferred prekey deletion.
        cache.put_session(&addr, taken.unwrap()).await;
        cache.flush(&backend).await.unwrap();
        assert!(
            backend.get_session(addr.as_str()).await.unwrap().is_some(),
            "session is durable after the reader returned it"
        );
        assert!(
            backend.load_prekey(PREKEY_ID).await.unwrap().is_none(),
            "the deferred prekey deletion commits once the session is durable"
        );
    }

    /// One flush carrying two consumed prekeys must delete each one on its OWN
    /// session's durability, not gate them together. Session A is persisted by
    /// this flush, so A's prekey is deleted now; session B is checked out (still
    /// volatile), so only B's prekey is deferred. A coarse "defer all if any
    /// session is checked out" gate would leave A's prekey buffered, and a later
    /// clear() would then drop it while A's session stays live, leaking the
    /// one-time prekey forever. This is the per-address guarantee.
    #[tokio::test]
    async fn one_flush_drains_persisted_session_prekey_and_defers_checked_out_one() {
        const PREKEY_A: u32 = 5101;
        const PREKEY_B: u32 = 5102;

        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        backend
            .store_prekey(PREKEY_A, b"a", PreKeyUploadState::Pending)
            .await
            .unwrap();
        backend
            .store_prekey(PREKEY_B, b"b", PreKeyUploadState::Pending)
            .await
            .unwrap();

        let addr_a = ProtocolAddress::new("alice", 1.into());
        let addr_b = ProtocolAddress::new("bob", 1.into());

        // Both decrypts promote their session (dirty) and buffer their prekey.
        cache.put_session(&addr_a, SessionRecord::new_fresh()).await;
        cache.remove_prekey(PREKEY_A, addr_a.as_str()).await;
        cache.put_session(&addr_b, SessionRecord::new_fresh()).await;
        cache.remove_prekey(PREKEY_B, addr_b.as_str()).await;

        // A reader checks B's session out; A stays Present. The dirty bit on B
        // stays set, so this flush skips persisting B but persists A.
        let taken_b = cache.get_session(&addr_b, &backend).await.unwrap();
        assert!(taken_b.is_some(), "B's promoted session should be readable");

        cache.flush(&backend).await.unwrap();

        // A's session is durable, so A's prekey is deleted in this same flush.
        assert!(
            backend
                .get_session(addr_a.as_str())
                .await
                .unwrap()
                .is_some(),
            "A's session must be durable after the flush"
        );
        assert!(
            backend.load_prekey(PREKEY_A).await.unwrap().is_none(),
            "A's prekey must be deleted: its session was persisted this flush"
        );

        // B's session is still volatile (checked out), so B's prekey is deferred
        // and stays buffered, NOT held back by A's commit.
        assert!(
            backend.load_prekey(PREKEY_B).await.unwrap().is_some(),
            "B's prekey must be deferred while B's session is checked out"
        );
        assert!(
            cache
                .lock_sessions()
                .await
                .removed_prekeys
                .contains_key(&ConsumedPrekey::Classic(PREKEY_B)),
            "B's prekey stays buffered for a later flush"
        );
        assert!(
            !cache
                .lock_sessions()
                .await
                .removed_prekeys
                .contains_key(&ConsumedPrekey::Classic(PREKEY_A)),
            "A's prekey must be drained from the buffer, not left to leak"
        );

        // Once B's reader returns the session, the next flush commits both.
        cache.put_session(&addr_b, taken_b.unwrap()).await;
        cache.flush(&backend).await.unwrap();
        assert!(
            backend.load_prekey(PREKEY_B).await.unwrap().is_none(),
            "B's prekey is deleted once B's session is durable"
        );
    }

    /// A disconnect (cache clear) before the flush drops the volatile session, so
    /// the still-durable prekey must be kept (its buffered removal dropped) to let
    /// a redelivered pkmsg rebuild the session.
    #[tokio::test]
    async fn clear_before_flush_keeps_prekey_so_pkmsg_can_rebuild() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        let addr = seed(&backend).await;

        cache.put_session(&addr, SessionRecord::new_fresh()).await;
        cache.remove_prekey(PREKEY_ID, addr.as_str()).await;

        cache.clear().await;

        // The session never reached the backend, so the prekey must survive.
        assert!(
            backend.get_session(addr.as_str()).await.unwrap().is_none(),
            "volatile session is dropped on clear"
        );
        assert!(
            backend.load_prekey(PREKEY_ID).await.unwrap().is_some(),
            "prekey must survive a clear that discarded its unflushed session"
        );

        // A subsequent flush of the now-empty buffer is a no-op for the prekey.
        cache.flush(&backend).await.unwrap();
        assert!(
            backend.load_prekey(PREKEY_ID).await.unwrap().is_some(),
            "cleared buffer must not delete the prekey on a later flush"
        );
    }

    /// The same, for a row that is present but does not decode. Row existence
    /// alone would call it durable and delete the prekey, leaving a redelivered
    /// pkmsg with neither a usable session nor the prekey to rebuild one --
    /// which is the exact outcome the deferral rule exists to prevent.
    #[tokio::test]
    async fn prekey_behind_an_unreadable_session_row_survives_flush() {
        use super::lease_reload_tests::leased_session;
        use crate::libsignal::protocol::consts::MAX_RESERVATION_FAST_FORWARD;

        let backend = InMemoryBackend::new();
        let addr = seed(&backend).await;

        // Persist a row that only fails to decode after a restart, so the
        // backend genuinely holds bytes for this address.
        let writer = SignalStoreCache::with_max_entries_and_incarnation(
            DEFAULT_MAX_CACHE_ENTRIES,
            [0xA1; 16],
        );
        let mut stranded = leased_session();
        stranded.reserve_sender_chain_counters(MAX_RESERVATION_FAST_FORWARD);
        writer.put_session(&addr, stranded).await;
        writer.flush(&backend).await.unwrap();
        assert!(
            backend.get_session(addr.as_str()).await.unwrap().is_some(),
            "the row is there; what follows is about whether it decodes"
        );

        // A different incarnation: the reload has to fast-forward, and refuses.
        let restarted = SignalStoreCache::with_max_entries_and_incarnation(
            DEFAULT_MAX_CACHE_ENTRIES,
            [0xB2; 16],
        );
        restarted.remove_prekey(PREKEY_ID, addr.as_str()).await;
        restarted.flush(&backend).await.unwrap();

        assert!(
            backend.load_prekey(PREKEY_ID).await.unwrap().is_some(),
            "a prekey behind a row that does not decode must survive the flush"
        );
    }

    /// A prekey buffered for a session that is not durable (its volatile session
    /// was dropped before the buffer insert landed, e.g. a disconnect clear()
    /// racing the consume path) must NOT be deleted: removing the durable prekey
    /// with no session behind it makes a redelivered pkmsg permanently
    /// undecryptable. The drain falls back to the backend, which has no session
    /// here, so the prekey is deferred.
    #[tokio::test]
    async fn prekey_without_a_persisted_session_survives_flush() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        let addr = seed(&backend).await;

        // Buffer a prekey whose session is absent from the cache and the backend,
        // so the flush has no durable session to tie it to.
        cache.remove_prekey(PREKEY_ID, addr.as_str()).await;

        cache.flush(&backend).await.unwrap();

        assert!(
            backend.load_prekey(PREKEY_ID).await.unwrap().is_some(),
            "a prekey with no durable session must survive the flush"
        );
        assert!(
            cache
                .lock_sessions()
                .await
                .removed_prekeys
                .contains_key(&ConsumedPrekey::Classic(PREKEY_ID)),
            "it stays buffered; a later clear() drops it, keeping the prekey durable"
        );
    }

    /// A prekey buffered AFTER its session was already persisted (a concurrent
    /// flush ran between the decrypt's session store and the receive path's buffer
    /// insert) must still be deleted: the session is durable, so the one-time
    /// prekey must not linger forever. The drain recognizes already-durable
    /// sessions, not only those this flush persisted.
    #[tokio::test]
    async fn prekey_buffered_after_session_already_durable_is_deleted() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        let addr = seed(&backend).await;

        // A prior flush already persisted and cleaned the session, exactly as a
        // concurrent flush would leave it before the prekey gets buffered.
        cache.put_session(&addr, SessionRecord::new_fresh()).await;
        cache.flush(&backend).await.unwrap();
        assert!(backend.get_session(addr.as_str()).await.unwrap().is_some());

        // Only now does the receive path buffer the consumed prekey.
        cache.remove_prekey(PREKEY_ID, addr.as_str()).await;

        cache.flush(&backend).await.unwrap();
        assert!(
            backend.load_prekey(PREKEY_ID).await.unwrap().is_none(),
            "prekey of an already-durable session must be deleted on the next flush"
        );
    }

    /// A failed session write must abort the flush before the prekey deletion, and
    /// the buffered ID must remain so the next flush retries it. This guards the
    /// exact regression: the prekey lane running before/independently of a durable
    /// session.
    #[tokio::test]
    async fn failed_session_flush_does_not_delete_prekey() {
        struct FailingSessions(InMemoryBackend);

        #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
        #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
        impl SignalStore for FailingSessions {
            async fn put_sessions_batch(
                &self,
                _sessions: &[(Arc<str>, bytes::Bytes)],
            ) -> crate::store::error::Result<()> {
                Err(crate::store::error::StoreError::Validation(
                    "simulated session write failure".to_string(),
                ))
            }

            async fn put_identity(
                &self,
                address: &str,
                key: IdentityKeyBytes,
            ) -> crate::store::error::Result<()> {
                self.0.put_identity(address, key).await
            }
            async fn load_identity(
                &self,
                address: &str,
            ) -> crate::store::error::Result<Option<IdentityKeyBytes>> {
                self.0.load_identity(address).await
            }
            async fn delete_identity(&self, address: &str) -> crate::store::error::Result<()> {
                self.0.delete_identity(address).await
            }
            async fn get_session(
                &self,
                address: &str,
            ) -> crate::store::error::Result<Option<bytes::Bytes>> {
                self.0.get_session(address).await
            }
            async fn put_session(
                &self,
                address: &str,
                session: &[u8],
            ) -> crate::store::error::Result<()> {
                self.0.put_session(address, session).await
            }
            async fn delete_session(&self, address: &str) -> crate::store::error::Result<()> {
                self.0.delete_session(address).await
            }
            async fn store_prekey(
                &self,
                id: u32,
                record: &[u8],
                uploaded: PreKeyUploadState,
            ) -> crate::store::error::Result<()> {
                self.0.store_prekey(id, record, uploaded).await
            }
            async fn load_prekey(
                &self,
                id: u32,
            ) -> crate::store::error::Result<Option<bytes::Bytes>> {
                self.0.load_prekey(id).await
            }
            async fn remove_prekey(&self, id: u32) -> crate::store::error::Result<()> {
                self.0.remove_prekey(id).await
            }
            async fn mark_prekeys_uploaded(&self, ids: &[u32]) -> crate::store::error::Result<()> {
                self.0.mark_prekeys_uploaded(ids).await
            }
            async fn get_max_prekey_id(&self) -> crate::store::error::Result<u32> {
                self.0.get_max_prekey_id().await
            }
            async fn store_signed_prekey(
                &self,
                id: u32,
                record: &[u8],
            ) -> crate::store::error::Result<()> {
                self.0.store_signed_prekey(id, record).await
            }
            async fn load_signed_prekey(
                &self,
                id: u32,
            ) -> crate::store::error::Result<Option<Vec<u8>>> {
                self.0.load_signed_prekey(id).await
            }
            async fn load_all_signed_prekeys(
                &self,
            ) -> crate::store::error::Result<Vec<(u32, Vec<u8>)>> {
                self.0.load_all_signed_prekeys().await
            }
            async fn remove_signed_prekey(&self, id: u32) -> crate::store::error::Result<()> {
                self.0.remove_signed_prekey(id).await
            }
            async fn put_sender_key(
                &self,
                address: &str,
                record: &[u8],
            ) -> crate::store::error::Result<()> {
                self.0.put_sender_key(address, record).await
            }
            async fn get_sender_key(
                &self,
                address: &str,
            ) -> crate::store::error::Result<Option<Vec<u8>>> {
                self.0.get_sender_key(address).await
            }
            async fn delete_sender_key(&self, address: &str) -> crate::store::error::Result<()> {
                self.0.delete_sender_key(address).await
            }
        }

        let inner = InMemoryBackend::new();
        let addr = seed(&inner).await;
        let backend = FailingSessions(inner);
        let cache = SignalStoreCache::new();

        cache.put_session(&addr, SessionRecord::new_fresh()).await;
        cache.remove_prekey(PREKEY_ID, addr.as_str()).await;

        // The session write fails, so flush errors out before the prekey lane.
        assert!(cache.flush(&backend).await.is_err());

        // The prekey must still be durable: it must never be deleted while its
        // session is not committed.
        assert!(
            backend.load_prekey(PREKEY_ID).await.unwrap().is_some(),
            "prekey must not be deleted when the session write fails"
        );

        // The buffered removal must remain so a later successful flush retries it.
        assert!(
            cache
                .lock_sessions()
                .await
                .removed_prekeys
                .contains_key(&ConsumedPrekey::Classic(PREKEY_ID)),
            "buffered prekey removal must persist across a failed flush"
        );
    }

    /// A prekey buffered during I/O belongs to the next session snapshot.
    #[tokio::test]
    async fn concurrent_decrypt_does_not_lose_prekey_during_flush() {
        use std::sync::Arc as StdArc;
        use std::sync::atomic::{AtomicBool, Ordering};

        const PREKEY_A: u32 = 1001;
        const PREKEY_B: u32 = 1002;

        struct GatedBackend {
            inner: InMemoryBackend,
            violation: StdArc<AtomicBool>,
            addr_b: String,
            gate: AtomicBool,
            entered: async_channel::Sender<()>,
            release: async_channel::Receiver<()>,
        }

        #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
        #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
        impl SignalStore for GatedBackend {
            async fn put_sessions_batch(
                &self,
                sessions: &[(Arc<str>, bytes::Bytes)],
            ) -> crate::store::error::Result<()> {
                if self.gate.swap(false, Ordering::SeqCst) {
                    self.entered.send(()).await.unwrap();
                    self.release.recv().await.unwrap();
                }
                self.inner.put_sessions_batch(sessions).await
            }
            async fn mark_prekeys_uploaded(&self, ids: &[u32]) -> crate::store::error::Result<()> {
                self.inner.mark_prekeys_uploaded(ids).await
            }
            async fn remove_prekey(&self, id: u32) -> crate::store::error::Result<()> {
                // B's prekey may only be deleted once B's session is durable.
                if id == PREKEY_B
                    && self
                        .inner
                        .get_session(&self.addr_b)
                        .await
                        .unwrap()
                        .is_none()
                {
                    self.violation.store(true, Ordering::SeqCst);
                }
                self.inner.remove_prekey(id).await
            }

            async fn put_identity(
                &self,
                address: &str,
                key: IdentityKeyBytes,
            ) -> crate::store::error::Result<()> {
                self.inner.put_identity(address, key).await
            }
            async fn load_identity(
                &self,
                address: &str,
            ) -> crate::store::error::Result<Option<IdentityKeyBytes>> {
                self.inner.load_identity(address).await
            }
            async fn delete_identity(&self, address: &str) -> crate::store::error::Result<()> {
                self.inner.delete_identity(address).await
            }
            async fn get_session(
                &self,
                address: &str,
            ) -> crate::store::error::Result<Option<bytes::Bytes>> {
                self.inner.get_session(address).await
            }
            async fn put_session(
                &self,
                address: &str,
                session: &[u8],
            ) -> crate::store::error::Result<()> {
                self.inner.put_session(address, session).await
            }
            async fn delete_session(&self, address: &str) -> crate::store::error::Result<()> {
                self.inner.delete_session(address).await
            }
            async fn store_prekey(
                &self,
                id: u32,
                record: &[u8],
                uploaded: PreKeyUploadState,
            ) -> crate::store::error::Result<()> {
                self.inner.store_prekey(id, record, uploaded).await
            }
            async fn load_prekey(
                &self,
                id: u32,
            ) -> crate::store::error::Result<Option<bytes::Bytes>> {
                self.inner.load_prekey(id).await
            }
            async fn get_max_prekey_id(&self) -> crate::store::error::Result<u32> {
                self.inner.get_max_prekey_id().await
            }
            async fn store_signed_prekey(
                &self,
                id: u32,
                record: &[u8],
            ) -> crate::store::error::Result<()> {
                self.inner.store_signed_prekey(id, record).await
            }
            async fn load_signed_prekey(
                &self,
                id: u32,
            ) -> crate::store::error::Result<Option<Vec<u8>>> {
                self.inner.load_signed_prekey(id).await
            }
            async fn load_all_signed_prekeys(
                &self,
            ) -> crate::store::error::Result<Vec<(u32, Vec<u8>)>> {
                self.inner.load_all_signed_prekeys().await
            }
            async fn remove_signed_prekey(&self, id: u32) -> crate::store::error::Result<()> {
                self.inner.remove_signed_prekey(id).await
            }
            async fn put_sender_key(
                &self,
                address: &str,
                record: &[u8],
            ) -> crate::store::error::Result<()> {
                self.inner.put_sender_key(address, record).await
            }
            async fn get_sender_key(
                &self,
                address: &str,
            ) -> crate::store::error::Result<Option<Vec<u8>>> {
                self.inner.get_sender_key(address).await
            }
            async fn delete_sender_key(&self, address: &str) -> crate::store::error::Result<()> {
                self.inner.delete_sender_key(address).await
            }
        }

        let inner = InMemoryBackend::new();
        inner
            .store_prekey(PREKEY_A, b"prekey-a", PreKeyUploadState::Pending)
            .await
            .unwrap();
        inner
            .store_prekey(PREKEY_B, b"prekey-b", PreKeyUploadState::Pending)
            .await
            .unwrap();

        let addr_a = ProtocolAddress::new("alice", 1.into());
        let addr_b = ProtocolAddress::new("bob", 1.into());

        let cache = StdArc::new(SignalStoreCache::new());
        let violation = StdArc::new(AtomicBool::new(false));
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);

        let backend = StdArc::new(GatedBackend {
            inner,
            gate: AtomicBool::new(true),
            entered: entered_tx,
            release: release_rx,
            violation: violation.clone(),
            addr_b: addr_b.as_str().to_string(),
        });

        // Sender A's decrypt: promote A's session, buffer A's consumed prekey.
        cache.put_session(&addr_a, SessionRecord::new_fresh()).await;
        cache.remove_prekey(PREKEY_A, addr_a.as_str()).await;

        let mut flush = Box::pin(cache.flush(backend.as_ref()));
        assert!(futures::poll!(flush.as_mut()).is_pending());
        entered_rx.try_recv().unwrap();
        assert!(
            cache
                .try_put_session(&addr_b, SessionRecord::new_fresh())
                .is_ok()
        );
        cache.remove_prekey(PREKEY_B, addr_b.as_str()).await;
        assert!(
            backend
                .inner
                .get_session(addr_b.as_str())
                .await
                .unwrap()
                .is_none()
        );
        release_tx.try_send(()).unwrap();
        flush.await.unwrap();

        // The flush must never have deleted B's prekey while B's session was
        // volatile.
        assert!(
            !violation.load(Ordering::SeqCst),
            "flush deleted B's prekey while B's session was still volatile"
        );

        // A's commit is durable: its session is persisted and its prekey gone.
        assert!(
            backend
                .get_session(addr_a.as_str())
                .await
                .unwrap()
                .is_some(),
            "sender A's session must be durable after its flush"
        );
        assert!(
            backend.load_prekey(PREKEY_A).await.unwrap().is_none(),
            "sender A's consumed prekey must be deleted with its session"
        );

        // B was absent from the snapshot, so its prekey must survive this flush.
        assert!(
            backend.load_prekey(PREKEY_B).await.unwrap().is_some(),
            "B's prekey must survive a concurrent flush that did not persist B's session"
        );
        assert!(
            cache
                .lock_sessions()
                .await
                .removed_prekeys
                .contains_key(&ConsumedPrekey::Classic(PREKEY_B)),
            "B's prekey removal stays buffered for B's own flush"
        );

        // B's own flush then commits B's session and B's prekey atomically.
        cache.flush(backend.as_ref()).await.unwrap();
        assert!(
            backend
                .get_session(addr_b.as_str())
                .await
                .unwrap()
                .is_some(),
            "B's session must be durable after B's flush"
        );
        assert!(
            backend.load_prekey(PREKEY_B).await.unwrap().is_none(),
            "B's prekey is deleted only once B's session is durable"
        );
        assert!(
            !violation.load(Ordering::SeqCst),
            "B's prekey delete must coincide with B's durable session"
        );
    }
}

#[cfg(test)]
mod eviction_tests {
    use super::*;

    #[test]
    fn bounded_candidates_keep_negative_priority_without_retaining_every_key() {
        let positives: Vec<Arc<str>> = (0..64)
            .map(|i| Arc::from(format!("positive-{i}")))
            .collect();
        let mut candidates = EvictionCandidates::new(4);
        for key in &positives {
            assert!(!candidates.consider(key, false));
            assert!(candidates.keys.len() <= 4);
        }
        assert_eq!(Arc::strong_count(&positives[63]), 1);
        for i in 0..4 {
            let key = Arc::from(format!("negative-{i}"));
            assert_eq!(candidates.consider(&key, true), i == 3);
            assert_eq!(candidates.keys.len(), 4);
        }
        assert!(
            candidates
                .keys
                .iter()
                .all(|key| key.starts_with("negative-"))
        );
        assert!(candidates.consider(&Arc::from("extra"), false));
        assert_eq!(candidates.keys.len(), 4);
        assert!(EvictionCandidates::new(0).consider(&Arc::from("unused"), true));
    }
    use crate::libsignal::protocol::{DeviceId, ProtocolAddress};
    use crate::store::in_memory::InMemoryBackend;

    fn addr(i: usize) -> ProtocolAddress {
        ProtocolAddress::new(&format!("user{i}@s.whatsapp.net"), DeviceId::new(0))
    }

    #[test]
    fn high_watermark_is_above_max_and_amortizes() {
        // The watermark must sit strictly above max_entries so a scan can fire
        // only after `slack` extra inserts, otherwise the amortization is lost.
        assert!(high_watermark(2_000) > 2_000);
        assert_eq!(
            high_watermark(2_000),
            2_000 + 2_000 / EVICTION_SLACK_DIVISOR
        );
        // Tiny caps still get a meaningful slack via the floor.
        assert_eq!(high_watermark(4), 4 + EVICTION_SLACK_FLOOR);
    }

    #[tokio::test]
    async fn eviction_bounds_cache_over_many_inserts() {
        let max = 64usize;
        let cache = SignalStoreCache::with_max_entries(max);
        let backend = InMemoryBackend::new();

        // Flush after each put so the prior entry becomes clean (non-dirty) and
        // therefore evictable on the next put; otherwise every entry is pinned.
        for i in 0..(max * 4) {
            cache.put_identity(&addr(i), &[0u8; 32]).await;
            cache.flush(&backend).await.unwrap();
        }

        let len = cache.identities.lock().await.cache.len();
        assert!(
            len <= high_watermark(max),
            "cache grew past the high watermark: len={len} watermark={}",
            high_watermark(max)
        );
        // It must still be doing real work, not collapsing to empty.
        assert!(
            len >= max,
            "eviction was too aggressive: len={len} max={max}"
        );
    }

    #[tokio::test]
    async fn read_over_capacity_stays_bounded() {
        let max = 64usize;
        let cache = SignalStoreCache::with_max_entries(max);
        let backend = InMemoryBackend::new();

        // Push the identity store right up to the watermark with clean entries.
        let watermark = high_watermark(max);
        for i in 0..watermark {
            cache.put_identity(&addr(i), &[0u8; 32]).await;
            cache.flush(&backend).await.unwrap();
        }
        let before = cache.identities.lock().await.cache.len();
        assert_eq!(before, watermark, "setup should fill exactly to watermark");

        // A read-populate (cache-miss) that crosses the watermark must trigger the
        // amortized eviction too: read traffic populates the cache, so it cannot be
        // allowed to grow it unbounded.
        let missing = addr(watermark + 1);
        let got = cache.get_identity(&missing, &backend).await.unwrap();
        assert!(got.is_none());

        let after = cache.identities.lock().await.cache.len();
        assert!(
            after <= watermark,
            "a read over capacity must stay bounded: after={after} watermark={watermark}"
        );
    }

    #[tokio::test]
    async fn read_flood_of_unique_keys_stays_bounded() {
        let max = 64usize;
        let cache = SignalStoreCache::with_max_entries(max);
        let backend = InMemoryBackend::new();

        // A flood of unique cache-miss reads each negative-cache a clean entry.
        // Without read-path eviction this grew without bound; it must stay bounded.
        for i in 0..(max * 8) {
            assert!(
                cache
                    .get_identity(&addr(i), &backend)
                    .await
                    .unwrap()
                    .is_none()
            );
        }

        let len = cache.identities.lock().await.cache.len();
        assert!(
            len <= high_watermark(max),
            "unique-read flood must stay bounded: len={len} watermark={}",
            high_watermark(max)
        );
    }

    #[tokio::test]
    async fn dirty_entries_are_never_evicted() {
        let max = 64usize;
        let cache = SignalStoreCache::with_max_entries(max);

        // Every put marks the key dirty and we never flush, so all entries are
        // pinned. Even far past the watermark, none may be dropped.
        let total = high_watermark(max) * 2;
        for i in 0..total {
            cache.put_identity(&addr(i), &[0u8; 32]).await;
        }

        let len = cache.identities.lock().await.cache.len();
        assert_eq!(
            len, total,
            "dirty (unflushed) entries must never be evicted"
        );
    }

    #[tokio::test]
    async fn checked_out_sessions_are_never_evicted() {
        let max = 64usize;
        let cache = SignalStoreCache::with_max_entries(max);
        let backend = InMemoryBackend::new();

        // Persist one session, then check it out (get_session leaves a CheckedOut
        // marker) so eviction must skip it.
        let pinned = addr(0);
        cache.put_session(&pinned, SessionRecord::new_fresh()).await;
        cache.flush(&backend).await.unwrap();
        let taken = cache.get_session(&pinned, &backend).await.unwrap();
        assert!(taken.is_some(), "session should be present before checkout");

        // Flood the session store with clean Absent markers (has_session misses)
        // so the watermark is crossed, then trigger eviction via a put.
        let watermark = high_watermark(max);
        for i in 1..(watermark + 8) {
            // has_session miss negative-caches an Absent entry (a read, no evict).
            assert!(!cache.has_session(&addr(i), &backend).await.unwrap());
        }
        // A put fires the eviction scan; it must drop clean Absent markers but
        // keep the CheckedOut session pinned.
        cache
            .put_session(&addr(99_999), SessionRecord::new_fresh())
            .await;

        {
            let state = cache.sessions.lock().await;
            let entry = state.cache.get(pinned.as_str());
            assert!(
                matches!(entry, Some(SessionEntry::CheckedOut { .. })),
                "checked-out session must survive eviction"
            );
            assert!(
                state.cache.len() <= high_watermark(max) + 1,
                "eviction must bound the session cache: len={}",
                state.cache.len()
            );
        }
    }
}

#[cfg(test)]
mod lease_reload_tests {
    use super::*;
    use crate::libsignal::protocol::{
        ChainKey, IdentityKey, KeyPair, RootKey, SenderKeyStore, SessionState,
        create_sender_key_distribution_message, group_decrypt, group_encrypt,
        process_sender_key_distribution_message,
    };
    use crate::store::in_memory::InMemoryBackend;

    struct CachedSenderKeyStore<'a> {
        cache: &'a SignalStoreCache,
        backend: &'a InMemoryBackend,
    }

    #[async_trait::async_trait]
    impl SenderKeyStore for CachedSenderKeyStore<'_> {
        async fn store_sender_key(
            &mut self,
            name: &SenderKeyName,
            record: SenderKeyRecord,
        ) -> crate::libsignal::protocol::error::Result<()> {
            self.cache.put_sender_key(name, record).await;
            Ok(())
        }

        async fn load_sender_key(
            &self,
            name: &SenderKeyName,
        ) -> crate::libsignal::protocol::error::Result<Option<SenderKeyRecord>> {
            Ok(self
                .cache
                .get_sender_key(name, self.backend)
                .await
                .expect("test backend")
                .map(|record| (*record).clone()))
        }
    }

    fn sender_key_name() -> SenderKeyName {
        SenderKeyName::from_parts("group@g.us", "15550001000@s.whatsapp.net:0")
    }

    pub(super) fn leased_session() -> SessionRecord {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let local = IdentityKey::new(KeyPair::generate(&mut rng).public_key);
        let remote = IdentityKey::new(KeyPair::generate(&mut rng).public_key);
        let base_key = KeyPair::generate(&mut rng).public_key;
        let mut state = SessionState::new(3, &local, &remote, &RootKey::new([0; 32]), &base_key);
        state.set_sender_chain(&KeyPair::generate(&mut rng), &ChainKey::new([1; 32], 0));
        let mut record = SessionRecord::new(state);
        record.reserve_sender_chain_counters(0);
        record
    }

    fn session_chain_index(record: &SessionRecord) -> u32 {
        record
            .session_state()
            .expect("session")
            .get_sender_chain_key()
            .expect("sender chain")
            .index()
    }

    /// A consumed one-time Kyber key goes the classic way: the flush that
    /// persists its PQ session deletes it, from the Kyber table only, and
    /// a classic prekey with the same number stays.
    #[tokio::test]
    async fn a_consumed_kyber_prekey_is_deleted_with_its_session_flush() {
        use crate::store::traits::KyberPreKeyRow;
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        let row = KyberPreKeyRow {
            id: 7,
            record: bytes::Bytes::from_static(b"kyber"),
            kind: KyberKeyKind::OneTime,
            upload_state: PreKeyUploadState::Uploaded,
            created_at_ms: 1,
        };
        backend.store_kyber_prekeys(&[row]).await.unwrap();
        backend
            .store_prekey(7, b"classic", PreKeyUploadState::Uploaded)
            .await
            .unwrap();
        let address = ProtocolAddress::new("100000000000007@lid_pq", 1.into());
        let (previous, checkout) = cache.checkout_session(&address, &backend).await.unwrap();
        assert!(previous.is_none());
        let state = cache.lock_sessions().await;
        assert!(matches!(
            cache.restore_session_with_consumed_prekeys(
                &address,
                leased_session(),
                checkout,
                false,
                None,
                Some(7)
            ),
            SessionCheckoutStoreResult::Pending(_)
        ));
        drop(state);
        assert!(cache.kyber_prekey_consumed(7).await);
        assert!(backend.load_kyber_prekey(7).await.unwrap().is_some());
        assert!(
            backend
                .get_session(address.as_str())
                .await
                .unwrap()
                .is_none()
        );
        cache.flush(&backend).await.expect("flush");

        assert!(
            backend
                .get_session(address.as_str())
                .await
                .unwrap()
                .is_some()
        );
        assert!(backend.load_kyber_prekey(7).await.unwrap().is_none());
        assert!(backend.load_prekey(7).await.unwrap().is_some());
        assert!(cache.lock_sessions().await.removed_prekeys.is_empty());
    }

    #[tokio::test]
    async fn consumed_classic_prekey_ids_keep_all_32_bits() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        let id = (1 << 31) | 7;
        let address = ProtocolAddress::new("100000000000007@lid", 1.into());
        backend
            .store_prekey(id, b"classic", PreKeyUploadState::Uploaded)
            .await
            .unwrap();
        cache.put_session(&address, leased_session()).await;
        cache.remove_prekey(id, address.as_str()).await;
        cache.flush(&backend).await.expect("flush");
        assert!(backend.load_prekey(id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn post_flush_clear_preserves_only_live_checkouts() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        let active = ProtocolAddress::new("15550001007", 1.into());
        let idle = ProtocolAddress::new("15550001008", 1.into());
        cache.put_session(&active, leased_session()).await;
        cache.put_session(&idle, leased_session()).await;
        cache.flush(&backend).await.expect("flush");

        let (record, checkout) = cache.checkout_session(&active, &backend).await.unwrap();
        cache.remove_prekey(7, active.as_str()).await;
        cache.clear_after_flush().await;

        {
            let state = cache.sessions.lock().await;
            assert!(matches!(
                state.cache.get(active.as_str()),
                Some(SessionEntry::CheckedOut { .. })
            ));
            assert!(!state.cache.contains_key(idle.as_str()));
        }
        assert!(
            cache
                .lock_sessions()
                .await
                .removed_prekeys
                .contains_key(&ConsumedPrekey::Classic(7))
        );
        assert!(matches!(
            cache.restore_session_from_checkout(
                &active,
                record.expect("checked-out record"),
                checkout,
                true,
            ),
            SessionCheckoutStoreResult::Stored
        ));
    }

    #[tokio::test]
    async fn dm_clean_reload_is_exact_but_new_cache_burns_the_lease() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::with_max_entries_and_incarnation(
            DEFAULT_MAX_CACHE_ENTRIES,
            [0xA1; 16],
        );
        let address = ProtocolAddress::new("15550001001", 1.into());
        cache.put_session(&address, leased_session()).await;
        cache.flush(&backend).await.expect("flush");
        cache.clear_after_flush().await;

        let clean = cache
            .get_session(&address, &backend)
            .await
            .expect("cache load")
            .expect("session");
        assert_eq!(session_chain_index(&clean), 0);

        let replacement = SignalStoreCache::with_max_entries_and_incarnation(
            DEFAULT_MAX_CACHE_ENTRIES,
            [0xB2; 16],
        );
        let recovered = replacement
            .get_session(&address, &backend)
            .await
            .expect("recovery load")
            .expect("session");
        assert_eq!(
            session_chain_index(&recovered),
            crate::libsignal::protocol::consts::SENDER_CHAIN_RESERVATION_BATCH
        );
    }

    /// A row whose lease is stranded above its chain (issue #1146: written by
    /// a build that let a DH ratchet retire the chain without rebasing the
    /// ceiling) cannot be fast-forwarded on recovery. It must not become a
    /// hard error on every load: that strands the address, because the very
    /// paths that would replace the session — the peer's next pre-key message
    /// and the retry repair — have to load it first. Report it absent so the
    /// no-session recovery replaces it.
    #[tokio::test]
    async fn an_unreadable_session_row_is_reported_absent_so_recovery_can_replace_it() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::with_max_entries_and_incarnation(
            DEFAULT_MAX_CACHE_ENTRIES,
            [0xA1; 16],
        );
        let address = ProtocolAddress::new("15550001009", 1.into());

        let mut stranded = leased_session();
        stranded.reserve_sender_chain_counters(
            crate::libsignal::protocol::consts::MAX_RESERVATION_FAST_FORWARD,
        );
        assert_eq!(session_chain_index(&stranded), 0);
        cache.put_session(&address, stranded).await;
        cache.flush(&backend).await.expect("flush");

        // A live reload never fast-forwards, so the row still looks fine here.
        cache.clear_after_flush().await;
        assert!(
            cache
                .get_session(&address, &backend)
                .await
                .expect("live reload")
                .is_some()
        );

        // A restart (or lossy reset) is where recovery has to fast-forward.
        let restarted = SignalStoreCache::with_max_entries_and_incarnation(
            DEFAULT_MAX_CACHE_ENTRIES,
            [0xB2; 16],
        );
        assert!(
            restarted
                .get_session(&address, &backend)
                .await
                .expect("an unreadable row must not fail the load")
                .is_none()
        );
        assert!(
            !restarted
                .has_session(&address, &backend)
                .await
                .expect("has_session"),
            "the quarantined address must look session-less so ensure_e2e_sessions rebuilds it"
        );
    }

    /// The existence probe on a cold cache is what decides whether a send
    /// fetches a pre-key bundle, and it runs before anything loads the record.
    /// Asking the backend whether the row exists answers `true` for a row the
    /// very next checkout will discard, so the recovery is skipped and the send
    /// either fails or drops that recipient from the fan-out.
    ///
    /// Distinct from the test above, which reaches `has_session` only after a
    /// `get_session` has already negative-cached the address: that one passes
    /// against the backend-existence probe too.
    #[tokio::test]
    async fn a_cold_existence_probe_does_not_report_a_quarantined_row_as_present() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::with_max_entries_and_incarnation(
            DEFAULT_MAX_CACHE_ENTRIES,
            [0xA1; 16],
        );
        let address = ProtocolAddress::new("15550001010", 1.into());

        let mut stranded = leased_session();
        stranded.reserve_sender_chain_counters(
            crate::libsignal::protocol::consts::MAX_RESERVATION_FAST_FORWARD,
        );
        cache.put_session(&address, stranded).await;
        cache.flush(&backend).await.expect("flush");

        // Nothing has touched this address in this incarnation: the probe is
        // the first thing to reach the row, exactly as it is on a real restart.
        let restarted = SignalStoreCache::with_max_entries_and_incarnation(
            DEFAULT_MAX_CACHE_ENTRIES,
            [0xB2; 16],
        );
        assert!(
            !restarted
                .has_session(&address, &backend)
                .await
                .expect("a quarantined row must not fail the probe"),
            "a row the next checkout would discard must not be reported present"
        );

        // And the negative answer is cached, so the send that follows keeps
        // seeing it session-less rather than re-reading the same row.
        assert!(
            restarted
                .get_session(&address, &backend)
                .await
                .expect("checkout")
                .is_none()
        );
    }

    #[tokio::test]
    async fn incomplete_session_flush_retains_newer_state_and_fails_closed_on_recovery() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::with_max_entries_and_incarnation(
            DEFAULT_MAX_CACHE_ENTRIES,
            [0xA1; 16],
        );
        let address = ProtocolAddress::new("15550001002", 1.into());
        cache.put_session(&address, leased_session()).await;
        cache.flush(&backend).await.expect("initial flush");

        let mut advanced = cache
            .get_session(&address, &backend)
            .await
            .expect("cache load")
            .expect("session");
        let next = advanced
            .session_state()
            .expect("session")
            .get_sender_chain_key()
            .expect("sender chain")
            .next_chain_key()
            .expect("chain advance");
        advanced
            .session_state_mut()
            .expect("session")
            .set_sender_chain_key(&next)
            .expect("chain update");
        cache.put_session(&address, advanced).await;

        let checked_out = cache
            .get_session(&address, &backend)
            .await
            .expect("cache checkout")
            .expect("session");
        cache.flush(&backend).await.expect("skipped flush");
        cache.clear_after_flush().await;

        {
            let state = cache.sessions.lock().await;
            assert_eq!(state.incarnation, [0xA1; 16]);
            assert!(state.dirty.contains(address.as_str()));
            assert!(matches!(
                state.cache.get(address.as_str()),
                Some(SessionEntry::CheckedOut { .. })
            ));
        }

        let replacement = SignalStoreCache::with_max_entries_and_incarnation(
            DEFAULT_MAX_CACHE_ENTRIES,
            [0xB2; 16],
        );
        let recovered = replacement
            .get_session(&address, &backend)
            .await
            .expect("recovery load")
            .expect("session");
        assert_eq!(
            session_chain_index(&recovered),
            crate::libsignal::protocol::consts::SENDER_CHAIN_RESERVATION_BATCH
        );

        cache.put_session(&address, checked_out).await;
        cache.flush(&backend).await.expect("retry flush");
        cache.clear_after_flush().await;
        let exact = cache
            .get_session(&address, &backend)
            .await
            .expect("exact reload")
            .expect("session");
        assert_eq!(session_chain_index(&exact), 1);
    }

    #[tokio::test]
    async fn repeated_clean_reloads_keep_group_messages_within_forward_jump_limit() {
        let sender_backend = InMemoryBackend::new();
        let sender_cache = SignalStoreCache::new();
        let mut sender = CachedSenderKeyStore {
            cache: &sender_cache,
            backend: &sender_backend,
        };
        let receiver_backend = InMemoryBackend::new();
        let receiver_cache = SignalStoreCache::new();
        let mut receiver = CachedSenderKeyStore {
            cache: &receiver_cache,
            backend: &receiver_backend,
        };
        let name = sender_key_name();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let skdm = create_sender_key_distribution_message(&name, &mut sender, &mut rng)
            .await
            .expect("sender setup");
        process_sender_key_distribution_message(&name, &skdm, &mut receiver)
            .await
            .expect("receiver setup");

        let mut last = None;
        for expected_iteration in 0..=32 {
            let message = group_encrypt(&mut sender, &name, b"payload", &mut rng)
                .await
                .expect("group encrypt");
            assert_eq!(message.iteration(), expected_iteration);
            last = Some(message);
            sender_cache.flush(&sender_backend).await.expect("flush");
            sender_cache.clear_after_flush().await;
        }

        let plaintext = group_decrypt(last.expect("message").serialized(), &mut receiver, &name)
            .await
            .expect("a peer may miss every preceding message");
        assert_eq!(plaintext, b"payload");
    }

    #[tokio::test]
    async fn clean_sender_key_eviction_does_not_burn_a_lease() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        let mut store = CachedSenderKeyStore {
            cache: &cache,
            backend: &backend,
        };
        let name = sender_key_name();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        create_sender_key_distribution_message(&name, &mut store, &mut rng)
            .await
            .expect("sender setup");

        let first = group_encrypt(&mut store, &name, b"first", &mut rng)
            .await
            .expect("first send");
        assert_eq!(first.iteration(), 0);
        cache.flush(&backend).await.expect("flush");
        assert!(
            cache
                .sender_keys
                .lock()
                .await
                .cache
                .remove(name.cache_key())
                .is_some()
        );

        let second = group_encrypt(&mut store, &name, b"second", &mut rng)
            .await
            .expect("send after eviction");
        assert_eq!(second.iteration(), 1);
    }

    #[tokio::test]
    async fn dirty_sender_key_stays_resident_while_recovery_fails_closed() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::with_max_entries_and_incarnation(
            DEFAULT_MAX_CACHE_ENTRIES,
            [0xA1; 16],
        );
        let mut store = CachedSenderKeyStore {
            cache: &cache,
            backend: &backend,
        };
        let name = sender_key_name();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        create_sender_key_distribution_message(&name, &mut store, &mut rng)
            .await
            .expect("sender setup");

        let first = group_encrypt(&mut store, &name, b"first", &mut rng)
            .await
            .expect("first send");
        assert_eq!(first.iteration(), 0);
        cache.flush(&backend).await.expect("flush");

        let unflushed = group_encrypt(&mut store, &name, b"unflushed", &mut rng)
            .await
            .expect("unflushed send");
        assert_eq!(unflushed.iteration(), 1);
        cache.clear_after_flush().await;

        {
            let state = cache.sender_keys.lock().await;
            assert_eq!(state.incarnation, [0xA1; 16]);
            assert!(state.dirty.contains(name.cache_key()));
            assert!(state.cache.contains_key(name.cache_key()));
        }

        let resumed = group_encrypt(&mut store, &name, b"resumed", &mut rng)
            .await
            .expect("resident send");
        assert_eq!(resumed.iteration(), 2);

        let replacement = SignalStoreCache::with_max_entries_and_incarnation(
            DEFAULT_MAX_CACHE_ENTRIES,
            [0xB2; 16],
        );
        let mut recovered_store = CachedSenderKeyStore {
            cache: &replacement,
            backend: &backend,
        };
        let recovered = group_encrypt(&mut recovered_store, &name, b"recovered", &mut rng)
            .await
            .expect("recovery send");
        assert_eq!(
            recovered.iteration(),
            crate::libsignal::protocol::consts::SENDER_CHAIN_RESERVATION_BATCH
        );

        cache.flush(&backend).await.expect("retry flush");
        cache.clear_after_flush().await;
        let exact = group_encrypt(&mut store, &name, b"exact", &mut rng)
            .await
            .expect("exact reload");
        assert_eq!(exact.iteration(), 3);
    }
}

#[cfg(test)]
mod pre_wire_gate_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::libsignal::store::sender_key_name::SenderKeyName;
    use crate::store::in_memory::InMemoryBackend;
    use async_lock::Barrier;

    fn addr(user: &str) -> ProtocolAddress {
        ProtocolAddress::new(user, 1.into())
    }

    fn leased_record() -> SessionRecord {
        let mut record = SessionRecord::new_fresh();
        record.reserve_sender_chain_counters(0);
        record
    }

    fn gated_sender_key() -> SenderKeyRecord {
        let mut record = SenderKeyRecord::new_empty();
        record.mark_wire_gated();
        record
    }

    #[tokio::test]
    async fn dm_wire_gate_checks_aliases_and_defers_when_the_cache_is_locked() {
        use crate::send::{DmSignalAddressing, ResolvedDmDevices};
        use crate::types::jid::JidExt;

        let cache = SignalStoreCache::new();
        let peer = wacore_binary::Jid::new("12025550113", wacore_binary::Server::Pn);
        let lid = wacore_binary::Jid::new("100000000000013", wacore_binary::Server::Lid);
        let own = wacore_binary::Jid::new("12025550114", wacore_binary::Server::Pn);
        let devices = ResolvedDmDevices::new(vec![peer.clone()], &own, None);
        assert!(
            devices
                .signal_addressing_or_init(DmSignalAddressing::new(
                    vec![lid.clone()],
                    vec![lid.clone()],
                ))
                .is_ok()
        );

        let lock = cache.sessions.lock().await;
        assert_eq!(cache.try_needs_pre_wire_flush_for_dm(&devices), Some(false));
        drop(lock);

        cache
            .put_session(&addr("12025550119"), leased_record())
            .await;
        let lock = cache.sessions.lock().await;
        assert_eq!(cache.try_needs_pre_wire_flush_for_dm(&devices), None);
        drop(lock);
        assert!(!cache.needs_pre_wire_flush_for_dm(&devices).await);

        cache
            .put_session(&peer.to_protocol_address(), leased_record())
            .await;
        assert_eq!(cache.try_needs_pre_wire_flush_for_dm(&devices), Some(true));
        cache.flush(&InMemoryBackend::new()).await.unwrap();

        cache
            .put_session(&lid.to_protocol_address(), leased_record())
            .await;
        assert_eq!(cache.try_needs_pre_wire_flush_for_dm(&devices), Some(true));
        cache.flush(&InMemoryBackend::new()).await.unwrap();

        let pq_address =
            crate::types::jid::pq_send_address(&lid).expect("lid device has a PQ send address");
        cache.put_session(&pq_address, leased_record()).await;
        assert_eq!(
            cache.try_needs_pre_wire_flush_for_dm(&devices),
            Some(true),
            "a reservation under the PQ address gates the DM send too"
        );
    }

    #[tokio::test]
    async fn leased_checkout_preserves_a_flushable_snapshot_and_gates_its_next_lease() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        let address = addr("19995551020");
        cache.put_session(&address, leased_record()).await;
        let mut taken = cache
            .get_session(&address, &backend)
            .await
            .unwrap()
            .unwrap();
        cache.flush(&backend).await.unwrap();
        assert!(
            !cache.needs_pre_wire_flush().await,
            "a checkout must not hide the lease needed by an already completed encrypt"
        );
        taken.reserve_sender_chain_counters(64);
        cache.put_session(&address, taken).await;
        assert!(cache.needs_pre_wire_flush().await);
        cache.flush(&backend).await.unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
    }

    #[tokio::test]
    async fn a_checkout_snapshot_settles_its_lease_but_keeps_its_prekey() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        let address = addr("19995551032");
        backend
            .store_prekey(9202, b"key", PreKeyUploadState::Pending)
            .await
            .unwrap();
        cache.put_session(&address, leased_record()).await;
        cache.remove_prekey(9202, address.as_str()).await;
        let taken = cache
            .get_session(&address, &backend)
            .await
            .unwrap()
            .unwrap();
        cache.flush(&backend).await.unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
        assert!(
            backend.load_prekey(9202).await.unwrap().is_some(),
            "the mutable owner can still consume this key"
        );
        cache.put_session(&address, taken).await;
        cache.flush(&backend).await.unwrap();
        assert!(backend.load_prekey(9202).await.unwrap().is_none());
    }

    /// The lock-free flags only exist to answer `needs_pre_wire_flush`, so
    /// every mutation of either pending set has to leave them agreeing with it.
    async fn assert_gate_agrees(cache: &SignalStoreCache, after: &str) {
        let session_set = !cache.lock_sessions().await.reservation_pending.is_empty();
        let sender_set = !cache.sender_keys.lock().await.wire_gate_pending.is_empty();
        assert_eq!(
            cache.wire_gates[SESSION_WIRE_GATE].load(Ordering::Acquire),
            session_set,
            "session flag disagrees with its set after {after}"
        );
        assert_eq!(
            cache.wire_gates[SENDER_KEY_WIRE_GATE].load(Ordering::Acquire),
            sender_set,
            "sender-key flag disagrees with its set after {after}"
        );
        assert_eq!(
            cache.needs_pre_wire_flush().await,
            session_set || sender_set,
            "wire-gate query disagrees with cache state after {after}"
        );
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum DeleteTarget {
        Session,
        SenderKey,
    }

    struct DeleteBarrierBackend {
        inner: InMemoryBackend,
        target: DeleteTarget,
        entered: Barrier,
        release: Barrier,
        fail_delete: AtomicBool,
    }

    impl DeleteBarrierBackend {
        fn new(target: DeleteTarget) -> Self {
            Self {
                inner: InMemoryBackend::new(),
                target,
                entered: Barrier::new(2),
                release: Barrier::new(2),
                fail_delete: AtomicBool::new(true),
            }
        }

        async fn gate_delete(&self, target: DeleteTarget) -> crate::store::error::Result<()> {
            if self.target != target {
                return Ok(());
            }
            self.entered.wait().await;
            self.release.wait().await;
            if self.fail_delete.load(Ordering::Acquire) {
                return Err(crate::store::error::StoreError::Validation(
                    "simulated delete failure".to_string(),
                ));
            }
            Ok(())
        }
    }

    #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl SignalStore for DeleteBarrierBackend {
        async fn put_identity(
            &self,
            address: &str,
            key: IdentityKeyBytes,
        ) -> crate::store::error::Result<()> {
            self.inner.put_identity(address, key).await
        }

        async fn load_identity(
            &self,
            address: &str,
        ) -> crate::store::error::Result<Option<IdentityKeyBytes>> {
            self.inner.load_identity(address).await
        }

        async fn delete_identity(&self, address: &str) -> crate::store::error::Result<()> {
            self.inner.delete_identity(address).await
        }

        async fn get_session(
            &self,
            address: &str,
        ) -> crate::store::error::Result<Option<bytes::Bytes>> {
            self.inner.get_session(address).await
        }

        async fn put_session(
            &self,
            address: &str,
            session: &[u8],
        ) -> crate::store::error::Result<()> {
            self.inner.put_session(address, session).await
        }

        async fn delete_session(&self, address: &str) -> crate::store::error::Result<()> {
            self.gate_delete(DeleteTarget::Session).await?;
            self.inner.delete_session(address).await
        }

        async fn store_prekey(
            &self,
            id: u32,
            record: &[u8],
            uploaded: PreKeyUploadState,
        ) -> crate::store::error::Result<()> {
            self.inner.store_prekey(id, record, uploaded).await
        }

        async fn load_prekey(&self, id: u32) -> crate::store::error::Result<Option<bytes::Bytes>> {
            self.inner.load_prekey(id).await
        }

        async fn mark_prekeys_uploaded(&self, ids: &[u32]) -> crate::store::error::Result<()> {
            self.inner.mark_prekeys_uploaded(ids).await
        }

        async fn remove_prekey(&self, id: u32) -> crate::store::error::Result<()> {
            self.inner.remove_prekey(id).await
        }

        async fn get_max_prekey_id(&self) -> crate::store::error::Result<u32> {
            self.inner.get_max_prekey_id().await
        }

        async fn store_signed_prekey(
            &self,
            id: u32,
            record: &[u8],
        ) -> crate::store::error::Result<()> {
            self.inner.store_signed_prekey(id, record).await
        }

        async fn load_signed_prekey(
            &self,
            id: u32,
        ) -> crate::store::error::Result<Option<Vec<u8>>> {
            self.inner.load_signed_prekey(id).await
        }

        async fn load_all_signed_prekeys(
            &self,
        ) -> crate::store::error::Result<Vec<(u32, Vec<u8>)>> {
            self.inner.load_all_signed_prekeys().await
        }

        async fn remove_signed_prekey(&self, id: u32) -> crate::store::error::Result<()> {
            self.inner.remove_signed_prekey(id).await
        }

        async fn put_sender_key(
            &self,
            address: &str,
            record: &[u8],
        ) -> crate::store::error::Result<()> {
            self.inner.put_sender_key(address, record).await
        }

        async fn get_sender_key(
            &self,
            address: &str,
        ) -> crate::store::error::Result<Option<Vec<u8>>> {
            self.inner.get_sender_key(address).await
        }

        async fn delete_sender_key(&self, address: &str) -> crate::store::error::Result<()> {
            self.gate_delete(DeleteTarget::SenderKey).await?;
            self.inner.delete_sender_key(address).await
        }
    }

    async fn run_gated_flush(
        cache: Arc<SignalStoreCache>,
        backend: Arc<DeleteBarrierBackend>,
    ) -> Result<(), SignalCacheFlushError> {
        let flush_cache = cache.clone();
        let flush_backend = backend.clone();
        let task = tokio::spawn(async move { flush_cache.flush(flush_backend.as_ref()).await });

        backend.entered.wait().await;
        backend.release.wait().await;
        task.await.expect("flush task")
    }

    /// A raised lease gates the wire until a flush actually persists it; a
    /// plain (decrypt-style) session write never does.
    #[tokio::test]
    async fn session_lease_gates_until_a_successful_flush() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();

        cache
            .put_session(&addr("15550000001"), SessionRecord::new_fresh())
            .await;
        assert!(
            !cache.needs_pre_wire_flush().await,
            "a dirty session without a raised lease must not gate the wire"
        );

        cache
            .put_session(&addr("15550000002"), leased_record())
            .await;
        assert!(cache.needs_pre_wire_flush().await);

        cache.flush(&backend).await.unwrap();
        assert!(
            !cache.needs_pre_wire_flush().await,
            "a persisted lease releases the gate"
        );
    }

    /// A failed flush must keep the gate closed — the lease never reached
    /// storage, so the ciphertext must keep waiting.
    #[tokio::test]
    async fn failed_flush_keeps_the_gate_closed() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();

        cache
            .put_session(&addr("15550000003"), leased_record())
            .await;
        backend.set_fail_session_writes(true);
        assert!(cache.flush(&backend).await.is_err());
        assert!(
            cache.needs_pre_wire_flush().await,
            "an unpersisted lease must keep gating the wire"
        );

        backend.set_fail_session_writes(false);
        cache.flush(&backend).await.unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
    }

    #[tokio::test]
    async fn a_checked_out_lease_stays_gated_when_its_snapshot_write_fails() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        let a = addr("15550000004");

        cache.put_session(&a, leased_record()).await;
        let taken = cache.get_session(&a, &backend).await.unwrap().unwrap();

        backend.set_fail_session_writes(true);
        assert!(cache.flush(&backend).await.is_err());
        assert!(
            cache.needs_pre_wire_flush().await,
            "a failed snapshot write must keep the checked-out lease gated"
        );
        backend.set_fail_session_writes(false);
        cache.flush(&backend).await.unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
        cache.put_session(&a, taken).await;
        cache.flush(&backend).await.unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
    }

    /// Outbound sender-key advances gate the wire; decrypt-side dirtiness
    /// (no wire gate mark) must not, so group receives never force a sync
    /// flush onto an unrelated DM send.
    #[tokio::test]
    async fn only_encrypt_marked_sender_keys_gate_the_wire() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        let name = SenderKeyName::from_parts("g@g.us", "u@s.whatsapp.net:0");

        cache
            .put_sender_key(&name, SenderKeyRecord::new_empty())
            .await;
        assert!(
            !cache.needs_pre_wire_flush().await,
            "a decrypt-side sender-key write must not gate the wire"
        );

        let mut outbound = SenderKeyRecord::new_empty();
        outbound.mark_wire_gated();
        cache.put_sender_key(&name, outbound).await;
        assert!(cache.needs_pre_wire_flush().await);

        cache.flush(&backend).await.unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
    }

    /// A backend can commit a prefix of a default per-key batch and then
    /// report an error. The cache must retain every gate until a later retry
    /// confirms all current values, including the row after the prefix.
    #[tokio::test]
    async fn partial_session_batch_failure_keeps_all_gates_for_retry() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        let first = addr("15550001021");
        let second = addr("15550001022");
        cache.put_session(&first, leased_record()).await;
        cache.put_session(&second, leased_record()).await;
        backend.set_fail_session_after_prefix(Some(1));

        assert!(cache.flush(&backend).await.is_err());
        assert!(cache.needs_pre_wire_flush().await);
        {
            let state = cache.lock_sessions().await;
            assert!(state.dirty.contains(first.as_str()));
            assert!(state.dirty.contains(second.as_str()));
            assert!(state.reservation_pending.contains(first.as_str()));
            assert!(state.reservation_pending.contains(second.as_str()));
        }
        let first_written = backend.get_session(first.as_str()).await.unwrap().is_some();
        let second_written = backend
            .get_session(second.as_str())
            .await
            .unwrap()
            .is_some();
        assert_ne!(
            first_written, second_written,
            "the injected backend must commit exactly one prefix row"
        );

        backend.set_fail_session_after_prefix(None);
        cache.flush(&backend).await.unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
        assert!(backend.get_session(first.as_str()).await.unwrap().is_some());
        assert!(
            backend
                .get_session(second.as_str())
                .await
                .unwrap()
                .is_some()
        );
    }

    /// The sender-key counterpart of `failed_flush_keeps_the_gate_closed`: a
    /// flush that fails writing the chain advance must keep the wire gated.
    #[tokio::test]
    async fn failed_flush_keeps_the_sender_key_gate_closed() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        let name = SenderKeyName::from_parts("g@g.us", "u@s.whatsapp.net:0");

        let mut outbound = SenderKeyRecord::new_empty();
        outbound.mark_wire_gated();
        cache.put_sender_key(&name, outbound).await;

        backend.set_fail_sender_key_writes(true);
        assert!(cache.flush(&backend).await.is_err());
        assert!(
            cache.needs_pre_wire_flush().await,
            "an unpersisted sender-key advance must keep gating the wire"
        );

        backend.set_fail_sender_key_writes(false);
        cache.flush(&backend).await.unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
    }

    #[tokio::test]
    async fn session_tombstone_keeps_gate_until_delete_is_durable() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(DeleteBarrierBackend::new(DeleteTarget::Session));
        let address = addr("15550000007");

        backend
            .inner
            .put_session(address.as_str(), b"durable session")
            .await
            .unwrap();
        cache.put_session(&address, leased_record()).await;
        cache.delete_session(&address).await;
        assert!(cache.needs_pre_wire_flush().await);

        assert!(
            run_gated_flush(cache.clone(), backend.clone())
                .await
                .is_err()
        );
        assert!(cache.needs_pre_wire_flush().await);
        assert!(
            backend
                .inner
                .get_session(address.as_str())
                .await
                .unwrap()
                .is_some()
        );

        backend.fail_delete.store(false, Ordering::Release);
        run_gated_flush(cache.clone(), backend.clone())
            .await
            .unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
        assert!(
            backend
                .inner
                .get_session(address.as_str())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn sender_key_tombstone_keeps_gate_until_delete_is_durable() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(DeleteBarrierBackend::new(DeleteTarget::SenderKey));
        let name = SenderKeyName::from_parts("g@g.us", "u@s.whatsapp.net:0");

        backend
            .inner
            .put_sender_key(name.cache_key(), b"durable sender key")
            .await
            .unwrap();
        let mut outbound = SenderKeyRecord::new_empty();
        outbound.mark_wire_gated();
        cache.put_sender_key(&name, outbound).await;
        cache.delete_sender_key(name.cache_key()).await;
        assert!(cache.needs_pre_wire_flush().await);

        assert!(
            run_gated_flush(cache.clone(), backend.clone())
                .await
                .is_err()
        );
        assert!(cache.needs_pre_wire_flush().await);
        assert!(
            backend
                .inner
                .get_sender_key(name.cache_key())
                .await
                .unwrap()
                .is_some()
        );

        backend.fail_delete.store(false, Ordering::Release);
        run_gated_flush(cache.clone(), backend.clone())
            .await
            .unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
        assert!(
            backend
                .inner
                .get_sender_key(name.cache_key())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn durable_sender_key_delete_does_not_block_unrelated_chains() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(DeleteBarrierBackend::new(DeleteTarget::SenderKey));
        backend.fail_delete.store(false, Ordering::Release);
        let target = SenderKeyName::from_parts("g1@g.us", "u@s.whatsapp.net:0");
        let unrelated = SenderKeyName::from_parts("g2@g.us", "u@s.whatsapp.net:0");
        cache
            .put_sender_key(&target, SenderKeyRecord::new_empty())
            .await;
        let target_lock = cache.sender_key_lock(&target).await;

        let deletion = tokio::spawn({
            let cache = cache.clone();
            let backend = backend.clone();
            async move {
                cache
                    .delete_sender_key_durable(&target, backend.as_ref())
                    .await
            }
        });
        backend.entered.wait().await;

        assert!(
            target_lock.try_lock().is_none(),
            "the target chain must remain serialized during backend deletion"
        );
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            cache.put_sender_key(&unrelated, SenderKeyRecord::new_empty()),
        )
        .await
        .expect("backend latency for one chain must not hold the global cache lock");

        backend.release.wait().await;
        deletion
            .await
            .expect("delete task")
            .expect("durable delete");
        assert!(
            cache
                .get_sender_key(&unrelated, backend.as_ref())
                .await
                .unwrap()
                .is_some(),
            "unrelated state must remain available"
        );
    }

    /// Cleanup racing a post-flush write must not release its durability gate.
    #[tokio::test]
    async fn clear_after_flush_retains_every_post_flush_write_and_wire_gate() {
        const PREKEY_ID: u32 = 7001;

        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::with_max_entries_and_incarnation(
            DEFAULT_MAX_CACHE_ENTRIES,
            [0xA1; 16],
        );
        let address = addr("15550000005");
        let name = SenderKeyName::from_parts("g@g.us", "u@s.whatsapp.net:0");

        cache.flush(&backend).await.unwrap();
        cache.put_session(&address, leased_record()).await;
        cache.put_identity(&address, &[7; 32]).await;
        backend
            .store_prekey(PREKEY_ID, b"prekey", PreKeyUploadState::Pending)
            .await
            .unwrap();
        cache.remove_prekey(PREKEY_ID, address.as_str()).await;
        let mut outbound = SenderKeyRecord::new_empty();
        outbound.mark_wire_gated();
        cache.put_sender_key(&name, outbound).await;

        cache.clear_after_flush().await;

        assert!(cache.needs_pre_wire_flush().await);
        {
            let sessions = cache.sessions.lock().await;
            assert_eq!(sessions.incarnation, [0xA1; 16]);
            assert!(sessions.dirty.contains(address.as_str()));
            assert!(sessions.reservation_pending.contains(address.as_str()));
        }
        {
            let identities = cache.identities.lock().await;
            assert!(identities.dirty.contains(address.as_str()));
        }
        {
            let sender_keys = cache.sender_keys.lock().await;
            assert_eq!(sender_keys.incarnation, [0xA1; 16]);
            assert!(sender_keys.dirty.contains(name.cache_key()));
            assert!(sender_keys.wire_gate_pending.contains(name.cache_key()));
        }
        assert!(
            cache
                .lock_sessions()
                .await
                .removed_prekeys
                .contains_key(&ConsumedPrekey::Classic(PREKEY_ID))
        );

        cache.flush(&backend).await.unwrap();

        assert!(!cache.needs_pre_wire_flush().await);
        assert!(
            backend
                .get_session(address.as_str())
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            backend.load_identity(address.as_str()).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([7; 32]))
        );
        assert!(
            backend
                .get_sender_key(name.cache_key())
                .await
                .unwrap()
                .is_some()
        );
        assert!(backend.load_prekey(PREKEY_ID).await.unwrap().is_none());
    }

    /// A lossy clear can drop the gate because the transport is already gone.
    #[tokio::test]
    async fn clear_drops_a_pending_tombstone_gate() {
        let cache = SignalStoreCache::new();
        let a = addr("15550000006");

        cache.put_session(&a, leased_record()).await;
        cache.delete_session(&a).await;
        assert!(cache.needs_pre_wire_flush().await);

        cache.clear().await;
        assert!(!cache.needs_pre_wire_flush().await);
    }

    /// One case per mutation site of either pending set. A site that changes a
    /// set without republishing its flag lets a send publish ciphertext whose
    /// lease is only in memory, so the agreement is checked after each.
    #[tokio::test]
    async fn every_pending_set_mutation_keeps_its_flag_in_agreement() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        let a = addr("15550000010");
        let name = SenderKeyName::from_parts("g@g.us", "u@s.whatsapp.net:0");

        // SessionStoreState::put_with_key
        cache.put_session(&a, leased_record()).await;
        assert!(cache.needs_pre_wire_flush().await);
        assert_gate_agrees(&cache, "a session lease insert").await;

        // flush: the written batch leaves the set
        cache.flush(&backend).await.unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
        assert_gate_agrees(&cache, "a session flush").await;

        // flush: a persisted tombstone leaves the set
        cache.put_session(&a, leased_record()).await;
        cache.delete_session(&a).await;
        assert!(cache.needs_pre_wire_flush().await);
        assert_gate_agrees(&cache, "a session tombstone").await;
        cache.flush(&backend).await.unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
        assert_gate_agrees(&cache, "a session tombstone flush").await;

        // SessionStoreState::clear
        cache.put_session(&a, leased_record()).await;
        cache.clear().await;
        assert_gate_agrees(&cache, "a session clear").await;

        // SenderKeyStoreState::put
        cache.put_sender_key(&name, gated_sender_key()).await;
        assert!(cache.needs_pre_wire_flush().await);
        assert_gate_agrees(&cache, "a sender-key lease insert").await;

        // flush: the written batch leaves the set
        cache.flush(&backend).await.unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
        assert_gate_agrees(&cache, "a sender-key flush").await;

        // flush: a persisted sender-key tombstone leaves the set
        cache.put_sender_key(&name, gated_sender_key()).await;
        cache.delete_sender_key(name.cache_key()).await;
        assert!(cache.needs_pre_wire_flush().await);
        assert_gate_agrees(&cache, "a sender-key tombstone").await;
        cache.flush(&backend).await.unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
        assert_gate_agrees(&cache, "a sender-key tombstone flush").await;

        // delete_sender_key_durable
        cache.put_sender_key(&name, gated_sender_key()).await;
        assert!(cache.needs_pre_wire_flush().await);
        cache
            .delete_sender_key_durable(&name, &backend)
            .await
            .unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
        assert_gate_agrees(&cache, "a durable sender-key delete").await;

        // SenderKeyStoreState::clear
        cache.put_sender_key(&name, gated_sender_key()).await;
        cache.clear().await;
        assert_gate_agrees(&cache, "a sender-key clear").await;
    }

    /// A durable delete whose backend call failed never persisted the
    /// tombstone, so the gate it inherited must survive the failure.
    #[tokio::test]
    async fn a_failed_durable_delete_keeps_the_gate_closed() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(DeleteBarrierBackend::new(DeleteTarget::SenderKey));
        let name = SenderKeyName::from_parts("g@g.us", "u@s.whatsapp.net:0");

        cache.put_sender_key(&name, gated_sender_key()).await;
        assert!(cache.needs_pre_wire_flush().await);

        let deletion = tokio::spawn({
            let cache = cache.clone();
            let backend = backend.clone();
            let name = name.clone();
            async move {
                cache
                    .delete_sender_key_durable(&name, backend.as_ref())
                    .await
            }
        });
        backend.entered.wait().await;
        backend.release.wait().await;
        assert!(deletion.await.expect("delete task").is_err());

        assert!(
            cache.needs_pre_wire_flush().await,
            "an unpersisted tombstone must keep gating the wire"
        );
        assert_gate_agrees(&cache, "a failed durable delete").await;
    }

    /// A failed durable delete leaves an in-process dirty tombstone: reads
    /// in this process see no chain and the next flush retries the backend
    /// delete, but if the process stops first, a fresh cache over the same
    /// backend (a restart) resurrects the row. Callers must not treat the
    /// tombstone as durable retirement.
    #[tokio::test]
    async fn a_failed_durable_delete_tombstone_is_in_process_only() {
        use std::time::Duration;

        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(DeleteBarrierBackend::new(DeleteTarget::SenderKey));
        let name =
            SenderKeyName::from_parts("120363000000000098@g.us", "19995551098@s.whatsapp.net:0");

        let record = {
            use crate::libsignal::protocol::KeyPair;
            let mut rng = rand::make_rng::<rand::rngs::StdRng>();
            let kp = KeyPair::generate(&mut rng);
            let mut record = SenderKeyRecord::new_empty();
            record
                .add_sender_key_state(3, 3, 0, &[7u8; 32], kp.public_key, Some(kp.private_key))
                .expect("valid sender key state");
            record
        };
        cache.put_sender_key(&name, record).await;
        cache.flush(backend.as_ref()).await.unwrap();
        assert!(
            backend
                .inner
                .get_sender_key(name.cache_key())
                .await
                .unwrap()
                .is_some(),
            "the chain is durable before the failed delete"
        );

        let deletion = tokio::spawn({
            let cache = cache.clone();
            let backend = backend.clone();
            let name = name.clone();
            async move {
                cache
                    .delete_sender_key_durable(&name, backend.as_ref())
                    .await
            }
        });
        if tokio::time::timeout(Duration::from_secs(5), async {
            backend.entered.wait().await;
            backend.release.wait().await;
        })
        .await
        .is_err()
        {
            deletion.abort();
            let _ = deletion.await;
            panic!("sender-key deletion did not rendezvous with the backend");
        }
        assert!(deletion.await.expect("delete task").is_err());

        assert!(
            cache
                .get_sender_key(&name, backend.as_ref())
                .await
                .unwrap()
                .is_none(),
            "the tombstone hides the chain in this process"
        );
        let restarted = SignalStoreCache::new();
        let revived = restarted
            .get_sender_key(&name, backend.as_ref())
            .await
            .unwrap()
            .expect("the backend row survives the failed delete across a restart");
        assert_eq!(revived.sender_key_state().unwrap().chain_id(), 3);
    }

    /// A failed flush must leave the flag raised, not just the set: the flag is
    /// what the send path actually reads.
    #[tokio::test]
    async fn a_failed_flush_leaves_both_flags_raised() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        let name = SenderKeyName::from_parts("g@g.us", "u@s.whatsapp.net:0");

        cache
            .put_session(&addr("15550000011"), leased_record())
            .await;
        cache.put_sender_key(&name, gated_sender_key()).await;

        backend.set_fail_session_writes(true);
        assert!(cache.flush(&backend).await.is_err());
        assert!(cache.wire_gates[SESSION_WIRE_GATE].load(Ordering::Acquire));
        assert_gate_agrees(&cache, "a failed session flush").await;

        backend.set_fail_session_writes(false);
        backend.set_fail_sender_key_writes(true);
        assert!(cache.flush(&backend).await.is_err());
        assert!(cache.wire_gates[SENDER_KEY_WIRE_GATE].load(Ordering::Acquire));
        assert_gate_agrees(&cache, "a failed sender-key flush").await;

        backend.set_fail_sender_key_writes(false);
        cache.flush(&backend).await.unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
        assert_gate_agrees(&cache, "a successful flush").await;
    }

    /// A restore that lost the race for the sessions lock is still holding its
    /// record, and with it any lease that record raised. No flag has seen it,
    /// so the query has to fall back to the drain.
    #[tokio::test]
    async fn a_queued_restore_holding_a_lease_keeps_the_gate_closed() {
        let backend = InMemoryBackend::new();
        let cache = SignalStoreCache::new();
        let a = addr("15550000012");

        let (record, checkout) = cache.checkout_session(&a, &backend).await.unwrap();
        assert!(record.is_none(), "no session was stored for this address");

        let guard = cache.sessions.lock().await;
        let SessionCheckoutStoreResult::Pending(completion) =
            cache.restore_session_from_checkout(&a, leased_record(), checkout, false)
        else {
            panic!("a contended sessions lock must queue the restore");
        };
        drop(guard);

        assert!(
            !cache.wire_gates[SESSION_WIRE_GATE].load(Ordering::Acquire),
            "the queued lease has not reached the set yet"
        );
        assert!(
            cache.needs_pre_wire_flush().await,
            "a queued restore's lease must keep gating the wire"
        );
        assert!(
            completion.load(Ordering::Acquire),
            "the restore was applied"
        );
        assert_gate_agrees(&cache, "a drained restore").await;
    }

    /// A lease insert that has completed can never be missed by a later query.
    /// The reverse skew is fine: an early `true` only costs a flush.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_completed_lease_insert_is_never_missed_by_a_concurrent_query() {
        const ROUNDS: usize = 64;

        for round in 0..ROUNDS {
            let cache = Arc::new(SignalStoreCache::new());
            let raised = Arc::new(AtomicBool::new(false));
            let writer = tokio::spawn({
                let cache = cache.clone();
                let raised = raised.clone();
                async move {
                    cache
                        .put_session(&addr(&format!("1555001{round:04}")), leased_record())
                        .await;
                    raised.store(true, Ordering::Release);
                }
            });

            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    // Load first: if this reads `true`, the insert is ordered
                    // before the query below, which therefore may not miss it.
                    let announced = raised.load(Ordering::Acquire);
                    let gate = cache.needs_pre_wire_flush().await;
                    if announced {
                        assert!(gate, "a completed lease insert left the gate open");
                        return;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the writer must finish");
            writer.await.expect("writer task");
        }
    }
}

/// The cold-read race, driven against every store that runs it: a read leaves
/// the lock, a newer record is written and made durable, the entry is dropped
/// as a clean one, and the read comes back to a slot that is absent again.
/// Existence alone cannot separate that from "never written", so each of these
/// asserts that the pre-write bytes do not land.
#[cfg(test)]
struct IdentityTestRuntime;

#[cfg(test)]
impl crate::runtime::Runtime for IdentityTestRuntime {
    #[cfg(not(target_arch = "wasm32"))]
    fn try_spawn_detached(&self, future: crate::runtime::BoxFuture<'static, ()>) -> bool {
        self.spawn_detached(future);
        true
    }
    fn spawn(&self, future: crate::runtime::BoxFuture<'static, ()>) -> crate::runtime::AbortHandle {
        let task = tokio::spawn(future);
        crate::runtime::AbortHandle::new(move || task.abort())
    }
    fn sleep(&self, duration: std::time::Duration) -> crate::runtime::BoxFuture<'static, ()> {
        Box::pin(tokio::time::sleep(duration))
    }
    fn spawn_blocking(
        &self,
        task: Box<dyn FnOnce() + Send + 'static>,
    ) -> crate::runtime::BoxFuture<'static, ()> {
        Box::pin(async move {
            tokio::task::spawn_blocking(task).await.unwrap();
        })
    }
    fn yield_now(&self) -> Option<crate::runtime::BoxFuture<'static, ()>> {
        Some(Box::pin(tokio::task::yield_now()))
    }
}

#[cfg(test)]
mod cold_read_race_tests {
    use super::*;
    use crate::libsignal::protocol::{ChainKey, IdentityKey, KeyPair, RootKey, SessionState};
    use crate::store::error::Result as StoreResult;
    use bytes::Bytes;
    use std::sync::atomic::AtomicUsize;

    /// Backend whose reads park on a rendezvous once they have sampled their
    /// bytes, so a test can run a whole write/flush/remove cycle while a reader
    /// sits between its unlocked read and its re-check. Sampling before parking
    /// is what makes those bytes predate the write, as a real backend behaves.
    struct GatedColdRead {
        arrived: async_lock::Barrier,
        release: async_lock::Barrier,
        gated_reads: usize,
        reads: AtomicUsize,
        session: SyncMutex<Option<Vec<u8>>>,
        identity: SyncMutex<Option<IdentityKeyBytes>>,
        fail_identity_after_write: AtomicBool,
        pause_identity_write: AtomicBool,
        pending_identity: SyncMutex<Option<IdentityKeyBytes>>,
        identity_write_release: async_lock::Barrier,
        fail_identity_delete: AtomicBool,
        pause_identity_delete: AtomicBool,
        identity_delete_started: AtomicBool,
        identity_delete_release: async_lock::Barrier,
    }

    impl GatedColdRead {
        fn new(gated_reads: usize) -> Self {
            Self {
                arrived: async_lock::Barrier::new(2),
                release: async_lock::Barrier::new(2),
                gated_reads,
                reads: AtomicUsize::new(0),
                session: SyncMutex::new(None),
                identity: SyncMutex::new(None),
                fail_identity_after_write: AtomicBool::new(false),
                pause_identity_write: AtomicBool::new(false),
                pending_identity: SyncMutex::new(None),
                identity_write_release: async_lock::Barrier::new(2),
                fail_identity_delete: AtomicBool::new(false),
                pause_identity_delete: AtomicBool::new(false),
                identity_delete_started: AtomicBool::new(false),
                identity_delete_release: async_lock::Barrier::new(2),
            }
        }

        fn reads(&self) -> usize {
            self.reads.load(Ordering::Relaxed)
        }

        /// Park this read if it is one of the gated rounds. The retry that
        /// follows a rejected install must not wait on a rendezvous the test
        /// has already passed through.
        async fn gate(&self) {
            if self.reads.fetch_add(1, Ordering::Relaxed) < self.gated_reads {
                self.arrived.wait().await;
                self.release.wait().await;
            }
        }
    }

    #[async_trait::async_trait]
    impl SignalStore for GatedColdRead {
        async fn get_session(&self, _: &str) -> StoreResult<Option<Bytes>> {
            let sampled = self
                .session
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            self.gate().await;
            Ok(sampled.map(Bytes::from))
        }

        async fn put_session(&self, _: &str, session: &[u8]) -> StoreResult<()> {
            *self.session.lock().unwrap_or_else(|p| p.into_inner()) = Some(session.to_vec());
            Ok(())
        }

        async fn delete_session(&self, _: &str) -> StoreResult<()> {
            *self.session.lock().unwrap_or_else(|p| p.into_inner()) = None;
            Ok(())
        }

        async fn load_identity(&self, _: &str) -> StoreResult<Option<IdentityKeyBytes>> {
            let sampled = *self.identity.lock().unwrap_or_else(|p| p.into_inner());
            self.gate().await;
            Ok(sampled)
        }

        async fn put_identity(&self, _: &str, key: IdentityKeyBytes) -> StoreResult<()> {
            if self.pause_identity_write.load(Ordering::Relaxed) {
                *self.pending_identity.lock().unwrap() = Some(key);
                self.identity_write_release.wait().await;
            }
            *self.identity.lock().unwrap_or_else(|p| p.into_inner()) = Some(key);
            if self.fail_identity_after_write.load(Ordering::Relaxed) {
                return Err(
                    std::io::Error::other("synthetic failure after identity commit").into(),
                );
            }
            Ok(())
        }

        async fn delete_identity(&self, _: &str) -> StoreResult<()> {
            self.identity_delete_started.store(true, Ordering::Relaxed);
            if self.pause_identity_delete.load(Ordering::Relaxed) {
                self.identity_delete_release.wait().await;
            }
            if self.fail_identity_delete.load(Ordering::Relaxed) {
                return Err(std::io::Error::other("synthetic identity deletion failure").into());
            }
            *self.identity.lock().unwrap_or_else(|p| p.into_inner()) = None;
            Ok(())
        }

        async fn store_prekey(&self, _: u32, _: &[u8], _: PreKeyUploadState) -> StoreResult<()> {
            unreachable!()
        }
        async fn load_prekey(&self, _: u32) -> StoreResult<Option<Bytes>> {
            unreachable!()
        }
        async fn mark_prekeys_uploaded(&self, _: &[u32]) -> StoreResult<()> {
            unreachable!()
        }
        async fn remove_prekey(&self, _: u32) -> StoreResult<()> {
            unreachable!()
        }
        async fn get_max_prekey_id(&self) -> StoreResult<u32> {
            unreachable!()
        }
        async fn store_signed_prekey(&self, _: u32, _: &[u8]) -> StoreResult<()> {
            unreachable!()
        }
        async fn load_signed_prekey(&self, _: u32) -> StoreResult<Option<Vec<u8>>> {
            unreachable!()
        }
        async fn load_all_signed_prekeys(&self) -> StoreResult<Vec<(u32, Vec<u8>)>> {
            unreachable!()
        }
        async fn remove_signed_prekey(&self, _: u32) -> StoreResult<()> {
            unreachable!()
        }
        async fn put_sender_key(&self, _: &str, _: &[u8]) -> StoreResult<()> {
            unreachable!()
        }
        async fn get_sender_key(&self, _: &str) -> StoreResult<Option<Vec<u8>>> {
            unreachable!()
        }
        async fn delete_sender_key(&self, _: &str) -> StoreResult<()> {
            unreachable!()
        }
    }

    #[tokio::test]
    async fn adv_review_round4_verified_cas_rechecks_retirement_after_ack() {
        for mutation in ["none", "unrelated", "aba", "retire"] {
            let backend = Arc::new(GatedColdRead::new(0));
            let cache = Arc::new(SignalStoreCache::new());
            let address = ProtocolAddress::new("12025550111", 0.into());
            assert!(
                cache
                    .persist_identity_if_absent_or_equal(
                        &address,
                        IdentityKeyBytes::from_bytes([1; 32]),
                        backend.as_ref()
                    )
                    .await
                    .unwrap()
            );
            let epoch = cache.identity_continuity.primary_snapshot();
            backend.pause_identity_write.store(true, Ordering::Relaxed);
            let expected = [(address.clone(), Some(IdentityKeyBytes::from_bytes([1; 32])))];
            let mut write = Box::pin(cache.persist_identities_if_equal_in_epoch(
                &expected,
                IdentityKeyBytes::from_bytes([2; 32]),
                backend.clone(),
                &IdentityTestRuntime,
                epoch,
            ));
            assert!(futures::poll!(write.as_mut()).is_pending());
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while backend.pending_identity.lock().unwrap().is_none() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            match mutation {
                "aba" => {
                    cache.put_identity(&address, &[3; 32]).await;
                    cache.put_identity(&address, &[1; 32]).await;
                }
                "retire" => drop(cache.identity_continuity.changing_primary(["12025550111"])),
                "unrelated" => drop(cache.identity_continuity.changing_primary(["12025550112"])),
                _ => {}
            }
            backend.pause_identity_write.store(false, Ordering::Relaxed);
            backend.identity_write_release.wait().await;
            let accepted = write.await.unwrap();
            assert_eq!(
                accepted,
                matches!(mutation, "none" | "unrelated"),
                "{mutation}"
            );
            cache.flush(backend.as_ref()).await.unwrap();
            cache.clear_after_flush().await;
            let expected = match mutation {
                "aba" => Some(IdentityKeyBytes::from_bytes([1; 32])),
                "retire" => None,
                _ => Some(IdentityKeyBytes::from_bytes([2; 32])),
            };
            assert_eq!(
                backend.load_identity(address.as_str()).await.unwrap(),
                expected,
                "{mutation}"
            );
            assert_eq!(
                cache
                    .get_identity(&address, backend.as_ref())
                    .await
                    .unwrap()
                    .as_deref(),
                expected.as_ref().map(|key| key.as_slice()),
                "{mutation}"
            );
        }
    }

    #[tokio::test]
    async fn adv_review_round4_explicitly_unavailable_epoch_cannot_use_legacy_cas() {
        let backend = Arc::new(GatedColdRead::new(0));
        let cache = Arc::new(SignalStoreCache::new());
        let address = ProtocolAddress::new("12025550114", 0.into());
        assert!(
            cache
                .persist_identity_if_absent_or_equal(
                    &address,
                    IdentityKeyBytes::from_bytes([1; 32]),
                    backend.as_ref()
                )
                .await
                .unwrap()
        );
        assert!(
            !cache
                .persist_identities_if_equal_in_epoch(
                    &[(address.clone(), Some(IdentityKeyBytes::from_bytes([1; 32])))],
                    IdentityKeyBytes::from_bytes([2; 32]),
                    backend.clone(),
                    &IdentityTestRuntime,
                    None
                )
                .await
                .unwrap()
        );
        assert_eq!(
            backend.load_identity(address.as_str()).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([1; 32]))
        );
        assert_eq!(
            cache
                .get_identity(&address, backend.as_ref())
                .await
                .unwrap()
                .unwrap()
                .as_ref(),
            &[1; 32]
        );
    }

    #[tokio::test]
    async fn adv_review_round5_retired_bootstrap_is_removed_after_post_commit_error() {
        for retire in [false, true] {
            let backend = GatedColdRead::new(0);
            let cache = SignalStoreCache::new();
            let address = ProtocolAddress::new("12025550116", 0.into());
            backend.pause_identity_write.store(true, Ordering::Relaxed);
            backend
                .fail_identity_after_write
                .store(true, Ordering::Relaxed);
            let mut write = Box::pin(cache.persist_identity_if_absent_or_equal(
                &address,
                IdentityKeyBytes::from_bytes([1; 32]),
                &backend,
            ));
            assert!(futures::poll!(write.as_mut()).is_pending());
            assert_eq!(
                *backend.pending_identity.lock().unwrap(),
                Some(IdentityKeyBytes::from_bytes([1; 32]))
            );
            if retire {
                drop(cache.identity_continuity.changing_primary([]));
            }
            backend.pause_identity_write.store(false, Ordering::Relaxed);
            let (result, _) = futures::join!(write, backend.identity_write_release.wait());
            assert!(
                result.is_err(),
                "the original storage error must remain observable"
            );
            let expected = (!retire).then_some(IdentityKeyBytes::from_bytes([1; 32]));
            assert_eq!(
                cache
                    .get_identity(&address, &backend)
                    .await
                    .unwrap()
                    .as_deref(),
                expected.as_ref().map(|key| key.as_slice()),
                "retired={retire}"
            );
            assert_eq!(
                backend.load_identity(address.as_str()).await.unwrap(),
                expected
            );
            backend
                .fail_identity_after_write
                .store(false, Ordering::Relaxed);
            cache.flush(&backend).await.unwrap();
            cache.clear_after_flush().await;
            assert_eq!(
                cache
                    .get_identity(&address, &backend)
                    .await
                    .unwrap()
                    .as_deref(),
                expected.as_ref().map(|key| key.as_slice())
            );
        }
    }

    #[tokio::test]
    async fn adv_review_round4_verified_cas_rejection_keeps_deletion_owned() {
        for cancel in [false, true] {
            let backend = Arc::new(GatedColdRead::new(0));
            let cache = Arc::new(SignalStoreCache::new());
            let address = ProtocolAddress::new("12025550113", 0.into());
            assert!(
                cache
                    .persist_identity_if_absent_or_equal(
                        &address,
                        IdentityKeyBytes::from_bytes([1; 32]),
                        backend.as_ref()
                    )
                    .await
                    .unwrap()
            );
            let epoch = cache.identity_continuity.primary_snapshot();
            backend.pause_identity_write.store(true, Ordering::Relaxed);
            let expected = [(address.clone(), Some(IdentityKeyBytes::from_bytes([1; 32])))];
            let mut write = Box::pin(cache.persist_identities_if_equal_in_epoch(
                &expected,
                IdentityKeyBytes::from_bytes([2; 32]),
                backend.clone(),
                &IdentityTestRuntime,
                epoch,
            ));
            assert!(futures::poll!(write.as_mut()).is_pending());
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while backend.pending_identity.lock().unwrap().is_none() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            drop(cache.identity_continuity.changing_primary(["12025550113"]));
            backend
                .fail_identity_delete
                .store(!cancel, Ordering::Relaxed);
            backend
                .pause_identity_delete
                .store(cancel, Ordering::Relaxed);
            backend.pause_identity_write.store(false, Ordering::Relaxed);
            backend.identity_write_release.wait().await;
            if cancel {
                tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    while cache.identities.try_lock().is_some() {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
                drop(write);
                backend
                    .pause_identity_delete
                    .store(false, Ordering::Relaxed);
                backend.identity_delete_release.wait().await;
            } else {
                assert!(write.await.is_err());
                let state = cache.identities.lock().await;
                assert!(state.deleted.contains(address.as_str()));
                assert!(
                    state
                        .cache
                        .get(address.as_str())
                        .is_some_and(Option::is_none)
                );
                drop(state);
                backend.fail_identity_delete.store(false, Ordering::Relaxed);
            }
            cache.flush(backend.as_ref()).await.unwrap();
            cache.clear_after_flush().await;
            assert_eq!(backend.load_identity(address.as_str()).await.unwrap(), None);
            assert!(
                cache
                    .get_identity(&address, backend.as_ref())
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn adv_review_round5_retired_rotation_is_removed_after_post_commit_error() {
        for retire in [false, true] {
            let backend = Arc::new(GatedColdRead::new(0));
            let cache = Arc::new(SignalStoreCache::new());
            let address = ProtocolAddress::new("12025550117", 0.into());
            assert!(
                cache
                    .persist_identity_if_absent_or_equal(
                        &address,
                        IdentityKeyBytes::from_bytes([1; 32]),
                        backend.as_ref()
                    )
                    .await
                    .unwrap()
            );
            let epoch = cache.identity_continuity.primary_snapshot();
            backend.pause_identity_write.store(true, Ordering::Relaxed);
            backend
                .fail_identity_after_write
                .store(true, Ordering::Relaxed);
            let expected = [(address.clone(), Some(IdentityKeyBytes::from_bytes([1; 32])))];
            let mut write = Box::pin(cache.persist_identities_if_equal_in_epoch(
                &expected,
                IdentityKeyBytes::from_bytes([2; 32]),
                backend.clone(),
                &IdentityTestRuntime,
                epoch,
            ));
            assert!(futures::poll!(write.as_mut()).is_pending());
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while backend.pending_identity.lock().unwrap().is_none() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            if retire {
                drop(cache.identity_continuity.changing_primary([]));
            }
            backend.pause_identity_write.store(false, Ordering::Relaxed);
            backend.identity_write_release.wait().await;
            assert!(write.await.is_err());
            let expected = (!retire).then_some(IdentityKeyBytes::from_bytes([1; 32]));
            assert_eq!(
                cache
                    .get_identity(&address, backend.as_ref())
                    .await
                    .unwrap()
                    .as_deref(),
                expected.as_ref().map(|key| key.as_slice()),
                "retired={retire}"
            );
            assert_eq!(
                backend.load_identity(address.as_str()).await.unwrap(),
                (!retire).then_some(IdentityKeyBytes::from_bytes([2; 32]))
            );
            backend
                .fail_identity_after_write
                .store(false, Ordering::Relaxed);
            cache.flush(backend.as_ref()).await.unwrap();
            cache.clear_after_flush().await;
            assert_eq!(
                backend.load_identity(address.as_str()).await.unwrap(),
                expected
            );
            assert_eq!(
                cache
                    .get_identity(&address, backend.as_ref())
                    .await
                    .unwrap()
                    .as_deref(),
                expected.as_ref().map(|key| key.as_slice())
            );
        }
    }

    #[tokio::test]
    /// Dropping a waiter cannot let an older storage write overtake a newer CAS.
    async fn cancelled_verified_identity_write_finishes_before_a_newer_cas() {
        let backend = Arc::new(GatedColdRead::new(0));
        let cache = Arc::new(SignalStoreCache::new());
        let address = ProtocolAddress::new("12025550168", 0.into());
        assert!(
            cache
                .persist_identity_if_absent_or_equal(
                    &address,
                    IdentityKeyBytes::from_bytes([1; 32]),
                    backend.as_ref()
                )
                .await
                .unwrap()
        );
        backend.pause_identity_write.store(true, Ordering::Relaxed);
        let first = [(address.clone(), Some(IdentityKeyBytes::from_bytes([1; 32])))];
        let mut write = Box::pin(cache.persist_identities_if_equal(
            &first,
            IdentityKeyBytes::from_bytes([2; 32]),
            backend.clone(),
            &IdentityTestRuntime,
        ));
        assert!(futures::poll!(write.as_mut()).is_pending());
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while backend.pending_identity.lock().unwrap().is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let unrelated = ProtocolAddress::new("12025550184", 0.into());
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            assert_eq!(
                cache
                    .get_identity(&address, backend.as_ref())
                    .await
                    .unwrap()
                    .unwrap()
                    .as_ref(),
                &[1; 32]
            );
            cache.put_identity(&unrelated, &[7; 32]).await;
        })
        .await
        .expect("hosted backend I/O must not hold the identity mutex");
        drop(write);
        let second = [(address.clone(), Some(IdentityKeyBytes::from_bytes([2; 32])))];
        let mut newer = Box::pin(cache.persist_identities_if_equal(
            &second,
            IdentityKeyBytes::from_bytes([3; 32]),
            backend.clone(),
            &IdentityTestRuntime,
        ));
        assert!(futures::poll!(newer.as_mut()).is_pending());
        assert_eq!(
            *backend.identity.lock().unwrap(),
            Some(IdentityKeyBytes::from_bytes([1; 32]))
        );
        backend.pause_identity_write.store(false, Ordering::Relaxed);
        backend.identity_write_release.wait().await;
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(5), newer)
                .await
                .unwrap()
                .unwrap()
        );
        assert_eq!(
            *backend.identity.lock().unwrap(),
            Some(IdentityKeyBytes::from_bytes([3; 32]))
        );
        assert_eq!(
            cache
                .get_identity(&address, backend.as_ref())
                .await
                .unwrap()
                .unwrap()
                .as_ref(),
            &[3; 32]
        );
        assert!(
            !cache
                .identities
                .lock()
                .await
                .dirty
                .contains(address.as_str())
        );
    }

    /// Eviction while waiting for a writer is not a change of the trusted key.
    #[tokio::test]
    async fn verified_identity_cas_reloads_an_evicted_anchor_before_claiming_a_conflict() {
        for previous in [Some(IdentityKeyBytes::from_bytes([1; 32])), None] {
            let backend = Arc::new(GatedColdRead::new(1));
            *backend.identity.lock().unwrap() = previous;
            let cache = Arc::new(SignalStoreCache::new());
            let address = ProtocolAddress::new("12025550186", 0.into());
            let flush = cache.flush_lock.lock().await;
            let operation = {
                let cache = cache.clone();
                let backend = backend.clone();
                let address = address.clone();
                tokio::spawn(async move {
                    cache
                        .persist_identities_if_equal(
                            &[(address, previous)],
                            IdentityKeyBytes::from_bytes([2; 32]),
                            backend,
                            &IdentityTestRuntime,
                        )
                        .await
                })
            };
            backend.arrived.wait().await;
            backend.release.wait().await;
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while cache.try_get_identity(&address).is_none() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            {
                let mut state = cache.identities.lock().await;
                for index in 0..=high_watermark(0) {
                    state
                        .cache
                        .insert(Arc::from(format!("eviction-peer-{index}")), None);
                }
                state.evict_if_needed(0);
            }
            assert!(cache.try_get_identity(&address).is_none());
            drop(flush);
            assert!(
                tokio::time::timeout(std::time::Duration::from_secs(5), operation)
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap(),
                "cache eviction is not a CAS conflict"
            );
            assert_eq!(
                *backend.identity.lock().unwrap(),
                Some(IdentityKeyBytes::from_bytes([2; 32]))
            );
        }
    }

    /// A batch exceeding cache slack exercises bounded retries and the fallback.
    #[tokio::test]
    async fn verified_identity_cas_finishes_under_continuous_cache_eviction() {
        for previous in [Some(IdentityKeyBytes::from_bytes([1; 32])), None] {
            let backend = Arc::new(GatedColdRead::new(0));
            *backend.identity.lock().unwrap() = previous;
            let cache = Arc::new(SignalStoreCache::with_max_entries(0));
            let expected: Vec<_> = (0..=high_watermark(0))
                .map(|index| {
                    (
                        ProtocolAddress::new(&format!("eviction-peer-{index}"), 0.into()),
                        previous,
                    )
                })
                .collect();
            assert!(
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    cache.persist_identities_if_equal(
                        &expected,
                        IdentityKeyBytes::from_bytes([2; 32]),
                        backend.clone(),
                        &IdentityTestRuntime
                    )
                )
                .await
                .unwrap()
                .unwrap()
            );
            assert_eq!(
                *backend.identity.lock().unwrap(),
                Some(IdentityKeyBytes::from_bytes([2; 32]))
            );
            assert!(backend.reads() <= expected.len() * (UNLOCKED_COLD_READ_ATTEMPTS + 2));
        }
    }

    /// A Signal save during hosted storage I/O wins cache publication and flush.
    #[tokio::test]
    async fn verified_identity_write_preserves_a_concurrent_signal_save() {
        let backend = Arc::new(GatedColdRead::new(0));
        let cache = Arc::new(SignalStoreCache::new());
        let address = ProtocolAddress::new("12025550185", 0.into());
        assert!(
            cache
                .persist_identity_if_absent_or_equal(
                    &address,
                    IdentityKeyBytes::from_bytes([1; 32]),
                    backend.as_ref()
                )
                .await
                .unwrap()
        );
        backend.pause_identity_write.store(true, Ordering::Relaxed);
        let expected = [(address.clone(), Some(IdentityKeyBytes::from_bytes([1; 32])))];
        let mut write = Box::pin(cache.persist_identities_if_equal(
            &expected,
            IdentityKeyBytes::from_bytes([2; 32]),
            backend.clone(),
            &IdentityTestRuntime,
        ));
        assert!(futures::poll!(write.as_mut()).is_pending());
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while backend.pending_identity.lock().unwrap().is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let key = IdentityKey::new(PublicKey::from_djb_public_key_bytes(&[3; 32]).unwrap());
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            cache.save_identity(&address, &key, backend.as_ref()),
        )
        .await
        .expect("Signal saves must not wait for hosted backend I/O")
        .unwrap();
        backend.pause_identity_write.store(false, Ordering::Relaxed);
        backend.identity_write_release.wait().await;
        assert!(!write.await.unwrap());
        assert_eq!(
            cache
                .get_identity(&address, backend.as_ref())
                .await
                .unwrap()
                .unwrap()
                .as_ref(),
            &[3; 32]
        );
        assert!(
            cache
                .identities
                .lock()
                .await
                .dirty
                .contains(address.as_str())
        );
        cache.flush(backend.as_ref()).await.unwrap();
        assert_eq!(
            *backend.identity.lock().unwrap(),
            Some(IdentityKeyBytes::from_bytes([3; 32]))
        );
        assert!(
            !cache
                .identities
                .lock()
                .await
                .dirty
                .contains(address.as_str())
        );
    }

    #[tokio::test]
    async fn cancelled_bootstrap_write_cannot_replace_a_saved_primary() {
        let mut outcomes = Vec::new();
        // Commit before cancellation, after it, or after the replacement attempt.
        for commit_point in 0..3 {
            let backend = GatedColdRead::new(0);
            let cache = SignalStoreCache::new();
            let address = ProtocolAddress::new("19990000071", 0.into());
            assert!(
                cache
                    .get_identity(&address, &backend)
                    .await
                    .unwrap()
                    .is_none()
            );
            backend.pause_identity_write.store(true, Ordering::Relaxed);
            let mut write = Box::pin(cache.persist_identity_if_absent_or_equal(
                &address,
                IdentityKeyBytes::from_bytes([1; 32]),
                &backend,
            ));
            assert!(futures::poll!(write.as_mut()).is_pending());
            let pending = backend.pending_identity.lock().unwrap().take().unwrap();
            assert_eq!(pending, IdentityKeyBytes::from_bytes([1; 32]));
            if commit_point == 0 {
                *backend.identity.lock().unwrap() = Some(pending);
            }
            drop(write);
            if commit_point == 1 {
                // Detached storage work may finish after its waiter is gone.
                *backend.identity.lock().unwrap() = Some(pending);
            }
            backend.pause_identity_write.store(false, Ordering::Relaxed);
            let accepted = cache
                .persist_identity_if_absent_or_equal(
                    &address,
                    IdentityKeyBytes::from_bytes([2; 32]),
                    &backend,
                )
                .await
                .unwrap();
            if commit_point == 2 {
                *backend.identity.lock().unwrap() = Some(pending);
            }
            outcomes.push((
                accepted,
                backend.load_identity(address.as_str()).await.unwrap(),
                cache
                    .get_identity(&address, &backend)
                    .await
                    .unwrap()
                    .unwrap()
                    .to_vec(),
            ));
            {
                let mut state = cache.identities.lock().await;
                assert!(state.dirty.contains(address.as_str()));
                state.evict_if_needed(0);
                assert!(state.cache.get(address.as_str()).is_some());
            }
            cache.flush(&backend).await.unwrap();
            cache.clear_after_flush().await;
            assert_eq!(
                cache
                    .get_identity(&address, &backend)
                    .await
                    .unwrap()
                    .unwrap()
                    .as_ref(),
                &[1; 32]
            );
        }
        assert_eq!(
            outcomes,
            vec![
                (
                    false,
                    Some(IdentityKeyBytes::from_bytes([1; 32])),
                    vec![1; 32]
                );
                3
            ]
        );
    }

    #[tokio::test]
    async fn uncertain_bootstrap_write_cannot_be_replaced_through_negative_cache() {
        let backend = GatedColdRead::new(0);
        let cache = SignalStoreCache::new();
        let address = ProtocolAddress::new("15550000003", 0.into());
        assert!(
            cache
                .get_identity(&address, &backend)
                .await
                .unwrap()
                .is_none()
        );
        backend
            .fail_identity_after_write
            .store(true, Ordering::Relaxed);
        assert!(
            cache
                .persist_identity_if_absent_or_equal(
                    &address,
                    IdentityKeyBytes::from_bytes([1; 32]),
                    &backend
                )
                .await
                .is_err()
        );
        backend
            .fail_identity_after_write
            .store(false, Ordering::Relaxed);
        assert!(
            !cache
                .persist_identity_if_absent_or_equal(
                    &address,
                    IdentityKeyBytes::from_bytes([2; 32]),
                    &backend
                )
                .await
                .unwrap()
        );
        assert_eq!(
            backend.load_identity(address.as_str()).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([1; 32]))
        );
    }

    fn session_at_index(index: u32) -> SessionRecord {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let local = IdentityKey::new(KeyPair::generate(&mut rng).public_key);
        let remote = IdentityKey::new(KeyPair::generate(&mut rng).public_key);
        let base_key = KeyPair::generate(&mut rng).public_key;
        let mut state = SessionState::new(3, &local, &remote, &RootKey::new([4u8; 32]), &base_key);
        state.set_sender_chain(
            &KeyPair::generate(&mut rng),
            &ChainKey::new([7u8; 32], index),
        );
        SessionRecord::new(state)
    }

    fn chain_index_of(record: &SessionRecord) -> u32 {
        record
            .session_state()
            .expect("session state")
            .get_sender_chain_key()
            .expect("sender chain")
            .index()
    }

    #[tokio::test]
    async fn adv_review_round3_rejected_ack_retires_the_written_address() {
        let cache = SignalStoreCache::new();
        let backend = GatedColdRead::new(0);
        backend.pause_identity_write.store(true, Ordering::Relaxed);
        let primary = ProtocolAddress::new("12025550173@s.whatsapp.net", 0.into());
        let alias = ProtocolAddress::new("100000000000273@lid", 0.into());
        let epoch = cache.identity_continuity.snapshot();
        let mut write = Box::pin(cache.persist_identity_and_alias_in_epoch(
            &primary,
            Some(&alias),
            IdentityKeyBytes::from_bytes([1; 32]),
            &backend,
            epoch,
        ));
        assert!(futures::poll!(write.as_mut()).is_pending());
        assert_eq!(
            *backend.pending_identity.lock().unwrap(),
            Some(IdentityKeyBytes::from_bytes([1; 32]))
        );
        drop(
            cache
                .identity_continuity
                .changing_primary(["100000000000273"]),
        );
        let (result, _) = futures::join!(write, backend.identity_write_release.wait());
        assert!(!result.unwrap());
        assert_eq!(cache.try_get_identity(&primary), Some(None));
        assert!(backend.identity.lock().unwrap().is_none());
        backend.pause_identity_write.store(false, Ordering::Relaxed);
        cache.flush(&backend).await.unwrap();
        assert!(backend.identity.lock().unwrap().is_none());
    }

    /// Admission is rechecked after the awaited identity loads and
    /// before anything is staged or written: a caller whose refresh
    /// retired while the load was blocked must observe `false` with
    /// the cache and the backend untouched.
    #[tokio::test]
    async fn guarded_persist_rechecks_admission_after_load_before_staging() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedColdRead::new(1));
        let primary = ProtocolAddress::new("12025550181@s.whatsapp.net", 0.into());
        let admitted = Arc::new(AtomicBool::new(true));
        let epoch = cache.identity_continuity.snapshot();
        let write = {
            let cache = cache.clone();
            let backend = backend.clone();
            let admitted = admitted.clone();
            let primary = primary.clone();
            tokio::spawn(async move {
                cache
                    .persist_identity_and_alias_in_epoch_guarded(
                        &primary,
                        None,
                        IdentityKeyBytes::from_bytes([1; 32]),
                        &*backend,
                        epoch,
                        &move || admitted.load(Ordering::Relaxed),
                    )
                    .await
            })
        };
        backend.arrived.wait().await;
        admitted.store(false, Ordering::Relaxed);
        backend.release.wait().await;
        let result = write.await.expect("write task").expect("persist succeeds");
        assert!(!result, "retired admission rejects the write");
        assert!(
            cache.try_get_identity(&primary).is_none(),
            "nothing was staged into the cache"
        );
        assert!(
            backend.identity.lock().unwrap().is_none(),
            "nothing was written to the backend"
        );

        admitted.store(true, Ordering::Relaxed);
        assert!(
            cache
                .persist_identity_and_alias_in_epoch_guarded(
                    &primary,
                    None,
                    IdentityKeyBytes::from_bytes([1; 32]),
                    &*backend,
                    epoch,
                    &move || admitted.load(Ordering::Relaxed),
                )
                .await
                .expect("persist succeeds"),
            "admitted write still lands"
        );
        assert_eq!(
            *backend.identity.lock().unwrap(),
            Some(IdentityKeyBytes::from_bytes([1; 32]))
        );
    }

    #[tokio::test]
    async fn adv_review_round3_rejected_ack_keeps_delete_intent_on_error_or_cancel() {
        for cancel in [false, true] {
            let cache = SignalStoreCache::new();
            let backend = GatedColdRead::new(0);
            backend.pause_identity_write.store(true, Ordering::Relaxed);
            backend
                .fail_identity_delete
                .store(!cancel, Ordering::Relaxed);
            backend
                .pause_identity_delete
                .store(cancel, Ordering::Relaxed);
            let primary = ProtocolAddress::new("12025550176@s.whatsapp.net", 0.into());
            let epoch = cache.identity_continuity.snapshot();
            let mut write = Box::pin(cache.persist_identity_and_alias_in_epoch(
                &primary,
                None,
                IdentityKeyBytes::from_bytes([1; 32]),
                &backend,
                epoch,
            ));
            assert!(futures::poll!(write.as_mut()).is_pending());
            drop(cache.identity_continuity.changing_primary(["12025550176"]));
            backend.identity_write_release.wait().await;
            if cancel {
                assert!(futures::poll!(write.as_mut()).is_pending());
                drop(write);
            } else {
                assert!(write.await.is_err());
            }
            assert_eq!(cache.try_get_identity(&primary), Some(None));
            assert_eq!(
                *backend.identity.lock().unwrap(),
                Some(IdentityKeyBytes::from_bytes([1; 32]))
            );
            assert!(
                cache
                    .identities
                    .lock()
                    .await
                    .deleted
                    .contains(primary.as_str())
            );
            backend.fail_identity_delete.store(false, Ordering::Relaxed);
            backend
                .pause_identity_delete
                .store(false, Ordering::Relaxed);
            backend.pause_identity_write.store(false, Ordering::Relaxed);
            cache.flush(&backend).await.unwrap();
            assert!(backend.identity.lock().unwrap().is_none());
        }
    }

    fn signal_address(user: &str) -> ProtocolAddress {
        ProtocolAddress::new(&format!("{user}@s.whatsapp.net"), 0.into())
    }

    /// A cold refresh's anchors land in chunked batch writes — 210
    /// accounts in three calls, none single — with the CAS and epoch
    /// verdicts still per account: a conflicting stored key and a stale
    /// epoch skip only their own entries.
    #[tokio::test]
    async fn bootstrap_identities_batch_persists_in_chunks_with_per_account_verdicts() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let epoch = cache.identity_continuity.primary_snapshot();
        // One member already anchors a different key; one rotated after
        // the batch fetched it.
        drop(
            cache
                .identity_continuity
                .changing_primary(["100000000000002"]),
        );
        let writes: Vec<BootstrapIdentityWrite> = (0..210)
            .map(|index| BootstrapIdentityWrite {
                address: ProtocolAddress::new(&format!("100000000000{index:03}@lid"), 0.into()),
                alias: None,
                key: IdentityKeyBytes::from_bytes([index as u8; 32]),
                epoch,
            })
            .collect();
        backend
            .put_identity(
                writes[1].address.as_str(),
                IdentityKeyBytes::from_bytes([9; 32]),
            )
            .await
            .unwrap();
        let outcomes = cache
            .persist_bootstrap_identities_batch(&writes, &backend, &|| true)
            .await
            .unwrap();
        assert_eq!(outcomes.iter().filter(|accepted| **accepted).count(), 208);
        assert!(!outcomes[1], "conflicting stored key skips its entry");
        assert!(!outcomes[2], "stale epoch skips its entry");
        assert_eq!(
            backend.identity_batch_write_count(),
            3,
            "208 anchors in chunks of 100, not one write per account"
        );
        assert_eq!(
            backend.identity_single_write_count(),
            1,
            "only the seeded conflict was a single write"
        );
        assert_eq!(
            backend
                .load_identity(writes[1].address.as_str())
                .await
                .unwrap(),
            Some(IdentityKeyBytes::from_bytes([9; 32])),
            "the conflicting anchor is untouched"
        );
        assert_eq!(
            backend
                .load_identity(writes[2].address.as_str())
                .await
                .unwrap(),
            None,
            "the rotated account was not anchored from the stale batch"
        );
        assert_eq!(
            backend
                .load_identity(writes[209].address.as_str())
                .await
                .unwrap(),
            Some(IdentityKeyBytes::from_bytes([209; 32]))
        );
        // A second batch over the same anchors is absent-or-equal: the
        // already-persisted members accept again, verdicts unchanged.
        let outcomes = cache
            .persist_bootstrap_identities_batch(&writes, &backend, &|| true)
            .await
            .unwrap();
        assert_eq!(outcomes.iter().filter(|accepted| **accepted).count(), 208);
    }

    /// An unavailable epoch fails closed per entry, exactly as the
    /// single write does; nothing is written.
    #[tokio::test]
    async fn bootstrap_identities_batch_without_epoch_writes_nothing() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let writes = vec![BootstrapIdentityWrite {
            address: ProtocolAddress::new("100000000000010@lid", 0.into()),
            alias: None,
            key: IdentityKeyBytes::from_bytes([1; 32]),
            epoch: None,
        }];
        assert_eq!(
            cache
                .persist_bootstrap_identities_batch(&writes, &backend, &|| true)
                .await
                .unwrap(),
            vec![false]
        );
        assert_eq!(backend.identity_batch_write_count(), 0);
        assert_eq!(
            backend
                .load_identity(writes[0].address.as_str())
                .await
                .unwrap(),
            None
        );
    }

    /// An early chunk failure leaves later entries pinned but
    /// unattempted; one whose epoch retired during storage loses its
    /// dirty intent instead of being flushed unchecked later.
    #[tokio::test]
    async fn bootstrap_identities_batch_discards_revoked_unattempted_intent() {
        let cache = SignalStoreCache::new();
        let backend = GatedColdRead::new(0);
        let epoch = cache.identity_continuity.primary_snapshot();
        let writes: Vec<BootstrapIdentityWrite> = (0..101)
            .map(|index| BootstrapIdentityWrite {
                address: ProtocolAddress::new(&format!("100000000000{index:03}@lid"), 0.into()),
                alias: None,
                key: IdentityKeyBytes::from_bytes([index as u8; 32]),
                epoch,
            })
            .collect();
        backend.pause_identity_write.store(true, Ordering::Relaxed);
        let mut batch =
            Box::pin(cache.persist_bootstrap_identities_batch(&writes, &backend, &|| true));
        assert!(futures::poll!(batch.as_mut()).is_pending());
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while backend.pending_identity.lock().unwrap().is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        drop(
            cache
                .identity_continuity
                .changing_primary(["100000000000100"]),
        );
        backend
            .fail_identity_after_write
            .store(true, Ordering::Relaxed);
        backend.identity_write_release.wait().await;
        assert!(batch.await.is_err());
        assert_eq!(
            cache.try_get_identity(&writes[100].address),
            Some(None),
            "revoked unattempted anchor is not served from cache"
        );
        assert!(
            !cache
                .identities
                .lock()
                .await
                .dirty
                .contains(writes[100].address.as_str()),
            "revoked unattempted intent cannot flush later"
        );
    }

    /// Retirement cleanup awaits storage too: a primary that changes
    /// for an accepted entry during that await still flips its verdict
    /// to `false` and retires its anchor, instead of the batch
    /// returning `true` for an epoch that already moved.
    #[tokio::test]
    async fn bootstrap_identities_batch_rechecks_epoch_after_retirement_cleanup() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedColdRead::new(0));
        let epoch = cache.identity_continuity.primary_snapshot();
        let writes: Vec<BootstrapIdentityWrite> = (0..2)
            .map(|index| BootstrapIdentityWrite {
                address: ProtocolAddress::new(&format!("100000000000{index:03}@lid"), 0.into()),
                alias: None,
                key: IdentityKeyBytes::from_bytes([index as u8 + 1; 32]),
                epoch,
            })
            .collect();
        let second = writes[1].address.clone();
        backend.pause_identity_write.store(true, Ordering::Relaxed);
        backend.pause_identity_delete.store(true, Ordering::Relaxed);
        let batch = tokio::spawn({
            let (cache, backend) = (cache.clone(), backend.clone());
            async move {
                cache
                    .persist_bootstrap_identities_batch(&writes, &*backend, &|| true)
                    .await
            }
        });
        // The first entry rotates while its chunk is in storage, so the
        // verdict pass retires it and parks in the cleanup delete.
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while backend.pending_identity.lock().unwrap().is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        drop(
            cache
                .identity_continuity
                .changing_primary(["100000000000000"]),
        );
        backend.pause_identity_write.store(false, Ordering::Relaxed);
        backend.identity_write_release.wait().await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !backend.identity_delete_started.load(Ordering::Relaxed) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        // The accepted entry rotates during the cleanup await.
        drop(
            cache
                .identity_continuity
                .changing_primary(["100000000000001"]),
        );
        backend
            .pause_identity_delete
            .store(false, Ordering::Relaxed);
        backend.identity_delete_release.wait().await;
        assert_eq!(batch.await.unwrap().unwrap(), vec![false, false]);
        assert_eq!(
            *backend.identity.lock().unwrap(),
            None,
            "the late-rotated anchor is retired, not left stored"
        );
        assert_eq!(cache.try_get_identity(&second), Some(None));
    }

    /// Write a record, make it durable, and let it leave the cache as a clean
    /// entry. Both the starting point of a cold read and, run again while one
    /// is in flight, the race it has to survive: the bytes it holds are now a
    /// version behind, and the slot it left is empty either way.
    async fn commit_and_drop_session(
        cache: &SignalStoreCache,
        backend: &GatedColdRead,
        address: &ProtocolAddress,
        index: u32,
    ) {
        cache.put_session(address, session_at_index(index)).await;
        cache.flush(backend).await.expect("flush");
        cache.drop_clean_session_for_test(address.as_str()).await;
    }

    async fn commit_and_drop_identity(
        cache: &SignalStoreCache,
        backend: &GatedColdRead,
        address: &ProtocolAddress,
        key: [u8; 32],
    ) {
        cache.put_identity(address, &key).await;
        cache.flush(backend).await.expect("flush");
        cache.drop_clean_identity_for_test(address.as_str()).await;
    }

    #[tokio::test]
    async fn a_cold_checkout_does_not_install_a_record_that_predates_a_flush() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedColdRead::new(1));
        let address = Arc::new(signal_address("19995553001"));
        commit_and_drop_session(&cache, &backend, &address, 5).await;

        let reader = tokio::spawn({
            let (cache, backend, address) = (cache.clone(), backend.clone(), address.clone());
            async move { cache.checkout_session(&address, &*backend).await }
        });

        backend.arrived.wait().await;
        commit_and_drop_session(&cache, &backend, &address, 40).await;
        backend.release.wait().await;

        let (record, _checkout) = reader.await.expect("reader task").expect("cold checkout");
        let record = record.expect("record present");
        assert_eq!(
            chain_index_of(&record),
            40,
            "a checkout handed the cipher a record from before the flush"
        );
    }

    /// The property the guard exists for, stated where it bites: the record a
    /// checkout hands back drives the ratchet, so an index below what has
    /// already been published is a repeated message key and IV.
    #[tokio::test]
    async fn a_checkout_after_the_race_never_rewinds_the_chain() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedColdRead::new(1));
        let address = Arc::new(signal_address("19995553002"));
        commit_and_drop_session(&cache, &backend, &address, 5).await;

        let reader = tokio::spawn({
            let (cache, backend, address) = (cache.clone(), backend.clone(), address.clone());
            async move { cache.get_session(&address, &*backend).await }
        });

        backend.arrived.wait().await;
        // Chain index 41 means every index below it has been on the wire.
        let published_through = 40;
        commit_and_drop_session(&cache, &backend, &address, published_through + 1).await;
        backend.release.wait().await;

        let record = reader
            .await
            .expect("reader task")
            .expect("cold load")
            .expect("record present");
        let index = chain_index_of(&record);
        assert!(
            index > published_through,
            "the cipher would resume at index {index}, republishing keys through {published_through}"
        );
    }

    #[tokio::test]
    async fn a_cold_peek_does_not_install_a_record_that_predates_a_flush() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedColdRead::new(1));
        let address = Arc::new(signal_address("19995553003"));
        commit_and_drop_session(&cache, &backend, &address, 5).await;

        let reader = tokio::spawn({
            let (cache, backend, address) = (cache.clone(), backend.clone(), address.clone());
            async move { cache.peek_session(&address, &*backend).await }
        });

        backend.arrived.wait().await;
        commit_and_drop_session(&cache, &backend, &address, 40).await;
        backend.release.wait().await;

        let observed = reader
            .await
            .expect("reader task")
            .expect("cold peek")
            .expect("record present");
        assert_eq!(
            chain_index_of(&observed),
            40,
            "the peek returned stale bytes"
        );

        let reads = backend.reads();
        let cached = cache
            .peek_session(&address, &*backend)
            .await
            .expect("warm peek")
            .expect("record present");
        assert_eq!(chain_index_of(&cached), 40, "stale bytes reached the cache");
        assert_eq!(backend.reads(), reads, "the install must serve later reads");
    }

    /// `has_session` answers `true` either way here, so the damage is what it
    /// leaves behind: the record it decodes is cached for the checkout that
    /// follows, which is the same key-reuse path by one more step.
    #[tokio::test]
    async fn a_cold_probe_does_not_cache_a_record_that_predates_a_flush() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedColdRead::new(1));
        let address = Arc::new(signal_address("19995553004"));
        commit_and_drop_session(&cache, &backend, &address, 5).await;

        let reader = tokio::spawn({
            let (cache, backend, address) = (cache.clone(), backend.clone(), address.clone());
            async move { cache.has_session(&address, &*backend).await }
        });

        backend.arrived.wait().await;
        commit_and_drop_session(&cache, &backend, &address, 40).await;
        backend.release.wait().await;

        assert!(reader.await.expect("reader task").expect("cold probe"));
        let reads = backend.reads();
        let cached = cache
            .peek_session(&address, &*backend)
            .await
            .expect("warm peek")
            .expect("record present");
        assert_eq!(
            chain_index_of(&cached),
            40,
            "the probe cached a record from before the flush"
        );
        assert_eq!(
            backend.reads(),
            reads,
            "the probe must have cached a record"
        );
    }

    /// The other direction of the same race: the read found no row, and a
    /// session was written and made durable behind it. Negative-caching that
    /// answer sends the next send to fetch a pre-key bundle and replace a live
    /// session, throwing away the peer's chain.
    #[tokio::test]
    async fn a_cold_probe_does_not_negative_cache_over_a_new_session() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedColdRead::new(1));
        let address = Arc::new(signal_address("19995553005"));

        let reader = tokio::spawn({
            let (cache, backend, address) = (cache.clone(), backend.clone(), address.clone());
            async move { cache.has_session(&address, &*backend).await }
        });

        backend.arrived.wait().await;
        commit_and_drop_session(&cache, &backend, &address, 7).await;
        backend.release.wait().await;

        assert!(
            reader.await.expect("reader task").expect("cold probe"),
            "a session written behind the probe was reported absent"
        );
    }

    #[tokio::test]
    async fn a_cold_identity_read_does_not_install_bytes_that_predate_a_flush() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedColdRead::new(1));
        let address = Arc::new(signal_address("19995553006"));
        commit_and_drop_identity(&cache, &backend, &address, [1u8; 32]).await;

        let reader = tokio::spawn({
            let (cache, backend, address) = (cache.clone(), backend.clone(), address.clone());
            async move { cache.get_identity(&address, &*backend).await }
        });

        backend.arrived.wait().await;
        commit_and_drop_identity(&cache, &backend, &address, [2u8; 32]).await;
        backend.release.wait().await;

        let observed = reader
            .await
            .expect("reader task")
            .expect("cold load")
            .expect("identity present");
        assert_eq!(
            observed.as_ref(),
            &[2u8; 32],
            "a superseded identity key would hide the peer's change"
        );
        let reads = backend.reads();
        let cached = cache
            .get_identity(&address, &*backend)
            .await
            .expect("warm load")
            .expect("identity present");
        assert_eq!(cached.as_ref(), &[2u8; 32], "stale bytes reached the cache");
        assert_eq!(backend.reads(), reads, "the install must serve later reads");
    }

    #[tokio::test]
    async fn a_cold_identity_save_does_not_block_another_identity() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedColdRead::new(1));
        let address = Arc::new(signal_address("19995553021"));
        let other = signal_address("19995553022");
        commit_and_drop_identity(&cache, &backend, &address, [1; 32]).await;
        cache.put_identity(&other, &[8; 32]).await;
        let key =
            |value| IdentityKey::new(PublicKey::from_djb_public_key_bytes(&[value; 32]).unwrap());
        let saver = tokio::spawn({
            let (cache, backend, address) = (cache.clone(), backend.clone(), address.clone());
            async move { cache.save_identity(&address, &key(2), &*backend).await }
        });

        backend.arrived.wait().await;
        assert_eq!(
            cache
                .try_save_identity(&other, &key(9))
                .unwrap()
                .unwrap()
                .keys(),
            Some((key(8), key(9))),
            "a parked cold save must not block a different identity"
        );
        let read = cache.get_identity(&other, &*backend);
        futures::pin_mut!(read);
        assert!(
            matches!(futures::poll!(&mut read), std::task::Poll::Ready(Ok(Some(bytes))) if bytes.as_ref() == [9; 32])
        );
        backend.release.wait().await;
        assert_eq!(saver.await.unwrap().unwrap().keys(), Some((key(1), key(2))));
    }

    #[tokio::test]
    async fn a_cold_identity_save_reloads_after_a_flush_and_eviction() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedColdRead::new(1));
        let address = Arc::new(signal_address("19995553023"));
        commit_and_drop_identity(&cache, &backend, &address, [1; 32]).await;
        let key =
            |value| IdentityKey::new(PublicKey::from_djb_public_key_bytes(&[value; 32]).unwrap());
        let saver = tokio::spawn({
            let (cache, backend, address) = (cache.clone(), backend.clone(), address.clone());
            async move { cache.save_identity(&address, &key(3), &*backend).await }
        });

        backend.arrived.wait().await;
        assert!(
            cache.try_put_identity(&address, &[2; 32]),
            "a parked cold save must release the cache lock"
        );
        cache.flush(&*backend).await.expect("flush newer identity");
        cache.drop_clean_identity_for_test(address.as_str()).await;
        backend.release.wait().await;
        assert_eq!(saver.await.unwrap().unwrap().keys(), Some((key(2), key(3))));
        assert_eq!(
            backend.reads(),
            2,
            "the superseded cold read must be retried"
        );
        assert_eq!(
            cache.try_get_identity(&address).unwrap().unwrap().as_ref(),
            [3; 32].as_slice()
        );
        cache
            .flush(&*backend)
            .await
            .expect("flush retried identity");
        cache.drop_clean_identity_for_test(address.as_str()).await;
        assert_eq!(
            cache
                .get_identity(&address, &*backend)
                .await
                .expect("cold reload")
                .expect("identity present")
                .as_ref(),
            [3; 32].as_slice(),
            "the retried replacement must reload from the backend"
        );
        assert_eq!(backend.reads(), 3, "the final read must miss the cache");
    }

    /// `clear_after_flush` cannot name the keys it drops, so it takes the
    /// opaque branch. Driven through the real teardown sequence rather than a
    /// synthetic removal.
    #[tokio::test]
    async fn a_write_dropped_by_clear_after_flush_does_not_lose_to_a_cold_reader() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedColdRead::new(1));
        let address = Arc::new(signal_address("19995553007"));
        commit_and_drop_session(&cache, &backend, &address, 5).await;

        let reader = tokio::spawn({
            let (cache, backend, address) = (cache.clone(), backend.clone(), address.clone());
            async move { cache.peek_session(&address, &*backend).await }
        });

        backend.arrived.wait().await;
        cache.put_session(&address, session_at_index(40)).await;
        cache.flush(&*backend).await.expect("flush");
        cache.clear_after_flush().await;
        backend.release.wait().await;

        let observed = reader
            .await
            .expect("reader task")
            .expect("cold peek")
            .expect("record present");
        assert_eq!(
            chain_index_of(&observed),
            40,
            "an unnamed removal must still reject bytes that predate the write"
        );
    }

    #[test]
    fn an_opaque_removal_restarts_the_window_for_later_readers() {
        let mut cache = UserIndexedCache::new();
        let old = Arc::<str>::from("19995553008.0");
        let other = Arc::<str>::from("19995553009.0");
        cache.insert(Arc::clone(&old), ());
        let before = cache.removal_seq();
        cache.remove(&old);
        assert_eq!(Arc::strong_count(&old), 1);
        cache.insert(Arc::clone(&other), ());
        cache.clear();
        let after_clear = cache.removal_seq();
        cache.insert(Arc::clone(&other), ());
        cache.remove(&other);
        assert!(cache.removed_since(&old, before));
        assert!(!cache.removed_since(&old, after_clear));
        assert!(cache.removed_since(&other, after_clear));
        assert!(!cache.removed_since(&other, cache.removal_seq()));
    }

    /// A reader older than the retained window gets "removed" without its key
    /// being in it. Here the removal that matters has already aged out, so only
    /// the window-overflow branch can reject these bytes.
    #[tokio::test]
    async fn a_reader_older_than_the_removal_window_rereads() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedColdRead::new(1));
        let address = Arc::new(signal_address("19995553008"));
        commit_and_drop_session(&cache, &backend, &address, 5).await;

        let reader = tokio::spawn({
            let (cache, backend, address) = (cache.clone(), backend.clone(), address.clone());
            async move { cache.peek_session(&address, &*backend).await }
        });

        backend.arrived.wait().await;
        commit_and_drop_session(&cache, &backend, &address, 40).await;
        // Push this key's own removal out of the window, so the reader can only
        // be saved by being older than the window itself.
        for i in 0..RECENT_REMOVALS {
            let other = signal_address(&format!("199955540{i:02}"));
            cache.put_session(&other, session_at_index(1)).await;
            cache.drop_clean_session_for_test(other.as_str()).await;
        }
        backend.release.wait().await;

        let observed = reader
            .await
            .expect("reader task")
            .expect("cold peek")
            .expect("record present");
        assert_eq!(
            chain_index_of(&observed),
            40,
            "a reader past the window must re-read rather than install"
        );
    }

    /// Losing every unlocked attempt drops through to the read taken under the
    /// lock. That path installs without a stamp precisely because nothing can
    /// intervene, so it needs its own coverage.
    #[tokio::test]
    async fn a_checkout_that_loses_every_race_falls_back_to_the_locked_path() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedColdRead::new(UNLOCKED_COLD_READ_ATTEMPTS));
        let address = Arc::new(signal_address("19995553009"));
        commit_and_drop_session(&cache, &backend, &address, 5).await;

        let reader = tokio::spawn({
            let (cache, backend, address) = (cache.clone(), backend.clone(), address.clone());
            async move { cache.checkout_session(&address, &*backend).await }
        });

        // Exactly the gated rounds: invalidate every unlocked attempt, then
        // leave the locked fallback to read ungated as a real backend would.
        let latest = 39 + UNLOCKED_COLD_READ_ATTEMPTS as u32;
        for index in 40..=latest {
            backend.arrived.wait().await;
            commit_and_drop_session(&cache, &backend, &address, index).await;
            backend.release.wait().await;
        }

        let (record, _checkout) = reader.await.expect("reader task").expect("cold checkout");
        assert_eq!(
            chain_index_of(&record.expect("record present")),
            latest,
            "the locked fallback must return the current record"
        );
        assert!(
            backend.reads() > UNLOCKED_COLD_READ_ATTEMPTS,
            "the locked fallback must have read the backend itself"
        );
    }

    #[tokio::test]
    async fn an_unraced_cold_read_installs_and_serves_later_reads() {
        let cache = SignalStoreCache::new();
        let backend = GatedColdRead::new(0);
        let address = signal_address("19995553010");
        commit_and_drop_session(&cache, &backend, &address, 5).await;
        commit_and_drop_identity(&cache, &backend, &address, [3u8; 32]).await;

        let reads = backend.reads();
        for _ in 0..2 {
            let record = cache
                .peek_session(&address, &backend)
                .await
                .expect("peek")
                .expect("record present");
            assert_eq!(chain_index_of(&record), 5);
            let identity = cache
                .get_identity(&address, &backend)
                .await
                .expect("identity")
                .expect("identity present");
            assert_eq!(identity.as_ref(), &[3u8; 32]);
        }
        assert_eq!(
            backend.reads() - reads,
            2,
            "an unraced cold read installs once and the warm hits stay in memory"
        );
    }

    /// A racer that lands a value while a cold read is out owns the slot: the
    /// read must yield to it rather than overwrite it with what it fetched.
    #[tokio::test]
    async fn a_racer_that_wins_keeps_its_value() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedColdRead::new(1));
        let address = Arc::new(signal_address("19995553011"));
        commit_and_drop_session(&cache, &backend, &address, 5).await;

        let reader = tokio::spawn({
            let (cache, backend, address) = (cache.clone(), backend.clone(), address.clone());
            async move { cache.peek_session(&address, &*backend).await }
        });

        backend.arrived.wait().await;
        // Written but not flushed and not dropped: the slot is occupied at the
        // re-check, which is the branch that answers from the racer's value.
        cache.put_session(&address, session_at_index(40)).await;
        backend.release.wait().await;

        let observed = reader
            .await
            .expect("reader task")
            .expect("cold peek")
            .expect("record present");
        assert_eq!(chain_index_of(&observed), 40, "the reader must yield");
        let cached = cache
            .peek_session(&address, &*backend)
            .await
            .expect("warm peek")
            .expect("record present");
        assert_eq!(
            chain_index_of(&cached),
            40,
            "the racer's value must survive"
        );
    }

    #[tokio::test]
    async fn an_identity_racer_that_wins_keeps_its_value() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(GatedColdRead::new(1));
        let address = Arc::new(signal_address("19995553012"));
        commit_and_drop_identity(&cache, &backend, &address, [1u8; 32]).await;

        let reader = tokio::spawn({
            let (cache, backend, address) = (cache.clone(), backend.clone(), address.clone());
            async move { cache.get_identity(&address, &*backend).await }
        });

        backend.arrived.wait().await;
        cache.put_identity(&address, &[2u8; 32]).await;
        backend.release.wait().await;

        let observed = reader
            .await
            .expect("reader task")
            .expect("cold load")
            .expect("identity present");
        assert_eq!(observed.as_ref(), &[2u8; 32], "the reader must yield");
    }
}

#[cfg(test)]
mod flush_contention_reproduction_tests {
    use super::*;
    use crate::libsignal::protocol::{
        ChainKey, IdentityKey, KeyPair, ProtocolAddress, RootKey, SessionRecord, SessionState,
    };
    use crate::store::in_memory::InMemoryBackend;
    #[cfg(test)]
    use crate::store::traits::PreKeyUploadState;
    use crate::store::traits::SignalStore;
    use crate::types::byte_roles::IdentityKeyBytes;
    use std::future::poll_fn;
    use std::pin::pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::Poll;

    fn session_at_index(index: u32) -> SessionRecord {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let local = IdentityKey::new(KeyPair::generate(&mut rng).public_key);
        let remote = IdentityKey::new(KeyPair::generate(&mut rng).public_key);
        let base_key = KeyPair::generate(&mut rng).public_key;
        let mut state = SessionState::new(3, &local, &remote, &RootKey::new([4u8; 32]), &base_key);
        state.set_sender_chain(
            &KeyPair::generate(&mut rng),
            &ChainKey::new([7u8; 32], index),
        );
        SessionRecord::new(state)
    }

    fn chain_index_of(record: &SessionRecord) -> u32 {
        record
            .session_state()
            .expect("session state")
            .get_sender_chain_key()
            .expect("sender chain")
            .index()
    }

    fn signal_address(user: &str) -> ProtocolAddress {
        ProtocolAddress::new(&format!("{user}@s.whatsapp.net"), 0.into())
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum FlushTarget {
        Sessions,
        SessionReads,
        Identities,
        SenderKeys,
        SessionDeletes,
        SenderKeyDeletes,
        Prekeys,
    }

    struct ContentionGatedBackend {
        inner: InMemoryBackend,
        gating_enabled: AtomicBool,
        target: FlushTarget,
        entered_tx: async_channel::Sender<()>,
        release_rx: async_channel::Receiver<()>,
    }

    impl ContentionGatedBackend {
        fn new(
            entered_tx: async_channel::Sender<()>,
            release_rx: async_channel::Receiver<()>,
        ) -> Self {
            Self {
                inner: InMemoryBackend::new(),
                gating_enabled: AtomicBool::new(false),
                target: FlushTarget::Sessions,
                entered_tx,
                release_rx,
            }
        }

        fn enable_gating(&self) {
            self.gating_enabled.store(true, Ordering::Release);
        }

        async fn gate(&self, target: FlushTarget) {
            if self.gating_enabled.load(Ordering::Acquire) && self.target == target {
                self.entered_tx.send(()).await.unwrap();
                self.release_rx.recv().await.unwrap();
            }
        }
    }

    #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl SignalStore for ContentionGatedBackend {
        async fn put_sessions_batch(
            &self,
            sessions: &[(Arc<str>, bytes::Bytes)],
        ) -> crate::store::error::Result<()> {
            self.gate(FlushTarget::Sessions).await;
            self.inner.put_sessions_batch(sessions).await
        }

        async fn put_sessions_and_retire_kyber_prekeys(
            &self,
            sessions: &[(Arc<str>, bytes::Bytes)],
            consumed: &[u32],
        ) -> crate::store::error::Result<()> {
            self.gate(FlushTarget::Sessions).await;
            self.inner
                .put_sessions_and_retire_kyber_prekeys(sessions, consumed)
                .await
        }

        async fn put_identities_batch(
            &self,
            rows: &[(Arc<str>, IdentityKeyBytes)],
        ) -> crate::store::error::Result<()> {
            self.gate(FlushTarget::Identities).await;
            self.inner.put_identities_batch(rows).await
        }

        async fn put_sender_keys_batch(
            &self,
            rows: &[(Arc<str>, bytes::Bytes)],
        ) -> crate::store::error::Result<()> {
            self.gate(FlushTarget::SenderKeys).await;
            self.inner.put_sender_keys_batch(rows).await
        }

        async fn delete_sender_keys_batch(
            &self,
            rows: &[Arc<str>],
        ) -> crate::store::error::Result<()> {
            self.gate(FlushTarget::SenderKeyDeletes).await;
            self.inner.delete_sender_keys_batch(rows).await
        }

        async fn get_session(
            &self,
            address: &str,
        ) -> crate::store::error::Result<Option<bytes::Bytes>> {
            self.gate(FlushTarget::SessionReads).await;
            self.inner.get_session(address).await
        }

        async fn put_session(
            &self,
            address: &str,
            session: &[u8],
        ) -> crate::store::error::Result<()> {
            self.inner.put_session(address, session).await
        }

        async fn delete_session(&self, address: &str) -> crate::store::error::Result<()> {
            self.inner.delete_session(address).await
        }

        async fn delete_sessions_batch(
            &self,
            addresses: &[Arc<str>],
        ) -> crate::store::error::Result<()> {
            self.gate(FlushTarget::SessionDeletes).await;
            self.inner.delete_sessions_batch(addresses).await
        }

        async fn get_sessions_batch(
            &self,
            addresses: &[Arc<str>],
        ) -> crate::store::error::Result<Vec<(Arc<str>, bytes::Bytes)>> {
            self.inner.get_sessions_batch(addresses).await
        }

        async fn load_identity(
            &self,
            address: &str,
        ) -> crate::store::error::Result<Option<IdentityKeyBytes>> {
            self.inner.load_identity(address).await
        }

        async fn put_identity(
            &self,
            address: &str,
            key: IdentityKeyBytes,
        ) -> crate::store::error::Result<()> {
            self.inner.put_identity(address, key).await
        }

        async fn delete_identity(&self, address: &str) -> crate::store::error::Result<()> {
            self.inner.delete_identity(address).await
        }

        async fn store_prekey(
            &self,
            id: u32,
            record: &[u8],
            uploaded: PreKeyUploadState,
        ) -> crate::store::error::Result<()> {
            self.inner.store_prekey(id, record, uploaded).await
        }

        async fn load_prekey(&self, id: u32) -> crate::store::error::Result<Option<bytes::Bytes>> {
            self.inner.load_prekey(id).await
        }

        async fn mark_prekeys_uploaded(&self, ids: &[u32]) -> crate::store::error::Result<()> {
            self.inner.mark_prekeys_uploaded(ids).await
        }

        async fn remove_prekey(&self, id: u32) -> crate::store::error::Result<()> {
            self.inner.remove_prekey(id).await
        }

        async fn remove_prekeys_batch(&self, ids: &[u32]) -> crate::store::error::Result<()> {
            self.gate(FlushTarget::Prekeys).await;
            self.inner.remove_prekeys_batch(ids).await
        }

        async fn get_max_prekey_id(&self) -> crate::store::error::Result<u32> {
            self.inner.get_max_prekey_id().await
        }

        async fn store_signed_prekey(
            &self,
            id: u32,
            record: &[u8],
        ) -> crate::store::error::Result<()> {
            self.inner.store_signed_prekey(id, record).await
        }

        async fn load_signed_prekey(
            &self,
            id: u32,
        ) -> crate::store::error::Result<Option<Vec<u8>>> {
            self.inner.load_signed_prekey(id).await
        }

        async fn load_all_signed_prekeys(
            &self,
        ) -> crate::store::error::Result<Vec<(u32, Vec<u8>)>> {
            self.inner.load_all_signed_prekeys().await
        }

        async fn remove_signed_prekey(&self, id: u32) -> crate::store::error::Result<()> {
            self.inner.remove_signed_prekey(id).await
        }

        async fn put_sender_key(
            &self,
            address: &str,
            record: &[u8],
        ) -> crate::store::error::Result<()> {
            self.inner.put_sender_key(address, record).await
        }

        async fn get_sender_key(
            &self,
            address: &str,
        ) -> crate::store::error::Result<Option<Vec<u8>>> {
            self.inner.get_sender_key(address).await
        }

        async fn delete_sender_key(&self, address: &str) -> crate::store::error::Result<()> {
            self.inner.delete_sender_key(address).await
        }
    }

    #[tokio::test]
    async fn kyber_transaction_does_not_block_an_unrelated_session_checkout() {
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let backend = ContentionGatedBackend::new(entered_tx, release_rx);
        let cache = SignalStoreCache::new();
        let peer = ProtocolAddress::new("100000000000007@lid_pq", 1.into());
        let unrelated = signal_address("100000000000008");
        cache.put_session(&unrelated, session_at_index(1)).await;

        let (_, token) = cache.checkout_session(&peer, &backend).await.unwrap();
        assert!(matches!(
            cache.restore_session_with_consumed_prekeys(
                &peer,
                session_at_index(2),
                token,
                false,
                None,
                Some(7)
            ),
            SessionCheckoutStoreResult::Stored
        ));
        backend.enable_gating();

        let (result, during_io) = tokio::join!(cache.flush(&backend), async {
            entered_rx.recv().await.unwrap();
            let mut checkout = pin!(cache.checkout_session(&unrelated, &backend));
            let progress = match futures::poll!(checkout.as_mut()) {
                Poll::Ready(Ok((Some(record), token))) => {
                    cache.restore_session_from_checkout(&unrelated, record, token, true);
                    true
                }
                Poll::Ready(Ok(_)) | Poll::Ready(Err(_)) | Poll::Pending => false,
            };
            release_tx.send(()).await.unwrap();
            progress
        });
        result.unwrap();
        assert!(
            during_io,
            "unrelated checkouts must not wait for the Kyber transaction"
        );
    }

    #[tokio::test]
    async fn cold_prekey_probes_allow_progress_and_revalidate_before_deletion() {
        #[derive(Clone, Copy, Debug)]
        enum Race {
            None,
            Checkout,
            Write,
            Delete,
            Reconsume,
        }

        for race in [
            Race::None,
            Race::Checkout,
            Race::Write,
            Race::Delete,
            Race::Reconsume,
        ] {
            let (entered_tx, entered_rx) = async_channel::bounded(1);
            let (release_tx, release_rx) = async_channel::bounded(1);
            let mut backend = ContentionGatedBackend::new(entered_tx, release_rx);
            backend.target = FlushTarget::SessionReads;
            let cache = SignalStoreCache::new();
            let address = signal_address("cold-probe-owner");
            let incarnation = cache.lock_sessions().await.incarnation;
            let mut raw = Vec::new();
            session_at_index(20).serialize_into_for_store(&mut raw, &incarnation);
            backend
                .inner
                .put_session(address.as_str(), &raw)
                .await
                .unwrap();
            backend
                .inner
                .store_prekey(9301, b"key", PreKeyUploadState::Pending)
                .await
                .unwrap();
            cache.remove_prekey(9301, address.as_str()).await;
            backend.enable_gating();
            let mut flush = Box::pin(cache.flush(&backend));
            assert!(futures::poll!(flush.as_mut()).is_pending());
            entered_rx.try_recv().unwrap();
            backend.gating_enabled.store(false, Ordering::Release);
            let mut owner = None;
            match race {
                Race::None => {}
                Race::Checkout => {
                    let mut checkout = std::pin::pin!(cache.checkout_session(&address, &backend));
                    let Poll::Ready(Ok((record, token))) = futures::poll!(checkout.as_mut()) else {
                        panic!("readonly durability probe blocked session checkout");
                    };
                    owner = Some((record.unwrap(), token));
                }
                Race::Write => assert!(
                    cache
                        .try_put_session(&address, session_at_index(21))
                        .is_ok()
                ),
                Race::Delete => {
                    let mut delete = std::pin::pin!(cache.delete_session(&address));
                    assert!(futures::poll!(delete.as_mut()).is_ready());
                }
                Race::Reconsume => {
                    let mut reconsume = std::pin::pin!(cache.remove_prekey(9301, address.as_str()));
                    assert!(futures::poll!(reconsume.as_mut()).is_ready());
                }
            }
            release_tx.try_send(()).unwrap();
            flush.await.unwrap();
            assert_eq!(
                backend.inner.load_prekey(9301).await.unwrap().is_none(),
                matches!(race, Race::None),
                "{race:?}"
            );
            if let Some((record, token)) = owner {
                cache.restore_session_from_checkout(&address, record, token, true);
            }
            cache.flush(&backend).await.unwrap();
            // The second flush lands every race's session state (the
            // deletion included), so the consumed key retires in all of
            // them instead of stranding behind the deleted session.
            assert!(
                backend.inner.load_prekey(9301).await.unwrap().is_none(),
                "{race:?}"
            );
        }
    }

    #[tokio::test]
    async fn identity_and_sender_key_mutations_survive_an_older_flush() {
        for target in [FlushTarget::Identities, FlushTarget::SenderKeys] {
            let (entered_tx, entered_rx) = async_channel::bounded(1);
            let (release_tx, release_rx) = async_channel::bounded(1);
            let mut backend = ContentionGatedBackend::new(entered_tx, release_rx);
            backend.target = target;
            let cache = SignalStoreCache::new();
            let address = signal_address("19995551025");
            let name = SenderKeyName::from_parts("120363000000000025@g.us", address.as_str());
            if target == FlushTarget::Identities {
                cache.put_identity(&address, &[1; 32]).await;
            } else {
                let mut record = SenderKeyRecord::new_empty();
                record.mark_wire_gated();
                cache.put_sender_key(&name, record).await;
            }
            backend.enable_gating();
            let mut flush = Box::pin(cache.flush(&backend));
            assert!(futures::poll!(flush.as_mut()).is_pending());
            entered_rx.try_recv().unwrap();
            if target == FlushTarget::Identities {
                assert!(cache.try_put_identity(&address, &[2; 32]));
            } else {
                let mut record = SenderKeyRecord::new_empty();
                record.mark_wire_gated();
                let mut put = std::pin::pin!(cache.put_sender_key(&name, record));
                assert!(futures::poll!(put.as_mut()).is_ready());
            }
            release_tx.try_send(()).unwrap();
            flush.await.unwrap();
            if target == FlushTarget::Identities {
                assert!(
                    cache
                        .identities
                        .lock()
                        .await
                        .dirty
                        .contains(address.as_str())
                );
                assert_eq!(
                    backend.inner.load_identity(address.as_str()).await.unwrap(),
                    Some(IdentityKeyBytes::from_bytes([1; 32]))
                );
            } else {
                assert!(
                    cache
                        .sender_keys
                        .lock()
                        .await
                        .dirty
                        .contains(name.cache_key())
                );
                assert!(cache.needs_pre_wire_flush().await);
            }
            backend.gating_enabled.store(false, Ordering::Release);
            cache.flush(&backend).await.unwrap();
            assert!(!cache.needs_pre_wire_flush().await);
            if target == FlushTarget::Identities {
                assert_eq!(
                    backend.inner.load_identity(address.as_str()).await.unwrap(),
                    Some(IdentityKeyBytes::from_bytes([2; 32]))
                );
            }
        }
    }

    #[tokio::test]
    async fn replacements_during_tombstone_io_remain_dirty_and_gated() {
        for target in [FlushTarget::SessionDeletes, FlushTarget::SenderKeyDeletes] {
            let (entered_tx, entered_rx) = async_channel::bounded(1);
            let (release_tx, release_rx) = async_channel::bounded(1);
            let mut backend = ContentionGatedBackend::new(entered_tx, release_rx);
            backend.target = target;
            let cache = SignalStoreCache::new();
            let address = signal_address("19995551026");
            let name = SenderKeyName::from_parts("120363000000000026@g.us", address.as_str());
            if target == FlushTarget::SessionDeletes {
                cache.delete_session(&address).await;
            } else {
                cache.delete_sender_key(name.cache_key()).await;
            }
            backend.enable_gating();
            let mut flush = Box::pin(cache.flush(&backend));
            assert!(futures::poll!(flush.as_mut()).is_pending());
            entered_rx.try_recv().unwrap();
            if target == FlushTarget::SessionDeletes {
                let mut record = session_at_index(64);
                record.reserve_sender_chain_counters(64);
                assert!(cache.try_put_session(&address, record).is_ok());
            } else {
                let mut record = SenderKeyRecord::new_empty();
                record.mark_wire_gated();
                let mut put = std::pin::pin!(cache.put_sender_key(&name, record));
                assert!(futures::poll!(put.as_mut()).is_ready());
            }
            release_tx.try_send(()).unwrap();
            flush.await.unwrap();
            assert!(cache.needs_pre_wire_flush().await);
            backend.gating_enabled.store(false, Ordering::Release);
            cache.flush(&backend).await.unwrap();
            assert!(!cache.needs_pre_wire_flush().await);
            if target == FlushTarget::SessionDeletes {
                assert!(
                    backend
                        .inner
                        .get_session(address.as_str())
                        .await
                        .unwrap()
                        .is_some()
                );
            } else {
                assert!(
                    backend
                        .inner
                        .get_sender_key(name.cache_key())
                        .await
                        .unwrap()
                        .is_some()
                );
            }
        }
    }

    #[tokio::test]
    async fn a_session_tombstone_created_during_put_io_is_not_lost() {
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let backend = ContentionGatedBackend::new(entered_tx, release_rx);
        let cache = SignalStoreCache::new();
        let address = signal_address("19995551027");
        let mut record = session_at_index(20);
        record.reserve_sender_chain_counters(20);
        cache.put_session(&address, record).await;
        backend.enable_gating();
        let mut flush = Box::pin(cache.flush(&backend));
        assert!(futures::poll!(flush.as_mut()).is_pending());
        entered_rx.try_recv().unwrap();
        let mut delete = std::pin::pin!(cache.delete_session(&address));
        assert!(futures::poll!(delete.as_mut()).is_ready());
        release_tx.try_send(()).unwrap();
        flush.await.unwrap();
        assert!(
            cache
                .lock_sessions()
                .await
                .deleted
                .contains(address.as_str())
        );
        assert!(cache.needs_pre_wire_flush().await);
        backend.gating_enabled.store(false, Ordering::Release);
        cache.flush(&backend).await.unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
        assert!(
            backend
                .inner
                .get_session(address.as_str())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_later_prekey_on_the_same_address_waits_for_its_own_snapshot() {
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let backend = ContentionGatedBackend::new(entered_tx, release_rx);
        let cache = SignalStoreCache::new();
        let address = signal_address("19995551028");
        backend
            .inner
            .store_prekey(9101, b"first", PreKeyUploadState::Pending)
            .await
            .unwrap();
        backend
            .inner
            .store_prekey(9102, b"second", PreKeyUploadState::Pending)
            .await
            .unwrap();
        cache.put_session(&address, session_at_index(20)).await;
        cache.remove_prekey(9101, address.as_str()).await;
        backend.enable_gating();
        let mut flush = Box::pin(cache.flush(&backend));
        assert!(futures::poll!(flush.as_mut()).is_pending());
        entered_rx.try_recv().unwrap();
        assert!(
            cache
                .try_put_session(&address, session_at_index(21))
                .is_ok()
        );
        cache.remove_prekey(9102, address.as_str()).await;
        release_tx.try_send(()).unwrap();
        flush.await.unwrap();
        assert!(backend.inner.load_prekey(9101).await.unwrap().is_some());
        assert!(backend.inner.load_prekey(9102).await.unwrap().is_some());
        backend.gating_enabled.store(false, Ordering::Release);
        cache.flush(&backend).await.unwrap();
        assert!(backend.inner.load_prekey(9101).await.unwrap().is_none());
        assert!(backend.inner.load_prekey(9102).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_reconsumed_prekey_survives_until_the_new_session_is_durable() {
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let backend = ContentionGatedBackend::new(entered_tx, release_rx);
        let cache = SignalStoreCache::new();
        let address = signal_address("19995551033");
        backend
            .inner
            .store_prekey(9201, b"key", PreKeyUploadState::Pending)
            .await
            .unwrap();
        cache.put_session(&address, session_at_index(20)).await;
        cache.remove_prekey(9201, address.as_str()).await;
        backend.enable_gating();
        let mut flush = Box::pin(cache.flush(&backend));
        assert!(futures::poll!(flush.as_mut()).is_pending());
        entered_rx.try_recv().unwrap();
        assert!(
            cache
                .try_put_session(&address, session_at_index(21))
                .is_ok()
        );
        cache.remove_prekey(9201, address.as_str()).await;
        release_tx.try_send(()).unwrap();
        flush.await.unwrap();
        assert!(
            backend.inner.load_prekey(9201).await.unwrap().is_some(),
            "old flush destroyed a reconsumed private key"
        );
        backend.gating_enabled.store(false, Ordering::Release);
        cache.flush(&backend).await.unwrap();
        assert!(backend.inner.load_prekey(9201).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn private_prekey_deletion_excludes_new_session_checkouts() {
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let mut backend = ContentionGatedBackend::new(entered_tx, release_rx);
        backend.target = FlushTarget::Prekeys;
        let cache = SignalStoreCache::new();
        let address = signal_address("19995551034");
        backend
            .inner
            .store_prekey(9203, b"key", PreKeyUploadState::Pending)
            .await
            .unwrap();
        cache.put_session(&address, session_at_index(20)).await;
        cache.remove_prekey(9203, address.as_str()).await;
        backend.enable_gating();
        let mut flush = Box::pin(cache.flush(&backend));
        assert!(futures::poll!(flush.as_mut()).is_pending());
        entered_rx.try_recv().unwrap();
        assert!(
            cache.try_checkout_session(&address).is_none(),
            "checkout raced irreversible private-key deletion"
        );
        release_tx.try_send(()).unwrap();
        flush.await.unwrap();
        let (record, token) = cache.try_checkout_session(&address).unwrap().unwrap();
        cache.restore_session_from_checkout(&address, record.unwrap(), token, true);
    }

    #[tokio::test]
    async fn concurrent_flushes_cannot_overtake_each_other() {
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let backend = ContentionGatedBackend::new(entered_tx, release_rx);
        let cache = SignalStoreCache::new();
        let address = signal_address("19995551029");
        cache.put_session(&address, session_at_index(20)).await;
        backend.enable_gating();
        let mut first = Box::pin(cache.flush(&backend));
        assert!(futures::poll!(first.as_mut()).is_pending());
        entered_rx.try_recv().unwrap();
        assert!(
            cache
                .try_put_session(&address, session_at_index(21))
                .is_ok()
        );
        let mut second = Box::pin(cache.flush(&backend));
        assert!(futures::poll!(second.as_mut()).is_pending());
        assert!(entered_rx.try_recv().is_err());
        backend.gating_enabled.store(false, Ordering::Release);
        release_tx.try_send(()).unwrap();
        first.await.unwrap();
        second.await.unwrap();
        cache.clear_after_flush().await;
        let (record, token) = cache.checkout_session(&address, &backend).await.unwrap();
        assert_eq!(chain_index_of(record.as_ref().unwrap()), 21);
        cache.restore_session_from_checkout(&address, record.unwrap(), token, true);
    }

    #[tokio::test]
    async fn a_durable_sender_key_delete_waits_out_an_older_put_snapshot() {
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let mut backend = ContentionGatedBackend::new(entered_tx, release_rx);
        backend.target = FlushTarget::SenderKeys;
        let cache = SignalStoreCache::new();
        let name =
            SenderKeyName::from_parts("120363000000000030@g.us", "19995551030@s.whatsapp.net:0");
        cache
            .put_sender_key(&name, SenderKeyRecord::new_empty())
            .await;
        backend.enable_gating();
        let mut flush = Box::pin(cache.flush(&backend));
        assert!(futures::poll!(flush.as_mut()).is_pending());
        entered_rx.try_recv().unwrap();
        let mut delete = Box::pin(cache.delete_sender_key_durable(&name, &backend));
        assert!(futures::poll!(delete.as_mut()).is_pending());
        backend.gating_enabled.store(false, Ordering::Release);
        release_tx.try_send(()).unwrap();
        flush.await.unwrap();
        delete.await.unwrap();
        assert!(
            backend
                .inner
                .get_sender_key(name.cache_key())
                .await
                .unwrap()
                .is_none()
        );
        assert!(!cache.needs_pre_wire_flush().await);
    }

    #[tokio::test]
    async fn a_lossy_clear_waits_for_snapshot_io_and_preserves_recovery_burn() {
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let backend = ContentionGatedBackend::new(entered_tx, release_rx);
        let cache = SignalStoreCache::new();
        let address = signal_address("19995551031");
        let mut record = session_at_index(20);
        record.reserve_sender_chain_counters(20);
        let ceiling = record.reserved_sender_chain_index();
        cache.put_session(&address, record).await;
        backend.enable_gating();
        let mut flush = Box::pin(cache.flush(&backend));
        assert!(futures::poll!(flush.as_mut()).is_pending());
        entered_rx.try_recv().unwrap();
        let mut clear = Box::pin(cache.clear());
        assert!(futures::poll!(clear.as_mut()).is_pending());
        assert_eq!(cache.session_recovery_generation.load(Ordering::Acquire), 1);
        release_tx.try_send(()).unwrap();
        flush.await.unwrap();
        clear.await;
        let (record, token) = cache.checkout_session(&address, &backend).await.unwrap();
        assert_eq!(chain_index_of(record.as_ref().unwrap()), ceiling);
        cache.restore_session_from_checkout(&address, record.unwrap(), token, true);
    }

    #[tokio::test]
    async fn independent_session_progresses_while_another_flush_is_in_io() {
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let backend = ContentionGatedBackend::new(entered_tx, release_rx);
        let cache = SignalStoreCache::new();
        let a = signal_address("19995551021");
        let b = signal_address("19995551022");
        cache.put_session(&b, session_at_index(10)).await;
        cache.flush(&backend).await.unwrap();
        cache.put_session(&a, session_at_index(20)).await;
        backend.enable_gating();
        let mut flush = Box::pin(cache.flush(&backend));
        assert!(futures::poll!(flush.as_mut()).is_pending());
        entered_rx.try_recv().unwrap();

        let (record, token) = cache
            .try_checkout_session(&b)
            .expect("independent checkout blocked")
            .unwrap();
        assert_eq!(chain_index_of(record.as_ref().unwrap()), 10);
        assert!(matches!(
            cache.restore_session_from_checkout(&b, record.unwrap(), token, true),
            SessionCheckoutStoreResult::Stored
        ));
        assert!(cache.try_put_session(&b, session_at_index(11)).is_ok());
        release_tx.try_send(()).unwrap();
        flush.await.unwrap();
        assert!(cache.lock_sessions().await.dirty.contains(b.as_str()));
        backend.gating_enabled.store(false, Ordering::Release);
        cache.flush(&backend).await.unwrap();
        cache.clear_after_flush().await;
        let (record, token) = cache.checkout_session(&b, &backend).await.unwrap();
        assert_eq!(chain_index_of(record.as_ref().unwrap()), 11);
        cache.restore_session_from_checkout(&b, record.unwrap(), token, true);
    }

    #[tokio::test]
    async fn an_older_session_flush_cannot_clear_a_newer_write_or_lease() {
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let backend = ContentionGatedBackend::new(entered_tx, release_rx);
        let cache = SignalStoreCache::new();
        let a = signal_address("19995551023");
        cache.put_session(&a, session_at_index(20)).await;
        backend.enable_gating();
        let mut flush = Box::pin(cache.flush(&backend));
        assert!(futures::poll!(flush.as_mut()).is_pending());
        entered_rx.try_recv().unwrap();
        let mut newer = session_at_index(64);
        newer.reserve_sender_chain_counters(64);
        assert!(
            cache.try_put_session(&a, newer).is_ok(),
            "update blocked by backend I/O"
        );
        release_tx.try_send(()).unwrap();
        flush.await.unwrap();
        assert!(cache.needs_pre_wire_flush().await);
        assert!(cache.lock_sessions().await.dirty.contains(a.as_str()));
        backend.gating_enabled.store(false, Ordering::Release);
        cache.flush(&backend).await.unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
    }

    #[tokio::test]
    async fn cancellation_after_backend_commit_preserves_dirty_state_for_retry() {
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let backend = ContentionGatedBackend::new(entered_tx, release_rx);
        let cache = SignalStoreCache::new();
        let address = signal_address("19995551024");
        let mut record = session_at_index(20);
        record.reserve_sender_chain_counters(20);
        cache.put_session(&address, record).await;
        backend.enable_gating();
        let mut flush = Box::pin(cache.flush(&backend));
        assert!(futures::poll!(flush.as_mut()).is_pending());
        entered_rx.try_recv().unwrap();
        let state = cache.sessions.lock().await;
        release_tx.try_send(()).unwrap();
        assert!(futures::poll!(flush.as_mut()).is_pending());
        assert!(
            backend
                .inner
                .get_session(address.as_str())
                .await
                .unwrap()
                .is_some()
        );
        drop(flush);
        assert!(state.dirty.contains(address.as_str()));
        assert!(state.reservation_pending.contains(address.as_str()));
        drop(state);
        cache.put_session(&address, session_at_index(21)).await;
        backend.gating_enabled.store(false, Ordering::Release);
        cache.flush(&backend).await.unwrap();
        assert!(!cache.needs_pre_wire_flush().await);
        cache.clear_after_flush().await;
        let (record, token) = cache.checkout_session(&address, &backend).await.unwrap();
        assert_eq!(chain_index_of(record.as_ref().unwrap()), 21);
        cache.restore_session_from_checkout(&address, record.unwrap(), token, true);
    }

    #[tokio::test]
    async fn control_without_flush_independent_session_progresses_without_pending() {
        let (entered_tx, _entered_rx) = async_channel::bounded(1);
        let (_release_tx, release_rx) = async_channel::bounded(1);
        let backend = Arc::new(ContentionGatedBackend::new(entered_tx, release_rx));
        let cache = Arc::new(SignalStoreCache::new());

        let addr_b = signal_address("19995551003");

        // Warm up B.
        cache.put_session(&addr_b, session_at_index(10)).await;
        cache.flush(backend.as_ref()).await.expect("warmup flush");

        // Without flush running, try_checkout_session succeeds immediately.
        let checkout_opt = cache.try_checkout_session(&addr_b);
        assert!(
            checkout_opt.is_some(),
            "try_checkout must succeed without flush"
        );
        let (record, checkout_key) = checkout_opt.unwrap().expect("checkout ok");
        assert_eq!(chain_index_of(&record.expect("record present")), 10);
        cache.cancel_session_checkout(&addr_b, checkout_key);

        // try_put_session succeeds immediately.
        let put_res = cache.try_put_session(&addr_b, session_at_index(11));
        assert!(put_res.is_ok(), "try_put must succeed without flush");

        // Async checkout is Ready on first poll.
        let mut checkout_fut = pin!(cache.checkout_session(&addr_b, backend.as_ref()));
        let is_ready = poll_fn(|cx| Poll::Ready(checkout_fut.as_mut().poll(cx).is_ready())).await;
        assert!(
            is_ready,
            "checkout must be ready on first poll when warm and uncontented"
        );
    }

    #[tokio::test]
    async fn a_cold_read_reaches_the_backend_while_an_independent_flush_is_in_io() {
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let backend = ContentionGatedBackend::new(entered_tx, release_rx);
        let cache = SignalStoreCache::new();
        let a = signal_address("19995551004");
        let c = signal_address("19995551005");
        let mut raw = Vec::new();
        session_at_index(50).serialize_into_for_store(&mut raw, &[0xAA; 16]);
        backend.inner.put_session(c.as_str(), &raw).await.unwrap();
        cache.put_session(&a, session_at_index(20)).await;
        backend.enable_gating();
        let mut flush = Box::pin(cache.flush(&backend));
        assert!(futures::poll!(flush.as_mut()).is_pending());
        entered_rx.try_recv().unwrap();
        let mut cold = std::pin::pin!(cache.checkout_session(&c, &backend));
        let Poll::Ready(Ok((record, token))) = futures::poll!(cold.as_mut()) else {
            panic!("cold read blocked before reaching an independent backend read");
        };
        assert_eq!(chain_index_of(record.as_ref().unwrap()), 50);
        cache.restore_session_from_checkout(&c, record.unwrap(), token, true);
        release_tx.try_send(()).unwrap();
        flush.await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_checkouts_remain_exclusive_during_a_flush() {
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let backend = ContentionGatedBackend::new(entered_tx, release_rx);
        let cache = SignalStoreCache::new();
        let a = signal_address("19995551006");
        cache.put_session(&a, session_at_index(30)).await;
        backend.enable_gating();
        let mut flush = Box::pin(cache.flush(&backend));
        assert!(futures::poll!(flush.as_mut()).is_pending());
        entered_rx.try_recv().unwrap();
        {
            let state = cache.sessions.lock().await;
            let SessionEntry::Present(record) = state.cache.get(a.as_str()).unwrap() else {
                panic!("session is not present");
            };
            assert_eq!(
                Arc::strong_count(record),
                1,
                "flush must not force ordinary checkouts to clone"
            );
            assert!(Arc::weak_count(record) > 0);
        }
        let (record, token) = cache.try_checkout_session(&a).unwrap().unwrap();
        assert!(cache.try_checkout_session(&a).unwrap().is_err());
        release_tx.try_send(()).unwrap();
        flush.await.unwrap();
        assert!(cache.try_checkout_session(&a).unwrap().is_err());
        cache.restore_session_from_checkout(&a, record.unwrap(), token, true);
    }
}

#[cfg(test)]
#[path = "signal_cache_durability_chaos.rs"]
mod durability_chaos_tests;

#[cfg(test)]
mod identity_continuity_tests {
    use super::*;

    #[tokio::test]
    async fn malformed_bootstrap_identity_does_not_write() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let address = ProtocolAddress::new("15550001000", 0.into());
        assert!(
            backend
                .load_identity(address.as_str())
                .await
                .unwrap()
                .is_none()
        );
        cache.put_identity(&address, &[2; 31]).await;
        assert!(matches!(
            cache
                .persist_identity_if_absent_or_equal(
                    &address,
                    IdentityKeyBytes::from_bytes([1; 32]),
                    &backend
                )
                .await,
            Err(IdentityPersistenceError::InvalidStoredBootstrapIdentity)
        ));
        assert!(
            backend
                .load_identity(address.as_str())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn known_alias_transfer_requires_live_cached_anchors() {
        for case in [
            "absent",
            "equal",
            "conflict_to",
            "conflict_from",
            "evicted_from",
            "evicted_to",
            "same_address",
        ] {
            let cache = SignalStoreCache::new();
            let backend = crate::store::in_memory::InMemoryBackend::new();
            let from = ProtocolAddress::new("12025550171@s.whatsapp.net", 0.into());
            let to = ProtocolAddress::new("100000000000271@lid", 0.into());
            backend
                .put_identity(from.as_str(), IdentityKeyBytes::from_bytes([1; 32]))
                .await
                .unwrap();
            if case == "equal" || case == "conflict_to" {
                backend
                    .put_identity(
                        to.as_str(),
                        IdentityKeyBytes::from_bytes(if case == "equal" {
                            [1; 32]
                        } else {
                            [2; 32]
                        }),
                    )
                    .await
                    .unwrap();
            }
            cache.get_identity(&from, &backend).await.unwrap();
            cache.get_identity(&to, &backend).await.unwrap();
            if case == "conflict_from" {
                cache.put_identity(&from, &[2; 32]).await;
            }
            if case == "evicted_from" || case == "evicted_to" {
                let address = if case == "evicted_from" { &from } else { &to };
                cache.identities.lock().await.cache.remove(address.as_str());
            }
            let previous_from = cache.try_get_identity(&from);
            let previous_to = cache.try_get_identity(&to);
            let epoch = cache.identity_continuity.snapshot();
            let destination = if case == "same_address" { &from } else { &to };
            let moved = cache
                .move_identity_to_known_alias(
                    &from,
                    destination,
                    &IdentityKeyBytes::from_bytes([1; 32]),
                )
                .await;
            assert_eq!(moved, case == "absent" || case == "equal", "{case}");
            if moved {
                assert_eq!(cache.try_get_identity(&from), Some(None));
                assert_eq!(
                    cache.try_get_identity(&to).unwrap().unwrap().as_ref(),
                    &[1; 32]
                );
                assert!(
                    cache
                        .identity_continuity
                        .unchanged_primary_for(epoch, ["12025550171", "100000000000271"])
                );
                assert!(
                    !cache
                        .identity_continuity
                        .unchanged_for(epoch, ["12025550171", "100000000000271"])
                );
                cache.flush(&backend).await.unwrap();
                assert!(
                    backend
                        .load_identity(from.as_str())
                        .await
                        .unwrap()
                        .is_none()
                );
                assert_eq!(
                    backend.load_identity(to.as_str()).await.unwrap(),
                    Some(IdentityKeyBytes::from_bytes([1; 32]))
                );
                assert!(
                    cache
                        .persist_identity_and_alias_in_epoch(
                            &to,
                            Some(&from),
                            IdentityKeyBytes::from_bytes([1; 32]),
                            &backend,
                            epoch
                        )
                        .await
                        .unwrap()
                );
                cache.delete_identity(&to).await;
                assert!(
                    !cache
                        .persist_identity_and_alias_in_epoch(
                            &to,
                            Some(&from),
                            IdentityKeyBytes::from_bytes([1; 32]),
                            &backend,
                            epoch
                        )
                        .await
                        .unwrap()
                );
            } else {
                assert_eq!(cache.try_get_identity(&from), previous_from, "{case}");
                assert_eq!(cache.try_get_identity(&to), previous_to, "{case}");
                assert!(
                    cache
                        .identity_continuity
                        .unchanged_for(epoch, ["12025550171", "100000000000271"])
                );
            }
        }
    }

    #[tokio::test]
    async fn guarded_identity_moves_recheck_validity_after_lock_wait() {
        use std::sync::atomic::AtomicBool;
        for retire_in_lock_wait in [true, false] {
            // Fallback move: destination absent at the caller's read.
            let cache = SignalStoreCache::new();
            let from = ProtocolAddress::new("12025550172@s.whatsapp.net", 0.into());
            let to = ProtocolAddress::new("100000000000272@lid", 0.into());
            cache.put_identity(&from, &[1; 32]).await;
            let epoch = cache.identity_continuity.snapshot();
            let held = cache.identities.lock().await;
            let valid = Arc::new(AtomicBool::new(true));
            let valid_in_helper = valid.clone();
            let mut helper =
                Box::pin(
                    cache.move_identity_guarded(&from, &to, &[1; 32], None, move || {
                        valid_in_helper.load(Ordering::SeqCst).then_some(())
                    }),
                );
            assert!(
                futures::poll!(helper.as_mut()).is_pending(),
                "helper must wait on the held identities lock"
            );
            if retire_in_lock_wait {
                valid.store(false, Ordering::SeqCst);
            }
            drop(held);
            let outcome = helper.await;
            if retire_in_lock_wait {
                assert_eq!(outcome, GuardedIdentityMove::NotApplied);
                assert_eq!(
                    cache.try_get_identity(&from).unwrap().unwrap().as_ref(),
                    &[1; 32]
                );
                assert_eq!(cache.try_get_identity(&to), None);
                assert!(
                    cache
                        .identity_continuity
                        .unchanged_for(epoch, ["12025550172", "100000000000272"])
                );
            } else {
                assert_eq!(outcome, GuardedIdentityMove::Moved);
                assert_eq!(cache.try_get_identity(&from), Some(None));
                assert_eq!(
                    cache.try_get_identity(&to).unwrap().unwrap().as_ref(),
                    &[1; 32]
                );
                assert!(
                    !cache
                        .identity_continuity
                        .unchanged_primary_for(epoch, ["12025550172", "100000000000272"])
                );
            }

            // Known-alias move: reciprocal proof, destination equal.
            let cache = SignalStoreCache::new();
            let from = ProtocolAddress::new("12025550173@s.whatsapp.net", 0.into());
            let to = ProtocolAddress::new("100000000000273@lid", 0.into());
            cache.put_identity(&from, &[1; 32]).await;
            cache.put_identity(&to, &[1; 32]).await;
            let epoch = cache.identity_continuity.snapshot();
            let held = cache.identities.lock().await;
            let valid = Arc::new(AtomicBool::new(true));
            let valid_in_helper = valid.clone();
            let expected = IdentityKeyBytes::from_bytes([1; 32]);
            let mut helper = Box::pin(cache.move_identity_to_known_alias_guarded(
                &from,
                &to,
                &expected,
                move || valid_in_helper.load(Ordering::SeqCst).then_some(()),
            ));
            assert!(futures::poll!(helper.as_mut()).is_pending());
            if retire_in_lock_wait {
                valid.store(false, Ordering::SeqCst);
            }
            drop(held);
            let outcome = helper.await;
            if retire_in_lock_wait {
                assert_eq!(outcome, GuardedIdentityMove::NotApplied);
                assert_eq!(
                    cache.try_get_identity(&from).unwrap().unwrap().as_ref(),
                    &[1; 32]
                );
                assert_eq!(
                    cache.try_get_identity(&to).unwrap().unwrap().as_ref(),
                    &[1; 32]
                );
                assert!(
                    cache
                        .identity_continuity
                        .unchanged_for(epoch, ["12025550173", "100000000000273"])
                );
            } else {
                assert_eq!(outcome, GuardedIdentityMove::Moved);
                assert_eq!(cache.try_get_identity(&from), Some(None));
                assert_eq!(
                    cache.try_get_identity(&to).unwrap().unwrap().as_ref(),
                    &[1; 32]
                );
                assert!(
                    cache
                        .identity_continuity
                        .unchanged_primary_for(epoch, ["12025550173", "100000000000273"])
                );
            }
        }
    }

    #[tokio::test]
    async fn guarded_fallback_identity_move_discards_on_conflicting_current_destination() {
        let cache = SignalStoreCache::new();
        let from = ProtocolAddress::new("12025550176@s.whatsapp.net", 0.into());
        let to = ProtocolAddress::new("100000000000276@lid", 0.into());
        cache.put_identity(&from, &[1; 32]).await;
        cache.put_identity(&to, &[2; 32]).await;
        // The caller read no destination, but the live cached destination
        // conflicts now. The helper must discard, not migrate over it.
        let outcome = cache
            .move_identity_guarded(&from, &to, &[1; 32], None, || Some(()))
            .await;
        assert_eq!(outcome, GuardedIdentityMove::Discarded);
        assert_eq!(
            cache.try_get_identity(&to).unwrap().unwrap().as_ref(),
            &[2; 32]
        );
        assert_eq!(cache.try_get_identity(&from), Some(None));
    }

    #[tokio::test]
    async fn guarded_session_move_rechecks_validity_after_lock_wait() {
        use std::sync::atomic::AtomicBool;
        for retire_in_lock_wait in [true, false] {
            let cache = SignalStoreCache::new();
            let backend = crate::store::in_memory::InMemoryBackend::new();
            let from = ProtocolAddress::new("12025550174@s.whatsapp.net", 0.into());
            let to = ProtocolAddress::new("100000000000274@lid", 0.into());
            cache.put_session(&from, SessionRecord::new_fresh()).await;
            let (record, checkout) = cache.checkout_session(&from, &backend).await.unwrap();
            let record = record.expect("seeded donor session");
            let held = cache.sessions.lock().await;
            let valid = Arc::new(AtomicBool::new(true));
            let valid_in_helper = valid.clone();
            let mut helper = Box::pin(cache.move_checked_out_session_guarded(
                &from,
                &to,
                record,
                checkout,
                move || valid_in_helper.load(Ordering::SeqCst).then_some(()),
            ));
            assert!(
                futures::poll!(helper.as_mut()).is_pending(),
                "helper must wait on the held sessions lock"
            );
            if retire_in_lock_wait {
                valid.store(false, Ordering::SeqCst);
            }
            drop(held);
            let applied = helper.await;
            if retire_in_lock_wait {
                assert!(!applied);
                let (donor, donor_checkout) =
                    cache.checkout_session(&from, &backend).await.unwrap();
                assert!(donor.is_some(), "donor checkout restored for later use");
                let (destination, destination_checkout) =
                    cache.checkout_session(&to, &backend).await.unwrap();
                assert!(destination.is_none(), "no destination session written");
                cache.cancel_session_checkout(&to, destination_checkout);
                if let Some(donor) = donor {
                    cache.restore_session_from_checkout(&from, donor, donor_checkout, true);
                }
            } else {
                assert!(applied);
                let (destination, destination_checkout) =
                    cache.checkout_session(&to, &backend).await.unwrap();
                assert!(destination.is_some(), "session moved to destination");
                cache.cancel_session_checkout(&to, destination_checkout);
                let (donor, donor_checkout) =
                    cache.checkout_session(&from, &backend).await.unwrap();
                assert!(donor.is_none(), "donor session moved away");
                cache.cancel_session_checkout(&from, donor_checkout);
            }
        }
    }

    #[tokio::test]
    async fn guarded_session_move_restores_checkout_when_future_dropped_in_lock_wait() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let from = ProtocolAddress::new("12025550175@s.whatsapp.net", 0.into());
        let to = ProtocolAddress::new("100000000000275@lid", 0.into());
        cache.put_session(&from, SessionRecord::new_fresh()).await;
        let (record, checkout) = cache.checkout_session(&from, &backend).await.unwrap();
        let record = record.expect("seeded donor session");
        let held = cache.sessions.lock().await;
        let mut helper =
            Box::pin(
                cache.move_checked_out_session_guarded(&from, &to, record, checkout, || Some(())),
            );
        assert!(futures::poll!(helper.as_mut()).is_pending());
        drop(helper);
        drop(held);
        let (donor, donor_checkout) = cache.checkout_session(&from, &backend).await.unwrap();
        assert!(
            donor.is_some(),
            "dropped helper must restore the donor checkout, not strand it"
        );
        let (destination, destination_checkout) =
            cache.checkout_session(&to, &backend).await.unwrap();
        assert!(destination.is_none());
        cache.cancel_session_checkout(&to, destination_checkout);
        if let Some(donor) = donor {
            cache.restore_session_from_checkout(&from, donor, donor_checkout, true);
        }
    }

    #[tokio::test]
    async fn guarded_session_move_restores_checkout_when_future_dropped_unpolled() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let from = ProtocolAddress::new("12025550177@s.whatsapp.net", 0.into());
        let to = ProtocolAddress::new("100000000000277@lid", 0.into());
        cache.put_session(&from, SessionRecord::new_fresh()).await;
        let (record, checkout) = cache.checkout_session(&from, &backend).await.unwrap();
        let record = record.expect("seeded donor session");
        // Never polled: the restore guard must already own the record.
        drop(cache.move_checked_out_session_guarded(&from, &to, record, checkout, || Some(())));
        let (donor, donor_checkout) = cache.checkout_session(&from, &backend).await.unwrap();
        assert!(
            donor.is_some(),
            "unpolled drop must restore the donor checkout, not strand it"
        );
        let (destination, destination_checkout) =
            cache.checkout_session(&to, &backend).await.unwrap();
        assert!(destination.is_none());
        cache.cancel_session_checkout(&to, destination_checkout);
        if let Some(donor) = donor {
            cache.restore_session_from_checkout(&from, donor, donor_checkout, true);
        }
    }

    #[test]
    fn adv_review_round3_companion_overflow_keeps_primary_history_distinct() {
        let continuity = IdentityContinuity::default();
        let before = continuity.snapshot();
        for _ in 0..IDENTITY_CHANGE_CAPACITY + 2 {
            drop(continuity.changing(["companion_only"]));
        }
        assert!(continuity.unchanged_primary_for(before, ["peer"]));
        assert!(!continuity.unchanged_for(before, ["peer"]));
        let before_retirement = continuity.snapshot();
        drop(continuity.changing_primary(["peer"]));
        for _ in 0..IDENTITY_CHANGE_CAPACITY + 2 {
            drop(continuity.changing(["companion_only"]));
        }
        assert!(!continuity.unchanged_primary_for(before_retirement, ["peer"]));
        let before_reset = continuity.snapshot();
        drop(continuity.changing_primary([]));
        assert!(!continuity.unchanged_primary_for(before_reset, ["unrelated"]));
        let after_reset = continuity.snapshot();
        for _ in 0..IDENTITY_CHANGE_CAPACITY + 2 {
            drop(continuity.changing(["companion_only"]));
        }
        assert!(!continuity.unchanged_primary_for(before_reset, ["unrelated"]));
        assert!(continuity.unchanged_primary_for(after_reset, ["unrelated"]));
    }

    #[test]
    fn adv_review_round3_primary_compaction_preserves_bounds_and_active_epochs() {
        assert_eq!(continuity_fingerprint(0), 1);
        assert_eq!(continuity_fingerprint(PRIMARY_CHANGE), 1);
        for primary_position in [0, 1, IDENTITY_CHANGE_CAPACITY - 1] {
            let mut state = IdentityChanges::default();
            for position in 0..IDENTITY_CHANGE_CAPACITY * 4 {
                state.generation = position as u64 + 1;
                state.record(
                    state.generation,
                    if position == primary_position {
                        PRIMARY_CHANGE | 1
                    } else {
                        1
                    },
                );
                assert!(state.users.len() <= IDENTITY_CHANGE_CAPACITY);
                let markers = state.users.iter().filter(|(_, tag)| *tag == 0).count();
                assert!(markers <= 1);
                assert!(markers == 0 || state.users.front().unwrap().1 == 0);
            }
            assert_eq!(state.primary_floor(), primary_position as u64 + 2);
            assert!(state.floor >= state.primary_floor());
        }
        for primary in [false, true] {
            let continuity = IdentityContinuity::default();
            let active = if primary {
                continuity.changing_primary(["peer", "alias"])
            } else {
                continuity.changing(["peer", "alias"])
            };
            let during = continuity.snapshot();
            for _ in 0..IDENTITY_CHANGE_CAPACITY * 3 {
                drop(continuity.changing(["other"]));
            }
            assert_eq!(
                continuity.unchanged_primary_for(during, ["peer", "alias"]),
                !primary
            );
            assert!(!continuity.unchanged_for(during, ["peer"]));
            drop(active);
            assert_eq!(
                continuity.unchanged_primary_for(during, ["peer", "alias"]),
                !primary
            );
            assert!(continuity.unchanged_primary_for(continuity.snapshot(), ["peer"]));
        }
    }

    #[test]
    fn primary_epochs_ignore_companion_cleanup_but_not_retirement_or_lost_history() {
        let continuity = IdentityContinuity::default();
        let original = continuity.snapshot();
        let companion = continuity.changing(["peer"]);
        assert!(continuity.unchanged_primary_for(original, ["peer"]));
        assert!(!continuity.unchanged_for(original, ["peer"]));
        let primary = continuity.changing_primary(["peer", "alias"]);
        assert!(!continuity.unchanged_primary_for(original, ["peer"]));
        assert!(!continuity.unchanged_primary_for(original, ["alias"]));
        assert!(continuity.unchanged_primary_for(original, ["unrelated"]));
        drop(primary);
        drop(companion);
        let current = continuity.snapshot();
        assert!(continuity.unchanged_primary_for(current, ["peer"]));
        for _ in 0..IDENTITY_CHANGE_CAPACITY {
            drop(continuity.changing(["other"]));
        }
        assert!(!continuity.unchanged_primary_for(original, ["unrelated"]));
        drop(continuity.changing_primary([]));
        assert!(!continuity.unchanged_primary_for(current, ["unrelated"]));
        assert!(!IdentityContinuity::unavailable().unchanged_primary_for(None, ["peer"]));
    }

    #[tokio::test]
    async fn adv_review_round4_fresh_bootstrap_ignores_completed_primary_retirement_under_companion()
     {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let primary = ProtocolAddress::new("12025550106", 0.into());
        let _companion = cache.identity_continuity.changing(["12025550106"]);
        drop(cache.identity_continuity.changing_primary(["12025550106"]));
        assert!(
            cache
                .persist_identity_if_absent_or_equal(
                    &primary,
                    IdentityKeyBytes::from_bytes([1; 32]),
                    &backend
                )
                .await
                .unwrap(),
            "a newly authenticated bootstrap must not inherit a completed retirement"
        );
        assert_eq!(
            backend.load_identity(primary.as_str()).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([1; 32]))
        );
        let earlier = cache.identity_continuity.changing_primary(["12025550106"]);
        let later = cache.identity_continuity.changing_primary(["12025550106"]);
        drop(earlier);
        for _ in 0..IDENTITY_CHANGE_CAPACITY * 2 {
            drop(cache.identity_continuity.changing(["unrelated"]));
        }
        assert!(
            !cache
                .persist_identity_if_absent_or_equal(
                    &primary,
                    IdentityKeyBytes::from_bytes([1; 32]),
                    &backend
                )
                .await
                .unwrap(),
            "the remaining active primary guard must revoke authentication after compaction"
        );
        drop(later);
        assert!(
            cache
                .persist_identity_if_absent_or_equal(
                    &primary,
                    IdentityKeyBytes::from_bytes([1; 32]),
                    &backend
                )
                .await
                .unwrap()
        );
        let reset = cache.identity_continuity.changing_primary([]);
        assert!(
            !cache
                .persist_identity_if_absent_or_equal(
                    &primary,
                    IdentityKeyBytes::from_bytes([1; 32]),
                    &backend
                )
                .await
                .unwrap()
        );
        drop(reset);
        assert!(
            cache
                .persist_identity_if_absent_or_equal(
                    &primary,
                    IdentityKeyBytes::from_bytes([1; 32]),
                    &backend
                )
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn companion_cleanup_does_not_revoke_primary_bootstrap_authentication() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let primary = ProtocolAddress::new("12025550134", 0.into());
        let companion = ProtocolAddress::new("12025550134", 7.into());
        let epoch = cache.identity_continuity.snapshot();
        cache.delete_identity(&companion).await;
        assert!(
            cache
                .persist_identity_and_alias_in_epoch(
                    &primary,
                    None,
                    IdentityKeyBytes::from_bytes([1; 32]),
                    &backend,
                    epoch,
                )
                .await
                .unwrap()
        );
        // The same pre-IQ token remains valid for equal authentication after
        // the first cold write; observing absence must not look like retirement.
        cache.clear_after_flush().await;
        assert!(
            cache
                .persist_identity_and_alias_in_epoch(
                    &primary,
                    None,
                    IdentityKeyBytes::from_bytes([1; 32]),
                    &backend,
                    epoch,
                )
                .await
                .unwrap()
        );
        let epoch = cache.identity_continuity.snapshot();
        cache.delete_identity(&primary).await;
        assert!(
            !cache
                .persist_identity_and_alias_in_epoch(
                    &primary,
                    None,
                    IdentityKeyBytes::from_bytes([1; 32]),
                    &backend,
                    epoch,
                )
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn review_jid_companion_cleanup_keeps_primary_authentication() {
        use crate::types::jid::JidExt;
        use wacore_binary::{Jid, Server};

        for server in [Server::Pn, Server::Lid, Server::Hosted, Server::HostedLid] {
            let cache = SignalStoreCache::new();
            let backend = crate::store::in_memory::InMemoryBackend::new();
            let user = "12025550135";
            let primary = Jid::new(user, server).with_device(0).to_protocol_address();
            let device = if matches!(server, Server::Hosted | Server::HostedLid) {
                99
            } else {
                7
            };
            let companion = Jid::new(user, server)
                .with_device(device)
                .to_protocol_address();
            assert_eq!(u32::from(companion.device_id()), 0);
            for scoped in [&primary, &companion]
                .into_iter()
                .filter_map(crate::types::jid::status_session_address)
            {
                let epoch = cache.identity_continuity.snapshot();
                cache.delete_identity(&scoped).await;
                assert!(
                    cache
                        .identity_continuity
                        .unchanged_primary_for(epoch, [user])
                );
                assert!(!cache.identity_continuity.unchanged_for(epoch, [user]));
                assert!(
                    cache
                        .persist_identity_and_alias_in_epoch(
                            &primary,
                            None,
                            IdentityKeyBytes::from_bytes([1; 32]),
                            &backend,
                            epoch
                        )
                        .await
                        .unwrap()
                );
            }
            let epoch = cache.identity_continuity.snapshot();
            cache.delete_identity(&companion).await;
            assert!(
                cache
                    .persist_identity_and_alias_in_epoch(
                        &primary,
                        None,
                        IdentityKeyBytes::from_bytes([1; 32]),
                        &backend,
                        epoch,
                    )
                    .await
                    .unwrap(),
                "companion cleanup retired primary authentication for {server:?}"
            );
            let epoch = cache.identity_continuity.snapshot();
            cache.delete_identity(&primary).await;
            assert!(
                !cache
                    .persist_identity_and_alias_in_epoch(
                        &primary,
                        None,
                        IdentityKeyBytes::from_bytes([1; 32]),
                        &backend,
                        epoch,
                    )
                    .await
                    .unwrap(),
                "primary retirement must still fence earlier authentication"
            );
        }
        for name in [
            "12025550135:bad@c.us",
            "12025550135:7",
            "12025550135:7@unknown.invalid",
            "12025550135:7@unknown.invalid_status",
            "12025550135:7_status",
            "unknown_status",
            "unknown",
        ] {
            let cache = SignalStoreCache::new();
            let epoch = cache.identity_continuity.snapshot();
            cache
                .delete_identity(&ProtocolAddress::new(name, 0.into()))
                .await;
            assert!(
                !cache
                    .identity_continuity
                    .unchanged_primary_for(epoch, [user_of_protocol_address(name)]),
                "unknown address formats must retain primary retirement"
            );
        }
    }

    #[test]
    fn overlapping_changes_and_cancelled_snapshots_fail_closed() {
        let continuity = IdentityContinuity::default();
        let original = continuity.snapshot();
        let first = continuity.changing(["first"]);
        let during = continuity.snapshot();
        let second = continuity.changing(["second"]);
        assert!(!continuity.unchanged_for(original, ["first"]));
        assert!(!continuity.unchanged_for(during, ["first"]));
        assert!(continuity.unchanged_for(during, ["unrelated"]));
        drop(first);
        assert_eq!(continuity.snapshot(), original);
        drop(second);
        assert!(!continuity.unchanged_for(original, ["first"]));
        assert!(!continuity.unchanged_for(during, ["second"]));
        assert!(continuity.unchanged_for(continuity.snapshot(), ["first", "second"]));
    }

    #[test]
    fn identity_revision_saturation_never_restores_trust() {
        let continuity = IdentityContinuity {
            state: SyncMutex::new(IdentityChanges {
                generation: u64::MAX - 1,
                ..Default::default()
            }),
        };
        let original = continuity.snapshot();
        drop(continuity.changing(["first"]));
        assert!(!continuity.unchanged_for(original, ["unrelated"]));
        assert_eq!(continuity.snapshot(), None);
        drop(continuity.changing(["second"]));
        assert_eq!(continuity.snapshot(), None);
    }

    #[tokio::test]
    /// Competing rotations preserve one winner without flushing unrelated ratchets.
    async fn verified_identity_cas_preserves_concurrent_trust_and_unrelated_ratchets() {
        let cache = Arc::new(SignalStoreCache::new());
        let backend = Arc::new(crate::store::in_memory::InMemoryBackend::new());
        let address = ProtocolAddress::new("12025550161", 0.into());
        let unrelated = ProtocolAddress::new("12025550162", 1.into());
        cache
            .put_session(&unrelated, SessionRecord::new_fresh())
            .await;
        assert!(
            cache
                .persist_identities_if_equal(
                    &[(address.clone(), None)],
                    IdentityKeyBytes::from_bytes([1; 32]),
                    backend.clone(),
                    &IdentityTestRuntime
                )
                .await
                .unwrap()
        );
        let expected = [(address.clone(), Some(IdentityKeyBytes::from_bytes([1; 32])))];
        let (first, second) = futures::join!(
            cache.persist_identities_if_equal(
                &expected,
                IdentityKeyBytes::from_bytes([2; 32]),
                backend.clone(),
                &IdentityTestRuntime
            ),
            cache.persist_identities_if_equal(
                &expected,
                IdentityKeyBytes::from_bytes([3; 32]),
                backend.clone(),
                &IdentityTestRuntime
            ),
        );
        assert_ne!(first.unwrap(), second.unwrap());
        let accepted = cache
            .get_identity(&address, backend.as_ref())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            backend
                .load_identity(address.as_str())
                .await
                .unwrap()
                .unwrap()
                .as_slice(),
            accepted.as_ref()
        );
        assert!(
            backend
                .get_session(unrelated.as_str())
                .await
                .unwrap()
                .is_none()
        );
        let cold = Arc::new(SignalStoreCache::new());
        assert!(
            !cold
                .persist_identities_if_equal(
                    &[(address.clone(), None)],
                    IdentityKeyBytes::from_bytes([4; 32]),
                    backend.clone(),
                    &IdentityTestRuntime
                )
                .await
                .unwrap()
        );
        assert_eq!(
            cold.get_identity(&address, backend.as_ref())
                .await
                .unwrap()
                .unwrap(),
            accepted
        );
    }

    #[tokio::test]
    async fn first_contact_identity_insert_cannot_replace_concurrent_or_persisted_trust() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let address = ProtocolAddress::new("15550000002", 0.into());
        let (first, second) = futures::join!(
            cache.persist_identity_if_absent_or_equal(
                &address,
                IdentityKeyBytes::from_bytes([1; 32]),
                &backend
            ),
            cache.persist_identity_if_absent_or_equal(
                &address,
                IdentityKeyBytes::from_bytes([2; 32]),
                &backend
            ),
        );
        let first = first.unwrap();
        assert_ne!(first, second.unwrap());
        let accepted = IdentityKeyBytes::from_bytes(if first { [1; 32] } else { [2; 32] });
        let rejected = IdentityKeyBytes::from_bytes(if first { [2; 32] } else { [1; 32] });
        cache.flush(&backend).await.unwrap();
        let cold = SignalStoreCache::new();
        assert!(
            !cold
                .persist_identity_if_absent_or_equal(&address, rejected, &backend)
                .await
                .unwrap()
        );
        assert!(
            cold.persist_identity_if_absent_or_equal(&address, accepted, &backend)
                .await
                .unwrap()
        );
        assert_eq!(
            cold.get_identity(&address, &backend)
                .await
                .unwrap()
                .as_deref(),
            Some(accepted.as_bytes().as_slice())
        );
    }

    #[tokio::test]
    async fn identity_history_survives_clean_clear_but_not_lossy_reset() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        let address = ProtocolAddress::new("15550000001", 0.into());
        cache.get_identity(&address, &backend).await.unwrap();
        cache.put_identity(&address, &[1; 32]).await;
        let original = cache.identity_continuity.snapshot();
        cache.flush(&backend).await.unwrap();
        cache.clear_after_flush().await;
        assert!(
            cache
                .identity_continuity
                .unchanged_for(original, ["15550000001"])
        );
        cache.get_identity(&address, &backend).await.unwrap();
        cache.put_identity(&address, &[2; 32]).await;
        cache.flush(&backend).await.unwrap();
        cache.clear_after_flush().await;
        cache.get_identity(&address, &backend).await.unwrap();
        cache.put_identity(&address, &[1; 32]).await;
        assert!(
            !cache
                .identity_continuity
                .unchanged_for(original, ["15550000001"])
        );
        let current = cache.identity_continuity.snapshot();
        cache.clear().await;
        assert!(
            !cache
                .identity_continuity
                .unchanged_for(current, ["unrelated"])
        );
    }

    #[tokio::test]
    async fn uncached_identity_write_and_delete_cannot_erase_history() {
        let cache = SignalStoreCache::new();
        let address = ProtocolAddress::new("15550000001", 0.into());
        let original = cache.identity_continuity.snapshot();
        assert!(cache.try_put_identity(&address, &[1; 32]));
        assert!(
            !cache
                .identity_continuity
                .unchanged_for(original, ["15550000001"])
        );
        let original = cache.identity_continuity.snapshot();
        cache.delete_identity(&address).await;
        cache.put_identity(&address, &[1; 32]).await;
        assert!(
            !cache
                .identity_continuity
                .unchanged_for(original, ["15550000001"])
        );
    }

    #[test]
    fn bounded_identity_history_fails_closed_after_pruning() {
        let continuity = IdentityContinuity::default();
        let original = continuity.snapshot();
        for _ in 0..IDENTITY_CHANGE_CAPACITY {
            drop(continuity.changing(["changed"]));
        }
        assert!(continuity.unchanged_for(original, ["unrelated"]));
        drop(continuity.changing(["changed"]));
        assert!(!continuity.unchanged_for(original, ["unrelated"]));
        assert_eq!(
            continuity.state.lock().unwrap().users.len(),
            IDENTITY_CHANGE_CAPACITY
        );
        assert!(continuity.unchanged_for(continuity.snapshot(), ["unrelated"]));
    }

    #[test]
    fn evicted_generation_snapshots_cannot_authorize_replacement() {
        let continuity = IdentityContinuity::default();
        drop(continuity.changing(["replaced"]));
        let stamped = continuity.snapshot();
        assert_eq!(stamped, Some(1));
        for _ in 0..IDENTITY_CHANGE_CAPACITY {
            drop(continuity.changing(["other"]));
        }
        // The mutation that replaced the account is gone from the journal;
        // the stale snapshot must not clear that account or anything else.
        assert!(!continuity.unchanged_for(stamped, ["replaced"]));
        assert!(!continuity.unchanged_for(stamped, ["other"]));
        assert!(continuity.unchanged_for(continuity.snapshot(), ["other"]));
    }

    #[test]
    fn pruning_an_active_change_never_authorizes_an_in_progress_snapshot() {
        let continuity = IdentityContinuity::default();
        let active = continuity.changing(["first"]);
        for _ in 0..IDENTITY_CHANGE_CAPACITY {
            drop(continuity.changing(["other"]));
        }
        let during = continuity.snapshot();
        assert!(!continuity.unchanged_for(during, ["first"]));
        assert!(!continuity.unchanged_for(during, ["unrelated"]));
        drop(active);
        assert!(!continuity.unchanged_for(during, ["first"]));
        assert!(continuity.unchanged_for(continuity.snapshot(), ["first"]));
    }

    #[tokio::test]
    async fn identity_journal_normalizes_protocol_accounts_and_skips_unchanged_saves() {
        let cache = SignalStoreCache::new();
        let backend = crate::store::in_memory::InMemoryBackend::new();
        for name in ["15550000001@c.us", "15550000001:2@c.us", "15550000001@lid"] {
            let address = ProtocolAddress::new(name, 0.into());
            cache.get_identity(&address, &backend).await.unwrap();
            let original = cache.identity_continuity.snapshot();
            cache.put_identity(&address, &[1; 32]).await;
            let bytes = cache.identity_continuity.estimated_heap_bytes();
            assert!(cache.try_put_identity(&address, &[1; 32]));
            assert_eq!(cache.identity_continuity.snapshot(), original);
            assert_eq!(cache.identity_continuity.estimated_heap_bytes(), bytes);
            assert!(cache.try_put_identity(&address, &[2; 32]));
            assert!(
                !cache
                    .identity_continuity
                    .unchanged_for(original, ["15550000001"])
            );
            assert!(
                cache
                    .identity_continuity
                    .unchanged_for(original, ["15550000002"])
            );
        }
    }
}
