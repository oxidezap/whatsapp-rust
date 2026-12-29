use super::*;
use crate::store::commands::DeviceCommand;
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
        .process_command(DeviceCommand::SetId(Some(own_pn.clone())))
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
    set_own_ids(crate::test_utils::create_test_client_with_name(name).await).await
}

async fn set_own_ids(client: Arc<Client>) -> Arc<Client> {
    set_ids(
        client,
        [
            DeviceCommand::SetId(Some("5511999999999@s.whatsapp.net".parse().unwrap())),
            DeviceCommand::SetLid(Some("100000000000001@lid".parse().unwrap())),
        ],
    )
    .await
}

async fn set_ids(
    client: Arc<Client>,
    commands: impl IntoIterator<Item = DeviceCommand>,
) -> Arc<Client> {
    for command in commands {
        client.persistence_manager.process_command(command).await;
    }
    // Mappings a test adds must not race the background startup warm-up.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !client.lid_pn_cache.startup_finished_for_tests() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("mapping warm-up should finish");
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

async fn seed_roster(client: &Arc<Client>, user: &str) {
    client
        .persistence_manager
        .backend()
        .update_device_list(DeviceListRecord {
            user: user.into(),
            devices: [0, 7].map(|id| DeviceInfo::new(id, None)).into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: Some(1),
        })
        .await
        .unwrap();
}

async fn has_roster(client: &Arc<Client>, user: &str) -> bool {
    let backend = client.persistence_manager.backend();
    backend.get_devices(user).await.unwrap().is_some()
}

async fn seed_companion(client: &Arc<Client>, companion: &str) {
    use wacore::types::jid::JidExt;
    let address = companion.parse::<Jid>().unwrap().to_protocol_address();
    client
        .signal_cache
        .put_session(
            &address,
            wacore::libsignal::protocol::SessionRecord::new_fresh(),
        )
        .await;
    client.signal_cache.put_identity(&address, &[7u8; 32]).await;
}

async fn has_companion(client: &Arc<Client>, companion: &str) -> (bool, bool) {
    use wacore::types::jid::JidExt;
    let address = companion.parse::<Jid>().unwrap().to_protocol_address();
    let backend = client.persistence_manager.backend();
    let cache = &client.signal_cache;
    (
        cache.has_session(&address, backend.as_ref()).await.unwrap(),
        cache
            .get_identity(&address, backend.as_ref())
            .await
            .unwrap()
            .is_some(),
    )
}

async fn change_identity(client: &Arc<Client>, peer: &str, server_push: bool) {
    if !server_push {
        handle_local_identity_change(client, peer.parse().unwrap(), None).await;
        return;
    }
    let node = NodeBuilder::new("notification")
        .attr("type", "encrypt")
        .attr("from", peer)
        .attr("id", "identity-namespace-2")
        .children([NodeBuilder::new("identity").build()])
        .build();
    handle_identity_change(client, &node.as_node_ref()).await;
}

#[tokio::test]
async fn peer_identity_change_keeps_our_roster_and_clears_only_the_peer() {
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};

    const OWN_ROWS: [&str; 2] = ["5511999999999", "100000000000001"];
    const OWN_COMPANIONS: [&str; 2] = ["5511999999999:7@s.whatsapp.net", "100000000000001:7@lid"];
    // Each peer shares digits with one of our identities in the other
    // namespace. `alias` is the peer's own second identity, once mapped.
    let peers = [
        ("5511999999999", "5511888888888", true),
        ("100000000000001", "100000000000002", false),
    ];
    for (index, (user, alias, peer_is_lid)) in peers.into_iter().enumerate() {
        for mapped in [false, true] {
            for server_push in [false, true] {
                let case = format!("peer={index} mapped={mapped} push={server_push}");
                let client = client_with_own_ids(&format!(
                    "identity_cleanup_{index}_{mapped}_{server_push}"
                ))
                .await;
                let (peer, peer_companion, alias_companion) = if peer_is_lid {
                    (
                        format!("{user}@lid"),
                        format!("{user}:7@lid"),
                        format!("{alias}:7@s.whatsapp.net"),
                    )
                } else {
                    (
                        format!("{user}@s.whatsapp.net"),
                        format!("{user}:7@s.whatsapp.net"),
                        format!("{alias}:7@lid"),
                    )
                };
                // No roster lists this one.
                let orphan_companion = peer_companion.replace(":7@", ":9@");
                for row in OWN_ROWS.into_iter().chain([alias]) {
                    seed_roster(&client, row).await;
                }
                for companion in OWN_COMPANIONS.into_iter().chain([
                    peer_companion.as_str(),
                    orphan_companion.as_str(),
                    alias_companion.as_str(),
                ]) {
                    seed_companion(&client, companion).await;
                }
                if mapped {
                    let (lid, pn) = if peer_is_lid {
                        (user, alias)
                    } else {
                        (alias, user)
                    };
                    client
                        .lid_pn_cache
                        .add(&LidPnEntry::new(lid, pn, LearningSource::Usync))
                        .await;
                }

                change_identity(&client, &peer, server_push).await;

                for row in OWN_ROWS {
                    assert!(has_roster(&client, row).await, "own row lost: {case}");
                }
                for companion in OWN_COMPANIONS {
                    assert_eq!(
                        has_companion(&client, companion).await,
                        (true, true),
                        "own companion lost: {case}"
                    );
                }
                // An unmapped alias is a stranger's account.
                assert_eq!(has_roster(&client, alias).await, !mapped, "{case}");
                for companion in [&peer_companion, &orphan_companion] {
                    assert_eq!(
                        has_companion(&client, companion).await,
                        (false, false),
                        "peer companion kept: {case}"
                    );
                }
                assert_eq!(
                    has_companion(&client, &alias_companion).await,
                    (!mapped, !mapped),
                    "{case}"
                );
            }
        }
    }
}

