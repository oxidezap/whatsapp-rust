use super::*;

const OWN_PN: &str = "13025550101";
const OWN_LID: &str = "100000000000101";
const PEER_PN: &str = "13025550102";
const PEER_LID: &str = "100000000000102";

fn text_msg() -> wa::Message {
    let mut message = wa::Message::default();
    message.conversation = Some("hello".into());
    message
}

/// An IQ client with own PN/LID/account and seeded device lists for the
/// peer PN and self, so a send resolves its fan-out from the registry
/// without a warm-up IQ. No LID mapping and (unless asked) no session for
/// the peer.
async fn pn_recipient_client(
    seed_session: bool,
) -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
    Jid,
) {
    let (client, transport) = crate::test_utils::create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let own_pn: Jid = format!("{OWN_PN}@s.whatsapp.net").parse().unwrap();
    let own_lid: Jid = format!("{OWN_LID}@lid").parse().unwrap();
    let peer_pn: Jid = format!("{PEER_PN}@s.whatsapp.net").parse().unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(own_pn.clone())))
        .await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(own_lid)))
        .await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetAccount(Some(peer_test_account_proto())))
        .await;
    for user in [Arc::from(PEER_PN), Arc::from(OWN_PN)] {
        client
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user,
                devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();
    }
    client.enter_live_mode_for_tests();
    if seed_session {
        crate::test_utils::seed_peer_session(&client, &peer_pn).await;
    }
    (client, transport, peer_pn)
}

async fn request_id_of(
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    index: usize,
) -> String {
    let iq = crate::test_utils::decode_sent_iq(transport, index).await;
    iq.get()
        .attrs()
        .optional_string("id")
        .expect("the IQ carries an id")
        .into_owned()
}

/// A usync `<lid>` answer for `peer`: a mapping when `lid` is set, an
/// answered-but-empty result when it is not.
fn lid_answer(request_id: &str, peer: &Jid, lid: Option<&str>) -> Node {
    let lid_node = match lid {
        Some(lid) => NodeBuilder::new("lid")
            .attr("val", format!("{lid}@lid"))
            .build(),
        None => NodeBuilder::new("lid").build(),
    };
    NodeBuilder::new("iq")
        .attr("id", request_id)
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list")
                .children([NodeBuilder::new("user")
                    .attr("jid", peer.to_string())
                    .children([lid_node])
                    .build()])
                .build()])
            .build()])
        .build()
}

/// A usync answer carrying a per-user `<lid>` error for `peer`: the server
/// answered the IQ but refused this user, which is a failed lookup for the
/// number, not an answered-empty mapping.
fn lid_error_answer(request_id: &str, peer: &Jid) -> Node {
    let lid_node = NodeBuilder::new("lid")
        .children([NodeBuilder::new("error")
            .attr("code", "500")
            .attr("text", "server")
            .build()])
        .build();
    NodeBuilder::new("iq")
        .attr("id", request_id)
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list")
                .children([NodeBuilder::new("user")
                    .attr("jid", peer.to_string())
                    .children([lid_node])
                    .build()])
                .build()])
            .build()])
        .build()
}

fn iq_error_answer(request_id: &str, code: &str, text: &str) -> Node {
    NodeBuilder::new("iq")
        .attr("id", request_id)
        .attr("type", "error")
        .children([NodeBuilder::new("error")
            .attr("code", code)
            .attr("text", text)
            .build()])
        .build()
}

fn spawn_send(
    client: &Arc<Client>,
    peer: Jid,
    id: &str,
) -> tokio::task::JoinHandle<Result<Option<RecipientFanout>, SendError>> {
    let client = client.clone();
    let id = id.to_string();
    tokio::spawn(async move {
        client
            .send_message_impl(
                peer,
                &text_msg(),
                SendPipelineOptions {
                    request_id: Some(&id),
                    ..Default::default()
                },
            )
            .await
    })
}

