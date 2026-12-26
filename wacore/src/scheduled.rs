//! Conditional-reveal envelopes for scheduled chat messages.

use crate::libsignal::crypto::{
    CryptoProviderError, RustCryptoProvider, SymmetricCryptoProvider, aes_256_gcm_decrypt,
};
use crate::reporting_token::{
    MESSAGE_SECRET_SIZE, REPORTING_FIELDS, extract_reporting_token_content,
};
use serde::Serialize;

use crate::types::message_secret::MessageSecret;
use wacore_binary::{Node, NodeRef, builder::NodeBuilder};
use waproto::whatsapp::{
    self as wa, message::conditional_reveal_message::ConditionalRevealMessageType,
};

const KEY_LEN: usize = 32;
const IV_LEN: usize = 12;
const TAG_LEN: usize = 16;
const META_TYPE: &str = "scheduled_message";

#[derive(Clone)]
pub struct ScheduledRevealKey([u8; KEY_LEN]);

impl ScheduledRevealKey {
    pub fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }

    pub fn from_base64(value: &str) -> Option<Self> {
        use base64::{Engine, engine::general_purpose::*};

        [URL_SAFE, URL_SAFE_NO_PAD, STANDARD, STANDARD_NO_PAD]
            .iter()
            .find_map(|engine| {
                let mut key = [0; KEY_LEN];
                let length = engine.decode_slice(value, &mut key).ok()?;
                (length == KEY_LEN).then_some(Self(key))
            })
    }
}

impl Drop for ScheduledRevealKey {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

impl std::fmt::Debug for ScheduledRevealKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ScheduledRevealKey(..)")
    }
}

#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct ScheduledMessageMetadata {
    pub reveal_key_id: wacore_binary::CompactString,
    /// Unix seconds.
    pub scheduled_at: u64,
    #[serde(skip)]
    pub reveal_key: Option<ScheduledRevealKey>,
}

impl ScheduledMessageMetadata {
    pub fn new(
        reveal_key_id: impl Into<wacore_binary::CompactString>,
        scheduled_at: u64,
        reveal_key: ScheduledRevealKey,
    ) -> Self {
        Self {
            reveal_key_id: reveal_key_id.into(),
            scheduled_at,
            reveal_key: Some(reveal_key),
        }
    }

    /// Own-device history includes the same metadata for messages still scheduled.
    pub fn from_history(message: &wa::WebMessageInfo) -> Option<Self> {
        if message.key.as_option()?.from_me != Some(true) {
            return None;
        }
        let metadata = message.scheduled_message_metadata.as_option()?;
        let reveal_key_id = metadata
            .reveal_key_id
            .as_deref()
            .filter(|id| !id.is_empty())?;
        let scheduled_at = metadata.scheduled_time.filter(|&time| time > 0)?;
        let reveal_key = metadata.reveal_key.as_deref()?.try_into().ok()?;
        Some(Self {
            reveal_key_id: reveal_key_id.into(),
            scheduled_at,
            reveal_key: Some(ScheduledRevealKey(reveal_key)),
        })
    }

    #[cold]
    pub(crate) fn from_meta(meta: &NodeRef<'_>, from_me: bool) -> Option<Self> {
        let scheduled_at = meta.attrs().optional_u64("st").filter(|&time| time > 0)?;
        let key = meta.get_optional_child("key")?;
        let reveal_key_id = key
            .attrs()
            .optional_string("rkid")
            .filter(|id| !id.is_empty())?;
        let reveal_key = if from_me {
            let bytes = key.content_bytes()?;
            let mut raw = [0; KEY_LEN];
            if bytes.len() == raw.len() {
                raw.copy_from_slice(bytes);
            } else {
                hex::decode_to_slice(bytes, &mut raw).ok()?;
            }
            Some(ScheduledRevealKey(raw))
        } else {
            None
        };
        Some(Self {
            reveal_key_id: reveal_key_id.as_ref().into(),
            scheduled_at,
            reveal_key,
        })
    }
}

pub(crate) fn is_scheduled_meta(meta: &NodeRef<'_>) -> bool {
    meta.attrs().optional_string("type").as_deref() == Some(META_TYPE)
}

/// The conditional-reveal fields of a scheduled message, borrowed from its protobuf.
#[derive(Clone, Copy)]
pub struct ScheduledMessage<'a> {
    id: &'a str,
    iv: &'a [u8; IV_LEN],
    ciphertext: &'a [u8],
    outer_secret: Option<&'a [u8]>,
}

