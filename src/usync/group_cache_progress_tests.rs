use super::tests::{adv_wire_response, signed_key_index_bytes};
use super::*;
use crate::test_utils::{answer_iq, create_iq_test_client, decode_sent_iq, seed_adv_primary};
use std::time::Duration;
use wacore::store::traits::{DeviceInfo, DeviceListRecord};
use wacore_binary::builder::NodeBuilder;

#[tokio::test]
async fn cold_group_registry_progress_preserves_current_devices_and_strict_refresh_fences() {
    for freshness in [
        crate::cache::Freshness::CachePreferred,
        crate::cache::Freshness::Refresh,
    ] {
        for complete_fill in [false, true] {
            let (client, transport) = create_iq_test_client().await;
            let first = Jid::pn("12025550131");
            let second = Jid::pn("12025550132");
            for user in [&first, &second] {
                seed_adv_primary(&client, user).await;
            }
            let running = client.clone();
            let users = vec![first.clone(), second.clone()];
            let mut operation = tokio::spawn(async move {
                match freshness {
                    crate::cache::Freshness::CachePreferred => {
                        running.get_group_user_devices_owned(users).await
                    }
                    crate::cache::Freshness::Refresh => running
                        .refresh_group_user_devices(users)
                        .await
                        .map(|devices| (devices, true)),
                }
            });
            let mut requests = 0;
            let result = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    tokio::select! {
                        result = &mut operation => break result.unwrap(),
                        iq = decode_sent_iq(&transport, requests) => {
                            assert!(requests < DEVICE_REFRESH_MAX_ATTEMPTS);
                            let requested: Vec<_> = iq.get().get_optional_child("usync").unwrap()
                                .get_optional_child("list").unwrap().children().unwrap().iter()
                                .map(|user| user.attrs().optional_jid("jid").unwrap()).collect();
                            assert!(requested.iter().all(|user| user == &first || user == &second));
                            if requested.contains(&first) {
                                // Discovery can publish current registry data while an IQ is in flight.
                                // A request that still includes this resolved contact races that publication again.
                                for user in std::iter::once(&first).chain(complete_fill.then_some(&second)) {
                                    client.update_device_list(DeviceListRecord {
                                        user: user.user.as_str().into(),
                                        devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                                        raw_id: Some(1), timestamp: 2, phash: None,
                                    }).await.unwrap();
                                }
                            } else {
                                assert_eq!(requested, vec![second.clone()]);
                            }
                            let rows: Vec<_> = requested.iter().map(|user| {
                                adv_wire_response(user, signed_key_index_bytes(vec![1], 1))
                                    .get_optional_child("usync").unwrap().get_optional_child("list").unwrap()
                                    .children().unwrap()[0].clone()
                            }).collect();
                            let response = NodeBuilder::new("iq").attr("type", "result")
                                .children([NodeBuilder::new("usync")
                                    .children([NodeBuilder::new("list").children(rows).build()]).build()]).build();
                            let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
                            requests += 1;
                            answer_iq(&client, &id, &response).await;
                        }
                    }
                }
            }).await.unwrap();
            client.signal_shutdown_sync();
            match freshness {
                crate::cache::Freshness::CachePreferred => {
                    let (devices, complete) = result.unwrap();
                    assert!(complete);
                    assert!(devices.contains(&first.with_device(7)));
                    assert!(
                        !devices.contains(&first.with_device(2)),
                        "the rejected reply must not replace the current registry"
                    );
                    assert!(devices.contains(&second.with_device(if complete_fill {
                        7
                    } else {
                        2
                    })));
                    assert_eq!(requests, 1, "untouched members publish in the first reply");
                }
                crate::cache::Freshness::Refresh => {
                    if complete_fill {
                        // Every member moved, so nothing can be kept and the
                        // strict fence still retries until it gives up.
                        assert!(
                            result
                                .unwrap_err()
                                .to_string()
                                .contains("device registry kept changing")
                        );
                        assert_eq!(requests, DEVICE_REFRESH_MAX_ATTEMPTS);
                    } else {
                        // The untouched member publishes from the reply and
                        // the touched member serves the registry record the
                        // concurrent publication wrote during the flight.
                        let (devices, _) = result.unwrap();
                        assert!(devices.contains(&first.with_device(7)));
                        assert!(
                            !devices.contains(&first.with_device(2)),
                            "the stale reply must not replace the current registry"
                        );
                        assert!(devices.contains(&second.with_device(2)));
                        assert_eq!(requests, 1);
                    }
                }
            }
        }
    }
}

