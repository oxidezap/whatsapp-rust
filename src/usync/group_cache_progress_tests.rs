use super::tests::{
    RefusedIdentityAnswer, adv_wire_response, adv_wire_response_with_device,
    adv_wire_response_with_hosting, answer_refused_contact_iq, signed_key_index_bytes,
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

async fn answer_usync_request(
    client: &Arc<Client>,
    iq: &Arc<wacore_binary::OwnedNodeRef>,
) -> Vec<Jid> {
    let node = iq.get();
    let id = node.attrs().optional_string("id").unwrap().into_owned();
    let requested: Vec<Jid> = node
        .get_optional_child("usync")
        .unwrap()
        .get_optional_child("list")
        .unwrap()
        .children()
        .unwrap()
        .iter()
        .map(|user| user.attrs().optional_jid("jid").unwrap())
        .collect();
    let rows: Vec<_> = requested
        .iter()
        .map(|user| {
            adv_wire_response(user, signed_key_index_bytes(vec![1], 1))
                .get_optional_child("usync")
                .unwrap()
                .get_optional_child("list")
                .unwrap()
                .children()
                .unwrap()[0]
                .clone()
        })
        .collect();
    let response = NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list").children(rows).build()])
            .build()])
        .build();
    answer_iq(client, &id, &response).await;
    requested
}

/// Park until a waiter has joined the cold flight covering `user`. The join
/// counter makes the negative assertion that follows a proof, not a timing
/// guess: once the waiter is counted it has passed the registry probe and
/// is waiting on the flight, so anything it sends would already be sent.
async fn wait_for_flight_join(client: &Client, user: &Jid) {
    wait_for_flight_joins(client, user, 1).await;
}

/// Wait until `expected` waiters have joined the flight covering `user`.
/// Waiters covering different users of one flight share its counter, so
/// a second waiter on the same flight needs the higher expected count
/// before the first waiter's join can satisfy the wait.
async fn wait_for_flight_joins(client: &Client, user: &Jid, expected: usize) {
    let generation = client
        .connection_generation
        .load(std::sync::atomic::Ordering::Acquire);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if client
                .inbound_queues()
                .adv_bootstrap()
                .device_list_flights
                .joins(generation, user)
                >= expected
            {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("waiter must join the cold flight");
}

fn assert_devices_for(devices: &[Jid], users: &[&Jid]) {
    for user in users {
        assert!(
            devices.contains(&user.with_device(0)),
            "primary present for {user}: {devices:?}"
        );
        assert!(
            devices.contains(&user.with_device(2)),
            "companion present for {user}: {devices:?}"
        );
    }
}

/// Two simultaneous identical cold group resolves share one USync IQ. The
/// waiter parks on the leader flight, then serves itself from the registry
/// the leader published into, so both callers win independently.
#[tokio::test]
async fn concurrent_cold_group_resolves_share_one_usync_iq() {
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550231");
    let b = Jid::pn("12025550232");
    for user in [&a, &b] {
        seed_adv_primary(&client, user).await;
    }
    let users = vec![a.clone(), b.clone()];
    let leader_users = users.clone();
    let leader = tokio::spawn({
        let running = client.clone();
        async move { running.get_group_user_devices_owned(leader_users).await }
    });
    let first = decode_sent_iq(&transport, 0).await;
    let waiter = tokio::spawn({
        let running = client.clone();
        async move { running.get_group_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &a).await;
    assert_eq!(
        transport.sent_count(),
        1,
        "the identical concurrent resolve must not send a second IQ"
    );
    let requested = answer_usync_request(&client, &first).await;
    assert_eq!(requested, vec![a.clone(), b.clone()]);
    let (leader_devices, leader_complete) = leader.await.unwrap().unwrap();
    let (waiter_devices, waiter_complete) = waiter.await.unwrap().unwrap();
    assert!(leader_complete && waiter_complete);
    assert_devices_for(&leader_devices, &[&a, &b]);
    assert_devices_for(&waiter_devices, &[&a, &b]);
    assert_eq!(transport.sent_count(), 1);
    // A later sequential resolve is a warm registry hit and sends nothing.
    let (warm_devices, warm_complete) = client
        .get_group_user_devices_owned(vec![a.clone(), b.clone()])
        .await
        .unwrap();
    assert!(warm_complete);
    assert_devices_for(&warm_devices, &[&a, &b]);
    assert_eq!(transport.sent_count(), 1, "warm resolve sent an IQ");
    client.signal_shutdown_sync();
}

/// A group resolve and a DM resolve racing over the same cold users share
/// the leader fetch even though their apply policies differ. The waiter
/// still computes its own completeness from the published registry.
#[tokio::test]
async fn concurrent_cold_group_and_dm_resolves_share_one_usync_iq() {
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550241");
    let b = Jid::pn("12025550242");
    for user in [&a, &b] {
        seed_adv_primary(&client, user).await;
    }
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone(), b.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let first = decode_sent_iq(&transport, 0).await;
    let waiter = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone(), b.clone()];
        async move { running.get_group_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &b).await;
    assert_eq!(transport.sent_count(), 1);
    let requested = answer_usync_request(&client, &first).await;
    assert_eq!(requested, vec![a.clone(), b.clone()]);
    let leader_devices = leader.await.unwrap().unwrap();
    let (waiter_devices, waiter_complete) = waiter.await.unwrap().unwrap();
    assert!(waiter_complete);
    assert_devices_for(&leader_devices, &[&a, &b]);
    assert_devices_for(&waiter_devices, &[&a, &b]);
    assert_eq!(transport.sent_count(), 1);
    client.signal_shutdown_sync();
}

/// Partial overlap: the second caller leads only the users no flight
/// covers. Its IQ carries exactly the uncovered user, and it does not
/// finish until the flight covering its other user also lands.
#[tokio::test]
async fn cold_resolve_fetches_only_users_no_flight_covers() {
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550251");
    let b = Jid::pn("12025550252");
    let c = Jid::pn("12025550253");
    for user in [&a, &b, &c] {
        seed_adv_primary(&client, user).await;
    }
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone(), b.clone()];
        async move { running.get_group_user_devices_owned(users).await }
    });
    let first = decode_sent_iq(&transport, 0).await;
    let waiter = tokio::spawn({
        let running = client.clone();
        let users = vec![b.clone(), c.clone()];
        async move { running.get_group_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &b).await;
    let second = decode_sent_iq(&transport, 1).await;
    let second_requested = answer_usync_request(&client, &second).await;
    assert_eq!(
        second_requested,
        vec![c.clone()],
        "the overlapping caller fetches only the uncovered user"
    );
    // Barrier: the waiter's own flight for c has retired, so it is parked
    // on the leader flight covering b and cannot have finished.
    wait_for_flight_entries(&client, 2).await;
    assert!(
        !waiter.is_finished(),
        "waiter finished before the flight covering b landed"
    );
    let first_requested = answer_usync_request(&client, &first).await;
    assert_eq!(first_requested, vec![a.clone(), b.clone()]);
    let (leader_devices, leader_complete) = leader.await.unwrap().unwrap();
    let (waiter_devices, waiter_complete) = waiter.await.unwrap().unwrap();
    assert!(leader_complete && waiter_complete);
    assert_devices_for(&leader_devices, &[&a, &b]);
    assert_devices_for(&waiter_devices, &[&b, &c]);
    assert_eq!(transport.sent_count(), 2);
    client.signal_shutdown_sync();
}

fn hosted_wire_response(user: &Jid) -> wacore_binary::Node {
    let mut signed =
        waproto::codec::adv_signed_key_index_list_decode(&signed_key_index_bytes(vec![1], 1))
            .unwrap();
    signed.account_signature_key = Some(
        crate::test_utils::adv_test_account()
            .public_key
            .public_key_bytes()
            .to_vec(),
    );
    let bytes = waproto::codec::adv_signed_key_index_list_to_vec(&signed);
    assert!(wacore::adv::verify_hosted_key_index_list(&bytes).is_some());
    adv_wire_response_with_hosting(user, bytes, 2, true)
}

/// A lookup inside the durability hook joins an outside hosted flight. The
/// leader needs the processing permit the hook caller holds, so the hook
/// lookup must fail fast. It must not wait for the leader, and the leader
/// publishes only after the hook task has released the permit.
#[tokio::test]
async fn inbound_hook_lookup_joining_a_hosted_flight_fails_fast_and_frees_the_leader() {
    let (client, transport) = create_iq_test_client().await;
    let user = Jid::pn("12025550911");
    seed_adv_primary(&client, &user).await;
    client.enter_drain_mode_for_tests();
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![user.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let first = decode_sent_iq(&transport, 0).await;
    let hook = tokio::spawn({
        let running = client.clone();
        let hook_user = user.clone();
        async move {
            let _permit = running.acquire_message_processing_permit().await;
            crate::message::commit_batch::poll_as_inbound_durability_hook_for_tests(
                &running,
                running.get_user_devices_owned(vec![hook_user]),
            )
            .await
        }
    });
    wait_for_flight_join(&client, &user).await;
    let id = first
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    answer_iq(&client, &id, &hosted_wire_response(&user)).await;
    let hook_result = tokio::time::timeout(Duration::from_secs(5), hook)
        .await
        .expect("hook lookup must return instead of waiting on the leader")
        .unwrap();
    let error = hook_result.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("cannot run inside an inbound durability hook"),
        "{error}"
    );
    let leader_devices = tokio::time::timeout(Duration::from_secs(5), leader)
        .await
        .expect("leader must publish after the hook releases the permit")
        .unwrap()
        .unwrap();
    assert!(leader_devices.contains(&user.with_device(0)));
    assert!(
        leader_devices
            .iter()
            .any(|device| device.user == user.user && device.device == 2 && device.is_hosted())
    );
    assert_eq!(transport.sent_count(), 1);
    client.signal_shutdown_sync();
}

/// A mixed claim inside the hook covers one outside user and leads another.
/// The lookup must reject before it fetches the uncovered user. That keeps
/// the failed call free of partial registry effects, and dropping the
/// claim must retire the uncovered flight so a later call can lead it.
#[tokio::test]
async fn inbound_hook_lookup_rejects_a_mixed_claim_before_fetching_uncovered_users() {
    let (client, transport) = create_iq_test_client().await;
    let covered_user = Jid::pn("12025550912");
    let uncovered_user = Jid::pn("12025550913");
    for user in [&covered_user, &uncovered_user] {
        seed_adv_primary(&client, user).await;
    }
    client.enter_drain_mode_for_tests();
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![covered_user.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let first = decode_sent_iq(&transport, 0).await;
    let hook = tokio::spawn({
        let running = client.clone();
        let users = vec![covered_user.clone(), uncovered_user.clone()];
        async move {
            let _permit = running.acquire_message_processing_permit().await;
            crate::message::commit_batch::poll_as_inbound_durability_hook_for_tests(
                &running,
                running.get_user_devices_owned(users),
            )
            .await
        }
    });
    wait_for_flight_join(&client, &covered_user).await;
    let hook_result = tokio::time::timeout(Duration::from_secs(5), hook)
        .await
        .expect("hook lookup must reject a mixed claim before waiting")
        .unwrap();
    let error = hook_result.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("cannot run inside an inbound durability hook"),
        "{error}"
    );
    assert_eq!(
        transport.sent_count(),
        1,
        "the rejected mixed claim must not fetch the uncovered user"
    );
    assert!(
        client
            .load_device_record_for_jid(&uncovered_user)
            .await
            .is_none(),
        "the rejected mixed claim must not publish the uncovered user"
    );
    wait_for_flight_entries(&client, 1).await;
    let id = first
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    answer_iq(&client, &id, &hosted_wire_response(&covered_user)).await;
    let leader_devices = tokio::time::timeout(Duration::from_secs(5), leader)
        .await
        .expect("leader must publish after the hook releases the permit")
        .unwrap()
        .unwrap();
    assert!(leader_devices.contains(&covered_user.with_device(0)));
    assert!(
        leader_devices
            .iter()
            .any(|device| device.user == covered_user.user
                && device.device == 2
                && device.is_hosted())
    );

    let outside = tokio::spawn({
        let running = client.clone();
        let users = vec![uncovered_user.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let second = decode_sent_iq(&transport, 1).await;
    let requested = answer_usync_request(&client, &second).await;
    assert_eq!(requested, vec![uncovered_user.clone()]);
    let outside_devices = tokio::time::timeout(Duration::from_secs(5), outside)
        .await
        .expect("outside lookup must lead the user the hook claim dropped")
        .unwrap()
        .unwrap();
    assert_devices_for(&outside_devices, &[&uncovered_user]);
    assert_eq!(transport.sent_count(), 2);
    client.signal_shutdown_sync();
}

/// A leader whose fetch the server refuses hands the refusal to its
/// joiner. The joiner returns the same typed refusal (code and backoff
/// included) instead of re-sending the refused request, so N concurrent
/// callers cost one refused IQ, not N serial retries.
#[tokio::test]
async fn cold_dm_resolve_shares_leader_refusal_without_retry() {
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550261");
    seed_adv_primary(&client, &a).await;
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let first = decode_sent_iq(&transport, 0).await;
    let waiter = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &a).await;
    assert_eq!(transport.sent_count(), 1);
    let id = first
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    let error = NodeBuilder::new("iq")
        .attr("id", id.as_str())
        .attr("type", "error")
        .attr("from", "s.whatsapp.net")
        .children([NodeBuilder::new("error")
            .attr("code", "500")
            .attr("text", "internal-server-error")
            .attr("backoff", "30")
            .build()])
        .build();
    answer_iq(&client, &id, &error).await;
    let leader_result = tokio::time::timeout(Duration::from_secs(5), leader)
        .await
        .expect("leader must finish")
        .unwrap();
    let leader_error = leader_result.unwrap_err();
    assert!(
        leader_error.to_string().contains("code=500"),
        "leader keeps the refusal: {leader_error}"
    );
    let waiter_result = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("waiter must finish")
        .unwrap();
    let waiter_error = waiter_result.unwrap_err();
    assert!(
        waiter_error.to_string().contains("code=500"),
        "joiner returns the shared refusal: {waiter_error}"
    );
    assert!(
        waiter_error.to_string().contains("backoff=Some(30)"),
        "joiner keeps the server backoff: {waiter_error}"
    );
    assert_eq!(
        transport.sent_count(),
        1,
        "the shared refusal must not turn into a per-caller retry"
    );
    client.signal_shutdown_sync();
}

/// Cancelling the leader releases its joiner to lead the user itself: the
/// lease drops with the future and records no refusal, the joiner wakes,
/// and a fresh attempt stays possible instead of inheriting cancellation.
#[tokio::test]
async fn cold_dm_resolve_retries_after_leader_cancellation() {
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550271");
    seed_adv_primary(&client, &a).await;
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let _first = decode_sent_iq(&transport, 0).await;
    let waiter = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &a).await;
    assert_eq!(transport.sent_count(), 1);
    leader.abort();
    let leader_error = leader.await.unwrap_err();
    assert!(leader_error.is_cancelled());
    let second = decode_sent_iq(&transport, 1).await;
    let requested = answer_usync_request(&client, &second).await;
    assert_eq!(requested, vec![a.clone()]);
    let waiter_devices = waiter.await.unwrap().unwrap();
    assert_devices_for(&waiter_devices, &[&a]);
    assert_eq!(transport.sent_count(), 2);
    client.signal_shutdown_sync();
}

async fn wait_for_flight_entries(client: &Client, expected: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if client
                .inbound_queues()
                .adv_bootstrap()
                .device_list_flights
                .debug_counts()
                .0
                == expected
            {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("flight entries must settle");
}

/// `notify_connection_shutdown` fires the connection signal with no
/// generation bump. A joiner parked on a leader flight must stop promptly
/// with the connection error: it cannot loop on the fired signal, park on
/// the dead leader, or spend a new fetch on the same connection.
#[tokio::test]
async fn cold_joiner_stops_on_connection_shutdown_without_a_new_fetch() {
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550291");
    seed_adv_primary(&client, &a).await;
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let _first = decode_sent_iq(&transport, 0).await;
    let waiter = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &a).await;
    assert_eq!(transport.sent_count(), 1);
    let generation_before = client
        .connection_generation
        .load(std::sync::atomic::Ordering::Acquire);
    client.notify_connection_shutdown();
    assert_eq!(
        client
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire),
        generation_before,
        "this shutdown path must not bump the generation"
    );
    let waiter_result = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("joiner must stop promptly on shutdown")
        .unwrap();
    let error = waiter_result.unwrap_err();
    assert!(
        error.to_string().contains("not connected"),
        "joiner stops with the connection error: {error}"
    );
    assert_eq!(transport.sent_count(), 1, "no new fetch was sent");
    leader.abort();
    let _ = leader.await;
    client.signal_shutdown_sync();
}

/// Partial overlap under shutdown: the waiter's own fetch for its uncovered
/// user completes and its flight retires at once, while it is still joined
/// on the leader for the shared user. Shutdown then stops the waiter with
/// the connection error and no retry fetch for the shared user.
#[tokio::test]
async fn cold_partial_joiner_retires_own_flight_then_stops_on_shutdown() {
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550301");
    let b = Jid::pn("12025550302");
    let c = Jid::pn("12025550303");
    for user in [&a, &b, &c] {
        seed_adv_primary(&client, user).await;
    }
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone(), b.clone()];
        async move { running.get_group_user_devices_owned(users).await }
    });
    let _first = decode_sent_iq(&transport, 0).await;
    let waiter = tokio::spawn({
        let running = client.clone();
        let users = vec![b.clone(), c.clone()];
        async move { running.get_group_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &b).await;
    let second = decode_sent_iq(&transport, 1).await;
    let second_requested = answer_usync_request(&client, &second).await;
    assert_eq!(second_requested, vec![c.clone()]);
    // The covered flight (a, b) stays; the waiter's own flight for c is
    // retired as soon as its fetch ends, not when the joined flight does.
    wait_for_flight_entries(&client, 2).await;
    assert!(
        !waiter.is_finished(),
        "waiter is parked on the shared flight"
    );
    client.notify_connection_shutdown();
    let waiter_result = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("waiter must stop promptly on shutdown")
        .unwrap();
    let error = waiter_result.unwrap_err();
    assert!(
        error.to_string().contains("not connected"),
        "waiter stops with the connection error: {error}"
    );
    assert_eq!(
        transport.sent_count(),
        2,
        "no retry fetch for the shared user"
    );
    leader.abort();
    let _ = leader.await;
    client.signal_shutdown_sync();
}

/// Strict Refresh is an authoritative fetch, not a cache-preferred resolve.
/// It never joins a cold flight: while a cold fetch for the same users is
/// in flight, a refresh sends its own IQ over the full set.
#[tokio::test]
async fn strict_refresh_never_joins_a_cold_flight() {
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550281");
    let b = Jid::pn("12025550282");
    for user in [&a, &b] {
        seed_adv_primary(&client, user).await;
    }
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone(), b.clone()];
        async move { running.get_group_user_devices_owned(users).await }
    });
    let first = decode_sent_iq(&transport, 0).await;
    let refresh = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone(), b.clone()];
        async move { running.refresh_group_user_devices(users).await }
    });
    let second = decode_sent_iq(&transport, 1).await;
    let refresh_requested = answer_usync_request(&client, &second).await;
    assert_eq!(
        refresh_requested,
        vec![a.clone(), b.clone()],
        "strict refresh re-queries the full set instead of joining"
    );
    let refresh_devices = refresh.await.unwrap().unwrap();
    assert_devices_for(&refresh_devices, &[&a, &b]);
    let cold_requested = answer_usync_request(&client, &first).await;
    assert_eq!(cold_requested, vec![a.clone(), b.clone()]);
    let (leader_devices, leader_complete) = leader.await.unwrap().unwrap();
    assert!(leader_complete);
    assert_devices_for(&leader_devices, &[&a, &b]);
    assert_eq!(transport.sent_count(), 2);
    client.signal_shutdown_sync();
}

