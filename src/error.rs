//! Typed recovery over the error chain.
//!
//! [`ErrorChainExt`] answers a few questions about any error without the caller
//! knowing its concrete type, so it need not walk [`std::error::Error::source`]
//! itself nor learn that three different types can carry a server rejection. It
//! is a read-only view with a blanket impl: a domain error added later answers
//! the same questions without implementing anything, and no new error type or
//! parallel hierarchy exists.
//!
//! ```no_run
//! use whatsapp_rust::ErrorChainExt;
//!
//! # fn demo(err: whatsapp_rust::features::GroupError) {
//! if let Some(rejection) = err.server_rejection() {
//!     eprintln!("server said {}: {}", rejection.code, rejection.text);
//! } else if err.is_transport_unavailable() {
//!     eprintln!("offline, will retry");
//! }
//! # }
//! ```
//!
//! From an `anyhow::Error`, annotate the cast: it carries two
//! `AsRef<dyn Error>` impls and both are covered here.
//!
//! ```no_run
//! # use whatsapp_rust::ErrorChainExt;
//! # fn demo(err: anyhow::Error) {
//! let cause: &(dyn std::error::Error + 'static) = err.as_ref();
//! let _ = cause.server_rejection();
//! # }
//! ```
//!
//! # Scope
//!
//! Only questions the crate already answers internally are exposed. There is
//! deliberately no "invalid input", "protocol violation" or "internal" query:
//! each domain spells those in its own variant with no shared representation,
//! so any such split would be invented here rather than recovered. The send
//! domain spells its invalid requests as [`InvalidSendRequest`], grouped by
//! the fix the caller has to make. [`crate::features::MexError::GraphQl`] is
//! likewise not reported as a server rejection: its `code` is a GraphQL
//! extension code, a different space from the IQ `code` attribute, and merging
//! the two would make the number meaningless.
//!
//! An HTTP status is kept apart from an IQ `code` for the same reason, but it
//! *is* recoverable — under its own question, [`ErrorChainExt::http_status`].
//! The media paths refuse a CDN or upload host on a status the caller often has
//! to act on differently from a stanza rejection, so the fact is modelled; what
//! is avoided is one accessor that answers for both layers and leaves the
//! caller unable to tell which refused.
//!
//! # Rendering
//!
//! A wrapping variant renders exactly what it wraps, so each error's own
//! `Display` is unchanged. A caller that concatenates the whole chain will see
//! consecutive nodes repeat the same sentence, which is the price of keeping
//! the wrapped error downcastable. Print the innermost cause, or collapse equal
//! neighbours, rather than joining every node.

use std::error::Error as StdError;

use crate::http::HttpStatusError;
use crate::request::IqError as ClientIqError;
use wacore::request::{IqError as CoreIqError, ServerErrorCode};
use wacore::store::error::StoreError;

/// A rejection the server sent in response to a request.
///
/// Borrowed from whichever error in the chain carried it, so recovering one
/// costs no allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ServerRejection<'a> {
    /// The `code` attribute of the `<error>` node.
    pub code: u16,
    /// The `text` attribute; empty when the server sent none.
    pub text: &'a str,
    /// XMPP error class from the `type` attribute (e.g. `"wait"` vs
    /// `"cancel"`); `None` if absent.
    pub error_type: Option<&'a str>,
    /// Server-directed retry delay in seconds from the `backoff` attribute;
    /// `None` if absent.
    pub backoff: Option<u32>,
}

/// Which field of a target message key was absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyField {
    MessageId,
    Author,
    Participant,
    RemoteJid,
    ParticipantAndRemoteJid,
}

impl std::fmt::Display for KeyField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let field = match self {
            Self::MessageId => "id",
            Self::Author => "author",
            Self::Participant => "participant",
            Self::RemoteJid => "remote_jid",
            Self::ParticipantAndRemoteJid => "participant and remote_jid",
        };
        f.write_str(field)
    }
}

/// A field the caller must supply non-empty for the operation to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyField {
    MessageId,
    StatusMessageId,
    RetransmissionMessageId,
    RetransmissionJids,
    NoStatusRecipients,
    EventName,
    NoGroupDirectRecipients,
}

