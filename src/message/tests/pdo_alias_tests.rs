use super::*;
use wacore::types::events::ChannelEventHandler;
use wacore::types::message::MessageSource;
use waproto::protobuf::Message as _;

const ID: &str = "SYNTHETIC_PDO_ALIAS";
const PN: &str = "15550001001@s.whatsapp.net";
const LID: &str = "777000000000101@lid";
const OWN: &str = "15550001002@s.whatsapp.net";

#[test]
fn pdo_alias_fingerprint_avoids_geometric_growth_for_quoted_replies() {
    let mut message = wa::Message::default();
    let mut quoted = wa::Message::default();
    quoted.conversation = Some("q".repeat(2500));
    let mut context = wa::ContextInfo::default();
    context.quoted_message = waproto::protobuf::MessageField::some(quoted);
    let mut text = wa::message::ExtendedTextMessage::default();
    text.text = Some("r".repeat(2000));
    text.context_info = waproto::protobuf::MessageField::some(context);
    message.extended_text_message = waproto::protobuf::MessageField::some(text);
    let encoded = waproto::codec::message_to_vec(&message);
    let expected = MessageDispatch::fingerprint_encoded(&encoded, false);
    let max = crate::test_alloc::min_max_block(6000, || {
        let mut scratch = Vec::new();
        assert_eq!(
            MessageDispatch::fingerprint_into(&message, &mut scratch),
            expected
        );
    });
    assert!(max <= 6000, "fingerprinting requested a {max}-byte block");
}

#[test]
fn pdo_alias_fingerprint_reuses_scratch_without_message_sized_blocks() {
    let message = {
        let mut proto = wa::Message::default();
        proto.conversation = Some("x".repeat(8192));
        proto
    };
    let mut scratch = Vec::with_capacity(65536);
    let max = crate::test_alloc::min_max_block(1024, || {
        MessageDispatch::fingerprint_into(&message, &mut scratch)
    });
    assert!(
        max <= 1024,
        "fingerprint allocated a {max}-byte block for an 8192-byte body with a reused buffer"
    );
}

/// The gate keeps one claim per message identity for the whole TTL, and the
/// cache holds them inline in a single table, so the claim's size is what
/// the client's resident memory — and every doubling of that table — scales
/// with. The `client_receive` memory rows read that growth allocation
/// directly, which is why this is pinned rather than left to drift. The
/// slot it rides in is pinned beside the cache, in
/// `dispatch_gate_slot_stays_below_the_spelled_out_identity`.
/// Budget: rebaseline per [layout asserts](../../../agent_docs/testing.md).
#[test]
fn pdo_alias_claim_stays_small() {
    let size = size_of::<DispatchClaim>();
    assert!(
        size <= 48,
        "a dispatch claim grew to {size} bytes; the gate retains one per message identity"
    );
}

#[test]
fn pdo_alias_fingerprint_reuses_thread_scratch_without_message_sized_blocks() {
    let message = {
        let mut proto = wa::Message::default();
        proto.conversation = Some("x".repeat(8192));
        proto
    };
    let _ = MessageDispatch::fingerprint(&message);
    let max = crate::test_alloc::min_max_block(1024, || MessageDispatch::fingerprint(&message));
    assert!(
        max <= 1024,
        "fingerprint allocated a {max}-byte block for an 8192-byte body with a warm buffer"
    );
}

#[test]
fn pdo_alias_fingerprint_thread_scratch_does_not_retain_huge_buffers() {
    let big = {
        let mut proto = wa::Message::default();
        proto.conversation = Some("x".repeat(200_000));
        proto
    };
    let _ = MessageDispatch::fingerprint(&big);
    let capacity = FINGERPRINT_SCRATCH.with(|scratch| scratch.borrow().capacity());
    assert!(
        capacity <= 64 * 1024,
        "thread scratch retained {capacity} bytes after a huge message"
    );
    let small = {
        let mut proto = wa::Message::default();
        proto.conversation = Some("ok".into());
        proto
    };
    let _ = MessageDispatch::fingerprint(&small);
}

#[test]
fn pdo_alias_fingerprint_matches_wire_encoding() {
    use sha2::{Digest, Sha256};
    for message in [wa::Message::default(), {
        let mut proto = wa::Message::default();
        proto.conversation = Some("synthetic nested message".into());
        proto.location_message = waproto::protobuf::MessageField::some({
            let mut proto = wa::message::LocationMessage::default();
            proto.degrees_latitude = Some(1.5);
            proto.degrees_longitude = Some(-2.25);
            proto.jpeg_thumbnail = Some(vec![0x5A; 8192]);
            proto
        });
        proto
    }] {
        let wire = waproto::codec::message_to_vec(&message);
        let expected: [u8; 32] = Sha256::digest(&wire).into();
        let expected = MessageDispatch::truncate(expected);
        assert_eq!(
            MessageDispatch::fingerprint(&message),
            expected,
            "the retained digest must be the prefix of the wire digest"
        );
        let mut scratch = Vec::new();
        assert_eq!(
            MessageDispatch::fingerprint_into(&message, &mut scratch),
            expected
        );
    }
}

