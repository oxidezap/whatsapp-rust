//! Bidirectional LID/phone-number mapping cache for Signal address
//! resolution. The most recent (`created_at`) LID for a phone number is
//! "current"; both maps are unbounded and never expire by default, like
//! WA Web's plain `Map`s (a capacity bound trades memory for LRU eviction
//! silently downgrading Signal addresses to `@c.us`).
use wacore::types::byte_roles::{LidHash, PhoneHash};

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use wacore_binary::CompactString;

use crate::cache::Cache;
use crate::cache_config::{CacheConfig, CacheEntryConfig};
use crate::cache_store::TypedCache;
use wacore::types::{LearningSource, LidPnEntry};

mod contact_hash;
use contact_hash::{ContactHashEntry, PictureMappingState, contact_hash_key, pack_contact_hash};
pub(crate) use contact_hash::{PictureHashCandidate, PictureHashMatch, PicturePhoneOwner};

/// Namespaces used in the custom store.
const NS_LID: &str = "lid_pn_by_lid";
const NS_PN: &str = "lid_pn_by_pn";

fn pending_marker_key<'a>(phone: &str, buf: &'a mut [u8; 40]) -> Cow<'a, str> {
    let prefix = b"pending:";
    let total = prefix.len() + phone.len();
    if total > buf.len() {
        return Cow::Owned(format!("pending:{phone}"));
    }
    buf[..prefix.len()].copy_from_slice(prefix);
    buf[prefix.len()..total].copy_from_slice(phone.as_bytes());
    Cow::Borrowed(std::str::from_utf8(&buf[..total]).expect("ASCII prefix and UTF-8 phone"))
}

const STATE_UNPERSISTED: u8 = 0;
const STATE_PERSISTED: u8 = FLAG_PERSISTED;
const STATE_REGISTRY_PENDING: u8 = FLAG_PERSISTED | FLAG_REGISTRY_PENDING;
/// Persisted/registry bits; migration bit outside so transitions keep it.
const STATE_MASK: u8 = FLAG_PERSISTED | FLAG_REGISTRY_PENDING;

/// Durable-pair status on the persisted marker; registry-pending and
/// discovery-migration-pending are separate, coexisting dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PersistedPairState {
    Unpersisted,
    Persisted,
    RegistryPending,
}

impl PersistedPairState {
    fn from_u8(flags: u8) -> Self {
        if flags & FLAG_PERSISTED == 0 {
            Self::Unpersisted
        } else if flags & FLAG_REGISTRY_PENDING != 0 {
            Self::RegistryPending
        } else {
            Self::Persisted
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::Unpersisted => STATE_UNPERSISTED,
            Self::Persisted => STATE_PERSISTED,
            Self::RegistryPending => STATE_REGISTRY_PENDING,
        }
    }
}

/// Registry reconciliation owed after warm-up installs markers.
pub(crate) enum WarmPending<'a> {
    Empty,
    Phones(&'a HashSet<Arc<str>>),
    All,
}

/// Bounded persisted-cache value; shares the entry's LID allocation.
#[derive(Clone)]
struct PersistedValue {
    lid: Arc<str>,
    state: PersistedPairState,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CachedMapping {
    lid: Arc<str>,
    phone_number: Arc<str>,
    created_at: i64,
    learning_source: LearningSource,
    /// Flags byte: persisted, migration-pending and registry-pending are
    /// independent bits (a pair can owe both moves at once); one byte
    /// keeps the entry's padding, pinned by the layout test.
    #[serde(
        default,
        rename = "retired",
        with = "phone_retirement_serde",
        skip_serializing_if = "phone_retirement_serde::active"
    )]
    flags: AtomicU8,
    #[cfg(target_pointer_width = "64")]
    #[serde(skip, default = "CachedMapping::empty_lid_hash")]
    lid_hash: LidHash,
    #[cfg(target_pointer_width = "64")]
    #[serde(skip, default = "CachedMapping::empty_phone_hash")]
    phone_hash: PhoneHash,
}

mod phone_retirement_serde {
    use super::{AtomicU8, FLAG_RETIRED_PHONE_OBSERVATION, Ordering};
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn active(flags: &AtomicU8) -> bool {
        flags.load(Ordering::Acquire) & FLAG_RETIRED_PHONE_OBSERVATION == 0
    }

    pub(super) fn serialize<S: Serializer>(
        flags: &AtomicU8,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_bool(!active(flags))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<AtomicU8, D::Error> {
        let retired = bool::deserialize(deserializer)?;
        Ok(AtomicU8::new(
            u8::from(retired) * FLAG_RETIRED_PHONE_OBSERVATION,
        ))
    }
}

const FLAG_PERSISTED: u8 = 1;
const FLAG_MIGRATION_PENDING: u8 = 2;
const FLAG_REGISTRY_PENDING: u8 = 4;
const FLAG_LIVE_PHONE_OBSERVATION: u8 = 8;
const FLAG_RETIRED_PHONE_OBSERVATION: u8 = 16;

impl CachedMapping {
    #[cfg(target_pointer_width = "64")]
    fn empty_lid_hash() -> LidHash {
        LidHash::from_bytes([0; 3])
    }

    #[cfg(target_pointer_width = "64")]
    fn empty_phone_hash() -> PhoneHash {
        PhoneHash::from_bytes([0; 3])
    }

    fn is_retired_phone_observation(&self) -> bool {
        self.flags.load(Ordering::Acquire) & FLAG_RETIRED_PHONE_OBSERVATION != 0
    }

    fn retire_phone_observation(&self) {
        self.flags
            .fetch_or(FLAG_RETIRED_PHONE_OBSERVATION, Ordering::AcqRel);
    }

    fn is_persisted(&self) -> bool {
        self.flags.load(Ordering::Acquire) & FLAG_PERSISTED != 0
    }

    fn set_persisted(&self, persisted: bool) {
        let _ = self
            .flags
            .try_update(Ordering::AcqRel, Ordering::Acquire, |flags| {
                Some(if persisted {
                    flags | FLAG_PERSISTED
                } else {
                    flags & !FLAG_PERSISTED
                })
            });
    }

    fn is_migration_pending(&self) -> bool {
        self.flags.load(Ordering::Acquire) & FLAG_MIGRATION_PENDING != 0
    }

    fn set_migration_pending(&self, pending: bool) {
        let _ = self
            .flags
            .try_update(Ordering::AcqRel, Ordering::Acquire, |flags| {
                Some(if pending {
                    flags | FLAG_MIGRATION_PENDING
                } else {
                    flags & !FLAG_MIGRATION_PENDING
                })
            });
    }

    fn new(
        entry: LidPnEntry,
        flags: u8,
        previous_lid: Option<&Self>,
        previous_pn: Option<&Self>,
    ) -> Self {
        #[cfg(not(target_pointer_width = "64"))]
        let _ = (previous_lid, previous_pn);
        Self {
            #[cfg(target_pointer_width = "64")]
            lid_hash: previous_lid
                .filter(|previous| {
                    previous.lid_hash != LidHash::from_bytes([0; 3]) && previous.lid == entry.lid
                })
                .map_or_else(
                    || LidHash::from_bytes(wacore::crypto::contact_notification_hash(&entry.lid)),
                    |previous| previous.lid_hash,
                ),
            #[cfg(target_pointer_width = "64")]
            phone_hash: previous_pn
                .filter(|previous| {
                    previous.phone_hash != PhoneHash::from_bytes([0; 3])
                        && previous.phone_number == entry.phone_number
                })
                .map_or_else(
                    || {
                        PhoneHash::from_bytes(wacore::crypto::contact_notification_hash(
                            &entry.phone_number,
                        ))
                    },
                    |previous| previous.phone_hash,
                ),
            lid: entry.lid,
            phone_number: entry.phone_number,
            created_at: entry.created_at,
            learning_source: entry.learning_source,
            flags: AtomicU8::new(flags),
        }
    }

    fn lid_hash_key(&self) -> u32 {
        #[cfg(target_pointer_width = "64")]
        {
            if self.lid_hash != LidHash::from_bytes([0; 3]) {
                pack_contact_hash(self.lid_hash.into_bytes())
            } else {
                contact_hash_key(&self.lid)
            }
        }
        #[cfg(not(target_pointer_width = "64"))]
        {
            contact_hash_key(&self.lid)
        }
    }

    fn phone_hash_key(&self) -> u32 {
        #[cfg(target_pointer_width = "64")]
        {
            if self.phone_hash != PhoneHash::from_bytes([0; 3]) {
                pack_contact_hash(self.phone_hash.into_bytes())
            } else {
                contact_hash_key(&self.phone_number)
            }
        }
        #[cfg(not(target_pointer_width = "64"))]
        {
            contact_hash_key(&self.phone_number)
        }
    }

    fn to_entry(&self) -> LidPnEntry {
        LidPnEntry::with_timestamp(
            self.lid.clone(),
            self.phone_number.clone(),
            self.created_at,
            self.learning_source,
        )
    }
}

impl wacore::stats::HeapSize for CachedMapping {
    fn heap_bytes(&self) -> usize {
        self.lid.len() + self.phone_number.len()
    }
}

pub(crate) async fn yield_once() {
    let mut yielded = false;
    std::future::poll_fn(|cx| {
        if yielded {
            std::task::Poll::Ready(())
        } else {
            yielded = true;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    })
    .await;
}

/// Bidirectional LID/phone-number cache, like WA Web's `LidPnCache`.
pub struct LidPnCache {
    /// LID -> Entry; shared allocations store each identifier once.
    lid_to_entry: TypedCache<Arc<str>, Arc<CachedMapping>>,
    /// Phone number -> Entry mapping (stores the most recent LID for that PN)
    pn_to_entry: TypedCache<Arc<str>, Arc<CachedMapping>>,
    /// Serializes mapping writers; reads remain lock-free.
    mutation: async_lock::Mutex<()>,
    #[cfg(test)]
    mutation_waiters: std::sync::atomic::AtomicUsize,
    // Startup provenance and picture ownership are allocated on demand.
    mapping_aux: std::sync::Mutex<Option<Box<MappingAux>>>,
    /// Bit 0: startup finished; bits 1..: direction-write seqlock (no retained cost).
    startup_and_generation: portable_atomic::AtomicU32,
    pub(crate) identity_continuity: wacore::store::signal_cache::IdentityContinuity,
    /// Device-topology tracker, recorded at the write chokepoint.
    topology: std::sync::OnceLock<Arc<crate::client::device_topology::DeviceTopology>>,
    contact_hash_to_lid: Cache<u32, ContactHashEntry>,
    device_recovery_config: CacheEntryConfig,
    /// PN -> durably persisted pair plus registry status, in-memory.
    persisted: Option<Cache<Arc<str>, PersistedValue>>,
}

/// What [`LidPnCache::memory_stats`] reports: one figure per internal map.
#[derive(Debug, Clone, Copy, Default)]
pub struct LidPnMemory {
    /// LID → entry, charged with the entry payloads.
    pub lid: wacore::stats::CollectionStats,
    /// PN → entry; bytes cover only entries the LID map no longer shares.
    pub pn: wacore::stats::CollectionStats,
    /// Contact hash index, including an upper bound on alias bytes when maps can evict.
    pub contact_hash: wacore::stats::CollectionStats,
    /// Persisted pairs and any separate marker table bytes.
    pub persisted: wacore::stats::CollectionStats,
}

/// Proof that LID/PN mapping mutations are serialized. A guard that
/// changed a direction bumps the cache generation on drop, after the
/// write is visible, so a reader can validate a pair it read earlier
/// without rereading the cache under this lock.
pub(crate) struct LidPnMutationGuard<'a> {
    _guard: async_lock::MutexGuard<'a, ()>,
    generation: &'a portable_atomic::AtomicU32,
    cache: &'a LidPnCache,
    dirty: AtomicBool,
}
impl<'a> LidPnMutationGuard<'a> {
    fn new(
        guard: async_lock::MutexGuard<'a, ()>,
        generation: &'a portable_atomic::AtomicU32,
        cache: &'a LidPnCache,
    ) -> Self {
        Self {
            _guard: guard,
            generation,
            cache,
            dirty: AtomicBool::new(false),
        }
    }
    pub(crate) fn mark_write(&self) {
        // Seqlock: odd while direction rows are in flight, even once
        // visible, so optimistic readers can exclude active writers.
        if !self.dirty.swap(true, Ordering::AcqRel) {
            self.generation.fetch_add(2, Ordering::AcqRel);
        }
    }
    pub(crate) fn mark_visible(&self) {
        if self.dirty.swap(false, Ordering::AcqRel) {
            self.generation.fetch_add(2, Ordering::AcqRel);
            self.cache.notify_mapping_visible();
        }
    }
}
impl Drop for LidPnMutationGuard<'_> {
    fn drop(&mut self) {
        if self.dirty.load(Ordering::Acquire) {
            self.generation.fetch_add(2, Ordering::AcqRel);
            self.cache.notify_mapping_visible();
        }
    }
}

