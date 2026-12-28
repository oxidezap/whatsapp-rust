use super::*;

#[test]
fn padding_errors_distinguish_invalid_frames() {
    assert_eq!(
        MessageUtils::unpadded_message_len(&[], 2),
        Err(PaddingError::Empty)
    );
    assert_eq!(
        MessageUtils::unpadded_message_len(&[0], 2),
        Err(PaddingError::InvalidLength(0))
    );
    assert_eq!(
        MessageUtils::unpadded_message_len(&[1, 2], 2),
        Err(PaddingError::InvalidBytes)
    );
    assert_eq!(MessageUtils::unpadded_message_len(&[], 3), Ok(0));
}

#[test]
fn plaintext_decode_retains_protobuf_error() {
    use std::error::Error;
    let error = decode_plaintext(&[0x80], 3).unwrap_err();
    assert!(matches!(error, PlaintextDecodeError::Decode(_)));
    assert!(
        error
            .source()
            .is_some_and(|source| source.is::<waproto::protobuf::DecodeError>())
    );
}

fn padded(msg: &wa::Message) -> Vec<u8> {
    MessageUtils::pad_message_v2(msg.encode_to_vec())
}

fn skdm(bytes: &[u8]) -> wa::message::SenderKeyDistributionMessage {
    {
        let mut proto = wa::message::SenderKeyDistributionMessage::default();
        proto.group_id = Some("120000000000000000@g.us".to_string());
        proto.axolotl_sender_key_distribution_message = Some(bytes.to_vec());
        proto
    }
}

fn history_notification(payload: Vec<u8>) -> wa::message::HistorySyncNotification {
    {
        let mut proto = wa::message::HistorySyncNotification::default();
        proto.file_length = Some(payload.len() as u64);
        proto.sync_type = Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP);
        proto.initial_hist_bootstrap_inline_payload = Some(payload);
        proto.progress = Some(73);
        proto
    }
}

fn message_with_history(payload: Vec<u8>, text: &str) -> wa::Message {
    {
        let mut proto_ = wa::Message::default();
        proto_.conversation = Some(text.to_owned());
        proto_.protocol_message = waproto::protobuf::MessageField::some({
            let mut proto = wa::message::ProtocolMessage::default();
            proto.history_sync_notification =
                waproto::protobuf::MessageField::some(history_notification(payload));
            proto
        });
        proto_
    }
}

#[test]
fn decode_plaintext_view_borrows_message_fields() {
    let msg = {
        let mut proto = wa::Message::default();
        proto.conversation = Some("hello".to_string());
        proto
    };
    let padded = padded(&msg);

    let view = decode_plaintext_view(&padded, 2).expect("view decode should succeed");

    assert_eq!(view.conversation, Some("hello"));
}

#[test]
fn decode_plaintext_owned_view_keeps_unpadded_bytes() {
    let msg = {
        let mut proto = wa::Message::default();
        proto.conversation = Some("hello".to_string());
        proto
    };
    let padded = padded(&msg);
    let padded_len = padded.len();

    let view = decode_plaintext_owned_view(padded, 2).expect("owned view decode should succeed");

    assert_eq!(view.conversation(), Some("hello"));
    assert!(view.bytes().len() < padded_len);
}

#[test]
fn detached_history_payload_shares_plaintext_and_preserves_message() {
    let inline_payload = vec![0xA5; 1024];
    let padded = padded(&message_with_history(inline_payload.clone(), "preserved"));
    let plaintext_start = padded.as_ptr() as usize;
    let plaintext_end = plaintext_start + padded.len();

    let (decoded, detached) = decode_plaintext_detached_history_sync(padded, 2)
        .expect("owned view decode should succeed");
    let detached = detached.expect("history notification should be detached");
    let payload = detached
        .inline_payload
        .expect("inline history payload should be detached");

    assert_eq!(decoded.conversation.as_deref(), Some("preserved"));
    assert!(
        decoded
            .protocol_message
            .as_option()
            .is_some_and(|protocol| !protocol.history_sync_notification.is_set()),
        "only the detached history field should be cleared"
    );
    assert_eq!(detached.notification.file_length, Some(1024));
    assert_eq!(detached.notification.progress, Some(73));
    assert_eq!(payload.as_ref(), inline_payload);
    assert!(
        (plaintext_start..plaintext_end).contains(&(payload.as_ptr() as usize)),
        "the detached payload must remain a slice of the original decrypt buffer"
    );
}