#[test]
fn pdo_alias_fingerprint_excludes_only_top_level_processed_skdm() {
    use sha2::{Digest, Sha256};
    let base = {
        let mut proto = wa::Message::default();
        proto.conversation = Some("synthetic body".into());
        proto
    };
    let skdm = {
        let mut proto = wa::message::SenderKeyDistributionMessage::default();
        proto.group_id = Some("120363000000000073@g.us".into());
        proto.axolotl_sender_key_distribution_message = Some(vec![0xAB; 64]);
        proto
    };
    let mut carrier = base.clone();
    carrier.sender_key_distribution_message = waproto::protobuf::MessageField::some(skdm.clone());
    let expected = MessageDispatch::fingerprint(&base);
    assert_eq!(MessageDispatch::fingerprint(&carrier), expected);
    carrier
        .sender_key_distribution_message
        .as_option_mut()
        .unwrap()
        .axolotl_sender_key_distribution_message = Some(vec![0xCD; 64]);
    assert_eq!(
        MessageDispatch::fingerprint(&carrier),
        expected,
        "a changed distribution is still not new user content"
    );
    let wire = waproto::codec::message_to_vec(&carrier);
    assert_ne!(
        MessageDispatch::truncate(Sha256::digest(&wire).into()),
        expected
    );
    assert!(
        carrier.sender_key_distribution_message.is_set(),
        "fingerprinting must not mutate the event"
    );

    carrier.fast_ratchet_key_sender_key_distribution_message =
        waproto::protobuf::MessageField::some(skdm.clone());
    assert_ne!(
        MessageDispatch::fingerprint(&carrier),
        expected,
        "legacy fast-ratchet equivalence is unproven"
    );
    let mut inner_without_skdm = carrier.clone();
    inner_without_skdm.sender_key_distribution_message.take();
    let nested_without_skdm = {
        let mut proto = wa::Message::default();
        proto.ephemeral_message = waproto::protobuf::MessageField::some({
            let mut proto = wa::message::FutureProofMessage::default();
            proto.message = waproto::protobuf::MessageField::some(inner_without_skdm);
            proto
        });
        proto
    };
    let nested = {
        let mut proto = wa::Message::default();
        proto.ephemeral_message = waproto::protobuf::MessageField::some({
            let mut proto = wa::message::FutureProofMessage::default();
            proto.message = waproto::protobuf::MessageField::some(carrier);
            proto
        });
        proto
    };
    assert_ne!(
        MessageDispatch::fingerprint(&nested),
        MessageDispatch::fingerprint(&nested_without_skdm),
        "otherwise identical wrappers must retain the inner SKDM difference"
    );

    // Unknown fields and a field-2 value with the wrong wire type remain
    // part of the payload; only the known length-delimited SKDM is omitted.
    let mut wire = waproto::codec::message_to_vec(&base);
    wire.extend_from_slice(&[0xC0, 0x3E, 0x01]);
    // Test the encoded projection directly: the existing Message decoder
    // discards unknown fields, so a decode/re-encode is not this oracle.
    let unknown_expected = MessageDispatch::truncate(Sha256::digest(&wire).into());
    assert_ne!(unknown_expected, expected);
    let mut carrier = base;
    carrier.sender_key_distribution_message = waproto::protobuf::MessageField::some(skdm);
    let mut encoded = waproto::codec::message_to_vec(&carrier);
    encoded.extend_from_slice(&[0xC0, 0x3E, 0x01]);
    assert_eq!(
        MessageDispatch::fingerprint_encoded(&encoded, true),
        unknown_expected
    );
    encoded.extend_from_slice(&[0x10, 0x01]);
    wire.extend_from_slice(&[0x10, 0x01]);
    assert_eq!(
        MessageDispatch::fingerprint_encoded(&encoded, true),
        MessageDispatch::truncate(Sha256::digest(&wire).into())
    );
}

#[test]
fn pdo_alias_fingerprint_malformed_encoding_keeps_every_byte() {
    use sha2::{Digest, Sha256};
    for bytes in [&[0x12, 0xFF][..], &[0x0A, 0x04, 0x01], &[0x00]] {
        assert_eq!(
            MessageDispatch::fingerprint_encoded(bytes, true),
            MessageDispatch::truncate(Sha256::digest(bytes).into())
        );
    }
}

#[derive(Clone, Copy)]
enum Shape {
    Incoming,
    Outgoing,
    Group,
}