#[derive(Default)]
struct StartupWrites {
    lids: HashMap<Arc<str>, Arc<CachedMapping>>,
    phones: HashMap<Arc<str>, Arc<CachedMapping>>,
}

#[derive(Default)]
struct MappingAux {
    startup: Option<Box<StartupWrites>>,
    picture: Option<Arc<PictureMappingState>>,
    unresolved_device_phones: Option<Arc<Cache<u32, Arc<str>>>>,
}

pub(crate) struct LidPnWarmUpGuard<'a>(&'a LidPnCache);

impl Drop for LidPnWarmUpGuard<'_> {
    fn drop(&mut self) {
        drop(self.0.take_startup_writes());
    }
}

fn same_entry(left: &CachedMapping, right: &CachedMapping) -> bool {
    left.lid == right.lid
        && left.phone_number == right.phone_number
        && left.created_at == right.created_at
        && left.learning_source == right.learning_source
}

enum MappingWrite {
    Live,
    RestoreOwner,
    RestoreObservation,
    RestoreReverse,
    Replay,
    WarmUp {
        preserve_lid: bool,
        live_pn_created_at: Option<i64>,
        owner: bool,
    },
}

impl Default for LidPnCache {
    fn default() -> Self {
        Self::new()
    }
}

impl LidPnCache {
    /// Create a new empty cache with default settings (no time-based expiry,
    /// effectively unbounded — matches `WAWebLidPnCache`).
    pub fn new() -> Self {
        Self::with_config(&CacheConfig::default().lid_pn_cache, None)
    }

    /// Create a cache with custom configuration; `store` backs both maps
    /// when present, otherwise they are in-process.
    pub fn with_config(
        config: &CacheEntryConfig,
        store: Option<Arc<dyn wacore::store::CacheStore>>,
    ) -> Self {
        // Eviction and external writers can change resolution without add().
        // Historical sends cannot prove alias continuity in those configurations.
        let identity_continuity =
            if store.is_none() && config.timeout.is_none() && config.capacity == u64::MAX {
                wacore::store::signal_cache::IdentityContinuity::default()
            } else {
                wacore::store::signal_cache::IdentityContinuity::unavailable()
            };
        match store {
            Some(s) => Self {
                lid_to_entry: TypedCache::from_store(s.clone(), NS_LID, config.timeout),
                pn_to_entry: TypedCache::from_store(s, NS_PN, config.timeout),
                mutation: async_lock::Mutex::new(()),
                #[cfg(test)]
                mutation_waiters: std::sync::atomic::AtomicUsize::new(0),
                mapping_aux: std::sync::Mutex::new(None),
                startup_and_generation: portable_atomic::AtomicU32::new(0),
                identity_continuity,
                // Always in-memory: tracks per-process persist state, never the
                // mapping itself, so it must not go through the shared store.
                persisted: Some(config.build_with_tti()),
                contact_hash_to_lid: config.build_with_tti(),
                device_recovery_config: config.clone(),
                topology: std::sync::OnceLock::new(),
            },
            None => Self {
                lid_to_entry: TypedCache::from_local(config.build_with_tti()),
                pn_to_entry: TypedCache::from_local(config.build_with_tti()),
                mutation: async_lock::Mutex::new(()),
                #[cfg(test)]
                mutation_waiters: std::sync::atomic::AtomicUsize::new(0),
                mapping_aux: std::sync::Mutex::new(None),
                startup_and_generation: portable_atomic::AtomicU32::new(0),
                identity_continuity,
                persisted: (config.timeout.is_some() || config.capacity != u64::MAX)
                    .then(|| config.build_with_tti()),
                contact_hash_to_lid: config.build_with_tti(),
                device_recovery_config: config.clone(),
                topology: std::sync::OnceLock::new(),
            },
        }
    }

    pub(crate) fn with_config_on(
        config: &CacheEntryConfig,
        store: Option<Arc<dyn wacore::store::CacheStore>>,
        runtime: &Arc<dyn wacore::runtime::Runtime>,
    ) -> Self {
        let mut this = Self::with_config(config, store);
        this.lid_to_entry = this.lid_to_entry.on_runtime(runtime);
        this.pn_to_entry = this.pn_to_entry.on_runtime(runtime);
        this.persisted = this.persisted.map(|cache| cache.on_runtime(runtime));
        this.contact_hash_to_lid = this.contact_hash_to_lid.on_runtime(runtime);
        this
    }

