use super::{AppStateClientPersistence, Client};
use crate::lid_pn_cache::{ContactMapping, LearningSource};
use std::collections::HashMap;
use std::sync::Arc;
use wacore::store::error::{Result, StoreError};

impl AppStateClientPersistence {
    pub(super) async fn persist_observed_lid_pn_mappings(
        &self,
        mappings: Vec<(String, String)>,
    ) -> Result<()> {
        self.mapping_client()?
            .add_lid_pn_mappings(mappings, LearningSource::Other)
            .await
            .map(|_| ())
            .map_err(|error| StoreError::Io(std::io::Error::other(error.to_string())))
    }

    pub(super) async fn persist_contact_observations(
        &self,
        mappings: Vec<(String, String)>,
    ) -> Result<()> {
        let client = self.mapping_client()?;
        let runtime = client.runtime.clone();
        let (finished, completion) = futures::channel::oneshot::channel();
        runtime.spawn_detached(Box::pin(async move {
            let result = persist_contact_observations(&client, mappings).await;
            if let Err(Err(error)) = finished.send(result) {
                log::warn!("Background app-state contact mapping failed: {error}");
            }
        }));
        completion.await.map_err(|_| {
            StoreError::Io(std::io::Error::other("app-state contact mapper stopped"))
        })?
    }

    fn mapping_client(&self) -> Result<Arc<Client>> {
        self.client.upgrade().ok_or_else(|| {
            StoreError::Io(std::io::Error::other(
                "app-state client dropped before mapping persistence",
            ))
        })
    }
}

async fn persist_contact_observations(
    client: &Arc<Client>,
    mut mappings: Vec<(String, String)>,
) -> Result<()> {
    // A SET is only observational. Multiple claims in one segment cannot
    // decide a vacant binding by the order in which the learner sees them.
    mappings.sort_unstable();
    mappings.dedup();
    let competing: Vec<bool> = {
        let mut lids = HashMap::new();
        let mut phones = HashMap::new();
        for (lid, phone) in &mappings {
            *lids.entry(lid.as_str()).or_insert(0_usize) += 1;
            *phones.entry(phone.as_str()).or_insert(0_usize) += 1;
        }
        mappings
            .iter()
            .map(|(lid, phone)| lids[lid.as_str()] > 1 || phones[phone.as_str()] > 1)
            .collect()
    };
    let guard = client.lid_pn_cache.lock_mutation().await;
    let backend = client.persistence_manager.backend();
    let mut seeds = Vec::new();
    let mut confirmations = Vec::new();
    let mut reconcile = Vec::new();
    // The reverse cache can still be cold or have evicted the LID. An
    // observation may seed a vacant pair but cannot replace stored ownership.
    for ((lid, phone), competing) in mappings.into_iter().zip(competing) {
        if competing {
            reconcile.push(phone);
            continue;
        }
        let cache = &client.lid_pn_cache;
        // Either index can prove a conflict. A cache error matters only if
        // storage leaves the observation eligible for publication.
        let Some(candidate) = cache.contact_candidate(&lid, &phone).await.transpose() else {
            reconcile.push(phone);
            continue;
        };
        let wacore::store::traits::LidPnMappingSnapshot { by_lid, by_phone } =
            backend.get_lid_pn_mapping_snapshot(&phone, &lid).await?;
        if by_lid
            .as_ref()
            .is_some_and(|row| row.phone_number != phone || row.lid != lid)
            || by_phone
                .as_ref()
                .is_some_and(|row| row.lid != lid || row.phone_number != phone)
        {
            reconcile.push(phone);
            continue;
        }
        let candidate = candidate?;
        let Some(stored) = by_lid.filter(crate::lid_pn_cache::is_historical_mapping) else {
            // Replay can still owe migration after a partial batch write.
            if candidate.still_current().await? {
                seeds.push((lid, phone));
            } else {
                reconcile.push(phone);
            }
            continue;
        };
        match candidate.resolve(stored.updated_at).await? {
            ContactMapping::Conflict => reconcile.push(phone),
            ContactMapping::Compatible => {
                if by_phone.is_some_and(|row| row.updated_at == stored.updated_at) {
                    client.restore_historical_route(stored, &guard).await;
                }
            }
            ContactMapping::Owner(entry) => {
                if cache.has_pending_discovery_migration(&phone, &lid).await {
                    confirmations.push(entry);
                }
            }
        }
    }
    if !seeds.is_empty() || !confirmations.is_empty() {
        client
            .learn_lid_pn_mappings_batch_guarded(
                seeds,
                crate::client::GuardedBatch::Contacts { confirmations },
                &guard,
            )
            .await
            .map_err(|error| StoreError::Io(std::io::Error::other(error.to_string())))?;
    }
    drop(guard);
    reconcile.sort_unstable();
    reconcile.dedup();
    client.spawn_lid_usync_reconcile(reconcile);
    Ok(())
}

