mod parse_job;
use parse_job::HistoryParseJob;

use crate::types::events::{CallLogHistory, Event, LazyHistorySync};
use bytes::Bytes;
use std::sync::Arc;
use wacore::history_sync::{
    HistoryMsgSecretRecordRef, HistoryMsgSecretRecordVisitor, TcTokenCandidate,
};
use wacore::messages::DetachedHistorySyncNotification;
use wacore::msg_secret::{MsgSecretPolicy, MsgSecretRetention, RetentionClass};
use wacore::store::traits::MsgSecretEntry;
use wacore::sync_engine::history::{
    HistoryAdmission, HistoryPublication, HistoryReceiptPoint, HistoryRecovery,
};
use wacore::types::byte_roles::OnDemandHistoryDigest;
use wacore_binary::{Jid, JidExt as _};

use sha2::{Digest as _, Sha256};

use crate::HistorySyncKey;
use crate::client::Client;
use crate::types::history_sync_admission::{HistorySyncDecision, HistorySyncMetadata};

const HISTORY_MSG_SECRET_SIZE: usize = wacore::reporting_token::MESSAGE_SECRET_SIZE;
const INLINE_NOTIFICATION_ENCODING_THRESHOLD: usize = 256 * 1024;

/// Error returned when replaying, validating, or acknowledging history sync payloads.
#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum HistorySyncError {
    #[error("{0}")]
    InvalidJid(#[from] wacore_binary::jid::JidError),
    #[error("{0}")]
    Client(#[from] crate::client::ClientError),
    #[error("{0}")]
    DecodeNotification(#[from] waproto::protobuf::DecodeError),
    #[error("{0}")]
    DecodeCarrier(#[from] wacore::messages::PlaintextDecodeError),
    #[error("{0}")]
    MediaRetry(#[from] wacore::media_retry::MediaRetryError),
    #[error("history sync durability hook is not registered")]
    DurabilityHookNotRegistered,
    #[error("history notification does not belong to this Client account")]
    NotificationAccountMismatch,
    #[error("history sync is shutting down")]
    ShuttingDown,
    #[error("history notification decoder stopped")]
    DecoderStopped,
    #[error("history sync capture or processing did not complete")]
    ProcessingIncomplete,
    #[error("history sync work queue is unavailable")]
    WorkQueueUnavailable,
    #[error("history sync processing capacity is full")]
    ProcessingCapacityFull,
    #[error("history notification encoding did not complete")]
    EncodingIncomplete,
    #[error("{0}")]
    Hook(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl std::fmt::Debug for HistorySyncError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

// Download cancellation stops I/O, but queued/running crypto cannot be
// interrupted. Keep history accounting alive in those physical CPU jobs.
struct HistoryDownloadRuntime {
    inner: Arc<dyn wacore::runtime::Runtime>,
    tracker: crate::sync_task::HistorySyncTaskTracker,
}

#[cfg(not(target_arch = "wasm32"))]
type HistoryBlockingJob = Box<dyn FnOnce() + Send + 'static>;
#[cfg(target_arch = "wasm32")]
type HistoryBlockingJob = Box<dyn FnOnce() + 'static>;

impl wacore::runtime::Runtime for HistoryDownloadRuntime {
    #[cfg(not(target_arch = "wasm32"))]
    fn try_spawn_detached(&self, future: wacore::runtime::BoxFuture<'static, ()>) -> bool {
        self.spawn_detached(future);
        true
    }
    fn crypto_provider(
        &self,
    ) -> Option<Arc<dyn wacore::libsignal::crypto::SymmetricCryptoProvider>> {
        self.inner.crypto_provider()
    }

    #[cfg(feature = "instance-clock")]
    fn clock(&self) -> Option<&Arc<dyn wacore::time::Clock>> {
        self.inner.clock()
    }

    fn spawn(
        &self,
        future: wacore::runtime::BoxFuture<'static, ()>,
    ) -> wacore::runtime::AbortHandle {
        self.inner.spawn(future)
    }
    fn spawn_detached(&self, future: wacore::runtime::BoxFuture<'static, ()>) {
        self.inner.spawn_detached(future);
    }
    fn sleep(&self, duration: std::time::Duration) -> wacore::runtime::BoxFuture<'static, ()> {
        self.inner.sleep(duration)
    }
    fn spawn_blocking(&self, job: HistoryBlockingJob) -> wacore::runtime::BoxFuture<'static, ()> {
        let lease = self.tracker.blocking_lease();
        self.inner.spawn_blocking(Box::new(move || {
            let _lease = lease;
            job();
        }))
    }
    fn yield_now(&self) -> Option<wacore::runtime::BoxFuture<'static, ()>> {
        self.inner.yield_now()
    }
    fn yield_frequency(&self) -> u32 {
        self.inner.yield_frequency()
    }
}

fn encode_history_sync_notification(
    notification: DetachedHistorySyncNotification,
    wire: Vec<Bytes>,
    tracker: crate::sync_task::HistorySyncTaskTracker,
    mut hasher: Option<Sha256>,
) -> (
    DetachedHistorySyncNotification,
    Vec<u8>,
    crate::sync_task::HistorySyncTaskTracker,
    Option<OnDemandHistoryDigest>,
) {
    // Generated models discard unknown fields. Retain the original wire,
    // merging repeated singular submessages by concatenation, not re-encoding.
    let mut encoded = Vec::with_capacity(wire.iter().map(Bytes::len).sum());
    for fragment in wire {
        if let Some(hasher) = hasher.as_mut() {
            hasher.update(&fragment);
        }
        encoded.extend_from_slice(&fragment);
    }
    let digest = hasher.map(|hasher| OnDemandHistoryDigest::from_bytes(hasher.finalize().into()));
    (notification, encoded, tracker, digest)
}

/// Frees the outbound on-demand slot a live notification answers, if this
/// client has one pending for that session. Intake only: durable replay
/// reaches the inner processor without passing either live entry point, so
/// it never frees a slot here, and nothing about how the notification
/// itself is admitted or processed changes.
pub(crate) fn complete_on_demand_history_slot(
    client: &Client,
    notification: &DetachedHistorySyncNotification,
) {
    if notification.notification.sync_type
        == Some(waproto::whatsapp::message::HistorySyncType::ON_DEMAND)
        && let Some(session_id) = notification
            .notification
            .peer_data_request_session_id
            .as_deref()
    {
        client.complete_on_demand_history_request(session_id);
    }
}

fn history_sync_metadata<'a>(
    notification: &'a DetachedHistorySyncNotification,
) -> HistorySyncMetadata<'a> {
    HistorySyncMetadata {
        sync_type: notification
            .notification
            .sync_type
            .map(|sync_type| sync_type as i32),
        chunk_order: notification.notification.chunk_order,
        progress: notification.notification.progress,
        file_length: notification.notification.file_length,
        inline_payload_len: notification.inline_payload.as_ref().map(Bytes::len),
        peer_data_request_session_id: notification
            .notification
            .peer_data_request_session_id
            .as_deref(),
    }
}

/// Immutable seed policy snapshot shared by the streaming filter and the
/// persistence pass. Keeping one snapshot prevents a long parse from applying
/// different time boundaries at its two stages.
#[derive(Clone, Copy)]
struct HistorySecretSeedConfig {
    enabled: bool,
    policy: MsgSecretPolicy,
    retention: MsgSecretRetention,
    now: i64,
}

impl HistorySecretSeedConfig {
    fn at(config: &crate::cache_config::RuntimeCacheConfig, now: i64) -> Self {
        Self {
            enabled: config.seed_msg_secrets_from_history,
            policy: config.msg_secret_policy,
            retention: config.msg_secret_retention,
            now,
        }
    }

    #[inline]
    fn accepts_secret(self, secret_len: usize) -> bool {
        self.enabled && self.policy.persists() && secret_len == HISTORY_MSG_SECRET_SIZE
    }

    fn retained_class(
        self,
        secret_len: usize,
        chat_is_bot: bool,
        is_bot_invocation: bool,
        is_poll_or_event: bool,
        timestamp: Option<u64>,
    ) -> Option<RetentionClass> {
        if !self.accepts_secret(secret_len) {
            return None;
        }
        let class = wacore::msg_secret::classify_from_flags(
            chat_is_bot || is_bot_invocation,
            is_poll_or_event,
        );
        if self.policy.bot_only() && class != RetentionClass::Bot {
            return None;
        }
        if self.policy.prunes()
            && !wacore::msg_secret::within_seed_horizon(&self.retention, class, timestamp, self.now)
        {
            return None;
        }
        Some(class)
    }
}

/// Builds the store's final representation directly from each borrowed core
/// record. The parsed chat is cached per conversation; valid history syncs no
/// longer allocate an intermediate record or parse the same JID per message.
struct HistorySecretSeedCollector {
    config: HistorySecretSeedConfig,
    own_pn: Option<Jid>,
    own_lid: Option<Jid>,
    last_chat_id: String,
    last_chat_is_bot: Option<bool>,
    last_chat: Option<Jid>,
    last_chat_non_ad_id: Option<Arc<str>>,
    /// The raw participant field the previous group record resolved from, and
    /// the `Arc<str>` it resolved to. A group history arrives in bursts from
    /// the same sender, and resolving one costs a JID parse plus a fresh
    /// `Arc<str>` render per message; keyed on the raw field so the cache
    /// cannot disagree with what a re-resolve would produce. Scoped to one
    /// chat: both slots are cleared whenever `last_chat_id` changes, because
    /// the resolution also depends on the chat (a sender that *is* the chat
    /// aliases its id instead of getting its own).
    last_participant_raw: String,
    last_participant_sender_id: Option<Arc<str>>,
    entries: Vec<MsgSecretEntry>,
}

impl HistorySecretSeedCollector {
    fn new(config: HistorySecretSeedConfig, own_pn: Option<Jid>, own_lid: Option<Jid>) -> Self {
        Self {
            config,
            own_pn,
            own_lid,
            last_chat_id: String::new(),
            last_chat_is_bot: None,
            last_chat: None,
            last_chat_non_ad_id: None,
            last_participant_raw: String::new(),
            last_participant_sender_id: None,
            entries: Vec::new(),
        }
    }

    fn collect(&mut self, record: HistoryMsgSecretRecordRef<'_>) {
        if !self.config.accepts_secret(record.secret.len()) {
            return;
        }

        if self.last_chat_id != record.chat_id {
            self.last_chat_id.clear();
            self.last_chat_id.push_str(record.chat_id);
            self.last_chat = None;
            self.last_chat_non_ad_id = None;
            self.last_participant_raw.clear();
            self.last_participant_sender_id = None;
            self.last_chat_is_bot =
                wacore_binary::jid::parse_jid_ref(record.chat_id).map(|chat| chat.is_bot());
            if self.last_chat_is_bot.is_none()
                && let Ok(chat) = record.chat_id.parse::<Jid>()
            {
                self.last_chat_is_bot = Some(chat.is_bot());
                self.last_chat_non_ad_id = Some(chat.to_non_ad_arc_str());
                self.last_chat = Some(chat);
            }
        }

        let Some(class) = self.config.retained_class(
            record.secret.len(),
            self.last_chat_is_bot.unwrap_or(false),
            record.is_bot_invocation,
            record.is_poll_or_event,
            record.timestamp,
        ) else {
            return;
        };
        let expires_at = wacore::msg_secret::expires_at(
            self.config.policy,
            &self.config.retention,
            class,
            record.timestamp,
            self.config.now,
        );
        let message_ts = record
            .timestamp
            .and_then(|timestamp| i64::try_from(timestamp).ok())
            .unwrap_or(0);

        if self.last_chat.is_none() {
            let Ok(chat) = record.chat_id.parse::<Jid>() else {
                return;
            };
            self.last_chat_is_bot = Some(chat.is_bot());
            self.last_chat_non_ad_id = Some(chat.to_non_ad_arc_str());
            self.last_chat = Some(chat);
        }
        let (Some(chat), Some(chat_non_ad_id)) =
            (self.last_chat.as_ref(), self.last_chat_non_ad_id.as_ref())
        else {
            return;
        };

        let secret = match <&[u8; HISTORY_MSG_SECRET_SIZE]>::try_from(record.secret) {
            Ok(secret) => wacore::store::traits::MessageSecret::from_bytes(*secret),
            Err(_) => return,
        };
        let chat_id = Arc::clone(chat_non_ad_id);
        let msg_id: Arc<str> = Arc::from(record.msg_id);

        // Only the group branch reads a participant field, and it yields a
        // single sender, so a hit replaces the whole parse-and-render pass.
        let participant_raw = group_participant_raw(chat, record);
        if let Some(raw) = participant_raw
            && let Some(cached) = self.last_participant_sender_id.as_ref()
            && self.last_participant_raw == raw
        {
            self.entries.push(MsgSecretEntry {
                chat: chat_id,
                sender: Arc::clone(cached),
                msg_id,
                secret,
                expires_at,
                message_ts,
            });
            return;
        }

        let senders =
            history_msg_secret_senders(chat, record, self.own_pn.as_ref(), self.own_lid.as_ref());
        if senders.iter().all(Option::is_none) {
            return;
        }

        for sender in senders.into_iter().flatten() {
            let sender_id = MsgSecretEntry::sender_id_for(chat, &chat_id, &sender);
            if let Some(raw) = participant_raw {
                self.last_participant_raw.clear();
                self.last_participant_raw.push_str(raw);
                self.last_participant_sender_id = Some(Arc::clone(&sender_id));
            }
            self.entries.push(MsgSecretEntry {
                chat: Arc::clone(&chat_id),
                sender: sender_id,
                msg_id: Arc::clone(&msg_id),
                secret,
                expires_at,
                message_ts,
            });
        }
    }

    fn into_entries(self) -> Vec<MsgSecretEntry> {
        self.entries
    }
}

impl HistoryMsgSecretRecordVisitor for &mut HistorySecretSeedCollector {
    fn visit(&mut self, record: HistoryMsgSecretRecordRef<'_>) -> usize {
        let previous_len = self.entries.len();
        self.collect(record);
        self.entries.len() - previous_len
    }

    fn reserve(&mut self, additional: usize) {
        self.entries.reserve(additional);
    }

    fn retained_item_size(&self) -> Option<std::num::NonZeroUsize> {
        std::num::NonZeroUsize::new(size_of::<MsgSecretEntry>())
    }
}

/// Outcome of one inner history run. Replay treats both processed outcomes
/// as success, keeping ancillary writes best-effort there. Only `Processed`
/// makes a live copy eligible for duplicate coalescing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryTaskOutcome {
    Processed,
    ProcessedWithAncillaryFailure,
    Failed,
}

impl Client {
    pub(crate) fn history_sync_durability_hook(
        &self,
    ) -> Option<&Arc<dyn crate::HistorySyncDurabilityHook>> {
        self.history_sync_durability_registration
            .get()
            .map(|registration| registration.hook())
    }

    pub(crate) fn completed_on_demand_contains(&self, digest: &OnDemandHistoryDigest) -> bool {
        self.history_sync_durability_registration
            .get()
            .is_some_and(|registration| registration.completed_on_demand_contains(digest))
    }

    pub(crate) fn record_completed_on_demand(&self, digest: OnDemandHistoryDigest) {
        if let Some(registration) = self.history_sync_durability_registration.get() {
            registration.record_completed_on_demand(digest);
        }
    }

    /// Replay a host-retained notification for this Client's own account.
    ///
    /// `notification` is exactly the encoded protobuf supplied to
    /// [`crate::HistorySyncDurabilityHook::on_notification`]. Register the same
    /// idempotent hook before replaying. This does not consume or delete the
    /// host's record: the host decides when its recovery work is complete.
    /// A replay may repeat events and callbacks. It requires the account's
    /// identity to be loaded; downloaded chunks also need a connected socket.
    /// Inline payloads can be processed without a socket, but `Ok` only proves
    /// local capture/processing, not receipt delivery or remote acknowledgement.
    pub async fn replay_history_sync_notification(
        self: &Arc<Self>,
        key: &HistorySyncKey,
        notification: &[u8],
    ) -> Result<(), HistorySyncError> {
        if self.history_sync_durability_hook().is_none() {
            return Err(HistorySyncError::DurabilityHookNotRegistered);
        }
        let chat: Jid = key.chat.parse()?;
        let sender: Jid = key.sender.parse()?;
        let identity = self.persistence_manager.get_device_snapshot();
        if key.id.is_empty()
            || !crate::send::is_own_identity(identity.pn.as_ref(), identity.lid.as_ref(), &chat)
            || !crate::send::is_own_identity(identity.pn.as_ref(), identity.lid.as_ref(), &sender)
        {
            return Err(HistorySyncError::NotificationAccountMismatch);
        }
        drop(identity);
        // Reserve replay capacity before the shared pool so waiting replays
        // cannot occupy the slot needed to drain the normal sync queue. Both
        // limits precede decoding, whose inline copies belong to our budget.
        let replay_permit = self
            .acquire_history_sync_semaphore(&self.history_sync_activity.replay_permits)
            .await
            .ok_or(HistorySyncError::ShuttingDown)?;
        let permit = self
            .acquire_history_sync_permit()
            .await
            .ok_or(HistorySyncError::ShuttingDown)?;
        let mut tracker = self.begin_history_sync_task(0);
        tracker.set_processing_permits(permit, Some(replay_permit));
        let retained_wire;
        let notification: DetachedHistorySyncNotification = if notification.len()
            >= INLINE_NOTIFICATION_ENCODING_THRESHOLD
        {
            // The borrowed API needs an owned input for the blocking worker.
            // Bound each executor copy and yield even on runtimes without a
            // yield implementation; decoding and inline copies run off-thread.
            let mut encoded = Vec::with_capacity(notification.len());
            for chunk in notification.chunks(64 * 1024) {
                encoded.extend_from_slice(chunk);
                let mut yielded = false;
                futures::future::poll_fn(|cx| {
                    if yielded {
                        std::task::Poll::Ready(())
                    } else {
                        yielded = true;
                        cx.waker().wake_by_ref();
                        std::task::Poll::Pending
                    }
                })
                .await;
            }
            let encoded = Bytes::from(encoded);
            retained_wire = encoded.clone();
            let mut lease = tracker.blocking_lease();
            let (tx, rx) = futures::channel::oneshot::channel();
            let work = self.runtime.spawn_blocking(Box::new(move || {
                let result = waproto::codec::history_sync_notification_decode(&encoded)
                    .map(DetachedHistorySyncNotification::from);
                if let Ok(notification) = &result {
                    lease.set_payload_bytes(
                        notification.inline_payload.as_ref().map_or(0, Bytes::len),
                    );
                }
                let _ = tx.send(result);
            }));
            self.runtime.spawn(work).detach();
            rx.await.map_err(|_| HistorySyncError::DecoderStopped)??
        } else {
            retained_wire = Bytes::copy_from_slice(notification);
            let notification = waproto::codec::history_sync_notification_decode(notification)?;
            let notification = DetachedHistorySyncNotification::from(notification);
            tracker.set_payload_bytes(notification.inline_payload.as_ref().map_or(0, Bytes::len));
            notification
        };
        let Some((notification, mut tracker, _digest)) = self
            .capture_history_sync_notification(key, notification, vec![retained_wire], tracker)
            .await?
        else {
            return Ok(());
        };
        if self
            .process_history_sync_task_inner(key.id.clone(), notification, &mut tracker, Some(key))
            .await
            == HistoryTaskOutcome::Failed
        {
            return Err(HistorySyncError::ProcessingIncomplete);
        }
        Ok(())
    }

