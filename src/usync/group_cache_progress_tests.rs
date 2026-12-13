use super::tests::{
    RefusedIdentityAnswer, adv_wire_response, adv_wire_response_with_device,
    answer_refused_contact_iq, signed_key_index_bytes,
};
use super::*;
use crate::test_utils::{answer_iq, create_iq_test_client, decode_sent_iq, seed_adv_primary};
use std::sync::Arc;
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
                    assert!(
                        result
                            .unwrap_err()
                            .to_string()
                            .contains("device registry kept changing")
                    );
                    assert_eq!(requests, DEVICE_REFRESH_MAX_ATTEMPTS);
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
/// resurrect the member. The untouched member still publishes, but the
/// attempt reports no complete view, because a topology touch alone does
/// not prove the dropped member now has a record. The fetch loop retries
/// it against a fresh answer (covered at the Refresh entry point below).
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
        .unwrap();

    assert!(
        devices.is_none(),
        "a dropped member with no record cannot be served as a complete refresh"
    );
    assert!(client.load_device_record_for_jid(&first).await.is_none());
    assert_eq!(
        record_device_ids(&client.load_device_record_for_jid(&second).await.unwrap()),
        [0, 2],
        "the untouched member's progress is kept for the retry"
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

#[tokio::test]
async fn group_refresh_retries_an_invalidated_member_against_a_second_reply() {
    assert_group_refresh_retries_a_touched_member(true).await;
}

#[tokio::test]
async fn group_refresh_retries_when_a_touch_leaves_an_old_record_in_cache() {
    assert_group_refresh_retries_a_touched_member(false).await;
}

async fn assert_group_refresh_retries_a_touched_member(invalidate: bool) {
    let (client, transport) = create_iq_test_client().await;
    let first = Jid::pn("12025550157");
    let second = Jid::pn("12025550158");
    for user in [&first, &second] {
        seed_adv_primary(&client, user).await;
    }
    client
        .update_device_list(registry_record_with_device(&first, 9))
        .await
        .unwrap();

    let running = client.clone();
    let users = vec![first.clone(), second.clone()];
    let mut operation =
        tokio::spawn(async move { running.refresh_group_user_devices(users).await });
    let mut requests = 0;
    let devices = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::select! {
                result = &mut operation => break result.unwrap().unwrap(),
                iq = decode_sent_iq(&transport, requests) => {
                    let requested: Vec<_> = iq.get().get_optional_child("usync").unwrap()
                        .get_optional_child("list").unwrap().children().unwrap().iter()
                        .map(|user| user.attrs().optional_jid("jid").unwrap()).collect();
                    assert!(
                        requested.contains(&first) && requested.contains(&second),
                        "every refresh attempt re-queries every user: {requested:?}"
                    );
                    let (first_companion, second_companion) = if requests == 0 {
                        if invalidate {
                            client.invalidate_device_cache(&first.user).await;
                        } else {
                            let guard = client.device_topology.lock_registry().await;
                            client.device_topology.record_registry(&guard, [first.user.as_str()]);
                        }
                        (2u16, 2u16)
                    } else {
                        (3u16, 4u16)
                    };
                    let row = |user: &Jid, companion: u16| {
                        adv_wire_response_with_device(
                            user,
                            signed_key_index_bytes(vec![1], 1),
                            companion,
                        )
                        .get_optional_child("usync")
                        .unwrap()
                        .get_optional_child("list")
                        .unwrap()
                        .children()
                        .unwrap()[0]
                        .clone()
                    };
                    let rows = vec![
                        row(&first, first_companion),
                        row(&second, second_companion),
                    ];
                    let response = NodeBuilder::new("iq").attr("type", "result")
                        .children([NodeBuilder::new("usync")
                            .children([NodeBuilder::new("list").children(rows).build()]).build()]).build();
                    let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
                    requests += 1;
                    answer_iq(&client, &id, &response).await;
                }
            }
        }
    })
    .await
    .expect("refresh must finish");
    client.signal_shutdown_sync();

    assert_eq!(requests, 2, "the touched member needs a second reply");
    assert!(
        devices.contains(&first.with_device(3)),
        "second reply wins: {devices:?}"
    );
    assert!(devices.contains(&second.with_device(4)));
    assert!(
        !devices.contains(&first.with_device(2)),
        "the stale first reply's companion never publishes"
    );
    assert!(
        !devices.contains(&first.with_device(9)),
        "the older cache entry must not substitute for the new reply"
    );
    assert!(!devices.contains(&second.with_device(2)));
    assert_eq!(
        record_device_ids(&client.load_device_record_for_jid(&first).await.unwrap()),
        [0, 3]
    );
    assert_eq!(
        record_device_ids(&client.load_device_record_for_jid(&second).await.unwrap()),
        [0, 4]
    );
}

