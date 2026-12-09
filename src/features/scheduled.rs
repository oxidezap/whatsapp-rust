use crate::send::{SendAckContext, SendError, SendInstant, SendPipelineOptions, SendResult};
use crate::{Client, Jid, MessageId, MessageRef, MessageRefError, Server};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use wacore::iq::abprops::{AbDefault, AbProp, web};
use wacore::reporting_token::{
    REPORTING_TOKEN_VERSION, ReportingTokenResult, build_reporting_node, calculate_reporting_token,
    derive_reporting_token_key_for_jids,
};
use wacore::scheduled;
use wacore::send::{StanzaType, media_type_from_message, stanza_type_from_message};
use wacore::types::message::EditAttribute;
use wacore_binary::{JidExt, Node, NodeContent, NodeRef};
use waproto::whatsapp as wa;

pub use wacore::scheduled::{
    ScheduledCryptoError, ScheduledMessage, ScheduledMessageMetadata, ScheduledRevealKey,
};

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ScheduledError {
    #[error("scheduled messages require a direct user chat or group")]
    UnsupportedChat,
    #[error("only text, photos and videos can be scheduled")]
    UnsupportedMessage,
    #[error("scheduled message sending is disabled for this account")]
    Disabled,
    #[error("scheduled photo and video sending is disabled for this account")]
    MediaDisabled,
    #[error("scheduled time must be between {min} and {max} seconds from now")]
    OutsideWindow { min: u64, max: u64 },
    #[error("scheduled time is outside the supported Unix timestamp range")]
    InvalidTimestamp,
    #[error("reveal key ID must not be empty")]
    EmptyRevealKeyId,
    #[error("publication of this prepared schedule has already been attempted")]
    AlreadyAttempted,
    #[error("the account that prepared this schedule is no longer logged in")]
    AccountChanged,
    #[error("a scheduled send already holds this stanza ID")]
    AckAlreadyPending,
    #[error("{0}")]
    Target(#[from] MessageRefError),
    #[error("{0}")]
    Crypto(#[from] ScheduledCryptoError),
    #[error("{0}")]
    Send(#[from] SendError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScheduledAcknowledgement {
    Accepted,
    Rejected {
        code: String,
    },
    /// The send reached the transport without a conclusive server response.
    Indeterminate,
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ScheduledSendResult {
    pub send: SendResult,
    pub acknowledgement: ScheduledAcknowledgement,
    author: Option<Jid>,
}

impl ScheduledSendResult {
    /// Reference to the original message, including the group author used on the wire.
    pub fn message_ref(&self) -> Result<MessageRef<'_>, MessageRefError> {
        MessageRef::new(
            &self.send.to,
            self.send.message_id.clone(),
            self.author.as_ref(),
            true,
        )
    }
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct UnscheduledSendResult {
    pub send: SendResult,
    pub acknowledgement: ScheduledAcknowledgement,
}

pub struct Scheduled<'a> {
    client: &'a Client,
}

impl Client {
    pub fn scheduled(&self) -> Scheduled<'_> {
        Scheduled { client: self }
    }
}

/// A sealed schedule with its recovery data, before any publication takes place.
pub struct PreparedScheduledMessage<'a> {
    client: &'a Client,
    owner: Jid,
    to: Jid,
    message_id: MessageId,
    scheduled_at: u64,
    reveal_key_id: String,
    reveal_key: ScheduledRevealKey,
    envelope: Arc<wa::Message>,
    wire: Option<ScheduledWire>,
}

impl PreparedScheduledMessage<'_> {
    /// The server's scheduled timestamp in Unix seconds.
    pub fn scheduled_at(&self) -> u64 {
        self.scheduled_at
    }

    /// The identifier used to correlate reveal and post notifications.
    pub fn reveal_key_id(&self) -> &str {
        &self.reveal_key_id
    }

    /// The key to retain before publishing.
    pub fn reveal_key(&self) -> &ScheduledRevealKey {
        &self.reveal_key
    }

    /// The sealed protobuf that will be sent.
    pub fn envelope(&self) -> &wa::Message {
        &self.envelope
    }

    /// The original chat and message ID for cancellation or reconciliation.
    pub fn message_ref(&self) -> Result<MessageRef<'_>, MessageRefError> {
        MessageRef::new(&self.to, self.message_id.clone(), None, true)
    }

    /// Publish this schedule. A pre-write error or a rejected ACK leaves it
    /// available to retry. The reference, envelope and key survive a dropped
    /// publication future, so an uncertain attempt can still be reconciled.
    pub async fn publish(&mut self) -> Result<ScheduledSendResult, ScheduledError> {
        let kind = self
            .wire
            .as_ref()
            .ok_or(ScheduledError::AlreadyAttempted)?
            .retry
            .kind;
        let props = self.client.ab_props().snapshot().await;
        let owner = self
            .client
            .require_pn()
            .map_err(|_| ScheduledError::AccountChanged)?;
        if !owner.is_same_user_as(&self.owner) {
            return Err(ScheduledError::AccountChanged);
        }
        if props.get_bool(web::SCHEDULED_MESSAGES_SENDER_ENABLED) != Some(true) {
            return Err(ScheduledError::Disabled);
        }
        if kind.is_photo_or_video()
            && props.get_bool(web::SCHEDULED_MESSAGES_PHOTO_VIDEO_SENDER_ENABLED) != Some(true)
        {
            return Err(ScheduledError::MediaDisabled);
        }
        let sent_at = SendInstant::from_runtime(&self.client.runtime);
        validate_time(sent_at.unix_secs_u64(), self.scheduled_at, &props)?;
        let key = &self.reveal_key;
        let node = scheduled::schedule_meta(self.scheduled_at, &self.reveal_key_id, key);

        let (send, acknowledgement, author) = self
            .client
            .scheduled()
            .send(
                self.to.clone(),
                Arc::clone(&self.envelope),
                self.message_id.clone(),
                PublishedSchedule {
                    sent_at,
                    node,
                    action: ScheduleAction::Publish {
                        wire: &mut self.wire,
                        key,
                    },
                },
            )
            .await?;
        Ok(ScheduledSendResult {
            send,
            acknowledgement,
            author,
        })
    }
}