fn signed_group_response(users: &[Jid]) -> DeviceListResponse {
    use wacore::usync::{UserDeviceList, UsyncDevice};
    DeviceListResponse {
        device_lists: users
            .iter()
            .map(|user| UserDeviceList {
                user: user.clone(),
                devices: vec![UsyncDevice::new(0, None), UsyncDevice::new(2, Some(1))],
                phash: None,
                key_index_bytes: Some(signed_key_index_bytes(vec![1], 1)),
            })
            .collect(),
        lid_mappings: vec![],
    }
}

fn registry_record_with_device(user: &Jid, device: u16) -> DeviceListRecord {
    DeviceListRecord {
        user: user.user.as_str().into(),
        devices: [DeviceInfo::new(0, None), DeviceInfo::new(device, Some(1))].into(),
        raw_id: Some(1),
        timestamp: 2,
        phash: None,
    }
}

fn record_device_ids(record: &DeviceListRecord) -> Vec<u16> {
    record
        .devices
        .iter()
        .map(|device| device.device_id())
        .collect()
}

/// A concurrent publication for one member wins over the stale answer for
/// that member, while the untouched member still publishes from the answer.
#[tokio::test]
async fn group_refresh_keeps_concurrent_record_for_touched_member_only() {
    let (client, _) = create_iq_test_client().await;
    let first = Jid::pn("12025550151");
    let second = Jid::pn("12025550152");
    for user in [&first, &second] {
        seed_adv_primary(&client, user).await;
    }
    let generation = client.device_topology.current();
    client
        .update_device_list(registry_record_with_device(&first, 7))
        .await
        .unwrap();

    let response = signed_group_response(&[first.clone(), second.clone()]);
    let devices = client
        .try_process_group_device_list_response(
            &response,
            &[first.clone(), second.clone()],
            generation,
        )
        .await
        .unwrap()
        .expect("the untouched member keeps the batch publishable");

    assert!(devices.contains(&first.with_device(7)));
    assert!(
        !devices.contains(&first.with_device(2)),
        "the stale answer must not replace the concurrent record"
    );
    assert!(devices.contains(&second.with_device(2)));
    assert_eq!(
        record_device_ids(&client.load_device_record_for_jid(&first).await.unwrap()),
        [0, 7]
    );
    assert_eq!(
        record_device_ids(&client.load_device_record_for_jid(&second).await.unwrap()),
        [0, 2]
    );
    client.signal_shutdown_sync();
}

/// A concurrent invalidation stays invalidated: the stale answer must not
/// resurrect the member, and the untouched member still publishes.
#[tokio::test]
async fn group_refresh_does_not_resurrect_a_concurrently_invalidated_member() {
    let (client, _) = create_iq_test_client().await;
    let first = Jid::pn("12025550153");
    let second = Jid::pn("12025550154");
    for user in [&first, &second] {
        seed_adv_primary(&client, user).await;
        client
            .update_device_list(registry_record_with_device(user, 9))
            .await
            .unwrap();
    }
    let generation = client.device_topology.current();
    client.invalidate_device_cache(&first.user).await;

    let response = signed_group_response(&[first.clone(), second.clone()]);
    let devices = client
        .try_process_group_device_list_response(
            &response,
            &[first.clone(), second.clone()],
            generation,
        )
        .await
        .unwrap()
        .expect("the untouched member keeps the batch publishable");

    assert!(
        !devices.contains(&first.with_device(2)),
        "the invalidated member must not come back from the stale answer"
    );
    assert!(devices.contains(&second.with_device(2)));
    assert!(client.load_device_record_for_jid(&first).await.is_none());
    assert_eq!(
        record_device_ids(&client.load_device_record_for_jid(&second).await.unwrap()),
        [0, 2]
    );
    client.signal_shutdown_sync();
}

