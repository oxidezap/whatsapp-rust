use super::*;
use crate::lid_pn_cache::LearningSource;
use crate::test_utils::{
    create_test_client, create_test_client_with_ab_props_fetch, node_to_owned_ref,
};
use wacore::iq::abprops::web;
use wacore::types::events::ChannelEventHandler;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Jid, Node};

const LID: &str = "100000000000001";
const OTHER_LID: &str = "100000000000002";
const PN: &str = "15550000001";

fn offer(from: Jid, creator: Jid, pn: Option<Jid>, username: Option<&str>, offline: bool) -> Node {
    let mut action = NodeBuilder::new("offer")
        .attr("call-id", "CALL-IDENTITY-TEST")
        .attr("call-creator", creator);
    if let Some(pn) = pn {
        action = action.attr("caller_pn", pn);
    }
    if let Some(username) = username {
        action = action.attr("username", username);
    }
    let mut stanza = NodeBuilder::new("call")
        .attr("from", from)
        .attr("id", "STANZA-IDENTITY-TEST")
        .attr("t", "1766847151")
        .children([action.build()]);
    if offline {
        // A replay that sat a minute in the offline queue, so it is stale and never rings.
        stanza = stanza.attr("offline", "1").attr("e", "60");
    }
    stanza.build()
}

async fn deliver(client: &Arc<Client>, node: &Node) -> Vec<Arc<Event>> {
    let (handler, events) = ChannelEventHandler::new();
    let subscription = client.subscribe_handler(handler);
    let mut cancelled = false;
    assert!(
        CallHandler
            .handle(client.clone(), node_to_owned_ref(node), &mut cancelled)
            .await
    );
    assert!(
        !cancelled,
        "identity learning must not suppress the router ACK"
    );
    let result = std::iter::from_fn(|| events.try_recv().ok()).collect();
    drop(subscription);
    result
}

async fn assert_learned(client: &Client, lid: &str, pn: &str) {
    let entry = client
        .get_lid_pn_entry(&Jid::lid(lid))
        .await
        .unwrap()
        .expect("caller_pn must seed the incoming peer's LID");
    assert_eq!(&*entry.phone_number, pn);
    assert_eq!(entry.learning_source, LearningSource::Other);
    assert_eq!(
        client.lid_pn_cache.get_current_lid(pn).await.as_deref(),
        Some(lid)
    );
}

async fn assert_persisted(client: &Client, lid: &str, pn: &str) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Ok(Some(entry)) = client
                .persistence_manager
                .backend()
                .get_lid_mapping(lid)
                .await
            {
                assert_eq!(entry.phone_number, pn);
                assert_eq!(entry.learning_source, "other");
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("online call mapping must reach persistent storage");
}

#[tokio::test]
async fn offer_learns_device_jids_and_persists_without_prior_message() {
    let client = create_test_client().await;
    let node = offer(
        Jid::lid(LID).with_device(2),
        Jid::lid(LID),
        Some(Jid::pn(PN).with_device(3)),
        None,
        false,
    );
    let events = deliver(&client, &node).await;
    assert_eq!(events.len(), 1);
    assert!(matches!(&*events[0], Event::IncomingCall(_)));
    assert_learned(&client, LID, PN).await;
    assert_persisted(&client, LID, PN).await;
}