impl<'a> Scheduled<'a> {
    /// Seal a message and reserve its ID for a later publication. `send_at` is
    /// a Unix timestamp in seconds. Persist the recovery data before publishing.
    pub fn prepare(
        &self,
        to: impl Into<Jid>,
        message: wa::Message,
        send_at: u64,
    ) -> Result<PreparedScheduledMessage<'a>, ScheduledError> {
        let to = to.into();
        validate_chat(&to)?;
        let kind = classify(&message)?;
        let scheduled_at = i64::try_from(send_at).map_err(|_| ScheduledError::InvalidTimestamp)?;
        let owner = self.client.require_pn().map_err(SendError::from)?;
        let sent_at = SendInstant::from_runtime(&self.client.runtime);
        let message_id = self.client.new_message_id_at(sent_at);
        let id = reveal_key_id();
        let sealed = scheduled::seal(message, id.clone(), &mut rand::rng())?;
        let wire = ScheduledWire::new(
            ScheduledRetry { kind, scheduled_at },
            sealed.reporting_content,
            sealed.message_secret,
        );
        Ok(PreparedScheduledMessage {
            client: self.client,
            owner,
            to,
            message_id,
            scheduled_at: send_at,
            reveal_key_id: id,
            reveal_key: sealed.reveal_key,
            envelope: Arc::new(sealed.message),
            wire: Some(wire),
        })
    }

    /// Cancel an already scheduled message using its original own-message
    /// reference and the reveal key ID returned when it was scheduled.
    pub async fn unschedule(
        &self,
        target: &MessageRef<'_>,
        reveal_key_id: &str,
    ) -> Result<UnscheduledSendResult, ScheduledError> {
        target.require_chat_operation()?;
        validate_chat(target.chat())?;
        if !target.from_me() {
            return Err(MessageRefError::UnsupportedOrigin.into());
        }
        if reveal_key_id.is_empty() {
            return Err(ScheduledError::EmptyRevealKeyId);
        }
        let key = self.client.message_ref_addon_key(target).await?;
        let mut protocol = wa::message::ProtocolMessage::default();
        protocol.key = Some(key).into();
        protocol.r#type = Some(wa::message::protocol_message::Type::MESSAGE_UNSCHEDULE);
        let mut message = wa::Message::default();
        message.protocol_message = Some(protocol).into();
        let sent_at = SendInstant::from_runtime(&self.client.runtime);
        let (send, acknowledgement, _) = self
            .send(
                target.chat().clone(),
                Arc::new(message),
                self.client.new_message_id_at(sent_at),
                PublishedSchedule {
                    sent_at,
                    node: scheduled::unschedule_meta(reveal_key_id),
                    action: ScheduleAction::Cancel(target.id()),
                },
            )
            .await?;
        Ok(UnscheduledSendResult {
            send,
            acknowledgement,
        })
    }

    async fn send(
        &self,
        to: Jid,
        message: Arc<wa::Message>,
        message_id: MessageId,
        publication: PublishedSchedule<'_>,
    ) -> Result<(SendResult, ScheduledAcknowledgement, Option<Jid>), ScheduledError> {
        let client = self.client;
        client
            .require_pn()
            .map_err(|error| match &publication.action {
                ScheduleAction::Publish { .. } => ScheduledError::AccountChanged,
                ScheduleAction::Cancel(_) => SendError::from(error).into(),
            })?;
        let (mut ack, generation) = client
            .try_register_ack_waiter(message_id.as_str())
            .ok_or(ScheduledError::AckAlreadyPending)?;
        let mut guard = Some(crate::request::ResponseWaiterGuard::new(
            client.response_waiters.clone(),
            message_id.as_str().to_owned(),
            generation,
        ));
        let write_started = Arc::new(AtomicBool::new(false));
        let (wire, restore, key, stanza_type, edit, cancel) = match publication.action {
            ScheduleAction::Publish { wire, key } => {
                let content = wire.as_ref().ok_or(ScheduledError::AlreadyAttempted)?;
                client
                    .store_scheduled_retry(&to, message_id.as_str(), &message, content.retry)
                    .await
                    .map_err(|error| {
                        SendError::Store(wacore::error::BoxedErrorSource::new(error))
                    })?;
                let stanza_type = content.stanza_type();
                (wire.take(), Some(wire), Some(key), stanza_type, None, None)
            }
            ScheduleAction::Cancel(target) => (
                None,
                None,
                None,
                StanzaType::Text,
                Some(EditAttribute::SenderRevoke),
                Some(CancelRepair {
                    client: client.self_weak.get().cloned().unwrap_or_default(),
                    chat: to.clone(),
                    target: target.clone(),
                }),
            ),
        };
        let mut author = None;
        let capture_author = to.is_group() && wire.is_some();
        let publishes = wire.is_some();
        let mut ack_context = SendAckContext {
            expected_phash: None,
            scheduled: wire,
            repair: None,
        };
        let publication = client
            .send_message_impl(
                to.clone(),
                &message,
                SendPipelineOptions {
                    sent_at: Some(publication.sent_at),
                    request_id: Some(message_id.as_str()),
                    edit,
                    extra_stanza_nodes: vec![publication.node],
                    stanza_type: Some(stanza_type),
                    caller_ack: Some(&mut ack_context),
                    send_observer: Some(Box::new(ScheduledWriteObserver {
                        started: Arc::clone(&write_started),
                        cancel,
                    })),
                    creation_sender: capture_author.then_some(&mut author),
                    ..Default::default()
                },
            )
            .await;
        let (recipient_fanout, wait_for_ack) = match publication {
            Ok(fanout) => (fanout, true),
            Err(error) if write_started.load(Ordering::Acquire) => {
                log::debug!("Scheduled transport write failed after it began: {error}");
                (None, false)
            }
            Err(error) => {
                if let Some(restore) = restore {
                    *restore = ack_context.scheduled.take();
                }
                return Err(error.into());
            }
        };
        // The ack settler owns the receiver, the waiter guard and the repair
        // context on a detached task: dropping this future after the write
        // must not take the 420/421 rollback or the phash repair with it.
        // The caller only collects the acknowledgement (and a rejected
        // publish's wire back) from the result channel.
        let owner = client.self_weak.get().and_then(|weak| weak.upgrade());
        let (acknowledgement, restored) = if wait_for_ack {
            match (owner.clone(), guard.take()) {
                (Some(owner_client), Some(g)) => {
                    let rx = spawn_scheduled_ack_settler(DetachedAckSettler {
                        client: owner_client,
                        ack,
                        guard: g,
                        context: ack_context,
                        to: to.clone(),
                        message: Arc::clone(&message),
                        key: key.cloned(),
                        publishes,
                        message_id: message_id.as_str().to_owned(),
                    });
                    rx.await
                        .ok()
                        .unwrap_or((ScheduledAcknowledgement::Indeterminate, None))
                }
                _ => {
                    let ack =
                        wacore::runtime::timeout(&*client.runtime, Duration::from_secs(30), ack)
                            .await
                            .ok()
                            .and_then(Result::ok);
                    let acknowledgement = settle_scheduled_ack(
                        ack.as_ref(),
                        &mut ack_context,
                        &ScheduledAckSettle {
                            client: owner.as_ref(),
                            to: &to,
                            message: &message,
                            key,
                            publishes,
                            message_id: message_id.as_str(),
                        },
                    );
                    (acknowledgement, ack_context.scheduled.take())
                }
            }
        } else {
            match futures::poll!(&mut ack) {
                std::task::Poll::Ready(Ok(node)) => {
                    let acknowledgement = settle_scheduled_ack(
                        Some(&node),
                        &mut ack_context,
                        &ScheduledAckSettle {
                            client: owner.as_ref(),
                            to: &to,
                            message: &message,
                            key,
                            publishes,
                            message_id: message_id.as_str(),
                        },
                    );
                    (acknowledgement, ack_context.scheduled.take())
                }
                std::task::Poll::Ready(Err(_)) => (ScheduledAcknowledgement::Indeterminate, None),
                std::task::Poll::Pending => {
                    if let (Some(owner_client), Some(g)) = (owner, guard.take()) {
                        let _rx = spawn_scheduled_ack_settler(DetachedAckSettler {
                            client: owner_client,
                            ack,
                            guard: g,
                            context: ack_context,
                            to: to.clone(),
                            message: Arc::clone(&message),
                            key: key.cloned(),
                            publishes,
                            message_id: message_id.as_str().to_owned(),
                        });
                    }
                    (ScheduledAcknowledgement::Indeterminate, None)
                }
            }
        };
        if matches!(acknowledgement, ScheduledAcknowledgement::Rejected { .. })
            && let Some(restore) = restore
        {
            *restore = restored;
        }
        Ok((
            SendResult {
                message_id,
                to,
                recipient_fanout,
                message,
            },
            acknowledgement,
            author,
        ))
    }
}

