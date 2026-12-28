use super::tests::{create_test_client, device_ids_of, dm_own_jid, setup_device_record};
use super::*;
use crate::lid_pn_cache::LearningSource;

async fn save_memo_roster(client: &Client, user: &str) -> wacore::store::traits::DeviceListRecord {
    let record = client.device_registry_cache.get(user).await.unwrap();
    client
        .persistence_manager
        .backend()
        .update_device_list((*record).clone())
        .await
        .unwrap();
    (*record).clone()
}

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
    let mut durable_roster = save_memo_roster(&client, old_lid).await;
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

    let previous_topology = client.device_topology.current();
    durable_roster.devices = [
        wacore::store::traits::DeviceInfo::new(0, None),
        wacore::store::traits::DeviceInfo::new(9, None),
    ]
    .into();
    client
        .persistence_manager
        .backend()
        .update_device_list(durable_roster)
        .await
        .unwrap();
    assert_eq!(client.device_topology.current(), previous_topology);
    let updated = client
        .resolve_dm_devices_memoized(&phone, &phone, &own, None, freshness)
        .await
        .unwrap();
    assert_eq!(device_ids_of(updated.devices(), &phone.user), [0, 9]);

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

#[tokio::test]
async fn group_alias_memo_revalidates_a_durable_remap() {
    use crate::store::commands::DeviceCommand;
    use wacore::client::context::GroupRoutingInfo;
    use wacore::store::traits::LidPnMappingEntry;
    use wacore::types::message::AddressingMode;

    let (client, _) = crate::test_utils::create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let own = dm_own_jid();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(own.clone())))
        .await;
    let peer = Jid::pn("15550103205");
    let old_lid = "100000000000205";
    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
            old_lid,
            peer.user.as_str(),
            100,
            LearningSource::Usync,
        ))
        .await;
    setup_device_record(&client, old_lid, &[0, 7]).await;
    let mut durable_roster = save_memo_roster(&client, old_lid).await;
    setup_device_record(&client, &peer.user, &[0, 3]).await;
    setup_device_record(&client, &own.user, &[own.device]).await;
    let group: Jid = "120363000000000096@g.us".parse().unwrap();
    let info = Arc::new(GroupRoutingInfo::new(
        vec![peer.clone(), own.clone()],
        AddressingMode::Pn,
    ));

    let first = client
        .resolve_group_devices_memoized(&group, &info, &own)
        .await
        .unwrap();
    assert_eq!(device_ids_of(first.devices(), &peer.user), [0, 7]);
    let repeat = client
        .resolve_group_devices_memoized(&group, &info, &own)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&first, &repeat));

    let previous_topology = client.device_topology.current();
    durable_roster.devices = [
        wacore::store::traits::DeviceInfo::new(0, None),
        wacore::store::traits::DeviceInfo::new(9, None),
    ]
    .into();
    client
        .persistence_manager
        .backend()
        .update_device_list(durable_roster)
        .await
        .unwrap();
    assert_eq!(client.device_topology.current(), previous_topology);
    let updated = client
        .resolve_group_devices_memoized(&group, &info, &own)
        .await
        .unwrap();
    assert_eq!(device_ids_of(updated.devices(), &peer.user), [0, 9]);

    let topology = client.device_topology.current();
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: "100000000000206".into(),
            phone_number: peer.user.to_string(),
            created_at: 200,
            updated_at: 200,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    assert_eq!(client.device_topology.current(), topology);
    let remapped = client
        .resolve_group_devices_memoized(&group, &info, &own)
        .await
        .unwrap();
    assert_eq!(device_ids_of(remapped.devices(), &peer.user), [0, 3]);
    assert!(!Arc::ptr_eq(&first, &remapped));
}
