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

/// Identity of one caller-issued unschedule: the verified account that
/// issued it, the original message and the reveal key id the caller
/// retained for it. Identifiers only. Reveal key bytes never enter this
/// key or the result it maps to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ScheduledCancelKey {
    owner: Jid,
    chat: Jid,
    target: MessageId,
    sender: Option<Jid>,
    reveal_key_id: String,
}

/// Sender spelling for the cancel record key. Self is `None` in every
/// spelling, since the verified account already sits in the outer key.
/// DM references carry no sender on the wire, so all DM spellings are
/// self here. Group own references arrive with no sender (a prepared
/// schedule) or with the captured own author under either addressing
/// mode (a send result). Both PN and LID snapshot identities count as
/// self, compared as exact chats so crossed PN and LID digits stay
/// distinct. An explicit sender for a different author stays distinct.
fn canonical_cancel_sender(
    target: &MessageRef<'_>,
    snapshot: &crate::store::Device,
) -> Option<Jid> {
    if !target.chat().is_group() {
        return None;
    }
    let sender = target.sender()?;
    let is_own = snapshot
        .pn
        .as_ref()
        .is_some_and(|me| sender.is_same_chat_as(me))
        || snapshot
            .lid
            .as_ref()
            .is_some_and(|me| sender.is_same_chat_as(me));
    if is_own { None } else { Some(sender.clone()) }
}

/// Bounded record of Accepted unschedule results, keyed by
/// [`ScheduledCancelKey`]. Each entry retains the full original result,
/// including its shared message. Only the most recent
/// `SCHEDULED_CANCEL_RECORDS_CAPACITY` distinct keys are kept. Eviction
/// forgets the oldest entry, so a repeat after eviction sends again.
/// Lazily allocated by the persistence manager on the first Accepted
/// unschedule that reaches its caller.
#[derive(Default)]
pub(crate) struct ScheduledCancelRecords {
    queue: std::collections::VecDeque<(ScheduledCancelKey, UnscheduledSendResult)>,
}

const SCHEDULED_CANCEL_RECORDS_CAPACITY: usize = 64;

impl ScheduledCancelRecords {
    fn get(&self, key: &ScheduledCancelKey) -> Option<UnscheduledSendResult> {
        self.queue
            .iter()
            .find(|(queued, _)| queued == key)
            .map(|(_, result)| result.clone())
    }

    fn len(&self) -> usize {
        self.queue.len()
    }

    /// Record the result only when the key is absent, so concurrent calls
    /// keep the first completed result. Returns whether it recorded.
    fn insert_first(&mut self, key: ScheduledCancelKey, result: UnscheduledSendResult) -> bool {
        if self.queue.iter().any(|(queued, _)| queued == &key) {
            return false;
        }
        if self.queue.len() >= SCHEDULED_CANCEL_RECORDS_CAPACITY {
            self.queue.pop_front();
        }
        self.queue.push_back((key, result));
        true
    }
}

impl crate::store::persistence_manager::PersistenceManager {
    pub(crate) fn scheduled_cancel_result(
        &self,
        key: &ScheduledCancelKey,
    ) -> Option<UnscheduledSendResult> {
        self.scheduled_cancels.get().and_then(|records| {
            records
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(key)
        })
    }

    fn record_scheduled_cancel(&self, key: ScheduledCancelKey, result: UnscheduledSendResult) {
        let records = self
            .scheduled_cancels
            .get_or_init(|| Box::new(std::sync::Mutex::new(ScheduledCancelRecords::default())));
        records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert_first(key, result);
    }

    pub(crate) fn scheduled_cancel_record_count(&self) -> usize {
        self.scheduled_cancels.get().map_or(0, |records| {
            records
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len()
        })
    }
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
    /// Shared with the detached ack settler: a rejected publication settles
    /// its wire back here even when the publishing future was dropped.
    wire: Arc<std::sync::Mutex<Option<ScheduledWire>>>,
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

    #[cfg(test)]
    pub(crate) fn has_retry_wire_for_tests(&self) -> bool {
        self.wire
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some()
    }