/// A mapping binds both users into one unit: a touch on the phone namespace
/// drops the mapping and the LID list with it, while an unrelated member
/// still publishes.
#[tokio::test]
async fn group_refresh_drops_a_touched_mapping_and_both_its_lists() {
    use wacore::usync::UsyncLidMapping;

    let (client, _) = create_iq_test_client().await;
    let phone = Jid::pn("12025550155");
    let lid = Jid::lid("100000000000155");
    let other = Jid::pn("12025550156");
    for user in [&phone, &lid, &other] {
        seed_adv_primary(&client, user).await;
    }
    let generation = client.device_topology.current();
    client
        .update_device_list(registry_record_with_device(&phone, 7))
        .await
        .unwrap();

    let mut response = signed_group_response(&[phone.clone(), lid.clone(), other.clone()]);
    response.lid_mappings = vec![UsyncLidMapping {
        phone_number: phone.user.clone(),
        lid: lid.user.clone(),
    }];
    let devices = client
        .try_process_group_device_list_response(
            &response,
            &[phone.clone(), other.clone()],
            generation,
        )
        .await
        .unwrap()
        .expect("the untouched member keeps the batch publishable");

    assert!(devices.contains(&other.with_device(2)));
    assert!(devices.contains(&phone.with_device(7)));
    assert!(
        !devices.contains(&lid.with_device(2)),
        "the touched unit's LID list must not publish"
    );
    assert_eq!(
        record_device_ids(&client.load_device_record_for_jid(&phone).await.unwrap()),
        [0, 7]
    );
    assert!(client.load_device_record_for_jid(&lid).await.is_none());
    assert!(
        client
            .lid_pn_cache
            .get_current_lid(&phone.user)
            .await
            .is_none(),
        "the touched unit's mapping must not be learned"
    );
    client.signal_shutdown_sync();
}

/// A cold participant whose identity bootstrap is refused on both the
/// bundle and identity queries contributes no devices to the registry, but
/// the group fanout still attempts its primary instead of dropping the
/// member until a retry receipt arrives.
#[tokio::test]
async fn group_resolution_falls_back_to_the_primary_of_a_refused_participant() {
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550143");
    let accepted = Jid::pn("12025550144");
    seed_adv_primary(&client, &accepted).await;
    let running = client.clone();
    let users = vec![refused.clone(), accepted.clone()];
    let mut operation =
        tokio::spawn(async move { running.get_group_user_devices_owned(users).await });
    let mut requests = 0;
    let result = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::select! {
                result = &mut operation => break result.unwrap(),
                iq = decode_sent_iq(&transport, requests) => {
                    let node = iq.get();
                    let id = node.attrs().optional_string("id").unwrap().into_owned();
                    let response = if let Some(usync) = node.get_optional_child("usync") {
                        let requested: Vec<_> = usync.get_optional_child("list").unwrap()
                            .children().unwrap().iter()
                            .map(|user| user.attrs().optional_jid("jid").unwrap()).collect();
                        let rows: Vec<_> = requested.iter().map(|user| {
                            adv_wire_response(user, signed_key_index_bytes(vec![1], 1))
                                .get_optional_child("usync").unwrap().get_optional_child("list").unwrap()
                                .children().unwrap()[0].clone()
                        }).collect();
                        NodeBuilder::new("iq").attr("type", "result")
                            .children([NodeBuilder::new("usync")
                                .children([NodeBuilder::new("list").children(rows).build()]).build()]).build()
                    } else if node.get_optional_child("key").is_some() {
                        NodeBuilder::new("iq").attr("id", id.as_str()).attr("type", "error")
                            .attr("from", "s.whatsapp.net")
                            .children([NodeBuilder::new("error").attr("code", "400")
                                .attr("text", "bad-request").build()]).build()
                    } else if let Some(identity) = node.get_optional_child("identity") {
                        let user = identity.get_optional_child("user").unwrap()
                            .attrs().optional_jid("jid").unwrap();
                        NodeBuilder::new("iq").attr("id", id.as_str()).attr("type", "result")
                            .children([NodeBuilder::new("list").children([
                                NodeBuilder::new("user").attr("jid", &user)
                                    .children([NodeBuilder::new("error").attr("code", "404")
                                        .attr("text", "item-not-found").build()]).build(),
                            ]).build()]).build()
                    } else {
                        panic!("unexpected IQ while resolving group devices");
                    };
                    requests += 1;
                    answer_iq(&client, &id, &response).await;
                }
            }
        }
    })
    .await
    .expect("group resolution must finish");
    let (devices, complete) = result.unwrap();
    assert!(!complete, "a primary fallback is still a partial view");
    assert!(
        devices.contains(&refused.to_non_ad()),
        "refused participant contributes its primary: {devices:?}"
    );
    assert!(!devices.contains(&refused.with_device(2)));
    assert!(devices.contains(&accepted.with_device(2)));
    client.signal_shutdown_sync();
}