#[test]
fn retained_bytes_charge_each_flight_once_regardless_of_batch_size() {
    let registry = Arc::new(crate::prekeys::AdvBootstrapRegistry::default());
    let topology = crate::client::device_topology::DeviceTopology::new();
    let flights = &registry.device_list_flights;
    let users: Vec<_> = (0..64)
        .map(|n| Jid::pn(format!("120255501{n:02}")))
        .collect();
    let claim = |users| registry.claim_device_list_flights(1, users, topology.current(), &topology);
    let batch = claim(users.clone());
    let shared = flights.retained_bytes();
    let joined = claim(users.clone());
    assert_eq!(flights.retained_bytes(), shared);
    drop((joined, batch));
    assert_eq!(flights.retained_bytes(), 0);

    let separate: Vec<_> = users.into_iter().map(|user| claim(vec![user])).collect();
    let per_flight = size_of::<DeviceListFlight>() + 4 * size_of::<usize>();
    assert_eq!(
        flights.retained_bytes(),
        shared + (separate.len() - 1) * per_flight
    );
    drop(separate);
    assert_eq!(flights.retained_bytes(), 0);
}

/// A drained burst leaves no flight state behind. The per-generation table
/// is removed with its last lease, so neither entries nor their capacity
/// stay retained. The proof is exact: a second identical cold burst after
/// invalidation returns retained bytes to precisely the post-first-burst
/// steady state, with no tolerance band.
#[tokio::test]
async fn cold_flights_release_their_tables_after_a_burst() {
    let (client, transport) = create_iq_test_client().await;
    let users: Vec<Jid> = (1..=48u32)
        .map(|n| Jid::pn(format!("120255503{n:02}")))
        .collect();
    for user in &users {
        seed_adv_primary(&client, user).await;
    }
    assert!(
        client
            .inbound_queues()
            .adv_bootstrap_if_initialized()
            .is_none(),
        "cold discovery registry existed before first cold use"
    );
    let flights = &client.inbound_queues().adv_bootstrap().device_list_flights;
    assert_eq!(flights.debug_counts(), (0, 0));
    let leader = tokio::spawn({
        let running = client.clone();
        let users = users.clone();
        async move { running.get_user_devices_owned(users).await }
    });
    let first = decode_sent_iq(&transport, 0).await;
    let waiter = tokio::spawn({
        let running = client.clone();
        let users = users.clone();
        async move { running.get_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &users[0]).await;
    let requested = answer_usync_request(&client, &first).await;
    assert_eq!(requested.len(), users.len());
    let leader_devices = leader.await.unwrap().unwrap();
    let waiter_devices = waiter.await.unwrap().unwrap();
    assert_eq!(leader_devices.len(), users.len() * 2);
    assert_eq!(waiter_devices.len(), users.len() * 2);
    assert_eq!(transport.sent_count(), 1);
    let flights = &client.inbound_queues().adv_bootstrap().device_list_flights;
    assert_eq!(
        flights.debug_counts(),
        (0, 0),
        "drained flights keep their tables retained"
    );
    assert_eq!(
        flights.retained_bytes(),
        0,
        "drained flights retain dynamic bytes"
    );
    let retained_after_first = flights.retained_bytes();

    // Second identical cold burst, now sequential. Retained bytes must land
    // exactly on the post-first-burst steady state.
    for user in &users {
        client.invalidate_device_cache(&user.user).await;
    }
    let second_leader = tokio::spawn({
        let running = client.clone();
        let users = users.clone();
        async move { running.get_user_devices_owned(users).await }
    });
    let second = decode_sent_iq(&transport, 1).await;
    let second_requested = answer_usync_request(&client, &second).await;
    assert_eq!(second_requested.len(), users.len());
    let second_devices = second_leader.await.unwrap().unwrap();
    assert_eq!(second_devices.len(), users.len() * 2);
    let flights = &client.inbound_queues().adv_bootstrap().device_list_flights;
    assert_eq!(flights.debug_counts(), (0, 0));
    assert_eq!(flights.retained_bytes(), 0);
    assert_eq!(
        flights.retained_bytes(),
        retained_after_first,
        "retained flight bytes drifted between identical drained bursts"
    );
    client.signal_shutdown_sync();
}

/// Generation-only retirement: the leader is cancelled and the connection
/// generation moves before the joiner re-claims. The joiner stops with the
/// connection error and sends no replacement fetch on the new connection,
/// even though its covered user is still missing.
#[tokio::test]
async fn cold_joiner_stops_when_generation_retires_after_leader_cancellation() {
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550401");
    seed_adv_primary(&client, &a).await;
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let _first = decode_sent_iq(&transport, 0).await;
    let waiter = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &a).await;
    assert_eq!(transport.sent_count(), 1);
    // Retire the scope first, while the joiner is still parked, then cancel
    // the leader. No interleaving lets the joiner re-claim in between: it
    // only wakes when the lease drops, and by then its generation is gone.
    client
        .connection_generation
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    leader.abort();
    let leader_error = leader.await.unwrap_err();
    assert!(leader_error.is_cancelled());
    let waiter_result = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("joiner must stop promptly on retirement")
        .unwrap();
    let error = waiter_result.unwrap_err();
    assert!(
        error.to_string().contains("not connected"),
        "joiner stops with the connection error: {error}"
    );
    assert_eq!(transport.sent_count(), 1, "no replacement fetch was issued");
    client.signal_shutdown_sync();
}

/// Omitted covered user: the leader answer carries no row for the shared
/// user. The joiner does not inherit the omission as complete. It fetches
/// that user itself, under its own group policy, and completes.
#[tokio::test]
async fn cold_joiner_fetches_omitted_user_under_own_policy() {
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550411");
    let b = Jid::pn("12025550412");
    for user in [&a, &b] {
        seed_adv_primary(&client, user).await;
    }
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone(), b.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let first = decode_sent_iq(&transport, 0).await;
    let waiter = tokio::spawn({
        let running = client.clone();
        let users = vec![b.clone()];
        async move { running.get_group_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &b).await;
    assert_eq!(transport.sent_count(), 1);
    // Answer the leader with a row for a only. b is omitted.
    let id = first
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    let row_a = adv_wire_response(&a, signed_key_index_bytes(vec![1], 1))
        .get_optional_child("usync")
        .unwrap()
        .get_optional_child("list")
        .unwrap()
        .children()
        .unwrap()[0]
        .clone();
    let response = NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list").children([row_a]).build()])
            .build()])
        .build();
    answer_iq(&client, &id, &response).await;
    let leader_devices = leader.await.unwrap().unwrap();
    assert_devices_for(&leader_devices, &[&a]);
    let second = decode_sent_iq(&transport, 1).await;
    let requested = answer_usync_request(&client, &second).await;
    assert_eq!(
        requested,
        vec![b.clone()],
        "the joiner fetches the omitted user itself"
    );
    let (waiter_devices, waiter_complete) = waiter.await.unwrap().unwrap();
    assert!(waiter_complete);
    assert_devices_for(&waiter_devices, &[&b]);
    assert_eq!(transport.sent_count(), 2);
    client.signal_shutdown_sync();
}

/// ACK delivery attaches the queue sidecar without touching cold
/// discovery. The flight registry lives inside that cold attachment, so an
/// ACK-only client allocates nothing for device-list flights and its
/// predecessor sidecar layout is unchanged.
#[tokio::test]
async fn ack_only_client_allocates_no_cold_discovery_registry() {
    let (client, _transport) = create_iq_test_client().await;
    assert!(
        client
            .inbound_queues()
            .adv_bootstrap_if_initialized()
            .is_none(),
        "cold discovery registry existed before any use"
    );
    let _ack = client.inbound_queues().ack_queue();
    assert!(
        client
            .inbound_queues()
            .adv_bootstrap_if_initialized()
            .is_none(),
        "attaching ACK delivery allocated the cold discovery registry"
    );
    client.signal_shutdown_sync();
}

/// The generation a cold operation started under must still be current
/// when its first miss captures the scope. A moved generation stops the
/// operation before any claim.
#[tokio::test]
async fn cold_scope_for_miss_rejects_a_retired_generation() {
    let (client, _transport) = create_iq_test_client().await;
    let generation = client
        .connection_generation
        .load(std::sync::atomic::Ordering::Acquire);
    assert!(client.cold_scope_for_miss(generation).is_ok());
    client
        .connection_generation
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    assert!(
        client.cold_scope_for_miss(generation).is_err(),
        "a scope from the retired generation must not be accepted"
    );
    assert!(client.cold_scope_for_miss(generation + 1).is_ok());
    client.signal_shutdown_sync();
}

/// A refusal that lands after the scope retired is stale for every caller
/// on that scope. The leader records it for its flight, then stops with
/// the connection error instead of returning the refusal, and the joiner
/// stops the same way. Neither re-sends the refused request.
#[tokio::test]
async fn cold_resolve_returns_retirement_before_a_delayed_refusal() {
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550421");
    seed_adv_primary(&client, &a).await;
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let first = decode_sent_iq(&transport, 0).await;
    let waiter = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &a).await;
    assert_eq!(transport.sent_count(), 1);
    client
        .connection_generation
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    let id = first
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    let refusal = NodeBuilder::new("iq")
        .attr("id", id.as_str())
        .attr("type", "error")
        .attr("from", "s.whatsapp.net")
        .children([NodeBuilder::new("error")
            .attr("code", "500")
            .attr("text", "internal-server-error")
            .attr("backoff", "30")
            .build()])
        .build();
    answer_iq(&client, &id, &refusal).await;
    let leader_result = tokio::time::timeout(Duration::from_secs(5), leader)
        .await
        .expect("leader must finish")
        .unwrap();
    let leader_error = leader_result.unwrap_err();
    assert!(
        leader_error.to_string().contains("not connected"),
        "retired leader stops with the connection error: {leader_error}"
    );
    assert!(
        !leader_error.to_string().contains("code=500"),
        "stale refusal must not be the leader outcome: {leader_error}"
    );
    let waiter_result = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("waiter must finish")
        .unwrap();
    let waiter_error = waiter_result.unwrap_err();
    assert!(
        waiter_error.to_string().contains("not connected"),
        "waiter stops with the connection error: {waiter_error}"
    );
    assert_eq!(transport.sent_count(), 1);
    client.signal_shutdown_sync();
}