/// The settled-send facts the ack handling needs besides the ack itself and
/// the mutable [`SendAckContext`] the pipeline filled in.
struct ScheduledAckSettle<'a> {
    client: Option<&'a Arc<Client>>,
    to: &'a Jid,
    message: &'a Arc<wa::Message>,
    key: Option<&'a ScheduledRevealKey>,
    publishes: bool,
    message_id: &'a str,
}

/// Run the ack-triggered repairs for one scheduled send and classify the ack.
/// 420/421 rejections share the non-scheduled rollback, which
/// `check_phash_against_ack` runs before its phash comparison. A group
/// phash mismatch resends whatever was sent, an unschedule included, and
/// WA Web leaves scheduled metadata off that resend; only a DM publish
/// re-attaches it.
fn settle_scheduled_ack(
    ack: Option<&Arc<wacore_binary::OwnedNodeRef>>,
    context: &mut SendAckContext,
    settle: &ScheduledAckSettle<'_>,
) -> ScheduledAcknowledgement {
    let ScheduledAckSettle {
        client,
        to,
        message,
        key,
        publishes,
        message_id,
    } = settle;
    let Some(ack) = ack else {
        return ScheduledAcknowledgement::Indeterminate;
    };
    let ack = ack.get();
    let result = parse_ack(ack, message_id);
    if to.is_group()
        && matches!(&result, ScheduledAcknowledgement::Rejected { code } if matches!(code.as_str(), "420" | "421"))
        && let Some(repair) = context.repair.take()
        && let Some(client) = client
    {
        client.check_scheduled_phash(ack, repair, None);
    }
    if (*publishes || to.is_group())
        && matches!(result, ScheduledAcknowledgement::Accepted)
        && let Some(phash) = ack.attrs().optional_string("phash")
        && context
            .expected_phash
            .as_deref()
            .is_some_and(|expected| expected != phash)
    {
        if let Some(repair) = context.repair.take()
            && let Some(client) = client
        {
            let scheduled = if !to.is_group() {
                context.scheduled.take().zip(*key).map(|(wire, key)| {
                    crate::send::ScheduledDmRepair {
                        generation: repair.generation,
                        identity: repair.identity,
                        message: Arc::clone(message),
                        wire,
                        key: key.clone(),
                    }
                })
            } else {
                None
            };
            client.check_scheduled_phash(ack, repair, scheduled);
        }
        ScheduledAcknowledgement::Indeterminate
    } else {
        result
    }
}

