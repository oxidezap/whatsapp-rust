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