impl std::fmt::Display for EmptyField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::MessageId => "message ID must not be empty",
            Self::StatusMessageId => "status message ID must not be empty",
            Self::RetransmissionMessageId => "retransmission message ID must not be empty",
            Self::RetransmissionJids => "retransmission JIDs must not be empty",
            Self::NoStatusRecipients => "cannot send status with no recipients",
            Self::EventName => "event name must not be empty",
            Self::NoGroupDirectRecipients => "group-direct send requires at least one recipient",
        };
        f.write_str(text)
    }
}

/// The chat shape an operation accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatRequirement {
    E2eChat,
    GroupChat,
    OneToOneChat,
    NotNewsletter,
    NotBroadcastList,
    PeerSend,
    SupportedChatClass,
    RoutingIdentityMatch,
}

impl std::fmt::Display for ChatRequirement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::E2eChat => "requires an E2E chat",
            Self::GroupChat => "is only valid for group chats",
            Self::OneToOneChat => "is 1:1-only",
            Self::NotNewsletter => "is not valid for newsletters/channels",
            Self::NotBroadcastList => "does not accept broadcast list JIDs",
            Self::PeerSend => "requires an individual peer send",
            Self::SupportedChatClass => "requires a supported chat class",
            Self::RoutingIdentityMatch => "chat does not match its routing identity",
        };
        f.write_str(text)
    }
}

/// The addressing shape a recipient or requester must have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecipientRequirement {
    UserJid,
    UserDeviceJid,
    PnOrLidDevice,
    LocalDeviceOrBot,
}

impl std::fmt::Display for RecipientRequirement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::UserJid => "must be a user JID",
            Self::UserDeviceJid => "must be a user device JID",
            Self::PnOrLidDevice => "must be a PN or LID device",
            Self::LocalDeviceOrBot => "is only valid for a local device or bot",
        };
        f.write_str(text)
    }
}

/// Material the send path needed from the caller or from stored state and
/// did not have. The refusal lands before publication, but not always
/// before preparation: comment creation, for one, encrypts the body before
/// the thread author LID check runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MissingMaterial {
    StoredMessageSecret { target_id: String },
    OriginalMessageSecret,
    RevealEnvelope,
    OriginalSealedEnvelope,
    OriginalRetryRecord,
    SenderIdentity,
    OwnLid,
    AuthorLid,
    RetransmissionRecipient,
    StatusReactionAuthor,
}

impl std::fmt::Display for MissingMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StoredMessageSecret { target_id } => write!(
                f,
                "no messageSecret stored for target {target_id}; the parent message was not \
                 captured (received before this session, or msg_secret_policy disabled without \
                 a resolver)"
            ),
            Self::OriginalMessageSecret => f.write_str(
                "community announcement group edits require EditRequest::with_secret and the \
                 original message secret",
            ),
            Self::RevealEnvelope => f.write_str("scheduled repair needs a reveal envelope"),
            Self::OriginalSealedEnvelope => {
                f.write_str("scheduled retransmission must use the original sealed envelope")
            }
            Self::OriginalRetryRecord => {
                f.write_str("scheduled retransmission requires the original retry record")
            }
            Self::SenderIdentity => f.write_str("creation send did not report a sender identity"),
            Self::OwnLid => f.write_str(
                "cannot send status: device has no LID yet. Finish pairing / LID migration \
                 before posting status.",
            ),
            Self::AuthorLid => f.write_str("no LID for the comment thread author"),
            Self::RetransmissionRecipient => {
                f.write_str("a direct retransmission to another local device requires a recipient")
            }
            Self::StatusReactionAuthor => f.write_str(
                "send_message to status@broadcast requires \
                 reaction_message.key.participant = status author (user JID). \
                 Use client.status() for posting new statuses.",
            ),
        }
    }
}

