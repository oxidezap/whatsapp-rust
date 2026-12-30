use super::*;

impl<K, V, S> PortableCache<K, V, S>
where
    K: Hash + Eq + Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
    S: BuildHasher,
{
    /// Hold a plain table stable while a reader checks a separate index.
    /// Managed lookups must still process expiration and renewal.
    pub(crate) async fn get_with_read_guard(&self, key: &K) -> (Option<V>, Option<impl Drop + '_>) {
        if !self.can_evict() {
            let guard = self.inner.read().await;
            if let Storage::Plain(table) = &*guard {
                return (table.get(key).cloned(), Some(guard));
            }
        }
        (self.get(key).await, None)
    }

    /// Avoid building a managed lookup future on an uncontended plain read.
    /// The projection runs under the read lock and must not reenter this cache.
    #[inline(always)]
    pub(crate) fn get_projected<R>(
        &self,
        key: &K,
        project: impl FnOnce(&V) -> R,
    ) -> std::ops::ControlFlow<Option<R>, impl Future<Output = Option<R>>> {
        if !self.can_evict()
            && let Some(guard) = self.inner.try_read()
            && let Storage::Plain(table) = &*guard
        {
            return std::ops::ControlFlow::Break(table.get(key).map(project));
        }
        std::ops::ControlFlow::Continue(self.get_inner(key, None, project))
    }
}