/// Owned counterpart of [`ScheduledAckSettle`] plus the ack machinery, for
/// the detached settler task.
struct DetachedAckSettler {
    client: Arc<Client>,
    ack: futures::channel::oneshot::Receiver<Arc<wacore_binary::OwnedNodeRef>>,
    guard: crate::request::ResponseWaiterGuard,
    context: SendAckContext,
    to: Jid,
    message: Arc<wa::Message>,
    key: Option<ScheduledRevealKey>,
    publishes: bool,
    message_id: String,
}

/// Own the ack receiver, its waiter guard and the repair context on a
/// detached task with the same 30 s window the caller used to await inline,
/// so a dropped caller future cannot strand the rollback or the repair.
fn spawn_scheduled_ack_settler(
    settler: DetachedAckSettler,
) -> futures::channel::oneshot::Receiver<(ScheduledAcknowledgement, Option<ScheduledWire>)> {
    let DetachedAckSettler {
        client,
        ack,
        guard,
        mut context,
        to,
        message,
        key,
        publishes,
        message_id,
    } = settler;
    let (tx, rx) = futures::channel::oneshot::channel();
    let runtime = Arc::clone(&client.runtime);
    runtime.spawn_detached(Box::pin(async move {
        let _guard = guard;
        let ack = wacore::runtime::timeout(&*client.runtime, Duration::from_secs(30), ack)
            .await
            .ok()
            .and_then(Result::ok);
        let settle = ScheduledAckSettle {
            client: Some(&client),
            to: &to,
            message: &message,
            key: key.as_ref(),
            publishes,
            message_id: &message_id,
        };
        let acknowledgement = settle_scheduled_ack(ack.as_ref(), &mut context, &settle);
        let wire = context.scheduled.take();
        let _ = tx.send((acknowledgement, wire));
    }));
    rx
}