fn info(shape: Shape) -> Arc<MessageInfo> {
    let group = matches!(shape, Shape::Group);
    let outgoing = matches!(shape, Shape::Outgoing);
    Arc::new(MessageInfo {
        id: ID.into(),
        source: MessageSource {
            chat: if group {
                "120363000000000101@g.us"
            } else {
                LID
            }
            .parse()
            .unwrap(),
            sender: if outgoing { OWN } else { LID }.parse().unwrap(),
            sender_alt: Some(
                if outgoing { "777000000000102@lid" } else { PN }
                    .parse()
                    .unwrap(),
            ),
            recipient_alt: outgoing.then(|| PN.parse().unwrap()),
            is_from_me: outgoing,
            is_group: group,
            ..Default::default()
        },
        ..Default::default()
    })
}

/// What one client actually pays for the gate, end to end: the table it
/// keeps a claim in for the whole TTL, plus everything the claims retain
/// beside it. This is the quantity the `client_receive` memory rows read,
/// and the bound is the 128-byte slot of the identity-only gate this grew
/// out of — payload-aware dedup must not cost more resident memory than
/// the marker it replaced. Measured: 256 B/identity here, against 436 B
/// when the identity was spelled out in the key.
#[tokio::test]
async fn pdo_alias_gate_retains_no_more_than_the_identity_only_marker() {
    const IDENTITIES: u32 = 1000;
    let (client, _) = client().await;
    for index in 0..IDENTITIES {
        let info = Arc::new(MessageInfo {
            id: format!("MSGID{index:08}").into(),
            source: MessageSource {
                chat: LID.parse().unwrap(),
                sender: LID.parse().unwrap(),
                ..Default::default()
            },
            ..Default::default()
        });
        let mut publication = PublicationGuard::default();
        assert!(!client.admit_message_dispatch(
            &info,
            false,
            Some([index as u8; size_of::<DispatchFingerprint>()]),
            false,
            &mut publication
        ));
        publication.complete();
    }
    let retained = client.memory_report().await.dispatched_message_contents;
    assert_eq!(retained.entries, u64::from(IDENTITIES));
    // Totals, not a per-identity average: integer division truncates, so
    // an average could read 288 while the total already exceeds it.
    assert!(
        retained.bytes <= 288 * u64::from(IDENTITIES),
        "the dispatch gate retains {} B for {IDENTITIES} identities, more than \
         288 B per identity of the identity-only marker it replaced",
        retained.bytes
    );
}

fn response(info: &MessageInfo) -> wa::message::PeerDataOperationRequestResponseMessage {
    response_with_message(info, {
        let mut proto = wa::Message::default();
        proto.conversation = Some("alias payload".into());
        proto
    })
}

fn response_with_message(
    info: &MessageInfo,
    message: wa::Message,
) -> wa::message::PeerDataOperationRequestResponseMessage {
    let web = {
        let mut proto = wa::WebMessageInfo::default();
        proto.key = waproto::protobuf::MessageField::some({
            let mut proto = wa::MessageKey::default();
            proto.id = Some(info.id.to_string());
            proto.remote_jid = Some(if info.source.is_group {
                info.source.chat.to_string()
            } else {
                PN.into()
            });
            proto.participant = info.source.is_group.then(|| PN.into());
            proto.from_me = Some(info.source.is_from_me);
            proto
        });
        proto.message = waproto::protobuf::MessageField::some(message);
        proto
    };
    {
        let mut proto = wa::message::PeerDataOperationRequestResponseMessage::default();
        proto.peer_data_operation_result = vec![{
            let mut proto = wa::message::peer_data_operation_request_response_message::PeerDataOperationResult::default();
            proto.placeholder_message_resend_response = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::peer_data_operation_request_response_message::peer_data_operation_result::PlaceholderMessageResendResponse::default();
                proto.web_message_info_bytes = Some(web.encode_to_vec());
                proto
            });
            proto
        }];
        proto
    }
}

async fn retry(client: &Arc<Client>, info: &Arc<MessageInfo>) {
    retry_message(client, info, &{
        let mut proto = wa::Message::default();
        proto.conversation = Some("alias payload".into());
        proto
    })
    .await;
}

async fn retry_message(client: &Arc<Client>, info: &Arc<MessageInfo>, message: &wa::Message) {
    client
        .handle_decrypted_plaintext(
            "msg",
            MessageUtils::encode_and_pad(message),
            2,
            0,
            Default::default(),
            info,
        )
        .await
        .unwrap();
}

async fn client() -> (Arc<Client>, async_channel::Receiver<Arc<Event>>) {
    let client = crate::test_utils::create_test_client().await;
    client
        .persistence_manager
        .process_command(crate::store::commands::DeviceCommand::SetId(Some(
            OWN.parse().unwrap(),
        )))
        .await;
    let (handler, events) = ChannelEventHandler::new();
    client.core.event_bus.subscribe_handler(handler).detach();
    (client, events)
}

