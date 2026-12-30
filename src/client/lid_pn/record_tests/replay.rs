use super::*;
use crate::cache_config::{CacheConfig, CacheEntryConfig, CacheStores};
use crate::cache_store::{CacheResult, CacheStore};
use crate::test_utils::{FailingCacheStore, create_iq_test_client_with_runtime_and_config};
use std::time::Duration;
use wacore::crypto::contact_notification_hash;

const FIRST: &str = "100000000000101";
const NEXT: &str = "100000000000102";
const PHONE: &str = "12025550101";
const OTHER: &str = "12025550102";

fn row(lid: &str, phone: &str, rank: i64) -> LidPnMappingEntry {
    LidPnMappingEntry {
        lid: lid.into(),
        phone_number: phone.into(),
        created_at: rank,
        updated_at: rank,
        learning_source: if rank < 0 {
            LearningSource::MigrationSyncOld
        } else {
            LearningSource::Usync
        }
        .as_str()
        .into(),
    }
}

async fn configured(config: CacheConfig) -> Arc<Client> {
    let (client, _) = create_iq_test_client_with_runtime_and_config(
        Arc::new(InMemoryBackend::new()),
        Arc::new(crate::TokioRuntime),
        config,
    )
    .await;
    wait_for_lid_pn_startup(&client).await;
    client
}

async fn bounded() -> Arc<Client> {
    configured(CacheConfig::default().with_lid_pn_cache(CacheEntryConfig::new(None, 16))).await
}

#[derive(Default)]
struct HostMappings {
    store: FailingCacheStore,
    reads: std::sync::atomic::AtomicUsize,
    unreadable: std::sync::Mutex<Option<&'static str>>,
    stall_retirements: std::sync::atomic::AtomicBool,
    slow_retirements: std::sync::atomic::AtomicBool,
    stall_marker_reads: std::sync::atomic::AtomicBool,
    fail_marker_reads: std::sync::atomic::AtomicBool,
    delayed_read: std::sync::Mutex<Option<(&'static str, ownership::ReadDelay)>>,
}

impl HostMappings {
    fn fail_read(&self, key: Option<&'static str>) {
        *self.unreadable.lock().unwrap() = key;
    }

    async fn open(self: &Arc<Self>) -> Arc<Client> {
        configured(
            CacheConfig::default()
                .with_cache_stores(CacheStores::default().with_lid_pn_cache(self.clone())),
        )
        .await
    }
}

#[async_trait::async_trait]
impl CacheStore for HostMappings {
    async fn get(&self, namespace: &str, key: &str) -> CacheResult<Option<Vec<u8>>> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        let delayed = *self.delayed_read.lock().unwrap();
        if let Some((target, action)) = delayed
            && key == target
        {
            match action {
                ownership::ReadDelay::Yield => tokio::task::yield_now().await,
                ownership::ReadDelay::Stall => std::future::pending::<()>().await,
                ownership::ReadDelay::Slow => tokio::time::sleep(Duration::from_secs(3)).await,
            }
        }
        if *self.unreadable.lock().unwrap() == Some(key)
            || (key.starts_with("retired:") && self.fail_marker_reads.load(Ordering::Acquire))
        {
            return Err(std::io::Error::other("host read failed").into());
        }
        if key.starts_with("retired:") && self.slow_retirements.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
        }
        if key.starts_with("retired:") && self.stall_marker_reads.load(Ordering::Acquire) {
            std::future::pending::<()>().await;
        }
        self.store.get(namespace, key).await
    }

    async fn set(
        &self,
        namespace: &str,
        key: &str,
        bytes: &[u8],
        ttl: Option<Duration>,
    ) -> CacheResult<()> {
        if key.starts_with("retired:") && self.stall_retirements.load(Ordering::Acquire) {
            std::future::pending::<()>().await;
        }
        if key.starts_with("retired:") && self.slow_retirements.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        self.store.set(namespace, key, bytes, ttl).await
    }

    async fn delete(&self, namespace: &str, key: &str) -> CacheResult<()> {
        self.store.delete(namespace, key).await
    }

    async fn clear(&self, namespace: &str) -> CacheResult<()> {
        self.store.clear(namespace).await
    }
}

mod ordering;
mod ownership;
mod restoration;
mod retirement;

