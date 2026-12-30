//! Pure functions for message processing logic.
//!
//! These functions extract the classification and categorization logic from
//! the runtime-dependent message handling code, making them usable from any
//! runtime (Tokio, bridge, etc.) without side effects.

use crate::types::events::DecryptFailMode;
use wacore_binary::{Node, NodeRef};
use waproto::whatsapp as wa;

// ---------------------------------------------------------------------------
// 2a. Enc-node categorization
// ---------------------------------------------------------------------------

/// Classification of an encryption node's type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncType {
    /// Pre-key Signal message (`"pkmsg"`) — initial 1:1 session establishment.
    PreKeyMessage,
    /// Regular Signal message (`"msg"`) — established 1:1 session.
    Message,
    /// Sender-key message (`"skmsg"`) — group encryption.
    SenderKey,
    /// Message-secret bot reply (`"msmsg"`) — Meta AI / fbid bot envelope
    /// decrypted via [`crate::bot_message::decrypt_bot_message`].
    MessageSecret,
}

impl EncType {
    /// Parse from the wire-format string in the `type` attribute.
    pub fn from_wire(s: &str) -> Option<Self> {
        match s {
            "pkmsg" => Some(Self::PreKeyMessage),
            "msg" => Some(Self::Message),
            "skmsg" => Some(Self::SenderKey),
            "msmsg" => Some(Self::MessageSecret),
            _ => None,
        }
    }

    /// Returns the wire-format string.
    pub fn as_wire_str(&self) -> &'static str {
        match self {
            Self::PreKeyMessage => "pkmsg",
            Self::Message => "msg",
            Self::SenderKey => "skmsg",
            Self::MessageSecret => "msmsg",
        }
    }

    /// Whether this is a 1:1 session-based encryption type (pkmsg or msg).
    /// msmsg is neither session- nor group-based; it has its own dispatch path.
    pub fn is_session(&self) -> bool {
        matches!(self, Self::PreKeyMessage | Self::Message)
    }

    /// True for the bot-secret envelope (`msmsg`). Mutually exclusive with
    /// session/group classification.
    pub fn is_bot_secret(&self) -> bool {
        matches!(self, Self::MessageSecret)
    }
}

/// Information extracted from a single `<enc>` node.
#[derive(Debug, Clone)]
pub struct EncNodeInfo<'a> {
    /// Raw ciphertext bytes from the node content.
    pub ciphertext: &'a [u8],
    /// The encryption type (pkmsg, msg, or skmsg).
    pub enc_type: EncType,
    /// Padding version from the `v` attribute (default 2).
    pub padding_version: u8,
    /// Sender retry count from the `count` attribute.
    pub retry_count: u8,
}

/// Result of categorizing all `<enc>` nodes in a message stanza.
#[derive(Debug)]
pub struct CategorizedEncNodes<'a> {
    /// 1:1 session enc nodes (pkmsg/msg) — must be processed before group nodes.
    pub session_enc: Vec<EncNodeInfo<'a>>,
    /// Group enc nodes (skmsg) — require prior SKDM from session nodes.
    pub group_enc: Vec<EncNodeInfo<'a>>,
    /// Bot-secret enc nodes (msmsg) — decrypted via the per-message
    /// `messageSecret` persisted at outbound send.
    pub bot_enc: Vec<EncNodeInfo<'a>>,
    /// Maximum sender retry count across all enc nodes.
    pub max_retry_count: u8,
    /// Whether decryption failures should be hidden (edited messages).
    pub decrypt_fail_mode: DecryptFailMode,
    /// Encryption type strings that were not recognized as built-in types.
    /// The caller can use these to dispatch to custom handlers.
    pub unknown_enc_types: Vec<String>,
    /// True if skmsg appeared before pkmsg/msg in a multi-enc message
    /// (protocol violation — SKDM won't have been processed yet).
    pub has_ordering_violation: bool,
}

/// Whether the stanza's `<meta>` asks for decrypt failures to be hidden.
///
/// The delivery schema accepts the marker there as well as on an `<enc>`
/// (`WASmaxInMessageDeliverMetaHideDecryptionPlaceholderMixin`). It is the
/// fallback for a stanza whose `<enc>` nodes carry no value of their own.
pub fn meta_hides_decrypt_failure(stanza: &NodeRef<'_>) -> bool {
    stanza
        .get_optional_child("meta")
        .and_then(|meta| meta.get_attr("decrypt-fail"))
        .is_some_and(|mode| *mode == "hide")
}

