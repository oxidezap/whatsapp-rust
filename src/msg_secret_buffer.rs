//! Write-behind buffer for inbound `messageSecret` persistence.
//!
//! Capturing a secret used to upsert SQLite synchronously inside the per-chat
//! receive lane, before the ack and the `Event::Messages` dispatch. The buffer
//! splits visibility from durability: an insert is immediately readable
//! through [`MsgSecretWriteBuffer::lookup`] (so an add-on referencing the
//! secret of the stanza just processed always finds it), while the backend
//! upsert happens on a detached drain task that coalesces a burst of captures
//! into one batched `put_msg_secrets` transaction.
//! A fixed high-water mark bounds unique pending keys; reaching it waits for
//! the in-flight batch instead of allowing a slow backend to grow the map.
//!
//! Entries leave the buffer only after the backend write returns, so a reader
//! sees every secret either in the buffer or in the store, never neither. A
//! failed write drops its entries with a warning, the same data-loss semantics
//! the previous awaited write had. The only durability change is the window
//! between ack and flush: a process crash inside it loses those secrets, which
//! matches WA Web (IndexedDB persistence is asynchronous there too).

use hashbrown::{Equivalent, HashMap};
use std::collections::hash_map::RandomState;
use std::hash::Hash;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(test)]
use portable_atomic::AtomicU64;
use wacore::store::traits::MsgSecretEntry;

/// Failures observed by the secret buffer since this client was constructed,
/// including detached writes that failed before the final shutdown drain.
/// Failed entries retain the existing warn-and-drop semantics, not retry.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct SecretFlushReport {
    pub failed_batches: u64,
    /// The first backend failure, preserving its source chain.
    pub first_error: Option<Arc<crate::store::error::StoreError>>,
}

#[derive(Eq, Hash, PartialEq)]
struct Key {
    chat: Arc<str>,
    sender: Arc<str>,
    msg_id: Arc<str>,
}

#[derive(Hash)]
struct KeyRef<'a> {
    chat: &'a str,
    sender: &'a str,
    msg_id: &'a str,
}

impl Equivalent<Key> for KeyRef<'_> {
    fn equivalent(&self, key: &Key) -> bool {
        self.chat == key.chat.as_ref()
            && self.sender == key.sender.as_ref()
            && self.msg_id == key.msg_id.as_ref()
    }
}

type Pending = HashMap<Key, Arc<MsgSecretEntry>, RandomState>;

enum PendingInsert {
    Buffered,
    ReachedLimit,
    Full(MsgSecretEntry),
}

enum PendingEntries {
    Batch(std::vec::IntoIter<MsgSecretEntry>),
    One(Option<MsgSecretEntry>),
}

/// Entries a `queue_iter` call still owns while it waits for capacity.
///
/// A message secret must never be lost silently: if the queueing future is
/// dropped mid-backpressure (caller timeout, task abort, teardown), `Drop`
/// force-buffers whatever remains, accepting temporary overshoot of the
/// high-water mark rather than dropping a secret later decrypts depend on.
struct QueuedEntries<'a> {
    buffer: &'a Arc<MsgSecretWriteBuffer>,
    entries: PendingEntries,
    blocked: Option<MsgSecretEntry>,
}

impl Drop for QueuedEntries<'_> {
    fn drop(&mut self) {
        let leftover = match (&self.blocked, &self.entries) {
            (None, PendingEntries::One(None)) => false,
            (None, PendingEntries::Batch(batch)) => batch.len() > 0,
            _ => true,
        };
        if !leftover {
            return;
        }

        let mut count = 0usize;
        {
            let mut pending = self
                .buffer
                .pending
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let drained = self.blocked.take().into_iter().chain(&mut self.entries);
            for entry in drained {
                MsgSecretWriteBuffer::try_insert_pending(&mut pending, entry, usize::MAX);
                count += 1;
            }
        }
        log::warn!(
            "message-secret queue dropped mid-backpressure; force-buffered {count} entr{} past the high-water mark",
            if count == 1 { "y" } else { "ies" }
        );
        // Mirror schedule_or_flush: a sealed buffer must not leave entries to
        // the detached drain, so run a full flush; the terminal disconnect
        // flush also sweeps these, since producers are torn down before it.
        if self.buffer.sealed.load(Ordering::Acquire) {
            let buffer = Arc::clone(self.buffer);
            self.buffer
                .runtime
                .spawn(Box::pin(async move {
                    buffer.flush().await;
                }))
                .detach();
        } else {
            self.buffer.schedule_drain();
        }
    }
}

impl Iterator for PendingEntries {
    type Item = MsgSecretEntry;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Batch(entries) => entries.next(),
            Self::One(entry) => entry.take(),
        }
    }
}

/// Live captures are normally drained long before reaching this point. The
/// bound keeps a stalled backend from turning the write-behind optimization
/// into an unbounded allocation source while retaining ample batching room.
const MAX_PENDING_MSG_SECRETS: usize = 4_096;