#[cfg(test)]
mod concurrent;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{create_test_client, wait_for_lid_pn_startup};
    use wacore::appstate_sync::AppStateMutationPersistence;
    use wacore::store::traits::LidPnMappingEntry;

    #[tokio::test]
    async fn cached_contact_conflicts_bypass_unavailable_storage() {
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
        probe.fail_before_method = Some(("get_lid_mapping", fail.clone()));
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        wait_for_lid_pn_startup(&client).await;
        let lid = "100000000000101";
        let phone = "12025550101";
        client
            .lid_pn_cache
            .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                lid,
                phone,
                1,
                LearningSource::Usync,
            ))
            .await;
        fail.store(true, std::sync::atomic::Ordering::Release);
        for (observed, number) in [(lid, "12025550102"), ("100000000000102", phone)] {
            persist_contact_observations(&client, vec![(observed.into(), number.into())])
                .await
                .unwrap();
        }
        assert!(
            persist_contact_observations(&client, vec![(lid.into(), phone.into())])
                .await
                .is_err()
        );
        assert_eq!(
            client.lid_pn_cache.get_current_lid(phone).await.as_deref(),
            Some(lid)
        );
    }

    #[tokio::test]
    async fn contact_replay_retries_a_live_confirmation_over_historical_storage() {
        retry_live_confirmation(ReplayCache::Local).await;
    }

    #[tokio::test]
    async fn contact_replay_recovers_a_reverse_only_confirmation_after_a_failed_write() {
        retry_live_confirmation(ReplayCache::ForwardEvicted).await;
    }

    #[tokio::test]
    async fn replay_keeps_the_newer_rank_when_one_host_write_fails() {
        for key in ["12025550101", "100000000000102"] {
            retry_live_confirmation(ReplayCache::FailedWrite(key)).await;
        }
    }

    enum ReplayCache {
        Local,
        ForwardEvicted,
        FailedWrite(&'static str),
    }

    async fn retry_live_confirmation(mode: ReplayCache) {
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let failing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        probe.fail_before_method = Some(("put_lid_mappings_reporting", failing.clone()));
        let store = Arc::new(crate::test_utils::FailingCacheStore::default());
        let config = if matches!(mode, ReplayCache::Local) {
            crate::cache_config::CacheConfig::default()
        } else {
            crate::cache_config::CacheConfig::default().with_cache_stores(
                crate::cache_config::CacheStores::default().with_lid_pn_cache(store.clone()),
            )
        };
        let (client, _) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::TokioRuntime),
            config,
        )
        .await;
        wait_for_lid_pn_startup(&client).await;
        let backend = client.persistence_manager.backend();
        let lid = "100000000000102";
        let phone = "12025550101";
        backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.into(),
                phone_number: phone.into(),
                created_at: -1,
                updated_at: -1,
                learning_source: LearningSource::MigrationSyncOld.as_str().into(),
            })
            .await
            .unwrap();
        if let ReplayCache::FailedWrite(key) = mode {
            persist_contact_observations(&client, vec![(lid.into(), phone.into())])
                .await
                .unwrap();
            store.fail_set_for_keys.lock().unwrap().push(key.into());
        }
        failing.store(true, std::sync::atomic::Ordering::Release);
        assert!(
            client
                .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
                .await
                .is_err()
        );
        failing.store(false, std::sync::atomic::Ordering::Release);
        store.fail_set_for_keys.lock().unwrap().clear();
        assert!(
            client
                .lid_pn_cache
                .has_pending_discovery_migration(phone, lid)
                .await
        );
        for _ in 0..2 {
            if matches!(mode, ReplayCache::ForwardEvicted) {
                client.lid_pn_cache.evict_forward_for_tests(phone).await;
                assert_eq!(
                    client.lid_pn_cache.get_phone_number(lid).await.as_deref(),
                    Some(phone)
                );
                assert!(client.lid_pn_cache.get_current_lid(phone).await.is_none());
            }
            persist_contact_observations(&client, vec![(lid.into(), phone.into())])
                .await
                .unwrap();
            let stored = backend.get_lid_mapping(lid).await.unwrap().unwrap();
            assert_eq!(stored.learning_source, LearningSource::Usync.as_str());
            assert!(stored.updated_at > 0);
        }
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while client
                .lid_pn_cache
                .has_pending_discovery_migration(phone, lid)
                .await
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn historical_replay_preserves_a_newer_reverse_owner_after_restart() {
        for (forward, reverse) in [(false, true), (true, true), (true, false)] {
            check_reopened_owner(forward, reverse).await;
        }
    }

    async fn check_reopened_owner(forward: bool, reverse: bool) {
        let store = Arc::new(crate::test_utils::FailingCacheStore::default());
        let config = crate::cache_config::CacheConfig::default().with_cache_stores(
            crate::cache_config::CacheStores::default().with_lid_pn_cache(store),
        );
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let open = async || {
            let (client, _) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
                backend.clone(),
                Arc::new(crate::TokioRuntime),
                config.clone(),
            )
            .await;
            wait_for_lid_pn_startup(&client).await;
            client
        };
        let lid = "100000000000102";
        let phone = "12025550101";
        let first = open().await;
        first
            .lid_pn_cache
            .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                lid,
                phone,
                3,
                LearningSource::Usync,
            ))
            .await;
        if !forward {
            first.lid_pn_cache.evict_forward_for_tests(phone).await;
        }
        if !reverse {
            first.lid_pn_cache.evict_reverse_for_tests(lid).await;
        }
        drop(first);
        let client = open().await;
        client
            .persistence_manager
            .backend()
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.into(),
                phone_number: phone.into(),
                created_at: -1,
                updated_at: -1,
                learning_source: LearningSource::MigrationSyncOld.as_str().into(),
            })
            .await
            .unwrap();
        for _ in 0..2 {
            persist_contact_observations(&client, vec![(lid.into(), phone.into())])
                .await
                .unwrap();
            let cache = &client.lid_pn_cache;
            let expected = (3, LearningSource::Usync);
            assert_eq!(
                cache
                    .get_entry_by_lid(lid)
                    .await
                    .map(|row| (row.created_at, row.learning_source)),
                reverse.then_some(expected)
            );
            assert_eq!(
                cache
                    .get_entry_by_phone(phone)
                    .await
                    .map(|row| (row.created_at, row.learning_source)),
                forward.then_some(expected)
            );
        }
    }

    #[tokio::test]
    async fn pair_marker_alone_blocks_historical_replay_after_restart() {
        let store = Arc::new(crate::test_utils::FailingCacheStore::default());
        let open = async || {
            let config = crate::cache_config::CacheConfig::default().with_cache_stores(
                crate::cache_config::CacheStores::default().with_lid_pn_cache(store.clone()),
            );
            let (client, _) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
                Arc::new(wacore::store::InMemoryBackend::new()),
                Arc::new(crate::TokioRuntime),
                config,
            )
            .await;
            wait_for_lid_pn_startup(&client).await;
            client
        };
        let lid = "100000000000102";
        let phone = "12025550101";
        let client = open().await;
        for (number, rank) in [(phone, 1), ("12025550102", 2)] {
            client
                .lid_pn_cache
                .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                    lid,
                    number,
                    rank,
                    LearningSource::Usync,
                ))
                .await;
        }
        drop(client);
        {
            let mut records = store.map.lock().unwrap();
            let retired = records
                .remove(&("lid_pn_by_pn".into(), phone.into()))
                .unwrap();
            records.clear();
            records.insert(
                ("lid_pn_by_pn".into(), format!("retired:{phone}:{lid}")),
                retired,
            );
        }
        let client = open().await;
        client
            .persistence_manager
            .backend()
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.into(),
                phone_number: phone.into(),
                created_at: -1,
                updated_at: -1,
                learning_source: LearningSource::MigrationSyncOld.as_str().into(),
            })
            .await
            .unwrap();
        for _ in 0..2 {
            persist_contact_observations(&client, vec![(lid.into(), phone.into())])
                .await
                .unwrap();
            assert!(client.lid_pn_cache.get_current_lid(phone).await.is_none());
            assert!(
                client
                    .get_lid_pn_entry_by_user(phone, false)
                    .await
                    .unwrap()
                    .is_none()
            );
            client.warm_up_lid_pn_cache().await.unwrap();
            assert!(client.lid_pn_cache.get_current_lid(phone).await.is_none());
        }
    }

    #[tokio::test]
    async fn replay_of_a_promoted_historical_alias_preserves_its_rank() {
        let client = create_test_client().await;
        wait_for_lid_pn_startup(&client).await;
        let backend = client.persistence_manager.backend();
        let lid = "100000000000102";
        let phone = "12025550101";
        let row = LidPnMappingEntry {
            lid: lid.into(),
            phone_number: phone.into(),
            created_at: -1,
            updated_at: -1,
            learning_source: LearningSource::MigrationSyncOld.as_str().into(),
        };
        backend.put_lid_mapping(&row).await.unwrap();
        for _ in 0..2 {
            client.lid_pn_cache.clear().await;
            persist_contact_observations(&client, vec![(lid.into(), phone.into())])
                .await
                .unwrap();
            let stored = backend.get_lid_mapping(lid).await.unwrap().unwrap();
            assert_eq!(stored.updated_at, row.updated_at);
            assert_eq!(stored.learning_source, row.learning_source);
            assert_eq!(
                client
                    .resolve_encryption_jid(&crate::Jid::pn(phone).with_device(3))
                    .await,
                crate::Jid::lid(lid).with_device(3)
            );
            assert!(
                !client
                    .lid_pn_cache
                    .has_pending_discovery_migration(phone, lid)
                    .await
            );
        }
    }

    #[tokio::test]
    async fn a_contact_batch_does_not_seed_a_pair_with_competing_claims() {
        let client = create_test_client().await;
        wait_for_lid_pn_startup(&client).await;
        let adapter = AppStateClientPersistence {
            client: Arc::downgrade(&client),
            persistence: Arc::clone(&client.persistence_manager),
        };
        adapter
            .persist_contact_lid_pn_mappings(
                [
                    ("111111111111111", "12025550111"),
                    ("111111111111112", "12025550111"),
                    ("111111111111113", "12025550112"),
                    ("111111111111113", "12025550113"),
                    ("111111111111114", "12025550114"),
                    ("111111111111114", "12025550114"),
                ]
                .into_iter()
                .map(|(lid, phone)| (lid.into(), phone.into()))
                .collect(),
            )
            .await
            .unwrap();
        let rows = client
            .persistence_manager
            .backend()
            .get_all_lid_mappings()
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].lid, "111111111111114");
        assert_eq!(rows[0].phone_number, "12025550114");
    }

    #[tokio::test]
    async fn contacts_cannot_replace_either_durable_owner_in_a_cold_cache() {
        let client = create_test_client().await;
        wait_for_lid_pn_startup(&client).await;
        let adapter = AppStateClientPersistence {
            client: Arc::downgrade(&client),
            persistence: Arc::clone(&client.persistence_manager),
        };
        let lid = "111111111111111";
        let other_lid = "111111111111112";
        let current_phone = "12025550111";
        let other_phone = "12025550112";
        let backend = client.persistence_manager.backend();
        backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.into(),
                phone_number: current_phone.into(),
                created_at: 1,
                updated_at: 1,
                learning_source: "usync".into(),
            })
            .await
            .unwrap();
        for pair in [(lid, other_phone), (other_lid, current_phone)] {
            adapter
                .persist_contact_lid_pn_mappings(vec![(pair.0.into(), pair.1.into())])
                .await
                .unwrap();
            assert_eq!(
                backend
                    .get_lid_mapping(lid)
                    .await
                    .unwrap()
                    .unwrap()
                    .phone_number,
                current_phone
            );
            assert_eq!(
                backend
                    .get_pn_mapping(current_phone)
                    .await
                    .unwrap()
                    .unwrap()
                    .lid,
                lid
            );
        }
        assert!(backend.get_lid_mapping(other_lid).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn contact_replay_preserves_a_live_correction_when_the_old_forward_row_survives() {
        use crate::lid_pn_cache::LidPnEntry;

        let client = create_test_client().await;
        wait_for_lid_pn_startup(&client).await;
        let adapter = AppStateClientPersistence {
            client: Arc::downgrade(&client),
            persistence: Arc::clone(&client.persistence_manager),
        };
        let lid = "111111111111111";
        let old = "12025550111";
        let new = "12025550112";
        let backend = client.persistence_manager.backend();
        backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.into(),
                phone_number: old.into(),
                created_at: 1,
                updated_at: 1,
                learning_source: "usync".into(),
            })
            .await
            .unwrap();
        let cache = &client.lid_pn_cache;
        for (phone, at) in [(old, 1), (new, 2)] {
            cache
                .add(&LidPnEntry::with_timestamp(
                    lid,
                    phone,
                    at,
                    LearningSource::Usync,
                ))
                .await;
        }
        assert!(cache.get_current_lid(old).await.is_none());
        assert_eq!(cache.retired_phone_owner(old).await.as_deref(), Some(lid));
        adapter
            .persist_contact_lid_pn_mappings(vec![(lid.into(), old.into())])
            .await
            .unwrap();
        assert_eq!(cache.get_phone_number(lid).await.as_deref(), Some(new));
        cache.evict_reverse_for_tests(lid).await;
        cache.evict_forward_for_tests(new).await;
        adapter
            .persist_contact_lid_pn_mappings(vec![(lid.into(), old.into())])
            .await
            .unwrap();
        assert!(cache.get_phone_number(lid).await.is_none());
    }

    #[tokio::test]
    async fn a_retired_forward_row_does_not_block_a_new_contact_claim() {
        let client = create_test_client().await;
        wait_for_lid_pn_startup(&client).await;
        let old = "111111111111111";
        let new = "111111111111112";
        let phone = "12025550111";
        client
            .add_lid_pn_mapping(old, phone, LearningSource::Usync)
            .await
            .unwrap();
        client
            .add_lid_pn_mapping(old, "12025550112", LearningSource::Usync)
            .await
            .unwrap();
        let cache = &client.lid_pn_cache;
        assert_eq!(cache.retired_phone_owner(phone).await.as_deref(), Some(old));

        persist_contact_observations(&client, vec![(new.into(), phone.into())])
            .await
            .unwrap();
        let stored = client
            .persistence_manager
            .backend()
            .get_pn_mapping(phone)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.lid, new);
        assert_eq!(cache.get_current_lid(phone).await.as_deref(), Some(new));
    }

    #[tokio::test]
    async fn contacts_resume_an_exact_pair_saved_before_a_partial_batch_failure() {
        let client = create_test_client().await;
        wait_for_lid_pn_startup(&client).await;
        let lid = "111111111111111";
        let phone = "12025550111";
        let other_lid = "111111111111112";
        let other_phone = "12025550112";
        let backend = client.persistence_manager.backend();
        backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.into(),
                phone_number: phone.into(),
                created_at: 1,
                updated_at: 1,
                learning_source: "other".into(),
            })
            .await
            .unwrap();
        let adapter = AppStateClientPersistence {
            client: Arc::downgrade(&client),
            persistence: Arc::clone(&client.persistence_manager),
        };
        assert!(!client.lid_pn_cache.is_persisted(phone, lid).await);
        adapter
            .persist_contact_lid_pn_mappings(vec![
                (lid.into(), phone.into()),
                (other_lid.into(), other_phone.into()),
            ])
            .await
            .unwrap();
        assert!(client.lid_pn_cache.is_persisted(phone, lid).await);
        assert!(
            client
                .lid_pn_cache
                .is_persisted(other_phone, other_lid)
                .await
        );
    }
}