/// A binding the cache already knows guards the account as one unit even
/// when the reply does not echo it. A single-key touch on the phone
/// namespace drops the LID list with it, so neither list publishes.
#[tokio::test]
async fn group_refresh_guards_a_known_mapping_the_reply_did_not_echo() {
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};

    let (client, _) = create_iq_test_client().await;
    let phone = Jid::pn("12025550159");
    let lid = Jid::lid("100000000000159");
    let other = Jid::pn("12025550160");
    for user in [&phone, &lid, &other] {
        seed_adv_primary(&client, user).await;
    }
    client
        .lid_pn_cache
        .add(&LidPnEntry::new(
            lid.user.as_str(),
            phone.user.as_str(),
            LearningSource::Usync,
        ))
        .await;

    let generation = client.device_topology.current();
    {
        // One writer shape that logs a single namespace key.
        let guard = client.device_topology.lock_registry().await;
        client
            .device_registry_cache
            .invalidate(&guard, &phone.user)
            .await;
    }

    let response = signed_group_response(&[phone.clone(), lid.clone(), other.clone()]);
    let devices = client
        .try_process_group_device_list_response(
            &response,
            &[phone.clone(), other.clone()],
            generation,
        )
        .await
        .unwrap();

    assert!(
        devices.is_none(),
        "the dropped known-alias unit has no record to prove it"
    );
    assert_eq!(
        record_device_ids(&client.load_device_record_for_jid(&other).await.unwrap()),
        [0, 2],
        "the unrelated member still publishes"
    );
    assert!(client.load_device_record_for_jid(&phone).await.is_none());
    assert!(
        client.load_device_record_for_jid(&lid).await.is_none(),
        "the LID list must not publish apart from its phone alias"
    );
    client.signal_shutdown_sync();
}

/// Server omissions and staging refusals are not dropped units: both keep
/// the member's previous record and never fail the refresh attempt.
#[tokio::test]
async fn group_refresh_omission_and_refusal_keep_previous_records() {
    let (client, _) = create_iq_test_client().await;
    let omitted = Jid::pn("12025550161");
    let refused = Jid::pn("12025550162");
    let second = Jid::pn("12025550163");
    let third = Jid::pn("12025550164");
    for user in [&omitted, &refused, &second, &third] {
        seed_adv_primary(&client, user).await;
        client
            .update_device_list(registry_record_with_device(user, 9))
            .await
            .unwrap();
    }

    // The reply omits `omitted` entirely.
    let generation = client.device_topology.current();
    let response = signed_group_response(std::slice::from_ref(&second));
    let devices = client
        .try_process_group_device_list_response(
            &response,
            &[omitted.clone(), second.clone()],
            generation,
        )
        .await
        .unwrap()
        .expect("an omission is not a dropped unit");
    assert!(devices.contains(&omitted.with_device(9)));
    assert!(devices.contains(&second.with_device(2)));

    // The reply carries `refused` with an unverifiable signature.
    let generation = client.device_topology.current();
    let mut response = signed_group_response(&[refused.clone(), third.clone()]);
    response.device_lists[0].key_index_bytes = Some(vec![0xff; 16]);
    let devices = client
        .try_process_group_device_list_response(
            &response,
            &[refused.clone(), third.clone()],
            generation,
        )
        .await
        .unwrap()
        .expect("a refusal is not a dropped unit");
    assert!(devices.contains(&refused.with_device(9)));
    assert!(
        !devices.contains(&refused.with_device(2)),
        "the refused list must not publish"
    );
    assert!(devices.contains(&third.with_device(2)));
    assert_eq!(
        record_device_ids(&client.load_device_record_for_jid(&refused).await.unwrap()),
        [0, 9]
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

async fn drive_refused_group_resolve(
    client: &Arc<Client>,
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    users: Vec<Jid>,
    requests: &mut usize,
    identity_answer: RefusedIdentityAnswer,
) -> (Result<(Vec<Jid>, bool), DeviceSyncError>, Vec<&'static str>) {
    let running = client.clone();
    let mut operation =
        tokio::spawn(async move { running.get_group_user_devices_owned(users).await });
    let mut kinds = Vec::new();
    let result = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::select! {
                result = &mut operation => break result.unwrap(),
                kind = answer_refused_contact_iq(client, transport, *requests, identity_answer) => {
                    kinds.push(kind);
                    *requests += 1;
                }
            }
        }
    })
    .await
    .expect("group resolution must finish");
    (result, kinds)
}

