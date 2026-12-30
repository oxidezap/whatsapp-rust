use super::*;
#[test]
fn resolve_retry_chat_info_broadcast_uses_participant_device() {
    let broadcast = "1234567890@broadcast";
    let participant = "12025550101:9@s.whatsapp.net";
    let node = NodeBuilder::new("receipt")
        .attr("participant", participant)
        .build();
    let receipt = make_test_receipt(broadcast);
    let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, None);

    assert!(info.chat.is_broadcast_list());
    assert_eq!(info.requester, participant.parse::<Jid>().unwrap());
}

use crate::sender_key_device_cache::SenderKeyDeviceMap;
use wacore::client::context::GroupRoutingInfo;
use wacore::types::message::AddressingMode;

#[tokio::test]
async fn cold_group_audience_repairs_only_the_listed_device_without_a_resend() {
    for peer in [Jid::lid("100000000000121"), Jid::pn("12025550121")] {
        let client = retry_repair_client("cold_listed_retry").await;
        let transport = Arc::new(crate::transport::mock::CapturingMockTransport::new());
        crate::test_utils::install_iq_test_socket(&client, transport.clone());
        let group = Jid::group("120363000000000101");
        let key = group.to_string();
        let other = Jid::lid("100000000000122");
        let payload = waproto::codec::message_to_vec(&hello());
        for (id, keys) in [("COLD-BUNDLE", true), ("COLD-KEYLESS", false)] {
            assert!(
                client
                    .store_group_audience_record(&group, id, &payload, std::slice::from_ref(&peer))
                    .await
            );
            client
                .persistence_manager
                .set_sender_key_status(
                    &key,
                    &[(&peer.to_string(), true), (&other.to_string(), true)],
                )
                .await
                .unwrap();
            if keys {
                assert!(!has_session(&client, &peer).await);
                drive_retry(
                    &client,
                    &group,
                    Some(&peer),
                    id,
                    "1",
                    false,
                    retry_key_bundle_children(),
                )
                .await
                .unwrap();
            } else {
                drive_retry(&client, &group, Some(&peer), id, "1", false, [])
                    .await
                    .unwrap();
            }
            assert!(has_session(&client, &peer).await);
            let rows = client
                .persistence_manager
                .get_sender_key_devices(&key)
                .await
                .unwrap();
            let status = SenderKeyDeviceMap::from_db_rows(&rows);
            assert_eq!(status.key_status(&peer), Some(false));
            assert_eq!(status.key_status(&other), Some(true));
            assert_eq!(transport.sent_count(), 0);
        }
    }
}

#[tokio::test]
async fn cold_group_rotation_follows_install_and_clears_intervening_delivery() {
    let client = retry_repair_client("cold_rotation").await;
    let group = Jid::group("120363000000000106");
    let key = group.to_string();
    let peer = Jid::pn("12025550126");
    let id = "ROTATION-ORDER";
    assert!(
        client
            .store_group_audience_record(
                &group,
                id,
                &waproto::codec::message_to_vec(&hello()),
                std::slice::from_ref(&peer)
            )
            .await
    );
    let guard = client.group_distribution_lock(&group).await;
    let receipt = drive_retry(
        &client,
        &group,
        Some(&peer),
        id,
        "1",
        false,
        retry_key_bundle_children(),
    );
    let delivery = async {
        while !has_session(&client, &peer).await {
            tokio::task::yield_now().await;
        }
        client
            .persistence_manager
            .set_sender_key_status(&key, &[(&peer.to_string(), true)])
            .await
            .unwrap();
        drop(guard);
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(receipt, delivery)
    })
    .await
    .expect("bundle install must precede rotation");
    result.unwrap();
    assert!(
        client
            .persistence_manager
            .get_sender_key_devices(&key)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn cold_group_repair_checks_the_registration_before_marking_keyless_devices() {
    let client = retry_repair_client("cold_registration").await;
    let group = Jid::group("120363000000000105");
    let peer = Jid::lid("100000000000125");
    let addr = peer.to_protocol_address();
    let backend = client.persistence_manager.backend();
    backend
        .put_session(
            addr.as_str(),
            &valid_serialized_session(4242, vec![0xAA; 32]),
        )
        .await
        .unwrap();
    for (id, reg, keep) in [("SAME-REG", 4242u32, true), ("NEW-REG", 4243, false)] {
        assert!(
            client
                .store_group_audience_record(
                    &group,
                    id,
                    &waproto::codec::message_to_vec(&hello()),
                    std::slice::from_ref(&peer),
                )
                .await
        );
        let registration = NodeBuilder::new("registration")
            .bytes(reg.to_be_bytes().to_vec())
            .build();
        drive_retry(&client, &group, Some(&peer), id, "2", false, [registration])
            .await
            .unwrap();
        assert_eq!(has_session(&client, &peer).await, keep);
        assert!(
            !backend
                .has_same_base_key(addr.as_str(), id, &[0xAA; 32])
                .await
                .unwrap()
        );
        assert_eq!(
            backend.get_session(addr.as_str()).await.unwrap().is_some(),
            keep
        );
    }
}

#[tokio::test]
async fn cold_group_audience_rejects_unlisted_devices_and_bad_bundles() {
    for listed in [false, true] {
        let client = retry_repair_client("cold_unverified_retry").await;
        let group = Jid::group("120363000000000102");
        let key = group.to_string();
        let peer = Jid::lid("100000000000123");
        let recipient = if listed {
            peer.clone()
        } else {
            peer.with_device(2)
        };
        let id = "COLD-REJECT";
        assert!(
            client
                .store_group_audience_record(
                    &group,
                    id,
                    &waproto::codec::message_to_vec(&hello()),
                    &[recipient]
                )
                .await
        );
        client
            .persistence_manager
            .set_sender_key_status(&key, &[(&peer.to_string(), true)])
            .await
            .unwrap();
        drive_retry(
            &client,
            &group,
            Some(&peer),
            id,
            "1",
            false,
            retry_key_bundle_children_signed(!listed),
        )
        .await
        .unwrap();
        assert!(!has_session(&client, &peer).await);
        assert_eq!(
            client
                .persistence_manager
                .get_sender_key_devices(&key)
                .await
                .unwrap(),
            vec![(peer.to_string(), true)]
        );
    }
}

#[test]
fn colliding_dm_retry_without_recipient_still_routes_to_the_remote_device() {
    let pn = Jid::pn_device("15550001111", 3);
    let lid = Jid::lid_device("100000000000111", 3);
    let node = NodeBuilder::new("receipt").build();
    for peer in [
        Jid::lid_device(pn.user.as_str(), 3),
        Jid::pn_device(lid.user.as_str(), 3),
    ] {
        let receipt = make_test_receipt(&peer.to_string());
        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), Some(&pn), Some(&lid));
        assert_eq!(info.chat, peer.to_non_ad());
        assert_eq!(info.requester, peer);
    }
}

