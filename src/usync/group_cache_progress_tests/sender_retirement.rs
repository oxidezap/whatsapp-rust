use super::*;
use crate::store::commands::DeviceCommand;
use crate::store::release::tests::ProbeBackend;
use std::sync::atomic::{AtomicBool, Ordering};

async fn publish_sender(client: &Client, phone: &Jid, lid: &Jid) {
    for command in [
        DeviceCommand::SetId(Some(phone.clone())),
        DeviceCommand::SetLid(Some(lid.clone())),
    ] {
        client.persistence_manager.process_command(command).await;
    }
}

async fn refresh_reply_id(
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
) -> String {
    decode_sent_iq(transport, 0)
        .await
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned()
}

#[tokio::test]
async fn pn_group_refresh_cannot_publish_under_the_replacement_lid() {
    let (mut backend, _) = ProbeBackend::new();
    let storage = Arc::clone(&backend.backend);
    let enabled = Arc::new(AtomicBool::new(false));
    let (release, gate) = async_channel::bounded(1);
    let (entered, parked) = async_channel::bounded(1);
    backend.gate_method = "after:get_devices_batch";
    backend.gate_once = true;
    backend.gate_enabled = Some(Arc::clone(&enabled));
    backend.gate = Some(gate);
    backend.entered = Some(entered);
    let (client, transport) =
        crate::test_utils::create_iq_test_client_with_backend(Arc::new(backend)).await;
    crate::test_utils::wait_for_lid_pn_startup(&client).await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103271");
    let lid = Jid::lid("100000000000271");
    let replacement = Jid::lid("100000000000272");
    publish_sender(&client, &phone, &lid).await;
    seed_adv_primary(&client, &phone).await;
    storage
        .update_device_list(registry_record_with_device(&lid, 7))
        .await
        .unwrap();
    let refresh = tokio::spawn({
        let client = Arc::clone(&client);
        let phone = phone.clone();
        async move {
            client
                .fetch_group_user_devices(&[phone], crate::cache::Freshness::Refresh, None, None)
                .await
        }
    });

    let id = refresh_reply_id(&transport).await;
    enabled.store(true, Ordering::Release);
    let reply = adv_wire_response_with_device(&phone, signed_key_index_bytes(vec![1], 1), 8);
    answer_iq(&client, &id, &reply).await;
    tokio::time::timeout(Duration::from_secs(5), parked.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(client.device_topology.try_lock_registry().is_none());
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(replacement.clone())))
        .await;
    release.send(()).await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        result.err().unwrap().kind(),
        DeviceSyncErrorKind::StaleDeviceResponse
    ));
    assert!(
        storage
            .get_devices(&replacement.user)
            .await
            .unwrap()
            .is_none()
    );
    let original = storage.get_devices(&lid.user).await.unwrap().unwrap();
    assert_eq!(record_device_ids(&original), [0, 7]);
}