#[tokio::test]
async fn cold_lid_query_reports_whether_the_server_answered() {
    // Answered with a LID.
    let (client, transport, peer_pn) = pn_recipient_client(false).await;
    let query = {
        let client = client.clone();
        let peer = peer_pn.clone();
        tokio::spawn(async move { client.cold_query_lid_for_pn(&peer).await })
    };
    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_answer(&request_id, &peer_pn, Some(PEER_LID)),
    )
    .await;
    assert_eq!(
        query.await.expect("query task").expect("cold query"),
        ColdLidOutcome::Resolved
    );

    // Answered with no LID.
    let (client, transport, peer_pn) = pn_recipient_client(false).await;
    let query = {
        let client = client.clone();
        let peer = peer_pn.clone();
        tokio::spawn(async move { client.cold_query_lid_for_pn(&peer).await })
    };
    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_answer(&request_id, &peer_pn, None),
    )
    .await;
    assert_eq!(
        query.await.expect("query task").expect("cold query"),
        ColdLidOutcome::AnsweredNoLid
    );

    // The query itself failed.
    let (client, transport, peer_pn) = pn_recipient_client(false).await;
    let query = {
        let client = client.clone();
        let peer = peer_pn.clone();
        tokio::spawn(async move { client.cold_query_lid_for_pn(&peer).await })
    };
    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &iq_error_answer(&request_id, "500", "server"),
    )
    .await;
    assert_eq!(
        query.await.expect("query task").expect("cold query"),
        ColdLidOutcome::Failed
    );

    // Answered with a per-user error: still a failed lookup, never the
    // answered-empty outcome the typed gate keys on.
    let (client, transport, peer_pn) = pn_recipient_client(false).await;
    let query = {
        let client = client.clone();
        let peer = peer_pn.clone();
        tokio::spawn(async move { client.cold_query_lid_for_pn(&peer).await })
    };
    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_error_answer(&request_id, &peer_pn),
    )
    .await;
    assert_eq!(
        query.await.expect("query task").expect("cold query"),
        ColdLidOutcome::Failed
    );
}

/// Answered-empty with no PN session fails typed before any prekey IQ.
#[tokio::test]
async fn pn_recipient_answered_no_lid_without_session_fails_typed_before_prekey_fetch() {
    let (client, transport, peer_pn) = pn_recipient_client(false).await;
    let send = spawn_send(&client, peer_pn.clone(), "PN_NO_LID_SEND");

    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_answer(&request_id, &peer_pn, None),
    )
    .await;

    let err = send
        .await
        .expect("send task")
        .expect_err("answered-empty without a session must not reach the prekey fetch");
    assert!(
        matches!(err, SendError::RecipientNoLid(ref jid) if *jid == peer_pn),
        "expected RecipientNoLid, got {err:?}"
    );
    assert_eq!(
        transport.sent_count(),
        1,
        "only the LID lookup IQ may be on the wire; no encrypt IQ was issued"
    );
}

/// A failed LID lookup is transient: the historical PN fallback runs, so
/// the send reaches the prekey fetch exactly as it did before.
#[tokio::test]
async fn pn_recipient_failed_lid_lookup_keeps_the_pn_fallback() {
    let (client, transport, peer_pn) = pn_recipient_client(false).await;
    let send = spawn_send(&client, peer_pn.clone(), "PN_LID_LOOKUP_FAILED");

    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &iq_error_answer(&request_id, "500", "server"),
    )
    .await;

    // The fallback issues the prekey fetch in the PN namespace.
    let fetch_iq = crate::test_utils::decode_sent_iq(&transport, 1).await;
    assert_eq!(
        fetch_iq.get().attrs().optional_string("xmlns").as_deref(),
        Some("encrypt"),
        "a failed lookup must still reach the prekey fetch"
    );
    let fetch_id = fetch_iq
        .get()
        .attrs()
        .optional_string("id")
        .expect("the prekey fetch carries an id")
        .into_owned();
    crate::test_utils::answer_iq(
        &client,
        &fetch_id,
        &iq_error_answer(&fetch_id, "400", "bad-request"),
    )
    .await;

    let err = send
        .await
        .expect("send task")
        .expect_err("the fetch was refused");
    assert!(
        matches!(err, SendError::Iq(IqError::ServerError { code: 400, .. })),
        "the fallback failure stays an IQ error, not RecipientNoLid: {err:?}"
    );
}

