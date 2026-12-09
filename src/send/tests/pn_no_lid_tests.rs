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
    assert_eq!(query.await.expect("query task"), ColdLidOutcome::Resolved);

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
        query.await.expect("query task"),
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
    assert_eq!(query.await.expect("query task"), ColdLidOutcome::Failed);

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
    assert_eq!(query.await.expect("query task"), ColdLidOutcome::Failed);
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
