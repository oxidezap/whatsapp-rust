//! Message metadata and envelope types.
//!
//! Open envelope enums can gain named variants. Keep `_` even when handling
//! `Unknown` explicitly; adding a named wire value must not break consumers.
//! ```compile_fail,E0004
//! use wacore::types::message::StanzaMessageType as T;
//! fn known(value: T) -> bool {
//!     match value {
//!         T::Text | T::Media | T::MediaNotify | T::Pay | T::Poll
//!         | T::Reaction | T::Event => true,
//!         T::Unknown(_) => false,
//!     }
//! }
//! ```

use crate::time::Timestamp;
use serde::{Deserialize, Serialize};
use wacore_binary::{CompactString, Jid, JidExt, MessageId, MessageServerId};

use crate::WireEnum;
use smallvec::SmallVec;

/// Identifies a specific message within a chat.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChatMessageId {
    pub chat: Jid,
    pub id: MessageId,
}

impl ChatMessageId {
    pub fn new(chat: Jid, id: MessageId) -> Self {
        Self { chat, id }
    }
}

/// Identifies a message *and who sent it*.
///
/// Message ids come from the sending client and are not unique across senders,
/// so `(chat, id)` names a message only when the sender is already known from
/// context. WA Web says the same in `MsgKey`, which serializes as
/// `[fromMe, remote, id, participant]`: two participants of one group using the
/// same id are two messages, and folding them into one drops the second.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SenderMessageId {
    pub chat: Jid,
    pub id: MessageId,
    pub sender: Jid,
}

impl SenderMessageId {
    pub fn new(chat: Jid, id: MessageId, sender: Jid) -> Self {
        Self { chat, id, sender }
    }
}

/// Addressing mode for a group (phone number vs LID).
#[derive(Debug, Clone, Copy, PartialEq, Eq, crate::WireEnum)]
pub enum AddressingMode {
    #[wire_default]
    #[wire = "pn"]
    Pn,
    #[wire = "lid"]
    Lid,
}

#[derive(Debug, Clone, PartialEq, Eq, WireEnum)]
pub enum MessageCategory {
    #[wire_default]
    #[wire = ""]
    Empty,
    #[wire = "peer"]
    Peer,
    #[wire_fallback]
    Other(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, WireEnum)]
pub enum PushPriority {
    #[wire = "high"]
    High,
    #[wire = "high_force"]
    HighForce,
}

// The wire vocabulary these three enums carry is generated from the whatspec
// enum catalog, so a variant added upstream arrives on the next sync instead of
// being noticed by hand. Re-exported here because this is where the types that
// use them live, and moving the path would break consumers for no gain.
pub use crate::types::wire_enums::{EncMediaType, PollType, StanzaMessageType};