#[tokio::test]
async fn complete_publication_releases_owner_across_lookup_paths() {
    for (admit_pdo, complete_pdo) in [(false, false), (true, false), (false, true)] {
        let (client, _) = client().await;
        let ordinary = info(Shape::Incoming);
        let mut recovery = ordinary.clone();
        let source = &mut Arc::make_mut(&mut recovery).source;
        source.chat = PN.parse().unwrap();
        source.sender = source.chat.clone();
        source.sender_alt = None;
        let admitted = if admit_pdo { &recovery } else { &ordinary };
        let completed = if complete_pdo { &recovery } else { &ordinary };
        let fingerprint = [0x46; 16];
        let mut publication = PublicationGuard::default();
        assert!(!client.admit_message_dispatch(
            admitted,
            admit_pdo,
            Some(fingerprint),
            true,
            &mut publication,
        ));
        let owner = Arc::downgrade(&publication.owner());
        let admitted_key = Client::dispatch_key(admitted);
        let completed_key = Client::dispatch_key(completed);
        assert_eq!(admitted_key == completed_key, !admit_pdo && !complete_pdo);
        client.dispatched_messages.with_metadata(|cache| {
            if admitted_key != completed_key {
                assert!(cache.get_mut(&completed_key).is_none());
            }
            let claim = cache.get_mut(&admitted_key).unwrap();
            if complete_pdo {
                assert_eq!(claim.alias, Some(completed_key));
            } else if admit_pdo {
                assert_eq!(
                    completed.source.sender_alt.as_ref(),
                    Some(&admitted.source.chat)
                );
            }
        });
        assert!(owner.upgrade().is_some());
        client.complete_dispatch_publication(publication, [completed], complete_pdo);
        assert!(owner.upgrade().is_none());
        client.dispatched_messages.with_metadata(|cache| {
            let claim = cache.get_mut(&admitted_key).unwrap();
            assert_eq!(claim.payloads.len(), 1);
            assert!(matches!(
                claim.payloads[0].publication,
                CachedPublication::Complete
            ));
            assert!(claim.payloads[0].hook_committed);
        });
        let mut replay = PublicationGuard::default();
        assert!(client.admit_message_dispatch(
            admitted,
            true,
            Some(fingerprint),
            true,
            &mut replay,
        ));
        assert!(replay.owner.is_none());
    }
}

#[tokio::test]
async fn pdo_publication_committed_ordinary_part_keeps_distinct_recovery() {
    for alias in [false, true] {
        let (client, events) = client().await;
        let mut info = info(Shape::Incoming);
        if !alias {
            let source = &mut Arc::make_mut(&mut info).source;
            source.chat = PN.parse().unwrap();
            source.sender = source.chat.clone();
            source.sender_alt = None;
        }
        retry(&client, &info).await;
        let response = response_with_message(&info, {
            let mut proto = wa::Message::default();
            proto.conversation = Some("distinct PDO part".into());
            proto
        });
        client
            .handle_pdo_response(&response, &MessageInfo::default())
            .await;
        client
            .handle_pdo_response(&response, &MessageInfo::default())
            .await;
        assert_eq!(
            message_texts_for_id(&events, ID),
            ["alias payload", "distinct PDO part"]
        );
    }
}

#[tokio::test]
async fn pdo_publication_unresolved_distinct_part_is_not_suppressed() {
    let (client, events) = client().await;
    let info = info(Shape::Incoming);
    client
        .handle_pdo_response(&response(&info), &MessageInfo::default())
        .await;
    retry_message(&client, &info, &{
        let mut proto = wa::Message::default();
        proto.enc_reaction_message = waproto::protobuf::MessageField::some(Default::default());
        proto
    })
    .await;
    assert_eq!(
        message_events_for_id(&events, ID),
        (2, 1),
        "identity cannot prove an unresolved envelope is the PDO payload"
    );
}

#[tokio::test]
async fn pdo_publication_remembers_the_unmatched_ordinary_part() {
    struct Hook(std::sync::atomic::AtomicUsize);
    #[async_trait::async_trait]
    impl crate::types::durability_hook::InboundDurabilityHook for Hook {
        async fn on_messages(
            &self,
            _: Arc<Client>,
            _: &[wacore::types::events::InboundMessage],
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }
    for durable in [false, true] {
        let (client, events) = client().await;
        let hook = Arc::new(Hook(std::sync::atomic::AtomicUsize::new(0)));
        if durable {
            client
                .inbound_durability_hook
                .set(hook.clone())
                .ok()
                .unwrap();
        }
        let info = info(Shape::Incoming);
        client
            .handle_pdo_response(&response(&info), &MessageInfo::default())
            .await;
        let part = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("ordinary part B".into());
            proto
        };
        retry_message(&client, &info, &part).await;
        retry_message(&client, &Arc::new((*info).clone()), &part).await;
        assert_eq!(
            message_texts_for_id(&events, ID),
            ["alias payload", "ordinary part B"]
        );
        assert_eq!(hook.0.load(Ordering::Relaxed), usize::from(durable));
    }
}

