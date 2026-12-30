use super::*;

#[tokio::test]
async fn inbound_revoke_blocks_pending_group_resend_only_for_our_original() {
    use wacore::store::traits::{DeviceInfo, DeviceListRecord};
    use wacore::types::message::{MessageInfo, MessageSource};

    // (from_self, admin, wrong_chat, participant, should_cancel)
    for (from_self, admin, wrong_chat, participant, should_cancel) in [
        (true, false, false, None, true),
        // Outside our frame, a key without a participant is our message.
        (false, true, false, None, true),
        (false, false, false, None, false),
        (true, false, true, None, false),
        // Own messages can be named by either of our identities or a companion.
        (
            false,
            true,
            false,
            Some("5511000000001:3@s.whatsapp.net"),
            true,
        ),
        (false, true, false, Some("100000000000001@lid"), true),
        (
            false,
            true,
            false,
            Some("100000000000001:99@hosted.lid"),
            true,
        ),
        (true, false, false, Some("100000000000001:3@lid"), true),
        // The same digits in the other namespace identify a different account.
        (false, true, false, Some("5511000000001@lid"), false),
        (
            false,
            true,
            false,
            Some("100000000000001@s.whatsapp.net"),
            false,
        ),
        (true, false, false, Some("5511000000001@lid"), false),
        (
            true,
            false,
            false,
            Some("100000000000001@s.whatsapp.net"),
            false,
        ),
        (false, true, false, Some("5511000000099@lid"), false),
        // Malformed is not the same as absent.
        (false, true, false, Some("not a jid"), false),
    ] {
        let fixture = GroupSendFixture::new().await;
        let id = "GROUPREPAIRREVOKED";
        fixture.send_with_id(id).await;
        let mut missed = fixture.member.clone();
        missed.device = 2;
        crate::test_utils::seed_peer_session(&fixture.client, &missed).await;
        fixture
            .client
            .device_registry_cache
            .raw_insert_for_tests(
                Arc::from(fixture.member.user.as_str()),
                Arc::new(DeviceListRecord {
                    user: fixture.member.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(2, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                }),
            )
            .await;
        let generation = fixture
            .client
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire);
        let refresh = fixture
            .client
            .pending_group_device_resync
            .refresh(generation, &fixture.group);
        let mut blocked_refresh = refresh.lock().await;
        assert!(fixture.deliver_ack(id, Some("2:mismatch")).await);
        tokio::task::yield_now().await;
        assert_eq!(
            fixture
                .client
                .pending_group_device_resync
                .active_message_count(),
            1
        );

        let revoke = {
            let mut proto_ = wa::Message::default();
            proto_.protocol_message = waproto::protobuf::MessageField::some({
                let mut proto_ = wa::message::ProtocolMessage::default();
                proto_.r#type = Some(wa::message::protocol_message::Type::REVOKE);
                proto_.key = waproto::protobuf::MessageField::some({
                    let mut proto = wa::MessageKey::default();
                    proto.remote_jid = Some(if wrong_chat {
                        "120363000000000099@g.us".into()
                    } else {
                        fixture.group.to_string()
                    });
                    proto.id = Some(id.into());
                    proto.from_me = Some(!admin);
                    proto.participant = participant.map(str::to_owned);
                    proto
                });
                proto_
            });
            proto_
        };
        let incoming = if from_self {
            {
                let mut proto = wa::Message::default();
                proto.device_sent_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::DeviceSentMessage::default();
                    proto.destination_jid = Some(fixture.group.to_string());
                    proto.message = waproto::protobuf::MessageField::some(revoke);
                    proto
                });
                proto
            }
        } else {
            revoke
        };
        let info = Arc::new(MessageInfo {
            id: "INBOUNDREVOKE".into(),
            source: MessageSource {
                chat: fixture.group.clone(),
                sender: if from_self {
                    fixture.own_sending.clone()
                } else {
                    fixture.member.clone()
                },
                is_from_me: from_self,
                is_group: true,
                ..Default::default()
            },
            edit: if admin {
                EditAttribute::AdminRevoke
            } else {
                EditAttribute::SenderRevoke
            },
            ..Default::default()
        });
        fixture
            .client
            .handle_decrypted_plaintext(
                "msg",
                wacore::messages::MessageUtils::encode_and_pad(&incoming),
                2,
                0,
                Default::default(),
                &info,
            )
            .await
            .unwrap();
        *blocked_refresh = Some(true);
        drop(blocked_refresh);
        crate::test_utils::poll_until("the pending group repair to finish", || {
            fixture
                .client
                .pending_group_device_resync
                .active_message_count()
                == 0
        })
        .await;
        let mut copies = 0;
        for index in 0..fixture.transport.sent_count() {
            let stanza = fixture.stanza(index).await;
            if stanza.get().tag == "message"
                && stanza.get().attrs().optional_string("id").as_deref() == Some(id)
            {
                copies += 1;
            }
        }
        assert_eq!(
            copies,
            if should_cancel { 1 } else { 2 },
            "from_self={from_self}, admin={admin}, wrong_chat={wrong_chat}, participant={participant:?}"
        );
    }
}