/// Answered-empty with an existing PN session keeps sending: the typed
/// gate must not fire when the ensure step would be a no-op.
#[tokio::test]
async fn pn_recipient_answered_no_lid_with_existing_session_proceeds() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;
    let send = spawn_send(&client, peer_pn.clone(), "PN_NO_LID_SESSION");

    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_answer(&request_id, &peer_pn, None),
    )
    .await;

    // Past the gate the seeded session covers the fan-out, so the send
    // goes out instead of returning RecipientNoLid.
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), send)
        .await
        .expect("the send must finish past the LID gate")
        .expect("send task");
    assert!(
        result.is_ok(),
        "an existing PN session must keep the send working: {result:?}"
    );
}

/// A per-user `<lid>` error is a failed lookup, so the sender keeps the PN
/// fallback exactly like a whole-IQ failure instead of failing typed.
#[tokio::test]
async fn pn_recipient_lid_user_error_keeps_the_pn_fallback() {
    let (client, transport, peer_pn) = pn_recipient_client(false).await;
    let send = spawn_send(&client, peer_pn.clone(), "PN_LID_USER_ERROR");

    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_error_answer(&request_id, &peer_pn),
    )
    .await;

    // The fallback issues the prekey fetch in the PN namespace.
    let fetch_iq = crate::test_utils::decode_sent_iq(&transport, 1).await;
    assert_eq!(
        fetch_iq.get().attrs().optional_string("xmlns").as_deref(),
        Some("encrypt"),
        "a per-user lookup error must still reach the prekey fetch"
    );
    let fetch_id = fetch_iq
        .get()
        .attrs()
        .optional_string("id")
        .expect("the prekey fetch carries an id")
        .into_owned();
    crate::test_utils::answer_iq(
        &client,
        &fetch_id,
        &iq_error_answer(&fetch_id, "400", "bad-request"),
    )
    .await;

    let err = send
        .await
        .expect("send task")
        .expect_err("the fetch was refused");
    assert!(
        matches!(err, SendError::Iq(IqError::ServerError { code: 400, .. })),
        "the fallback failure stays an IQ error, not RecipientNoLid: {err:?}"
    );
}

/// Own companions in the fan-out resolve to LID from the pairing-time
/// mapping and must not bypass the gate: only the recipient's devices
/// decide whether a PN prekey fetch would be spent.
#[tokio::test]
async fn pn_recipient_answered_no_lid_with_own_lid_companion_still_fails_typed() {
    let (client, transport, peer_pn) = pn_recipient_client(false).await;
    // Own companion device, LID-addressed through the pairing-time mapping.
    client
        .add_lid_pn_mapping(OWN_LID, OWN_PN, crate::lid_pn_cache::LearningSource::Usync)
        .await
        .unwrap();
    client
        .update_device_list(wacore::store::traits::DeviceListRecord {
            user: Arc::from(OWN_PN),
            devices: [
                wacore::store::traits::DeviceInfo::new(0, None),
                wacore::store::traits::DeviceInfo::new(1, None),
            ]
            .into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        })
        .await
        .unwrap();

    let send = spawn_send(&client, peer_pn.clone(), "PN_NO_LID_OWN_COMPANION");
    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_answer(&request_id, &peer_pn, None),
    )
    .await;

    let err = send
        .await
        .expect("send task")
        .expect_err("the recipient still has no session and no LID");
    assert!(
        matches!(err, SendError::RecipientNoLid(ref jid) if *jid == peer_pn),
        "expected RecipientNoLid, got {err:?}"
    );
    assert_eq!(
        transport.sent_count(),
        1,
        "only the LID lookup IQ may be on the wire; no encrypt IQ was issued"
    );
}