/// The confirmed-absent batch rides to the result on the guarded verdict
/// alone. The refused primary comes back directly, the cached sibling
/// keeps its probed devices, no IQ is spent, and the view stays partial.
#[tokio::test]
async fn group_confirmed_absent_batch_keeps_primaries_directly() {
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550441");
    let accepted = Jid::pn("12025550442");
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
    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert!(kinds.is_empty(), "confirmed batch spends no IQ: {kinds:?}");
    let (devices, complete) = second.unwrap();
    assert!(!complete, "the fallback view must not read as complete");
    assert!(
        devices.contains(&refused.to_non_ad()),
        "confirmed primary preserved directly: {devices:?}"
    );
    assert!(devices.contains(&accepted.with_device(2)));
    assert_eq!(
        devices
            .iter()
            .filter(|device| device.user == refused.user)
            .count(),
        1,
        "confirmed primary must not be duplicated: {devices:?}"
    );
    client.signal_shutdown_sync();
}

/// A generation move while the absent check waits must not combine warm
/// rows probed under the old generation with the replacement fetch. The
/// operation re-reads the full input under the live generation before
/// claiming, so the cached sibling serves its replacement row, not the
/// stale one from the first probe.
#[tokio::test]
async fn group_generation_change_rereads_cached_sibling_before_fetch() {
    use wacore::types::jid::JidExt as _;
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550431");
    let accepted = Jid::pn("12025550432");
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
    let (first_devices, _) = first.unwrap();
    assert!(first_devices.contains(&accepted.with_device(2)));

    let lock = client
        .session_lock_for(refused.to_protocol_address().as_str())
        .await;
    let guard = lock.lock().await;
    let baseline = Arc::strong_count(&lock);
    let running = client.clone();
    let driving_transport = transport.clone();
    let drive_users = users.clone();
    let driving = tokio::spawn(async move {
        let mut requests = 3usize;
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
        .update_device_list(registry_record_with_device(&accepted, 9))
        .await
        .unwrap();
    client
        .connection_generation
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    drop(guard);
    let (second, kinds) = driving.await.unwrap();
    assert_eq!(
        kinds,
        ["usync", "bundle", "identity"],
        "the stale sample loses only the skip, on the live generation"
    );
    let (devices, complete) = second.unwrap();
    assert!(!complete);
    assert!(
        devices.contains(&accepted.with_device(9)),
        "sibling serves its replacement row: {devices:?}"
    );
    assert!(
        !devices.contains(&accepted.with_device(2)),
        "stale sibling row leaked into the result: {devices:?}"
    );
    assert!(devices.contains(&refused.to_non_ad()));
    client.signal_shutdown_sync();
}

/// The same barrier with the shutdown signal fired and no generation
/// move. The pre-claim restart must not claim a replacement fetch on the
/// fired signal. The operation stops with the connection error and
/// spends no IQ.
#[tokio::test]
async fn group_shutdown_during_absent_check_stops_without_a_fetch() {
    use wacore::types::jid::JidExt as _;
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550451");
    let accepted = Jid::pn("12025550452");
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
        let mut requests = 3usize;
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
    let generation_before = client
        .connection_generation
        .load(std::sync::atomic::Ordering::Acquire);
    client.notify_connection_shutdown();
    assert_eq!(
        client
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire),
        generation_before,
        "this shutdown path must not bump the generation"
    );
    drop(guard);
    let (second, kinds) = driving.await.unwrap();
    assert!(
        kinds.is_empty(),
        "no replacement fetch was claimed: {kinds:?}"
    );
    let error = second.unwrap_err();
    assert!(
        error.to_string().contains("not connected"),
        "operation stops with the connection error: {error}"
    );
    client.signal_shutdown_sync();
}

/// Real connection cleanup fires the old shutdown signal, moves the
/// generation, and installs a fresh unfired signal. A scope captured
/// before that cleanup must stop, not recapture into the fresh signal and
/// claim a replacement fetch. The joiner is parked before its first
/// claim, exactly like the generation-only sibling control.
#[tokio::test]
async fn group_fired_old_signal_with_generation_move_never_recaptures() {
    use wacore::types::jid::JidExt as _;
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550461");
    let accepted = Jid::pn("12025550462");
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
        let mut requests = 3usize;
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
    // Cleanup order: fire the old signal, move the generation, install a
    // fresh unfired signal. The parked operation captured the old signal.
    client.notify_connection_shutdown();
    client
        .connection_generation
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    client.reset_connection_shutdown();
    drop(guard);
    let (second, kinds) = driving.await.unwrap();
    assert!(
        kinds.is_empty(),
        "no replacement fetch may be claimed: {kinds:?}"
    );
    let error = second.unwrap_err();
    assert!(
        error.to_string().contains("not connected"),
        "operation stops with the connection error: {error}"
    );
    client.signal_shutdown_sync();
}

/// Late claim, fully covered. The victim's probe reads the user as
/// missing, then the absent check parks on the user's session lock. While
/// it is parked there, the user's record is published. On release the
/// victim must recognize the publication at claim time, recheck under its
/// lease, and send no second IQ for the user.
///
/// The publish is direct because a real publisher's apply needs the same
/// session lock the victim is parked on. The topology bump it makes is
/// the same one a retiring publisher flight makes, and real concurrent
/// publishers are covered by the concurrent cold resolve tests.
#[tokio::test]
async fn late_claim_rechecks_users_published_during_probe_gap() {
    use wacore::types::jid::JidExt as _;
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550471");
    let mut requests = 0usize;
    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        vec![a.clone()],
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();
    seed_adv_primary(&client, &a).await;
    let lock = client
        .session_lock_for(a.to_protocol_address().as_str())
        .await;
    let guard = lock.lock().await;
    let baseline = Arc::strong_count(&lock);
    let victim = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_group_user_devices_owned(users).await }
    });
    crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
    client
        .update_device_list(registry_record_with_device(&a, 2))
        .await
        .unwrap();
    drop(guard);
    let (devices, complete) = tokio::time::timeout(Duration::from_secs(5), victim)
        .await
        .expect("victim must finish after release")
        .unwrap()
        .unwrap();
    assert!(complete);
    assert_devices_for(&devices, &[&a]);
    assert_eq!(
        transport.sent_count(),
        3,
        "late claimer must not re-ask for the published user"
    );
    client.signal_shutdown_sync();
}

