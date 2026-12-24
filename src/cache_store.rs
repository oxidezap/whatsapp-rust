//! Typed cache wrapper that dispatches to either the in-process
//! cache or a custom [`CacheStore`] backend (e.g., Redis).
//!
//! The internal typed wrapper presents the same interface regardless of the backing store.
//! Keys are serialised via [`Display`]; values are serialised with `serde_json`
//! only on the custom-store path — the in-process path has zero extra overhead.

use std::borrow::Borrow;
use std::fmt::Display;
use std::marker::PhantomData;
use std::sync::{Arc, Weak};
use std::time::Duration;

use crate::cache::Cache;
use serde::{Serialize, de::DeserializeOwned};

pub use wacore::store::cache::{CacheError, CacheResult, CacheStore};

/// Keys whose stored bytes are known unconfirmed (a checked set and
/// its fallback eviction both failed), scoped to the shared storage
/// rather than to one wrapper: every wrapper over the same store and
/// namespace serves the same bytes, so a suppression recorded by one
/// client must make the entry miss for the others too, until a
/// confirmed set or delete for the key lands through any of them.
/// Keyed by weak store identity so allocation identity decides
/// matches; the allocation stays alive while an entry holds its weak
/// reference, so its address cannot transfer to a different store.
/// `None` until the first suppression, so an idle cache retains
/// nothing for it; the atomic keeps the common read off the lock.
/// Each suppression carries the generation at which it was recorded:
/// a host operation only clears suppressions that already existed when
/// it started, so a slow ack cannot erase a newer suppression whose
/// unconfirmed bytes it never resolved.
///
/// Per-key entries are capped. A host that keeps failing across many
/// keys would otherwise grow this registry without bound and slow
/// every lookup behind one mutex. Past the cap, the namespace
/// collapses to one sentinel generation instead of dropping entries:
/// every key in the namespace then misses, which is the safe side,
/// because dropping an entry would resurrect bytes nobody confirmed.
/// A confirmed set or delete for one key cannot clear the sentinel,
/// since it proves nothing about the other collapsed keys; only a
/// confirmed namespace clear does, under the same watermark rule.
/// The sentinel carries the newest collapsed generation, so a slow
/// ack sampled before the collapse still cannot clear it.
const MAX_SUPPRESSED_ENTRIES: usize = 1024;

#[derive(PartialEq, Eq, Hash)]
struct SuppressedKey {
    store: usize,
    namespace: &'static str,
    key: String,
}

#[derive(PartialEq, Eq, Hash)]
struct SuppressedNamespace {
    store: usize,
    namespace: &'static str,
}

#[derive(Default)]
struct SuppressedState {
    entries: std::collections::HashMap<SuppressedKey, (Weak<dyn CacheStore>, u64)>,
    namespaces: std::collections::HashMap<SuppressedNamespace, (Weak<dyn CacheStore>, u64)>,
}

static SUPPRESSION_GENERATION: portable_atomic::AtomicU64 = portable_atomic::AtomicU64::new(0);

static SUPPRESSED: std::sync::Mutex<Option<SuppressedState>> = std::sync::Mutex::new(None);
static ANY_SUPPRESSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static SUPPRESSED_PRUNE_TICKET: portable_atomic::AtomicUsize = portable_atomic::AtomicUsize::new(0);

fn suppressed_with<R>(f: impl FnOnce(&mut Option<SuppressedState>) -> R) -> R {
    let mut guard = SUPPRESSED.lock().unwrap_or_else(|p| p.into_inner());
    // Dead stores prune amortized instead of on every operation: the
    // per-key cap bounds the scan, and one scan per 64 operations
    // keeps a dropped store with lingering entries from holding the
    // registry (and the common-read atomic) alive indefinitely.
    if SUPPRESSED_PRUNE_TICKET
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        .is_multiple_of(64)
        && let Some(state) = guard.as_mut()
    {
        suppressed_prune_dead(state);
    }
    let result = f(&mut guard);
    let live = guard
        .as_ref()
        .is_some_and(|state| !state.entries.is_empty() || !state.namespaces.is_empty());
    if !live {
        *guard = None;
    }
    ANY_SUPPRESSED.store(live, std::sync::atomic::Ordering::Release);
    result
}