#[tokio::test]
async fn fresh_confirmation_repairs_a_suppressed_phone_after_host_recovery() {
    for restart in [false, true] {
        let host = Arc::new(HostMappings::default());
        let client = host.open().await;
        let cache = &client.lid_pn_cache;
        cache
            .add(&LidPnEntry::with_timestamp(
                FIRST,
                PHONE,
                1,
                LearningSource::Usync,
            ))
            .await;
        host.store
            .fail_set_for_keys
            .lock()
            .unwrap()
            .push(PHONE.to_owned());
        host.store.fail_delete.store(true, Ordering::Release);
        cache
            .add(&LidPnEntry::with_timestamp(
                FIRST,
                OTHER,
                2,
                LearningSource::Usync,
            ))
            .await;
        host.store.fail_set_for_keys.lock().unwrap().clear();
        host.store.fail_delete.store(false, Ordering::Release);
        let recovered = if restart { host.open().await } else { client };
        assert!(
            recovered
                .lid_pn_cache
                .get_current_lid(PHONE)
                .await
                .is_none()
        );
        for _ in 0..2 {
            recovered
                .add_lid_pn_mapping(NEXT, PHONE, LearningSource::Usync)
                .await
                .unwrap();
            assert_eq!(
                recovered
                    .lid_pn_cache
                    .get_current_lid(PHONE)
                    .await
                    .as_deref(),
                Some(NEXT)
            );
            assert_eq!(
                recovered
                    .persistence_manager
                    .backend()
                    .get_pn_mapping(PHONE)
                    .await
                    .unwrap()
                    .unwrap()
                    .lid,
                NEXT
            );
            assert!(
                !recovered
                    .lid_pn_cache
                    .has_pending_discovery_migration(PHONE, NEXT)
                    .await
            );
        }
        assert_eq!(
            host.open()
                .await
                .lid_pn_cache
                .get_current_lid(PHONE)
                .await
                .as_deref(),
            Some(NEXT)
        );
    }
}

#[tokio::test]
async fn host_move_survives_alternating_read_failures_and_restart() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            1,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(Some(PHONE));
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            OTHER,
            2,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(Some(FIRST));
    let phone = Jid::pn(PHONE).with_device(3);
    for client in [client, host.open().await] {
        assert_eq!(client.resolve_encryption_jid(&phone).await, phone);
        assert_eq!(
            client
                .lid_pn_cache
                .retired_phone_owner(PHONE)
                .await
                .as_deref(),
            Some(FIRST)
        );
        assert_eq!(
            client.lid_pn_cache.get_current_lid(OTHER).await.as_deref(),
            Some(FIRST)
        );
    }
    host.fail_read(None);
    let client = host.open().await;
    for (lid, rank) in [(NEXT, 3), (FIRST, 4)] {
        client
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                PHONE,
                rank,
                LearningSource::Usync,
            ))
            .await;
        host.fail_read(Some(lid));
        assert_eq!(
            client.lid_pn_cache.get_current_lid(PHONE).await.as_deref(),
            Some(lid)
        );
        host.fail_read(None);
    }
}

#[tokio::test]
async fn failed_retirement_cannot_install_a_device_route_over_an_unknown_owner() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    for (lid, rank) in [(FIRST, 1), (NEXT, 2)] {
        cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                PHONE,
                rank,
                LearningSource::Usync,
            ))
            .await;
    }
    cache.evict_contact_hash_for_tests(PHONE).await;
    host.fail_read(Some(PHONE));
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            OTHER,
            3,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(Some(NEXT));
    assert_eq!(cache.get_current_lid(PHONE).await.as_deref(), Some(NEXT));
    assert!(
        cache
            .lid_for_contact_hash(contact_notification_hash(PHONE))
            .await
            .is_none()
    );
}