struct CancelRepair {
    client: std::sync::Weak<Client>,
    chat: Jid,
    target: MessageId,
}

struct ScheduledWriteObserver {
    started: Arc<AtomicBool>,
    cancel: Option<CancelRepair>,
}

impl wacore::socket::noise_socket::SendObserver for ScheduledWriteObserver {
    fn flush_after(&self) -> bool {
        self.cancel.is_some()
    }

    fn sending(&self) {
        self.started.store(true, Ordering::Release);
        if let Some(cancel) = &self.cancel
            && let Some(client) = cancel.client.upgrade()
        {
            client.cancel_group_message_repair(&cancel.chat, cancel.target.as_str());
        }
    }

    fn sent(&self) {}
}

enum ScheduleAction<'a> {
    Publish {
        wire: &'a mut Option<ScheduledWire>,
        key: &'a ScheduledRevealKey,
    },
    Cancel(&'a MessageId),
}

struct PublishedSchedule<'a> {
    sent_at: SendInstant,
    node: Node,
    action: ScheduleAction<'a>,
}

pub(crate) struct ScheduledWire {
    retry: ScheduledRetry,
    reporting_content: Option<Vec<u8>>,
    message_secret: [u8; 32],
}

impl ScheduledWire {
    pub(crate) fn new(
        retry: ScheduledRetry,
        reporting_content: Option<Vec<u8>>,
        message_secret: [u8; 32],
    ) -> Self {
        Self {
            retry,
            reporting_content,
            message_secret,
        }
    }

    pub(crate) fn stanza_type(&self) -> StanzaType {
        self.retry.kind.stanza_type()
    }

    pub(crate) fn repair_meta(
        &self,
        message: &wa::Message,
        key: &ScheduledRevealKey,
    ) -> Result<Node, SendError> {
        let envelope = ScheduledMessage::from_message(message).ok_or_else(|| {
            SendError::InvalidRequest("scheduled repair needs a reveal envelope".into())
        })?;
        Ok(scheduled::schedule_meta(
            self.retry.scheduled_at as u64,
            envelope.reveal_key_id(),
            key,
        ))
    }

