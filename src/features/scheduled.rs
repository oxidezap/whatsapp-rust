use crate::send::{SendAckContext, SendError, SendInstant, SendPipelineOptions, SendResult};
use crate::{Client, Jid, MessageId, MessageRef, MessageRefError, Server};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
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

/// How long a scheduled publish waits for the server ack before the
/// attempt settles as indeterminate. The sleep and the monotonic
/// deadline are armed from this one value so they cannot drift.
const SCHEDULED_ACK_WINDOW: Duration = Duration::from_secs(30);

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
        self.scheduled_cancels_existing().and_then(|records| {
            records
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(key)
        })
    }

    fn record_scheduled_cancel(&self, key: ScheduledCancelKey, result: UnscheduledSendResult) {
        let records = self.scheduled_cancels_slot();
        records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert_first(key, result);
    }

    pub(crate) fn scheduled_cancel_record_count(&self) -> usize {
        self.scheduled_cancels_existing().map_or(0, |records| {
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
    /// still be reconciled or retried. On a group rejection the retry
    /// becomes available only once the rollback invalidation confirms,
    /// which can trail the rejected result when cleanup is slow. An
    /// unconfirmed rollback never makes the schedule retryable.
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
        // Bind the attempt to the connection that will write it
        // before anything is taken or registered: a reconnect
        // during preparation then fails before the write with the
        // wire still retryable, instead of writing on the successor
        // socket under this attempt's predecessor context.
        let send_scope = client.capture_send_scope().ok_or_else(|| {
            ScheduledError::Send(SendError::from(crate::ClientError::NotConnected))
        })?;
        let (ack, generation) = client
            .try_register_timed_ack_waiter(message_id.as_str())
            .ok_or(ScheduledError::AckAlreadyPending)?;
        let guard = crate::request::ResponseWaiterGuard::new(
            client.response_waiters.clone(),
            message_id.as_str().to_owned(),
            generation,
        );
        let (parts_tx, parts_rx) = futures::channel::oneshot::channel::<SendAckContext>();
        let handoff = Arc::new(ScheduledAckHandoff::new());
        let (scheduled, key, stanza_type, edit, cancel, cancel_rkid) = match publication.action {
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
                let scheduled = taken.map(|taken| {
                    ScheduledWireGuard::new(Arc::clone(&wire), taken, Arc::clone(&handoff))
                });
                (scheduled, Some(key), stanza_type, None, None, None)
            }
            ScheduleAction::Cancel {
                target,
                reveal_key_id,
            } => (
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
        let capture_author = to.is_group() && scheduled.is_some();
        let publishes = scheduled.is_some();
        // The settler waits for the filled context at the write boundary.
        // If this future drops first, the handoff decides ownership. A
        // caller win discards the queued job at the worker boundary and
        // restores locally. A worker win transfers the whole context to
        // the settler from the context drop.
        let (result_tx, result_rx) =
            futures::channel::oneshot::channel::<ScheduledAcknowledgement>();
        spawn_scheduled_ack_settler(DetachedAckSettler {
            client: client.self_weak.get().and_then(|weak| weak.upgrade()),
            runtime: Arc::clone(&client.runtime),
            ack,
            parts_rx,
            handoff: Arc::clone(&handoff),
            result_tx,
            to: to.clone(),
            message: Arc::clone(&message),
            key: key.cloned(),
            publishes,
            message_id: message_id.as_str().to_owned(),
        });
        let mut ack_context = SendAckContext {
            expected_phash: None,
            scheduled,
            scheduled_cancel_rkid: cancel_rkid,
            repair: None,
            ack_waiter_guard: Some(guard),
            handoff: Some(Arc::clone(&handoff)),
            shutdown: None,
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
                    send_scope: Some(send_scope),
                    caller_ack: Some(&mut ack_context),
                    send_observer: Some(Box::new(
                        crate::send_observer::InternalSendObserver::Scheduled(
                            ScheduledWriteObserver {
                                handoff: Arc::clone(&handoff),
                                runtime: Arc::clone(&client.runtime),
                                cancel,
                            },
                        ),
                    )),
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
            Err(error) if handoff.is_sending() => {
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
                // Clean pre-write error. The job either never enqueued, or
                // the worker claimed it and returned this terminal error
                // without reaching sending, so it provably cannot send.
                // Record the discard for a claimed job, then drop the
                // context so the caller win restores the wire and frees
                // the waiter synchronously. Wait for the settler to exit
                // through the dropped parts sender before returning, so no
                // detached task outlives an immediate retry.
                if handoff.phase() == HANDOFF_COMMITTED {
                    handoff.force_discard();
                }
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
#[inline(never)]
fn settle_scheduled_ack(
    ack: Option<&Arc<wacore_binary::OwnedNodeRef>>,
    context: &mut SendAckContext,
    settle: &ScheduledAckSettle<'_>,
) -> (
    ScheduledAcknowledgement,
    crate::send::GroupRollbackCompletion,
) {
    let ScheduledAckSettle {
        client,
        to,
        message,
        key,
        publishes,
        message_id,
    } = settle;
    let Some(ack) = ack else {
        return (
            ScheduledAcknowledgement::Indeterminate,
            crate::send::GroupRollbackCompletion::NotRequired,
        );
    };
    let ack = ack.get();
    let result = parse_ack(ack, message_id);
    let group_rejected = to.is_group()
        && matches!(&result, ScheduledAcknowledgement::Rejected { code } if matches!(code.as_str(), "420" | "421"));
    // A group rejection owes rollback cleanup. Missing repair context
    // or a missing client leaves it unconfirmed rather than not owed.
    let mut rollback_done = if group_rejected {
        crate::send::GroupRollbackCompletion::Unconfirmed
    } else {
        crate::send::GroupRollbackCompletion::NotRequired
    };
    if group_rejected
        && let Some(repair) = context.repair.take()
        && let Some(client) = client
    {
        rollback_done = client.check_scheduled_phash(ack, repair, None);
    }
    // An accepted scheduled ack binds audience evidence through
    // the same owning writer as ordinary group acks, whatever its
    // phash says. Admission is independent of SKDM marking: a warm
    // publish that distributed to no new device still binds.
    // Mismatch and rejection keep their existing handling below.
    if to.is_group()
        && matches!(result, ScheduledAcknowledgement::Accepted)
        && let Some(client) = client
        && let Some(snapshot) = context
            .repair
            .as_ref()
            .and_then(|repair| repair.group.as_ref())
    {
        client.spawn_audience_bind(snapshot, to, message_id);
    }
    // An accepted group ack confirms the SKDM delivery this attempt
    // marked, which is the settlement an older owed cleanup waits
    // for; the optimistic mark alone never settles it.
    if to.is_group()
        && matches!(result, ScheduledAcknowledgement::Accepted)
        && let Some(client) = client
        && let Some(repair) = context.repair.as_ref()
        && let Some(record) = repair.marked_devices.as_ref()
    {
        let chain = repair.group.as_ref().and_then(|group| group.chain);
        let through_seq = repair.group.as_ref().map_or(0, |group| group.pending_seq);
        let marked = match record.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
            Some(crate::send::MarkedDevicesState::Marked(devices)) => Some(devices.clone()),
            _ => None,
        };
        match marked {
            Some(devices) => {
                client.confirm_sender_key_delivery(&to.to_string(), &devices, chain, through_seq);
            }
            None => {
                // Marking is still in flight under the group lane.
                // Confirm after it fills the record, ordered by the
                // same lane, so acceptance is not lost to the race.
                let client = Arc::clone(client);
                let runtime = Arc::clone(&client.runtime);
                let to: Jid = (*to).clone();
                let record = Arc::clone(record);
                runtime.spawn_detached(Box::pin(async move {
                    let _lane = client.group_distribution_lock(&to).await;
                    if let Some(crate::send::MarkedDevicesState::Marked(devices)) =
                        record.lock().unwrap_or_else(|p| p.into_inner()).as_ref()
                    {
                        client.confirm_sender_key_delivery(
                            &to.to_string(),
                            devices,
                            chain,
                            through_seq,
                        );
                    }
                }));
            }
        }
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
                    context.take_scheduled_wire(),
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
            let _ = client.check_scheduled_phash(ack, repair, scheduled);
        }
        (
            ScheduledAcknowledgement::Indeterminate,
            crate::send::GroupRollbackCompletion::NotRequired,
        )
    } else {
        (result, rollback_done)
    }
}

/// Owned counterpart of [`ScheduledAckSettle`] plus the ack machinery, for
/// the detached settler task. The filled [`SendAckContext`] arrives over
/// `parts_rx` at the pipeline's write boundary, carrying the waiter guard
/// and the wire guard with it. If the sender drops first, the write never
/// happened and the caller-side guards have already restored the wire and
/// removed the waiter, so the settler just exits.
struct DetachedAckSettler {
    client: Option<Arc<Client>>,
    runtime: Arc<dyn wacore::runtime::Runtime>,
    ack: futures::channel::oneshot::Receiver<(
        Arc<wacore_binary::OwnedNodeRef>,
        wacore::time::Instant,
    )>,
    parts_rx: futures::channel::oneshot::Receiver<SendAckContext>,
    handoff: Arc<ScheduledAckHandoff>,
    result_tx: futures::channel::oneshot::Sender<ScheduledAcknowledgement>,
    to: Jid,
    message: Arc<wa::Message>,
    key: Option<ScheduledRevealKey>,
    publishes: bool,
    message_id: String,
}

/// Spawn the settler on a detached task: it owns the ack receiver and, from
/// the write boundary on, the filled context, with the same 30 s ack window
/// the caller used to await inline. A rejection also settles the publish
/// wire back here, so a dropped caller cannot lose the retry.
#[inline(never)]
fn spawn_scheduled_ack_settler(settler: DetachedAckSettler) {
    use futures::FutureExt;
    let DetachedAckSettler {
        client,
        runtime,
        ack,
        parts_rx,
        handoff,
        result_tx,
        to,
        message,
        key,
        publishes,
        message_id,
    } = settler;
    let spawn_runtime = Arc::clone(&runtime);
    spawn_runtime.spawn_detached(Box::pin(async move {
        // One ack window, started by the sending hook itself and raced
        // against the ack receiver and the context transfer alike. The
        // transfer can land before sending (a claimed context handed
        // over early), after it (the caller drops mid-write), or long
        // after it (the write returns late): the deadline is created
        // when sending is first observed through the handoff, never
        // when the context arrives, so a late transfer cannot restart
        // the window and resurrect an ack that arrived after it. An ack
        // resolved inside the window is kept even if the transfer
        // lands after the deadline itself. A merely claimed attempt
        // starts no timer; a proven discard restores instead of
        // waiting out an ack that cannot arrive.
        futures::pin_mut!(ack, parts_rx);
        // Phase 1: the context transfer and the claim resolution race.
        // Settlement needs both facts, and no ack timer runs while the
        // attempt is merely claimed.
        let mut context: Option<SendAckContext> = None;
        let mut discarded = false;
        {
            let claim_wait = handoff.wait_until_sending_or_discarded();
            futures::pin_mut!(claim_wait);
            match futures::future::select(claim_wait.as_mut(), parts_rx.as_mut()).await {
                futures::future::Either::Left((claim_discarded, _)) => {
                    if claim_discarded {
                        // The context can still be in flight behind the
                        // discard proof; it carries the wire and waiter
                        // guards the discard settlement owns.
                        match parts_rx.as_mut().await {
                            Ok(parts) => {
                                context = Some(parts);
                                discarded = true;
                            }
                            Err(_) => {
                                let _ = result_tx.send(ScheduledAcknowledgement::Indeterminate);
                                return;
                            }
                        }
                    }
                }
                futures::future::Either::Right((parts, _)) => match parts {
                    Ok(parts) => {
                        context = Some(parts);
                        let claim_discarded = match &context.as_ref().expect("just set").handoff {
                            Some(ctx_handoff) => {
                                ctx_handoff.wait_until_sending_or_discarded().await
                            }
                            None => false,
                        };
                        discarded = claim_discarded;
                    }
                    Err(_) => {
                        let _ = result_tx.send(ScheduledAcknowledgement::Indeterminate);
                        return;
                    }
                },
            }
        }
        if discarded {
            let mut context = context.expect("discard settlement owns the transferred context");
            // Free the waiter before the wire becomes visible again, so
            // no retry can observe the restored wire under the old id.
            drop(context.ack_waiter_guard.take());
            if let Some(guard) = context.scheduled.as_mut() {
                guard.restore();
            }
            drop(context);
            let _ = result_tx.send(ScheduledAcknowledgement::Indeterminate);
            return;
        }
        // Phase 2: the one ack window. Its deadline was armed by the
        // sending hook on the runtime clock, so it expires 30 seconds
        // after the write began however late this task first polls.
        // The ack carries its arrival instant from the read loop, so
        // the decision compares arrival against the deadline instant
        // rather than poll order: a timely ack buffered while this
        // task stayed unpolled across the boundary still counts, and
        // one that arrived after the deadline never does. The rescue
        // read runs in the same poll that first observes the deadline
        // ready, so an ack arriving after that decision cannot
        // resurrect the attempt.
        // SENDING is only published with the deadline armed, so a
        // missing slot means the window already decided: no ack
        // can be timely against a deadline that does not exist.
        let Some((deadline_future, deadline_at)) = handoff.take_deadline() else {
            let _ = result_tx.send(ScheduledAcknowledgement::Indeterminate);
            return;
        };
        let mut deadline = deadline_future.fuse();
        let timely = |ack: Option<(Arc<wacore_binary::OwnedNodeRef>, wacore::time::Instant)>| {
            ack.and_then(|(node, arrived)| (arrived <= deadline_at).then_some(node))
        };
        let ack_outcome: Option<Arc<wacore_binary::OwnedNodeRef>> = loop {
            let race = async {
                match futures::future::select(&mut deadline, ack.as_mut()).await {
                    futures::future::Either::Left(_) => {
                        timely(ack.as_mut().get_mut().try_recv().ok().flatten())
                    }
                    futures::future::Either::Right((result, _)) => timely(result.ok()),
                }
            };
            futures::pin_mut!(race);
            if context.is_some() {
                break race.await;
            }
            match futures::future::select(race, parts_rx.as_mut()).await {
                futures::future::Either::Left((outcome, _)) => break outcome,
                futures::future::Either::Right((parts, _)) => match parts {
                    Ok(parts) => context = Some(parts),
                    Err(_) => {
                        let _ = result_tx.send(ScheduledAcknowledgement::Indeterminate);
                        return;
                    }
                },
            }
        };
        // The deadline can decide while the context is still in flight.
        // Settlement still needs it: the transfer is owed by the write
        // boundary or the context drop, and a dropped sender means the
        // caller-side guards already settled this attempt.
        if context.is_none() {
            match parts_rx.as_mut().await {
                Ok(parts) => context = Some(parts),
                Err(_) => {
                    let _ = result_tx.send(ScheduledAcknowledgement::Indeterminate);
                    return;
                }
            }
        }
        let mut context = context.expect("the race only decides with a context");
        let ack = ack_outcome;
        let settle = ScheduledAckSettle {
            client: client.as_ref(),
            to: &to,
            message: &message,
            key: key.as_ref(),
            publishes,
            message_id: &message_id,
        };
        let (acknowledgement, mut rollback_done) =
            settle_scheduled_ack(ack.as_ref(), &mut context, &settle);
        // Free the waiter before any restoration makes the wire visible
        // again, and before the result goes out, so a caller that retries
        // on either can immediately re-register this id. A queued group
        // rollback must also finish before the wire returns, so a retry
        // cannot prepare from the stale routing cache the rollback is
        // about to invalidate. The detached wire guard in the context
        // drops right after without restoring, so only the rejection
        // below puts the wire back.
        drop(context.ack_waiter_guard.take());
        // The rollback wait is bounded and shutdown-aware. On expiry
        // the known rejection is reported below while the wire stays
        // consumed until cleanup confirms: restoring it before
        // confirmed invalidation would let a retry reuse the stale
        // routing cache.
        let mut rollback_finished = matches!(
            rollback_done,
            crate::send::GroupRollbackCompletion::NotRequired
        );
        let mut done_terminated = false;
        if let crate::send::GroupRollbackCompletion::Waiting(done) = &mut rollback_done {
            let bounded =
                wacore::runtime::timeout(&*runtime, crate::send::OWNED_MARKING_WAIT, &mut *done);
            // The context carries the signal sampled with the generation
            // before the write. Subscribing here instead would land on a
            // successor connection after a reconnect. The fallback only
            // covers contexts no pipeline filled.
            let shutdown_signal = context.shutdown.clone().or_else(|| {
                client
                    .as_ref()
                    .map(|client| client.connection_shutdown_signal())
            });
            let finished = match &shutdown_signal {
                Some(signal) => {
                    let shutdown = wacore::runtime::wait_for_shutdown(signal);
                    futures::pin_mut!(bounded, shutdown);
                    match futures::future::select(bounded, shutdown).await {
                        futures::future::Either::Left((Ok(Ok(())), _)) => true,
                        futures::future::Either::Left((Ok(Err(_)), _)) => {
                            done_terminated = true;
                            false
                        }
                        _ => false,
                    }
                }
                None => match bounded.await {
                    Ok(Ok(())) => true,
                    Ok(Err(_)) => {
                        done_terminated = true;
                        false
                    }
                    Err(_) => false,
                },
            };
            rollback_finished = finished;
        }
        if rollback_finished {
            if matches!(acknowledgement, ScheduledAcknowledgement::Rejected { .. })
                && let Some(guard) = context.scheduled.as_mut()
            {
                guard.restore();
            }
            drop(context);
            let _ = result_tx.send(acknowledgement);
            return;
        }
        // The bound or shutdown expired first. Report the known
        // acknowledgement now, drop everything except the wire guard
        // and the completion receiver, then keep waiting only for
        // rollback confirmation. No second shutdown race runs here: a
        // signal that already fired must not abandon the wire when
        // cleanup confirms right after. A late confirmed rollback
        // still restores the wire exactly once for a dropped or
        // timed-out caller, and an unconfirmed one never does.
        let rejected = matches!(acknowledgement, ScheduledAcknowledgement::Rejected { .. });
        let _ = result_tx.send(acknowledgement);
        let mut guard = context.scheduled.take();
        drop(context);
        drop(client);
        drop(to);
        drop(message);
        drop(key);
        drop(runtime);
        if let crate::send::GroupRollbackCompletion::Waiting(done) = rollback_done
            && !done_terminated
            && matches!(done.await, Ok(()))
            && rejected
            && let Some(guard) = guard.as_mut()
        {
            guard.restore();
        }
    }));
}

struct CancelRepair {
    client: std::sync::Weak<Client>,
    chat: Jid,
    target: MessageId,
}

pub(crate) struct ScheduledWriteObserver {
    handoff: Arc<ScheduledAckHandoff>,
    runtime: Arc<dyn wacore::runtime::Runtime>,
    cancel: Option<CancelRepair>,
}

impl wacore::socket::noise_socket::SendObserver for ScheduledWriteObserver {
    fn should_discard(&self) -> bool {
        self.handoff.worker_should_discard()
    }

    fn flush_after(&self) -> bool {
        self.cancel.is_some()
    }

    fn sending(&self) {
        self.handoff.mark_sending(&*self.runtime);
        if let Some(cancel) = &self.cancel
            && let Some(client) = cancel.client.upgrade()
        {
            client.cancel_group_message_repair(&cancel.chat, cancel.target.as_str());
        }
    }

    fn sent(&self) {}
}

impl Drop for ScheduledWriteObserver {
    fn drop(&mut self) {
        // Dropping before sending proves this job will never write. That
        // covers encryption failure and socket teardown after the worker
        // claimed the job, where no error reaches a dropped caller.
        self.handoff.discard_if_unresolved();
    }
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

const HANDOFF_CALLER: u8 = 0;
const HANDOFF_DISCARDED: u8 = 1;
const HANDOFF_COMMITTED: u8 = 2;
const HANDOFF_SENDING: u8 = 3;

/// Single-winner ownership of one scheduled attempt between the caller
/// future, the socket worker holding the observer, and the detached
/// settler. The attempt starts in `CALLER`. Dropping the caller context
/// claims `DISCARDED` with one strong compare exchange. The worker claims
/// `COMMITTED` the same way at the `should_discard` boundary, before it
/// encrypts anything. Exactly one side wins that exchange. A caller win
/// makes the worker reject the queued job before it consumes a nonce, so
/// restoring the wire and freeing the waiter at the drop is safe. A worker
/// win means the job may send, so the caller context transfers to the
/// settler instead. `SENDING` records that the observer's sending hook
/// ran. `DISCARDED` after a claim, recorded when the observer drops
/// without sending, proves the claimed job never wrote. The settler waits
/// on `resolved` for either terminal state before it starts any ack
/// deadline.
pub(crate) struct ScheduledAckHandoff {
    phase: AtomicU8,
    resolved: event_listener::Event,
    /// The ack deadline, armed by the sending hook itself via the
    /// runtime clock at the moment the write begins. Arming here (not
    /// at the settler's first poll) is what makes the window immune
    /// to when the settler task happens to be scheduled.
    deadline: std::sync::Mutex<
        Option<(
            wacore::runtime::BoxFuture<'static, ()>,
            wacore::time::Instant,
        )>,
    >,
}

impl ScheduledAckHandoff {
    pub(crate) fn new() -> Self {
        Self {
            phase: AtomicU8::new(HANDOFF_CALLER),
            resolved: event_listener::Event::new(),
            deadline: std::sync::Mutex::new(None),
        }
    }

    fn phase(&self) -> u8 {
        self.phase.load(Ordering::Acquire)
    }

    fn is_sending(&self) -> bool {
        self.phase() == HANDOFF_SENDING
    }

    fn is_discarded(&self) -> bool {
        self.phase() == HANDOFF_DISCARDED
    }

    fn wake(&self) {
        self.resolved.notify(usize::MAX);
    }

    /// Worker side of the exchange. True means the caller won and the
    /// queued job must be discarded.
    fn worker_should_discard(&self) -> bool {
        match self.phase.compare_exchange(
            HANDOFF_CALLER,
            HANDOFF_COMMITTED,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => false,
            Err(actual) => actual == HANDOFF_DISCARDED,
        }
    }

    fn mark_sending(&self, runtime: &dyn wacore::runtime::Runtime) {
        loop {
            match self.phase() {
                HANDOFF_SENDING => {
                    self.wake();
                    return;
                }
                // A proven discard is terminal: a late sending hook
                // must not resurrect the attempt into SENDING.
                HANDOFF_DISCARDED => return,
                current => {
                    // Fill the deadline before publishing SENDING: a
                    // settler that observes the phase must always
                    // find the armed window, never synthesize a
                    // later one.
                    {
                        let mut deadline = self.deadline.lock().unwrap_or_else(|p| p.into_inner());
                        if deadline.is_none() {
                            *deadline = Some((
                                runtime.sleep(SCHEDULED_ACK_WINDOW),
                                runtime.monotonic_time() + SCHEDULED_ACK_WINDOW,
                            ));
                        }
                    }
                    if self
                        .phase
                        .compare_exchange(
                            current,
                            HANDOFF_SENDING,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                    {
                        self.wake();
                        return;
                    }
                }
            }
        }
    }

    /// Take the hook-armed deadline, if the sending hook ran. The
    /// settler is the only taker.
    fn take_deadline(
        &self,
    ) -> Option<(
        wacore::runtime::BoxFuture<'static, ()>,
        wacore::time::Instant,
    )> {
        self.deadline
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
    }

    /// Caller side of the exchange, from the ack context drop. True means
    /// the caller won, or the attempt was already discarded, so context
    /// drop restores locally instead of transferring to the settler.
    pub(crate) fn claim_discard(&self) -> bool {
        match self.phase.compare_exchange(
            HANDOFF_CALLER,
            HANDOFF_DISCARDED,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => {
                self.wake();
                true
            }
            Err(actual) => actual == HANDOFF_DISCARDED,
        }
    }

    /// Observer drop before sending. Exchanges from whichever
    /// unresolved phase the job actually holds, so a sending job is
    /// left alone; loops because the claim can land between the
    /// read and the exchange.
    fn discard_if_unresolved(&self) {
        loop {
            let current = self.phase();
            if !matches!(current, HANDOFF_CALLER | HANDOFF_COMMITTED) {
                return;
            }
            if self
                .phase
                .compare_exchange(
                    current,
                    HANDOFF_DISCARDED,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                self.wake();
                return;
            }
        }
    }

    /// Only for a caller that already received the terminal error for a
    /// claimed job that never reached sending. The worker has finished
    /// with the job at that point, so recording the discard lets the
    /// normal context drop restore locally. The exchange refuses to
    /// clobber a racing SENDING transition: that job may have begun
    /// writing, so its discard is not proven.
    fn force_discard(&self) {
        if self
            .phase
            .compare_exchange(
                HANDOFF_COMMITTED,
                HANDOFF_DISCARDED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            self.wake();
        }
    }

    /// True when the claim resolved as a proven discard instead of a send.
    async fn wait_until_sending_or_discarded(&self) -> bool {
        loop {
            let listener = self.resolved.listen();
            match self.phase() {
                HANDOFF_SENDING => return false,
                HANDOFF_DISCARDED => return true,
                _ => listener.await,
            }
        }
    }
}

/// Owns the publish wire taken from its cell for one attempt. Dropping the
/// guard puts the wire back in the cell only when the handoff phase says
/// the caller discarded the attempt, which proves the worker cannot send
/// it. In every other phase the guard drops without restoring, so a retry
/// can never blindly duplicate a stanza that may have begun writing. The
/// settler restores explicitly only on a rejected ack. Accepted,
/// indeterminate and timed-out settlements therefore consume the wire.
pub(crate) struct ScheduledWireGuard {
    cell: Arc<std::sync::Mutex<Option<ScheduledWire>>>,
    wire: Option<ScheduledWire>,
    handoff: Arc<ScheduledAckHandoff>,
}

impl ScheduledWireGuard {
    pub(crate) fn new(
        cell: Arc<std::sync::Mutex<Option<ScheduledWire>>>,
        wire: ScheduledWire,
        handoff: Arc<ScheduledAckHandoff>,
    ) -> Self {
        Self {
            cell,
            wire: Some(wire),
            handoff,
        }
    }

    pub(crate) fn as_scheduled(&self) -> Option<&ScheduledWire> {
        self.wire.as_ref()
    }

    pub(crate) fn has_scheduled(&self) -> bool {
        self.wire.is_some()
    }

    pub(crate) fn take_scheduled(&mut self) -> Option<ScheduledWire> {
        self.wire.take()
    }

    pub(crate) fn restore(&mut self) {
        self.put_back();
    }

    fn put_back(&mut self) {
        let Some(wire) = self.wire.take() else {
            return;
        };
        let mut cell = self.cell.lock().unwrap_or_else(|p| p.into_inner());
        if cell.is_none() {
            *cell = Some(wire);
        }
    }
}

impl Drop for ScheduledWireGuard {
    fn drop(&mut self) {
        if self.handoff.is_discarded() {
            self.put_back();
        }
    }
}

pub(crate) struct ScheduledWire {
    retry: ScheduledRetry,
    reporting_content: Option<Vec<u8>>,
    message_secret: wacore::types::message_secret::MessageSecret,
}

impl ScheduledWire {
    pub(crate) fn new(
        retry: ScheduledRetry,
        reporting_content: Option<Vec<u8>>,
        message_secret: wacore::types::message_secret::MessageSecret,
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
            SendError::InvalidRequest(crate::error::InvalidSendRequest::MissingMaterial(
                crate::error::MissingMaterial::RevealEnvelope,
            ))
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
    ) -> Option<wacore::types::message_secret::MessageSecret> {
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

    struct SettlerAttempt {
        client: Arc<Client>,
        handoff: Arc<ScheduledAckHandoff>,
        observer: ScheduledWriteObserver,
        result_rx: futures::channel::oneshot::Receiver<ScheduledAcknowledgement>,
        cell: Arc<std::sync::Mutex<Option<ScheduledWire>>>,
        ack_tx: Option<
            futures::channel::oneshot::Sender<(
                Arc<wacore_binary::OwnedNodeRef>,
                wacore::time::Instant,
            )>,
        >,
        /// Held contexts only: the filled ack context whose transfer to
        /// the settler the test controls (drop-transfer or explicit
        /// detach), so sending and transfer can be staged independently.
        context: Option<SendAckContext>,
    }

    fn settler_waiter_is_free(client: &Arc<Client>) -> bool {
        let Some((rx, generation)) = client.try_register_ack_waiter("CLAIMED-ID") else {
            return false;
        };
        drop(rx);
        drop(crate::request::ResponseWaiterGuard::new(
            client.response_waiters.clone(),
            "CLAIMED-ID".to_owned(),
            generation,
        ));
        true
    }

    /// Worker claims the job, the caller context drops into the real
    /// settler, and the settler parks waiting for the claim to resolve.
    async fn settler_claimed_attempt(direct_ack: bool) -> SettlerAttempt {
        settler_claimed_attempt_inner(direct_ack, true).await
    }

    /// Held variant: the caller context stays with the test so the
    /// sending hook and the context transfer can be staged separately.
    async fn settler_claimed_attempt_held() -> SettlerAttempt {
        settler_claimed_attempt_inner(false, false).await
    }

    async fn settler_claimed_attempt_inner(direct_ack: bool, drop_context: bool) -> SettlerAttempt {
        use wacore::socket::noise_socket::SendObserver;

        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        // With a direct ack channel the registered entry is a dummy whose
        // receiver is dropped unused, so the entry stays registered until
        // the settler guard drops it and the test can deliver the ack
        // without resolving the entry through the waiter map.
        let (ack_rx, ack_tx, generation) = if direct_ack {
            let (dummy_tx, _dummy_rx) = futures::channel::oneshot::channel();
            let generation = client
                .response_waiters
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .try_insert_guarded(
                    "CLAIMED-ID".to_owned(),
                    crate::client::ResponseWaiter::Iq(dummy_tx),
                )
                .unwrap();
            let (ack_tx, ack_rx) = futures::channel::oneshot::channel();
            (ack_rx, Some(ack_tx), generation)
        } else {
            let (ack_rx, generation) = client.try_register_timed_ack_waiter("CLAIMED-ID").unwrap();
            (ack_rx, None, generation)
        };
        let waiter_guard = crate::request::ResponseWaiterGuard::new(
            client.response_waiters.clone(),
            "CLAIMED-ID".to_owned(),
            generation,
        );

        let handoff = Arc::new(ScheduledAckHandoff::new());
        let cell = Arc::new(std::sync::Mutex::new(Some(ScheduledWire::new(
            ScheduledRetry {
                kind: ScheduledKind::Text,
                scheduled_at: 1,
            },
            None,
            crate::MessageSecret::from_bytes([7u8; 32]),
        ))));
        let wire = cell
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
            .unwrap();

        let observer = ScheduledWriteObserver {
            handoff: Arc::clone(&handoff),
            runtime: Arc::clone(&client.runtime),
            cancel: None,
        };
        assert!(!observer.should_discard(), "worker wins the claim");

        let (parts_tx, parts_rx) = futures::channel::oneshot::channel::<SendAckContext>();
        let (result_tx, result_rx) =
            futures::channel::oneshot::channel::<ScheduledAcknowledgement>();
        spawn_scheduled_ack_settler(DetachedAckSettler {
            client: Some(Arc::clone(&client)),
            runtime: Arc::clone(&client.runtime),
            ack: ack_rx,
            parts_rx,
            handoff: Arc::clone(&handoff),
            result_tx,
            to: "100000000000777@s.whatsapp.net".parse().unwrap(),
            message: Arc::new(wa::Message::text("claimed")),
            key: None,
            publishes: true,
            message_id: "CLAIMED-ID".to_owned(),
        });

        let context = SendAckContext {
            expected_phash: None,
            scheduled: Some(ScheduledWireGuard::new(
                cell.clone(),
                wire,
                Arc::clone(&handoff),
            )),
            scheduled_cancel_rkid: None,
            repair: None,
            ack_waiter_guard: Some(waiter_guard),
            handoff: Some(Arc::clone(&handoff)),
            shutdown: None,
            detach: Some(Box::new(move |parts| {
                let _ = parts_tx.send(parts);
            })),
        };
        let context = if drop_context {
            drop(context);
            None
        } else {
            Some(context)
        };

        SettlerAttempt {
            client,
            handoff,
            observer,
            result_rx,
            cell,
            ack_tx,
            context,
        }
    }

    async fn wait_for_settler_claim(attempt: &SettlerAttempt) {
        crate::test_utils::wait_for_notifier_listeners(&attempt.handoff.resolved, 1).await;
    }

    async fn advance_paused_clock(seconds: u64) {
        tokio::time::advance(Duration::from_secs(seconds)).await;
        tokio::task::yield_now().await;
    }

    async fn poll_settler_result(
        result_rx: &mut futures::channel::oneshot::Receiver<ScheduledAcknowledgement>,
    ) -> ScheduledAcknowledgement {
        let started = wacore::time::Instant::now();
        loop {
            match futures::poll!(&mut *result_rx) {
                std::task::Poll::Ready(result) => {
                    break result.expect("settler must report a result");
                }
                std::task::Poll::Pending => {
                    assert!(
                        started.elapsed() < Duration::from_secs(5),
                        "settler must report a result"
                    );
                    tokio::task::yield_now().await;
                }
            }
        }
    }

    fn claimed_ack() -> Node {
        wacore_binary::builder::NodeBuilder::new("ack")
            .attr("class", "message")
            .attr("id", "CLAIMED-ID")
            .build()
    }

    /// Hold the wire cell, run the settlement trigger, and require the
    /// waiter to free while restoration is still blocked on the held
    /// cell. Holding the cell across the trigger is the point.
    #[allow(clippy::await_holding_lock)]
    async fn waiter_freed_while_cell_held<T>(
        client: &Arc<Client>,
        cell: &Arc<std::sync::Mutex<Option<ScheduledWire>>>,
        trigger: impl FnOnce() -> T,
    ) -> T {
        let cell_hold = cell.lock().unwrap_or_else(|p| p.into_inner());
        let output = trigger();
        crate::test_utils::poll_until("waiter freed while restoration is held", || {
            settler_waiter_is_free(client)
        })
        .await;
        drop(cell_hold);
        output
    }

    /// Worker claims, caller drops, then the observer drops without
    /// sending. The production settler must restore the wire and free
    /// the waiter. Advancing the paused clock past the ack window while
    /// merely claimed proves no deadline started.
    #[tokio::test]
    async fn claimed_job_dropped_before_sending_restores_wire_and_frees_waiter() {
        let mut attempt = settler_claimed_attempt(false).await;
        wait_for_settler_claim(&attempt).await;

        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(31)).await;
        tokio::task::yield_now().await;
        assert!(
            futures::poll!(&mut attempt.result_rx).is_pending(),
            "no ack deadline may run while merely claimed"
        );
        assert!(
            attempt
                .cell
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_none(),
            "nothing restores while the claim is unresolved"
        );
        assert!(
            !settler_waiter_is_free(&attempt.client),
            "the waiter stays held while the claim is unresolved"
        );

        drop(attempt.observer);
        // Paused Tokio time would never elapse a tokio timeout;
        // poll on the real clock instead.
        let result = poll_settler_result(&mut attempt.result_rx).await;
        assert_eq!(result, ScheduledAcknowledgement::Indeterminate);
        assert!(
            attempt
                .cell
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_some(),
            "the settler must restore the wire for a proven discard"
        );
        assert!(
            settler_waiter_is_free(&attempt.client),
            "the settler must free the waiter for a proven discard"
        );
    }

    /// Worker claims, caller drops, then sending runs and an accepted
    /// ack lands. The production settler must settle Accepted, keep the
    /// wire consumed, and release the waiter.
    #[tokio::test]
    async fn claimed_job_then_sending_settles_accepted() {
        use wacore::socket::noise_socket::SendObserver;

        let mut attempt = settler_claimed_attempt(false).await;
        wait_for_settler_claim(&attempt).await;
        attempt.observer.sending();

        let ack = wacore_binary::builder::NodeBuilder::new("ack")
            .attr("class", "message")
            .attr("id", "CLAIMED-ID")
            .build();
        assert!(
            attempt
                .client
                .handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&ack)),
            "the settler waiter must claim the ack"
        );
        let result = tokio::time::timeout(Duration::from_secs(5), &mut attempt.result_rx)
            .await
            .expect("accepted ack must settle")
            .expect("settler must report a result");
        assert_eq!(result, ScheduledAcknowledgement::Accepted);
        assert!(
            attempt
                .cell
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_none(),
            "an accepted ack keeps the wire consumed"
        );
        assert!(
            settler_waiter_is_free(&attempt.client),
            "the settler releases the waiter after the ack"
        );
    }

    /// Worker claims, caller drops, sending runs, and no ack ever
    /// lands. Under a paused clock the ack deadline starts at sending
    /// and expires into Indeterminate with the wire consumed.
    #[tokio::test]
    async fn claimed_job_then_sending_times_out_under_paused_time() {
        use wacore::socket::noise_socket::SendObserver;

        let mut attempt = settler_claimed_attempt(false).await;
        wait_for_settler_claim(&attempt).await;

        tokio::time::pause();
        attempt.observer.sending();
        crate::test_utils::poll_until("settler to leave the claim wait", || {
            attempt.handoff.resolved.total_listeners() == 0
        })
        .await;
        tokio::time::advance(Duration::from_secs(29)).await;
        tokio::task::yield_now().await;
        assert!(
            futures::poll!(&mut attempt.result_rx).is_pending(),
            "the ack deadline must not fire before 30 seconds"
        );
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::task::yield_now().await;

        // Poll the result directly instead of wrapping it in a second
        // virtual timer, which would let the clock slip past the
        // deadline being measured. A real-time bound caps a hang, and
        // the virtual instant must not move while polling.
        let virtual_at_deadline = tokio::time::Instant::now();
        let real_started = wacore::time::Instant::now();
        let result = loop {
            match futures::poll!(&mut attempt.result_rx) {
                std::task::Poll::Ready(result) => {
                    break result.expect("settler must report a result");
                }
                std::task::Poll::Pending => {
                    assert!(
                        real_started.elapsed() < Duration::from_secs(5),
                        "ack deadline must expire just past 30 seconds"
                    );
                    tokio::task::yield_now().await;
                }
            }
        };
        assert_eq!(
            tokio::time::Instant::now(),
            virtual_at_deadline,
            "polling must not advance virtual time"
        );
        assert_eq!(result, ScheduledAcknowledgement::Indeterminate);
        assert!(
            attempt
                .cell
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_none(),
            "a timed-out ack keeps the wire consumed"
        );
        assert!(
            settler_waiter_is_free(&attempt.client),
            "the settler releases the waiter after the timeout"
        );
    }

    /// Sending at t=0 starts the ack window. The write returns and the
    /// pipeline detaches the context only at t=40, after an ack that
    /// arrived at t=35. The late buffered ack must not bypass the t=30
    /// deadline the window already passed.
    #[tokio::test]
    async fn ack_window_starts_at_sending_not_late_detach_transfer() {
        use wacore::socket::noise_socket::SendObserver;

        let mut attempt = settler_claimed_attempt_held().await;
        wait_for_settler_claim(&attempt).await;
        tokio::time::pause();
        attempt.observer.sending();
        crate::test_utils::poll_until("settler to enter the ack window", || {
            attempt.handoff.resolved.total_listeners() == 0
        })
        .await;
        advance_paused_clock(35).await;
        let ack = claimed_ack();
        assert!(
            attempt
                .client
                .handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&ack)),
            "the settler waiter must claim the ack"
        );
        advance_paused_clock(5).await;
        let mut context = attempt.context.take().expect("held context");
        let detach = context.detach.take().expect("pending detach");
        detach(std::mem::take(&mut context));

        let result = poll_settler_result(&mut attempt.result_rx).await;
        assert_eq!(
            result,
            ScheduledAcknowledgement::Indeterminate,
            "an ack past the sending-based deadline stays indeterminate"
        );
        assert!(
            attempt
                .cell
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_none(),
            "a timed-out ack keeps the wire consumed"
        );
        assert!(
            settler_waiter_is_free(&attempt.client),
            "the settler releases the waiter after the timeout"
        );
    }

    /// Same late transfer, but the ack arrived at t=10, inside the
    /// window. The timely ack must survive the transfer at t=40 and
    /// settle the send instead of being lost to the elapsed deadline.
    #[tokio::test]
    async fn ack_window_keeps_timely_ack_across_late_drop_transfer() {
        use wacore::socket::noise_socket::SendObserver;

        let mut attempt = settler_claimed_attempt_held().await;
        wait_for_settler_claim(&attempt).await;
        tokio::time::pause();
        attempt.observer.sending();
        crate::test_utils::poll_until("settler to enter the ack window", || {
            attempt.handoff.resolved.total_listeners() == 0
        })
        .await;
        advance_paused_clock(10).await;
        let ack = claimed_ack();
        assert!(
            attempt
                .client
                .handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&ack)),
            "the settler waiter must claim the ack"
        );
        advance_paused_clock(30).await;
        drop(attempt.context.take().expect("held context"));

        let result = poll_settler_result(&mut attempt.result_rx).await;
        assert_eq!(
            result,
            ScheduledAcknowledgement::Accepted,
            "a timely ack is not lost to a late transfer"
        );
        assert!(
            attempt
                .cell
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_none(),
            "an accepted ack keeps the wire consumed"
        );
        assert!(
            settler_waiter_is_free(&attempt.client),
            "the settler releases the waiter after the ack"
        );
    }

    /// Sending at t=0, the caller drops at t=2 and the context drop
    /// transfers ownership then. The ack at t=31 is past the window
    /// that started at sending, so the drop path settles the same
    /// indeterminate outcome as the late-write path.
    #[tokio::test]
    async fn ack_window_runs_from_sending_when_drop_transfers_first() {
        use wacore::socket::noise_socket::SendObserver;

        let mut attempt = settler_claimed_attempt_held().await;
        wait_for_settler_claim(&attempt).await;
        tokio::time::pause();
        attempt.observer.sending();
        crate::test_utils::poll_until("settler to enter the ack window", || {
            attempt.handoff.resolved.total_listeners() == 0
        })
        .await;
        advance_paused_clock(2).await;
        drop(attempt.context.take().expect("held context"));
        advance_paused_clock(29).await;
        let ack = claimed_ack();
        attempt
            .client
            .handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&ack));

        let result = poll_settler_result(&mut attempt.result_rx).await;
        assert_eq!(
            result,
            ScheduledAcknowledgement::Indeterminate,
            "the window runs from sending, not from the drop transfer"
        );
        assert!(
            attempt
                .cell
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_none(),
            "a timed-out ack keeps the wire consumed"
        );
    }

    /// The ack deadline is armed by the sending hook itself, on the
    /// runtime clock, at the moment sending runs. It expires 30
    /// seconds later whether or not any settler task ever polls it,
    /// and a merely claimed job arms nothing. The settler-side race
    /// against this deadline is covered by the window tests above;
    /// this control isolates the arming point from settler scheduling.
    #[tokio::test]
    async fn ack_deadline_arms_at_the_sending_hook_on_the_runtime_clock() {
        use wacore::socket::noise_socket::SendObserver;

        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        let handoff = Arc::new(ScheduledAckHandoff::new());
        let observer = ScheduledWriteObserver {
            handoff: Arc::clone(&handoff),
            runtime: Arc::clone(&client.runtime),
            cancel: None,
        };
        tokio::time::pause();
        observer.sending();
        let (mut deadline, _deadline_at) = handoff
            .take_deadline()
            .expect("the sending hook arms the deadline");
        advance_paused_clock(29).await;
        assert!(
            futures::poll!(deadline.as_mut()).is_pending(),
            "the armed deadline must not fire before 30 seconds"
        );
        advance_paused_clock(2).await;
        assert!(
            futures::poll!(deadline.as_mut()).is_ready(),
            "the armed deadline expires 30 seconds after sending, unpolled"
        );

        let claimed = Arc::new(ScheduledAckHandoff::new());
        advance_paused_clock(31).await;
        assert!(
            claimed.take_deadline().is_none(),
            "a merely claimed job arms no deadline"
        );
    }

    /// Hold the wire cell while the proven-discard settlement runs. The
    /// settler must free the waiter before it tries to restore the wire,
    /// so a retry can never observe a restored wire whose id is still
    /// occupied by the old waiter.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn discarded_settlement_frees_waiter_before_restoring_wire() {
        let mut attempt = settler_claimed_attempt(false).await;
        wait_for_settler_claim(&attempt).await;

        let observer = attempt.observer;
        waiter_freed_while_cell_held(&attempt.client, &attempt.cell, move || {
            drop(observer);
        })
        .await;

        let result = tokio::time::timeout(Duration::from_secs(5), &mut attempt.result_rx)
            .await
            .expect("discard settlement must complete")
            .expect("settler must report a result");
        assert_eq!(result, ScheduledAcknowledgement::Indeterminate);
        assert!(
            attempt
                .cell
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_some(),
            "the wire is restored after the waiter is freed"
        );
    }

    /// Same ordering on the rejected-ack settlement. The ack arrives
    /// over a direct channel so the dummy waiter entry stays registered
    /// until the settler guard drops it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn rejected_settlement_frees_waiter_before_restoring_wire() {
        use wacore::socket::noise_socket::SendObserver;

        let mut attempt = settler_claimed_attempt(true).await;
        wait_for_settler_claim(&attempt).await;

        let observer = attempt.observer;
        let ack_tx = attempt.ack_tx.take().expect("direct ack channel");
        let nack = wacore_binary::builder::NodeBuilder::new("ack")
            .attr("class", "message")
            .attr("id", "CLAIMED-ID")
            .attr("error", "420")
            .build();
        let ack = crate::test_utils::node_to_owned_ref(&nack);
        waiter_freed_while_cell_held(&attempt.client, &attempt.cell, move || {
            observer.sending();
            let _ = ack_tx.send((ack, wacore::time::Instant::now()));
        })
        .await;

        let result = tokio::time::timeout(Duration::from_secs(5), &mut attempt.result_rx)
            .await
            .expect("rejected settlement must complete")
            .expect("settler must report a result");
        assert_eq!(
            result,
            ScheduledAcknowledgement::Rejected {
                code: "420".to_owned()
            }
        );
        assert!(
            attempt
                .cell
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_some(),
            "the wire is restored after the waiter is freed"
        );
    }

    /// Same ordering on the caller-drop discard path. The context drops
    /// on a plain thread while the test holds the wire cell. The waiter
    /// guard must drop before the wire guard field restores.
    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn caller_drop_frees_waiter_before_restoring_wire() {
        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        let (ack_rx, generation) = client.try_register_timed_ack_waiter("CLAIMED-ID").unwrap();
        drop(ack_rx);
        let waiter_guard = crate::request::ResponseWaiterGuard::new(
            client.response_waiters.clone(),
            "CLAIMED-ID".to_owned(),
            generation,
        );
        let handoff = Arc::new(ScheduledAckHandoff::new());
        let cell = Arc::new(std::sync::Mutex::new(Some(ScheduledWire::new(
            ScheduledRetry {
                kind: ScheduledKind::Text,
                scheduled_at: 1,
            },
            None,
            crate::MessageSecret::from_bytes([7u8; 32]),
        ))));
        let wire = cell
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
            .unwrap();
        let (parts_tx, _parts_rx) = futures::channel::oneshot::channel::<SendAckContext>();
        let context = SendAckContext {
            expected_phash: None,
            scheduled: Some(ScheduledWireGuard::new(
                cell.clone(),
                wire,
                Arc::clone(&handoff),
            )),
            scheduled_cancel_rkid: None,
            repair: None,
            ack_waiter_guard: Some(waiter_guard),
            handoff: Some(handoff),
            shutdown: None,
            detach: Some(Box::new(move |parts| {
                let _ = parts_tx.send(parts);
            })),
        };

        let handle = waiter_freed_while_cell_held(&client, &cell, move || {
            std::thread::spawn(move || drop(context))
        })
        .await;
        handle.join().expect("context drop thread must finish");

        assert!(
            cell.lock().unwrap_or_else(|p| p.into_inner()).is_some(),
            "the wire is restored after the waiter is freed"
        );
        assert!(settler_waiter_is_free(&client));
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
        assert!(manager.scheduled_cancels_existing().is_none());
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