#[tokio::test]
async fn host_reverse_failure_preserves_the_forward_session_address() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    client
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            1,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(Some(FIRST));
    for device in [0, 3] {
        let phone = Jid::pn(PHONE).with_device(device);
        assert_eq!(
            client.resolve_encryption_jid(&phone).await,
            Jid::lid(FIRST).with_device(device)
        );
    }
    assert!(
        client
            .lid_pn_cache
            .phone_alias_retired(&row(FIRST, PHONE, 1))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn host_reverse_peer_seed_cannot_retire_a_confirmed_phone() {
    let store = Arc::new(FailingCacheStore::default());
    let config = || {
        CacheConfig::default()
            .with_cache_stores(CacheStores::default().with_lid_pn_cache(store.clone()))
    };
    let client = configured(config()).await;
    let cache = &client.lid_pn_cache;
    let stored = row(FIRST, PHONE, 1);
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&stored)
        .await
        .unwrap();
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            1,
            LearningSource::Usync,
        ))
        .await;
    for rank in [2, 3] {
        cache.evict_reverse_for_tests(FIRST).await;
        cache
            .add(&LidPnEntry::with_timestamp(
                FIRST,
                OTHER,
                rank,
                LearningSource::PeerLidMessage,
            ))
            .await;
        assert_eq!(cache.get_current_lid(PHONE).await.as_deref(), Some(FIRST));
        assert!(!cache.phone_alias_retired(&stored).await.unwrap());
        let restarted = configured(config()).await;
        assert_eq!(
            restarted
                .lid_pn_cache
                .get_current_lid(PHONE)
                .await
                .as_deref(),
            Some(FIRST)
        );
        assert!(
            !restarted
                .lid_pn_cache
                .phone_alias_retired(&stored)
                .await
                .unwrap()
        );
    }
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            OTHER,
            4,
            LearningSource::Usync,
        ))
        .await;
    assert!(cache.phone_alias_retired(&stored).await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn recovery_deadline_cannot_interrupt_an_admitted_local_pair() {
    let client = bounded().await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(FIRST, PHONE, 1))
        .await
        .unwrap();
    let shutdown = client.connection_shutdown_signal();
    let scope = crate::client::NotificationScope::new(
        client.connection_generation.load(Ordering::Acquire),
        &shutdown,
    );
    let binding = client.device_sync_account_and_revision();
    let cache = &client.lid_pn_cache;
    let reader = cache.hold_phone_read_for_test().await;
    let mut recovery = std::pin::pin!(client.recover_device_phone_hash(PHONE, scope, &binding));
    assert!(futures::poll!(recovery.as_mut()).is_pending());
    assert_eq!(cache.get_phone_number(FIRST).await.as_deref(), Some(PHONE));
    tokio::time::advance(Duration::from_secs(6)).await;
    assert!(futures::poll!(recovery.as_mut()).is_pending());
    drop(reader);
    assert_eq!(recovery.await.unwrap().as_deref(), Some(FIRST));
    assert_eq!(cache.get_current_lid(PHONE).await.as_deref(), Some(FIRST));
}

#[tokio::test]
async fn historical_adoption_preserves_a_newer_peer_observation() {
    let client = bounded().await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(FIRST, PHONE, -1))
        .await
        .unwrap();
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            OTHER,
            3,
            LearningSource::PeerLidMessage,
        ))
        .await;
    for _ in 0..2 {
        let guard = cache.lock_mutation().await;
        client
            .stage_durable_phone_owner(row(FIRST, PHONE, -1), &guard)
            .await;
        assert_eq!(cache.get_phone_number(FIRST).await.as_deref(), Some(OTHER));
        assert!(cache.get_current_lid(PHONE).await.is_none());
        drop(guard);
        assert!(client.cold_dm_wire_lid(PHONE).await.is_none());
        assert!(
            client
                .get_lid_pn_entry_by_user(PHONE, false)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(cache.get_phone_number(FIRST).await.as_deref(), Some(OTHER));
    }
}

#[tokio::test]
async fn historical_adoption_defers_discovery_until_the_first_confirmation() {
    let client = bounded().await;
    let cache = &client.lid_pn_cache;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(FIRST, PHONE, -1))
        .await
        .unwrap();
    {
        let guard = cache.lock_mutation().await;
        client.record_durable_adoption(FIRST, PHONE, &guard).await;
    }
    assert_eq!(cache.get_current_lid(PHONE).await.as_deref(), Some(FIRST));
    assert!(!cache.has_pending_discovery_migration(PHONE, FIRST).await);
    assert!(matches!(
        client
            .record_lid_pn_in_memory(FIRST, PHONE, LearningSource::Usync)
            .await,
        RecordOutcome::Written {
            work: MigrationWork::Full,
            ..
        }
    ));
    assert!(cache.has_pending_discovery_migration(PHONE, FIRST).await);
}