/// Late claim, partially covered. Only one of two missing users is
/// published during the victim's probe gap. The victim rechecks under its
/// lease and asks only for the still-missing remainder.
#[tokio::test]
async fn late_claim_asks_only_for_users_still_missing_after_gap() {
    use wacore::types::jid::JidExt as _;
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550481");
    let b = Jid::pn("12025550482");
    let users = vec![a.clone(), b.clone()];
    let mut requests = 0usize;
    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    let mut sorted_kinds = kinds.clone();
    sorted_kinds.sort_unstable();
    assert_eq!(
        sorted_kinds,
        ["bundle", "bundle", "identity", "identity", "usync"],
        "one refused cascade per unseeded user"
    );
    first.unwrap();
    for user in [&a, &b] {
        seed_adv_primary(&client, user).await;
    }
    let lock = client
        .session_lock_for(a.to_protocol_address().as_str())
        .await;
    let guard = lock.lock().await;
    let baseline = Arc::strong_count(&lock);
    let victim = tokio::spawn({
        let running = client.clone();
        async move { running.get_group_user_devices_owned(users).await }
    });
    crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
    client
        .update_device_list(registry_record_with_device(&a, 2))
        .await
        .unwrap();
    drop(guard);
    let iq = decode_sent_iq(&transport, requests).await;
    let requested = answer_usync_request(&client, &iq).await;
    assert_eq!(
        requested,
        vec![b.clone()],
        "only the still-missing user is asked"
    );
    let (devices, complete) = victim.await.unwrap().unwrap();
    assert!(complete);
    assert_devices_for(&devices, &[&a, &b]);
    assert_eq!(transport.sent_count(), requests + 1);
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn cold_fetch_shares_the_dm_claim_and_scopes_refusals_to_the_remaining_users() {
    for (group, stale_gap) in [(false, false), (false, true), (true, true)] {
        let (client, transport) = create_iq_test_client().await;
        let users: Arc<[Jid]> = Arc::from([Jid::pn("12025550181"), Jid::pn("12025550182")]);
        let scope = ColdFetchScope::capture(&client);
        let expected = if stale_gap {
            client
                .update_device_list(registry_record_with_device(&users[0], 2))
                .await
                .unwrap();
            &users[1..]
        } else {
            users.as_ref()
        };
        let mut devices = Vec::new();
        let mut fetch = Box::pin(client.cold_fetch_led(
            &scope,
            group,
            stale_gap,
            &users,
            None,
            None,
            &mut devices,
        ));
        let iq = tokio::select! {
            _ = &mut fetch => panic!("fetch completed before the reply"),
            iq = decode_sent_iq(&transport, 0) => iq,
        };
        if !group && !stale_gap {
            assert!(
                Arc::strong_count(&users) > 1,
                "fetch copied the claimed users"
            );
        }
        answer_iq_refusal(&client, &iq, "503", "45").await;
        let refusal = server_refusal(&fetch.await.unwrap_err()).expect("scoped refusal");
        assert_eq!(refusal.users.as_slice(), expected);
        assert_eq!(Arc::strong_count(&users), 1);
        client.signal_shutdown_sync();
    }
}

/// Probe cost on the uncontended path. Every durable device-batch read
/// parks on a gate that this test releases and counts. An uncontended
/// cold resolve must not pay a recheck probe: the topology generation is
/// unchanged between the initial probe and the claim, so the late-claim
/// recheck never runs.
#[tokio::test]
async fn uncontended_cold_resolve_skips_the_recheck_probe() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;
    let (mut probe, _) = ProbeBackend::new();
    let (entered_tx, entered_rx) = async_channel::unbounded();
    let (release_tx, release_rx) = async_channel::unbounded();
    probe.gate_method = "after:get_devices_batch";
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    while entered_rx.try_recv().is_ok() {
        release_tx.send(()).await.unwrap();
    }
    let a = Jid::pn("12025550491");
    seed_adv_primary(&client, &a).await;
    let mut operation = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let mut batch_reads = 0usize;
    let mut iq_index = 0usize;
    let devices = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::select! {
                result = &mut operation => break result.unwrap().unwrap(),
                _gate = entered_rx.recv() => {
                    batch_reads += 1;
                    release_tx.send(()).await.unwrap();
                }
                iq = decode_sent_iq(&transport, iq_index) => {
                    answer_usync_request(&client, &iq).await;
                    iq_index += 1;
                }
            }
        }
    })
    .await
    .expect("cold resolve must finish");
    assert_devices_for(&devices, &[&a]);
    // Exactly the two durable batch reads a cold resolve already made
    // before late-claim rechecks existed: the initial registry probe and
    // the apply staging read. A trim recheck on this uncontended path
    // would make it three.
    assert_eq!(
        batch_reads, 2,
        "uncontended cold resolve must not pay a recheck probe"
    );
    client.signal_shutdown_sync();
}

async fn answer_iq_refusal(
    client: &Arc<Client>,
    iq: &Arc<wacore_binary::OwnedNodeRef>,
    code: &str,
    backoff: &str,
) {
    let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
    let refusal = NodeBuilder::new("iq")
        .attr("id", id.as_str())
        .attr("type", "error")
        .attr("from", "s.whatsapp.net")
        .children([NodeBuilder::new("error")
            .attr("code", code)
            .attr("text", "internal-server-error")
            .attr("backoff", backoff)
            .build()])
        .build();
    answer_iq(client, &id, &refusal).await;
}

/// Two leaders in flight: X asked for A+B, Y asked for C. The joiner needs
/// A+C. Returns the clients, the three users, both leader tasks, and the
/// captured IQ of X (index 5, after the five setup requests).
async fn two_flight_refusal_setup() -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
    Jid,
    Jid,
    Jid,
    tokio::task::JoinHandle<Result<(Vec<Jid>, bool), DeviceSyncError>>,
    tokio::task::JoinHandle<Result<Vec<Jid>, DeviceSyncError>>,
    Arc<wacore_binary::OwnedNodeRef>,
) {
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550501");
    let b = Jid::pn("12025550502");
    let c = Jid::pn("12025550503");
    let mut requests = 0usize;
    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        vec![a.clone(), b.clone()],
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    let mut sorted_kinds = kinds.clone();
    sorted_kinds.sort_unstable();
    assert_eq!(
        sorted_kinds,
        ["bundle", "bundle", "identity", "identity", "usync"]
    );
    first.unwrap();
    for user in [&a, &b, &c] {
        seed_adv_primary(&client, user).await;
    }
    let leader_x = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone(), b.clone()];
        async move { running.get_group_user_devices_owned(users).await }
    });
    let iq_x = decode_sent_iq(&transport, requests).await;
    let requested_x: Vec<Jid> = iq_x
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
    assert_eq!(requested_x, vec![a.clone(), b.clone()]);
    let leader_y = tokio::spawn({
        let running = client.clone();
        let users = vec![c.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let iq_y = decode_sent_iq(&transport, requests + 1).await;
    let requested_y: Vec<Jid> = iq_y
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
    assert_eq!(requested_y, vec![c.clone()]);
    (client, transport, a, b, c, leader_x, leader_y, iq_x)
}

/// A refusal from flight X (asked for A+B) must not reach a joiner that
/// only still needs C from flight Y. A resolves in the gap, Y is
/// cancelled, and the joiner fetches C itself instead of inheriting X's
/// refusal and backoff.
#[tokio::test]
async fn unrelated_flight_refusal_does_not_reach_joiner_after_cancellation() {
    let (client, transport, a, _b, c, leader_x, leader_y, iq_x) = two_flight_refusal_setup().await;
    let joiner = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone(), c.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &a).await;
    wait_for_flight_join(&client, &c).await;
    client
        .update_device_list(registry_record_with_device(&a, 2))
        .await
        .unwrap();
    answer_iq_refusal(&client, &iq_x, "500", "30").await;
    let x_error = leader_x.await.unwrap().unwrap_err();
    assert!(
        x_error.to_string().contains("code=500"),
        "leader X keeps its refusal: {x_error}"
    );
    leader_y.abort();
    let _ = leader_y.await;
    let iq = decode_sent_iq(&transport, 7).await;
    let requested = answer_usync_request(&client, &iq).await;
    assert_eq!(
        requested,
        vec![c.clone()],
        "joiner fetches only the user it still needs"
    );
    let devices = joiner.await.unwrap().unwrap();
    assert_devices_for(&devices, &[&a, &c]);
    assert_eq!(transport.sent_count(), 8);
    client.signal_shutdown_sync();
}

/// Same shape with Y answering an omission instead of being cancelled.
/// The joiner still fetches C itself and never sees X's refusal.
#[tokio::test]
async fn unrelated_flight_refusal_does_not_reach_joiner_after_omission() {
    let (client, transport, a, _b, c, leader_x, leader_y, iq_x) = two_flight_refusal_setup().await;
    let joiner = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone(), c.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &a).await;
    wait_for_flight_join(&client, &c).await;
    client
        .update_device_list(registry_record_with_device(&a, 2))
        .await
        .unwrap();
    answer_iq_refusal(&client, &iq_x, "500", "30").await;
    let x_error = leader_x.await.unwrap().unwrap_err();
    assert!(
        x_error.to_string().contains("code=500"),
        "leader X keeps its refusal: {x_error}"
    );
    let iq_y = decode_sent_iq(&transport, 6).await;
    let y_id = iq_y
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    let empty = NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list").build()])
            .build()])
        .build();
    answer_iq(&client, &y_id, &empty).await;
    let y_devices = leader_y.await.unwrap().unwrap();
    assert!(y_devices.is_empty(), "omission publishes nothing for C");
    let iq = decode_sent_iq(&transport, 7).await;
    let requested = answer_usync_request(&client, &iq).await;
    assert_eq!(
        requested,
        vec![c.clone()],
        "joiner fetches only the omitted user"
    );
    let devices = joiner.await.unwrap().unwrap();
    assert_devices_for(&devices, &[&a, &c]);
    assert_eq!(transport.sent_count(), 8);
    client.signal_shutdown_sync();
}

/// Two distinct refusals, both intersecting the joiner's still-missing
/// set. The joiner returns one of them (the first in its pending order)
/// and sends no fetch of its own.
#[tokio::test]
async fn joiner_returns_an_intersecting_refusal_without_fetching() {
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550511");
    let c = Jid::pn("12025550513");
    for user in [&a, &c] {
        seed_adv_primary(&client, user).await;
    }
    let leader_x = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let iq_x = decode_sent_iq(&transport, 0).await;
    let leader_y = tokio::spawn({
        let running = client.clone();
        let users = vec![c.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let iq_y = decode_sent_iq(&transport, 1).await;
    let joiner = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone(), c.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &a).await;
    wait_for_flight_join(&client, &c).await;
    answer_iq_refusal(&client, &iq_x, "500", "30").await;
    answer_iq_refusal(&client, &iq_y, "503", "45").await;
    let x_error = leader_x.await.unwrap().unwrap_err();
    assert!(x_error.to_string().contains("code=500"), "{x_error}");
    let y_error = leader_y.await.unwrap().unwrap_err();
    assert!(y_error.to_string().contains("code=503"), "{y_error}");
    let joiner_error = tokio::time::timeout(Duration::from_secs(5), joiner)
        .await
        .expect("joiner must finish")
        .unwrap()
        .unwrap_err();
    assert!(
        joiner_error.to_string().contains("code=500"),
        "joiner returns the first intersecting refusal: {joiner_error}"
    );
    assert!(
        joiner_error.to_string().contains("backoff=Some(30)"),
        "joiner keeps that refusal's backoff: {joiner_error}"
    );
    assert_eq!(
        transport.sent_count(),
        2,
        "joiner spends no fetch of its own"
    );
    client.signal_shutdown_sync();
}

/// Drive a parked identity bootstrap to completion: bundle replies
/// are refused, identity queries answer empty, and any device-list
/// query answers with signed rows.
async fn drive_parked_identity_task<T>(
    client: &Arc<Client>,
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    requests: &mut usize,
    parked: &mut tokio::task::JoinHandle<T>,
) -> T {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::select! {
                done = &mut *parked => break done.unwrap(),
                iq = decode_sent_iq(transport, *requests) => {
                    let node = iq.get().clone();
                    let id = node.attrs().optional_string("id").unwrap().into_owned();
                    *requests += 1;
                    let response = if node.get_optional_child("usync").is_some() {
                        let requested: Vec<Jid> = node
                            .get_optional_child("usync")
                            .unwrap()
                            .get_optional_child("list")
                            .unwrap()
                            .children()
                            .unwrap()
                            .iter()
                            .map(|user| user.attrs().optional_jid("jid").unwrap())
                            .collect();
                        let rows: Vec<_> = requested
                            .iter()
                            .map(|user| {
                                adv_wire_response(user, signed_key_index_bytes(vec![1], 1))
                                    .get_optional_child("usync")
                                    .unwrap()
                                    .get_optional_child("list")
                                    .unwrap()
                                    .children()
                                    .unwrap()[0]
                                    .clone()
                            })
                            .collect();
                        NodeBuilder::new("iq")
                            .attr("type", "result")
                            .children([
                                NodeBuilder::new("usync")
                                    .children([NodeBuilder::new("list").children(rows).build()])
                                    .build(),
                            ])
                            .build()
                    } else if node.get_optional_child("identity").is_some() {
                        NodeBuilder::new("iq")
                            .attr("id", id.as_str())
                            .attr("type", "result")
                            .children([NodeBuilder::new("list").build()])
                            .build()
                    } else {
                        NodeBuilder::new("iq")
                            .attr("id", id.as_str())
                            .attr("type", "error")
                            .attr("from", "s.whatsapp.net")
                            .children([NodeBuilder::new("error")
                                .attr("code", "400")
                                .attr("text", "bad-request")
                                .build()])
                            .build()
                    };
                    answer_iq(client, &id, &response).await;
                }
            }
        }
    })
    .await
    .expect("parked identity bootstrap must finish")
}

