use super::group_cache_progress_tests::{drive_refused_group_resolve, registry_record_with_device};
use super::tests::{
    RefusedIdentityAnswer, adv_wire_response, adv_wire_response_with_hosting,
    signed_key_index_bytes,
};
use super::*;
use crate::test_utils::{
    answer_iq, create_iq_test_client, decode_sent_iq, poll_until, seed_adv_primary,
};
use std::sync::Arc;
use std::time::Duration;
use wacore_binary::builder::NodeBuilder;

mod refusals;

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
    let flights = &client.inbound_queues().adv_bootstrap().device_list_flights;
    poll_until("waiters to join the cold flight", || {
        flights.joins(generation, user) >= expected
    })
    .await;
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

#[tokio::test]
async fn warm_registry_hit_adds_no_allocations_to_the_cache_probe() {
    use futures::FutureExt as _;
    let (client, transport) = create_iq_test_client().await;
    let users = vec![Jid::lid("100000000000117")];
    client
        .update_device_list(registry_record_with_device(&users[0], 2))
        .await
        .unwrap();
    let expected = client.get_user_devices_owned(users.clone()).await.unwrap();
    let (probe, result) = crate::test_alloc::heap_sample(|| {
        client
            .get_devices_from_registry_batch_ref(&users)
            .now_or_never()
    });
    let (devices, missing) = result.unwrap();
    assert!(missing.is_empty());
    assert_eq!(devices, expected);
    let (lookup, result) =
        crate::test_alloc::heap_sample(|| client.get_user_devices_owned(users).now_or_never());
    assert_eq!(result.unwrap().unwrap(), expected);
    assert_eq!(lookup.allocations, probe.allocations);
    assert_eq!(transport.sent_count(), 0);
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn external_cache_probe_stops_on_connection_shutdown() {
    use crate::cache_config::{CacheConfig, CacheStores};

    struct GatedStore {
        entered: async_channel::Sender<()>,
        gate: async_channel::Receiver<()>,
        active: std::sync::atomic::AtomicBool,
    }
    #[async_trait::async_trait]
    impl wacore::store::CacheStore for GatedStore {
        async fn get(&self, _: &str, _: &str) -> crate::cache_store::CacheResult<Option<Vec<u8>>> {
            if self.active.load(std::sync::atomic::Ordering::Acquire) {
                self.entered.send(()).await.unwrap();
                self.gate.recv().await.unwrap();
            }
            Ok(None)
        }
        async fn set(
            &self,
            _: &str,
            _: &str,
            _: &[u8],
            _: Option<Duration>,
        ) -> crate::cache_store::CacheResult<()> {
            Ok(())
        }
        async fn delete(&self, _: &str, _: &str) -> crate::cache_store::CacheResult<()> {
            Ok(())
        }
        async fn clear(&self, _: &str) -> crate::cache_store::CacheResult<()> {
            Ok(())
        }
    }
    for mapping_store in [false, true] {
        let (entered, waiting) = async_channel::bounded(1);
        let (release, gate) = async_channel::bounded(1);
        let store = Arc::new(GatedStore {
            entered,
            gate,
            active: std::sync::atomic::AtomicBool::new(false),
        });
        let stores = if mapping_store {
            CacheStores::default().with_lid_pn_cache(store.clone())
        } else {
            CacheStores::default().with_device_registry_cache(store.clone())
        };
        let config = CacheConfig::default().with_cache_stores(stores);
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            Arc::new(wacore::store::in_memory::InMemoryBackend::new()),
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        store
            .active
            .store(true, std::sync::atomic::Ordering::Release);
        let lookup = tokio::spawn({
            let client = client.clone();
            async move {
                client
                    .get_user_devices_owned(vec![Jid::pn("12025550117")])
                    .await
            }
        });
        tokio::time::timeout(Duration::from_secs(5), waiting.recv())
            .await
            .unwrap()
            .unwrap();
        client.notify_connection_shutdown();
        let result = tokio::time::timeout(Duration::from_secs(2), lookup)
            .await
            .expect("external cache must stop on shutdown")
            .unwrap();
        assert!(matches!(
            result.unwrap_err().kind(),
            DeviceSyncErrorKind::Iq(IqError::NotConnected)
        ));
        assert_eq!(transport.sent_count(), 0);
        drop(release);
        client.signal_shutdown_sync();
    }
}

#[tokio::test]
async fn initial_registry_wait_ends_on_shutdown_with_the_writer_still_held() {
    let (client, transport) = create_iq_test_client().await;
    let guard = client.device_topology.lock_registry().await;
    let read = client.get_user_devices_owned(vec![Jid::pn("12025550117")]);
    futures::pin_mut!(read);
    assert!(futures::poll!(&mut read).is_pending());
    client.notify_connection_shutdown();
    let error = tokio::time::timeout(Duration::from_secs(2), read)
        .await
        .expect("shutdown must wake the initial registry read")
        .unwrap_err();
    assert!(matches!(
        error.kind(),
        DeviceSyncErrorKind::Iq(IqError::NotConnected)
    ));
    assert_eq!(transport.sent_count(), 0);
    drop(guard);
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn hosted_and_ordinary_callers_share_one_device_query_and_refusal() {
    for account in [Jid::pn("12025550118"), Jid::lid("100000000000118")] {
        for hosted_first in [false, true] {
            let (client, transport) = create_iq_test_client().await;
            let first = account.with_device_hosting(0, hosted_first);
            let second = account.with_device_hosting(0, !hosted_first);
            let leader = tokio::spawn({
                let client = client.clone();
                async move { client.get_user_devices_owned(vec![first]).await }
            });
            let iq = decode_sent_iq(&transport, 0).await;
            let waiter = tokio::spawn({
                let client = client.clone();
                async move { client.get_user_devices_owned(vec![second]).await }
            });
            let flights = &client.adv_bootstrap().device_list_flights;
            let generation = client
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire);
            poll_until("second caller to join or send", || {
                flights.joins(generation, &account) > 0 || transport.sent_count() > 1
            })
            .await;
            assert_eq!(transport.sent_count(), 1);
            answer_iq_refusal(&client, &iq, "503", "45").await;
            for task in [leader, waiter] {
                let error = tokio::time::timeout(Duration::from_secs(2), task)
                    .await
                    .expect("no follow-up query")
                    .unwrap()
                    .unwrap_err();
                let refusal = server_refusal(&error).unwrap();
                assert_eq!((refusal.code, refusal.backoff), (503, Some(45)));
            }
            assert_eq!(transport.sent_count(), 1);
            assert_eq!(flights.debug_counts(), (0, 0));
            client.signal_shutdown_sync();
        }
    }
}

#[tokio::test]
async fn cold_hosted_group_is_complete_with_ordinary_devices() {
    for account in [Jid::pn("12025550119"), Jid::lid("100000000000119")] {
        let (client, transport) = create_iq_test_client().await;
        seed_adv_primary(&client, &account).await;
        let hosted = account.with_device_hosting(0, true);
        let cold = tokio::spawn({
            let client = client.clone();
            let user = hosted.clone();
            async move { client.get_group_user_devices_owned(vec![user]).await }
        });
        let iq = decode_sent_iq(&transport, 0).await;
        assert_eq!(
            answer_usync_request(&client, &iq).await,
            std::slice::from_ref(&account)
        );
        let (devices, complete) = cold.await.unwrap().unwrap();
        assert_devices_for(&devices, &[&account]);
        assert!(complete);
        let warm = client
            .get_group_user_devices_owned(vec![hosted])
            .await
            .unwrap();
        assert_eq!(warm, (devices, true));
        assert_eq!(transport.sent_count(), 1);
        client.signal_shutdown_sync();
    }
}

#[tokio::test]
async fn group_rechecks_a_joined_absence_after_another_members_fallback() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;
    use std::sync::atomic::{AtomicBool, Ordering};

    let enabled = Arc::new(AtomicBool::new(false));
    let (mut probe, _) = ProbeBackend::new();
    let (entered, blocked) = async_channel::bounded(1);
    let (release, gate) = async_channel::bounded(1);
    probe.gate_method = "load_identity";
    probe.gate_enabled = Some(enabled.clone());
    probe.gate_once = true;
    probe.entered = Some(entered);
    probe.gate = Some(gate);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let joined = Jid::pn("12025550121");
    let omitted = Jid::pn("12025550122");
    let mut requests = 0;
    let (first, _) = drive_refused_group_resolve(
        &client,
        &transport,
        vec![joined.clone()],
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert!(!first.unwrap().1);
    let generation = client.connection_generation.load(Ordering::Acquire);
    assert!(
        client
            .group_identity_missing(&joined, generation, true)
            .await
    );

    let flight = client.adv_bootstrap().claim_device_list_flights(
        generation,
        vec![joined.clone()],
        client.device_topology.current(),
        &client.device_topology,
    );
    let group = tokio::spawn({
        let client = client.clone();
        let users = vec![omitted.clone(), joined.clone()];
        async move { client.get_group_user_devices_owned(users).await }
    });
    let iq = decode_sent_iq(&transport, requests).await;
    wait_for_flight_join(&client, &joined).await;
    let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
    let empty = NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list").build()])
            .build()])
        .build();
    // The joined identity is cached. Only the omitted member's fallback needs the backend.
    enabled.store(true, Ordering::Release);
    answer_iq(&client, &id, &empty).await;
    drop(flight);
    tokio::time::timeout(Duration::from_secs(5), blocked.recv())
        .await
        .expect("the omitted member must reach its fallback")
        .unwrap();
    client
        .update_device_list(registry_record_with_device(&joined, 9))
        .await
        .unwrap();
    release.send(()).await.unwrap();
    let (devices, complete) = tokio::time::timeout(Duration::from_secs(5), group)
        .await
        .expect("published devices should need no more queries")
        .unwrap()
        .unwrap();
    assert!(!complete);
    assert!(devices.contains(&omitted));
    assert!(devices.contains(&joined.with_device(9)), "{devices:?}");
    assert_eq!(devices.iter().filter(|d| **d == joined).count(), 1);
    assert_eq!(transport.sent_count(), requests + 1);
    client.signal_shutdown_sync();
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
    let mut signed = waproto::codec::adv_signed_key_index_list_decode(
        signed_key_index_bytes(vec![1], 1).as_slice(),
    )
    .unwrap();
    signed.account_signature_key = Some(
        crate::test_utils::adv_test_account()
            .public_key
            .public_key_bytes()
            .to_vec(),
    );
    let bytes = crate::SignedKeyIndexBytes::from_vec(
        waproto::codec::adv_signed_key_index_list_to_vec(&signed),
    );
    assert!(wacore::adv::verify_hosted_key_index_list(bytes.as_slice()).is_some());
    adv_wire_response_with_hosting(user, bytes, 2, true)
}