#[tokio::test]
async fn retained_device_route_preserves_retirement_across_direction_eviction() {
    for evict_before_move in [false, true] {
        let client = bounded().await;
        let cache = &client.lid_pn_cache;
        for (phone, rank) in [(PHONE, 1), (OTHER, 2)] {
            if phone == OTHER && evict_before_move {
                cache.evict_forward_for_tests(PHONE).await;
            }
            cache
                .add(&LidPnEntry::with_timestamp(
                    FIRST,
                    phone,
                    rank,
                    LearningSource::Usync,
                ))
                .await;
        }
        cache.evict_forward_for_tests(PHONE).await;
        cache.evict_reverse_for_tests(FIRST).await;
        cache.evict_contact_hash_for_tests(FIRST).await;
        cache.evict_contact_hash_for_tests(OTHER).await;
        assert_eq!(
            cache
                .lid_for_contact_hash(contact_notification_hash(PHONE))
                .await
                .as_deref(),
            Some(FIRST)
        );
        assert!(
            cache
                .phone_alias_retired(&row(FIRST, PHONE, 1))
                .await
                .unwrap()
        );
        assert!(
            !cache
                .phone_alias_retired(&row(FIRST, PHONE, 3))
                .await
                .unwrap()
        );
        assert!(matches!(
            client
                .record_lid_pn_in_memory(NEXT, PHONE, LearningSource::Usync)
                .await,
            RecordOutcome::Written {
                work: MigrationWork::None,
                ..
            }
        ));
    }
}

#[tokio::test]
async fn historical_replay_never_promotes_a_negative_rank_to_discovery() {
    let client = bounded().await;
    let backend = client.persistence_manager.backend();
    backend
        .put_lid_mapping(&row(NEXT, PHONE, -1))
        .await
        .unwrap();
    let cache = &client.lid_pn_cache;
    for (phone, rank) in [(PHONE, 1), (OTHER, 2)] {
        cache
            .add(&LidPnEntry::with_timestamp(
                FIRST,
                phone,
                rank,
                LearningSource::Usync,
            ))
            .await;
    }
    for _ in 0..2 {
        assert!(matches!(
            client
                .record_lid_pn_in_memory(NEXT, PHONE, LearningSource::MigrationSyncOld)
                .await,
            RecordOutcome::Skipped
        ));
        assert_eq!(
            cache.retired_phone_owner(PHONE).await.as_deref(),
            Some(FIRST)
        );
        assert!(!cache.has_pending_discovery_migration(PHONE, NEXT).await);
    }
}

#[tokio::test]
async fn missing_reverse_evidence_uses_the_stored_reverse_row() {
    for (phone, rank, expected) in [(PHONE, 1, NEXT), (OTHER, 4, FIRST)] {
        let client = bounded().await;
        let backend = client.persistence_manager.backend();
        backend
            .put_lid_mapping(&row(NEXT, phone, rank))
            .await
            .unwrap();
        backend
            .put_lid_mapping(&row(FIRST, PHONE, 2))
            .await
            .unwrap();
        let cache = &client.lid_pn_cache;
        cache
            .add(&LidPnEntry::with_timestamp(
                NEXT,
                PHONE,
                3,
                LearningSource::Usync,
            ))
            .await;
        cache.evict_reverse_for_tests(NEXT).await;
        cache.evict_contact_hash_for_tests(NEXT).await;
        cache.evict_contact_hash_for_tests(PHONE).await;
        let owner = match client.read_durable_phone_hash_owner(PHONE).await.unwrap() {
            DurablePhoneMatch::Stored(row) => row.lid,
            DurablePhoneMatch::Live(entry) => entry.lid.to_string(),
            _ => panic!("the stored reverse row settles ownership"),
        };
        assert_eq!(owner, expected);
    }
}

#[tokio::test]
async fn an_evicted_retry_reports_cache_failure_before_downgrading_the_owner() {
    let store = Arc::new(FailingCacheStore::default());
    let client = configured(
        CacheConfig::default()
            .with_cache_stores(CacheStores::default().with_lid_pn_cache(store.clone())),
    )
    .await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(FIRST, PHONE, 1))
        .await
        .unwrap();
    let guard = client.lid_pn_cache.lock_mutation().await;
    store.fail_get.store(true, Ordering::Release);
    assert!(matches!(
        client
            .record_evicted_forward_retry(NEXT, PHONE, LearningSource::Other, &guard)
            .await,
        Err(MappingLearningError::StoreRead(_))
    ));
}

#[derive(Default)]
struct StalledWrite(std::sync::atomic::AtomicUsize);