    /// Releases transient startup provenance on success, read error, or cancellation.
    pub(crate) fn warm_up_guard(&self) -> LidPnWarmUpGuard<'_> {
        LidPnWarmUpGuard(self)
    }

    /// Attach the device-topology tracker; earlier writes are not scoped.
    pub(crate) fn attach_topology(
        &self,
        topology: Arc<crate::client::device_topology::DeviceTopology>,
    ) {
        let _ = self.topology.set(topology);
    }

    pub(crate) async fn lock_mutation(&self) -> LidPnMutationGuard<'_> {
        // RAII so a cancelled wait still decrements the test counter.
        #[cfg(test)]
        struct Waiter<'a>(&'a std::sync::atomic::AtomicUsize);
        #[cfg(test)]
        impl Drop for Waiter<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }
        #[cfg(test)]
        let _waiter = {
            self.mutation_waiters.fetch_add(1, Ordering::AcqRel);
            Waiter(&self.mutation_waiters)
        };
        let guard = self.mutation.lock().await;
        self.mutation_guard(guard)
    }

    #[cfg(test)]
    pub(crate) fn mutation_waiters_for_tests(&self) -> usize {
        self.mutation_waiters.load(Ordering::Acquire)
    }

    /// Identity-continuity write generation: a coarse hint only, bumped
    /// before directions are visible and constant when continuity is
    /// unavailable; freshness comes from re-resolving mappings.
    pub(crate) fn mapping_generation(&self) -> u64 {
        self.identity_continuity.write_generation()
    }
    /// Direction-write seqlock: odd while rows land, even once visible.
    pub(crate) fn mutation_generation(&self) -> u64 {
        u64::from(self.startup_and_generation.load(Ordering::Acquire) >> 1)
    }
    fn startup_finished(&self) -> bool {
        self.startup_and_generation.load(Ordering::Acquire) & 1 == 1
    }

    pub(crate) fn try_lock_mutation(&self) -> Option<LidPnMutationGuard<'_>> {
        self.mutation
            .try_lock()
            .map(|guard| self.mutation_guard(guard))
    }

    #[cfg(test)]
    pub(crate) fn startup_finished_for_tests(&self) -> bool {
        self.startup_finished()
    }

    #[cfg(test)]
    pub(crate) async fn evict_reverse_for_tests(&self, lid: &str) {
        let guard = self.lock_mutation().await;
        guard.mark_write();
        let _change = self.identity_continuity.changing([lid]);
        self.lid_to_entry.invalidate(lid).await;
    }

    #[cfg(test)]
    pub(crate) async fn evict_forward_for_tests(&self, pn: &str) {
        let guard = self.lock_mutation().await;
        guard.mark_write();
        let _change = self.identity_continuity.changing([pn]);
        self.pn_to_entry.invalidate(pn).await;
    }

    /// Test-only clones of the backing custom stores, one per direction map.
    #[cfg(test)]
    pub(crate) fn custom_stores_for_tests(&self) -> Vec<Arc<dyn wacore::store::CacheStore>> {
        [
            self.lid_to_entry.custom_store_for_tests(),
            self.pn_to_entry.custom_store_for_tests(),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// Entry counts plus estimated retained bytes per map (bytes `0` for a
    /// custom store). The shared `Arc<CachedMapping>` payload is attributed
    /// to the LID map so every entry is counted exactly once.
    #[inline(never)]
    pub async fn memory_stats(&self) -> LidPnMemory {
        use wacore::stats::HeapSize;
        // Dedup by heap address as `usize`, not `*const CachedMapping`: a raw-pointer
        // set is `!Send`, and held across the two `.await`s below it would make
        // `Client::memory_report()` `!Send` (unusable off a single thread). The cast
        // is a plain address on every target (`CachedMapping: Sized` → thin pointer).
        let mut lid_ptrs: HashSet<usize> = HashSet::new();
        let mut lid = self
            .lid_to_entry
            .memory_stats(|_, v| {
                lid_ptrs.insert(Arc::as_ptr(v) as usize);
                v.heap_bytes()
            })
            .await;
        lid.bytes += self.identity_continuity.estimated_heap_bytes() as u64;
        let mut inline_persisted = 0;
        let pn = self
            .pn_to_entry
            .memory_stats(|_, v| {
                inline_persisted += u64::from(v.is_persisted());
                if lid_ptrs.contains(&(Arc::as_ptr(v) as usize)) {
                    0
                } else {
                    v.heap_bytes()
                }
            })
            .await;
        let contact_hash = self.contact_hash_stats().await;
        let persisted = match &self.persisted {
            // Persisted markers share the entry's strings, but
            // migration-pending markers allocate their own prefixed
            // key and LID value; charge those payloads here.
            Some(cache) => {
                cache
                    .memory_stats(|key, value| {
                        if key.starts_with("pending:") {
                            key.len() + value.lid.len()
                        } else {
                            0
                        }
                    })
                    .await
            }
            None => wacore::stats::CollectionStats::new(inline_persisted, 0),
        };
        LidPnMemory {
            lid,
            pn,
            contact_hash,
            persisted,
        }
    }

    /// Sweep entries past the configured idle timeout (a no-op for the
    /// default, unbounded configuration, and for store-backed maps). Driven by
    /// [`Client::run_cache_maintenance`].
    ///
    /// [`Client::run_cache_maintenance`]: crate::client::Client::run_cache_maintenance
    pub async fn run_pending_tasks(&self) {
        self.lid_to_entry.run_pending_tasks().await;
        self.pn_to_entry.run_pending_tasks().await;
        self.contact_hash_to_lid.run_pending_tasks().await;
        if let Some(cache) = &self.persisted {
            cache.run_pending_tasks().await;
        }
    }

    pub(crate) fn is_unbounded_local(&self) -> bool {
        // Only non-expiring local maps keep persistence in the mapping itself.
        self.persisted.is_none()
    }

    /// Get the current LID for a phone number.
    ///
    /// Returns the LID user part if a mapping exists, None otherwise.
    /// The cache holds `Arc<CachedMapping>`; return the LID user as an (inline for
    /// typical ~15-digit LIDs) `CompactString` instead of deep-cloning a `String`.
    pub async fn get_current_lid(&self, phone: &str) -> Option<CompactString> {
        self.pn_to_entry
            .get(phone)
            .await
            .filter(|entry| !entry.is_retired_phone_observation())
            .map(|e| CompactString::from(&*e.lid))
    }

    /// Current LID, whether the pair is durably persisted, and
    /// whether any owed work is still pending. Pending covers the
    /// registry move and the discovery migration apart from each
    /// other, so the send path can resume either one without
    /// rewriting a durable mapping.
    pub(crate) async fn get_current_lid_and_persisted(
        &self,
        phone: &str,
    ) -> Option<(CompactString, bool, bool)> {
        let entry = self
            .pn_to_entry
            .get(phone)
            .await
            .filter(|entry| !entry.is_retired_phone_observation())?;
        let (persisted, value_pending) = match &self.persisted {
            Some(cache) => cache.get(phone).await.map_or((false, false), |stored| {
                let matches = stored.lid.as_ref() == &*entry.lid;
                (
                    matches && stored.state != PersistedPairState::Unpersisted,
                    matches && stored.state == PersistedPairState::RegistryPending,
                )
            }),
            None => (
                entry.is_persisted(),
                PersistedPairState::from_u8(entry.flags.load(Ordering::Acquire))
                    == PersistedPairState::RegistryPending,
            ),
        };
        let pending = value_pending
            || entry.is_migration_pending()
            || self.migration_pending_marker(phone, &entry.lid).await;
        Some((CompactString::from(&*entry.lid), persisted, pending))
    }

    /// Mark whether `phone -> lid`'s discovery migration is still
    /// pending. No-op when the cached pair has moved on.
    pub(crate) async fn set_migration_pending(&self, phone: &str, lid: &str, pending: bool) {
        if let Some(entry) = self.pn_to_entry.get(phone).await
            && &*entry.lid == lid
        {
            entry.set_migration_pending(pending);
        }
        // Mirror into process-local state when a separate marker
        // cache exists: with a custom store each read decodes a
        // fresh entry whose flag is cleared, so the entry flag
        // alone would forget unfinished migration. The marker
        // rides the persisted-marker cache under a prefixed key
        // (phone numbers are digits, so it cannot collide).
        if let Some(cache) = &self.persisted {
            let mut buf = [0; 40];
            let key = pending_marker_key(phone, &mut buf);
            if pending {
                cache
                    .insert(
                        Arc::from(key.as_ref()),
                        PersistedValue {
                            lid: Arc::from(lid),
                            state: PersistedPairState::RegistryPending,
                        },
                    )
                    .await;
            } else if cache
                .get(&*key)
                .await
                .is_some_and(|stored| stored.lid.as_ref() == lid)
            {
                cache.invalidate(&*key).await;
            }
        }
    }

    async fn migration_pending_marker(&self, phone: &str, lid: &str) -> bool {
        match &self.persisted {
            Some(cache) => {
                let mut buf = [0; 40];
                let key = pending_marker_key(phone, &mut buf);
                cache
                    .get(key.as_ref())
                    .await
                    .is_some_and(|stored| stored.lid.as_ref() == lid)
            }
            None => false,
        }
    }

    pub(crate) async fn has_pending_discovery_migration(&self, phone: &str, lid: &str) -> bool {
        self.pn_to_entry
            .get(phone)
            .await
            .is_some_and(|entry| &*entry.lid == lid && entry.is_migration_pending())
            || self.migration_pending_marker(phone, lid).await
    }

    /// Skip re-recording only when durably persisted AND resolvable both
    /// ways, so the reverse lookup (no backend fallback) never goes cold.
    pub(crate) async fn can_skip_relearn(&self, phone: &str, lid: &str) -> bool {
        self.can_skip_mapping_learn(phone, lid, false).await
    }

    pub(crate) async fn can_skip_mapping_learn(
        &self,
        phone: &str,
        lid: &str,
        fresh_authority: bool,
    ) -> bool {
        let is_current = |entry: &CachedMapping| {
            entry.lid.as_ref() == lid
                && !entry.is_retired_phone_observation()
                && !(fresh_authority
                    && super::is_ranked_historical_alias(entry.learning_source, entry.created_at))
        };
        let (persisted, pending) = match &self.persisted {
            Some(cache) => {
                let state = cache
                    .get(phone)
                    .await
                    .filter(|value| value.lid.as_ref() == lid)
                    .map(|value| value.state);
                let forward = state.is_some_and(|state| state != PersistedPairState::Unpersisted)
                    && self
                        .pn_to_entry
                        .get(phone)
                        .await
                        .is_some_and(|entry| is_current(&entry));
                (forward, state == Some(PersistedPairState::RegistryPending))
            }
            None => match self.pn_to_entry.get(phone).await {
                Some(entry) if is_current(&entry) => {
                    let state = PersistedPairState::from_u8(entry.flags.load(Ordering::Acquire));
                    (
                        state != PersistedPairState::Unpersisted,
                        state == PersistedPairState::RegistryPending,
                    )
                }
                _ => (false, false),
            },
        };
        persisted
            && !pending
            && !self.has_pending_discovery_migration(phone, lid).await
            && self
                .lid_to_entry
                .get(lid)
                .await
                .is_some_and(|entry| &*entry.phone_number == phone)
    }

    /// Get the phone number for a LID.
    ///
    /// Returns the phone number user part if a mapping exists, None otherwise.
    pub async fn get_phone_number(&self, lid: &str) -> Option<String> {
        self.lid_to_entry
            .get(lid)
            .await
            .map(|e| e.phone_number.to_string())
    }

    pub(crate) async fn get_phone_number_compact(&self, lid: &str) -> Option<CompactString> {
        self.lid_to_entry
            .get(lid)
            .await
            .map(|entry| CompactString::from(entry.phone_number.as_ref()))
    }

    /// The phone number for `lid` only when reciprocal in one snapshot: a
    /// stale reverse row must not convert. Optimistic seqlock validation
    /// keeps cache reads outside the mutation mutex (callback deadlock).
    pub(crate) async fn reciprocal_phone_number(&self, lid: &str) -> Option<CompactString> {
        loop {
            let generation = self.mutation_generation();
            if !generation.is_multiple_of(2) {
                yield_once().await;
                continue;
            }
            let pn = self.get_phone_number_compact(lid).await;
            let reciprocal = match &pn {
                Some(pn) => self.get_current_lid(pn).await.as_deref() == Some(lid),
                None => false,
            };
            if self.mutation_generation() == generation {
                return pn.filter(|_| reciprocal);
            }
        }
    }

    /// Whether mapping reads reach a host `CacheStore` callback.
    pub(crate) fn has_custom_store(&self) -> bool {
        self.lid_to_entry.is_custom() || self.pn_to_entry.is_custom()
    }

    /// [`Self::reciprocal_phone_number`] without host callbacks: a custom
    /// store's `get` runs embedder code, so callers holding session locks
    /// must not reach it; they get `None` and leave the companion unkeyed.
    pub(crate) async fn reciprocal_phone_number_local(&self, lid: &str) -> Option<CompactString> {
        if self.has_custom_store() {
            return None;
        }
        self.reciprocal_phone_number(lid).await
    }

    /// Whether either local direction now names a different counterpart
    /// for the pair. Eviction (`None`) is not movement; a custom store
    /// cannot be read under session locks, so it reports no movement.
    pub(crate) async fn pair_moved_local(&self, lid: &str, phone: &str) -> bool {
        if self.has_custom_store() {
            return false;
        }
        self.reciprocal_phone_number(lid)
            .await
            .is_some_and(|current| current != phone)
            || self
                .reciprocal_lid(phone)
                .await
                .is_some_and(|current| current != lid)
    }

    /// The LID for `phone` only when the pair is reciprocal in one snapshot.
    /// Mirror of [`Self::reciprocal_phone_number`].
    pub(crate) async fn reciprocal_lid(&self, phone: &str) -> Option<CompactString> {
        loop {
            let generation = self.mutation_generation();
            if !generation.is_multiple_of(2) {
                yield_once().await;
                continue;
            }
            let lid = self.get_current_lid(phone).await;
            let reciprocal = match &lid {
                Some(lid) => self.get_phone_number_compact(lid).await.as_deref() == Some(phone),
                None => false,
            };
            if self.mutation_generation() == generation {
                return lid.filter(|_| reciprocal);
            }
        }
    }

    /// Get the full entry for a LID.
    pub async fn get_entry_by_lid(&self, lid: &str) -> Option<LidPnEntry> {
        self.lid_to_entry.get(lid).await.map(|e| e.to_entry())
    }

    /// Get the full entry for a phone number.
    pub async fn get_entry_by_phone(&self, phone: &str) -> Option<LidPnEntry> {
        self.pn_to_entry
            .get(phone)
            .await
            .filter(|entry| !entry.is_retired_phone_observation())
            .map(|entry| entry.to_entry())
    }

    pub(crate) async fn phone_routing_evidence(
        &self,
        phone: &str,
    ) -> (Option<LidPnEntry>, Option<(Arc<str>, i64)>) {
        match self.pn_to_entry.get(phone).await {
            Some(entry) if entry.is_retired_phone_observation() => {
                (None, Some((entry.lid.clone(), entry.created_at)))
            }
            Some(entry) => (Some(entry.to_entry()), None),
            None => (None, self.retired_phone_route(phone).await),
        }
    }

    pub(crate) async fn get_entry(&self, user: &str, is_lid: bool) -> Option<LidPnEntry> {
        if is_lid {
            self.get_entry_by_lid(user).await
        } else {
            self.get_entry_by_phone(user).await
        }
    }

    /// The write behind [`add_guarded`](Self::add_guarded). `record_topology`
    /// is `false` only for the startup warm-up, which records the whole batch
    /// as one scoped change instead of one lock round trip per entry. Scoped,
    /// not global: the warm-up task runs concurrently with the first live
    /// refreshes, and a global change would restart every one of them.
    async fn add_guarded_impl(
        &self,
        entry: &LidPnEntry,
        guard: &LidPnMutationGuard<'_>,
        write: MappingWrite,
    ) {
        let live = matches!(write, MappingWrite::Live);
        let replay = matches!(write, MappingWrite::Replay);
        let hydration = matches!(
            write,
            MappingWrite::RestoreOwner
                | MappingWrite::RestoreObservation
                | MappingWrite::RestoreReverse
        );
        let (write_lid, live_pn_created_at, record_topology) = match write {
            MappingWrite::Live
            | MappingWrite::RestoreOwner
            | MappingWrite::RestoreObservation
            | MappingWrite::RestoreReverse
            | MappingWrite::Replay => (true, None, true),
            MappingWrite::WarmUp {
                preserve_lid,
                live_pn_created_at,
                ..
            } => (!preserve_lid, live_pn_created_at, false),
        };
        let previous_pn = self.pn_to_entry.get(&*entry.phone_number).await;
        let durable_owner = matches!(
            write,
            MappingWrite::RestoreOwner | MappingWrite::WarmUp { owner: true, .. }
        );
        let directed = live && super::is_live_phone_authority(entry.learning_source);
        if previous_pn.as_ref().is_some_and(|previous| {
            previous.lid == entry.lid
                && previous.is_retired_phone_observation()
                && !(durable_owner && entry.created_at > previous.created_at)
        }) && !directed
        {
            return;
        }
        let previous_lid = self.lid_to_entry.get(&*entry.lid).await;
        // A live PN row wins a tie until a newer snapshot row supersedes it.
        let prefer_live_pn = previous_pn
            .as_ref()
            .is_some_and(|previous| live_pn_created_at == Some(previous.created_at));
        // A protected pair supplies metadata when repairing its missing counterpart.
        let entry = if !write_lid
            && let Some(existing) = &previous_lid
            && existing.phone_number == entry.phone_number
            && existing.created_at >= entry.created_at
        {
            Cow::Owned(existing.to_entry())
        } else if prefer_live_pn
            && let Some(existing) = &previous_pn
            && existing.lid == entry.lid
            && existing.created_at >= entry.created_at
        {
            Cow::Owned(existing.to_entry())
        } else {
            Cow::Borrowed(entry)
        };
        let ranked_alias =
            super::is_ranked_historical_alias(entry.learning_source, entry.created_at);
        let reverse_only = match write {
            MappingWrite::WarmUp { owner, .. } => !owner,
            MappingWrite::RestoreReverse => true,
            MappingWrite::Live
            | MappingWrite::Replay
            | MappingWrite::RestoreOwner
            | MappingWrite::RestoreObservation => false,
        };
        let should_update_pn = !reverse_only
            && ((entry.created_at != 0 && !ranked_alias)
                || !self.retained_phone_owner_conflicts(&entry.lid, &entry.phone_number))
            && match &previous_pn {
                Some(existing) => {
                    existing.is_retired_phone_observation()
                        || existing.created_at < entry.created_at
                        || (existing.created_at == entry.created_at && !prefer_live_pn)
                }
                None => true,
            };
        let reverse_changed = write_lid
            && previous_lid
                .as_ref()
                .is_none_or(|existing| existing.phone_number != entry.phone_number);
        let forward_changed = should_update_pn
            && previous_pn
                .as_ref()
                .is_none_or(|existing| existing.lid != entry.lid);
        let mapping_changed = reverse_changed || forward_changed;
        if mapping_changed {
            guard.mark_write();
        }
        // A durable marker belongs to the current reciprocal pair. Rebinding
        // either direction must revoke it before publishing the new cache row,
        // otherwise a concurrent relearn could return before its backend ACK.
        if forward_changed
            || (reverse_changed && self.is_persisted(&entry.phone_number, &entry.lid).await)
        {
            self.invalidate_persisted(&entry.phone_number, previous_pn.as_deref())
                .await;
        }
        if reverse_changed
            && let Some(previous) = &previous_lid
            && self.is_persisted(&previous.phone_number, &entry.lid).await
        {
            let phone = &previous.phone_number;
            let owner = self.pn_to_entry.get(&**phone).await;
            self.invalidate_persisted(phone, owner.as_deref()).await;
        }
        let aliases = [
            Some(&*entry.lid),
            Some(&*entry.phone_number),
            previous_pn.as_ref().map(|previous| &*previous.lid),
            previous_lid
                .as_ref()
                .map(|previous| &*previous.phone_number),
        ];
        let _identity_change = mapping_changed.then(|| {
            self.identity_continuity
                .changing(aliases.into_iter().flatten())
        });
        let track_startup = record_topology && !self.startup_finished();
        let confirm_authority = directed
            && previous_pn
                .as_ref()
                .and_then(|previous| previous.picture_correction_time())
                .is_none_or(|at| at < entry.created_at);
        let refresh_hash = mapping_changed || confirm_authority || !self.is_unbounded_local();
        let picture_alias = (live || replay) && refresh_hash;
        // One shared copy of the entry; the keys clone the entry's own
        // Arc<str> allocations, so each identifier lives once per mapping.
        let mut lid_published = false;
        let mut pn_published = false;
        if write_lid || should_update_pn {
            let carried_flags = previous_pn.as_ref().map_or(STATE_UNPERSISTED, |previous| {
                if mapping_changed || (should_update_pn && previous.is_retired_phone_observation())
                {
                    STATE_UNPERSISTED
                } else {
                    previous.flags.load(Ordering::Acquire)
                }
            });
            let flags = if live {
                carried_flags | FLAG_LIVE_PHONE_OBSERVATION
            } else {
                carried_flags
            };
            let shared = match (&previous_lid, &previous_pn) {
                (Some(lid), Some(phone))
                    if !mapping_changed
                        && !confirm_authority
                        && !phone.is_retired_phone_observation()
                        && Arc::ptr_eq(lid, phone)
                        && phone.lid == entry.lid
                        && phone.phone_number == entry.phone_number
                        && phone.created_at == entry.created_at
                        && phone.learning_source == entry.learning_source =>
                {
                    Arc::clone(phone)
                }
                _ => Arc::new(CachedMapping::new(
                    entry.as_ref().clone(),
                    flags,
                    previous_lid.as_deref(),
                    previous_pn.as_deref(),
                )),
            };
            lid_published = write_lid
                && self
                    .lid_to_entry
                    .try_insert(shared.lid.clone(), Arc::clone(&shared))
                    .await
                    .is_ok();
            if lid_published {
                if directed || durable_owner {
                    self.retire_contact_phone_hash(&shared, previous_lid.as_deref())
                        .await;
                }
                if track_startup {
                    self.track_startup_write(|writes| {
                        writes
                            .lids
                            .insert(Arc::clone(&shared.lid), Arc::clone(&shared));
                    });
                }
                if refresh_hash {
                    self.publish_contact_hash(&shared, true, picture_alias)
                        .await;
                }
            }
            pn_published = should_update_pn
                && self
                    .pn_to_entry
                    .try_insert(shared.phone_number.clone(), Arc::clone(&shared))
                    .await
                    .is_ok();
            if pn_published {
                if refresh_hash {
                    if hydration {
                        self.remember_hydrated_phone(&shared).await;
                    } else {
                        self.publish_contact_hash(&shared, false, picture_alias && lid_published)
                            .await;
                    }
                }
                if track_startup {
                    self.track_startup_write(|writes| {
                        writes
                            .phones
                            .insert(Arc::clone(&shared.phone_number), Arc::clone(&shared));
                    });
                }
            }
        }

        // Custom stores may survive this process; their winning entries still
        // need the always-local hash index rebuilt, without rewriting either map.
        if !record_topology {
            self.restore_warm_hashes(
                &entry,
                previous_lid.filter(|_| !lid_published),
                previous_pn.filter(|_| !pn_published),
            )
            .await;
        }

        // Re-adding the already-known pair changes nothing, so it must
        // not invalidate in-flight snapshots either (same gate as the
        // identity-continuity change above).
        if record_topology
            && mapping_changed
            && let Some(topology) = self.topology.get()
        {
            topology.record([&*entry.lid, &*entry.phone_number]);
        }
        guard.mark_visible();
    }

    /// Whether this process has durably persisted exactly `phone -> lid`.
    /// Pair-keyed so a remap, or a stale detached write marking late, never
    /// reports a newer un-persisted LID as persisted. Clones no payload.
    pub(crate) async fn is_persisted(&self, phone: &str, lid: &str) -> bool {
        self.persisted_pair_state(phone, lid).await != PersistedPairState::Unpersisted
    }

    /// Durable-pair status for exactly `phone -> lid`. Pair-keyed so a
    /// remap, or a stale detached write marking late, never reports a
    /// newer un-persisted LID as persisted. Clones no payload.
    pub(crate) async fn persisted_pair_state(&self, phone: &str, lid: &str) -> PersistedPairState {
        match &self.persisted {
            Some(cache) => cache
                .get(phone)
                .await
                .filter(|value| value.lid.as_ref() == lid)
                .map_or(PersistedPairState::Unpersisted, |value| value.state),
            None => self
                .pn_to_entry
                .get(phone)
                .await
                .filter(|entry| &*entry.lid == lid)
                .map_or(PersistedPairState::Unpersisted, |entry| {
                    PersistedPairState::from_u8(entry.flags.load(Ordering::Acquire))
                }),
        }
    }

    async fn invalidate_persisted(&self, phone: &str, current: Option<&CachedMapping>) {
        if let Some(cache) = &self.persisted {
            cache.invalidate(phone).await;
        } else if let Some(current) = current {
            current.set_persisted(false);
        }
    }

    /// Change the status of the current pair under the mapping guard.
    /// A superseded pair cannot gain or lose pending status through stale work.
    pub(crate) async fn transition_persisted_pair_state_guarded(
        &self,
        _guard: &LidPnMutationGuard<'_>,
        phone: &str,
        lid: &str,
        from: PersistedPairState,
        to: PersistedPairState,
    ) {
        match &self.persisted {
            Some(cache) => {
                if let Some(value) = cache.get(phone).await
                    && value.lid.as_ref() == lid
                    && value.state == from
                {
                    cache
                        .insert(
                            Arc::from(phone),
                            PersistedValue {
                                lid: value.lid.clone(),
                                state: to,
                            },
                        )
                        .await;
                }
            }
            None => {
                if let Some(entry) = self.pn_to_entry.get(phone).await
                    && &*entry.lid == lid
                {
                    let from_mask = from.to_u8();
                    let to_mask = to.to_u8();
                    let _ = entry
                        .flags
                        .try_update(Ordering::AcqRel, Ordering::Acquire, |flags| {
                            (flags & STATE_MASK == from_mask)
                                .then_some((flags & !STATE_MASK) | to_mask)
                        });
                }
            }
        }
    }

    pub(crate) async fn mark_persisted(&self, phone: &Arc<str>, lid: &Arc<str>) {
        if let Some(cache) = &self.persisted {
            // Re-persisting a pending pair keeps its pending status
            // until the registry move confirms.
            let pending = cache.get(&**phone).await.is_some_and(|value| {
                value.lid.as_ref() == lid.as_ref()
                    && value.state == PersistedPairState::RegistryPending
            });
            if !pending {
                cache
                    .insert(
                        Arc::clone(phone),
                        PersistedValue {
                            lid: Arc::clone(lid),
                            state: PersistedPairState::Persisted,
                        },
                    )
                    .await;
            }
        } else if let Some(entry) = self.pn_to_entry.get(&**phone).await
            && &entry.lid == lid
        {
            entry.set_persisted(true);
        }
    }

    /// Warm up the cache with entries from persistent storage.
    ///
    /// This should be called during client initialization to populate
    /// the cache from the database. Initial bootstrap preserves locally written
    /// LID directions and prefers live PN entries on equal timestamps. Newer PN
    /// timestamps still win. Local hashes are rebuilt from the winning entries.
    #[cfg(any(test, feature = "bench-harness"))]
    pub async fn warm_up(&self, entries: impl IntoIterator<Item = LidPnEntry>) {
        self.warm_up_impl(
            entries.into_iter().map(|entry| (entry, true)),
            WarmPending::Empty,
        )
        .await;
    }

    pub(crate) async fn warm_up_impl(
        &self,
        entries: impl IntoIterator<Item = (LidPnEntry, bool)>,
        pending: WarmPending<'_>,
    ) {
        let mut saw_entry = false;
        let guard = self.lock_mutation().await;
        let topology = self.topology.get();
        let mut touched = topology.map(|_| crate::client::member_index::MemberIndex::builder(0));

        // Validate only this instance's startup writes, not every stored row.
        // Best-effort failures can leave an occupied but stale predecessor.
        // Freeze protection before publication so snapshot timestamp ordering
        // cannot mistake a bootstrap insertion for a successful live write.
        let writes = self.take_startup_writes().unwrap_or_default();
        let mut live_lids = HashSet::with_capacity(writes.lids.len());
        for (lid, written) in writes.lids {
            if self
                .lid_to_entry
                .get(&*lid)
                .await
                .is_some_and(|cached| same_entry(&cached, &written))
            {
                live_lids.insert(lid);
            }
        }
        let mut live_phones = HashMap::with_capacity(writes.phones.len());
        for (phone, written) in writes.phones {
            if self
                .pn_to_entry
                .get(&*phone)
                .await
                .is_some_and(|cached| same_entry(&cached, &written))
            {
                live_phones.insert(phone, written.created_at);
            }
        }

        for (entry, owner) in entries {
            let preserve_lid = live_lids.contains(&entry.lid)
                || self.retained_phone_conflicts(&entry.lid, &entry.phone_number);
            let write = MappingWrite::WarmUp {
                preserve_lid,
                live_pn_created_at: live_phones.get(&entry.phone_number).copied(),
                owner,
            };
            self.add_guarded_impl(&entry, &guard, write).await;
            if let Some(touched) = &mut touched {
                touched.insert(&entry.lid);
                touched.insert(&entry.phone_number);
            }
            // Local, non-evicting storage just installed this LID under the
            // mutation guard. mark_persisted checks the PN winner itself.
            // Protected LIDs and other stores still need both directions checked.
            if (owner && !preserve_lid && self.is_unbounded_local())
                || (self
                    .pn_to_entry
                    .get(&*entry.phone_number)
                    .await
                    .is_some_and(|current| current.lid == entry.lid)
                    && self
                        .lid_to_entry
                        .get(&*entry.lid)
                        .await
                        .is_some_and(|current| current.phone_number == entry.phone_number))
            {
                self.mark_persisted(&entry.phone_number, &entry.lid).await;
                if matches!(pending, WarmPending::All)
                    || matches!(&pending, WarmPending::Phones(phones) if phones.contains(&entry.phone_number))
                {
                    self.transition_persisted_pair_state_guarded(
                        &guard,
                        &entry.phone_number,
                        &entry.lid,
                        PersistedPairState::Persisted,
                        PersistedPairState::RegistryPending,
                    )
                    .await;
                }
            }
            saw_entry = true;
        }
        // One record for the batch; see `add_guarded_impl`. A batch wider
        // than the log's bound overflows it, which poisons every memo once,
        // exactly what per-entry records would have done. An empty batch
        // changed nothing and records nothing: a generation bump with no
        // users would still send every memo through a restamp.
        if saw_entry && let (Some(topology), Some(touched)) = (topology, touched) {
            topology.record_index(touched.build());
        }
    }

    /// Clear all entries from the cache.
    ///
    /// Awaits the actual clear operation on custom backends (unlike
    /// `invalidate_all` which is fire-and-forget).
    #[cfg_attr(not(any(test, feature = "bench-harness")), allow(dead_code))]
    pub async fn clear(&self) {
        let guard = self.lock_mutation().await;
        guard.mark_write();
        let _identity_change = self.identity_continuity.changing([]);
        self.lid_to_entry.clear().await;
        self.pn_to_entry.clear().await;
        if let Some(cache) = &self.persisted {
            cache.clear().await;
        }
        self.contact_hash_to_lid.clear().await;
        if let Some(phones) = self.unresolved_device_phones() {
            phones.clear().await;
        }
        if let Some(state) = self.picture_state_if_initialized() {
            state.witnesses.clear();
        }
        if let Some(topology) = self.topology.get() {
            topology.record_global();
        }
    }

    /// Get the number of LID entries in the cache.
    #[cfg_attr(not(any(test, feature = "bench-harness")), allow(dead_code))]
    pub async fn lid_count(&self) -> u64 {
        self.lid_to_entry.run_pending_tasks().await;
        self.lid_to_entry.entry_count()
    }

    /// Get the number of phone number entries in the cache.
    #[cfg_attr(not(any(test, feature = "bench-harness")), allow(dead_code))]
    pub async fn pn_count(&self) -> u64 {
        self.pn_to_entry.run_pending_tasks().await;
        self.pn_to_entry.entry_count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn evictable_alias_cache_cannot_authorize_historical_sends() {
        for config in [
            CacheEntryConfig::new(None, 1),
            CacheEntryConfig::new(Some(std::time::Duration::from_secs(60)), u64::MAX),
        ] {
            let cache = LidPnCache::with_config(&config, None);
            assert_eq!(cache.identity_continuity.snapshot(), None);
        }
        assert!(LidPnCache::new().identity_continuity.snapshot().is_some());
    }

    #[tokio::test]
    async fn alias_journal_records_both_ends_of_replaced_mappings() {
        let cache = LidPnCache::new();
        let original = LidPnEntry::new("100000000000001", "15550000001", LearningSource::Usync);
        cache.add(&original).await;
        let sent = cache.identity_continuity.snapshot();
        let mut replacement = original.clone();
        replacement.lid = "100000000000002".into();
        cache.add(&replacement).await;
        replacement.phone_number = "15550000002".into();
        cache.add(&replacement).await;
        for user in [
            "100000000000001",
            "100000000000002",
            "15550000001",
            "15550000002",
        ] {
            assert!(!cache.identity_continuity.unchanged_for(sent, [user]));
        }
        assert!(
            cache
                .identity_continuity
                .unchanged_for(sent, ["15550000003"])
        );
    }

    #[tokio::test]
    async fn mapping_generation_bumps_only_on_direction_changes() {
        let cache = LidPnCache::new();
        let entry = LidPnEntry::new("100000000000001", "15550000001", LearningSource::Usync);
        let before = cache.mapping_generation();
        cache.add(&entry).await;
        let after_add = cache.mapping_generation();
        assert_ne!(after_add, before, "new mapping bumps the generation");
        cache.add(&entry).await;
        assert_eq!(
            cache.mapping_generation(),
            after_add,
            "re-adding the same pair changes no direction"
        );
        cache.clear().await;
        assert_ne!(
            cache.mapping_generation(),
            after_add,
            "clear bumps the generation"
        );
    }

    #[tokio::test]
    async fn test_basic_operations() {
        let cache = LidPnCache::new();

        // Initially empty
        assert!(cache.get_current_lid("559980000001").await.is_none());
        assert!(cache.get_phone_number("100000012345678").await.is_none());

        // Add a mapping
        let entry = LidPnEntry::new(
            "100000012345678".to_string(),
            "559980000001".to_string(),
            LearningSource::Usync,
        );
        cache.add(&entry).await;

        // Should be retrievable both ways
        assert_eq!(
            cache.get_current_lid("559980000001").await.as_deref(),
            Some("100000012345678")
        );
        assert_eq!(
            cache.get_phone_number("100000012345678").await,
            Some("559980000001".to_string())
        );
    }

    #[tokio::test]
    async fn test_timestamp_conflict_resolution() {
        let cache = LidPnCache::new();

        // Add old mapping
        let old_entry = LidPnEntry::with_timestamp(
            "100000012345678".to_string(),
            "559980000001".to_string(),
            1000,
            LearningSource::Other,
        );
        cache.add(&old_entry).await;

        assert_eq!(
            cache.get_current_lid("559980000001").await.as_deref(),
            Some("100000012345678")
        );

        // Add newer mapping for same phone (different LID)
        let new_entry = LidPnEntry::with_timestamp(
            "100000087654321".to_string(),
            "559980000001".to_string(),
            2000,
            LearningSource::Usync,
        );
        cache.add(&new_entry).await;

        // Should return the newer LID for PN lookup
        assert_eq!(
            cache.get_current_lid("559980000001").await.as_deref(),
            Some("100000087654321")
        );

        // Both LIDs should still be in the LID -> Entry map
        assert_eq!(
            cache.get_phone_number("100000012345678").await,
            Some("559980000001".to_string())
        );
        assert_eq!(
            cache.get_phone_number("100000087654321").await,
            Some("559980000001".to_string())
        );
    }

    #[tokio::test]
    async fn test_older_entry_does_not_override() {
        let cache = LidPnCache::new();

        // Add new mapping first
        let new_entry = LidPnEntry::with_timestamp(
            "100000087654321".to_string(),
            "559980000001".to_string(),
            2000,
            LearningSource::Usync,
        );
        cache.add(&new_entry).await;

        // Try to add older mapping
        let old_entry = LidPnEntry::with_timestamp(
            "100000012345678".to_string(),
            "559980000001".to_string(),
            1000,
            LearningSource::Other,
        );
        cache.add(&old_entry).await;

        // PN -> LID should still return the newer one
        assert_eq!(
            cache.get_current_lid("559980000001").await.as_deref(),
            Some("100000087654321")
        );

        // The number's contact hash follows the same winner, or a device
        // update naming that number would refresh the superseded LID.
        let phone_hash = wacore::crypto::contact_notification_hash("559980000001");
        assert_eq!(
            cache.lid_for_contact_hash(phone_hash).await.as_deref(),
            Some("100000087654321")
        );
        // Each LID still resolves to itself: the loser is a real contact too.
        for lid in ["100000087654321", "100000012345678"] {
            assert_eq!(
                cache
                    .lid_for_contact_hash(wacore::crypto::contact_notification_hash(lid))
                    .await
                    .as_deref(),
                Some(lid)
            );
        }
    }

    #[tokio::test]
    async fn test_warm_up() {
        let cache = LidPnCache::new();

        let entries = vec![
            LidPnEntry::with_timestamp(
                "lid1".to_string(),
                "pn1".to_string(),
                1,
                LearningSource::Other,
            ),
            LidPnEntry::with_timestamp(
                "lid2".to_string(),
                "pn2".to_string(),
                2,
                LearningSource::Usync,
            ),
            LidPnEntry::with_timestamp(
                "lid3".to_string(),
                "pn3".to_string(),
                3,
                LearningSource::PeerPnMessage,
            ),
        ];

        cache.warm_up(entries).await;

        assert_eq!(cache.lid_count().await, 3);
        assert_eq!(cache.pn_count().await, 3);

        assert_eq!(cache.get_current_lid("pn1").await.as_deref(), Some("lid1"));
        assert_eq!(cache.get_current_lid("pn2").await.as_deref(), Some("lid2"));
        assert_eq!(cache.get_current_lid("pn3").await.as_deref(), Some("lid3"));
        assert!(cache.can_skip_relearn("pn1", "lid1").await);
        assert!(cache.can_skip_relearn("pn2", "lid2").await);
        assert!(cache.can_skip_relearn("pn3", "lid3").await);
    }

    #[tokio::test]
    async fn reciprocal_lookups_reject_stale_reverse_rows() {
        let cache = LidPnCache::new();
        cache
            .add(&LidPnEntry::with_timestamp(
                "lid-old".to_string(),
                "pn1".to_string(),
                1,
                LearningSource::Usync,
            ))
            .await;
        assert_eq!(
            cache.reciprocal_phone_number("lid-old").await.as_deref(),
            Some("pn1")
        );
        assert_eq!(
            cache.reciprocal_lid("pn1").await.as_deref(),
            Some("lid-old")
        );

        cache
            .add(&LidPnEntry::with_timestamp(
                "lid-new".to_string(),
                "pn1".to_string(),
                2,
                LearningSource::Usync,
            ))
            .await;
        // The PN now resolves forward to lid-new, so the surviving lid-old
        // reverse row is stale and must not convert.
        assert_eq!(cache.reciprocal_phone_number("lid-old").await, None);
        assert_eq!(
            cache.reciprocal_phone_number("lid-new").await.as_deref(),
            Some("pn1")
        );
        assert_eq!(
            cache.reciprocal_lid("pn1").await.as_deref(),
            Some("lid-new")
        );
        assert_eq!(cache.reciprocal_lid("pn-unknown").await, None);
    }

    #[tokio::test]
    async fn warm_up_preserves_cached_mappings_and_metadata() {
        for (stored_lid, stored_pn, stored_at) in [
            ("lid1", "old_pn", 20),
            ("old_lid", "pn1", 10),
            ("lid1", "pn1", 10),
        ] {
            let cache = LidPnCache::new();
            let live = LidPnEntry::with_timestamp("lid1", "pn1", 10, LearningSource::Usync);
            cache.add(&live).await;
            // Reverse mappings keep the live write; PN mappings keep it on a
            // timestamp tie. A strictly newer PN row is covered separately.
            cache
                .warm_up([LidPnEntry::with_timestamp(
                    stored_lid,
                    stored_pn,
                    stored_at,
                    LearningSource::Other,
                )])
                .await;
            for entry in [
                cache.get_entry_by_lid("lid1").await.unwrap(),
                cache.get_entry_by_phone("pn1").await.unwrap(),
            ] {
                assert_eq!(entry.lid, live.lid);
                assert_eq!(entry.phone_number, live.phone_number);
                assert_eq!(entry.created_at, live.created_at);
                assert_eq!(entry.learning_source, live.learning_source);
            }
            assert_eq!(
                cache.can_skip_relearn("pn1", "lid1").await,
                stored_lid == "lid1" && stored_pn == "pn1"
            );
            assert!(!cache.is_persisted("old_pn", "lid1").await);
            assert!(!cache.can_skip_relearn("old_pn", "lid1").await);
            if stored_lid != "lid1" {
                assert_eq!(
                    cache.get_phone_number(stored_lid).await.as_deref(),
                    Some(stored_pn)
                );
            }
        }
    }

    #[derive(Default)]
    pub(super) struct SharedCacheStore {
        entries: std::sync::Mutex<HashMap<(String, String), Vec<u8>>>,
        pub(super) fail_namespace: std::sync::Mutex<Option<&'static str>>,
    }

    #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl wacore::store::CacheStore for SharedCacheStore {
        async fn get(
            &self,
            namespace: &str,
            key: &str,
        ) -> crate::cache_store::CacheResult<Option<Vec<u8>>> {
            Ok(self
                .entries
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
            if self
                .fail_namespace
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|blocked| *blocked == namespace || *blocked == "*")
            {
                return Err(std::io::Error::other("synthetic cache write failure").into());
            }
            self.entries
                .lock()
                .unwrap()
                .insert((namespace.into(), key.into()), value.into());
            Ok(())
        }

        async fn delete(&self, namespace: &str, key: &str) -> crate::cache_store::CacheResult<()> {
            self.entries
                .lock()
                .unwrap()
                .remove(&(namespace.into(), key.into()));
            Ok(())
        }

        async fn clear(&self, namespace: &str) -> crate::cache_store::CacheResult<()> {
            self.entries
                .lock()
                .unwrap()
                .retain(|(stored, _), _| stored != namespace);
            Ok(())
        }
    }

    #[tokio::test]
    async fn warm_up_restores_custom_store_hashes_and_historical_lids() {
        let store = Arc::new(SharedCacheStore::default());
        let config = CacheConfig::default().lid_pn_cache;
        let live = LidPnEntry::with_timestamp("new_lid", "pn1", 10, LearningSource::Usync);
        let first = LidPnCache::with_config(&config, Some(store.clone()));
        first.add(&live).await;
        drop(first);

        let restarted = LidPnCache::with_config(&config, Some(store));
        let hash = wacore::crypto::contact_notification_hash;
        assert!(restarted.lid_for_contact_hash(hash("pn1")).await.is_none());
        restarted
            .warm_up([LidPnEntry::with_timestamp(
                "old_lid",
                "pn1",
                1,
                LearningSource::Other,
            )])
            .await;
        assert_eq!(
            restarted.get_current_lid("pn1").await.as_deref(),
            Some("new_lid")
        );
        assert_eq!(
            restarted.get_phone_number("old_lid").await.as_deref(),
            Some("pn1")
        );
        for (user, expected_lid) in [
            ("pn1", "new_lid"),
            ("new_lid", "new_lid"),
            ("old_lid", "old_lid"),
        ] {
            assert_eq!(
                restarted.lid_for_contact_hash(hash(user)).await.as_deref(),
                Some(expected_lid)
            );
        }
        let cached = restarted.get_entry_by_lid("new_lid").await.unwrap();
        assert_eq!(cached.created_at, live.created_at);
        assert_eq!(cached.learning_source, live.learning_source);
        assert!(!restarted.can_skip_relearn("pn1", "new_lid").await);
    }

    #[tokio::test]
    async fn warm_up_heals_either_missing_custom_store_direction() {
        use wacore::store::CacheStore;

        for (namespace, key) in [(NS_LID, "lid1"), (NS_PN, "pn1")] {
            let store = Arc::new(SharedCacheStore::default());
            let config = CacheConfig::default().lid_pn_cache;
            let live = LidPnEntry::with_timestamp("lid1", "pn1", 10, LearningSource::Usync);
            let first = LidPnCache::with_config(&config, Some(store.clone()));
            first.add(&live).await;
            // Model a previous best-effort write reaching only one direction.
            store.delete(namespace, key).await.unwrap();
            drop(first);
            let restarted = LidPnCache::with_config(&config, Some(store));
            restarted
                .warm_up([LidPnEntry::with_timestamp(
                    "lid1",
                    "pn1",
                    1,
                    LearningSource::Other,
                )])
                .await;
            let by_lid = restarted.get_entry_by_lid("lid1").await.unwrap();
            let by_phone = restarted.get_entry_by_phone("pn1").await.unwrap();
            for entry in [&by_lid, &by_phone] {
                assert_eq!(entry.lid, live.lid);
                assert_eq!(entry.phone_number, live.phone_number);
            }
            // A fresh instance restores the durable reverse row. The PN side
            // retains a surviving newer timestamp, or loads storage if missing.
            assert_eq!(by_lid.created_at, 1);
            assert_eq!(by_lid.learning_source, LearningSource::Other);
            assert_eq!(
                by_phone.created_at,
                if namespace == NS_LID { 10 } else { 1 }
            );
            assert_eq!(
                by_phone.learning_source,
                if namespace == NS_LID {
                    LearningSource::Usync
                } else {
                    LearningSource::Other
                }
            );
            for user in ["lid1", "pn1"] {
                assert_eq!(
                    restarted
                        .lid_for_contact_hash(wacore::crypto::contact_notification_hash(user))
                        .await
                        .as_deref(),
                    Some("lid1")
                );
            }
            assert!(restarted.can_skip_relearn("pn1", "lid1").await);
        }
    }

    #[tokio::test]
    async fn startup_provenance_releases_entries_after_completion_or_early_exit() {
        for complete in [false, true] {
            let store = Arc::new(SharedCacheStore::default());
            let cache = LidPnCache::with_config(&CacheConfig::default().lid_pn_cache, Some(store));
            assert!(cache.mapping_aux.lock().unwrap().is_none());
            let entry = LidPnEntry::with_timestamp("lid1", "pn1", 10, LearningSource::Usync);
            cache.add(&entry).await;
            // The custom store keeps bytes and the hash index shares the
            // identifiers. Only startup provenance owns this mapping object.
            let observed = Arc::downgrade(
                &cache
                    .mapping_aux
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .startup
                    .as_ref()
                    .unwrap()
                    .phones["pn1"],
            );
            drop(entry);
            assert!(observed.upgrade().is_some());
            if complete {
                cache
                    .warm_up([LidPnEntry::with_timestamp(
                        "lid1",
                        "pn1",
                        1,
                        LearningSource::Other,
                    )])
                    .await;
            } else {
                let scope = cache.warm_up_guard();
                drop(scope);
            }
            assert!(observed.upgrade().is_none());

            // Model a writer that passed the outer fast-path check before the
            // warm-up completed, then acquired the provenance lock afterwards.
            cache.track_startup_write(|_| panic!("finished startup must reject late writers"));
            assert!(
                cache
                    .mapping_aux
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .startup
                    .is_none()
            );

            let later = LidPnEntry::with_timestamp("lid2", "pn2", 20, LearningSource::Usync);
            cache.add(&later).await;
            assert!(
                cache
                    .mapping_aux
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .startup
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn warm_up_repairs_occupied_stale_custom_store_directions() {
        for namespace in [NS_PN, NS_LID] {
            for restart in [true, false] {
                let store = Arc::new(SharedCacheStore::default());
                let config = CacheConfig::default().lid_pn_cache;
                let (old, durable) = if namespace == NS_PN {
                    (
                        LidPnEntry::with_timestamp("old_lid", "pn1", 1, LearningSource::Other),
                        LidPnEntry::with_timestamp("new_lid", "pn1", 2, LearningSource::Usync),
                    )
                } else {
                    (
                        LidPnEntry::with_timestamp("lid1", "old_pn", 1, LearningSource::Other),
                        LidPnEntry::with_timestamp("lid1", "pn1", 2, LearningSource::Usync),
                    )
                };
                let cache = LidPnCache::with_config(&config, Some(store.clone()));
                cache.add(&old).await;
                *store.fail_namespace.lock().unwrap() = Some(namespace);
                cache.add(&durable).await;
                *store.fail_namespace.lock().unwrap() = None;
                if namespace == NS_PN {
                    assert_eq!(
                        cache.get_current_lid("pn1").await.as_deref(),
                        Some("old_lid")
                    );
                } else {
                    assert_eq!(
                        cache.get_phone_number("lid1").await.as_deref(),
                        Some("old_pn")
                    );
                }
                let cache = if restart {
                    drop(cache);
                    LidPnCache::with_config(&config, Some(store))
                } else {
                    cache
                };
                cache.warm_up([durable.clone()]).await;
                for entry in [
                    cache.get_entry_by_lid(&durable.lid).await.unwrap(),
                    cache
                        .get_entry_by_phone(&durable.phone_number)
                        .await
                        .unwrap(),
                ] {
                    assert_eq!(entry.lid, durable.lid);
                    assert_eq!(entry.phone_number, durable.phone_number);
                    assert_eq!(entry.created_at, durable.created_at);
                    assert_eq!(entry.learning_source, durable.learning_source);
                }
                for user in [&*durable.lid, &*durable.phone_number] {
                    assert_eq!(
                        cache
                            .lid_for_contact_hash(wacore::crypto::contact_notification_hash(user))
                            .await
                            .as_deref(),
                        Some(&*durable.lid)
                    );
                }
                assert!(
                    cache
                        .can_skip_relearn(&durable.phone_number, &durable.lid)
                        .await
                );
            }
        }
    }

    #[tokio::test]
    async fn warm_up_pn_timestamps_are_independent_of_startup_order() {
        for (source, live_at, stored_at, winner) in [
            (LearningSource::MigrationSyncOld, 0, 20, "stored_lid"),
            (LearningSource::BlocklistInactive, 0, 20, "stored_lid"),
            (LearningSource::Usync, 10, 20, "stored_lid"),
            (LearningSource::Usync, 10, 10, "live_lid"),
            (LearningSource::Usync, 20, 10, "live_lid"),
            (LearningSource::BlocklistInactive, 0, 0, "live_lid"),
        ] {
            for delayed in [false, true] {
                let cache = LidPnCache::new();
                let live = LidPnEntry::with_timestamp("live_lid", "pn1", live_at, source);
                let stored = LidPnEntry::with_timestamp(
                    "stored_lid",
                    "pn1",
                    stored_at,
                    LearningSource::Other,
                );
                if delayed {
                    cache.add(&live).await;
                    cache.warm_up([stored.clone()]).await;
                } else {
                    cache.warm_up([stored.clone()]).await;
                    cache.add(&live).await;
                }
                let expected = if winner == "live_lid" { &live } else { &stored };
                let current = cache.get_entry_by_phone("pn1").await.unwrap();
                assert_eq!(
                    &*current.lid, winner,
                    "source={source:?}, delayed={delayed}"
                );
                assert_eq!(current.phone_number, expected.phone_number);
                assert_eq!(current.created_at, expected.created_at);
                assert_eq!(current.learning_source, expected.learning_source);
                for lid in ["live_lid", "stored_lid"] {
                    assert_eq!(cache.get_phone_number(lid).await.as_deref(), Some("pn1"));
                }
            }
        }
    }

    #[tokio::test]
    async fn warm_up_newer_pn_metadata_survives_live_reverse_protection() {
        for other_at in [15, 20] {
            let live = LidPnEntry::with_timestamp("lid1", "pn1", 10, LearningSource::Usync);
            let newer = LidPnEntry::with_timestamp("lid1", "pn1", 20, LearningSource::Other);
            let other = LidPnEntry::with_timestamp("lid2", "pn1", other_at, LearningSource::Other);
            for entries in [
                [newer.clone(), other.clone()],
                [other.clone(), newer.clone()],
            ] {
                let expected = if other_at == 20 {
                    entries.last().unwrap()
                } else {
                    &newer
                };
                let cache = LidPnCache::new();
                cache.add(&live).await;
                cache.warm_up(entries.clone()).await;
                let current = cache.get_entry_by_phone("pn1").await.unwrap();
                assert_eq!(current.lid, expected.lid);
                assert_eq!(current.phone_number, expected.phone_number);
                assert_eq!(current.created_at, expected.created_at);
                assert_eq!(current.learning_source, expected.learning_source);
                let reverse = cache.get_entry_by_lid("lid1").await.unwrap();
                assert_eq!(reverse.phone_number, live.phone_number);
                assert_eq!(reverse.created_at, live.created_at);
                assert_eq!(reverse.learning_source, live.learning_source);
            }
        }
    }

    #[tokio::test]
    async fn warm_up_keeps_snapshot_timestamp_ordering_in_both_input_orders() {
        let old = LidPnEntry::with_timestamp("old_lid", "pn1", 1, LearningSource::Other);
        let latest = LidPnEntry::with_timestamp("new_lid", "pn1", 2, LearningSource::Usync);
        for entries in [[old.clone(), latest.clone()], [latest.clone(), old.clone()]] {
            let cache = LidPnCache::new();
            cache.warm_up(entries).await;
            assert_eq!(
                cache.get_current_lid("pn1").await.as_deref(),
                Some("new_lid")
            );
            assert_eq!(
                cache.get_phone_number("old_lid").await.as_deref(),
                Some("pn1")
            );
            assert_eq!(
                cache.get_phone_number("new_lid").await.as_deref(),
                Some("pn1")
            );
            assert!(cache.can_skip_relearn("pn1", "new_lid").await);
        }
    }

    #[tokio::test]
    async fn warm_up_only_marks_reciprocal_winners_after_rebinding() {
        let cache = LidPnCache::new();
        let row =
            |lid, phone, at| LidPnEntry::with_timestamp(lid, phone, at, LearningSource::Usync);
        cache
            .warm_up([
                row("first", "old", 1),
                row("first", "new", 2),
                row("second", "new", 3),
                row("older", "new", 1),
            ])
            .await;
        assert!(!cache.is_persisted("old", "first").await);
        assert!(!cache.is_persisted("new", "first").await);
        assert!(!cache.is_persisted("new", "older").await);
        assert!(cache.can_skip_relearn("new", "second").await);
        assert_eq!(cache.memory_stats().await.persisted.entries, 1);
    }

    /// The startup warm-up races the first live refreshes, so it must record
    /// the batch as a scoped change: a refresh of a user it did not touch
    /// keeps its result, one of a user it did recomputes.
    #[tokio::test]
    async fn warm_up_records_a_scoped_change() {
        let cache = LidPnCache::new();
        let topology = crate::client::device_topology::DeviceTopology::new();
        cache.attach_topology(Arc::clone(&topology));
        let before = topology.current();
        cache.warm_up(std::iter::empty()).await;
        assert_eq!(topology.current(), before);

        cache
            .warm_up([LidPnEntry::with_timestamp(
                "lid1".to_string(),
                "pn1".to_string(),
                1,
                LearningSource::Other,
            )])
            .await;

        assert_eq!(topology.current(), before + 1);
        use crate::client::member_index::MemberIndex;
        let members = |user: &str| MemberIndex::from_users([user]);
        assert!(topology.unchanged_for(before, &members("unrelated")));
        assert!(!topology.unchanged_for(before, &members("pn1")));
        assert!(!topology.unchanged_for(before, &members("lid1")));
    }

    #[tokio::test]
    async fn test_clear() {
        let cache = LidPnCache::new();

        let entry = LidPnEntry::new(
            "100000012345678".to_string(),
            "559980000001".to_string(),
            LearningSource::Usync,
        );
        cache.add(&entry).await;

        assert_eq!(cache.lid_count().await, 1);
        assert_eq!(cache.pn_count().await, 1);

        cache.clear().await;
        assert_eq!(cache.lid_count().await, 0);
        assert_eq!(cache.pn_count().await, 0);
        assert!(cache.get_current_lid("559980000001").await.is_none());
    }

    #[tokio::test]
    async fn pending_marker_lookup_handles_both_sides_of_the_stack_limit() {
        let cache = LidPnCache::with_config(&CacheEntryConfig::new(None, 8), None);
        let lid = "100000000000001";
        for len in [15, 32, 33] {
            let phone = "1".repeat(len);
            let mut buf = [0; 40];
            let key = pending_marker_key(&phone, &mut buf);
            assert_eq!(matches!(key, Cow::Borrowed(_)), len <= 32);
            assert_eq!(key, format!("pending:{phone}"));
            cache.set_migration_pending(&phone, lid, true).await;
            cache
                .set_migration_pending(&phone, "100000000000002", false)
                .await;
            assert!(cache.migration_pending_marker(&phone, lid).await);
            assert!(
                !cache
                    .migration_pending_marker(&phone, "100000000000002")
                    .await
            );
            cache.set_migration_pending(&phone, lid, false).await;
            assert!(!cache.migration_pending_marker(&phone, lid).await);
        }
    }

    #[tokio::test]
    async fn persisted_marker_is_pair_specific() {
        let cache = LidPnCache::new();
        let pn = "559980000099";
        let (lid_a, lid_b) = ("100000000000001", "100000000000002");
        cache
            .add(&LidPnEntry::new(lid_a, pn, LearningSource::Usync))
            .await;
        assert!(!cache.is_persisted(pn, lid_a).await);
        cache
            .mark_persisted(&Arc::from(pn), &Arc::from(lid_a))
            .await;
        assert!(cache.is_persisted(pn, lid_a).await);
        // A remap to a new LID is not persisted (even a stale mark of the old
        // LID never satisfies the new pair), so it re-persists.
        assert!(!cache.is_persisted(pn, lid_b).await);
    }

    /// The bounded persisted cache carries the same typed pair
    /// status as the inline marker, including re-persist retention.
    #[tokio::test]
    async fn persisted_pair_state_bounded_pending_lifecycle() {
        let config = CacheEntryConfig::new(Some(std::time::Duration::from_secs(60)), u64::MAX);
        let cache = LidPnCache::with_config(&config, None);
        assert!(cache.persisted.is_some());
        let pn = "559980000098";
        let lid = "100000000000009";
        cache
            .add(&LidPnEntry::new(lid, pn, LearningSource::Usync))
            .await;
        assert_eq!(
            cache.persisted_pair_state(pn, lid).await,
            PersistedPairState::Unpersisted
        );
        cache.mark_persisted(&Arc::from(pn), &Arc::from(lid)).await;
        assert_eq!(
            cache.persisted_pair_state(pn, lid).await,
            PersistedPairState::Persisted
        );
        {
            let guard = cache.lock_mutation().await;
            cache
                .transition_persisted_pair_state_guarded(
                    &guard,
                    pn,
                    lid,
                    PersistedPairState::Persisted,
                    PersistedPairState::RegistryPending,
                )
                .await;
        }
        assert_eq!(
            cache.persisted_pair_state(pn, lid).await,
            PersistedPairState::RegistryPending
        );
        cache.mark_persisted(&Arc::from(pn), &Arc::from(lid)).await;
        assert_eq!(
            cache.persisted_pair_state(pn, lid).await,
            PersistedPairState::RegistryPending,
            "re-persisting keeps pending status until confirmed"
        );
        {
            let guard = cache.lock_mutation().await;
            cache
                .transition_persisted_pair_state_guarded(
                    &guard,
                    pn,
                    lid,
                    PersistedPairState::RegistryPending,
                    PersistedPairState::Persisted,
                )
                .await;
        }
        assert_eq!(
            cache.persisted_pair_state(pn, lid).await,
            PersistedPairState::Persisted
        );
        assert_eq!(cache.memory_stats().await.persisted.entries, 1);
    }

    async fn assert_registry_and_migration_pending_are_independent(cache: &LidPnCache) {
        let pn = "559980000097";
        let lid = "100000000000097";
        cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                pn,
                1,
                LearningSource::Usync,
            ))
            .await;
        cache.set_migration_pending(pn, lid, true).await;
        cache.mark_persisted(&Arc::from(pn), &Arc::from(lid)).await;
        assert_eq!(
            cache.persisted_pair_state(pn, lid).await,
            PersistedPairState::Persisted,
            "migration pending must not masquerade as registry pending"
        );
        async fn pending_now(cache: &LidPnCache, pn: &str) -> bool {
            cache
                .get_current_lid_and_persisted(pn)
                .await
                .expect("the pair is cached")
                .2
        }
        assert!(cache.is_persisted(pn, lid).await);
        assert!(pending_now(cache, pn).await);
        assert!(!cache.can_skip_relearn(pn, lid).await);
        {
            let guard = cache.lock_mutation().await;
            cache
                .transition_persisted_pair_state_guarded(
                    &guard,
                    pn,
                    lid,
                    PersistedPairState::Persisted,
                    PersistedPairState::RegistryPending,
                )
                .await;
        }
        assert_eq!(
            cache.persisted_pair_state(pn, lid).await,
            PersistedPairState::RegistryPending
        );
        {
            let guard = cache.lock_mutation().await;
            cache
                .transition_persisted_pair_state_guarded(
                    &guard,
                    pn,
                    lid,
                    PersistedPairState::RegistryPending,
                    PersistedPairState::Persisted,
                )
                .await;
        }
        assert_eq!(
            cache.persisted_pair_state(pn, lid).await,
            PersistedPairState::Persisted
        );
        assert!(
            pending_now(cache, pn).await,
            "registry completion must not clear migration pending"
        );
        assert!(!cache.can_skip_relearn(pn, lid).await);
        cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                pn,
                2,
                LearningSource::Usync,
            ))
            .await;
        assert!(
            pending_now(cache, pn).await,
            "a same pair relearn keeps migration pending"
        );
        cache.set_migration_pending(pn, lid, false).await;
        assert!(!pending_now(cache, pn).await);
        assert!(cache.can_skip_relearn(pn, lid).await);
        {
            let guard = cache.lock_mutation().await;
            cache
                .transition_persisted_pair_state_guarded(
                    &guard,
                    pn,
                    lid,
                    PersistedPairState::Persisted,
                    PersistedPairState::RegistryPending,
                )
                .await;
        }
        assert!(
            pending_now(cache, pn).await,
            "registry pending alone stays pending"
        );
        assert!(!cache.can_skip_relearn(pn, lid).await);
    }

    #[tokio::test]
    async fn registry_completion_preserves_migration_pending_inline() {
        assert_registry_and_migration_pending_are_independent(&LidPnCache::new()).await;
    }

    #[tokio::test]
    async fn registry_completion_preserves_migration_pending_in_custom_store() {
        let store = Arc::new(SharedCacheStore::default());
        let cache = LidPnCache::with_config(&CacheConfig::default().lid_pn_cache, Some(store));
        assert!(cache.persisted.is_some());
        assert_registry_and_migration_pending_are_independent(&cache).await;
    }

    #[tokio::test]
    async fn identical_pair_reuses_the_shared_mapping() {
        let cache = LidPnCache::new();
        let mut entry = LidPnEntry::with_timestamp("lid1", "pn1", 1, LearningSource::Usync);
        cache.add(&entry).await;
        let original = cache.pn_to_entry.get("pn1").await.unwrap();

        cache.add(&entry).await;
        let phone = cache.pn_to_entry.get("pn1").await.unwrap();
        let lid = cache.lid_to_entry.get("lid1").await.unwrap();
        assert!(Arc::ptr_eq(&original, &phone));
        assert!(Arc::ptr_eq(&original, &lid));

        entry.created_at = 2;
        cache.add(&entry).await;
        let refreshed = cache.pn_to_entry.get("pn1").await.unwrap();
        assert!(!Arc::ptr_eq(&original, &refreshed));
        assert_eq!(refreshed.created_at, 2);
    }

    #[tokio::test]
    async fn inline_marker_survives_same_pair_metadata_refresh() {
        let cache = LidPnCache::new();
        let mut entry = LidPnEntry::with_timestamp("lid1", "pn1", 1, LearningSource::Usync);
        cache.warm_up([entry.clone()]).await;
        entry.created_at = 2;
        cache.add(&entry).await;
        assert!(cache.can_skip_relearn("pn1", "lid1").await);
        let stats = cache.memory_stats().await;
        assert_eq!(stats.persisted.entries, 1);
        assert_eq!(stats.persisted.bytes, 0);
    }

    #[test]
    fn cached_mapping_fits_existing_entry_layout() {
        assert_eq!(size_of::<CachedMapping>(), size_of::<LidPnEntry>());
    }

    #[test]
    fn cached_mapping_preserves_external_store_representation() {
        let entry = LidPnEntry::with_timestamp("lid1", "pn1", 1, LearningSource::Usync);
        let bytes = serde_json::to_vec(&entry).unwrap();
        let cached: CachedMapping = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            cached.lid_hash_key(),
            pack_contact_hash(wacore::crypto::contact_notification_hash(&entry.lid))
        );
        assert_eq!(
            cached.phone_hash_key(),
            pack_contact_hash(wacore::crypto::contact_notification_hash(
                &entry.phone_number
            ))
        );
        assert!(!cached.is_persisted());
        cached.set_persisted(true);
        assert_eq!(serde_json::to_vec(&cached).unwrap(), bytes);
    }

    #[tokio::test]
    async fn rebinding_revokes_old_durable_pair_before_reclaim() {
        let cache = LidPnCache::new();
        let lid = "100000000000001";
        let old = "559980000099";
        let new = "559980000098";
        for (phone, timestamp) in [(old, 1), (new, 2), (old, 3)] {
            cache
                .add(&LidPnEntry::with_timestamp(
                    lid.to_string(),
                    phone.to_string(),
                    timestamp,
                    LearningSource::Usync,
                ))
                .await;
            assert!(!cache.can_skip_relearn(phone, lid).await);
            if timestamp < 3 {
                cache
                    .mark_persisted(&Arc::from(phone), &Arc::from(lid))
                    .await;
            }
        }
        assert!(!cache.is_persisted(new, lid).await);
        assert!(!cache.is_persisted(old, lid).await);
    }

    #[tokio::test]
    async fn skip_requires_both_cache_directions() {
        let cache = LidPnCache::new();
        let (pn, lid) = ("559980000099", "100000000000001");
        cache
            .add(&LidPnEntry::new(
                lid.to_string(),
                pn.to_string(),
                LearningSource::PeerPnMessage,
            ))
            .await;
        cache.mark_persisted(&Arc::from(pn), &Arc::from(lid)).await;
        assert!(cache.can_skip_relearn(pn, lid).await);

        // Evict the reverse (LID -> PN) entry: the fast path must stop skipping
        // so the next live message re-warms it (get_phone_number has no fallback).
        cache.lid_to_entry.invalidate(lid).await;
        assert!(
            !cache.can_skip_relearn(pn, lid).await,
            "skip must require the reverse map, not just PN -> LID"
        );
    }

    #[tokio::test]
    async fn unbounded_table_resolves_all_four_indexes() {
        let cache = LidPnCache::new();
        let entry = LidPnEntry::with_timestamp(
            "100000012345678".to_string(),
            "559980000001".to_string(),
            1000,
            LearningSource::Usync,
        );
        cache.add(&entry).await;
        cache.mark_persisted(&entry.phone_number, &entry.lid).await;

        assert_eq!(
            cache.get_current_lid("559980000001").await.as_deref(),
            Some("100000012345678")
        );
        assert_eq!(
            cache.get_phone_number("100000012345678").await.as_deref(),
            Some("559980000001")
        );
        for user in ["100000012345678", "559980000001"] {
            let hash = wacore::crypto::contact_notification_hash(user);
            assert_eq!(
                cache.lid_for_contact_hash(hash).await.as_deref(),
                Some("100000012345678")
            );
        }
        assert!(cache.is_persisted("559980000001", "100000012345678").await);
        assert!(
            cache
                .can_skip_relearn("559980000001", "100000012345678")
                .await
        );
        assert_eq!(cache.lid_count().await, 1);
        assert_eq!(cache.pn_count().await, 1);
        cache.run_pending_tasks().await;
        assert_eq!(cache.lid_count().await, 1);
        assert_eq!(
            cache.get_current_lid("559980000001").await.as_deref(),
            Some("100000012345678"),
            "maintenance must not drop unbounded entries"
        );
    }

    #[tokio::test]
    async fn bounded_table_still_evicts_and_expiring_table_still_expires() {
        let evicting = LidPnCache::with_config(&CacheEntryConfig::new(None, 1), None);
        evicting
            .add(&LidPnEntry::with_timestamp(
                "100000000000001".to_string(),
                "15550000001".to_string(),
                1,
                LearningSource::Usync,
            ))
            .await;
        evicting
            .add(&LidPnEntry::with_timestamp(
                "100000000000002".to_string(),
                "15550000002".to_string(),
                2,
                LearningSource::Usync,
            ))
            .await;
        assert_eq!(
            evicting.lid_count().await,
            1,
            "capacity-1 LID map keeps the managed eviction policy"
        );

        let expiring = LidPnCache::with_config(
            &CacheEntryConfig::new(Some(std::time::Duration::from_millis(50)), 1_000),
            None,
        );
        expiring
            .add(&LidPnEntry::new(
                "100000000000003".to_string(),
                "15550000003".to_string(),
                LearningSource::Usync,
            ))
            .await;
        assert!(expiring.get_current_lid("15550000003").await.is_some());
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert!(
            expiring.get_current_lid("15550000003").await.is_none(),
            "idle expiry still applies on the managed path"
        );
    }

    #[tokio::test]
    async fn unbounded_replacement_keeps_pn_winner_rule() {
        let cache = LidPnCache::new();
        cache
            .add(&LidPnEntry::with_timestamp(
                "100000000000001".to_string(),
                "15550000004".to_string(),
                2000,
                LearningSource::Usync,
            ))
            .await;
        cache
            .add(&LidPnEntry::with_timestamp(
                "100000000000002".to_string(),
                "15550000004".to_string(),
                1000,
                LearningSource::Other,
            ))
            .await;
        assert_eq!(
            cache.get_current_lid("15550000004").await.as_deref(),
            Some("100000000000001"),
            "an older PN mapping must not displace the winner"
        );
        let phone_hash = wacore::crypto::contact_notification_hash("15550000004");
        assert_eq!(
            cache.lid_for_contact_hash(phone_hash).await.as_deref(),
            Some("100000000000001")
        );
        assert_eq!(
            cache.get_phone_number("100000000000002").await.as_deref(),
            Some("15550000004"),
            "the losing LID stays resolvable"
        );
    }
}