/// The gate covers the whole fan-out: a session for the primary alone does
/// not stop the companion's PN prekey fetch, so the typed failure fires.
#[tokio::test]
async fn pn_recipient_answered_no_lid_with_sessionless_companion_fails_typed() {
    let (client, transport, peer_pn) = pn_recipient_client(false).await;
    client
        .update_device_list(wacore::store::traits::DeviceListRecord {
            user: Arc::from(PEER_PN),
            devices: [
                wacore::store::traits::DeviceInfo::new(0, None),
                wacore::store::traits::DeviceInfo::new(1, None),
            ]
            .into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        })
        .await
        .unwrap();
    crate::test_utils::seed_peer_session(&client, &peer_pn).await;

    let send = spawn_send(&client, peer_pn.clone(), "PN_NO_LID_COMPANION");

    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_answer(&request_id, &peer_pn, None),
    )
    .await;

    let err = send
        .await
        .expect("send task")
        .expect_err("a sessionless companion still needs the refused PN fetch");
    assert!(
        matches!(err, SendError::RecipientNoLid(ref jid) if *jid == peer_pn),
        "expected RecipientNoLid, got {err:?}"
    );
    assert_eq!(
        transport.sent_count(),
        1,
        "only the LID lookup IQ may be on the wire; no encrypt IQ was issued"
    );
}

fn spawn_public_send(
    client: &Arc<Client>,
    peer: Jid,
    id: &str,
) -> tokio::task::JoinHandle<Result<SendResult, SendError>> {
    let client = client.clone();
    let id = id.to_string();
    tokio::spawn(async move {
        let request = SendRequest::new(&peer, wa::Message::text("hello")).with_options(
            SendOptions::default().with_message_id(crate::MessageId::new(&id).unwrap()),
        );
        client.send(request).await
    })
}

/// Count of usync IQs on the wire. Each of these sends issues no other
/// usync query, so this counts cold LID lookups across the capture.
async fn count_lid_queries(
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
) -> usize {
    let mut queries = 0;
    for index in 0..transport.sent_count() {
        let iq = crate::test_utils::decode_sent_iq(transport, index).await;
        let node = iq.get();
        if node.tag.as_ref() == "iq"
            && node.attrs().optional_string("xmlns").as_deref() == Some("usync")
        {
            queries += 1;
        }
    }
    queries
}

async fn finish_send(
    send: tokio::task::JoinHandle<Result<SendResult, SendError>>,
) -> Result<SendResult, SendError> {
    tokio::time::timeout(std::time::Duration::from_secs(5), send)
        .await
        .expect("the send must finish")
        .expect("send task")
}

/// Wait until a second caller owns a clone of the registered lid flight
/// (map entry plus leader lease plus joiner), so answering the leader's
/// query cannot race the joiner's claim.
async fn wait_for_lid_joiner(client: &Client) {
    crate::test_utils::poll_until("a second send to join the lid flight", || {
        client
            .adv_bootstrap()
            .lid_flights
            .lock()
            .unwrap()
            .values()
            .any(|flight| Arc::strong_count(flight) > 2)
    })
    .await;
}

/// Two simultaneous public sends to the same unmapped PN peer share the
/// one live cold LID lookup and both succeed on its answer. The next
/// sequential send asks again: sharing ends with the fetch, so nothing
/// about an empty answer is remembered.
#[tokio::test]
async fn concurrent_public_sends_share_one_cold_lid_query() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;

    let send1 = spawn_public_send(&client, peer_pn.clone(), "CONC_LID_1");
    // Response barrier: the leader's query is on the wire and stays
    // unanswered until the second send has joined its flight.
    let request_id = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "CONC_LID_2");
    wait_for_lid_joiner(&client).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_answer(&request_id, &peer_pn, None),
    )
    .await;

    let first = finish_send(send1).await;
    let second = finish_send(send2).await;
    assert!(first.is_ok(), "leader send must succeed: {first:?}");
    assert!(second.is_ok(), "joined send must succeed: {second:?}");
    assert_eq!(
        count_lid_queries(&transport).await,
        1,
        "two overlapping sends spent one cold lid query in total"
    );

    // Sequential send: the flight is gone, so the lookup runs again.
    let index = transport.sent_count();
    let send3 = spawn_public_send(&client, peer_pn.clone(), "CONC_LID_3");
    let request_id = request_id_of(&transport, index).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_answer(&request_id, &peer_pn, None),
    )
    .await;
    let third = finish_send(send3).await;
    assert!(third.is_ok(), "sequential send must succeed: {third:?}");
    assert_eq!(
        count_lid_queries(&transport).await,
        2,
        "the sequential send fetched fresh instead of reusing a verdict"
    );
}