/// Categorize the `<enc>` child nodes of a message stanza into session (1:1)
/// and group (sender-key) buckets.
///
/// This is a pure function — no I/O, no state mutation. It only reads node
/// attributes and content bytes.
///
/// Enc nodes that have no byte content or no `type` attribute are silently
/// skipped (with a log warning).
pub fn categorize_enc_nodes<'a>(enc_nodes: &[&'a Node]) -> CategorizedEncNodes<'a> {
    let mut session_enc = Vec::with_capacity(enc_nodes.len());
    let mut group_enc = Vec::with_capacity(enc_nodes.len());
    let mut bot_enc = Vec::with_capacity(enc_nodes.len());
    let mut unknown_enc_types = Vec::new();
    let mut max_retry_count: u8 = 0;
    let mut has_hide_fail = false;

    for &enc_node in enc_nodes {
        let retry_count = crate::protocol::retry::parse_sender_retry_count(
            enc_node.attrs().optional_string("count").as_deref(),
        );
        max_retry_count = max_retry_count.max(retry_count);

        // Parse decrypt-fail attribute (WA Web: e.maybeAttrString("decrypt-fail") === "hide")
        if enc_node
            .attrs
            .get("decrypt-fail")
            .is_some_and(|v| v == "hide")
        {
            has_hide_fail = true;
        }

        let enc_type_str = match enc_node.attrs().optional_string("type") {
            Some(t) => t,
            None => {
                log::warn!("Enc node missing 'type' attribute, skipping");
                continue;
            }
        };

        let ciphertext: &[u8] = match &enc_node.content {
            Some(wacore_binary::NodeContent::Bytes(b)) => b,
            _ => {
                log::warn!("Enc node has no byte content, skipping");
                continue;
            }
        };

        // An out-of-range `v` must not wrap into 3, which skips PKCS unpadding.
        // Values that do not fit in a u8 fall back to the default of 2.
        let padding_version =
            u8::try_from(enc_node.attrs().optional_u64("v").unwrap_or(2)).unwrap_or(2);

        match EncType::from_wire(enc_type_str.as_ref()) {
            Some(et @ (EncType::PreKeyMessage | EncType::Message)) => {
                session_enc.push(EncNodeInfo {
                    ciphertext,
                    enc_type: et,
                    padding_version,
                    retry_count,
                });
            }
            Some(EncType::SenderKey) => {
                group_enc.push(EncNodeInfo {
                    ciphertext,
                    enc_type: EncType::SenderKey,
                    padding_version,
                    retry_count,
                });
            }
            Some(EncType::MessageSecret) => {
                bot_enc.push(EncNodeInfo {
                    ciphertext,
                    enc_type: EncType::MessageSecret,
                    padding_version,
                    retry_count,
                });
            }
            None => {
                unknown_enc_types.push(enc_type_str.to_string());
            }
        }
    }

    // WA Web diagnostic: validate skmsg is not first in multi-enc messages.
    // If skmsg comes first, the SKDM (carried in pkmsg/msg) hasn't been processed yet.
    let has_ordering_violation = !session_enc.is_empty()
        && !group_enc.is_empty()
        && enc_nodes
            .first()
            .is_some_and(|n| n.attrs.get("type").is_some_and(|v| v == "skmsg"));

    let decrypt_fail_mode = if has_hide_fail {
        DecryptFailMode::Hide
    } else {
        DecryptFailMode::Show
    };

    CategorizedEncNodes {
        session_enc,
        group_enc,
        bot_enc,
        max_retry_count,
        decrypt_fail_mode,
        unknown_enc_types,
        has_ordering_violation,
    }
}

// ---------------------------------------------------------------------------
// 2b. Decrypted plaintext classification
// ---------------------------------------------------------------------------

/// Information about protocol-level messages embedded in the decrypted content.
#[derive(Debug, Clone, Default)]
pub struct ProtocolMessageInfo {
    /// History sync notification (triggers download + processing of history blobs).
    pub history_sync_notification: Option<wa::message::HistorySyncNotification>,
    /// App state sync key share (encryption keys for app state patches).
    pub app_state_sync_key_share: Option<wa::message::AppStateSyncKeyShare>,
    /// Peer data operation response (PDO — retry-based message recovery).
    pub peer_data_operation_request_response:
        Option<wa::message::PeerDataOperationRequestResponseMessage>,
}

