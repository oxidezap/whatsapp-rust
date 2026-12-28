use super::*;
use crate::test_utils::log_capture;
use wacore_binary::builder::NodeBuilder;

#[tokio::test]
async fn hash_update_logs_only_shape_and_correlation() {
    if log_capture::delegated_to_child(
        "handlers::notification::device::tests::hash_update_logs_only_shape_and_correlation",
    ) {
        return;
    }
    let client = crate::test_utils::create_test_client_with_name("device_hash_log_privacy").await;
    let capture = log_capture::session();
    for hash in ["synthetic-key-in-hash", "AQID"] {
        let node = NodeBuilder::new("notification")
            .attr("type", "devices")
            .attr("from", "19990000046@s.whatsapp.net")
            .children([NodeBuilder::new("update").attr("hash", hash).build()])
            .build();
        handle_devices_notification(&client, &node.as_node_ref()).await;
    }
    let records = capture.records_for("whatsapp_rust::handlers::notification::device");
    for context in ["unusable contact hash", "unknown contact hash"] {
        assert!(
            records.iter().any(|(_, text)| text.contains(context)),
            "missing {context}"
        );
    }
    for (_, text) in records {
        for marker in ["synthetic-key-in-hash", "AQID"] {
            assert!(!text.contains(marker));
        }
        if !cfg!(feature = "tracing-pii") {
            assert!(!text.contains("19990000046"));
        }
    }
}

#[test]
fn parse_account_sync_device_list_ignores_out_of_range_key_index() {
    let devices_node = NodeBuilder::new("devices")
        .children([
            NodeBuilder::new("device")
                .attr("jid", "12025550111:1@s.whatsapp.net")
                .attr("key-index", u32::MAX.to_string())
                .build(),
            NodeBuilder::new("device")
                .attr("jid", "12025550111:2@s.whatsapp.net")
                .attr("key-index", (u64::from(u32::MAX) + 1).to_string())
                .build(),
            NodeBuilder::new("device")
                .attr("jid", "12025550111:3@s.whatsapp.net")
                .attr("key-index", (u64::from(u32::MAX) + 2).to_string())
                .build(),
            NodeBuilder::new("device")
                .attr("jid", "12025550111:4@s.whatsapp.net")
                .attr("key-index", u64::MAX.to_string())
                .build(),
        ])
        .build();

    let devices = parse_account_sync_device_list(&devices_node.as_node_ref());
    assert_eq!(devices.len(), 4);
    assert_eq!(devices[0].key_index, Some(u32::MAX));
    assert_eq!(devices[1].key_index, None);
    assert_eq!(devices[2].key_index, None);
    assert_eq!(devices[3].key_index, None);
}

#[tokio::test]
async fn handle_account_sync_devices_ignores_out_of_range_timestamp() {
    let client = crate::test_utils::create_test_client_with_name("account_sync_ts_overflow").await;
    let own_pn: Jid = "12025550112@s.whatsapp.net".parse().unwrap();
    client
        .persistence_manager
        .process_command(crate::store::commands::DeviceCommand::SetId(Some(
            own_pn.clone(),
        )))
        .await;

    let devices_node = NodeBuilder::new("devices")
        .children([NodeBuilder::new("device")
            .attr("jid", "12025550112:5@s.whatsapp.net")
            .attr("key-index", (u64::from(u32::MAX) + 1).to_string())
            .build()])
        .build();
    let node = NodeBuilder::new("notification")
        .attr("type", "account_sync")
        .attr("from", own_pn.to_string())
        .attr("t", u64::MAX.to_string())
        .children([devices_node.clone()])
        .build();

    let before = client.runtime.wall_time_secs();
    handle_account_sync_devices(&client, &node.as_node_ref(), &devices_node.as_node_ref()).await;
    let after = client.runtime.wall_time_secs();

    let record = client
        .load_device_record(&own_pn.user)
        .await
        .expect("device list record should be stored");
    assert!(
        (before..=after).contains(&record.timestamp),
        "out-of-range timestamp should fall back to wall clock in [{before}, {after}], got {}",
        record.timestamp
    );
    assert_eq!(record.devices.len(), 1);
    assert_eq!(record.devices[0].device_id(), 5);
    assert_eq!(record.devices[0].key_index(), None);
}

async fn client_with_own_ids(name: &str) -> Arc<Client> {
    let client = crate::test_utils::create_test_client_with_name(name).await;
    client
        .persistence_manager
        .modify_device(|d| {
            d.pn = Some("5511999999999@s.whatsapp.net".parse().unwrap());
            d.lid = Some("100000000000001@lid".parse().unwrap());
        })
        .await;
    client
}

fn identity_change_count(collector: &crate::test_utils::TestEventCollector) -> usize {
    collector
        .events()
        .iter()
        .filter(|e| matches!(&***e, Event::IdentityChange(_)))
        .count()
}

#[tokio::test]
async fn local_identity_change_compares_own_ids_in_their_namespace() {
    let client = client_with_own_ids("local_identity_namespace").await;
    let collector = Arc::new(crate::test_utils::TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();

    for own in ["5511999999999@s.whatsapp.net", "100000000000001@lid"] {
        handle_local_identity_change(&client, own.parse().unwrap(), None).await;
    }
    assert_eq!(identity_change_count(&collector), 0);

    // A peer LID with our phone number's digits, and a peer phone number with
    // our LID's digits, are other accounts.
    for peer in ["5511999999999@lid", "100000000000001@s.whatsapp.net"] {
        handle_local_identity_change(&client, peer.parse().unwrap(), None).await;
    }
    assert_eq!(identity_change_count(&collector), 2);
}

#[tokio::test]
async fn identity_change_notification_from_peer_lid_with_own_pn_digits_is_handled() {
    use wacore::types::jid::JidExt;
    let client = client_with_own_ids("identity_push_namespace").await;
    let collector = Arc::new(crate::test_utils::TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();

    let peer: Jid = "5511999999999@lid".parse().unwrap();
    client
        .signal_cache
        .put_identity(&peer.to_protocol_address(), &[7u8; 32])
        .await;
    let node = NodeBuilder::new("notification")
        .attr("type", "encrypt")
        .attr("from", peer.to_string())
        .attr("id", "identity-namespace-1")
        .children([NodeBuilder::new("identity").build()])
        .build();
    handle_identity_change(&client, &node.as_node_ref()).await;

    assert_eq!(identity_change_count(&collector), 1);
}

#[tokio::test]
async fn account_sync_devices_ignores_peer_lid_with_own_pn_digits() {
    let client = client_with_own_ids("account_sync_namespace").await;
    let from = "5511999999999@lid";
    let devices_node = NodeBuilder::new("devices")
        .children([NodeBuilder::new("device")
            .attr("jid", "5511999999999:7@lid")
            .build()])
        .build();
    let node = NodeBuilder::new("notification")
        .attr("type", "account_sync")
        .attr("from", from)
        .children([devices_node.clone()])
        .build();

    handle_account_sync_devices(&client, &node.as_node_ref(), &devices_node.as_node_ref()).await;

    assert!(client.load_device_record("5511999999999").await.is_none());
}
