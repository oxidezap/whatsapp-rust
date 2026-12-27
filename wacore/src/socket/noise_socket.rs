use crate::handshake::{NoiseCipher, NoiseError};
use crate::net::Transport;
use crate::runtime::{AbortHandle, Runtime};
use crate::socket::error::{EncryptSendError, Result, SocketError};
use crate::socket::sent_frame_tap::SentFrameTap;
use async_channel;
use bytes::BytesMut;
use futures::channel::oneshot;
use std::sync::{Arc, Mutex};

pub const INLINE_ENCRYPT_THRESHOLD: usize = 16 * 1024;

use super::frame_encoder::{self, FrameEncoder};
pub use super::frame_encoder::{FrameBody, TAG_LEN};

/// Ceilings on one batched write. They bound how much is buffered before the
/// first frame reaches the socket; the batch never waits for work, so these
/// only matter when a burst is already queued.
pub const MAX_BATCH_FRAMES: usize = 16;
pub const MAX_BATCH_WIRE_BYTES: usize = 64 * 1024;

/// What the batch buffer holds between bursts: a few small stanzas coalesced.
pub const OUT_BUF_IDLE_CAPACITY: usize = 4096;

/// Consecutive small batches that mark a burst as finished. Only then is the
/// grown buffer released, so a burst spread over several batches is never
/// interrupted to reallocate mid-flight.
pub const SMALL_BATCHES_BEFORE_SHRINK: usize = 32;

/// Whether the batch buffer should be swapped for an idle-sized one, advancing
/// the burst-tracking state.
pub fn should_release_batch_buffer(
    batch_wire_len: usize,
    buffer_capacity: usize,
    queue_drained: bool,
    grown: &mut bool,
    small_batches: &mut usize,
) -> bool {
    if batch_wire_len > OUT_BUF_IDLE_CAPACITY || buffer_capacity > OUT_BUF_IDLE_CAPACITY {
        *grown = true;
    }
    // Checked ahead of the size of the batch just written: one large frame
    // followed by silence is precisely the case to release on, and testing the
    // size first would send it down the "burst still running" path forever.
    if *grown && queue_drained {
        *grown = false;
        *small_batches = 0;
        return true;
    }
    if batch_wire_len > OUT_BUF_IDLE_CAPACITY {
        *small_batches = 0;
        return false;
    }
    // An empty batch wrote nothing, so it is not evidence of anything.
    if !*grown || batch_wire_len == 0 {
        return false;
    }
    *small_batches += 1;
    if *small_batches < SMALL_BATCHES_BEFORE_SHRINK {
        return false;
    }
    *grown = false;
    *small_batches = 0;
    true
}

/// Result type for send operations.
pub type SendResult = std::result::Result<(), EncryptSendError>;

/// Wire size a plaintext will occupy once encrypted and framed: the AES-GCM tag
/// plus the length prefix. Used to test a queued frame against the batch ceiling
/// before paying to encrypt it.
pub fn frame_wire_len(plaintext_len: usize) -> usize {
    plaintext_len + TAG_LEN + crate::framing::FRAME_LENGTH_SIZE
}

/// One batched write's failure, handed to every waiter in that batch.
#[derive(Debug)]
struct SharedSendFailure(Arc<EncryptSendError>);

impl std::fmt::Display for SharedSendFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for SharedSendFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        std::error::Error::source(self.0.as_ref())
    }
}

/// Per-frame ownership transferred to the socket job, not to its waiter.
/// Implementations can release an unsent/failed reservation in `Drop`.
///
/// This trait object is the socket boundary: the job owns an observer whose
/// concrete type lives in the shell above `wacore`. Shells with a finite
/// internal observer set should carry a closed enum internally and coerce
/// only here, as the SDK's `InternalSendObserver` does.
pub trait SendObserver: crate::sync_marker::MaybeSendSync {
    /// Reject this frame before the writer consumes a nonce.
    fn should_discard(&self) -> bool {
        false
    }

    /// Isolate a revocable frame from unrelated traffic in both directions.
    fn requires_single_write(&self) -> bool {
        false
    }

    /// Recheck an isolated frame after sealing. Denial retires the
    /// connection because the frame has already consumed its counter.
    fn permits_write(&self) -> bool {
        true
    }

    /// Flush through this frame before evaluating any later observer.
    fn flush_after(&self) -> bool {
        false
    }