async fn interrupted_publication(pdo: bool) {
    use futures::FutureExt as _;
    struct PanicHandler;
    impl EventHandler for PanicHandler {
        fn handle_event(&self, event: Arc<Event>) {
            assert!(event.as_messages().is_none(), "synthetic subscriber panic");
        }
    }
    let client = crate::test_utils::create_test_client().await;
    let panicking = client
        .core
        .event_bus
        .subscribe_handler(Arc::new(PanicHandler));
    let (handler, events) = ChannelEventHandler::new();
    client.core.event_bus.subscribe_handler(handler).detach();
    let info = info(Shape::Incoming);
    let response = response(&info);
    let interrupted = std::panic::AssertUnwindSafe(async {
        if pdo {
            client
                .handle_pdo_response(&response, &MessageInfo::default())
                .await;
        } else {
            retry(&client, &info).await;
        }
    })
    .catch_unwind()
    .await;
    assert!(interrupted.is_err());
    assert_eq!(message_events_for_id(&events, ID), (0, 0));
    assert!(panicking.unsubscribe());
    if pdo {
        client
            .handle_pdo_response(&response, &MessageInfo::default())
            .await;
    } else {
        retry(&client, &Arc::new((*info).clone())).await;
    }
    assert_eq!(
        message_events_for_id(&events, ID),
        (1, 1),
        "interrupted fan-out must not suppress delivery to the surviving subscriber"
    );
}

#[tokio::test]
async fn pdo_publication_panic_allows_recovery_redelivery() {
    interrupted_publication(true).await;
}

#[tokio::test]
async fn pdo_publication_panic_allows_ordinary_redelivery() {
    interrupted_publication(false).await;
}

#[tokio::test]
async fn pdo_publication_rollback_preserves_other_and_newer_owners() {
    let (client, _) = client().await;
    let info = info(Shape::Incoming);
    let a = MessageDispatch::fingerprint(&{
        let mut proto = wa::Message::default();
        proto.conversation = Some("A".into());
        proto
    });
    let b = MessageDispatch::fingerprint(&{
        let mut proto = wa::Message::default();
        proto.conversation = Some("B".into());
        proto
    });
    let mut interrupted = PublicationGuard::default();
    assert!(!client.admit_message_dispatch(&info, false, Some(a), false, &mut interrupted));
    assert!(!client.admit_message_dispatch(&info, true, Some(b), false, &mut interrupted));
    let mut newer = PublicationGuard::default();
    assert!(!client.admit_message_dispatch(&info, false, Some(a), false, &mut newer));
    newer.complete();
    drop(interrupted);
    let claim = client
        .dispatched_messages
        .get(&Client::dispatch_key(&info))
        .unwrap();
    assert!(
        claim.state(&a) == Some(MessageDispatch::Decrypted),
        "the later successful publisher owns A"
    );
    assert!(
        claim.state(&b).is_none(),
        "only the interrupted publisher owned B"
    );
}

#[tokio::test]
async fn pdo_publication_interrupted_admission_is_treated_as_absent() {
    let fingerprint = [0xA5; size_of::<DispatchFingerprint>()];
    let mut claim = DispatchClaim::default();
    let mut interrupted = PublicationGuard::default();
    assert!(!claim.admit(fingerprint, true, false, None, &mut interrupted));
    drop(interrupted);
    let mut live = PublicationGuard::default();
    assert!(
        !claim.admit(fingerprint, true, false, None, &mut live),
        "an interrupted PDO admission must not suppress redelivery"
    );
    live.complete();
    assert!(
        claim.state(&fingerprint).is_some(),
        "redelivery is admitted under the live guard"
    );

    let mut claim = DispatchClaim::default();
    let mut interrupted = PublicationGuard::default();
    assert!(!claim.admit(fingerprint, true, false, None, &mut interrupted));
    drop(interrupted);
    let mut live = PublicationGuard::default();
    assert!(
        !claim.admit(fingerprint, false, false, None, &mut live),
        "an interrupted recovery must not suppress the ordinary retry"
    );
    live.complete();
}

#[tokio::test]
async fn pdo_publication_pruned_empty_claim_still_resolves_alias() {
    let (client, _) = client().await;
    let lid = info(Shape::Incoming);
    let payload = {
        let mut proto = wa::Message::default();
        proto.conversation = Some("alias payload".into());
        proto
    };
    let fingerprint = MessageDispatch::fingerprint(&payload);
    let mut interrupted = PublicationGuard::default();
    assert!(!client.admit_message_dispatch(&lid, true, Some(fingerprint), false, &mut interrupted));
    drop(interrupted);
    let pn = Arc::new(MessageInfo {
        id: ID.into(),
        source: MessageSource {
            chat: PN.parse().unwrap(),
            sender: PN.parse().unwrap(),
            ..Default::default()
        },
        ..Default::default()
    });
    let mut recovery = PublicationGuard::default();
    assert!(!client.admit_message_dispatch(&pn, true, Some(fingerprint), false, &mut recovery));
    recovery.complete();
    let mut late = PublicationGuard::default();
    assert!(
        client.admit_message_dispatch(&lid, false, Some(fingerprint), false, &mut late),
        "a pruned empty claim must not block alias resolution to the completed recovery"
    );
}

