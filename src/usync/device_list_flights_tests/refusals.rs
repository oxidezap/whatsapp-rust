use super::*;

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
    let bad_a = adv_wire_response(&a, crate::SignedKeyIndexBytes::from_vec(vec![0xff; 16]))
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
    let bad_a = adv_wire_response(&a, crate::SignedKeyIndexBytes::from_vec(vec![0xff; 16]))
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

fn lid_row_with_pn(
    lid: &Jid,
    pn: &Jid,
    signature: crate::SignedKeyIndexBytes,
) -> wacore_binary::Node {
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
                    .bytes(signature.into_vec())
                    .build(),
            ])
            .build()])
        .build()
}

#[derive(Clone, Copy)]
enum RetryCase {
    Phone,
    HostedPhone,
    HostedLid,
    BothRequested,
    Contradictory,
    DigitCollision,
}

/// The response names A by LID with an invalid signature. A second
/// caller joins under the original address before the retry completes.
async fn narrower_lid_retry_setup(
    case: RetryCase,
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
    let subject = match case {
        RetryCase::HostedPhone => a_pn.with_device_hosting(0, true),
        RetryCase::HostedLid => a_lid.with_device_hosting(0, true),
        _ => a_pn.clone(),
    };
    let leader = tokio::spawn({
        let running = client.clone();
        let mut users = vec![subject.clone(), b_pn.clone()];
        if matches!(case, RetryCase::BothRequested | RetryCase::Contradictory) {
            users.push(a_lid.clone());
        }
        async move { running.get_user_devices_owned(users).await }
    });
    let first = decode_sent_iq(&transport, 0).await;
    let first_id = first
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    let bad_a = lid_row_with_pn(
        &a_lid,
        &a_pn,
        crate::SignedKeyIndexBytes::from_vec(vec![0xff; 16]),
    );
    let good_b = adv_wire_response(&b_pn, signed_key_index_bytes(vec![1], 1))
        .get_optional_child("usync")
        .unwrap()
        .get_optional_child("list")
        .unwrap()
        .children()
        .unwrap()[0]
        .clone();
    let mut rows = vec![bad_a, good_b];
    if matches!(case, RetryCase::Contradictory) {
        // A second entry for the same LID names a different PN, so the
        // response-local association is ambiguous.
        rows.insert(
            1,
            lid_row_with_pn(
                &a_lid,
                &Jid::pn("12025550699"),
                crate::SignedKeyIndexBytes::from_vec(vec![0xff; 16]),
            ),
        );
    }
    if matches!(case, RetryCase::DigitCollision) {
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
        let users = vec![subject.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    wait_for_flight_join(&client, &subject).await;
    (
        client,
        transport,
        subject,
        a_lid,
        leader,
        joiner,
        retry_iq,
        retry_index,
    )
}

#[tokio::test]
async fn joiner_inherits_lid_retry_refusal_under_the_requested_address() {
    for case in [
        RetryCase::Phone,
        RetryCase::BothRequested,
        RetryCase::HostedPhone,
        RetryCase::HostedLid,
    ] {
        let (client, transport, subject, lid, leader, joiner, retry_iq, next) =
            narrower_lid_retry_setup(case).await;
        answer_iq_refusal(&client, &retry_iq, "503", "45").await;
        let leader_error = leader.await.unwrap().unwrap_err();
        let refusal = server_refusal(&leader_error).expect("scoped leader refusal");
        assert_eq!(refusal.code, 503);
        assert!(refusal.users.contains(&subject));
        assert_eq!(
            refusal.users.contains(&lid),
            matches!(case, RetryCase::BothRequested)
        );
        let joiner_error = tokio::time::timeout(Duration::from_secs(5), joiner)
            .await
            .expect("joiner must not start another IQ")
            .unwrap()
            .unwrap_err();
        let shared = server_refusal(&joiner_error).expect("scoped joiner refusal");
        assert_eq!(shared.users, refusal.users);
        assert_eq!(shared.code, 503);
        assert_eq!(shared.backoff, Some(45));
        assert!(shared.targeted_recovery);
        assert_eq!(transport.sent_count(), next, "joiner spends no IQ");
        client.signal_shutdown_sync();
    }
}

/// Both namespaces of one proven pair were requested. The setup's PN
/// joiner and a second LID joiner each inherit the LID retry refusal,
/// so neither spends an IQ of its own.
#[tokio::test]
async fn both_requested_forms_joiners_inherit_lid_retry_refusal() {
    let (client, transport, a_pn, a_lid, leader, pn_joiner, retry_iq, next_index) =
        narrower_lid_retry_setup(RetryCase::BothRequested).await;
    let lid_joiner = tokio::spawn({
        let running = client.clone();
        let users = vec![a_lid.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    wait_for_flight_joins(&client, &a_pn, 2).await;
    answer_iq_refusal(&client, &retry_iq, "503", "45").await;
    let leader_error = leader.await.unwrap().unwrap_err();
    assert!(
        leader_error.to_string().contains("code=503"),
        "{leader_error}"
    );
    for joiner in [pn_joiner, lid_joiner] {
        let joiner_error = joiner.await.unwrap().unwrap_err();
        assert!(
            joiner_error.to_string().contains("code=503"),
            "joiner inherits the translated refusal: {joiner_error}"
        );
        assert!(
            joiner_error.to_string().contains("backoff=Some(45)"),
            "backoff preserved: {joiner_error}"
        );
    }
    assert_eq!(
        transport.sent_count(),
        next_index,
        "neither joiner spends an IQ"
    );
    client.signal_shutdown_sync();
}

/// Both namespaces were requested, but contradictory mappings make
/// the LID-to-PN association ambiguous. The refusal stays on the LID
/// retry subject: the added LID joiner inherits it, while the setup's
/// PN joiner fetches for itself with exactly one extra IQ.
#[tokio::test]
async fn contradictory_mapping_keeps_refusal_on_retry_form_of_a_pair() {
    let (client, transport, a_pn, a_lid, leader, pn_joiner, retry_iq, next_index) =
        narrower_lid_retry_setup(RetryCase::Contradictory).await;
    let lid_joiner = tokio::spawn({
        let running = client.clone();
        let users = vec![a_lid.clone()];
        async move { running.get_user_devices_owned(users).await }
    });
    wait_for_flight_joins(&client, &a_pn, 2).await;
    answer_iq_refusal(&client, &retry_iq, "503", "45").await;
    let leader_error = leader.await.unwrap().unwrap_err();
    assert!(
        leader_error.to_string().contains("code=503"),
        "{leader_error}"
    );
    let lid_error = lid_joiner.await.unwrap().unwrap_err();
    assert!(
        lid_error.to_string().contains("code=503"),
        "LID joiner inherits the untranslated refusal: {lid_error}"
    );
    let iq = decode_sent_iq(&transport, next_index).await;
    let requested = answer_usync_request(&client, &iq).await;
    assert_eq!(
        requested,
        vec![a_pn.clone()],
        "PN joiner fetches for itself when attribution is ambiguous"
    );
    let devices = pn_joiner.await.unwrap().unwrap();
    assert_devices_for(&devices, &[&a_pn]);
    assert_eq!(
        transport.sent_count(),
        next_index + 1,
        "only the untranslated PN joiner spends an IQ"
    );
    client.signal_shutdown_sync();
}

/// Contradictory mappings (one LID, two PNs) cannot misattribute the
/// retry refusal. The PN joiner fetches for itself instead.
#[tokio::test]
async fn contradictory_alias_mapping_cannot_misattribute_refusal() {
    let (client, transport, a_pn, _a_lid, leader, joiner, retry_iq, next_index) =
        narrower_lid_retry_setup(RetryCase::Contradictory).await;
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
        narrower_lid_retry_setup(RetryCase::DigitCollision).await;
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

#[test]
fn refusal_translation_keeps_both_requested_aliases_once() {
    let pn = Jid::pn("12025550141");
    let lid = Jid::lid("100000000000141");
    let mapping = lid_mapping(&lid.user, &pn.user);
    let originals = [pn.clone(), lid.clone()];
    for refused in [
        vec![lid.clone()],
        vec![pn.clone()],
        vec![pn.clone(), lid.clone()],
    ] {
        let error = translate_refusal_subjects(
            scoped_refusal_for_translation(refused, true),
            &originals,
            std::slice::from_ref(&mapping),
        );
        let (users, targeted, backoff) = refusal_translation_parts(&error);
        assert_eq!(users.len(), 2);
        assert!(users.contains(&lid) && users.contains(&pn));
        assert!(targeted);
        assert_eq!(backoff, Some(45));
    }
}

#[test]
fn refusal_translation_restores_hosted_subjects_without_crossing_namespaces() {
    for user in [Jid::pn("12025550142"), Jid::lid("100000000000142")] {
        let hosted = user.with_device_hosting(0, true);
        let other = if user.server.is_lid_family() {
            Jid::pn(user.user.as_str())
        } else {
            Jid::lid(user.user.as_str())
        };
        let error = translate_refusal_subjects(
            scoped_refusal_for_translation(vec![user], true),
            &[hosted.clone(), other],
            &[],
        );
        assert_eq!(
            refusal_translation_parts(&error),
            (vec![hosted], true, Some(45))
        );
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

/// A counterpart requested in both its ordinary and hosted forms keeps
/// both forms, for the retry subject's own family too. Returning only
/// one match would leave the other form's joiner to spend its own
/// refused IQ.
#[test]
fn refusal_translation_keeps_ordinary_and_hosted_counterpart_forms() {
    let pn = Jid::pn("12025550761");
    let hosted_pn = Jid::new(pn.user.as_str(), wacore_binary::Server::Hosted);
    let lid = Jid::lid("100000000000761");
    let hosted_lid = Jid::new(lid.user.as_str(), wacore_binary::Server::HostedLid);
    let translated = translate_refusal_subjects(
        scoped_refusal_for_translation(vec![lid.clone()], false),
        &[
            pn.clone(),
            hosted_pn.clone(),
            lid.clone(),
            hosted_lid.clone(),
        ],
        &[lid_mapping(lid.user.as_str(), pn.user.as_str())],
    );
    let (users, _, _) = refusal_translation_parts(&translated);
    assert_eq!(users, vec![lid.clone(), hosted_lid, pn.clone(), hosted_pn]);
}

/// Equal digits across namespaces name different accounts. Without a
/// mapping proof, a PN refusal never attributes to a LID original with
/// the same digits, and a LID original requested next to the PN adds
/// nothing.
#[test]
fn refusal_translation_does_not_mix_namespaces_on_equal_digits_without_proof() {
    let pn = Jid::pn("100000000000781");
    let lid_same_digits = Jid::lid("100000000000781");
    let translated = translate_refusal_subjects(
        scoped_refusal_for_translation(vec![pn.clone()], false),
        &[pn.clone(), lid_same_digits.clone()],
        &[],
    );
    let (users, _, _) = refusal_translation_parts(&translated);
    assert_eq!(users, vec![pn.clone()]);

    let translated = translate_refusal_subjects(
        scoped_refusal_for_translation(vec![pn.clone()], false),
        std::slice::from_ref(&lid_same_digits),
        &[],
    );
    let (users, _, _) = refusal_translation_parts(&translated);
    assert_eq!(users, vec![pn]);
}

/// An ambiguous mapping propagates nowhere, even when both forms of
/// the pair were requested. The requested retry form keeps the
/// refusal on its own, so a joiner for the other form fetches itself.
#[test]
fn refusal_translation_ambiguous_mapping_does_not_propagate_to_either_form() {
    let pn = Jid::pn("12025550791");
    let lid = Jid::lid("100000000000791");
    let translated = translate_refusal_subjects(
        scoped_refusal_for_translation(vec![lid.clone()], false),
        &[pn.clone(), lid.clone()],
        &[
            lid_mapping(lid.user.as_str(), pn.user.as_str()),
            lid_mapping(lid.user.as_str(), "12025550799"),
        ],
    );
    let (users, _, _) = refusal_translation_parts(&translated);
    assert_eq!(users, vec![lid]);
}

/// A proven counterpart requested only in its hosted form attributes
/// to that hosted original, not to the unrequested ordinary retry
/// subject. The retry subject rides along only when no requested
/// form matched.
#[test]
fn refusal_translation_attributes_counterpart_to_hosted_original_only() {
    let hosted_pn = Jid::new("12025550801", wacore_binary::Server::Hosted);
    let lid = Jid::lid("100000000000801");
    let translated = translate_refusal_subjects(
        scoped_refusal_for_translation(vec![lid.clone()], false),
        std::slice::from_ref(&hosted_pn),
        &[lid_mapping(lid.user.as_str(), hosted_pn.user.as_str())],
    );
    let (users, _, _) = refusal_translation_parts(&translated);
    assert_eq!(users, vec![hosted_pn]);

    let hosted_lid = Jid::new("100000000000802", wacore_binary::Server::HostedLid);
    let pn = Jid::pn("12025550802");
    let translated = translate_refusal_subjects(
        scoped_refusal_for_translation(vec![pn.clone()], false),
        std::slice::from_ref(&hosted_lid),
        &[lid_mapping(hosted_lid.user.as_str(), pn.user.as_str())],
    );
    let (users, _, _) = refusal_translation_parts(&translated);
    assert_eq!(users, vec![hosted_lid]);
}