    /// Called by the producer after this frame's job entered the
    /// sender queue and before the enqueue call returns. The worker
    /// may already have picked the job up and run other callbacks on
    /// another thread by then, so this signals enqueue success, not a
    /// happens-before edge over those callbacks. Implementations must
    /// stay idempotent and monotonic. Not called when the enqueue
    /// itself is cancelled or the channel is closed.
    fn queued(&self) {}

    /// Called immediately before the frame's transport write begins.
    fn sending(&self);
    /// Called after that write succeeds, even if the caller was cancelled.
    fn sent(&self);
}

/// A job sent to the dedicated sender task.
struct SendJob {
    plaintext: bytes::Bytes,
    response_tx: oneshot::Sender<SendResult>,
}

struct ObservedSendJob {
    job: SendJob,
    observer: Option<Arc<dyn SendObserver>>,
}

type SendWaiter = (
    oneshot::Sender<SendResult>,
    usize,
    Option<Arc<dyn SendObserver>>,
);

/// What a socket reports its sends to. Both halves belong to the caller; a
/// light client or VoIP relay socket passes [`Default`], reporting to neither.
#[derive(Default, Clone)]
pub struct SendObservers {
    /// Wire-byte accounting, recorded after the transport write.
    stats: Option<Arc<crate::stats::SessionStats>>,
    /// Publisher for the plaintext of each frame that reached the transport.
    sent_frames: Option<Arc<SentFrameTap>>,
}

impl SendObservers {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Report wire bytes into `stats` and nothing else.
    #[must_use]
    pub fn with_stats(stats: Arc<crate::stats::SessionStats>) -> Self {
        Self {
            stats: Some(stats),
            sent_frames: None,
        }
    }

    #[must_use]
    pub fn with_sent_frames(mut self, tap: Arc<SentFrameTap>) -> Self {
        self.sent_frames = Some(tap);
        self
    }

    pub fn stats(&self) -> Option<&Arc<crate::stats::SessionStats>> {
        self.stats.as_ref()
    }

    pub fn sent_frames(&self) -> Option<&Arc<SentFrameTap>> {
        self.sent_frames.as_ref()
    }
}

pub struct NoiseSocket {
    read_key: Arc<NoiseCipher>,
    read_counter: Mutex<u32>,
    /// Channel to send jobs to the dedicated sender task.
    /// Using a channel instead of a mutex avoids blocking callers while
    /// the current send is in progress - they can enqueue their work and
    /// await the result without holding a lock.
    send_job_tx: async_channel::Sender<ObservedSendJob>,
    /// Handle to the sender task. Aborted on drop to prevent resource leaks
    /// if the task is stuck on a slow/hanging network operation, and
    /// explicitly by [`NoiseSocket::abort_sender`] when teardown cannot wait
    /// for the last `Arc` to go.
    sender_task_handle: AbortHandle,
    /// Encrypted bytes that arrived coalesced with the handshake's
    /// ServerHello, before this socket existed. The read loop takes them
    /// once and feeds its frame decoder before any transport event, or the
    /// first frame is lost and the read counter desyncs. Boxed: the common
    /// path pays one word, not a whole `Bytes`.
    initial_buffered: Mutex<Option<Box<bytes::Bytes>>>,
}

impl NoiseSocket {
    pub fn new(
        runtime: Arc<dyn Runtime>,
        transport: Arc<dyn Transport>,
        write_key: NoiseCipher,
        read_key: NoiseCipher,
    ) -> Self {
        Self::with_observers(
            runtime,
            transport,
            write_key,
            read_key,
            SendObservers::default(),
        )
    }

    /// Like [`Self::new`], reporting each send to `observers` (the main WA
    /// session socket passes the client's; VoIP relay sockets and light clients
    /// report to nothing).
    pub fn with_observers(
        runtime: Arc<dyn Runtime>,
        transport: Arc<dyn Transport>,
        write_key: NoiseCipher,
        read_key: NoiseCipher,
        observers: SendObservers,
    ) -> Self {
        let read_key = Arc::new(read_key);

        // Small buffer matched to typical steady-state throughput; the sender
        // task is network-bound (awaits `transport.send`), so a transient
        // WebSocket stall will backpressure producers here rather than queue.
        let (send_job_tx, send_job_rx) = async_channel::bounded::<ObservedSendJob>(8);

        // Create the encoder first so the future reserves no extra space for the moved key.
        let transport_clone = transport.clone();
        let rt_clone = runtime.clone();
        let sender_task_handle = runtime.spawn(Box::pin(Self::sender_task(
            rt_clone,
            transport_clone,
            FrameEncoder::new(write_key),
            send_job_rx,
            observers,
        )));

        Self {
            read_key,
            read_counter: Mutex::new(0),
            send_job_tx,
            sender_task_handle,
            initial_buffered: Mutex::new(None),
        }
    }