#[tokio::test]
async fn omitted_sender_keeps_its_roster_when_a_peer_shares_the_phone_digits() {
    let (client, transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103273");
    let lid = Jid::lid("100000000000273");
    let peer = Jid::lid(phone.user.clone());
    publish_sender(&client, &phone, &lid).await;
    seed_adv_primary(&client, &peer).await;
    let storage = client.persistence_manager.backend();
    storage
        .update_device_list(registry_record_with_device(&lid, 7))
        .await
        .unwrap();
    let refresh = tokio::spawn({
        let client = Arc::clone(&client);
        let phone = phone.clone();
        let peer = peer.clone();
        async move {
            client
                .fetch_group_user_devices(
                    &[phone, peer],
                    crate::cache::Freshness::Refresh,
                    None,
                    None,
                )
                .await
        }
    });

    let id = refresh_reply_id(&transport).await;
    let reply = adv_wire_response_with_device(&peer, signed_key_index_bytes(vec![1], 1), 8);
    answer_iq(&client, &id, &reply).await;
    let result = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(result.devices, [phone.clone(), phone.with_device(7)]);
    assert!(storage.get_devices(&peer.user).await.unwrap().is_none());
    let saved = storage.get_devices(&lid.user).await.unwrap().unwrap();
    assert_eq!(record_device_ids(&saved), [0, 7]);
}

#[tokio::test]
async fn retired_group_refresh_releases_guards_during_the_post_commit_peer_read() {
    let (mut backend, _) = ProbeBackend::new();
    let storage = Arc::clone(&backend.backend);
    let enabled = Arc::new(AtomicBool::new(false));
    let (release_ack, ack_gate) = async_channel::bounded(1);
    let (ack_started, ack_parked) = async_channel::bounded(1);
    let (_release_read, read_gate) = async_channel::bounded(1);
    let (read_started, read_parked) = async_channel::bounded(1);
    backend.gate_method = "after:update_device_lists";
    backend.gate_once = true;
    backend.gate = Some(ack_gate);
    backend.entered = Some(ack_started);
    backend.second_gate_method = "get_devices_batch";
    backend.second_gate_enabled = Some(Arc::clone(&enabled));
    backend.second_gate = Some(read_gate);
    backend.second_entered = Some(read_started);
    let (client, transport) =
        crate::test_utils::create_iq_test_client_with_backend(Arc::new(backend)).await;
    crate::test_utils::wait_for_lid_pn_startup(&client).await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103274");
    let lid = Jid::lid("100000000000274");
    let peer = Jid::pn("15550103275");
    let omitted = Jid::pn("15550103276");
    publish_sender(&client, &phone, &lid).await;
    seed_adv_primary(&client, &peer).await;
    let refresh = tokio::spawn({
        let client = Arc::clone(&client);
        let peer = peer.clone();
        async move {
            client
                .fetch_group_user_devices(
                    &[phone, peer, omitted],
                    crate::cache::Freshness::Refresh,
                    None,
                    None,
                )
                .await
        }
    });

    let id = refresh_reply_id(&transport).await;
    let reply = adv_wire_response_with_device(&peer, signed_key_index_bytes(vec![1], 1), 8);
    answer_iq(&client, &id, &reply).await;
    tokio::time::timeout(Duration::from_secs(5), ack_parked.recv())
        .await
        .unwrap()
        .unwrap();
    let saved = storage.get_devices(&peer.user).await.unwrap().unwrap();
    assert_eq!(record_device_ids(&saved), [0, 8]);
    enabled.store(true, Ordering::Release);
    release_ack.send(()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), read_parked.recv())
        .await
        .unwrap()
        .unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000000000275"))))
        .await;

    let result = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .expect("retirement cancels the post-commit peer read")
        .unwrap();
    assert!(matches!(
        result.err().unwrap().kind(),
        DeviceSyncErrorKind::StaleDeviceResponse
    ));
    assert!(client.device_topology.try_lock_registry().is_some());
    drop(
        tokio::time::timeout(Duration::from_secs(5), client.lid_pn_cache.lock_mutation())
            .await
            .unwrap(),
    );
}

async fn seed_peer_alias(client: &Client, phone: &Jid, lid: &Jid) {
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};
    use wacore::store::traits::LidPnMappingEntry;

    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: lid.user.to_string(),
            phone_number: phone.user.to_string(),
            created_at: 100,
            updated_at: 100,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    client
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            lid.user.as_str(),
            phone.user.as_str(),
            100,
            LearningSource::Usync,
        ))
        .await;
}

fn group_roster_reply(rows: Vec<wacore_binary::Node>) -> wacore_binary::Node {
    NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list").children(rows).build()])
            .build()])
        .build()
}

fn signed_roster_row(user: &Jid, device: u16) -> wacore_binary::Node {
    adv_wire_response_with_device(user, signed_key_index_bytes(vec![1], 1), device)
        .get_optional_child("usync")
        .unwrap()
        .get_optional_child("list")
        .unwrap()
        .children()
        .unwrap()[0]
        .clone()
}