/// A completed device-list fetch whose identity query succeeded without
/// an entry for the refused member is reused by the next sequential
/// group resolve: no IQ, a partial view, the primary fallback, and no
/// manufactured registry record (the Web `deviceStale` clear). Forced
/// refresh, invalidation, a device notification, and a new connection
/// each end the reuse.
#[tokio::test]
async fn group_completed_absent_miss_skips_repeat_device_list() {
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550211");
    let accepted = Jid::pn("12025550212");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;
    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    let (devices, complete) = first.unwrap();
    assert!(!complete);
    assert!(devices.contains(&refused.to_non_ad()));
    assert!(devices.contains(&accepted.with_device(2)));
    assert!(client.load_device_record_for_jid(&refused).await.is_none());

    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert!(
        kinds.is_empty(),
        "the second resolve spends no IQ: {kinds:?}"
    );
    let (devices, complete) = second.unwrap();
    assert!(!complete, "the fallback view must not read as complete");
    assert!(devices.contains(&refused.to_non_ad()));
    assert!(client.load_device_record_for_jid(&refused).await.is_none());

    let running = client.clone();
    let refresh_users = users.clone();
    let mut operation =
        tokio::spawn(async move { running.refresh_group_user_devices(refresh_users).await });
    let mut kinds = Vec::new();
    let refreshed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::select! {
                result = &mut operation => break result.unwrap().unwrap(),
                kind = answer_refused_contact_iq(&client, &transport, requests, RefusedIdentityAnswer::Absent) => {
                    kinds.push(kind);
                    requests += 1;
                }
            }
        }
    })
    .await
    .expect("forced refresh must finish");
    assert_eq!(kinds, ["usync"], "forced refresh spends its device-list IQ");
    assert!(refreshed.contains(&refused.to_non_ad()));

    client.invalidate_device_cache(&refused.user).await;
    let (third, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    third.unwrap();

    let node = NodeBuilder::new("notification")
        .attr("type", "devices")
        .attr("from", &refused)
        .attr("id", "refused-device-add")
        .children([NodeBuilder::new("add")
            .children([
                NodeBuilder::new("device")
                    .attr("jid", refused.with_device(7))
                    .build(),
                NodeBuilder::new("key-index-list").attr("ts", "1").build(),
            ])
            .build()])
        .build();
    assert!(
        crate::handlers::notification::handle_devices_notification(&client, &node.as_node_ref())
            .await
    );
    let (fourth, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(
        kinds,
        ["usync", "bundle", "identity"],
        "a notification ends the reuse"
    );
    fourth.unwrap();

    client
        .connection_generation
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    let (fifth, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users,
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(
        kinds,
        ["usync", "bundle", "identity"],
        "a new connection ends the reuse"
    );
    fifth.unwrap();
    client.signal_shutdown_sync();
}

/// An explicitly errored identity entry is not a completed fetch: Web
/// throws on it and keeps the group stale, so the next resolve still
/// spends its device-list IQ. Only the identity stage reuses the
/// verdict, as before.
#[tokio::test]
async fn group_errored_identity_does_not_skip_the_device_list() {
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550213");
    let accepted = Jid::pn("12025550214");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;

    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Errored,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();
    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users,
        &mut requests,
        RefusedIdentityAnswer::Errored,
    )
    .await;
    assert_eq!(
        kinds,
        ["usync"],
        "an errored entry never skips the device list"
    );
    let (devices, complete) = second.unwrap();
    assert!(!complete);
    assert!(devices.contains(&refused.to_non_ad()));
    client.signal_shutdown_sync();
}

/// A first identity install does not advance the retirement epoch, so
/// it must end the skip on its own: the next resolve fetches the
/// device list and publishes the member instead of dropping them.
#[tokio::test]
async fn group_absent_miss_yields_to_a_first_identity_install() {
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550217");
    let accepted = Jid::pn("12025550218");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;

    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();
    assert!(client.load_device_record_for_jid(&refused).await.is_none());

    seed_adv_primary(&client, &refused).await;
    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users,
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync"], "a stored identity ends the skip");
    let (devices, complete) = second.unwrap();
    assert!(complete);
    assert!(
        devices.contains(&refused.with_device(2)),
        "the installed member resolves from the fresh list: {devices:?}"
    );
    assert!(devices.contains(&accepted.with_device(2)));
    client.signal_shutdown_sync();
}

/// An unreadable stored identity must surface as an error from a fresh
/// fetch, never as a silently dropped member.
#[tokio::test]
async fn group_absent_miss_with_unreadable_identity_fetches_and_fails() {
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550219");
    let accepted = Jid::pn("12025550220");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;

    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();

    use wacore::types::jid::JidExt as _;
    client
        .signal_cache
        .put_identity(&refused.to_protocol_address(), &[1, 2, 3])
        .await;
    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users,
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync"]);
    assert!(
        second.is_err(),
        "the unreadable identity surfaces, not a drop"
    );
    client.signal_shutdown_sync();
}

async fn alias_pair_client(
    pn_user: &str,
    lid_user: &str,
    accepted_user: &str,
) -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
    Jid,
    Jid,
    Vec<Jid>,
) {
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn(pn_user);
    let refused_lid = Jid::lid(lid_user);
    let accepted = Jid::pn(accepted_user);
    seed_adv_primary(&client, &accepted).await;
    seed_reciprocal_alias(&client, &refused, &refused_lid).await;
    let users = vec![refused.clone(), accepted];
    (client, transport, refused, refused_lid, users)
}