    /// Attach bytes read past the ServerHello during the handshake.
    #[must_use]
    pub fn with_initial_buffered(self, buffered: Option<Box<bytes::Bytes>>) -> Self {
        *self
            .initial_buffered
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = buffered;
        self
    }

    /// Take the handshake's coalesced bytes, once. The read loop feeds them
    /// to its frame decoder before the first transport event.
    pub fn take_initial_buffered(&self) -> Option<Box<bytes::Bytes>> {
        self.initial_buffered
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
    }

    /// Dedicated sender task that processes send jobs sequentially.
    /// This ensures frames are sent in counter order without requiring a mutex.
    /// The task owns the write counter and processes jobs one at a time.
    async fn sender_task(
        runtime: Arc<dyn Runtime>,
        transport: Arc<dyn Transport>,
        mut encoder: FrameEncoder,
        send_job_rx: async_channel::Receiver<ObservedSendJob>,
        observers: SendObservers,
    ) {
        let SendObservers { stats, sent_frames } = observers;
        // BytesMut: split().freeze() yields a zero-copy Bytes while retaining
        // the underlying allocation for the next frame.
        let mut out_buf = BytesMut::with_capacity(OUT_BUF_IDLE_CAPACITY);
        // Whether `out_buf` is still holding an allocation a burst grew, and how
        // many small batches have gone out since.
        let mut out_buf_grown = false;
        let mut small_batches: usize = 0;
        // A failed transport write says nothing about how much of the frame the
        // peer received, so the counter that frame consumed can neither be
        // reused (nonce reuse under the same write key) nor confidently skipped
        // (the peer's read counter would desync). Both outcomes are unrecoverable
        // in-band, so the whole sender goes out of service and the connection
        // must be re-established with a fresh handshake key.
        // Reused across batches: one allocation for the life of the connection
        // instead of one per batch.
        let mut waiters: Vec<SendWaiter> = Vec::new();
        // A job pulled off the channel that would have overflowed the byte
        // ceiling, held over to open the next batch. Dropping it (on shutdown)
        // drops its response channel, which the caller sees as a closed sender:
        // a held-over job can be lost, but it can never hang its caller.
        let mut carry_over: Option<ObservedSendJob> = None;

        // Plaintexts staged for the sent-frame tap, emptied into `tap.publish`
        // only once the transport write succeeds. Kept in a single Vec across
        // batches to avoid per-batch allocation.
        let mut observed: Vec<bytes::Bytes> = Vec::new();

        loop {
            let first_job = match carry_over.take() {
                Some(job) => job,
                None => match send_job_rx.recv().await {
                    Ok(job) => job,
                    Err(_) => break, // Channel closed, exit task
                },
            };

            // Poison check before touching any frame in this batch.
            if encoder.is_poisoned() {
                let _ = first_job
                    .job
                    .response_tx
                    .send(Err(EncryptSendError::poisoned()));
                continue;
            }

            waiters.clear();
            observed.clear();
            out_buf.clear();

            let mut job = first_job;
            let encrypt_failure = loop {
                let ObservedSendJob {
                    job:
                        SendJob {
                            plaintext,
                            response_tx,
                        },
                    observer,
                } = job;
                if observer
                    .as_ref()
                    .is_some_and(|observer| observer.should_discard())
                {
                    let _ = response_tx.send(Err(EncryptSendError::cancelled()));
                } else {
                    // Cloned before the plaintext is consumed, dropped again if the
                    // frame never makes it into the buffer.
                    let to_observe = match sent_frames.as_deref() {
                        Some(tap) if tap.enabled() => Some(plaintext.clone()),
                        _ => None,
                    };
                    match Self::encrypt_next_frame(&runtime, &mut encoder, plaintext, &mut out_buf)
                        .await
                    {
                        Ok(wire_len) => {
                            let flush_after = observer
                                .as_ref()
                                .is_some_and(|o| o.requires_single_write() || o.flush_after());
                            waiters.push((response_tx, wire_len, observer));
                            if let Some(plaintext) = to_observe {
                                observed.push(plaintext);
                            }
                            if flush_after {
                                break None;
                            }
                        }
                        Err(err) => {
                            // The failing frame wrote nothing into `out_buf`, so
                            // any earlier frames in the batch are intact and can
                            // still be sent. Stop packing more work in, deliver
                            // the error to this caller, and flush what we have.
                            break Some((response_tx, err));
                        }
                    }
                }

                // Batch ceiling: flush now rather than growing indefinitely.
                let batch_wire_len = out_buf.len();
                if waiters.len() >= MAX_BATCH_FRAMES || batch_wire_len >= MAX_BATCH_WIRE_BYTES {
                    break None;
                }

                // Opportunistically drain any frames that arrived while we were
                // encrypting. Non-blocking: we never wait for a batch to fill.
                match send_job_rx.try_recv() {
                    Ok(next) => {
                        // If appending this next frame would cross the byte
                        // ceiling, hold it over to open the next batch rather
                        // than encrypting it into this one.
                        let estimated_wire = frame_wire_len(next.job.plaintext.len());
                        if !waiters.is_empty()
                            && (batch_wire_len + estimated_wire > MAX_BATCH_WIRE_BYTES
                                || next
                                    .observer
                                    .as_ref()
                                    .is_some_and(|o| o.requires_single_write()))
                        {
                            carry_over = Some(next);
                            break None;
                        }
                        job = next;
                    }
                    Err(_) => break None,
                }
            };

            // Flush the batch to the transport.
            let batch_wire_len = out_buf.len();
            if let [(_, _, Some(observer))] = waiters.as_slice()
                && !observer.permits_write()
            {
                // A sealed frame cannot be skipped. Retire this sender and
                // release all waiters before the close write can block.
                send_job_rx.close();
                for (tx, _, _) in waiters.drain(..) {
                    let _ = tx.send(Err(EncryptSendError::transport(
                        "frame permission revoked before transport write",
                    )));
                }
                while let Ok(queued) = send_job_rx.try_recv() {
                    let _ = queued
                        .job
                        .response_tx
                        .send(Err(EncryptSendError::poisoned()));
                }
                let _ = Box::pin(crate::runtime::timeout(
                    &*runtime,
                    std::time::Duration::from_secs(2),
                    transport.disconnect(),
                ))
                .await;
                return;
            }
            let transport_result = if batch_wire_len != 0 {
                // split().freeze() yields an immutable Bytes over the packed
                // frames without copying, leaving `out_buf` empty with its
                // capacity intact for the next batch.
                let payload = out_buf.split().freeze();
                if let Some(stats) = &stats {
                    #[cfg(feature = "instance-clock")]
                    stats.arm_dead_socket_deadline_with(|| runtime.monotonic_time());
                    #[cfg(not(feature = "instance-clock"))]
                    stats.arm_dead_socket_deadline();
                }
                for (_, _, observer) in &waiters {
                    if let Some(observer) = observer {
                        observer.sending();
                    }
                }
                transport.send(payload).await
            } else {
                Ok(())
            };

            match transport_result {
                Ok(()) => {
                    if let Some(stats) = &stats {
                        for (_, wire_len, _) in &waiters {
                            #[cfg(feature = "instance-clock")]
                            stats.record_frame_sent_with(*wire_len, || runtime.monotonic_time());
                            #[cfg(not(feature = "instance-clock"))]
                            stats.record_frame_sent(*wire_len);
                        }
                    }
                    for (response_tx, _, observer) in waiters.drain(..) {
                        if let Some(observer) = observer {
                            observer.sent();
                        }
                        let _ = response_tx.send(Ok(()));
                    }
                    // Re-read the gate rather than trusting the read at
                    // capture time, so a batch that outlived its last lease
                    // stays quiet.
                    if let Some(tap) = sent_frames.as_deref()
                        && tap.enabled()
                    {
                        for plaintext in observed.drain(..) {
                            tap.publish(plaintext);
                        }
                    }
                }
                Err(e) => {
                    // One write failed; mark the sender poisoned so later
                    // jobs on this connection are rejected promptly without
                    // risking nonce reuse or counter desync.
                    encoder.poison();
                    transport.disconnect().await;
                    let err = EncryptSendError::transport(e);
                    if waiters.len() == 1 {
                        let (response_tx, _, _observer) =
                            waiters.drain(..).next().expect("length checked");
                        let _ = response_tx.send(Err(err));
                    } else {
                        let shared = Arc::new(err);
                        for (response_tx, _, _observer) in waiters.drain(..) {
                            let _ = response_tx.send(Err(EncryptSendError::transport(
                                SharedSendFailure(shared.clone()),
                            )));
                        }
                    }
                }
            }
            if let Some((response_tx, err)) = encrypt_failure {
                let _ = response_tx.send(Err(err));
            }

            let queue_drained = carry_over.is_none() && send_job_rx.is_empty();
            if should_release_batch_buffer(
                batch_wire_len,
                out_buf.capacity(),
                queue_drained,
                &mut out_buf_grown,
                &mut small_batches,
            ) {
                out_buf = BytesMut::with_capacity(OUT_BUF_IDLE_CAPACITY);
            }
        }
    }