/// A failed shared lookup is shared as failed: both sends keep the PN
/// fallback and succeed on their warm sessions, for one query total.
#[tokio::test]
async fn concurrent_public_sends_share_a_failed_cold_lid_query() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;

    let send1 = spawn_public_send(&client, peer_pn.clone(), "CONC_LID_FAIL_1");
    let request_id = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "CONC_LID_FAIL_2");
    wait_for_lid_joiner(&client).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &iq_error_answer(&request_id, "500", "server"),
    )
    .await;

    let first = finish_send(send1).await;
    let second = finish_send(send2).await;
    assert!(first.is_ok(), "leader send must fall back: {first:?}");
    assert!(second.is_ok(), "joined send must fall back: {second:?}");
    assert_eq!(count_lid_queries(&transport).await, 1);
}

/// Cancelling the leader mid-fetch hands the lookup to the joiner: its
/// lease retires the flight unpublished, the joiner claims a fresh one
/// and its fetch is the second query on the wire.
#[tokio::test]
async fn cancelled_lid_leader_hands_the_fetch_to_its_joiner() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;

    let send1 = spawn_public_send(&client, peer_pn.clone(), "CONC_LID_CANCEL_1");
    let _leader_query = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "CONC_LID_CANCEL_2");
    wait_for_lid_joiner(&client).await;

    send1.abort();
    let joiner_query = request_id_of(&transport, 1).await;
    crate::test_utils::answer_iq(
        &client,
        &joiner_query,
        &lid_answer(&joiner_query, &peer_pn, None),
    )
    .await;

    let second = finish_send(send2).await;
    assert!(second.is_ok(), "joiner must complete the fetch: {second:?}");
    match send1.await {
        Err(err) if err.is_cancelled() => {}
        other => panic!("leader task should be cancelled, got {other:?}"),
    }
    assert_eq!(
        count_lid_queries(&transport).await,
        2,
        "one aborted fetch and one takeover fetch"
    );
}

async fn message_to(
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    id: &str,
) -> Jid {
    for index in 0..transport.sent_count() {
        let frame = crate::test_utils::decode_sent_iq(transport, index).await;
        let node = frame.get();
        if node.tag.as_ref() == "message"
            && node.attrs().optional_string("id").as_deref() == Some(id)
        {
            return node.attrs().optional_jid("to").expect("message carries to");
        }
    }
    panic!("no message frame with id {id}");
}

/// Same-generation shutdown while a joiner waits: the waiter stops on
/// the retired connection instead of proceeding on the PN fallback. No
/// further IQ reaches the wire from either send.
#[tokio::test]
async fn lid_joiner_stops_on_same_generation_shutdown() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;

    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_SHUTDOWN_1");
    let _leader_query = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "LID_SHUTDOWN_2");
    wait_for_lid_joiner(&client).await;

    client.notify_connection_shutdown();
    let second = finish_send(send2).await;
    assert!(
        matches!(
            second,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "joiner must stop on the retired connection, got {second:?}"
    );
    assert_eq!(
        transport.sent_count(),
        1,
        "neither send may proceed to a fallback IQ after retirement"
    );

    send1.abort();
    let _ = send1.await;
}