async fn seed_reciprocal_alias(client: &Arc<Client>, pn: &Jid, lid: &Jid) {
    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::new(
            lid.user.as_str(),
            pn.user.as_str(),
            crate::lid_pn_cache::LearningSource::Usync,
        ))
        .await;
}

/// A first identity installed only under the known LID alias ends the
/// skip: the fallback reads both namespaces, so skipping on the phone
/// namespace alone would silently drop the member.
#[tokio::test]
async fn group_absent_miss_yields_to_an_alias_only_first_install() {
    let (client, transport, refused, refused_lid, users) =
        alias_pair_client("12025550223", "100000000000223", "12025550224").await;
    let mut requests = 0usize;

    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity", "identity"]);
    first.unwrap();
    assert!(client.load_device_record_for_jid(&refused).await.is_none());

    seed_adv_primary(&client, &refused_lid).await;
    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users,
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync"], "an alias identity ends the skip");
    let (devices, complete) = second.unwrap();
    assert!(complete);
    assert!(
        devices.contains(&refused.with_device(2)),
        "the alias-installed member resolves from the fresh list: {devices:?}"
    );
    client.signal_shutdown_sync();
}

/// A refused LID-alias identity query followed by an absent phone
/// answer is ambiguous, not a completed empty answer: the next
/// resolve still spends its device-list IQ.
#[tokio::test]
async fn group_alias_refusal_then_absent_does_not_skip_the_device_list() {
    let (client, transport, refused, _refused_lid, users) =
        alias_pair_client("12025550225", "100000000000225", "12025550226").await;
    let mut requests = 0usize;

    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::LidErroredOthersAbsent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity", "identity"]);
    first.unwrap();
    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users,
        &mut requests,
        RefusedIdentityAnswer::LidErroredOthersAbsent,
    )
    .await;
    assert_eq!(kinds, ["usync"], "an ambiguous absent never skips");
    let (devices, complete) = second.unwrap();
    assert!(!complete);
    assert!(devices.contains(&refused.to_non_ad()));
    client.signal_shutdown_sync();
}

/// An identity answer whose only child the public parser cannot
/// attribute is not a completed empty answer either.
#[tokio::test]
async fn group_unattributed_identity_answer_does_not_skip_the_device_list() {
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550227");
    let accepted = Jid::pn("12025550228");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;

    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Unattributed,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();
    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users,
        &mut requests,
        RefusedIdentityAnswer::Unattributed,
    )
    .await;
    assert_eq!(kinds, ["usync"], "an unattributed answer never skips");
    let (devices, complete) = second.unwrap();
    assert!(!complete);
    assert!(devices.contains(&refused.to_non_ad()));
    client.signal_shutdown_sync();
}