    /// Publish this schedule. A pre-write error or a rejected ACK leaves it
    /// available to retry. The reference, envelope, key and retry wire
    /// survive a dropped publication future, so an uncertain attempt can
    /// still be reconciled or retried.
    pub async fn publish(&mut self) -> Result<ScheduledSendResult, ScheduledError> {
        let kind = self
            .wire
            .lock()
            .unwrap_or_else(|p| p.into_inner())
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
                        wire: Arc::clone(&self.wire),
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
            wire: Arc::new(std::sync::Mutex::new(Some(wire))),
        })
    }

    /// Cancel an already scheduled message using its original own-message
    /// reference and the reveal key ID returned when it was scheduled.
    ///
    /// A repeat call with the same target and reveal key ID after an
    /// Accepted acknowledgement sends nothing and returns the first
    /// completed result for this account, identifiers included. Two calls
    /// in flight at once both send. The first Accepted result to complete
    /// and be recorded is the one a later repeat returns. A result is
    /// recorded only when this call returns it to the caller and the
    /// signed-in account is still the one that started the call. Only the
    /// 64 most recent distinct Accepted unschedules are remembered.
    /// Eviction forgets the oldest, so a repeat after eviction sends
    /// again. The record is bounded in-memory state that dies with this
    /// client, so the durable copy stays with the caller. Drop the
    /// retained reveal key ID once an acknowledgement is Accepted, as
    /// WA Web drops its stored reveal key after a successful unschedule.
    /// A Rejected or Indeterminate acknowledgement records nothing, so a
    /// retry sends again.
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
        let snapshot = self.client.persistence_manager.get_device_snapshot();
        let owner = snapshot.pn.clone().ok_or_else(|| {
            ScheduledError::Send(SendError::from(crate::ClientError::NotLoggedIn))
        })?;
        let cancel_key = ScheduledCancelKey {
            owner: owner.clone(),
            chat: target.chat().clone(),
            target: target.id().clone(),
            sender: canonical_cancel_sender(target, &snapshot),
            reveal_key_id: reveal_key_id.to_string(),
        };
        if let Some(cached) = self
            .client
            .persistence_manager
            .scheduled_cancel_result(&cancel_key)
        {
            return Ok(cached);
        }
        let addon_key = self.client.message_ref_addon_key(target).await?;
        let mut protocol = wa::message::ProtocolMessage::default();
        protocol.key = Some(addon_key).into();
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
                    action: ScheduleAction::Cancel {
                        target: target.id(),
                        reveal_key_id,
                    },
                },
            )
            .await?;
        let result = UnscheduledSendResult {
            send,
            acknowledgement,
        };
        if result.acknowledgement == ScheduledAcknowledgement::Accepted
            && self
                .client
                .require_pn()
                .is_ok_and(|current| current.is_same_user_as(&owner))
        {
            self.client
                .persistence_manager
                .record_scheduled_cancel(cancel_key, result.clone());
        }
        Ok(result)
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
                ScheduleAction::Cancel { .. } => SendError::from(error).into(),
            })?;
        let (ack, generation) = client
            .try_register_ack_waiter(message_id.as_str())
            .ok_or(ScheduledError::AckAlreadyPending)?;
        let guard = crate::request::ResponseWaiterGuard::new(
            client.response_waiters.clone(),
            message_id.as_str().to_owned(),
            generation,
        );
        let write_started = Arc::new(AtomicBool::new(false));
        let (wire, restore_cell, key, stanza_type, edit, cancel, cancel_rkid) =
            match publication.action {
                ScheduleAction::Publish { wire, key } => {
                    let (retry, stanza_type) = {
                        let held = wire.lock().unwrap_or_else(|p| p.into_inner());
                        let content = held.as_ref().ok_or(ScheduledError::AlreadyAttempted)?;
                        (content.retry, content.stanza_type())
                    };
                    client
                        .store_scheduled_retry(&to, message_id.as_str(), &message, retry)
                        .await
                        .map_err(|error| {
                            SendError::Store(wacore::error::BoxedErrorSource::new(error))
                        })?;
                    let taken = wire.lock().unwrap_or_else(|p| p.into_inner()).take();
                    (taken, Some(wire), Some(key), stanza_type, None, None, None)
                }
                ScheduleAction::Cancel {
                    target,
                    reveal_key_id,
                } => (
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
                    Some(reveal_key_id.to_string()),
                ),
            };
        let mut author = None;
        let capture_author = to.is_group() && wire.is_some();
        let publishes = wire.is_some();
        // The settler waits for the filled context at the write boundary: if
        // this future is dropped before the write, the context (and with it
        // the parts sender) drops too and the settler exits, removing the
        // waiter through its guard.
        let (parts_tx, parts_rx) = futures::channel::oneshot::channel::<SendAckContext>();
        let (result_tx, result_rx) =
            futures::channel::oneshot::channel::<ScheduledAcknowledgement>();
        spawn_scheduled_ack_settler(DetachedAckSettler {
            client: client.self_weak.get().and_then(|weak| weak.upgrade()),
            runtime: Arc::clone(&client.runtime),
            ack,
            guard,
            parts_rx,
            result_tx,
            restore_cell: restore_cell.clone(),
            to: to.clone(),
            message: Arc::clone(&message),
            key: key.cloned(),
            publishes,
            message_id: message_id.as_str().to_owned(),
        });
        let mut ack_context = SendAckContext {
            expected_phash: None,
            scheduled: wire,
            scheduled_cancel_rkid: cancel_rkid,
            repair: None,
            detach: Some(Box::new(move |parts| {
                let _ = parts_tx.send(parts);
            })),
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
        let (recipient_fanout, acknowledgement) = match publication {
            Ok(fanout) => (
                fanout,
                result_rx
                    .await
                    .ok()
                    .unwrap_or(ScheduledAcknowledgement::Indeterminate),
            ),
            Err(error) if write_started.load(Ordering::Acquire) => {
                log::debug!("Scheduled transport write failed after it began: {error}");
                // The write began, so a reply may already be queued in the
                // receiver: hand the context to the settler instead of
                // dropping it unread. The caller reports Indeterminate now;
                // settlement (wire restore, rollback, repair) still runs
                // when the ack lands.
                if let Some(detach) = ack_context.detach.take() {
                    detach(std::mem::take(&mut ack_context));
                }
                (None, ScheduledAcknowledgement::Indeterminate)
            }
            Err(error) => {
                if let Some(cell) = &restore_cell {
                    *cell.lock().unwrap_or_else(|p| p.into_inner()) = ack_context.scheduled.take();
                }
                // Dropping the context drops the parts sender; wait for the
                // settler to exit through it so its guard has removed the
                // waiter before an immediate retry re-registers this id.
                drop(ack_context);
                let _ = result_rx.await;
                return Err(error.into());
            }
        };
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
/// WA Web leaves scheduled metadata off that resend. A DM mismatch resends
/// through the DM repair, which re-attaches the scheduled meta for a
/// publish and the unschedule meta for a cancel, mirroring how WA Web's
/// DM job passes `scheduledMsgMetadata` into its resend.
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
    if (*publishes || to.is_group() || (!to.is_group() && context.scheduled_cancel_rkid.is_some()))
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
                let base = |meta| crate::send::ScheduledDmRepair {
                    generation: repair.generation,
                    identity: repair.identity,
                    message: Arc::clone(message),
                    meta,
                };
                match (
                    context.scheduled.take(),
                    *key,
                    context.scheduled_cancel_rkid.take(),
                ) {
                    (Some(wire), Some(key), _) => {
                        Some(base(crate::send::ScheduledDmRepairMeta::Publish {
                            wire,
                            key: key.clone(),
                        }))
                    }
                    (None, _, Some(reveal_key_id)) => {
                        Some(base(crate::send::ScheduledDmRepairMeta::Cancel {
                            reveal_key_id,
                        }))
                    }
                    _ => None,
                }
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
/// the detached settler task. The filled [`SendAckContext`] arrives over
/// `parts_rx` at the pipeline's write boundary; if the sender drops first,
/// the write never happened and the settler just exits through its guard.
struct DetachedAckSettler {
    client: Option<Arc<Client>>,
    runtime: Arc<dyn wacore::runtime::Runtime>,
    ack: futures::channel::oneshot::Receiver<Arc<wacore_binary::OwnedNodeRef>>,
    guard: crate::request::ResponseWaiterGuard,
    parts_rx: futures::channel::oneshot::Receiver<SendAckContext>,
    result_tx: futures::channel::oneshot::Sender<ScheduledAcknowledgement>,
    restore_cell: Option<Arc<std::sync::Mutex<Option<ScheduledWire>>>>,
    to: Jid,
    message: Arc<wa::Message>,
    key: Option<ScheduledRevealKey>,
    publishes: bool,
    message_id: String,
}

/// Spawn the settler on a detached task: it owns the ack receiver, its
/// waiter guard and, from the write boundary on, the repair context, with
/// the same 30 s ack window the caller used to await inline. A rejection
/// also settles the publish wire back into the restore cell here, so a
/// dropped caller cannot lose the retry.
fn spawn_scheduled_ack_settler(settler: DetachedAckSettler) {
    let DetachedAckSettler {
        client,
        runtime,
        ack,
        guard,
        parts_rx,
        result_tx,
        restore_cell,
        to,
        message,
        key,
        publishes,
        message_id,
    } = settler;
    let spawn_runtime = Arc::clone(&runtime);
    spawn_runtime.spawn_detached(Box::pin(async move {
        let Ok(mut context) = parts_rx.await else {
            drop(guard);
            drop(ack);
            let _ = result_tx.send(ScheduledAcknowledgement::Indeterminate);
            return;
        };
        let ack = wacore::runtime::timeout(&*runtime, Duration::from_secs(30), ack)
            .await
            .ok()
            .and_then(Result::ok);
        let settle = ScheduledAckSettle {
            client: client.as_ref(),
            to: &to,
            message: &message,
            key: key.as_ref(),
            publishes,
            message_id: &message_id,
        };
        let acknowledgement = settle_scheduled_ack(ack.as_ref(), &mut context, &settle);
        if matches!(acknowledgement, ScheduledAcknowledgement::Rejected { .. })
            && let Some(cell) = &restore_cell
        {
            *cell.lock().unwrap_or_else(|p| p.into_inner()) = context.scheduled.take();
        }
        drop(guard);
        let _ = result_tx.send(acknowledgement);
    }));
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
        wire: Arc<std::sync::Mutex<Option<ScheduledWire>>>,
        key: &'a ScheduledRevealKey,
    },
    Cancel {
        target: &'a MessageId,
        reveal_key_id: &'a str,
    },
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

    fn dummy_cancel_key(reveal_key_id: &str) -> ScheduledCancelKey {
        ScheduledCancelKey {
            owner: Jid::pn("100000000001"),
            chat: Jid::pn("100000000002"),
            target: MessageId::new("ORIGINAL1").unwrap(),
            sender: None,
            reveal_key_id: reveal_key_id.to_string(),
        }
    }

    fn dummy_cancel_result(stanza_id: &str) -> UnscheduledSendResult {
        UnscheduledSendResult {
            send: SendResult {
                message_id: MessageId::new(stanza_id).unwrap(),
                to: Jid::pn("100000000002"),
                recipient_fanout: None,
                message: Arc::new(wa::Message::default()),
            },
            acknowledgement: ScheduledAcknowledgement::Accepted,
        }
    }

    #[test]
    fn cancel_records_keep_the_first_completed_result_and_evict_oldest() {
        let mut records = ScheduledCancelRecords::default();
        let first_key = dummy_cancel_key("rkid-0");
        assert!(records.insert_first(first_key.clone(), dummy_cancel_result("FIRST1")));
        assert!(!records.insert_first(first_key.clone(), dummy_cancel_result("SECOND1")));
        assert_eq!(
            records.get(&first_key).unwrap().send.message_id.as_str(),
            "FIRST1"
        );

        for index in 1..=SCHEDULED_CANCEL_RECORDS_CAPACITY {
            let key = dummy_cancel_key(&format!("rkid-{index}"));
            assert!(records.insert_first(key, dummy_cancel_result(&format!("ID{index}"))));
        }
        assert_eq!(records.len(), SCHEDULED_CANCEL_RECORDS_CAPACITY);
        assert!(records.get(&first_key).is_none());
        assert!(
            records
                .get(&dummy_cancel_key(&format!(
                    "rkid-{SCHEDULED_CANCEL_RECORDS_CAPACITY}"
                )))
                .is_some()
        );
    }

    #[tokio::test]
    async fn cancel_records_start_absent_on_a_fresh_client() {
        let client = crate::test_utils::create_test_client().await;
        let manager = &client.persistence_manager;
        let key = dummy_cancel_key("rkid-0");
        assert!(manager.scheduled_cancels.get().is_none());
        assert!(manager.scheduled_cancel_result(&key).is_none());

        manager.record_scheduled_cancel(key.clone(), dummy_cancel_result("FIRST1"));
        assert_eq!(
            manager
                .scheduled_cancel_result(&key)
                .unwrap()
                .send
                .message_id
                .as_str(),
            "FIRST1"
        );
    }
}