/// A hash-only device update forgets only the resolved contact, before
/// enqueueing its refresh. An identity answer sampled before the update
/// must not record its absent verdict over the forget, even when the
/// contact has no registry row and no verdict was cached yet. An
/// unrelated contact's remembered verdict survives untouched. The same
/// empty identity answers without the update do record a reusable
/// verdict, proven on a control contact first.
#[tokio::test]
async fn hashed_update_forgets_resolved_contact_and_blocks_stale_verdict() {
    use crate::handlers::notification::handle_devices_notification;
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};
    let (client, transport) = create_iq_test_client().await;
    let unrelated = Jid::pn("12025550532");
    let a_pn = Jid::pn("12025550531");
    let a_lid = Jid::lid("100000000000001");
    let mut requests = 0usize;
    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        vec![unrelated.clone()],
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();
    client
        .lid_pn_cache
        .add(&LidPnEntry::new(
            a_lid.user.as_str(),
            a_pn.user.as_str(),
            LearningSource::DeviceNotification,
        ))
        .await;
    // Control: the same empty identity answers through a group
    // identity bootstrap, with no device update in between, record a
    // reusable absent verdict.
    let control_pn = Jid::pn("12025550533");
    let control_lid = Jid::lid("100000000000003");
    client
        .lid_pn_cache
        .add(&LidPnEntry::new(
            control_lid.user.as_str(),
            control_pn.user.as_str(),
            LearningSource::DeviceNotification,
        ))
        .await;
    let mut control_parked = tokio::spawn({
        let running = client.clone();
        let control_pn = control_pn.clone();
        async move {
            running
                .ensure_adv_account_identity_for_refresh(&control_pn, true)
                .await
        }
    });
    let control_result =
        drive_parked_identity_task(&client, &transport, &mut requests, &mut control_parked).await;
    let control_error = control_result.unwrap_err();
    assert!(
        control_error.to_string().contains("identity"),
        "control bootstrap fails on the absent identity: {control_error}"
    );
    let (control_resolve, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        vec![control_pn.clone()],
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert!(
        kinds.is_empty(),
        "control verdict is reusable without the update: {kinds:?}"
    );
    control_resolve.unwrap();
    // Park A's bundle reply on a group identity bootstrap: the miss
    // snapshot is already taken, and no identity answer has landed
    // yet. The bootstrap records the verdict over the empty answers,
    // so a forget landing during the park must make that recorded
    // verdict stale through its topology touch alone.
    let mut parked = tokio::spawn({
        let running = client.clone();
        let a_pn = a_pn.clone();
        async move {
            running
                .ensure_adv_account_identity_for_refresh(&a_pn, true)
                .await
        }
    });
    let mut bundle_iq = None;
    for _ in 0..6 {
        let iq = decode_sent_iq(&transport, requests).await;
        let node = iq.get().clone();
        requests += 1;
        if node.get_optional_child("key").is_some() {
            bundle_iq = Some(iq);
            break;
        }
        assert!(
            node.get_optional_child("usync").is_some(),
            "unexpected IQ before bundle: {}",
            node.tag.as_ref()
        );
        let id = node.attrs().optional_string("id").unwrap().into_owned();
        let requested: Vec<Jid> = node
            .get_optional_child("usync")
            .unwrap()
            .get_optional_child("list")
            .unwrap()
            .children()
            .unwrap()
            .iter()
            .map(|user| user.attrs().optional_jid("jid").unwrap())
            .collect();
        let rows: Vec<_> = requested
            .iter()
            .map(|user| {
                adv_wire_response(user, signed_key_index_bytes(vec![1], 1))
                    .get_optional_child("usync")
                    .unwrap()
                    .get_optional_child("list")
                    .unwrap()
                    .children()
                    .unwrap()[0]
                    .clone()
            })
            .collect();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("usync")
                .children([NodeBuilder::new("list").children(rows).build()])
                .build()])
            .build();
        answer_iq(&client, &id, &response).await;
    }
    let bundle_iq = bundle_iq.expect("bundle IQ must be parked");
    client
        .offline_sync_metrics
        .active
        .store(true, std::sync::atomic::Ordering::Release);
    let notification = NodeBuilder::new("notification")
        .attr("type", "devices")
        .attr("from", "19990000046@s.whatsapp.net")
        .children([NodeBuilder::new("update").attr("hash", "s7oK").build()])
        .build();
    handle_devices_notification(&client, &notification.as_node_ref()).await;
    let pending = client.pending_device_sync.take_all();
    assert!(
        pending.contains(&a_lid.to_non_ad()),
        "hashed contact enqueued for refresh: {pending:?}"
    );
    let bundle_id = bundle_iq
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    let refused = NodeBuilder::new("iq")
        .attr("id", bundle_id.as_str())
        .attr("type", "error")
        .attr("from", "s.whatsapp.net")
        .children([NodeBuilder::new("error")
            .attr("code", "400")
            .attr("text", "bad-request")
            .build()])
        .build();
    answer_iq(&client, &bundle_id, &refused).await;
    // Remaining identity answers land after the forget touch.
    let parked_result =
        drive_parked_identity_task(&client, &transport, &mut requests, &mut parked).await;
    let parked_error = parked_result.unwrap_err();
    assert!(
        parked_error.to_string().contains("identity"),
        "group bootstrap fails on the absent identity: {parked_error}"
    );
    // The recorded verdict is stale over the forget touch: the next
    // resolve fetches again instead of skipping on it.
    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        vec![a_pn.clone()],
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    let mut sorted_kinds = kinds.clone();
    sorted_kinds.sort_unstable();
    assert_eq!(
        sorted_kinds,
        ["bundle", "identity", "identity", "usync"],
        "forgotten contact fetches again (alias and primary identity queries)"
    );
    second.unwrap();
    // The unrelated verdict was not flushed by the hashed forget.
    let (third, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        vec![unrelated.clone()],
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert!(kinds.is_empty(), "unrelated verdict retained: {kinds:?}");
    third.unwrap();
    client.signal_shutdown_sync();
}

/// Shutdown racing the absent check's guard acquisition. The check is
/// parked on the refused primary's session lock when the signal fires;
/// it must stop before the lock is released, with no wire query spent.
#[tokio::test]
async fn group_absent_check_stops_on_shutdown_before_lock_release() {
    use wacore::types::jid::JidExt as _;
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550551");
    let mut requests = 0usize;
    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        vec![a.clone()],
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();
    let lock = client
        .session_lock_for(a.to_protocol_address().as_str())
        .await;
    let guard = lock.lock().await;
    let baseline = Arc::strong_count(&lock);
    let victim = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_group_user_devices_owned(users).await }
    });
    crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
    client.notify_connection_shutdown();
    let result = tokio::time::timeout(Duration::from_secs(5), victim)
        .await
        .expect("victim must stop before the session lock is released")
        .unwrap();
    let error = result.unwrap_err();
    assert!(
        error.to_string().contains("not connected"),
        "victim stops with the connection error: {error}"
    );
    assert_eq!(transport.sent_count(), 3, "no replacement fetch was sent");
    drop(guard);
    client.signal_shutdown_sync();
}

/// Shutdown racing the absent check's identity read, after its guards
/// are held. The backend read parks in the gate; firing shutdown must
/// stop the caller, releasing the guards, before the read is released.
#[tokio::test]
async fn group_absent_check_stops_on_shutdown_during_identity_read() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;
    use std::sync::atomic::{AtomicBool, Ordering};
    let gate_enabled = Arc::new(AtomicBool::new(false));
    let (mut probe, _) = ProbeBackend::new();
    let (entered_tx, entered_rx) = async_channel::unbounded();
    let (release_tx, release_rx) = async_channel::unbounded();
    probe.gate_method = "load_identity";
    probe.gate_once = true;
    probe.gate_enabled = Some(gate_enabled.clone());
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let a = Jid::pn("12025550551");
    let mut requests = 0usize;
    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        vec![a.clone()],
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();
    client.signal_cache.clear().await;
    gate_enabled.store(true, Ordering::Release);
    let victim = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_group_user_devices_owned(users).await }
    });
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("identity read must reach the gate after guard acquisition")
        .expect("gate channel open");
    client.notify_connection_shutdown();
    let result = tokio::time::timeout(Duration::from_secs(5), victim)
        .await
        .expect("victim must stop before the identity read is released")
        .unwrap();
    let error = result.unwrap_err();
    assert!(
        error.to_string().contains("not connected"),
        "victim stops with the connection error: {error}"
    );
    assert_eq!(transport.sent_count(), 3, "no replacement fetch was sent");
    release_tx.send(()).await.unwrap();
    client.signal_shutdown_sync();
}

/// Shutdown racing the group primary fallback read. B is omitted from
/// the leader reply, so the resolve ends unresolved for B and falls
/// back to B's primary after a stored-identity read. That read parks
/// in the gate; firing shutdown must stop the resolve with the
/// connection error before the read is released.
#[tokio::test]
async fn group_fallback_stops_on_shutdown_during_identity_read() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;
    use std::sync::atomic::{AtomicBool, Ordering};
    let gate_enabled = Arc::new(AtomicBool::new(false));
    let (mut probe, _) = ProbeBackend::new();
    let (entered_tx, entered_rx) = async_channel::unbounded();
    let (release_tx, release_rx) = async_channel::unbounded();
    probe.gate_method = "load_identity";
    probe.gate_enabled = Some(gate_enabled.clone());
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let a = Jid::pn("12025550751");
    let b = Jid::pn("12025550752");
    seed_adv_primary(&client, &a).await;
    gate_enabled.store(true, Ordering::Release);
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone(), b.clone()];
        async move { running.get_group_user_devices_owned(users).await }
    });
    let first = decode_sent_iq(&transport, 0).await;
    let id = first
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    let row_a = adv_wire_response(&a, signed_key_index_bytes(vec![1], 1))
        .get_optional_child("usync")
        .unwrap()
        .get_optional_child("list")
        .unwrap()
        .children()
        .unwrap()[0]
        .clone();
    let response = NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list").children([row_a]).build()])
            .build()])
        .build();
    answer_iq(&client, &id, &response).await;
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("fallback identity read must reach the gate")
        .expect("gate channel open");
    assert!(
        !leader.is_finished(),
        "leader is parked in the fallback read"
    );
    client.notify_connection_shutdown();
    let result = tokio::time::timeout(Duration::from_secs(5), leader)
        .await
        .expect("leader must stop on shutdown before the read is released")
        .unwrap();
    let error = result.unwrap_err();
    assert!(
        error.to_string().contains("not connected"),
        "leader stops with the connection error: {error}"
    );
    release_tx.send(()).await.unwrap();
    client.signal_shutdown_sync();
}