    /// Runs only after the inbound journal has durably retained this carrier.
    pub(crate) async fn commit_history_sync_carrier(
        self: &Arc<Self>,
        info: &crate::types::message::MessageInfo,
        carrier: Bytes,
    ) -> Result<(), HistorySyncError> {
        if self.history_sync_durability_hook().is_none()
            || !info.source.is_from_me
            || info.source.sender.device != 0
        {
            return Ok(());
        }
        let wire = wacore::messages::history_sync_notification_wire(&carrier)?;
        let (_, notification) = wacore::messages::decode_unpadded_detached_history_sync(carrier)?;
        if let Some(notification) = notification {
            let key = HistorySyncKey {
                chat: info.source.chat.to_string(),
                sender: info.source.sender.to_string(),
                id: info.id.to_string(),
            };
            let tracker = self.begin_history_sync_task(
                notification.inline_payload.as_ref().map_or(0, Bytes::len),
            );
            if let Some((notification, mut tracker, digest)) = self
                .capture_history_sync_notification(&key, notification, wire, tracker)
                .await?
            {
                tracker.set_durable_context(key, digest);
                let task = crate::sync_task::MajorSyncTask::HistorySync {
                    message_id: info.id.to_string(),
                    notification: Box::new(notification),
                    tracker,
                };
                // Never hold the receive/drain permit waiting for a download
                // to free a queue slot. Failure retains the journal, while the
                // host also owns a replayable notification after its commit.
                self.major_sync_task_sender
                    .try_send(task)
                    .map_err(|_| HistorySyncError::WorkQueueUnavailable)?;
            }
        }
        Ok(())
    }

    async fn capture_history_sync_notification(
        self: &Arc<Self>,
        key: &HistorySyncKey,
        notification: DetachedHistorySyncNotification,
        wire: Vec<Bytes>,
        mut tracker: crate::sync_task::HistorySyncTaskTracker,
    ) -> Result<
        Option<(
            DetachedHistorySyncNotification,
            crate::sync_task::HistorySyncTaskTracker,
            Option<OnDemandHistoryDigest>,
        )>,
        HistorySyncError,
    > {
        if self.is_permanently_stopped() {
            return Err(HistorySyncError::ShuttingDown);
        }
        let metadata = history_sync_metadata(&notification);
        if HistoryAdmission::decide(self.skip_history_sync_enabled(), || {
            self.history_sync_admission
                .as_ref()
                .is_some_and(|admission| {
                    admission.decide(&metadata) == HistorySyncDecision::RejectAndAcknowledge
                })
        }) == HistoryAdmission::RejectAndAcknowledge
        {
            self.send_protocol_receipt(
                key.id.clone(),
                crate::types::presence::ReceiptType::HistorySync,
            )
            .await;
            return Ok(None);
        }
        let hook = self
            .history_sync_durability_hook()
            .ok_or(HistorySyncError::DurabilityHookNotRegistered)?;
        // Only an `ON_DEMAND` copy gets a digest, seeded with length-delimited
        // account and key identity. The wire fragments extend it during the
        // encode pass below, so the complete original bytes are covered
        // without a second pass or copy.
        let digest_hasher = (notification.notification.sync_type
            == Some(waproto::whatsapp::message::HistorySyncType::ON_DEMAND))
        .then(|| {
            let snapshot = self.persistence_manager.get_device_snapshot();
            let mut hasher = Sha256::new();
            for part in [
                snapshot.pn.as_ref().map_or("", |jid| jid.user.as_str()),
                snapshot.lid.as_ref().map_or("", |jid| jid.user.as_str()),
                key.chat.as_str(),
                key.sender.as_str(),
                key.id.as_str(),
            ] {
                hasher.update((part.len() as u64).to_le_bytes());
                hasher.update(part.as_bytes());
            }
            hasher
        });
        // Large wire copies must not stall receive's
        // executor. The tracker follows the blocking work even if its caller
        // is cancelled, then follows the hook and queued/running processing.
        let (notification, encoded, tracker, digest) = if wire.iter().map(Bytes::len).sum::<usize>()
            >= INLINE_NOTIFICATION_ENCODING_THRESHOLD
        {
            // Intake must not start a third large CPU job while replay and the
            // worker occupy both slots. Do not wait here under the receive
            // commit permit: a failed admission leaves the carrier journaled.
            let encoding_permit = tracker.processing_permits().is_none();
            if encoding_permit {
                let permit = self
                    .history_sync_activity
                    .processing_permits
                    .try_acquire_arc()
                    .ok_or(HistorySyncError::ProcessingCapacityFull)?;
                tracker.set_processing_permits(permit, None);
            }
            let (tx, rx) = futures::channel::oneshot::channel();
            self.runtime
                .spawn_blocking(Box::new(move || {
                    let _ = tx.send(encode_history_sync_notification(
                        notification,
                        wire,
                        tracker,
                        digest_hasher,
                    ));
                }))
                .await;
            let (notification, encoded, mut tracker, digest) =
                rx.await.map_err(|_| HistorySyncError::EncodingIncomplete)?;
            // Only intake borrows a slot for encoding. Release it before the
            // hook/queue; the worker acquires its own slot when it dequeues.
            if encoding_permit {
                tracker.clear_processing_permits();
            }
            (notification, encoded, tracker, digest)
        } else {
            encode_history_sync_notification(notification, wire, tracker, digest_hasher)
        };
        let metadata = history_sync_metadata(&notification);
        hook.on_notification(key, &metadata, &encoded)
            .await
            .map_err(HistorySyncError::Hook)?;
        if self.is_permanently_stopped() {
            return Err(HistorySyncError::ShuttingDown);
        }
        Ok(Some((notification, tracker, digest)))
    }

    pub(crate) async fn acquire_history_sync_permit(
        &self,
    ) -> Option<async_lock::SemaphoreGuardArc> {
        self.acquire_history_sync_semaphore(&self.history_sync_activity.processing_permits)
            .await
    }

    async fn acquire_history_sync_semaphore(
        &self,
        semaphore: &Arc<async_lock::Semaphore>,
    ) -> Option<async_lock::SemaphoreGuardArc> {
        use futures::FutureExt as _;
        // Session wakeups must not discard the semaphore listener.
        let mut acquire = std::pin::pin!(semaphore.acquire_arc().fuse());
        loop {
            let state_changed = self.session_state_notifier.listen();
            if self.is_permanently_stopped() {
                return None;
            }
            futures::select_biased! {
                _ = state_changed.fuse() => {},
                permit = acquire => {
                    return (!self.is_permanently_stopped()).then_some(permit);
                },
            }
        }
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.media.history_sync", level = "debug", skip_all, fields(msg_id = %message_id)))]
    pub(crate) async fn handle_history_sync(
        self: &Arc<Self>,
        message_id: String,
        notification: DetachedHistorySyncNotification,
    ) {
        if self.is_shutting_down() {
            log::debug!(
                "Dropping history sync {} during shutdown (Type: {:?})",
                message_id,
                notification.notification.sync_type
            );
            return;
        }

        let decision = HistoryAdmission::decide(self.skip_history_sync_enabled(), || {
            self.history_sync_admission
                .as_ref()
                .is_some_and(|admission| {
                    admission.decide(&history_sync_metadata(&notification))
                        == HistorySyncDecision::RejectAndAcknowledge
                })
        });
        if decision == HistoryAdmission::RejectAndAcknowledge {
            self.send_protocol_receipt(
                message_id,
                crate::types::presence::ReceiptType::HistorySync,
            )
            .await;
            return;
        }

        // Enqueue a MajorSyncTask for the dedicated sync worker to consume.
        // This route has no complete wire or sender identity, so it never
        // coalesces. The durable route carries a digest instead.
        let payload_bytes = notification.inline_payload.as_ref().map_or(0, Bytes::len);
        let tracker = self.begin_history_sync_task(payload_bytes);
        let task = crate::sync_task::MajorSyncTask::HistorySync {
            message_id,
            notification: Box::new(notification),
            tracker,
        };
        if let Err(e) = self.major_sync_task_sender.send(task).await {
            if self.is_shutting_down() {
                log::debug!("Dropping history sync task during shutdown: {e}");
            } else {
                log::error!("Failed to enqueue history sync task: {e}");
            }
        }
    }

    /// Process history sync: decompress, extract internal data (tctokens,
    /// pushname, nct_salt), then dispatch a single `Event::HistorySync`
    /// with the full decompressed blob for on-demand consumer decoding.
    #[cfg(test)]
    pub(crate) async fn process_history_sync_task(
        self: &Arc<Self>,
        message_id: String,
        notification: DetachedHistorySyncNotification,
    ) {
        let payload_bytes = notification.inline_payload.as_ref().map_or(0, Bytes::len);
        let mut tracker = self.begin_history_sync_task(payload_bytes);
        self.process_history_sync_task_tracked(message_id, notification, &mut tracker)
            .await;
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.media.history_sync_task", level = "debug", skip_all, fields(msg_id = %message_id)))]
    pub(crate) async fn process_history_sync_task_tracked(
        self: &Arc<Self>,
        message_id: String,
        notification: DetachedHistorySyncNotification,
        tracker: &mut crate::sync_task::HistorySyncTaskTracker,
    ) {
        let Some(permit) = self.acquire_history_sync_permit().await else {
            return;
        };
        self.process_history_sync_task_with_permit(message_id, notification, tracker, permit)
            .await;
    }

    pub(crate) async fn process_history_sync_task_with_permit(
        self: &Arc<Self>,
        message_id: String,
        notification: DetachedHistorySyncNotification,
        tracker: &mut crate::sync_task::HistorySyncTaskTracker,
        permit: async_lock::SemaphoreGuardArc,
    ) {
        tracker.set_processing_permits(permit, None);
        let (key, on_demand_digest) = match tracker.take_durable_context() {
            Some(context) => {
                let context = *context;
                (Some(context.key), context.on_demand_digest)
            }
            None => (None, None),
        };
        // A digest reaches this worker only after admission and the durability
        // hook accepted this delivery, and only an exact completed copy
        // matches. Skip the download and reprocessing, but still attempt the
        // completion receipt for this delivery. The carrier ack is separate
        // and already handled upstream. Terminal shutdown stops the receipt
        // attempt, mirroring the durable recovery check in the inner run.
        // Transient shutdown does not, matching durable reconnect policy.
        if let Some(digest) = on_demand_digest
            && self.completed_on_demand_contains(&digest)
        {
            if !self.is_permanently_stopped() {
                self.send_protocol_receipt(
                    message_id,
                    crate::types::presence::ReceiptType::HistorySync,
                )
                .await;
            }
            return;
        }
        // Only a fully successful run has also persisted its ancillary
        // writes. A failed, stopped, or cancelled run, and a run whose
        // secret or tc-token write failed, leaves no record, so a redelivered
        // copy can retry. Recording here happens before this tracker drops
        // and signals idle.
        if self
            .process_history_sync_task_inner(message_id, notification, tracker, key.as_ref())
            .await
            == HistoryTaskOutcome::Processed
            && let Some(digest) = on_demand_digest
        {
            self.record_completed_on_demand(digest);
        }
    }

    async fn process_history_sync_task_inner(
        self: &Arc<Self>,
        message_id: String,
        notification: DetachedHistorySyncNotification,
        tracker: &mut crate::sync_task::HistorySyncTaskTracker,
        durable_key: Option<&HistorySyncKey>,
    ) -> HistoryTaskOutcome {
        let recovery = if durable_key.is_some() {
            HistoryRecovery::Durable
        } else {
            HistoryRecovery::Session
        };
        if recovery.stopped(|| self.is_shutting_down(), || self.is_permanently_stopped()) {
            log::debug!("Aborting history sync {} before processing", message_id);
            return HistoryTaskOutcome::Failed;
        }

        let inline_payload_len = notification.inline_payload.as_ref().map(Bytes::len);
        let DetachedHistorySyncNotification {
            mut notification,
            inline_payload,
        } = notification;

        log::info!(
            "Processing history sync for message {} (Size: {}, Type: {:?})",
            message_id,
            notification.file_length.unwrap_or(0),
            notification.sync_type
        );

        let capture_hook = self.history_sync_capture_hook.get().cloned();
        let publication = HistoryPublication::new(recovery, capture_hook.is_some());
        if publication.receipt_at(HistoryReceiptPoint::BeforePayload) {
            self.send_protocol_receipt(
                message_id.clone(),
                crate::types::presence::ReceiptType::HistorySync,
            )
            .await;
        }

        // Exercise shutdown between the receipt decision and payload acquisition
        // without relying on scheduler timing in the regression test.
        #[cfg(test)]
        if tests::SHUTDOWN_BEFORE_PAYLOAD.with(|requested| requested.replace(false)) {
            self.signal_shutdown_sync();
        }

        if publication.stopped(|| self.is_shutting_down(), || self.is_permanently_stopped()) {
            log::debug!(
                "Aborting history sync {} before payload acquisition during shutdown (early receipt attempted: {})",
                message_id,
                publication.receipt_at(HistoryReceiptPoint::BeforePayload)
            );
            return HistoryTaskOutcome::Failed;
        }

        // Use take() to avoid cloning large payloads - moves ownership instead
        let (compressed_data, payload_bytes) = if let Some(inline_payload) = inline_payload {
            log::info!(
                "Found inline history sync payload ({} bytes). Using directly.",
                inline_payload.len()
            );
            let payload_bytes = inline_payload.len();
            (inline_payload, payload_bytes)
        } else {
            log::info!("Downloading external history sync blob...");
            if publication.stopped(|| self.is_shutting_down(), || self.is_permanently_stopped())
                || !self.is_socket_connected()
            {
                log::debug!(
                    "Aborting history sync {} before blob download: client disconnected",
                    message_id
                );
                return HistoryTaskOutcome::Failed;
            }
            // The native in-memory downloader streams decryption and safely
            // pre-sizes its fresh retry buffer from the declared file length.
            // Reuse it here so a ~1 MiB history blob does not climb the Vec
            // doubling ladder (1 MiB -> 2 MiB) on every successful download.
            let runtime: Arc<dyn wacore::runtime::Runtime> = Arc::new(HistoryDownloadRuntime {
                inner: Arc::clone(&self.runtime),
                tracker: tracker.blocking_lease(),
            });
            match self
                .download_with_runtime(&notification, Default::default(), &runtime)
                .await
            {
                Ok(bytes) => {
                    log::info!("Successfully downloaded history sync blob.");
                    // Payload accounting uses logical compressed bytes for
                    // both owned Vecs and shared Bytes slices. Bytes does not
                    // expose the capacity of its backing allocation.
                    let payload_bytes = bytes.len();
                    (Bytes::from(bytes), payload_bytes)
                }
                Err(e) => {
                    if publication
                        .stopped(|| self.is_shutting_down(), || self.is_permanently_stopped())
                    {
                        log::debug!(
                            "History sync blob download aborted during shutdown: {:?}",
                            e
                        );
                    } else {
                        log::error!("Failed to download history sync blob: {:?}", e);
                    }
                    return HistoryTaskOutcome::Failed;
                }
            }
        };
        tracker.set_payload_bytes(payload_bytes);

        if let Some(key) = durable_key {
            let Some(hook) = self.history_sync_durability_hook() else {
                return HistoryTaskOutcome::Failed;
            };
            let metadata = HistorySyncMetadata {
                sync_type: notification.sync_type.map(|kind| kind as i32),
                chunk_order: notification.chunk_order,
                progress: notification.progress,
                file_length: notification.file_length,
                inline_payload_len,
                peer_data_request_session_id: notification.peer_data_request_session_id.as_deref(),
            };
            if let Err(error) = hook
                .on_compressed_chunk(key, &metadata, &compressed_data)
                .await
            {
                log::warn!("History sync chunk was not durable; withholding receipt: {error:?}");
                return HistoryTaskOutcome::Failed;
            }
        }

        if let Some(hook) = capture_hook {
            if let Err(e) = hook
                .on_history_sync(
                    self.clone(),
                    &message_id,
                    notification.sync_type,
                    &compressed_data,
                )
                .await
            {
                log::error!(
                    "History sync {} was not captured; withholding its receipt: {:?}",
                    message_id,
                    e
                );
                return HistoryTaskOutcome::Failed;
            }
            if publication.receipt_at(HistoryReceiptPoint::Captured) {
                self.send_protocol_receipt(
                    message_id.clone(),
                    crate::types::presence::ReceiptType::HistorySync,
                )
                .await;
            }
        }

        let device_snapshot = self.persistence_manager.get_device_snapshot();
        let own_pn = device_snapshot.pn.as_ref().map(|jid| jid.to_non_ad());
        let own_lid = device_snapshot.lid.as_ref().map(|jid| jid.to_non_ad());
        let own_user = own_pn.as_ref().map(|jid| jid.user.clone());
        let secret_seed_config =
            HistorySecretSeedConfig::at(&self.cache_config, self.runtime.wall_time_secs());
        let secret_collector = HistorySecretSeedCollector::new(secret_seed_config, own_pn, own_lid);

        // Always carry the compressed input through (a move, no copy or extra
        // inflate); handler interest is evaluated at dispatch time below, so a
        // handler that registers while a large blob is being parsed still gets
        // the event instead of racing a pre-parse snapshot.
        // Small blobs (PushName, Recent): decode inline to avoid spawn_blocking overhead.
        // Large blobs: use blocking thread to avoid stalling the async runtime.
        let parse_result = if HistoryParseJob::runs_inline(compressed_data.len()) {
            Some(HistoryParseJob::new(compressed_data, own_user, secret_collector).run())
        } else {
            let (result_tx, result_rx) = futures::channel::oneshot::channel();
            let lease = tracker.blocking_lease();
            // Construct the job in the worker so the driver retains no moved input slots.
            let blocking_fut = self.runtime.spawn_blocking(Box::new(move || {
                let _lease = lease;
                let job = HistoryParseJob::new(compressed_data, own_user, secret_collector);
                let _ = result_tx.send(job.run());
            }));
            self.runtime
                .spawn(Box::pin(async move {
                    blocking_fut.await;
                }))
                .detach();
            result_rx.await.ok()
        };

        if publication.stopped(|| self.is_shutting_down(), || self.is_permanently_stopped()) {
            log::debug!(
                "Aborting history sync {} after parse during shutdown",
                message_id
            );
            return HistoryTaskOutcome::Failed;
        }

        let stopped =
            || publication.stopped(|| self.is_shutting_down(), || self.is_permanently_stopped());
        let outcome;
        match parse_result {
            Some((Ok(sync_result), secret_entries)) => {
                if publication.receipt_at(HistoryReceiptPoint::Parsed) {
                    self.send_protocol_receipt(
                        message_id.clone(),
                        crate::types::presence::ReceiptType::HistorySync,
                    )
                    .await;
                }
                log::info!(
                    "Successfully processed HistorySync (message {message_id}); {} conversations",
                    sync_result.conversations_processed
                );

                // Exercise shutdown between parse and the ancillary writes
                // without relying on scheduler timing in the regression test.
                #[cfg(test)]
                if tests::SHUTDOWN_AFTER_PARSE.with(|requested| requested.replace(false)) {
                    self.signal_shutdown_sync();
                }
                if stopped() {
                    log::debug!(
                        "Aborting history sync {message_id} before ancillary writes during shutdown"
                    );
                    return HistoryTaskOutcome::Failed;
                }

                // Update own push name if found
                if let Some(new_name) = sync_result.own_pushname {
                    log::info!("Updating own push name from history sync");
                    self.update_push_name_and_notify(new_name).await;
                }

                // Store NCT salt if found.
                // WA Web: storeNctSaltFromHistorySync in MsgHandlerAction.js
                if let Some(salt) = sync_result.nct_salt {
                    log::info!(
                        "History sync provided NCT salt ({} bytes); applying as backfill only",
                        salt.len()
                    );
                    self.persistence_manager
                        .process_command(
                            wacore::store::commands::DeviceCommand::SetNctSaltFromHistorySync(salt),
                        )
                        .await;
                }

                if stopped() {
                    log::debug!(
                        "Aborting history sync {message_id} before identity seeding during shutdown"
                    );
                    return HistoryTaskOutcome::Failed;
                }

                // Learn the identity pairs BEFORE storing tc tokens. A token is
                // keyed through `resolve_tc_token_key`, which answers with the
                // LID once a mapping exists and the PN before that — so storing
                // first files a PN-addressed conversation's token under the PN,
                // and the mapping learned a moment later sends every later
                // lookup to the LID, stranding it.
                //
                // Bulk PN-LID identity seed from field 15; persist and migrations
                // run detached, like the other batch learn paths. `Other`
                // matches WA Web's `learningSource: "other"` for this harvest
                // (WAWebHistorySyncChunk): a conservative seed that only adds
                // new LIDs and never clobbers a live-learned mapping.
                if !sync_result.lid_mappings.is_empty() {
                    // `into_string` rather than `to_string`: the batch learner
                    // takes owned `String`s, and this consumes the mapping, so
                    // a pair that did spill to the heap hands its buffer over
                    // instead of being copied a second time.
                    let pairs: Vec<(String, String)> = sync_result
                        .lid_mappings
                        .into_iter()
                        .map(|m| (m.lid.into_string(), m.phone_number.into_string()))
                        .collect();
                    log::info!(
                        "History sync provided {} PN-LID mappings; learning",
                        pairs.len()
                    );
                    self.learn_lid_pn_mappings_batch(
                        pairs,
                        crate::lid_pn_cache::LearningSource::Other,
                        false,
                    )
                    .await;
                }

                // Store tctokens extracted during streaming (move to avoid cloning).
                // A failed write does not stop later candidates or the secret
                // batch below. It only keeps this copy eligible for redelivery.
                let mut ancillary_ok = true;
                for candidate in sync_result.tc_token_candidates {
                    if stopped() {
                        log::debug!(
                            "Aborting history sync {message_id} during tc token storage during shutdown"
                        );
                        return HistoryTaskOutcome::Failed;
                    }
                    if !self.store_tc_token_candidate(candidate).await {
                        ancillary_ok = false;
                    }
                }

                if stopped() {
                    log::debug!(
                        "Aborting history sync {message_id} before secret seeding during shutdown"
                    );
                    return HistoryTaskOutcome::Failed;
                }
                if !self
                    .store_history_sync_msg_secret_entries(secret_entries, secret_seed_config)
                    .await
                {
                    ancillary_ok = false;
                }

                if stopped() {
                    log::debug!(
                        "Aborting history sync {message_id} before dispatch during shutdown"
                    );
                    return HistoryTaskOutcome::Failed;
                }
                outcome = if ancillary_ok {
                    HistoryTaskOutcome::Processed
                } else {
                    HistoryTaskOutcome::ProcessedWithAncillaryFailure
                };

                // One canonical identity snapshot for the entire chunk, before
                // any host callback can change it. This is the same predicate
                // underlying is_own_jid, without reloading per record.
                let identity = self.persistence_manager.get_device_snapshot();
                let identity_known = identity.pn.is_some() || identity.lid.is_some();

                let mut section = self.core.event_bus.begin_guaranteed_section();
                let mut drain_failed = false;
                // No interest pre-check: dispatch() evaluates handler interest
                // against a single bus snapshot (and skips materializing the
                // Arc when nobody listens), so deferring to it removes the
                // check-to-dispatch race window entirely. Building the event
                // is just a Bytes refcount move plus metadata.
                if let Some(compressed) = sync_result.compressed_bytes {
                    let lazy_hs = LazyHistorySync::new(
                        compressed,
                        sync_result.decompressed_size,
                        notification.sync_type.map(|t| t as i32).unwrap_or(0),
                        notification.chunk_order,
                        notification.progress,
                    )
                    .with_peer_data_request_session_id(
                        notification.peer_data_request_session_id.take(),
                    );
                    self.core
                        .event_bus
                        .dispatch(Event::HistorySync(Box::new(lazy_hs)));
                }

                for (index, record) in sync_result.call_log_records.into_iter().enumerate() {
                    // A handler may request shutdown during inline dispatch;
                    // stop the remaining callbacks and report the existing
                    // Failed outcome.
                    if publication
                        .stopped(|| self.is_shutting_down(), || self.is_permanently_stopped())
                    {
                        log::debug!(
                            "Aborting history sync {message_id} call-log dispatch during shutdown"
                        );
                        return HistoryTaskOutcome::Failed;
                    }
                    let call_creator_jid = record
                        .call_creator_jid
                        .as_deref()
                        .and_then(|raw| raw.parse::<Jid>().ok());
                    let from_me = call_creator_jid
                        .as_ref()
                        .filter(|_| identity_known)
                        .map(|jid| {
                            crate::send::is_own_identity(
                                identity.pn.as_ref(),
                                identity.lid.as_ref(),
                                jid,
                            )
                        });
                    let timestamp = record.start_time.and_then(wacore::time::from_secs);
                    self.core.event_bus.dispatch(Event::CallLogHistory(
                        CallLogHistory::builder()
                            .maybe_call_creator_jid(call_creator_jid)
                            .maybe_from_me(from_me)
                            .maybe_timestamp(timestamp)
                            .record(Box::new(record))
                            .maybe_sync_type(notification.sync_type.map(|t| t as i32))
                            .maybe_chunk_order(notification.chunk_order)
                            .build(),
                    ));
                    if (index + 1).is_multiple_of(256) {
                        if !self.drain_guaranteed_section_until(section, &stopped).await {
                            drain_failed = true;
                        }
                        section = self.core.event_bus.begin_guaranteed_section();
                    }
                }
                if !self.drain_guaranteed_section_until(section, &stopped).await || drain_failed {
                    return HistoryTaskOutcome::Failed;
                }
            }
            Some((Err(e), _)) => {
                log::error!("Failed to process HistorySync data: {:?}", e);
                return HistoryTaskOutcome::Failed;
            }
            None => {
                log::error!("History sync blocking task was cancelled");
                return HistoryTaskOutcome::Failed;
            }
        }
        outcome
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.history.secrets.store",
            level = "debug",
            skip_all,
            fields(entries = entries.len() as u64)
        )
    )]
    async fn store_history_sync_msg_secret_entries(
        &self,
        entries: Vec<MsgSecretEntry>,
        seed_config: HistorySecretSeedConfig,
    ) -> bool {
        if !seed_config.enabled {
            // Opt-out of the pairing-time seed; live capture still runs.
            log::debug!(
                target: "Client/MsgSecret",
                "Skipping history-sync msg_secret seed (seed_msg_secrets_from_history = false)"
            );
            return true;
        }
        if !seed_config.policy.persists() {
            // Disabled: rely on the resolver / app store, seed nothing.
            log::debug!(
                target: "Client/MsgSecret",
                "Skipping history-sync msg_secret seed (policy = {:?})",
                seed_config.policy
            );
            return true;
        }

        if entries.is_empty() {
            return true;
        }

        // This is already the final owned batch. Routing it through the live
        // write-behind would retain the Vec alongside its keyed Arc map and
        // flush snapshot; the backend consumes it directly and applies its
        // own bounded statement batching.
        match self
            .persistence_manager
            .backend()
            .put_msg_secrets(entries)
            .await
        {
            Ok(_) => true,
            Err(e) => {
                log::warn!("failed to persist history-sync messageSecrets: {e:?}");
                false
            }
        }
    }