pub(crate) struct MsgSecretWriteBuffer {
    // Values are Arc so the flush snapshot is a refcount bump. Materializing
    // the backend-owned batch later copies only Arc handles and inline bytes.
    pending: Mutex<Pending>,
    #[cfg(test)]
    pending_limit: std::sync::atomic::AtomicUsize,
    failures: Mutex<SecretFlushReport>,
    /// Registered while holding `pending`, so a removal notification cannot
    /// race between a full-capacity check and the producer starting to wait.
    capacity_available: event_listener::Event,
    /// Set by the terminal disconnect. A sealed buffer writes every queue
    /// inline (the old synchronous semantics), so a lane worker still
    /// draining its backlog after the shutdown flush cannot strand a secret
    /// on the detached drain and then ack the message.
    sealed: AtomicBool,
    /// Serializes backend writes: a snapshot is taken under this lock, so a
    /// later writer always carries values at least as new as any earlier
    /// in-flight write, and a stale upsert can never land after a fresh one.
    write_lock: async_lock::Mutex<()>,
    /// Wake signal for the drain worker. Capacity one: the token means "there
    /// is work", so a burst collapses into a single wakeup and a full channel
    /// is success, not backpressure.
    wake_tx: std::sync::OnceLock<async_channel::Sender<()>>,
    backend: crate::store::release::BackendLease,
    runtime: Arc<dyn wacore::runtime::Runtime>,
    /// Batches written so far; test observability for the coalescing claim.
    #[cfg(test)]
    pub(crate) flushed_batches: AtomicU64,
}

impl MsgSecretWriteBuffer {
    pub(crate) fn new(
        backend: crate::store::release::BackendLease,
        runtime: Arc<dyn wacore::runtime::Runtime>,
    ) -> Arc<Self> {
        Self::with_pending_limit(backend, runtime, MAX_PENDING_MSG_SECRETS)
    }

    fn with_pending_limit(
        backend: crate::store::release::BackendLease,
        runtime: Arc<dyn wacore::runtime::Runtime>,
        pending_limit: usize,
    ) -> Arc<Self> {
        assert!(
            pending_limit > 0,
            "pending message-secret limit must be positive"
        );
        Arc::new(Self {
            pending: Mutex::new(HashMap::with_hasher(RandomState::new())),
            #[cfg(test)]
            pending_limit: std::sync::atomic::AtomicUsize::new(pending_limit),
            failures: Mutex::new(SecretFlushReport::default()),
            capacity_available: event_listener::Event::new(),
            sealed: AtomicBool::new(false),
            write_lock: async_lock::Mutex::new(()),
            wake_tx: std::sync::OnceLock::new(),
            backend,
            runtime,
            #[cfg(test)]
            flushed_batches: AtomicU64::new(0),
        })
    }

    fn pending_limit(&self) -> usize {
        #[cfg(test)]
        {
            self.pending_limit.load(Ordering::SeqCst)
        }
        #[cfg(not(test))]
        {
            MAX_PENDING_MSG_SECRETS
        }
    }