    #[cold]
    pub(crate) fn apply(
        &self,
        stanza: &mut Node,
        id: &str,
        group: Option<&Jid>,
        own: Option<&Jid>,
    ) -> Option<[u8; 32]> {
        let remote = match group {
            Some(group) => Some(group.clone()),
            None => stanza.attrs().optional_jid("to"),
        };
        let Some(NodeContent::Nodes(children)) = &mut stanza.content else {
            return None;
        };
        if let Some(media) = self.retry.kind.media_type() {
            apply_media_type(children, media, group.is_some());
        }
        if let (Some(content), Some(sender), Some(remote)) = (
            self.reporting_content.as_deref(),
            group.or(own),
            remote.as_ref(),
        ) && let Ok(key) =
            derive_reporting_token_key_for_jids(&self.message_secret, id, sender, remote)
            && let Ok(token) = calculate_reporting_token(&key, content)
        {
            children.push(build_reporting_node(&ReportingTokenResult {
                message_secret: self.message_secret,
                reporting_token: token,
                version: REPORTING_TOKEN_VERSION,
            }));
        }
        Some(self.message_secret)
    }
}

/// Stored in the retry cache with a leading zero, which is not a protobuf field key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum ScheduledKind {
    Text = 1,
    Link = 2,
    Image = 3,
    Video = 4,
    Gif = 5,
}

impl ScheduledKind {
    pub(crate) fn stanza_type(self) -> StanzaType {
        match self {
            Self::Text => StanzaType::Text,
            _ => StanzaType::Media,
        }
    }