/// Shutdown racing the pre-claim reread probe. The victim is parked in
/// the absent check, its generation moves, and the restart reread parks
/// in the backend gate. Firing shutdown must stop it with the connection
/// error before the gate is released, with no replacement fetch.
#[tokio::test]
async fn reread_stops_on_shutdown_before_probe_release() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::types::jid::JidExt as _;
    let gate_enabled = Arc::new(AtomicBool::new(false));
    let (mut probe, _) = ProbeBackend::new();
    let (entered_tx, entered_rx) = async_channel::unbounded();
    let (release_tx, release_rx) = async_channel::unbounded();
    probe.gate_method = "after:get_devices_batch";
    probe.gate_once = true;
    probe.gate_enabled = Some(gate_enabled.clone());
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let refused = Jid::pn("12025550561");
    let accepted = Jid::pn("12025550562");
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
    let mut sorted_kinds = kinds.clone();
    sorted_kinds.sort_unstable();
    assert_eq!(sorted_kinds, ["bundle", "identity", "usync"]);
    first.unwrap();
    let lock = client
        .session_lock_for(refused.to_protocol_address().as_str())
        .await;
    let guard = lock.lock().await;
    let baseline = Arc::strong_count(&lock);
    let victim = tokio::spawn({
        let running = client.clone();
        let users = users.clone();
        async move { running.get_group_user_devices_owned(users).await }
    });
    crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
    client
        .update_device_list(registry_record_with_device(&accepted, 9))
        .await
        .unwrap();
    client.connection_generation.fetch_add(1, Ordering::AcqRel);
    gate_enabled.store(true, Ordering::Release);
    drop(guard);
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("reread probe must reach the gate")
        .expect("gate channel open");
    client.notify_connection_shutdown();
    let result = tokio::time::timeout(Duration::from_secs(5), victim)
        .await
        .expect("victim must stop before the probe gate is released")
        .unwrap();
    let error = result.unwrap_err();
    assert!(
        error.to_string().contains("not connected"),
        "victim stops with the connection error: {error}"
    );
    assert_eq!(transport.sent_count(), requests, "no replacement fetch");
    release_tx.send(()).await.unwrap();
    client.signal_shutdown_sync();
}

/// Reread subjects are the caller's preserved normalized inputs, never
/// forms inferred back from returned devices. A hosted sibling keeps its
/// hosted namespace, a warm primary keeps its rows, and the cold subject
/// comes back pending exactly once.
#[tokio::test]
async fn reread_preserves_input_subjects_including_hosted() {
    let (client, _transport) = create_iq_test_client().await;
    let warm = Jid::pn("12025550571");
    let hosted = Jid::new("100000000000777", wacore_binary::Server::Hosted);
    let cold = Jid::pn("12025550573");
    client
        .update_device_list(registry_record_with_device(&warm, 7))
        .await
        .unwrap();
    client
        .update_device_list(registry_record_with_device(&hosted, 9))
        .await
        .unwrap();
    let scope = ColdFetchScope::capture(&client);
    let mut all_devices = vec![hosted.with_device(9)];
    let mut pending = vec![cold.clone()];
    let mut unresolved = Vec::new();
    let mut confirmed_absent = Vec::new();
    client
        .reread_cold_input(
            &scope,
            &[warm.clone(), hosted.clone(), cold.clone()],
            &mut all_devices,
            &mut pending,
            &mut unresolved,
            &mut confirmed_absent,
        )
        .await
        .unwrap();
    assert_eq!(pending, vec![cold.clone()]);
    assert_eq!(all_devices.len(), 4, "no duplicates: {all_devices:?}");
    assert!(all_devices.contains(&warm.with_device(0)));
    assert!(all_devices.contains(&warm.with_device(7)));
    // The registry reconstructs hosted records in PN form, as the entry
    // probe does. Preserving the hosted subject keeps the sibling
    // resolved (not pending) with exactly its two record devices.
    let hosted_devices: Vec<&Jid> = all_devices
        .iter()
        .filter(|device| device.user == hosted.user)
        .collect();
    assert_eq!(
        hosted_devices.len(),
        2,
        "hosted sibling once: {all_devices:?}"
    );
    assert!(hosted_devices.iter().any(|device| device.device == 9));
    client.signal_shutdown_sync();
}

/// Shutdown during an admitted, gated publication. The leader returns
/// promptly with the connection error, its flight stays registered until
/// the detached worker settles, and a fresh-scope caller afterwards
/// serves the published record with no second IQ. The joiner retires
/// with the connection error like the leader.
#[tokio::test]
async fn leader_shutdown_during_gated_publication_retains_flight_until_settled() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;
    let (mut probe, _) = ProbeBackend::new();
    let (entered_tx, entered_rx) = async_channel::unbounded();
    let (release_tx, release_rx) = async_channel::unbounded();
    probe.gate_method = "after:update_device_lists";
    probe.gate_once = true;
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let a = Jid::pn("12025550581");
    seed_adv_primary(&client, &a).await;
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let iq = decode_sent_iq(&transport, 0).await;
    // The joiner claims covered while the leader's IQ is still
    // unanswered. It must join before the answer lands: afterwards its
    // probe can already see the durable write.
    let joiner = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &a).await;
    answer_usync_request(&client, &iq).await;
    // The worker is parked after its durable write, before its ACK
    // returns to the publication future the leader is awaiting.
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("publication must reach the gate")
        .expect("gate channel open");
    client.notify_connection_shutdown();
    let leader_result = tokio::time::timeout(Duration::from_secs(5), leader)
        .await
        .expect("leader must return promptly during gated publication")
        .unwrap();
    let leader_error = leader_result.unwrap_err();
    assert!(
        leader_error.to_string().contains("not connected"),
        "leader stops with the connection error: {leader_error}"
    );
    let joiner_result = tokio::time::timeout(Duration::from_secs(5), joiner)
        .await
        .expect("joiner must retire on shutdown")
        .unwrap();
    let joiner_error = joiner_result.unwrap_err();
    assert!(
        joiner_error.to_string().contains("not connected"),
        "joiner stops with the connection error: {joiner_error}"
    );
    assert_eq!(
        client
            .inbound_queues()
            .adv_bootstrap()
            .device_list_flights
            .debug_counts()
            .0,
        1,
        "flight stays registered while the publication settles"
    );
    release_tx.send(()).await.unwrap();
    wait_for_flight_entries(&client, 0).await;
    assert_eq!(
        client
            .inbound_queues()
            .adv_bootstrap()
            .device_list_flights
            .debug_counts(),
        (0, 0)
    );
    client.reset_connection_shutdown();
    client
        .connection_generation
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    let devices = client
        .get_user_devices_owned(vec![a.clone()])
        .await
        .unwrap();
    assert_devices_for(&devices, &[&a]);
    assert_eq!(
        transport.sent_count(),
        1,
        "settled publication served the fresh caller with no new IQ"
    );
    client.signal_shutdown_sync();
}

/// A narrower retry's refusal names only its own subjects. The targeted
/// ADV recovery refresh for A is refused after the batch fetch already
/// asked for A and B. A B-only joiner must not inherit A's refusal; it
/// fetches B itself. An A joiner does inherit it and sends nothing.
#[tokio::test]
async fn narrower_retry_refusal_is_scoped_to_its_own_subject() {
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550591");
    let b = Jid::pn("12025550592");
    for user in [&a, &b] {
        seed_adv_primary(&client, user).await;
    }
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone(), b.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let first = decode_sent_iq(&transport, 0).await;
    let first_id = first
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    let bad_a = adv_wire_response(&a, vec![0xff; 16])
        .get_optional_child("usync")
        .unwrap()
        .get_optional_child("list")
        .unwrap()
        .children()
        .unwrap()[0]
        .clone();
    let good_b = adv_wire_response(&b, signed_key_index_bytes(vec![1], 1))
        .get_optional_child("usync")
        .unwrap()
        .get_optional_child("list")
        .unwrap()
        .children()
        .unwrap()[0]
        .clone();
    let response = NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list").children([bad_a, good_b]).build()])
            .build()])
        .build();
    answer_iq(&client, &first_id, &response).await;
    let retry_iq = decode_sent_iq(&transport, 1).await;
    let retry_requested: Vec<Jid> = retry_iq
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
    assert_eq!(
        retry_requested,
        vec![a.clone()],
        "recovery retry asks only for the failed identity"
    );
    let joiner_a = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &a).await;
    let joiner_b = tokio::spawn({
        let running = client.clone();
        let users = vec![b.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    wait_for_flight_joins(&client, &b, 2).await;
    answer_iq_refusal(&client, &retry_iq, "500", "30").await;
    let leader_error = leader.await.unwrap().unwrap_err();
    assert!(
        leader_error.to_string().contains("code=500"),
        "leader keeps the retry refusal: {leader_error}"
    );
    let a_error = joiner_a.await.unwrap().unwrap_err();
    assert!(
        a_error.to_string().contains("code=500"),
        "A joiner inherits the retry refusal: {a_error}"
    );
    let refusal = server_refusal(&a_error).expect("joiner keeps the scoped retry refusal");
    assert_eq!(refusal.users, retry_requested);
    assert!(refusal.targeted_recovery);
    let iq_b = decode_sent_iq(&transport, 2).await;
    let requested_b = answer_usync_request(&client, &iq_b).await;
    assert_eq!(
        requested_b,
        vec![b.clone()],
        "B joiner fetches instead of inheriting A's refusal"
    );
    let b_devices = joiner_b.await.unwrap().unwrap();
    assert_devices_for(&b_devices, &[&b]);
    assert_eq!(transport.sent_count(), 3);
    client.signal_shutdown_sync();
}

/// An ordinary leader's targeted-recovery refusal must not fail a group
/// waiter wholesale. The DM leader's strict refresh for A is refused
/// after the batch reply; the group waiter skips that targeted
/// refusal, fetches through its own group path, and keeps B while A
/// stays unresolved.
#[tokio::test]
async fn group_waiter_skips_leader_targeted_recovery_refusal() {
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550591");
    let b = Jid::pn("12025550592");
    for user in [&a, &b] {
        seed_adv_primary(&client, user).await;
    }
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone(), b.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let first = decode_sent_iq(&transport, 0).await;
    let first_id = first
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    let bad_a = adv_wire_response(&a, vec![0xff; 16])
        .get_optional_child("usync")
        .unwrap()
        .get_optional_child("list")
        .unwrap()
        .children()
        .unwrap()[0]
        .clone();
    let good_b = adv_wire_response(&b, signed_key_index_bytes(vec![1], 1))
        .get_optional_child("usync")
        .unwrap()
        .get_optional_child("list")
        .unwrap()
        .children()
        .unwrap()[0]
        .clone();
    let response = NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list")
                .children([bad_a.clone(), good_b.clone()])
                .build()])
            .build()])
        .build();
    answer_iq(&client, &first_id, &response).await;
    let retry_iq = decode_sent_iq(&transport, 1).await;
    let mut group_waiter = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone(), b.clone()];
        async move { running.get_group_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &a).await;
    answer_iq_refusal(&client, &retry_iq, "500", "30").await;
    let leader_error = leader.await.unwrap().unwrap_err();
    assert!(
        leader_error.to_string().contains("code=500"),
        "leader keeps the targeted refusal: {leader_error}"
    );
    let mut next = 2usize;
    let devices = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::select! {
                done = &mut group_waiter => break done.unwrap().unwrap().0,
                iq = decode_sent_iq(&transport, next) => {
                    next += 1;
                    let node = iq.get().clone();
                    let id = node.attrs().optional_string("id").unwrap().into_owned();
                    if let Some(usync) = node.get_optional_child("usync") {
                        let requested: Vec<Jid> = usync
                            .get_optional_child("list")
                            .unwrap()
                            .children()
                            .unwrap()
                            .iter()
                            .map(|user| user.attrs().optional_jid("jid").unwrap())
                            .collect();
                        if requested.len() > 1 {
                            let rows_response = NodeBuilder::new("iq")
                                .attr("type", "result")
                                .children([NodeBuilder::new("usync")
                                    .children([NodeBuilder::new("list")
                                        .children([bad_a.clone(), good_b.clone()])
                                        .build()])
                                    .build()])
                                .build();
                            answer_iq(&client, &id, &rows_response).await;
                        } else {
                            answer_iq_refusal(&client, &iq, "503", "45").await;
                        }
                    } else if node.get_optional_child("identity").is_some() {
                        let identity_response = NodeBuilder::new("iq")
                            .attr("id", id.as_str())
                            .attr("type", "result")
                            .children([NodeBuilder::new("list").build()])
                            .build();
                        answer_iq(&client, &id, &identity_response).await;
                    } else {
                        let refusal = NodeBuilder::new("iq")
                            .attr("id", id.as_str())
                            .attr("type", "error")
                            .attr("from", "s.whatsapp.net")
                            .children([NodeBuilder::new("error")
                                .attr("code", "400")
                                .attr("text", "bad-request")
                                .build()])
                            .build();
                        answer_iq(&client, &id, &refusal).await;
                    }
                }
            }
        }
    })
    .await
    .expect("group waiter must finish through its own fetch");
    assert_devices_for(&devices, &[&b]);
    assert!(
        !devices.contains(&a.with_device(2)),
        "refused contact contributes no companion device: {devices:?}"
    );
    client.signal_shutdown_sync();
}