fn suppressed_store_addr(store: &Arc<dyn CacheStore>) -> usize {
    Arc::as_ptr(store).addr()
}

fn suppressed_prune_dead(state: &mut SuppressedState) {
    state
        .entries
        .retain(|_, (store, _)| store.strong_count() > 0);
    state
        .namespaces
        .retain(|_, (store, _)| store.strong_count() > 0);
}

fn suppressed_is_suppressed(
    store: &Arc<dyn CacheStore>,
    namespace: &'static str,
    key: &str,
) -> bool {
    if !ANY_SUPPRESSED.load(std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    let weak = Arc::downgrade(store);
    let addr = suppressed_store_addr(store);
    suppressed_with(|state| {
        state.as_ref().is_some_and(|state| {
            let namespace_key = SuppressedNamespace {
                store: addr,
                namespace,
            };
            state
                .namespaces
                .get(&namespace_key)
                .is_some_and(|(entry_store, _)| entry_store.ptr_eq(&weak))
                || state
                    .entries
                    .get(&SuppressedKey {
                        store: addr,
                        namespace,
                        // Only reached while some suppression exists, so
                        // the idle read path stays allocation-free.
                        key: key.to_string(),
                    })
                    .is_some_and(|(entry_store, _)| entry_store.ptr_eq(&weak))
        })
    })
}

fn suppressed_insert(store: &Arc<dyn CacheStore>, namespace: &'static str, key: &str) {
    let weak = Arc::downgrade(store);
    let addr = suppressed_store_addr(store);
    let generation = SUPPRESSION_GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
    suppressed_with(|state| {
        let state = state.get_or_insert_with(SuppressedState::default);
        let namespace_key = SuppressedNamespace {
            store: addr,
            namespace,
        };
        if let Some((entry_store, collapsed)) = state.namespaces.get_mut(&namespace_key)
            && entry_store.ptr_eq(&weak)
        {
            *collapsed = (*collapsed).max(generation);
            return;
        }
        let entry_key = SuppressedKey {
            store: addr,
            namespace,
            key: key.to_string(),
        };
        if let Some((entry_store, recorded)) = state.entries.get_mut(&entry_key)
            && entry_store.ptr_eq(&weak)
        {
            // A delayed insert must not lower a generation a
            // concurrent suppressor already recorded for this key.
            *recorded = (*recorded).max(generation);
            return;
        }
        if state.entries.len() >= MAX_SUPPRESSED_ENTRIES {
            suppressed_prune_dead(state);
            if state.entries.len() >= MAX_SUPPRESSED_ENTRIES {
                // Collapse this namespace to its sentinel generation
                // rather than dropping entries into resurrected reads.
                let mut collapsed_generation = generation;
                state.entries.retain(|entry, (entry_store, recorded)| {
                    let collapse = entry.store == addr
                        && entry.namespace == namespace
                        && entry_store.ptr_eq(&weak);
                    if collapse {
                        collapsed_generation = collapsed_generation.max(*recorded);
                    }
                    !collapse
                });
                state
                    .namespaces
                    .insert(namespace_key, (weak, collapsed_generation));
                return;
            }
        }
        state.entries.insert(entry_key, (weak, generation));
    });
}

/// Watermark captured before a host operation starts; its success
/// only proves suppressions recorded at or before this point.
pub(crate) fn suppression_watermark() -> u64 {
    SUPPRESSION_GENERATION.load(std::sync::atomic::Ordering::Acquire)
}

fn suppressed_clear(
    store: &Arc<dyn CacheStore>,
    namespace: &'static str,
    key: Option<&str>,
    watermark: u64,
) {
    if !ANY_SUPPRESSED.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let weak = Arc::downgrade(store);
    let addr = suppressed_store_addr(store);
    suppressed_with(|state| {
        let Some(state) = state.as_mut() else {
            return;
        };
        if let Some(key) = key {
            let entry = SuppressedKey {
                store: addr,
                namespace,
                key: key.to_owned(),
            };
            if let std::collections::hash_map::Entry::Occupied(slot) = state.entries.entry(entry)
                && slot.get().1 <= watermark
                && slot.get().0.ptr_eq(&weak)
            {
                slot.remove();
            }
            return;
        }
        state.entries.retain(|entry, (entry_store, generation)| {
            !(*generation <= watermark
                && entry.store == addr
                && entry.namespace == namespace
                && entry_store.ptr_eq(&weak))
        });
        let ns = SuppressedNamespace {
            store: addr,
            namespace,
        };
        if let std::collections::hash_map::Entry::Occupied(slot) = state.namespaces.entry(ns)
            && slot.get().1 <= watermark
            && slot.get().0.ptr_eq(&weak)
        {
            slot.remove();
        }
    });
}

// Share JSON decoding independently of the cache's key and borrowed-key types.
#[inline(never)]
fn decode_cached_value<V: DeserializeOwned>(namespace: &str, key: &str, bytes: &[u8]) -> Option<V> {
    // A deserializer can quote the offending input in its error message.
    serde_json::from_slice(bytes)
        .inspect_err(|error| {
            log::warn!(
                "TypedCache[{namespace}] failed to decode {} ({:?} at line {}, column {})",
                wacore_binary::jid::ObservedJid::from(key),
                error.classify(),
                error.line(),
                error.column(),
            );
        })
        .ok()
}

// ── Internal storage variant ──────────────────────────────────────────────────

enum Inner<K, V> {
    Local(Cache<K, V>),
    Custom {
        store: Arc<dyn CacheStore>,
        namespace: &'static str,
        ttl: Option<Duration>,
        _marker: PhantomData<fn(K, V)>,
    },
}

// ── TypedCache ─────────────────────────────────────────────────────────────────

/// A cache over `K → V` backed by either the in-process cache or any [`CacheStore`].
///
/// The in-process path has **zero extra overhead** — values are stored in
/// memory without any serialisation.  The custom-store path serialises values
/// with `serde_json` and keys via [`Display`].
pub(crate) struct TypedCache<K, V> {
    inner: Inner<K, V>,
}

impl<K, V> TypedCache<K, V>
where
    K: std::hash::Hash + Eq + Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    #[cfg(test)]
    pub(crate) fn local_for_tests(&self) -> Option<&Cache<K, V>> {
        match &self.inner {
            Inner::Local(cache) => Some(cache),
            Inner::Custom { .. } => None,
        }
    }

    /// Identity of the shared custom storage behind this wrapper, when it
    /// has one: several wrappers over the same store and namespace read and
    /// write the same entries, so state scoped to the stored bytes must key
    /// on this rather than on the wrapper instance. `None` for in-process
    /// caches, which are never shared.
    pub(crate) fn custom_store_identity(&self) -> Option<(Weak<dyn CacheStore>, &'static str)> {
        match &self.inner {
            Inner::Custom {
                store, namespace, ..
            } => Some((Arc::downgrade(store), namespace)),
            Inner::Local(_) => None,
        }
    }

    pub(crate) fn on_runtime(mut self, runtime: &Arc<dyn wacore::runtime::Runtime>) -> Self {
        self.inner = match self.inner {
            Inner::Local(cache) => Inner::Local(cache.on_runtime(runtime)),
            other => other,
        };
        self
    }

    /// Wrap an in-process [`Cache`] (zero overhead vs. using the cache directly).
    pub fn from_local(cache: Cache<K, V>) -> Self {
        Self {
            inner: Inner::Local(cache),
        }
    }

    /// Populate the in-process tier without invoking host code. Durable registry
    /// reads use this while ordered with publication; custom stores are populated
    /// only by authoritative writes, whose workers retain their ACK ownership.
    pub(crate) async fn insert_local(&self, key: K, value: V) {
        if let Inner::Local(cache) = &self.inner {
            cache.insert(key, value).await;
        }
    }

    /// Whether this cache delegates to a host store whose callbacks
    /// run embedder code. Guarded publication treats the two kinds
    /// differently: local effects are callback-free and serialize
    /// under the publication guards, custom effects must not await
    /// host code while those guards are held.
    pub(crate) fn is_custom(&self) -> bool {
        matches!(self.inner, Inner::Custom { .. })
    }
}

