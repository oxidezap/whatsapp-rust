//! Inbound commit batcher: accumulates decrypted messages during the offline
//! drain and commits them per batch — pending-inbound buffer, Signal-cache
//! flush, durability hook, event dispatch and acks all amortize over the
//! batch. Mirrors WA Web's `MessageProcessorCache` (`createSnapshot`: bulk
//! message-table write → bulk signal-store commit → aggregate receipts), with
//! the same flush triggers: batch size, timeout, and end-of-drain.
//!
//! Live messages bypass accumulation and commit as a batch of one, which is
//! also WA Web behavior (the same pipeline with an immediate flush).

use super::raw_pending::{MAX_PENDING_BYTES, Occurrence, PendingDelivery, PendingJournal};
use super::*;
use crate::flush_scope::DrainOutcome;
use portable_atomic::AtomicU64;
use std::sync::atomic::Ordering;
use wacore::store::traits::{
    PendingInboundKey, PendingInboundLease, PendingInboundMutation, PendingInboundPayload,
    PendingInboundRevision,
};
use wacore::types::events::{BatchOrigin, InboundMessage, MessageBatch};

/// WA Web `web_message_processing_cache_size` (400) — the snapshot flush
/// granularity, distinct from the 200-msg offline *pull* size.
const MAX_BATCH_MESSAGES: usize = 400;
/// Byte cap so a media-heavy backlog cannot hold multi-MB protos in memory
/// (WA Web caps by count only; we are stricter).
const MAX_BATCH_BYTES: usize = 4 * 1024 * 1024;
/// Safety-net so a slow trickle still commits durably instead of waiting for
/// the size cap or end-of-drain. Deliberately stricter than WA Web (whose cache
/// timeout defaults to 0) because our durability hook must not lag.
const FLUSH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

thread_local! {
    // Poll-scoped rather than task/executor-specific: a hook may resume on a
    // different worker, and unrelated tasks must not inherit its restriction.
    static INBOUND_HOOK_CLIENT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[derive(thiserror::Error)]
pub(super) enum PendingInboundError {
    #[error("{0}")]
    Store(#[from] wacore::store::error::StoreError),
    #[error("{0}")]
    Journal(#[from] raw_pending::RawPendingError),
    #[error("{0}")]
    LiveRetention(#[from] live_retention::LiveRetentionError),
    #[error("pending occurrence revision conflict")]
    RevisionConflict,
    #[error("pending cleanup worker stopped")]
    CleanupWorkerStopped,
    #[error("pending occurrence cleanup revision conflict")]
    CleanupRevisionConflict,
    #[error("retained producer has not recovered before decrypt")]
    RetainedProducerUnrecovered,
    #[error("predecessor hook has not recovered before decrypt")]
    PredecessorUnrecovered,
    #[error("pending predecessor requires recovery before decrypt")]
    PredecessorRequiresRecovery,
}

impl std::fmt::Debug for PendingInboundError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl Client {
    pub(crate) fn ensure_signal_maintenance_context(
        &self,
    ) -> Result<(), crate::client::SignalMaintenanceError> {
        if INBOUND_HOOK_CLIENT.get() == Some(std::ptr::from_ref(self) as usize) {
            return Err(crate::client::SignalMaintenanceError::InInboundDurabilityHook);
        }
        Ok(())
    }
}

/// Poll one future under the same hook marker the commit path installs.
#[cfg(test)]
pub(crate) async fn poll_as_inbound_durability_hook_for_tests<F>(
    client: &Client,
    future: F,
) -> F::Output
where
    F: Future,
{
    let mut future = std::pin::pin!(future);
    std::future::poll_fn(|cx| {
        let previous = INBOUND_HOOK_CLIENT.replace(Some(std::ptr::from_ref(client) as usize));
        let _restore = scopeguard::guard(previous, |previous| INBOUND_HOOK_CLIENT.set(previous));
        future.as_mut().poll(cx)
    })
    .await
}

/// Batch entries plus the failed-publication queue, behind one pointer
/// that stays `None` while both are empty: an idle batcher retains no
/// collection headers for work it is not holding.
#[derive(Default)]
struct BatchStorage {
    entries: Vec<PendingDelivery>,
    /// No-journal publications the mailbox dropped or timed out on,
    /// retained so a duplicate redelivery replays the plaintext instead
    /// of acking a message no consumer saw.
    failed: std::collections::VecDeque<PendingDelivery>,
}

#[derive(Default)]
struct BatchState {
    storage: Option<Box<BatchStorage>>,
    /// A dropped request must not outlive the reconnect that discarded it.
    commit_ticket: Option<InboundCommitTicket>,
    /// Carrier bytes plus encoded projection estimates, for the flush cap.
    /// This is not an allocator measurement of decoded protobuf graphs.
    bytes: usize,
    timer_armed: bool,
}

impl BatchState {
    fn storage_mut(&mut self) -> &mut BatchStorage {
        self.storage.get_or_insert_with(Default::default)
    }

    fn entries_len(&self) -> usize {
        self.storage
            .as_ref()
            .map_or(0, |storage| storage.entries.len())
    }

    /// Hand the storage box back once nothing is retained in either
    /// queue. It drops under the state lock, as the failed queue already
    /// did when it emptied.
    fn release_storage_if_idle(&mut self) {
        if self
            .storage
            .as_ref()
            .is_some_and(|storage| storage.entries.is_empty() && storage.failed.is_empty())
        {
            self.storage = None;
        }
    }
}

#[derive(Clone)]
enum PendingDeliveries<'a> {
    Single(&'a PendingDelivery),
    Shared(Arc<[PendingDelivery]>),
}

impl std::ops::Deref for PendingDeliveries<'_> {
    type Target = [PendingDelivery];

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Single(item) => std::slice::from_ref(*item),
            Self::Shared(items) => items,
        }
    }
}

impl PendingDeliveries<'_> {
    fn share(&self) -> Arc<[PendingDelivery]> {
        match self {
            Self::Single(item) => Arc::from(std::slice::from_ref(*item)),
            Self::Shared(items) => Arc::clone(items),
        }
    }
}

struct PendingInboundBatch {
    entries: Vec<PendingDelivery>,
    commit_ticket: Option<InboundCommitTicket>,
}

impl PendingInboundBatch {
    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn mark_dropped(self) -> Vec<PendingDelivery> {
        if let Some(ticket) = self.commit_ticket {
            ticket.mark_dropped();
        }
        for entry in &self.entries {
            if entry.receipt_pending
                && let Some(scope) = &entry.receipt
            {
                scope.delivery_dropped();
            }
        }
        self.entries
    }
}

#[derive(Default)]
struct PendingEncodeArena {
    bytes: std::sync::Mutex<Vec<u8>>,
    release_requested: std::sync::atomic::AtomicBool,
}
impl PendingEncodeArena {
    fn borrow(&self) -> PendingEncodeArenaGuard<'_> {
        PendingEncodeArenaGuard {
            arena: self,
            guard: Some(
                self.bytes
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner()),
            ),
        }
    }
    fn try_buffer(&self) -> Option<std::sync::MutexGuard<'_, Vec<u8>>> {
        match self.bytes.try_lock() {
            Ok(guard) => Some(guard),
            Err(std::sync::TryLockError::Poisoned(poison)) => Some(poison.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }
    #[inline(never)]
    fn release_if_idle(&self) {
        if self.release_requested.load(Ordering::Acquire)
            && let Some(mut bytes) = self.try_buffer()
        {
            *bytes = Vec::new();
        }
    }
}
struct PendingEncodeArenaGuard<'a> {
    arena: &'a PendingEncodeArena,
    guard: Option<std::sync::MutexGuard<'a, Vec<u8>>>,
}
impl std::ops::Deref for PendingEncodeArenaGuard<'_> {
    type Target = Vec<u8>;
    fn deref(&self) -> &Self::Target {
        self.guard.as_deref().expect("encode arena guard is held")
    }
}
impl std::ops::DerefMut for PendingEncodeArenaGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.guard
            .as_deref_mut()
            .expect("encode arena guard is held")
    }
}
impl Drop for PendingEncodeArenaGuard<'_> {
    fn drop(&mut self) {
        // Unlock before observing the release request: either the transition
        // clears an idle arena, or this last borrower completes its request.
        drop(self.guard.take());
        self.arena.release_if_idle();
    }
}
pub(crate) struct PendingStorage {
    arena: Arc<PendingEncodeArena>,
}
impl PendingStorage {
    fn arena(&self) -> PendingEncodeArenaGuard<'_> {
        self.arena.borrow()
    }
}

pub(crate) struct InboundCommitBatcher {
    state: std::sync::Mutex<BatchState>,
    #[cfg(test)]
    pub(crate) publication_reached: std::sync::atomic::AtomicBool,
    /// Whether inbound commits accumulate here (offline drain) or commit
    /// immediately (live). Flipped off ONLY by the end-of-drain flush while it
    /// holds the single processing permit, so no stanza can straddle the
    /// transition: gating on `offline_sync_completed` (which flips outside the
    /// permit) would let an in-flight stanza persist Signal state for an
    /// uncommitted batch entry, and let queued drain stanzas commit as Live
    /// ahead of the accumulated batch.
    active: std::sync::atomic::AtomicBool,
    /// Set when the end-of-drain flush could not commit its tail: the guard
    /// restored the entries, and switching to live mode anyway would let the
    /// per-stanza full-cache Signal flush persist their ratchet advances with
    /// no durable rows — redelivery would then be acked as duplicates. The
    /// batcher stays in drain mode instead (entries keep batching, the flush
    /// timer retries the commit) and the next durable flush completes the
    /// deferred transition.
    pending_live: std::sync::atomic::AtomicBool,
    /// Bumped on every take; a timer that observes a stale epoch stands down.
    epoch: AtomicU64,
    /// Test-only injection: fail the next drain commits before their durable
    /// point, exercising the ReinsertGuard/deferred-transition paths (no
    /// backend failure can be injected through the real store).
    #[cfg(test)]
    pub(crate) fail_commits: std::sync::atomic::AtomicBool,
    /// Test-only injection: fail drain Signal flushes AFTER the durable row
    /// write, exercising the rows-stored-but-unflushed retry path.
    #[cfg(test)]
    pub(crate) fail_flushes: std::sync::atomic::AtomicBool,
    /// Reusable encode arena for drain commits, which the processing permit
    /// already serializes — so this lock is never contended there. Live
    /// commits use a local buffer instead: sharing it would serialize
    /// concurrent live-path hook calls that could previously overlap. Release
    /// this buffer when the drain finishes; live traffic cannot reuse it.
    pending_storage: Arc<async_lock::Mutex<PendingStorage>>,
    // Scratch bytes have their own lock: a completed backend reply can leave
    // its mutation lease alive briefly, after encoding has already finished.
    encode_arena: Arc<PendingEncodeArena>,
    pub(super) live_retention: live_retention::LiveRetention,
}

impl Default for InboundCommitBatcher {
    fn default() -> Self {
        let encode_arena = Arc::new(PendingEncodeArena::default());
        Self {
            state: std::sync::Mutex::new(BatchState::default()),
            #[cfg(test)]
            publication_reached: std::sync::atomic::AtomicBool::new(false),
            active: std::sync::atomic::AtomicBool::new(true),
            pending_live: std::sync::atomic::AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            pending_storage: Arc::new(async_lock::Mutex::new(PendingStorage {
                arena: Arc::clone(&encode_arena),
            })),
            encode_arena,
            live_retention: Default::default(),
            #[cfg(test)]
            fail_commits: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            fail_flushes: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl InboundCommitBatcher {
    #[cfg(test)]
    pub(crate) fn storage_layout_delta() -> isize {
        (size_of::<Arc<async_lock::Mutex<PendingStorage>>>()
            + size_of::<Arc<PendingEncodeArena>>()
            + size_of::<Option<Box<BatchStorage>>>()
            + size_of::<live_retention::LiveRetention>()) as isize
            - size_of::<async_lock::Mutex<Vec<u8>>>() as isize
            - size_of::<Vec<PendingDelivery>>() as isize
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BatchState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poison) => poison.into_inner(),
        }
    }

    /// Take the accumulated batch, invalidating any armed timer.
    fn take(&self) -> PendingInboundBatch {
        let mut state = self.lock();
        self.epoch.fetch_add(1, Ordering::AcqRel);
        state.bytes = 0;
        state.timer_armed = false;
        let entries = state
            .storage
            .as_mut()
            .map(|storage| std::mem::take(&mut storage.entries))
            .unwrap_or_default();
        state.release_storage_if_idle();
        PendingInboundBatch {
            entries,
            commit_ticket: state.commit_ticket.take(),
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// Whether uncommitted entries are still accumulated. Teardown uses this
    /// to decide if flushing the Signal cache is safe: persisting ratchet
    /// advances for entries about to be dropped would turn their redelivery
    /// into an unrecoverable duplicate.
    pub(crate) fn has_entries(&self) -> bool {
        self.lock().entries_len() > 0
    }

    pub(super) fn retain_failed_publication(&self, entries: &[PendingDelivery]) {
        if entries.is_empty() {
            return;
        }
        let mut state = self.lock();
        {
            let failed = &mut state.storage_mut().failed;
            // Whole batches only: evicting part of a multipart stanza would
            // replay a prefix as if it were the message.
            let fresh: Vec<_> = entries
                .iter()
                .filter(|entry| {
                    !failed.iter().any(|kept| {
                        (kept.origin.is_some() && kept.origin == entry.origin)
                            || (Arc::ptr_eq(&kept.info, &entry.info)
                                && Arc::ptr_eq(&kept.message, &entry.message))
                    })
                })
                .cloned()
                .collect();
            if failed.len() + fresh.len() <= 2048 {
                failed.extend(fresh);
            }
        }
        state.release_storage_if_idle();
    }

    pub(super) fn take_failed_publication(&self, info: &MessageInfo) -> Vec<PendingDelivery> {
        let mut state = self.lock();
        let mut taken = Vec::new();
        if let Some(failed) = state.storage.as_mut().map(|storage| &mut storage.failed) {
            failed.retain(|entry| {
                if entry.info.id == info.id
                    && entry.info.source.chat == info.source.chat
                    && entry.info.source.sender == info.source.sender
                {
                    taken.push(entry.clone());
                    false
                } else {
                    true
                }
            });
        }
        state.release_storage_if_idle();
        taken
    }

    pub(super) fn clear_failed_publication(&self, entries: &[PendingDelivery]) {
        let mut state = self.lock();
        if let Some(failed) = state.storage.as_mut().map(|storage| &mut storage.failed) {
            failed.retain(|entry| {
                !entries.iter().any(|done| {
                    (entry.origin.is_some() && entry.origin == done.origin)
                        || (Arc::ptr_eq(&entry.info, &done.info)
                            && Arc::ptr_eq(&entry.message, &done.message))
                })
            });
        }
        state.release_storage_if_idle();
    }

    pub(super) fn clear_failed_delivered(&self, entries: &[PendingDelivery]) {
        let mut state = self.lock();
        if let Some(failed) = state.storage.as_mut().map(|storage| &mut storage.failed) {
            // Encodings are cached per entry: a batch retained before
            // publication is compared against its own copy here, and
            // re-encoding both payloads per pair is quadratic work
            // under the batch-state lock. Each payload encodes at most
            // once, and only after the cheap identity checks pass.
            let mut failed_encodings: Vec<Option<Vec<u8>>> = vec![None; failed.len()];
            for done in entries {
                let mut done_encoding: Option<Vec<u8>> = None;
                let matches: Vec<usize> = failed
                    .iter()
                    .enumerate()
                    .filter(|(index, entry)| {
                        entry.info.id == done.info.id
                            && entry.info.source.chat == done.info.source.chat
                            && entry.info.source.sender == done.info.source.sender
                            && (Arc::ptr_eq(&entry.message, &done.message)
                                || (waproto::codec::message_encoded_len(&entry.message)
                                    == waproto::codec::message_encoded_len(&done.message)
                                    && {
                                        let left =
                                            failed_encodings[*index].get_or_insert_with(|| {
                                                let mut buf = Vec::new();
                                                waproto::codec::message_encode_into(
                                                    &entry.message,
                                                    &mut buf,
                                                );
                                                buf
                                            });
                                        let right = done_encoding.get_or_insert_with(|| {
                                            let mut buf = Vec::new();
                                            waproto::codec::message_encode_into(
                                                &done.message,
                                                &mut buf,
                                            );
                                            buf
                                        });
                                        left == right
                                    }))
                    })
                    .map(|(index, _)| index)
                    .collect();
                if matches.len() == 1
                    && (failed[matches[0]].origin.map(|origin| origin.stanza)
                        != done.origin.map(|origin| origin.stanza)
                        || failed[matches[0]].origin.map(|origin| origin.position)
                            == done.origin.map(|origin| origin.position))
                {
                    failed.remove(matches[0]);
                    failed_encodings.remove(matches[0]);
                } else {
                    let remove: Vec<usize> = matches
                        .into_iter()
                        .filter(|&index| {
                            failed[index].origin.map(|origin| origin.position)
                                == done.origin.map(|origin| origin.position)
                        })
                        .collect();
                    for index in remove.into_iter().rev() {
                        failed.remove(index);
                        failed_encodings.remove(index);
                    }
                }
            }
        }
        state.release_storage_if_idle();
    }

    pub(super) fn take_failed_siblings(&self, entries: &[PendingDelivery]) -> Vec<PendingDelivery> {
        let mut state = self.lock();
        let Some(failed) = state.storage.as_mut().map(|storage| &mut storage.failed) else {
            return Vec::new();
        };
        let mut taken = Vec::new();
        let mut index = 0;
        while index < failed.len() {
            let sibling = entries.iter().any(|done| {
                failed[index].origin.is_some()
                    && done.origin.is_some()
                    && failed[index].origin.map(|origin| origin.stanza)
                        == done.origin.map(|origin| origin.stanza)
                    && failed[index].origin.map(|origin| origin.position)
                        != done.origin.map(|origin| origin.position)
            });
            if sibling {
                taken.push(failed.remove(index).expect("index in range"));
            } else {
                index += 1;
            }
        }
        state.release_storage_if_idle();
        taken
    }

    /// Entries waiting for commit and their encoded bytes, for
    /// `memory_report()`.
    ///
    /// This is the largest thing one client retains: a drain batch holds
    /// `MAX_BATCH_BYTES` of decoded protos, two orders of magnitude above every
    /// other collection in the report. The byte figure is the same
    /// `message_encoded_len` sum the flush threshold is compared against, so it
    /// is a proxy for the decoded footprint, not a measurement of it — the
    /// decoded `wa::Message` graph is larger than its wire form.
    ///
    /// Two exclusions, both deliberate:
    ///
    /// - **A batch inside its commit.** [`Self::take`] empties this state
    ///   before `commit_inbound_batch` awaits the backend, the Signal flush and
    ///   the durability hook, all of which still hold the messages. Counting
    ///   them would mean re-encoding the batch to price it on the commit path —
    ///   real work on the receive path to sharpen a report — so this reads
    ///   "waiting to be committed", not "resident". `has_entries` draws the
    ///   same line, for the same reason.
    /// - **The reusable encode arena.** Scratch capacity is reused between
    ///   drain batches and released on the live transition; it is separate
    ///   from the owned bytes and leases held by backend workers.
    pub(crate) fn pending_stats(&self) -> (usize, usize) {
        let state = self.lock();
        let storage = state.storage.as_ref();
        let failed = storage.map(|storage| &storage.failed);
        (
            state.entries_len() + failed.map_or(0, |failed| failed.len()),
            state.bytes
                + storage.map_or(0, |storage| {
                    size_of::<BatchStorage>()
                        + storage.entries.capacity() * size_of::<PendingDelivery>()
                })
                + failed.map_or(0, |failed| {
                    failed.capacity() * size_of::<PendingDelivery>()
                        + failed
                            .iter()
                            .map(PendingDelivery::retained_wire_bytes)
                            .sum::<usize>()
                }),
        )
    }

    /// Switch to immediate (live) commits. Only the end-of-drain flush (or a
    /// later flush completing a deferred transition) calls this, while
    /// holding the processing permit.
    fn deactivate(&self) {
        self.pending_live.store(false, Ordering::Release);
        self.active.store(false, Ordering::Release);
        // A backend reply may still own its mutation lease. Scratch uses an
        // independent lock, and a forced exit defers clearing until an active
        // encoder has copied its output and released the borrow.
        self.encode_arena
            .release_requested
            .store(true, Ordering::Release);
        self.encode_arena.release_if_idle();
    }

    #[cfg(feature = "bench-harness")]
    pub(crate) fn encode_arena_capacity(&self) -> Option<usize> {
        self.encode_arena.try_buffer().map(|arena| arena.capacity())
    }

    /// Record that the end-of-drain flush failed before its durable point;
    /// see the `pending_live` field docs.
    fn defer_live_transition(&self) {
        self.pending_live.store(true, Ordering::Release);
    }

    fn live_transition_pending(&self) -> bool {
        self.pending_live.load(Ordering::Acquire)
    }

    /// Last-resort drain exit for the unreachable-in-practice case where the
    /// finisher cannot run (`self_weak` upgrade failure): drop any entries
    /// (unacked, so the server redelivers them) and still switch to live mode
    /// — staying active with a widened semaphore would batch live traffic
    /// while flushes hold only 1 of its permits.
    fn retain_unjournaled(&self, dropped: &[PendingDelivery]) {
        // Journal-backed entries replay from their rows; retaining them
        // here would pin their retention charges forever.
        let unjournaled: Vec<_> = dropped
            .iter()
            .filter(|entry| entry.retention.is_none())
            .cloned()
            .collect();
        self.retain_failed_publication(&unjournaled);
    }

    pub(crate) fn force_live_dropping_entries(&self) {
        let dropped = self.take().mark_dropped();
        self.retain_unjournaled(&dropped);
        if !dropped.is_empty() {
            log::warn!(
                "Dropping {} uncommitted inbound messages on forced drain exit; the server will redeliver them",
                dropped.len()
            );
        }
        self.deactivate();
    }

    /// Connection teardown/setup: drop uncommitted entries (they were never
    /// acked, so the server redelivers them) and re-arm accumulation for the
    /// next connection's drain. Returns whether entries were dropped — the
    /// caller must drop the Signal cache with them (their cache-only ratchet
    /// advances have no rows; flushing them later would make each redelivery
    /// an ackable duplicate).
    pub(crate) fn reset(&self) -> bool {
        self.encode_arena
            .release_requested
            .store(false, Ordering::Release);
        let dropped = self.take().mark_dropped();
        self.retain_unjournaled(&dropped);
        if !dropped.is_empty() {
            log::debug!(
                "Dropping {} uncommitted inbound messages; the server will redeliver them",
                dropped.len()
            );
        }
        self.pending_live.store(false, Ordering::Release);
        self.active.store(true, Ordering::Release);
        !dropped.is_empty()
    }
}

#[cfg(any(test, feature = "bench-harness"))]
impl Client {
    #[cfg(test)]
    pub(crate) fn enter_drain_mode_for_tests(&self) {
        self.offline_sync_completed.store(false, Ordering::Release);
        self.offline_sync_finish_started.store(0, Ordering::Release);
        self.swap_to_drain_semaphore();
        self.inbound_commit_batch.reset();
    }

    /// Test/bench mirror of a completed offline sync: the flag, live permit
    /// count and batcher mode move together so a fixture can never run in a
    /// hybrid drain/live state production cannot reach. Kept next to the
    /// production transition (`finish_offline_sync`) so a new step gets added
    /// to both. The `bench-harness` fixture needs it for the same reason a
    /// test does — a send measured in drain mode is not the steady state.
    pub(crate) fn enter_live_mode_for_tests(&self) {
        self.offline_sync_completed.store(true, Ordering::Release);
        // The guard is a generation stamp now; mark the current one finished.
        self.offline_sync_finish_started.store(
            self.connection_generation
                .load(Ordering::Acquire)
                .saturating_add(1),
            Ordering::Release,
        );
        self.swap_to_live_semaphore();
        self.inbound_commit_batch.deactivate();
    }
}

/// Restores a taken drain batch if the commit is cancelled (bounded teardown
/// timeout) or fails before its durable point: taken entries must never
/// vanish while another path can still flush their ratchet advances — a
/// persisted ratchet without a buffered row makes the redelivery an ackable
/// duplicate (silent loss for hook consumers).
struct ReinsertGuard<'a> {
    batcher: &'a InboundCommitBatcher,
    items: Option<Arc<[PendingDelivery]>>,
    commit_ticket: Option<InboundCommitTicket>,
}

impl ReinsertGuard<'_> {
    fn mark_durable(&mut self) {
        self.items = None;
        if let Some(ticket) = self.commit_ticket.take() {
            ticket.mark_durable();
        }
    }
}

impl Drop for ReinsertGuard<'_> {
    fn drop(&mut self) {
        let Some(items) = self.items.take() else {
            return;
        };
        let mut state = self.batcher.lock();
        let mut restored: Vec<PendingDelivery> = items.iter().cloned().collect();
        // Nothing newer can normally exist (the permit serializes drain
        // flushes), but keep arrival order if it ever does.
        if let Some(storage) = state.storage.as_mut() {
            restored.append(&mut storage.entries);
        }
        state.bytes = restored
            .iter()
            .map(PendingDelivery::retained_wire_bytes)
            .sum();
        // The taking flush bumped the epoch, so no sleeper owns this batch;
        // the next enqueue arms a fresh one, and the drain-end/teardown
        // flushes cover the gap regardless.
        state.timer_armed = false;
        let restored_len = restored.len();
        state.storage_mut().entries = restored;
        if let Some(ticket) = self.commit_ticket.take() {
            if state.commit_ticket.is_some() {
                ticket.mark_dropped();
            } else {
                state.commit_ticket = Some(ticket);
            }
        }
        log::warn!(
            "Restored {} uncommitted inbound messages to the batch after a failed or cancelled commit",
            restored_len
        );
    }
}