/// Generation change plus leader cancellation: the original joiner
/// stops with the stale-connection error. It must not silently restart
/// under the new generation, and no second fetch goes out for it.
#[tokio::test]
async fn lid_joiner_stops_when_generation_moves_and_leader_cancelled() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;

    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_GEN_1");
    let _leader_query = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "LID_GEN_2");
    wait_for_lid_joiner(&client).await;

    client
        .connection_generation
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    send1.abort();

    let second = finish_send(send2).await;
    assert!(
        matches!(
            second,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "joiner must stop on the moved generation, got {second:?}"
    );
    match send1.await {
        Err(err) if err.is_cancelled() => {}
        other => panic!("leader task should be cancelled, got {other:?}"),
    }
    assert_eq!(
        transport.sent_count(),
        1,
        "no reclaim fetch and no message for the old sends"
    );
}

/// Account replacement under the same generation, with a resolving
/// answer to the old fetch: both original sends stop with the
/// stale-connection error, the mapping from that answer is never
/// learned, and neither old send issues another IQ or message. A
/// genuinely new public send under the replacement account then
/// resolves and learns the mapping correctly.
#[tokio::test]
async fn lid_sends_stop_on_account_replacement_without_learning() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;

    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_ACCT_1");
    let leader_query = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "LID_ACCT_2");
    wait_for_lid_joiner(&client).await;

    let other_pn: Jid = "13025550109@s.whatsapp.net".parse().unwrap();
    let other_lid: Jid = "100000000000109@lid".parse().unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(other_pn)))
        .await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(other_lid)))
        .await;
    client
        .update_device_list(wacore::store::traits::DeviceListRecord {
            user: Arc::from("13025550109"),
            devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        })
        .await
        .unwrap();

    crate::test_utils::answer_iq(
        &client,
        &leader_query,
        &lid_answer(&leader_query, &peer_pn, Some(PEER_LID)),
    )
    .await;

    let first = finish_send(send1).await;
    let second = finish_send(send2).await;
    assert!(
        matches!(
            first,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "leader must stop on the replaced account, got {first:?}"
    );
    assert!(
        matches!(
            second,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "joiner must stop on the replaced account, got {second:?}"
    );
    assert_eq!(
        client.lid_pn_cache.get_current_lid(&peer_pn.user).await,
        None,
        "the resolving old answer must not be learned"
    );
    assert_eq!(
        transport.sent_count(),
        1,
        "no replacement IQ and no message for either old caller"
    );

    // A genuinely new send under the replacement account proceeds under
    // its own fresh scope, learns the mapping, and succeeds.
    let peer_lid: Jid = format!("{PEER_LID}@lid").parse().unwrap();
    crate::test_utils::seed_peer_session(&client, &peer_lid).await;
    let index = transport.sent_count();
    let send3 = spawn_public_send(&client, peer_pn.clone(), "LID_ACCT_NEW");
    let fresh_query = request_id_of(&transport, index).await;
    crate::test_utils::answer_iq(
        &client,
        &fresh_query,
        &lid_answer(&fresh_query, &peer_pn, Some(PEER_LID)),
    )
    .await;
    let third = finish_send(send3).await;
    assert!(third.is_ok(), "fresh send must succeed: {third:?}");
    assert_eq!(
        client
            .lid_pn_cache
            .get_current_lid(&peer_pn.user)
            .await
            .as_deref(),
        Some(PEER_LID),
        "the fresh send learns the mapping under its own scope"
    );
    assert_eq!(count_lid_queries(&transport).await, 2);
}

/// Retirement by generation move, with and without the old connection
/// signal firing first: a resolving answer that arrives after the move
/// is never learned, both original sends stop stale, and neither
/// issues a replacement IQ or a message.
#[tokio::test]
async fn lid_sends_stop_on_generation_retirement_without_learning() {
    for reset_signal in [false, true] {
        let (client, transport, peer_pn) = pn_recipient_client(true).await;

        let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_RETIRE_1");
        let leader_query = request_id_of(&transport, 0).await;
        let send2 = spawn_public_send(&client, peer_pn.clone(), "LID_RETIRE_2");
        wait_for_lid_joiner(&client).await;

        if reset_signal {
            client.notify_connection_shutdown();
        }
        client
            .connection_generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);

        crate::test_utils::answer_iq(
            &client,
            &leader_query,
            &lid_answer(&leader_query, &peer_pn, Some(PEER_LID)),
        )
        .await;

        let first = finish_send(send1).await;
        let second = finish_send(send2).await;
        assert!(
            matches!(
                first,
                Err(SendError::Client(ClientError::StaleConnectionGeneration))
            ),
            "reset_signal={reset_signal}: leader must stop stale, got {first:?}"
        );
        assert!(
            matches!(
                second,
                Err(SendError::Client(ClientError::StaleConnectionGeneration))
            ),
            "reset_signal={reset_signal}: joiner must stop stale, got {second:?}"
        );
        assert_eq!(
            client.lid_pn_cache.get_current_lid(&peer_pn.user).await,
            None,
            "reset_signal={reset_signal}: the retiring answer must not be learned"
        );
        assert_eq!(
            transport.sent_count(),
            1,
            "reset_signal={reset_signal}: no replacement IQ and no message"
        );
    }
}

