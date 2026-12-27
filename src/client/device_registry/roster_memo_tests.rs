use super::tests::{create_test_client, device_ids_of, dm_own_jid, setup_device_record};
use super::*;
use crate::lid_pn_cache::LearningSource;

#[tokio::test]
async fn dm_alias_memo_revalidates_a_durable_remap() {
    use wacore::store::traits::LidPnMappingEntry;

    let client = create_test_client().await;
    crate::test_utils::wait_for_lid_pn_startup(&client).await;
    let phone = Jid::pn("15550103178");
    let old_lid = "100000000000178";
    let own = dm_own_jid();
    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
            old_lid,
            phone.user.as_str(),
            100,
            LearningSource::Usync,
        ))
        .await;
    setup_device_record(&client, old_lid, &[0, 7]).await;
    setup_device_record(&client, &phone.user, &[0, 3]).await;
    setup_device_record(&client, &own.user, &[own.device]).await;

    let freshness = crate::cache::Freshness::CachePreferred;
    let first = client
        .resolve_dm_devices_memoized(&phone, &phone, &own, None, freshness)
        .await
        .unwrap();
    assert_eq!(device_ids_of(first.devices(), &phone.user), [0, 7]);
    let repeat = client
        .resolve_dm_devices_memoized(&phone, &phone, &own, None, freshness)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&first, &repeat));

    let topology = client.device_topology.current();
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: "100000000000179".into(),
            phone_number: phone.user.to_string(),
            created_at: 200,
            updated_at: 200,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    assert_eq!(client.device_topology.current(), topology);

    let remapped = client
        .resolve_dm_devices_memoized(&phone, &phone, &own, None, freshness)
        .await
        .unwrap();
    assert_eq!(device_ids_of(remapped.devices(), &phone.user), [0, 3]);
    assert!(!Arc::ptr_eq(&first, &remapped));
}