    /// Encrypt one plaintext and append the framed result to `out_buf`,
    /// returning its wire size.
    pub async fn encrypt_frame_into(
        runtime: &Arc<dyn Runtime>,
        write_key: &Arc<NoiseCipher>,
        write_counter: &mut u32,
        plaintext: bytes::Bytes,
        out_buf: &mut BytesMut,
    ) -> std::result::Result<usize, EncryptSendError> {
        let counter = *write_counter;
        if counter == u32::MAX {
            return Err(EncryptSendError::crypto(NoiseError::CounterExhausted));
        }
        if plaintext.len() <= INLINE_ENCRYPT_THRESHOLD {
            frame_encoder::encode_inline(write_key, write_counter, &plaintext, out_buf)
        } else {
            // The batch stays with the caller across this await. Dropping
            // this future must preserve the staged frames and the counter, so
            // the seal lands in a separate allocation and appends only after
            // it returns. The sender task owns its buffer for life and seals
            // in place instead (see `encrypt_next_frame`).
            let write_key = write_key.clone();
            let ciphertext = crate::runtime::blocking(&**runtime, move || {
                write_key.encrypt_with_counter(counter, &plaintext)
            })
            .await
            .map_err(EncryptSendError::crypto)?;
            frame_encoder::append_ciphertext(write_counter, &ciphertext, out_buf)
        }
    }