#[tokio::test]
async fn pdo_publication_live_match_suppresses_and_rolled_back_match_delivers() {
    // Suppress while the owner is live, even in-flight: delivering instead
    // would re-enter a blocked callback on every overlap. The rollback
    // below proves the other half: once the owner drops without
    // completing, the same redelivery is admitted fresh.
    let fingerprint = [0x3C; size_of::<DispatchFingerprint>()];
    let mut claim = DispatchClaim::default();
    let mut first = PublicationGuard::default();
    assert!(!claim.admit(fingerprint, true, false, None, &mut first));
    let mut concurrent = PublicationGuard::default();
    assert!(
        claim.admit(fingerprint, true, false, None, &mut concurrent),
        "a live recovery suppresses the concurrent redelivery"
    );
    drop(first);
    let mut after_rollback = PublicationGuard::default();
    assert!(
        !claim.admit(fingerprint, true, false, None, &mut after_rollback),
        "a rolled-back recovery must not suppress the next redelivery"
    );
    after_rollback.complete();
    let mut late = PublicationGuard::default();
    assert!(
        claim.admit(fingerprint, true, false, None, &mut late),
        "a completed recovery suppresses the late redelivery"
    );

    let mut claim = DispatchClaim::default();
    let mut recovery = PublicationGuard::default();
    assert!(!claim.admit(fingerprint, true, false, None, &mut recovery));
    let mut retry = PublicationGuard::default();
    assert!(
        claim.admit(fingerprint, false, false, None, &mut retry),
        "a live recovery suppresses the concurrent retry"
    );
    drop(recovery);
    let mut after_rollback = PublicationGuard::default();
    assert!(
        !claim.admit(fingerprint, false, false, None, &mut after_rollback),
        "a rolled-back recovery must not suppress the next retry"
    );
}

#[tokio::test]
async fn pdo_publication_memory_report_counts_payloads_and_alias() {
    let (client, _) = client().await;
    let empty = client.memory_report().await.dispatched_message_contents;
    assert_eq!(empty.entries, 0);
    assert_eq!(empty.bytes, 0);
    let info = info(Shape::Incoming);
    let part = |text: &str| {
        let mut proto = wa::Message::default();
        proto.conversation = Some(text.into());
        proto
    };
    let mut first = PublicationGuard::default();
    assert!(!client.admit_message_dispatch(
        &info,
        false,
        Some(MessageDispatch::fingerprint(&part("one"))),
        false,
        &mut first,
    ));
    first.complete();
    let one = client.memory_report().await.dispatched_message_contents;
    assert_eq!(one.entries, 1);
    let mut second = PublicationGuard::default();
    assert!(!client.admit_message_dispatch(
        &info,
        false,
        Some(MessageDispatch::fingerprint(&part("two"))),
        false,
        &mut second,
    ));
    second.complete();
    let two = client.memory_report().await.dispatched_message_contents;
    assert_eq!(two.entries, 1, "same identity, one entry");
    assert!(
        two.bytes > one.bytes,
        "a second payload and token must add reported bytes"
    );
}

#[tokio::test]
async fn pdo_publication_payload_capacity_fails_open() {
    let (client, events) = client().await;
    let info = info(Shape::Incoming);
    let part = |index| {
        let mut proto = wa::Message::default();
        proto.conversation = Some(format!("part {index}"));
        proto
    };
    for index in 0..=MAX_DISPATCH_PAYLOADS {
        retry_message(&client, &info, &part(index)).await;
    }
    assert_eq!(
        message_events_for_id(&events, ID).0,
        MAX_DISPATCH_PAYLOADS + 1
    );
    assert_eq!(
        client
            .dispatched_messages
            .get(&Client::dispatch_key(&info))
            .unwrap()
            .payloads
            .len(),
        MAX_DISPATCH_PAYLOADS
    );
    retry_message(&client, &info, &part(0)).await;
    retry_message(&client, &info, &part(MAX_DISPATCH_PAYLOADS)).await;
    assert_eq!(
        message_texts_for_id(&events, ID),
        [format!("part {MAX_DISPATCH_PAYLOADS}")],
        "overflow stays deliverable while previously tracked parts stay deduplicated"
    );
}