    /// Ask the phone to re-upload a history-sync blob whose download failed,
    /// by sending a `<receipt type="server-error" category="peer">` with the
    /// blob's `media_key`.
    ///
    /// WA Web (`WAWebHandleHistorySyncNotification`) sends this on a non-network
    /// download failure; the encrypted payload is the same `ServerErrorReceipt`
    /// used for media retries. Exposed for consumers that detect an undownloadable
    /// or unwanted history-sync chunk and want the phone to re-send it.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.media.history_sync_error_receipt", level = "debug", skip_all, fields(msg_id = %message_id), err(Debug)))]
    pub async fn send_history_sync_server_error_receipt(
        &self,
        message_id: &str,
        media_key: &[u8],
    ) -> Result<(), HistorySyncError> {
        let own_jid = self
            .pn()
            .ok_or(crate::client::ClientError::NotLoggedIn)?
            .to_non_ad();
        let (ciphertext, iv) =
            wacore::media_retry::encrypt_media_retry_receipt(media_key, message_id)?;
        let node = wacore::media_retry::build_history_sync_server_error_receipt(
            &own_jid,
            message_id,
            &ciphertext,
            &iv,
        );
        self.send_node(node).await?;
        Ok(())
    }

    /// Store a tctoken candidate extracted during history sync streaming.
    /// An unparseable candidate id is ignored without failing the copy. Only
    /// a failed persistence attempt reports false.
    async fn store_tc_token_candidate(&self, candidate: TcTokenCandidate) -> bool {
        let jid: Jid = match candidate.id.parse() {
            Ok(j) => j,
            Err(_) => return true,
        };

        // A u64 past i64::MAX must not wrap into a negative stored timestamp.
        let Ok(token_timestamp) = i64::try_from(candidate.tc_token_timestamp) else {
            return true;
        };

        if let Err(e) = self
            .persist_tc_token_owned(
                jid.clone(),
                Some((
                    wacore::types::byte_roles::TcToken::from_vec(candidate.tc_token.into_vec()),
                    token_timestamp,
                )),
                candidate
                    .tc_token_sender_timestamp
                    .and_then(|timestamp| i64::try_from(timestamp).ok()),
                false,
            )
            .await
        {
            log::warn!(target: "Client/TcToken", "Failed to store history sync tctoken for {}: {e}", jid.observe());
            return false;
        }
        log::debug!(target: "Client/TcToken", "Stored tctoken from history sync for {} (t={})", jid.observe(), candidate.tc_token_timestamp);
        true
    }
}

/// At most two aliases are persisted for one secret: the account's PN/LID
/// pair for an outgoing message, or an incoming bot chat plus the account LID.
const MAX_HISTORY_SECRET_SENDERS: usize = 2;
type HistorySecretSenders = [Option<Jid>; MAX_HISTORY_SECRET_SENDERS];

/// The raw participant field this record's sender is read from, or `None` when
/// the sender comes from our own identity (`fromMe`) or from the chat itself
/// (1:1, bot) instead.
///
/// Single source of truth for that condition rather than a second copy of the
/// branch order in [`history_msg_secret_senders`]: the seed collector caches a
/// resolved sender under this key, and a cache whose key disagreed with the
/// branch actually taken would file a group message's secret under the wrong
/// sender.
fn group_participant_raw<'a>(chat: &Jid, record: HistoryMsgSecretRecordRef<'a>) -> Option<&'a str> {
    if record.from_me || chat.is_pn() || chat.is_lid() || chat.is_bot() {
        return None;
    }
    record.key_participant.or(record.web_msg_participant)
}

fn history_msg_secret_senders(
    chat: &Jid,
    record: HistoryMsgSecretRecordRef<'_>,
    own_pn: Option<&Jid>,
    own_lid: Option<&Jid>,
) -> HistorySecretSenders {
    let mut senders = std::array::from_fn(|_| None);

    if record.from_me {
        if let Some(lid) = own_lid {
            push_unique_sender(&mut senders, lid.to_non_ad());
        }
        if let Some(pn) = own_pn {
            push_unique_sender(&mut senders, pn.to_non_ad());
        }
        return senders;
    }

    if chat.is_pn() || chat.is_lid() || chat.is_bot() {
        push_unique_sender(&mut senders, chat.to_non_ad());
        if chat.is_bot()
            && let Some(lid) = own_lid
        {
            push_unique_sender(&mut senders, lid.to_non_ad());
        }
        return senders;
    }

    if let Some(raw_sender) = group_participant_raw(chat, record)
        && let Ok(sender) = raw_sender.parse::<Jid>()
    {
        push_unique_sender(&mut senders, sender.to_non_ad());
    }

    senders
}