/// A lookup inside the durability hook overlaps an outside hosted flight.
/// The leader needs the processing permit the hook caller holds, so the
/// hook leads its own fetch instead of waiting; the hosted reply still
/// refuses inside the hook, and the leader publishes only after the hook
/// task has released the permit.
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
    // The hook leads its own fetch instead of joining: its IQ is the
    // second frame, and the hosted reply refuses inside the hook.
    let hook_iq = decode_sent_iq(&transport, 1).await;
    let hook_id = hook_iq
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    answer_iq(&client, &hook_id, &hosted_wire_response(&user)).await;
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
    assert!(client.load_device_record_for_jid(&user).await.is_none());
    let id = first
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    answer_iq(&client, &id, &hosted_wire_response(&user)).await;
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
    assert_eq!(transport.sent_count(), 2);
    client.signal_shutdown_sync();
}

/// A mixed claim inside the hook covers one outside user and leads another.
/// The hook fetches both itself on the metadata-only path instead of
/// joining the covered flight, and the outside leader still publishes
/// after the hook releases the permit.
#[tokio::test]
async fn inbound_hook_lookup_fetches_a_mixed_claim_without_joining() {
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
    // The hook leads one fetch for both users instead of joining the
    // covered user's flight or waiting on its publisher.
    let hook_iq = decode_sent_iq(&transport, 1).await;
    let requested = answer_usync_request(&client, &hook_iq).await;
    assert_eq!(
        requested,
        vec![uncovered_user.clone(), covered_user.clone()],
        "the hook fetch covers the uncovered and covered users"
    );
    let hook_devices = tokio::time::timeout(Duration::from_secs(5), hook)
        .await
        .expect("hook lookup must complete without waiting on the leader")
        .unwrap()
        .unwrap();
    assert_devices_for(&hook_devices, &[&covered_user, &uncovered_user]);
    assert_eq!(transport.sent_count(), 2);
    wait_for_flight_entries(&client, 1).await;
    let id = first
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    answer_iq(&client, &id, &hosted_wire_response(&covered_user)).await;
    let retry = decode_sent_iq(&transport, 2).await;
    let retry_id = retry
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    answer_iq(&client, &retry_id, &hosted_wire_response(&covered_user)).await;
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
    wait_for_flight_entries(&client, 0).await;
    client.signal_shutdown_sync();
}