/// An argument value the send path refused. Most refusals are upfront;
/// `MessageIdAlreadyPendingAck` is the exception, so this enum as a whole
/// makes no before-work promise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvalidArgument {
    MessageSecretLength {
        got: usize,
    },
    RetryCountOutOfRange,
    ExtraStanzaChildReserved {
        tag: String,
    },
    ExtraStanzaChildConflicts {
        tag: String,
    },
    StanzaIdOverrideNotAllowed,
    RevokeStanzaIdMustDiffer,
    /// Late refusal, not upfront validation: the stanza is already built
    /// and its state already confirmed when the duplicate ack waiter is
    /// found, so this variant must not be read as "rejected before work".
    MessageIdAlreadyPendingAck,
    GroupHistoryRetryRecordTooLarge,
    RecipientOnlyForDirectRetransmission,
}

impl std::fmt::Display for InvalidArgument {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MessageSecretLength { got } => {
                write!(f, "message_secret must be exactly 32 bytes, got {got}")
            }
            Self::RetryCountOutOfRange => write!(
                f,
                "retry count must be in 1..{}",
                wacore::protocol::retry::MAX_RETRY_COUNT
            ),
            Self::ExtraStanzaChildReserved { tag } => {
                write!(
                    f,
                    "extra stanza child <{tag}> is reserved by the send pipeline"
                )
            }
            Self::ExtraStanzaChildConflicts { tag } => write!(
                f,
                "extra stanza child <{tag}> conflicts with the one this send derives from the \
                 message"
            ),
            Self::StanzaIdOverrideNotAllowed => f.write_str(
                "status posts do not accept a stanza_id override; revokes/reactions do not \
                 accept a message_id override",
            ),
            Self::RevokeStanzaIdMustDiffer => {
                f.write_str("status revoke stanza ID must differ from the revoked message ID")
            }
            Self::MessageIdAlreadyPendingAck => {
                f.write_str("status message ID is already pending an ack")
            }
            Self::GroupHistoryRetryRecordTooLarge => {
                f.write_str("group history retry record exceeds encoding limits")
            }
            Self::RecipientOnlyForDirectRetransmission => {
                f.write_str("recipient is only valid for direct retransmissions")
            }
        }
    }
}

/// Group-history authorization or audience state that changed between the
/// caller preparing the send and the send publishing it. Re-resolving the
/// audience and retrying is the remedy; nothing was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupHistoryStale {
    LookupFailed(crate::GroupHistorySkipReason),
    AuthorizationExpired,
    NoticeRecipientLeftGroup,
    RequiresAddWithHistoryApi,
}

impl std::fmt::Display for GroupHistoryStale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // The reason stays attached: a lookup outage and an authorization
            // revocation ask for different retries, and the message alone
            // used to conflate them.
            Self::LookupFailed(reason) => {
                write!(f, "group history send context unavailable: {reason:?}")
            }
            Self::AuthorizationExpired => f.write_str("group history expired before publication"),
            Self::NoticeRecipientLeftGroup => {
                f.write_str("group history notice recipient is no longer a group member")
            }
            Self::RequiresAddWithHistoryApi => f.write_str(
                "group history requires the add-with-history API and its authorized audience",
            ),
        }
    }
}

/// Why a send request was refused.
///
/// Grouped by the fix the caller has to make. The chat and recipient
/// variants carry the address they refused, so a caller lines the refusal
/// up with the input it supplied instead of parsing the message.
#[derive(Clone, PartialEq, Eq)]
pub enum InvalidSendRequest {
    MissingKeyField(KeyField),
    InvalidKeyFieldValue {
        field: KeyField,
        value: String,
    },
    EmptyField(EmptyField),
    WrongChatKind {
        operation: &'static str,
        jid: Option<wacore_binary::Jid>,
        required: ChatRequirement,
    },
    InvalidRecipient {
        jid: Option<wacore_binary::Jid>,
        requirement: RecipientRequirement,
    },
    MissingMaterial(MissingMaterial),
    InvalidArgument(InvalidArgument),
    StaleGroupHistory(GroupHistoryStale),
}

