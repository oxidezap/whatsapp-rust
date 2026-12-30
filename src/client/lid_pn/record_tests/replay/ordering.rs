use super::*;
use std::collections::HashMap;
use std::sync::Mutex;

struct Write {
    key: String,
    order: (i64, usize),
    bytes: Vec<u8>,
}

#[derive(Default)]
struct Markers {
    issued: usize,
    delayed: Vec<Write>,
    current: HashMap<String, Write>,
}

impl Markers {
    fn commit(&mut self, write: Write) {
        if self
            .current
            .get(&write.key)
            .is_none_or(|stored| stored.order < write.order)
        {
            self.current.insert(write.key.clone(), write);
        }
    }
}

#[derive(Default)]
struct ReorderingHost {
    ordinary: HostMappings,
    markers: Mutex<Markers>,
}

const TTL: Duration = Duration::from_secs(600);

impl ReorderingHost {
    async fn open(self: &Arc<Self>) -> Arc<Client> {
        configured(
            CacheConfig::default()
                .with_lid_pn_cache(CacheEntryConfig::new(Some(TTL), 16))
                .with_cache_stores(CacheStores::default().with_lid_pn_cache(self.clone())),
        )
        .await
    }
}

#[async_trait::async_trait]
impl CacheStore for ReorderingHost {
    async fn get(&self, namespace: &str, key: &str) -> CacheResult<Option<Vec<u8>>> {
        if key.starts_with("retired:") {
            assert_eq!(namespace, "lid_pn_by_pn");
            return Ok(self
                .markers
                .lock()
                .unwrap()
                .current
                .get(key)
                .map(|row| row.bytes.clone()));
        }
        self.ordinary.get(namespace, key).await
    }

    async fn set(
        &self,
        namespace: &str,
        key: &str,
        value: &[u8],
        ttl: Option<Duration>,
    ) -> CacheResult<()> {
        assert!(!key.starts_with("retired:"));
        self.ordinary.set(namespace, key, value, ttl).await
    }

    async fn set_ordered(
        &self,
        namespace: &str,
        key: &str,
        value: &[u8],
        version: i64,
        ttl: Option<Duration>,
    ) -> CacheResult<()> {
        assert_eq!(namespace, "lid_pn_by_pn");
        assert_eq!(ttl, Some(TTL));
        {
            let mut markers = self.markers.lock().unwrap();
            markers.issued += 1;
            let write = Write {
                key: key.into(),
                order: (version, markers.issued),
                bytes: value.to_vec(),
            };
            if markers.delayed.iter().any(|old| old.key == key) {
                markers.commit(write);
                return Ok(());
            }
            markers.delayed.push(write);
        }
        std::future::pending().await
    }

    async fn delete(&self, namespace: &str, key: &str) -> CacheResult<()> {
        assert!(!key.starts_with("retired:"));
        self.ordinary.delete(namespace, key).await
    }

    async fn clear(&self, namespace: &str) -> CacheResult<()> {
        if namespace == "lid_pn_by_pn" {
            *self.markers.lock().unwrap() = Markers::default();
        }
        self.ordinary.clear(namespace).await
    }
}

#[tokio::test(start_paused = true)]
async fn delayed_marker_cannot_replace_newer_retirement_after_reopen() {
    let host = Arc::new(ReorderingHost::default());
    let client = host.open().await;
    for rank in [1, 3] {
        let cache = &client.lid_pn_cache;
        cache
            .add(&LidPnEntry::with_timestamp(
                FIRST,
                PHONE,
                rank,
                LearningSource::Usync,
            ))
            .await;
        host.ordinary.fail_read(Some(PHONE));
        cache
            .add(&LidPnEntry::with_timestamp(
                FIRST,
                OTHER,
                rank + 1,
                LearningSource::Usync,
            ))
            .await;
        host.ordinary.fail_read(None);
    }
    drop(client);
    host.delete("lid_pn_by_pn", PHONE).await.unwrap();
    host.delete("lid_pn_by_lid", FIRST).await.unwrap();
    let mut queued = {
        let mut markers = host.markers.lock().unwrap();
        assert_eq!(markers.issued, 6);
        assert_eq!(markers.current.len(), 2);
        assert!(markers.current.values().all(|row| row.order.0 == 4));
        std::mem::take(&mut markers.delayed)
    };
    assert_eq!(queued.len(), 2);
    while let Some(late) = queued.pop() {
        assert_eq!(late.order.0, 2);
        host.markers.lock().unwrap().commit(late);
        let restarted = host.open().await;
        let cache = &restarted.lid_pn_cache;
        assert!(
            !cache
                .can_restore_phone_owner(&row(FIRST, PHONE, 3))
                .await
                .unwrap()
        );
        assert!(
            cache
                .can_restore_phone_owner(&row(FIRST, PHONE, 5))
                .await
                .unwrap()
        );
    }
}