/// A strict refresh that loses its topology check retries under the
/// canonical LID from the first response. When that retry is refused,
/// the scoped refusal must name the PN subject this call started
/// with, not only the LID it retried under.
#[tokio::test]
async fn strict_refresh_retry_refusal_keeps_original_pn_subject() {
    let (client, transport) = create_iq_test_client().await;
    let a_pn = Jid::pn("12025550611");
    let a_lid = Jid::lid("100000000000611");
    for user in [&a_pn, &a_lid] {
        seed_adv_primary(&client, user).await;
    }
    let query = tokio::spawn({
        let running = client.clone();
        let users = vec![a_pn.clone()];
        async move {
            running
                .fetch_user_devices_once(
                    users.into(),
                    crate::cache::Freshness::Refresh,
                    None,
                    false,
                )
                .await
        }
    });
    let first = decode_sent_iq(&transport, 0).await;
    let first_id = first
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    client
        .update_device_list(registry_record_with_device(&a_lid, 9))
        .await
        .unwrap();
    let lid_row = lid_row_with_pn(&a_lid, &a_pn, signed_key_index_bytes(vec![1], 1));
    let response = NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list").children([lid_row]).build()])
            .build()])
        .build();
    answer_iq(&client, &first_id, &response).await;
    let retry = decode_sent_iq(&transport, 1).await;
    let retry_requested: Vec<Jid> = retry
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
    assert_eq!(
        retry_requested,
        vec![a_lid.clone()],
        "topology retry asks under the canonical LID"
    );
    answer_iq_refusal(&client, &retry, "503", "45").await;
    let error = query.await.unwrap().unwrap_err();
    assert!(
        error.to_string().contains("code=503"),
        "retry refusal reaches the caller: {error}"
    );
    match error.kind() {
        DeviceSyncErrorKind::IqServerRefusal {
            users,
            targeted_recovery,
            ..
        } => {
            assert_eq!(
                users,
                &vec![a_pn.clone()],
                "refusal is attributed to the original PN subject"
            );
            assert!(!targeted_recovery);
        }
        other => panic!("expected a scoped refusal, got {other:?}"),
    }
    client.signal_shutdown_sync();
}

/// Only scoped refusals are ever shared. A bare server refusal with no
/// proven subjects stays with its own caller, while a scoped refusal
/// keeps its exact code, backoff, and subject list.
#[test]
fn bare_server_refusal_without_subjects_is_never_shared() {
    use crate::request::{IqError, RejectionStanza};
    let a = Jid::pn("12025550595");
    let stanza = RejectionStanza::from(crate::test_utils::node_to_owned_ref(
        &NodeBuilder::new("error")
            .attr("code", "500")
            .attr("backoff", "30")
            .build(),
    ));
    let bare: DeviceSyncError = DeviceSyncErrorKind::Iq(IqError::ServerError {
        code: 500,
        text: "internal-server-error".into(),
        error_type: None,
        backoff: Some(30),
        response: stanza.clone(),
    })
    .into();
    assert!(
        server_refusal(&bare).is_none(),
        "unattributed refusal must not be shared"
    );
    let scoped: DeviceSyncError = DeviceSyncErrorKind::IqServerRefusal {
        error: IqError::ServerError {
            code: 500,
            text: "internal-server-error".into(),
            error_type: None,
            backoff: Some(30),
            response: stanza,
        },
        users: vec![a.clone()],
        targeted_recovery: false,
    }
    .into();
    let shared = server_refusal(&scoped).expect("scoped refusal is shareable");
    assert_eq!(shared.code, 500);
    assert_eq!(shared.backoff, Some(30));
    assert_eq!(shared.users, vec![a]);
    assert!(!shared.targeted_recovery);
    use crate::error::ErrorChainExt as _;
    let rejection = scoped
        .server_rejection()
        .expect("scoped refusal exposes its IQ error as a source");
    assert_eq!(rejection.code, 500);
    assert_eq!(rejection.backoff, Some(30));
}

/// The old-signal window inside recapture: the generation moves, then
/// the old signal fires and a fresh one is installed while capture is
/// blocked subscribing. The fresh pair looks live, but the original
/// scope retired underneath it, so recapture must stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recapture_rejects_when_old_signal_fires_during_capture() {
    let (client, _transport) = create_iq_test_client().await;
    let scope = ColdFetchScope::capture(&client);
    client
        .connection_generation
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    // Hold the notifier lock so the spawned recapture blocks inside
    // capture, at its subscribe. It signals at the checkpoint after the
    // first shutdown and generation checks pass, right before capture;
    // receiving that signal needs no await while the lock is held. The
    // old signal fires only after that checkpoint, so the task cannot
    // exit at the first check and the post-capture check is exercised.
    let (signaled_tx, signaled_rx) = std::sync::mpsc::channel::<()>();
    let running = client.clone();
    let task;
    {
        let mut notifier = client
            .connection_shutdown
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        task = tokio::spawn(async move {
            running.recapture_cold_scope(&scope, false, 0, move || {
                let _ = signaled_tx.send(());
            })
        });
        signaled_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("recapture task must signal at the pre-capture checkpoint");
        notifier.notify();
        *notifier = wacore::runtime::ShutdownNotifier::new();
    }
    let result = task.await.unwrap();
    assert!(
        result.is_err(),
        "old signal fired during capture must stop recapture"
    );
    client.signal_shutdown_sync();
}

/// Shutdown during the late-claim trim recheck. The victim's reread is
/// released from its gate, its generation check parks again, the missing
/// user is published in that gap, and the trim probe parks in the
/// backend gate. Firing shutdown stops the victim and releases its
/// lease before the gate is ever released.
#[tokio::test]
async fn trim_recheck_stops_on_shutdown_before_probe_release() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::types::jid::JidExt as _;
    let gate_enabled = Arc::new(AtomicBool::new(false));
    let (mut probe, _) = ProbeBackend::new();
    let (entered_tx, entered_rx) = async_channel::unbounded();
    let (release_tx, release_rx) = async_channel::unbounded();
    probe.gate_method = "after:get_devices_batch";
    probe.gate_enabled = Some(gate_enabled.clone());
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let refused = Jid::pn("12025550561");
    let accepted = Jid::pn("12025550562");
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
    seed_adv_primary(&client, &refused).await;
    let lock = client
        .session_lock_for(refused.to_protocol_address().as_str())
        .await;
    let guard = lock.lock().await;
    let baseline = Arc::strong_count(&lock);
    let victim = tokio::spawn({
        let running = client.clone();
        let users = users.clone();
        async move { running.get_group_user_devices_owned(users).await }
    });
    crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
    client
        .update_device_list(registry_record_with_device(&accepted, 9))
        .await
        .unwrap();
    client.connection_generation.fetch_add(1, Ordering::AcqRel);
    gate_enabled.store(true, Ordering::Release);
    drop(guard);
    // Reread probe parks in the gate. Re-hold the session lock so the
    // victim's second absent check parks again after the reread.
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("reread probe must reach the gate")
        .expect("gate channel open");
    let guard2 = lock.lock().await;
    let baseline2 = Arc::strong_count(&lock);
    release_tx.send(()).await.unwrap();
    crate::test_utils::wait_for_lock_waiter(&lock, baseline2).await;
    client
        .update_device_list(registry_record_with_device(&refused, 2))
        .await
        .unwrap();
    // Evict only the cache tier so the trim recheck must read the
    // durable row through the gated backend batch read.
    let topology_guard = client.device_topology.lock_registry().await;
    client
        .device_registry_cache
        .invalidate(&topology_guard, &refused.user)
        .await;
    drop(topology_guard);
    drop(guard2);
    // Trim probe parks in the gate.
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("trim probe must reach the gate")
        .expect("gate channel open");
    client.notify_connection_shutdown();
    let result = tokio::time::timeout(Duration::from_secs(5), victim)
        .await
        .expect("victim must stop before the trim gate is released")
        .unwrap();
    let error = result.unwrap_err();
    assert!(
        error.to_string().contains("not connected"),
        "victim stops with the connection error: {error}"
    );
    assert_eq!(
        client
            .inbound_queues()
            .adv_bootstrap()
            .device_list_flights
            .debug_counts()
            .0,
        0,
        "lease is released without waiting on the registry gate"
    );
    assert_eq!(transport.sent_count(), requests, "no replacement fetch");
    release_tx.send(()).await.unwrap();
    client.signal_shutdown_sync();
}

/// Shutdown during the trim merge itself. The victim passes the trim
/// probe, then its superseded-device merge parks on the mapping lock
/// held here. Firing shutdown must stop the victim and release its
/// lease before the mapping lock is released.
#[tokio::test]
async fn trim_merge_stops_on_shutdown_before_mapping_lock_release() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::types::jid::JidExt as _;
    let gate_enabled = Arc::new(AtomicBool::new(false));
    let (mut probe, _) = ProbeBackend::new();
    let (entered_tx, entered_rx) = async_channel::unbounded();
    let (release_tx, release_rx) = async_channel::unbounded();
    probe.gate_method = "after:get_devices_batch";
    probe.gate_enabled = Some(gate_enabled.clone());
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let refused = Jid::pn("12025550561");
    let accepted = Jid::pn("12025550562");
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
    seed_adv_primary(&client, &refused).await;
    let lock = client
        .session_lock_for(refused.to_protocol_address().as_str())
        .await;
    let guard = lock.lock().await;
    let baseline = Arc::strong_count(&lock);
    let victim = tokio::spawn({
        let running = client.clone();
        let users = users.clone();
        async move { running.get_group_user_devices_owned(users).await }
    });
    crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
    client
        .update_device_list(registry_record_with_device(&accepted, 9))
        .await
        .unwrap();
    client.connection_generation.fetch_add(1, Ordering::AcqRel);
    gate_enabled.store(true, Ordering::Release);
    drop(guard);
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("reread probe must reach the gate")
        .expect("gate channel open");
    let guard2 = lock.lock().await;
    let baseline2 = Arc::strong_count(&lock);
    release_tx.send(()).await.unwrap();
    crate::test_utils::wait_for_lock_waiter(&lock, baseline2).await;
    client
        .update_device_list(registry_record_with_device(&refused, 2))
        .await
        .unwrap();
    let topology_guard = client.device_topology.lock_registry().await;
    client
        .device_registry_cache
        .invalidate(&topology_guard, &refused.user)
        .await;
    drop(topology_guard);
    drop(guard2);
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("trim probe must reach the gate")
        .expect("gate channel open");
    let mapping_guard = client.lid_pn_cache.lock_mutation().await;
    release_tx.send(()).await.unwrap();
    crate::test_utils::poll_until("victim to wait on the mapping lock", || {
        client.lid_pn_cache.mutation_waiters_for_tests() >= 1
    })
    .await;
    client.notify_connection_shutdown();
    let result = tokio::time::timeout(Duration::from_secs(5), victim)
        .await
        .expect("victim must stop before the mapping lock is released")
        .unwrap();
    assert_eq!(client.lid_pn_cache.mutation_waiters_for_tests(), 0);
    let error = result.unwrap_err();
    assert!(
        error.to_string().contains("not connected"),
        "victim stops with the connection error: {error}"
    );
    assert_eq!(
        client
            .inbound_queues()
            .adv_bootstrap()
            .device_list_flights
            .debug_counts()
            .0,
        0,
        "lease is released without waiting on the mapping lock"
    );
    assert_eq!(transport.sent_count(), requests, "no replacement fetch");
    drop(mapping_guard);
    client.signal_shutdown_sync();
}