#[test]
fn detached_payload_above_the_copy_cap_stays_a_slice() {
    let inline_payload = vec![0xA5; 64 * 1024 + 1];
    let padded = padded(&message_with_history(
        inline_payload.clone(),
        &"x".repeat(320 * 1024),
    ));
    let plaintext_start = padded.as_ptr() as usize;
    let plaintext_end = plaintext_start + padded.len();

    let (_, detached) = decode_plaintext_detached_history_sync(padded, 2)
        .expect("owned view decode should succeed");
    let payload = detached
        .expect("history notification should be detached")
        .inline_payload
        .expect("inline history payload should be detached");

    assert_eq!(payload.as_ref(), inline_payload);
    assert!(
        (plaintext_start..plaintext_end).contains(&(payload.as_ptr() as usize)),
        "a payload above the copy cap must remain a slice of the original decrypt buffer"
    );
}

#[test]
fn detached_history_follows_device_sent_unwrap_semantics() {
    let inner_payload = vec![0x11; 64];
    let inner = message_with_history(inner_payload.clone(), "inner");
    let mut wrapped = wrap_device_sent(inner, "1@s.whatsapp.net".into());
    wrapped.protocol_message = waproto::protobuf::MessageField::some({
        let mut proto = wa::message::ProtocolMessage::default();
        proto.history_sync_notification =
            waproto::protobuf::MessageField::some(history_notification(vec![0x22; 32]));
        proto
    });

    let (decoded, detached) = decode_plaintext_detached_history_sync(padded(&wrapped), 2)
        .expect("device-sent message should decode");
    let decoded = unwrap_device_sent(decoded);
    let detached = detached.expect("inner history notification should be detached");

    assert_eq!(decoded.conversation.as_deref(), Some("inner"));
    assert!(
        decoded
            .protocol_message
            .as_option()
            .is_some_and(|protocol| !protocol.history_sync_notification.is_set())
    );
    assert_eq!(detached.inline_payload.as_deref(), Some(&inner_payload[..]));
}

#[test]
fn sender_key_distribution_only_plaintext_returns_borrowed_axolotl() {
    let msg = {
        let mut proto = wa::Message::default();
        proto.sender_key_distribution_message =
            waproto::protobuf::MessageField::some(skdm(&[1, 2, 3]));
        proto
    };
    let padded = padded(&msg);

    let found = sender_key_distribution_only_plaintext(&padded, 2)
        .expect("view decode should succeed")
        .expect("SKDM-only plaintext should be detected");

    assert_eq!(
        found.axolotl_sender_key_distribution_message,
        Some(&[1, 2, 3][..])
    );
}

#[test]
fn sender_key_distribution_only_plaintext_rejects_user_content() {
    let msg = {
        let mut proto = wa::Message::default();
        proto.conversation = Some("hello".to_string());
        proto.sender_key_distribution_message =
            waproto::protobuf::MessageField::some(skdm(&[1, 2, 3]));
        proto
    };
    let padded = padded(&msg);

    let found =
        sender_key_distribution_only_plaintext(&padded, 2).expect("view scan should succeed");

    assert!(found.is_none());
}

#[test]
fn sender_key_distribution_only_plaintext_allows_fast_ratchet_only() {
    let msg = {
        let mut proto = wa::Message::default();
        proto.fast_ratchet_key_sender_key_distribution_message =
            waproto::protobuf::MessageField::some(skdm(&[4, 5, 6]));
        proto
    };
    let padded = padded(&msg);

    let found = sender_key_distribution_only_plaintext(&padded, 2)
        .expect("view decode should succeed")
        .expect("fast-ratchet SKDM-only plaintext should be detected");

    assert_eq!(found.axolotl_sender_key_distribution_message, None);
}