    async fn encrypt_next_frame(
        runtime: &Arc<dyn Runtime>,
        encoder: &mut FrameEncoder,
        plaintext: bytes::Bytes,
        out: &mut BytesMut,
    ) -> std::result::Result<usize, EncryptSendError> {
        if plaintext.len() <= INLINE_ENCRYPT_THRESHOLD {
            encoder.encode_into(&plaintext, out)
        } else {
            encoder.check_ready()?;
            let (key, mut counter) = encoder.encryption_inputs();
            // Seal straight into the batch buffer on the blocking thread, as
            // in `encrypt_frame_into`, instead of staging a ciphertext Vec.
            // Boxed so this future holds a pointer instead of the 24-byte
            // buffer header. The sender task future is retained for the life
            // of the connection, and the connected retention gate counts it.
            let mut buf = Box::new(std::mem::take(out));
            let (sealed, result) = crate::runtime::blocking(&**runtime, move || {
                let result = frame_encoder::encode_inline(&key, &mut counter, &plaintext, &mut buf);
                (buf, result)
            })
            .await;
            *out = *sealed;
            let wire_len = result?;
            encoder.commit_offloaded_frame();
            Ok(wire_len)
        }
    }

    /// Enqueues a plaintext frame for encryption and send.
    pub fn enqueue_send(
        &self,
        plaintext: bytes::Bytes,
    ) -> impl Future<Output = std::result::Result<oneshot::Receiver<SendResult>, EncryptSendError>> + '_
    {
        self.enqueue_send_observed(plaintext, None)
    }

    /// Like [`Self::enqueue_send`], retaining a per-frame observer until the
    /// socket finishes or drops the job. A capacity wait is still cancellable.
    pub async fn enqueue_send_observed(
        &self,
        plaintext: bytes::Bytes,
        observer: Option<Box<dyn SendObserver>>,
    ) -> std::result::Result<oneshot::Receiver<SendResult>, EncryptSendError> {
        let (response_tx, response_rx) = oneshot::channel();

        let observer: Option<Arc<dyn SendObserver>> = observer.map(Arc::from);
        let queued_observer = observer.clone();
        let job = ObservedSendJob {
            job: SendJob {
                plaintext,
                response_tx,
            },
            observer,
        };

        if let Err(_send_err) = self.send_job_tx.send(job).await {
            return Err(EncryptSendError::channel_closed());
        }
        if let Some(observer) = &queued_observer {
            observer.queued();
        }

        Ok(response_rx)
    }