#[tokio::test]
async fn offer_maps_from_instead_of_a_different_call_creator() {
    let client = create_test_client().await;
    deliver(
        &client,
        &offer(
            Jid::lid(LID),
            Jid::lid(OTHER_LID),
            Some(Jid::pn(PN)),
            None,
            true,
        ),
    )
    .await;
    assert_learned(&client, LID, PN).await;
    assert!(
        client
            .get_lid_pn_entry(&Jid::lid(OTHER_LID))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn offline_offer_learns_without_ringing_and_live_replay_persists() {
    let client = create_test_client().await;
    let events = deliver(
        &client,
        &offer(Jid::lid(LID), Jid::lid(LID), Some(Jid::pn(PN)), None, true),
    )
    .await;
    assert_eq!(events.len(), 1);
    assert!(matches!(&*events[0], Event::MissedCall(_)));
    assert_learned(&client, LID, PN).await;
    assert!(
        client
            .persistence_manager
            .backend()
            .get_lid_mapping(LID)
            .await
            .unwrap()
            .is_none()
    );
    deliver(
        &client,
        &offer(Jid::lid(LID), Jid::lid(LID), Some(Jid::pn(PN)), None, false),
    )
    .await;
    assert_persisted(&client, LID, PN).await;
}

#[tokio::test]
async fn offer_accepts_hosted_identity_families() {
    let client = create_test_client().await;
    deliver(
        &client,
        &offer(
            Jid::new(LID, Server::HostedLid).with_device(99),
            Jid::lid(LID),
            Some(Jid::new(PN, Server::Hosted).with_device(99)),
            None,
            true,
        ),
    )
    .await;
    assert_learned(&client, LID, PN).await;
}

#[tokio::test]
async fn offer_ignores_missing_or_non_phone_identity_and_non_lid_sender() {
    for (from, pn) in [
        (Jid::lid(LID), None),
        (Jid::lid(LID), Some(Jid::lid(OTHER_LID))),
        (Jid::lid(LID), Some(Jid::group("100-200"))),
        (Jid::pn(PN), Some(Jid::pn(PN))),
        (Jid::new("GROUP-CALL", Server::Call), Some(Jid::pn(PN))),
    ] {
        let client = create_test_client().await;
        let events = deliver(&client, &offer(from, Jid::lid(LID), pn, None, true)).await;
        assert_eq!(events.len(), 1);
        assert!(
            client
                .get_lid_pn_entry(&Jid::lid(LID))
                .await
                .unwrap()
                .is_none()
        );
        assert!(client.lid_pn_cache.get_current_lid(PN).await.is_none());
    }
}

#[tokio::test]
async fn offer_preserves_a_known_conflicting_mapping() {
    let client = create_test_client().await;
    let known_pn = "15550000002";
    client
        .add_lid_pn_mapping(LID, known_pn, LearningSource::Usync)
        .await
        .unwrap();
    deliver(
        &client,
        &offer(Jid::lid(LID), Jid::lid(LID), Some(Jid::pn(PN)), None, true),
    )
    .await;
    let entry = client
        .get_lid_pn_entry(&Jid::lid(LID))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&*entry.phone_number, known_pn);
    assert_eq!(entry.learning_source, LearningSource::Usync);
    assert!(client.lid_pn_cache.get_current_lid(PN).await.is_none());
    assert_eq!(
        client
            .persistence_manager
            .backend()
            .get_lid_mapping(LID)
            .await
            .unwrap()
            .unwrap()
            .phone_number,
        known_pn
    );
}

#[tokio::test]
async fn offer_respects_username_privacy_flags_from_server_props() {
    for (display, privacy, username, should_learn) in [
        (true, true, Some("sample_user"), false),
        (false, false, Some("sample_user"), true),
        (true, true, Some(""), true),
        (true, true, None, true),
        (false, true, Some("sample_user"), true),
        (true, false, Some("sample_user"), true),
    ] {
        let client = create_test_client().await;
        // No watch() here: production must retain both server flags itself.
        client
            .ab_props
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [
                    (
                        web::USERNAME_CONTACT_DISPLAY.code,
                        if display { "1" } else { "0" }.into(),
                    ),
                    (
                        web::ENABLE_CALLING_PHONE_NUMBER_PRIVACY.code,
                        if privacy { "1" } else { "0" }.into(),
                    ),
                ]
                .into_iter(),
            )
            .await;
        let events = deliver(
            &client,
            &offer(
                Jid::lid(LID),
                Jid::lid(LID),
                Some(Jid::pn(PN)),
                username,
                true,
            ),
        )
        .await;
        assert_eq!(
            events.len(),
            1,
            "privacy gating must not drop the call event"
        );
        let entry = client.get_lid_pn_entry(&Jid::lid(LID)).await.unwrap();
        assert_eq!(
            entry.is_some(),
            should_learn,
            "display={display}, privacy={privacy}, username={username:?}"
        );
    }

    let client = create_test_client().await;
    deliver(
        &client,
        &offer(
            Jid::lid(LID),
            Jid::lid(LID),
            Some(Jid::pn(PN)),
            Some("sample_user"),
            true,
        ),
    )
    .await;
    assert!(
        !client.ab_props.is_seeded(),
        "this case models queued offers arriving before the initial props fetch"
    );
    assert!(
        client
            .get_lid_pn_entry(&Jid::lid(LID))
            .await
            .unwrap()
            .is_none(),
        "an unknown privacy gate must not expose the offered phone number"
    );

    let client = create_test_client_with_ab_props_fetch(false).await;
    deliver(
        &client,
        &offer(
            Jid::lid(LID),
            Jid::lid(LID),
            Some(Jid::pn(PN)),
            Some("sample_user"),
            true,
        ),
    )
    .await;
    assert!(!client.ab_props.is_seeded());
    assert_learned(&client, LID, PN).await;
}