fn usync_response_row(response: &wacore_binary::Node) -> wacore_binary::Node {
    response
        .get_optional_child("usync")
        .unwrap()
        .get_optional_child("list")
        .unwrap()
        .children()
        .unwrap()[0]
        .clone()
}

/// Answer one usync IQ with a hosted row for each user in `hosted_users` and
/// an ordinary row for every other requested user. Returns the requested
/// users in wire order.
async fn answer_usync_request_with_hosted_users(
    client: &Arc<Client>,
    iq: &Arc<wacore_binary::OwnedNodeRef>,
    hosted_users: &[Jid],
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
            if hosted_users.contains(user) {
                usync_response_row(&hosted_wire_response(user))
            } else {
                usync_response_row(&adv_wire_response(user, signed_key_index_bytes(vec![1], 1)))
            }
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

/// Answer one IQ with a plain server refusal.
async fn answer_iq_with_server_refusal(
    client: &Arc<Client>,
    iq: &Arc<wacore_binary::OwnedNodeRef>,
) {
    let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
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
    answer_iq(client, &id, &error).await;
}

/// A lookup inside the durability hook finds an outside hosted flight. The
/// leader needs the processing permit the hook caller holds. The hook sends
/// and finishes its own metadata IQ instead of waiting on the leader. The
/// leader publishes only after the hook task has released the permit.
#[tokio::test]
async fn inbound_hook_lookup_fetches_covered_user_itself_and_frees_the_hosted_leader() {
    let (client, transport) = create_iq_test_client().await;
    let user = Jid::pn("12025550915");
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
    // The second IQ is the hook fetch. It leaves while the leader IQ is
    // still unanswered and the hook task still holds the permit.
    let second = decode_sent_iq(&transport, 1).await;
    let requested = answer_usync_request(&client, &second).await;
    assert_eq!(requested, vec![user.clone()]);
    assert!(
        !leader.is_finished(),
        "the leader cannot finish before its own IQ is answered"
    );
    let hook_devices = tokio::time::timeout(Duration::from_secs(5), hook)
        .await
        .expect("hook lookup must finish its own fetch without the leader")
        .unwrap()
        .unwrap();
    assert_devices_for(&hook_devices, &[&user]);
    assert_eq!(transport.sent_count(), 2);
    let id = first
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    answer_iq(&client, &id, &hosted_wire_response(&user)).await;
    let retry = decode_sent_iq(&transport, 2).await;
    let retry_id = retry
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    answer_iq(&client, &retry_id, &hosted_wire_response(&user)).await;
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
    wait_for_flight_entries(&client, 0).await;
    assert_eq!(transport.sent_count(), 3);
    client.signal_shutdown_sync();
}

/// A mixed hook claim fetches both users itself. A hosted row in its own
/// reply makes the whole reply refuse inside the hook. The refusal still
/// retires the hook lease for the uncovered user. An outside joiner parked
/// on that flight does not inherit the hook refusal. It leads the user
/// itself once the lease drops. The covered leader publishes after the
/// hook task releases the permit.
#[tokio::test]
async fn inbound_hook_lookup_mixed_hosted_reply_frees_joiner_to_lead_uncovered_user() {
    let (client, transport) = create_iq_test_client().await;
    let covered_user = Jid::pn("12025550919");
    let uncovered_user = Jid::pn("12025550920");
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
    let second = decode_sent_iq(&transport, 1).await;
    let joiner = tokio::spawn({
        let running = client.clone();
        let users = vec![uncovered_user.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &uncovered_user).await;
    let requested = answer_usync_request_with_hosted_users(
        &client,
        &second,
        std::slice::from_ref(&covered_user),
    )
    .await;
    assert_eq!(
        requested,
        vec![uncovered_user.clone(), covered_user.clone()]
    );
    let hook_result = tokio::time::timeout(Duration::from_secs(5), hook)
        .await
        .expect("hook lookup must refuse a hosted reply in its mixed fetch")
        .unwrap();
    let error = hook_result.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("cannot run inside an inbound durability hook"),
        "{error}"
    );
    assert!(
        client
            .load_device_record_for_jid(&covered_user)
            .await
            .is_none(),
        "the refused mixed reply must not publish the covered user"
    );
    assert!(
        client
            .load_device_record_for_jid(&uncovered_user)
            .await
            .is_none(),
        "the refused mixed reply must not publish the uncovered user"
    );
    let third = decode_sent_iq(&transport, 2).await;
    let requested = answer_usync_request(&client, &third).await;
    assert_eq!(requested, vec![uncovered_user.clone()]);
    let joiner_devices = tokio::time::timeout(Duration::from_secs(5), joiner)
        .await
        .expect("joiner must lead the uncovered user after the hook lease drops")
        .unwrap()
        .unwrap();
    assert_devices_for(&joiner_devices, &[&uncovered_user]);
    assert_eq!(transport.sent_count(), 3);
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
    assert!(
        leader_devices
            .iter()
            .any(|device| device.user == covered_user.user
                && device.device == 2
                && device.is_hosted())
    );
    wait_for_flight_entries(&client, 0).await;
    assert_eq!(transport.sent_count(), 3);
    client.signal_shutdown_sync();
}

/// The hook fetch for a covered user gets its own server refusal. That
/// refusal stays with the hook call. It does not land on the leader flight.
/// An outside joiner parked on the leader still receives the leader list
/// once the hook task releases the permit and the leader reply lands.
#[tokio::test]
async fn inbound_hook_lookup_own_server_refusal_does_not_reach_leader_joiner() {
    let (client, transport) = create_iq_test_client().await;
    let user = Jid::pn("12025550921");
    seed_adv_primary(&client, &user).await;
    client.enter_drain_mode_for_tests();
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![user.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    let first = decode_sent_iq(&transport, 0).await;
    let joiner = tokio::spawn({
        let running = client.clone();
        let users = vec![user.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &user).await;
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
    wait_for_flight_joins(&client, &user, 2).await;
    let second = decode_sent_iq(&transport, 1).await;
    answer_iq_with_server_refusal(&client, &second).await;
    let hook_result = tokio::time::timeout(Duration::from_secs(5), hook)
        .await
        .expect("hook lookup must return its own refusal without waiting on the leader")
        .unwrap();
    let error = hook_result.unwrap_err();
    assert!(error.to_string().contains("code=500"), "{error}");
    assert!(
        client.load_device_record_for_jid(&user).await.is_none(),
        "the refused hook fetch must not publish"
    );
    assert!(
        !joiner.is_finished(),
        "the joiner must still wait on the leader flight"
    );
    assert_eq!(transport.sent_count(), 2);
    let id = first
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    answer_iq(&client, &id, &hosted_wire_response(&user)).await;
    let leader_devices = tokio::time::timeout(Duration::from_secs(5), leader)
        .await
        .expect("leader must publish after the hook releases the permit")
        .unwrap()
        .unwrap();
    assert!(
        leader_devices
            .iter()
            .any(|device| device.user == user.user && device.device == 2 && device.is_hosted())
    );
    let joiner_devices = tokio::time::timeout(Duration::from_secs(5), joiner)
        .await
        .expect("joiner must receive the leader list")
        .unwrap()
        .unwrap();
    assert!(joiner_devices.contains(&user.with_device(0)));
    assert!(
        joiner_devices
            .iter()
            .any(|device| device.user == user.user && device.device == 2 && device.is_hosted()),
        "joiner receives the hosted leader list: {joiner_devices:?}"
    );
    wait_for_flight_entries(&client, 0).await;
    assert_eq!(transport.sent_count(), 2);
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
    let flights = &client.inbound_queues().adv_bootstrap().device_list_flights;
    poll_until("flight entries to settle", || {
        flights.debug_counts().0 == expected
    })
    .await;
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
    let (scratch, shared) = crate::test_alloc::heap_sample(|| flights.retained_bytes());
    assert_eq!(
        scratch.allocations, 0,
        "one shared flight needs no scratch table"
    );
    let joined = claim(users.clone());
    assert_eq!(flights.retained_bytes(), shared);
    drop((joined, batch));
    assert_eq!(flights.retained_bytes(), 0);

    let per_flight = size_of::<DeviceListFlight>() + 4 * size_of::<usize>();
    for batch_size in [16, 1] {
        let batches: Vec<_> = users
            .chunks(batch_size)
            .map(|batch| claim(batch.to_vec()))
            .collect();
        assert_eq!(
            flights.retained_bytes(),
            shared + (batches.len() - 1) * per_flight
        );
        drop(batches);
        assert_eq!(flights.retained_bytes(), 0);
    }
}

#[test]
fn partial_burst_releases_capacity_without_losing_the_surviving_flight() {
    let registry = Arc::new(crate::prekeys::AdvBootstrapRegistry::default());
    let topology = crate::client::device_topology::DeviceTopology::new();
    let flights = &registry.device_list_flights;
    let claim = |users| registry.claim_device_list_flights(1, users, topology.current(), &topology);
    let survivor = Jid::pn("12025550120");
    let live = claim(vec![survivor.clone()]);
    let burst = claim(
        (0..1024)
            .map(|n| Jid::lid(format!("10000000001{n:04}")))
            .collect(),
    );
    let peak = flights.debug_counts().1;
    drop(burst);
    let (entries, capacity) = flights.debug_counts();
    assert_eq!(entries, 1);
    assert!(
        capacity < peak / 4,
        "still retaining {capacity} of {peak} slots"
    );
    let joined = claim(vec![survivor.clone()]);
    assert_eq!(joined.covered, [survivor]);
    assert!(Arc::ptr_eq(
        &joined.wait[0],
        &live.lease.as_ref().unwrap().flight
    ));
    drop(live);
    assert_eq!(flights.debug_counts(), (0, 0));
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
async fn only_group_merges_track_unresolved_users_by_namespace() {
    let (client, _) = create_iq_test_client().await;
    let scope = ColdFetchScope::capture(&client);
    let mut users: Vec<_> = (0..1024)
        .map(|i| Jid::lid(format!("10000000001{i:04}")))
        .collect();
    let devices: Vec<_> = users
        .iter()
        .rev()
        .flat_map(|jid| [jid.clone(), jid.with_device(2)])
        .collect();
    let missing = Jid::pn(users[0].user.as_str());
    users.push(missing.clone());
    for group in [false, true] {
        let mut merged = Vec::new();
        let mut unresolved = Vec::new();
        client
            .merge_fetched_devices(
                &scope,
                &mut merged,
                &mut unresolved,
                &users,
                devices.clone(),
                group,
            )
            .await
            .unwrap();
        assert_eq!(merged, devices);
        if group {
            assert_eq!(unresolved, std::slice::from_ref(&missing));
        } else {
            assert!(unresolved.is_empty());
        }
    }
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
            None,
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
    probe.gate_method = "after:update_device_lists_with_account_types";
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
    poll_until("victim to wait on the mapping lock", || {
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