#[tokio::test]
async fn peer_alias_collision_leaves_other_group_replies_publishable() {
    let (client, transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103281");
    let own_lid = Jid::lid("100000000000281");
    let peer = Jid::pn("15550103282");
    let peer_lid = Jid::lid(phone.user.clone());
    let unrelated = Jid::pn("15550103283");
    publish_sender(&client, &phone, &own_lid).await;
    seed_peer_alias(&client, &peer, &peer_lid).await;
    seed_adv_primary(&client, &unrelated).await;
    let storage = client.persistence_manager.backend();
    storage
        .update_device_list(registry_record_with_device(&phone, 7))
        .await
        .unwrap();
    storage
        .update_device_list(registry_record_with_device(&peer, 9))
        .await
        .unwrap();

    let refresh = tokio::spawn({
        let client = Arc::clone(&client);
        let users = [phone.clone(), peer.clone(), unrelated.clone()];
        async move {
            client
                .fetch_group_user_devices(&users, crate::cache::Freshness::Refresh, None, None)
                .await
        }
    });
    let id = refresh_reply_id(&transport).await;
    let reply = group_roster_reply(vec![
        signed_roster_row(&peer, 8),
        signed_roster_row(&unrelated, 3),
    ]);
    answer_iq(&client, &id, &reply).await;
    let result = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert!(result.devices.contains(&phone.with_device(7)));
    assert!(result.devices.contains(&peer.with_device(9)));
    assert!(!result.devices.contains(&peer.with_device(7)));
    assert!(!result.devices.contains(&peer.with_device(8)));
    assert!(result.devices.contains(&unrelated.with_device(3)));
    let original = storage.get_devices(&phone.user).await.unwrap().unwrap();
    assert_eq!(record_device_ids(&original), [0, 7]);
    let committed = storage.get_devices(&unrelated.user).await.unwrap().unwrap();
    assert_eq!(record_device_ids(&committed), [0, 3]);
}

#[tokio::test]
async fn pn_group_refresh_projects_saved_sender_devices_when_the_group_lists_its_lid() {
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (client, transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103285");
    let lid = Jid::lid("100000000000001");
    publish_sender(&client, &phone, &lid).await;
    client
        .persistence_manager
        .backend()
        .update_device_list(registry_record_with_device(&lid, 7))
        .await
        .unwrap();
    let routing = GroupRoutingInfo::new(vec![lid], AddressingMode::Pn);
    let refresh = tokio::spawn({
        let client = Arc::clone(&client);
        let phone = phone.clone();
        async move {
            client
                .resolve_group_devices_uncached(&routing, &phone, crate::cache::Freshness::Refresh)
                .await
        }
    });
    let id = refresh_reply_id(&transport).await;
    answer_iq(&client, &id, &group_roster_reply(Vec::new())).await;
    let result = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert!(result.devices().contains(&phone.with_device(7)));
    assert!(
        result
            .devices()
            .iter()
            .all(|device| device.server.is_pn_family())
    );
}

#[tokio::test]
async fn lid_group_refresh_reads_a_colliding_peer_from_its_verified_phone_key() {
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (client, transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103286");
    let lid = Jid::lid("100000000000286");
    let peer_lid = Jid::lid(phone.user.clone());
    let peer_phone = Jid::pn("15550103287");
    publish_sender(&client, &phone, &lid).await;
    seed_peer_alias(&client, &peer_phone, &peer_lid).await;
    seed_adv_primary(&client, &peer_lid).await;
    let storage = client.persistence_manager.backend();
    storage
        .update_device_list(registry_record_with_device(&phone, 7))
        .await
        .unwrap();
    storage
        .update_device_list(registry_record_with_device(&peer_phone, 9))
        .await
        .unwrap();

    let routing = GroupRoutingInfo::with_lid_to_pn_map(
        vec![lid.clone(), peer_lid.clone()],
        AddressingMode::Lid,
        std::collections::HashMap::from([(peer_lid.user.clone(), peer_phone)]),
    );
    let refresh = tokio::spawn({
        let client = Arc::clone(&client);
        let lid = lid.clone();
        async move {
            client
                .resolve_group_devices_uncached(&routing, &lid, crate::cache::Freshness::Refresh)
                .await
        }
    });
    let id = refresh_reply_id(&transport).await;
    answer_iq(&client, &id, &group_roster_reply(Vec::new())).await;
    let result = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert!(result.devices().contains(&lid.with_device(7)));
    assert!(result.devices().contains(&peer_lid.with_device(9)));
    assert!(!result.devices().contains(&peer_lid.with_device(7)));
}

#[tokio::test]
async fn group_refresh_admits_verified_replacement_for_a_colliding_cached_alias() {
    let (client, transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103291");
    let lid = Jid::lid("100000000000291");
    let peer = Jid::pn("15550103292");
    let old_alias = Jid::lid(phone.user.clone());
    let replacement = Jid::lid("100000000000292");
    publish_sender(&client, &phone, &lid).await;
    seed_peer_alias(&client, &peer, &old_alias).await;
    seed_adv_primary(&client, &peer).await;
    let storage = client.persistence_manager.backend();
    storage
        .update_device_list(registry_record_with_device(&phone, 7))
        .await
        .unwrap();

    let refresh = tokio::spawn({
        let client = Arc::clone(&client);
        let users = [phone.clone(), peer.clone()];
        async move {
            client
                .fetch_group_user_devices(&users, crate::cache::Freshness::Refresh, None, None)
                .await
        }
    });
    let id = refresh_reply_id(&transport).await;
    let row = signed_roster_row(&peer, 8);
    let reply = group_roster_reply(vec![
        NodeBuilder::new("user")
            .attr("jid", &peer)
            .children([
                row.get_optional_child("devices").unwrap().clone(),
                NodeBuilder::new("lid").attr("val", &replacement).build(),
            ])
            .build(),
    ]);
    answer_iq(&client, &id, &reply).await;
    let result = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert!(result.devices.contains(&peer.with_device(8)));
    assert!(result.devices.contains(&phone.with_device(7)));
    assert!(!result.devices.contains(&peer.with_device(7)));
    let saved = storage
        .get_devices(&replacement.user)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record_device_ids(&saved), [0, 8]);
    let own = storage.get_devices(&phone.user).await.unwrap().unwrap();
    assert_eq!(record_device_ids(&own), [0, 7]);
}

#[tokio::test]
async fn strict_status_refresh_rejects_a_recipient_lost_to_a_storage_collision() {
    let (client, transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103293");
    let lid = Jid::lid("100000000000293");
    let peer = Jid::lid(phone.user.clone());
    publish_sender(&client, &phone, &lid).await;
    let (_, revision) = client.device_sync_account_and_revision();
    let refresh = tokio::spawn({
        let client = Arc::clone(&client);
        let peer = peer.clone();
        let phone = phone.clone();
        async move {
            client
                .fetch_status_devices_for_paired_sender(
                    &lid,
                    &phone,
                    revision,
                    vec![phone.clone(), peer],
                    crate::cache::Freshness::Refresh,
                )
                .await
        }
    });
    let id = refresh_reply_id(&transport).await;
    let rows = [&phone, &peer]
        .into_iter()
        .map(|user| {
            NodeBuilder::new("user")
                .attr("jid", user)
                .children([NodeBuilder::new("devices")
                    .children([NodeBuilder::new("device-list")
                        .children([NodeBuilder::new("device").attr("id", "0").build()])
                        .build()])
                    .build()])
                .build()
        })
        .collect();
    answer_iq(&client, &id, &group_roster_reply(rows)).await;
    let result = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .unwrap()
        .unwrap();

    assert!(matches!(
        result,
        Err(error) if matches!(error.kind(), DeviceSyncErrorKind::EmptyDeviceListForUser(user) if user == &peer)
    ));
}

#[tokio::test]
async fn strict_status_refresh_matches_returned_primaries_using_the_reply_mapping() {
    let (client, transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103294");
    let lid = Jid::lid("100000000000294");
    let peer_phone = Jid::pn("15550103295");
    let peer_lid = Jid::lid("100000000000295");
    publish_sender(&client, &phone, &lid).await;
    seed_adv_primary(&client, &peer_lid).await;
    let mut saved = registry_record_with_device(&peer_lid, 7);
    saved.timestamp = 1_800_000_000;
    saved.phash = Some(mark_signed_phash(None));
    client
        .persistence_manager
        .backend()
        .update_device_list(saved)
        .await
        .unwrap();
    let (_, revision) = client.device_sync_account_and_revision();
    let refresh = tokio::spawn({
        let client = Arc::clone(&client);
        let phone = phone.clone();
        let peer_phone = peer_phone.clone();
        async move {
            client
                .fetch_status_devices_for_paired_sender(
                    &lid,
                    &phone,
                    revision,
                    vec![phone.clone(), peer_phone],
                    crate::cache::Freshness::Refresh,
                )
                .await
        }
    });
    let id = refresh_reply_id(&transport).await;
    let signed = signed_roster_row(&peer_lid, 8);
    let peer = NodeBuilder::new("user")
        .attr("jid", &peer_lid)
        .attr("pn_jid", &peer_phone)
        .children([signed.get_optional_child("devices").unwrap().clone()])
        .build();
    let own = NodeBuilder::new("user")
        .attr("jid", &phone)
        .children([NodeBuilder::new("devices")
            .children([NodeBuilder::new("device-list")
                .children([NodeBuilder::new("device").attr("id", "0").build()])
                .build()])
            .build()])
        .build();
    answer_iq(&client, &id, &group_roster_reply(vec![own, peer])).await;
    let devices = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert!(devices.contains(&peer_lid));
    assert!(devices.contains(&peer_lid.with_device(7)));
    assert!(!devices.contains(&peer_lid.with_device(8)));
    assert!(
        client
            .lid_pn_cache
            .get_current_lid(&peer_phone.user)
            .await
            .is_none()
    );
}

#[tokio::test]
async fn group_refresh_skips_a_cold_peer_with_a_durably_owned_replacement() {
    use wacore::store::traits::LidPnMappingEntry;

    let (client, transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103296");
    let lid = Jid::lid("100000000000296");
    let cold_peer = Jid::pn("15550103297");
    let old_alias = Jid::lid(phone.user.clone());
    let replacement = Jid::lid("100000000000297");
    let owner = Jid::pn("15550103298");
    let good_peer = Jid::pn("15550103299");

    publish_sender(&client, &phone, &lid).await;
    seed_peer_alias(&client, &cold_peer, &old_alias).await;
    seed_adv_primary(&client, &good_peer).await;
    let storage = client.persistence_manager.backend();
    storage
        .put_lid_mapping(&LidPnMappingEntry {
            lid: replacement.user.to_string(),
            phone_number: owner.user.to_string(),
            created_at: 200,
            updated_at: 200,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();

    let refresh = tokio::spawn({
        let client = Arc::clone(&client);
        let users = [phone, cold_peer.clone(), good_peer.clone()];
        async move {
            client
                .fetch_group_user_devices(&users, crate::cache::Freshness::Refresh, None, None)
                .await
        }
    });
    let id = refresh_reply_id(&transport).await;
    let signed = signed_roster_row(&cold_peer, 8);
    let rejected = NodeBuilder::new("user")
        .attr("jid", &cold_peer)
        .children([
            signed.get_optional_child("devices").unwrap().clone(),
            NodeBuilder::new("lid").attr("val", &replacement).build(),
        ])
        .build();
    let reply = group_roster_reply(vec![rejected, signed_roster_row(&good_peer, 9)]);
    answer_iq(&client, &id, &reply).await;
    let result = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert_eq!(transport.sent_count(), 1);
    assert!(result.devices.contains(&good_peer.with_device(9)));
    assert!(!result.devices.contains(&cold_peer.with_device(8)));
    let durable = storage
        .get_lid_mapping(&replacement.user)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(durable.phone_number, owner.user.as_str());
}