impl std::fmt::Display for InvalidSendRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingKeyField(field) => match field {
                KeyField::MessageId => f.write_str("target message key missing id"),
                KeyField::Author => f.write_str("comment thread key has no author"),
                KeyField::Participant => {
                    f.write_str("target message key missing participant for group parent")
                }
                KeyField::RemoteJid => f.write_str("target message key missing remote_jid"),
                KeyField::ParticipantAndRemoteJid => {
                    f.write_str("target message key missing participant and remote_jid")
                }
            },
            // The payload keeps the rejected input for matching. Rendering
            // redacts it like a refused address: a malformed JID string can
            // still carry a phone number.
            Self::InvalidKeyFieldValue { field, value } => {
                write!(
                    f,
                    "invalid {field} in target key: {}",
                    wacore_binary::jid::observe_str(value)
                )
            }
            Self::EmptyField(field) => write!(f, "{field}"),
            // The payload keeps the raw address for matching. Rendering
            // goes through `observe()` so phones stay out of logs and
            // traces unless the tracing-pii feature opts in.
            Self::WrongChatKind {
                operation,
                jid,
                required,
            } => match jid {
                Some(jid) => write!(f, "{operation} {required} (got {})", jid.observe()),
                None => write!(f, "{operation} {required}"),
            },
            Self::InvalidRecipient { jid, requirement } => match jid {
                Some(jid) => write!(f, "invalid recipient {}: {requirement}", jid.observe()),
                None => write!(f, "invalid recipient: {requirement}"),
            },
            Self::MissingMaterial(material) => write!(f, "{material}"),
            Self::InvalidArgument(argument) => write!(f, "{argument}"),
            Self::StaleGroupHistory(stale) => write!(f, "{stale}"),
        }
    }
}

impl StdError for InvalidSendRequest {}

// Diagnostics render through Display, which redacts refused addresses. The
// derived form would print the raw JID payload bypassing that.
impl std::fmt::Debug for InvalidSendRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

/// Iterator over an error and everything reachable from its
/// [`source`](StdError::source).
#[derive(Clone)]
pub struct Sources<'a> {
    next: Option<&'a (dyn StdError + 'static)>,
}

impl<'a> Iterator for Sources<'a> {
    type Item = &'a (dyn StdError + 'static);

    fn next(&mut self) -> Option<Self::Item> {
        let current = self.next?;
        self.next = current.source();
        Some(current)
    }
}

/// Answers a few questions about any error without knowing its concrete type.
///
/// Implemented for every [`std::error::Error`]; see the [module
/// docs](self) for what is deliberately left out.
pub trait ErrorChainExt {
    /// The receiver as a trait object, so the provided methods can walk it.
    #[doc(hidden)]
    fn as_dyn_error(&self) -> &(dyn StdError + 'static);

    /// This error and every error reachable from it, nearest first.
    ///
    /// Use this to recover a domain type this trait does not model.
    fn sources(&self) -> Sources<'_> {
        Sources {
            next: Some(self.as_dyn_error()),
        }
    }