/// Whether an envelope's declared type agrees with the server's request to
/// hide decryption failures for it.
///
/// WhatsApp Web crosses `decrypt-fail="hide"` on any `<enc>` with the
/// envelope's `type` and refuses to nack a stanza whose combination it calls
/// incoherent. The two legs are different lists: with hiding requested only a
/// reaction or a poll vote qualifies, without it the four content types do.
/// `pay` and `event` fall outside both.
///
/// This answers the question and nothing more. It drives no decision in this
/// client: what gets acknowledged, retried or nacked is unchanged by it, and a
/// caller that wants the official gate has to apply it itself.
///
/// An absent or [`Unknown`](StanzaMessageType::Unknown) type is never coherent,
/// because neither leg's list can contain it.
pub fn envelope_is_coherent(
    stanza_type: Option<&StanzaMessageType>,
    poll_type: Option<PollType>,
    decrypt_fail_mode: crate::types::events::DecryptFailMode,
) -> bool {
    let Some(stanza_type) = stanza_type else {
        return false;
    };
    match decrypt_fail_mode {
        crate::types::events::DecryptFailMode::Hide => matches!(
            (stanza_type, poll_type),
            (StanzaMessageType::Reaction, _) | (StanzaMessageType::Poll, Some(PollType::Vote))
        ),
        crate::types::events::DecryptFailMode::Show => matches!(
            stanza_type,
            StanzaMessageType::Text
                | StanzaMessageType::Media
                | StanzaMessageType::MediaNotify
                | StanzaMessageType::Poll
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, WireEnum)]
pub enum PrivacySensitiveType {
    #[wire = "1"]
    OnDemand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerMessageOptions {
    push_priority: PushPriority,
    privacy_sensitive: Option<PrivacySensitiveType>,
}

impl Default for PeerMessageOptions {
    fn default() -> Self {
        Self::high()
    }
}

impl PeerMessageOptions {
    const fn new(
        push_priority: PushPriority,
        privacy_sensitive: Option<PrivacySensitiveType>,
    ) -> Self {
        Self {
            push_priority,
            privacy_sensitive,
        }
    }

    pub const fn high() -> Self {
        Self::new(PushPriority::High, None)
    }

    pub const fn high_force() -> Self {
        Self::new(PushPriority::HighForce, None)
    }

    pub const fn high_force_on_demand() -> Self {
        Self::new(
            PushPriority::HighForce,
            Some(PrivacySensitiveType::OnDemand),
        )
    }

    pub const fn push_priority(self) -> PushPriority {
        self.push_priority
    }

    pub const fn privacy_sensitive(self) -> Option<PrivacySensitiveType> {
        self.privacy_sensitive
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct MessageSource {
    pub chat: Jid,
    pub sender: Jid,
    pub is_from_me: bool,
    pub is_group: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub addressing_mode: Option<AddressingMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_alt: Option<Jid>,
    /// Explicit alternate identity of the recipient, not of `sender`.
    /// Self-synced LID DMs populate this from a valid `peer_recipient_pn`
    /// without changing `chat`. An omitted PN is not inferred from the cache.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipient_alt: Option<Jid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broadcast_list_owner: Option<Jid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipient: Option<Jid>,
}

impl MessageSource {
    /// Our own outgoing DM to a user or bot, echoed back to this device
    /// (`is_from_me` with a `recipient`). The server's offline queue only
    /// releases these on a `<receipt type="sender">`, so they must not be
    /// cleared with a bare transport ack. Group/status/newsletter threads are
    /// excluded (`chat` is checked too, since the own-from parser derives
    /// `chat` from `recipient` and leaves `is_group` defaulted).
    pub fn is_self_fanout(&self) -> bool {
        self.is_from_me
            && self.recipient.is_some()
            && !self.is_group
            && !self.chat.is_group()
            && !self.chat.is_status_broadcast()
            && !self.chat.is_newsletter()
    }

    /// The author is a bot but the chat is not a bot chat (WA Web's
    /// `h = !chat.isBot() && author.isBot()`). WA Web clears these with a
    /// bot-invoke-response `<ack>` (`sendBotInvokeResponseAcks`), NOT a
    /// `<receipt>`, so both the success/duplicate ack path and the
    /// decrypt-failure path must route them to the bare ack, not the sender
    /// receipt, even though such an own message is also an [`Self::is_self_fanout`].
    pub fn is_bot_authored_non_bot_chat(&self) -> bool {
        !self.chat.is_bot() && self.sender.is_bot()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceSentMeta {
    pub destination_jid: String,
    pub phash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, crate::WireEnum)]
pub enum EditAttribute {
    #[wire_default]
    #[wire = ""]
    Empty,
    #[wire = "1"]
    MessageEdit,
    #[wire = "2"]
    PinInChat,
    #[wire = "3"]
    AdminEdit,
    #[wire = "7"]
    SenderRevoke,
    #[wire = "8"]
    AdminRevoke,
    #[wire_fallback]
    Unknown(String),
}

/// How an inbound message edit was authenticated before dispatch.
///
/// A secret-encrypted edit is bound to the parent author by the parent's
/// message secret and checked against the edit window before it is
/// re-wrapped into the legacy `protocol_message.edited_message` shape; a
/// legacy edit arrives as that shape directly and is authorized from the
/// envelope (author/admin, target chat, window when the parent time is
/// retained). The two are indistinguishable in the proto alone, hence this
/// marker on [`InboundMessage`](super::events::InboundMessage).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[non_exhaustive]
#[serde(rename_all = "snake_case")]
pub enum MessageEditOrigin {
    Legacy,
    SecretValidated,
}

impl From<String> for EditAttribute {
    fn from(s: String) -> Self {
        Self::from(s.as_str())
    }
}

impl EditAttribute {
    /// Returns the wire-format string value for the edit attribute.
    /// Preserves the original wire value for Unknown variants.
    pub fn to_string_val(&self) -> &str {
        self.as_str()
    }

    /// Wire `edit` value derived from a fully-constructed message body.
    /// Mirrors WAWebSendMsgCommonApi.editAttribute. Used both for the initial
    /// send (so the outer `<message>` carries the right attribute) and for the
    /// retry-resend path (which has no other signal source than the cached
    /// protobuf).
    ///
    /// `from_me` for the protocolMessage Revoke branch comes from
    /// `protocolMessage.key.fromMe` as a proxy for the `subtype` argument WA
    /// Web threads through from the MessageRecord. The convention is that an
    /// admin revoking someone else's message sets `fromMe=false`.
    pub fn infer_from_message(msg: &waproto::whatsapp::Message) -> Option<Self> {
        use waproto::whatsapp::message::protocol_message::Type as ProtocolType;
        use waproto::whatsapp::message::secret_encrypted_message::SecretEncType;

        let msg = crate::send::unwrap_message(msg);

        if msg.pin_in_chat_message.is_set() {
            return Some(Self::PinInChat);
        }
        if msg.edited_message.is_set() {
            return Some(Self::MessageEdit);
        }
        if let Some(pm) = msg.protocol_message.as_option() {
            if pm.r#type == Some(ProtocolType::MESSAGE_UNSCHEDULE) {
                return Some(Self::SenderRevoke);
            }
            if pm.r#type == Some(ProtocolType::REVOKE) {
                let from_me = pm.key.as_option().and_then(|k| k.from_me).unwrap_or(false);
                return Some(if from_me {
                    Self::SenderRevoke
                } else {
                    Self::AdminRevoke
                });
            }
            if pm.r#type == Some(ProtocolType::MESSAGE_EDIT) || pm.edited_message.is_set() {
                return Some(Self::MessageEdit);
            }
        }
        if let Some(sec) = msg.secret_encrypted_message.as_option()
            && let Some(enc_type) = sec.secret_enc_type
            && (enc_type == SecretEncType::MESSAGE_EDIT || enc_type == SecretEncType::EVENT_EDIT)
        {
            return Some(Self::MessageEdit);
        }
        // Reaction with empty text == sender-revoke of a previous reaction.
        if let Some(react) = msg.reaction_message.as_option()
            && react.text.as_deref() == Some("")
        {
            return Some(Self::SenderRevoke);
        }
        // KeepInChat UNDO_KEEP_FOR_ALL is a sender-revoke at the wire level.
        if let Some(keep) = msg.keep_in_chat_message.as_option()
            && keep.key.as_option().and_then(|k| k.from_me) == Some(true)
            && keep.keep_type == Some(waproto::whatsapp::KeepType::UNDO_KEEP_FOR_ALL)
        {
            return Some(Self::SenderRevoke);
        }
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, WireEnum)]
pub enum BotEditType {
    #[wire = "first"]
    First,
    #[wire = "inner"]
    Inner,
    #[wire = "last"]
    Last,
}

impl BotEditType {
    /// Parse the wire string from the `<bot edit="…">` attribute.
    pub fn from_wire(s: &str) -> Option<Self> {
        Self::try_from(s).ok()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MsgBotInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit_type: Option<BotEditType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit_target_id: Option<MessageId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit_sender_timestamp_ms: Option<Timestamp>,
}

/// The `<reporting>` payloads: a 16 or 20 byte tag, a 16 byte token. Both fit
/// inline, so a message that carries reporting data does not pay a heap
/// allocation per payload for bytes this client only stores and hands back.
pub type ReportingBytes = SmallVec<[u8; 20]>;

/// The short `<meta>` attributes are `CompactString`: a message id is 22 wire
/// characters and the rest are short keywords ("add_on", "default"), so all of
/// them live in the 24 inline bytes and parsing a `<meta>` child allocates
/// nothing for them.
#[derive(Debug, Clone, Default, Serialize)]
pub struct MsgMetaInfo {
    /// Whether the parsed status envelope permits a processing-result NACK.
    pub status_can_nack: bool,
    /// Group status classification from dispatch or `<meta is_group_status="true">`.
    pub is_group_status: bool,
    /// Wire session scope. Unknown values remain absent, as in the Web enum cast.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_scope: Option<CompactString>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_id: Option<CompactString>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_sender: Option<Jid>,
    /// `<meta target_chat_jid="…">` — present when the bot reply addresses a
    /// chat distinct from the stanza-level `from` (used for msmsg secret
    /// lookup; see WA Web `decryptMsmsgBotMessage`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_chat: Option<Jid>,
    /// `<meta thread_msg_id="…">`: the message this one threads under, for a
    /// stanza the server routes into an existing thread.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_message_id: Option<CompactString>,
    /// `<meta thread_msg_sender_jid="…">`: who authored
    /// [`thread_message_id`](Self::thread_message_id). Absent whenever that is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_message_sender_jid: Option<Jid>,
    /// `<meta polltype="…">`: which stage of a poll's lifecycle the envelope
    /// carries.
    ///
    /// Read only when the envelope declares [`StanzaMessageType::Poll`], so a
    /// `<meta polltype>` on any other type is ignored rather than recorded. An
    /// unrecognized value is `None`, indistinguishable from the attribute being
    /// absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poll_type: Option<PollType>,
    /// `<meta content_type=...>` attr. Server marks reactions/edits as
    /// `"add_on"`; mirrors `WAWebHandleMsgParser` b()'s metadata read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<CompactString>,
    /// `<meta appdata=...>` attr. `"default"` is the only observed value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub appdata: Option<CompactString>,
    /// `<reporting><reporting_tag>` content bytes (16 or 20). Pre-requisite
    /// for the server-side report-abuse flow.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reporting_tag: Option<ReportingBytes>,
    /// `<reporting><reporting_token>` content bytes (16). Pre-requisite
    /// for the server-side report-abuse flow.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reporting_token: Option<ReportingBytes>,
    /// `v` attr on `<reporting_token>`. WA Web defaults to 1 when missing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reporting_token_version: Option<i64>,
    /// `<reporting validation_policy="…">`: what the server asks the receiver to
    /// do with a message whose token is missing or invalid. Kept verbatim because
    /// WA Web's enum is still moving: 2.3000.1054751086 lists
    /// `log_missing_reporting_token` and `drop_{missing,invalid}_reporting_token`,
    /// a later bundle replaced the two drops with `reject`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reporting_validation_policy: Option<CompactString>,
    /// Schedule information accompanying a conditional-reveal envelope.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled: Option<Box<crate::scheduled::ScheduledMessageMetadata>>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct MessageInfo {
    /// The original envelope was a top-level non-newsletter `<status>`.
    /// This does not change the sender or chat into a direct-message address.
    pub is_status_stanza: bool,
    pub source: MessageSource,
    pub id: MessageId,
    /// Legacy range-filtered server id; zero also represents absence. Prefer
    /// `newsletter_server_id` for lossless newsletter addressing.
    pub server_id: MessageServerId,
    /// Newsletter envelope `server_id`, retaining every representable number.
    /// Absence remains absent and zero is a number, not a sentinel.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newsletter_server_id: Option<u64>,
    /// The envelope's `type` attribute. `None` when the stanza carried none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#type: Option<StanzaMessageType>,
    /// The sender's `notify` display name. Inline up to 24 bytes, which
    /// covers most names, so a message does not allocate for it.
    pub push_name: CompactString,
    #[serde(serialize_with = "crate::time::serde_seconds::serialize")]
    pub timestamp: Timestamp,
    pub category: MessageCategory,
    pub multicast: bool,
    /// The `mediatype` the stanza's `<enc>` nodes declared, aggregated to one
    /// value per message.
    ///
    /// A fan-out stanza carries one `<enc>` per device and the attribute is a
    /// property of the message, not of a device copy, so the first `<enc>` that
    /// carries one wins in the order the client enumerates them: the direct
    /// `<enc>` children first, then this device's under `<participants><to>`.
    /// Divergent values across a fan-out are not reconciled and the later ones
    /// are dropped; a consumer that needs per-node values reads them from
    /// [`DecryptedPayload`](crate::types::events::DecryptedPayload).
    ///
    /// Those fan-out nodes are a wider source than WA Web's parser, which maps
    /// only the direct `<enc>` children. The two agree on every stanza seen so
    /// far, since the attribute describes the message and every device copy
    /// repeats it, so the wider read only fills the field on a stanza whose
    /// direct children carry nothing.
    ///
    /// `None` when no `<enc>` carried the attribute.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_type: Option<EncMediaType>,
    pub edit: EditAttribute,
    /// The `<bot>` child. Boxed: most messages carry none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bot_info: Option<Box<MsgBotInfo>>,
    /// The `<meta>` and `<reporting>` children, `None` when the stanza carries
    /// neither. Boxed: it is 280 bytes of mostly-absent fields, and every
    /// `MessageInfo` is retained per message through the commit batch and
    /// every consumer that keeps a message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta_info: Option<Box<MsgMetaInfo>>,
    /// Decoded `<verified_name>` child cert of business senders; the display
    /// name is in `.name`. Boxed: most messages carry none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_name: Option<Box<crate::stanza::business::VerifiedName>>,
    /// Set on a self-fanout of an own outgoing message. Boxed: rare.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_sent_meta: Option<Box<DeviceSentMeta>>,
    /// Whether this message was delivered during offline sync.
    pub is_offline: bool,
    /// Set when this message was recovered via PDO rather than normal decryption.
    /// Contains the PDO request message ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable_request_id: Option<String>,
    /// Server-store timestamp in microseconds (envelope `sts` attr). Used by
    /// WA Web for read-self watermark ordering across companion devices.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_timestamp_us: Option<i64>,
    /// Envelope `verified_level` attr (e.g. "unknown"/"low"/"high"). For
    /// business messages this is the server-asserted verification tier; for
    /// regular messages it is absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_level: Option<String>,
    /// Envelope `verified_name` int attr (business name certificate serial).
    /// Separate from the `verified_name` child cert bytes already on this
    /// struct.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_name_serial: Option<i64>,
    /// Raw parsed envelope `peer_recipient_pn`. For a valid self-synced LID
    /// DM, `source.recipient_alt` associates this PN with the explicit peer.
    /// This field alone does not establish an identity pair or change routing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_recipient_pn: Option<Jid>,
    /// Broadcast-contact-list recipients from `<participants><to jid>` on an
    /// incoming broadcast/status stanza. Populated only for broadcasts; used to
    /// validate a `deviceSentMessage.phash` (WA Web `validateBclHash`). Empty
    /// otherwise.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub bcl_participants: Vec<Jid>,
    /// Usernames the envelope carried. Boxed: most messages carry none.
    /// Read them through [`sender_username`](Self::sender_username) and
    /// [`recipient_username`](Self::recipient_username).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usernames: Option<Box<MessageUsernames>>,
}

/// Usernames named on a `<message>` envelope. Each is the bare handle,
/// without the display-only `@`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct MessageUsernames {
    /// Username of [`MessageSource::sender`]: `username` on a one-to-one or
    /// Status message, `participant_username` on a group or broadcast-list
    /// message (`WAWebHandleMsgParser`, `WAWebLearnUsernamesFromIncomingMsg`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender: Option<CompactString>,
    /// Username of the peer on our own one-to-one message synced from another
    /// device, from `peer_recipient_username`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipient: Option<CompactString>,
}

impl MessageUsernames {
    /// `None` when neither username is present, so a message without any
    /// allocates nothing.
    pub fn boxed(
        sender: Option<CompactString>,
        recipient: Option<CompactString>,
    ) -> Option<Box<Self>> {
        (sender.is_some() || recipient.is_some()).then(|| {
            Box::new(
                Self::builder()
                    .maybe_sender(sender)
                    .maybe_recipient(recipient)
                    .build(),
            )
        })
    }
}

impl crate::stats::HeapSize for MessageUsernames {
    fn heap_bytes(&self) -> usize {
        use crate::stats::HeapSize;
        [&self.sender, &self.recipient]
            .iter()
            .filter_map(|username| username.as_ref())
            .map(HeapSize::heap_bytes)
            .sum()
    }
}

impl crate::stats::HeapSize for MessageSource {
    fn heap_bytes(&self) -> usize {
        use crate::stats::HeapSize;
        self.chat.heap_bytes()
            + self.sender.heap_bytes()
            + [
                &self.sender_alt,
                &self.recipient_alt,
                &self.broadcast_list_owner,
                &self.recipient,
            ]
            .iter()
            .filter_map(|jid| jid.as_ref())
            .map(HeapSize::heap_bytes)
            .sum::<usize>()
    }
}

impl crate::stats::HeapSize for MsgBotInfo {
    fn heap_bytes(&self) -> usize {
        use crate::stats::HeapSize;
        self.edit_target_id.as_ref().map_or(0, HeapSize::heap_bytes)
    }
}

impl crate::stats::HeapSize for MsgMetaInfo {
    fn heap_bytes(&self) -> usize {
        use crate::stats::HeapSize;
        let spilled = |bytes: &Option<ReportingBytes>| {
            bytes
                .as_ref()
                .filter(|b| b.spilled())
                .map_or(0, |b| b.capacity())
        };
        [
            &self.session_scope,
            &self.target_id,
            &self.thread_message_id,
            &self.content_type,
            &self.appdata,
            &self.reporting_validation_policy,
        ]
        .iter()
        .filter_map(|s| s.as_ref())
        .map(HeapSize::heap_bytes)
        .sum::<usize>()
            + [
                &self.target_sender,
                &self.target_chat,
                &self.thread_message_sender_jid,
            ]
            .iter()
            .filter_map(|jid| jid.as_ref())
            .map(HeapSize::heap_bytes)
            .sum::<usize>()
            + spilled(&self.reporting_tag)
            + spilled(&self.reporting_token)
            + self.scheduled.as_ref().map_or(0, |metadata| {
                size_of_val(metadata.as_ref()) + metadata.reveal_key_id.heap_bytes()
            })
    }
}

impl crate::stats::HeapSize for DeviceSentMeta {
    fn heap_bytes(&self) -> usize {
        self.destination_jid.heap_bytes() + self.phash.heap_bytes()
    }
}

/// Every allocation the message owns, the boxed sub-structs and the fallback
/// enum payloads included. All of them are absent on the overwhelming majority
/// of messages, but a buffer that retains whole messages
/// (`offline_receipt_buffer`) is exactly where a report that skipped them would
/// read quietest while it grows.
impl crate::stats::HeapSize for MessageInfo {
    fn heap_bytes(&self) -> usize {
        use crate::stats::HeapSize;
        fn boxed<T: HeapSize>(value: &Option<Box<T>>) -> usize {
            value
                .as_ref()
                .map_or(0, |v| size_of::<T>() + v.heap_bytes())
        }
        self.source.heap_bytes()
            + self.id.heap_bytes()
            + self.push_name.heap_bytes()
            + match &self.category {
                MessageCategory::Other(value) => value.heap_bytes(),
                _ => 0,
            }
            + match &self.edit {
                EditAttribute::Unknown(value) => value.heap_bytes(),
                _ => 0,
            }
            + boxed(&self.bot_info)
            + boxed(&self.meta_info)
            + boxed(&self.verified_name)
            + boxed(&self.device_sent_meta)
            + boxed(&self.usernames)
            + self
                .unavailable_request_id
                .as_ref()
                .map_or(0, HeapSize::heap_bytes)
            + self.verified_level.as_ref().map_or(0, HeapSize::heap_bytes)
            + self
                .peer_recipient_pn
                .as_ref()
                .map_or(0, HeapSize::heap_bytes)
            + self.bcl_participants.capacity() * size_of::<Jid>()
            + self
                .bcl_participants
                .iter()
                .map(HeapSize::heap_bytes)
                .sum::<usize>()
    }
}

/// What [`MessageInfo::meta`] hands out for a stanza that carried no `<meta>`
/// or `<reporting>` child: every field `None`, shared by every such message.
static EMPTY_META: std::sync::LazyLock<MsgMetaInfo> =
    std::sync::LazyLock::new(MsgMetaInfo::default);

impl MessageInfo {
    /// Delivery receipt class is independent of the transport envelope tag.
    pub fn has_status_receipt_class(&self) -> bool {
        self.source.chat.is_status_broadcast()
            || self
                .meta_info
                .as_deref()
                .is_some_and(|meta| meta.is_group_status)
    }
    /// Web `WAWebStatusSessionGatingUtils`: the envelope tag alone does not
    /// select a split session. Group statuses additionally require scope metadata.
    pub fn uses_status_session(&self, receiver_state: i64) -> bool {
        let meta = self.meta_info.as_deref();
        let explicit_status = meta.and_then(|meta| meta.session_scope.as_deref()) == Some("status");
        let context = self.source.chat.is_status_broadcast()
            || meta.is_some_and(|meta| meta.is_group_status) && explicit_status;
        context
            && match receiver_state {
                1 | 2 => explicit_status,
                3 => true,
                _ => false,
            }
    }
    /// The `<meta>` and `<reporting>` data, or an all-`None` one when the
    /// stanza carried neither. Readers that only look at a field go through
    /// here; [`meta_info`](Self::meta_info) itself is `None` in that case so
    /// the common message does not allocate it.
    pub fn meta(&self) -> &MsgMetaInfo {
        self.meta_info.as_deref().unwrap_or(&EMPTY_META)
    }

    /// Username of `source.sender`, when the envelope carried one.
    pub fn sender_username(&self) -> Option<&str> {
        self.usernames.as_deref()?.sender.as_deref()
    }

    /// Username of the peer of our own one-to-one message synced from another
    /// device, when the envelope carried one.
    pub fn recipient_username(&self) -> Option<&str> {
        self.usernames.as_deref()?.recipient.as_deref()
    }

    /// WA Web: expired status messages (>24h) are silently dropped — no retry receipts,
    /// no undecryptable events. Matches `WAWebMsgProcessingDecryptionHandler.E()`.
    pub fn is_expired_status(&self) -> bool {
        self.is_expired_status_with(crate::time::now_utc)
    }

    /// Evaluate the status age against the supplied clock. The closure is
    /// called only for status broadcasts; exactly 24 hours is still valid.
    pub fn is_expired_status_with(&self, now: impl FnOnce() -> Timestamp) -> bool {
        self.source.chat.is_status_broadcast()
            && now()
                .duration_since(self.timestamp)
                .is_some_and(|age| age > core::time::Duration::from_secs(86_400))
    }
}

#[cfg(test)]
mod status_session_tests {
    use super::*;

    #[test]
    fn status_session_selection_respects_context_metadata_and_receiver_state() {
        for chat in [
            "status@broadcast",
            "120363000000000001@g.us",
            "15550000002@s.whatsapp.net",
        ] {
            for group_status in [false, true] {
                for scope in [None, Some("default"), Some("status"), Some("pq")] {
                    for state in [-1, 0, 1, 2, 3, 4] {
                        let mut info = MessageInfo::default();
                        info.source.chat = chat.parse().unwrap();
                        info.is_status_stanza = true;
                        info.meta_info = Some(Box::new(MsgMetaInfo {
                            is_group_status: group_status,
                            session_scope: scope.map(CompactString::from),
                            ..Default::default()
                        }));
                        let context =
                            chat == "status@broadcast" || group_status && scope == Some("status");
                        let expected = context
                            && (state == 3 || matches!(state, 1 | 2) && scope == Some("status"));
                        assert_eq!(
                            info.uses_status_session(state),
                            expected,
                            "chat={chat}, group={group_status}, scope={scope:?}, state={state}"
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use waproto::protobuf::MessageField;

    #[test]
    fn status_expiry_uses_the_selected_clock_and_keeps_the_exact_boundary() {
        let at = Timestamp::from_secs(1_700_000_000).unwrap();
        let mut info = MessageInfo {
            timestamp: at,
            ..Default::default()
        };
        assert!(!info.is_expired_status_with(|| panic!("direct message read status clock")));
        info.source.chat = "status@broadcast".parse().unwrap();
        assert!(!info.is_expired_status_with(|| {
            at.checked_add(core::time::Duration::from_secs(86_400))
                .unwrap()
        }));
        assert!(info.is_expired_status_with(|| {
            at.checked_add(core::time::Duration::from_millis(86_400_001))
                .unwrap()
        }));
        assert!(!info.is_expired_status_with(|| {
            at.checked_sub(core::time::Duration::from_millis(1))
                .unwrap()
        }));
    }

    /// The stanza parser reads `edit` as a borrowed attribute and parses it
    /// directly. That is only safe while the borrowed and owned constructors
    /// agree on every input, including the `Unknown` fallback that is the one
    /// case actually needing an allocation.
    #[test]
    fn edit_attribute_parses_identically_from_borrowed_and_owned() {
        for wire in ["", "1", "2", "3", "7", "8", "0", "99", "revogação", " 7"] {
            assert_eq!(
                EditAttribute::from(wire),
                EditAttribute::from(wire.to_owned()),
                "mismatch for {wire:?}"
            );
        }
        assert_eq!(EditAttribute::from("7"), EditAttribute::SenderRevoke);
        // An unrecognized value must keep its exact wire bytes so the resend
        // path can echo them back verbatim.
        assert_eq!(
            EditAttribute::from("99"),
            EditAttribute::Unknown("99".to_owned())
        );
    }

    /// The fallback enum payloads and the boxed sub-structs are the only places
    /// a `MessageInfo` can hold an allocation the report would otherwise miss.
    #[test]
    fn message_info_heap_bytes_counts_the_fallback_strings_and_boxed_metadata() {
        use crate::stanza::business::VerifiedName;
        use crate::stats::HeapSize;

        let baseline = MessageInfo::default().heap_bytes();

        let category = "some-category";
        let edit = "99";
        let business = "Fictitious Business";
        let certificate = vec![0u8; 64];
        let target_id = "a-target-id-longer-than-twenty-four-bytes";
        let destination = "19045550180@s.whatsapp.net";

        let mut info = MessageInfo {
            category: MessageCategory::Other(category.to_owned()),
            edit: EditAttribute::Unknown(edit.to_owned()),
            ..Default::default()
        };
        info.verified_name = Some(Box::new(VerifiedName {
            name: Some(business.to_owned()),
            serial: None,
            issuer: None,
            verified_level: None,
            certificate: Some(certificate.clone()),
        }));
        info.meta_info = Some(Box::new(MsgMetaInfo {
            target_id: Some(target_id.into()),
            ..Default::default()
        }));
        info.device_sent_meta = Some(Box::new(DeviceSentMeta {
            destination_jid: destination.to_owned(),
            phash: String::new(),
        }));

        let expected = baseline
            + category.len()
            + edit.len()
            + size_of::<VerifiedName>()
            + business.len()
            + certificate.capacity()
            + size_of::<MsgMetaInfo>()
            + target_id.len()
            + size_of::<DeviceSentMeta>()
            + destination.len();
        assert_eq!(info.heap_bytes(), expected);
    }

    #[test]
    fn message_info_serde_omits_only_absent_optional_fields() {
        let mut info = MessageInfo::default();
        info.source.sender_alt = Some("15550000001@lid".parse().unwrap());
        info.meta_info = Some(Box::new(MsgMetaInfo {
            target_id: Some("TARGET".into()),
            ..Default::default()
        }));
        info.unavailable_request_id = Some("REQUEST".to_owned());

        let serialized = serde_json::to_value(info).expect("serialize message info");
        let root = serialized.as_object().expect("message info object");
        let source = root
            .get("source")
            .expect("serialized message info should contain source")
            .as_object()
            .expect("message source object");
        let meta = root
            .get("meta_info")
            .expect("serialized message info should contain meta_info")
            .as_object()
            .expect("message meta object");

        assert!(source.contains_key("sender_alt"));
        assert!(!source.contains_key("recipient_alt"));
        assert!(meta.contains_key("target_id"));
        assert!(!meta.contains_key("target_sender"));
        assert!(root.contains_key("unavailable_request_id"));
        assert!(!root.contains_key("bot_info"));
        assert!(!root.contains_key("verified_name"));
        assert!(!root.contains_key("device_sent_meta"));
        assert_eq!(
            root.get("timestamp").and_then(|value| value.as_i64()),
            Some(0)
        );
    }

    #[test]
    fn is_self_fanout_matches_only_own_dm_with_recipient() {
        let bot = MessageSource {
            chat: "200000000000002@bot".parse().unwrap(),
            sender: "100000000000001@lid".parse().unwrap(),
            recipient: Some("200000000000002@bot".parse().unwrap()),
            is_from_me: true,
            ..Default::default()
        };
        assert!(bot.is_self_fanout(), "own prompt to a @bot");

        let mut user = bot.clone();
        user.chat = "300000000000003@lid".parse().unwrap();
        user.recipient = Some("300000000000003@lid".parse().unwrap());
        assert!(user.is_self_fanout(), "own DM to a user");

        let mut incoming = bot.clone();
        incoming.is_from_me = false;
        assert!(!incoming.is_self_fanout(), "incoming is not a self-fanout");

        let mut note = bot.clone();
        note.recipient = None;
        assert!(!note.is_self_fanout(), "recipient-less self-note");

        // Load-bearing guard: the own-from parser leaves is_group=false and
        // derives chat from recipient, so a group/status/newsletter self-echo
        // must be excluded by the chat-based checks alone.
        let mut group_chat = bot.clone();
        group_chat.chat = "120363021033254949@g.us".parse().unwrap();
        group_chat.recipient = Some("120363021033254949@g.us".parse().unwrap());
        assert!(!group_chat.is_group);
        assert!(
            !group_chat.is_self_fanout(),
            "group chat excluded by chat.is_group() even with is_group=false"
        );

        let mut group_flag = bot.clone();
        group_flag.is_group = true;
        assert!(!group_flag.is_self_fanout(), "is_group flag excludes");

        let mut status = bot.clone();
        status.chat = "status@broadcast".parse().unwrap();
        assert!(!status.is_self_fanout(), "status broadcast excluded");

        let mut newsletter = bot.clone();
        newsletter.chat = "120363298765432100@newsletter".parse().unwrap();
        assert!(!newsletter.is_self_fanout(), "newsletter excluded");
    }

    #[test]
    fn is_bot_authored_non_bot_chat_matches_wa_web() {
        // WA Web aborts the retry receipt only when `!to.isBot() && participant.isBot()`,
        // with participant == null for DMs. A bot DM (chat == sender == bot) must therefore
        // NOT be suppressed; only a bot reply inside a non-bot group is.
        let bot_dm = MessageSource {
            chat: "200000000000002@bot".parse().unwrap(),
            sender: "200000000000002@bot".parse().unwrap(),
            ..Default::default()
        };
        assert!(
            !bot_dm.is_bot_authored_non_bot_chat(),
            "bot DM must not be suppressed (WA Web sends the retry)"
        );

        let group_bot = MessageSource {
            chat: "120363021033254949@g.us".parse().unwrap(),
            sender: "200000000000002@bot".parse().unwrap(),
            is_group: true,
            ..Default::default()
        };
        assert!(
            group_bot.is_bot_authored_non_bot_chat(),
            "bot reply in a non-bot group is suppressed"
        );

        let user_dm = MessageSource {
            chat: "300000000000003@lid".parse().unwrap(),
            sender: "300000000000003@lid".parse().unwrap(),
            ..Default::default()
        };
        assert!(
            !user_dm.is_bot_authored_non_bot_chat(),
            "normal user DM is never suppressed"
        );
    }

    #[test]
    fn test_edit_attribute_parsing_and_serialization() {
        // Test all known edit attribute values
        let attrs = vec![
            ("", EditAttribute::Empty),
            ("1", EditAttribute::MessageEdit),
            ("2", EditAttribute::PinInChat),
            ("3", EditAttribute::AdminEdit),
            ("7", EditAttribute::SenderRevoke),
            ("8", EditAttribute::AdminRevoke),
        ];

        for (string_val, expected_attr) in attrs {
            let parsed = EditAttribute::from(string_val.to_string());
            assert_eq!(parsed, expected_attr);
            assert_eq!(parsed.to_string_val(), string_val);
        }

        // Unknown values should be preserved (round-trip the wire value)
        assert_eq!(
            EditAttribute::from("99".to_string()),
            EditAttribute::Unknown("99".to_string())
        );
        assert_eq!(
            EditAttribute::Unknown("anything".to_string()).to_string_val(),
            "anything"
        );
    }

    #[test]
    fn peer_message_options_wire_values_match_stanza_attrs() {
        // These literals are owned by the WireEnum attributes above; stanza
        // builders consume the generated as_str() values directly.
        assert_eq!(PushPriority::High.as_str(), "high");
        assert_eq!(PushPriority::HighForce.as_str(), "high_force");
        assert_eq!(PrivacySensitiveType::OnDemand.as_str(), "1");

        let default = PeerMessageOptions::high();
        assert_eq!(default, PeerMessageOptions::default());
        assert_eq!(default.push_priority(), PushPriority::High);
        assert_eq!(default.privacy_sensitive(), None);

        let high_force = PeerMessageOptions::high_force();
        assert_eq!(high_force.push_priority(), PushPriority::HighForce);
        assert_eq!(high_force.privacy_sensitive(), None);

        let on_demand = PeerMessageOptions::high_force_on_demand();
        assert_eq!(on_demand.push_priority(), PushPriority::HighForce);
        assert_eq!(
            on_demand.privacy_sensitive(),
            Some(PrivacySensitiveType::OnDemand)
        );
    }

    #[test]
    fn test_decrypt_fail_hide_logic_for_edits() {
        // Exercise the real rule; both revoke kinds are excluded (WA Web never
        // hides REVOKE and the server drops revokes carrying the attribute).
        let plain = {
            let mut proto_ = waproto::whatsapp::Message::default();
            proto_.conversation = Some("hi".into());
            proto_
        };
        let hide = |e: EditAttribute| {
            crate::send::decrypt_fail_visibility_for_send(Some(&e), &plain).is_hidden()
        };

        assert!(hide(EditAttribute::MessageEdit));
        assert!(hide(EditAttribute::PinInChat));
        assert!(hide(EditAttribute::AdminEdit));

        assert!(!hide(EditAttribute::SenderRevoke));
        assert!(!hide(EditAttribute::Empty));
        assert!(!hide(EditAttribute::AdminRevoke));
    }

    #[test]
    fn infer_from_message_admin_revoke() {
        let msg = {
            let mut proto_ = waproto::whatsapp::Message::default();
            proto_.protocol_message = MessageField::some({
                let mut proto_ = waproto::whatsapp::message::ProtocolMessage::default();
                proto_.key = MessageField::some({
                    let mut proto_ = waproto::whatsapp::MessageKey::default();
                    proto_.from_me = Some(false);
                    proto_
                });
                proto_.r#type = Some(waproto::whatsapp::message::protocol_message::Type::REVOKE);
                proto_
            });
            proto_
        };
        assert_eq!(
            EditAttribute::infer_from_message(&msg),
            Some(EditAttribute::AdminRevoke)
        );
    }

    #[test]
    fn infer_from_message_sender_revoke() {
        let msg = {
            let mut proto_ = waproto::whatsapp::Message::default();
            proto_.protocol_message = MessageField::some({
                let mut proto_ = waproto::whatsapp::message::ProtocolMessage::default();
                proto_.key = MessageField::some({
                    let mut proto_ = waproto::whatsapp::MessageKey::default();
                    proto_.from_me = Some(true);
                    proto_
                });
                proto_.r#type = Some(waproto::whatsapp::message::protocol_message::Type::REVOKE);
                proto_
            });
            proto_
        };
        assert_eq!(
            EditAttribute::infer_from_message(&msg),
            Some(EditAttribute::SenderRevoke)
        );
    }

    #[test]
    fn infer_from_message_top_level_edit() {
        let msg = {
            let mut proto_ = waproto::whatsapp::Message::default();
            proto_.edited_message = MessageField::some({
                let mut proto_ = waproto::whatsapp::message::FutureProofMessage::default();
                proto_.message = MessageField::some(waproto::whatsapp::Message::default());
                proto_
            });
            proto_
        };
        assert_eq!(
            EditAttribute::infer_from_message(&msg),
            Some(EditAttribute::MessageEdit)
        );
    }

    #[test]
    fn infer_from_message_legacy_edit() {
        let msg = {
            let mut proto_ = waproto::whatsapp::Message::default();
            proto_.protocol_message = MessageField::some({
                let mut proto_ = waproto::whatsapp::message::ProtocolMessage::default();
                proto_.edited_message = MessageField::some(waproto::whatsapp::Message::default());
                proto_
            });
            proto_
        };
        assert_eq!(
            EditAttribute::infer_from_message(&msg),
            Some(EditAttribute::MessageEdit)
        );
    }

    #[test]
    fn infer_from_message_message_edit_sender() {
        let msg = {
            let mut proto_ = waproto::whatsapp::Message::default();
            proto_.protocol_message = MessageField::some({
                let mut proto_ = waproto::whatsapp::message::ProtocolMessage::default();
                proto_.key = MessageField::some({
                    let mut proto_ = waproto::whatsapp::MessageKey::default();
                    proto_.from_me = Some(true);
                    proto_
                });
                proto_.r#type =
                    Some(waproto::whatsapp::message::protocol_message::Type::MESSAGE_EDIT);
                proto_.edited_message = MessageField::some(waproto::whatsapp::Message::default());
                proto_
            });
            proto_
        };
        assert_eq!(
            EditAttribute::infer_from_message(&msg),
            Some(EditAttribute::MessageEdit)
        );
    }

    #[test]
    fn infer_from_message_plain_returns_none() {
        let msg = {
            let mut proto_ = waproto::whatsapp::Message::default();
            proto_.conversation = Some("plain".into());
            proto_
        };
        assert_eq!(EditAttribute::infer_from_message(&msg), None);
    }

    #[test]
    fn infer_from_message_unwraps_neutral_wrappers() {
        let inner_revoke = {
            let mut proto_ = waproto::whatsapp::Message::default();
            proto_.protocol_message = MessageField::some({
                let mut proto_ = waproto::whatsapp::message::ProtocolMessage::default();
                proto_.key = MessageField::some({
                    let mut proto_ = waproto::whatsapp::MessageKey::default();
                    proto_.from_me = Some(false);
                    proto_
                });
                proto_.r#type = Some(waproto::whatsapp::message::protocol_message::Type::REVOKE);
                proto_
            });
            proto_
        };
        let wrapped = {
            let mut proto_ = waproto::whatsapp::Message::default();
            proto_.ephemeral_message = MessageField::some({
                let mut proto_ = waproto::whatsapp::message::FutureProofMessage::default();
                proto_.message = MessageField::some(inner_revoke);
                proto_
            });
            proto_
        };
        assert_eq!(
            EditAttribute::infer_from_message(&wrapped),
            Some(EditAttribute::AdminRevoke)
        );

        // Same for pin wrapped in view_once and device_sent (double nesting).
        let inner_pin = {
            let mut proto_ = waproto::whatsapp::Message::default();
            proto_.pin_in_chat_message =
                MessageField::some(waproto::whatsapp::message::PinInChatMessage::default());
            proto_
        };
        let wrapped_pin = {
            let mut proto_ = waproto::whatsapp::Message::default();
            proto_.device_sent_message = MessageField::some({
                let mut proto_ = waproto::whatsapp::message::DeviceSentMessage::default();
                proto_.destination_jid = Some(String::new());
                proto_.message = MessageField::some({
                    let mut proto_ = waproto::whatsapp::Message::default();
                    proto_.view_once_message = MessageField::some({
                        let mut proto_ = waproto::whatsapp::message::FutureProofMessage::default();
                        proto_.message = MessageField::some(inner_pin);
                        proto_
                    });
                    proto_
                });
                proto_
            });
            proto_
        };
        assert_eq!(
            EditAttribute::infer_from_message(&wrapped_pin),
            Some(EditAttribute::PinInChat)
        );
    }

    /// The full cross product of envelope type against the hide flag, so a
    /// change to either leg's list shows up as a diff here rather than as a
    /// quiet behaviour change. `pay` and `event` are listed explicitly: they
    /// are the two types that fall outside both legs.
    #[test]
    fn coherence_covers_both_legs_of_the_rule() {
        use crate::types::events::DecryptFailMode::{Hide, Show};
        use StanzaMessageType as T;

        let cases: &[(T, Option<PollType>, bool, bool)] = &[
            // (type, polltype, coherent when hidden, coherent when shown)
            (T::Text, None, false, true),
            (T::Media, None, false, true),
            (T::MediaNotify, None, false, true),
            (T::Pay, None, false, false),
            (T::Poll, None, false, true),
            (T::Poll, Some(PollType::Vote), true, true),
            (T::Poll, Some(PollType::Creation), false, true),
            (T::Reaction, None, true, false),
            (T::Reaction, Some(PollType::Vote), true, false),
            (T::Event, None, false, false),
            (T::Unknown("archive".to_owned()), None, false, false),
        ];

        for (stanza_type, poll_type, when_hidden, when_shown) in cases {
            assert_eq!(
                envelope_is_coherent(Some(stanza_type), *poll_type, Hide),
                *when_hidden,
                "hide leg disagrees for {stanza_type:?} / {poll_type:?}"
            );
            assert_eq!(
                envelope_is_coherent(Some(stanza_type), *poll_type, Show),
                *when_shown,
                "show leg disagrees for {stanza_type:?} / {poll_type:?}"
            );
        }
    }

    /// Neither leg's list can hold a type that was never on the wire.
    #[test]
    fn an_absent_envelope_type_is_never_coherent() {
        use crate::types::events::DecryptFailMode::{Hide, Show};
        assert!(!envelope_is_coherent(None, None, Hide));
        assert!(!envelope_is_coherent(None, Some(PollType::Vote), Hide));
        assert!(!envelope_is_coherent(None, None, Show));
    }
}