/// A connection change while the skip decision waits on the primary
/// lock must not authorize the skip against the retired generation.
#[tokio::test]
async fn group_absent_skip_rechecks_the_live_connection_generation() {
    use wacore::types::jid::JidExt as _;
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550229");
    let accepted = Jid::pn("12025550230");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;

    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();

    let lock = client
        .session_lock_for(refused.to_protocol_address().as_str())
        .await;
    let guard = lock.lock().await;
    let baseline = Arc::strong_count(&lock);
    let running = client.clone();
    let driving_transport = transport.clone();
    let drive_users = users.clone();
    let driving = tokio::spawn(async move {
        drive_refused_group_resolve(
            &running,
            &driving_transport,
            drive_users,
            &mut requests,
            RefusedIdentityAnswer::Absent,
        )
        .await
    });
    crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
    client
        .connection_generation
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    drop(guard);
    let (second, kinds) = driving.await.unwrap();
    assert_eq!(
        kinds,
        ["usync", "bundle", "identity"],
        "a stale generation sample never authorizes the skip"
    );
    second.unwrap();
    client.signal_shutdown_sync();
}

/// A mixed batch never skips: when cold B still needs its query, A
/// stays in the ordinary fetch, so an identity installed for A while
/// that query is outstanding cannot drop A from the fanout.
#[tokio::test]
async fn group_mixed_batch_fetches_all_unresolved_despite_absent_miss() {
    let (client, transport) = create_iq_test_client().await;
    let absent = Jid::pn("12025550231");
    let cold = Jid::pn("12025550232");
    let accepted = Jid::pn("12025550233");
    seed_adv_primary(&client, &accepted).await;
    let mut requests = 0usize;

    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        vec![absent.clone(), accepted.clone()],
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();

    let running = client.clone();
    let users = vec![absent.clone(), cold.clone(), accepted.clone()];
    let mut operation =
        tokio::spawn(async move { running.get_group_user_devices_owned(users).await });
    let first_iq = decode_sent_iq(&transport, requests).await;
    let requested: Vec<Jid> = first_iq
        .get()
        .get_optional_child("usync")
        .unwrap()
        .get_optional_child("list")
        .unwrap()
        .children()
        .unwrap()
        .iter()
        .map(|user| user.attrs().optional_jid("jid").unwrap())
        .collect();
    assert!(
        requested.contains(&absent) && requested.contains(&cold),
        "the mixed batch fetches every unresolved user: {requested:?}"
    );
    seed_adv_primary(&client, &absent).await;

    let result = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::select! {
                result = &mut operation => break result.unwrap(),
                _kind = answer_refused_contact_iq(
                    &client,
                    &transport,
                    requests,
                    RefusedIdentityAnswer::Absent,
                ) => {
                    requests += 1;
                }
            }
        }
    })
    .await
    .expect("mixed resolution must finish");
    let (devices, complete) = result.unwrap();
    assert!(!complete, "cold still only has its primary fallback");
    assert!(
        devices.contains(&absent.with_device(2)),
        "the member installed mid-flight keeps its resolved devices: {devices:?}"
    );
    assert!(devices.contains(&cold.to_non_ad()));
    assert!(devices.contains(&accepted.with_device(2)));
    client.signal_shutdown_sync();
}

/// A hosted unresolved user keeps the unmodified fetch and its hosted
/// primary fallback, never an ordinary-namespace stand-in.
#[tokio::test]
async fn group_absent_hosted_user_keeps_hosted_fallback_namespace() {
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::new("12025550234", wacore_binary::Server::Hosted).into_non_ad();
    let accepted = Jid::pn("12025550235");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;

    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    let (devices, complete) = first.unwrap();
    assert!(!complete);
    assert!(devices.contains(&refused));
    assert!(!devices.contains(&Jid::pn("12025550234")));

    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users,
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync"], "hosted users take the unmodified fetch");
    let (devices, complete) = second.unwrap();
    assert!(!complete);
    assert!(
        devices.contains(&refused),
        "the fallback stays in the requested hosted namespace: {devices:?}"
    );
    assert!(!devices.contains(&Jid::pn("12025550234")));
    client.signal_shutdown_sync();
}
