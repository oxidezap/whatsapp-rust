use super::*;

/// A marker and its retries share the same encoded bytes and version.
pub(crate) struct OrderedWrite<'a> {
    store: &'a Arc<dyn CacheStore>,
    namespace: &'static str,
    ttl: Option<Duration>,
    version: i64,
    watermark: u64,
    bytes: Vec<u8>,
}

impl<K, V: Serialize> TypedCache<K, V> {
    pub(crate) fn ordered_write(&self, value: &V, version: i64) -> CacheResult<OrderedWrite<'_>> {
        let Inner::Custom {
            store,
            namespace,
            ttl,
            ..
        } = &self.inner
        else {
            return Err(std::io::Error::other("ordered writes require a host cache").into());
        };
        Ok(OrderedWrite {
            store,
            namespace,
            ttl: *ttl,
            version,
            watermark: suppression_watermark(),
            bytes: serde_json::to_vec(value).map_err(CacheError::new)?,
        })
    }
}

impl OrderedWrite<'_> {
    pub(crate) async fn set(&self, key: &str) -> CacheResult<()> {
        self.store
            .set_ordered(self.namespace, key, &self.bytes, self.version, self.ttl)
            .await?;
        suppressed_clear(self.store, self.namespace, Some(key), self.watermark);
        Ok(())
    }
}