#[tokio::test]
async fn reconnect_and_disabled_fetch_respect_cached_privacy() {
    let client = create_test_client().await;
    client
        .ab_props
        .apply_props(
            wacore::store::ab_props::PropsUpdate::Full,
            [
                (web::USERNAME_CONTACT_DISPLAY.code, "1".into()),
                (web::ENABLE_CALLING_PHONE_NUMBER_PRIVACY.code, "1".into()),
            ]
            .into_iter(),
        )
        .await;
    client.set_ab_props_fetch(false);
    deliver(
        &client,
        &offer(
            Jid::lid(LID),
            Jid::lid(LID),
            Some(Jid::pn(PN)),
            Some("user"),
            true,
        ),
    )
    .await;
    assert!(
        client
            .get_lid_pn_entry(&Jid::lid(LID))
            .await
            .unwrap()
            .is_none()
    );

    client.set_ab_props_fetch(true);
    client
        .ab_props
        .apply_props(
            wacore::store::ab_props::PropsUpdate::Full,
            [
                (web::USERNAME_CONTACT_DISPLAY.code, "0".into()),
                (web::ENABLE_CALLING_PHONE_NUMBER_PRIVACY.code, "0".into()),
            ]
            .into_iter(),
        )
        .await;
    client.ab_props.begin_generation(1).await;
    let privacy = client.ab_props.snapshot().await;
    assert!(privacy.is_seeded());
    assert!(!privacy.applied_in_generation());
    assert!(!privacy.is_enabled(web::ENABLE_CALLING_PHONE_NUMBER_PRIVACY));
    deliver(
        &client,
        &offer(
            Jid::lid(LID),
            Jid::lid(LID),
            Some(Jid::pn(PN)),
            Some("user"),
            true,
        ),
    )
    .await;
    assert!(
        client
            .get_lid_pn_entry(&Jid::lid(LID))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        client
            .ab_props
            .apply_props_for_generation(
                1,
                client.ab_props.interest_revision(),
                wacore::store::ab_props::PropsUpdate::Delta,
                std::iter::empty()
            )
            .await
            .is_some()
    );
    deliver(
        &client,
        &offer(
            Jid::lid(LID),
            Jid::lid(LID),
            Some(Jid::pn(PN)),
            Some("user"),
            true,
        ),
    )
    .await;
    assert_learned(&client, LID, PN).await;
}

#[tokio::test]
async fn terminate_cancels_an_offer_waiting_on_identity() {
    terminate_during_learning(false).await;
}

#[tokio::test]
async fn terminate_cancels_a_voice_chat_waiting_on_identity() {
    terminate_during_learning(true).await;
}

fn identity_offer(reason: Option<&str>) -> Arc<OwnedNodeRef> {
    identity_offer_for(reason, "STANZA-IDENTITY-TEST")
}