async fn arrival_order(recovery_first: bool, queued: bool) {
    for shape in [Shape::Incoming, Shape::Outgoing, Shape::Group] {
        for pending in [false, true] {
            let (client, events) = client().await;
            let info = info(shape);
            let response = response(&info);
            assert!(
                client
                    .lid_pn_cache
                    .get_phone_number("777000000000101")
                    .await
                    .is_none()
            );
            if pending {
                client
                    .pdo_pending_requests
                    .insert(
                        wacore::types::message::ChatMessageId::new(
                            if info.source.is_group {
                                info.source.chat.clone()
                            } else {
                                PN.parse().unwrap()
                            },
                            ID.into(),
                        ),
                        crate::pdo::test_pending(
                            crate::pdo::PendingPdoRequest {
                                message_info: info.clone(),
                                requested_at: wacore::time::Instant::now(),
                            },
                            "SYNTHETIC_PDO_REQUEST",
                            false,
                        ),
                    )
                    .await;
            }
            if queued {
                client.inbound_commit_batch.reset();
            }
            if recovery_first {
                client
                    .handle_pdo_response(&response, &MessageInfo::default())
                    .await;
            }
            retry(&client, &info).await;
            if !recovery_first {
                client
                    .handle_pdo_response(&response, &MessageInfo::default())
                    .await;
            }
            if queued {
                assert!(
                    client
                        .flush_inbound_commits_under_permit(true, None, None)
                        .await
                );
            }
            client
                .handle_pdo_response(&response, &MessageInfo::default())
                .await;
            assert_eq!(
                message_events_for_id(&events, ID),
                (1, 1),
                "explicit alias must cover the fallback and repeated PDO after pending removal"
            );
        }
    }
}

#[tokio::test]
async fn pdo_alias_normal_first() {
    arrival_order(false, false).await;
}
#[tokio::test]
async fn pdo_alias_recovery_first() {
    arrival_order(true, false).await;
}

#[tokio::test]
async fn self_sync_recipient_alias_deduplicates_pdo_in_both_orders() {
    for recovery_first in [false, true] {
        let (client, events) = client().await;
        let node = NodeBuilder::new("message")
            .attr("id", ID)
            .attr("from", OWN)
            .attr("recipient", LID)
            .attr("peer_recipient_pn", PN)
            .attr("t", "1700000000")
            .build();
        let info = Arc::new(
            wacore::messages::parse_message_info(&node.as_node_ref(), &OWN.parse().unwrap(), None)
                .unwrap(),
        );
        let response = response(&info);
        if recovery_first {
            client
                .handle_pdo_response(&response, &MessageInfo::default())
                .await;
        }
        retry(&client, &info).await;
        if !recovery_first {
            client
                .handle_pdo_response(&response, &MessageInfo::default())
                .await;
        }
        assert_eq!(message_events_for_id(&events, ID), (1, 1));
    }
}
#[tokio::test]
async fn pdo_alias_queued_late_filter() {
    arrival_order(false, true).await;
}

#[tokio::test]
async fn pdo_alias_missing_evidence_allows_delivery() {
    for recovery_first in [false, true] {
        let (client, events) = client().await;
        let mut info = info(Shape::Incoming);
        Arc::make_mut(&mut info).source.sender_alt = None;
        let response = response(&info);
        if recovery_first {
            client
                .handle_pdo_response(&response, &MessageInfo::default())
                .await;
        }
        retry(&client, &info).await;
        if !recovery_first {
            client
                .handle_pdo_response(&response, &MessageInfo::default())
                .await;
        }
        assert_eq!(message_events_for_id(&events, ID), (2, 2));
    }
}

#[tokio::test]
async fn pdo_alias_direction_is_part_of_identity() {
    let (client, events) = client().await;
    let mut info = info(Shape::Group);
    Arc::make_mut(&mut info).source.sender = PN.parse().unwrap();
    let response = response(&info);
    Arc::make_mut(&mut info).source.is_from_me = true;
    retry(&client, &info).await;
    client
        .handle_pdo_response(&response, &MessageInfo::default())
        .await;
    assert_eq!(message_events_for_id(&events, ID), (2, 2));
}

#[tokio::test]
async fn pdo_alias_identity_boundaries_fail_open() {
    for recovery_first in [false, true] {
        for case in 0..8 {
            let (client, events) = client().await;
            let shape = match case {
                0..=2 => Shape::Group,
                3 | 4 => Shape::Outgoing,
                _ => Shape::Incoming,
            };
            let mut info = info(shape);
            let response = response(&info);
            let info_mut = Arc::make_mut(&mut info);
            match case {
                0 => {
                    info_mut.source.sender_alt = Some("15550001003@s.whatsapp.net".parse().unwrap())
                }
                1 => info_mut.source.chat = "120363000000000103@g.us".parse().unwrap(),
                2 => info_mut.id = "DIFFERENT_ID".into(),
                3 => {
                    info_mut.source.recipient_alt = None;
                    info_mut.source.sender_alt = Some(PN.parse().unwrap());
                }
                4 => {
                    info_mut.source.recipient_alt =
                        Some("15550001003@s.whatsapp.net".parse().unwrap())
                }
                5 => {
                    info_mut.source.chat = "15550001001@lid".parse().unwrap();
                    info_mut.source.sender = info_mut.source.chat.clone();
                    info_mut.source.sender_alt = None;
                }
                6 => info_mut.source.sender_alt = Some("777000000000103@lid".parse().unwrap()),
                7 => info_mut.source.sender = "777000000000103@lid".parse().unwrap(),
                _ => unreachable!(),
            }
            if recovery_first {
                client
                    .handle_pdo_response(&response, &MessageInfo::default())
                    .await;
            }
            retry(&client, &info).await;
            if !recovery_first {
                client
                    .handle_pdo_response(&response, &MessageInfo::default())
                    .await;
            }
            assert_eq!(
                drain_message_events(&events).len(),
                2,
                "identity boundary case {case}, recovery_first={recovery_first}"
            );
        }
    }
}

