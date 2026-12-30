use super::*;

#[tokio::test]
async fn inbound_revoke_blocks_pending_group_resend_only_for_our_original() {
    use wacore::store::traits::{DeviceInfo, DeviceListRecord};
    use wacore::types::message::{MessageInfo, MessageSource};

    // The stamp on the revoke and the `fromMe` of its key.
    const SENDER: (EditAttribute, bool) = (EditAttribute::SenderRevoke, true);
    const ADMIN: (EditAttribute, bool) = (EditAttribute::AdminRevoke, false);
    #[derive(Debug, PartialEq)]
    enum Shape {
        Bare,
        /// The key names another chat.
        OtherChat,
        /// The revoke sits beside a wrapper, which the dispatch gate rejects.
        Wrapped,
    }
    use Shape::*;
    // (from_self, (edit, key_from_me), shape, participant, should_cancel)
    for (from_self, (edit, key_from_me), shape, participant, should_cancel) in [
        (true, SENDER, Bare, None, true),
        // Outside our frame, a key without a participant is our message.
        (false, ADMIN, Bare, None, true),
        (false, SENDER, Bare, None, false),
        // The admin stamp is what lets another account's key speak for ours.
        (
            false,
            (EditAttribute::SenderRevoke, false),
            Bare,
            None,
            false,
        ),
        (false, (EditAttribute::Empty, false), Bare, None, false),
        (true, SENDER, OtherChat, None, false),
        (false, ADMIN, Wrapped, None, false),
        // Own messages can be named by either of our identities or a companion.
        (
            false,
            ADMIN,
            Bare,
            Some("5511000000001:3@s.whatsapp.net"),
            true,
        ),
        (false, ADMIN, Bare, Some("100000000000001@lid"), true),
        (
            false,
            ADMIN,
            Bare,
            Some("100000000000001:99@hosted.lid"),
            true,
        ),
        (true, SENDER, Bare, Some("100000000000001:3@lid"), true),
        // The same digits in the other namespace identify a different account.
        (false, ADMIN, Bare, Some("5511000000001@lid"), false),
        (
            false,
            ADMIN,
            Bare,
            Some("100000000000001@s.whatsapp.net"),
            false,
        ),
        (true, SENDER, Bare, Some("5511000000001@lid"), false),
        (
            true,
            SENDER,
            Bare,
            Some("100000000000001@s.whatsapp.net"),
            false,
        ),
        (false, ADMIN, Bare, Some("5511000000099@lid"), false),
        // Malformed is not the same as absent.
        (false, ADMIN, Bare, Some("not a jid"), false),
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
                    proto.remote_jid = Some(if shape == OtherChat {
                        "120363000000000099@g.us".into()
                    } else {
                        fixture.group.to_string()
                    });
                    proto.id = Some(id.into());
                    proto.from_me = Some(key_from_me);
                    proto.participant = participant.map(str::to_owned);
                    proto
                });
                proto_
            });
            if shape == Wrapped {
                let mut wrapper = wa::message::FutureProofMessage::default();
                wrapper.message = waproto::protobuf::MessageField::some(Default::default());
                proto_.ephemeral_message = waproto::protobuf::MessageField::some(wrapper);
            }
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
            edit: edit.clone(),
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
            "from_self={from_self}, edit={edit:?}, key_from_me={key_from_me}, shape={shape:?}, participant={participant:?}"
        );
    }
}