#[tokio::test]
async fn a_departure_or_throttle_blocks_repair_of_a_listed_device() {
    for throttled in [false, true] {
        let client = retry_repair_client("cold_denied").await;
        let group = Jid::group("120363000000000104");
        let peer = Jid::lid("100000000000124");
        let id = "COLD-DENIED";
        let key = group.to_string();
        assert!(
            client
                .store_group_audience_record(
                    &group,
                    id,
                    &waproto::codec::message_to_vec(&hello()),
                    std::slice::from_ref(&peer)
                )
                .await
        );
        client
            .persistence_manager
            .set_sender_key_status(&key, &[(&peer.to_string(), true)])
            .await
            .unwrap();
        if throttled {
            drain_resend_limiter(&client, &group).await;
        } else {
            let departed =
                GroupRoutingInfo::new(vec![Jid::lid("100000000000125")], AddressingMode::Lid);
            client
                .persistence_manager
                .backend()
                .put_group_metadata(&key, &serde_json::to_vec(&departed).unwrap())
                .await
                .unwrap();
        }
        drive_group_retry_with_keys(&client, &group, &peer, id).await;
        assert!(!has_session(&client, &peer).await);
        assert_eq!(
            client
                .persistence_manager
                .get_sender_key_devices(&key)
                .await
                .unwrap(),
            vec![(peer.to_string(), true)]
        );
    }
}

#[tokio::test]
async fn cache_miss_uses_the_group_delivery_namespace() {
    for mode in [AddressingMode::Pn, AddressingMode::Lid] {
        let client = retry_repair_client("cold_delivery_routes").await;
        let group = Jid::group("120363000000000006");
        let lid = Jid::lid("15550001111");
        let phone = Jid::pn(lid.user.as_str());
        client
            .add_lid_pn_mapping(
                &lid.user,
                &phone.user,
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .unwrap();
        let roster = GroupRoutingInfo::with_lid_to_pn_map(
            vec![lid.clone()],
            mode,
            [(lid.user.clone(), phone.clone())].into(),
        );
        client
            .get_group_cache()
            .insert(group.clone(), Arc::new(roster))
            .await;
        let key = group.to_string();
        client
            .persistence_manager
            .set_sender_key_status(
                &key,
                &[
                    (phone.to_string().as_str(), true),
                    (lid.to_string().as_str(), true),
                ],
            )
            .await
            .unwrap();
        let requester = if mode == AddressingMode::Pn {
            &lid
        } else {
            &phone
        };
        drive_group_retry_with_keys(&client, &group, requester, "COLD-RETRY").await;
        let rows = client
            .persistence_manager
            .get_sender_key_devices(&key)
            .await
            .unwrap();
        let map = SenderKeyDeviceMap::from_db_rows(&rows);
        assert_eq!(map.key_status(&lid), Some(false), "{mode:?}");
        assert_eq!(
            map.key_status(&phone),
            Some(mode == AddressingMode::Lid),
            "{mode:?}"
        );
    }
}

#[tokio::test]
async fn exact_lid_retry_cools_both_the_stale_and_current_phone_rows() {
    let client = retry_repair_client("stale_delivery_route").await;
    let group = Jid::group("120363000000000006");
    let key = group.to_string();
    let lid = Jid::lid("100000000000112");
    let old = Jid::pn("15550001111");
    let current = Jid::pn("15550001112");
    for number in [&old, &current] {
        client
            .add_lid_pn_mapping(
                &lid.user,
                &number.user,
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .unwrap();
    }
    let roster = GroupRoutingInfo::with_lid_to_pn_map(
        vec![lid.clone()],
        AddressingMode::Pn,
        [(lid.user.clone(), old.clone())].into(),
    );
    let info = RetryChatInfo {
        chat: group.clone(),
        requester: lid.clone(),
        original_from: group,
        recipient: None,
        is_bot: false,
        is_fbid_bot_retry: false,
    };
    for _ in 0..2 {
        client
            .persistence_manager
            .set_sender_key_status(
                &key,
                &[
                    (old.to_string().as_str(), true),
                    (current.to_string().as_str(), true),
                ],
            )
            .await
            .unwrap();
        client
            .mark_requester_for_fresh_skdm(&info, &lid, Some(&roster))
            .await;
        let rows = client
            .persistence_manager
            .get_sender_key_devices(&key)
            .await
            .unwrap();
        let map = SenderKeyDeviceMap::from_db_rows(&rows);
        assert_eq!(map.key_status(&old), Some(false));
        assert_eq!(map.key_status(&current), Some(false));
    }
}