impl<K, V> TypedCache<K, V>
where
    K: std::hash::Hash + Eq + Clone + Display + Send + Sync + 'static,
    V: Clone + Serialize + DeserializeOwned + Send + Sync + 'static,
{
    /// Create a cache backed by a custom store.
    ///
    /// - `namespace` — unique string for this cache (e.g., `"group"`)
    /// - `ttl` — forwarded to [`CacheStore::set`]; `None` means no expiry
    pub fn from_store(
        store: Arc<dyn CacheStore>,
        namespace: &'static str,
        ttl: Option<Duration>,
    ) -> Self {
        Self {
            inner: Inner::Custom {
                store,
                namespace,
                ttl,
                _marker: PhantomData,
            },
        }
    }

    /// Look up a value.
    ///
    /// Accepts borrowed keys (`&str` for `String`, `&Jid` for `Jid`, etc.)
    /// following the same pattern as [`std::collections::HashMap::get`].
    ///
    /// Cache misses and deserialisation failures both return `None`; the
    /// caller re-fetches from the authoritative source.
    pub async fn get<Q>(&self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: std::hash::Hash + Eq + Display + ?Sized,
    {
        match &self.inner {
            Inner::Local(cache) => cache.get(key).await,
            Inner::Custom {
                store, namespace, ..
            } => {
                let key_str = key.to_string();
                if suppressed_is_suppressed(store, namespace, &key_str) {
                    return None;
                }
                match store.get(namespace, &key_str).await {
                    Ok(Some(bytes)) => decode_cached_value(namespace, &key_str, &bytes),
                    Ok(None) => None,
                    Err(_) => {
                        log::warn!(
                            "TypedCache[{namespace}]: get failed for {}",
                            wacore_binary::jid::ObservedJid::from(key_str.as_str())
                        );
                        None
                    }
                }
            }
        }
    }

    /// Checked lookup in one store read: confirmed absence is `Ok(None)`,
    /// while a failed read, suppressed bytes, or undecodable bytes are an
    /// error, so callers never mistake an unknown entry for a miss.
    pub(crate) async fn get_checked<Q>(&self, key: &Q) -> CacheResult<Option<V>>
    where
        K: Borrow<Q>,
        Q: std::hash::Hash + Eq + Display + ?Sized,
    {
        match &self.inner {
            Inner::Local(cache) => Ok(cache.get(key).await),
            Inner::Custom {
                store, namespace, ..
            } => {
                let key_str = key.to_string();
                if suppressed_is_suppressed(store, namespace, &key_str) {
                    return Err(CacheError::new(std::io::Error::other(
                        "cache entry is suppressed",
                    )));
                }
                match store.get(namespace, &key_str).await? {
                    Some(bytes) => decode_cached_value(namespace, &key_str, &bytes)
                        .map(Some)
                        .ok_or_else(|| {
                            CacheError::new(std::io::Error::other("cache entry failed to decode"))
                        }),
                    None => Ok(None),
                }
            }
        }
    }

    /// Publication must distinguish confirmed absence from an unavailable host
    /// cache. Any stored bytes count as present, including malformed values.
    pub(crate) async fn contains_key_checked<Q>(&self, key: &Q) -> CacheResult<bool>
    where
        K: Borrow<Q>,
        Q: std::hash::Hash + Eq + Display + ?Sized,
    {
        match &self.inner {
            Inner::Local(cache) => Ok(cache.get(key).await.is_some()),
            Inner::Custom {
                store, namespace, ..
            } => Ok(store.get(namespace, &key.to_string()).await?.is_some()),
        }
    }

    /// Insert or update a value (takes ownership of key and value).
    /// Best-effort: failures are logged inside
    /// [`try_insert`](Self::try_insert) and discarded.
    pub async fn insert(&self, key: K, value: V) {
        let _ = self.try_insert(key, value).await;
    }

    /// Checked insert: callers that must know a replacement actually landed
    /// observe a failed host-cache write instead of trusting the attempt,
    /// so they can evict or suppress the key and fall back to durable
    /// reads until a confirmed replacement lands.
    pub(crate) async fn try_insert(&self, key: K, value: V) -> CacheResult<()> {
        self.try_insert_with_watermark(key, value, suppression_watermark())
            .await
    }

    /// Confirmation tied to evidence sampled before the snapshot
    /// being written was read: a suppression recorded after that
    /// evidence survives this set, however fresh the set itself is.
    pub(crate) async fn try_insert_with_watermark(
        &self,
        key: K,
        value: V,
        watermark: u64,
    ) -> CacheResult<()> {
        match &self.inner {
            Inner::Local(cache) => {
                cache.insert(key, value).await;
                Ok(())
            }
            Inner::Custom {
                store,
                namespace,
                ttl,
                ..
            } => {
                let key_str = key.to_string();
                match serde_json::to_vec(&value) {
                    Ok(bytes) => {
                        if let Err(e) = store.set(namespace, &key_str, &bytes, *ttl).await {
                            log::warn!(
                                "TypedCache[{namespace}]: set failed for {}",
                                wacore_binary::jid::ObservedJid::from(key_str.as_str())
                            );
                            return Err(e);
                        }
                        suppressed_clear(store, namespace, Some(&key_str), watermark);
                        Ok(())
                    }
                    Err(e) => {
                        log::warn!(
                            "TypedCache[{namespace}]: serialise failed for {}",
                            wacore_binary::jid::ObservedJid::from(key_str.as_str())
                        );
                        Err(CacheError::new(e))
                    }
                }
            }
        }
    }

    /// Remove a single key.
    ///
    /// Accepts borrowed keys following the same pattern as `get`.
    pub async fn invalidate<Q>(&self, key: &Q)
    where
        K: Borrow<Q>,
        Q: std::hash::Hash + Eq + Display + ?Sized,
    {
        let _ = self.try_invalidate(key).await;
    }

    /// Trust replacement must observe a failed host-cache deletion.
    pub(crate) async fn try_invalidate<Q>(&self, key: &Q) -> CacheResult<()>
    where
        K: Borrow<Q>,
        Q: std::hash::Hash + Eq + Display + ?Sized,
    {
        self.try_invalidate_with_watermark(key, suppression_watermark())
            .await
    }

    pub(crate) async fn try_invalidate_with_watermark<Q>(
        &self,
        key: &Q,
        watermark: u64,
    ) -> CacheResult<()>
    where
        K: Borrow<Q>,
        Q: std::hash::Hash + Eq + Display + ?Sized,
    {
        match &self.inner {
            Inner::Local(cache) => cache.invalidate(key).await,
            Inner::Custom {
                store, namespace, ..
            } => {
                let key_str = key.to_string();
                if let Err(error) = store.delete(namespace, &key_str).await {
                    log::warn!(
                        "TypedCache[{namespace}]: delete failed for {}",
                        wacore_binary::jid::ObservedJid::from(key_str.as_str())
                    );
                    return Err(error);
                }
                suppressed_clear(store, namespace, Some(&key_str), watermark);
            }
        }
        Ok(())
    }

    /// Remove all entries, awaiting completion for custom backends.
    pub async fn clear(&self) {
        match &self.inner {
            Inner::Local(cache) => cache.clear().await,
            Inner::Custom {
                store, namespace, ..
            } => {
                let watermark = suppression_watermark();
                match store.clear(namespace).await {
                    Ok(()) => suppressed_clear(store, namespace, None, watermark),
                    Err(_) => {
                        log::warn!("TypedCache[{namespace}]: clear failed");
                    }
                }
            }
        }
    }

    /// Run any pending internal housekeeping tasks (in-process backend only).
    ///
    /// For the in-process backend this evicts expired entries so a subsequent
    /// [`entry_count`](Self::entry_count) reflects them. For custom backends
    /// this is a no-op.
    pub async fn run_pending_tasks(&self) {
        if let Inner::Local(cache) = &self.inner {
            cache.run_pending_tasks().await;
        }
    }

    /// Entry count plus estimated retained bytes, summing `per_entry` over the
    /// in-process backend (a reliable by-reference walk — no clones, cannot
    /// degrade to an empty snapshot under write contention). Custom stores
    /// report zero: their entries live outside this process.
    pub async fn memory_stats(
        &self,
        per_entry: impl FnMut(&K, &V) -> usize,
    ) -> wacore::stats::CollectionStats {
        match &self.inner {
            Inner::Local(cache) => cache.memory_stats(per_entry).await,
            Inner::Custom { .. } => wacore::stats::CollectionStats::default(),
        }
    }

    /// Entry count plus table bytes only (see
    /// [`PortableCache::structural_stats`]). Custom stores report zero.
    ///
    /// [`PortableCache::structural_stats`]: crate::portable_cache::PortableCache::structural_stats
    pub async fn structural_stats(&self) -> wacore::stats::CollectionStats {
        match &self.inner {
            Inner::Local(cache) => cache.structural_stats().await,
            Inner::Custom { .. } => wacore::stats::CollectionStats::default(),
        }
    }

    /// Approximate entry count (sync). Returns `0` for custom backends.
    pub fn entry_count(&self) -> u64 {
        match &self.inner {
            Inner::Local(cache) => cache.entry_count(),
            Inner::Custom { .. } => 0,
        }
    }
}

impl<K, V> TypedCache<K, V> {
    /// Mark a custom-store key suppressed: reads miss until a
    /// confirmed set or delete for the key lands. No-op for the
    /// in-process backend, whose operations cannot fail this way.
    /// The caller passes the key's string form (the `Display` form
    /// custom keys are stored under).
    pub(crate) fn suppress_key(&self, key: &str) {
        if let Inner::Custom {
            store, namespace, ..
        } = &self.inner
        {
            suppressed_insert(store, namespace, key);
        }
    }

    /// Test-only clone of the backing custom store (`None` for the in-process backend).
    #[cfg(test)]
    pub(crate) fn custom_store_for_tests(&self) -> Option<Arc<dyn CacheStore>> {
        match &self.inner {
            Inner::Local(_) => None,
            Inner::Custom { store, .. } => Some(Arc::clone(store)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct MapStore {
        entries: Mutex<HashMap<(String, String), Vec<u8>>>,
    }

    #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl CacheStore for MapStore {
        async fn get(&self, namespace: &str, key: &str) -> CacheResult<Option<Vec<u8>>> {
            Ok(self
                .entries
                .lock()
                .unwrap()
                .get(&(namespace.to_string(), key.to_string()))
                .cloned())
        }

        async fn set(
            &self,
            namespace: &str,
            key: &str,
            value: &[u8],
            _ttl: Option<Duration>,
        ) -> CacheResult<()> {
            self.entries
                .lock()
                .unwrap()
                .insert((namespace.to_string(), key.to_string()), value.to_vec());
            Ok(())
        }

        async fn delete(&self, namespace: &str, key: &str) -> CacheResult<()> {
            self.entries
                .lock()
                .unwrap()
                .remove(&(namespace.to_string(), key.to_string()));
            Ok(())
        }

        async fn clear(&self, namespace: &str) -> CacheResult<()> {
            self.entries
                .lock()
                .unwrap()
                .retain(|(entry_namespace, _), _| entry_namespace != namespace);
            Ok(())
        }
    }

    /// A persistent host failure suppressing more keys than
    /// the per-key cap collapses the namespace to its sentinel: the
    /// registry stays bounded, no collapsed key resurrects, and only
    /// a namespace clear sampled after the collapse retires it.
    #[test]
    fn suppression_overflow_collapses_without_resurrecting_stale_keys() {
        let store: Arc<dyn CacheStore> = Arc::new(MapStore::default());
        let stale_watermark = suppression_watermark();
        let total = MAX_SUPPRESSED_ENTRIES + 16;
        for i in 0..total {
            suppressed_insert(&store, "test-overflow", &format!("key-{i}"));
        }
        // Bounded registry: per-key entries never pass the cap, even
        // counting suppressions other tests hold concurrently.
        let entries = SUPPRESSED
            .lock()
            .unwrap()
            .as_ref()
            .map(|state| state.entries.len())
            .unwrap_or(0);
        assert!(
            entries <= MAX_SUPPRESSED_ENTRIES,
            "per-key suppressions must stay bounded, grew to {entries}"
        );
        // Fail-closed collapse: the oldest and newest keys both miss.
        for i in [0, 1, total / 2, total - 1] {
            assert!(
                suppressed_is_suppressed(&store, "test-overflow", &format!("key-{i}")),
                "key-{i} must stay suppressed after the collapse"
            );
        }
        // A clear sampled before the collapse proves nothing about it.
        suppressed_clear(&store, "test-overflow", None, stale_watermark);
        assert!(suppressed_is_suppressed(&store, "test-overflow", "key-0"));
        // A confirmed write for one key proves nothing about the other
        // collapsed keys, so the sentinel survives it.
        let fresh_watermark = suppression_watermark();
        suppressed_clear(&store, "test-overflow", Some("key-0"), fresh_watermark);
        assert!(
            suppressed_is_suppressed(&store, "test-overflow", "key-0"),
            "a per-key confirmation must not retire the namespace sentinel"
        );
        // A namespace clear sampled after the collapse retires it.
        suppressed_clear(&store, "test-overflow", None, fresh_watermark);
        assert!(
            !suppressed_is_suppressed(&store, "test-overflow", "key-0"),
            "a fresh namespace clear must retire the sentinel"
        );
        assert!(
            !suppressed_is_suppressed(&store, "test-overflow", &format!("key-{}", total - 1)),
            "every collapsed key must read through again after the clear"
        );
    }

    /// A host ack that started before a suppression was recorded must
    /// not clear it: the operation never resolved those bytes. A
    /// later operation, started after the suppression, still clears.
    #[test]
    fn stale_ack_does_not_clear_newer_suppression() {
        let store: Arc<dyn CacheStore> = Arc::new(MapStore::default());
        let stale_watermark = suppression_watermark();
        suppressed_insert(&store, "test-generation", "key");
        suppressed_clear(&store, "test-generation", Some("key"), stale_watermark);
        assert!(suppressed_is_suppressed(&store, "test-generation", "key"));

        let fresh_watermark = suppression_watermark();
        suppressed_clear(&store, "test-generation", Some("key"), fresh_watermark);
        assert!(!suppressed_is_suppressed(&store, "test-generation", "key"));

        // Re-suppressing bumps the generation, so the previous fresh
        // watermark is stale for the new suppression too.
        suppressed_insert(&store, "test-generation", "key");
        suppressed_clear(&store, "test-generation", None, fresh_watermark);
        assert!(suppressed_is_suppressed(&store, "test-generation", "key"));
    }
}