    pub(crate) fn media_type(self) -> Option<&'static str> {
        match self {
            Self::Text => None,
            Self::Link => Some("url"),
            Self::Image => Some("image"),
            Self::Video => Some("video"),
            Self::Gif => Some("gif"),
        }
    }

    fn is_photo_or_video(self) -> bool {
        matches!(self, Self::Image | Self::Video | Self::Gif)
    }

    pub(crate) fn apply_retry(self, node: &mut Node) {
        node.attrs.insert("type", self.stanza_type().as_wire());
        if let Some(media) = self.media_type()
            && let Some(NodeContent::Nodes(children)) = &mut node.content
        {
            apply_media_type(children, media, true);
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ScheduledRetry {
    pub(crate) kind: ScheduledKind,
    pub(crate) scheduled_at: i64,
}

impl ScheduledRetry {
    pub(crate) fn encode(self, message: &wa::Message) -> Vec<u8> {
        let mut cache = waproto::protobuf::SizeCache::new();
        let size = waproto::codec::message_compute_size(message, &mut cache);
        let mut bytes = Vec::with_capacity(size + 10);
        bytes.extend_from_slice(&[0, self.kind as u8]);
        bytes.extend_from_slice(&self.scheduled_at.to_be_bytes());
        waproto::codec::message_write_to(message, &mut cache, &mut bytes);
        bytes
    }

    pub(crate) fn split(bytes: &[u8]) -> (Option<Self>, &[u8]) {
        let [0, kind, time @ ..] = bytes else {
            return (None, bytes);
        };
        let Some((time, payload)) = time.split_first_chunk::<8>() else {
            return (None, bytes);
        };
        let scheduled_at = i64::from_be_bytes(*time);
        let kind = match *kind {
            n if n == ScheduledKind::Text as u8 => ScheduledKind::Text,
            n if n == ScheduledKind::Link as u8 => ScheduledKind::Link,
            n if n == ScheduledKind::Image as u8 => ScheduledKind::Image,
            n if n == ScheduledKind::Video as u8 => ScheduledKind::Video,
            n if n == ScheduledKind::Gif as u8 => ScheduledKind::Gif,
            _ => return (None, bytes),
        };
        (Some(Self { kind, scheduled_at }), payload)
    }
}

fn apply_media_type(children: &mut [Node], media: &'static str, group: bool) {
    for child in children {
        match child.tag.as_ref() {
            "enc" => {
                child.attrs.insert("mediatype", media);
            }
            // The group's pairwise copies carry only sender key distribution.
            "participants" if !group => {
                if let Some(NodeContent::Nodes(devices)) = &mut child.content {
                    for device in devices {
                        if let Some(NodeContent::Nodes(content)) = &mut device.content {
                            apply_media_type(content, media, true);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn reveal_key_id() -> String {
    use rand::RngExt;

    let mut bytes: [u8; 16] = rand::rng().random();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(36);
    for (index, byte) in bytes.into_iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            encoded.push('-');
        }
        encoded.push(char::from(HEX[usize::from(byte >> 4)]));
        encoded.push(char::from(HEX[usize::from(byte & 0xf)]));
    }
    encoded
}

fn validate_chat(to: &Jid) -> Result<(), ScheduledError> {
    // WAWebIsScheduledMessagesAvailableForChat excludes hosted contacts.
    if matches!(to.server, Server::Group | Server::Pn | Server::Lid)
        && to.device == 0
        && !to.user.is_empty()
        && !to.is_bot()
    {
        Ok(())
    } else {
        Err(ScheduledError::UnsupportedChat)
    }
}

fn classify(message: &wa::Message) -> Result<ScheduledKind, ScheduledError> {
    if message.protocol_message.is_set()
        || message.conditional_reveal_message.is_set()
        || wacore::send::contains_group_history_payload(message)
    {
        return Err(ScheduledError::UnsupportedMessage);
    }
    let stanza_type = stanza_type_from_message(message);
    let media_type = media_type_from_message(message);
    let text = message.conversation.is_some() || message.extended_text_message.is_set();
    let kind = match media_type {
        None if text => ScheduledKind::Text,
        Some("url") if message.extended_text_message.is_set() => ScheduledKind::Link,
        Some("image") if message.image_message.is_set() => ScheduledKind::Image,
        Some("video") if message.video_message.is_set() => ScheduledKind::Video,
        Some("gif") if message.video_message.is_set() => ScheduledKind::Gif,
        _ => return Err(ScheduledError::UnsupportedMessage),
    };
    if stanza_type == kind.stanza_type().as_wire() {
        Ok(kind)
    } else {
        Err(ScheduledError::UnsupportedMessage)
    }
}

fn validate_time(
    now: u64,
    send_at: u64,
    props: &wacore::store::ab_props::AbPropsSnapshot,
) -> Result<(), ScheduledError> {
    const fn default_seconds(prop: AbProp) -> u64 {
        match prop.default {
            AbDefault::Int(value) if value >= 0 => value as u64,
            _ => panic!("schedule duration must be an integer"),
        }
    }
    const MIN: AbProp = web::SCHEDULED_MESSAGES_WINDOW_DURATION_MIN_SECONDS;
    const MAX: AbProp = web::SCHEDULED_MESSAGES_WINDOW_DURATION_MAX_SECONDS;
    const DEFAULT_MIN: u64 = default_seconds(MIN);
    const DEFAULT_MAX: u64 = default_seconds(MAX);
    let min = props
        .get_int(MIN)
        .and_then(|value| u64::try_from(value).ok())
        .unwrap_or(DEFAULT_MIN);
    let max = props
        .get_int(MAX)
        .and_then(|value| u64::try_from(value).ok())
        .unwrap_or(DEFAULT_MAX);
    let (min, max) = if min <= max {
        (min, max)
    } else {
        (DEFAULT_MIN, DEFAULT_MAX)
    };
    if send_at > now && (min..=max).contains(&(send_at - now)) {
        Ok(())
    } else {
        Err(ScheduledError::OutsideWindow { min, max })
    }
}

fn parse_ack(ack: &NodeRef<'_>, id: &str) -> ScheduledAcknowledgement {
    let mut attrs = ack.attrs();
    if ack.tag != "ack"
        || attrs.optional_string("id").as_deref() != Some(id)
        || attrs.optional_string("class").as_deref() != Some("message")
    {
        return ScheduledAcknowledgement::Indeterminate;
    }
    if let Some(code) = attrs
        .optional_string("code")
        .or_else(|| attrs.optional_string("error"))
    {
        ScheduledAcknowledgement::Rejected {
            code: code.into_owned(),
        }
    } else {
        ScheduledAcknowledgement::Accepted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wacore::proto_helpers::MessageBuilderExt;

    #[test]
    fn scheduling_rejects_history_payloads_under_text_and_wrappers() {
        let mut message = wa::Message::text("cover");
        message.message_history_bundle.get_or_insert_default();
        assert!(matches!(
            classify(&message),
            Err(ScheduledError::UnsupportedMessage)
        ));

        let mut wrapper = wa::Message::text("cover");
        wrapper.view_once_message.get_or_insert_default().message = Some(message).into();
        assert!(matches!(
            classify(&wrapper),
            Err(ScheduledError::UnsupportedMessage)
        ));
    }

    #[test]
    fn scheduling_rejects_hosted_users() {
        for jid in ["1000@hosted", "1000@hosted.lid"] {
            assert!(matches!(
                validate_chat(&jid.parse().unwrap()),
                Err(ScheduledError::UnsupportedChat)
            ));
        }
    }
}