fn identity_offer_for(reason: Option<&str>, id: &str) -> Arc<OwnedNodeRef> {
    let mut action = NodeBuilder::new("offer")
        .attr("call-id", "CALL-IDENTITY-TEST")
        .attr("call-creator", Jid::lid(LID))
        .attr("caller_pn", Jid::pn(PN));
    if let Some(reason) = reason {
        action = action
            .attr("lightweight", "1")
            .attr("group-jid", Jid::new("123", Server::Group));
        action = if reason == "invite" {
            action.children([NodeBuilder::new("group_info")
                .attr("transaction-id", "7")
                .attr("media", "audio")
                .attr("connected-limit", "8")
                .attr("joinable", "1")
                .build()])
        } else {
            action
                .attr("joinable", "0")
                .children([NodeBuilder::new("silence").attr("reason", reason).build()])
        };
    }
    node_to_owned_ref(
        &NodeBuilder::new("call")
            .attr("from", Jid::lid(LID))
            .attr("id", id)
            .attr("t", "1766847151")
            .children([action.build()])
            .build(),
    )
}

fn identity_terminate() -> Node {
    NodeBuilder::new("call")
        .attr("from", Jid::lid(LID))
        .attr("id", "STANZA-IDENTITY-TERMINATE")
        .attr("t", "1766847152")
        .children([NodeBuilder::new("terminate")
            .attr("call-id", "CALL-IDENTITY-TEST")
            .attr("call-creator", Jid::lid(LID))
            .attr("reason", "timeout")
            .build()])
        .build()
}

#[cfg(not(feature = "voip-control"))]
#[tokio::test]
async fn overlapping_signal_offers_dispatch_once_per_delivery() {
    for (first, second, second_id, terminate, expected) in [
        ("vc_init", "vc_init", "A", false, vec!["vc_init"]),
        ("vc_wave", "vc_wave", "A", false, vec!["vc_wave"]),
        ("invite", "invite", "A", false, vec!["invite"]),
        ("vc_init", "vc_wave", "A", false, vec!["vc_init", "vc_wave"]),
        ("vc_wave", "vc_wave", "B", false, vec!["vc_wave", "vc_wave"]),
        ("vc_init", "vc_wave", "B", true, vec!["vc_wave"]),
        ("vc_wave", "vc_wave", "A", true, vec!["vc_wave"]),
        ("vc_wave", "invite", "A", false, vec!["vc_wave", "invite"]),
        ("invite", "vc_wave", "A", false, vec!["invite", "vc_wave"]),
    ] {
        let client = create_test_client().await;
        let (handler, events) = ChannelEventHandler::new();
        let _subscription = client.subscribe_handler(handler);
        let guard = client.lid_pn_cache.lock_mutation().await;
        let mut first_ack = false;
        let mut second_ack = false;
        let mut one = Box::pin(CallHandler.handle(
            client.clone(),
            identity_offer_for(Some(first), "A"),
            &mut first_ack,
        ));
        assert!(futures::poll!(one.as_mut()).is_pending());
        if terminate {
            deliver(&client, &identity_terminate()).await;
            assert!(
                matches!(events.try_recv().as_deref(), Ok(Event::IncomingCall(call)) if matches!(call.action, CallAction::Terminate { .. }))
            );
        }
        let mut two = Box::pin(CallHandler.handle(
            client.clone(),
            identity_offer_for(Some(second), second_id),
            &mut second_ack,
        ));
        assert!(futures::poll!(two.as_mut()).is_pending());
        drop(guard);
        assert!(one.await && two.await);
        assert!(!first_ack && !second_ack);
        let delivered: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
            .map(|event| {
                let Event::IncomingCall(call) = &*event else {
                    panic!("expected an offer")
                };
                if call.is_voice_chat_announcement() {
                    call.silence_reason.clone().unwrap()
                } else {
                    "invite".to_owned()
                }
            })
            .collect();
        assert_eq!(
            delivered, expected,
            "{first} then {second} ({second_id}), terminate={terminate}"
        );
        assert_eq!(client.pending_call_offers.len(), 0);
    }
}