fn lid_row_with_pn(lid: &Jid, pn: &Jid, signature: Vec<u8>) -> wacore_binary::Node {
    NodeBuilder::new("user")
        .attr("jid", lid.to_string())
        .attr("pn_jid", pn.to_string())
        .children([NodeBuilder::new("devices")
            .children([
                NodeBuilder::new("device-list")
                    .children([
                        NodeBuilder::new("device").attr("id", "0").build(),
                        NodeBuilder::new("device")
                            .attr("id", "2")
                            .attr("key-index", "1")
                            .build(),
                    ])
                    .build(),
                NodeBuilder::new("key-index-list")
                    .attr("ts", "1700000000")
                    .bytes(signature)
                    .build(),
            ])
            .build()])
        .build()
}

/// Leader DM resolve over PN A+B. The server answers A under its LID
/// with an unverifiable signature, so the targeted retry goes out for
/// the LID only. The PN joiner for A is already waiting on the flight
/// when the retry IQ is captured (but not yet answered). With
/// `contradictory`, a second entry maps the same LID to a different PN.
/// With `digit_collision`, an unrequested entry maps a PN whose digits
/// equal A's LID digits to yet another LID.
#[allow(clippy::too_many_arguments)]
async fn narrower_lid_retry_setup(
    contradictory: bool,
    digit_collision: bool,
) -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
    Jid,
    Jid,
    tokio::task::JoinHandle<Result<Vec<Jid>, DeviceSyncError>>,
    tokio::task::JoinHandle<Result<Vec<Jid>, DeviceSyncError>>,
    Arc<wacore_binary::OwnedNodeRef>,
    usize,
) {
    let (client, transport) = create_iq_test_client().await;
    let a_pn = Jid::pn("12025550601");
    let a_lid = Jid::lid("100000000000601");
    let b_pn = Jid::pn("12025550602");
    for user in [&a_pn, &b_pn] {
        seed_adv_primary(&client, user).await;
    }
    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::new(
            a_lid.user.as_str(),
            a_pn.user.as_str(),
            crate::lid_pn_cache::LearningSource::DeviceNotification,
        ))
        .await;
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![a_pn.clone(), b_pn.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let first = decode_sent_iq(&transport, 0).await;
    let first_id = first
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    let bad_a = lid_row_with_pn(&a_lid, &a_pn, vec![0xff; 16]);
    let good_b = adv_wire_response(&b_pn, signed_key_index_bytes(vec![1], 1))
        .get_optional_child("usync")
        .unwrap()
        .get_optional_child("list")
        .unwrap()
        .children()
        .unwrap()[0]
        .clone();
    let mut rows = vec![bad_a, good_b];
    if contradictory {
        // A second entry for the same LID names a different PN, so the
        // response-local association is ambiguous.
        rows.insert(
            1,
            lid_row_with_pn(&a_lid, &Jid::pn("12025550699"), vec![0xff; 16]),
        );
    }
    if digit_collision {
        // An unrequested entry whose PN digits equal A's LID digits. It
        // names a different account in the other namespace and must not
        // make A's LID subject ambiguous. Its primaries are seeded so
        // the row itself applies cleanly and only the mapping survives
        // into refusal translation.
        let other_lid = Jid::lid("100000000000698");
        let colliding_pn = Jid::pn(a_lid.user.as_str());
        seed_adv_primary(&client, &other_lid).await;
        seed_adv_primary(&client, &colliding_pn).await;
        rows.insert(
            1,
            lid_row_with_pn(
                &other_lid,
                &colliding_pn,
                signed_key_index_bytes(vec![1], 1),
            ),
        );
    }
    let response = NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list").children(rows).build()])
            .build()])
        .build();
    answer_iq(&client, &first_id, &response).await;
    // Drive any identity bootstrap answers until the targeted retry IQ.
    let mut retry_index = 1usize;
    let retry_iq = loop {
        let iq = decode_sent_iq(&transport, retry_index).await;
        retry_index += 1;
        let node = iq.get().clone();
        if node.get_optional_child("usync").is_some() {
            break iq;
        }
        let id = node.attrs().optional_string("id").unwrap().into_owned();
        let bootstrap_response = if node.get_optional_child("identity").is_some() {
            NodeBuilder::new("iq")
                .attr("id", id.as_str())
                .attr("type", "result")
                .children([NodeBuilder::new("list").build()])
                .build()
        } else {
            NodeBuilder::new("iq")
                .attr("id", id.as_str())
                .attr("type", "error")
                .attr("from", "s.whatsapp.net")
                .children([NodeBuilder::new("error")
                    .attr("code", "400")
                    .attr("text", "bad-request")
                    .build()])
                .build()
        };
        answer_iq(&client, &id, &bootstrap_response).await;
    };
    let retry_requested: Vec<Jid> = retry_iq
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
    assert_eq!(
        retry_requested,
        vec![a_lid.clone()],
        "targeted retry asks only for the failed LID identity"
    );
    let joiner = tokio::spawn({
        let running = client.clone();
        let users = vec![a_pn.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &a_pn).await;
    (
        client,
        transport,
        a_pn,
        a_lid,
        leader,
        joiner,
        retry_iq,
        retry_index,
    )
}

/// The PN joiner inherits the LID retry's refusal through the
/// unambiguous response-local mapping, with code and backoff intact,
/// and spends no IQ of its own.
#[tokio::test]
async fn pn_joiner_inherits_lid_retry_refusal_via_response_mapping() {
    let (client, transport, _a_pn, _a_lid, leader, joiner, retry_iq, _next) =
        narrower_lid_retry_setup(false, false).await;
    answer_iq_refusal(&client, &retry_iq, "503", "45").await;
    let leader_error = leader.await.unwrap().unwrap_err();
    assert!(
        leader_error.to_string().contains("code=503"),
        "{leader_error}"
    );
    let joiner_error = joiner.await.unwrap().unwrap_err();
    assert!(
        joiner_error.to_string().contains("code=503"),
        "PN joiner inherits the translated refusal: {joiner_error}"
    );
    assert!(
        joiner_error.to_string().contains("backoff=Some(45)"),
        "backoff preserved: {joiner_error}"
    );
    assert_eq!(transport.sent_count(), 2, "joiner spends no IQ");
    client.signal_shutdown_sync();
}

/// Contradictory mappings (one LID, two PNs) cannot misattribute the
/// retry refusal. The PN joiner fetches for itself instead.
#[tokio::test]
async fn contradictory_alias_mapping_cannot_misattribute_refusal() {
    let (client, transport, a_pn, _a_lid, leader, joiner, retry_iq, next_index) =
        narrower_lid_retry_setup(true, false).await;
    answer_iq_refusal(&client, &retry_iq, "503", "45").await;
    let leader_error = leader.await.unwrap().unwrap_err();
    assert!(
        leader_error.to_string().contains("code=503"),
        "{leader_error}"
    );
    let iq = decode_sent_iq(&transport, next_index).await;
    let requested = answer_usync_request(&client, &iq).await;
    assert_eq!(
        requested,
        vec![a_pn.clone()],
        "joiner fetches for itself when attribution is ambiguous"
    );
    let devices = joiner.await.unwrap().unwrap();
    assert_devices_for(&devices, &[&a_pn]);
    client.signal_shutdown_sync();
}

/// An unrequested response row whose PN digits equal the retried LID's
/// digits names a different account in the other namespace. It must
/// not make the LID refusal ambiguous, so the PN waiter still inherits
/// the refusal with its backoff and spends no IQ.
#[tokio::test]
async fn pn_joiner_inherits_lid_retry_refusal_despite_pn_digit_collision() {
    let (client, transport, _a_pn, _a_lid, leader, joiner, retry_iq, _next) =
        narrower_lid_retry_setup(false, true).await;
    answer_iq_refusal(&client, &retry_iq, "503", "45").await;
    let leader_error = leader.await.unwrap().unwrap_err();
    assert!(
        leader_error.to_string().contains("code=503"),
        "{leader_error}"
    );
    let joiner_result = tokio::time::timeout(Duration::from_secs(5), joiner).await;
    let joiner_error = match joiner_result {
        Ok(joiner) => joiner.unwrap().unwrap_err(),
        Err(_) => {
            client.signal_shutdown_sync();
            panic!("PN joiner must inherit the refusal instead of fetching");
        }
    };
    assert!(
        joiner_error.to_string().contains("code=503"),
        "PN joiner inherits the translated refusal: {joiner_error}"
    );
    assert!(
        joiner_error.to_string().contains("backoff=Some(45)"),
        "backoff preserved: {joiner_error}"
    );
    assert_eq!(transport.sent_count(), 2, "joiner spends no IQ");
    client.signal_shutdown_sync();
}

fn scoped_refusal_for_translation(users: Vec<Jid>, targeted_recovery: bool) -> DeviceSyncError {
    use crate::request::{IqError, RejectionStanza};
    let stanza = RejectionStanza::from(crate::test_utils::node_to_owned_ref(
        &NodeBuilder::new("error")
            .attr("code", "503")
            .attr("backoff", "45")
            .build(),
    ));
    DeviceSyncErrorKind::IqServerRefusal {
        error: IqError::ServerError {
            code: 503,
            text: "service-unavailable".into(),
            error_type: None,
            backoff: Some(45),
            response: stanza,
        },
        users,
        targeted_recovery,
    }
    .into()
}

fn refusal_translation_parts(error: &DeviceSyncError) -> (Vec<Jid>, bool, Option<u32>) {
    match error.kind() {
        DeviceSyncErrorKind::IqServerRefusal {
            error: IqError::ServerError { backoff, .. },
            users,
            targeted_recovery,
        } => (users.clone(), *targeted_recovery, *backoff),
        other => panic!("expected a scoped refusal, got {other:?}"),
    }
}

fn lid_mapping(lid: &str, phone_number: &str) -> wacore::usync::UsyncLidMapping {
    wacore::usync::UsyncLidMapping {
        phone_number: phone_number.into(),
        lid: lid.into(),
    }
}

/// A LID refusal subject matches mappings only through their LID side.
/// A second mapping whose PN digits equal the subject's LID digits
/// names another account and cannot make the match ambiguous. The
/// backoff and targeted-recovery flag ride through unchanged.
#[test]
fn refusal_translation_scopes_lid_subjects_to_lid_mappings() {
    let a_pn = Jid::pn("12025550721");
    let x_lid = Jid::lid("100000000000721");
    let refusal = scoped_refusal_for_translation(vec![x_lid.clone()], true);
    let translated = translate_refusal_subjects(
        refusal,
        std::slice::from_ref(&a_pn),
        &[
            lid_mapping(x_lid.user.as_str(), a_pn.user.as_str()),
            lid_mapping("100000000000722", x_lid.user.as_str()),
        ],
    );
    let (users, targeted_recovery, backoff) = refusal_translation_parts(&translated);
    assert_eq!(users, vec![a_pn]);
    assert!(targeted_recovery);
    assert_eq!(backoff, Some(45));
}

/// The mirror image. A PN refusal subject matches mappings only
/// through their PN side, so a mapping whose LID digits equal the
/// subject's PN digits cannot make the match ambiguous.
#[test]
fn refusal_translation_scopes_pn_subjects_to_pn_mappings() {
    let a_lid = Jid::lid("100000000000731");
    let x_pn = Jid::pn("12025550731");
    let refusal = scoped_refusal_for_translation(vec![x_pn.clone()], false);
    let translated = translate_refusal_subjects(
        refusal,
        std::slice::from_ref(&a_lid),
        &[
            lid_mapping(a_lid.user.as_str(), x_pn.user.as_str()),
            lid_mapping(x_pn.user.as_str(), "12025550732"),
        ],
    );
    let (users, targeted_recovery, backoff) = refusal_translation_parts(&translated);
    assert_eq!(users, vec![a_lid]);
    assert!(!targeted_recovery);
    assert_eq!(backoff, Some(45));
}

/// Two mappings in the subject's own namespace naming different
/// counterparts stay ambiguous, and the refusal keeps its retry
/// subject instead of guessing.
#[test]
fn refusal_translation_keeps_same_namespace_ambiguity() {
    let x_lid = Jid::lid("100000000000741");
    let first_pn = Jid::pn("12025550741");
    let second_pn = Jid::pn("12025550742");
    let refusal = scoped_refusal_for_translation(vec![x_lid.clone()], false);
    let translated = translate_refusal_subjects(
        refusal,
        &[first_pn, second_pn],
        &[
            lid_mapping(x_lid.user.as_str(), "12025550741"),
            lid_mapping(x_lid.user.as_str(), "12025550742"),
        ],
    );
    let (users, _, _) = refusal_translation_parts(&translated);
    assert_eq!(users, vec![x_lid]);
}