#[derive(Clone, Copy)]
struct PendingCommitOutcome {
    persisted: bool,
    delivered: bool,
}
impl PendingCommitOutcome {
    const FAILED: Self = Self {
        persisted: false,
        delivered: false,
    };
    const BUFFERED: Self = Self {
        persisted: true,
        delivered: false,
    };
    const DELIVERED: Self = Self {
        persisted: true,
        delivered: true,
    };
}

struct PendingWriteGroup<'a> {
    chat: String,
    sender: String,
    id: &'a str,
    deliveries: smallvec::SmallVec<[&'a PendingDelivery; 1]>,
    lookup_group_sender: bool,
}

#[derive(Clone)]
struct StoredPendingGroup {
    chat: String,
    sender: String,
    id: wacore_binary::MessageId,
    revision: PendingInboundRevision,
    complete: bool,
}

#[derive(Default)]
struct FreshPendingWrites {
    rows: Vec<(StoredPendingGroup, PendingInboundPayload)>,
    bytes: usize,
}

impl FreshPendingWrites {
    async fn flush(
        &mut self,
        backend: &dyn wacore::store::traits::Backend,
        stored: &mut Vec<StoredPendingGroup>,
    ) -> Result<(), PendingInboundError> {
        if self.rows.is_empty() {
            return Ok(());
        }
        let batch: Vec<_> = self
            .rows
            .iter()
            .map(|(row, payload)| {
                (
                    PendingInboundKey {
                        chat: &row.chat,
                        sender: &row.sender,
                        id: &row.id,
                    },
                    payload,
                )
            })
            .collect();
        if backend
            .insert_pending_batch_if_missing(&batch, MAX_PENDING_BYTES)
            .await?
            != PendingInboundMutation::Applied
        {
            return Err(PendingInboundError::RevisionConflict);
        }
        stored.extend(self.rows.drain(..).map(|(row, _)| row));
        self.bytes = 0;
        Ok(())
    }
}

fn has_physical_aliases(rows: &[StoredPendingGroup]) -> bool {
    rows.iter().any(|row| {
        rows.iter()
            .any(|other| row.chat == other.chat && row.id == other.id && row.sender != other.sender)
    })
}

// Keep one concrete commit poll body shared across drain and replay callers.
// The future stays pinned on the caller's stack; this adds no heap owner.
#[inline(never)]
fn poll_pending_commit<F: Future<Output = PendingCommitOutcome>>(
    future: std::pin::Pin<&mut F>,
    cx: &mut std::task::Context<'_>,
) -> std::task::Poll<PendingCommitOutcome> {
    future.poll(cx)
}

type PendingRecovery = Result<Option<Vec<PendingDelivery>>, PendingInboundError>;

#[inline(never)]
fn poll_pending_recovery<F: Future<Output = PendingRecovery>>(
    future: std::pin::Pin<&mut F>,
    cx: &mut std::task::Context<'_>,
) -> std::task::Poll<PendingRecovery> {
    future.poll(cx)
}

type PendingLookup =
    Result<Option<(String, wacore::store::traits::PendingInboundRecord)>, PendingInboundError>;

#[inline(never)]
fn poll_pending_lookup<F: Future<Output = PendingLookup>>(
    future: std::pin::Pin<&mut F>,
    cx: &mut std::task::Context<'_>,
) -> std::task::Poll<PendingLookup> {
    future.poll(cx)
}

async fn lookup_pending_record(
    backend: &Arc<dyn crate::store::traits::Backend>,
    key: PendingInboundKey<'_>,
    group: bool,
    lease: PendingInboundLease,
) -> PendingLookup {
    let future = async {
        if group {
            return Ok(backend
                .read_pending_inbound_group_bounded(key, MAX_PENDING_BYTES, lease)
                .await?);
        }
        Ok(backend
            .read_pending_inbound_bounded(key, MAX_PENDING_BYTES, lease)
            .await?
            .map(|record| (key.sender.to_owned(), record)))
    };
    let mut future = std::pin::pin!(future);
    std::future::poll_fn(|cx| poll_pending_lookup(future.as_mut(), cx)).await
}

impl Client {
    // Group sender-key addresses ignore the device. New rows use that same
    // identity; retain an existing physical spelling so legacy CAS cleanup
    // still targets the row whose bytes were actually read.
    fn pending_sender(info: &MessageInfo) -> String {
        if info.source.chat.is_group() {
            info.source.sender.to_non_ad_string()
        } else {
            info.source.sender.to_string()
        }
    }

    pub(super) async fn read_pending_for_replay(
        self: &Arc<Self>,
        info: &MessageInfo,
    ) -> Result<Option<(String, wacore::store::traits::PendingInboundRecord)>, PendingInboundError>
    {
        let owner = Arc::new(self.inbound_commit_batch.pending_storage.lock_arc().await);
        let lease = PendingInboundLease::new(owner);
        let chat = info.source.chat.to_string();
        let sender = info.source.sender.to_string();
        let backend = self.persistence_manager.backend();
        let key = PendingInboundKey {
            chat: &chat,
            sender: &sender,
            id: &info.id,
        };
        lookup_pending_record(&backend, key, info.source.chat.is_group(), lease).await
    }