#[async_trait::async_trait]
impl CacheStore for StalledWrite {
    async fn get(&self, _: &str, _: &str) -> CacheResult<Option<Vec<u8>>> {
        Ok(None)
    }
    async fn set(&self, _: &str, key: &str, _: &[u8], _: Option<Duration>) -> CacheResult<()> {
        self.0.fetch_add(1, Ordering::Relaxed);
        if key == PHONE {
            std::future::pending().await
        } else {
            Ok(())
        }
    }
    async fn delete(&self, _: &str, _: &str) -> CacheResult<()> {
        Ok(())
    }
    async fn clear(&self, _: &str) -> CacheResult<()> {
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn device_recovery_bounds_host_writes_and_releases_the_mapping_lock() {
    let store = Arc::new(StalledWrite::default());
    let client = configured(
        CacheConfig::default()
            .with_cache_stores(CacheStores::default().with_lid_pn_cache(store.clone())),
    )
    .await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(FIRST, PHONE, 1))
        .await
        .unwrap();
    let shutdown = client.connection_shutdown_signal();
    let scope = crate::client::NotificationScope::new(
        client.connection_generation.load(Ordering::Acquire),
        &shutdown,
    );
    for _ in 0..2 {
        let res = tokio::time::timeout(
            Duration::from_secs(6),
            client.recover_device_phone_hash(
                PHONE,
                scope,
                &client.device_sync_account_and_revision(),
            ),
        )
        .await
        .unwrap();
        assert_eq!(store.0.load(Ordering::Relaxed), 0);
        assert_eq!(res.unwrap().as_deref(), Some(FIRST));
        assert!(client.lid_pn_cache.try_lock_mutation().is_some());
        assert!(client.lid_pn_cache.mutation_generation().is_multiple_of(2));
        assert_eq!(
            client
                .resolve_device_contact_hash(contact_notification_hash(FIRST))
                .await
                .as_deref(),
            Some(FIRST)
        );
    }
}

#[tokio::test]
async fn host_device_recovery_invalidates_in_flight_phone_lookups() {
    let client = configured(CacheConfig::default().with_cache_stores(
        CacheStores::default().with_lid_pn_cache(Arc::new(StalledWrite::default())),
    ))
    .await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(FIRST, PHONE, 1))
        .await
        .unwrap();
    let shutdown = client.connection_shutdown_signal();
    let scope = crate::client::NotificationScope::new(
        client.connection_generation.load(Ordering::Acquire),
        &shutdown,
    );
    let binding = client.device_sync_account_and_revision();
    let before = client.device_topology.current();
    client.schedule_device_phone_hash_recovery(scope, PHONE.into(), true, binding);
    tokio::time::timeout(Duration::from_secs(2), async {
        while !client
            .pending_device_sync
            .contains_for_test(&Jid::lid(FIRST))
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    for user in [PHONE, FIRST] {
        let members = crate::client::member_index::MemberIndex::from_users([user]);
        assert!(
            !client.device_topology.unchanged_for(before, &members),
            "{user}"
        );
    }
}

#[tokio::test]
async fn last_offline_hash_update_retries_even_after_the_preview_counter_clears() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use wacore_binary::builder::NodeBuilder;
    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    probe.fail_before_method = Some((
        "get_pn_mapping",
        Arc::new(std::sync::atomic::AtomicBool::new(true)),
    ));
    let client = create_test_client_with_backend(Arc::new(probe)).await;
    wait_for_lid_pn_startup(&client).await;
    {
        let guard = client.lid_pn_cache.lock_mutation().await;
        client
            .lid_pn_cache
            .remember_unresolved_phone(PHONE.into(), &guard)
            .await;
    }
    client
        .offline_sync_metrics
        .active
        .store(false, Ordering::Release);
    let node = NodeBuilder::new("notification")
        .attr("type", "devices")
        .attr("offline", "1")
        .attr("from", "12025550103@s.whatsapp.net")
        .children([NodeBuilder::new("update")
            .attr("hash", STANDARD.encode(contact_notification_hash(PHONE)))
            .build()])
        .build();
    assert!(
        crate::handlers::notification::handle_devices_notification(&client, &node.as_node_ref())
            .await
    );
    crate::test_utils::poll_until("offline phone retry", || {
        client
            .pending_device_sync
            .contains_for_test(&Jid::pn(PHONE))
    })
    .await;
}