/// Result of classifying a decrypted plaintext message.
///
/// This separates the *what kind of message is this?* question from the
/// *what should we do about it?* question. The caller decides how to
/// dispatch (emit events, store keys, download history, etc.).
#[derive(Debug, Clone)]
pub struct DecryptedMessageResult {
    /// The user-visible message content (with DeviceSentMessage unwrapped).
    pub message: wa::Message,
    /// The sender key distribution message, if present.
    /// Must be processed to store the sender key for future group decryption.
    pub skdm: Option<wa::message::SenderKeyDistributionMessage>,
    /// Protocol-level messages that require special handling.
    pub protocol_message: Option<ProtocolMessageInfo>,
    /// Whether the message carries user-visible content or only SKDM.
    pub content: DecryptedContent,
    /// Whether a DeviceSentMessage wrapper, when present, was legitimate.
    pub dsm: DsmValidity,
}

/// What a decrypted message carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecryptedContent {
    UserVisible,
    /// Only SKDM, no user-visible content. These should not be surfaced
    /// as user events.
    SkdmOnly,
}

/// Whether the DeviceSentMessage wrapper matched the sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DsmValidity {
    Valid,
    /// A wrapper was present but the sender was not "from me" (protocol
    /// violation — should be logged as a warning).
    InvalidWrapper,
}

/// Who sent a decrypted message, for wrapper validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MessageSender {
    FromMe,
    FromPeer,
}