    async fn persist_pending_group(
        &self,
        items: &[PendingDelivery],
        is_drain: bool,
    ) -> Result<(Vec<StoredPendingGroup>, bool), PendingInboundError> {
        // Workers retain this mutation owner after receive cancellation. It
        // covers only storage; never hold it while invoking consumer code.
        let owner = Arc::new(self.inbound_commit_batch.pending_storage.lock_arc().await);
        // The detached request retains both mutation exclusion and admission
        // charges after the receive future is cancelled.
        let charges: Vec<_> = items
            .iter()
            .filter_map(|item| item.retention.clone())
            .collect();
        let lease = PendingInboundLease::new(Arc::new((Arc::clone(&owner), charges)));
        let backend = self.persistence_manager.backend();
        // Every alias check requires the same message ID. Unique IDs cannot
        // converge on one physical row, so skip the pairwise scans.
        let unique_ids = items.len() < 2 || {
            let mut ids = std::collections::HashSet::with_capacity(items.len());
            items.iter().all(|item| ids.insert(item.info.id.as_str()))
        };
        // A complete batch can carry both legacy physical spellings. Exact
        // bounded reads establish which arrived keys already exist; a single
        // unknown arrival must still use the ambiguity-rejecting group lookup.
        let mut arrived_keys = Vec::new();
        if !unique_ids {
            for item in items {
                if item.storage_sender.is_some() || !item.info.source.chat.is_group() {
                    continue;
                }
                let info = &item.info;
                let has_alias = items.iter().any(|other| {
                    other.info.id == info.id
                        && other.info.source.chat == info.source.chat
                        && other.info.source.sender != info.source.sender
                        && other.info.source.sender.user == info.source.sender.user
                        && other.info.source.sender.server == info.source.sender.server
                        && other.info.source.sender.integrator == info.source.sender.integrator
                });
                if !has_alias {
                    continue;
                }
                let chat = info.source.chat.to_string();
                let sender = info.source.sender.to_string();
                if backend
                    .read_pending_inbound_bounded(
                        PendingInboundKey {
                            chat: &chat,
                            sender: &sender,
                            id: &info.id,
                        },
                        MAX_PENDING_BYTES,
                        lease.clone(),
                    )
                    .await?
                    .is_some()
                {
                    arrived_keys.push((chat, sender, info.id.to_string()));
                }
            }
        }
        let mut groups: Vec<PendingWriteGroup<'_>> = if unique_ids {
            Vec::with_capacity(items.len())
        } else {
            Vec::new()
        };
        for item in items {
            let chat = item.info.source.chat.to_string();
            let item_id = item.info.id.as_str();
            let arrived = arrived_keys.iter().find(|(candidate_chat, sender, id)| {
                candidate_chat == &chat
                    && id == item_id
                    && sender == &item.info.source.sender.to_string()
            });
            let explicit = item.storage_sender.is_some() || arrived.is_some();
            let sender = item.storage_sender.as_ref().map_or_else(
                || {
                    arrived.map_or_else(
                        || Self::pending_sender(&item.info),
                        |(_, sender, _)| sender.clone(),
                    )
                },
                |sender| sender.to_string(),
            );
            let group = if unique_ids {
                None
            } else {
                groups.iter_mut().find(|group| {
                    group.chat == chat
                        && group.id == item_id
                        && (group.sender == sender
                            || item.info.source.chat.is_group()
                                && (!explicit || group.lookup_group_sender)
                                && group.deliveries.first().is_some_and(|first| {
                                    let first = &first.info.source.sender;
                                    let next = &item.info.source.sender;
                                    first.user == next.user
                                        && first.server == next.server
                                        && first.integrator == next.integrator
                                }))
                })
            };
            if let Some(group) = group {
                if explicit && group.lookup_group_sender {
                    group.sender = sender;
                    group.lookup_group_sender = false;
                }
                group.deliveries.push(item);
            } else {
                groups.push(PendingWriteGroup {
                    chat,
                    sender,
                    id: item_id,
                    deliveries: smallvec::smallvec![item],
                    lookup_group_sender: item.info.source.chat.is_group() && !explicit,
                });
            }
        }
        // Known physical aliases cannot use the ambiguity-rejecting lookup
        // after cancellation. Keep their original arrivals under the existing
        // live admission budget before the first mutation, through hook and
        // cleanup completion. Unknown on-disk alias pairs still fail closed.
        let mut alias_charges = Vec::new();
        if !unique_ids {
            for group in &groups {
                if groups.iter().any(|other| {
                    other.chat == group.chat && other.id == group.id && other.sender != group.sender
                }) {
                    for delivery in &group.deliveries {
                        let mut retained = (**delivery).clone();
                        self.inbound_commit_batch
                            .live_retention
                            .retain(&mut retained)?;
                        alias_charges.extend(retained.retention);
                    }
                }
            }
        }
        let lease = if alias_charges.is_empty() {
            lease
        } else {
            PendingInboundLease::new(Arc::new((lease, alias_charges)))
        };
        const FRESH_BATCH_BYTES: usize = 4 * 1024;
        const FRESH_BATCH_ROWS: usize = 4;
        let batch_fresh = is_drain && unique_ids && backend.supports_pending_insert_batch();
        let mut fresh = FreshPendingWrites::default();
        let mut stored = Vec::with_capacity(groups.len());
        for PendingWriteGroup {
            chat,
            mut sender,
            id,
            deliveries,
            lookup_group_sender,
        } in groups
        {
            let key = PendingInboundKey {
                chat: &chat,
                sender: &sender,
                id,
            };
            // Resolve a fresh group's unique legacy physical key through the
            // same bounded lookup as replay. Reuse its backing here, and never
            // create a bare sibling beside an existing device-qualified row.
            let record = if lookup_group_sender {
                match lookup_pending_record(&backend, key, true, lease.clone()).await? {
                    Some((physical, record)) => {
                        sender = physical;
                        Some(record)
                    }
                    None => None,
                }
            } else {
                backend
                    .read_pending_inbound_bounded(key, MAX_PENDING_BYTES, lease.clone())
                    .await?
            };
            let expected = record
                .as_ref()
                .map_or(PendingInboundRevision::missing(), |record| {
                    record.revision()
                });
            let journal = match record {
                Some(record) => {
                    let (bytes, _read_lease) = record.into_bytes();
                    PendingJournal::decode(bytes)?
                }
                None => PendingJournal::default(),
            };
            let (encoded, complete) =
                self.encode_pending_deliveries(journal, deliveries, is_drain, &owner)?;
            let payload = PendingInboundPayload::new(encoded, lease.clone());
            let row = StoredPendingGroup {
                chat,
                sender,
                id: id.into(),
                revision: payload.revision(),
                complete,
            };
            let payload_bytes = payload.bytes().len();
            if batch_fresh
                && expected == PendingInboundRevision::missing()
                && payload_bytes <= FRESH_BATCH_BYTES
            {
                if fresh.rows.len() == FRESH_BATCH_ROWS
                    || fresh.bytes + payload_bytes > FRESH_BATCH_BYTES
                {
                    fresh.flush(backend.as_ref(), &mut stored).await?;
                }
                fresh.bytes += payload_bytes;
                fresh.rows.push((row, payload));
                continue;
            }
            fresh.flush(backend.as_ref(), &mut stored).await?;
            let key = PendingInboundKey {
                chat: &row.chat,
                sender: &row.sender,
                id: &row.id,
            };
            if backend
                .replace_pending_inbound_if(key, expected, payload, MAX_PENDING_BYTES)
                .await?
                != PendingInboundMutation::Applied
            {
                return Err(PendingInboundError::RevisionConflict);
            }
            stored.push(row);
        }
        fresh.flush(backend.as_ref(), &mut stored).await?;
        Ok((stored, unique_ids))
    }

    // Scratch journal/coverage vectors must finish before the detached backend
    // mutation awaits. Keep their encoding and drop logic out of the commit poll.
    #[inline(never)]
    fn encode_pending_deliveries(
        &self,
        mut journal: PendingJournal,
        deliveries: smallvec::SmallVec<[&PendingDelivery; 1]>,
        is_drain: bool,
        owner: &PendingStorage,
    ) -> Result<(bytes::Bytes, bool), PendingInboundError> {
        // A fresh journal can only contain occurrences from this write.
        let mut covered =
            (!journal.occurrences.is_empty()).then(|| Vec::with_capacity(deliveries.len()));
        for delivery in deliveries {
            let projection = if let Some(encoded) = self
                .inbound_commit_batch
                .live_retention
                .encoded_projection(delivery)
            {
                encoded
            } else if is_drain {
                let mut arena = owner.arena();
                arena.clear();
                waproto::codec::message_encode_into(&delivery.message, &mut arena);
                bytes::Bytes::copy_from_slice(&arena)
            } else {
                bytes::Bytes::from(waproto::codec::message_to_vec(&delivery.message))
            };
            let (index, original) = match &delivery.carrier {
                Some((index, original)) => (*index, original.clone()),
                None => (None, projection.clone()),
            };
            let occurrence = Occurrence {
                producer: delivery.origin.map(|origin| origin.stanza),

                index,
                edit_origin: delivery.item.edit_origin,
                original,
                projection,
            };
            if let Some(covered) = &mut covered {
                covered.push(occurrence.clone());
            }
            journal.merge(occurrence)?;
        }
        let complete = covered.is_none_or(|covered| {
            journal.occurrences.iter().all(|entry| {
                covered.iter().any(|incoming| {
                    incoming.producer == entry.producer
                        && incoming.index == entry.index
                        && incoming.edit_origin == entry.edit_origin
                        && incoming.original == entry.original
                        && incoming.projection == entry.projection
                })
            })
        });
        let encoded = journal.encode()?;
        Ok((encoded, complete))
    }

    async fn cleanup_pending_group(
        self: &Arc<Self>,
        rows: Vec<StoredPendingGroup>,
        retained: Arc<[PendingDelivery]>,
    ) -> Result<(), PendingInboundError> {
        let (send, receive) = futures::channel::oneshot::channel();
        let client = Arc::clone(self);
        // The complete physical-key list has one owner even if the receipt
        // caller is cancelled between deletes. No worker sends an ACK.
        self.runtime.spawn_detached(Box::pin(async move {
            let result = client.cleanup_pending_group_owned(&rows).await;
            if result.is_ok() {
                client.inbound_commit_batch.live_retention.stored(&retained);
            }
            let _ = send.send(result);
        }));
        receive
            .await
            .map_err(|_| PendingInboundError::CleanupWorkerStopped)?
    }

    async fn cleanup_pending_group_owned(
        &self,
        rows: &[StoredPendingGroup],
    ) -> Result<(), PendingInboundError> {
        let owner = Arc::new(self.inbound_commit_batch.pending_storage.lock_arc().await);
        let lease = PendingInboundLease::new(owner.clone());
        let backend = self.persistence_manager.backend();
        if rows.len() > 1 {
            let batch: Vec<_> = rows
                .iter()
                .map(|row| {
                    (
                        PendingInboundKey {
                            chat: &row.chat,
                            sender: &row.sender,
                            id: &row.id,
                        },
                        row.revision,
                    )
                })
                .collect();
            match backend
                .delete_pending_inbound_batch_if(&batch, MAX_PENDING_BYTES, lease.clone())
                .await
            {
                Ok(Some(PendingInboundMutation::Applied)) => return Ok(()),
                Ok(Some(_)) => return Err(PendingInboundError::CleanupRevisionConflict),
                Ok(None) => {}
                Err(error) => {
                    log::debug!("Pending cleanup batch failed, retrying individual rows: {error:?}")
                }
            }
        }
        let mut failure = None;
        for row in rows {
            let key = PendingInboundKey {
                chat: &row.chat,
                sender: &row.sender,
                id: &row.id,
            };
            let result = match backend
                .delete_pending_inbound_if(key, row.revision, MAX_PENDING_BYTES, lease.clone())
                .await
            {
                Ok(PendingInboundMutation::Applied) => Ok(()),
                Ok(_) => Err(PendingInboundError::CleanupRevisionConflict),
                Err(error) => {
                    // An error can follow an applied deletion. Verify absence
                    // under the same owner, and never delete a successor.
                    match backend
                        .read_pending_inbound_bounded(key, MAX_PENDING_BYTES, lease.clone())
                        .await
                    {
                        Ok(None) => Ok(()),
                        Ok(Some(_)) => Err(error.into()),
                        Err(error) => Err(error.into()),
                    }
                }
            };
            if let Err(error) = result {
                // Retain ACK failure, but clean other owned revisions: leaving
                // both physical aliases would make bounded replay ambiguous.
                failure.get_or_insert(error);
            }
        }
        match failure {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl Client {
    fn enqueue_inbound_commit(
        &self,
        item: PendingDelivery,
        track_commit: bool,
        retained_wire_bytes: Option<usize>,
    ) -> (Option<u64>, Option<InboundCommitTicket>) {
        let batcher = &self.inbound_commit_batch;
        let mut state = batcher.lock();
        if let Some(existing) = state.storage.as_mut().and_then(|storage| {
            storage.entries.iter_mut().find(|existing| {
                item.origin.is_some()
                    && existing.origin == item.origin
                    && Arc::ptr_eq(&existing.info, &item.info)
                    && Arc::ptr_eq(&existing.message, &item.message)
                    && existing.carrier == item.carrier
            })
        }) {
            existing.consumer_claimed |= item.consumer_claimed;
            if item.receipt_pending
                && let Some(scope) = &item.receipt
            {
                scope.delivery_merged();
            }
            let ticket = track_commit.then(|| {
                state
                    .commit_ticket
                    .get_or_insert_with(InboundCommitTicket::new)
                    .clone()
            });
            return (None, ticket);
        }
        state.bytes += retained_wire_bytes.unwrap_or_else(|| item.retained_wire_bytes());
        state.storage_mut().entries.push(item);
        let ticket = track_commit.then(|| {
            state
                .commit_ticket
                .get_or_insert_with(InboundCommitTicket::new)
                .clone()
        });
        let epoch = if !state.timer_armed {
            state.timer_armed = true;
            Some(batcher.epoch.load(Ordering::Acquire))
        } else {
            None
        };
        (epoch, ticket)
    }

    pub(super) async fn persist_live_retained_before_decrypt(
        self: &Arc<Self>,
        info: &Arc<MessageInfo>,
    ) -> Result<(), PendingInboundError> {
        let retained = self.inbound_commit_batch.live_retention.for_message(info)?;
        if !retained.is_empty() {
            let retained = self
                .live_pending_retry_batch(&retained, true)
                .await?
                .unwrap_or(retained);
            if !self
                .commit_pending_batch_result(retained.into(), BatchOrigin::Live, None, false)
                .await
                .delivered
            {
                return Err(PendingInboundError::RetainedProducerUnrecovered);
            }
        }
        let Some((sender, record)) = self.read_pending_for_replay(info).await? else {
            return Ok(());
        };
        let (bytes, read_lease) = record.into_bytes();
        let journal = PendingJournal::decode(bytes)?;
        let storage_sender: Arc<str> = sender.into();
        drop(read_lease);
        let mut predecessor = Vec::with_capacity(journal.occurrences.len());
        for (position, entry) in journal.occurrences.into_iter().enumerate() {
            let position = entry.index.map_or(position, |index| index as usize);
            let mut delivery = PendingDelivery::from_occurrence(entry, position, info, None, None)?;
            delivery.storage_sender = Some(Arc::clone(&storage_sender));
            predecessor.push(delivery);
        }
        // A hook can flush Signal itself. Recover the durable predecessor
        // before decrypt advances the incoming ratchet, without acknowledging
        // the incoming stanza. Refusal leaves its ciphertext untouched.
        if !self
            .commit_pending_batch_result(predecessor.into(), BatchOrigin::Live, None, false)
            .await
            .delivered
        {
            return Err(PendingInboundError::PredecessorUnrecovered);
        }
        Ok(())
    }

    pub(super) async fn live_pending_retry_batch(
        self: &Arc<Self>,
        owned: &[PendingDelivery],
        replay: bool,
    ) -> PendingRecovery {
        let mut future = std::pin::pin!(self.live_pending_retry_batch_inner(owned, replay));
        std::future::poll_fn(|cx| poll_pending_recovery(future.as_mut(), cx)).await
    }

    async fn live_pending_retry_batch_inner(
        self: &Arc<Self>,
        owned: &[PendingDelivery],
        replay: bool,
    ) -> PendingRecovery {
        let Some(first) = owned.first() else {
            return Ok(None);
        };
        if !self.inbound_journal_enabled() || first.origin.is_none() {
            return Ok(None);
        }
        let mut physical = owned
            .iter()
            .filter_map(|entry| entry.storage_sender.as_deref());
        if let Some(first_key) = physical.next()
            && physical.any(|key| key != first_key)
        {
            return Ok(Some(owned.to_vec()));
        }
        let Some((sender, record)) = self.read_pending_for_replay(&first.info).await? else {
            return Ok((owned.len() > 1).then(|| owned.to_vec()));
        };
        let (bytes, read_lease) = record.into_bytes();
        let journal = PendingJournal::decode(bytes)?;
        drop(read_lease);
        let projections: Vec<_> = owned
            .iter()
            .map(|item| waproto::codec::message_to_vec(&item.message))
            .collect();
        if !replay
            && !owned.iter().zip(&projections).any(|(item, projection)| {
                item.origin.is_some_and(|origin| {
                    self.hook_publication_from_producer(&item.info, origin.stanza)
                        || journal.occurrences.iter().any(|entry| {
                            entry
                                .producer
                                .is_some_and(|producer| producer != origin.stanza)
                                && entry.index == u32::try_from(origin.position).ok()
                                && entry.projection.as_ref() == projection.as_slice()
                        })
                })
            })
        {
            return Ok(None);
        }
        let matches_owned =
            |entry: &Occurrence, position: usize, item: &PendingDelivery, projection: &[u8]| {
                item.origin.is_some_and(|origin| {
                    entry.producer == Some(origin.stanza)
                        && entry.index.map_or(position, |index| index as usize) == origin.position
                }) && entry.projection.as_ref() == projection
                    && item
                        .carrier
                        .as_ref()
                        .map_or(projection, |(_, raw)| raw.as_ref())
                        == entry.original.as_ref()
            };
        for (item, projection) in owned.iter().zip(&projections) {
            if !journal
                .occurrences
                .iter()
                .enumerate()
                .any(|(position, entry)| matches_owned(entry, position, item, projection))
            {
                let original_len = item
                    .carrier
                    .as_ref()
                    .map_or(projection.len(), |(_, raw)| raw.len());
                if !journal.fits_additional(original_len, projection.len()) {
                    return Err(PendingInboundError::PredecessorRequiresRecovery);
                }
            }
        }
        let storage_sender: Arc<str> = sender.into();
        let mut seen = vec![false; owned.len()];
        let mut hydrated = Vec::with_capacity(journal.occurrences.len() + owned.len());
        for (position, entry) in journal.occurrences.into_iter().enumerate() {
            if let Some(index) = owned
                .iter()
                .zip(&projections)
                .position(|(item, projection)| matches_owned(&entry, position, item, projection))
            {
                hydrated.push(owned[index].clone());
                seen[index] = true;
                continue;
            }
            let position = entry.index.map_or(position, |index| index as usize);
            let shared = owned
                .iter()
                .zip(&projections)
                .find(|(_, projection)| entry.projection.as_ref() == projection.as_slice())
                .map(|(item, _)| Arc::clone(&item.message));
            let mut delivery =
                PendingDelivery::from_occurrence(entry, position, &first.info, shared, None)?;
            delivery.storage_sender = Some(Arc::clone(&storage_sender));
            let fingerprint = MessageDispatch::fingerprint(&delivery.message);
            delivery.consumer_claimed =
                self.completed_hook_publication(&delivery.info, &fingerprint);
            hydrated.push(delivery);
        }
        for (item, seen) in owned.iter().zip(seen) {
            if !seen {
                hydrated.push(item.clone());
            }
        }
        Ok(Some(hydrated))
    }

    /// Batch a message decrypted while the offline drain is active, or commit
    /// immediately (batch of one) on the live path.
    #[cfg(test)]
    pub(crate) async fn commit_or_batch_inbound(
        self: &Arc<Self>,
        item: InboundMessage,
        track_commit: bool,
    ) -> InboundCommitState {
        self.commit_or_batch_pending(item.into(), track_commit)
            .await
    }

    pub(super) async fn commit_or_batch_pending(
        self: &Arc<Self>,
        mut item: PendingDelivery,
        track_commit: bool,
    ) -> InboundCommitState {
        let durable = self.inbound_journal_enabled();
        let retained_wire_bytes = if durable {
            match self
                .inbound_commit_batch
                .live_retention
                .prepare_delivery(&mut item, self.inbound_commit_batch.is_active())
            {
                Ok(bytes) => bytes,
                Err(error) => {
                    log::warn!("Retention admission refused: {error:?}");
                    return InboundCommitState::Failed;
                }
            }
        } else {
            None
        };
        if !self.inbound_commit_batch.is_active() {
            let items = if durable {
                let owned = match self
                    .inbound_commit_batch
                    .live_retention
                    .for_message(&item.info)
                {
                    Ok(owned) => owned,
                    Err(error) => {
                        log::warn!("Retained projection decode failed: {error:?}");
                        return InboundCommitState::Failed;
                    }
                };
                let shared = match self.live_pending_retry_batch(&owned, false).await {
                    Ok(Some(retained)) => retained.into(),
                    Ok(None) => Arc::from([item]),
                    Err(error) => {
                        log::warn!("Failed to retain live pending retry: {error:?}");
                        return InboundCommitState::Failed;
                    }
                };
                PendingDeliveries::Shared(shared)
            } else {
                PendingDeliveries::Single(&item)
            };
            let outcome = self
                .commit_pending_deliveries(items.clone(), BatchOrigin::Live, None, true)
                .await;
            if durable && !outcome.persisted {
                for item in items.iter() {
                    self.inbound_commit_batch
                        .live_retention
                        .fail_receipt(&item.info);
                }
            }
            return if outcome.delivered {
                InboundCommitState::Durable
            } else if outcome.persisted {
                InboundCommitState::Buffered
            } else {
                InboundCommitState::Failed
            };
        }
        let (timer_epoch, ticket) =
            self.enqueue_inbound_commit(item, track_commit, retained_wire_bytes);
        if let Some(epoch) = timer_epoch {
            // Weak: a sleeper must not keep the whole Client graph alive for
            // up to 3s after the app drops its handle.
            let client = Arc::downgrade(self);
            let runtime = self.runtime.clone();
            self.runtime
                .spawn(Box::pin(async move {
                    runtime.sleep(FLUSH_TIMEOUT).await;
                    if let Some(client) = client.upgrade()
                        && client.inbound_commit_batch.epoch.load(Ordering::Acquire) == epoch
                    {
                        // The epoch re-checks after permit acquisition: a
                        // size-trigger flush racing this sleeper must not let
                        // it commit a batch that is only milliseconds old.
                        let _ = client
                            .flush_inbound_commits_under_permit(false, Some(epoch), None)
                            .await;
                    }
                }))
                .detach();
        }
        InboundCommitState::Deferred(ticket)
    }

    /// Whether the accumulated drain batch hit a size/byte trigger. Read-only
    /// split from the flush so a stanza worker can drop its processing permit
    /// only when the flush is actually needed.
    pub(crate) fn inbound_commits_over_capacity(&self) -> bool {
        let state = self.inbound_commit_batch.lock();
        state.entries_len() >= MAX_BATCH_MESSAGES || state.bytes >= MAX_BATCH_BYTES
    }

    /// Commit the accumulated drain batch under a freshly acquired quiescence,
    /// for callers that hold no processing permit (a stanza worker that just
    /// released its own, or any out-of-band site).
    pub(crate) async fn flush_inbound_commits_quiesced(
        self: &Arc<Self>,
        expected_generation: Option<u64>,
    ) -> bool {
        let _permits = self.acquire_message_quiescence().await;
        self.commit_inbound_batch_quiesced(expected_generation)
            .await
    }

    /// Commit the accumulated drain batch while the caller ALREADY HOLDS the
    /// drain quiescence — every drain permit, so no stanza is mid-decrypt
    /// while the commit's Signal flush persists the cache. Stanza workers get
    /// here via `with_stanza_permit_suspended`: they release their own permit
    /// first (re-acquiring afterwards); their already-enqueued entry rides
    /// this batch, so the release does not expose uncommitted advances.
    ///
    /// `expected_generation` stands the flush down if a reconnect reset the
    /// batcher while the caller waited for quiescence: the new connection
    /// owns the batch then, and taking it here would commit entries ahead of
    /// their own drain's finisher.
    pub(crate) async fn commit_inbound_batch_quiesced(
        self: &Arc<Self>,
        expected_generation: Option<u64>,
    ) -> bool {
        if let Some(generation) = expected_generation
            && self.connection_generation.load(Ordering::Acquire) != generation
        {
            return true;
        }
        let PendingInboundBatch {
            entries,
            commit_ticket,
        } = self.inbound_commit_batch.take();
        let durable = if entries.is_empty() {
            // An empty deferred tail may still contain dirty SKDM state. Its
            // receipts must wait for persistence, just as in the drain finisher.
            self.drain_signal_flush_reporting().await
        } else {
            self.commit_pending_batch(entries.into(), BatchOrigin::OfflineDrain, commit_ticket)
                .await
        };
        if durable && self.inbound_commit_batch.live_transition_pending() {
            self.complete_deferred_live_transition();
        }
        durable
    }

    /// Flush after acquiring the full drain quiescence, so no stanza is
    /// mid-decrypt when the Signal cache is flushed: a crash could otherwise
    /// persist a ratchet advance for a message no batch has committed, turning
    /// its redelivery into an unrecoverable duplicate. During the drain the
    /// quiescence takes every processing permit, so this fully serializes with
    /// stanza processing. An empty batch is NOT a no-op: it still flushes the Signal
    /// cache under the permit (idempotent when the cache is already clean), so
    /// an out-of-band batch-safe caller that raced the drain finisher still
    /// gets its advance persisted rather than silently skipped.
    ///
    /// With `deactivate`, this is the end-of-drain transition: commit the tail
    /// batch and switch the batcher to live mode under the same quiescence
    /// hold. That is what makes the transition raceless — no stanza is
    /// mid-flight when the mode flips (a stanza's enqueue and its stanza-end
    /// flush always agree), and every stanza still queued behind this
    /// quiescence commits as Live strictly AFTER the tail batch, preserving
    /// arrival order across the boundary. Runs before the semaphore widens to
    /// the live permit count.
    ///
    /// Returns whether the drain state is durable (see
    /// [`commit_inbound_batch`](Self::commit_inbound_batch)); callers gate the
    /// buffered offline-receipt flush on it.
    pub(crate) async fn flush_inbound_commits_under_permit(
        self: &Arc<Self>,
        deactivate: bool,
        expected_epoch: Option<u64>,
        expected_generation: Option<u64>,
    ) -> bool {
        let _permits = self.acquire_message_quiescence().await;
        if let Some(generation) = expected_generation
            && self.connection_generation.load(Ordering::Acquire) != generation
        {
            // A reconnect reset the batcher while this (drain-finisher) call
            // waited for the permit; the new connection owns the state now, so
            // touching it here would take/deactivate the NEW drain.
            return true;
        }
        if let Some(epoch) = expected_epoch
            && self.inbound_commit_batch.epoch.load(Ordering::Acquire) != epoch
        {
            // Another flush took this sleeper's batch while it waited for the
            // permit; whatever accumulates now belongs to a newer timer.
            return true;
        }
        let was_draining = self.inbound_commit_batch.is_active();
        let batch = self.inbound_commit_batch.take();
        let durable = if batch.is_empty() {
            // Even with nothing to commit, flush the Signal cache under the
            // permit. While draining this persists SKDM-only advances (stanzas
            // that mutate Signal state without enqueueing a message), whose
            // buffered receipts flush right after this function's
            // drain-end/teardown call sites — a failed flush reports
            // not-durable to hold them back (the cache keeps its dirty entries
            // for a later retry). When the batcher deactivated between an
            // out-of-band batch-safe caller's is_active() check and this
            // permit, the SAME flush persists that caller's advance instead of
            // silently no-oping, so is_active() never has to stand in for "was
            // flushed". Idempotent and cheap when the cache is already clean.
            self.drain_signal_flush_reporting().await
        } else {
            self.commit_pending_batch(
                batch.entries.into(),
                BatchOrigin::OfflineDrain,
                batch.commit_ticket,
            )
            .await
        };
        if let Some(generation) = expected_generation
            && self.connection_generation.load(Ordering::Acquire) != generation
        {
            // The pre-take check only covers up to the take: a teardown can
            // time out around the awaited commit above and reset the batcher,
            // so mutating the mode now would deactivate (or defer) the NEW
            // connection's drain. The commit itself was still sound — its
            // entries were taken before the reset and its rows are durable.
            return durable;
        }
        if durable {
            self.flush_offline_receipts();
        }
        if deactivate {
            if durable {
                self.inbound_commit_batch.deactivate();
            } else if was_draining {
                // The guard restored the entries; switching to live mode now
                // would let per-stanza full-cache flushes persist their
                // ratchet advances with no durable rows (acked-duplicate loss
                // on redelivery). Keep batching — the flush timer and later
                // flushes retry the commit, and the first durable one
                // completes this transition.
                self.inbound_commit_batch.defer_live_transition();
                self.arm_deferred_transition_retry();
                log::warn!(
                    "End-of-drain commit failed; staying in drain mode until a durable flush completes the live transition"
                );
            }
        } else if durable && was_draining && self.inbound_commit_batch.live_transition_pending() {
            self.complete_deferred_live_transition();
        }
        durable
    }

    /// Finish a drain→live transition that a failed end-of-drain tail commit
    /// deferred: the finisher already published completion but left the
    /// batcher in drain mode AND the semaphore on the drain pool — the flush
    /// invariant (no stanza mid-decrypt while the whole Signal cache is
    /// persisted) only holds under full drain quiescence. Called with all
    /// drain permits held and a durable commit just done, so the flip is as
    /// raceless as the normal end-of-drain one.
    pub(crate) fn complete_deferred_live_transition(&self) {
        // Receipts buffered during the deferred window (SKDM-only stanzas
        // keep buffering while the batcher is active) are safe to send now:
        // the durable flush that triggered this completion persisted their
        // Signal state.
        self.flush_offline_receipts();
        self.inbound_commit_batch.deactivate();
        self.swap_to_live_semaphore();
        // Key-share jobs may have observed the earlier failed transition.
        self.offline_sync_notifier.notify(usize::MAX);
        log::info!("Deferred drain-to-live transition completed after a durable flush");
    }

    /// Retry loop for a deferred transition, armed once at defer time: the
    /// guard restored the entries with their timer disarmed and the drain-end
    /// flush has already run, so on an idle connection NOTHING else would
    /// retry the commit — the tail (or dirty SKDM-only state) would sit
    /// uncommitted until teardown. Exits as soon as the transition completes
    /// (here or via any other durable flush) or a reconnect resets the
    /// batcher.
    fn arm_deferred_transition_retry(self: &Arc<Self>) {
        let client = Arc::downgrade(self);
        let runtime = self.runtime.clone();
        // Generation-scoped like the finisher: after a reconnect this stale
        // task stands down (a re-deferring new connection arms its own retry)
        // instead of flushing the new connection's state.
        let generation = self.connection_generation.load(Ordering::Acquire);
        self.runtime
            .spawn(Box::pin(async move {
                loop {
                    runtime.sleep(FLUSH_TIMEOUT).await;
                    let Some(client) = client.upgrade() else {
                        return;
                    };
                    if !client.inbound_commit_batch.live_transition_pending()
                        || client.connection_generation.load(Ordering::Acquire) != generation
                    {
                        return;
                    }
                    let _ = client
                        .flush_inbound_commits_under_permit(false, None, Some(generation))
                        .await;
                }
            }))
            .detach();
    }

    /// Teardown twin of [`flush_inbound_commits_bounded`]: commit the batch
    /// AND settle the Signal cache (flush-or-drop, then clear) in ONE
    /// permit-held section. Doing these as separate steps released the permit
    /// in between, and an old chat-lane worker (they drain until the
    /// connection generation changes) could grab it and be mid-decrypt —
    /// ratchets advanced, entry not yet enqueued — while the raw flush
    /// persisted its rowless advances; the reset then dropped the entry and
    /// its redelivery was acked as a duplicate.
    ///
    /// On timeout (stalled permit holder / hung hook) the cache is cleared
    /// WITHOUT flushing: everything dirty then belongs to uncommitted
    /// entries, and dropping both sides keeps redelivery consistent.
    pub(crate) async fn teardown_inbound_commits_bounded(
        self: &Arc<Self>,
        limit: std::time::Duration,
    ) -> DrainOutcome {
        let settle = async {
            let _permits = self.acquire_message_quiescence().await;
            let batch = self.inbound_commit_batch.take();
            let durable = if batch.is_empty() {
                true
            } else {
                self.commit_pending_batch(
                    batch.entries.into(),
                    BatchOrigin::OfflineDrain,
                    batch.commit_ticket,
                )
                .await
            };
            // Permit still held: no stanza can be mid-decrypt while the cache
            // is settled. Flush-before-clear preserves in-flight sender-key
            // advances (a disconnect is not a logout); a failed or
            // non-durable commit leaves entries restored, whose ratchets must
            // drop with them instead of persisting rowless.
            if durable && !self.inbound_commit_batch.has_entries() {
                match self.flush_signal_cache().await {
                    Ok(()) => {
                        self.flush_offline_receipts();
                        self.signal_cache.clear_after_flush().await;
                        DrainOutcome::Completed
                    }
                    // Committed/acked state the server never redelivers: keep
                    // it resident so the next successful flush persists it.
                    // Safe to carry across the reconnect — the teardown
                    // generation bump plus the post-permit re-check mean no
                    // late decrypt can mix rowless advances into it.
                    Err(e) => {
                        log::error!(
                            "cleanup_connection_state: signal cache flush failed, keeping cache to avoid dropping Signal state: {e:?}"
                        );
                        DrainOutcome::Failed
                    }
                }
            } else {
                log::warn!(
                    "cleanup_connection_state: dropping unflushed Signal state for uncommitted drain entries; the server redelivers them"
                );
                self.signal_cache.clear().await;
                DrainOutcome::Failed
            }
        };
        match wacore::runtime::timeout(&*self.runtime, limit, settle).await {
            Ok(outcome) => outcome,
            Err(_) => {
                // Drop the whole dirty cache — do NOT sample has_entries() (it
                // races the permit holder we timed out on, per the earlier
                // review). A hook-timeout is the common case: the settle held
                // the permit and its ReinsertGuard has restored the entries by
                // now, and clearing drops their rowless advances safely (rows
                // never persisted → server redelivers). The rare case is a
                // worker hung mid-decrypt holding the permit; it may have
                // advanced a ratchet WITHOUT enqueueing an entry (SKDM-only),
                // which the reset-coupled clear cannot see — so the only
                // rowless-safe action is to clear unconditionally here. The one
                // thing this can drop is committed state a PRIOR connection's
                // failed flush retained AND no flush since re-persisted: a
                // total-storage-outage corner where the system is already
                // degraded, and losing redeliverable-on-reauth state beats
                // silently acking a rowless duplicate.
                log::warn!(
                    "Timed out settling the inbound drain during teardown; dropping the dirty Signal cache so no rowless ratchet advance can persist"
                );
                // Bound the clear itself by the same deadline: a stalled
                // detached durable anchor write keeps holding the flush
                // gate after its caller was cancelled, and teardown must
                // not wait for its acknowledgement. The clear's generation
                // bumps land before it waits on the gate, so dropping it
                // still fences stale checkouts, and the stalled write
                // remains ordered ahead of any successor.
                match wacore::runtime::timeout(&*self.runtime, limit, self.signal_cache.clear())
                    .await
                {
                    Ok(()) => {}
                    Err(_) => {
                        log::error!(
                            "Signal cache clear did not finish within the teardown deadline; \
                             its generation fence is in effect and detached durable writes \
                             remain ordered behind the flush gate"
                        );
                    }
                }
                DrainOutcome::TimedOut
            }
        }
    }

    // Bind the poll function here so downstream shutdown callers share the
    // SDK's Signal flush code while keeping the future in the caller's frame.
    #[inline(never)]
    fn inbound_drain(self: &Arc<Self>) -> InboundWork<impl Future<Output = bool> + '_> {
        InboundWork {
            work: self.flush_inbound_commits_under_permit(false, None, None),
            poll: Future::poll,
        }
    }

    /// [`flush_inbound_commits_under_permit`](Self::flush_inbound_commits_under_permit)
    /// with a deadline, for pre-close receipt gating: a stalled permit holder
    /// or a hung hook must not wedge disconnect/reconnect. On timeout (or a
    /// failed durable write) the entries stay in the batcher unacked — the
    /// caller must not flush buffered receipts or persist the Signal cache
    /// for them, and the server redelivers them on the next connect.
    pub(crate) async fn flush_inbound_commits_bounded(
        self: &Arc<Self>,
        limit: std::time::Duration,
    ) -> DrainOutcome {
        let outcome = {
            let InboundWork { work, poll } = self.inbound_drain();
            let mut work = std::pin::pin!(work);
            let drain = std::future::poll_fn(move |cx| poll(work.as_mut(), cx));
            wacore::runtime::timeout(&*self.runtime, limit, drain).await
        };
        match outcome {
            Ok(true) => DrainOutcome::Completed,
            Ok(false) => DrainOutcome::Failed,
            Err(_) => {
                log::warn!(
                    "Timed out committing the inbound drain batch during teardown; leaving entries for redelivery"
                );
                DrainOutcome::TimedOut
            }
        }
    }

    /// End-of-drain transition; see
    /// [`flush_inbound_commits_under_permit`](Self::flush_inbound_commits_under_permit).
    /// `generation` scopes it to the connection whose drain is ending, so a
    /// stale finisher that only gets the permit after a reconnect stands down
    /// instead of taking or deactivating the new connection's drain.
    pub(crate) async fn finish_inbound_commit_drain(self: &Arc<Self>, generation: u64) -> bool {
        self.flush_inbound_commits_under_permit(true, None, Some(generation))
            .await
    }

    /// Drain-mode Signal flush that reports success instead of swallowing it:
    /// the drain call sites gate the buffered offline-receipt flush on this,
    /// because an SKDM receipt must never be sent while its sender-key state
    /// is only in the cache. On failure the cache keeps its dirty entries for
    /// a later retry.
    async fn drain_signal_flush_reporting(&self) -> bool {
        #[cfg(test)]
        if self
            .inbound_commit_batch
            .fail_flushes
            .load(Ordering::Acquire)
        {
            return false;
        }
        match self.flush_signal_cache().await {
            Ok(()) => true,
            Err(e) => {
                log::error!(
                    "Failed to flush signal cache (commit_batch): {e:?}; holding buffered receipts for redelivery"
                );
                false
            }
        }
    }

    /// Commit any accumulated entries while the caller ALREADY HOLDS the full
    /// drain quiescence (mid-stanza recovery paths like UntrustedIdentity,
    /// via `with_stanza_permit_suspended`), so a full-cache Signal flush that
    /// follows cannot persist ratchet advances for entries without a durable
    /// buffered row. Returns whether that follow-up flush is safe: on a
    /// failed commit the entries are back in the batcher (unbuffered), and
    /// the caller must skip its flush.
    #[must_use = "a false result means the entries are back in the batcher and the follow-up Signal flush must be skipped"]
    pub(crate) async fn commit_inbound_batch_holding_permit(self: &Arc<Self>) -> bool {
        let batch = self.inbound_commit_batch.take();
        if batch.is_empty() {
            return true;
        }
        // Deliberately NOT completing a pending deferred transition here even
        // on a durable commit: the caller holds the full drain quiescence and
        // follows up with a raw whole-cache flush, which is only safe while
        // every other stanza is excluded — widening to the live pool first
        // would let new workers be mid-decrypt under it. The deferred-retry
        // loop completes the transition moments later, outside any raw-flush
        // window.
        self.commit_pending_batch(
            batch.entries.into(),
            BatchOrigin::OfflineDrain,
            batch.commit_ticket,
        )
        .await
    }

    /// Collapse deliveries of one message inside a batch, keeping the first.
    ///
    /// Returns the input untouched when there is nothing to drop, which is
    /// every live batch (they hold one message) and almost every drained one.
    ///
    /// A repeat is identity *and* content: a resend re-encrypts the same
    /// message, so the decoded protos are equal. Identity alone is not enough,
    /// because one stanza id can carry several genuinely different payloads
    /// that share an `info`. The msmsg loop in `handle_incoming_message`
    /// dispatches every bot-reply part under one id, and a drain batch can hold
    /// an unresolved secret envelope beside the retry that resolved to the
    /// inner message; collapsing on identity alone would drop those and ack
    /// them, losing content with nothing left to redeliver it. Comparing the
    /// message keeps them and costs a structural compare only where identities
    /// actually collide, which is the rare case this whole function exists for.
    fn dedup_batch_by_message(&self, items: Arc<[PendingDelivery]>) -> Arc<[PendingDelivery]> {
        if items.len() < 2 {
            return items;
        }
        /// Distinct payloads compared per identity before the collapse gives
        /// up on it. A resend repeats one message, so a real duplicate is
        /// found against the first or second entry; an identity accumulating
        /// more than this is not the pattern this function exists for, and
        /// without a bound a participant could reuse one id across a full
        /// 400-message drain batch and force ~80k structural compares on the
        /// receive path while it holds the processing permit. Giving up keeps
        /// everything, which is the safe direction.
        const MAX_COMPARED_PER_ID: usize = 8;
        /// A kept payload, with its wire form filled in only if some later
        /// item in the batch turns out to share its identity.
        struct Kept<'a> {
            item: &'a PendingDelivery,
            encoded: Option<Vec<u8>>,
        }
        /// Compare the wire form rather than the decoded proto. `wa::Message`
        /// derives `PartialEq`, but nothing else calls it, so one `==` here
        /// makes the whole message tree's comparison code live and costs
        /// ~236 KiB of binary. Encoding is already instantiated for the commit
        /// path's durable write, so this adds no code and one memcmp.
        fn wire(msg: &waproto::whatsapp::Message) -> Vec<u8> {
            let mut buf = Vec::with_capacity(waproto::codec::message_encoded_len(msg));
            waproto::codec::message_encode_into(msg, &mut buf);
            buf
        }
        type Seen<'a> = std::collections::HashMap<DispatchKey, smallvec::SmallVec<[Kept<'a>; 1]>>;
        fn keep<'a>(seen: &mut Seen<'a>, item: &'a PendingDelivery) -> bool {
            let kept = seen.entry(Client::dispatch_key(&item.info)).or_default();
            if kept.len() >= MAX_COMPARED_PER_ID {
                return true;
            }
            // Encoded lazily and at most once per side, so a batch whose
            // identities are all distinct (every live batch, and almost every
            // drained one) never encodes anything here.
            let mut candidate: Option<Vec<u8>> = None;
            for k in kept.iter_mut() {
                // Never collapse two dispatches of one stanza. They share the
                // `MessageInfo` the stanza was parsed into, which the msmsg
                // loop hands to every bot-reply part, so equal parts are not a
                // repeat of each other. Best-effort by construction: two
                // separate stanzas always allocate separate infos, so this
                // never exempts a genuine resend, while a part whose info was
                // copied on write falls through to the content compare.
                if let (Some(left), Some(right)) = (k.item.origin, item.origin) {
                    if left.stanza == right.stanza && left.position != right.position {
                        continue;
                    }
                } else if Arc::ptr_eq(&k.item.info, &item.info) {
                    continue;
                }
                if Arc::ptr_eq(&k.item.message, &item.message) {
                    return false;
                }
                let candidate = candidate.get_or_insert_with(|| wire(&item.message));
                let existing = k.encoded.get_or_insert_with(|| wire(&k.item.message));
                if *existing == *candidate
                    || (k.item.message.sender_key_distribution_message.is_set()
                        || item.message.sender_key_distribution_message.is_set())
                        && MessageDispatch::fingerprint_encoded(
                            existing,
                            k.item.message.sender_key_distribution_message.is_set(),
                        ) == MessageDispatch::fingerprint_encoded(
                            candidate,
                            item.message.sender_key_distribution_message.is_set(),
                        )
                {
                    return false;
                }
            }
            kept.push(Kept {
                item,
                encoded: candidate,
            });
            true
        }
        let mut seen = Seen::with_capacity(items.len());
        if items.iter().all(|item| keep(&mut seen, item)) {
            drop(seen);
            return items;
        }
        seen.clear();
        let kept: Arc<[PendingDelivery]> = items
            .iter()
            .filter(|item| keep(&mut seen, item))
            .cloned()
            .collect();
        // Counted like any other suppression: what this drops never reaches a
        // consumer, so leaving it out would make the metric disagree with what
        // the consumer saw for exactly the deliveries it exists to explain.
        for _ in 0..(items.len() - kept.len()) {
            self.duplicate_dispatch_suppressed
                .fetch_add(1, Ordering::Relaxed);
            wacore::telemetry::recv("duplicate_resend");
        }
        kept
    }

    /// Commit one batch: durable buffer → Signal flush → hook → event →
    /// conditional cleanup → ACK. A hook-confirmed event must precede cleanup
    /// so partially deleted rows cannot lose publication. Completed dispatch
    /// claims suppress a second event on cleanup retry or reconnect. The
    /// no-hook path is flush → event → ACK. Publication runs inside a
    /// guaranteed section and drains before cleanup or ACK, so a bounded
    /// consumer mailbox backpressures this commit instead of dropping an
    /// event the server will never redeliver once acked. Nothing is acked
    /// before its durability boundary and mailbox acceptance.
    ///
    /// Drain commits also flush the Signal cache (bulk signal-store commit per
    /// snapshot, WA Web ordering); live commits leave it to the per-stanza
    /// flush at the end of processing. A drain batch whose durable write fails
    /// (or whose future is cancelled by a bounded teardown flush before it) is
    /// restored to the batcher, so "entries still batched" stays an accurate
    /// signal for teardown's flush-vs-drop decision.
    ///
    /// Returns whether the durable state (buffer rows + Signal flush)
    /// committed — the gate for flushing buffered offline receipts. A hook
    /// failure still returns `true`: its rows are durable and the replay path
    /// retries it, so already-buffered receipts of other messages stay safe.
    #[cfg(test)]
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.commit_batch", level = "debug", skip_all, fields(count = items.len())))]
    pub(crate) async fn commit_inbound_batch(
        self: &Arc<Self>,
        items: Arc<[InboundMessage]>,
        origin: BatchOrigin,
        commit_ticket: Option<InboundCommitTicket>,
    ) -> bool {
        let pending: Arc<[PendingDelivery]> = items.iter().cloned().map(Into::into).collect();
        self.commit_pending_batch(pending, origin, commit_ticket)
            .await
    }

    pub(super) async fn commit_pending_batch(
        self: &Arc<Self>,
        items: Arc<[PendingDelivery]>,
        origin: BatchOrigin,
        commit_ticket: Option<InboundCommitTicket>,
    ) -> bool {
        self.commit_pending_batch_result(items, origin, commit_ticket, true)
            .await
            .persisted
    }

    pub(super) async fn replay_pending_batch(
        self: &Arc<Self>,
        items: Arc<[PendingDelivery]>,
        acknowledge: bool,
    ) -> bool {
        self.commit_pending_batch_result(items, BatchOrigin::Live, None, acknowledge)
            .await
            .delivered
    }

    async fn commit_pending_batch_result(
        self: &Arc<Self>,
        items: Arc<[PendingDelivery]>,
        origin: BatchOrigin,
        commit_ticket: Option<InboundCommitTicket>,
        acknowledge: bool,
    ) -> PendingCommitOutcome {
        self.commit_pending_deliveries(
            PendingDeliveries::Shared(items),
            origin,
            commit_ticket,
            acknowledge,
        )
        .await
    }

    async fn commit_pending_deliveries(
        self: &Arc<Self>,
        items: PendingDeliveries<'_>,
        origin: BatchOrigin,
        commit_ticket: Option<InboundCommitTicket>,
        acknowledge: bool,
    ) -> PendingCommitOutcome {
        let future =
            self.commit_pending_batch_result_inner(items, origin, commit_ticket, acknowledge);
        let mut future = std::pin::pin!(future);
        std::future::poll_fn(|cx| poll_pending_commit(future.as_mut(), cx)).await
    }

    async fn commit_pending_batch_result_inner(
        self: &Arc<Self>,
        items: PendingDeliveries<'_>,
        origin: BatchOrigin,
        commit_ticket: Option<InboundCommitTicket>,
        acknowledge: bool,
    ) -> PendingCommitOutcome {
        let is_drain = matches!(origin, BatchOrigin::OfflineDrain);
        debug_assert!(is_drain || commit_ticket.is_none());
        if items.is_empty() {
            debug_assert!(commit_ticket.is_none());
            return PendingCommitOutcome::DELIVERED;
        }
        // A drain can accumulate two deliveries of one message before the batch
        // commits: both read the gate before either claim landed, so the
        // collapse has to happen here too. Every stanza that arrived is still
        // acked from `arrived`; only what the hook and the consumer see is
        // reduced to one copy.
        let arrived = items.clone();
        let journal = self.inbound_journal_enabled();
        let dispatch_gate = self.dispatch_gate_enabled();
        // A later part of a producer can share a completed payload fingerprint.
        // Keep its original occurrence until publication, so a failed hook
        // cannot turn its replay into cleanup of the earlier part.
        let producer_recovery = journal
            && items.iter().any(|entry| {
                entry.origin.is_some_and(|origin| {
                    self.hook_publication_from_producer(&entry.info, origin.stanza)
                })
            });
        if producer_recovery {
            for entry in items.iter().filter(|entry| !entry.consumer_claimed) {
                let mut entry = entry.clone();
                if let Err(error) = self.inbound_commit_batch.live_retention.retain(&mut entry) {
                    log::warn!("Producer recovery admission refused: {error:?}");
                    return PendingCommitOutcome::FAILED;
                }
            }
        }
        // Already delivered entries still need persistence and cleanup, but
        // must not hide an equivalent entry that the consumer has not seen.
        let items = if items.iter().any(|entry| entry.consumer_claimed) {
            PendingDeliveries::Shared(
                items
                    .iter()
                    .filter(|entry| !entry.consumer_claimed)
                    .cloned()
                    .collect(),
            )
        } else {
            items
        };
        let items = match items {
            PendingDeliveries::Shared(items) if dispatch_gate => {
                PendingDeliveries::Shared(self.dedup_batch_by_message(items))
            }
            items => items,
        };
        let mut reinsert = ReinsertGuard {
            batcher: &self.inbound_commit_batch,
            items: is_drain.then(|| arrived.share()),
            commit_ticket,
        };
        #[cfg(test)]
        if self
            .inbound_commit_batch
            .fail_commits
            .load(Ordering::Acquire)
        {
            return PendingCommitOutcome::FAILED;
        }

        // Persist every arrived physical key before collapsing consumer aliases.
        // Cleanup then compares each retained revision, including spellings
        // whose identical projection is represented by another hook item.
        let pending = arrived;
        let deliveries = items;
        let producers: smallvec::SmallVec<[Option<DispatchKey>; 1]> = if journal && dispatch_gate {
            deliveries
                .iter()
                .map(|entry| entry.origin.map(|origin| DispatchKey::new(origin.stanza)))
                .collect()
        } else {
            smallvec::SmallVec::new()
        };
        let items: Arc<[InboundMessage]> =
            deliveries.iter().map(|entry| entry.item.clone()).collect();

        // Rides on the dispatched event so a consumer that the hook already
        // fed can skip re-materializing the batch.
        let mut hook_committed = false;
        let mut cleanup = None;
        let mut fingerprints =
            smallvec::SmallVec::<[(Option<DispatchFingerprint>, bool); 1]>::new();
        if journal {
            if dispatch_gate {
                fingerprints.reserve_exact(items.len());
            }
            let (stored, unique_ids) = match self.persist_pending_group(&pending, is_drain).await {
                Ok(stored) => stored,
                Err(error) => {
                    log::error!("Failed to buffer inbound occurrence group: {error:?}");
                    return PendingCommitOutcome::FAILED;
                }
            };
            if dispatch_gate {
                let mut scratch = Vec::new();
                for delivery in deliveries.iter() {
                    fingerprints.push((
                        (!crate::features::message_edit::carries_secret_encrypted(
                            &delivery.message,
                        ))
                        .then(|| {
                            MessageDispatch::fingerprint_into(&delivery.message, &mut scratch)
                        }),
                        delivery.storage_sender.is_some(),
                    ));
                }
            }
            drop(deliveries);
            // A failed flush reports not-durable so buffered receipts are held
            // back. The guard is still armed: the rows are in place and
            // re-storing them is idempotent (replace-into), so the restored
            // entries make the batch retryable THIS session — the retry
            // re-runs the full commit (rows → flush → hook → event → cleanup → ACK)
            // instead of parking the messages until a reconnect replay.
            if is_drain && !self.drain_signal_flush_reporting().await {
                return PendingCommitOutcome::FAILED;
            }
            // Rows durable and Signal flushed: from here on a cancelled
            // future must not restore the entries — redelivery replays from
            // the rows.
            reinsert.mark_durable();
            if !producer_recovery && (unique_ids || !has_physical_aliases(&stored)) {
                self.inbound_commit_batch.live_retention.stored(&pending);
            }

            // Use every original carrier, before projection deduplication can
            // collapse distinct history notifications to the same empty message.
            // The same journal supplies these bytes on redelivery after restart.
            if self.history_sync_durability_hook().is_some() {
                for delivery in pending.iter() {
                    let Some((_, carrier)) = &delivery.carrier else {
                        continue;
                    };
                    // Erase the already-boxed future so downstream Send proofs
                    // do not traverse history capture and its traced receipts
                    // through the send pipeline's Signal flush path.
                    let history_commit: wacore::runtime::BoxFuture<'_, _> =
                        Box::pin(self.commit_history_sync_carrier(&delivery.info, carrier.clone()));
                    if let Err(error) = history_commit.await {
                        log::warn!("History sync durability failed; withholding ACK: {error:?}");
                        return PendingCommitOutcome::BUFFERED;
                    }
                }
            }
            if !items.is_empty()
                && let Some(hook) = self.inbound_durability_hook()
            {
                let mut hook_future = std::pin::pin!(hook.on_messages(self.clone(), &items));
                let result = std::future::poll_fn(|cx| {
                    let previous = INBOUND_HOOK_CLIENT
                        .replace(Some(std::ptr::from_ref(self.as_ref()) as usize));
                    let _restore =
                        scopeguard::guard(previous, |previous| INBOUND_HOOK_CLIENT.set(previous));
                    hook_future.as_mut().poll(cx)
                })
                .await;
                if let Err(e) = result {
                    log::warn!(
                        "Inbound durability hook failed for batch of {}; suppressing acks for redelivery: {e:?}",
                        items.len()
                    );
                    return PendingCommitOutcome::BUFFERED;
                }
            }
            hook_committed = self.inbound_durability_hook.get().is_some();

            // A commit covering only a subset cannot delete prior failed
            // occurrences. Redelivery replays the complete retained group.
            if stored.iter().any(|row| !row.complete) {
                return PendingCommitOutcome::BUFFERED;
            }
            cleanup = Some(stored);
        } else {
            drop(deliveries);
            // No hook = at-most-once: the flush is the durable point, so a
            // failure restores the entries (guard still armed) for a retry.
            if is_drain && !self.drain_signal_flush_reporting().await {
                return PendingCommitOutcome::FAILED;
            }
        }

        reinsert.mark_durable();
        #[cfg(test)]
        self.inbound_commit_batch
            .publication_reached
            .store(true, Ordering::Release);
        // Admission and dispatch cannot yield after the commit boundary. Only
        // admission holds the cache lock; consumer callbacks never own it.
        let mut retained: Option<Vec<InboundMessage>> = None;
        let mut publication = PublicationGuard::default();
        // One encode buffer serves fingerprints not computed in the hook path.
        let mut encode_scratch = Vec::new();
        for (index, item) in items.iter().enumerate() {
            // A later PDO may carry another part under this id. Comparing it
            // without retaining plaintext requires this ordinary digest now.
            let (fingerprint, stored_replay) =
                fingerprints.get(index).copied().unwrap_or_else(|| {
                    (
                        (dispatch_gate
                            && !crate::features::message_edit::carries_secret_encrypted(
                                &item.message,
                            ))
                        .then(|| {
                            MessageDispatch::fingerprint_into(&item.message, &mut encode_scratch)
                        }),
                        false,
                    )
                });
            // Only retained-row replay skips a completed hook publication.
            // Fresh multipart occurrences still use ordinary admission.
            let suppress = stored_replay
                && fingerprint.is_some_and(|fp| self.completed_hook_publication(&item.info, &fp))
                || self.admit_producer_dispatch(
                    &item.info,
                    false,
                    fingerprint,
                    hook_committed,
                    producers.get(index).copied().flatten(),
                    &mut publication,
                );
            if suppress {
                retained.get_or_insert_with(|| items[..index].to_vec());
                self.duplicate_dispatch_suppressed
                    .fetch_add(1, Ordering::Relaxed);
                wacore::telemetry::recv("duplicate_resend");
            } else if let Some(retained) = &mut retained {
                retained.push(item.clone());
            }
        }
        let items = retained.map(Arc::from).unwrap_or(items);
        let mut unpublished = Some(items);
        // Schedule the acknowledgement before the synchronous event
        // callback can block or panic, but gate its send on mailbox
        // acceptance: the tracked task below only acks once this commit
        // (or the detached drain after a publication timeout) reports
        // acceptance, and fails the receipt scopes otherwise.
        let (ack_tx, ack_rx) = futures::channel::oneshot::channel::<Option<bool>>();
        let mut ack_tx = Some(ack_tx);
        let ack_tracked = {
            let client = Arc::downgrade(self);
            let connection = self.connection_shutdown_signal();
            // The ack task must not pin retention charges: admission for
            // the next stanza retries as soon as this commit returns, and
            // a queued task holding the batch would keep the budget full.
            let pending: Arc<[PendingDelivery]> = pending
                .iter()
                .map(|item| {
                    let mut item = item.clone();
                    item.retention = None;
                    item
                })
                .collect();
            self.outbound_flush.spawn(&*self.runtime, async move {
                let accepted = ack_rx.await.unwrap_or(Some(false));
                if accepted.is_none() {
                    // The commit acknowledged synchronously.
                    return;
                }
                if accepted == Some(false) {
                    Self::fail_pending_receipt_scopes(&pending);
                    return;
                }
                let Some(client) = client.upgrade() else {
                    return;
                };
                // Acceptance already completed the dispatch claim, so the
                // retained plaintext copy is spent even when the receipt
                // below is withheld for a retired connection: leaving it
                // would replay an accepted message on redelivery.
                client
                    .inbound_commit_batch
                    .clear_failed_publication(&pending);
                if connection.is_fired() && !client.shutdown_signal().is_fired() {
                    Self::fail_pending_receipt_scopes(&pending);
                    return;
                }
                let _children = client.outbound_flush.allow_children();
                client.acknowledge_pending_batch(&pending, acknowledge);
                if is_drain {
                    let infos: Vec<usize> = pending
                        .iter()
                        .map(|item| Arc::as_ptr(&item.info) as usize)
                        .collect();
                    client.flush_offline_receipts_for(&infos);
                }
            })
        };
        let had_cleanup = cleanup.is_some();
        if let Some(rows) = cleanup {
            // The hook has committed the complete batch. Publish and finalize
            // its dedup claims before the first destructive await: cleanup may
            // partially apply, return an error, or outlive a cancelled caller.
            // ACK remains gated by every conditional deletion succeeding.
            let (cleanup_tx, cleanup_rx) = futures::channel::oneshot::channel::<Option<bool>>();
            let (publish_outcome, returned_tx) = match unpublished.take() {
                Some(items) => {
                    self.publish_pending_messages_guaranteed(
                        items,
                        origin,
                        hook_committed,
                        Some(cleanup_tx),
                        None,
                    )
                    .await
                }
                None => (
                    wacore::types::events::SectionDrain::Accepted,
                    Some(cleanup_tx),
                ),
            };
            if publish_outcome == wacore::types::events::SectionDrain::Waiting
                && returned_tx.is_none()
            {
                // The detached drain owns the acceptance signal; cleanup
                // and the gated ACK follow it instead of failing the
                // receipt scope on the publication timeout.
                let client = Arc::downgrade(self);
                let pending_share = pending.share();
                let publication = std::mem::take(&mut publication);
                let ack_tx = ack_tx.take();
                let connection = self.connection_shutdown_signal();
                let guard = self.outbound_flush.try_track();
                self.runtime.spawn_detached(Box::pin(async move {
                    let guard = guard;
                    let mut cleanup_rx = cleanup_rx;
                    let accepted = {
                        use futures::FutureExt as _;
                        let cleanup = (&mut cleanup_rx).fuse();
                        let ended = wacore::runtime::wait_for_shutdown(&connection).fuse();
                        futures::pin_mut!(cleanup, ended);
                        futures::select_biased! {
                            accepted = cleanup => accepted.unwrap_or(Some(false)),
                            _ = ended => None,
                        }
                    };
                    if accepted.is_none() {
                        // The connection ended before acceptance, so the ack
                        // and journal cleanup are withheld. The retained
                        // event still drains across reconnects, though:
                        // keep the publication claim alive until it resolves
                        // so redelivery cannot publish a second copy.
                        if let Some(tx) = ack_tx {
                            let _ = tx.send(Some(false));
                        }
                        drop(guard);
                        if cleanup_rx.await.unwrap_or(Some(false)) == Some(true)
                            && let Some(client) = client.upgrade()
                        {
                            client.complete_dispatch_publication(
                                publication,
                                pending_share.iter().map(|item| &item.info),
                                false,
                            );
                            client
                                .inbound_commit_batch
                                .live_retention
                                .published(&pending_share);
                        }
                        return;
                    }
                    let _guard = guard;
                    let Some(client) = client.upgrade() else {
                        if let Some(tx) = ack_tx {
                            let _ = tx.send(Some(false));
                        }
                        return;
                    };
                    if accepted != Some(true) {
                        if let Some(tx) = ack_tx {
                            let _ = tx.send(Some(false));
                        }
                        return;
                    }
                    client.complete_dispatch_publication(
                        publication,
                        pending_share.iter().map(|item| &item.info),
                        false,
                    );
                    client
                        .inbound_commit_batch
                        .live_retention
                        .published(&pending_share);
                    let ok = client
                        .cleanup_pending_group(rows, pending_share.clone())
                        .await
                        .is_ok();
                    if let Some(tx) = ack_tx {
                        let _ = tx.send(Some(ok));
                    }
                }));
                return PendingCommitOutcome::BUFFERED;
            }
            drop(cleanup_rx);
            if publish_outcome == wacore::types::events::SectionDrain::Dropped {
                if let Some(tx) = ack_tx.take() {
                    let _ = tx.send(Some(false));
                }
                return PendingCommitOutcome::BUFFERED;
            }
            if publish_outcome == wacore::types::events::SectionDrain::Waiting {
                drop(rows);
            } else {
                self.complete_dispatch_publication(
                    std::mem::take(&mut publication),
                    pending.iter().map(|item| &item.info),
                    false,
                );
                self.inbound_commit_batch.live_retention.published(&pending);
                match self.cleanup_pending_group(rows, pending.share()).await {
                    Ok(()) => {}
                    Err(error) => {
                        log::warn!(
                            "Pending occurrence cleanup conflict; suppressing ACK: {error:?}"
                        );
                        if let Some(tx) = ack_tx.take() {
                            let _ = tx.send(Some(false));
                        }
                        return PendingCommitOutcome::BUFFERED;
                    }
                }
            }
        }
        if !had_cleanup && unpublished.is_some() {
            self.inbound_commit_batch
                .retain_failed_publication(&pending);
        }
        let accepted = match unpublished {
            Some(items) => {
                // Shutdown is not mailbox acceptance: a retained event
                // the consumer never took must keep its receipt
                // withheld so the server redelivers it, instead of the
                // acknowledgement clearing the failed-publication
                // plaintext for an event dropped with the client.
                let (outcome, tx) = self
                    .publish_pending_messages_guaranteed(
                        items,
                        origin,
                        hook_committed,
                        ack_tx.take(),
                        Some((&mut publication, &pending)),
                    )
                    .await;
                ack_tx = tx;
                outcome == wacore::types::events::SectionDrain::Accepted
            }
            None => true,
        };
        if let Some(tx) = ack_tx.take() {
            if accepted {
                // The ack task above is tracked until `tx` resolves, so a
                // shutdown that closed the scope after publication is still
                // flushing on that guard: this synchronous ack is its child,
                // exactly like the ack task's own late path. Without this,
                // the receipt admission raced the close and was dropped
                // while the flush reported Completed.
                let _children = ack_tracked.then(|| self.outbound_flush.allow_children());
                self.acknowledge_pending_batch(&pending, acknowledge);
                if is_drain {
                    self.flush_offline_receipts();
                }
                let _ = tx.send(None);
            } else {
                let _ = tx.send(Some(false));
            }
        }
        if accepted {
            self.inbound_commit_batch.clear_failed_delivered(&pending);
            let siblings = self.inbound_commit_batch.take_failed_siblings(&pending);
            if !siblings.is_empty() {
                let client = Arc::downgrade(self);
                let completed = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let completed_guard = Arc::clone(&completed);
                let guard = scopeguard::guard(siblings.clone(), move |entries| {
                    if !completed_guard.load(Ordering::Acquire)
                        && let Some(client) = client.upgrade()
                    {
                        client
                            .inbound_commit_batch
                            .retain_failed_publication(&entries);
                    }
                });
                Box::pin(self.replay_pending_batch(Arc::from(siblings), true)).await;
                completed.store(true, Ordering::Release);
                scopeguard::ScopeGuard::into_inner(guard);
            }
            self.complete_dispatch_publication(
                publication,
                pending.iter().map(|item| &item.info),
                false,
            );
        } else {
            // Empty when the detached drain owns the claim; dropping a
            // live guard abandons it so redelivery can publish again.
            drop(publication);
        }
        if accepted {
            PendingCommitOutcome::DELIVERED
        } else {
            PendingCommitOutcome::BUFFERED
        }
    }

    /// Publish one committed batch inside a guaranteed section and wait for
    /// every interested mailbox to accept it.
    ///
    /// When the bounded wait times out, the detached drain owns both the
    /// acceptance signal and, if the caller hands it over, the
    /// publication guard: late acceptance must complete the dispatch
    /// claim, or a redelivery after a lost receipt duplicates a message
    /// the consumer already accepted. Synchronous outcomes leave the
    /// guard with the caller. The journal caller passes `None` because
    /// its cleanup task completes the claim instead.
    #[inline(never)]
    async fn publish_pending_messages_guaranteed(
        self: &Arc<Self>,
        items: Arc<[InboundMessage]>,
        origin: BatchOrigin,
        hook_committed: bool,
        ack_tx: Option<futures::channel::oneshot::Sender<Option<bool>>>,
        publication: Option<(&mut PublicationGuard, &[PendingDelivery])>,
    ) -> (
        wacore::types::events::SectionDrain,
        Option<futures::channel::oneshot::Sender<Option<bool>>>,
    ) {
        if items.is_empty() {
            return (wacore::types::events::SectionDrain::Accepted, ack_tx);
        }
        let section = self.core.event_bus.begin_guaranteed_section();
        self.publish_pending_messages(items, origin, hook_committed);
        let mut section = section;
        match section.completed_outcome() {
            Some(outcome @ wacore::types::events::SectionDrain::Accepted) => (outcome, ack_tx),
            Some(outcome @ wacore::types::events::SectionDrain::Dropped) => (outcome, ack_tx),
            _ => {
                let outcome = self
                    .drain_guaranteed_section_bounded_outcome(
                        &mut section,
                        std::time::Duration::from_secs(1),
                        true,
                    )
                    .await;
                if outcome == wacore::types::events::SectionDrain::Waiting {
                    // Weak: a detached drain must not keep the client
                    // alive past the host dropping its last reference.
                    let client = Arc::downgrade(self);
                    let (publication, infos) = match publication {
                        Some((guard, pending)) => (
                            Some(std::mem::take(guard)),
                            pending.iter().map(|item| Arc::clone(&item.info)).collect(),
                        ),
                        None => (None, Vec::new()),
                    };
                    // Tracked by the outbound flush scope when it
                    // still accepts work: shutdown must wait this
                    // drain (and the acknowledgement it gates) before
                    // closing the socket. A scope already closed by a
                    // pause or reconnect must not silently drop the
                    // publisher, so the drain runs detached then.
                    let guard = self.outbound_flush.try_track();
                    self.runtime.spawn_detached(Box::pin(async move {
                        let _guard = guard;
                        let mut ack_tx = ack_tx;
                        let mut section = section;
                        let mut publication = publication;
                        loop {
                            let Some(client) = client.upgrade() else {
                                return;
                            };
                            if client.shutdown_signal().is_fired() {
                                // One final bounded attempt inside
                                // the shutdown flush window: a
                                // consumer draining during shutdown
                                // still accepts, and only a mailbox
                                // that stays full withholds the
                                // receipt for redelivery. Shutdown
                                // itself is not acceptance, so the
                                // claim completes only on Accepted;
                                // otherwise the guard drops
                                // uncompleted and redelivery may
                                // publish again.
                                let outcome = client
                                    .drain_guaranteed_section_bounded_outcome(
                                        &mut section,
                                        std::time::Duration::from_secs(1),
                                        true,
                                    )
                                    .await;
                                if outcome == wacore::types::events::SectionDrain::Accepted
                                    && let Some(publication) = publication.take()
                                {
                                    client.complete_dispatch_publication(
                                        publication,
                                        infos.iter(),
                                        false,
                                    );
                                }
                                if let Some(tx) = ack_tx.take() {
                                    let _ = tx.send(Some(
                                        outcome == wacore::types::events::SectionDrain::Accepted,
                                    ));
                                }
                                return;
                            }
                            match client
                                .drain_guaranteed_section_bounded_outcome(
                                    &mut section,
                                    std::time::Duration::from_secs(5),
                                    false,
                                )
                                .await
                            {
                                wacore::types::events::SectionDrain::Accepted => {
                                    // Complete before signalling: the
                                    // receipt and any redelivery race
                                    // the claim, not the mailbox.
                                    if let Some(publication) = publication.take() {
                                        client.complete_dispatch_publication(
                                            publication,
                                            infos.iter(),
                                            false,
                                        );
                                    }
                                    if let Some(tx) = ack_tx.take() {
                                        let _ = tx.send(Some(true));
                                    }
                                    return;
                                }
                                wacore::types::events::SectionDrain::Dropped => {
                                    if let Some(tx) = ack_tx.take() {
                                        let _ = tx.send(Some(false));
                                    }
                                    return;
                                }
                                wacore::types::events::SectionDrain::Waiting => {}
                            }
                            // Yield between retries: a shutdown
                            // drain returns immediately, and this
                            // loop must never spin a worker.
                            let runtime = client.runtime.clone();
                            drop(client);
                            runtime.sleep(std::time::Duration::from_millis(50)).await;
                        }
                    }));
                    (outcome, None)
                } else {
                    (outcome, ack_tx)
                }
            }
        }
    }

    /// Acknowledge every entry of a committed batch, deduplicating the
    /// receipt stanzas a multipart batch would otherwise repeat. The
    /// single-entry batch skips the dedup set entirely.
    #[inline(never)]
    fn acknowledge_pending_batch(self: &Arc<Self>, pending: &[PendingDelivery], acknowledge: bool) {
        match pending {
            [] => {}
            [item] => self.acknowledge_pending_delivery(item, acknowledge, &mut None),
            entries => {
                let mut sent = Some(std::collections::HashSet::with_capacity(entries.len()));
                for item in entries {
                    self.acknowledge_pending_delivery(item, acknowledge, &mut sent);
                }
            }
        }
    }

    /// Fail the receipt scopes of a batch whose publication was not
    /// accepted, so no receipt is marshaled for an unseen message.
    #[inline(never)]
    fn fail_pending_receipt_scopes(pending: &[PendingDelivery]) {
        for item in pending {
            if item.receipt_pending
                && let Some(scope) = &item.receipt
            {
                scope.delivery_dropped();
            }
        }
    }

    fn acknowledge_pending_delivery(
        self: &Arc<Self>,
        item: &PendingDelivery,
        acknowledge: bool,
        sent: &mut Option<std::collections::HashSet<DispatchKey>>,
    ) {
        // The scope belongs to this arrival, including after cancellation.
        // Never redirect a late commit into another attempt's scope.
        let send = match &item.receipt {
            Some(scope) if item.receipt_pending => scope.delivery_committed(acknowledge),
            Some(scope) => acknowledge && !scope.defer(),
            None => {
                if acknowledge
                    && sent
                        .as_mut()
                        .is_none_or(|sent| sent.insert(Self::dispatch_key(&item.info)))
                {
                    self.ack_received_message(&item.info);
                }
                false
            }
        };
        if send
            && sent
                .as_mut()
                .is_none_or(|sent| sent.insert(Self::dispatch_key(&item.info)))
        {
            self.ack_received_message_unscoped(&item.info);
        }
    }

    #[inline(never)]
    fn publish_pending_messages(
        &self,
        items: Arc<[InboundMessage]>,
        origin: BatchOrigin,
        hook_committed: bool,
    ) {
        if items.is_empty() {
            return;
        }
        self.core.event_bus.dispatch(Event::Messages(
            MessageBatch::builder()
                .messages(items.clone())
                .origin(origin)
                .hook_committed(hook_committed)
                .build(),
        ));
        // Typed events ride the same commit as `Event::Messages`, so a
        // duplicate the probe suppresses or a message whose commit failed
        // never surfaces one. Emitting from the plaintext handler would
        // publish before either gate.
        for item in items.iter() {
            if let Some(update) = chat_theme_update(item) {
                self.core.event_bus.dispatch(update);
            }
        }
    }
}