#[tokio::test]
async fn pdo_alias_conflicting_primaries_do_not_merge() {
    for recovery_first in [false, true] {
        let (client, events) = client().await;
        let first = info(Shape::Incoming);
        let mut second = first.clone();
        let source = &mut Arc::make_mut(&mut second).source;
        source.chat = "777000000000103@lid".parse().unwrap();
        source.sender = source.chat.clone();
        let response = response(&first);
        if recovery_first {
            client
                .handle_pdo_response(&response, &MessageInfo::default())
                .await;
        }
        retry(&client, &first).await;
        retry(&client, &second).await;
        if !recovery_first {
            client
                .handle_pdo_response(&response, &MessageInfo::default())
                .await;
        }
        assert_eq!(
            message_events_for_id(&events, ID),
            if recovery_first { (2, 2) } else { (3, 3) }
        );
    }
}

#[tokio::test]
async fn pdo_alias_evidence_does_not_merge_ordinary_namespace_switches() {
    let (client, events) = client().await;
    let first = info(Shape::Incoming);
    let mut second = first.clone();
    let source = &mut Arc::make_mut(&mut second).source;
    source.chat = PN.parse().unwrap();
    source.sender = source.chat.clone();
    source.sender_alt = Some(LID.parse().unwrap());
    retry(&client, &first).await;
    retry(&client, &second).await;
    assert_eq!(message_events_for_id(&events, ID), (2, 2));
}

#[tokio::test]
async fn pdo_alias_global_mapping_is_not_evidence() {
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};
    for explicit in [false, true] {
        for recovery_first in [false, true] {
            let (client, events) = client().await;
            let mut info = info(Shape::Incoming);
            if !explicit {
                Arc::make_mut(&mut info).source.sender_alt = None;
            }
            let mapping = LidPnEntry::new(
                "777000000000101",
                if explicit {
                    "15550001003"
                } else {
                    "15550001001"
                },
                LearningSource::PeerLidMessage,
            );
            client.lid_pn_cache.add(&mapping).await;
            let response = response(&info);
            if recovery_first {
                client
                    .handle_pdo_response(&response, &MessageInfo::default())
                    .await;
            }
            retry(&client, &info).await;
            if !recovery_first {
                client
                    .handle_pdo_response(&response, &MessageInfo::default())
                    .await;
            }
            assert_eq!(
                message_events_for_id(&events, ID),
                if explicit { (1, 1) } else { (2, 2) }
            );
        }
    }
}

#[tokio::test]
async fn pdo_alias_pending_participant_cannot_override_direction() {
    let (client, events) = client().await;
    let mut info = info(Shape::Group);
    let response = response(&info);
    Arc::make_mut(&mut info).source.is_from_me = true;
    client
        .pdo_pending_requests
        .insert(
            wacore::types::message::ChatMessageId::new(info.source.chat.clone(), ID.into()),
            crate::pdo::test_pending(
                crate::pdo::PendingPdoRequest {
                    message_info: info.clone(),
                    requested_at: wacore::time::Instant::now(),
                },
                "SYNTHETIC_PDO_REQUEST",
                false,
            ),
        )
        .await;
    retry(&client, &info).await;
    client
        .handle_pdo_response(&response, &MessageInfo::default())
        .await;
    assert_eq!(message_events_for_id(&events, ID), (2, 2));
}

#[tokio::test]
async fn pdo_alias_hook_promotes_the_original_recovery_claim() {
    struct Hook(std::sync::atomic::AtomicUsize);
    #[async_trait::async_trait]
    impl crate::types::durability_hook::InboundDurabilityHook for Hook {
        async fn on_messages(
            &self,
            _: Arc<Client>,
            _: &[wacore::types::events::InboundMessage],
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }
    let (client, events) = client().await;
    let hook = Arc::new(Hook(std::sync::atomic::AtomicUsize::new(0)));
    client
        .inbound_durability_hook
        .set(hook.clone())
        .ok()
        .unwrap();
    let info = info(Shape::Incoming);
    let response = response(&info);
    client
        .handle_pdo_response(&response, &MessageInfo::default())
        .await;
    retry(&client, &info).await;
    retry(&client, &info).await;
    client
        .handle_pdo_response(&response, &MessageInfo::default())
        .await;
    assert_eq!(hook.0.load(Ordering::Relaxed), 1);
    assert_eq!(message_events_for_id(&events, ID), (1, 1));
    assert_eq!(
        client.dispatched_messages.entry_count(),
        1,
        "hook promotion must not duplicate the authoritative claim under the alternate key"
    );
}