    /// Awaits a receiver handed out by [`Self::enqueue_send`].
    pub async fn await_send(receiver: oneshot::Receiver<SendResult>) -> SendResult {
        match receiver.await {
            Ok(result) => result,
            Err(_) => Err(EncryptSendError::channel_closed()),
        }
    }

    /// Encrypts and sends a plaintext frame over the transport.
    pub async fn encrypt_and_send(&self, plaintext: bytes::Bytes) -> SendResult {
        let receiver = self.enqueue_send(plaintext).await?;
        Self::await_send(receiver).await
    }

    /// Marshals and encrypts a binary protocol node, sending it through the dedicated sender task.
    pub async fn send_node(&self, node: &wacore_binary::Node) -> SendResult {
        let plaintext = wacore_binary::marshal(node)
            .map_err(|e| EncryptSendError::framing(SocketError::Marshal(e)))?;
        self.encrypt_and_send(plaintext.into()).await
    }

    /// Stop the sender task now, without waiting for the last `Arc` to drop.
    pub fn abort_sender(&self) {
        self.send_job_tx.close();
        self.sender_task_handle.abort();
    }

    /// Decrypts an incoming frame in-place using the connection's read cipher and counter.
    ///
    /// The entire operation (counter read, frame authentication, and increment) is serialized
    /// under a lock. This ensures concurrent callers cannot load the same counter, returns
    /// genuine counter exhaustion, and guarantees unauthenticated frames never desynchronize
    /// future valid frames.
    pub fn decrypt_frame(&self, mut ciphertext: BytesMut) -> Result<BytesMut> {
        let mut guard = match self.read_counter.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if *guard == u32::MAX {
            return Err(SocketError::Cipher(NoiseError::CounterExhausted));
        }
        let counter = *guard;
        self.read_key
            .decrypt_in_place_with_counter(counter, &mut ciphertext)
            .map_err(SocketError::Cipher)?;
        *guard = counter + 1;
        Ok(ciphertext)
    }