    /// The server rejection behind this error, if any.
    ///
    /// Reports IQ-level rejections only. See the [module docs](self) for why
    /// MEX extension errors are excluded.
    fn server_rejection(&self) -> Option<ServerRejection<'_>> {
        self.sources().find_map(server_rejection_of)
    }

    /// The HTTP status behind this error, if any.
    ///
    /// Reports a status the client refused a *completed* HTTP exchange on —
    /// today the media download and upload paths. `None` means no HTTP
    /// exchange got that far: the request never left, or the failure was ours.
    /// That distinction is the point. A caller serving media onwards has to
    /// tell "the CDN says this is gone" from "we broke", and only the first is
    /// an upstream status it may pass on.
    ///
    /// Separate from [`server_rejection`](Self::server_rejection), which
    /// answers for IQ stanzas. The two numbers come from different layers, and
    /// a `403` from a CDN and a `403` from the chat server call for different
    /// things; merging them would name the number while hiding which one to
    /// act on. Same reasoning the [module docs](self) give for leaving
    /// `MexError`'s GraphQL code out of `server_rejection`.
    fn http_status(&self) -> Option<u16> {
        self.sources()
            .find_map(|cause| cause.downcast_ref::<HttpStatusError>())
            .map(|refused| refused.status)
    }

    /// Whether the operation ran out of time waiting for the server.
    ///
    /// Covers a request that got no answer and a connect or handshake step
    /// that never completed, and timeouts reported by HTTP adapters.
    fn is_timeout(&self) -> bool {
        self.sources().any(|cause| {
            if let Some(http) = cause.downcast_ref::<crate::http::HttpError>() {
                return http.is_timeout();
            }
            if let Some(iq) = cause.downcast_ref::<ClientIqError>() {
                return iq.is_timeout();
            }
            if let Some(iq) = cause.downcast_ref::<CoreIqError>() {
                return iq.is_timeout();
            }
            if let Some(connect) = cause.downcast_ref::<crate::client::ConnectError>() {
                return connect.is_timeout();
            }
            cause
                .downcast_ref::<crate::handshake::HandshakeError>()
                .is_some_and(crate::handshake::HandshakeError::is_timeout)
        })
    }

    /// Whether the failure was the transport being gone rather than the
    /// operation being refused.
    ///
    /// Mirrors the judgement the send and receive paths already make when
    /// deciding whether a failure is worth retrying.
    fn is_transport_unavailable(&self) -> bool {
        self.sources().any(|cause| {
            if let Some(client) = cause.downcast_ref::<crate::client::ClientError>() {
                return client.is_transport_unavailable();
            }
            if let Some(iq) = cause.downcast_ref::<ClientIqError>() {
                return iq.is_transport_unavailable();
            }
            if let Some(encrypt) = cause.downcast_ref::<crate::socket::error::EncryptSendError>() {
                return encrypt.is_transport_unavailable();
            }
            cause
                .downcast_ref::<CoreIqError>()
                .is_some_and(CoreIqError::is_transport_unavailable)
        })
    }

    /// The persistence failure behind this error, if any.
    fn store_failure(&self) -> Option<&StoreError> {
        self.sources().find_map(|cause| cause.downcast_ref())
    }
}

fn server_rejection_of<'a>(cause: &'a (dyn StdError + 'static)) -> Option<ServerRejection<'a>> {
    if let Some(CoreIqError::ServerError {
        code,
        text,
        error_type,
        backoff,
    }) = cause.downcast_ref::<CoreIqError>()
    {
        return Some(ServerRejection {
            code: *code,
            text,
            error_type: error_type.as_deref(),
            backoff: *backoff,
        });
    }
    if let Some(ClientIqError::ServerError {
        code,
        text,
        error_type,
        backoff,
        ..
    }) = cause.downcast_ref::<ClientIqError>()
    {
        return Some(ServerRejection {
            code: *code,
            text,
            error_type: error_type.as_deref(),
            backoff: *backoff,
        });
    }
    let shared = cause.downcast_ref::<ServerErrorCode>()?;
    Some(ServerRejection {
        code: shared.code,
        text: &shared.text,
        error_type: shared.error_type.as_deref(),
        backoff: shared.backoff,
    })
}

impl<E: StdError + 'static> ErrorChainExt for E {
    fn as_dyn_error(&self) -> &(dyn StdError + 'static) {
        self
    }
}

impl ErrorChainExt for dyn StdError + 'static {
    fn as_dyn_error(&self) -> &(dyn StdError + 'static) {
        self
    }
}

// `anyhow::Error` derefs to this shape, so a caller holding one can reach the
// same answers via `err.as_ref()` without this crate naming `anyhow` in the API.
impl ErrorChainExt for dyn StdError + Send + Sync + 'static {
    fn as_dyn_error(&self) -> &(dyn StdError + 'static) {
        self
    }
}

#[cfg(test)]
mod boxed_source_tests {
    use super::ErrorChainExt;
    use wacore::store::error::StoreError;

    fn storage_error() -> StoreError {
        StoreError::Io(std::io::Error::other("synthetic storage failure"))
    }

    #[test]
    fn http_timeout_is_classified_through_a_media_error() {
        use std::io::{Error, ErrorKind};

        let cause = crate::download::DownloadCause::from(crate::http::HttpError::from(
            Error::from(ErrorKind::TimedOut),
        ));
        assert!(cause.is_timeout());

        let cause = crate::download::DownloadCause::from(crate::http::HttpError::from(
            Error::from(ErrorKind::ConnectionRefused),
        ));
        assert!(!cause.is_timeout());
    }

