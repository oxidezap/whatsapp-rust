use super::*;
use crate::cache_config::{CacheConfig, CacheStores};
use crate::lid_pn_cache::LidPnEntry;
use crate::test_utils::{
    FailingCacheStore, create_iq_test_client_with_runtime_and_config, wait_for_lid_pn_startup,
};
use std::sync::atomic::Ordering;
use wacore::store::traits::LidPnMappingEntry;

const LID: &str = "100000000000101";
const PHONE: &str = "12025550101";
const OTHER: &str = "12025550102";

async fn client_with_history(
    store: &Arc<FailingCacheStore>,
    probe: crate::store::release::tests::ProbeBackend,
) -> Arc<Client> {
    let config = CacheConfig::default()
        .with_cache_stores(CacheStores::default().with_lid_pn_cache(store.clone()));
    let (client, _) = create_iq_test_client_with_runtime_and_config(
        Arc::new(probe),
        Arc::new(crate::TokioRuntime),
        config,
    )
    .await;
    wait_for_lid_pn_startup(&client).await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: LID.into(),
            phone_number: PHONE.into(),
            created_at: -1,
            updated_at: -1,
            learning_source: LearningSource::MigrationSyncOld.as_str().into(),
        })
        .await
        .unwrap();
    client
}

#[tokio::test]
async fn durable_conflicts_survive_a_host_read_error() {
    let store = Arc::new(FailingCacheStore::default());
    let client =
        client_with_history(&store, crate::store::release::tests::ProbeBackend::new().0).await;
    store.fail_get.store(true, Ordering::Release);
    for (lid, phone) in [(LID, OTHER), ("100000000000102", PHONE)] {
        persist_contact_observations(&client, vec![(lid.into(), phone.into())])
            .await
            .unwrap();
    }
    assert!(
        persist_contact_observations(&client, vec![(LID.into(), PHONE.into())])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn replay_rechecks_shared_ownership_after_reading_storage() {
    for (lid, phone) in [(LID, OTHER), ("100000000000102", PHONE), (LID, PHONE)] {
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let (entered, observed) = async_channel::bounded(1);
        let (release, gate) = async_channel::bounded(1);
        probe.gate_method = "get_pn_mapping";
        probe.gate_once = true;
        probe.entered = Some(entered);
        probe.gate = Some(gate);
        let store = Arc::new(FailingCacheStore::default());
        let client = client_with_history(&store, probe).await;
        let other =
            client_with_history(&store, crate::store::release::tests::ProbeBackend::new().0).await;
        let replay = tokio::spawn({
            let client = client.clone();
            async move { persist_contact_observations(&client, vec![(LID.into(), PHONE.into())]).await }
        });
        tokio::time::timeout(std::time::Duration::from_secs(3), observed.recv())
            .await
            .unwrap()
            .unwrap();
        other
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                phone,
                7,
                LearningSource::Usync,
            ))
            .await;
        release.send(()).await.unwrap();
        replay.await.unwrap().unwrap();
        let cache = &client.lid_pn_cache;
        let reverse = cache.get_entry_by_lid(lid).await.unwrap();
        assert_eq!(
            (reverse.phone_number.as_ref(), reverse.created_at),
            (phone, 7)
        );
        assert_eq!(cache.get_current_lid(phone).await.as_deref(), Some(lid));
        if phone != PHONE {
            assert!(cache.get_current_lid(PHONE).await.is_none());
        }
        if lid != LID {
            assert!(cache.get_entry_by_lid(LID).await.is_none());
        }
    }
}