    /// Read-only snapshot of the current read frame counter.
    pub fn read_counter(&self) -> u32 {
        match self.read_counter.lock() {
            Ok(g) => *g,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::Transport;
    use async_trait::async_trait;
    use std::future::Future;
    use std::pin::Pin;
    use std::time::Duration;

    struct DummyTransport;
    #[async_trait]
    impl Transport for DummyTransport {
        async fn send(
            &self,
            _data: bytes::Bytes,
        ) -> std::result::Result<(), crate::net::TransportError> {
            Ok(())
        }
        async fn disconnect(&self) {}
    }

    struct TestRuntime;
    #[async_trait]
    impl Runtime for TestRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: crate::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) -> AbortHandle {
            let handle = tokio::spawn(future);
            AbortHandle::new(move || handle.abort())
        }
        fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(tokio::time::sleep(duration))
        }
        fn spawn_blocking(
            &self,
            f: Box<dyn FnOnce() + Send + 'static>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async move {
                let _ = tokio::task::spawn_blocking(f).await;
            })
        }
        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            None
        }
    }

    #[tokio::test]
    async fn initial_buffered_bytes_are_taken_once() {
        let key = [0u8; 32];
        let socket = NoiseSocket::new(
            Arc::new(TestRuntime),
            Arc::new(DummyTransport),
            NoiseCipher::new(&key).expect("32-byte key"),
            NoiseCipher::new(&key).expect("32-byte key"),
        )
        .with_initial_buffered(Some(Box::new(bytes::Bytes::from_static(b"coalesced"))));
        assert_eq!(
            socket
                .take_initial_buffered()
                .as_deref()
                .map(|b| b.as_ref()),
            Some(b"coalesced".as_slice())
        );
        assert!(socket.take_initial_buffered().is_none());

        let empty = NoiseSocket::new(
            Arc::new(TestRuntime),
            Arc::new(DummyTransport),
            NoiseCipher::new(&key).expect("32-byte key"),
            NoiseCipher::new(&key).expect("32-byte key"),
        )
        .with_initial_buffered(None);
        assert!(empty.take_initial_buffered().is_none());
    }

    #[tokio::test]
    async fn decrypt_frame_errors_on_counter_exhaustion() {
        let key = [0u8; 32];
        let socket = NoiseSocket::new(
            Arc::new(TestRuntime),
            Arc::new(DummyTransport),
            NoiseCipher::new(&key).expect("32-byte key"),
            NoiseCipher::new(&key).expect("32-byte key"),
        );
        // At u32::MAX the next read would wrap the counter to 0 and reuse a nonce;
        // the counter check fires before decryption, so the bytes don't matter.
        *socket.read_counter.lock().unwrap() = u32::MAX;
        let err = socket
            .decrypt_frame(BytesMut::from(&b"ignored"[..]))
            .expect_err("exhausted read counter must error, not wrap");
        assert!(matches!(
            err,
            SocketError::Cipher(NoiseError::CounterExhausted)
        ));
    }
    #[tokio::test]
    async fn revoked_write_preserves_the_previous_frame_and_releases_waiters_before_close() {
        use crate::socket::error::EncryptSendErrorKind;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct Revoked;
        impl SendObserver for Revoked {
            fn requires_single_write(&self) -> bool {
                true
            }
            fn permits_write(&self) -> bool {
                false
            }
            fn sending(&self) {
                panic!("revoked batch reached the writer")
            }
            fn sent(&self) {
                panic!("revoked batch was acknowledged")
            }
        }
        #[derive(Default)]
        struct TransportProbe(AtomicBool, AtomicBool);
        #[async_trait]
        impl Transport for TransportProbe {
            async fn send(
                &self,
                _: bytes::Bytes,
            ) -> std::result::Result<(), crate::net::TransportError> {
                assert!(!self.0.swap(true, Ordering::AcqRel));
                Ok(())
            }
            async fn disconnect(&self) {
                self.1.store(true, Ordering::Release);
                std::future::pending().await
            }
        }

        let transport = Arc::new(TransportProbe::default());
        let (sender, receiver) = async_channel::bounded(3);
        let mut outcomes = Vec::new();
        for size in [1, INLINE_ENCRYPT_THRESHOLD + 1, 2] {
            let (response_tx, response_rx) = oneshot::channel();
            sender
                .try_send(ObservedSendJob {
                    job: SendJob {
                        plaintext: bytes::Bytes::from(vec![0; size]),
                        response_tx,
                    },
                    observer: (size > INLINE_ENCRYPT_THRESHOLD)
                        .then_some(Arc::new(Revoked) as Arc<dyn SendObserver>),
                })
                .ok()
                .unwrap();
            outcomes.push(response_rx);
        }
        let writer = NoiseSocket::sender_task(
            Arc::new(TestRuntime),
            transport.clone(),
            FrameEncoder::new(NoiseCipher::new(&[0; 32]).unwrap()),
            receiver,
            SendObservers::default(),
        );
        tokio::pin!(writer);
        let [first, revoked, next] = <[_; 3]>::try_from(outcomes).unwrap();
        tokio::select! {
            _ = &mut writer => panic!("writer exited before the stalled close was released"),
            _ = async {
                NoiseSocket::await_send(first).await.unwrap();
                assert!(matches!(
                    NoiseSocket::await_send(revoked).await.unwrap_err().kind(),
                    EncryptSendErrorKind::Transport
                ));
                assert!(matches!(
                    NoiseSocket::await_send(next).await.unwrap_err().kind(),
                    EncryptSendErrorKind::Poisoned
                ));
            } => {}
        }
        assert!(transport.0.load(Ordering::Acquire));
        assert!(transport.1.load(Ordering::Acquire));
        assert!(sender.is_closed());
    }

    #[tokio::test]
    async fn flush_boundary_invalidates_a_later_frame_before_encryption() {
        use crate::socket::error::EncryptSendErrorKind;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct Cancel(Arc<AtomicBool>);
        impl SendObserver for Cancel {
            fn flush_after(&self) -> bool {
                true
            }
            fn sending(&self) {
                self.0.store(true, Ordering::Release);
            }
            fn sent(&self) {}
        }

        struct Repair(Arc<AtomicBool>);
        impl SendObserver for Repair {
            fn should_discard(&self) -> bool {
                self.0.load(Ordering::Acquire)
            }
            fn sending(&self) {}
            fn sent(&self) {}
        }

        let cancelled = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = async_channel::bounded(3);
        let mut outcomes = Vec::new();
        for observer in [
            Some(Box::new(Cancel(Arc::clone(&cancelled))) as Box<dyn SendObserver>),
            Some(Box::new(Repair(cancelled)) as Box<dyn SendObserver>),
            None,
        ] {
            let (response_tx, response_rx) = oneshot::channel();
            sender
                .try_send(ObservedSendJob {
                    job: SendJob {
                        plaintext: bytes::Bytes::from_static(b"payload"),
                        response_tx,
                    },
                    observer: observer.map(Arc::from),
                })
                .ok()
                .unwrap();
            outcomes.push(response_rx);
        }
        drop(sender);
        NoiseSocket::sender_task(
            Arc::new(TestRuntime),
            Arc::new(DummyTransport),
            FrameEncoder::new(NoiseCipher::new(&[0; 32]).unwrap()),
            receiver,
            SendObservers::default(),
        )
        .await;
        let [cancel, repair, next] = <[_; 3]>::try_from(outcomes).unwrap();
        NoiseSocket::await_send(cancel).await.unwrap();
        assert!(matches!(
            NoiseSocket::await_send(repair).await.unwrap_err().kind(),
            EncryptSendErrorKind::Cancelled
        ));
        NoiseSocket::await_send(next).await.unwrap();
    }

    #[tokio::test]
    async fn queued_fires_after_enqueue_returns_before_the_write() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountObserver {
            queued: Arc<AtomicUsize>,
            sent: Arc<AtomicUsize>,
        }
        impl SendObserver for CountObserver {
            fn queued(&self) {
                self.queued.fetch_add(1, Ordering::SeqCst);
            }
            fn sending(&self) {}
            fn sent(&self) {
                self.sent.fetch_add(1, Ordering::SeqCst);
            }
        }
        struct GateTransport {
            release: Mutex<Option<async_channel::Receiver<()>>>,
        }
        #[async_trait]
        impl Transport for GateTransport {
            async fn send(
                &self,
                _data: bytes::Bytes,
            ) -> std::result::Result<(), crate::net::TransportError> {
                let release = self
                    .release
                    .lock()
                    .unwrap()
                    .take()
                    .expect("one gated frame");
                let _ = release.recv().await;
                Ok(())
            }
            async fn disconnect(&self) {}
        }

        let (release_tx, release_rx) = async_channel::bounded::<()>(1);
        let key = [0u8; 32];
        let socket = Arc::new(NoiseSocket::new(
            Arc::new(TestRuntime),
            Arc::new(GateTransport {
                release: Mutex::new(Some(release_rx)),
            }),
            NoiseCipher::new(&key).expect("32-byte key"),
            NoiseCipher::new(&key).expect("32-byte key"),
        ));
        let queued = Arc::new(AtomicUsize::new(0));
        let sent = Arc::new(AtomicUsize::new(0));
        let observer = Box::new(CountObserver {
            queued: Arc::clone(&queued),
            sent: Arc::clone(&sent),
        }) as Box<dyn SendObserver>;
        let producer_socket = Arc::clone(&socket);
        let producer = tokio::spawn(async move {
            producer_socket
                .enqueue_send_observed(bytes::Bytes::from_static(b"payload"), Some(observer))
                .await
        });
        let receiver = producer
            .await
            .expect("producer task")
            .expect("enqueue succeeds");
        // The enqueue returned, so queued must already have fired even
        // though the worker is still gated before its write.
        assert_eq!(
            queued.load(Ordering::SeqCst),
            1,
            "queued fires on enqueue success"
        );
        assert_eq!(
            sent.load(Ordering::SeqCst),
            0,
            "the gated frame has not been written yet"
        );
        release_tx.send(()).await.expect("release channel open");
        NoiseSocket::await_send(receiver)
            .await
            .expect("gated frame sends after release");
        assert_eq!(sent.load(Ordering::SeqCst), 1, "sent fires after the write");
    }

    #[cfg(all(target_pointer_width = "64", not(target_arch = "wasm32")))]
    #[test]
    fn sender_future_stays_within_baseline_budget() {
        use std::mem::size_of;
        fn bytes<F, A, B, C, D, E>(_: impl FnOnce(A, B, C, D, E) -> F) -> usize {
            size_of::<F>()
        }
        let bytes = bytes(NoiseSocket::sender_task);
        // Measured test-build baseline on x86_64 with nightly-2026-06-16.
        // The in-place seal keeps the batch buffer behind a box in the
        // offloaded future, so this retained future stays at its baseline
        // size. The connected retention gate rejects any growth here.
        assert!(bytes <= 736, "sender future grew to {bytes} bytes");
    }
}