    #[test]
    fn mapping_error_exposes_store_error() {
        let error =
            crate::MappingLearningError::StoreBatch(crate::MappingStoreError::new(storage_error()));
        assert!(error.sources().any(|source| source.is::<StoreError>()));
    }

    #[test]
    fn send_error_exposes_store_error() {
        let error = crate::SendError::Store(wacore::error::BoxedErrorSource::new(storage_error()));
        assert!(error.sources().any(|source| source.is::<StoreError>()));
    }

    #[test]
    fn cached_identity_exposes_store_error() {
        let error = crate::prekeys::CachedAdvIdentityError::from(storage_error());
        assert!(error.sources().any(|source| source.is::<StoreError>()));
    }

    #[test]
    fn signal_flush_exposes_store_error() {
        let error = wacore::store::signal_cache::SignalCacheFlushError::from(storage_error());
        assert!(error.sources().any(|source| source.is::<StoreError>()));
    }

    #[test]
    fn failed_recipient_exposes_device_error() {
        let error = wacore::send::NoRecipientDeviceError::EncryptionFailed {
            attempted: 1,
            source: wacore::error::BoxedErrorSource::new(
                wacore::send::DeviceEncryptionError::NoCiphertext,
            ),
        };
        assert!(
            error
                .sources()
                .any(|source| source.is::<wacore::send::DeviceEncryptionError>())
        );
    }

    #[test]
    fn download_error_exposes_download_cause() {
        let error = crate::download::ClientDownloadError::HostsUnreachable(
            wacore::error::BoxedErrorSource::new(crate::download::DownloadCause::NoHosts),
        );
        assert!(
            error
                .sources()
                .any(|source| source.is::<crate::download::DownloadCause>())
        );
    }

    #[test]
    fn connection_error_exposes_version_cause() {
        let error = crate::ConnectError::Version(wacore::error::BoxedErrorSource::new(
            crate::version::VersionError::Shape(crate::version::VersionShapeError::Field {
                field: "version",
                url: "test",
            }),
        ));
        assert!(
            error
                .sources()
                .any(|source| source.is::<crate::version::VersionError>())
        );
    }

    #[test]
    fn group_error_exposes_signal_cause() {
        let error =
            wacore::send::GroupStanzaError::GroupEncrypt(wacore::error::BoxedErrorSource::new(
                wacore::libsignal::protocol::SignalProtocolError::InvalidArgument("fixture".into()),
            ));
        assert!(
            error
                .sources()
                .any(|source| source.is::<wacore::libsignal::protocol::SignalProtocolError>())
        );
    }

    #[test]
    fn send_error_exposes_sender_key_cache_cause() {
        let error = crate::SendError::SenderKeyCache(wacore::error::BoxedErrorSource::new(
            wacore::store::signal_cache::SenderKeyCacheError::Store(storage_error()),
        ));
        assert!(
            error
                .sources()
                .any(|source| source.is::<wacore::store::signal_cache::SenderKeyCacheError>())
        );
    }

    #[test]
    fn iq_error_exposes_client_state_cause() {
        let error = crate::request::IqError::ClientState(wacore::error::BoxedErrorSource::new(
            crate::ClientError::NotConnected,
        ));
        assert!(
            error
                .sources()
                .any(|source| source.is::<crate::ClientError>())
        );
    }
    #[test]
    #[cfg(not(feature = "tracing-pii"))]
    fn invalid_key_field_value_redacts_the_rejected_input() {
        let raw = "15550000001@not-a-jid";
        let reason = crate::error::InvalidSendRequest::InvalidKeyFieldValue {
            field: crate::error::KeyField::Participant,
            value: raw.to_owned(),
        };
        assert!(!reason.to_string().contains("15550000001"));
        assert!(!format!("{reason:?}").contains("15550000001"));
        let error = crate::SendError::InvalidRequest(reason);
        assert!(!error.to_string().contains("15550000001"));
        assert!(!format!("{error:?}").contains("15550000001"));
        assert!(
            matches!(
                error,
                crate::SendError::InvalidRequest(
                    crate::error::InvalidSendRequest::InvalidKeyFieldValue { value, .. }
                ) if value == raw
            ),
            "the payload still carries the rejected input for matching"
        );
    }
}