impl<'a> ScheduledMessage<'a> {
    pub fn from_message(message: &'a wa::Message) -> Option<Self> {
        let inner = crate::send::unwrap_message(message);
        let reveal = inner.conditional_reveal_message.as_option()?;
        if reveal.conditional_reveal_message_type
            != Some(ConditionalRevealMessageType::SCHEDULED_MESSAGE)
        {
            return None;
        }
        Some(Self {
            id: reveal
                .reveal_key_id
                .as_deref()
                .filter(|id| !id.is_empty())?,
            iv: reveal.enc_iv.as_deref()?.try_into().ok()?,
            ciphertext: reveal
                .enc_payload
                .as_deref()
                .filter(|bytes| bytes.len() > TAG_LEN)?,
            outer_secret: crate::reporting_token::extract_message_secret(inner)
                .or_else(|| crate::reporting_token::extract_message_secret(message)),
        })
    }

    pub fn reveal_key_id(&self) -> &'a str {
        self.id
    }

    /// Authenticate the ciphertext and decode the original protobuf.
    pub fn open(&self, key: &ScheduledRevealKey) -> Result<wa::Message, ScheduledCryptoError> {
        let mut plaintext =
            zeroize::Zeroizing::new(Vec::with_capacity(self.ciphertext.len() - TAG_LEN));
        aes_256_gcm_decrypt(
            key.as_bytes(),
            self.iv,
            &[],
            self.ciphertext,
            &mut plaintext,
        )?;
        let mut message = waproto::codec::message_decode(&plaintext)?;
        if let Some(secret) = self
            .outer_secret
            .filter(|secret| secret.len() == MESSAGE_SECRET_SIZE)
            && crate::reporting_token::extract_message_secret(&message).is_none()
        {
            message
                .message_context_info
                .get_or_insert_default()
                .message_secret = Some(secret.to_vec());
        }
        Ok(message)
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ScheduledCryptoError {
    #[error("scheduled message authentication or encryption failed")]
    Crypto(#[from] CryptoProviderError),
    #[error("invalid scheduled message protobuf")]
    Decode(#[from] waproto::protobuf::DecodeError),
    #[error("invalid message secret length")]
    MessageSecret,
}

pub struct SealedScheduledMessage {
    pub message: wa::Message,
    pub reveal_key: ScheduledRevealKey,
    pub reporting_content: Option<Vec<u8>>,
    pub message_secret: MessageSecret,
}

/// Encode the inner message once. Reporting covers the plaintext, while
/// both the sealed and the Signal-encrypted protobuf carry the same secret.
pub fn seal(
    mut message: wa::Message,
    reveal_key_id: String,
    rng: &mut impl rand::Rng,
) -> Result<SealedScheduledMessage, ScheduledCryptoError> {
    use rand::RngExt;

    let context = message.message_context_info.get_or_insert_default();
    let message_secret: MessageSecret = match context.message_secret.as_deref() {
        Some(bytes) => {
            MessageSecret::try_from(bytes).map_err(|_| ScheduledCryptoError::MessageSecret)?
        }
        None => {
            let secret = MessageSecret::from_bytes(rng.random());
            context.message_secret = Some(secret.as_bytes().to_vec());
            secret
        }
    };
    let reveal_key = ScheduledRevealKey(rng.random());
    let iv: [u8; IV_LEN] = rng.random();
    let mut cache = waproto::protobuf::SizeCache::new();
    let len = waproto::codec::message_compute_size(&message, &mut cache);
    let mut payload = Vec::with_capacity(len + TAG_LEN);
    waproto::codec::message_write_to(&message, &mut cache, &mut payload);
    let reporting_content = extract_reporting_token_content(&payload, REPORTING_FIELDS);
    RustCryptoProvider.aes_256_gcm_encrypt_in_place(
        reveal_key.as_bytes(),
        &iv,
        &[],
        &mut payload,
    )?;

    let mut context = wa::MessageContextInfo::default();
    context.message_secret = Some(message_secret.as_bytes().to_vec());
    if reporting_content.is_some() {
        context.reporting_token_version = Some(crate::reporting_token::REPORTING_TOKEN_VERSION);
    }
    let mut reveal = wa::message::ConditionalRevealMessage::default();
    reveal.conditional_reveal_message_type = Some(ConditionalRevealMessageType::SCHEDULED_MESSAGE);
    reveal.reveal_key_id = Some(reveal_key_id);
    reveal.enc_iv = Some(iv.to_vec());
    reveal.enc_payload = Some(payload);
    let mut outer = wa::Message::default();
    outer.conditional_reveal_message = Some(reveal).into();
    outer.message_context_info = Some(context).into();

    Ok(SealedScheduledMessage {
        message: outer,
        reveal_key,
        reporting_content,
        message_secret,
    })
}

pub fn schedule_meta(scheduled_at: u64, id: &str, key: &ScheduledRevealKey) -> Node {
    NodeBuilder::new("meta")
        .attr("type", META_TYPE)
        .attr("st", scheduled_at)
        .children([NodeBuilder::new("key")
            .attr("rkid", id)
            .bytes(key.as_bytes().to_vec())
            .build()])
        .build()
}

pub fn unschedule_meta(id: &str) -> Node {
    NodeBuilder::new("meta")
        .attr("type", META_TYPE)
        .children([NodeBuilder::new("key").attr("rkid", id).build()])
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_unpadded_protobuf_aes_gcm_vector() {
        let mut reveal = wa::message::ConditionalRevealMessage::default();
        reveal.conditional_reveal_message_type =
            Some(ConditionalRevealMessageType::SCHEDULED_MESSAGE);
        reveal.reveal_key_id = Some("vector-key".into());
        reveal.enc_iv = Some(vec![0x5a; IV_LEN]);
        reveal.enc_payload =
            Some(hex::decode("8d338c3bcb286b3e8ba2da1a3e1a8ea7f469996dd3").unwrap());
        let mut message = wa::Message::default();
        message.conditional_reveal_message = Some(reveal).into();

        let key = ScheduledRevealKey::from_bytes(std::array::from_fn(|i| i as u8));
        let envelope = ScheduledMessage::from_message(&message).unwrap();
        assert_eq!(
            envelope.open(&key).unwrap().conversation.as_deref(),
            Some("hey")
        );
        assert!(
            envelope
                .open(&ScheduledRevealKey::from_bytes([0; KEY_LEN]))
                .is_err()
        );
        message
            .conditional_reveal_message
            .get_or_insert_default()
            .enc_iv = Some(vec![0; 11]);
        assert!(ScheduledMessage::from_message(&message).is_none());
    }

    #[test]
    fn seal_preserves_secret_and_uses_the_unwrapped_content_for_reporting() {
        let mut message = wa::Message::default();
        message.conversation = Some("scheduled".into());
        message
            .message_context_info
            .get_or_insert_default()
            .message_secret = Some(vec![7; MESSAGE_SECRET_SIZE]);
        let mut rng = <rand::rngs::StdRng as rand::SeedableRng>::seed_from_u64(7);
        let sealed = seal(message.clone(), "test-id".into(), &mut rng).unwrap();
        let envelope = ScheduledMessage::from_message(&sealed.message).unwrap();
        assert_eq!(envelope.reveal_key_id(), "test-id");
        assert_eq!(envelope.open(&sealed.reveal_key).unwrap(), message);
        assert_eq!(
            crate::reporting_token::extract_message_secret(&sealed.message),
            Some([7u8; MESSAGE_SECRET_SIZE].as_slice())
        );
        assert_eq!(
            sealed.reporting_content,
            crate::reporting_token::generate_reporting_token_content(&message)
        );
    }

    #[test]
    fn schedule_and_unschedule_have_distinct_key_nodes() {
        let key = ScheduledRevealKey::from_bytes([17; 32]);
        let scheduled = schedule_meta(1234, "test-id", &key);
        let parsed = ScheduledMessageMetadata::from_meta(&scheduled.as_node_ref(), true).unwrap();
        assert_eq!(parsed.reveal_key_id, "test-id");
        assert_eq!(parsed.scheduled_at, 1234);
        assert_eq!(parsed.reveal_key.unwrap().as_bytes(), key.as_bytes());
        let incoming =
            ScheduledMessageMetadata::from_meta(&scheduled.as_node_ref(), false).unwrap();
        assert!(incoming.reveal_key.is_none());

        let cancelled = unschedule_meta("test-id");
        assert!(cancelled.attrs().optional_string("st").is_none());
        let key_node = cancelled.get_optional_child("key").unwrap();
        assert_eq!(
            key_node.attrs().optional_string("rkid").as_deref(),
            Some("test-id")
        );
        assert!(key_node.content.is_none());
    }

    #[test]
    fn history_sync_keeps_scheduled_metadata_and_created_stub() {
        let mut item = wa::WebMessageInfo::default();
        item.key.get_or_insert_default().from_me = Some(true);
        item.message_stub_type = Some(wa::web_message_info::StubType::SCHEDULED_MESSAGE_CREATED);
        let metadata = item.scheduled_message_metadata.get_or_insert_default();
        metadata.reveal_key_id = Some("history-key".into());
        metadata.reveal_key = Some(vec![9; KEY_LEN]);
        metadata.scheduled_time = Some(1234);

        let mut history = wa::HistorySync::default();
        let mut conversation = wa::Conversation::default();
        conversation.id = "12@s.whatsapp.net".into();
        let mut entry = wa::HistorySyncMsg::default();
        entry.message = Some(item).into();
        conversation.messages.push(entry);
        history.conversations.push(conversation);
        let raw = waproto::codec::history_sync_to_vec(&history);
        let decoded = waproto::codec::history_sync_decode(&raw).unwrap();
        let item = decoded.conversations[0].messages[0]
            .message
            .as_option()
            .unwrap();
        assert_eq!(
            item.message_stub_type,
            Some(wa::web_message_info::StubType::SCHEDULED_MESSAGE_CREATED)
        );
        let metadata = ScheduledMessageMetadata::from_history(item).unwrap();
        assert_eq!(metadata.scheduled_at, 1234);
        assert_eq!(metadata.reveal_key.unwrap().as_bytes(), &[9; KEY_LEN]);
    }
}
