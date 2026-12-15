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

/// Lazily allocated suppression set for a custom cache (see
/// [`Inner::Custom`]). Allocates only on the first suppressed key;
/// clearing the last key drops the inner set again.
type SuppressedCell =
    std::sync::OnceLock<Arc<std::sync::Mutex<Option<std::collections::HashSet<String>>>>>;

fn suppressed_is_suppressed(cell: &SuppressedCell, key: &str) -> bool {
    cell.get().is_some_and(|set| {
        set.lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|keys| keys.contains(key))
    })
}

fn suppressed_insert(cell: &SuppressedCell, key: &str) {
    let set = cell.get_or_init(|| Arc::new(std::sync::Mutex::new(None)));
    set.lock()
        .unwrap_or_else(|p| p.into_inner())
        .get_or_insert_with(std::collections::HashSet::new)
        .insert(key.to_string());
}

fn suppressed_clear(cell: &SuppressedCell, key: &str) {
    if let Some(set) = cell.get() {
        let mut guard = set.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(keys) = guard.as_mut() {
            keys.remove(key);
            if keys.is_empty() {
                *guard = None;
            }
        }
    }
}

// Share JSON decoding independently of the cache's key and borrowed-key types.
#[inline(never)]
fn decode_cached_value<V: DeserializeOwned>(namespace: &str, key: &str, bytes: &[u8]) -> Option<V> {
    serde_json::from_slice(bytes)
        .inspect_err(|e| {
            log::warn!("TypedCache[{namespace}]: deserialise failed for {key}: {e}");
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
        /// Keys whose stored bytes are known unconfirmed (a checked
        /// set and its fallback eviction both failed). Reads treat
        /// them as misses until a confirmed set or delete clears the
        /// entry. Lazily allocated on first suppression, so an idle
        /// cache retains nothing for it; the field itself rides in
        /// this variant's existing padding beside `Local`.
        suppressed: SuppressedCell,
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
                suppressed: std::sync::OnceLock::new(),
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
                store,
                namespace,
                suppressed,
                ..
            } => {
                let key_str = key.to_string();
                if suppressed_is_suppressed(suppressed, &key_str) {
                    return None;
                }
                match store.get(namespace, &key_str).await {
                    Ok(Some(bytes)) => decode_cached_value(namespace, &key_str, &bytes),
                    Ok(None) => None,
                    Err(e) => {
                        log::warn!("TypedCache[{namespace}]: get({key_str}) error: {e}");
                        None
                    }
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
    pub async fn insert(&self, key: K, value: V) {
        let _ = self.try_insert(key, value).await;
    }

    /// Checked insert: callers that must know a replacement actually landed
    /// observe a failed host-cache write instead of trusting the attempt,
    /// so they can evict or suppress the key and fall back to durable
    /// reads until a confirmed replacement lands.
    pub(crate) async fn try_insert(&self, key: K, value: V) -> CacheResult<()> {
        match &self.inner {
            Inner::Local(cache) => {
                cache.insert(key, value).await;
                Ok(())
            }
            Inner::Custom {
                store,
                namespace,
                ttl,
                suppressed,
                ..
            } => {
                let key_str = key.to_string();
                match serde_json::to_vec(&value) {
                    Ok(bytes) => {
                        if let Err(e) = store.set(namespace, &key_str, &bytes, *ttl).await {
                            log::warn!("TypedCache[{namespace}]: set({key_str}) error: {e}");
                            return Err(e);
                        }
                        suppressed_clear(suppressed, &key_str);
                        Ok(())
                    }
                    Err(e) => {
                        log::warn!("TypedCache[{namespace}]: serialise failed for {key_str}: {e}");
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
        match &self.inner {
            Inner::Local(cache) => cache.invalidate(key).await,
            Inner::Custom {
                store,
                namespace,
                suppressed,
                ..
            } => {
                let key_str = key.to_string();
                if let Err(error) = store.delete(namespace, &key_str).await {
                    log::warn!("TypedCache[{namespace}]: delete({key_str}) error: {error}");
                    return Err(error);
                }
                suppressed_clear(suppressed, &key_str);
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
                if let Err(e) = store.clear(namespace).await {
                    log::warn!("TypedCache[{namespace}]: clear() error: {e}");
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
        if let Inner::Custom { suppressed, .. } = &self.inner {
            suppressed_insert(suppressed, key);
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