/// A resolving answer shared through the flight reaches both sends:
/// on a migrated account both stanzas go out on the LID wire address.
#[tokio::test]
async fn concurrent_public_sends_share_resolving_lookup_to_lid_wire() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLidMigrated(true))
        .await;
    let peer_lid: Jid = format!("{PEER_LID}@lid").parse().unwrap();
    crate::test_utils::seed_peer_session(&client, &peer_lid).await;

    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_WIRE_1");
    let request_id = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "LID_WIRE_2");
    wait_for_lid_joiner(&client).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_answer(&request_id, &peer_pn, Some(PEER_LID)),
    )
    .await;

    let first = finish_send(send1).await;
    let second = finish_send(send2).await;
    assert!(first.is_ok(), "leader send must succeed: {first:?}");
    assert!(second.is_ok(), "joined send must succeed: {second:?}");
    assert_eq!(count_lid_queries(&transport).await, 1);
    assert_eq!(message_to(&transport, "LID_WIRE_1").await, peer_lid);
    assert_eq!(message_to(&transport, "LID_WIRE_2").await, peer_lid);
}

/// Steady state after bursts: two overlapping pairs drain the flight
/// map completely, and the second burst reuses the same table instead
/// of growing retained state again.
#[tokio::test]
async fn lid_flight_map_returns_to_steady_state_after_two_bursts() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;
    let registry = Arc::clone(client.adv_bootstrap());

    let mut capacities = Vec::new();
    let mut retained = Vec::new();
    for burst in ["A", "B"] {
        let index = transport.sent_count();
        let send1 = spawn_public_send(&client, peer_pn.clone(), &format!("LID_RETAIN_{burst}1"));
        let request_id = request_id_of(&transport, index).await;
        let send2 = spawn_public_send(&client, peer_pn.clone(), &format!("LID_RETAIN_{burst}2"));
        wait_for_lid_joiner(&client).await;
        crate::test_utils::answer_iq(
            &client,
            &request_id,
            &lid_answer(&request_id, &peer_pn, None),
        )
        .await;
        assert!(finish_send(send1).await.is_ok());
        assert!(finish_send(send2).await.is_ok());

        let capacity = {
            let flights = registry.lid_flights.lock().unwrap();
            assert!(
                flights.is_empty(),
                "burst {burst} must drain the flight map"
            );
            flights.capacity()
        };
        capacities.push(capacity);
        retained.push(registry.retained_bytes());
    }
    assert_eq!(
        capacities[0], capacities[1],
        "second burst reuses the drained table at the same capacity"
    );
    assert_eq!(
        retained[0], retained[1],
        "retained registry bytes are steady after two bursts"
    );
}