#[tokio::test]
async fn retired_lid_identity_change_keeps_the_phones_current_account() {
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};

    // The first LID shares digits with our own phone number.
    // The other has no collision, with and without a roster of its own.
    for (retired, own_roster) in [
        ("5511999999999", false),
        ("100000000000003", false),
        ("100000000000003", true),
    ] {
        for server_push in [false, true] {
            let case = format!("retired={retired} roster={own_roster} push={server_push}");
            let client =
                client_with_own_ids(&format!("retired_lid_{retired}_{own_roster}_{server_push}"))
                    .await;
            for lid in [retired, "100000000000002"] {
                client
                    .lid_pn_cache
                    .add(&LidPnEntry::new(
                        lid,
                        "5511888888888",
                        LearningSource::Usync,
                    ))
                    .await;
            }
            seed_roster(&client, "5511888888888").await;
            let phone_companion = "5511888888888:7@s.whatsapp.net";
            let retired_companion = format!("{retired}:7@lid");
            seed_companion(&client, phone_companion).await;
            seed_companion(&client, &retired_companion).await;
            if own_roster {
                seed_roster(&client, retired).await;
            }

            change_identity(&client, &format!("{retired}@lid"), server_push).await;

            assert!(has_roster(&client, "5511888888888").await, "{case}");
            assert_eq!(
                has_companion(&client, phone_companion).await,
                (true, true),
                "{case}"
            );
            assert_eq!(
                has_companion(&client, &retired_companion).await,
                (false, false),
                "{case}"
            );
        }
    }
}

#[tokio::test]
async fn colliding_peer_cleanup_uses_its_alias_roster_without_signal_enumeration() {
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};
    use std::sync::atomic::AtomicBool;

    for server_push in [false, true] {
        let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
        backend.fail_before_method = Some((
            "get_signal_addresses_for_user",
            Arc::new(AtomicBool::new(true)),
        ));
        let client = set_own_ids(
            crate::test_utils::create_test_client_with_backend(Arc::new(backend)).await,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new(
                "5511999999999",
                "5511888888888",
                LearningSource::Usync,
            ))
            .await;
        seed_roster(&client, "5511888888888").await;
        let companions = ["5511999999999:7@lid", "5511888888888:7@s.whatsapp.net"];
        for companion in companions {
            seed_companion(&client, companion).await;
        }

        change_identity(&client, "5511999999999@lid", server_push).await;

        assert!(!has_roster(&client, "5511888888888").await);
        for companion in companions {
            assert_eq!(has_companion(&client, companion).await, (false, false));
        }
    }
}

#[tokio::test]
async fn identity_change_never_resets_our_account_through_a_bad_alias() {
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};

    const OWN: [&str; 2] = [
        "5511999999999@s.whatsapp.net",
        "5511999999999:7@s.whatsapp.net",
    ];
    for server_push in [false, true] {
        // Another namespace falls back to digits, which name our pair.
        let client = client_with_own_ids(&format!("identity_other_namespace_{server_push}")).await;
        seed_roster(&client, "5511999999999").await;
        for own in OWN {
            seed_companion(&client, own).await;
        }
        change_identity(&client, "5511999999999@msgr", server_push).await;
        assert!(has_roster(&client, "5511999999999").await);
        for own in OWN {
            assert_eq!(has_companion(&client, own).await, (true, true), "{own}");
        }

        // Our LID is not known yet, so nothing rejects a mapping to our PN.
        let client = crate::test_utils::create_test_client_with_name(&format!(
            "identity_without_own_lid_{server_push}"
        ))
        .await;
        let client = set_ids(
            client,
            [DeviceCommand::SetId(Some(OWN[0].parse().unwrap()))],
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new(
                "5511999999999",
                "5511999999999",
                LearningSource::Usync,
            ))
            .await;
        seed_roster(&client, "5511999999999").await;
        let peer = ["5511999999999@lid", "5511999999999:7@lid"];
        for address in OWN.into_iter().chain(peer) {
            seed_companion(&client, address).await;
        }
        change_identity(&client, peer[0], server_push).await;
        assert!(has_roster(&client, "5511999999999").await);
        for own in OWN {
            assert_eq!(has_companion(&client, own).await, (true, true), "{own}");
        }
        assert_eq!(has_companion(&client, peer[1]).await, (false, false));
    }
}