fn push_unique_sender(senders: &mut HistorySecretSenders, sender: Jid) {
    if senders.iter().flatten().any(|existing| existing == &sender) {
        return;
    }
    let empty = senders.iter_mut().find(|slot| slot.is_none());
    debug_assert!(empty.is_some(), "history secret sender capacity exhausted");
    if let Some(slot) = empty {
        *slot = Some(sender);
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use waproto::protobuf::Message as ProtoMessage;
    use waproto::whatsapp as wa;
    use waproto::whatsapp::message::HistorySyncNotification;

    std::thread_local! {
        pub(super) static SHUTDOWN_BEFORE_PAYLOAD: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
        pub(super) static SHUTDOWN_AFTER_PARSE: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
    }

    struct RecordingAdmission {
        decision: HistorySyncDecision,
        calls: AtomicUsize,
    }

    impl RecordingAdmission {
        fn new(decision: HistorySyncDecision) -> Self {
            Self {
                decision,
                calls: AtomicUsize::new(0),
            }
        }
    }

    impl crate::HistorySyncAdmission for RecordingAdmission {
        fn decide(&self, _metadata: &HistorySyncMetadata<'_>) -> HistorySyncDecision {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.decision
        }
    }

    fn admission_notification() -> DetachedHistorySyncNotification {
        {
            let mut proto_addition = HistorySyncNotification::default();
            proto_addition.file_length = Some(42);
            proto_addition.sync_type = Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP);
            proto_addition.chunk_order = Some(7);
            proto_addition.progress = Some(55);
            proto_addition.peer_data_request_session_id = Some("session-test".to_string());
            proto_addition.initial_hist_bootstrap_inline_payload = Some(vec![1, 2, 3]);
            proto_addition
        }
        .into()
    }

    #[tokio::test]
    async fn queued_tiny_inline_payload_does_not_retain_large_plaintext() {
        let mut notification = HistorySyncNotification::default();
        notification.file_length = Some(16);
        notification.sync_type = Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP);
        notification.initial_hist_bootstrap_inline_payload = Some(vec![0xA5; 16]);
        let mut protocol = wa::message::ProtocolMessage::default();
        protocol.history_sync_notification = waproto::protobuf::MessageField::some(notification);
        let mut message = wa::Message::default();
        message.conversation = Some("x".repeat(1024 * 1024));
        message.protocol_message = waproto::protobuf::MessageField::some(protocol);
        let original: Arc<[u8]> = Arc::from(message.encode_to_vec().into_boxed_slice());
        let parent = Arc::downgrade(&original);
        let source = Bytes::from_owner(original);
        // The journal carrier clone held until the commit batch finishes.
        let carrier = source.clone();
        let (decoded, detached) = wacore::messages::decode_unpadded_detached_history_sync(source)
            .expect("history notification decodes");
        drop(decoded);

        let admission = Arc::new(RecordingAdmission::new(HistorySyncDecision::Accept));
        let (client, receiver) =
            crate::test_utils::create_test_client_with_sync_receiver_and_admission(admission).await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        client
            .handle_history_sync(
                "synthetic".to_string(),
                detached.expect("history notification detached"),
            )
            .await;

        assert_eq!(client.history_sync_activity.snapshot().tasks, 1);
        assert!(
            parent.upgrade().is_some(),
            "the carrier sibling keeps the parent alive through the enqueue"
        );
        // Admission ran inside handle_history_sync and the send completed, so
        // the task is already queued when the sibling is released.
        drop(carrier);
        assert!(
            parent.upgrade().is_none(),
            "a queued tiny payload must not retain the whole plaintext buffer"
        );
        let task = receiver.try_recv().expect("queued history-sync task");
        let crate::sync_task::MajorSyncTask::HistorySync {
            notification,
            tracker,
            ..
        } = task
        else {
            panic!("expected a history sync task");
        };
        drop(tracker);
        assert_eq!(
            notification.inline_payload.as_deref(),
            Some(&[0xA5; 16][..])
        );
        drop(notification);
        assert!(parent.upgrade().is_none());
        assert_eq!(client.history_sync_activity.snapshot().tasks, 0);
        client.signal_shutdown_sync();
    }

    async fn client_with_receipt_waiter(
        _name: &str,
        admission: Arc<dyn crate::HistorySyncAdmission>,
    ) -> (Arc<Client>, crate::NodeWaiter<wacore_binary::Node>) {
        let (client, _receiver) =
            crate::test_utils::create_test_client_with_sync_receiver_and_admission(admission).await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                "5511000000001:0@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        let receipt = client.wait_for_sent_node(crate::client::NodeFilter::tag("receipt"));
        (client, receipt)
    }

    #[test]
    fn history_sync_admission_metadata_maps_detached_notification() {
        let notification = admission_notification();
        let metadata = history_sync_metadata(&notification);

        assert_eq!(
            metadata.sync_type,
            Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP as i32)
        );
        assert_eq!(metadata.chunk_order, Some(7));
        assert_eq!(metadata.progress, Some(55));
        assert_eq!(metadata.file_length, Some(42));
        assert_eq!(metadata.inline_payload_len, Some(3));
        assert_eq!(metadata.peer_data_request_session_id, Some("session-test"));
    }

    #[tokio::test]
    async fn rejected_history_sync_sends_receipt_without_activity() {
        let admission = Arc::new(RecordingAdmission::new(
            HistorySyncDecision::RejectAndAcknowledge,
        ));
        let (client, receipt) =
            client_with_receipt_waiter("history_admission_reject", admission.clone()).await;

        client
            .handle_history_sync("HISTORY-REJECT".to_string(), admission_notification())
            .await;

        let receipt = receipt.await.expect("history-sync receipt");
        assert_eq!(
            receipt.attrs().optional_string("id").as_deref(),
            Some("HISTORY-REJECT")
        );
        assert_eq!(
            receipt.attrs().optional_string("type").as_deref(),
            Some("hist_sync")
        );
        assert_eq!(client.history_sync_activity.snapshot().tasks, 0);
        assert_eq!(admission.calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn skip_history_sync_sends_receipt_without_invoking_admission() {
        let admission = Arc::new(RecordingAdmission::new(
            HistorySyncDecision::RejectAndAcknowledge,
        ));
        let (client, receipt) =
            client_with_receipt_waiter("history_admission_skip", admission.clone()).await;
        client.set_skip_history_sync(true);

        client
            .handle_history_sync("HISTORY-SKIP".to_string(), admission_notification())
            .await;

        let receipt = receipt.await.expect("history-sync receipt");
        assert_eq!(
            receipt.attrs().optional_string("id").as_deref(),
            Some("HISTORY-SKIP")
        );
        assert_eq!(admission.calls.load(Ordering::Relaxed), 0);
        assert_eq!(client.history_sync_activity.snapshot().tasks, 0);
    }

    #[tokio::test]
    async fn accepted_history_sync_consults_admission_and_keeps_default_path() {
        let admission = Arc::new(RecordingAdmission::new(HistorySyncDecision::Accept));
        let (client, receiver) =
            crate::test_utils::create_test_client_with_sync_receiver_and_admission(
                admission.clone(),
            )
            .await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);

        client
            .handle_history_sync("HISTORY-ACCEPT".to_string(), admission_notification())
            .await;

        assert_eq!(admission.calls.load(Ordering::Relaxed), 1);
        let task = receiver.recv().await.expect("accepted history-sync task");
        assert!(matches!(
            task,
            crate::sync_task::MajorSyncTask::HistorySync { .. }
        ));
        assert_eq!(client.history_sync_activity.snapshot().tasks, 1);
    }

    fn live_history_notification(
        sync_type: wa::message::HistorySyncType,
        chunk_order: u32,
        history_msg_id: &str,
        text: &str,
    ) -> DetachedHistorySyncNotification {
        let chat = "15550000002@s.whatsapp.net";
        let history_sync = {
            let mut proto_value = wa::HistorySync::default();
            proto_value.sync_type = match sync_type {
                wa::message::HistorySyncType::ON_DEMAND => {
                    wa::history_sync::HistorySyncType::ON_DEMAND
                }
                wa::message::HistorySyncType::RECENT => wa::history_sync::HistorySyncType::RECENT,
                _ => wa::history_sync::HistorySyncType::ON_DEMAND,
            };
            proto_value.conversations = vec![{
                let mut proto_value = wa::Conversation::default();
                proto_value.id = chat.into();
                proto_value.messages = vec![{
                    let mut proto_value = wa::HistorySyncMsg::default();
                    proto_value.message = waproto::protobuf::MessageField::some({
                        let mut proto_value = wa::WebMessageInfo::default();
                        proto_value.key = waproto::protobuf::MessageField::some({
                            let mut proto_value = wa::MessageKey::default();
                            proto_value.remote_jid = Some(chat.to_string());
                            proto_value.from_me = Some(false);
                            proto_value.id = Some(history_msg_id.to_string());
                            proto_value
                        });
                        proto_value.message = waproto::protobuf::MessageField::some({
                            let mut proto_value = wa::Message::default();
                            proto_value.conversation = Some(text.to_string());
                            proto_value
                        });
                        proto_value
                    });
                    proto_value.msg_order_id = Some(1);
                    proto_value
                }];
                proto_value
            }];
            proto_value
        };
        let compressed = compress_history_sync(&history_sync);
        {
            let mut proto_addition = HistorySyncNotification::default();
            proto_addition.sync_type = Some(sync_type);
            proto_addition.file_length = Some(compressed.len() as u64);
            proto_addition.chunk_order = Some(chunk_order);
            proto_addition.progress = Some(50);
            proto_addition.peer_data_request_session_id =
                Some("synthetic-ondemand-session".to_string());
            proto_addition.initial_hist_bootstrap_inline_payload = Some(compressed);
            proto_addition
        }
        .into()
    }

    async fn live_intake_client(
        fail_capture: bool,
    ) -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        Arc<HistoryCaptureHook>,
        Arc<CallHistoryRecorder>,
        Arc<RecordingAdmission>,
        wacore::types::events::Subscription,
    ) {
        use crate::transport::mock::CapturingMockTransportFactory;
        use wacore::handshake::NoiseCipher;
        let admission = Arc::new(RecordingAdmission::new(HistorySyncDecision::Accept));
        let (client, receiver) =
            crate::test_utils::create_test_client_with_sync_receiver_and_admission(
                admission.clone(),
            )
            .await;
        let transport = CapturingMockTransportFactory::new().transport();
        *client.noise_socket.lock().unwrap() =
            Some(Arc::new(crate::socket::NoiseSocket::with_observers(
                client.runtime.clone(),
                transport.clone(),
                NoiseCipher::new(&[0; 32]).unwrap(),
                NoiseCipher::new(&[0; 32]).unwrap(),
                crate::socket::noise_socket::SendObservers::with_stats(client.stats.clone())
                    .with_sent_frames(client.sent_frame_tap.clone()),
            )));
        client.set_connected_for_test(true);
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                "5511000000001:0@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        let hook = Arc::new(HistoryCaptureHook {
            transport: transport.clone(),
            fail: fail_capture,
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Semaphore::new(1),
            captured: std::sync::Mutex::new(Vec::new()),
        });
        hook.release.add_permits(8);
        client
            .history_sync_capture_hook
            .set(hook.clone())
            .ok()
            .unwrap();
        let recorder = Arc::new(CallHistoryRecorder(std::sync::Mutex::new(Vec::new())));
        let subscription = client.core.event_bus.subscribe_handler(recorder.clone());
        client.start_sync_task_worker(receiver);
        (client, transport, hook, recorder, admission, subscription)
    }

    async fn history_worker_idle(client: &Client) {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let listen = client.history_sync_activity.listen();
                if client.history_sync_activity.tasks() == 0 {
                    break;
                }
                listen.await;
            }
        })
        .await
        .unwrap();
    }

    fn history_sync_event_count(recorder: &CallHistoryRecorder) -> usize {
        recorder
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(&***e, Event::HistorySync(_)))
            .count()
    }

    #[tokio::test]
    async fn on_demand_duplicate_without_durable_capture_still_processes_at_intake() {
        let (client, transport, hook, recorder, admission, _subscription) =
            live_intake_client(false).await;
        let notification = || {
            live_history_notification(
                wa::message::HistorySyncType::ON_DEMAND,
                0,
                "HISTMSG1",
                "one",
            )
        };
        client
            .handle_history_sync("ONDEMAND-LIVE".to_string(), notification())
            .await;
        history_worker_idle(&client).await;
        assert_eq!(hook.captured.lock().unwrap().len(), 1);
        assert_eq!(history_sync_event_count(&recorder), 1);
        assert_eq!(history_receipts(&transport, "ONDEMAND-LIVE").await, 1);

        client
            .handle_history_sync("ONDEMAND-LIVE".to_string(), notification())
            .await;
        history_worker_idle(&client).await;
        // This route never sees the complete wire or the sender identity, so
        // it fails open and processes the copy again. Coalescing lives on the
        // durable route, after capture.
        assert_eq!(hook.captured.lock().unwrap().len(), 2);
        assert_eq!(history_sync_event_count(&recorder), 2);
        assert_eq!(history_receipts(&transport, "ONDEMAND-LIVE").await, 2);
        assert_eq!(client.history_sync_activity.snapshot().tasks, 0);
        assert_eq!(admission.calls.load(Ordering::Relaxed), 2);

        // A second distinct chunk under the same session is not a duplicate.
        client
            .handle_history_sync(
                "ONDEMAND-CHUNK2".to_string(),
                live_history_notification(
                    wa::message::HistorySyncType::ON_DEMAND,
                    1,
                    "HISTMSG2",
                    "two",
                ),
            )
            .await;
        history_worker_idle(&client).await;
        assert_eq!(hook.captured.lock().unwrap().len(), 3);
        assert_eq!(history_sync_event_count(&recorder), 3);
        assert_eq!(history_receipts(&transport, "ONDEMAND-CHUNK2").await, 1);
    }

    #[tokio::test]
    async fn on_demand_duplicate_retries_after_capture_failure() {
        let (client, transport, hook, recorder, _admission, _subscription) =
            live_intake_client(true).await;
        for _ in 0..2 {
            client
                .handle_history_sync(
                    "ONDEMAND-RETRY".to_string(),
                    live_history_notification(
                        wa::message::HistorySyncType::ON_DEMAND,
                        0,
                        "HISTMSG1",
                        "one",
                    ),
                )
                .await;
            history_worker_idle(&client).await;
        }
        assert_eq!(
            hook.captured.lock().unwrap().len(),
            2,
            "a copy whose capture was rejected must stay retryable"
        );
        assert_eq!(history_sync_event_count(&recorder), 0);
        assert_eq!(history_receipts(&transport, "ONDEMAND-RETRY").await, 0);
    }

    #[tokio::test]
    async fn recent_exact_duplicate_still_processes_at_intake() {
        let (client, transport, hook, recorder, _admission, _subscription) =
            live_intake_client(false).await;
        for _ in 0..2 {
            client
                .handle_history_sync(
                    "RECENT-LIVE".to_string(),
                    live_history_notification(
                        wa::message::HistorySyncType::RECENT,
                        0,
                        "HISTMSG1",
                        "one",
                    ),
                )
                .await;
            history_worker_idle(&client).await;
        }
        assert_eq!(hook.captured.lock().unwrap().len(), 2);
        assert_eq!(history_sync_event_count(&recorder), 2);
        assert_eq!(history_receipts(&transport, "RECENT-LIVE").await, 2);
    }

    fn compress_history_sync(history_sync: &wa::HistorySync) -> Vec<u8> {
        let raw = history_sync.encode_to_vec();
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&raw).expect("zlib write");
        encoder.finish().expect("zlib finish")
    }

    struct CallHistoryRecorder(std::sync::Mutex<Vec<Arc<Event>>>);

    impl wacore::types::events::EventHandler for CallHistoryRecorder {
        fn handle_event(&self, event: Arc<Event>) {
            self.0.lock().unwrap().push(event);
        }

        fn interest(&self) -> wacore::types::events::EventInterest {
            use wacore::types::events::{EventInterest, EventKind};
            EventInterest::of(&[EventKind::CallLogHistory, EventKind::HistorySync])
        }
    }

    struct PushNameCounter {
        count: AtomicUsize,
    }

    impl wacore::types::events::EventHandler for PushNameCounter {
        fn handle_event(&self, event: Arc<Event>) {
            if matches!(&*event, Event::SelfPushNameUpdated(_)) {
                self.count.fetch_add(1, Ordering::SeqCst);
            }
        }

        fn interest(&self) -> wacore::types::events::EventInterest {
            use wacore::types::events::{EventInterest, EventKind};
            EventInterest::of(&[EventKind::SelfPushNameUpdated])
        }
    }

    fn push_name_chunk_notification() -> HistorySyncNotification {
        let compressed = compress_history_sync(&{
            let mut proto_value = wa::HistorySync::default();
            proto_value.sync_type = wa::history_sync::HistorySyncType::RECENT;
            proto_value.pushnames = vec![{
                let mut entry = wa::Pushname::default();
                entry.id = Some("5511000000001@s.whatsapp.net".into());
                entry.pushname = Some("Synthetic Name".into());
                entry
            }];
            proto_value
        });
        let mut notification = HistorySyncNotification::default();
        notification.file_length = Some(compressed.len() as u64);
        notification.sync_type = Some(wa::message::HistorySyncType::RECENT);
        notification.initial_hist_bootstrap_inline_payload = Some(compressed);
        notification
    }

    struct HarvestBeforeCallRecorder {
        client: std::sync::Weak<Client>,
        recorder: Arc<CallHistoryRecorder>,
    }

    impl wacore::types::events::EventHandler for HarvestBeforeCallRecorder {
        fn handle_event(&self, event: Arc<Event>) {
            if matches!(&*event, Event::CallLogHistory(_)) {
                // Assert at callback time, not merely after processing returns:
                // moving call dispatch ahead of harvest must fail this fixture.
                let client = self.client.upgrade().unwrap();
                let snapshot = client.persistence_manager.get_device_snapshot();
                assert_eq!(
                    snapshot.nct_salt.as_ref().map(|salt| salt.as_slice()),
                    Some(&[17; 32][..])
                );
            }
            wacore::types::events::EventHandler::handle_event(self.recorder.as_ref(), event);
        }

        fn interest(&self) -> wacore::types::events::EventInterest {
            wacore::types::events::EventHandler::interest(self.recorder.as_ref())
        }
    }

    struct ShutdownOnHistorySync {
        client: std::sync::Weak<Client>,
        recorder: Arc<CallHistoryRecorder>,
    }

    impl wacore::types::events::EventHandler for ShutdownOnHistorySync {
        fn handle_event(&self, event: Arc<Event>) {
            if matches!(&*event, Event::HistorySync(_))
                && let Some(client) = self.client.upgrade()
            {
                client.signal_shutdown_sync();
            }
            wacore::types::events::EventHandler::handle_event(self.recorder.as_ref(), event);
        }

        fn interest(&self) -> wacore::types::events::EventInterest {
            wacore::types::events::EventHandler::interest(self.recorder.as_ref())
        }
    }

    struct ShutdownAfterFirstCallLog {
        client: std::sync::Weak<Client>,
        recorder: Arc<CallHistoryRecorder>,
    }

    impl wacore::types::events::EventHandler for ShutdownAfterFirstCallLog {
        fn handle_event(&self, event: Arc<Event>) {
            let is_call_log = matches!(&*event, Event::CallLogHistory(_));
            wacore::types::events::EventHandler::handle_event(self.recorder.as_ref(), event);
            if is_call_log && let Some(client) = self.client.upgrade() {
                client.signal_shutdown_sync();
            }
        }

        fn interest(&self) -> wacore::types::events::EventInterest {
            wacore::types::events::EventHandler::interest(self.recorder.as_ref())
        }
    }

    async fn process_call_history_chunk(
        client: &Arc<Client>,
        records: Vec<wa::CallLogRecord>,
        order: u32,
    ) {
        let history = {
            let mut proto_value = wa::HistorySync::default();
            proto_value.sync_type = wa::history_sync::HistorySyncType::INITIAL_BOOTSTRAP;
            proto_value.call_log_records = records;
            proto_value.nct_salt = Some(vec![17; 32]);
            proto_value.phone_number_to_lid_mappings = vec![{
                let mut proto_value = wa::PhoneNumberToLIDMapping::default();
                proto_value.pn_jid = Some("15550000002@s.whatsapp.net".into());
                proto_value.lid_jid = Some("100000000000002@lid".into());
                proto_value
            }];
            proto_value.conversations = vec![{
                let mut proto_value = wa::Conversation::default();
                proto_value.id = "15550000002@s.whatsapp.net".into();
                proto_value
            }];
            proto_value
        };
        let compressed = compress_history_sync(&history);
        let notification = {
            let mut proto_addition = HistorySyncNotification::default();
            proto_addition.sync_type = Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP);
            proto_addition.chunk_order = Some(order);
            proto_addition.initial_hist_bootstrap_inline_payload = Some(compressed);
            proto_addition
        };
        client
            .process_history_sync_task("CALL-HISTORY".into(), notification.into())
            .await;
    }

    #[tokio::test]
    async fn compressed_history_emits_placed_and_received_calls_after_harvest() {
        let client = crate::test_utils::create_test_client_with_name("call_history").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        for command in [
            wacore::store::commands::DeviceCommand::SetId(Some(
                "15550000001:3@s.whatsapp.net".parse().unwrap(),
            )),
            wacore::store::commands::DeviceCommand::SetLid(Some(
                "100000000000001:3@lid".parse().unwrap(),
            )),
        ] {
            client.persistence_manager.process_command(command).await;
        }
        let recorder = Arc::new(CallHistoryRecorder(std::sync::Mutex::new(Vec::new())));
        client
            .core
            .event_bus
            .subscribe_handler(Arc::new(HarvestBeforeCallRecorder {
                client: Arc::downgrade(&client),
                recorder: recorder.clone(),
            }))
            .detach();
        let receipt = client.wait_for_sent_node(crate::client::NodeFilter::tag("receipt"));
        let records = vec![
            {
                let mut proto_value = wa::CallLogRecord::default();
                proto_value.call_creator_jid = Some("15550000001@s.whatsapp.net".into());
                proto_value.call_id = Some("placed".into());
                proto_value.start_time = Some(1_700_000_000);
                proto_value.duration = Some(91);
                proto_value.is_incoming = Some(true);
                proto_value.is_video = Some(true);
                proto_value.call_result = Some(wa::call_log_record::CallResult::CONNECTED);
                proto_value
            },
            {
                let mut proto_value = wa::CallLogRecord::default();
                proto_value.call_creator_jid = Some("15550000002@s.whatsapp.net".into());
                proto_value.call_id = Some("received".into());
                proto_value.start_time = Some(1_700_000_100);
                proto_value.is_incoming = Some(false);
                proto_value.participants = vec![{
                    let mut proto_value = wa::call_log_record::ParticipantInfo::default();
                    proto_value.user_jid = Some("15550000001@s.whatsapp.net".into());
                    proto_value
                }];
                proto_value
            },
        ];
        process_call_history_chunk(&client, records, 7).await;
        assert_eq!(
            receipt
                .await
                .unwrap()
                .attrs()
                .optional_string("type")
                .as_deref(),
            Some("hist_sync")
        );
        assert_eq!(
            client
                .persistence_manager
                .get_device_snapshot()
                .nct_salt
                .as_ref()
                .map(|salt| salt.as_slice()),
            Some(&[17; 32][..])
        );
        assert_eq!(
            client
                .lid_pn_cache
                .get_current_lid("15550000002")
                .await
                .as_deref(),
            Some("100000000000002")
        );
        let events = recorder.0.lock().unwrap();
        assert_eq!(events.len(), 3);
        for (index, direction, seconds) in [(1, true, 1_700_000_000), (2, false, 1_700_000_100)] {
            let Event::CallLogHistory(call) = &*events[index] else {
                panic!("expected call record");
            };
            assert_eq!(call.from_me, Some(direction));
            assert_eq!(call.timestamp.unwrap().as_secs(), seconds);
            assert_eq!(call.chunk_order, Some(7));
            assert_eq!(
                call.sync_type,
                Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP as i32)
            );
            assert_eq!(
                call.call_creator_jid.as_ref().unwrap().to_string(),
                call.record.call_creator_jid.as_deref().unwrap()
            );
            if index == 1 {
                assert_eq!(call.record.duration, Some(91));
                assert_eq!(call.record.is_video, Some(true));
                assert_eq!(
                    call.record.call_result,
                    Some(wa::call_log_record::CallResult::CONNECTED)
                );
            } else {
                assert_eq!(call.record.participants.len(), 1);
            }
        }
        let Event::HistorySync(lazy) = &*events[0] else {
            panic!("expected legacy chunk event first");
        };
        assert_eq!(lazy.chunk_order(), Some(7));
        assert_eq!(lazy.get().unwrap().call_log_records.len(), 2);
        assert_eq!(lazy.get().unwrap().conversations.len(), 1);
    }

    #[tokio::test]
    async fn handler_requested_shutdown_stops_remaining_call_log_dispatch() {
        let client = crate::test_utils::create_test_client_with_name("call_history_shutdown").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        let recorder = Arc::new(CallHistoryRecorder(std::sync::Mutex::new(Vec::new())));
        client
            .core
            .event_bus
            .subscribe_handler(Arc::new(ShutdownOnHistorySync {
                client: Arc::downgrade(&client),
                recorder: recorder.clone(),
            }))
            .detach();

        let records = vec![
            {
                let mut proto_value = wa::CallLogRecord::default();
                proto_value.call_id = Some("placed".into());
                proto_value
            },
            {
                let mut proto_value = wa::CallLogRecord::default();
                proto_value.call_id = Some("received".into());
                proto_value
            },
        ];
        process_call_history_chunk(&client, records, 7).await;

        let events = recorder.0.lock().unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(&***event, Event::HistorySync(_)))
                .count(),
            1,
            "the HistorySync event reaches the handler that requests shutdown"
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(&***event, Event::CallLogHistory(_)))
                .count(),
            0,
            "no further inline callbacks dispatch after handler-requested shutdown"
        );
        assert_eq!(client.history_sync_activity.snapshot().tasks, 0);
    }

    #[tokio::test]
    async fn shutdown_after_first_call_log_stops_remaining_dispatch() {
        let client =
            crate::test_utils::create_test_client_with_name("call_history_shutdown_mid").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        let recorder = Arc::new(CallHistoryRecorder(std::sync::Mutex::new(Vec::new())));
        client
            .core
            .event_bus
            .subscribe_handler(Arc::new(ShutdownAfterFirstCallLog {
                client: Arc::downgrade(&client),
                recorder: recorder.clone(),
            }))
            .detach();

        let records = vec![
            {
                let mut proto_value = wa::CallLogRecord::default();
                proto_value.call_id = Some("placed".into());
                proto_value
            },
            {
                let mut proto_value = wa::CallLogRecord::default();
                proto_value.call_id = Some("received".into());
                proto_value
            },
        ];
        process_call_history_chunk(&client, records, 7).await;

        let events = recorder.0.lock().unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(&***event, Event::CallLogHistory(_)))
                .count(),
            1,
            "only the first call-log callback dispatches before shutdown stops the rest"
        );
        assert_eq!(client.history_sync_activity.snapshot().tasks, 0);
    }

    #[tokio::test]
    async fn transient_shutdown_releases_history_workers_waiting_on_a_full_mailbox() {
        use wacore::types::events::{ChannelEventHandler, EventInterest};

        let client =
            crate::test_utils::create_test_client_with_name("call_history_transient_stop").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        // One mailbox slot: the first chunk's HistorySync event fills
        // it, and both chunks then wait in their section drains
        // holding every processing permit.
        let (channel, _receiver) = ChannelEventHandler::with_capacity(1);
        let _subscription = client.core.event_bus.subscribe(EventInterest::ALL, channel);
        let records = || {
            vec![{
                let mut proto_value = wa::CallLogRecord::default();
                proto_value.call_id = Some("placed".into());
                proto_value
            }]
        };
        let workers: Vec<_> = (0..2)
            .map(|_| {
                let client = Arc::clone(&client);
                let records = records();
                tokio::spawn(async move {
                    process_call_history_chunk(&client, records, 7).await;
                })
            })
            .collect();
        crate::test_utils::poll_until("both history workers waiting on the mailbox", || {
            client.core.event_bus.captured_pending() > 0
                && client
                    .history_sync_activity
                    .processing_permits
                    .try_acquire_arc()
                    .is_none()
        })
        .await;
        // A pause/reconnect retires session work without firing the
        // terminal shutdown signal.
        client.expect_session_disconnect();
        client.notify_session_state();
        for worker in workers {
            tokio::time::timeout(std::time::Duration::from_secs(5), worker)
                .await
                .expect("session worker stops instead of holding its permit")
                .unwrap();
        }
        let permits: Vec<_> = (0..2)
            .map(|_| {
                client
                    .history_sync_activity
                    .processing_permits
                    .try_acquire_arc()
                    .expect("processing permit released for the next connection")
            })
            .collect();
        assert_eq!(permits.len(), 2);
        assert_eq!(client.history_sync_activity.snapshot().tasks, 0);
    }

    #[tokio::test]
    async fn call_history_aliases_unknown_fields_and_replayed_chunk_boundaries() {
        let client = crate::test_utils::create_test_client_with_name("call_history_aliases").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                "15550000001@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetLid(Some(
                "100000000000001@lid".parse().unwrap(),
            )))
            .await;
        let recorder = Arc::new(CallHistoryRecorder(std::sync::Mutex::new(Vec::new())));
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let creators = [
            Some("15550000001:8@c.us"),
            Some("100000000000001:4@lid"),
            Some("15550000001@lid"),
            None,
            Some("not a jid"),
        ];
        let records = || {
            creators
                .iter()
                .enumerate()
                .map(|(index, creator)| {
                    let mut proto_value = wa::CallLogRecord::default();
                    proto_value.call_creator_jid = creator.map(str::to_owned);
                    proto_value.start_time =
                        [Some(0), Some(-1), Some(i64::MAX), None, Some(i64::MIN)][index];
                    proto_value.is_incoming = Some(false);
                    proto_value
                })
                .collect()
        };
        // No cross-chunk reorder or dedup is introduced: a replay emits again,
        // and a lower-order empty chunk emits only the existing lazy event.
        process_call_history_chunk(&client, records(), 9).await;
        process_call_history_chunk(&client, records(), 9).await;
        process_call_history_chunk(&client, Vec::new(), 2).await;
        let events = recorder.0.lock().unwrap();
        assert_eq!(events.len(), 13);
        for offset in [0, 6] {
            for (index, direction) in [Some(true), Some(true), Some(false), None, None]
                .into_iter()
                .enumerate()
            {
                let Event::CallLogHistory(call) = &*events[offset + index + 1] else {
                    panic!("expected call");
                };
                assert_eq!(call.from_me, direction);
                assert_eq!(
                    call.timestamp.map(|time| time.as_secs()),
                    [Some(0), Some(-1), None, None, None][index]
                );
                assert_eq!(call.record.call_creator_jid.as_deref(), creators[index]);
                assert_eq!(call.call_creator_jid.is_some(), direction.is_some());
                assert_eq!(call.record.call_id, None);
            }
            assert!(matches!(&*events[offset], Event::HistorySync(_)));
        }
        let Event::HistorySync(last) = &*events[12] else {
            panic!("empty chunk event");
        };
        assert_eq!(last.chunk_order(), Some(2));
    }

    #[tokio::test]
    async fn corrupt_history_chunk_never_emits_partial_calls() {
        let client = crate::test_utils::create_test_client_with_name("call_history_corrupt").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        let recorder = Arc::new(CallHistoryRecorder(std::sync::Mutex::new(Vec::new())));
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let compress = |raw: &[u8]| {
            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(raw).unwrap();
            encoder.finish().unwrap()
        };
        let mut truncated = compress(&[0x6a, 0]);
        truncated.truncate(truncated.len() - 1);
        // Valid call precedes broken top-level framing, or missing zlib tail.
        for compressed in [compress(&[0x6a, 0, 0x6a, 4, 0x62]), truncated] {
            client
                .process_history_sync_task(
                    "CALL-CORRUPT".into(),
                    {
                        let mut proto_addition = HistorySyncNotification::default();
                        proto_addition.initial_hist_bootstrap_inline_payload = Some(compressed);
                        proto_addition
                    }
                    .into(),
                )
                .await;
            assert!(recorder.0.lock().unwrap().is_empty());
        }
        // Bad framed record is skipped, but a subsequent optional-only valid
        // record and the existing lazy chunk are still surfaced.
        client
            .process_history_sync_task(
                "CALL-FRAMED".into(),
                {
                    let mut proto_addition = HistorySyncNotification::default();
                    proto_addition.initial_hist_bootstrap_inline_payload =
                        Some(compress(&[0x6a, 3, 0x62, 2, b'x', 0x6a, 0]));
                    proto_addition
                }
                .into(),
            )
            .await;
        let events = recorder.0.lock().unwrap();
        assert_eq!(events.len(), 2);
        let Event::CallLogHistory(call) = &*events[1] else {
            panic!("valid record");
        };
        assert_eq!(call.timestamp, None);
        assert_eq!(call.from_me, None);
        assert_eq!(call.call_creator_jid, None);
        assert_eq!(call.chunk_order, None);
        assert_eq!(call.sync_type, None);
        assert!(matches!(&*events[0], Event::HistorySync(_)));
    }

    #[tokio::test]
    async fn call_history_keeps_legacy_chunk_in_default_bounded_mailbox() {
        use wacore::types::events::ChannelEventHandler;
        let client =
            crate::test_utils::create_test_client_with_name("call_history_backpressure").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        let (handler, receiver) = ChannelEventHandler::new();
        client
            .core
            .event_bus
            .subscribe_handler(handler.clone())
            .detach();
        // 301 events into the 256-slot default mailbox: the chunk
        // backpressures instead of dropping, so consume concurrently and
        // expect every record, in order, with nothing dropped.
        let process = process_call_history_chunk(
            &client,
            (0..300)
                .map(|n| {
                    let mut proto_value = wa::CallLogRecord::default();
                    proto_value.call_id = Some(format!("call-{n}"));
                    proto_value
                })
                .collect(),
            4,
        );
        let collect = async {
            let mut events = Vec::new();
            while events.len() < 301 {
                events.push(receiver.recv().await.expect("mailbox open"));
            }
            events
        };
        let (_, events) = tokio::join!(process, collect);
        let mut calls = Vec::new();
        let mut saw_history = false;
        for event in &events {
            match &**event {
                Event::HistorySync(lazy) => {
                    assert!(calls.is_empty());
                    assert_eq!(lazy.get().unwrap().call_log_records.len(), 300);
                    saw_history = true;
                }
                Event::CallLogHistory(call) => {
                    assert!(saw_history);
                    calls.push(call.record.call_id.clone().unwrap());
                }
                _ => {}
            }
        }
        assert!(saw_history);
        assert_eq!(calls.len(), 300);
        for (n, id) in calls.iter().enumerate() {
            assert_eq!(id, &format!("call-{n}"));
        }
        assert_eq!(handler.stats().dropped_full, 0);
    }

    #[tokio::test]
    async fn call_history_budget_emits_only_raw_chunk_and_preserves_harvest() {
        let client = crate::test_utils::create_test_client_with_name("call_history_budget").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        let recorder = Arc::new(CallHistoryRecorder(std::sync::Mutex::new(Vec::new())));
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        process_call_history_chunk(&client, vec![wa::CallLogRecord::default(); 1025], 5).await;
        let events = recorder.0.lock().unwrap();
        assert_eq!(events.len(), 1);
        let Event::HistorySync(lazy) = &*events[0] else {
            panic!("raw chunk must survive");
        };
        assert_eq!(lazy.get().unwrap().call_log_records.len(), 1025);
        assert_eq!(lazy.get().unwrap().conversations.len(), 1);
        assert_eq!(
            client
                .persistence_manager
                .get_device_snapshot()
                .nct_salt
                .as_ref()
                .map(|salt| salt.as_slice()),
            Some(&[17; 32][..])
        );
    }

    #[tokio::test]
    async fn call_history_direction_is_unknown_without_account_identities() {
        let client =
            crate::test_utils::create_test_client_with_name("call_history_no_identity").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        for command in [
            wacore::store::commands::DeviceCommand::SetId(None),
            wacore::store::commands::DeviceCommand::SetLid(None),
        ] {
            client.persistence_manager.process_command(command).await;
        }
        let recorder = Arc::new(CallHistoryRecorder(std::sync::Mutex::new(Vec::new())));
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        process_call_history_chunk(
            &client,
            vec![{
                let mut proto_value = wa::CallLogRecord::default();
                proto_value.call_creator_jid = Some("15550000001@s.whatsapp.net".into());
                proto_value
            }],
            6,
        )
        .await;
        let events = recorder.0.lock().unwrap();
        let Event::CallLogHistory(call) = &*events[1] else {
            panic!("expected call");
        };
        assert!(call.call_creator_jid.is_some());
        assert_eq!(call.from_me, None);
    }

    #[tokio::test]
    async fn call_history_uses_one_identity_snapshot_despite_host_updates() {
        struct ChangeIdentity {
            client: std::sync::Weak<Client>,
            changed: std::sync::atomic::AtomicBool,
            recorder: Arc<CallHistoryRecorder>,
        }
        impl wacore::types::events::EventHandler for ChangeIdentity {
            fn handle_event(&self, event: Arc<Event>) {
                use futures::FutureExt;
                if !self.changed.swap(true, Ordering::Relaxed) {
                    let client = self.client.upgrade().unwrap();
                    // No lock is held by dispatch: deterministically apply the
                    // command in its first poll, never mutate Device directly.
                    client
                        .persistence_manager
                        .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                            "15550000002@s.whatsapp.net".parse().unwrap(),
                        )))
                        .now_or_never()
                        .expect("uncontended command must be ready");
                }
                wacore::types::events::EventHandler::handle_event(self.recorder.as_ref(), event);
            }
            fn interest(&self) -> wacore::types::events::EventInterest {
                wacore::types::events::EventHandler::interest(self.recorder.as_ref())
            }
        }
        let client =
            crate::test_utils::create_test_client_with_name("call_history_identity_update").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                "15550000001@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        let recorder = Arc::new(CallHistoryRecorder(std::sync::Mutex::new(Vec::new())));
        client
            .core
            .event_bus
            .subscribe_handler(Arc::new(ChangeIdentity {
                client: Arc::downgrade(&client),
                changed: std::sync::atomic::AtomicBool::new(false),
                recorder: recorder.clone(),
            }))
            .detach();
        process_call_history_chunk(
            &client,
            vec![
                {
                    let mut proto_value = wa::CallLogRecord::default();
                    proto_value.call_creator_jid = Some("15550000001:8@c.us".into());
                    proto_value
                };
                2
            ],
            7,
        )
        .await;
        let events = recorder.0.lock().unwrap();
        assert!(matches!(&*events[0], Event::HistorySync(_)));
        for event in &events[1..] {
            let Event::CallLogHistory(call) = &**event else {
                panic!("expected call");
            };
            assert_eq!(call.from_me, Some(true));
        }
        assert_eq!(
            client
                .persistence_manager
                .get_device_snapshot()
                .pn
                .as_ref()
                .unwrap()
                .user
                .as_str(),
            "15550000002"
        );
    }

    fn sender_record(from_me: bool) -> HistoryMsgSecretRecordRef<'static> {
        HistoryMsgSecretRecordRef {
            conversation_index: 0,
            chat_id: "",
            from_me,
            key_participant: None,
            web_msg_participant: None,
            msg_id: "M",
            secret: &[],
            timestamp: None,
            is_poll_or_event: false,
            is_bot_invocation: false,
        }
    }

    #[test]
    fn fixed_sender_capacity_covers_outgoing_and_incoming_bot_aliases() {
        let pn: Jid = "5511000000001@s.whatsapp.net".parse().unwrap();
        let lid: Jid = "111222333444555@lid".parse().unwrap();
        let bot: Jid = "867051314767696@bot".parse().unwrap();

        let outgoing = history_msg_secret_senders(&bot, sender_record(true), Some(&pn), Some(&lid));
        assert_eq!(
            outgoing.into_iter().flatten().collect::<Vec<_>>(),
            vec![lid.to_non_ad(), pn.to_non_ad()],
            "outgoing messages return before the chat-alias branch"
        );

        let incoming =
            history_msg_secret_senders(&bot, sender_record(false), Some(&pn), Some(&lid));
        assert_eq!(
            incoming.into_iter().flatten().collect::<Vec<_>>(),
            vec![bot.to_non_ad(), lid.to_non_ad()],
            "incoming bot messages retain the chat and account-LID aliases"
        );
    }

    #[test]
    fn collector_refreshes_chat_cache_when_id_changes_within_conversation() {
        const CONVERSATION_INDEX: usize = 0;
        const FIRST_CHAT: &str = "15550000001@s.whatsapp.net";
        const FIRST_MSG_ID: &str = "FIRST";
        const SECOND_CHAT: &str = "15550000002@s.whatsapp.net";
        const SECOND_MSG_ID: &str = "SECOND";
        const SECRET: [u8; HISTORY_MSG_SECRET_SIZE] = [0x5a; HISTORY_MSG_SECRET_SIZE];
        let config = HistorySecretSeedConfig {
            enabled: true,
            policy: MsgSecretPolicy::Full,
            retention: MsgSecretRetention::default(),
            now: 0,
        };
        let mut collector = HistorySecretSeedCollector::new(config, None, None);

        for (chat_id, msg_id) in [(FIRST_CHAT, FIRST_MSG_ID), (SECOND_CHAT, SECOND_MSG_ID)] {
            collector.collect(HistoryMsgSecretRecordRef {
                conversation_index: CONVERSATION_INDEX,
                chat_id,
                from_me: false,
                key_participant: None,
                web_msg_participant: None,
                msg_id,
                secret: &SECRET,
                timestamp: None,
                is_poll_or_event: false,
                is_bot_invocation: false,
            });
        }

        let entries = collector.into_entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].chat.as_ref(), FIRST_CHAT);
        assert_eq!(entries[0].sender, entries[0].chat);
        assert_eq!(entries[1].chat.as_ref(), SECOND_CHAT);
        assert_eq!(entries[1].sender, entries[1].chat);
    }

    #[test]
    fn collector_keeps_canonical_chat_keys_and_reuses_them_within_bursts() {
        let long_user = "9".repeat(80);
        let cases = [
            (
                "15550000001:33@s.whatsapp.net".to_owned(),
                "15550000001@s.whatsapp.net".to_owned(),
            ),
            (
                "100000012345678:25@lid".to_owned(),
                "100000012345678@lid".to_owned(),
            ),
            (
                "867051314767696.5:10@bot".to_owned(),
                "867051314767696@bot".to_owned(),
            ),
            (
                format!("{long_user}:12@s.whatsapp.net"),
                format!("{long_user}@s.whatsapp.net"),
            ),
        ];
        let config = HistorySecretSeedConfig {
            enabled: true,
            policy: MsgSecretPolicy::Full,
            retention: MsgSecretRetention::default(),
            now: 0,
        };
        let mut collector = HistorySecretSeedCollector::new(config, None, None);
        let secret = [0x5a; HISTORY_MSG_SECRET_SIZE];
        for (index, (chat_id, _)) in cases.iter().enumerate() {
            for msg_id in ["FIRST", "SECOND"] {
                collector.collect(HistoryMsgSecretRecordRef {
                    conversation_index: index,
                    chat_id,
                    from_me: false,
                    key_participant: None,
                    web_msg_participant: None,
                    msg_id,
                    secret: &secret,
                    timestamp: None,
                    is_poll_or_event: false,
                    is_bot_invocation: false,
                });
            }
        }
        let entries = collector.into_entries();
        assert_eq!(entries.len(), cases.len() * 2);
        for (burst, (_, expected)) in entries.as_chunks::<2>().0.iter().zip(&cases) {
            for entry in burst {
                assert_eq!(entry.chat.as_ref(), expected);
                assert_eq!(entry.sender.as_ref(), expected);
            }
            assert!(Arc::ptr_eq(&burst[0].chat, &burst[1].chat));
        }
    }

    #[test]
    fn collector_allocates_one_shared_chat_key_per_chat_burst() {
        let chats: Vec<_> = (0..500)
            .map(|index| format!("1555000{index:06}:33@s.whatsapp.net"))
            .collect();
        let secret = [0x5a; HISTORY_MSG_SECRET_SIZE];
        for burst in [1, 40] {
            let config = HistorySecretSeedConfig {
                enabled: true,
                policy: MsgSecretPolicy::Full,
                retention: MsgSecretRetention::default(),
                now: 0,
            };
            let mut collector = HistorySecretSeedCollector::new(config, None, None);
            collector.entries.reserve(chats.len() * burst);
            let (sample, collector) = crate::test_alloc::heap_sample(|| {
                for (index, chat_id) in chats.iter().enumerate() {
                    for _ in 0..burst {
                        collector.collect(HistoryMsgSecretRecordRef {
                            conversation_index: index,
                            chat_id,
                            msg_id: "MSGID00000000ABCDEF",
                            secret: &secret,
                            ..sender_record(false)
                        });
                    }
                }
                collector
            });
            assert_eq!(collector.entries.len(), chats.len() * burst);
            // One reusable raw-chat String, one shared canonical key per chat,
            // and one message-id Arc per row. Preallocated rows are excluded.
            assert_eq!(sample.allocations as usize, 1 + chats.len() * (burst + 1));
        }
    }

    /// Captures every history-sync chunk the hook is handed, and how many
    /// frames had reached the wire when it was.
    struct HistoryCaptureHook {
        transport: Arc<crate::transport::mock::CapturingMockTransport>,
        fail: bool,
        entered: tokio::sync::Notify,
        release: tokio::sync::Semaphore,
        captured: std::sync::Mutex<Vec<CapturedChunk>>,
    }

    struct CapturedChunk {
        message_id: String,
        sync_type: Option<wa::message::HistorySyncType>,
        compressed: Vec<u8>,
        frames_sent_before: usize,
    }

    #[async_trait::async_trait]
    impl crate::types::durability_hook::HistorySyncCaptureHook for HistoryCaptureHook {
        async fn on_history_sync(
            &self,
            _: Arc<Client>,
            message_id: &str,
            sync_type: Option<wa::message::HistorySyncType>,
            compressed: &[u8],
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            self.captured.lock().unwrap().push(CapturedChunk {
                message_id: message_id.to_owned(),
                sync_type,
                compressed: compressed.to_vec(),
                frames_sent_before: self.transport.sent().len(),
            });
            self.entered.notify_one();
            self.release.acquire().await.unwrap().forget();
            if self.fail {
                return Err("the capture store is unavailable".into());
            }
            Ok(())
        }
    }

    /// A connected client that knows its own number, so it can send receipts,
    /// with `hook` installed when given.
    async fn history_receipt_client(
        fail: Option<bool>,
    ) -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        Option<Arc<HistoryCaptureHook>>,
    ) {
        history_receipt_client_with_http(fail, Arc::new(crate::test_utils::MockHttpClient)).await
    }

    async fn history_receipt_client_with_http(
        fail: Option<bool>,
        http: Arc<dyn crate::http::HttpClient>,
    ) -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        Option<Arc<HistoryCaptureHook>>,
    ) {
        use crate::transport::mock::CapturingMockTransportFactory;
        use wacore::handshake::NoiseCipher;

        let client = crate::test_utils::create_test_client_with_http("history-receipt", http).await;
        let transport = CapturingMockTransportFactory::new().transport();
        *client.noise_socket.lock().unwrap() =
            Some(Arc::new(crate::socket::NoiseSocket::with_observers(
                client.runtime.clone(),
                transport.clone(),
                NoiseCipher::new(&[0; 32]).unwrap(),
                NoiseCipher::new(&[0; 32]).unwrap(),
                crate::socket::noise_socket::SendObservers::with_stats(client.stats.clone())
                    .with_sent_frames(client.sent_frame_tap.clone()),
            )));
        client.set_connected_for_test(true);
        client.set_driver_running_for_test(true, Ordering::Release);
        client.enter_live_mode_for_tests();
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                "5511000000001:0@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        let hook = fail.map(|fail| {
            Arc::new(HistoryCaptureHook {
                transport: transport.clone(),
                fail,
                entered: tokio::sync::Notify::new(),
                release: tokio::sync::Semaphore::new(1),
                captured: std::sync::Mutex::new(Vec::new()),
            })
        });
        if let Some(hook) = &hook {
            client
                .history_sync_capture_hook
                .set(hook.clone())
                .ok()
                .unwrap();
        }
        (client, transport, hook)
    }

    fn recent_history_chunk() -> (Vec<u8>, HistorySyncNotification) {
        let compressed = compress_history_sync(&{
            let mut proto_value = wa::HistorySync::default();
            proto_value.sync_type = wa::history_sync::HistorySyncType::RECENT;
            proto_value
        });
        let notification = {
            let mut proto_addition = HistorySyncNotification::default();
            proto_addition.file_length = Some(compressed.len() as u64);
            proto_addition.sync_type = Some(wa::message::HistorySyncType::RECENT);
            proto_addition.initial_hist_bootstrap_inline_payload = Some(compressed.clone());
            proto_addition
        };
        (compressed, notification)
    }

    /// The `hist_sync` receipts that reached the wire for `message_id`.
    async fn history_receipts(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        message_id: &str,
    ) -> usize {
        let mut receipts = 0;
        for index in 0..transport.sent().len() {
            let frame = crate::test_utils::decode_sent_iq(transport, index).await;
            let node = frame.get();
            let mut attrs = node.attrs();
            if node.tag.as_ref() == "receipt"
                && attrs.optional_string("type").as_deref() == Some("hist_sync")
                && attrs.optional_string("id").as_deref() == Some(message_id)
            {
                receipts += 1;
            }
        }
        receipts
    }

    #[tokio::test]
    async fn blocking_history_parse_completes_through_the_client_and_releases_its_lease() {
        use rand::{Rng, SeedableRng};
        let (client, transport, _) = history_receipt_client(None).await;
        let recorder = Arc::new(CallHistoryRecorder(std::sync::Mutex::new(Vec::new())));
        let _subscription = client.core.event_bus.subscribe_handler(recorder.clone());
        let salt = vec![17; 32];
        let mut padding = vec![0; 512 * 1024];
        rand::rngs::StdRng::seed_from_u64(0x484953544f5259).fill_bytes(&mut padding);
        let mut history = wa::HistorySync::default();
        history.sync_type = wa::history_sync::HistorySyncType::RECENT;
        history.nct_salt = Some(salt.clone());
        // An unknown length-delimited field supplies incompressible bytes
        // without exceeding a known protocol field's semantic size.
        let mut raw = history.encode_to_vec();
        for mut value in [2000u64 * 8 + 2, padding.len() as u64] {
            while value >= 128 {
                raw.push((value as u8 & 0x7f) | 0x80);
                value >>= 7;
            }
            raw.push(value as u8);
        }
        raw.extend_from_slice(&padding);
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&raw).unwrap();
        let compressed = encoder.finish().unwrap();
        assert!(compressed.len() >= 256 * 1024);
        let mut notification = HistorySyncNotification::default();
        notification.sync_type = Some(wa::message::HistorySyncType::RECENT);
        notification.initial_hist_bootstrap_inline_payload = Some(compressed);
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            client.process_history_sync_task("HIST_BLOCKING".into(), notification.into()),
        )
        .await
        .unwrap();
        assert_eq!(
            client
                .persistence_manager
                .get_device_snapshot()
                .nct_salt
                .as_ref()
                .map(|salt| salt.as_slice()),
            Some(salt.as_slice())
        );
        assert_eq!(history_receipts(&transport, "HIST_BLOCKING").await, 1);
        assert!(
            recorder
                .0
                .lock()
                .unwrap()
                .iter()
                .any(|event| matches!(&**event, Event::HistorySync(_)))
        );
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let idle = client.history_sync_activity.listen();
                if client.history_sync_activity.tasks() == 0 {
                    break;
                }
                idle.await;
            }
        })
        .await
        .unwrap();
        assert_eq!(client.history_sync_activity.snapshot().tasks, 0);
        assert_eq!(client.history_sync_activity.snapshot().payload_bytes, 0);
    }

    #[tokio::test]
    async fn history_sync_receipt_is_sent_without_a_capture_hook() {
        let (client, transport, _) = history_receipt_client(None).await;
        let (_, notification) = recent_history_chunk();

        client
            .process_history_sync_task("HIST_NO_HOOK".to_string(), notification.into())
            .await;

        assert_eq!(history_receipts(&transport, "HIST_NO_HOOK").await, 1);
    }

    #[tokio::test]
    async fn history_sync_receipt_waits_until_the_capture_hook_captured_the_chunk() {
        let (client, transport, hook) = history_receipt_client(Some(false)).await;
        let hook = hook.unwrap();
        let (compressed, notification) = recent_history_chunk();

        client
            .process_history_sync_task("HIST_CAPTURED".to_string(), notification.into())
            .await;

        {
            let captured = hook.captured.lock().unwrap();
            assert_eq!(captured.len(), 1);
            assert_eq!(captured[0].message_id, "HIST_CAPTURED");
            assert_eq!(
                captured[0].sync_type,
                Some(wa::message::HistorySyncType::RECENT)
            );
            assert_eq!(captured[0].compressed, compressed);
            assert_eq!(
                captured[0].frames_sent_before, 0,
                "nothing, the receipt included, may be sent before the chunk is captured"
            );
        }
        assert_eq!(history_receipts(&transport, "HIST_CAPTURED").await, 1);
    }

    #[tokio::test]
    async fn history_sync_receipt_is_withheld_when_the_capture_hook_fails() {
        let (client, transport, hook) = history_receipt_client(Some(true)).await;
        let (_, notification) = recent_history_chunk();

        client
            .process_history_sync_task("HIST_LOST".to_string(), notification.into())
            .await;

        assert_eq!(hook.unwrap().captured.lock().unwrap().len(), 1);
        assert_eq!(
            history_receipts(&transport, "HIST_LOST").await,
            0,
            "a failed capture must not acknowledge the chunk"
        );
    }

    struct MessageOnlyHook;

    #[async_trait::async_trait]
    impl crate::InboundDurabilityHook for MessageOnlyHook {
        async fn on_messages(
            &self,
            _: Arc<Client>,
            _: &[crate::types::events::InboundMessage],
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            panic!("history must not invoke the message commit hook");
        }
    }

    #[tokio::test]
    async fn message_only_hook_keeps_history_receipt_before_download() {
        let (_, notification, http) = external_history_chunk(200);
        let (client, transport, _) = history_receipt_client_with_http(None, http.clone()).await;
        client
            .inbound_durability_hook
            .set(Arc::new(MessageOnlyHook))
            .ok()
            .unwrap();
        set_history_media_conn(&client).await;
        let mut task = Box::pin(
            client.process_history_sync_task("HIST_MESSAGE_ONLY".to_owned(), notification.into()),
        );
        tokio::select! {
            _ = http.entered.notified() => {},
            _ = &mut task => panic!("history completed before download release"),
        }
        assert_eq!(history_receipts(&transport, "HIST_MESSAGE_ONLY").await, 1);
        http.release.add_permits(1);
        task.await;
        assert_eq!(history_receipts(&transport, "HIST_MESSAGE_ONLY").await, 1);
    }

    #[tokio::test]
    async fn both_hooks_keep_history_receipt_after_capture_completion() {
        let (client, transport, hook) = history_receipt_client(Some(false)).await;
        client
            .inbound_durability_hook
            .set(Arc::new(MessageOnlyHook))
            .ok()
            .unwrap();
        let hook = hook.unwrap();
        hook.release.try_acquire().unwrap().forget();
        let (_, notification) = recent_history_chunk();
        let mut task = Box::pin(
            client.process_history_sync_task("HIST_BOTH_HOOKS".to_owned(), notification.into()),
        );
        tokio::select! {
            _ = hook.entered.notified() => {},
            _ = &mut task => panic!("history completed before capture release"),
        }
        assert_eq!(history_receipts(&transport, "HIST_BOTH_HOOKS").await, 0);
        hook.release.add_permits(1);
        task.await;
        assert_eq!(history_receipts(&transport, "HIST_BOTH_HOOKS").await, 1);
    }

    #[tokio::test]
    async fn capture_gets_unvalidated_bytes_again_on_duplicate_notification() {
        let (client, transport, hook) = history_receipt_client(Some(false)).await;
        let hook = hook.unwrap();
        hook.release.add_permits(1);
        let invalid = vec![0xff];
        for _ in 0..2 {
            let notification = {
                let mut proto_addition = HistorySyncNotification::default();
                proto_addition.initial_hist_bootstrap_inline_payload = Some(invalid.clone());
                proto_addition
            };
            client
                .process_history_sync_task("HIST_UNVALIDATED".to_owned(), notification.into())
                .await;
        }
        {
            let captured = hook.captured.lock().unwrap();
            assert_eq!(
                captured.len(),
                2,
                "deduplication belongs to the capture store"
            );
            assert!(captured.iter().all(|chunk| chunk.compressed == invalid));
        }
        assert_eq!(history_receipts(&transport, "HIST_UNVALIDATED").await, 2);
    }

    #[tokio::test]
    async fn shutdown_does_not_join_or_cancel_an_entered_history_capture() {
        let (client, transport, hook) = history_receipt_client(Some(false)).await;
        let hook = hook.unwrap();
        hook.release.try_acquire().unwrap().forget();
        let (_, notification) = recent_history_chunk();
        let history_client = client.clone();
        let task = tokio::spawn(async move {
            history_client
                .process_history_sync_task("HIST_ENTERED_SHUTDOWN".to_owned(), notification.into())
                .await;
        });
        hook.entered.notified().await;
        assert_eq!(
            history_receipts(&transport, "HIST_ENTERED_SHUTDOWN").await,
            0
        );
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), client.shutdown())
            .await
            .expect("shutdown does not join an entered history callback");
        assert!(
            !task.is_finished(),
            "shutdown must not abort the running capture"
        );
        hook.release.add_permits(1);
        task.await.unwrap();
        assert_eq!(client.history_sync_activity.snapshot().tasks, 0);
    }

    /// A real encrypted history download whose response is released by the test.
    struct HistoryBlobHttp {
        body: Vec<u8>,
        status: u16,
        entered: tokio::sync::Notify,
        release: tokio::sync::Semaphore,
        requests: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl crate::http::HttpClient for HistoryBlobHttp {
        async fn execute(
            &self,
            request: crate::http::HttpRequest,
        ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
            self.requests.lock().unwrap().push(request.url);
            self.entered.notify_one();
            self.release.acquire().await.unwrap().forget();
            Ok(crate::http::HttpResponse::new(
                self.status,
                self.body.clone(),
            ))
        }
    }

    fn external_history_chunk(
        status: u16,
    ) -> (Vec<u8>, HistorySyncNotification, Arc<HistoryBlobHttp>) {
        let (compressed, mut notification) = recent_history_chunk();
        let encrypted =
            wacore::upload::encrypt_media(&compressed, wacore::download::MediaType::History)
                .unwrap();
        notification.initial_hist_bootstrap_inline_payload = None;
        notification.direct_path = Some("/history-fixture".to_owned());
        notification.media_key = Some(encrypted.media_key.as_bytes().to_vec());
        notification.file_sha256 = Some(encrypted.file_sha256.as_bytes().to_vec());
        notification.file_enc_sha256 = Some(encrypted.file_enc_sha256.as_bytes().to_vec());
        let http = Arc::new(HistoryBlobHttp {
            body: encrypted.data_to_upload,
            status,
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Semaphore::new(0),
            requests: std::sync::Mutex::new(Vec::new()),
        });
        (compressed, notification, http)
    }

    async fn set_history_media_conn(client: &Client) {
        *client.media_conn.write().await = Some(crate::mediaconn::MediaConn {
            auth: "history-test-auth".to_owned(),
            ttl: 3600,
            auth_ttl: None,
            hosts: vec![wacore::iq::mediaconn::MediaConnHost::new(
                "history.example.com".to_owned(),
            )],
            fetched_at: wacore::time::Instant::now(),
        });
    }

    #[tokio::test]
    async fn history_sync_blob_receipt_waits_for_download_and_capture() {
        for capture_fails in [false, true] {
            let (compressed, notification, http) = external_history_chunk(200);
            let (client, transport, hook) =
                history_receipt_client_with_http(Some(capture_fails), http.clone()).await;
            set_history_media_conn(&client).await;
            let hook = hook.unwrap();
            hook.release.try_acquire().unwrap().forget();
            let mut task = Box::pin(
                client.process_history_sync_task("HIST_BLOB".to_owned(), notification.into()),
            );
            tokio::select! {
                _ = http.entered.notified() => {},
                _ = &mut task => panic!("history completed before download release"),
            }
            assert_eq!(history_receipts(&transport, "HIST_BLOB").await, 0);
            assert!(hook.captured.lock().unwrap().is_empty());
            http.release.add_permits(1);
            tokio::select! {
                _ = hook.entered.notified() => {},
                _ = &mut task => panic!("history completed before capture release"),
            }
            assert_eq!(history_receipts(&transport, "HIST_BLOB").await, 0);
            {
                let captured = hook.captured.lock().unwrap();
                assert_eq!(captured.len(), 1);
                assert_eq!(captured[0].message_id, "HIST_BLOB");
                assert_eq!(
                    captured[0].sync_type,
                    Some(wa::message::HistorySyncType::RECENT)
                );
                assert_eq!(captured[0].compressed, compressed);
                assert_eq!(captured[0].frames_sent_before, 0);
            }
            hook.release.add_permits(1);
            task.await;
            assert_eq!(
                history_receipts(&transport, "HIST_BLOB").await,
                usize::from(!capture_fails)
            );
            let requests = http.requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            assert!(requests[0].starts_with("https://history.example.com/history-fixture?"));
            assert_eq!(client.history_sync_activity.snapshot().tasks, 0);
            assert_eq!(client.history_sync_activity.snapshot().payload_bytes, 0);
        }
    }

    #[tokio::test]
    async fn history_sync_failed_blob_download_never_calls_capture_or_sends_receipt() {
        // One failing host exhausts failover without a media-connection refresh.
        let (_, notification, http) = external_history_chunk(500);
        let (client, transport, hook) =
            history_receipt_client_with_http(Some(false), http.clone()).await;
        set_history_media_conn(&client).await;
        http.release.add_permits(1);
        client
            .process_history_sync_task("HIST_BLOB_GONE".to_owned(), notification.into())
            .await;
        assert_eq!(http.requests.lock().unwrap().len(), 1);
        assert!(hook.unwrap().captured.lock().unwrap().is_empty());
        assert_eq!(history_receipts(&transport, "HIST_BLOB_GONE").await, 0);
        assert_eq!(client.history_sync_activity.snapshot().tasks, 0);
    }

    #[tokio::test]
    async fn history_sync_cancelled_download_or_capture_leaves_no_receipt() {
        for cancel_during_capture in [false, true] {
            let (_, notification, http) = external_history_chunk(200);
            let (client, transport, hook) =
                history_receipt_client_with_http(Some(false), http.clone()).await;
            set_history_media_conn(&client).await;
            let hook = hook.unwrap();
            hook.release.try_acquire().unwrap().forget();
            let mut task = Box::pin(
                client.process_history_sync_task("HIST_CANCELLED".to_owned(), notification.into()),
            );
            tokio::select! {
                _ = http.entered.notified() => {},
                _ = &mut task => panic!("history completed before download release"),
            }
            if cancel_during_capture {
                http.release.add_permits(1);
                tokio::select! {
                    _ = hook.entered.notified() => {},
                    _ = &mut task => panic!("history completed before capture release"),
                }
            }
            drop(task);
            assert_eq!(
                hook.captured.lock().unwrap().len(),
                usize::from(cancel_during_capture)
            );
            assert_eq!(history_receipts(&transport, "HIST_CANCELLED").await, 0);
            assert_eq!(client.history_sync_activity.snapshot().tasks, 0);
            assert_eq!(client.history_sync_activity.snapshot().payload_bytes, 0);
        }
    }

    #[tokio::test]
    async fn history_sync_shutdown_before_processing_does_not_capture_or_acknowledge() {
        let (client, transport, hook) = history_receipt_client(Some(false)).await;
        let (_, notification) = recent_history_chunk();
        client.signal_shutdown_sync();
        client
            .process_history_sync_task("HIST_SHUTDOWN".to_owned(), notification.into())
            .await;
        assert!(hook.unwrap().captured.lock().unwrap().is_empty());
        assert_eq!(history_receipts(&transport, "HIST_SHUTDOWN").await, 0);
        assert_eq!(client.history_sync_activity.snapshot().tasks, 0);
    }

    #[tokio::test]
    async fn history_sync_shutdown_after_receipt_decision_reports_attempt() {
        use crate::test_utils::log_capture;

        if log_capture::delegated_to_child(
            "history_sync::tests::history_sync_shutdown_after_receipt_decision_reports_attempt",
        ) {
            return;
        }

        for hook_registered in [false, true] {
            let logs = log_capture::session();
            let (client, transport, hook) =
                history_receipt_client(hook_registered.then_some(false)).await;
            let (_, notification) = recent_history_chunk();
            SHUTDOWN_BEFORE_PAYLOAD.with(|requested| requested.set(true));
            client
                .process_history_sync_task(
                    "HIST_SHUTDOWN_AFTER_RECEIPT".to_owned(),
                    notification.into(),
                )
                .await;

            assert_eq!(
                history_receipts(&transport, "HIST_SHUTDOWN_AFTER_RECEIPT").await,
                usize::from(!hook_registered)
            );
            if let Some(hook) = hook {
                assert!(hook.captured.lock().unwrap().is_empty());
            }
            let records = logs.records_for("whatsapp_rust::history_sync");
            assert!(records.contains(&(
                log::Level::Debug,
                format!(
                    "Aborting history sync HIST_SHUTDOWN_AFTER_RECEIPT before payload acquisition during shutdown (early receipt attempted: {})",
                    !hook_registered
                ),
            )), "missing shutdown diagnostic: {records:?}");
            assert_eq!(client.history_sync_activity.snapshot().tasks, 0);
            assert_eq!(client.history_sync_activity.snapshot().payload_bytes, 0);
        }
    }

    #[tokio::test]
    async fn history_sync_shutdown_after_parse_withholds_dispatch_live_client_delivers_once() {
        // Aborted run: shutdown lands after parse, before ancillary writes.
        let (client, _transport, _) = history_receipt_client(None).await;
        let recorder = Arc::new(CallHistoryRecorder(std::sync::Mutex::new(Vec::new())));
        let _subscription = client.core.event_bus.subscribe_handler(recorder.clone());
        let (_, notification) = recent_history_chunk();
        SHUTDOWN_AFTER_PARSE.with(|requested| requested.set(true));
        client
            .process_history_sync_task("HIST_SHUTDOWN_AFTER_PARSE".to_owned(), notification.into())
            .await;
        assert_eq!(
            history_sync_event_count(&recorder),
            0,
            "shutdown after parse must withhold dispatch"
        );
        assert_eq!(client.history_sync_activity.snapshot().tasks, 0);
        assert_eq!(client.history_sync_activity.snapshot().payload_bytes, 0);

        // The same shutdown session still withholds a redelivery: no event,
        // no duplicate from the aborted run.
        let (_, notification) = recent_history_chunk();
        client
            .process_history_sync_task("HIST_SHUTDOWN_AFTER_PARSE".to_owned(), notification.into())
            .await;
        assert_eq!(history_sync_event_count(&recorder), 0);
        assert_eq!(client.history_sync_activity.snapshot().tasks, 0);
        drop(_subscription);

        // A live client without shutdown delivers the inert fixture once.
        // This is a separate delivery on a separate client, not a replay of
        // the aborted delivery against retained state.
        let (client, _transport, _) = history_receipt_client(None).await;
        let recorder = Arc::new(CallHistoryRecorder(std::sync::Mutex::new(Vec::new())));
        let _subscription = client.core.event_bus.subscribe_handler(recorder.clone());
        let (_, notification) = recent_history_chunk();
        client
            .process_history_sync_task("HIST_RESUMED".to_owned(), notification.into())
            .await;
        assert_eq!(
            history_sync_event_count(&recorder),
            1,
            "a live run dispatches exactly one event"
        );
        assert_eq!(client.history_sync_activity.snapshot().tasks, 0);
        assert_eq!(client.history_sync_activity.snapshot().payload_bytes, 0);
    }

    #[tokio::test]
    async fn shutdown_after_parse_withholds_push_name_update_and_callback() {
        // Positive control: a live run updates the push name and notifies once.
        let (client, _transport, _) = history_receipt_client(None).await;
        let recorder = Arc::new(PushNameCounter {
            count: AtomicUsize::new(0),
        });
        let _subscription = client.core.event_bus.subscribe_handler(recorder.clone());
        let notification = push_name_chunk_notification();
        client
            .process_history_sync_task("HIST_PUSHNAME_LIVE".to_owned(), notification.into())
            .await;
        assert_eq!(
            recorder.count.load(Ordering::SeqCst),
            1,
            "a live run notifies the push-name update once"
        );
        assert_eq!(client.push_name(), "Synthetic Name");
        drop(_subscription);

        // Shutdown lands after parse, before ancillary writes: no update,
        // no callback.
        let (client, _transport, _) = history_receipt_client(None).await;
        let recorder = Arc::new(PushNameCounter {
            count: AtomicUsize::new(0),
        });
        let _subscription = client.core.event_bus.subscribe_handler(recorder.clone());
        let notification = push_name_chunk_notification();
        let initial_push_name = client.push_name();
        assert_ne!(initial_push_name, "Synthetic Name");
        SHUTDOWN_AFTER_PARSE.with(|requested| requested.set(true));
        client
            .process_history_sync_task("HIST_PUSHNAME_SHUTDOWN".to_owned(), notification.into())
            .await;
        assert_eq!(
            recorder.count.load(Ordering::SeqCst),
            0,
            "shutdown after parse must withhold the push-name update and its callback"
        );
        assert_eq!(client.push_name(), initial_push_name);
        assert_eq!(client.history_sync_activity.snapshot().tasks, 0);
    }

    #[tokio::test]
    async fn process_history_sync_task_stores_message_secrets_without_handlers() {
        let client = crate::test_utils::create_test_client_with_name("history_msg_secret").await;
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                "5511000000001:0@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);

        let chat = "5511777776666@s.whatsapp.net";
        let parent_id = "HIST_PARENT";
        let secret = crate::MessageSecret::from_bytes([0x44u8; 32]);
        let history_sync = {
            let mut proto_value = wa::HistorySync::default();
            proto_value.sync_type = wa::history_sync::HistorySyncType::INITIAL_BOOTSTRAP;
            proto_value.conversations = vec![{
                let mut proto_value = wa::Conversation::default();
                proto_value.id = chat.into();
                proto_value.messages = vec![{
                    let mut proto_value = wa::HistorySyncMsg::default();
                    proto_value.message = waproto::protobuf::MessageField::some({
                        let mut proto_value = wa::WebMessageInfo::default();
                        proto_value.key = waproto::protobuf::MessageField::some({
                            let mut proto_value = wa::MessageKey::default();
                            proto_value.remote_jid = Some(chat.to_string());
                            proto_value.from_me = Some(false);
                            proto_value.id = Some(parent_id.to_string());
                            proto_value.participant = None;
                            proto_value
                        });
                        proto_value.message = waproto::protobuf::MessageField::some({
                            let mut proto_value = wa::Message::default();
                            proto_value.conversation = Some("historical".to_string());
                            proto_value
                        });
                        proto_value.message_secret = Some(secret.as_slice().to_vec());
                        proto_value
                    });
                    proto_value.msg_order_id = Some(1);
                    proto_value
                }];
                proto_value
            }];
            proto_value
        };
        let compressed = compress_history_sync(&history_sync);
        let notification = {
            let mut proto_addition = HistorySyncNotification::default();
            proto_addition.file_length = Some(compressed.len() as u64);
            proto_addition.sync_type = Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP);
            proto_addition.initial_hist_bootstrap_inline_payload = Some(compressed);
            proto_addition
        };

        client
            .process_history_sync_task("HIST_SYNC_SECRET".to_string(), notification.into())
            .await;

        let got = client
            .persistence_manager
            .backend()
            .get_msg_secret(chat, chat, parent_id)
            .await
            .unwrap();
        assert_eq!(got, Some(secret));
    }

    #[tokio::test]
    async fn process_history_sync_task_learns_lid_mappings() {
        let client = crate::test_utils::create_test_client_with_name("history_lid_mappings").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);

        let history_sync = {
            let mut proto_value = wa::HistorySync::default();
            proto_value.sync_type = wa::history_sync::HistorySyncType::INITIAL_BOOTSTRAP;
            proto_value.phone_number_to_lid_mappings = vec![{
                let mut proto_value = wa::PhoneNumberToLIDMapping::default();
                proto_value.pn_jid = Some("5511777776666@s.whatsapp.net".to_string());
                proto_value.lid_jid = Some("111222333444555@lid".to_string());
                proto_value
            }];
            proto_value
        };
        let compressed = compress_history_sync(&history_sync);
        let notification = {
            let mut proto_addition = HistorySyncNotification::default();
            proto_addition.file_length = Some(compressed.len() as u64);
            proto_addition.sync_type = Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP);
            proto_addition.initial_hist_bootstrap_inline_payload = Some(compressed);
            proto_addition
        };

        client
            .process_history_sync_task("HIST_SYNC_LID".to_string(), notification.into())
            .await;

        assert_eq!(
            client
                .lid_pn_cache
                .get_current_lid("5511777776666")
                .await
                .as_deref(),
            Some("111222333444555"),
            "history-sync mapping must be learned into the LID-PN cache"
        );
    }

    #[tokio::test]
    async fn process_history_sync_task_dispatches_compressed_lazy_event() {
        let client = crate::test_utils::create_test_client_with_name("history_lazy_event").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);

        let chat = "5511777776666@s.whatsapp.net";
        let history_sync = {
            let mut proto_value = wa::HistorySync::default();
            proto_value.sync_type = wa::history_sync::HistorySyncType::INITIAL_BOOTSTRAP;
            proto_value.conversations = vec![{
                let mut proto_value = wa::Conversation::default();
                proto_value.id = chat.into();
                proto_value
            }];
            proto_value
        };
        let raw_len = history_sync.encode_to_vec().len();
        let compressed = compress_history_sync(&history_sync);
        let compressed_copy = compressed.clone();
        let notification = {
            let mut proto_addition = HistorySyncNotification::default();
            proto_addition.file_length = Some(compressed.len() as u64);
            proto_addition.sync_type = Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP);
            proto_addition.initial_hist_bootstrap_inline_payload = Some(compressed);
            proto_addition
        };

        // Register a handler BEFORE the task so retain_blob is true.
        let (handler, event_rx) = wacore::types::events::ChannelEventHandler::new();
        client.core.event_bus.subscribe_handler(handler).detach();

        client
            .process_history_sync_task("HIST_LAZY_EVENT".to_string(), notification.into())
            .await;

        let event = event_rx.try_recv().expect("HistorySync event dispatched");
        let Event::HistorySync(lazy) = &*event else {
            panic!("expected HistorySync event, got {event:?}");
        };

        // The event carries the original compressed payload plus the exact
        // inflated size, and every consumption path works.
        assert_eq!(lazy.compressed_bytes().as_ref(), &compressed_copy[..]);
        assert_eq!(lazy.decompressed_size(), raw_len);
        let decoded = lazy.get().expect("decodes");
        assert_eq!(decoded.conversations[0].id, chat);
        let mut stream = lazy.stream();
        assert_eq!(
            stream.next_conversation().unwrap().unwrap().id,
            chat,
            "stream still works after get()"
        );
    }

    #[tokio::test]
    async fn process_history_sync_task_stores_bot_dm_secret_alias() {
        let client =
            crate::test_utils::create_test_client_with_name("history_bot_msg_secret").await;
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetLid(Some(
                "999888777666555:0@lid".parse().unwrap(),
            )))
            .await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);

        let chat = "867051314767696@bot";
        let parent_id = "HIST_BOT_PARENT";
        let secret = crate::MessageSecret::from_bytes([0x61u8; 32]);
        let history_sync = {
            let mut proto_value = wa::HistorySync::default();
            proto_value.sync_type = wa::history_sync::HistorySyncType::INITIAL_BOOTSTRAP;
            proto_value.conversations = vec![{
                let mut proto_value = wa::Conversation::default();
                proto_value.id = chat.into();
                proto_value.messages = vec![{
                    let mut proto_value = wa::HistorySyncMsg::default();
                    proto_value.message = waproto::protobuf::MessageField::some({
                        let mut proto_value = wa::WebMessageInfo::default();
                        proto_value.key = waproto::protobuf::MessageField::some({
                            let mut proto_value = wa::MessageKey::default();
                            proto_value.remote_jid = Some(chat.to_string());
                            proto_value.from_me = Some(false);
                            proto_value.id = Some(parent_id.to_string());
                            proto_value.participant = None;
                            proto_value
                        });
                        proto_value.message = waproto::protobuf::MessageField::some({
                            let mut proto_value = wa::Message::default();
                            proto_value.conversation = Some("bot historical".to_string());
                            proto_value
                        });
                        proto_value.message_secret = Some(secret.as_slice().to_vec());
                        proto_value
                    });
                    proto_value.msg_order_id = Some(1);
                    proto_value
                }];
                proto_value
            }];
            proto_value
        };
        let compressed = compress_history_sync(&history_sync);
        let notification = {
            let mut proto_addition = HistorySyncNotification::default();
            proto_addition.file_length = Some(compressed.len() as u64);
            proto_addition.sync_type = Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP);
            proto_addition.initial_hist_bootstrap_inline_payload = Some(compressed);
            proto_addition
        };

        client
            .process_history_sync_task("HIST_SYNC_BOT_SECRET".to_string(), notification.into())
            .await;

        let backend = client.persistence_manager.backend();
        let primary = backend.get_msg_secret(chat, chat, parent_id).await.unwrap();
        let alias = backend
            .get_msg_secret(chat, "999888777666555@lid", parent_id)
            .await
            .unwrap();

        assert_eq!(primary, Some(secret));
        assert_eq!(alias, Some(secret));
    }

    /// One inbound history message in `chat`, stamped at `ts_secs`, optionally a
    /// poll-creation message, carrying `secret`.
    fn history_msg(
        chat: &str,
        msg_id: &str,
        secret: &[u8],
        ts_secs: u64,
        is_poll: bool,
    ) -> wa::HistorySyncMsg {
        let message = if is_poll {
            {
                let mut proto_value = wa::Message::default();
                proto_value.poll_creation_message = waproto::protobuf::MessageField::some(
                    wa::message::PollCreationMessage::default(),
                );
                proto_value
            }
        } else {
            {
                let mut proto_value = wa::Message::default();
                proto_value.conversation = Some("historical".to_string());
                proto_value
            }
        };
        {
            let mut proto_value = wa::HistorySyncMsg::default();
            proto_value.message = waproto::protobuf::MessageField::some({
                let mut proto_value = wa::WebMessageInfo::default();
                proto_value.key = waproto::protobuf::MessageField::some({
                    let mut proto_value = wa::MessageKey::default();
                    proto_value.remote_jid = Some(chat.to_string());
                    proto_value.from_me = Some(false);
                    proto_value.id = Some(msg_id.to_string());
                    proto_value.participant = None;
                    proto_value
                });
                proto_value.message = waproto::protobuf::MessageField::some(message);
                proto_value.message_secret = Some(secret.to_vec());
                proto_value.message_timestamp = Some(ts_secs);
                proto_value
            });
            proto_value.msg_order_id = Some(1);
            proto_value
        }
    }

    fn history_notification(
        chat: &str,
        messages: Vec<wa::HistorySyncMsg>,
    ) -> HistorySyncNotification {
        let history_sync = {
            let mut proto_value = wa::HistorySync::default();
            proto_value.sync_type = wa::history_sync::HistorySyncType::INITIAL_BOOTSTRAP;
            proto_value.conversations = vec![{
                let mut proto_addition = wa::Conversation::default();
                proto_addition.id = chat.into();
                proto_addition.messages = messages;
                proto_addition
            }];
            proto_value
        };
        let compressed = compress_history_sync(&history_sync);
        {
            let mut proto_addition = HistorySyncNotification::default();
            proto_addition.file_length = Some(compressed.len() as u64);
            proto_addition.sync_type = Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP);
            proto_addition.initial_hist_bootstrap_inline_payload = Some(compressed);
            proto_addition
        }
    }

    async fn seeded_client(name: &str, policy: MsgSecretPolicy) -> Arc<Client> {
        let cfg = crate::cache_config::CacheConfig {
            msg_secret_policy: policy,
            ..Default::default()
        };
        let client = crate::test_utils::create_test_client_with_config(
            name,
            Arc::new(crate::test_utils::MockHttpClient),
            cfg,
        )
        .await;
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                "5511000000001:0@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        client
    }

    #[tokio::test]
    async fn history_seed_managed_drops_old_text_keeps_recent() {
        use crate::cache_config::MsgSecretPolicy;
        let client = seeded_client("seed_managed_text", MsgSecretPolicy::Managed).await;
        let chat = "5511777776666@s.whatsapp.net";
        let now = wacore::time::now_secs() as u64;
        let old_ts = now - 60 * 86_400; // past the 30d text horizon
        let recent_ts = now - 86_400; // within it

        let notification = history_notification(
            chat,
            vec![
                history_msg(chat, "OLD_TEXT", &[0x11u8; 32], old_ts, false),
                history_msg(chat, "RECENT_TEXT", &[0x22u8; 32], recent_ts, false),
            ],
        );
        client
            .process_history_sync_task("S1".to_string(), notification.into())
            .await;

        let backend = client.persistence_manager.backend();
        assert_eq!(
            backend
                .get_msg_secret(chat, chat, "OLD_TEXT")
                .await
                .unwrap(),
            None,
            "a text secret past its 30d horizon must not be seeded"
        );
        assert_eq!(
            backend
                .get_msg_secret(chat, chat, "RECENT_TEXT")
                .await
                .unwrap(),
            Some(crate::MessageSecret::from_bytes([0x22u8; 32])),
            "a recent text secret must be seeded"
        );
    }

    #[tokio::test]
    async fn history_seed_managed_keeps_old_poll_within_90d() {
        use crate::cache_config::MsgSecretPolicy;
        let client = seeded_client("seed_managed_poll", MsgSecretPolicy::Managed).await;
        let chat = "5511777776666@s.whatsapp.net";
        let now = wacore::time::now_secs() as u64;
        let ts = now - 60 * 86_400; // past 30d text but within 90d poll/event

        let notification = history_notification(
            chat,
            vec![history_msg(chat, "OLD_POLL", &[0x33u8; 32], ts, true)],
        );
        client
            .process_history_sync_task("S2".to_string(), notification.into())
            .await;

        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_msg_secret(chat, chat, "OLD_POLL")
                .await
                .unwrap(),
            Some(crate::MessageSecret::from_bytes([0x33u8; 32])),
            "a poll parent within the 90d horizon must be seeded even past 30d"
        );
    }

    #[tokio::test]
    async fn history_seed_full_keeps_old_text() {
        use crate::cache_config::MsgSecretPolicy;
        let client = seeded_client("seed_full", MsgSecretPolicy::Full).await;
        let chat = "5511777776666@s.whatsapp.net";
        let now = wacore::time::now_secs() as u64;
        let old_ts = now - 365 * 86_400; // a year old

        let notification = history_notification(
            chat,
            vec![history_msg(chat, "ANCIENT", &[0x44u8; 32], old_ts, false)],
        );
        client
            .process_history_sync_task("S3".to_string(), notification.into())
            .await;

        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_msg_secret(chat, chat, "ANCIENT")
                .await
                .unwrap(),
            Some(crate::MessageSecret::from_bytes([0x44u8; 32])),
            "Full seeds everything regardless of age"
        );
    }

    #[tokio::test]
    async fn history_seed_disabled_stores_nothing() {
        use crate::cache_config::MsgSecretPolicy;
        let client = seeded_client("seed_disabled", MsgSecretPolicy::Disabled).await;
        let chat = "5511777776666@s.whatsapp.net";
        let now = wacore::time::now_secs() as u64;

        let notification = history_notification(
            chat,
            vec![history_msg(chat, "ANY", &[0x55u8; 32], now - 60, false)],
        );
        client
            .process_history_sync_task("S4".to_string(), notification.into())
            .await;

        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_msg_secret(chat, chat, "ANY")
                .await
                .unwrap(),
            None,
            "Disabled persists nothing"
        );
    }

    #[tokio::test]
    async fn history_seed_managed_stamps_expires_at_from_message_time() {
        use crate::cache_config::MsgSecretPolicy;
        let client = seeded_client("seed_expires", MsgSecretPolicy::Managed).await;
        let chat = "5511777776666@s.whatsapp.net";
        let now = wacore::time::now_secs();
        let msg_ts = (now - 86_400) as u64; // 1 day old text → expires at msg_ts + 30d

        let notification = history_notification(
            chat,
            vec![history_msg(chat, "RECENT", &[0x66u8; 32], msg_ts, false)],
        );
        client
            .process_history_sync_task("S5".to_string(), notification.into())
            .await;

        let backend = client.persistence_manager.backend();
        // Deadline is msg_ts + 30d ≈ now + 29d: a prune at "now" keeps it.
        backend.delete_expired_msg_secrets(now).await.unwrap();
        assert!(
            backend
                .get_msg_secret(chat, chat, "RECENT")
                .await
                .unwrap()
                .is_some(),
            "row must survive a prune before its deadline"
        );
        // A prune past msg_ts + 30d removes it, proving the deadline tracks
        // message time, not seed time.
        let removed = backend
            .delete_expired_msg_secrets(now + 31 * 86_400)
            .await
            .unwrap();
        assert_eq!(removed, 1);
        assert!(
            backend
                .get_msg_secret(chat, chat, "RECENT")
                .await
                .unwrap()
                .is_none(),
            "row must be pruned once its message-time deadline passes"
        );
    }

    #[tokio::test]
    async fn history_seed_skipped_when_flag_disabled() {
        use crate::cache_config::{CacheConfig, MsgSecretPolicy};
        let cfg = CacheConfig {
            msg_secret_policy: MsgSecretPolicy::Managed,
            seed_msg_secrets_from_history: false,
            ..Default::default()
        };
        let client = crate::test_utils::create_test_client_with_config(
            "seed_flag_off",
            Arc::new(crate::test_utils::MockHttpClient),
            cfg,
        )
        .await;
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                "5511000000001:0@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);

        let chat = "5511777776666@s.whatsapp.net";
        let now = wacore::time::now_secs() as u64;
        let notification = history_notification(
            chat,
            vec![history_msg(chat, "RECENT", &[0x77u8; 32], now - 60, false)],
        );
        client
            .process_history_sync_task("S6".to_string(), notification.into())
            .await;

        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_msg_secret(chat, chat, "RECENT")
                .await
                .unwrap(),
            None,
            "seed flag off must skip history seeding even under Managed"
        );
    }

    /// A group message in `chat` from `participant`, optionally carrying
    /// botMetadata (a bot invocation), with `secret`.
    fn group_history_msg(
        chat: &str,
        participant: &str,
        msg_id: &str,
        secret: &[u8],
        ts_secs: u64,
        bot_prompt: bool,
    ) -> wa::HistorySyncMsg {
        let message_context_info = bot_prompt.then(|| {
            let mut proto_value = wa::MessageContextInfo::default();
            proto_value.bot_metadata = waproto::protobuf::MessageField::some({
                let mut proto_value = wa::BotMetadata::default();
                proto_value.persona_id = Some("867051314767696".into());
                proto_value
            });
            proto_value
        });
        {
            let mut proto_value = wa::HistorySyncMsg::default();
            proto_value.message = waproto::protobuf::MessageField::some({
                let mut proto_value = wa::WebMessageInfo::default();
                proto_value.key = waproto::protobuf::MessageField::some({
                    let mut proto_value = wa::MessageKey::default();
                    proto_value.remote_jid = Some(chat.to_string());
                    proto_value.from_me = Some(false);
                    proto_value.id = Some(msg_id.to_string());
                    proto_value.participant = Some(participant.to_string());
                    proto_value
                });
                proto_value.message = waproto::protobuf::MessageField::some({
                    let mut proto_value = wa::Message::default();
                    proto_value.extended_text_message = waproto::protobuf::MessageField::some({
                        let mut proto_value = wa::message::ExtendedTextMessage::default();
                        proto_value.text = Some("hi".into());
                        proto_value
                    });
                    proto_value.message_context_info = message_context_info.into();
                    proto_value
                });
                proto_value.message_secret = Some(secret.to_vec());
                proto_value.message_timestamp = Some(ts_secs);
                proto_value
            });
            proto_value.msg_order_id = Some(1);
            proto_value
        }
    }

    #[tokio::test]
    async fn history_seed_botonly_keeps_group_bot_prompt_skips_plain() {
        use crate::cache_config::MsgSecretPolicy;
        let client = seeded_client("seed_botonly_bot", MsgSecretPolicy::BotOnly).await;
        let group = "120363021033254949@g.us";
        let participant = "5511888887777@s.whatsapp.net";
        let now = wacore::time::now_secs() as u64;

        let notification = history_notification(
            group,
            vec![
                group_history_msg(
                    group,
                    participant,
                    "BOT_PROMPT",
                    &[0x88u8; 32],
                    now - 60,
                    true,
                ),
                group_history_msg(
                    group,
                    participant,
                    "PLAIN_GRP",
                    &[0x99u8; 32],
                    now - 60,
                    false,
                ),
            ],
        );
        client
            .process_history_sync_task("SB".to_string(), notification.into())
            .await;

        let backend = client.persistence_manager.backend();
        assert_eq!(
            backend
                .get_msg_secret(group, participant, "BOT_PROMPT")
                .await
                .unwrap(),
            Some(crate::MessageSecret::from_bytes([0x88u8; 32])),
            "BotOnly must seed a group bot prompt (botMetadata = bot context)"
        );
        assert_eq!(
            backend
                .get_msg_secret(group, participant, "PLAIN_GRP")
                .await
                .unwrap(),
            None,
            "BotOnly must skip a plain group message"
        );
    }

    /// The seed collector reuses the previous message's resolved sender when
    /// the raw participant field repeats. A roster that alternates must still
    /// file every secret under its own sender — a cache that outlived the
    /// switch would file the next participant's messages under the previous
    /// one, and the add-on decrypt would look them up under a sender that
    /// never sent them.
    #[tokio::test]
    async fn history_seed_group_alternating_participants_keep_own_senders() {
        use crate::cache_config::MsgSecretPolicy;
        let client = seeded_client("seed_group_alt", MsgSecretPolicy::Full).await;
        let group = "120363021033254949@g.us";
        let alice = "5511888887777@s.whatsapp.net";
        let bob = "5511999996666@s.whatsapp.net";
        let now = wacore::time::now_secs() as u64;

        let notification = history_notification(
            group,
            vec![
                group_history_msg(group, alice, "A1", &[0x11u8; 32], now - 60, false),
                group_history_msg(group, alice, "A2", &[0x12u8; 32], now - 59, false),
                group_history_msg(group, bob, "B1", &[0x21u8; 32], now - 58, false),
                group_history_msg(group, bob, "B2", &[0x22u8; 32], now - 57, false),
                group_history_msg(group, alice, "A3", &[0x13u8; 32], now - 56, false),
            ],
        );
        client
            .process_history_sync_task("SG".to_string(), notification.into())
            .await;

        let backend = client.persistence_manager.backend();
        for (sender, msg_id, secret) in [
            (alice, "A1", 0x11u8),
            (alice, "A2", 0x12u8),
            (bob, "B1", 0x21u8),
            (bob, "B2", 0x22u8),
            (alice, "A3", 0x13u8),
        ] {
            assert_eq!(
                backend.get_msg_secret(group, sender, msg_id).await.unwrap(),
                Some(crate::MessageSecret::from_bytes([secret; 32])),
                "{msg_id} must be filed under its own participant"
            );
        }
        assert_eq!(
            backend.get_msg_secret(group, bob, "A1").await.unwrap(),
            None,
            "a sender switch must not leak the previous participant's rows"
        );
        assert_eq!(
            backend.get_msg_secret(group, alice, "B1").await.unwrap(),
            None,
            "a sender switch must not file the new participant under the old one"
        );
    }

    #[tokio::test]
    async fn history_sync_tctoken_replaces_byteless_placeholder() {
        let client = crate::test_utils::create_test_client_with_name("history_tctoken_ph").await;
        let backend = client.persistence_manager.backend();

        // Post-send issuance wrote a placeholder: no bytes, token_timestamp is a
        // recent sender epoch (newer than the real token minted earlier).
        backend
            .touch_tc_token_sender_timestamp("555000999", 2000)
            .await
            .unwrap();

        client
            .store_tc_token_candidate(TcTokenCandidate {
                id: "555000999@lid".into(),
                tc_token: smallvec::smallvec![0xAB, 0xCD],
                tc_token_timestamp: 1000,
                tc_token_sender_timestamp: None,
            })
            .await;

        let stored = backend.get_tc_token("555000999").await.unwrap().unwrap();
        assert_eq!(
            stored.token,
            wacore::types::byte_roles::TcToken::from_vec(vec![0xAB, 0xCD]),
            "history-sync token must replace the placeholder despite its older timestamp"
        );
        assert_eq!(stored.token_timestamp, 1000);
        assert_eq!(
            stored.sender_timestamp,
            Some(2000),
            "the placeholder's sender bucket must be preserved"
        );
    }

    #[tokio::test]
    async fn history_sync_tctoken_seeds_sender_bucket() {
        let client = crate::test_utils::create_test_client_with_name("history_tctoken_seed").await;
        let backend = client.persistence_manager.backend();

        // No prior local state — the candidate's own sender timestamp seeds it.
        client
            .store_tc_token_candidate(TcTokenCandidate {
                id: "555000998@lid".into(),
                tc_token: smallvec::smallvec![0x01],
                tc_token_timestamp: 1000,
                tc_token_sender_timestamp: Some(1500),
            })
            .await;

        let stored = backend.get_tc_token("555000998").await.unwrap().unwrap();
        assert_eq!(
            stored.token,
            wacore::types::byte_roles::TcToken::from_vec(vec![0x01])
        );
        assert_eq!(stored.sender_timestamp, Some(1500));
    }

    #[tokio::test]
    async fn history_secret_store_noop_paths_report_success() {
        use crate::cache_config::MsgSecretPolicy;
        let client = seeded_client("seed_noop_success", MsgSecretPolicy::Full).await;
        let enabled = HistorySecretSeedConfig {
            enabled: true,
            policy: MsgSecretPolicy::Full,
            retention: MsgSecretRetention::default(),
            now: 0,
        };
        assert!(
            client
                .store_history_sync_msg_secret_entries(Vec::new(), enabled)
                .await,
            "an empty seed batch writes nothing and succeeds"
        );
        let entry = MsgSecretEntry {
            chat: "5511777776666@s.whatsapp.net".into(),
            sender: "5511777776666@s.whatsapp.net".into(),
            msg_id: "M".into(),
            secret: crate::MessageSecret::from_bytes([0x44; 32]),
            expires_at: 0,
            message_ts: 0,
        };
        let seed_disabled = HistorySecretSeedConfig {
            enabled: false,
            ..enabled
        };
        assert!(
            client
                .store_history_sync_msg_secret_entries(vec![entry.clone()], seed_disabled)
                .await,
            "the opt-out seed path writes nothing and succeeds"
        );
        let policy_disabled = HistorySecretSeedConfig {
            enabled: true,
            policy: MsgSecretPolicy::Disabled,
            ..enabled
        };
        assert!(
            client
                .store_history_sync_msg_secret_entries(vec![entry], policy_disabled)
                .await,
            "a non-persisting policy writes nothing and succeeds"
        );
    }

    #[tokio::test]
    async fn tc_candidate_with_unparseable_id_does_not_block_completion() {
        let client =
            crate::test_utils::create_test_client_with_name("history_tctoken_bad_id").await;
        assert!(
            client
                .store_tc_token_candidate(TcTokenCandidate {
                    id: "not a jid".into(),
                    tc_token: smallvec::smallvec![0x01],
                    tc_token_timestamp: 1000,
                    tc_token_sender_timestamp: None,
                })
                .await,
            "an ignored candidate must not make the copy look incomplete"
        );
    }
}

#[cfg(all(
    test,
    target_pointer_width = "64",
    not(target_arch = "wasm32"),
    not(any(feature = "tracing", feature = "client-lifecycle"))
))]
#[test]
fn history_future_stays_within_baseline_budget() {
    fn bytes<F>(
        _: impl FnOnce(
            &'static Arc<Client>,
            String,
            DetachedHistorySyncNotification,
            &'static mut crate::sync_task::HistorySyncTaskTracker,
            Option<&'static HistorySyncKey>,
        ) -> F,
    ) -> usize {
        size_of::<F>()
    }
    let bytes = bytes(Client::process_history_sync_task_inner);
    assert!(bytes <= 3656, "history future grew to {bytes} bytes");
}