/// Classify a decrypted (and decoded) plaintext message into its component parts.
///
/// This is a pure function that:
/// 1. Validates DeviceSentMessage presence against `sender`
/// 2. Unwraps DeviceSentMessage wrappers (self-sent message sync)
/// 3. Extracts SKDM, protocol messages, and user content
/// 4. Determines whether the message is SKDM-only
///
/// The caller is responsible for:
/// - Actually processing the SKDM (storing sender keys)
/// - Handling protocol messages (history sync, key shares, PDO)
/// - Dispatching user-visible messages to the event bus
pub fn process_decrypted_plaintext(
    padded_plaintext: &[u8],
    padding_version: u8,
    sender: MessageSender,
) -> Result<DecryptedMessageResult, crate::messages::PlaintextDecodeError> {
    let original_msg = crate::messages::decode_plaintext(padded_plaintext, padding_version)?;

    // Validate DSM presence against sender identity
    let dsm = if original_msg.device_sent_message.is_set() && sender == MessageSender::FromPeer {
        DsmValidity::InvalidWrapper
    } else {
        DsmValidity::Valid
    };

    // Unwrap DeviceSentMessage wrapper
    let mut msg = crate::messages::unwrap_device_sent(original_msg);

    // Extract SKDM
    let skdm = msg.sender_key_distribution_message.as_option().cloned();

    // Check if SKDM-only
    let content = if crate::messages::is_sender_key_distribution_only(&mut msg) {
        DecryptedContent::SkdmOnly
    } else {
        DecryptedContent::UserVisible
    };

    // Extract protocol message info
    let protocol_message = msg
        .protocol_message
        .as_option()
        .map(|pm| ProtocolMessageInfo {
            history_sync_notification: pm.history_sync_notification.as_option().cloned(),
            app_state_sync_key_share: pm.app_state_sync_key_share.as_option().cloned(),
            peer_data_operation_request_response: pm
                .peer_data_operation_request_response_message
                .as_option()
                .cloned(),
        });

    Ok(DecryptedMessageResult {
        message: msg,
        skdm,
        protocol_message,
        content,
        dsm,
    })
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use wacore_binary::{Attrs, Node, NodeContent, NodeValue};

    fn make_enc_node(enc_type: &str, content: &[u8]) -> Node {
        let mut attrs = Attrs::new();
        attrs.insert("type", NodeValue::from(enc_type));
        Node::new("enc", attrs, Some(NodeContent::Bytes(content.to_vec())))
    }

    fn make_enc_node_with_attrs(
        enc_type: &str,
        content: &[u8],
        count: Option<u64>,
        decrypt_fail: Option<&str>,
        v: Option<u64>,
    ) -> Node {
        let mut attrs = Attrs::new();
        attrs.insert("type", NodeValue::from(enc_type));
        if let Some(c) = count {
            attrs.insert("count", NodeValue::from(c.to_string()));
        }
        if let Some(df) = decrypt_fail {
            attrs.insert("decrypt-fail", NodeValue::from(df));
        }
        if let Some(ver) = v {
            attrs.insert("v", NodeValue::from(ver.to_string()));
        }
        Node::new("enc", attrs, Some(NodeContent::Bytes(content.to_vec())))
    }

    #[test]
    fn test_categorize_empty() {
        let result = categorize_enc_nodes(&[]);
        assert!(result.session_enc.is_empty());
        assert!(result.group_enc.is_empty());
        assert!(result.bot_enc.is_empty());
        assert_eq!(result.max_retry_count, 0);
        assert_eq!(result.decrypt_fail_mode, DecryptFailMode::Show);
        assert!(!result.has_ordering_violation);
    }

    #[test]
    fn test_categorize_msmsg_goes_into_bot_bucket() {
        let msmsg = make_enc_node("msmsg", b"bot_cipher");
        let nodes: Vec<&Node> = vec![&msmsg];

        let result = categorize_enc_nodes(&nodes);
        assert!(result.session_enc.is_empty());
        assert!(result.group_enc.is_empty());
        assert_eq!(result.bot_enc.len(), 1);
        assert_eq!(result.bot_enc[0].enc_type, EncType::MessageSecret);
        assert_eq!(result.bot_enc[0].ciphertext, b"bot_cipher");
        assert!(result.unknown_enc_types.is_empty());
    }

    #[test]
    fn test_enc_type_msmsg_round_trip() {
        assert_eq!(
            EncType::from_wire("msmsg"),
            Some(EncType::MessageSecret),
            "msmsg must parse"
        );
        assert_eq!(EncType::MessageSecret.as_wire_str(), "msmsg");
        assert!(
            !EncType::MessageSecret.is_session(),
            "msmsg is NOT a Signal session type"
        );
        assert!(
            EncType::MessageSecret.is_bot_secret(),
            "msmsg IS the bot-secret envelope"
        );
        for t in [EncType::PreKeyMessage, EncType::Message, EncType::SenderKey] {
            assert!(!t.is_bot_secret(), "{t:?} must not be a bot-secret type");
        }
    }

    #[test]
    fn test_categorize_session_types() {
        let pkmsg = make_enc_node("pkmsg", b"cipher1");
        let msg = make_enc_node("msg", b"cipher2");
        let nodes: Vec<&Node> = vec![&pkmsg, &msg];

        let result = categorize_enc_nodes(&nodes);
        assert_eq!(result.session_enc.len(), 2);
        assert!(result.group_enc.is_empty());
        assert_eq!(result.session_enc[0].enc_type, EncType::PreKeyMessage);
        assert_eq!(result.session_enc[1].enc_type, EncType::Message);
        assert_eq!(result.session_enc[0].ciphertext, b"cipher1");
        assert_eq!(result.session_enc[1].ciphertext, b"cipher2");
    }

    #[test]
    fn test_categorize_group_type() {
        let skmsg = make_enc_node("skmsg", b"group_cipher");
        let nodes: Vec<&Node> = vec![&skmsg];

        let result = categorize_enc_nodes(&nodes);
        assert!(result.session_enc.is_empty());
        assert_eq!(result.group_enc.len(), 1);
        assert_eq!(result.group_enc[0].enc_type, EncType::SenderKey);
    }

    #[test]
    fn test_categorize_mixed_correct_order() {
        let pkmsg = make_enc_node("pkmsg", b"session");
        let skmsg = make_enc_node("skmsg", b"group");
        let nodes: Vec<&Node> = vec![&pkmsg, &skmsg];

        let result = categorize_enc_nodes(&nodes);
        assert_eq!(result.session_enc.len(), 1);
        assert_eq!(result.group_enc.len(), 1);
        assert!(!result.has_ordering_violation);
    }

    #[test]
    fn test_categorize_ordering_violation() {
        let skmsg = make_enc_node("skmsg", b"group");
        let pkmsg = make_enc_node("pkmsg", b"session");
        let nodes: Vec<&Node> = vec![&skmsg, &pkmsg];

        let result = categorize_enc_nodes(&nodes);
        assert!(result.has_ordering_violation);
    }

    #[test]
    fn test_categorize_retry_count() {
        let node1 = make_enc_node_with_attrs("msg", b"c1", Some(2), None, None);
        let node2 = make_enc_node_with_attrs("msg", b"c2", Some(4), None, None);
        let nodes: Vec<&Node> = vec![&node1, &node2];

        let result = categorize_enc_nodes(&nodes);
        assert_eq!(result.max_retry_count, 4);
    }

    #[test]
    fn test_categorize_retry_count_clamped() {
        use crate::protocol::retry::MAX_RETRY_COUNT;

        for count in ["5", "100", "18446744073709551616"] {
            let mut node = make_enc_node("msg", b"c");
            node.attrs.insert("count", count);
            let result = categorize_enc_nodes(&[&node]);
            assert_eq!(result.max_retry_count, MAX_RETRY_COUNT, "{count}");
            assert_eq!(result.session_enc[0].retry_count, MAX_RETRY_COUNT);
        }
    }

    #[test]
    fn test_categorize_decrypt_fail_hide() {
        let node = make_enc_node_with_attrs("msg", b"c", None, Some("hide"), None);
        let nodes: Vec<&Node> = vec![&node];

        let result = categorize_enc_nodes(&nodes);
        assert_eq!(result.decrypt_fail_mode, DecryptFailMode::Hide);
    }

    #[test]
    fn test_categorize_decrypt_fail_show_default() {
        let node = make_enc_node_with_attrs("msg", b"c", None, Some("show"), None);
        let nodes: Vec<&Node> = vec![&node];

        let result = categorize_enc_nodes(&nodes);
        assert_eq!(result.decrypt_fail_mode, DecryptFailMode::Show);
    }

    #[test]
    fn test_categorize_padding_version() {
        let node = make_enc_node_with_attrs("msg", b"c", None, None, Some(3));
        let nodes: Vec<&Node> = vec![&node];

        let result = categorize_enc_nodes(&nodes);
        assert_eq!(result.session_enc[0].padding_version, 3);
    }

    #[test]
    fn test_categorize_padding_version_default() {
        let node = make_enc_node("msg", b"c");
        let nodes: Vec<&Node> = vec![&node];

        let result = categorize_enc_nodes(&nodes);
        assert_eq!(result.session_enc[0].padding_version, 2);
    }

    #[test]
    fn out_of_range_padding_version_does_not_alias_version_3() {
        // 259 narrows to 3 as a u8, and version 3 skips PKCS unpadding.
        let overflow = make_enc_node_with_attrs("msg", b"cipher", None, None, Some(259));
        let version_3 = make_enc_node_with_attrs("msg", b"cipher", None, None, Some(3));
        let in_range = make_enc_node_with_attrs("msg", b"cipher", None, None, Some(255));
        let group = make_enc_node_with_attrs("skmsg", b"cipher", None, None, Some(515));
        let nodes: Vec<&Node> = vec![&overflow, &version_3, &in_range, &group];
        let result = categorize_enc_nodes(&nodes);
        assert_eq!(result.session_enc[0].padding_version, 2);
        assert_eq!(result.session_enc[1].padding_version, 3);
        assert_eq!(result.session_enc[2].padding_version, 255);
        assert_eq!(result.group_enc[0].padding_version, 2);
    }

    #[test]
    fn test_categorize_unknown_type() {
        let node = make_enc_node("frskmsg", b"custom");
        let nodes: Vec<&Node> = vec![&node];

        let result = categorize_enc_nodes(&nodes);
        assert!(result.session_enc.is_empty());
        assert!(result.group_enc.is_empty());
        assert_eq!(result.unknown_enc_types, vec!["frskmsg"]);
    }

    #[test]
    fn test_categorize_missing_content() {
        let mut attrs = Attrs::new();
        attrs.insert("type", NodeValue::from("msg"));
        let node = Node::new("enc", attrs, None);
        let nodes: Vec<&Node> = vec![&node];

        let result = categorize_enc_nodes(&nodes);
        assert!(result.session_enc.is_empty());
    }

    #[test]
    fn test_enc_type_wire_roundtrip() {
        for wire in &["pkmsg", "msg", "skmsg"] {
            let et = EncType::from_wire(wire).unwrap();
            assert_eq!(et.as_wire_str(), *wire);
        }
        assert!(EncType::from_wire("unknown").is_none());
    }

    #[test]
    fn test_enc_type_is_session() {
        assert!(EncType::PreKeyMessage.is_session());
        assert!(EncType::Message.is_session());
        assert!(!EncType::SenderKey.is_session());
    }

    #[test]
    fn test_process_decrypted_plaintext_simple() {
        use waproto::protobuf::Message as ProtoMessage;

        // Create a simple text message
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hello".to_string());
            proto
        };
        let plaintext = msg.encode_to_vec();
        let padded = crate::messages::MessageUtils::pad_message_v2(plaintext);

        let result = process_decrypted_plaintext(&padded, 2, MessageSender::FromPeer).unwrap();
        assert_eq!(result.message.conversation.as_deref(), Some("hello"));
        assert!(result.skdm.is_none());
        assert!(result.protocol_message.is_none());
        assert_eq!(result.content, DecryptedContent::UserVisible);
        assert_eq!(result.dsm, DsmValidity::Valid);
    }

    #[test]
    fn test_process_decrypted_plaintext_with_skdm() {
        use waproto::protobuf::Message as ProtoMessage;

        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hello".to_string());
            proto.sender_key_distribution_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::SenderKeyDistributionMessage::default();
                proto.group_id = Some("group@g.us".to_string());
                proto.axolotl_sender_key_distribution_message = Some(vec![1, 2, 3]);
                proto
            });
            proto
        };
        let plaintext = msg.encode_to_vec();
        let padded = crate::messages::MessageUtils::pad_message_v2(plaintext);

        let result = process_decrypted_plaintext(&padded, 2, MessageSender::FromPeer).unwrap();
        assert!(result.skdm.is_some());
        assert_eq!(result.content, DecryptedContent::UserVisible); // has conversation content too
    }

    #[test]
    fn test_process_decrypted_plaintext_skdm_only() {
        use waproto::protobuf::Message as ProtoMessage;

        let msg = {
            let mut proto = wa::Message::default();
            proto.sender_key_distribution_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::SenderKeyDistributionMessage::default();
                proto.group_id = Some("group@g.us".to_string());
                proto.axolotl_sender_key_distribution_message = Some(vec![1, 2, 3]);
                proto
            });
            proto
        };
        let plaintext = msg.encode_to_vec();
        let padded = crate::messages::MessageUtils::pad_message_v2(plaintext);

        let result = process_decrypted_plaintext(&padded, 2, MessageSender::FromPeer).unwrap();
        assert!(result.skdm.is_some());
        assert_eq!(result.content, DecryptedContent::SkdmOnly);
    }

    #[test]
    fn test_process_decrypted_plaintext_invalid_dsm() {
        use waproto::protobuf::Message as ProtoMessage;

        let msg = {
            let mut proto = wa::Message::default();
            proto.device_sent_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::DeviceSentMessage::default();
                proto.message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::Message::default();
                    proto.conversation = Some("inner".to_string());
                    proto
                });
                proto
            });
            proto
        };
        let plaintext = msg.encode_to_vec();
        let padded = crate::messages::MessageUtils::pad_message_v2(plaintext);

        // FromPeer but DSM is present => invalid
        let result = process_decrypted_plaintext(&padded, 2, MessageSender::FromPeer).unwrap();
        assert_eq!(result.dsm, DsmValidity::InvalidWrapper);
        // The inner message should still be unwrapped
        assert_eq!(result.message.conversation.as_deref(), Some("inner"));
    }

    #[test]
    fn test_process_decrypted_plaintext_valid_dsm() {
        use waproto::protobuf::Message as ProtoMessage;

        let msg = {
            let mut proto = wa::Message::default();
            proto.device_sent_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::DeviceSentMessage::default();
                proto.message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::Message::default();
                    proto.conversation = Some("self-sent".to_string());
                    proto
                });
                proto
            });
            proto
        };
        let plaintext = msg.encode_to_vec();
        let padded = crate::messages::MessageUtils::pad_message_v2(plaintext);

        // FromMe and DSM is present => valid
        let result = process_decrypted_plaintext(&padded, 2, MessageSender::FromMe).unwrap();
        assert_eq!(result.dsm, DsmValidity::Valid);
        assert_eq!(result.message.conversation.as_deref(), Some("self-sent"));
    }
}