#[tokio::test]
async fn cancelling_an_overlapping_wave_preserves_the_initial_announcement() {
    let client = create_test_client().await;
    let (handler, events) = ChannelEventHandler::new();
    let _subscription = client.subscribe_handler(handler);
    let guard = client.lid_pn_cache.lock_mutation().await;
    let mut init_ack = false;
    let mut wave_ack = false;
    let mut init = Box::pin(CallHandler.handle(
        client.clone(),
        identity_offer(Some("vc_init")),
        &mut init_ack,
    ));
    let mut wave = Box::pin(CallHandler.handle(
        client.clone(),
        identity_offer(Some("vc_wave")),
        &mut wave_ack,
    ));
    assert!(futures::poll!(init.as_mut()).is_pending());
    assert!(futures::poll!(wave.as_mut()).is_pending());
    drop(wave);
    drop(guard);
    assert!(init.await);
    assert!(
        matches!(events.try_recv().as_deref(), Ok(Event::IncomingCall(call)) if call.silence_reason.as_deref() == Some("vc_init"))
    );
    assert!(events.try_recv().is_err());
    assert_eq!(client.memory_report().await.pending_call_offers, 0);
}

async fn terminate_during_learning(announcement: bool) {
    let client = create_test_client().await;
    let (handler, events) = ChannelEventHandler::new();
    let _subscription = client.subscribe_handler(handler);
    let guard = client.lid_pn_cache.lock_mutation().await;
    let node = identity_offer(announcement.then_some("vc_init"));
    let mut cancelled = false;
    let mut handling = Box::pin(CallHandler.handle(client.clone(), node, &mut cancelled));
    assert!(futures::poll!(handling.as_mut()).is_pending());
    assert_eq!(
        client.memory_report().await.pending_call_offers,
        u64::from(!announcement || !cfg!(feature = "voip-control"))
    );

    let terminate = identity_terminate();
    deliver(&client, &terminate).await;
    assert!(
        events.try_recv().is_ok(),
        "terminate must reach subscribers"
    );
    while events.try_recv().is_ok() {}
    drop(guard);
    assert!(handling.await);
    assert!(
        events.try_recv().is_err(),
        "terminated offer must not ring after identity learning resumes"
    );
    assert_eq!(client.memory_report().await.pending_call_offers, 0);
}

#[tokio::test]
async fn rejected_stanzas_do_not_cancel_an_offer_waiting_on_identity() {
    let client = create_test_client().await;
    let (handler, events) = ChannelEventHandler::new();
    let _subscription = client.subscribe_handler(handler);
    let guard = client.lid_pn_cache.lock_mutation().await;
    let node = node_to_owned_ref(&offer(
        Jid::lid(LID),
        Jid::lid(LID),
        Some(Jid::pn(PN)),
        None,
        false,
    ));
    let mut cancelled = false;
    let mut handling = Box::pin(CallHandler.handle(client.clone(), node, &mut cancelled));
    assert!(futures::poll!(handling.as_mut()).is_pending());
    assert_eq!(client.memory_report().await.pending_call_offers, 1);

    // A terminate the parser refuses (no call-creator) and an offer redelivery without its
    // timestamp both name the pending call id. Neither may cancel the offer in flight.
    let malformed_terminate = NodeBuilder::new("call")
        .attr("from", Jid::lid(OTHER_LID))
        .attr("id", "STANZA-MALFORMED-TERMINATE")
        .attr("t", "1766847152")
        .children([NodeBuilder::new("terminate")
            .attr("call-id", "CALL-IDENTITY-TEST")
            .attr("reason", "timeout")
            .build()])
        .build();
    let malformed_redelivery = NodeBuilder::new("call")
        .attr("from", Jid::lid(LID))
        .attr("id", "STANZA-MALFORMED-OFFER")
        .children([NodeBuilder::new("offer")
            .attr("call-id", "CALL-IDENTITY-TEST")
            .attr("call-creator", Jid::lid(LID))
            .build()])
        .build();
    for node in [malformed_terminate, malformed_redelivery] {
        let mut cancelled = false;
        assert!(
            CallHandler
                .handle(client.clone(), node_to_owned_ref(&node), &mut cancelled)
                .await
        );
    }
    assert_eq!(client.memory_report().await.pending_call_offers, 1);
    drop(guard);
    assert!(handling.await);
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(&*event, Event::IncomingCall(_))),
        "the valid offer must still ring"
    );
}