/// The typed event for a committed `CHAT_THEME_SETTING` protocol message,
/// or `None` for every other message.
///
/// Shared themes exist for DMs and groups only. A status stanza can carry a
/// group chat in `source.chat`, so it is excluded by the stanza flag rather
/// than by the chat JID.
pub(crate) fn chat_theme_update(item: &InboundMessage) -> Option<Event> {
    let info = &item.info;
    if info.is_status_stanza {
        return None;
    }
    let chat = &info.source.chat;
    if !(chat.is_group() || chat.server.is_pn_family() || chat.server.is_lid_family()) {
        return None;
    }
    // The ordinary receive path unwraps `device_sent_message` before the
    // commit batcher, but PDO recovery hands over the raw recovered message,
    // so a self-sent theme can still arrive wrapped. Look through the
    // wrapper instead of requiring every publisher to unwrap first.
    let protocol = item.message.protocol_message.as_option().or_else(|| {
        item.message
            .device_sent_message
            .as_option()?
            .message
            .as_option()?
            .protocol_message
            .as_option()
    });
    let setting = protocol
        .filter(|protocol| {
            protocol.r#type == Some(wa::message::protocol_message::Type::ChatThemeSetting)
        })?
        .chat_theme_setting
        .as_option()?;
    let clear_theme = setting.clear_theme == Some(true);
    Some(Event::ChatThemeUpdate(Box::new(
        wacore::types::events::ChatThemeUpdate::builder()
            .chat(chat.clone())
            .sender(info.source.sender.clone())
            .message_id(info.id.clone())
            .timestamp(info.timestamp)
            .maybe_setting_timestamp_ms(setting.setting_timestamp_ms)
            .clear_theme(clear_theme)
            .maybe_theme(
                (!clear_theme)
                    .then(|| wacore::types::chat_theme::ChatTheme::from_proto(setting))
                    .flatten(),
            )
            .is_from_me(info.source.is_from_me)
            .build(),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::create_test_client_with_failing_http;
    use crate::types::durability_hook::InboundDurabilityHook;
    use crate::types::message::{MessageInfo, MessageSource};
    use std::sync::Mutex;
    use std::time::Duration;
    use wacore::types::events::ChannelEventHandler;

    struct RecordingHook {
        batches: Mutex<Vec<Vec<String>>>,
    }

    #[async_trait::async_trait]
    impl InboundDurabilityHook for RecordingHook {
        async fn on_messages(
            &self,
            _client: Arc<Client>,
            batch: &[InboundMessage],
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            self.batches
                .lock()
                .expect("hook lock")
                .push(batch.iter().map(|m| m.info.id.to_string()).collect());
            Ok(())
        }
    }

    fn item(id: &str) -> InboundMessage {
        InboundMessage::builder()
            .message(Arc::new({
                let mut proto_fixture = wa::Message::default();
                proto_fixture.conversation = Some(format!("text {id}"));
                proto_fixture
            }))
            .info(Arc::new(MessageInfo {
                id: id.into(),
                source: MessageSource {
                    chat: "100@g.us".parse().unwrap(),
                    sender: "200@s.whatsapp.net".parse().unwrap(),
                    ..Default::default()
                },
                ..Default::default()
            }))
            .build()
    }

    fn chat_theme_item(chat: &str, is_status_stanza: bool) -> InboundMessage {
        InboundMessage::builder()
            .message(Arc::new({
                let mut message = wa::Message::default();
                message.protocol_message = waproto::protobuf::MessageField::some({
                    let mut protocol = wa::message::ProtocolMessage::default();
                    protocol.r#type = Some(wa::message::protocol_message::Type::ChatThemeSetting);
                    protocol.chat_theme_setting = waproto::protobuf::MessageField::some({
                        let mut setting = wa::message::ChatThemeSetting::default();
                        setting.color_scheme_id = Some("Emerald".into());
                        setting
                    });
                    protocol
                });
                message
            }))
            .info(Arc::new(MessageInfo {
                id: "THEME".into(),
                source: MessageSource {
                    chat: chat.parse().unwrap(),
                    sender: "200@s.whatsapp.net".parse().unwrap(),
                    ..Default::default()
                },
                is_status_stanza,
                ..Default::default()
            }))
            .build()
    }

    #[test]
    fn chat_theme_update_requires_a_dm_or_group_setting() {
        let Some(Event::ChatThemeUpdate(update)) =
            chat_theme_update(&chat_theme_item("100@g.us", false))
        else {
            panic!("a group setting must dispatch");
        };
        assert_eq!(update.message_id.as_str(), "THEME");
        let group: Jid = "100@g.us".parse().unwrap();
        assert_eq!(update.chat, group);
        assert!(!update.clear_theme);
        assert!(update.theme.is_some());

        // PDO recovery does not unwrap `device_sent_message`, so a self-sent
        // setting can reach here still wrapped.
        let mut wrapped = chat_theme_item("100@g.us", false);
        wrapped.message = Arc::new(wacore::messages::wrap_device_sent(
            (*wrapped.message).clone(),
            "100@g.us".into(),
        ));
        assert!(matches!(
            chat_theme_update(&wrapped),
            Some(Event::ChatThemeUpdate(_))
        ));

        // A group status carries a group chat but changes no chat's theme.
        assert!(chat_theme_update(&chat_theme_item("100@g.us", true)).is_none());
        assert!(chat_theme_update(&chat_theme_item("100@newsletter", false)).is_none());
        assert!(chat_theme_update(&item("plain text")).is_none());
    }

    #[derive(Clone, Copy)]
    enum HookDeviceLookup {
        Metadata,
        Rotation,
        MappedMetadata,
        MappedReset,
        StoredMapping,
    }

    /// A metadata-only lookup for a user outside this batch must not try to
    /// acquire the single processing permit already held by the hook's caller.
    async fn hook_lookup_during_drain(case: HookDeviceLookup) {
        use crate::test_utils::{answer_iq, create_iq_test_client, decode_sent_iq};
        use std::time::Duration;
        use wacore_binary::builder::NodeBuilder;
        let recovery = matches!(case, HookDeviceLookup::Rotation);
        let mapping = matches!(
            case,
            HookDeviceLookup::MappedMetadata | HookDeviceLookup::MappedReset
        );
        let reset = matches!(case, HookDeviceLookup::MappedReset);
        let stored_mapping = matches!(case, HookDeviceLookup::StoredMapping);
        struct LookupHook {
            user: Jid,
            expect_error: bool,
            force_refresh: bool,
            stored_mapping: bool,
        }
        #[async_trait::async_trait]
        impl InboundDurabilityHook for LookupHook {
            async fn on_messages(
                &self,
                client: Arc<Client>,
                batch: &[InboundMessage],
            ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
                assert!(
                    batch
                        .iter()
                        .all(|message| message.info.source.sender != self.user)
                );
                if self.stored_mapping {
                    client
                        .add_lid_pn_mapping(
                            "100000000000195",
                            &self.user.user,
                            crate::lid_pn_cache::LearningSource::Usync,
                        )
                        .await?;
                    return Ok(());
                }
                let result: anyhow::Result<Vec<Jid>> = if self.force_refresh {
                    client
                        .refresh_user_devices(vec![self.user.clone()])
                        .await
                        .map_err(Into::into)
                } else {
                    client
                        .signal()
                        .get_user_devices(std::slice::from_ref(&self.user))
                        .await
                        .map_err(Into::into)
                };
                if self.expect_error {
                    let error = result.unwrap_err();
                    assert!(
                        error
                            .to_string()
                            .contains("cannot run inside an inbound durability hook"),
                        "{error:#}"
                    );
                    return Err(error.into());
                }
                let devices = result?;
                assert_eq!(devices, vec![self.user.clone()]);
                Ok(())
            }
        }
        let (client, transport) = create_iq_test_client().await;
        let user = Jid::pn("12025550195");
        client
            .inbound_durability_hook
            .set(Arc::new(LookupHook {
                user: user.clone(),
                expect_error: recovery || reset,
                force_refresh: reset,
                stored_mapping,
            }))
            .ok()
            .unwrap();
        let old = wacore::libsignal::protocol::KeyPair::generate(&mut rand::make_rng::<
            rand::rngs::StdRng,
        >());
        if recovery || stored_mapping {
            client
                .signal_cache
                .put_identity(
                    &user.to_protocol_address(),
                    old.public_key.public_key_bytes(),
                )
                .await;
        }
        if reset {
            crate::test_utils::seed_adv_primary(&client, &user).await;
            client
                .update_device_list(wacore::store::traits::DeviceListRecord {
                    user: user.user.as_str().into(),
                    devices: [
                        wacore::store::traits::DeviceInfo::new(0, None),
                        wacore::store::traits::DeviceInfo::new(3, Some(1)),
                    ]
                    .into(),
                    raw_id: Some(1),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                })
                .await
                .unwrap();
        }
        let before_anchor = client.cached_adv_account_identity(&user).await.unwrap();
        client.enter_drain_mode_for_tests();
        let commit = {
            let client = client.clone();
            tokio::spawn(async move {
                let _permit = client.acquire_message_processing_permit().await;
                client
                    .commit_pending_batch_result(
                        vec![PendingDelivery::from(item("HOOK_DEVICE_LOOKUP"))].into(),
                        BatchOrigin::OfflineDrain,
                        None,
                        true,
                    )
                    .await
            })
        };
        if stored_mapping {
            let outcome = tokio::time::timeout(Duration::from_secs(5), commit)
                .await
                .expect("public mapping must finish while the hook owns the drain permit")
                .unwrap();
            assert!(outcome.persisted && outcome.delivered);
            assert!(
                client
                    .lid_pn_cache
                    .is_persisted(&user.user, "100000000000195")
                    .await
            );
            // Alias migration uses the ordinary per-address session guards;
            // unlike key recovery it does not acquire the processing permit.
            assert!(
                client
                    .cached_adv_account_identity(&user)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(
                client
                    .cached_adv_account_identity(&Jid::lid("100000000000195"))
                    .await
                    .unwrap(),
                before_anchor
            );
            return;
        }
        let iq = decode_sent_iq(&transport, 0).await;
        let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
        let mut devices = vec![NodeBuilder::new("device").attr("id", "0").build()];
        if recovery || reset {
            devices.push(
                NodeBuilder::new("device")
                    .attr("id", "2")
                    .attr("key-index", "1")
                    .build(),
            );
        }
        let mut children = vec![NodeBuilder::new("device-list").children(devices).build()];
        if recovery || reset {
            let mut details = wa::ADVKeyIndexList::default();
            details.raw_id = Some(if reset { 2 } else { 1 });
            details.timestamp = Some(100);
            details.current_index = Some(1);
            details.valid_indexes = vec![1];
            children.push(
                NodeBuilder::new("key-index-list")
                    .attr("ts", "100")
                    .bytes(crate::test_utils::sign_adv_key_index(
                        waproto::codec::adv_key_index_list_to_vec(&details),
                    ))
                    .build(),
            );
        }
        let lid = Jid::lid("100000000000195");
        let mut user_children = vec![NodeBuilder::new("devices").children(children).build()];
        if mapping {
            user_children.push(NodeBuilder::new("lid").attr("val", lid.to_string()).build());
        }
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("usync")
                .children([NodeBuilder::new("list")
                    .children([NodeBuilder::new("user")
                        .attr("jid", user.to_string())
                        .children(user_children)
                        .build()])
                    .build()])
                .build()])
            .build();
        answer_iq(&client, &id, &response).await;
        if recovery {
            let iq = decode_sent_iq(&transport, 1).await;
            let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
            answer_iq(&client, &id, &response).await;
        }
        let outcome = tokio::time::timeout(Duration::from_secs(5), commit)
            .await
            .expect("hook lookup must finish while it owns the drain permit")
            .unwrap();
        assert!(outcome.persisted);
        assert_eq!(outcome.delivered, !(recovery || reset));
        if recovery || reset {
            assert_eq!(
                client.cached_adv_account_identity(&user).await.unwrap(),
                before_anchor
            );
            assert_eq!(
                transport.sent().len(),
                if recovery { 2 } else { 1 },
                "hook must not start a detached key-recovery worker"
            );
            assert!(
                client
                    .lid_pn_cache
                    .get_current_lid(&user.user)
                    .await
                    .is_none()
            );
        } else {
            assert!(client.load_device_record(&user.user).await.is_some());
            if mapping {
                assert_eq!(
                    client
                        .lid_pn_cache
                        .get_current_lid(&user.user)
                        .await
                        .as_deref(),
                    Some(lid.user.as_str())
                );
                assert!(
                    client
                        .persistence_manager
                        .backend()
                        .get_lid_mapping(&lid.user)
                        .await
                        .unwrap()
                        .is_some()
                );
            }
        }
        client.ensure_signal_maintenance_context().unwrap();
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn adv_review_round2_peer_reset_preflights_before_learning_other_mapping() {
        use crate::test_utils::{answer_iq, create_iq_test_client, decode_sent_iq};
        use std::time::Duration;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        use wacore::types::jid::JidExt as _;
        use wacore_binary::builder::NodeBuilder;

        struct TwoUserHook(Vec<Jid>);
        #[async_trait::async_trait]
        impl InboundDurabilityHook for TwoUserHook {
            async fn on_messages(
                &self,
                client: Arc<Client>,
                _: &[InboundMessage],
            ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
                let error = client
                    .refresh_user_devices(self.0.clone())
                    .await
                    .unwrap_err();
                assert!(
                    error
                        .to_string()
                        .contains("cannot run inside an inbound durability hook"),
                    "{error:#}"
                );
                Err(error.into())
            }
        }

        for in_hook in [true, false] {
            let (client, transport) = create_iq_test_client().await;
            let phone = Jid::pn("12025550167");
            let lid = Jid::lid("100000000000267");
            let peer = Jid::pn("12025550168");
            let users = vec![phone.clone(), peer.clone()];
            if in_hook {
                client
                    .inbound_durability_hook
                    .set(Arc::new(TwoUserHook(users.clone())))
                    .ok()
                    .unwrap();
                client.enter_drain_mode_for_tests();
            }
            let operation = {
                let client = client.clone();
                tokio::spawn(async move {
                    if in_hook {
                        let _permit = client.acquire_message_processing_permit().await;
                        let outcome = client
                            .commit_pending_batch_result(
                                vec![PendingDelivery::from(item("ROUND2_PEER_RESET"))].into(),
                                BatchOrigin::OfflineDrain,
                                None,
                                true,
                            )
                            .await;
                        assert!(outcome.persisted);
                        Ok(outcome.delivered)
                    } else {
                        client.refresh_user_devices(users).await.map(|_| true)
                    }
                })
            };
            let iq = decode_sent_iq(&transport, 0).await;
            crate::test_utils::seed_adv_primary(&client, &peer).await;
            client
                .update_device_list(DeviceListRecord {
                    user: peer.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(3, Some(1))].into(),
                    raw_id: Some(1),
                    timestamp: 1,
                    phash: None,
                })
                .await
                .unwrap();
            let old_device = peer.with_device(3);
            let old_address = old_device.to_protocol_address();
            let old_device_key = old_device.to_string();
            let old_session = crate::test_utils::synthetic_serialized_session(73, None);
            let backend = client.persistence_manager.backend();
            backend
                .put_session(old_address.as_str(), &old_session)
                .await
                .unwrap();
            assert!(
                client
                    .signal_cache
                    .peek_session(&old_address, backend.as_ref())
                    .await
                    .unwrap()
                    .is_some()
            );
            let group = "12025550108-1@g.us";
            backend
                .set_sender_key_status(group, &[(&old_device_key, true)])
                .await
                .unwrap();
            let mut details = wa::ADVKeyIndexList::default();
            details.raw_id = Some(2);
            details.timestamp = Some(100);
            details.current_index = Some(1);
            details.valid_indexes = vec![1];
            let response = NodeBuilder::new("iq")
                .attr("type", "result")
                .children([NodeBuilder::new("usync")
                    .children([NodeBuilder::new("list")
                        .children([
                            NodeBuilder::new("user")
                                .attr("jid", phone.to_string())
                                .children([
                                    NodeBuilder::new("lid").attr("val", lid.to_string()).build(),
                                    NodeBuilder::new("devices")
                                        .children([NodeBuilder::new("device-list")
                                            .children([NodeBuilder::new("device")
                                                .attr("id", "0")
                                                .build()])
                                            .build()])
                                        .build(),
                                ])
                                .build(),
                            NodeBuilder::new("user")
                                .attr("jid", peer.to_string())
                                .children([NodeBuilder::new("devices")
                                    .children([
                                        NodeBuilder::new("device-list")
                                            .children([
                                                NodeBuilder::new("device").attr("id", "0").build(),
                                                NodeBuilder::new("device")
                                                    .attr("id", "2")
                                                    .attr("key-index", "1")
                                                    .build(),
                                            ])
                                            .build(),
                                        NodeBuilder::new("key-index-list")
                                            .attr("ts", "100")
                                            .bytes(crate::test_utils::sign_adv_key_index(
                                                waproto::codec::adv_key_index_list_to_vec(&details),
                                            ))
                                            .build(),
                                    ])
                                    .build()])
                                .build(),
                        ])
                        .build()])
                    .build()])
                .build();
            let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
            answer_iq(&client, &id, &response).await;
            // The concurrent registry publication makes the first response
            // stale. Answer its legitimate retry with the same full batch.
            let retry = tokio::time::timeout(Duration::from_secs(5), decode_sent_iq(&transport, 1))
                .await
                .unwrap();
            assert!(client.device_list_identity_alias(&phone).await.is_none());
            let id = retry
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            answer_iq(&client, &id, &response).await;
            let delivered = tokio::time::timeout(Duration::from_secs(5), operation)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(delivered, !in_hook);
            let backend = client.persistence_manager.backend();
            assert_eq!(
                backend
                    .get_session(old_address.as_str())
                    .await
                    .unwrap()
                    .as_deref(),
                in_hook.then_some(old_session.as_slice()),
                "rejected hook admission must preserve the companion session"
            );
            assert_eq!(
                client
                    .signal_cache
                    .peek_session(&old_address, backend.as_ref())
                    .await
                    .unwrap()
                    .is_some(),
                in_hook
            );
            assert_eq!(
                backend.get_sender_key_devices(group).await.unwrap(),
                if in_hook {
                    vec![(old_device_key, true)]
                } else {
                    Vec::new()
                },
                "rejected hook admission must preserve sender-key distribution tracking"
            );
            assert_eq!(
                client.device_list_identity_alias(&phone).await.is_some(),
                !in_hook,
                "a hook rejected for the independent peer must not publish the other mapping"
            );
            assert_eq!(
                backend.get_lid_mapping(&lid.user).await.unwrap().is_some(),
                !in_hook
            );
            assert_eq!(
                backend.get_pn_mapping(&phone.user).await.unwrap().is_some(),
                !in_hook
            );
            let record = client.load_device_record_for_jid(&peer).await.unwrap();
            assert_eq!(record.raw_id, Some(if in_hook { 1 } else { 2 }));
            assert_eq!(
                record
                    .devices
                    .iter()
                    .map(|d| d.device_id())
                    .collect::<Vec<_>>(),
                if in_hook { vec![0, 3] } else { vec![0, 2] }
            );
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn offline_durability_hook_can_resolve_an_uncached_ordinary_user() {
        hook_lookup_during_drain(HookDeviceLookup::Metadata).await;
    }

    #[tokio::test]
    async fn offline_durability_hook_recovery_fails_without_stalling_or_changing_trust() {
        hook_lookup_during_drain(HookDeviceLookup::Rotation).await;
    }

    #[tokio::test]
    async fn public_mapping_finishes_inside_the_durability_hook() {
        hook_lookup_during_drain(HookDeviceLookup::StoredMapping).await;
    }

    #[tokio::test]
    async fn offline_durability_hook_can_resolve_a_new_mapping_without_reentering_the_permit() {
        hook_lookup_during_drain(HookDeviceLookup::MappedMetadata).await;
    }

    #[tokio::test]
    async fn mapped_reset_cannot_escape_hook_admission_through_an_owned_worker() {
        hook_lookup_during_drain(HookDeviceLookup::MappedReset).await;
    }

    /// Failed drain admission must propagate through the real dispatcher, so
    /// acknowledging the device notification cannot discard its unapplied work.
    #[tokio::test]
    async fn device_notification_maintenance_failure_withholds_transport_ack() {
        use crate::test_utils::{
            create_iq_test_client, node_to_owned_ref, wait_for_outbound_tasks,
        };
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        use wacore_binary::builder::NodeBuilder;
        for operation in ["add", "remove"] {
            let (client, transport) = create_iq_test_client().await;
            let user = Jid::pn("12025550199");
            crate::test_utils::seed_adv_primary(&client, &user).await;
            client
                .update_device_list(DeviceListRecord {
                    user: user.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                    raw_id: Some(1),
                    timestamp: 1,
                    phash: None,
                })
                .await
                .unwrap();
            client.enter_drain_mode_for_tests();
            client
                .inbound_commit_batch
                .fail_flushes
                .store(true, Ordering::Release);
            let _ = client.enqueue_inbound_commit(
                PendingDelivery::from(item("DEVICE_NOTIFY_PENDING")),
                false,
                None,
            );
            let mut details = wa::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.current_index = Some(1);
            details.valid_indexes = vec![1];
            let signed = crate::test_utils::sign_adv_key_index(
                waproto::codec::adv_key_index_list_to_vec(&details),
            );
            let device = user.with_device(if operation == "add" { 8 } else { 7 });
            let node = NodeBuilder::new("notification")
                .attr("type", "devices")
                .attr("id", "DEVICE_NOTIFY_RETRY")
                .attr("from", user.to_string())
                .children([NodeBuilder::new(operation)
                    .children([
                        NodeBuilder::new("device")
                            .attr("jid", device.to_string())
                            .attr("key-index", "1")
                            .build(),
                        NodeBuilder::new("key-index-list")
                            .attr("ts", "100")
                            .bytes(signed)
                            .build(),
                    ])
                    .build()])
                .build();
            tokio::time::timeout(
                Duration::from_secs(5),
                client.process_node(node_to_owned_ref(&node)),
            )
            .await
            .unwrap();
            wait_for_outbound_tasks(&client).await;
            assert!(
                transport.sent().is_empty(),
                "failed {operation} must not be ACKed"
            );
            let record = client.load_device_record(&user.user).await.unwrap();
            assert_eq!(record.devices.len(), 2);
            assert!(record.devices.iter().any(|device| device.device_id() == 7));
            assert!(client.inbound_commit_batch.has_entries());
            client.signal_shutdown_sync();
        }
    }

    async fn capture_pending_receipts(
        client: &Arc<Client>,
    ) -> Arc<crate::transport::mock::CapturingMockTransport> {
        let transport = Arc::new(crate::transport::mock::CapturingMockTransport::new());
        let socket = crate::socket::NoiseSocket::new(
            Arc::new(crate::runtime_impl::TokioRuntime),
            transport.clone(),
            wacore::handshake::NoiseCipher::new(&[0; 32]).unwrap(),
            wacore::handshake::NoiseCipher::new(&[0; 32]).unwrap(),
        );
        *client.noise_socket.lock().unwrap() = Some(Arc::new(socket));
        client.set_connected_for_test(true);
        super::super::tests::seed_test_pn(client).await;
        transport
    }

    #[tokio::test]
    async fn raw_pending_completed_hook_claim_preserves_fresh_multipart() {
        let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let client = crate::test_utils::create_test_client_with_backend(backend).await;
        let hook = Arc::new(RecordingHook {
            batches: Mutex::new(Vec::new()),
        });
        client
            .inbound_durability_hook
            .set(hook.clone())
            .ok()
            .unwrap();
        let (handler, rx) = ChannelEventHandler::new();
        client.core.event_bus.subscribe_handler(handler).detach();
        let original = item("FRESH_MULTIPART");
        let producer = raw_pending::StanzaOrigin::new();
        let bytes = bytes::Bytes::from(waproto::codec::message_to_vec(&original.message));
        let part = |position| {
            let mut delivery = PendingDelivery::from(original.clone());
            delivery.origin = Some(raw_pending::DeliveryOrigin {
                stanza: producer,
                position,
            });
            delivery.carrier = Some((Some(position as u32), bytes.clone()));
            delivery
        };
        assert!(
            client
                .commit_pending_batch_result(
                    vec![part(0), part(1)].into(),
                    BatchOrigin::OfflineDrain,
                    None,
                    false
                )
                .await
                .delivered
        );
        let event = rx.try_recv().unwrap();
        let Event::Messages(batch) = event.as_ref() else {
            panic!("expected message batch")
        };
        assert_eq!(
            batch.len(),
            2,
            "equal parts within one producer are not repeats"
        );
        assert_eq!(hook.batches.lock().unwrap()[0].len(), 2);
        assert!(
            client
                .commit_pending_batch_result(vec![part(2)].into(), BatchOrigin::Live, None, false)
                .await
                .delivered
        );
        let event = rx.try_recv().unwrap();
        let Event::Messages(batch) = event.as_ref() else {
            panic!("expected message batch")
        };
        assert_eq!(
            batch.len(),
            1,
            "a fresh later part must survive the completed hook claim"
        );
        assert_eq!(hook.batches.lock().unwrap()[1].len(), 1);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn raw_pending_partial_alias_cleanup_redelivery_does_not_republish() {
        for failed_index in [0, 1] {
            use wacore::store::in_memory::InMemoryBackend;
            use wacore::store::traits::ProtocolStore;
            let backend = Arc::new(InMemoryBackend::new());
            let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
            let transport = capture_pending_receipts(&client).await;
            let hook = Arc::new(RecordingHook {
                batches: Mutex::new(Vec::new()),
            });
            client
                .inbound_durability_hook
                .set(hook.clone())
                .ok()
                .unwrap();
            let (handler, rx) = ChannelEventHandler::new();
            client.core.event_bus.subscribe_handler(handler).detach();
            let mut bare = PendingDelivery::from(item("ALIAS_PARTIAL"));
            bare.storage_sender = Some(Arc::from("200@s.whatsapp.net"));
            let mut legacy = item("ALIAS_PARTIAL");
            let mut legacy_info = (*legacy.info).clone();
            legacy_info.source.sender = "200:75@s.whatsapp.net".parse().unwrap();
            legacy.info = Arc::new(legacy_info);
            let mut legacy = PendingDelivery::from(legacy);
            legacy.storage_sender = Some(Arc::from("200:75@s.whatsapp.net"));
            let payload = waproto::codec::message_to_vec(&bare.message);
            for sender in ["200:75@s.whatsapp.net", "200@s.whatsapp.net"] {
                backend
                    .store_pending_inbound("100@g.us", sender, "ALIAS_PARTIAL", &payload)
                    .await
                    .unwrap();
            }
            backend.fail_one_pending_delete(failed_index, false);
            let outcome = client
                .commit_pending_batch_result(
                    vec![legacy, bare.clone()].into(),
                    BatchOrigin::OfflineDrain,
                    None,
                    true,
                )
                .await;
            assert!(outcome.persisted);
            assert!(!outcome.delivered);
            assert!(
                backend
                    .get_pending_inbound("100@g.us", "200:75@s.whatsapp.net", "ALIAS_PARTIAL")
                    .await
                    .unwrap()
                    .is_none()
                    == (failed_index != 0)
            );
            assert!(
                backend
                    .get_pending_inbound("100@g.us", "200@s.whatsapp.net", "ALIAS_PARTIAL")
                    .await
                    .unwrap()
                    .is_some()
                    == (failed_index == 1)
            );
            let event = rx
                .try_recv()
                .expect("deleted alias must not lose the consumer event");
            let Event::Messages(batch) = event.as_ref() else {
                panic!("expected message batch")
            };
            assert_eq!(batch.len(), 1, "physical aliases are one consumer message");
            assert!(batch.hook_committed);
            assert_eq!(hook.batches.lock().unwrap()[0].len(), 1);
            crate::test_utils::wait_for_outbound_tasks(&client).await;
            assert_eq!(
                super::super::tests::delivery_receipts_for(&transport.sent(), "ALIAS_PARTIAL"),
                0
            );
            backend.set_fail_pending_delete(None);
            client.cleanup_connection_state().await;
            client.enter_live_mode_for_tests();
            let transport = capture_pending_receipts(&client).await;
            // Use the retained-row redelivery path, not a synthetic re-commit of
            // the deleted alias. Its new MessageInfo must find the completed claim.
            assert!(client.ack_or_replay_to_hook(&bare.info).await);
            assert!(
                backend
                    .get_pending_inbound("100@g.us", "200@s.whatsapp.net", "ALIAS_PARTIAL")
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                backend
                    .get_pending_inbound("100@g.us", "200:75@s.whatsapp.net", "ALIAS_PARTIAL")
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(rx.try_recv().is_err());
            crate::test_utils::wait_for_outbound_tasks(&client).await;
            assert_eq!(
                super::super::tests::delivery_receipts_for(&transport.sent(), "ALIAS_PARTIAL"),
                1
            );
        }
    }

    #[tokio::test]
    async fn raw_pending_alias_recovery_survives_cancellation_and_storage_errors() {
        use wacore::store::in_memory::InMemoryBackend;
        use wacore::store::traits::ProtocolStore;
        for boundary in ["cleanup", "cancel", "replace"] {
            let cancel = boundary == "cancel";
            let backend = Arc::new(InMemoryBackend::new());
            let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
            client
                .inbound_durability_hook
                .set(Arc::new(RecordingHook {
                    batches: Mutex::new(Vec::new()),
                }))
                .ok()
                .unwrap();
            let (handler, rx) = ChannelEventHandler::new();
            client.core.event_bus.subscribe_handler(handler).detach();
            let mut bare = PendingDelivery::from(item("ALIAS_BOUNDARY"));
            bare.storage_sender = Some(Arc::from("200@s.whatsapp.net"));
            let mut legacy_item = item("ALIAS_BOUNDARY");
            let mut legacy_info = (*legacy_item.info).clone();
            legacy_info.source.sender = "200:75@s.whatsapp.net".parse().unwrap();
            legacy_item.info = Arc::new(legacy_info);
            let mut legacy = PendingDelivery::from(legacy_item);
            legacy.storage_sender = Some(Arc::from("200:75@s.whatsapp.net"));
            let bare_receipts = client
                .inbound_commit_batch
                .live_retention
                .begin_receipts(&bare.info)
                .unwrap();
            let legacy_receipts = client
                .inbound_commit_batch
                .live_retention
                .begin_receipts(&legacy.info)
                .unwrap();
            bare.receipt = client
                .inbound_commit_batch
                .live_retention
                .receipt_for(&bare.info);
            legacy.receipt = client
                .inbound_commit_batch
                .live_retention
                .receipt_for(&legacy.info);
            for sender in ["200:75@s.whatsapp.net", "200@s.whatsapp.net"] {
                backend
                    .store_pending_inbound(
                        "100@g.us",
                        sender,
                        "ALIAS_BOUNDARY",
                        &waproto::codec::message_to_vec(&bare.message),
                    )
                    .await
                    .unwrap();
            }
            let gate = Arc::new(async_lock::Barrier::new(2));
            if cancel {
                backend.park_pending_delete(0, gate.clone());
            } else if boundary == "replace" {
                backend.fail_next_pending_replace_after_commit();
            } else {
                backend.set_fail_pending_delete(Some(false));
            }
            let worker = tokio::spawn({
                let client = client.clone();
                let bare = bare.clone();
                async move {
                    client
                        .commit_pending_batch_result(
                            vec![legacy, bare].into(),
                            BatchOrigin::OfflineDrain,
                            None,
                            true,
                        )
                        .await
                }
            });
            if cancel {
                tokio::time::timeout(Duration::from_secs(5), gate.wait())
                    .await
                    .unwrap();
                worker.abort();
                assert!(matches!(worker.await, Err(error) if error.is_cancelled()));
                backend.set_fail_pending_delete(None);
                gate.wait().await;
                drop(client.inbound_commit_batch.pending_storage.lock().await);
            } else {
                let outcome = worker.await.unwrap();
                assert!(!outcome.delivered);
                assert_eq!(outcome.persisted, boundary != "replace");
                // Both failures leave an ambiguous physical pair. Recovery must
                // use the exact revisions it already owns, before alias lookup.
                backend.set_fail_pending_delete(None);
            }
            // Failed or cancelled original producers cannot authorize receipts
            // from teardown's recovery. The new arrival has its own identity.
            drop(bare_receipts);
            drop(legacy_receipts);
            assert_eq!(rx.try_recv().is_ok(), boundary != "replace");
            client.cleanup_connection_state().await;
            client.enter_live_mode_for_tests();
            let transport = capture_pending_receipts(&client).await;
            let redelivery = Arc::new((*bare.info).clone());
            client.ack_or_replay_to_hook(&redelivery).await;
            crate::test_utils::wait_for_outbound_tasks(&client).await;
            assert_eq!(
                super::super::tests::delivery_receipts_for(&transport.sent(), "ALIAS_BOUNDARY"),
                1
            );
            for sender in ["200:75@s.whatsapp.net", "200@s.whatsapp.net"] {
                assert!(
                    backend
                        .get_pending_inbound("100@g.us", sender, "ALIAS_BOUNDARY")
                        .await
                        .unwrap()
                        .is_none()
                );
            }
            assert_eq!(rx.try_recv().is_ok(), boundary == "replace");
            assert!(rx.try_recv().is_err(), "recovery must publish once");
        }
    }

    #[tokio::test]
    async fn raw_pending_alias_hook_cancellation_keeps_original_arrivals_recoverable() {
        use wacore::store::in_memory::InMemoryBackend;
        use wacore::store::traits::ProtocolStore;
        struct Hook {
            pause: std::sync::atomic::AtomicBool,
            entered: Arc<async_lock::Barrier>,
        }
        #[async_trait::async_trait]
        impl InboundDurabilityHook for Hook {
            async fn on_messages(
                &self,
                _: Arc<Client>,
                _: &[InboundMessage],
            ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
                if self.pause.load(Ordering::Acquire) {
                    self.entered.wait().await;
                    std::future::pending::<()>().await;
                }
                Ok(())
            }
        }
        let backend = Arc::new(InMemoryBackend::new());
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let gate = Arc::new(async_lock::Barrier::new(2));
        let hook = Arc::new(Hook {
            pause: std::sync::atomic::AtomicBool::new(true),
            entered: gate.clone(),
        });
        client
            .inbound_durability_hook
            .set(hook.clone())
            .ok()
            .unwrap();
        let (handler, rx) = ChannelEventHandler::new();
        client.core.event_bus.subscribe_handler(handler).detach();
        let mut bare = PendingDelivery::from(item("ALIAS_HOOK_CANCEL"));
        bare.storage_sender = Some(Arc::from("200@s.whatsapp.net"));
        let mut legacy_item = item("ALIAS_HOOK_CANCEL");
        let mut info = (*legacy_item.info).clone();
        info.source.sender = "200:75@s.whatsapp.net".parse().unwrap();
        legacy_item.info = Arc::new(info);
        let mut legacy = PendingDelivery::from(legacy_item);
        legacy.storage_sender = Some(Arc::from("200:75@s.whatsapp.net"));
        for sender in ["200:75@s.whatsapp.net", "200@s.whatsapp.net"] {
            backend
                .store_pending_inbound(
                    "100@g.us",
                    sender,
                    "ALIAS_HOOK_CANCEL",
                    &waproto::codec::message_to_vec(&bare.message),
                )
                .await
                .unwrap();
        }
        let original = legacy.info.clone();
        let worker = tokio::spawn({
            let client = client.clone();
            let bare = bare.clone();
            async move {
                client
                    .commit_pending_batch_result(
                        vec![legacy, bare].into(),
                        BatchOrigin::OfflineDrain,
                        None,
                        true,
                    )
                    .await
            }
        });
        tokio::time::timeout(Duration::from_secs(5), gate.wait())
            .await
            .unwrap();
        worker.abort();
        assert!(matches!(worker.await, Err(error) if error.is_cancelled()));
        assert!(rx.try_recv().is_err());
        hook.pause.store(false, Ordering::Release);
        client.cleanup_connection_state().await;
        client.enter_live_mode_for_tests();
        let transport = capture_pending_receipts(&client).await;
        assert!(client.ack_or_replay_to_hook(&bare.info).await);
        let event = rx.try_recv().unwrap();
        let Event::Messages(batch) = event.as_ref() else {
            panic!("expected messages")
        };
        assert_eq!(batch.len(), 1);
        assert!(
            Arc::ptr_eq(&batch.iter().next().unwrap().info, &original),
            "recovery must retain the original carrier's information"
        );
        assert!(rx.try_recv().is_err());
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        assert!(
            super::super::tests::delivery_receipts_for(&transport.sent(), "ALIAS_HOOK_CANCEL") > 0
        );
        for sender in ["200:75@s.whatsapp.net", "200@s.whatsapp.net"] {
            assert!(
                backend
                    .get_pending_inbound("100@g.us", sender, "ALIAS_HOOK_CANCEL")
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn raw_pending_partial_cleanup_conflict_preserves_successor_and_event() {
        use wacore::store::in_memory::InMemoryBackend;
        use wacore::store::traits::Backend;
        struct ReplacingHook {
            backend: Arc<dyn Backend>,
            id: &'static str,
        }
        #[async_trait::async_trait]
        impl InboundDurabilityHook for ReplacingHook {
            async fn on_messages(
                &self,
                _: Arc<Client>,
                _: &[InboundMessage],
            ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
                // Another writer installs a successor after the hook commits.
                self.backend
                    .store_pending_inbound("100@g.us", "200@s.whatsapp.net", self.id, &[9])
                    .await?;
                Ok(())
            }
        }
        let ids = ["CAS_FIRST", "CAS_SECOND", "CAS_THIRD"];
        for (sqlite, failed_index) in [false, true]
            .into_iter()
            .flat_map(|sqlite| [1, 2, 0].map(|failed_index| (sqlite, failed_index)))
        {
            let backend: Arc<dyn Backend> = if sqlite {
                crate::test_utils::create_test_backend().await
            } else {
                Arc::new(InMemoryBackend::new())
            };
            let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
            let transport = capture_pending_receipts(&client).await;
            client
                .inbound_durability_hook
                .set(Arc::new(ReplacingHook {
                    backend: backend.clone(),
                    id: ids[failed_index],
                }))
                .ok()
                .unwrap();
            let (handler, rx) = ChannelEventHandler::new();
            client.core.event_bus.subscribe_handler(handler).detach();
            let entries: Arc<[PendingDelivery]> = ids
                .iter()
                .map(|id| PendingDelivery::from(item(id)))
                .collect();
            let outcome = client
                .commit_pending_batch_result(
                    Arc::clone(&entries),
                    BatchOrigin::OfflineDrain,
                    None,
                    true,
                )
                .await;
            assert!(outcome.persisted);
            assert!(!outcome.delivered);
            let event = rx
                .try_recv()
                .expect("a cleanup conflict cannot erase the hook commit");
            let Event::Messages(batch) = event.as_ref() else {
                panic!("expected message batch")
            };
            assert!(batch.hook_committed);
            assert_eq!(
                batch.iter().map(|m| m.info.id.as_str()).collect::<Vec<_>>(),
                ids
            );
            for (index, id) in ids.iter().enumerate() {
                let stored = backend
                    .get_pending_inbound("100@g.us", "200@s.whatsapp.net", id)
                    .await
                    .unwrap();
                assert_eq!(stored.is_none(), index != failed_index);
                if index == failed_index {
                    assert_eq!(stored.unwrap(), [9]);
                }
            }
            // Invalid successor bytes fail closed on retry; they must neither
            // be deleted nor authorize ACK or a second publication.
            let retry = client
                .commit_pending_batch_result(entries, BatchOrigin::Live, None, true)
                .await;
            assert!(!retry.delivered);
            assert_eq!(
                backend
                    .get_pending_inbound("100@g.us", "200@s.whatsapp.net", ids[failed_index])
                    .await
                    .unwrap()
                    .unwrap(),
                [9]
            );
            assert!(rx.try_recv().is_err());
            crate::test_utils::wait_for_outbound_tasks(&client).await;
            for id in ids {
                assert_eq!(
                    super::super::tests::delivery_receipts_for(&transport.sent(), id),
                    0
                );
            }
        }
    }

    #[tokio::test]
    async fn raw_pending_cancelled_partial_cleanup_keeps_publication_claims() {
        use wacore::store::in_memory::InMemoryBackend;
        use wacore::store::traits::ProtocolStore;
        for prefix in 0..3 {
            let backend = Arc::new(InMemoryBackend::new());
            let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
            let transport = capture_pending_receipts(&client).await;
            let hook = Arc::new(RecordingHook {
                batches: Mutex::new(Vec::new()),
            });
            client.inbound_durability_hook.set(hook).ok().unwrap();
            let (handler, rx) = ChannelEventHandler::new();
            client.core.event_bus.subscribe_handler(handler).detach();
            let ids = ["CANCEL_FIRST", "CANCEL_SECOND", "CANCEL_THIRD"];
            let entries: Arc<[PendingDelivery]> = ids
                .iter()
                .map(|id| PendingDelivery::from(item(id)))
                .collect();
            let gate = Arc::new(async_lock::Barrier::new(2));
            backend.park_pending_delete(prefix, Arc::clone(&gate));
            let worker = tokio::spawn({
                let client = Arc::clone(&client);
                let entries = Arc::clone(&entries);
                async move {
                    client
                        .commit_pending_batch_result(entries, BatchOrigin::OfflineDrain, None, true)
                        .await
                }
            });
            tokio::time::timeout(Duration::from_secs(5), gate.wait())
                .await
                .unwrap();
            worker.abort();
            assert!(matches!(worker.await, Err(error) if error.is_cancelled()));
            backend.set_fail_pending_delete(None);
            gate.wait().await;
            // The detached cleanup still owns storage exclusion. Waiting for
            // it is a completion barrier, not a timing assumption.
            drop(client.inbound_commit_batch.pending_storage.lock().await);
            let event = rx
                .try_recv()
                .expect("cleanup cancellation must not erase committed publication");
            let Event::Messages(batch) = event.as_ref() else {
                panic!("expected message batch")
            };
            assert_eq!(
                batch.iter().map(|m| m.info.id.as_str()).collect::<Vec<_>>(),
                ids
            );
            assert!(batch.hook_committed);
            for id in ids {
                assert!(
                    backend
                        .get_pending_inbound("100@g.us", "200@s.whatsapp.net", id)
                        .await
                        .unwrap()
                        .is_none()
                );
            }
            crate::test_utils::wait_for_outbound_tasks(&client).await;
            for id in ids {
                assert_eq!(
                    super::super::tests::delivery_receipts_for(&transport.sent(), id),
                    0
                );
            }
            backend.set_fail_pending_delete(None);
            let generation = client.connection_generation.load(Ordering::Acquire);
            client.cleanup_connection_state().await;
            assert_eq!(
                client.connection_generation.load(Ordering::Acquire),
                generation + 1
            );
            client.enter_live_mode_for_tests();
            let transport = capture_pending_receipts(&client).await;
            for entry in entries.iter() {
                client.ack_or_replay_to_hook(&entry.info).await;
                assert!(
                    backend
                        .get_pending_inbound("100@g.us", "200@s.whatsapp.net", &entry.info.id)
                        .await
                        .unwrap()
                        .is_none()
                );
            }
            crate::test_utils::wait_for_outbound_tasks(&client).await;
            for id in ids {
                assert_eq!(
                    super::super::tests::delivery_receipts_for(&transport.sent(), id),
                    1
                );
            }
            assert!(
                rx.try_recv().is_err(),
                "cancelled cleanup must retain completed dedup claims"
            );
        }
    }

    #[tokio::test]
    async fn raw_pending_partial_cleanup_keeps_whole_batch_published() {
        use wacore::store::in_memory::InMemoryBackend;
        use wacore::store::traits::ProtocolStore;
        for failed_index in [1, 2, 0] {
            let backend = Arc::new(InMemoryBackend::new());
            let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
            let transport = capture_pending_receipts(&client).await;
            let hook = Arc::new(RecordingHook {
                batches: Mutex::new(Vec::new()),
            });
            client
                .inbound_durability_hook
                .set(hook.clone())
                .ok()
                .unwrap();
            let (handler, rx) = ChannelEventHandler::new();
            client.core.event_bus.subscribe_handler(handler).detach();
            let ids = ["PARTIAL_FIRST", "PARTIAL_SECOND", "PARTIAL_THIRD"];
            let entries: Arc<[PendingDelivery]> = ids
                .iter()
                .map(|id| PendingDelivery::from(item(id)))
                .collect();
            backend.fail_one_pending_delete(failed_index, false);
            let outcome = client
                .commit_pending_batch_result(
                    Arc::clone(&entries),
                    BatchOrigin::OfflineDrain,
                    None,
                    true,
                )
                .await;
            assert!(outcome.persisted);
            assert!(
                !outcome.delivered,
                "unfinished cleanup must not authorize ACK"
            );
            assert_eq!(hook.batches.lock().unwrap()[0], ids);
            for (index, id) in ids.iter().enumerate() {
                assert_eq!(
                    backend
                        .get_pending_inbound("100@g.us", "200@s.whatsapp.net", id)
                        .await
                        .unwrap()
                        .is_none(),
                    index != failed_index as usize
                );
            }
            let event = rx
                .try_recv()
                .expect("a hook-committed batch must not lose its deleted prefix");
            let Event::Messages(batch) = event.as_ref() else {
                panic!("expected message batch")
            };
            assert!(batch.hook_committed);
            assert_eq!(
                batch.iter().map(|m| m.info.id.as_str()).collect::<Vec<_>>(),
                ids
            );
            assert!(rx.try_recv().is_err());
            crate::test_utils::wait_for_outbound_tasks(&client).await;
            for id in ids {
                assert_eq!(
                    super::super::tests::delivery_receipts_for(&transport.sent(), id),
                    0
                );
            }
            backend.set_fail_pending_delete(None);
            // Real connection cleanup retires the generation and resets drain
            // state; completed publication claims must survive that transition.
            let generation = client.connection_generation.load(Ordering::Acquire);
            client.cleanup_connection_state().await;
            assert_eq!(
                client.connection_generation.load(Ordering::Acquire),
                generation + 1
            );
            client.enter_live_mode_for_tests();
            let transport = capture_pending_receipts(&client).await;
            for entry in entries.iter() {
                client.ack_or_replay_to_hook(&entry.info).await;
                assert!(
                    backend
                        .get_pending_inbound("100@g.us", "200@s.whatsapp.net", &entry.info.id)
                        .await
                        .unwrap()
                        .is_none()
                );
            }
            crate::test_utils::wait_for_outbound_tasks(&client).await;
            for id in ids {
                assert_eq!(
                    super::super::tests::delivery_receipts_for(&transport.sent(), id),
                    1
                );
            }
            assert!(
                rx.try_recv().is_err(),
                "cleanup retry must not duplicate publication"
            );
            for id in ids {
                assert!(
                    backend
                        .get_pending_inbound("100@g.us", "200@s.whatsapp.net", id)
                        .await
                        .unwrap()
                        .is_none()
                );
            }
        }
    }

    #[tokio::test]
    async fn raw_pending_cleanup_error_after_delete_still_publishes() {
        use wacore::store::in_memory::InMemoryBackend;
        use wacore::store::traits::ProtocolStore;
        for after_commit in [false, true] {
            let backend = Arc::new(InMemoryBackend::new());
            let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
            let hook = Arc::new(RecordingHook {
                batches: Mutex::new(Vec::new()),
            });
            client
                .inbound_durability_hook
                .set(hook.clone())
                .ok()
                .unwrap();
            let (handler, rx) = ChannelEventHandler::new();
            client.core.event_bus.subscribe_handler(handler).detach();
            backend.set_fail_pending_delete(Some(after_commit));
            let outcome = client
                .commit_pending_batch_result(
                    vec![PendingDelivery::from(item("AMBIGUOUS_DELETE"))].into(),
                    BatchOrigin::Live,
                    None,
                    false,
                )
                .await;
            assert!(outcome.persisted);
            assert_eq!(outcome.delivered, after_commit);
            assert_eq!(hook.batches.lock().unwrap().len(), 1);
            assert!(rx.try_recv().is_ok(), "the hook committed before cleanup");
            assert!(rx.try_recv().is_err());
            assert_eq!(
                backend
                    .get_pending_inbound("100@g.us", "200@s.whatsapp.net", "AMBIGUOUS_DELETE")
                    .await
                    .unwrap()
                    .is_none(),
                after_commit
            );
        }
    }

    #[tokio::test]
    async fn raw_pending_fresh_bare_arrival_reuses_unique_legacy_key_after_hook_failure() {
        use wacore::store::in_memory::InMemoryBackend;
        use wacore::store::traits::ProtocolStore;
        struct RefuseHook;
        #[async_trait::async_trait]
        impl InboundDurabilityHook for RefuseHook {
            async fn on_messages(
                &self,
                _: Arc<Client>,
                _: &[InboundMessage],
            ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
                Err("injected hook refusal".into())
            }
        }
        let backend = Arc::new(InMemoryBackend::new());
        let first = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        first
            .inbound_durability_hook
            .set(Arc::new(RefuseHook))
            .ok()
            .unwrap();
        let inbound = item("LEGACY_REUSE");
        backend
            .store_pending_inbound(
                "100@g.us",
                "200:75@s.whatsapp.net",
                "LEGACY_REUSE",
                &waproto::codec::message_to_vec(&inbound.message),
            )
            .await
            .unwrap();
        let outcome = first
            .commit_pending_batch_result(
                vec![PendingDelivery::from(inbound.clone())].into(),
                BatchOrigin::Live,
                None,
                false,
            )
            .await;
        assert!(outcome.persisted && !outcome.delivered);
        assert!(
            backend
                .get_pending_inbound("100@g.us", "200@s.whatsapp.net", "LEGACY_REUSE")
                .await
                .unwrap()
                .is_none(),
            "a fresh bare arrival must not create a second physical alias"
        );
        drop(first);
        let second = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        second
            .inbound_durability_hook
            .set(Arc::new(RecordingHook {
                batches: Mutex::new(Vec::new()),
            }))
            .ok()
            .unwrap();
        second.enter_live_mode_for_tests();
        let (handler, rx) = ChannelEventHandler::new();
        second.core.event_bus.subscribe_handler(handler).detach();
        assert!(second.ack_or_replay_to_hook(&inbound.info).await);
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_err());
        for sender in ["200@s.whatsapp.net", "200:75@s.whatsapp.net"] {
            assert!(
                backend
                    .get_pending_inbound("100@g.us", sender, "LEGACY_REUSE")
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn raw_pending_group_spellings_share_one_new_row_and_cleanup() {
        let client = create_test_client_with_failing_http("canonical_group_pending").await;
        let hook = Arc::new(RecordingHook {
            batches: Mutex::new(Vec::new()),
        });
        client.inbound_durability_hook.set(hook).ok().unwrap();
        let bare = item("CANONICAL_GROUP");
        let mut device = bare.clone();
        let mut info = (*device.info).clone();
        info.source.sender = "200:75@s.whatsapp.net".parse().unwrap();
        device.info = Arc::new(info);
        let outcome = client
            .commit_pending_batch_result(
                vec![PendingDelivery::from(bare), PendingDelivery::from(device)].into(),
                BatchOrigin::Live,
                None,
                false,
            )
            .await;
        assert!(outcome.delivered);
        let backend = client.persistence_manager.backend();
        for sender in ["200@s.whatsapp.net", "200:75@s.whatsapp.net"] {
            assert!(
                backend
                    .get_pending_inbound("100@g.us", sender, "CANONICAL_GROUP")
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn live_dispatch_without_a_journal_keeps_dedup_but_no_producer() {
        let client = create_test_client_with_failing_http("no_journal_producer").await;
        assert!(!client.inbound_journal_enabled());
        let mut delivery = PendingDelivery::from(item("LIVE"));
        let info = Arc::clone(&delivery.info);
        delivery.origin = Some(raw_pending::DeliveryOrigin {
            stanza: raw_pending::StanzaOrigin::new(),
            position: 0,
        });
        let outcome = client
            .commit_pending_batch_result(vec![delivery].into(), BatchOrigin::Live, None, false)
            .await;
        assert!(outcome.delivered);
        let claim = client
            .dispatched_messages
            .get(&Client::dispatch_key(&info))
            .unwrap();
        assert!(claim.has_deliveries());
        assert!(
            claim
                .payloads
                .iter()
                .all(|payload| payload.producer.is_none())
        );
    }

    /// Publication makes the message visible before the synchronous ack
    /// runs, so a shutdown can close the outbound scope in between. The
    /// ack task was tracked before publication and the flush is waiting
    /// on it, so the receipt must still be admitted as its child —
    /// dropping it reported a Completed drain with the receipt lost
    /// (E2E `concurrent_disconnect_with_pending_receipts`).
    #[tokio::test]
    async fn receipt_survives_outbound_close_during_publication() {
        struct CloseOnPublish(Arc<crate::flush_scope::FlushScope>);
        impl wacore::types::events::EventHandler for CloseOnPublish {
            fn handle_event(&self, event: Arc<Event>) {
                if matches!(&*event, Event::Messages(_)) {
                    self.0.close();
                }
            }
        }

        let client = create_test_client_with_failing_http("ack_close_on_publish").await;
        let _subscription = client
            .core
            .event_bus
            .subscribe_handler(Arc::new(CloseOnPublish(Arc::clone(&client.outbound_flush))));
        let mut receipt =
            client.wait_for_sent_node(crate::NodeFilter::tag("receipt").attr("id", "ACK-CLOSE"));
        let outcome = client
            .commit_pending_batch_result(
                vec![PendingDelivery::from(item("ACK-CLOSE"))].into(),
                BatchOrigin::Live,
                None,
                true,
            )
            .await;
        assert!(outcome.delivered);
        assert!(client.outbound_flush.is_closed());
        assert_eq!(
            client
                .outbound_flush
                .flush(&*client.runtime, Duration::from_secs(5))
                .await,
            crate::flush_scope::DrainOutcome::Completed
        );
        let node = receipt
            .try_recv()
            .expect("receipt waiter must not be canceled")
            .expect("receipt must be marshalled before the drain completes");
        assert_eq!(node.as_node_ref().tag.as_ref(), "receipt");
    }

    #[tokio::test]
    async fn late_mailbox_acceptance_without_a_journal_completes_the_dispatch_claim() {
        use wacore::types::events::EventInterest;

        let client = create_test_client_with_failing_http("no_journal_late_accept").await;
        assert!(!client.inbound_journal_enabled());
        let (channel, receiver) = ChannelEventHandler::with_capacity(1);
        let _subscription = client.core.event_bus.subscribe(EventInterest::ALL, channel);
        let first = client
            .commit_pending_batch_result(
                vec![PendingDelivery::from(item("FIRST"))].into(),
                BatchOrigin::Live,
                None,
                false,
            )
            .await;
        assert!(first.delivered, "first batch fills the mailbox");
        // The mailbox stays full past the bounded publication wait, so
        // this commit returns undelivered and the detached drain owns
        // the acceptance.
        let late_item = item("LATE");
        let info = Arc::clone(&late_item.info);
        let message = Arc::clone(&late_item.message);
        let late = client
            .commit_pending_batch_result(
                vec![PendingDelivery::from(late_item)].into(),
                BatchOrigin::Live,
                None,
                false,
            )
            .await;
        assert!(!late.delivered, "publication timed out on the full mailbox");
        let event = receiver.recv().await.expect("first event");
        assert_eq!(
            event
                .messages()
                .map(|m| m.info.id.as_str())
                .collect::<Vec<_>>(),
            ["FIRST"]
        );
        let event = tokio::time::timeout(Duration::from_secs(5), receiver.recv())
            .await
            .expect("detached drain delivers after space frees")
            .expect("late event");
        assert_eq!(
            event
                .messages()
                .map(|m| m.info.id.as_str())
                .collect::<Vec<_>>(),
            ["LATE"]
        );
        let mut completed = false;
        for _ in 0..10_000 {
            completed = client
                .dispatched_messages
                .get(&Client::dispatch_key(&info))
                .is_some_and(|claim| {
                    claim
                        .payloads
                        .iter()
                        .all(|payload| payload.publication.state() == PUBLICATION_COMPLETE)
                });
            if completed {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(completed, "late acceptance completes the dispatch claim");
        assert!(matches!(
            client.probe_message_dispatch(&info, &message, None).await,
            ProbeOutcome::Suppress { .. }
        ));
    }

    #[tokio::test]
    async fn late_acceptance_after_reconnect_clears_failed_publication_copy() {
        use wacore::types::events::EventInterest;

        let client = create_test_client_with_failing_http("no_journal_late_reconnect").await;
        assert!(!client.inbound_journal_enabled());
        let (channel, receiver) = ChannelEventHandler::with_capacity(1);
        let _subscription = client.core.event_bus.subscribe(EventInterest::ALL, channel);
        let first = client
            .commit_pending_batch_result(
                vec![PendingDelivery::from(item("FIRST"))].into(),
                BatchOrigin::Live,
                None,
                false,
            )
            .await;
        assert!(first.delivered, "first batch fills the mailbox");
        let late_item = item("LATE");
        let info = Arc::clone(&late_item.info);
        let late = client
            .commit_pending_batch_result(
                vec![PendingDelivery::from(late_item)].into(),
                BatchOrigin::Live,
                None,
                false,
            )
            .await;
        assert!(!late.delivered, "publication timed out on the full mailbox");
        let retained = client.inbound_commit_batch.take_failed_publication(&info);
        assert_eq!(
            retained.len(),
            1,
            "the unaccepted copy is retained for redelivery"
        );
        // Taking it above was only the observation; put it back so the
        // acceptance path below is what has to clear it.
        client
            .inbound_commit_batch
            .retain_failed_publication(&retained);
        // The reconnect lands before the mailbox frees.
        client.notify_connection_shutdown();
        client.reset_connection_shutdown();
        let event = receiver.recv().await.expect("first event");
        assert_eq!(
            event
                .messages()
                .map(|m| m.info.id.as_str())
                .collect::<Vec<_>>(),
            ["FIRST"]
        );
        let event = tokio::time::timeout(Duration::from_secs(5), receiver.recv())
            .await
            .expect("detached drain delivers after space frees")
            .expect("late event");
        assert_eq!(
            event
                .messages()
                .map(|m| m.info.id.as_str())
                .collect::<Vec<_>>(),
            ["LATE"]
        );
        // The ack task settles after acceptance; its connection check
        // withholds the receipt, and the copy must already be gone.
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        assert!(
            client
                .inbound_commit_batch
                .take_failed_publication(&info)
                .is_empty(),
            "accepted plaintext must not replay on redelivery"
        );
        assert!(
            !client.ack_or_replay_to_hook(&info).await,
            "redelivery acks instead of replaying the accepted copy"
        );
        assert!(
            receiver.try_recv().is_err(),
            "no duplicate publication on redelivery"
        );
    }

    #[tokio::test]
    async fn raw_pending_origin_preserves_parts_but_collapses_retry_projection() {
        let client = create_test_client_with_failing_http("raw_origin_dedup").await;
        let first = raw_pending::StanzaOrigin::new();
        let retry = raw_pending::StanzaOrigin::new();
        let delivery = |origin, position, text: &str| {
            let mut inbound = item("SAME_ID");
            let mut message = wa::Message::default();
            message.conversation = Some(text.into());
            inbound.message = Arc::new(message);
            PendingDelivery {
                carrier: Some((
                    Some(u32::try_from(position).unwrap()),
                    waproto::codec::message_to_vec(&inbound.message).into(),
                )),
                item: inbound,

                retention: None,
                receipt: None,
                storage_sender: None,
                consumer_claimed: false,
                receipt_pending: false,
                origin: Some(raw_pending::DeliveryOrigin {
                    stanza: origin,
                    position,
                }),
            }
        };
        let arrivals: Arc<[PendingDelivery]> = vec![
            delivery(first, 0, "A"),
            delivery(first, 1, "A"),
            delivery(first, 2, "B"),
            delivery(retry, 0, "A"),
            delivery(retry, 3, "C"),
        ]
        .into();
        let kept = client.dedup_batch_by_message(arrivals.clone());
        let texts: Vec<_> = kept
            .iter()
            .map(|entry| entry.message.conversation.as_deref().unwrap())
            .collect();
        assert_eq!(texts, ["A", "A", "B", "C"]);
        assert_eq!(arrivals.len(), 5, "raw storage still owns every arrival");
        assert_eq!(kept[0].origin, arrivals[0].origin);
        assert_eq!(kept[1].origin, arrivals[1].origin);
    }

    #[tokio::test]
    async fn raw_pending_claimed_entry_cannot_hide_unclaimed_delivery() {
        let client = create_test_client_with_failing_http("claimed_dedup").await;
        let hook = Arc::new(RecordingHook {
            batches: Mutex::new(Vec::new()),
        });
        let _ = client.inbound_durability_hook.set(hook.clone());
        let delivery = |claimed| PendingDelivery {
            item: item("CLAIMED_FIRST"),
            carrier: None,
            retention: None,
            receipt: None,
            storage_sender: None,
            consumer_claimed: claimed,
            receipt_pending: false,
            origin: None,
        };
        let outcome = client
            .commit_pending_batch_result(
                vec![delivery(true), delivery(false)].into(),
                BatchOrigin::Live,
                None,
                false,
            )
            .await;
        assert!(outcome.delivered);
        assert_eq!(
            *hook.batches.lock().unwrap(),
            vec![vec!["CLAIMED_FIRST".to_owned()]]
        );
    }

    #[tokio::test]
    async fn drain_encode_arena_is_reused_then_released_in_live_mode() {
        let client = create_test_client_with_failing_http("drain_arena_lifetime").await;
        let hook = Arc::new(RecordingHook {
            batches: Mutex::new(Vec::new()),
        });
        let _ = client.inbound_durability_hook.set(hook.clone());
        client.inbound_commit_batch.reset();

        let mut capacity = None;
        for id in ["ARENA_1", "ARENA_2"] {
            let mut incoming = item(id);
            incoming.message = Arc::new({
                let mut proto_fixture = wa::Message::default();
                proto_fixture.conversation = Some("x".repeat(16 * 1024));
                proto_fixture
            });
            client.commit_or_batch_inbound(incoming, false).await;
            assert!(
                client
                    .flush_inbound_commits_under_permit(false, None, None)
                    .await
            );
            let storage = client.inbound_commit_batch.pending_storage.lock().await;
            let arena = storage.arena();
            assert!(arena.capacity() >= 16 * 1024);
            if let Some(previous) = capacity {
                assert_eq!(arena.capacity(), previous, "reuse between drain batches");
            }
            capacity = Some(arena.capacity());
        }

        assert_eq!(hook.batches.lock().unwrap().len(), 2);
        assert!(
            client
                .flush_inbound_commits_under_permit(true, None, None)
                .await
        );
        assert!(!client.inbound_commit_batch.is_active());
        assert_eq!(
            client
                .inbound_commit_batch
                .pending_storage
                .lock()
                .await
                .arena()
                .capacity(),
            0
        );
    }

    #[tokio::test]
    async fn forced_live_transition_leaves_an_inflight_encoder_untouched() {
        let batcher = InboundCommitBatcher::default();
        batcher.reset();
        let storage = batcher.pending_storage.lock().await;
        let mut arena = storage.arena();
        arena.extend_from_slice(b"pending durable row");
        batcher.force_live_dropping_entries();
        assert!(!batcher.is_active());
        assert_eq!(&*arena, b"pending durable row");
        drop(arena);
        assert_eq!(
            storage.arena().capacity(),
            0,
            "the last encoder clears scratch even while its mutation owner lives"
        );
    }

    // During the drain, messages accumulate and one flush commits them all in
    // arrival order as a single hook call and a single OfflineDrain event.
    #[tokio::test]
    async fn drain_accumulates_then_commits_in_order() {
        let client = create_test_client_with_failing_http("batch_drain").await;
        let hook = Arc::new(RecordingHook {
            batches: Mutex::new(Vec::new()),
        });
        let _ = client.inbound_durability_hook.set(hook.clone());
        let (handler, rx) = ChannelEventHandler::new();
        client.core.event_bus.subscribe_handler(handler).detach();

        client.inbound_commit_batch.reset();
        for id in ["B1", "B2", "B3"] {
            client.commit_or_batch_inbound(item(id), false).await;
        }
        assert!(
            hook.batches.lock().expect("hook lock").is_empty(),
            "sub-threshold entries must accumulate, not commit"
        );

        client
            .flush_inbound_commits_under_permit(false, None, None)
            .await;

        let batches = hook.batches.lock().expect("hook lock").clone();
        assert_eq!(batches, vec![vec!["B1", "B2", "B3"]]);

        let event = rx.try_recv().expect("one batch event");
        let batch = event.as_messages().expect("Messages event");
        assert_eq!(batch.origin, BatchOrigin::OfflineDrain);
        let ids: Vec<&str> = batch.iter().map(|m| m.info.id.as_str()).collect();
        assert_eq!(ids, ["B1", "B2", "B3"]);
        assert!(rx.try_recv().is_err(), "exactly one event for the batch");

        // A committed batch leaves no buffered copies behind.
        let backend = client.persistence_manager.backend();
        for id in ["B1", "B2", "B3"] {
            assert!(
                backend
                    .get_pending_inbound("100@g.us", "200@s.whatsapp.net", id)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    // The accumulating batch is the largest allocation one client holds (4 MiB
    // of decoded protos at the flush threshold, two orders of magnitude above
    // every cache in the report), so it has to be visible while it accumulates
    // rather than only in aggregate afterwards. The flush assertion pins the
    // other half of `pending_stats`'s contract: it counts what is waiting to be
    // committed, so handing the batch to a commit clears it.
    #[tokio::test]
    async fn memory_report_names_the_uncommitted_drain_batch() {
        let client = create_test_client_with_failing_http("batch_report").await;
        client.inbound_commit_batch.reset();

        let empty = client.memory_report().await;
        assert_eq!(empty.inbound_commit_batch.entries, 0);
        assert_eq!(empty.inbound_commit_batch.bytes, 0);

        for id in ["R1", "R2"] {
            client.commit_or_batch_inbound(item(id), false).await;
        }

        let held = client.memory_report().await;
        assert_eq!(held.inbound_commit_batch.entries, 2);
        assert!(
            held.inbound_commit_batch.bytes > 0,
            "accumulated entries must carry their encoded-byte estimate"
        );
        assert!(
            held.total_estimated_bytes() >= held.inbound_commit_batch.bytes,
            "the batch must reach the report's byte total, not only its own field"
        );

        client
            .flush_inbound_commits_under_permit(false, None, None)
            .await;

        let flushed = client.memory_report().await;
        assert_eq!(flushed.inbound_commit_batch.entries, 0);
        assert_eq!(flushed.inbound_commit_batch.bytes, 0);
    }

    // Live traffic commits immediately as a batch of one.
    #[tokio::test]
    async fn live_commits_as_batch_of_one() {
        let client = create_test_client_with_failing_http("batch_live").await;
        let hook = Arc::new(RecordingHook {
            batches: Mutex::new(Vec::new()),
        });
        let _ = client.inbound_durability_hook.set(hook.clone());
        let (handler, rx) = ChannelEventHandler::new();
        client.core.event_bus.subscribe_handler(handler).detach();
        client.commit_or_batch_inbound(item("L1"), false).await;

        assert_eq!(
            hook.batches.lock().expect("hook lock").clone(),
            vec![vec!["L1"]]
        );
        let event = rx.try_recv().expect("live event");
        let batch = event.as_messages().expect("Messages event");
        assert_eq!(batch.origin, BatchOrigin::Live);
        assert_eq!(batch.len(), 1);
    }

    // The size trigger commits a full batch from the stanza-end check.
    #[tokio::test]
    async fn size_trigger_flushes_full_batch() {
        let client = create_test_client_with_failing_http("batch_size").await;
        client.inbound_commit_batch.reset();
        let hook = Arc::new(RecordingHook {
            batches: Mutex::new(Vec::new()),
        });
        let _ = client.inbound_durability_hook.set(hook.clone());

        for i in 0..MAX_BATCH_MESSAGES {
            client
                .commit_or_batch_inbound(item(&format!("S{i}")), false)
                .await;
        }
        if client.inbound_commit_batch.is_active() && client.inbound_commits_over_capacity() {
            client.flush_inbound_commits_quiesced(None).await;
        }

        let batches = hook.batches.lock().expect("hook lock").clone();
        assert_eq!(batches.len(), 1, "one commit for the full batch");
        assert_eq!(batches[0].len(), MAX_BATCH_MESSAGES);
        assert_eq!(batches[0][0], "S0");
        assert_eq!(
            batches[0][MAX_BATCH_MESSAGES - 1],
            format!("S{}", MAX_BATCH_MESSAGES - 1)
        );
    }

    // Without a hook, the drain still batches the event dispatch.
    #[tokio::test]
    async fn drain_without_hook_batches_events() {
        let client = create_test_client_with_failing_http("batch_no_hook").await;
        client.inbound_commit_batch.reset();
        let (handler, rx) = ChannelEventHandler::new();
        client.core.event_bus.subscribe_handler(handler).detach();

        client.commit_or_batch_inbound(item("N1"), false).await;
        client.commit_or_batch_inbound(item("N2"), false).await;
        client
            .flush_inbound_commits_under_permit(false, None, None)
            .await;

        let event = rx.try_recv().expect("one batch event");
        assert_eq!(
            event
                .messages()
                .map(|m| m.info.id.as_str())
                .collect::<Vec<_>>(),
            ["N1", "N2"]
        );
    }

    // End-of-drain transition: the tail batch commits first (as OfflineDrain),
    // the batcher flips to live mode, and anything after commits as Live —
    // never interleaved ahead of the tail.
    #[tokio::test]
    async fn finish_drain_commits_tail_then_switches_to_live() {
        let client = create_test_client_with_failing_http("batch_transition").await;
        client.inbound_commit_batch.reset();
        let hook = Arc::new(RecordingHook {
            batches: Mutex::new(Vec::new()),
        });
        let _ = client.inbound_durability_hook.set(hook.clone());
        let (handler, rx) = ChannelEventHandler::new();
        client.core.event_bus.subscribe_handler(handler).detach();

        client.commit_or_batch_inbound(item("T1"), false).await;
        client.commit_or_batch_inbound(item("T2"), false).await;
        let generation = client.connection_generation.load(Ordering::Acquire);
        client.finish_inbound_commit_drain(generation).await;
        assert!(!client.inbound_commit_batch.is_active());
        // A message arriving after the transition commits immediately as Live.
        client.commit_or_batch_inbound(item("T3"), false).await;

        let batches = hook.batches.lock().expect("hook lock").clone();
        assert_eq!(
            batches,
            vec![vec!["T1", "T2"], vec!["T3"]],
            "tail batch must commit before, and separately from, live traffic"
        );
        let first = rx.try_recv().expect("tail event");
        assert_eq!(
            first.as_messages().expect("Messages").origin,
            BatchOrigin::OfflineDrain
        );
        let second = rx.try_recv().expect("live event");
        assert_eq!(
            second.as_messages().expect("Messages").origin,
            BatchOrigin::Live
        );
    }

    // reset() drops uncommitted entries: no hook call, no event, and the
    // pending buffer was never written (the server redelivers instead).
    #[tokio::test]
    async fn clear_drops_uncommitted_entries() {
        let client = create_test_client_with_failing_http("batch_clear").await;
        client.inbound_commit_batch.reset();
        let hook = Arc::new(RecordingHook {
            batches: Mutex::new(Vec::new()),
        });
        let _ = client.inbound_durability_hook.set(hook.clone());
        let (handler, rx) = ChannelEventHandler::new();
        client.core.event_bus.subscribe_handler(handler).detach();

        client.commit_or_batch_inbound(item("C1"), false).await;
        client.inbound_commit_batch.reset();
        client
            .flush_inbound_commits_under_permit(false, None, None)
            .await;

        assert!(hook.batches.lock().expect("hook lock").is_empty());
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn reset_cancels_a_tracked_deferred_commit() {
        let client = create_test_client_with_failing_http("batch_tracked_reset").await;
        client.inbound_commit_batch.reset();

        let ticket = match client.commit_or_batch_inbound(item("C2"), true).await {
            InboundCommitState::Deferred(Some(ticket)) => ticket,
            _ => panic!("drain commit must be tracked"),
        };
        assert_eq!(ticket.state(), InboundCommitTicketState::Pending);

        assert!(client.inbound_commit_batch.reset());
        assert_eq!(ticket.state(), InboundCommitTicketState::Dropped);
    }

    // A failed end-of-drain tail must NOT switch to live mode: the restored
    // entries would sit in an inactive batcher while per-stanza full-cache
    // flushes persist their ratchet advances rowless, turning redelivery into
    // acked duplicates. The transition defers until a durable flush.
    #[tokio::test]
    async fn failed_tail_defers_live_transition_until_durable_flush() {
        let client = create_test_client_with_failing_http("batch_defer").await;
        // Full drain state: batching AND the single-permit semaphore (the
        // test client starts in live mode with 64 permits).
        client.inbound_commit_batch.reset();
        client.swap_message_semaphore(1);
        let hook = Arc::new(RecordingHook {
            batches: Mutex::new(Vec::new()),
        });
        let _ = client.inbound_durability_hook.set(hook.clone());

        client.commit_or_batch_inbound(item("T1"), false).await;

        client
            .inbound_commit_batch
            .fail_commits
            .store(true, Ordering::Release);
        let generation = client.connection_generation.load(Ordering::Acquire);
        let durable = client.finish_inbound_commit_drain(generation).await;
        assert!(!durable, "injected failure must report not-durable");
        assert!(
            client.inbound_commit_batch.is_active(),
            "failed tail must keep the batcher in drain mode"
        );
        assert!(
            client.inbound_commit_batch.has_entries(),
            "the guard must restore the taken entries"
        );

        // With the transition deferred, later traffic keeps batching instead
        // of committing rowless around the restored tail.
        client
            .inbound_commit_batch
            .fail_commits
            .store(false, Ordering::Release);
        client.commit_or_batch_inbound(item("T2"), false).await;
        assert!(
            hook.batches.lock().expect("hook lock").is_empty(),
            "deferred mode must accumulate, not commit live"
        );

        assert_eq!(
            available_permits(&client),
            1,
            "the deferred transition must keep stanzas serialized"
        );

        let durable = client
            .flush_inbound_commits_under_permit(false, None, None)
            .await;
        assert!(durable);
        assert!(
            !client.inbound_commit_batch.is_active(),
            "the first durable flush completes the deferred transition"
        );
        assert!(!client.inbound_commit_batch.has_entries());
        assert_eq!(
            available_permits(&client),
            64,
            "completing the deferred transition widens the semaphore"
        );
        let batches = hook.batches.lock().expect("hook lock").clone();
        assert_eq!(
            batches,
            vec![vec!["T1", "T2"]],
            "restored tail commits first, in arrival order"
        );
    }

    // With no further inbound traffic, the retry loop armed at defer time
    // must commit the restored tail and complete the transition on its own.
    #[tokio::test]
    async fn deferred_transition_retries_automatically() {
        let client = create_test_client_with_failing_http("batch_defer_retry").await;
        client.inbound_commit_batch.reset();
        client.swap_message_semaphore(1);
        let hook = Arc::new(RecordingHook {
            batches: Mutex::new(Vec::new()),
        });
        let _ = client.inbound_durability_hook.set(hook.clone());

        client.commit_or_batch_inbound(item("R1"), false).await;
        client
            .inbound_commit_batch
            .fail_commits
            .store(true, Ordering::Release);
        let generation = client.connection_generation.load(Ordering::Acquire);
        assert!(!client.finish_inbound_commit_drain(generation).await);
        client
            .inbound_commit_batch
            .fail_commits
            .store(false, Ordering::Release);

        for _ in 0..100 {
            if !client.inbound_commit_batch.is_active() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            !client.inbound_commit_batch.is_active(),
            "the armed retry must complete the transition without new traffic"
        );
        assert_eq!(available_permits(&client), 64);
        let batches = hook.batches.lock().expect("hook lock").clone();
        assert_eq!(batches, vec![vec!["R1"]]);
    }

    // A Signal-flush failure after the durable row write must keep the batch
    // retryable this session: entries restored (re-storing rows is
    // idempotent), hook not yet run, and the retry commits everything.
    #[tokio::test]
    async fn flush_failure_after_rows_keeps_batch_retryable() {
        let client = create_test_client_with_failing_http("batch_flush_fail").await;
        client.inbound_commit_batch.reset();
        let hook = Arc::new(RecordingHook {
            batches: Mutex::new(Vec::new()),
        });
        let _ = client.inbound_durability_hook.set(hook.clone());

        client.commit_or_batch_inbound(item("F1"), false).await;
        client
            .inbound_commit_batch
            .fail_flushes
            .store(true, Ordering::Release);
        let durable = client
            .flush_inbound_commits_under_permit(false, None, None)
            .await;
        assert!(!durable);
        assert!(
            client.inbound_commit_batch.has_entries(),
            "entries must be restored for a same-session retry"
        );
        assert!(
            hook.batches.lock().expect("hook lock").is_empty(),
            "hook must not run before the Signal flush succeeds"
        );
        let backend = client.persistence_manager.backend();
        assert!(
            backend
                .get_pending_inbound("100@g.us", "200@s.whatsapp.net", "F1")
                .await
                .unwrap()
                .is_some(),
            "the durable row from the failed attempt stays in place"
        );

        client
            .inbound_commit_batch
            .fail_flushes
            .store(false, Ordering::Release);
        let durable = client
            .flush_inbound_commits_under_permit(false, None, None)
            .await;
        assert!(durable);
        assert!(!client.inbound_commit_batch.has_entries());
        let batches = hook.batches.lock().expect("hook lock").clone();
        assert_eq!(batches, vec![vec!["F1"]]);
        assert!(
            backend
                .get_pending_inbound("100@g.us", "200@s.whatsapp.net", "F1")
                .await
                .unwrap()
                .is_none(),
            "the retry commit clears the buffered row"
        );
    }

    // The batch-safe wrapper enters on an is_active() check that the drain
    // finisher can invalidate before it acquires the permit. When the
    // under-permit commit deactivates the batcher (here, by completing a
    // deferred transition), the wrapper must fall through to the raw Signal
    // flush instead of returning Ok on the stale check — otherwise the
    // caller's out-of-band advance is silently skipped. This drives that
    // completion through the wrapper and asserts it lands in live mode.
    #[tokio::test]
    async fn batch_safe_flush_completes_deferred_transition() {
        let client = create_test_client_with_failing_http("batch_safe_defer").await;
        client.inbound_commit_batch.reset();
        client.swap_message_semaphore(1);
        let hook = Arc::new(RecordingHook {
            batches: Mutex::new(Vec::new()),
        });
        let _ = client.inbound_durability_hook.set(hook.clone());

        client.commit_or_batch_inbound(item("B1"), false).await;
        client
            .inbound_commit_batch
            .fail_commits
            .store(true, Ordering::Release);
        let generation = client.connection_generation.load(Ordering::Acquire);
        assert!(!client.finish_inbound_commit_drain(generation).await);
        assert!(
            client.inbound_commit_batch.is_active() && client.inbound_commit_batch.has_entries(),
            "failed tail defers the transition and restores the batch"
        );
        client
            .inbound_commit_batch
            .fail_commits
            .store(false, Ordering::Release);

        // Enters on is_active()==true, commits the restored tail under the
        // permit, completes the deferred transition (deactivates), then falls
        // through to the raw flush.
        client
            .flush_signal_cache_batch_safe()
            .await
            .expect("batch-safe flush must succeed once the tail commits");

        assert!(
            !client.inbound_commit_batch.is_active(),
            "the batch-safe flush must complete the deferred transition"
        );
        assert!(!client.inbound_commit_batch.has_entries());
        assert_eq!(
            available_permits(&client),
            64,
            "completing the transition widens the semaphore"
        );
        assert_eq!(
            hook.batches.lock().expect("hook lock").clone(),
            vec![vec!["B1"]]
        );
    }

    // An empty commit must still flush the Signal cache under the permit —
    // this is what lets flush_signal_cache_batch_safe persist an out-of-band
    // advance when the drain finisher deactivated the batcher between its
    // is_active() check and the permit. Observable via the injected flush
    // failure: skipping the flush would wrongly report durable (the pre-fix
    // empty+live path returned true without flushing).
    #[tokio::test]
    async fn empty_commit_still_flushes_under_permit() {
        let client = create_test_client_with_failing_http("batch_empty_flush").await;
        // Live mode, empty batcher: was_draining is false under the permit.
        assert!(!client.inbound_commit_batch.is_active());
        assert!(!client.inbound_commit_batch.has_entries());

        client
            .inbound_commit_batch
            .fail_flushes
            .store(true, Ordering::Release);
        assert!(
            !client
                .flush_inbound_commits_under_permit(false, None, None)
                .await,
            "an empty commit must still hit the Signal cache and surface its failure"
        );

        client
            .inbound_commit_batch
            .fail_flushes
            .store(false, Ordering::Release);
        assert!(
            client
                .flush_inbound_commits_under_permit(false, None, None)
                .await,
            "with the flush succeeding the empty commit reports durable"
        );
    }

    /// A failed SKDM-only tail must keep receipts and drain mode through maintenance retries.
    #[tokio::test]
    async fn empty_deferred_maintenance_waits_for_signal_durability() {
        let client = create_test_client_with_failing_http("empty_deferred_maintenance").await;
        client.enter_drain_mode_for_tests();
        assert!(client.try_buffer_offline_receipt(&item("SKDM").info));
        client
            .inbound_commit_batch
            .fail_flushes
            .store(true, Ordering::Release);
        let generation = client.connection_generation.load(Ordering::Acquire);
        assert!(!client.finish_inbound_commit_drain(generation).await);
        assert!(client.inbound_commit_batch.live_transition_pending());
        assert!(
            !client
                .flush_inbound_commits_quiesced(Some(generation))
                .await
        );
        assert!(client.inbound_commit_batch.live_transition_pending());
        assert!(client.inbound_commit_batch.is_active());
        assert_eq!(client.offline_receipt_buffer_len(), 1);
        client
            .inbound_commit_batch
            .fail_flushes
            .store(false, Ordering::Release);
        assert!(
            client
                .flush_inbound_commits_quiesced(Some(generation))
                .await
        );
        assert!(!client.inbound_commit_batch.live_transition_pending());
        assert!(!client.inbound_commit_batch.is_active());
        assert!(client.offline_receipt_buffer_len() == 0);
    }

    // WA Web createSnapshot flushes aggregate offline receipts per snapshot;
    // a durable OfflineDrain commit must drain the buffer instead of holding it
    // until end-of-drain.
    #[tokio::test]
    async fn durable_drain_commit_flushes_offline_receipts_per_snapshot() {
        let client = create_test_client_with_failing_http("batch_offline_flush").await;
        client.inbound_commit_batch.reset(); // back into drain mode

        // Batcher active → the receipt buffers instead of going 1:1.
        let buffered = item("R1").info;
        assert!(client.try_buffer_offline_receipt(&buffered));
        assert_eq!(client.offline_receipt_buffer_len(), 1);

        client.commit_or_batch_inbound(item("D1"), false).await;
        assert!(
            client
                .flush_inbound_commits_under_permit(false, None, None)
                .await,
            "the drain batch must commit durably"
        );
        assert!(
            client.offline_receipt_buffer_len() == 0,
            "a durable drain commit flushes the buffered offline receipts per snapshot"
        );
    }

    fn available_permits(client: &Client) -> usize {
        let semaphore = match client.message_processing_semaphore.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        let mut guards = Vec::new();
        while let Some(guard) = semaphore.try_acquire() {
            guards.push(guard);
        }
        guards.len()
    }
    #[tokio::test]
    async fn raw_pending_near_full_retry_must_reach_recovered_hook() {
        use std::sync::atomic::AtomicUsize;
        struct RecoveringHook(AtomicUsize);
        #[async_trait::async_trait]
        impl InboundDurabilityHook for RecoveringHook {
            async fn on_messages(
                &self,
                _: Arc<Client>,
                _: &[InboundMessage],
            ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
                if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Err("first hook fails".into());
                }
                Ok(())
            }
        }
        let client = create_test_client_with_failing_http("near_full_retry_progress").await;
        client.enter_live_mode_for_tests();
        let hook = Arc::new(RecoveringHook(AtomicUsize::new(0)));
        client
            .inbound_durability_hook
            .set(hook.clone())
            .ok()
            .unwrap();
        let mut inbound = item("NEAR_FULL_RETRY");
        let mut message = wa::Message::default();
        message.conversation = Some("x".repeat(1800 * 1024));
        inbound.message = Arc::new(message);
        let make = || PendingDelivery {
            carrier: Some((
                Some(0),
                waproto::codec::message_to_vec(&inbound.message).into(),
            )),
            item: inbound.clone(),
            retention: None,
            receipt: None,
            storage_sender: None,
            consumer_claimed: false,
            receipt_pending: false,
            origin: Some(raw_pending::DeliveryOrigin {
                stanza: raw_pending::StanzaOrigin::new(),
                position: 0,
            }),
        };
        client.commit_or_batch_pending(make(), false).await;
        assert_eq!(
            hook.0.load(Ordering::SeqCst),
            1,
            "first admitted row reaches failing hook"
        );
        // Production recovers the predecessor before the next decrypt.
        client
            .persist_live_retained_before_decrypt(&inbound.info)
            .await
            .unwrap();
        client.commit_or_batch_pending(make(), false).await;
        assert_eq!(
            hook.0.load(Ordering::SeqCst),
            3,
            "recovery delivers the older row and then the new occurrence after the first failed hook"
        );
    }
}