    #[cfg(test)]
    pub(crate) fn set_pending_limit_for_tests(&self, pending_limit: usize) {
        assert!(
            pending_limit > 0,
            "pending message-secret limit must be positive"
        );
        self.pending_limit.store(pending_limit, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn pending_count_for_tests(&self) -> usize {
        self.pending.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    #[cfg(test)]
    pub(crate) async fn hold_write_lock_for_tests(&self) -> async_lock::MutexGuard<'_, ()> {
        self.write_lock.lock().await
    }

    /// Make `entries` immediately visible to readers and schedule the durable
    /// write. The insert itself is synchronous, so the per-chat lane orders it
    /// before the ack and before any later message in the chat is processed;
    /// the await is a no-op flag check unless the buffer is sealed or reaches
    /// its high-water mark. A full buffer backpressures producers until the
    /// in-flight write releases capacity.
    pub(crate) async fn queue(self: &Arc<Self>, entries: Vec<MsgSecretEntry>) {
        if entries.is_empty() {
            return;
        }
        self.queue_iter(PendingEntries::Batch(entries.into_iter()))
            .await;
    }

    /// Single-entry fast path for live sends, avoiding a temporary one-element Vec.
    pub(crate) fn queue_one(self: &Arc<Self>, entry: MsgSecretEntry) -> impl Future<Output = ()> {
        self.queue_iter(PendingEntries::One(Some(entry)))
    }

    async fn queue_iter(self: &Arc<Self>, entries: PendingEntries) {
        let mut queued = QueuedEntries {
            buffer: self,
            entries,
            blocked: None,
        };

        loop {
            let capacity_wait = {
                let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
                let mut next = queued.blocked.take().or_else(|| queued.entries.next());

                loop {
                    let Some(entry) = next else {
                        break None;
                    };
                    match Self::try_insert_pending(&mut pending, entry, self.pending_limit()) {
                        PendingInsert::ReachedLimit => {
                            // Register before dropping the mutex: finish_batch
                            // takes the same mutex before notifying waiters.
                            break Some(self.capacity_available.listen());
                        }
                        PendingInsert::Buffered => next = queued.entries.next(),
                        PendingInsert::Full(entry) => {
                            queued.blocked = Some(entry);
                            break Some(self.capacity_available.listen());
                        }
                    }
                }
            };

            let Some(capacity_wait) = capacity_wait else {
                break;
            };
            self.schedule_or_flush().await;
            capacity_wait.await;
        }

        self.schedule_or_flush().await;
    }

    /// Insert without exceeding `pending_limit`. Replacing the same logical key
    /// is always allowed because it consumes no additional buffer capacity.
    fn try_insert_pending(
        pending: &mut Pending,
        mut entry: MsgSecretEntry,
        pending_limit: usize,
    ) -> PendingInsert {
        use wacore::store::traits::{merge_msg_secret_expiry, merge_msg_secret_message_ts};

        let key = Key {
            chat: entry.chat.clone(),
            sender: entry.sender.clone(),
            msg_id: entry.msg_id.clone(),
        };
        // Coalesced captures merge retention metadata like sequential backend writes.
        if let Some(existing) = pending.get_mut(&key) {
            entry.expires_at = merge_msg_secret_expiry(existing.expires_at, entry.expires_at);
            entry.message_ts = merge_msg_secret_message_ts(existing.message_ts, entry.message_ts);
            // Always a fresh Arc: finish_batch tells a recaptured entry from the
            // one it wrote by pointer identity, so this must not use Arc::make_mut.
            *existing = Arc::new(entry);
            return PendingInsert::Buffered;
        }
        if pending.len() >= pending_limit {
            return PendingInsert::Full(entry);
        }
        pending.insert(key, Arc::new(entry));
        if pending.len() == pending_limit {
            PendingInsert::ReachedLimit
        } else {
            PendingInsert::Buffered
        }
    }

    async fn schedule_or_flush(self: &Arc<Self>) {
        // The insertion mutex orders this load against seal(): an insert that the
        // shutdown flush's snapshot missed observes sealed and writes inline.
        if self.sealed.load(Ordering::Acquire) {
            self.flush().await;
        } else {
            self.schedule_drain();
        }
    }

    /// Switch the buffer to inline writes. Terminal: called once by
    /// `disconnect()` right before its final flush.
    pub(crate) fn seal(&self) {
        let wake_tx = {
            let _pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
            self.sealed.store(true, Ordering::Release);
            self.wake_tx.get()
        };
        // From here every queue writes inline, so the worker has nothing left
        // to do; closing releases it without waiting for a wakeup.
        if let Some(wake_tx) = wake_tx {
            wake_tx.close();
        }
    }

    /// Secret-only projection for the crypto paths that do not use parent time.
    pub(crate) fn lookup(
        &self,
        chat: &str,
        sender: &str,
        msg_id: &str,
    ) -> Option<(crate::MessageSecret, i64)> {
        self.lookup_stored(chat, sender, msg_id)
            .map(|stored| (stored.secret, stored.message_ts.unwrap_or(0)))
    }

    /// Buffered-first read with the same validated shape as the backend.
    pub(crate) fn lookup_stored(
        &self,
        chat: &str,
        sender: &str,
        msg_id: &str,
    ) -> Option<wacore::store::traits::StoredMessageSecret> {
        let pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        pending
            .get(&KeyRef {
                chat,
                sender,
                msg_id,
            })
            .map(|e| wacore::store::traits::StoredMessageSecret::new(e.secret, Some(e.message_ts)))
    }

    /// Signal the drain worker, starting it on first use.
    ///
    /// This used to spawn a task that died as soon as the map emptied, which
    /// under a steady stream is one task per message: a capture arrives after
    /// the previous one has already been written. A single worker woken by a
    /// channel keeps the same write-behind semantics without that per-message
    /// task.
    fn schedule_drain(self: &Arc<Self>) {
        let wake_tx = match self.wake_tx.get() {
            Some(wake_tx) => wake_tx,
            None => {
                let wake_tx = self.wake_tx.get_or_init(|| self.start_worker());
                // Serialize the first sender's publication with seal(), even
                // when shutdown saw the slot before it was initialized.
                let sealed = {
                    let _pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
                    self.sealed.load(Ordering::Acquire)
                };
                if sealed {
                    wake_tx.close();
                }
                wake_tx
            }
        };
        // Full means a wakeup is already pending, which is exactly what this
        // call wanted; closed means the worker is gone with the buffer.
        let _ = wake_tx.try_send(());
    }

    fn start_worker(self: &Arc<Self>) -> async_channel::Sender<()> {
        // Weak so a live worker never keeps the buffer (and through it the
        // backend) alive. The Sender lives in the buffer, so a dropped buffer
        // closes the channel and the worker returns; there is no permanent task
        // to abort at teardown.
        let weak = Arc::downgrade(self);
        let (wake_tx, wake_rx) = async_channel::bounded(1);
        self.runtime
            .spawn(Box::pin(async move {
                while wake_rx.recv().await.is_ok() {
                    let Some(buffer) = weak.upgrade() else {
                        break;
                    };
                    buffer.flush().await;
                }
            }))
            .detach();
        wake_tx
    }

    /// Write one snapshot of the pending map. Returns whether anything was
    /// pending. Idempotent against a concurrent drain: the upsert repeats
    /// harmlessly and [`Self::finish_batch`] only removes what was written.
    async fn flush_pending_once(&self) -> bool {
        let _write_guard = self.write_lock.lock().await;
        let mut batch: Vec<Arc<MsgSecretEntry>> = {
            let pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
            pending.values().cloned().collect()
        };
        if batch.is_empty() {
            return false;
        }
        // put_msg_secrets owns its Vec; materialize it once here. Entry clones
        // only bump the three Arc handles and copy the inline fixed-size data,
        // with no per-entry heap allocation.
        let owned: Vec<MsgSecretEntry> = batch.iter().map(|e| (**e).clone()).collect();
        if let Err(e) = self.backend.put_msg_secrets(owned).await {
            // Same semantics as the previously awaited write: warn + drop.
            log::warn!("failed to persist messageSecrets: {e:?}");
            let mut failures = self.failures.lock().unwrap_or_else(|p| p.into_inner());
            failures.failed_batches = failures.failed_batches.saturating_add(1);
            if failures.first_error.is_none() {
                failures.first_error = Some(Arc::new(e));
            }
        }
        #[cfg(test)]
        self.flushed_batches.fetch_add(1, Ordering::Relaxed);
        self.finish_batch(&mut batch);
        true
    }

    /// Drain everything pending before returning. For graceful shutdown: the
    /// detached drain task is not awaited anywhere, so disconnect calls this
    /// to make sure a just-captured secret is not lost on a clean exit.
    pub(crate) async fn flush(&self) -> SecretFlushReport {
        while self.flush_pending_once().await {}
        self.failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Remove the flushed entries, but only where the pending value is still
    /// the one that was written: an edit recapture stores a NEW secret under
    /// the same (chat, sender, id), so a refresh queued while its predecessor
    /// was in flight must survive for the next drain iteration.
    fn finish_batch(&self, written: &mut [Arc<MsgSecretEntry>]) {
        // Remove a written entry only where pending still holds the exact Arc we
        // snapshotted. A recapture during the flush replaces the value with a
        // fresh Arc (try_insert_pending always allocates a new one), so pointer
        // identity separates "written and untouched" from "superseded, must
        // survive" without rebuilding the (chat, sender, id) key or deep-comparing
        // the secret per entry. Sorting pointers in place makes cleanup
        // O(n log n) without allocating an auxiliary set; the previous nested
        // scan was quadratic at the high-water mark. Relies on
        // try_insert_pending storing a NEW Arc on every replacement; if that
        // ever mutates in place (Arc::make_mut), this must return to a content
        // comparison.
        written.sort_unstable_by_key(Arc::as_ptr);
        let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        let previous_len = pending.len();
        pending.retain(|_key, current| {
            written
                .binary_search_by_key(&Arc::as_ptr(current), Arc::as_ptr)
                .is_err()
        });
        let removed = previous_len - pending.len();
        drop(pending);
        if removed > 0 {
            // Wake all waiters: some are producers that filled the final slot
            // and need no new capacity, while others have entries left to add.
            // Every woken producer rechecks the bound under `pending`.
            self.capacity_available.notify(usize::MAX);
        }
    }

    /// Captures buffered but not yet persisted. Normally bounded by the pending
    /// limit (`MAX_PENDING_MSG_SECRETS` in production): a producer that would
    /// exceed it parks on `capacity_available` rather than the buffer growing,
    /// so this count is a saturation gauge as much as a memory figure.
    ///
    /// The limit is not a hard ceiling on this number. A queueing future
    /// cancelled while backpressured force-buffers what it still holds (see
    /// `QueuedEntries::drop`, which inserts with no limit) rather than dropping
    /// captures, so a reading above the limit during teardown is expected
    /// rather than impossible.
    pub(crate) fn pending_len(&self) -> usize {
        self.pending.lock().unwrap_or_else(|p| p.into_inner()).len()
    }
}

#[cfg(test)]
impl MsgSecretWriteBuffer {
    /// Deterministically wait until every queued entry reached the backend.
    /// Yields so the current-thread test runtime can poll the drain task.
    pub(crate) async fn wait_flushed(&self) {
        while self.pending_len() > 0 {
            tokio::task::yield_now().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(chat: &str, sender: &str, id: &str, secret: u8) -> MsgSecretEntry {
        MsgSecretEntry {
            chat: Arc::from(chat),
            sender: Arc::from(sender),
            msg_id: Arc::from(id),
            secret: crate::MessageSecret::from_bytes(
                [secret; wacore::reporting_token::MESSAGE_SECRET_SIZE],
            ),
            expires_at: 0,
            message_ts: 7,
        }
    }

    async fn buffer() -> Arc<MsgSecretWriteBuffer> {
        let backend = crate::test_utils::create_test_backend().await;
        MsgSecretWriteBuffer::new(
            crate::store::release::BackendLease::new(backend),
            Arc::new(crate::runtime_impl::TokioRuntime),
        )
    }

    async fn buffer_with_pending_limit(pending_limit: usize) -> Arc<MsgSecretWriteBuffer> {
        let backend = crate::test_utils::create_test_backend().await;
        MsgSecretWriteBuffer::with_pending_limit(
            crate::store::release::BackendLease::new(backend),
            Arc::new(crate::runtime_impl::TokioRuntime),
            pending_limit,
        )
    }

    /// A queueing future dropped mid-backpressure (caller timeout/abort) must
    /// not lose the secret it was still holding: the drop guard force-buffers
    /// it past the high-water mark and the next drain persists it.
    #[tokio::test]
    async fn dropped_backpressured_queue_force_buffers_entries() {
        use futures::FutureExt;

        let buf = buffer_with_pending_limit(1).await;

        // Fills the buffer to the limit and parks awaiting capacity; dropping
        // it here leaves no leftovers (the entry was already inserted).
        assert!(
            buf.queue_one(entry("g@g.us", "a@s.whatsapp.net", "M1", 0x11))
                .now_or_never()
                .is_none(),
            "first queue must block on the high-water mark"
        );
        assert_eq!(buf.pending_len(), 1);

        // Full buffer: the second entry is held as blocked_entry across the
        // capacity wait; dropping the future is the cancellation under test.
        assert!(
            buf.queue_one(entry("g@g.us", "b@s.whatsapp.net", "M2", 0x22))
                .now_or_never()
                .is_none(),
            "second queue must block behind the full buffer"
        );
        assert_eq!(
            buf.pending_len(),
            2,
            "cancelled queue must force-buffer its blocked entry"
        );
        assert_eq!(
            buf.lookup("g@g.us", "b@s.whatsapp.net", "M2"),
            Some((crate::MessageSecret::from_bytes([0x22; 32]), 7)),
            "force-buffered entry must be readable"
        );

        // Recovery: the guard-scheduled drain persists both entries.
        buf.wait_flushed().await;
        for (sender, byte) in [("a@s.whatsapp.net", 0x11u8), ("b@s.whatsapp.net", 0x22u8)] {
            let stored = buf
                .backend
                .get_msg_secret("g@g.us", sender, if byte == 0x11 { "M1" } else { "M2" })
                .await
                .unwrap()
                .expect("entry must reach the backend after the drain");
            assert_eq!(stored, crate::MessageSecret::from_bytes([byte; 32]));
        }
    }

    /// The disconnect sequence seals, then runs the terminal flush; a producer
    /// dropped in between (teardown cancels lane workers first) must leave its
    /// blocked entry where that terminal flush can still sweep it.
    #[tokio::test]
    async fn dropped_producer_after_seal_survives_terminal_flush() {
        use futures::FutureExt;

        let buf = buffer_with_pending_limit(1).await;

        assert!(
            buf.queue_one(entry("g@g.us", "a@s.whatsapp.net", "M1", 0x11))
                .now_or_never()
                .is_none()
        );
        // Producer parked in the capacity wait, still holding M2. Box::pin so
        // `drop` drops the future itself, not just a borrowed pin.
        let mut fut = Box::pin(buf.queue_one(entry("g@g.us", "b@s.whatsapp.net", "M2", 0x22)));
        assert!(futures::poll!(fut.as_mut()).is_pending());

        buf.seal();
        drop(fut);
        assert_eq!(
            buf.pending_len(),
            2,
            "post-seal cancellation must still force-buffer the entry"
        );

        // Terminal flush, as disconnect() runs it right after seal().
        buf.flush().await;
        let stored = buf
            .backend
            .get_msg_secret("g@g.us", "b@s.whatsapp.net", "M2")
            .await
            .unwrap()
            .expect("sealed-and-cancelled entry must reach the backend");
        assert_eq!(stored, crate::MessageSecret::from_bytes([0x22; 32]));
    }

    /// The point of the buffer: a queued secret is readable BEFORE any flush
    /// ran, and after the flush it lives in the backend and leaves the buffer.
    #[tokio::test]
    async fn read_your_write_before_flush() {
        let buf = buffer().await;
        buf.queue(vec![entry("g@g.us", "a@s.whatsapp.net", "M1", 0x11)])
            .await;

        // Current-thread runtime: the drain task cannot have polled yet, so
        // this read is served by the buffer, not the store.
        assert_eq!(
            buf.lookup("g@g.us", "a@s.whatsapp.net", "M1"),
            Some((crate::MessageSecret::from_bytes([0x11; 32]), 7)),
            "queued entry must be visible before the flush"
        );

        buf.wait_flushed().await;
        assert_eq!(buf.pending_len(), 0);
        let stored = buf
            .backend
            .get_msg_secret("g@g.us", "a@s.whatsapp.net", "M1")
            .await
            .expect("backend read");
        assert_eq!(
            stored.as_ref().map(|s| s.as_slice()),
            Some(&[0x11u8; 32][..])
        );
    }

    /// A buffered lookup allocates only the returned `Vec<u8>`; hashing and
    /// comparing the three borrowed key components must remain allocation-free.
    #[tokio::test]
    async fn lookup_borrows_composite_key_without_allocating() {
        let buf = buffer().await;
        buf.queue_one(entry("g@g.us", "a@s.whatsapp.net", "M1", 0x11))
            .await;

        // A miss would also be allocation-free, which would read as a pass for
        // the wrong reason.
        assert!(
            buf.lookup("g@g.us", "a@s.whatsapp.net", "M1").is_some(),
            "the queued secret must be buffered before measuring"
        );

        // The typed secret is inline; an owned lookup key would add one
        // allocation per component every time.
        let min_delta =
            crate::test_alloc::min_allocs(1, || buf.lookup("g@g.us", "a@s.whatsapp.net", "M1"));
        assert_eq!(min_delta, 0, "lookup must not allocate");

        buf.wait_flushed().await;
    }

    /// Building a row costs one allocation per *distinct* identifier and
    /// nothing else. The naive spelling (`to_non_ad_string().into()` per JID)
    /// cost five for a direct message; this is the per-message saving on both
    /// the inbound capture and the outbound persist.
    #[test]
    fn entry_construction_allocates_once_per_distinct_identifier() {
        let chat: wacore_binary::Jid = "5511987650001@s.whatsapp.net".parse().unwrap();
        let peer_device: wacore_binary::Jid = "5511987650001:33@s.whatsapp.net".parse().unwrap();
        let me: wacore_binary::Jid = "5511987650002@s.whatsapp.net".parse().unwrap();
        let secret = [0u8; wacore::reporting_token::MESSAGE_SECRET_SIZE];

        // A DM: chat and sender are the same user, so the row holds two
        // allocations (the shared identifier and the message id).
        let dm = crate::test_alloc::min_allocs(2, || {
            MsgSecretEntry::new(
                &chat,
                &peer_device,
                "3EB0AABBCCDDEEFF0011",
                crate::MessageSecret::from_bytes(secret),
                0,
                0,
            )
        });
        assert_eq!(dm, 2, "a direct-message row: shared identifier + msg id");

        // Outbound: the sender is us, a different user, so it needs its own.
        let outbound = crate::test_alloc::min_allocs(3, || {
            MsgSecretEntry::new(
                &chat,
                &me,
                "3EB0AABBCCDDEEFF0011",
                crate::MessageSecret::from_bytes(secret),
                0,
                0,
            )
        });
        assert_eq!(outbound, 3, "distinct users cost one identifier each");
    }

    /// Cloning a buffered entry must stay allocation-free: identifiers share
    /// their Arc allocations and the protocol-sized secret lives inline.
    #[test]
    fn entry_clone_does_not_heap_allocate() {
        let entry = entry("g@g.us", "a@s.whatsapp.net", "M1", 0x11);
        let min_delta = crate::test_alloc::min_allocs(0, || std::hint::black_box(&entry).clone());
        assert_eq!(min_delta, 0, "an entry clone must not allocate");
    }

    /// A stalled backend must cap the pending map exactly at the configured
    /// high-water mark. The producer that fills the final slot and every
    /// concurrent producer wait until a completed flush releases capacity.
    #[tokio::test]
    async fn high_water_mark_backpressures_concurrent_producers() {
        const PENDING_LIMIT: usize = 2;
        const CONCURRENT_PRODUCERS: usize = 8;
        const REFRESHED_SECRET: u8 = 0xfe;

        let buf = buffer_with_pending_limit(PENDING_LIMIT).await;
        let write_guard = buf.write_lock.lock().await;

        // The first insert schedules a drain, which remains blocked on the
        // write lock while producers contend for the two pending slots.
        buf.queue_one(entry("g@g.us", "a@s.whatsapp.net", "M0", 0))
            .await;
        let mut producers = Vec::with_capacity(CONCURRENT_PRODUCERS);
        for index in 1..=CONCURRENT_PRODUCERS {
            let producer_buf = Arc::clone(&buf);
            producers.push(tokio::spawn(async move {
                let secret = u8::try_from(index).expect("test index fits in a byte");
                producer_buf
                    .queue_one(entry(
                        "g@g.us",
                        "a@s.whatsapp.net",
                        &format!("M{index}"),
                        secret,
                    ))
                    .await;
            }));
        }

        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while buf.pending_len() < PENDING_LIMIT {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("a producer must fill the final pending slot");
        for _ in 0..CONCURRENT_PRODUCERS {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            buf.pending_len(),
            PENDING_LIMIT,
            "concurrent producers must not bypass the bound"
        );
        assert!(
            producers.iter().all(|producer| !producer.is_finished()),
            "the producer filling the limit must backpressure with its peers"
        );
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            buf.queue_one(entry("g@g.us", "a@s.whatsapp.net", "M0", REFRESHED_SECRET)),
        )
        .await
        .expect("refreshing an existing key must not require new capacity");
        assert_eq!(
            buf.lookup("g@g.us", "a@s.whatsapp.net", "M0"),
            Some((crate::MessageSecret::from_bytes([REFRESHED_SECRET; 32]), 7))
        );

        drop(write_guard);
        for producer in producers {
            producer.await.expect("producer task");
        }
        buf.wait_flushed().await;

        for index in 0..=CONCURRENT_PRODUCERS {
            let secret = if index == 0 {
                REFRESHED_SECRET
            } else {
                u8::try_from(index).expect("test index fits in a byte")
            };
            let stored = buf
                .backend
                .get_msg_secret("g@g.us", "a@s.whatsapp.net", &format!("M{index}"))
                .await
                .expect("backend read");
            assert_eq!(
                stored.as_ref().map(|s| s.as_slice()),
                Some(&[secret; 32][..])
            );
        }
    }

    /// A burst of captures queued before the drain task gets polled must land
    /// in ONE batched put_msg_secrets transaction, not one per message.
    #[tokio::test]
    async fn burst_coalesces_into_one_batch() {
        let buf = buffer().await;
        for i in 0..20u8 {
            buf.queue(vec![entry(
                "g@g.us",
                "a@s.whatsapp.net",
                &format!("M{i}"),
                i,
            )])
            .await;
        }
        buf.wait_flushed().await;

        assert_eq!(
            buf.flushed_batches.load(Ordering::Relaxed),
            1,
            "a synchronous burst must coalesce into a single batch"
        );
        for i in 0..20u8 {
            let stored = buf
                .backend
                .get_msg_secret("g@g.us", "a@s.whatsapp.net", &format!("M{i}"))
                .await
                .expect("backend read");
            assert_eq!(
                stored.as_ref().map(|s| s.as_slice()),
                Some(&[i; 32][..]),
                "entry M{i}"
            );
        }
    }

    /// Captures spread over separate scheduler turns must all be written. The
    /// drain used to be a task per insert, so nothing depended on the worker
    /// outliving one batch; now a single worker serves every later capture, and
    /// a worker that exited early would strand these silently.
    #[tokio::test]
    async fn captures_across_turns_all_reach_the_backend() {
        let buf = buffer().await;
        for i in 0..8u8 {
            buf.queue(vec![entry(
                "g@g.us",
                "a@s.whatsapp.net",
                &format!("T{i}"),
                i,
            )])
            .await;
            // Let the worker drain and park before the next capture, which is
            // the steady-state shape this path sees under load.
            buf.wait_flushed().await;
            tokio::task::yield_now().await;
        }

        for i in 0..8u8 {
            let stored = buf
                .backend
                .get_msg_secret("g@g.us", "a@s.whatsapp.net", &format!("T{i}"))
                .await
                .expect("backend read");
            assert_eq!(
                stored.as_ref().map(|s| s.as_slice()),
                Some(&[i; 32][..]),
                "entry T{i}"
            );
        }
    }

    /// A secret refreshed for the same key while its predecessor is being
    /// written (edit recapture) must survive the predecessor's post-flush
    /// removal and reach the backend on the next iteration.
    #[tokio::test]
    async fn refresh_queued_during_flush_survives_removal() {
        let buf = buffer().await;
        let mut stale = [Arc::new(entry(
            "g@g.us",
            "a@s.whatsapp.net",
            "PARENT",
            0x11,
        ))];
        // Simulate the drain having snapshotted `stale` while a refresh lands.
        buf.queue(vec![entry("g@g.us", "a@s.whatsapp.net", "PARENT", 0x22)])
            .await;
        buf.finish_batch(&mut stale);
        assert_eq!(
            buf.lookup("g@g.us", "a@s.whatsapp.net", "PARENT"),
            Some((crate::MessageSecret::from_bytes([0x22; 32]), 7)),
            "the refresh must not be removed by the stale batch's cleanup"
        );

        buf.wait_flushed().await;
        let stored = buf
            .backend
            .get_msg_secret("g@g.us", "a@s.whatsapp.net", "PARENT")
            .await
            .expect("backend read");
        assert_eq!(
            stored.as_ref().map(|s| s.as_slice()),
            Some(&[0x22u8; 32][..]),
            "the refresh must reach the backend"
        );
    }

    /// Same secret but refreshed retention metadata queued during the flush
    /// must also survive the cleanup (a recapture can extend expires_at).
    #[tokio::test]
    async fn metadata_refresh_during_flush_survives_removal() {
        let buf = buffer().await;
        let mut stale = [Arc::new(entry(
            "g@g.us",
            "a@s.whatsapp.net",
            "PARENT",
            0x11,
        ))];
        let mut refreshed = entry("g@g.us", "a@s.whatsapp.net", "PARENT", 0x11);
        refreshed.expires_at = 999;
        buf.queue(vec![refreshed]).await;
        buf.finish_batch(&mut stale);
        assert_eq!(
            buf.pending_len(),
            1,
            "a same-secret metadata refresh must stay pending"
        );
        buf.wait_flushed().await;
    }

    /// finish_batch keys removal on Arc identity, using the REAL Arc the drain
    /// snapshots (not a hand-built stale entry): a recapture during the flush
    /// replaces the value with a fresh Arc, so the in-flight batch must not evict
    /// it. This is the exact race the pointer-identity check exists for.
    #[tokio::test]
    async fn recapture_survives_finish_batch_of_real_snapshot() {
        let buf = buffer().await;
        buf.queue_one(entry("g@g.us", "a@s.whatsapp.net", "PARENT", 0x11))
            .await;
        // The Arc a drain iteration would carry into put + finish_batch.
        let mut snapshot: Vec<Arc<MsgSecretEntry>> =
            buf.pending.lock().unwrap().values().cloned().collect();
        // Recapture the same key with a new secret; try_insert_pending stores a fresh Arc.
        buf.queue_one(entry("g@g.us", "a@s.whatsapp.net", "PARENT", 0x22))
            .await;
        // The stale batch's cleanup must leave the refresh in place.
        buf.finish_batch(&mut snapshot);
        assert_eq!(
            buf.lookup("g@g.us", "a@s.whatsapp.net", "PARENT"),
            Some((crate::MessageSecret::from_bytes([0x22; 32]), 7)),
            "the recapture (a fresh Arc) survives the prior batch's finish_batch"
        );
        buf.wait_flushed().await;
        let stored = buf
            .backend
            .get_msg_secret("g@g.us", "a@s.whatsapp.net", "PARENT")
            .await
            .expect("backend read");
        assert_eq!(
            stored.as_ref().map(|s| s.as_slice()),
            Some(&[0x22u8; 32][..]),
            "the refresh reaches the backend"
        );
    }

    /// The invariant finish_batch relies on: try_insert_pending stores a NEW Arc on
    /// every insert, so even a byte-identical recapture is a distinct allocation
    /// and pointer identity (not content) decides removal. A regression that
    /// reused/mutated the Arc in place would fail here.
    #[tokio::test]
    async fn identical_recapture_is_a_distinct_arc() {
        let buf = buffer().await;
        buf.queue_one(entry("g@g.us", "a@s.whatsapp.net", "K", 0x33))
            .await;
        let mut snapshot: Vec<Arc<MsgSecretEntry>> =
            buf.pending.lock().unwrap().values().cloned().collect();
        // Re-queue byte-identical content.
        buf.queue_one(entry("g@g.us", "a@s.whatsapp.net", "K", 0x33))
            .await;
        let key = KeyRef {
            chat: "g@g.us",
            sender: "a@s.whatsapp.net",
            msg_id: "K",
        };
        let current = buf
            .pending
            .lock()
            .unwrap()
            .get(&key)
            .cloned()
            .expect("entry pending");
        assert!(
            !Arc::ptr_eq(&current, &snapshot[0]),
            "an identical-content recapture must be a fresh Arc"
        );
        // Therefore the stale batch does not remove it.
        buf.finish_batch(&mut snapshot);
        assert_eq!(
            buf.pending_len(),
            1,
            "the identical recapture survives the stale batch"
        );
        buf.wait_flushed().await;
    }

    /// Coalescing duplicates must merge retention metadata like the backend
    /// upsert does for sequential writes: never-expire wins and a known
    /// parent time survives a later unknown one.
    #[tokio::test]
    async fn coalesced_duplicates_merge_retention_metadata() {
        let buf = buffer().await;
        let mut first = entry("g@g.us", "a@s.whatsapp.net", "PARENT", 0x11);
        first.expires_at = 0;
        first.message_ts = 50;
        let mut second = entry("g@g.us", "a@s.whatsapp.net", "PARENT", 0x11);
        second.expires_at = 100;
        second.message_ts = 0;
        buf.queue(vec![first]).await;
        buf.queue(vec![second]).await;

        let pending = buf
            .pending
            .lock()
            .unwrap()
            .get(&KeyRef {
                chat: "g@g.us",
                sender: "a@s.whatsapp.net",
                msg_id: "PARENT",
            })
            .cloned()
            .expect("entry pending");
        assert_eq!(pending.expires_at, 0, "never-expire must win");
        assert_eq!(pending.message_ts, 50, "known parent time must survive");
        buf.wait_flushed().await;
    }

    /// After seal() a queue is written inline before returning: a lane worker
    /// still draining its backlog after the shutdown flush cannot strand a
    /// secret on the detached drain and then ack the message.
    #[tokio::test]
    async fn sealed_queue_writes_inline() {
        let buf = buffer().await;
        assert!(buf.wake_tx.get().is_none());
        buf.seal();
        buf.queue(vec![entry("g@g.us", "a@s.whatsapp.net", "LATE", 0x55)])
            .await;
        // No drain dependency: durable the moment queue() returns.
        assert_eq!(buf.pending_len(), 0);
        let stored = buf
            .backend
            .get_msg_secret("g@g.us", "a@s.whatsapp.net", "LATE")
            .await
            .expect("backend read");
        assert_eq!(
            stored.as_ref().map(|s| s.as_slice()),
            Some(&[0x55u8; 32][..])
        );
        assert!(buf.wake_tx.get().is_none());
    }

    #[tokio::test]
    async fn seal_closes_a_sender_initialized_after_shutdown() {
        let buf = buffer().await;
        buf.seal();
        buf.schedule_drain();
        assert!(buf.wake_tx.get().unwrap().is_closed());
    }

    /// The production flush drains everything synchronously, covering the
    /// graceful-shutdown path where the detached drain is never awaited.
    #[tokio::test]
    async fn failed_secret_writes_remain_observable_after_buffer_empties() {
        use crate::store::error::StoreError;
        use whatsapp_rust_sqlite_storage::{SqliteDatabase, SqliteDatabaseConfig};
        let fail = Arc::new(AtomicBool::new(false));
        let barrier_fail = fail.clone();
        // Same named shared-memory URI supported by create_test_backend.
        let database_url = format!(
            "file:secret-write-failure-{}?mode=memory&cache=shared",
            std::process::id()
        );
        let database = SqliteDatabase::open(
            &database_url,
            SqliteDatabaseConfig::default().with_commit_barrier(Arc::new(move || {
                let fail = barrier_fail.clone();
                Box::pin(async move {
                    if fail.load(Ordering::Acquire) {
                        Err(StoreError::Io(std::io::Error::other(
                            "synthetic secret write failure",
                        )))
                    } else {
                        Ok(())
                    }
                })
            })),
        )
        .await
        .unwrap();
        let buffer = MsgSecretWriteBuffer::new(
            crate::store::release::BackendLease::new(Arc::new(database.store(1))),
            Arc::new(crate::runtime_impl::TokioRuntime),
        );
        buffer
            .queue_one(entry("100@g.us", "15550000001@s.whatsapp.net", "FAIL", 7))
            .await;
        fail.store(true, Ordering::Release);
        buffer.wait_flushed().await; // detached worker drops the failed batch
        assert_eq!(buffer.pending_len(), 0);
        buffer.seal();
        let report = buffer.flush().await;
        assert_eq!(report.failed_batches, 1);
        let error = report.first_error.unwrap();
        assert!(std::error::Error::source(error.as_ref()).is_some());
        assert_eq!(
            buffer.flush().await.failed_batches,
            1,
            "an empty final drain must not erase an earlier failure"
        );
    }

    #[tokio::test]
    async fn explicit_flush_drains_everything() {
        let buf = buffer().await;
        buf.queue(vec![entry("g@g.us", "a@s.whatsapp.net", "SHUTDOWN", 0x44)])
            .await;
        buf.flush().await;
        assert_eq!(buf.pending_len(), 0);
        let stored = buf
            .backend
            .get_msg_secret("g@g.us", "a@s.whatsapp.net", "SHUTDOWN")
            .await
            .expect("backend read");
        assert_eq!(
            stored.as_ref().map(|s| s.as_slice()),
            Some(&[0x44u8; 32][..])
        );
    }

    /// Entries queued while a flush is in flight are picked up by the same
    /// drain task (follow-up iteration), never lost.
    #[tokio::test]
    async fn entries_queued_during_drain_are_flushed() {
        let buf = buffer().await;
        buf.queue(vec![entry("g@g.us", "a@s.whatsapp.net", "FIRST", 1)])
            .await;
        // Let the drain start (and likely finish the first batch).
        tokio::task::yield_now().await;
        buf.queue(vec![entry("g@g.us", "a@s.whatsapp.net", "SECOND", 2)])
            .await;
        buf.wait_flushed().await;

        for (id, val) in [("FIRST", 1u8), ("SECOND", 2u8)] {
            let stored = buf
                .backend
                .get_msg_secret("g@g.us", "a@s.whatsapp.net", id)
                .await
                .expect("backend read");
            assert_eq!(
                stored.as_ref().map(|s| s.as_slice()),
                Some(&[val; 32][..]),
                "{id}"
            );
        }
        assert_eq!(buf.pending_len(), 0);
    }
}