#[tokio::test]
async fn non_offer_does_not_learn_an_unmodeled_caller_pn() {
    let client = create_test_client().await;
    let node = NodeBuilder::new("call")
        .attr("from", Jid::lid(LID))
        .attr("id", "STANZA-NON-OFFER")
        .attr("t", "1766847151")
        .children([NodeBuilder::new("terminate")
            .attr("call-creator", Jid::lid(LID))
            .attr("call-id", "CALL-NON-OFFER")
            .attr("reason", "timeout")
            .attr("caller_pn", Jid::pn(PN))
            .build()])
        .build();
    deliver(&client, &node).await;
    assert!(
        client
            .get_lid_pn_entry(&Jid::lid(LID))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn identity_is_available_inside_the_call_event_callback() {
    use futures::FutureExt;
    use wacore::types::events::EventHandler;

    struct CheckAtDispatch(std::sync::Weak<Client>);
    impl EventHandler for CheckAtDispatch {
        fn handle_event(&self, event: Arc<Event>) {
            if matches!(&*event, Event::MissedCall(_)) {
                let client = self.0.upgrade().unwrap();
                // Offline delivery has no background writer. Poll the cache once,
                // without blocking this synchronous callback or its runtime.
                let entry = client
                    .lid_pn_cache
                    .get_entry_by_lid(LID)
                    .now_or_never()
                    .flatten();
                assert_eq!(
                    entry.as_ref().map(|entry| &*entry.phone_number),
                    Some(PN),
                    "call identity must be visible before event dispatch"
                );
            }
        }
    }

    let client = create_test_client().await;
    let _subscription =
        client.subscribe_handler(Arc::new(CheckAtDispatch(Arc::downgrade(&client))));
    let events = deliver(
        &client,
        &offer(Jid::lid(LID), Jid::lid(LID), Some(Jid::pn(PN)), None, true),
    )
    .await;
    assert_eq!(events.len(), 1);
    assert!(matches!(&*events[0], Event::MissedCall(_)));
}

#[tokio::test]
async fn session_migration_finishes_before_offer_event_dispatch() {
    use futures::FutureExt;
    use wacore::libsignal::protocol::SessionRecord;
    use wacore::types::events::EventHandler;
    use wacore::types::jid::JidExt;

    struct CheckMigrationAtDispatch {
        client: std::sync::Weak<Client>,
        pn_addr: wacore::libsignal::protocol::ProtocolAddress,
        lid_addr: wacore::libsignal::protocol::ProtocolAddress,
    }

    impl EventHandler for CheckMigrationAtDispatch {
        fn handle_event(&self, event: Arc<Event>) {
            if matches!(&*event, Event::IncomingCall(_)) {
                let client = self.client.upgrade().unwrap();
                let backend = client.persistence_manager.backend();
                let pn = client
                    .signal_cache
                    .get_session(&self.pn_addr, backend.as_ref())
                    .now_or_never()
                    .expect("cached session lookup should not block event dispatch")
                    .unwrap();
                let lid = client
                    .signal_cache
                    .get_session(&self.lid_addr, backend.as_ref())
                    .now_or_never()
                    .expect("cached session lookup should not block event dispatch")
                    .unwrap();
                assert!(pn.is_none(), "PN session must be migrated before dispatch");
                assert!(lid.is_some(), "LID session must be ready before dispatch");
            }
        }
    }

    let client = create_test_client().await;
    let pn_addr = Jid::pn_device(PN.to_string(), 0).to_protocol_address();
    let lid_addr = Jid::lid_device(LID.to_string(), 0).to_protocol_address();
    let state =
        SessionRecord::deserialize(&crate::test_utils::synthetic_serialized_session(123, None))
            .unwrap();
    client.signal_cache.put_session(&pn_addr, state).await;
    let backend = client.persistence_manager.backend();
    client.signal_cache.flush(backend.as_ref()).await.unwrap();

    let _subscription = client.subscribe_handler(Arc::new(CheckMigrationAtDispatch {
        client: Arc::downgrade(&client),
        pn_addr,
        lid_addr,
    }));
    let events = deliver(
        &client,
        &offer(Jid::lid(LID), Jid::lid(LID), Some(Jid::pn(PN)), None, false),
    )
    .await;
    assert!(matches!(&*events[0], Event::IncomingCall(_)));
}
