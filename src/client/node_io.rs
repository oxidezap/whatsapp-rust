//! Inbound node I/O: read loop, frame decryption, node routing, acks and stream errors.

use super::lifecycle::{ConflictKind, ProtocolTerminalReason};
use super::*;
use crate::client::{PhashWaiter, ResponseWaiter, StatusSkdmWaiter, StreamedResponse};
use wacore::net::DisconnectReason;
use wacore::stanza::wire_tags::StanzaTag;

/// Stanza-processing permits granted once the client is live (after the
/// offline drain completes). Live traffic is latency-bound rather than
/// backlog-bound, so this is generous.
pub(crate) const MESSAGE_LIVE_PERMITS: usize = 64;

/// What `with_stanza_permit_suspended` reports back to the suspended stanza.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PermitSuspension {
    /// Same connection: the stanza may keep processing its remaining payloads.
    Resumed,
    /// The connection was replaced while suspended: remaining payloads must be
    /// abandoned unacked so the server redelivers them on the new connection.
    Reconnected,
}

#[derive(Default)]
struct PhashAudience {
    group: Option<crate::send::group_repair::GroupSendSnapshot>,
    primary: Option<crate::send::DmSentPrimary>,
}

/// Non-error exits of [`Client::read_messages_loop`] — `ServerRecycle` keeps the
/// routine reconnect path out of `Err`, so severity consumers (logs, error
/// trackers) only fire for genuine failures.
pub(crate) enum ReadLoopExit {
    /// Shutdown signal or an expected disconnect.
    Expected,
    /// Server ended the stream cleanly (the routine WhatsApp reconnect path).
    ServerRecycle(DisconnectReason),
}

/// Genuine failures of [`Client::read_messages_loop`] — everything here is worth
/// reporting loudly, unlike [`ReadLoopExit`].
#[derive(Clone, thiserror::Error)]
pub(crate) enum ReadLoopError {
    #[error("cannot start message loop: {0}")]
    NotStarted(&'static str),
    #[error("transport disconnected: {0}")]
    Transport(DisconnectReason),
    #[error("transport event channel closed")]
    ChannelClosed,
    #[error("{0} consecutive frames failed AEAD decryption; read counter desynced")]
    DecryptDesync(u32),
}

impl std::fmt::Debug for ReadLoopError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl ReadLoopError {
    /// The disconnect reason to surface on the `Disconnected` event; failures
    /// that carry none map to `Unknown` (conservative, matches `is_clean_shutdown`).
    pub(crate) fn into_reason(self) -> DisconnectReason {
        match self {
            Self::Transport(reason) => reason,
            Self::NotStarted(_) | Self::ChannelClosed | Self::DecryptDesync(_) => {
                DisconnectReason::Unknown
            }
        }
    }
}

/// What became of a frame the read loop looked at before decoding it whole.
enum FrameRoute {
    /// A streaming waiter consumed it; there is no node to process.
    Streamed,
    /// Not for a waiter, and compressed: its node bytes, inflated in one buffer.
    Inflated(Vec<u8>),
    /// Not for a waiter, and plain: the caller's bytes are the node bytes.
    Untouched,
}

/// What one inbound frame became, split by whether it authenticated. The
/// read loop needs the split: only an authenticated frame proves the stream
/// is alive, and only an unauthenticated one counts toward the desync
/// threshold.
pub(crate) enum DecryptOutcome {
    Node(wacore_binary::OwnedNodeRef),
    /// Authenticated, but no node to dispatch (streamed to a waiter, or the
    /// plaintext did not decode). The counter advanced; the stream is in sync.
    Dropped,
    /// AEAD failed. The counter deliberately does not advance, so a single
    /// injected or corrupted frame cannot desync the legitimate stream.
    Failed,
}

/// Consecutive AEAD failures that declare the read counter desynced and
/// recycle the connection. Not one: a lone injected/corrupted frame must not
/// be a disconnect button, and the counter not advancing on failure means
/// the next legitimate frame still decrypts. Five in a row with no success
/// between them is not injection noise — a lost legitimate frame (or a
/// server-side desync) fails every frame after it, ping replies included, so
/// a busy account trips this in milliseconds and a quiet one on its next
/// few stanzas. Without a threshold that state is a zombie: sends keep
/// working, nothing inbound ever decrypts, and the traffic itself used to
/// keep resetting the dead-socket watchdog.
const MAX_CONSECUTIVE_DECRYPT_FAILURES: u32 = 5;

/// Borrows instead of taking `ValueRef::to_jid`'s owned `Jid`: this runs once
/// per inbound stanza.
#[inline]
fn from_jid_matches(
    node: &wacore_binary::NodeRef<'_>,
    pred: impl Fn(&wacore_binary::jid::JidRef<'_>) -> bool,
) -> bool {
    match node.get_attr("from") {
        Some(wacore_binary::node::ValueRef::Jid(jid)) => pred(jid),
        Some(wacore_binary::node::ValueRef::String(s)) => {
            wacore_binary::jid::parse_jid_ref(s.as_ref()).is_some_and(|jid| pred(&jid))
        }
        None => false,
    }
}

/// Stanzas that carry connection state, which an interceptor may not claim.
///
/// `success` and `failure` settle authentication, `stream:error` drives
/// shutdown and reconnection, and `ack` resolves the waiters a send is blocked
/// on. Letting a consumer take one would not extend the client — it would leave
/// it authenticated-but-unaware, or never reconnecting, or waiting forever on a
/// send that already completed.
///
/// `zapo` protects the same two auth tags from its stanza filters, for the same
/// reason.
fn is_connection_critical(node: &wacore_binary::NodeRef<'_>) -> bool {
    matches!(
        StanzaTag::try_from(node.tag.as_ref()),
        Ok(StanzaTag::Success | StanzaTag::Failure | StanzaTag::StreamError | StanzaTag::Ack)
    ) || (node.tag.as_ref() == StanzaTag::Iq.as_str() && is_ping_request(node))
}

/// A server-initiated ping, which this client owes a pong.
///
/// Type-agnostic on an absent type, like WA Web's `handleIq`, but never a
/// `type="result"`/`"error"` ping — that is a response to our own ping, and
/// ponging it back is wrong.
fn is_ping_request(node: &wacore_binary::NodeRef<'_>) -> bool {
    node.get_attr("type").is_none_or(|s| s.as_str() == "get")
        && (node.get_optional_child("ping").is_some()
            || node
                .get_attr("xmlns")
                .is_some_and(|s| s.as_str() == "urn:xmpp:ping"))
}

fn is_non_newsletter_status_stanza(node: &wacore_binary::NodeRef<'_>) -> bool {
    !from_jid_matches(node, |jid| jid.is_newsletter())
}

/// Whether dispatch hands this stanza to the message handler, which queues it
/// in a chat lane. The same split `dispatch_node_scoped` makes; the offline
/// resume relies on it to know which stanzas finish in dispatch and which finish
/// when their lane lets go of them.
fn reaches_message_handler(tag: Option<StanzaTag>, node: &wacore_binary::NodeRef<'_>) -> bool {
    tag == Some(StanzaTag::Message)
        || (tag == Some(StanzaTag::Status) && is_non_newsletter_status_stanza(node))
}

fn group_repair_time_left(
    ack_at: wacore::time::Instant,
    now: wacore::time::Instant,
    minutes: i64,
) -> Duration {
    let duration = Duration::from_secs(
        u64::try_from(minutes)
            .ok()
            .filter(|minutes| *minutes > 0)
            .unwrap_or(5)
            .saturating_mul(60),
    );
    (ack_at + duration).saturating_duration_since(now)
}

impl Client {
    pub(super) fn feed_received_data(
        &self,
        decoder: &mut wacore::framing::FrameDecoder,
        data: bytes::Bytes,
    ) -> usize {
        // A ten-second gap separates bursts before the next keepalive reply.
        // Active traffic keeps its amortized accumulator and reads the clock once.
        const IDLE_BUFFER_GAP: Duration = Duration::from_secs(10);
        let now = self.runtime.monotonic_time();
        let idle = self
            .stats
            .last_data_received()
            .is_some_and(|last| now.saturating_duration_since(last) >= IDLE_BUFFER_GAP);
        // No activity stamp here: bytes that never authenticate must not
        // cancel the dead-socket watchdog. `process_received_data` stamps on
        // the first frame that decrypts, as WA Web cancels its timer only
        // once a stanza parses.
        let bytes = data.len();
        if idle {
            decoder.feed_owned_after_idle(data);
        } else {
            decoder.feed_owned(data);
        }
        bytes
    }

    /// Read the current semaphore generation and pool atomically under the mutex.
    pub(crate) fn read_message_semaphore(&self) -> (u64, MessagePermitSemaphore) {
        let guard = match self.message_processing_semaphore.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        (
            self.message_semaphore_generation.load(Ordering::SeqCst),
            guard.clone(),
        )
    }

    /// Replace the message processing semaphore and bump the generation counter.
    ///
    /// Both operations happen under the same mutex hold so readers always see
    /// a consistent (generation, pool) pair. Must be called from a non-async
    /// context or inside a scoped block (MutexGuard is !Send).
    fn install_message_semaphore(&self, pool: MessagePermitSemaphore) {
        let mut guard = match self.message_processing_semaphore.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        *guard = pool;
        self.message_semaphore_generation
            .fetch_add(1, Ordering::SeqCst);
    }

    /// Install the offline-drain semaphore: `offline_drain_permits` concurrent
    /// stanzas, and a quiescence that takes all of them.
    pub(crate) fn swap_to_drain_semaphore(&self) {
        self.install_message_semaphore(MessagePermitSemaphore::drain(self.offline_drain_permits));
    }

    /// Install the live semaphore: `MESSAGE_LIVE_PERMITS` stanzas, single-permit
    /// quiescence.
    pub(crate) fn swap_to_live_semaphore(&self) {
        self.install_message_semaphore(MessagePermitSemaphore::live(MESSAGE_LIVE_PERMITS));
    }

    /// Test-only generic swap: `permits` stanzas with single-permit quiescence.
    /// `1` therefore still yields a fully serialized drain, matching the old
    /// fixture semantics.
    #[cfg(test)]
    pub(crate) fn swap_message_semaphore(&self, permits: usize) {
        self.install_message_semaphore(MessagePermitSemaphore::live(permits));
    }

    /// One permit acquire on `semaphore`, warning after 10s of waiting — a
    /// stalled holder freezes every lane and sender with no other signal, so
    /// surface long waits instead of hanging silently. The slow path keeps ONE
    /// acquire future alive across warn ticks so the waiter never loses its
    /// queue position.
    async fn acquire_arc_with_warn(
        &self,
        semaphore: &Arc<async_lock::Semaphore>,
    ) -> async_lock::SemaphoreGuardArc {
        const PERMIT_WAIT_WARN: Duration = Duration::from_secs(10);
        match semaphore.try_acquire_arc() {
            Some(permit) => permit,
            None => {
                let acquire = semaphore.acquire_arc();
                futures::pin_mut!(acquire);
                let sleep = self.runtime.sleep(PERMIT_WAIT_WARN);
                futures::pin_mut!(sleep);
                match futures::future::select(&mut acquire, sleep).await {
                    futures::future::Either::Left((permit, _)) => permit,
                    futures::future::Either::Right(((), _)) => {
                        warn!(
                            "Message-processing permit not acquired after {PERMIT_WAIT_WARN:?} (drain_active={}); a stanza worker or drain flush may be stalled",
                            self.inbound_commit_batch.is_active()
                        );
                        acquire.await
                    }
                }
            }
        }
    }

    /// Acquire one permit from the CURRENT message-processing semaphore.
    ///
    /// The semaphore can be swapped while a waiter sleeps (offline online
    /// transition); a permit from the stale semaphore would be a no-op guard,
    /// so re-acquire until generation and semaphore agree. Shared by stanza
    /// processing and the commit batcher: both must serialize on the same
    /// instance for the drain-flush safety argument to hold.
    pub(crate) async fn acquire_message_processing_permit(&self) -> async_lock::SemaphoreGuardArc {
        loop {
            let (generation, pool) = self.read_message_semaphore();
            let permit = self.acquire_arc_with_warn(&pool.semaphore).await;
            if generation == self.message_semaphore_generation.load(Ordering::SeqCst) {
                return permit;
            }
            // Generation changed while waiting: drop the stale permit and
            // retry with the new semaphore.
            drop(permit);
        }
    }

    /// Acquire every permit the current pool's quiescence requires — all of
    /// them on the drain pool (so no stanza is mid-decrypt while a batch flush
    /// or mode transition persists the whole Signal cache), one on the live
    /// pool. A pool-local mutex serializes collectors so they cannot retain
    /// disjoint subsets forever. A generation swap mid-acquire drops the
    /// partial hold and retries on the new pool.
    pub(crate) async fn acquire_message_quiescence(&self) -> Vec<async_lock::SemaphoreGuardArc> {
        loop {
            let (generation, pool) = self.read_message_semaphore();
            // Fairness of individual acquires cannot prevent two collectors
            // from each retaining half the pool. Only one may collect at a time.
            let _collector = pool.quiesce_lock.lock().await;
            let mut permits = Vec::with_capacity(pool.quiesce_permits);
            for _ in 0..pool.quiesce_permits {
                permits.push(self.acquire_arc_with_warn(&pool.semaphore).await);
            }
            if generation == self.message_semaphore_generation.load(Ordering::SeqCst) {
                return permits;
            }
            // Generation changed mid-acquire: drop the stale guards and retry
            // with the new pool.
            drop(permits);
        }
    }

    /// Run `work` under the full drain quiescence from inside a stanza worker.
    /// The worker's own permit is released first — holding it while waiting
    /// for the rest would deadlock against every other stanza doing the same —
    /// then all permits are taken, `work` runs, and one permit is reacquired
    /// for the caller. The stanza's already-enqueued batch entries are safe to
    /// expose this way: they ride the batch being flushed, so the release
    /// cannot surface an uncommitted ratchet advance.
    ///
    /// Returns [`PermitSuspension::Reconnected`] when the connection was
    /// replaced while suspended: the caller must abandon its remaining
    /// payloads unacked so the server redelivers them.
    /// Build the commit future only after acquiring the permits so each chat
    /// worker carries a single copy of its state across suspension.
    pub(crate) async fn with_stanza_permit_suspended<F: Future<Output = bool>>(
        &self,
        slot: &mut Option<async_lock::SemaphoreGuardArc>,
        lane_generation: u64,
        work: impl FnOnce() -> F,
    ) -> (PermitSuspension, bool) {
        drop(slot.take());
        let quiescence = self.acquire_message_quiescence().await;
        if self.connection_generation.load(Ordering::Acquire) != lane_generation {
            return (PermitSuspension::Reconnected, false);
        }
        let result = work().await;
        drop(quiescence);
        if self.connection_generation.load(Ordering::Acquire) != lane_generation {
            return (PermitSuspension::Reconnected, result);
        }
        *slot = Some(self.acquire_message_processing_permit().await);
        let suspension = if self.connection_generation.load(Ordering::Acquire) == lane_generation {
            PermitSuspension::Resumed
        } else {
            PermitSuspension::Reconnected
        };
        (suspension, result)
    }

    /// Read until the connection ends, reporting how it ended.
    ///
    /// Deliberately NOT instrumented, on the same grounds as `keepalive_loop`
    /// and `run`: a span opened here lives for the whole connection — days on a
    /// long-lived session — so nothing exports until the disconnect, every
    /// per-frame span hangs off a parent that never closes, and any duration
    /// histogram over it measures uptime rather than work. The loop's entry and
    /// exit are events instead, and the per-frame spans (`wa.conn.node`,
    /// `wa.conn.decrypt_frame`) keep their own timing.
    pub(crate) async fn read_messages_loop(
        self: &Arc<Self>,
    ) -> Result<ReadLoopExit, ReadLoopError> {
        debug!("Starting message processing loop...");
        let outcome = self.read_messages_loop_inner().await;
        // The exit reason at the same level as the entry: with the span gone,
        // this is what pairs a loop that started with the connection that ended
        // it. Severity stays with the callers — `drive_connection` decides
        // which of these is worth an event and which is routine.
        match &outcome {
            Ok(ReadLoopExit::Expected) => {
                debug!("Message processing loop exited: expected disconnect.")
            }
            Ok(ReadLoopExit::ServerRecycle(reason)) => {
                debug!("Message processing loop exited: stream recycled ({reason:?}).")
            }
            Err(e) => debug!("Message processing loop exited with an error: {e}"),
        }
        outcome
    }

    async fn read_messages_loop_inner(self: &Arc<Self>) -> Result<ReadLoopExit, ReadLoopError> {
        let mut rx_guard = self.transport_events.lock().await;
        let transport_events = rx_guard
            .take()
            .ok_or(ReadLoopError::NotStarted("not connected"))?;
        drop(rx_guard);

        // The noise socket is installed before this loop starts (connect_internal)
        // and replaced only across reconnects, which tear this loop down first —
        // so resolve it once instead of locking the mutex per frame.
        let noise_socket = self
            .get_noise_socket()
            .map_err(|_| ReadLoopError::NotStarted("no noise socket"))?;

        // Frame decoder to parse incoming data
        let mut frame_decoder = wacore::framing::FrameDecoder::new();
        let shutdown = self.connection_shutdown_signal();
        // Subscribe once: a fresh wait_for_shutdown() inside the select allocated an
        // event_listener on every frame. The signal is one-shot, so a single pinned
        // listener still catches an in-loop firing.
        let shutdown_fut = wacore::runtime::wait_for_shutdown(&shutdown).fuse();
        futures::pin_mut!(shutdown_fut);

        // Bytes that arrived coalesced with the ServerHello were read by the
        // handshake, before this loop existed. They are the stream's first
        // frames, ahead of anything the transport delivers next, so they
        // enter through the same single processing call as every later read.
        let mut consecutive_decrypt_failures: u32 = 0;
        let mut pending = noise_socket.take_initial_buffered();
        loop {
            let data = match pending.take() {
                Some(buffered) => *buffered,
                None => loop {
                    futures::select_biased! {
                        _ = shutdown_fut => {
                            debug!("Shutdown signaled in message loop. Exiting message loop.");
                            return Ok(ReadLoopExit::Expected);
                        },
                        event_result = transport_events.recv().fuse() => {
                            match event_result {
                                Ok(crate::transport::TransportEvent::DataReceived(data)) => {
                                    break data;
                                },
                                Ok(crate::transport::TransportEvent::Disconnected(reason)) => {
                                    if !self.expected_session_disconnect(Ordering::Relaxed) {
                                        // A routine server recycle (clean EOF / normal close) is not
                                        // an error — quiet log, Ok exit. A real transport error stays
                                        // WARN + Err so it's never hidden behind reconnect noise.
                                        if reason.is_clean_shutdown() {
                                            info!("Connection closed by server ({reason}); reconnecting.");
                                            return Ok(ReadLoopExit::ServerRecycle(reason));
                                        }
                                        warn!("Transport disconnected: {reason}; reconnecting.");
                                        return Err(ReadLoopError::Transport(reason));
                                    } else {
                                        debug!("Transport disconnected as expected: {reason}");
                                        return Ok(ReadLoopExit::Expected);
                                    }
                                }
                                // Event channel closed (no DisconnectReason available) — the
                                // transport task ended without reporting why. No reason means we
                                // can't prove it was a clean recycle, so it stays loud (WARN),
                                // matching the conservative `Unknown` rule in is_clean_shutdown.
                                Err(_) => {
                                    if !self.expected_session_disconnect(Ordering::Relaxed) {
                                        warn!("Transport event channel closed; reconnecting.");
                                        return Err(ReadLoopError::ChannelClosed);
                                    } else {
                                        return Ok(ReadLoopExit::Expected);
                                    }
                                }
                                Ok(crate::transport::TransportEvent::Connected) => {
                                    // Already handled during handshake, but could be useful for logging
                                    debug!("Transport connected event received");
                                }
                            }
                        }
                    }
                },
            };
            // Boxed: idle connections retain this loop's future, and only a
            // live batch needs the processing state inside it.
            if let Some(exit) = Box::pin(self.process_received_data(
                &mut frame_decoder,
                &noise_socket,
                &shutdown,
                &mut consecutive_decrypt_failures,
                data,
            ))
            .await?
            {
                // Local teardown marks the disconnect expected before draining
                // receipts. Reader cleanup would cancel those sends. Pairing
                // also marks an expected exit but owns no local drain.
                if self.reader_drain_owners.load(Ordering::Acquire) != 0 {
                    shutdown_fut.await;
                }
                return Ok(exit);
            }
        }
    }

    /// Feed one transport read through the frame decoder and process every
    /// complete frame in it. Returns the loop exit when processing signalled
    /// an expected disconnect mid-batch, and an error when consecutive AEAD
    /// failures declare the read counter desynced.
    pub(crate) async fn process_received_data(
        self: &Arc<Self>,
        frame_decoder: &mut wacore::framing::FrameDecoder,
        noise_socket: &NoiseSocket,
        shutdown: &wacore::runtime::ShutdownSignal,
        consecutive_decrypt_failures: &mut u32,
        data: bytes::Bytes,
    ) -> Result<Option<ReadLoopExit>, ReadLoopError> {
        // Consumed here, before any await below: a read the transport still
        // shares is copied and released, so the node processed further down
        // never keeps a second copy of its bytes alive; a read the transport
        // handed over outright is adopted without either.
        let wire_bytes = self.feed_received_data(frame_decoder, data);

        // Frame decryption must be sequential (noise protocol counter), but
        // node processing spawns concurrently after decryption.
        let mut frames_in_batch: u32 = 0;
        let mut authenticated = false;
        while let Some(encrypted_frame) = frame_decoder.decode_frame() {
            match self.decrypt_frame(noise_socket, encrypted_frame) {
                DecryptOutcome::Node(node) => {
                    *consecutive_decrypt_failures = 0;
                    if !authenticated {
                        authenticated = true;
                        self.stats
                            .mark_recv_activity_at(self.runtime.monotonic_time());
                    }
                    // Ack-bearing stanzas never wait on this reader.
                    if self.processes_inline(node.get()) {
                        self.process_decrypted_node_scoped(node, shutdown).await;
                    } else {
                        let client = self.clone();
                        let shutdown = shutdown.clone();
                        self.runtime.spawn_detached(Box::pin(async move {
                            client.process_decrypted_node_scoped(node, &shutdown).await;
                        }));
                    }
                }
                DecryptOutcome::Dropped => {
                    *consecutive_decrypt_failures = 0;
                    if !authenticated {
                        authenticated = true;
                        self.stats
                            .mark_recv_activity_at(self.runtime.monotonic_time());
                    }
                }
                DecryptOutcome::Failed => {
                    *consecutive_decrypt_failures += 1;
                    if *consecutive_decrypt_failures >= MAX_CONSECUTIVE_DECRYPT_FAILURES {
                        log::error!(
                            target: "Client/Recv",
                            "{} consecutive frames failed AEAD decryption; recycling the connection",
                            consecutive_decrypt_failures,
                        );
                        self.stats.record_recv_batch_authenticated_with(
                            wire_bytes,
                            frames_in_batch + 1,
                            authenticated,
                            || self.runtime.monotonic_time(),
                        );
                        return Err(ReadLoopError::DecryptDesync(*consecutive_decrypt_failures));
                    }
                }
            }

            // Check if we should exit after processing (e.g., after 515 stream error)
            if shutdown.is_fired() || self.expected_session_disconnect(Ordering::Acquire) {
                debug!(
                    "Expected disconnect signaled during frame processing. Exiting message loop."
                );
                // The batch (this frame included — its counter increment is
                // below) must not vanish from the wire counters on this exit path.
                self.stats.record_recv_batch_authenticated_with(
                    wire_bytes,
                    frames_in_batch + 1,
                    authenticated,
                    || self.runtime.monotonic_time(),
                );
                return Ok(Some(ReadLoopExit::Expected));
            }

            // Cooperative yield — frequency and behavior are runtime-defined.
            frames_in_batch += 1;
            if frames_in_batch.is_multiple_of(self.runtime.yield_frequency())
                && let Some(yield_fut) = self.runtime.yield_now()
            {
                yield_fut.await;
            }
        }

        // Count the batch and refresh the timestamp after processing so the
        // keepalive loop sees the batch completion time, not just the arrival
        // time. Prevents stale reads when a large batch (e.g. offline sync)
        // takes seconds to drain.
        self.stats.record_recv_batch_authenticated_with(
            wire_bytes,
            frames_in_batch,
            authenticated,
            || self.runtime.monotonic_time(),
        );
        Ok(None)
    }

    /// Decrypt a frame and return the parsed node as a zero-copy OwnedNodeRef.
    /// This must be called sequentially due to noise protocol counter requirements.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.conn.decrypt_frame", level = "trace", skip_all)
    )]
    pub(crate) fn decrypt_frame(
        &self,
        noise_socket: &NoiseSocket,
        encrypted_frame: bytes::BytesMut,
    ) -> DecryptOutcome {
        let decrypted_payload = match noise_socket.decrypt_frame(encrypted_frame) {
            Ok(p) => p,
            Err(e) => {
                log::error!("Failed to decrypt frame: {e}");
                return DecryptOutcome::Failed;
            }
        };

        // Only while a streaming waiter is pending, and only when no observer
        // needs every node as a tree: the peek reads the root's head twice for
        // a plain frame, which the ordinary path is not asked to pay.
        if self.stream_waiter_count.load(Ordering::Acquire) > 0
            && self.node_waiter_count.load(Ordering::Acquire) == 0
            && !self.raw_node_forwarding_enabled()
        {
            match self.route_frame_to_stream(&decrypted_payload) {
                Ok(FrameRoute::Streamed) => return DecryptOutcome::Dropped,
                Ok(FrameRoute::Inflated(node_bytes)) => {
                    return match wacore_binary::OwnedNodeRef::new(node_bytes) {
                        Ok(owned) => DecryptOutcome::Node(owned),
                        Err(e) => {
                            log::warn!(target: "Client/Recv", "Failed to unmarshal node: {e}");
                            DecryptOutcome::Dropped
                        }
                    };
                }
                Ok(FrameRoute::Untouched) => {}
                Err(e) => {
                    log::warn!(target: "Client/Recv", "Failed to decode frame: {e}");
                    return DecryptOutcome::Dropped;
                }
            }
        }

        let buffer = match wacore_binary::util::unpack_bytes(decrypted_payload) {
            Ok(data) => data,
            Err(e) => {
                log::warn!(target: "Client/Recv", "Failed to decompress frame: {e}");
                return DecryptOutcome::Dropped;
            }
        };

        match wacore_binary::OwnedNodeRef::new(buffer) {
            Ok(owned) => DecryptOutcome::Node(owned),
            Err(e) => {
                log::warn!(target: "Client/Recv", "Failed to unmarshal node: {e}");
                DecryptOutcome::Dropped
            }
        }
    }

    /// Look at a decrypted frame's root before deciding how to decode it.
    ///
    /// An `<iq type="result">` whose id a streaming waiter is registered under
    /// is consumed by that waiter here, on the read loop, and never becomes a
    /// tree. Anything else is handed back for the ordinary decode: a compressed
    /// frame as its inflated node bytes (the peek already inflated the head,
    /// and the rest follows into the same buffer), a plain one untouched.
    fn route_frame_to_stream(
        &self,
        packed: &[u8],
    ) -> Result<FrameRoute, wacore_binary::BinaryError> {
        let mut stream = wacore_binary::NodeStream::from_packed(packed)?;
        let Some(root) = stream.open()? else {
            return Err(wacore_binary::BinaryError::EmptyData);
        };
        let sink = if matches!(StanzaTag::try_from(root.tag.as_ref()), Ok(StanzaTag::Iq))
            && root.attr_str("type").as_deref() == Some("result")
            && let Some(id) = root.attr_str("id")
        {
            self.response_waiters_guard().take_stream(&id)
        } else {
            None
        };
        if let Some(sink) = sink {
            // No node exists for this response, so nothing that observes nodes
            // (`subsystem::on_response`, the per-stanza debug log) sees it;
            // a session with such an observer attached never gets here.
            debug!(target: "Client/Recv", "<iq type=\"result\"> consumed as a stream");
            sink(StreamedResponse::Stream(&mut stream));
            return Ok(FrameRoute::Streamed);
        }
        match stream.into_inflated() {
            Some(inflated) => Ok(FrameRoute::Inflated(inflated?)),
            None => Ok(FrameRoute::Untouched),
        }
    }

    #[cfg(test)]
    pub(crate) fn process_decrypted_node(
        self: &Arc<Self>,
        node: wacore_binary::OwnedNodeRef,
    ) -> impl Future<Output = ()> + '_ {
        let shutdown = self.connection_shutdown_signal();
        async move { self.process_decrypted_node_scoped(node, &shutdown).await }
    }

    /// Process an already-decrypted node under the read loop's original connection.
    /// This can be spawned concurrently since it doesn't depend on noise protocol state.
    /// The node is wrapped in Arc to avoid cloning when passing through handlers.
    fn process_decrypted_node_scoped<'a>(
        self: &'a Arc<Self>,
        node: wacore_binary::OwnedNodeRef,
        shutdown: &'a wacore::runtime::ShutdownSignal,
    ) -> impl Future<Output = ()> + 'a {
        // A detached handler may first be polled after the next connection starts.
        let shared = if shutdown.is_fired() {
            None
        } else if node.tag() == StanzaTag::Ack.as_str()
            && !self.raw_node_forwarding_enabled()
            && self.node_waiter_count.load(Ordering::Acquire) == 0
            && !self.offline_sync_metrics.active.load(Ordering::Acquire)
        {
            // The usual response-waiter path borrows the node and can skip the Arc.
            use crate::logging::StanzaSummary;
            debug!(target: "Client/Recv", "{}", StanzaSummary::from(node.get()));
            self.handle_ack_response_owned(node);
            None
        } else {
            Some(Arc::new(node))
        };
        // Keep the decoded node's inline storage out of the reader's future.
        async move {
            if let Some(node) = shared {
                self.process_node_scoped(node, shutdown, true).await;
            }
        }
    }

    /// Process a node wrapped in Arc. Handlers receive the Arc and can share/store it cheaply.
    #[cfg(any(test, feature = "bench-harness", feature = "test-support"))]
    pub(crate) async fn process_node(self: &Arc<Self>, node: Arc<wacore_binary::OwnedNodeRef>) {
        let shutdown = self.connection_shutdown_signal();
        self.process_node_scoped(node, &shutdown, false).await;
    }

    pub(crate) fn process_queued_group_notification(
        self: &Arc<Self>,
        node: Arc<wacore_binary::OwnedNodeRef>,
        generation: u64,
        shutdown: wacore::runtime::ShutdownSignal,
        mut offline: Option<offline_resume::OfflinePendingGuard>,
    ) -> wacore::runtime::BoxFuture<'_, ()> {
        Box::pin(async move {
            if NotificationScope::new(generation, &shutdown).is_current(self) {
                self.dispatch_node_scoped(
                    node,
                    &shutdown,
                    Some(StanzaTag::Notification),
                    generation,
                    &mut offline,
                )
                .await;
            }
        })
    }

    fn queues_group_notification(&self, node: &wacore_binary::NodeRef<'_>) -> bool {
        self.group_notification_durability_hook.get().is_some()
            && node.tag == StanzaTag::Notification.as_str()
            && node.attrs().optional_string("type").as_deref()
                == Some(NotificationType::WGp2.as_str())
            && node.attrs().optional_jid("from").is_some()
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.conn.node", level = "trace", skip_all, fields(tag = %node.get().tag.as_ref()))
    )]
    async fn process_node_scoped(
        self: &Arc<Self>,
        node: Arc<wacore_binary::OwnedNodeRef>,
        shutdown: &wacore::runtime::ShutdownSignal,
        enqueue_group: bool,
    ) {
        let generation = self.connection_generation.load(Ordering::Acquire);
        use crate::logging::StanzaSummary;
        let nr = node.get();
        // Classified once; every gate below dispatches on the enum instead of
        // re-comparing the tag string.
        let tag = StanzaTag::try_from(nr.tag.as_ref()).ok();
        let group_scope = (enqueue_group && self.queues_group_notification(nr))
            .then(|| NotificationScope::new(generation, shutdown));

        // --- Offline Sync Tracking ---
        if tag == Some(StanzaTag::InfoBanner) {
            // Check for offline_preview child to get expected count
            if let Some(preview) = nr.get_optional_child("offline_preview") {
                let count: usize = preview
                    .get_attr("count")
                    .map(|v| v.as_str())
                    .and_then(|s| s.parse::<u64>().ok())
                    .map_or(0, |v| usize::try_from(v).unwrap_or(usize::MAX));

                if !offline_resume::completion_started(self, generation) {
                    if count == 0 {
                        // An empty backlog completes a sync that never started.
                        // Against a drain already in place a zero preview adds
                        // nothing and only shifts its inactivity window.
                        if !self.offline_batch.note_preview_activity(generation) {
                            self.offline_sync_metrics
                                .active
                                .store(false, Ordering::Release);
                            debug!(target: "Client/OfflineSync", "Sync COMPLETED: 0 items.");
                        }
                    } else {
                        // The coordinator owns the announcement. The first preview
                        // of a generation starts the counts and a repeat adds
                        // to the total without touching processed work, however
                        // late it lands. Use stronger memory ordering for these
                        // state transitions.
                        match self.offline_batch.note_preview(generation, count) {
                            offline_resume::PreviewNote::Started { announced } => {
                                self.offline_sync_metrics
                                    .total_messages
                                    .store(announced, Ordering::Release);
                                self.offline_sync_metrics
                                    .processed_messages
                                    .store(0, Ordering::Release);
                                self.offline_sync_metrics
                                    .active
                                    .store(true, Ordering::Release);
                                match self.offline_sync_metrics.start_time.lock() {
                                    Ok(mut guard) => *guard = Some(self.runtime.monotonic_time()),
                                    Err(poison) => {
                                        *poison.into_inner() = Some(self.runtime.monotonic_time())
                                    }
                                }
                                debug!(target: "Client/OfflineSync", "Sync STARTED: Expecting {} items.", announced);
                            }
                            offline_resume::PreviewNote::Accumulated {
                                announced,
                                schedule_continuation,
                                retry_failed_pull,
                            } => {
                                self.offline_sync_metrics
                                    .total_messages
                                    .store(announced, Ordering::Release);
                                if schedule_continuation {
                                    // The coordinator marked one continuation
                                    // pending in the same transition that added
                                    // the backlog. Spawn its debounced task. No
                                    // first batch is claimed here.
                                    offline_resume::spawn_scheduled_continuation(
                                        Arc::clone(self),
                                        generation,
                                    );
                                }
                                if retry_failed_pull {
                                    offline_resume::spawn_failed_pull_retry(
                                        Arc::clone(self),
                                        generation,
                                    );
                                }
                                // A drain that reached its first total stops
                                // counting, but its start stamp stands until the
                                // end marker claims the drain. Added items are
                                // counted again; after that claim they are not.
                                let claimed = match self.offline_sync_metrics.start_time.lock() {
                                    Ok(guard) => guard.is_none(),
                                    Err(poison) => poison.into_inner().is_none(),
                                };
                                if !claimed {
                                    self.offline_sync_metrics
                                        .active
                                        .store(true, Ordering::Release);
                                }
                            }
                            offline_resume::PreviewNote::Stale => {}
                        }
                    }
                }
            } else if self.offline_sync_metrics.active.load(Ordering::Acquire)
                && nr.get_optional_child("offline").is_some()
            {
                // Handle end marker: <ib><offline count="N"/> signals sync completion
                // Only <ib> with an <offline> child is a real end marker.
                // Other <ib> children (thread_metadata, edge_routing, dirty) are NOT end markers.
                let processed = self
                    .offline_sync_metrics
                    .processed_messages
                    .load(Ordering::Acquire);
                let elapsed = match self.offline_sync_metrics.start_time.lock() {
                    Ok(guard) => guard
                        .map(|t| self.runtime.monotonic_time().saturating_duration_since(t))
                        .unwrap_or_default(),
                    Err(poison) => poison
                        .into_inner()
                        .map(|t| self.runtime.monotonic_time().saturating_duration_since(t))
                        .unwrap_or_default(),
                };
                debug!(target: "Client/OfflineSync", "Sync COMPLETED: End marker received. Processed {} items in {:.2?}.", processed, elapsed);
                self.offline_sync_metrics
                    .active
                    .store(false, Ordering::Release);
            }
        }

        // Track progress if active
        let mut offline = None;
        if self.offline_sync_metrics.active.load(Ordering::Acquire) {
            // Check for 'offline' attribute on relevant stanzas
            if nr.get_attr("offline").is_some() {
                let processed = self
                    .offline_sync_metrics
                    .processed_messages
                    .fetch_add(1, Ordering::Release)
                    + 1;
                let total = self
                    .offline_sync_metrics
                    .total_messages
                    .load(Ordering::Acquire);

                if processed.is_multiple_of(50) || processed == total {
                    trace!(target: "Client/OfflineSync", "Sync Progress: {}/{}", processed, total);
                }

                let pending = total.saturating_sub(processed);
                let lane_bound = group_scope.is_some() || reaches_message_handler(tag, nr);
                offline = offline_resume::on_offline_stanza_arrived(
                    self, generation, pending, lane_bound,
                );

                if processed >= total {
                    let elapsed = match self.offline_sync_metrics.start_time.lock() {
                        Ok(guard) => guard
                            .map(|t| self.runtime.monotonic_time().saturating_duration_since(t))
                            .unwrap_or_default(),
                        Err(poison) => poison
                            .into_inner()
                            .map(|t| self.runtime.monotonic_time().saturating_duration_since(t))
                            .unwrap_or_default(),
                    };
                    debug!(target: "Client/OfflineSync", "Sync COMPLETED: Processed {} items in {:.2?}.", processed, elapsed);
                    self.offline_sync_metrics
                        .active
                        .store(false, Ordering::Release);
                }
            }
        }
        // --- End Tracking ---

        if tag == Some(StanzaTag::Iq)
            && let Some(sync_node) = nr.get_optional_child("sync")
            && let Some(collection_node) = sync_node.get_optional_child("collection")
        {
            let name = collection_node.attrs().optional_string("name");
            let name = name.as_deref().unwrap_or("<unknown>");
            debug!(target: "Client/Recv", "Received app state sync response for '{name}' (hiding content).");
        } else {
            debug!(target: "Client/Recv","{}", StanzaSummary::from(nr));
        }

        // Emit raw node before any early returns so all decoded stanzas
        // (including IQ responses and xmlstreamend) reach external observers
        if self.raw_node_forwarding_enabled() {
            self.core
                .event_bus
                .dispatch(Event::RawNode(Arc::clone(&node)));
        }

        if tag == Some(StanzaTag::XmlStreamEnd) {
            if self.expected_session_disconnect(Ordering::Relaxed) {
                debug!("Received <xmlstreamend/>, expected disconnect.");
            } else {
                // A bare <xmlstreamend/> is the server cleanly ending the stream
                // (a recycle). We reconnect, so this is routine, not an error.
                info!("Received <xmlstreamend/> (server stream end); reconnecting.");
            }
            self.notify_connection_shutdown();
            return;
        }

        // Check generic node waiters (zero-cost when none registered)
        if self.node_waiter_count.load(Ordering::Acquire) > 0 {
            self.resolve_node_waiters(&node);
        }

        // WAComms.be correlates result/error only. An inbound get/set may use
        // the same ID as an outstanding request without being its response.
        if tag == Some(StanzaTag::Iq)
            && nr
                .get_attr("type")
                .is_some_and(|kind| matches!(kind.as_str().as_ref(), "result" | "error"))
            && let Some(id) = nr.get_attr("id").map(|v| v.as_str())
            && let Some(waiter) = self.response_waiters_guard().remove(id.as_ref())
        {
            // An IQ id never carries a phash waiter (those are registered under
            // message ids), so a mismatch here means the id space collided.
            match waiter {
                ResponseWaiter::Iq(sender) => {
                    subsystem::on_response(self, nr);
                    if sender.send(Arc::clone(&node)).is_err() {
                        warn!(target: "Client/IQ", "Failed to send IQ response to waiter. Receiver was likely dropped.");
                    }
                }
                // A response the frame path did not stream (an error stanza,
                // or one held whole for an observer) still resolves its waiter.
                ResponseWaiter::Stream(sink) => {
                    subsystem::on_response(self, nr);
                    sink(StreamedResponse::Node(&node));
                }
                ResponseWaiter::Phash(_)
                | ResponseWaiter::PhonePhash(_)
                | ResponseWaiter::GroupPhash(_, _)
                | ResponseWaiter::TimedAck(_)
                | ResponseWaiter::StatusSkdm(_) => {
                    warn!(target: "Client/IQ", "IQ id collided with a pending ack waiter; dropping it");
                }
            }
            return;
        }

        if let Some(scope) = group_scope {
            // Account for arrival and notify raw observers before enqueueing.
            // Host storage may pause this group's worker, but must not delay
            // offline pull-batch accounting or another group's admissions.
            let mut cancelled = false;
            scope
                .run(
                    self,
                    Box::pin(
                        crate::handlers::message::MessageHandler::handle_inline_scoped(
                            Arc::clone(self),
                            node,
                            &mut cancelled,
                            Some(scope),
                        ),
                    ),
                )
                .await;
            return;
        }
        self.dispatch_node_scoped(node, shutdown, tag, generation, &mut offline)
            .await;
    }

    /// Drain a receipt section and ack off the socket reader. The stanza
    /// itself was already intercepted/handled inline in arrival order;
    /// only acceptance waiting moves to a task.
    fn spawn_receipt_section_ack(
        self: &Arc<Self>,
        section: wacore::types::events::GuaranteedSection,
        generation: u64,
        shutdown: wacore::runtime::ShutdownSignal,
        ack: Option<Arc<wacore_binary::OwnedNodeRef>>,
        offline: Option<offline_resume::OfflinePendingGuard>,
    ) {
        let client = Arc::clone(self);
        let guard = self.outbound_flush.try_track();
        self.runtime.spawn_detached(Box::pin(async move {
            let mut section = section;
            let outcome = client
                .drain_guaranteed_section_outcome(
                    &mut section,
                    Some(generation),
                    false,
                    guard.is_some(),
                )
                .await;
            // Once teardown closes the scope, release its guard so the
            // flush is not held behind a full mailbox, then keep draining
            // detached: delivery can still land, only the ack is withheld
            // for redelivery.
            if outcome == wacore::types::events::SectionDrain::Waiting
                && guard.is_some()
                && client.outbound_flush.is_closed()
            {
                drop(guard);
                // Weak from here: a paused client whose host drops its last
                // handle must still reach terminal shutdown instead of
                // being kept alive by this drain.
                let runtime = client.runtime.clone();
                let terminal = client.shutdown_signal();
                let weak = Arc::downgrade(&client);
                drop(client);
                loop {
                    if weak.upgrade().is_none() || terminal.is_fired() {
                        return;
                    }
                    match Self::drain_section_without_client(
                        &runtime,
                        &terminal,
                        &mut section,
                        Duration::from_secs(5),
                        false,
                    )
                    .await
                    {
                        wacore::types::events::SectionDrain::Waiting => {
                            runtime.sleep(Duration::from_millis(50)).await;
                        }
                        _ => return,
                    }
                }
            }
            let accepted = outcome == wacore::types::events::SectionDrain::Accepted;
            if accepted
                && !shutdown.is_fired()
                && !client.outbound_flush.is_closed()
                && let Some(node) = ack
            {
                client.maybe_deferred_ack(node, &shutdown, offline).await;
            }
        }));
    }

    async fn dispatch_node_scoped(
        self: &Arc<Self>,
        node: Arc<wacore_binary::OwnedNodeRef>,
        shutdown: &wacore::runtime::ShutdownSignal,
        tag: Option<StanzaTag>,
        generation: u64,
        offline: &mut Option<offline_resume::OfflinePendingGuard>,
    ) {
        use crate::logging::StanzaSummary;
        let nr = node.get();
        let mut cancelled = false;

        // Most messages do not need a transport <ack> from this generic gate.
        // Move those nodes into their chat lane instead of retaining a second
        // Arc in this dispatcher while decryption starts. Besides removing an
        // atomic refcount pair, this lets a large uniquely-owned pkmsg donate
        // its receive buffer to authenticated in-place decryption. Newsletter
        // and status messages keep the extra owner for interceptor responses;
        // built-in status and newsletter processing own their responses after
        // their lane work reaches a terminal outcome.
        let should_ack = Self::should_ack_stanza(tag, nr);
        let deferred_ack_node = should_ack.then(|| Arc::clone(&node));
        // An inline receipt (nothing observes it) emits no event, so a
        // section here would only let an unrelated retained event park
        // the socket reader behind a full mailbox.
        let mut section = (should_ack
            && matches!(
                tag,
                Some(StanzaTag::Receipt | StanzaTag::Notification | StanzaTag::Call)
            )
            && !(tag == Some(StanzaTag::Receipt)
                && !self.has_stanza_interceptors()
                && self.processes_inline(nr)))
        .then(|| self.core.event_bus.begin_guaranteed_section());

        // A claimed group notification still owes an ACK, so persistence must
        // precede both interceptors and the built-in group effects.
        let group_capture_generation = if tag == Some(StanzaTag::Notification) {
            match crate::handlers::notification::NotificationHandler::capture_group(
                self, &node, shutdown, generation,
            )
            .await
            {
                Ok(generation) => generation,
                Err(()) => return,
            }
        } else {
            None
        };

        // An interceptor runs before the built-in pipeline so a consumer can
        // act on a stanza this version does not model, instead of watching it
        // get nacked.
        if self.has_stanza_interceptors()
            && !is_connection_critical(nr)
            && self.intercept_stanza(&node, generation, shutdown)
        {
            // A claim does not change what the server is owed. Where this
            // client would have acked it still acks; where it would have nacked
            // a tag it does not model, the claim turns that into an ack,
            // because someone did handle it. This does not establish server
            // redelivery behavior.
            //
            // A tag the client models but answers some other way gets nothing
            // here: a direct <message> draws a delivery <receipt>, an <iq>
            // draws an <iq type="result">, and a generic <ack class="message">
            // is neither. Inventing one is worse than silence — whoever claimed
            // the stanza took on the reply. The tags `should_ack` covers are
            // unaffected; they were already answered above.
            //
            // Same identity requirement as the nack path: without `id` and
            // `from` there is nothing to address.
            let ack = deferred_ack_node.or_else(|| {
                (!crate::handlers::router::models(tag)
                    && nr.get_attr("id").is_some()
                    && nr.get_attr("from").is_some())
                .then(|| Arc::clone(&node))
            });
            // A claimed message never reaches the lane that would settle it.
            if reaches_message_handler(tag, nr) {
                *offline = self.offline_batch.admit(generation, &node);
            }
            if tag == Some(StanzaTag::Receipt)
                && let Some(section) = section.take()
            {
                self.spawn_receipt_section_ack(
                    section,
                    generation,
                    shutdown.clone(),
                    ack,
                    offline.take(),
                );
                return;
            }
            let accepted = match section.take() {
                Some(section) => {
                    self.drain_guaranteed_section_in_generation(section, Some(generation))
                        .await
                }
                None => true,
            };
            if accepted
                && !shutdown.is_fired()
                && let Some(node) = ack
                && group_capture_generation.is_none_or(|generation| {
                    self.connection_generation.load(Ordering::Acquire) == generation
                })
            {
                self.maybe_deferred_ack(node, shutdown, offline.take())
                    .await;
            }
            return;
        }

        if group_capture_generation.is_some_and(|generation| {
            self.connection_generation.load(Ordering::Acquire) != generation
        }) {
            return;
        }

        match tag {
            Some(StanzaTag::Iq) => {
                Box::pin(crate::handlers::iq::IqHandler::handle_scoped(
                    self, &node, shutdown,
                ))
                .await;
            }
            Some(StanzaTag::Notification) => {
                cancelled |= !Box::pin(
                    crate::handlers::notification::NotificationHandler::handle_scoped(
                        self, node, shutdown, generation,
                    ),
                )
                .await;
            }
            Some(StanzaTag::Ack) => {
                self.handle_ack_response_arc(&node);
            }
            Some(StanzaTag::Receipt) => {
                self.handle_receipt_inline(node);
            }
            Some(StanzaTag::Message) => {
                // Classic statuses share the result-driven response path with
                // raw status stanzas, and newsletters with their lane owner in
                // classification. An enqueue ACK could precede cold props,
                // decryption, a pending durable commit, or (for a newsletter)
                // the plaintext handling that follows queue admission.
                cancelled |= from_jid_matches(node.get(), |jid| {
                    jid.is_status_broadcast() || jid.is_newsletter()
                });
                crate::handlers::message::MessageHandler::handle_inline_scoped(
                    self.clone(),
                    node,
                    &mut cancelled,
                    Some(NotificationScope::new(generation, shutdown)),
                )
                .await;
            }
            // Differs from a `<message>` only in tag, so WA Web retags it and
            // runs the same pipeline.
            Some(StanzaTag::Status) if is_non_newsletter_status_stanza(nr) => {
                crate::handlers::message::MessageHandler::handle_inline_scoped(
                    self.clone(),
                    node,
                    &mut cancelled,
                    Some(NotificationScope::new(generation, shutdown)),
                )
                .await;
                // The processing result owns the response. Intercepted status
                // stanzas still use the earlier deferred-ACK path.
                cancelled = true;
            }
            Some(StanzaTag::Presence) => {
                crate::handlers::presence::handle_presence(self, nr);
            }
            _ => {
                let handled = match crate::handlers::router::fallback_handler(tag) {
                    Some(handler) => {
                        handler
                            .handle(self.clone(), Arc::clone(&node), &mut cancelled)
                            .await
                    }
                    None => false,
                };
                if !handled {
                    warn!(
                        "Received unknown top-level node: {}",
                        StanzaSummary::from(node.get())
                    );
                    // The nack is this stanza's acknowledgement.
                    cancelled |= self.nack_unrecognized_stanza(node.get());
                }
            }
        }

        if tag == Some(StanzaTag::Receipt)
            && self.has_stanza_interceptors()
            && let Some(section) = section.take()
        {
            self.spawn_receipt_section_ack(
                section,
                generation,
                shutdown.clone(),
                (!cancelled).then_some(deferred_ack_node).flatten(),
                offline.take(),
            );
            return;
        }
        // Drain even when the handler cancelled its ack: events it already
        // dispatched are still owed acceptance. The ack itself additionally
        // requires the drain to have completed.
        let accepted = match section.take() {
            Some(section) => {
                self.drain_guaranteed_section_in_generation(section, Some(generation))
                    .await
            }
            None => true,
        };
        if accepted
            && !cancelled
            && !shutdown.is_fired()
            && group_capture_generation.is_none_or(|generation| {
                self.connection_generation.load(Ordering::Acquire) == generation
            })
            && let Some(node) = deferred_ack_node
        {
            self.maybe_deferred_ack(node, shutdown, offline.take())
                .await;
        }
    }

    /// Offer a stanza to the registered interceptors.
    ///
    /// Returns whether one took it. The first to claim the stanza wins, so an
    /// interceptor registered earlier can shadow a later one — registration
    /// order is the priority order.
    fn intercept_stanza(
        self: &Arc<Self>,
        node: &Arc<wacore_binary::OwnedNodeRef>,
        generation: u64,
        shutdown: &wacore::runtime::ShutdownSignal,
    ) -> bool {
        let scope = interceptor::InterceptionScope {
            generation,
            shutdown: shutdown.clone(),
        };
        for registration in self.stanza_interceptors().iter() {
            if registration
                .interceptor
                .intercept_scoped(node, &scope)
                .is_handled()
            {
                debug!(
                    target: "Client/Recv",
                    "Stanza <{}> taken by an interceptor",
                    node.tag()
                );
                return true;
            }
        }
        false
    }

    /// Whether a decrypted node must stay on the read loop instead of moving to
    /// a spawned task. success/failure/stream:error carry connection state the
    /// rest depends on, and `ib` sets up offline-sync tracking before the batch
    /// arrives. message and status@broadcast only enqueue here, and a spawned
    /// enqueue could put a group message ahead of the pkmsg that establishes its
    /// session. Non-newsletter statuses use that same queue. Acks and receipts
    /// qualify only while nothing observes them.
    pub(crate) fn processes_inline(&self, node: &wacore_binary::NodeRef<'_>) -> bool {
        match StanzaTag::try_from(node.tag.as_ref()) {
            Ok(
                StanzaTag::Success
                | StanzaTag::Failure
                | StanzaTag::StreamError
                | StanzaTag::Message
                | StanzaTag::InfoBanner,
            ) => true,
            Ok(StanzaTag::Status) => is_non_newsletter_status_stanza(node),
            Ok(StanzaTag::Notification) => self.queues_group_notification(node),
            Ok(StanzaTag::Receipt) => {
                !self.synchronous_ack
                    && !self.raw_node_forwarding_enabled()
                    && !self
                        .core
                        .event_bus
                        .has_handler_for(wacore::types::events::EventKind::Receipt)
            }
            Ok(StanzaTag::Ack) => {
                !self.raw_node_forwarding_enabled()
                    && !self
                        .core
                        .event_bus
                        .has_handler_for(wacore::types::events::EventKind::ServerAck)
            }
            _ => false,
        }
    }

    /// Reject an unmodeled stanza when `id` and `from` allow addressing a reply.
    /// Returns whether a NACK was queued.
    fn nack_unrecognized_stanza(self: &Arc<Self>, node: &wacore_binary::NodeRef<'_>) -> bool {
        if node.get_attr("id").is_none() || node.get_attr("from").is_none() {
            return false;
        }
        self.spawn_stanza_nack(
            node,
            wacore::protocol::nack::NackReason::UnrecognizedStanza,
            None,
        );
        true
    }

    #[cfg(test)]
    pub(crate) fn should_ack(&self, node: &wacore_binary::NodeRef<'_>) -> bool {
        Self::should_ack_stanza(StanzaTag::try_from(node.tag.as_ref()).ok(), node)
    }

    /// Per WA Web (`Handle/MsgSendReceipt.js`), only newsletter `<message>`
    /// gets `<ack class="message">` on the success path; DM/group use
    /// `<receipt>`. Failure paths (retry/backfill/nack) emit `<ack>` from
    /// their dedicated handlers, not via this gate.
    ///
    /// Status responses remain reserved here for claimed interceptors. The
    /// built-in message handler cancels this generic ACK for both status
    /// formats and selects a response after processing, like WA Web.
    /// Newsletter messages keep the reservation for claimed interceptors;
    /// unclaimed ones are cancelled in dispatch and acked by the newsletter
    /// owner in classification once handling reaches a terminal outcome.
    pub(crate) fn should_ack_stanza(
        tag: Option<StanzaTag>,
        node: &wacore_binary::NodeRef<'_>,
    ) -> bool {
        let needs_ack = match tag {
            Some(StanzaTag::Receipt | StanzaTag::Notification | StanzaTag::Call) => true,
            Some(StanzaTag::Message) => {
                from_jid_matches(node, |j| j.is_newsletter() || j.is_status_broadcast())
            }
            Some(StanzaTag::Status) => is_non_newsletter_status_stanza(node),
            _ => false,
        };
        needs_ack && node.get_attr("id").is_some() && node.get_attr("from").is_some()
    }

    /// Possibly send a deferred ack: either immediately or through the ack
    /// worker. Handlers can cancel by setting `cancelled` to true.
    /// Encodes before queue admission, so deferred ACKs retain no payload node.
    ///
    /// The deferred path feeds one persistent worker rather than spawning a
    /// task per ack, which also makes acks leave in arrival order.
    async fn maybe_deferred_ack(
        self: &Arc<Self>,
        node: Arc<wacore_binary::OwnedNodeRef>,
        shutdown: &wacore::runtime::ShutdownSignal,
        offline: Option<offline_resume::OfflinePendingGuard>,
    ) {
        self.maybe_deferred_ack_borrowed(node, shutdown, offline)
            .await;
    }

    /// The same result-driven ack for a caller that holds the stanza by
    /// reference, such as the newsletter owner inside classification, where
    /// the lane worker owns the `Arc` across the await. The source is
    /// dropped right after encoding, so a capacity yield in queue admission
    /// never retains the payload for an owned caller.
    pub(crate) async fn maybe_deferred_ack_borrowed<N>(
        self: &Arc<Self>,
        node: N,
        shutdown: &wacore::runtime::ShutdownSignal,
        offline: Option<offline_resume::OfflinePendingGuard>,
    ) where
        N: std::borrow::Borrow<wacore_binary::OwnedNodeRef>,
    {
        if shutdown.is_fired() || self.outbound_teardown_in_progress() {
            return;
        }
        let Some(guard) = self.outbound_flush.try_track() else {
            return;
        };
        if self.synchronous_ack {
            if let Err(e) = self.send_ack_for(node.borrow().get(), Some(shutdown)).await
                && !e.is_transport_unavailable()
            {
                warn!("Failed to send ack: {e:?}");
            }
            return;
        }
        let bytes = match self.encode_ack_from_snapshot(
            node.borrow().get(),
            AckParticipantPolicy::OmitReceiptDestinationDuplicate,
        ) {
            Ok(bytes) => bytes,
            Err(e) => {
                warn!("Failed to encode ack: {e}");
                return;
            }
        };
        drop(node);
        let queues = self.inbound_queues();
        let tx = queues
            .ack_queue()
            .get_or_init(|| self.start_transport_ack_worker());
        let mut lease = crate::inbound_queue::reserve_ack(&queues.ack, bytes.capacity());
        for _ in 0..crate::inbound_queue::SATURATION_RETRY_TURNS {
            if lease.is_some() && !tx.is_full() {
                break;
            }
            // Release a tentative reservation before letting the ready worker
            // drain. Waiting for capacity instead could starve IQ replies.
            drop(lease.take());
            crate::inbound_queue::yield_for_capacity(&*self.runtime).await;
            if shutdown.is_fired() || self.outbound_teardown_in_progress() {
                return;
            }
            lease = crate::inbound_queue::reserve_ack(&queues.ack, bytes.capacity());
        }
        if shutdown.is_fired() || self.outbound_teardown_in_progress() {
            return;
        }
        let Some(lease) = lease else {
            warn!("Transport ACK byte budget exhausted; recycling connection");
            self.drain_overloaded_inbound(shutdown);
            return;
        };
        if let Err(rejected) = tx.try_send(Box::new(crate::inbound_queue::QueuedAck {
            bytes,
            lease,
            flush: guard,
            shutdown: shutdown.clone(),
            offline,
        })) {
            warn!("Transport ACK queue exhausted; recycling connection");
            self.drain_overloaded_inbound(shutdown);
            // A rejected ACK can release a parked pull when its guard drops.
            drop(rejected);
        }
    }

    /// Whether queued outbound work should be dropped rather than sent.
    ///
    /// This is the gate [`Self::send_ack_for`] applies before every ack, hoisted
    /// so the burst path applies it too: during an expected teardown (an
    /// intentional disconnect, or a 515) queued acks are deliberately dropped
    /// rather than raced against the disconnect, and sending them anyway would
    /// also hold the outbound flush open until its timeout.
    pub(crate) fn outbound_teardown_in_progress(&self) -> bool {
        self.expected_session_disconnect(Ordering::Relaxed) || !self.is_socket_connected()
    }

    /// How many queued acks one burst may take.
    ///
    /// Measured, not guessed: the send-job channel holds 8, so a larger burst
    /// fills it and makes unrelated producers (a reply, a receipt) wait for a
    /// slot. At 16 the harness showed 29% fewer writes but 3.7% worse pong
    /// latency (paired t = 2.8); at 4 the write saving is ~16% and latency is
    /// no worse than main. Raising the channel instead recovers the latency but
    /// gives back most of the coalescing, because a sender that never waits
    /// consumes jobs one at a time.
    const MAX_ACK_BURST: usize = 4;

    /// Worker shared by every deferred ack. Holds a `Weak`, so a dropped
    /// `Client` closes the channel and ends the task instead of keeping the
    /// client alive.
    fn start_transport_ack_worker(
        self: &Arc<Self>,
    ) -> async_channel::Sender<Box<crate::inbound_queue::QueuedAck>> {
        let (tx, rx) = async_channel::bounded::<Box<crate::inbound_queue::QueuedAck>>(
            self.inbound_queues().ack_limits().items,
        );
        let rx = crate::inbound_queue::DrainingReceiver(rx);
        let client = Arc::downgrade(self);
        self.runtime.spawn_detached(Box::pin(async move {
            // Reuse the bounded control buffers for the worker's lifetime.
            // Encoded payload allocations still move into `Bytes`; only
            // the outer storage stays here.
            let mut batch = Vec::with_capacity(Self::MAX_ACK_BURST);
            let mut frames = Vec::with_capacity(Self::MAX_ACK_BURST);
            let mut guards = Vec::with_capacity(Self::MAX_ACK_BURST);
            let mut results = Vec::with_capacity(Self::MAX_ACK_BURST);
            while let Ok(first) = rx.recv().await {
                let Some(client) = client.upgrade() else {
                    break;
                };

                // Take everything already waiting, not just the one job that
                // woke us. Awaiting each ack before reading the next is what
                // kept the noise sender from ever seeing two frames at once,
                // so its batching only fired when some *other* producer
                // happened to interleave. `try_recv` only: this never waits
                // for work that has not arrived.
                batch.push(*first);
                while batch.len() < Self::MAX_ACK_BURST
                    && let Ok(next) = rx.try_recv()
                {
                    batch.push(*next);
                }

                // The queue is still drained, exactly as the
                // one-at-a-time worker did; only the send is skipped.
                if client.outbound_teardown_in_progress() {
                    batch.clear();
                    continue;
                }

                let shutdown = client.connection_shutdown_signal();
                for ack in batch.drain(..) {
                    if ack.shutdown.is_fired() {
                        continue;
                    }
                    frames.push(crate::inbound_queue::retain_ack(ack.bytes, ack.lease));
                    // Pacing follows the write result. The sender can release
                    // the plaintext owner during encryption before the write.
                    guards.push((ack.offline, ack.flush));
                }
                if frames.is_empty() {
                    continue;
                }

                // The per-ack `wa.conn.ack` span lived in `send_ack_for`,
                // which this path no longer calls; a burst reports itself
                // once, with its size, rather than N times. The result
                // inspection is inside the instrumented future, not after
                // it: a failure has to be recorded while the span is open,
                // the way `send_ack_for`'s `err(Debug)` used to. And
                // `instrument` rather than `entered()`, because an
                // EnteredSpan is not Send and cannot cross the await.
                let frame_count = frames.len();
                let send_and_report = async {
                    match client
                        .send_raw_bytes_burst_scoped(&mut frames, &mut results, Some(&shutdown))
                        .await
                    {
                        Ok(()) => {
                            for result in results.drain(..) {
                                if let Err(e) = result
                                    && !e.is_transport_unavailable()
                                {
                                    warn!("Failed to send ack: {e:?}");
                                }
                            }
                        }
                        Err(e) => {
                            if !matches!(e, ClientError::NotConnected) {
                                warn!("Failed to send ack burst: {e:?}");
                            }
                        }
                    }
                };
                #[cfg(feature = "tracing")]
                {
                    use tracing::Instrument;
                    send_and_report
                        .instrument(tracing::trace_span!(
                            "wa.conn.ack_burst",
                            frames = frame_count
                        ))
                        .await;
                }
                #[cfg(not(feature = "tracing"))]
                {
                    let _ = frame_count;
                    send_and_report.await;
                }
                debug_assert!(
                    frames.is_empty(),
                    "send_raw_bytes_burst must always drain its input"
                );
                guards.clear();
            }
        }));
        tx
    }

    #[inline]
    fn encode_ack_from_snapshot(
        &self,
        node: &wacore_binary::NodeRef<'_>,
        participant_policy: AckParticipantPolicy,
    ) -> Result<Vec<u8>, crate::features::StanzaResponseError> {
        let device = self.persistence_manager.get_device_snapshot();
        let encoded = encode_ack_bytes(node, device.pn.as_ref(), participant_policy);
        drop(device);
        encoded
    }

    /// Build and send an <ack/> node corresponding to the given stanza.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.conn.ack", level = "trace", skip_all, err(Debug))
    )]
    pub(crate) async fn send_ack_for(
        &self,
        node: &wacore_binary::NodeRef<'_>,
        shutdown: Option<&wacore::runtime::ShutdownSignal>,
    ) -> Result<(), ClientError> {
        if self.expected_session_disconnect(Ordering::Relaxed) {
            return Ok(());
        }
        if !self.is_socket_connected() {
            return Err(ClientError::NotConnected);
        }
        let buf = match self
            .encode_ack_from_snapshot(node, AckParticipantPolicy::OmitReceiptDestinationDuplicate)
        {
            Ok(buf) => buf,
            Err(e) => {
                log::warn!("Failed to encode ack: {e}");
                return Ok(());
            }
        };
        wacore_binary::util::check_plain_payload(&buf).map_err(SocketError::Marshal)?;
        let socket = self.get_noise_socket()?;
        if shutdown.is_some_and(wacore::runtime::ShutdownSignal::is_fired) {
            return Err(ClientError::NotConnected);
        }
        socket.encrypt_and_send(buf.into()).await?;
        Ok(())
    }

    /// Confirm a received stanza using its original borrowed node.
    ///
    /// Unlike the tolerant automatic receive path, malformed input is returned
    /// to the caller and no successful outcome is reported unless the response
    /// reaches the transport.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.conn.ack_explicit", level = "debug", skip_all, err(Debug))
    )]
    pub async fn acknowledge_stanza(
        &self,
        stanza: &wacore_binary::NodeRef<'_>,
    ) -> Result<(), crate::features::StanzaResponseError> {
        let bytes = self.encode_ack_from_snapshot(stanza, AckParticipantPolicy::Preserve)?;
        self.send_raw_bytes(bytes).await?;
        Ok(())
    }

    /// Send a transport ack so the server stops replaying a stanza from the
    /// offline queue. Awaitable so callers can order it after a retry receipt
    /// in a single flushed task.
    /// `recipient` overrides `info.source.recipient`, which the parser drops
    /// on non-own branches.
    pub(crate) async fn send_transport_ack(
        &self,
        info: &crate::types::message::MessageInfo,
        recipient: Option<&Jid>,
    ) {
        let source = message_ack_source_node(info, recipient);
        let encoded =
            self.encode_ack_from_snapshot(&source.as_node_ref(), AckParticipantPolicy::Preserve);
        match encoded {
            Ok(buf) => {
                if let Err(e) = self.send_raw_bytes(buf).await
                    && !e.is_transport_unavailable()
                {
                    log::warn!("Failed to send transport ack for undecryptable message: {e:?}");
                }
            }
            Err(e) => log::warn!("Failed to encode transport ack: {e}"),
        }
    }

    /// Spawn [`Self::send_transport_ack`], tracked via `outbound_flush` so
    /// `disconnect()` flushes it (issue #571), same as delivery receipts.
    pub(crate) fn spawn_message_ack(
        self: &Arc<Self>,
        info: &Arc<crate::types::message::MessageInfo>,
    ) {
        let client = Arc::clone(self);
        let info = Arc::clone(info);
        self.outbound_flush.spawn(&*self.runtime, async move {
            client.send_transport_ack(&info, None).await;
        });
    }

    /// Tracked ack encoded from the original node. Use when the stanza carries
    /// `recipient` (LID-routed/hosted-companion/peer) since `MessageInfo`
    /// drops it on non-self branches and the server needs it for routing.
    pub(crate) async fn spawn_node_transport_ack(
        self: &Arc<Self>,
        node: &wacore_binary::NodeRef<'_>,
    ) {
        let buf = match self.encode_ack_from_snapshot(node, AckParticipantPolicy::Preserve) {
            Ok(buf) => buf,
            Err(e) => {
                log::warn!("Failed to encode node transport ack: {e}");
                return;
            }
        };
        let client = Arc::clone(self);
        self.outbound_flush.spawn(&*self.runtime, async move {
            if let Err(e) = client.send_raw_bytes(buf).await
                && !e.is_transport_unavailable()
            {
                log::warn!("Failed to send node transport ack: {e:?}");
            }
        });
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.conn.success", level = "debug", skip_all)
    )]
    pub(crate) async fn handle_success(self: &Arc<Self>, node: &wacore_binary::NodeRef<'_>) {
        #[cfg(feature = "client-lifecycle")]
        let login_transition = self
            .login_transition
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Skip processing if an expected disconnect is pending (e.g., 515 received).
        // This prevents race conditions where a spawned success handler runs after
        // cleanup_connection_state has already reset is_logged_in.
        if self.expected_session_disconnect(Ordering::Relaxed) {
            debug!("Ignoring <success> stanza: expected disconnect pending");
            return;
        }

        // Guard against multiple <success> stanzas (WhatsApp may send more than one during
        // routing/reconnection). Only process the first one per connection.
        let Some(authentication) = self.claim_session_authentication() else {
            debug!("Ignoring <success> stanza outside an unauthenticated connection");
            return;
        };
        let current_generation = authentication.generation().get();
        #[cfg(feature = "client-lifecycle")]
        if let Some(lifecycle) = &self.lifecycle {
            let opened = lifecycle.begin_scope_if_current(current_generation, || {
                self.connection_generation.load(Ordering::SeqCst) == current_generation
                    && !self.expected_session_disconnect(Ordering::Acquire)
            });
            if !opened {
                self.abort_session_authentication(authentication);
                debug!("Ignoring <success> stanza retired during lifecycle publication");
                return;
            }
        }
        #[cfg(feature = "client-lifecycle")]
        drop(login_transition);

        // Offline delivery is drained before fresh props are fetched. Invalidate
        // old props now so privacy-sensitive learning cannot use prior-session gates.
        self.ab_props.begin_generation(current_generation).await;

        info!(
            "Successfully authenticated with WhatsApp servers! (gen={})",
            current_generation
        );
        // The claim retires old workers. Admission follows scope publication
        // and the reset of generation-bound props.
        if !self.admit_session_authentication(authentication) {
            debug!("Ignoring retired authentication completion");
            return;
        }
        // The keepalive `drive_connection_with_outcome` started is bound to the
        // pre-login generation the increment above retired, so it exits at its
        // next tick without pinging and this one takes over. Started once the
        // generation is final, and from the read loop, which `<success>` never
        // leaves, so the shutdown signal it subscribes is this connection's.
        self.spawn_keepalive(current_generation);
        // Only now is there something worth waking for: released here and not at
        // `socket_ready_notifier`, which fires before login, so an IQ sent in
        // that gap is answered by nobody.
        self.notify_session_state();
        self.update_server_time_offset(node);

        // Extract LID from the node before spawning (node isn't Send).
        let lid_from_server = match node.get_attr("lid") {
            Some(lid_value) => match lid_value.to_jid() {
                Some(lid) => Some(lid),
                None => {
                    warn!("Failed to parse LID from success stanza: {lid_value}");
                    None
                }
            },
            None => {
                warn!("LID not found in <success> stanza. Group messaging may fail.");
                None
            }
        };

        // Primary sessions own their profile; they do not receive the Web
        // companion's setting_pushName bootstrap. Only seed an absent local
        // name so a reconnect cannot overwrite a newer local rename.
        let primary_display_name = self
            .is_mobile_primary()
            .then(|| node.get_attr("display_name").map(|name| name.to_string()))
            .flatten();
        #[cfg(feature = "mobile-core")]
        let primary_account = self
            .is_mobile_primary()
            .then(|| {
                node.get_optional_child("device-identity")
                    .and_then(wacore_binary::NodeRef::content_bytes)
                    .map(|bytes| {
                        let device = self.persistence_manager.get_device_snapshot();
                        let own = device.pn.as_ref().ok_or("missing primary account")?;
                        let identity = wacore::types::byte_roles::IdentityKeyBytes::from_bytes(
                            *device.identity_key.public_key.public_key_bytes(),
                        );
                        let profile = self
                            .primary_mobile_session()
                            .ok_or("missing primary session profile")?
                            .self_identity_profile();
                        wacore::mobile::primary::validate_primary_account_identity_with_profile(
                            bytes, &identity, own, profile,
                        )
                        .map(Box::new)
                        .map_err(|_| "invalid primary success device identity")
                    })
            })
            .flatten();
        let client_clone = self.clone();
        let task_generation = current_generation;
        #[cfg(feature = "bench-harness")]
        let startup_task = self.bench_startup.begin();
        self.runtime.spawn_detached(Box::pin(async move {
            #[cfg(feature = "bench-harness")]
            let mut _startup_task = startup_task;
            if client_clone.connection_generation.load(Ordering::SeqCst) != task_generation {
                return;
            }
            #[cfg(feature = "mobile-core")]
            match primary_account {
                Some(Ok(account)) => {
                    client_clone
                        .persistence_manager
                        .process_command(DeviceCommand::SetAccount(Some(*account)))
                        .await;
                }
                Some(Err(error)) => {
                    warn!("Primary startup rejected server device identity: {error}");
                    Box::pin(client_clone.reject_primary_identity(task_generation)).await;
                    return;
                }
                None => {}
            }
            if let Some(name) = primary_display_name
                && client_clone.persistence_manager.get_device_snapshot().push_name.is_empty()
            {
                client_clone
                    .persistence_manager
                    .process_command(DeviceCommand::SetPushName(name))
                    .await;
            }
            // Update LID if changed (moved here to avoid blocking the read loop
            // on Device snapshot + write lock).
            if let Some(lid) = lid_from_server {
                let device_snapshot =
                    client_clone.persistence_manager.get_device_snapshot();
                // The tracing-expanded migration future must not inflate
                // the task retained throughout the offline drain.
                if client_clone.is_mobile_primary()
                    && let Some(pn) = device_snapshot.pn.as_ref()
                    && let Err(error) = Box::pin(client_clone.add_lid_pn_mapping(
                        lid.user.as_str(),
                        pn.user.as_str(),
                        wacore::types::lid_pn::LearningSource::Other,
                    ))
                    .await
                {
                    warn!("Failed to persist primary own-account LID mapping: {error}");
                }
                if device_snapshot.lid.as_ref() != Some(&lid) {
                    debug!("Updating LID from server to '{}'", lid.observe());
                    client_clone
                        .persistence_manager
                        .process_command(DeviceCommand::SetLid(Some(lid)))
                        .await;
                }
            }

            // WA Web bumps `lc` after each successful auth (Start/Backend.js
            // listener on `onOpenSocketStream`). The Comms `onConnect` handler
            // gates the trigger on `isRegistered()`, so the bump only happens
            // for already-paired logins — never during the pairing XX
            // handshake. We mirror that by skipping when `device.pn` is None.
            let already_paired = client_clone
                .persistence_manager
                .get_device_snapshot()
                .pn
                .is_some();
            if already_paired {
                client_clone
                    .persistence_manager
                    .process_command(DeviceCommand::IncrementLoginCounter)
                    .await;
            }

            // Macro to check if this task is still valid (connection hasn't been replaced)
            macro_rules! check_generation {
                () => {
                    if client_clone.connection_generation.load(Ordering::SeqCst) != task_generation
                    {
                        debug!("Post-login task cancelled: connection generation changed");
                        return;
                    }
                };
            }

            debug!(
                "Starting post-login initialization sequence (gen={})...",
                task_generation
            );

            // Check if we need initial app state sync (empty pushname indicates fresh pairing
            // where pushname will come from app state sync's setting_pushName mutation)
            let device_snapshot = client_clone.persistence_manager.get_device_snapshot();
            let mobile_primary = client_clone.is_mobile_primary();
            let needs_pushname_from_sync = !mobile_primary && device_snapshot.push_name.is_empty();
            if needs_pushname_from_sync {
                debug!("Push name is empty - will be set from app state sync (setting_pushName)");
            }

            // Check connection before network operations.
            // During pairing, a 515 disconnect happens quickly after success,
            // so the socket may already be gone.
            if !client_clone.is_socket_connected() {
                debug!(
                    "Skipping post-login init: connection closed (likely pairing phase reconnect)"
                );
                return;
            }

            check_generation!();
            #[cfg(feature = "mobile-core")]
            if let Some(session) = client_clone.primary_mobile_session() {
                if let Err(error) = client_clone
                    .ensure_primary_app_state_key(session.app_state_key())
                    .await
                {
                    warn!("Primary startup cannot initialize authoritative app-state: {error}");
                    Box::pin(client_clone.fail_primary_app_state_startup(task_generation)).await;
                    return;
                }
                check_generation!();
                // The primary's validated durable key is its own bootstrap
                // material. It must not wait for a companion key-share from itself.
                client_clone
                    .initial_app_state_keys_received
                    .store(true, Ordering::Release);
                client_clone.initial_keys_synced_notifier.notify(usize::MAX);
            }

            check_generation!();
            client_clone.send_unified_session().await;

            check_generation!();
            if !client_clone.is_socket_connected() {
                debug!("Skipping passive tasks: connection closed");
                return;
            }
            // WA Web PassiveTasks: the pre-key upload is a passive task, not a gate
            // on going active — it only publishes keys for peers' FUTURE sessions
            // (the offline backlog uses keys we already hold, and a fresh device's
            // server pool is empty). Awaiting it here just delayed offline delivery,
            // so spawn it like RotateKeyJob below.
            // Pre-key upload then RotateKeyJob, ordered on ONE detached task.
            // Both re-declare the signed pre-key to the server — the upload bundles
            // the CURRENT one with its one-time keys, rotation uploads a freshly
            // promoted one. Run as two independent tasks they can overlap, and if
            // rotation lands first, the upload (built from a pre-rotation snapshot)
            // reverts the server to the stale signed pre-key; once that key is
            // pruned, pkmsg sessions the server hands out become undecryptable.
            // Ordering them here keeps set_passive un-gated (still detached) while
            // making rotation read the upload's persisted state.
            check_generation!();
            let key_client = client_clone.clone();
            let key_generation = task_generation;
            #[cfg(feature = "bench-harness")]
            let key_startup = _startup_task.child();
            client_clone
                .runtime
                .spawn_detached(Box::pin(async move {
                    #[cfg(feature = "bench-harness")]
                    let _startup_task = key_startup;
                    // A newer connection may have taken over between spawn and now.
                    if key_client.connection_generation.load(Ordering::SeqCst) != key_generation {
                        return;
                    }

                    // Diagnostics only — it reads two session rows and logs what it
                    // found, establishing nothing (the PN→LID migration is lazy, on
                    // the first message). It used to sit between `<success>` and the
                    // `set_passive(false)` that gates offline delivery, where its two
                    // serial DB reads delayed the backlog for a log line.
                    if !key_client.is_mobile_primary()
                        && let Err(e) = key_client.log_primary_phone_session_state().await
                        && !key_client.is_shutting_down()
                    {
                        warn!(target: "Client/PDO", "Failed to check the primary-phone session on login: {e:?}");
                    }

                    match key_client.upload_pre_keys_at_login().await {
                        // WAWebRegisterPassiveTasks runs the Kyber upload
                        // after the classic one, and skips it when that failed.
                        Ok(()) => {
                            // The classic upload awaited the network; a newer
                            // connection may own the transport now.
                            if key_client.connection_generation.load(Ordering::SeqCst)
                                != key_generation
                            {
                                return;
                            }
                            if let Err(e) = key_client.upload_pq_pre_keys().await
                                && !key_client.is_shutting_down()
                            {
                                warn!("Failed to upload Kyber prekeys during startup: {e}");
                            }
                        }
                        Err(e) => {
                            if !key_client.is_shutting_down() {
                                warn!("Failed to upload pre-keys during startup: {e:?}");
                            }
                        }
                    }

                    // The upload awaited network I/O; re-check before rotating so a
                    // stale generation doesn't upload a duplicate signed pre-key.
                    if key_client.connection_generation.load(Ordering::SeqCst) != key_generation {
                        return;
                    }
                    if let Err(e) = key_client.maybe_rotate_signed_pre_key().await
                        && !key_client.is_shutting_down()
                    {
                        warn!("Signed pre-key rotation check failed: {e:?}");
                    }
                }));

            // === Send active IQ ===
            // The server sends <ib><offline count="X"/></ib> AFTER we exit passive mode.
            // This matches WhatsApp Web's behavior: executePassiveTasks() -> sendPassiveModeProtocol("active")
            check_generation!();
            if !client_clone.is_socket_connected() {
                debug!("Skipping active IQ: connection closed");
                return;
            }
            // Release the IQ future before the offline drain instead of retaining
            // its tracing-expanded storage in this task for the whole backlog.
            if let Err(e) = Box::pin(client_clone.set_passive(false)).await
                && !client_clone.is_shutting_down()
            {
                warn!("Failed to send post-connect active IQ: {e:?}");
            }

            // Primary references announce availability immediately after active,
            // before draining offline messages. A companion instead waits for
            // its app-state profile bootstrap below. Preserve the host's manual
            // presence policy through the shared presence API.
            if mobile_primary {
                check_generation!();
                match Box::pin(client_clone.send_automatic_available()).await {
                    Ok(true) => debug!("Primary initial presence sent successfully."),
                    Ok(false) => {}
                    Err(e) => warn!("Failed to send primary initial presence: {e:?}"),
                }
            }

            // === Wait for offline sync to complete ===
            // The server sends <ib><offline count="X"/></ib> after we exit passive mode.
            #[cfg(feature = "bench-harness")]
            _startup_task.finish_before_offline();
            client_clone.wait_for_offline_delivery_end().await;

            // Check if connection was replaced while waiting
            check_generation!();

            // Re-check connection and generation before sending presence
            check_generation!();
            if !client_clone.is_socket_connected() {
                debug!("Skipping presence: connection closed");
                return;
            }

            // Background initialization queries (can run in parallel, non-blocking)
            let bg_client = client_clone.clone();
            let bg_generation = task_generation;
            #[cfg(feature = "bench-harness")]
            let bg_startup = _startup_task.child();
            client_clone.runtime.spawn_detached(Box::pin(async move {
                #[cfg(feature = "bench-harness")]
                let _startup_task = bg_startup;
                // Check connection and generation before starting background queries
                if bg_client.connection_generation.load(Ordering::SeqCst) != bg_generation {
                    debug!("Skipping background init queries: connection generation changed");
                    return;
                }
                if !bg_client.is_socket_connected() {
                    debug!("Skipping background init queries: connection closed");
                    return;
                }

                debug!(
                    "Sending background initialization queries (Props, Blocklist, Privacy, Digest, Devices)..."
                );

                let props_fut = async {
                    if bg_client.ab_props_fetch_enabled() {
                        bg_client.fetch_props().await
                    } else {
                        debug!("AB props fetch disabled by the client; flags stay at their registry defaults");
                        Ok(())
                    }
                };
                let binding = bg_client.blocking();
                // Shared form, mapped to unit so the returned list drops
                // when the blocklist answer lands instead of being held
                // across the other startup queries in the join below.
                let blocklist_fut = async move {
                    binding.get_blocklist_shared().await.map(|_| ())
                };
                let privacy_fut = bg_client.refresh_privacy_settings(bg_generation);
                let digest_fut = bg_client.validate_digest_key();
                // Off the pre-active critical path: WA Web's passive tasks don't
                // include an own-device usync (it resolves device lists on demand
                // at send time), so syncing here instead of before the active IQ
                // starts offline delivery one round-trip sooner.
                let device_list_fut = bg_client.sync_own_device_list();

                let (r_props, r_block, r_priv, r_digest, r_devices) = futures::join!(
                    props_fut,
                    blocklist_fut,
                    privacy_fut,
                    digest_fut,
                    device_list_fut
                );

                // A new device has no cached props, so the login-time Kyber
                // upload saw `pq_keys_upload` off. Once the fetch lands, upload
                // if the classic keys are on the server; the upload is a no-op
                // when the gate is off or the device is already migrated, and
                // it shares the classic upload lock.
                if r_props.is_ok()
                    && bg_client.connection_generation.load(Ordering::SeqCst) == bg_generation
                    && bg_client
                        .persistence_manager
                        .get_device_snapshot()
                        .server_has_prekeys
                {
                    let pq_client = bg_client.clone();
                    bg_client.runtime.spawn_detached(Box::pin(async move {
                        if let Err(e) = pq_client.upload_pq_pre_keys().await
                            && !pq_client.is_shutting_down()
                        {
                            warn!("Failed to upload Kyber prekeys after the props fetch: {e}");
                        }
                    }));
                }

                // Suppress warnings if connection closed while queries were in-flight
                if !bg_client.is_shutting_down() {
                    if let Err(e) = r_props {
                        warn!("Background init: Failed to fetch props: {e:?}");
                    }
                    if let Err(e) = r_block {
                        warn!("Background init: Failed to fetch blocklist: {e:?}");
                    }
                    // `refresh_privacy_settings` has already published the
                    // readreceipts value under the manager's publication
                    // rules, with `bg_generation` preserved from this
                    // task's entry and re-checked at the mutation point.
                    if let Err(e) = r_priv {
                        warn!("Background init: Failed to fetch privacy settings: {e:?}");
                    }
                    if let Err(e) = r_digest {
                        warn!("Background init: Failed to validate digest key: {e:?}");
                    }
                    if let Err(e) = r_devices {
                        bg_client.log_sync_error("sync own device list", &e);
                    }
                }

                // Prune expired tcTokens on connect (matches WhatsApp Web's PrivacyTokenJob)
                if let Err(e) = bg_client.tc_token().prune_expired().await
                    && !bg_client.is_shutting_down()
                {
                    warn!("Background init: Failed to prune expired tc_tokens: {e:?}");
                }

            }));

            check_generation!();

            let flag_set = client_clone.needs_initial_full_sync.is_armed();
            // The authoritative profile owns its baseline; the explicit
            // SnapshotCompatible profile retains the shared bootstrap exchange.
            // Peer snapshot recovery still rejects a primary asking itself.
            #[cfg(feature = "mobile-core")]
            let snapshot_bootstrap = client_clone.primary_mobile_session().is_some_and(|session| {
                session.app_state_policy()
                    == Some(crate::MobileAppStatePolicy::SnapshotCompatible)
            });
            #[cfg(not(feature = "mobile-core"))]
            let snapshot_bootstrap = false;
            let needs_initial_sync =
                (!mobile_primary || snapshot_bootstrap) && (flag_set || needs_pushname_from_sync);

            if needs_initial_sync {
                // Boxed, and the arm behind its own `async fn`, because a Rust
                // async block reserves the union of every branch's live locals:
                // inlined here, the fresh-pairing arm's watchdog handle,
                // key-share listener, batched-sync future, outcome and plan
                // added ~7 KB to a task that is spawned on every connection and
                // stays parked through the whole offline drain — for a branch
                // that runs once per device lifetime.
                Box::pin(client_clone.run_initial_app_state_sync(
                    task_generation,
                    flag_set,
                    needs_pushname_from_sync,
                    #[cfg(feature = "bench-harness")]
                    &_startup_task,
                ))
                .await;
            } else {
                // === Reconnection path ===
                // Pushname is already known, send presence and Connected immediately.
                let device_snapshot = client_clone.persistence_manager.get_device_snapshot();
                if !mobile_primary && !device_snapshot.push_name.is_empty() {
                    match client_clone.send_automatic_available().await {
                        Ok(true) => debug!("Initial presence sent successfully."),
                        Ok(false) => {}
                        Err(e) => warn!("Failed to send initial presence: {e:?}"),
                    }
                }

                client_clone
                    .resubscribe_presence_subscriptions(task_generation)
                    .await;

                // Re-check generation after awaits to avoid dispatching Connected
                // for an outdated connection that was replaced mid-await.
                check_generation!();

                client_clone.dispatch_connected(task_generation).await;
            }
        }));
    }

    /// A local bootstrap failure is retryable; retire only its authenticated socket.
    #[cfg(feature = "mobile-core")]
    async fn fail_primary_app_state_startup(self: &Arc<Self>, generation: u64) {
        self.fail_mobile_connection(generation, MobileConnectionFailure::PrimaryAppState)
            .await;
    }

    #[cfg(feature = "mobile-core")]
    pub(crate) async fn fail_mobile_connection(
        &self,
        generation: u64,
        failure: MobileConnectionFailure<'_>,
    ) {
        let transport = {
            let _publish = self.connection_publish.lock().await;
            let transport = self.transport.lock().await.clone();
            let failed = self.session_state.transition(Ordering::SeqCst, |state| {
                if state.snapshot().generation().get() != generation
                    || matches!(&failure, MobileConnectionFailure::PairingPersistence(expected)
                        if !self.get_noise_socket().is_ok_and(|current| Arc::ptr_eq(&current, expected)))
                {
                    return false;
                }
                state.invalidate_authentication();
                if matches!(failure, MobileConnectionFailure::PrimaryAppState) {
                    self.session_state
                        .status
                        .fetch_or(SessionState::PRIMARY_APP_STATE_FAILURE, Ordering::Relaxed);
                }
                true
            });
            if !failed {
                return;
            }
            // The driver consumes the local outcome before cleanup, then reports
            // it after clearing connection state through its normal event path.
            self.notify_connection_shutdown();
            transport
        };
        if let Some(transport) = transport {
            let _ = rt_timeout(
                &*self.runtime,
                Self::TRANSPORT_CLOSE_TIMEOUT,
                transport.disconnect(),
            )
            .await;
        }
    }

    #[cfg(feature = "mobile-core")]
    async fn reject_primary_identity(self: &Arc<Self>, generation: u64) {
        let transport = {
            let _publish = self.connection_publish.lock().await;
            if self.connection_generation.load(Ordering::SeqCst) != generation {
                return;
            }
            // Capture this transport before releasing publication. A replacement
            // installed during the bounded close must not be closed in its place.
            let transport = self.transport.lock().await.clone();
            // Cleanup advances the generation under this same lifecycle lock,
            // without taking connection_publish. Revalidate after transport capture
            // and commit the terminal verdict atomically with that generation.
            let rejected = self.session_state.transition(Ordering::SeqCst, |state| {
                if state.snapshot().generation().get() != generation {
                    return false;
                }
                self.record_protocol_terminal_reason(
                    ProtocolTerminalReason::InvalidPrimaryIdentity,
                );
                state.forbid_reconnect();
                state.invalidate_authentication();
                true
            });
            if !rejected {
                return;
            }
            self.notify_connection_shutdown();
            transport
        };
        if let Some(transport) = transport {
            let _ = rt_timeout(
                &*self.runtime,
                Self::TRANSPORT_CLOSE_TIMEOUT,
                transport.disconnect(),
            )
            .await;
        }
    }

    /// The fresh-pairing arm of the post-login sequence: await the critical
    /// app-state collections (WA Web's `syncCriticalData`) under a 180 s
    /// watchdog, then hand the rest to a background sync.
    ///
    /// Its own `async fn` so the caller can box it — see the call site in
    /// [`Self::handle_success`]. Returning early here is what returning from
    /// the post-login task was before the extraction: nothing follows this arm.
    async fn run_initial_app_state_sync(
        self: &Arc<Self>,
        task_generation: u64,
        flag_set: bool,
        needs_pushname_from_sync: bool,
        #[cfg(feature = "bench-harness")] startup_task: &bench_startup::StartupTask,
    ) {
        macro_rules! check_generation {
            () => {
                if self.connection_generation.load(Ordering::SeqCst) != task_generation {
                    debug!("Post-login task cancelled: connection generation changed");
                    return;
                }
            };
        }

        // === Fresh pairing path ===
        // Like WhatsApp Web's syncCriticalData(): await critical collections before
        // dispatching Connected, so blocklist/privacy settings are applied first.
        debug!(
            target: "Client/AppState",
            "Starting Initial App State Sync (flag_set={flag_set}, needs_pushname={needs_pushname_from_sync})"
        );

        const CRITICAL_COLLECTIONS: [WAPatchName; 2] =
            [WAPatchName::CriticalBlock, WAPatchName::CriticalUnblockLow];
        // Single deadline for the whole critical path (key-share grace + batched
        // IQ + missing-key fallback). Matches WhatsApp Web's WAWebSyncBootstrap
        // 180s critical-data deadline. Armed before the wait so every step below
        // is bounded by the same clock.
        const CRITICAL_SYNC_TIMEOUT_SECS: u64 = 180;
        let critical_deadline =
            self.runtime.monotonic_time() + Duration::from_secs(CRITICAL_SYNC_TIMEOUT_SECS);
        // Claimed by whichever of the sync and the watchdog gets there
        // first, and never by both. A plain "the sync finished" flag is not
        // enough: `reconnect_immediately` sets `expected_disconnect` and
        // then awaits seconds of bounded flushes before it closes the
        // socket, so a sync landing in that window would abort the
        // watchdog mid-teardown and leave the connection up, flagged for a
        // disconnect that never comes, with `dispatch_connected` declining
        // to announce it. The claim is also not a push_name check, which
        // was never a reliable proxy: a business account gets push_name
        // set from business_name at pairing (src/pair.rs) while still
        // needing the full sync.
        let critical_sync_settled = Arc::new(AtomicBool::new(false));
        let timeout_client = self.clone();
        let timeout_generation = task_generation;
        let timeout_rt = self.runtime.clone();
        let timeout_settled = critical_sync_settled.clone();
        #[cfg(feature = "bench-harness")]
        let timeout_startup = startup_task.child();
        let critical_sync_timeout_handle = timeout_rt.spawn(Box::pin(async move {
            #[cfg(feature = "bench-harness")]
            let _startup_task = timeout_startup;
            timeout_client.runtime.sleep(Duration::from_secs(CRITICAL_SYNC_TIMEOUT_SECS)).await;
            // Check generation — if connection was replaced, this timeout is stale
            if timeout_client.connection_generation.load(Ordering::SeqCst)
                != timeout_generation
            {
                return;
            }
            if timeout_settled.swap(true, Ordering::SeqCst) {
                debug!(
                    target: "Client/AppState",
                    "Critical sync timeout fired but the sync already settled"
                );
            } else {
                warn!(
                    target: "Client/AppState",
                    "Critical app state sync produced no answer within {CRITICAL_SYNC_TIMEOUT_SECS}s. \
                     Reconnecting to retry."
                );
                // WhatsApp Web does socketLogout here which clears device identity.
                // We reconnect instead — preserving credentials and keeping the
                // run loop active so auto-reconnect can retry the sync.
                timeout_client.reconnect_immediately().await;
            }
        }));

        // Brief grace for the auto-shared key that the primary sends at pairing
        // (the WA Web primary path). The listener is registered before the flag
        // check because the notifier is not sticky — a key-share landing in the
        // load→listen gap would otherwise be missed. This wait is only an
        // optimization to avoid a redundant explicit key request in the common
        // fast case; if the key is late (heavy history sync) or never
        // auto-shared, the batched sync below falls back to an explicit
        // AppStateSyncKeyRequest bounded by `critical_deadline`, so correctness
        // does not depend on this grace.
        const KEY_SHARE_GRACE_SECS: u64 = 10;
        let key_share_listener = self.initial_keys_synced_notifier.listen();
        if !self.initial_app_state_keys_received.load(Ordering::Relaxed) {
            debug!(
                target: "Client/AppState",
                "Waiting up to {KEY_SHARE_GRACE_SECS}s for the auto-shared app state key..."
            );
            let _ = rt_timeout(
                &*self.runtime,
                Duration::from_secs(KEY_SHARE_GRACE_SECS),
                key_share_listener,
            )
            .await;

            // Check if connection was replaced while waiting
            check_generation!();
        }

        // Await critical collections via batched IQ before dispatching Connected.
        // The deadline lets the missing-key fallback recover a late/never-shared
        // key on this connection instead of stalling to the watchdog.
        check_generation!();
        // Captured before the fetch: a shutdown firing during it can
        // leave the generation unchanged, and the scope check below
        // cannot see that retirement.
        let critical_signal = self.connection_shutdown_signal();
        let critical_scope = self.sync_scope(Some(critical_deadline));
        let result = self
            .sync_collections_batched_attempt(CRITICAL_COLLECTIONS.to_vec(), critical_scope)
            .await;

        // Whatever it says, this is the answer the watchdog was waiting
        // for, so it stands down here rather than per branch. It cannot
        // be the retry for a bad answer: the collection that failed
        // would fail the same way on every reconnect, and the two would
        // loop for good, announcing and dropping a live session every
        // 180s, since `needs_pushname_from_sync` is derived from the
        // persisted push name and survives even a restart. What did not
        // sync rides along with the background sync instead, on this
        // connection, which is also where a late app state key lands.
        if critical_sync_settled.swap(true, Ordering::SeqCst) {
            // The watchdog claimed it first and is already retiring this
            // connection. Aborting it now would strand the teardown, and
            // announcing a connection it is closing would be a lie; the
            // replacement it brings up announces itself. detach() because
            // dropping the handle would abort the task.
            debug!(
                target: "Client/AppState",
                "Critical app state sync answered after the watchdog fired; leaving the reconnect to it"
            );
            critical_sync_timeout_handle.detach();
            return;
        }
        critical_sync_timeout_handle.abort();

        // WA Web's answer to a critical collection it cannot get is to
        // notify the primary and log out (`WAWebSyncdFatal`), which a
        // library must not do on a consumer's behalf. Having chosen to
        // keep the session, it owes the consumer the other half: the
        // connection is announced and the gap is reported, because by
        // this point `set_passive(false)` has already been sent and
        // offline stanzas are being delivered to a consumer that still
        // believes nothing ever connected.
        // A global refusal carries its classification with it. Flattening
        // every error into retryable would re-ask a fatal refusal in the
        // background sync below, and would send that sync immediately behind
        // a server-directed backoff.
        let mut critical_retry_floor = Duration::ZERO;
        let mut refused_on_page: Vec<WAPatchName> = Vec::new();
        let (outcome, error) = result;
        let outcome = match error {
            None => {
                if !outcome.all_synced() {
                    warn!(
                        target: "Client/AppState",
                        "Critical app state sync incomplete (fatal={:?} retryable={:?} skipped={:?}); connecting anyway",
                        outcome.fatal, outcome.retryable, outcome.skipped
                    );
                }
                outcome
            }
            Some(e) => {
                self.log_sync_error("critical app state sync", &e);
                match global_iq_outcome(&e) {
                    // The attempt outcome already buckets the refused page
                    // and keeps anything the run finished before it.
                    Some(app_state::GlobalIqOutcome::Fatal) => outcome,
                    Some(app_state::GlobalIqOutcome::RetryAfter(floor)) => {
                        critical_retry_floor = floor;
                        refused_on_page = e.refused_retryable(&outcome);
                        outcome
                    }
                    None => BatchedSyncOutcome::all_retryable(&CRITICAL_COLLECTIONS),
                }
            }
        };
        let plan = CriticalSyncPlan::from_outcome(&outcome);

        // Register the floor with any existing owners before the
        // publication await below. An owner waking during that await
        // must observe the hint at its admission. This merge creates
        // no owner and no obligation. The full partition after the
        // await folds the refused names into their scheduler and
        // counts the background slice into the split obligation.
        let refused_floored: Vec<WAPatchName> = if critical_retry_floor.is_zero() {
            Vec::new()
        } else {
            refused_on_page
                .iter()
                .filter(|name| CRITICAL_COLLECTIONS.contains(name))
                .copied()
                .collect()
        };
        // A result from a retired generation must not floor the
        // surviving owners: their claims outlive cleanup, and the
        // publication check below cannot take a stored deadline back.
        // The captured signal covers the retirement the generation
        // check cannot see; a fired signal also withholds the whole
        // publication below, so a retired fatal never dispatches and
        // the unfinished work stays with its surviving claims.
        if critical_signal.is_fired() {
            debug!(
                target: "Client/AppState",
                "Critical app state sync answered after shutdown; retaining unfinished work"
            );
            return;
        }
        if !refused_floored.is_empty() && self.scope_is_current(critical_scope) {
            self.merge_retry_floor_for_collections(&refused_floored, critical_retry_floor);
        }

        if !self
            .finish_critical_bootstrap(critical_scope, &plan, &outcome)
            .await
        {
            return;
        }

        let mut critical_retry = plan.retry;
        let critical_refused = plan.stranded;

        // A directed floor covers only the critical collections the
        // refusal actually refused. They go to the shared retry
        // scheduler behind that floor — merging into a concurrent
        // owner's floor when one already holds them — and settle the
        // bootstrap through a split obligation together with the
        // background slice below. Everything else in the background
        // sync is unrelated first-sync work and goes out immediately
        // instead of waiting out a detached sleep behind it.
        let mut settlement = None;
        let mut routed_refused = false;
        if !critical_retry_floor.is_zero() {
            // Only the collections sent on the refused page wait out
            // the floor. An earlier page's retryable sibling stays on
            // its ordinary background schedule below.
            let refused = &refused_floored;
            if !refused.is_empty() {
                routed_refused = true;
                settlement = self.schedule_refused_critical_floor(
                    refused.clone(),
                    critical_scope,
                    critical_retry_floor,
                    critical_refused,
                );
                critical_retry.retain(|name| !refused.contains(name));
            }
        }
        let background_refused = critical_refused || routed_refused;

        // Spawn remaining non-critical collections in background
        let sync_client = self.clone();
        let sync_generation = task_generation;
        #[cfg(feature = "bench-harness")]
        let sync_startup = startup_task.child();
        self.runtime
            .spawn_detached(Box::pin(sync_client.run_background_app_state_sync(
                sync_generation,
                critical_retry,
                background_refused,
                settlement,
                #[cfg(feature = "bench-harness")]
                sync_startup,
            )));
    }

    async fn run_background_app_state_sync(
        self: Arc<Self>,
        task_generation: u64,
        critical_retry: Vec<WAPatchName>,
        critical_refused: bool,
        settlement: Option<app_state::SplitSettlementAttach>,
        #[cfg(feature = "bench-harness")] sync_startup: bench_startup::StartupTask,
    ) {
        #[cfg(feature = "bench-harness")]
        let _startup_task = sync_startup;
        if self.connection_generation.load(Ordering::SeqCst) != task_generation {
            debug!("App state sync cancelled: connection generation changed");
            return;
        }

        // Any critical collection the bootstrap handed over goes
        // first: it is the one the account actually needs.
        let mut to_sync = critical_retry;
        to_sync.extend([
            WAPatchName::RegularLow,
            WAPatchName::RegularHigh,
            WAPatchName::Regular,
        ]);
        let requested = to_sync.clone();
        let scope = self.sync_scope(None);
        // Captured before the fetch, like every other attempt path: a
        // planned retirement fires this signal without moving the scope
        // generation, so the admission checks below cannot see it.
        let attempt_signal = self.connection_shutdown_signal();
        let (outcome, error) =
            Box::pin(self.sync_collections_batched_attempt(to_sync, scope)).await;

        // The fetch's error path returns a classified refusal without
        // rechecking its bound guard, and the send can deliver that
        // answer while this signal is already fired. This socket's
        // classification and floor prove nothing on the replacement:
        // retain the owed names quietly there, joining the split
        // obligation when this slice transfers to the recovery
        // scheduler, and vote this slice clean into it. A finished
        // client falls through to the ordinary report below.
        if attempt_signal.is_fired() && !self.is_terminal() {
            let complete = !critical_refused && error.is_none() && outcome.all_synced();
            if settlement.is_none() {
                self.settle_bootstrap(scope, !complete);
            }
            let owed_nonempty = requested.iter().any(|name| !outcome.synced.contains(name));
            if owed_nonempty {
                let mut live_scope = scope;
                live_scope.rebind(self.connection_generation.load(Ordering::SeqCst));
                // A generation move between the sample above and the
                // registration check rejects the handoff. Resample and
                // retry until registered or terminal.
                // Boxed: the admission loop's state stays out of this
                // task's future, whose size is budgeted.
                let _ = Box::pin(self.retain_until_admitted(live_scope, &mut |scope| {
                    self.retain_background_retry_quiet_with_obligation(
                        scope,
                        &requested,
                        &outcome,
                        &error,
                        settlement.clone(),
                        settlement.is_none() && critical_refused,
                    )
                }))
                .await;
            }
            if let Some(obligation) = &settlement
                && let Some(outstanding) = obligation.report(false, scope.generation())
            {
                self.settle_bootstrap(scope, outstanding);
            }
            return;
        }

        let complete = !critical_refused && error.is_none() && outcome.all_synced();

        // Settled before the report, because reporting dispatches to
        // consumer handlers synchronously and one of them
        // disconnecting would retire the scope and take this
        // decision with it, leaving an unfinished bootstrap
        // unarmed, which is the failure this path exists to prevent.
        // `settle_bootstrap` is what makes the "only for this
        // connection" part impossible to forget.
        //
        // With routed refused collections, this slice settles through
        // the split obligation instead: this report is its dirty vote,
        // and the gate moves only when the floored slice has also
        // resolved. Until then the gate stays where the critical
        // bootstrap left it, armed.
        //
        // Retryable regulars are not this slice's permanent evidence:
        // the report below hands them to a recovery scheduler. When
        // it does, this slice transfers to that scheduler through the
        // obligation — the partition counts the recovery slices into
        // the same obligation under the registry lock, and this vote
        // lands after the report, so no recovery completion can
        // settle the gate directly ahead of the floored slices.
        // Permanent evidence here is only a fatal classification or a
        // fatal/skipped bucket, and it poisons through the vote.
        let permanent_dirty = error.as_ref().is_some_and(|failure| {
            matches!(
                global_iq_outcome(failure),
                Some(app_state::GlobalIqOutcome::Fatal)
            )
        }) || !outcome.fatal.is_empty()
            || !outcome.skipped.is_empty();
        let regular_retryable = outcome.retryable.iter().any(|name| {
            matches!(
                name,
                WAPatchName::Regular | WAPatchName::RegularHigh | WAPatchName::RegularLow
            )
        });
        // A critical-only retry left in this slice transfers too, or
        // its recovery would settle outside the split obligation and
        // the gate could stand down ahead of it.
        let critical_retryable = outcome.retryable.iter().any(|name| {
            matches!(
                name,
                WAPatchName::CriticalBlock | WAPatchName::CriticalUnblockLow
            )
        });
        let transfer =
            settlement.is_some() && (regular_retryable || critical_retryable || error.is_some());
        let stranded_elsewhere = if settlement.is_some() {
            false
        } else {
            critical_refused
        };
        let vote = |dirty: bool| {
            if let Some(obligation) = &settlement
                && let Some(outstanding) = obligation.report(dirty, scope.generation())
            {
                self.settle_bootstrap(scope, outstanding);
            }
        };
        if settlement.is_none() {
            self.settle_bootstrap(scope, !complete);
        } else if !transfer {
            vote(permanent_dirty);
        }

        // A refused critical collection is not in `requested` and
        // never will be retried, but it is why the bootstrap is
        // unfinished. Handing that to the scheduler keeps a later
        // clean round from standing the gate down on its behalf.
        // When the split obligation above carries the routed critical
        // debt, routing alone is not stranded evidence for the
        // regular recovery scheduler: it seeds only from what this
        // outcome itself stranded, so a clean recovery can settle.
        self.report_background_attempt_stranded(
            "non-critical app state sync",
            scope,
            SyncSettles::InitialSync,
            &requested,
            stranded_elsewhere,
            if transfer { settlement.clone() } else { None },
            (outcome, error),
        );
        if transfer {
            vote(permanent_dirty);
        }
    }

    /// Ack entry point for callers that already share the node: the waiter
    /// receives an `Arc` clone instead of a ~1 KB re-encode + re-parse.
    pub(crate) fn handle_ack_response_arc(
        self: &Arc<Self>,
        node: &Arc<wacore_binary::OwnedNodeRef>,
    ) -> bool {
        self.maybe_refresh_lid_from_ack(node.get());
        let Some(waiter) = self.take_ack_waiter(node.get()) else {
            return false;
        };
        match waiter {
            ResponseWaiter::Iq(sender) => {
                subsystem::on_response(self, node.get());
                if let Err(rejected) = sender.send(Arc::clone(node)) {
                    Self::warn_ack_waiter_dropped(&rejected);
                }
            }
            ResponseWaiter::TimedAck(sender) => {
                // Stamp and deliver before observer work: the
                // settler compares arrival against its deadline,
                // and observer time must not push a timely ack
                // past it or keep it from the channel.
                let arrived = self.runtime.monotonic_time();
                if let Err(rejected) = sender.send((Arc::clone(node), arrived)) {
                    Self::warn_ack_waiter_dropped(&rejected.0);
                }
                subsystem::on_response(self, node.get());
            }
            ResponseWaiter::Phash(waiter) => {
                let _ = self.check_phash_against_ack(
                    node.get(),
                    waiter,
                    PhashAudience::default(),
                    None,
                    None,
                    false,
                );
            }
            ResponseWaiter::PhonePhash(saved) => {
                let PhonePhashWaiter { waiter, primary } = *saved;
                let _ = self.check_phash_against_ack(
                    node.get(),
                    waiter,
                    PhashAudience {
                        primary: Some(primary),
                        group: None,
                    },
                    None,
                    None,
                    false,
                );
            }
            ResponseWaiter::GroupPhash(waiter, devices) => {
                let _ = self.check_phash_against_ack(
                    node.get(),
                    waiter,
                    PhashAudience {
                        group: Some(*devices),
                        primary: None,
                    },
                    None,
                    None,
                    false,
                );
            }
            ResponseWaiter::StatusSkdm(waiter) => self.settle_status_skdm_ack(node.get(), waiter),
            ResponseWaiter::Stream(_) => Self::warn_ack_for_stream_waiter(),
        }
        true
    }

    /// Ack entry point for the read-loop fast path, which owns the node: the
    /// `Arc` is built from the existing allocation, and only when a waiter is
    /// actually waiting.
    pub(crate) fn handle_ack_response_owned(
        self: &Arc<Self>,
        node: wacore_binary::OwnedNodeRef,
    ) -> bool {
        self.maybe_refresh_lid_from_ack(node.get());
        let Some(waiter) = self.take_ack_waiter(node.get()) else {
            return false;
        };
        match waiter {
            ResponseWaiter::Iq(sender) => {
                subsystem::on_response(self, node.get());
                if let Err(rejected) = sender.send(Arc::new(node)) {
                    Self::warn_ack_waiter_dropped(&rejected);
                }
            }
            ResponseWaiter::TimedAck(sender) => {
                let arrived = self.runtime.monotonic_time();
                let node = Arc::new(node);
                if let Err(rejected) = sender.send((Arc::clone(&node), arrived)) {
                    Self::warn_ack_waiter_dropped(&rejected.0);
                }
                subsystem::on_response(self, node.get());
            }
            ResponseWaiter::Phash(waiter) => {
                let _ = self.check_phash_against_ack(
                    node.get(),
                    waiter,
                    PhashAudience::default(),
                    None,
                    None,
                    false,
                );
            }
            ResponseWaiter::PhonePhash(saved) => {
                let PhonePhashWaiter { waiter, primary } = *saved;
                let _ = self.check_phash_against_ack(
                    node.get(),
                    waiter,
                    PhashAudience {
                        primary: Some(primary),
                        group: None,
                    },
                    None,
                    None,
                    false,
                );
            }
            ResponseWaiter::GroupPhash(waiter, devices) => {
                let _ = self.check_phash_against_ack(
                    node.get(),
                    waiter,
                    PhashAudience {
                        group: Some(*devices),
                        primary: None,
                    },
                    None,
                    None,
                    false,
                );
            }
            ResponseWaiter::StatusSkdm(waiter) => self.settle_status_skdm_ack(node.get(), waiter),
            ResponseWaiter::Stream(_) => Self::warn_ack_for_stream_waiter(),
        }
        true
    }

    /// Streaming waiters are registered under IQ ids only, so an `<ack>`
    /// reaching one means the id spaces collided; the waiter is dropped and
    /// its request times out.
    fn warn_ack_for_stream_waiter() {
        warn!(target: "Client/IQ", "ack id collided with a pending streaming IQ waiter; dropping the waiter");
    }

    /// `<ack refresh_lid="true">`: the server telling us the LID mapping we hold
    /// for this peer is stale.
    ///
    /// It is the only invalidation this client gets. `lid_pn_cache` entries
    /// never expire, so without acting here a mapping that has gone stale stays
    /// stale for the lifetime of the process, and every Signal address derived
    /// from it keeps resolving to the wrong identity.
    ///
    /// Both ack entry points call this before taking the waiter, because a send
    /// ack carries the flag whether or not anything is waiting on it.
    fn maybe_refresh_lid_from_ack(self: &Arc<Self>, node: &wacore_binary::NodeRef<'_>) {
        let Some(peer) = Self::refresh_lid_peer_from_ack(node) else {
            return;
        };
        let client = Arc::clone(self);
        self.runtime.spawn_detached(Box::pin(async move {
            client.refresh_lid_mapping_for(peer).await;
        }));
    }

    /// The peer an `<ack>` asks us to re-resolve, or `None` when it asks for
    /// nothing. Split out from the spawn so the gate can be asserted directly.
    fn refresh_lid_peer_from_ack(node: &wacore_binary::NodeRef<'_>) -> Option<Jid> {
        // Absent on all but a handful of acks, so the common path is one failed
        // attribute lookup on the read loop and nothing else.
        if node.get_attr("refresh_lid")?.as_str() != "true" {
            return None;
        }
        node.attrs().optional_jid("from")
    }

    /// Settle a status SKDM waiter on its ack: a clean ack marks the
    /// recipients warm, a nack leaves them cold so the next status
    /// redistributes. The marking runs under the distribution lock the send
    /// held, so it cannot interleave with a concurrent status send's target
    /// resolution or another ack's marking.
    fn settle_status_skdm_ack(
        self: &Arc<Self>,
        node: &wacore_binary::NodeRef<'_>,
        waiter: StatusSkdmWaiter,
    ) {
        if node.get_attr("error").is_some() || node.get_attr("code").is_some() {
            // The nack is already logged by take_ack_waiter; nothing was
            // marked, so there is nothing to roll back.
            return;
        }
        if self.connection_generation.load(Ordering::Acquire) != waiter.connection_generation {
            return;
        }
        let client = Arc::clone(self);
        self.runtime.spawn_detached(Box::pin(async move {
            let status = Jid::status_broadcast();
            let mut distribution_guard = Some(client.group_distribution_lock(&status).await);
            if client.connection_generation.load(Ordering::Acquire) != waiter.connection_generation
            {
                return;
            }
            // A rotation since the send replaced the chain these recipients
            // received; marking them now would hide the missing key.
            let snapshot = client.persistence_manager.get_device_snapshot();
            let Some(own_lid) = snapshot.lid.as_ref() else {
                return;
            };
            if client.own_sender_chain(&status.to_string(), own_lid).await != Some(waiter.chain) {
                return;
            }
            // A retry receipt since the write marked a recipient cold for
            // repair; this older ack must not overwrite that forget.
            if client.response_waiters_guard().status_forget_epoch() != waiter.forget_epoch {
                return;
            }
            let own_lid = own_lid.clone();
            // Debt pended after this ack was admitted (a forget
            // that timed out behind the warm write) is newer than
            // the delivery and must survive its settlement.
            let through_seq = client.sender_key_pending_seq();
            client
                .update_sender_key_devices_guarded(
                    &status.to_string(),
                    &waiter.devices,
                    waiter.topology_generation,
                    Some(waiter.group_info.clone()),
                    Some(&own_lid),
                    &mut distribution_guard,
                )
                .await;
            // The ack that admitted this marking is the delivery
            // confirmation an older owed cleanup was waiting for.
            client.confirm_sender_key_delivery(
                &status.to_string(),
                &waiter.devices,
                Some(waiter.chain),
                through_seq,
            );
        }));
    }

    /// Record owed cold cleanup for a rejected group stanza whose
    /// rollback cannot run under its own generation. The debt is
    /// stamped with the chain that distributed, so the next send's
    /// retry clears only this chain's stale marks and drops the
    /// debt if a rotation superseded it. No completion waiter
    /// rides it: the old generation's settler must not be signaled.
    #[cold]
    fn pend_rejected_cleanup(
        self: &Arc<Self>,
        group: &Jid,
        devices: Vec<Jid>,
        generation: u64,
        chain: Option<wacore::send::SenderChainIdentity>,
    ) {
        if devices.is_empty() {
            return;
        }
        let group_str = group.to_string();
        self.pend_sender_key_cold(&group_str, &devices, generation, None, chain);
        let client = Arc::clone(self);
        self.runtime.spawn_detached(Box::pin(async move {
            client
                .sender_key_device_cache
                .mark_forgotten(&group_str, devices.iter())
                .await;
        }));
    }

    /// Pend rejected cleanup from a marking record that may not be
    /// filled yet: marking runs under the group lane, so collecting
    /// behind that lane orders the read after the warm write
    /// instead of treating an in-flight mark as no devices. The
    /// old publish is never completed by this debt.
    #[cold]
    fn pend_rejected_cleanup_record(
        self: &Arc<Self>,
        group: &Jid,
        record: Option<crate::send::MarkedDevicesRecord>,
        fallback: Vec<Jid>,
        generation: u64,
        chain: Option<wacore::send::SenderChainIdentity>,
    ) {
        let Some(record) = record else {
            self.pend_rejected_cleanup(group, fallback, generation, chain);
            return;
        };
        let filled = record.lock().unwrap_or_else(|p| p.into_inner()).take();
        match filled {
            Some(crate::send::MarkedDevicesState::Marked(devices)) => {
                self.pend_rejected_cleanup(group, devices, generation, chain);
            }
            Some(crate::send::MarkedDevicesState::Uncertain(candidates)) => {
                self.pend_rejected_cleanup(group, candidates, generation, chain);
            }
            None => {
                let client = Arc::clone(self);
                let group = group.clone();
                self.runtime.spawn_detached(Box::pin(async move {
                    let _lane = client.group_distribution_lock(&group).await;
                    let devices = match record.lock().unwrap_or_else(|p| p.into_inner()).take() {
                        Some(crate::send::MarkedDevicesState::Marked(devices)) => devices,
                        Some(crate::send::MarkedDevicesState::Uncertain(candidates)) => candidates,
                        None => fallback,
                    };
                    client.pend_rejected_cleanup(&group, devices, generation, chain);
                }));
            }
        }
    }

    pub(crate) fn check_scheduled_phash(
        self: &Arc<Self>,
        node: &wacore_binary::NodeRef<'_>,
        repair: crate::send::ScheduledAckRepair,
        scheduled: Option<crate::send::ScheduledDmRepair>,
    ) -> crate::send::GroupRollbackCompletion {
        if self.connection_generation.load(Ordering::Acquire) != repair.generation {
            // A stale generation on a group rejection means its
            // rollback will never run. That is unconfirmed cleanup,
            // not a free pass to restore the retry wire.
            let required = scheduled.is_none()
                && node
                    .get_attr("code")
                    .or_else(|| node.get_attr("error"))
                    .is_some_and(|code| matches!(code.as_str().as_ref(), "420" | "421"));
            if required {
                // The rollback will not run, but the warm marks it
                // owed are still owed: pend them for the next send
                // instead of losing the cleanup with the generation.
                self.pend_rejected_cleanup_record(
                    &repair.waiter.jid,
                    repair.marked_devices.clone(),
                    repair.waiter.ack_devices.clone(),
                    repair.generation,
                    repair.group.as_ref().and_then(|group| group.chain),
                );
                return crate::send::GroupRollbackCompletion::Unconfirmed;
            }
            return crate::send::GroupRollbackCompletion::NotRequired;
        }
        if let Some(scheduled) = scheduled {
            if let (Some(id), Some(phash)) = (
                node.attrs().optional_string("id"),
                node.attrs().optional_string("phash"),
            ) && phash.as_ref() != repair.waiter.expected.as_str()
            {
                self.spawn_scheduled_dm_repair(
                    repair.waiter,
                    repair.dm_primary,
                    id.into_owned(),
                    phash.into_owned(),
                    scheduled,
                );
            }
            crate::send::GroupRollbackCompletion::NotRequired
        } else {
            self.check_phash_against_ack(
                node,
                repair.waiter,
                PhashAudience {
                    group: repair.group,
                    primary: repair.dm_primary.map(|proof| *proof),
                },
                repair.resend_payload,
                repair.marked_devices,
                true,
            )
        }
    }

    /// Inline half of the phash check. The comparison is a string equality on
    /// the read loop; only a disagreement pays for a task, and that path
    /// re-reads caches and can force a sender-key redistribution.
    fn check_phash_against_ack(
        self: &Arc<Self>,
        node: &wacore_binary::NodeRef<'_>,
        waiter: PhashWaiter,
        audience: PhashAudience,
        resend_payload: Option<Arc<Vec<u8>>>,
        marked_devices: Option<crate::send::MarkedDevicesRecord>,
        scheduled: bool,
    ) -> crate::send::GroupRollbackCompletion {
        let PhashAudience {
            group: group_devices,
            primary,
        } = audience;
        // Same precedence as the scheduled path's `parse_ack`.
        let rejected_group_code = node
            .get_attr("code")
            .or_else(|| node.get_attr("error"))
            .is_some_and(|code| matches!(code.as_str().as_ref(), "420" | "421"));
        if rejected_group_code && (scheduled || group_devices.is_some()) {
            let Some(sent) = group_devices.as_ref() else {
                return crate::send::GroupRollbackCompletion::Unconfirmed;
            };
            if self.connection_generation.load(Ordering::Acquire) != sent.connection_generation {
                self.pend_rejected_cleanup_record(
                    &waiter.jid,
                    marked_devices.clone(),
                    waiter.ack_devices.clone(),
                    sent.connection_generation,
                    sent.chain,
                );
                return crate::send::GroupRollbackCompletion::Unconfirmed;
            }
            // Only the scheduled settler waits for rollback completion,
            // so only it builds a channel. Ordinary rejects that discard
            // the receiver immediately pay nothing for one.
            let (completion_tx, completion_rx) = scheduled
                .then(futures::channel::oneshot::channel::<()>)
                .unzip();
            self.spawn_group_send_rejected(
                waiter.jid,
                waiter.ack_devices,
                sent.connection_generation,
                marked_devices,
                completion_tx,
                sent.chain,
            );
            return completion_rx.map_or(
                crate::send::GroupRollbackCompletion::NotRequired,
                crate::send::GroupRollbackCompletion::Waiting,
            );
        }
        // Acceptance, not phash agreement, admits the addressed
        // devices for this exact message: the ack's phash only says
        // whether the server knows of other devices, and WA Web
        // reads it as optional, so a missing or disagreeing value
        // must not leave an addressed member unable to retry. The
        // same ack confirms the SKDM delivery its marking recorded,
        // the settlement an older owed cleanup waits for. A nack
        // code confirms and binds nothing.
        if let Some(sent) = group_devices.as_ref()
            && node.get_attr("code").is_none()
            && node.get_attr("error").is_none()
        {
            self.confirm_sender_key_delivery(
                &waiter.jid.to_string(),
                &waiter.ack_devices,
                sent.chain,
                sent.pending_seq,
            );
            if let Some(id) = node.get_attr("id").map(|id| id.as_str().to_string()) {
                self.spawn_audience_bind(sent, &waiter.jid, &id);
            }
        }
        let Some(server) = node.get_attr("phash") else {
            return crate::send::GroupRollbackCompletion::NotRequired;
        };
        if server.as_str() == waiter.expected {
            return crate::send::GroupRollbackCompletion::NotRequired;
        }
        let generation = group_devices.as_ref().map_or_else(
            || self.connection_generation.load(Ordering::Acquire),
            |sent| sent.connection_generation,
        );
        if self.connection_generation.load(Ordering::Acquire) != generation {
            return crate::send::GroupRollbackCompletion::NotRequired;
        }
        let ack_at = self.runtime.monotonic_time();
        // The record write races this repair, so it falls back to
        // the payload retained in the snapshot.
        let resend_payload = resend_payload.or_else(|| {
            group_devices
                .as_ref()
                .and_then(|sent| sent.retry_payload.clone())
        });
        let client = Arc::clone(self);
        let server = server.as_str().to_string();
        // Read off the ack rather than stored on the waiter: the id is only
        // needed on this path, and a copy per send is a copy per send.
        let message_id = (waiter.dm_devices.is_some() || group_devices.is_some())
            .then(|| node.get_attr("id").map(|id| id.as_str().to_string()))
            .flatten();
        let unreached = waiter.ack_devices;
        let shutdown = self.connection_shutdown_signal();
        let group_abort = group_devices.as_ref().and(message_id.as_deref()).map(|id| {
            self.pending_group_device_resync
                .start_message(generation, &waiter.jid, id)
        });
        self.runtime.spawn_detached(Box::pin(async move {
            let (group_abort, group_handle) = match group_abort {
                Some((abort, handle)) => (Some(abort), Some(handle)),
                None => (None, None),
            };
            let _release = scopeguard::guard((), |()| {
                if let (Some(handle), Some(id)) = (group_handle.as_ref(), message_id.as_deref()) {
                    client.pending_group_device_resync.finish_message(
                        generation,
                        &waiter.jid,
                        id,
                        handle,
                    );
                }
            });
            let work = async {
                if client.connection_generation.load(Ordering::Acquire) != generation {
                    return;
                }
                if let (Some(devices), Some(id)) = (group_devices, message_id.as_deref()) {
                    let minutes = client
                        .ab_props
                        .get_int(wacore::iq::abprops::web::WEB_E2E_BACKFILL_EXPIRE_TIME)
                        .await;
                    let remaining =
                        group_repair_time_left(ack_at, client.runtime.monotonic_time(), minutes);
                    if remaining.is_zero() {
                        return;
                    }
                    let timeout = client.runtime.sleep(remaining);
                    let repair = client.repair_group_message(
                        &waiter.jid,
                        id,
                        devices,
                        resend_payload,
                        generation,
                        group_handle.as_ref(),
                    );
                    futures::pin_mut!(repair, timeout);
                    if let futures::future::Either::Left((Err(error), _)) =
                        futures::future::select(repair, timeout).await
                    {
                        warn!("Group phash repair failed: {error}");
                    }
                    return;
                }
                let resend = match (message_id.as_deref(), waiter.dm_devices) {
                    (Some(message_id), Some(devices)) => Some(crate::send::DmDeltaResend {
                        message_id,
                        addressed: crate::send::DmSentFanout { devices, primary },
                        unreached,
                    }),
                    _ => None,
                };
                client
                    .handle_phash_mismatch(
                        &waiter.jid,
                        &waiter.expected,
                        &server,
                        waiter.invalidate_group_cache,
                        resend,
                    )
                    .await;
            };
            futures::pin_mut!(work);

            let cancelled = wacore::runtime::wait_for_shutdown(&shutdown);
            futures::pin_mut!(cancelled);
            let scoped = futures::future::select(cancelled, work);
            if let Some(abort) = group_abort {
                let _ = futures::future::Abortable::new(scoped, abort).await;
            } else {
                let _ = scoped.await;
            }
        }));
        crate::send::GroupRollbackCompletion::NotRequired
    }

    /// A group stanza acked with 420 (MessageNotAllowed) or 421
    /// (StaleGroupAddressingMode). WA Web's `WAWebSendGroupSkmsgJob` returns
    /// before `markHasSenderKey` on these codes and re-queries the group
    /// (`sendQueryGroup`, a full query with no participant phash). Un-mark
    /// the SKDM recipients this attempt marked and drop the cached
    /// metadata: the next send then re-queries in full and redistributes
    /// to the devices this stanza never reached. Caller-owned attempts
    /// carry their recorded marks, so a dropped attempt that never
    /// reached marking un-marks nothing instead of erasing a newer
    /// send's marks under the same guard.
    #[cold]
    #[inline(never)]
    fn spawn_group_send_rejected(
        self: &Arc<Self>,
        group: Jid,
        skdm_devices: Vec<Jid>,
        generation: u64,
        marked_devices: Option<crate::send::MarkedDevicesRecord>,
        completion: Option<futures::channel::oneshot::Sender<()>>,
        chain: Option<wacore::send::SenderChainIdentity>,
    ) {
        let client = Arc::clone(self);
        let verified = completion.is_some();
        self.runtime.spawn_detached(Box::pin(async move {
            // The completion sender rides along in this block: it
            // either fires here on confirmed cleanup, moves into the
            // pending-cold registry on a pended cleanup (firing only
            // under this generation when a later send settles it), or
            // drops unsent, which the settler reads as unconfirmed.
            // No task parks holding the client or the lane guard.
            let mut completion = completion;
            // One distribution guard for both steps: the epilogue marks under
            // it and the ack can only follow the write, so the un-marking lands
            // after the marking, and no send runs between the two steps.
            let metadata = client.lock_group_metadata(&group).await;
            // A reconnect while waiting for the guard retires this
            // rollback, but not the cleanup it owed: the rejected
            // devices are still warm in storage, so pend them for
            // the next send (chain-stamped, no waiter signaled)
            // instead of letting the generation change lose them.
            if client.connection_generation.load(Ordering::Acquire) != generation {
                let devices = match &marked_devices {
                    Some(record) => match record.lock().unwrap_or_else(|p| p.into_inner()).take() {
                        Some(crate::send::MarkedDevicesState::Marked(devices)) => devices,
                        Some(crate::send::MarkedDevicesState::Uncertain(candidates)) => {
                            candidates
                        }
                        None => Vec::new(),
                    },
                    None => skdm_devices,
                };
                client.pend_rejected_cleanup(&group, devices, generation, chain);
                return;
            }
            let evicted = if verified {
                metadata.invalidate_verified().await
            } else {
                metadata.invalidate().await
            };
            // The record is written under this same guard before the
            // epilogue drops it, so it is settled by the time the guard
            // reaches this task. Ordinary sends carry no record and keep
            // the planned-target un-marking their in-order guard gives.
            let group_str = group.to_string();
            let to_unmark = match &marked_devices {
                Some(record) => {
                    let taken = record.lock().unwrap_or_else(|p| p.into_inner()).take();
                    match taken {
                        Some(crate::send::MarkedDevicesState::Marked(devices)) => devices,
                        Some(crate::send::MarkedDevicesState::Uncertain(candidates)) => {
                            // Bounded like every other marking wait:
                            // this task holds the group lane, so a
                            // stalled read must reach the same
                            // conservative fallback as a failed one
                            // instead of parking later sends behind it.
                            let read = wacore::runtime::timeout(
                                &*client.runtime,
                                crate::send::OWNED_MARKING_WAIT,
                                client.warm_marked_candidates(&group_str, &candidates),
                            )
                            .await;
                            match read {
                                Ok(Some(warm)) => warm,
                                _ => {
                                    warn!(
                                        "Failed to reconcile uncertain sender-key marks for {}: writing candidates cold without readback",
                                        group.observe()
                                    );
                                    candidates
                                }
                            }
                        }
                        None => Vec::new(),
                    }
                }
                None => skdm_devices,
            };
            // The generation may have rotated while the waits above
            // were parked. The admitted invalidation stands, but no
            // new cold write or reset starts against successor
            // state; the owed cleanup pends for the next send.
            if client.connection_generation.load(Ordering::Acquire) != generation {
                client.pend_rejected_cleanup(&group, to_unmark, generation, chain);
                return;
            }
            if to_unmark.is_empty() {
                if evicted && let Some(tx) = completion.take() {
                    let _ = tx.send(());
                }
                return;
            }
            let write_confirmed = match client
                .set_sender_key_status_for_devices(&group_str, &to_unmark, false, true)
                .await
            {
                Ok(()) => true,
                Err(e) => {
                    // The persisted rows still say warm; reloading them would skip
                    // the SKDM again. Dropping the whole tracking forces a full
                    // redistribution instead. Caller-owned rollbacks skip the
                    // wholesale reset so unrelated warm rows survive: their
                    // targeted cold write pends per group, the cached map
                    // flips cold now, and the next send for the group retries
                    // the write (see `retry_pending_sender_key_cold`) before
                    // redistributing.
                    warn!(
                        "Failed to un-mark sender key devices after a rejected send to {}: {e:?}",
                        group.observe()
                    );
                    if marked_devices.is_some() {
                        // The owed cleanup survives a generation
                        // rotation during the failed write: it pends
                        // chain-stamped for the next send either way.
                        // Only the completion waiter is
                        // generation-scoped, so it rides along only
                        // while this generation is still current.
                        let notify = if evicted
                            && client.connection_generation.load(Ordering::Acquire) == generation
                        {
                            completion.take()
                        } else {
                            None
                        };
                        client.pend_sender_key_cold(
                            &group_str,
                            &to_unmark,
                            generation,
                            notify,
                            chain,
                        );
                        client
                            .sender_key_device_cache
                            .mark_forgotten(&group_str, to_unmark.iter())
                            .await;
                        return;
                    } else if client.connection_generation.load(Ordering::Acquire)
                        != generation
                    {
                        // No wholesale reset against successor state,
                        // but the targeted cleanup still pends.
                        client.pend_rejected_cleanup(
                            &group,
                            to_unmark.clone(),
                            generation,
                            chain,
                        );
                        false
                    } else {
                        match client.reset_sender_key_device_tracking(&group_str).await {
                            Ok(()) => true,
                            Err(e) => {
                                warn!(
                                    "Failed to reset sender key tracking for {}: {e:?}",
                                    group.observe()
                                );
                                false
                            }
                        }
                    }
                }
            };
            // The cold write may have committed while parked, and
            // that admitted write stands. But a generation that
            // rotated during the wait must not confirm completion
            // or start the fallback reset above against successor
            // state.
            if client.connection_generation.load(Ordering::Acquire) != generation {
                return;
            }
            // Signal only a confirmed rollback. Unresolved exits drop
            // the sender without sending, so the settler never treats
            // them as cleanup completion.
            if write_confirmed && evicted && let Some(tx) = completion.take() {
                let _ = tx.send(());
            }
        }));
    }

    fn warn_ack_waiter_dropped(rejected: &Arc<wacore_binary::OwnedNodeRef>) {
        warn!(
            target: "Client/Ack",
            "Failed to send ACK response to waiter: {}. Receiver was likely dropped.",
            StanzaSummary::from(rejected.get())
        );
    }

    /// Shared ack prologue: log nack codes, dispatch `ServerAck` when
    /// observed, and pull the matching response waiter out of the map.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.conn.ack_response", level = "debug", skip_all)
    )]
    fn take_ack_waiter(&self, node: &wacore_binary::NodeRef<'_>) -> Option<ResponseWaiter> {
        let ack_id = node.get_attr("id");
        let ack_error = node.get_attr("error");

        // Surface server nack codes for diagnosability. A nacked send still
        // resolves Ok to the caller, so without this the failure is invisible.
        if let Some(error_code) = &ack_error {
            let code = error_code.as_str();
            match code.as_ref() {
                "463" => {
                    warn!(
                        target: "Client/Ack",
                        "Received 463 (MissingTcToken) nack: {}. \
                         The recipient requires a valid tctoken or cstoken. \
                         This may indicate a reachout timelock on the account.",
                        StanzaSummary::from(node)
                    );
                }
                "479" => {
                    warn!(
                        target: "Client/Ack",
                        "Received 479 (SmaxInvalid) nack: {}. \
                         A stanza field has an incorrect format (e.g. wrong JID format or content type).",
                        StanzaSummary::from(node)
                    );
                }
                _ => {
                    warn!(
                        target: "Client/Ack",
                        "Received nack: {}; the message was likely \
                         not delivered (e.g. 400 = malformed stanza, 404 = recipient \
                         not found, 503 = service unavailable).",
                        StanzaSummary::from(node)
                    );
                }
            }
        }

        // Dispatched before waiter resolution; gated on interest so the hot path
        // allocates nothing when nobody is listening.
        if self
            .core
            .event_bus
            .has_handler_for(wacore::types::events::EventKind::ServerAck)
            && let Some(id) = &ack_id
        {
            let ack = wacore::types::events::ServerAck::builder()
                .id(id.as_str().to_string())
                .maybe_class(node.get_attr("class").map(|v| v.as_str().to_string()))
                // `to_jid`, not `as_str().parse()`: `from` arrives as a JID token,
                // so the string form is a fresh render that the parse immediately
                // undoes, and that render also drops the interop `integrator`.
                .maybe_from(node.get_attr("from").and_then(|v| v.to_jid()))
                .maybe_timestamp(
                    node.get_attr("t")
                        .and_then(|v| v.as_str().parse::<i64>().ok())
                        .and_then(wacore::time::Timestamp::from_secs),
                )
                .maybe_error(ack_error.as_ref().map(|v| v.as_str().to_string()))
                .build();
            self.core.event_bus.dispatch(Event::ServerAck(ack));
        }

        let id = ack_id.map(|v| v.as_str())?;
        self.response_waiters_guard().remove(id.as_ref())
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.conn.stream_error", level = "debug", skip_all)
    )]
    pub(crate) async fn handle_stream_error(&self, node: &wacore_binary::NodeRef<'_>) {
        wacore::telemetry::stream_error();
        // is_logged_in handling: opt-in branches (515/516/401/409/conflict) clear it
        // in the disconnect block below; 429/5xx clear it inline because the server
        // explicitly rejected the session and outgoing sends should bail fast; the
        // unknown/code-less catch-all keeps it true so is_fully_ready()-gated work
        // (notably prekey uploads) survives ack-shaped routing errors.
        let mut attrs = node.attrs();
        let code_cow = attrs.optional_string("code");
        let code = code_cow.as_deref().unwrap_or("");
        let conflict_type = node
            .get_optional_child("conflict")
            .map(|n| {
                n.attrs()
                    .optional_string("type")
                    .as_deref()
                    .unwrap_or("")
                    .to_string()
            })
            .unwrap_or_default();

        // Whether to proactively disconnect the transport after handling.
        let mut should_disconnect = false;
        // CLOSE_SOCKET closes that are not expected disconnects (429, 5xx,
        // xml-not-well-formed) still owe the consumer a Disconnected event
        // carrying the stream error code. Outer None: no such close; inner
        // None: the stanza carried no code (xml-not-well-formed).
        let mut stream_error_close: Option<Option<u16>> = None;

        if !conflict_type.is_empty() {
            let kind = match conflict_type.as_str() {
                "replaced" => ConflictKind::Replaced,
                "device_removed" => ConflictKind::DeviceRemoved,
                _ => ConflictKind::Unknown,
            };
            self.record_protocol_terminal_reason(ProtocolTerminalReason::Conflict(kind));
            info!(
                "Got stream error indicating client was removed or replaced (conflict={}). Logging out.",
                wacore_binary::diagnostics::ProtocolText::new(&conflict_type)
            );
            self.expect_session_disconnect();
            self.stop_auto_reconnect_permanently();

            let event = if conflict_type == "replaced" {
                Event::StreamReplaced(crate::types::events::StreamReplaced::builder().build())
            } else {
                Event::LoggedOut(Box::new(
                    crate::types::events::LoggedOut::builder()
                        .on_connect(false)
                        .reason(ConnectFailureReason::LoggedOut)
                        .raw(node.to_owned())
                        .build(),
                ))
            };
            self.core.event_bus.dispatch(event);
            should_disconnect = true;
        } else {
            match code {
                "515" => {
                    info!(
                        "Got 515 stream error, server is closing stream (expected after pairing). Will auto-reconnect."
                    );
                    self.expect_session_disconnect();
                    should_disconnect = true;
                }
                "516" => {
                    info!("Got 516 stream error (device removed). Logging out.");
                    if let Ok(code) = code.parse() {
                        self.record_protocol_terminal_reason(
                            ProtocolTerminalReason::StreamErrorCode(code),
                        );
                    }
                    self.expect_session_disconnect();
                    self.stop_auto_reconnect_permanently();
                    self.core.event_bus.dispatch(Event::LoggedOut(Box::new(
                        crate::types::events::LoggedOut::builder()
                            .on_connect(false)
                            .reason(ConnectFailureReason::LoggedOut)
                            .raw(node.to_owned())
                            .build(),
                    )));
                    should_disconnect = true;
                }
                "401" => {
                    info!("Got 401 stream error (unauthorized). Logging out.");
                    if let Ok(code) = code.parse() {
                        self.record_protocol_terminal_reason(
                            ProtocolTerminalReason::StreamErrorCode(code),
                        );
                    }
                    self.expect_session_disconnect();
                    self.stop_auto_reconnect_permanently();
                    self.core.event_bus.dispatch(Event::LoggedOut(Box::new(
                        crate::types::events::LoggedOut::builder()
                            .on_connect(false)
                            .reason(ConnectFailureReason::LoggedOut)
                            .raw(node.to_owned())
                            .build(),
                    )));
                    should_disconnect = true;
                }
                "409" => {
                    info!("Got 409 stream error (conflict). Another session replaced this one.");
                    if let Ok(code) = code.parse() {
                        self.record_protocol_terminal_reason(
                            ProtocolTerminalReason::StreamErrorCode(code),
                        );
                    }
                    self.expect_session_disconnect();
                    self.stop_auto_reconnect_permanently();
                    self.core.event_bus.dispatch(Event::StreamReplaced(
                        crate::types::events::StreamReplaced::builder().build(),
                    ));
                    should_disconnect = true;
                }
                "429" => {
                    // Server signalled rate-limit on this session: mark logged-out so
                    // outgoing sends bail fast instead of being interpreted as abuse
                    // while we wait for the (likely-imminent) reconnect.
                    warn!(
                        "Got 429 stream error (rate limited). Will auto-reconnect with extended backoff."
                    );
                    self.invalidate_session_authentication();
                    self.apply_reconnect_penalty(5);
                    // Not fidelity: WA Web (Handle/StreamError.js) special-cases
                    // only 500..600, so 429 is indistinguishable from any other
                    // reconnect there — survivable because a human watches the UI.
                    // An embedder has none, so report the rate limit through
                    // `StreamError`. Dispatched after the stores so a handler
                    // sees the rate-limited session.
                    self.core.event_bus.dispatch(Event::StreamError(
                        crate::types::events::StreamError::builder()
                            .code(code.to_string())
                            .raw(node.to_owned())
                            .build(),
                    ));
                    // WA Web falls through to CLOSE_SOCKET for 429 (only
                    // 515/516 and the conflict forms return NO_ACK there), so
                    // retire this socket ourselves instead of waiting for a
                    // peer that may keep answering pings on the logged-out
                    // session. Respect for the rate limit is the penalty
                    // above, paid once per attempt: the supervisor serves
                    // that backoff after this connection ends, exactly as
                    // for 503. Not expected, so no immediate redial.
                    should_disconnect = true;
                    stream_error_close = Some(Some(429));
                }
                "503" => {
                    // Server is going down/restarting: mark logged-out so sends
                    // fail fast, and close the socket ourselves instead of
                    // waiting for a teardown that may never come — WA Web
                    // returns CLOSE_SOCKET for 500..600 outside 515/516. Not
                    // an expected disconnect: the reconnect owes its backoff.
                    info!("Got 503 service unavailable, closing socket to auto-reconnect.");
                    self.invalidate_session_authentication();
                    self.core.event_bus.dispatch(Event::StreamError(
                        crate::types::events::StreamError::builder()
                            .code(code.to_string())
                            .raw(node.to_owned())
                            .build(),
                    ));
                    should_disconnect = true;
                    stream_error_close = Some(Some(503));
                }
                _ => {
                    // Server wraps per-stanza routing failures in <stream:error> without a
                    // code (e.g. <ack/>): treat as informational so we don't trigger reconnect
                    // storms. is_logged_in stays true on purpose — whatsmeow clears it eagerly,
                    // but here is_fully_ready() gates prekey uploads and we want them to keep
                    // working while the socket is still alive. Severity is warn!, not error!,
                    // because the connection is intentionally preserved.
                    // WA Web (StreamError.js) knows <stream:error><ack/> (type "ack");
                    // name it instead of "Unknown". Root cause is usually an un-acked
                    // offline stanza; the server's <xmlstreamend/> drives the reconnect.
                    if let Ok(parsed) = code.parse::<u16>()
                        && (500..600).contains(&parsed)
                    {
                        // 515/516 have their own arms above; every other 5xx
                        // is WA Web's CLOSE_SOCKET range. Code-less and
                        // ack-shaped errors below stay informational — closing
                        // on those is a reconnect-storm trade-off with no
                        // evidence the server holds the socket open.
                        warn!("Stream error {code}: closing socket to recycle the stream");
                        self.invalidate_session_authentication();
                        should_disconnect = true;
                        stream_error_close = Some(Some(parsed));
                    } else if node.get_optional_child("xml-not-well-formed").is_some() {
                        // WA Web (Handle/StreamError.js): "bad xml, closing socket"
                        // → CLOSE_SOCKET. A malformed frame desyncs the stream, so
                        // recycle the socket proactively instead of keeping the
                        // broken connection and waiting for the server to end it.
                        // Counts toward the reconnect backoff (not an expected
                        // disconnect); is_logged_in clears so sends bail fast.
                        warn!(
                            "Stream error <xml-not-well-formed>: closing socket to recycle the stream"
                        );
                        self.invalidate_session_authentication();
                        should_disconnect = true;
                        stream_error_close = Some(None);
                    } else if let Some(ack) = node.get_optional_child("ack") {
                        warn!(
                            "Stream error carrying {}: the server is \
                             still owed a transport ack for that stanza and recycles the stream \
                             until it arrives; reconnect follows on stream end",
                            StanzaSummary::from(ack)
                        );
                    } else {
                        warn!("Unknown stream error: {}", StanzaSummary::from(node));
                    }
                    self.core.event_bus.dispatch(Event::StreamError(
                        crate::types::events::StreamError::builder()
                            .code(code.to_string())
                            .raw(node.to_owned())
                            .build(),
                    ));
                }
            }
        }

        // Single is_logged_in clear + transport disconnect for every opt-in
        // branch (515/516/401/409, conflict, 429, 5xx, xml-not-well-formed).
        // Unknown/ack-shaped errors fall through so the socket layer
        // notices a real teardown without us forcing one.
        if should_disconnect {
            if let Some(code) = stream_error_close {
                self.mark_stream_error_close(code);
            }
            self.invalidate_session_authentication();
            let transport_opt = self.transport.lock().await.clone();
            if let Some(transport) = transport_opt {
                // The detached close needs its own deadline: a later cleanup
                // close cannot bound this one once the sink is taken, so an
                // unbounded write here would hold the transport forever.
                let runtime = self.runtime.clone();
                self.runtime.spawn_detached(Box::pin(async move {
                    let _ = rt_timeout(
                        &*runtime,
                        Self::TRANSPORT_CLOSE_TIMEOUT,
                        transport.disconnect(),
                    )
                    .await;
                }));
            }
            info!("Notifying connection shutdown from stream error handler");
            self.notify_connection_shutdown();
        }
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.conn.connect_failure", level = "debug", skip_all)
    )]
    pub(crate) async fn handle_connect_failure(&self, node: &wacore_binary::NodeRef<'_>) {
        self.expect_session_disconnect();

        let failure = wacore::stanza::connect_failure::ConnectFailureStanza::parse(node);
        // A `<failure>` with no usable `reason` is not a failure we can classify:
        // treat it as unknown, which stops auto-reconnect rather than looping
        // against a server that just refused us. (WA Web drops the stanza
        // outright; it has a UI to fall back on, an embedder does not.)
        let reason = failure.reason.unwrap_or(ConnectFailureReason::Unknown(0));
        self.record_protocol_terminal_reason(ProtocolTerminalReason::ConnectFailure(reason));

        if reason.should_reconnect() {
            self.clear_expected_session_disconnect();
        } else {
            self.stop_auto_reconnect_permanently();
        }
        // Announced after the classification, not before it. This notify is what
        // wakes work parked in `await_connection`, and that work answers by
        // reading the state — so announcing first offers it the state of a
        // client that has not yet decided, and the decision that follows makes
        // no sound of its own. Nothing awaits between the stores and here, so
        // the pair is what a waiter observes.
        self.notify_connection_shutdown();

        // Every branch below keeps the stanza on its event. The server states
        // things here exactly once — an account lock's one-time `appeal_token`,
        // a ban's support URL — and a `warn!` line is not a delivery channel.
        if reason.is_logged_out() {
            // `location` (e.g. "rva") is a routing token, not the cause.
            warn!(
                "Got {reason:?} connect failure, logging out: {}",
                StanzaSummary::from(node)
            );
            self.core.event_bus.dispatch(Event::LoggedOut(Box::new(
                crate::types::events::LoggedOut::builder()
                    .on_connect(true)
                    .reason(reason)
                    .maybe_logout_message(failure.logout_message())
                    .raw(node.to_owned())
                    .build(),
            )));
        } else if let ConnectFailureReason::TempBanned = reason
            && let Some(expire_secs) = failure.expire
            && let Some(ban_code) = failure.code
            && let Ok(expire_secs) = i64::try_from(expire_secs)
            && expire_secs <= i64::MAX / 1000
        {
            warn!(
                "Temporary ban connect failure: {}",
                StanzaSummary::from(node)
            );
            self.core.event_bus.dispatch(Event::TemporaryBan(Box::new(
                crate::types::events::TemporaryBan::builder()
                    .code(crate::types::events::TempBanReason::from(ban_code))
                    .expire(Duration::from_secs(expire_secs as u64))
                    .maybe_message(failure.message.as_deref().map(str::to_owned))
                    .maybe_url(failure.url.as_deref().map(str::to_owned))
                    .raw(node.to_owned())
                    .build(),
            )));
        } else if let ConnectFailureReason::ClientOutdated = reason {
            error!("Client is outdated and was rejected by server.");
            self.core.event_bus.dispatch(Event::ClientOutdated(
                crate::types::events::ClientOutdated::builder()
                    .raw(node.to_owned())
                    .build(),
            ));
        } else {
            // Also the landing spot for a 402 whose `code`/`expire` is missing
            // or does not fit a `Duration`: WA Web errors out there instead of
            // reporting a zero-length ban, so the raw stanza is all we can
            // honestly hand over.
            warn!("Unknown connect failure: {}", StanzaSummary::from(node));
            self.core.event_bus.dispatch(Event::ConnectFailure(
                crate::types::events::ConnectFailure::builder()
                    .reason(reason)
                    .maybe_message(failure.message.as_deref().map(str::to_owned))
                    .raw(node.to_owned())
                    .build(),
            ));
        }
    }

    #[cfg(test)]
    pub(crate) async fn handle_iq(self: &Arc<Self>, node: &wacore_binary::NodeRef<'_>) -> bool {
        let shutdown = self.connection_shutdown_signal();
        self.handle_iq_scoped(node, &shutdown).await
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.conn.iq_in", level = "debug", skip_all)
    )]
    pub(crate) async fn handle_iq_scoped(
        self: &Arc<Self>,
        node: &wacore_binary::NodeRef<'_>,
        shutdown: &wacore::runtime::ShutdownSignal,
    ) -> bool {
        if shutdown.is_fired() {
            return true;
        }
        // Pong a server-initiated ping. The gate is shared with
        // `is_connection_critical`, which never offers one to an interceptor:
        // a claimed ping is a pong never sent, and the server drops the
        // connection for it.
        if is_ping_request(node) {
            debug!("Received ping, sending pong.");
            let mut parser = node.attrs();
            let from_jid = parser.jid("from");
            let id = parser.optional_string("id").map(|s| s.to_string());
            let pong = build_pong(from_jid.to_string(), id.as_deref());
            if let Err(e) = self.send_node(pong).await {
                warn!("Failed to send pong: {e:?}");
            }
            return true;
        }

        pair::handle_iq_scoped(self, node, shutdown).await
    }

    pub(crate) fn update_server_time_offset(&self, node: &wacore_binary::NodeRef<'_>) {
        self.unified_session
            .update_server_time_offset_at(node, self.runtime.wall_time_secs());
    }
}

#[cfg(test)]
mod tests {
    /// Compare this diagnostic on the exact base and head with identical flags.
    /// It constructs futures without polling them or opening a network session.
    #[tokio::test]
    #[ignore = "layout diagnostic: run on base and head with --ignored --nocapture"]
    async fn audit_connected_retention_future_layouts() {
        use std::mem::{size_of, size_of_val};
        let client = crate::test_utils::create_test_client().await;
        let shutdown = client.connection_shutdown_signal();
        let node = crate::test_utils::node_to_owned_ref(&NodeBuilder::new("iq").build());
        println!(
            "QueueBudgets: {} bytes",
            size_of::<crate::inbound_queue::QueueBudgets>()
        );
        println!(
            "read_messages_loop: {} bytes",
            size_of_val(&client.read_messages_loop())
        );
        println!(
            "read_messages_loop_inner: {} bytes",
            size_of_val(&client.read_messages_loop_inner())
        );
        println!(
            "process_node_scoped: {} bytes",
            size_of_val(&client.process_node_scoped(node.clone(), &shutdown, false))
        );
        println!(
            "dispatch_node_scoped: {} bytes",
            size_of_val(&client.dispatch_node_scoped(
                node,
                &shutdown,
                Some(StanzaTag::Iq),
                0,
                &mut None
            ))
        );
        let reader_client = client.clone();
        let reader = async move {
            let connection = reader_client.connect().await?;
            connection.read_until_disconnected().await;
            Ok::<(), ConnectError>(())
        };
        println!(
            "connected fixture reader task: {} bytes",
            size_of_val(&reader)
        );
        drop(reader);
        let primary = Jid::pn("12025550189");
        println!(
            "ensure_adv_account_identity: {} bytes",
            size_of_val(&client.ensure_adv_account_identity(&primary))
        );
        client.signal_shutdown_sync();
    }

    #[cfg(feature = "mobile-core")]
    use crate::test_utils::primary_startup_client;

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn primary_success_seeds_profile_but_cannot_be_ready_without_its_authoritative_key() {
        let client = primary_startup_client().await;
        let events = Arc::new(crate::test_utils::TestEventCollector::default());
        client.subscribe_handler(events.clone()).detach();
        client.set_connected_for_test(true);
        let success = NodeBuilder::new("success")
            .attr("display_name", "Synthetic primary")
            .attr("lid", "10000000001@lid")
            .build();
        client.handle_success(&success.as_node_ref()).await;
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        let device = client.persistence_manager.get_device_snapshot();
        assert_eq!(device.push_name, "Synthetic primary");
        assert_eq!(device.lid.as_ref().unwrap().user.as_str(), "10000000001");
        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_lid_mapping("10000000001")
                .await
                .unwrap()
                .unwrap()
                .phone_number,
            "15550000001"
        );
        assert!(
            !client.is_logged_in(),
            "unusable primary startup must end authentication"
        );
        assert!(client.auto_reconnect_enabled());
        assert!(client.connection_shutdown_signal().is_fired());
        assert!(
            events
                .events()
                .iter()
                .all(|event| !matches!(&**event, Event::Connected(_)))
        );
        client.notify_connection_shutdown();
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn primary_success_does_not_persist_an_unverified_server_identity() {
        let client = primary_startup_client().await;
        let transport = Arc::new(crate::transport::mock::StallingMockTransport::new());
        *client.transport.lock().await =
            Some(transport.clone() as Arc<dyn crate::transport::Transport>);
        client.set_connected_for_test(true);
        let success = NodeBuilder::new("success")
            .attr("display_name", "Unverified profile")
            .children([NodeBuilder::new("device-identity")
                .bytes(vec![0xff])
                .build()])
            .build();
        client.handle_success(&success.as_node_ref()).await;
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        let device = client.persistence_manager.get_device_snapshot();
        assert!(device.account.is_none());
        assert!(device.push_name.is_empty());
        assert!(!client.is_logged_in());
        assert!(!client.auto_reconnect_enabled());
        assert!(client.connection_shutdown_signal().is_fired());
        assert_eq!(transport.disconnects_started(), 1);
        assert_eq!(
            *client.protocol_terminal_reason.lock().unwrap(),
            Some(ProtocolTerminalReason::InvalidPrimaryIdentity)
        );
        client.notify_connection_shutdown();
    }

    #[cfg(feature = "mobile-core")]
    #[derive(Default)]
    struct PrimaryStartupCloseRecorder {
        closes: AtomicUsize,
    }

    #[cfg(feature = "mobile-core")]
    #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl crate::transport::Transport for PrimaryStartupCloseRecorder {
        async fn send(&self, _data: bytes::Bytes) -> Result<(), crate::transport::TransportError> {
            Ok(())
        }

        async fn disconnect(&self) {
            self.closes.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn primary_app_state_backend_failure_recycles_authenticated_socket() {
        let (mut backend, _dropped) = crate::store::release::tests::ProbeBackend::new();
        backend.backend = crate::test_utils::primary_test_backend();
        let fail = Arc::new(AtomicBool::new(false));
        backend.fail_before_method = Some(("get_latest_sync_key_id", fail.clone()));
        let (client, _) =
            crate::test_utils::create_primary_iq_test_client_with_backend(Arc::new(backend)).await;
        let transport = Arc::new(PrimaryStartupCloseRecorder::default());
        *client.transport.lock().await =
            Some(transport.clone() as Arc<dyn crate::transport::Transport>);
        struct ClearedStateObserver {
            client: std::sync::Weak<Client>,
            observed: AtomicBool,
        }
        impl wacore::types::events::EventHandler for ClearedStateObserver {
            fn handle_event(&self, event: Arc<Event>) {
                if matches!(&*event, Event::Disconnected(_)) {
                    let client = self.client.upgrade().unwrap();
                    assert!(!client.is_socket_connected());
                    assert!(!client.is_logged_in());
                    self.observed.store(true, Ordering::SeqCst);
                }
            }
        }
        let observer = Arc::new(ClearedStateObserver {
            client: Arc::downgrade(&client),
            observed: AtomicBool::new(false),
        });
        client.subscribe_handler(observer.clone()).detach();
        let events = Arc::new(crate::test_utils::TestEventCollector::default());
        client.subscribe_handler(events.clone()).detach();
        fail.store(true, Ordering::Relaxed);
        let success = NodeBuilder::new("success").build();
        client.handle_success(&success.as_node_ref()).await;

        tokio::time::timeout(Duration::from_secs(2), async {
            while transport.closes.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("failed bootstrap must close its authenticated transport");
        assert!(!client.is_logged_in());
        assert!(client.auto_reconnect_enabled());
        assert!(client.connection_shutdown_signal().is_fired());
        assert!(client.protocol_terminal_reason.lock().unwrap().is_none());
        assert_eq!(transport.closes.load(Ordering::SeqCst), 1);
        let reason = tokio::time::timeout(
            Duration::from_secs(2),
            client.connection_for_test().read_until_disconnected(),
        )
        .await
        .expect("driver must complete normal cleanup after bootstrap failure");
        assert_eq!(
            reason,
            Some(DisconnectReason::PrimaryAppStateInitializationFailed)
        );
        assert!(observer.observed.load(Ordering::SeqCst));
        assert!(client.auto_reconnect_enabled());
        let observed = events.events();
        assert!(observed.iter().any(|event| matches!(
            &**event,
            Event::Disconnected(disconnected)
                if disconnected.reason == DisconnectReason::PrimaryAppStateInitializationFailed
        )));
        assert!(
            !observed
                .iter()
                .any(|event| matches!(&**event, Event::Connected(_)))
        );
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn retired_primary_app_state_failure_cannot_affect_replacement() {
        let client = primary_startup_client().await;
        let events = Arc::new(crate::test_utils::TestEventCollector::default());
        client.subscribe_handler(events.clone()).detach();
        let transport = Arc::new(PrimaryStartupCloseRecorder::default());
        *client.transport.lock().await =
            Some(transport.clone() as Arc<dyn crate::transport::Transport>);
        client.set_connected_for_test(true);
        let generation = client.connection_generation.load(Ordering::SeqCst);
        let capture = client.transport.lock().await;
        let mut failure = Box::pin(client.fail_primary_app_state_startup(generation));
        assert!(futures::poll!(failure.as_mut()).is_pending());
        // Retirement uses the same lifecycle lock as the helper's transition.
        client.set_generation_for_test(generation + 1, Ordering::SeqCst);
        let shutdown = client.connection_shutdown_signal();
        let reconnect = client.auto_reconnect_enabled();
        drop(capture);
        failure.await;
        assert!(!shutdown.is_fired());
        assert!(client.is_socket_connected());
        assert_eq!(client.auto_reconnect_enabled(), reconnect);
        assert!(client.protocol_terminal_reason.lock().unwrap().is_none());
        assert_eq!(transport.closes.load(Ordering::SeqCst), 0);
        assert!(events.events().is_empty());
        assert_eq!(
            client.session_state.status.load(Ordering::Relaxed)
                & SessionState::PRIMARY_APP_STATE_FAILURE,
            0
        );
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn expected_disconnect_suppresses_primary_app_state_failure_event() {
        let client = primary_startup_client().await;
        let events = Arc::new(crate::test_utils::TestEventCollector::default());
        client.subscribe_handler(events.clone()).detach();
        let generation = client.connection_generation.load(Ordering::SeqCst);
        client.fail_primary_app_state_startup(generation).await;
        client.expect_session_disconnect();
        let reason = client.connection_for_test().read_until_disconnected().await;
        assert_eq!(reason, None);
        assert!(
            !events
                .events()
                .iter()
                .any(|event| matches!(&**event, Event::Disconnected(_)))
        );
        assert_eq!(
            client.session_state.status.load(Ordering::Relaxed)
                & SessionState::PRIMARY_APP_STATE_FAILURE,
            0
        );
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn primary_app_state_outcome_is_cleared_by_generation_retirement() {
        let client = primary_startup_client().await;
        let generation = client.connection_generation.load(Ordering::SeqCst);
        client.fail_primary_app_state_startup(generation).await;
        assert_ne!(
            client.session_state.status.load(Ordering::Relaxed)
                & SessionState::PRIMARY_APP_STATE_FAILURE,
            0
        );
        client.advance_session_generation();
        assert_eq!(
            client.session_state.status.load(Ordering::Relaxed)
                & SessionState::PRIMARY_APP_STATE_FAILURE,
            0
        );
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn retired_primary_identity_failure_cannot_close_a_replacement() {
        let client = primary_startup_client().await;
        let transport = Arc::new(crate::transport::mock::StallingMockTransport::new());
        *client.transport.lock().await =
            Some(transport.clone() as Arc<dyn crate::transport::Transport>);
        client.set_generation_for_test(2, Ordering::Release);
        let shutdown = client.connection_shutdown_signal();
        let reconnect = client.auto_reconnect_enabled();
        client.reject_primary_identity(1).await;
        assert!(!shutdown.is_fired());
        assert_eq!(client.auto_reconnect_enabled(), reconnect);
        assert_eq!(transport.disconnects_started(), 0);
        assert!(client.protocol_terminal_reason.lock().unwrap().is_none());
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn primary_identity_failure_waiting_for_transport_cannot_stop_a_retired_session() {
        #[derive(Default)]
        struct RecordingCloseTransport {
            closes: AtomicUsize,
        }

        #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
        #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
        impl crate::transport::Transport for RecordingCloseTransport {
            async fn send(
                &self,
                _data: bytes::Bytes,
            ) -> Result<(), crate::transport::TransportError> {
                Ok(())
            }

            async fn disconnect(&self) {
                self.closes.fetch_add(1, Ordering::SeqCst);
            }
        }

        let client = primary_startup_client().await;
        // The slot lock below creates the intended await gap. Stalling close
        // would instead require advancing this primary fixture's VirtualClock.
        let old = Arc::new(RecordingCloseTransport::default());
        *client.transport.lock().await = Some(old.clone() as Arc<dyn crate::transport::Transport>);
        client.set_connected_for_test(true);
        let generation = client.connection_generation.load(Ordering::SeqCst);
        let reconnect = client.auto_reconnect_enabled();
        let capture = client.transport.lock().await;
        let mut rejection = Box::pin(client.reject_primary_identity(generation));
        assert!(futures::poll!(rejection.as_mut()).is_pending());

        let cleanup_client = Arc::clone(&client);
        let cleanup = tokio::spawn(async move { cleanup_client.cleanup_connection_state().await });
        tokio::time::timeout(Duration::from_secs(2), async {
            while client.connection_generation.load(Ordering::SeqCst) == generation {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("cleanup must retire the generation while transport capture is blocked");

        drop(capture);
        tokio::time::timeout(Duration::from_secs(2), rejection)
            .await
            .expect("retired rejection must finish once transport capture is released");
        assert_eq!(client.auto_reconnect_enabled(), reconnect);
        assert!(client.protocol_terminal_reason.lock().unwrap().is_none());
        tokio::time::timeout(Duration::from_secs(2), cleanup)
            .await
            .expect("immediate transport cleanup must finish")
            .unwrap();
        assert_eq!(old.closes.load(Ordering::SeqCst), 1);

        let replacement = Arc::new(crate::transport::mock::StallingMockTransport::new());
        *client.transport.lock().await =
            Some(replacement.clone() as Arc<dyn crate::transport::Transport>);
        client.reset_connection_shutdown();
        client.set_connected_for_test(true);
        assert_eq!(replacement.disconnects_started(), 0);
        assert!(!client.connection_shutdown_signal().is_fired());
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn primary_startup_honors_the_selected_snapshot_bootstrap_policy() {
        use crate::MobileAppStatePolicy::{AuthoritativeZapo, SnapshotCompatible};

        for policy in [AuthoritativeZapo, SnapshotCompatible] {
            let (client, transport) =
                crate::test_utils::create_primary_iq_test_client_with_app_state_policy(
                    crate::test_utils::primary_test_backend(),
                    Some(policy),
                )
                .await;
            let mut fingerprint = waproto::whatsapp::message::AppStateSyncKeyFingerprint::default();
            fingerprint.raw_id = Some(7);
            fingerprint.current_index = Some(0);
            fingerprint.device_indexes = vec![0];
            client
                .persistence_manager
                .backend()
                .set_sync_key(
                    &crate::AppStateKeyId::from_vec(vec![0, 0, 0, 0, 0, 1]),
                    crate::store::traits::AppStateSyncKey {
                        key_data: crate::AppStateKeyData::from_vec(vec![7; 32]),
                        fingerprint: crate::AppStateKeyFingerprint::from_vec(
                            waproto::codec::app_state_sync_key_fingerprint_to_vec(&fingerprint),
                        ),
                        timestamp: 1000,
                    },
                )
                .await
                .unwrap();
            client
                .persistence_manager
                .process_command(DeviceCommand::SetPushName("Synthetic primary".into()))
                .await;
            let events = Arc::new(crate::test_utils::TestEventCollector::default());
            client.subscribe_handler(events.clone()).detach();
            client.invalidate_session_authentication();
            client.set_connected_for_test(true);
            client.offline_sync_completed.store(true, Ordering::Relaxed);
            client
                .needs_initial_full_sync
                .settle(client.connection_generation.load(Ordering::SeqCst), true);
            assert!(
                !client
                    .initial_app_state_keys_received
                    .load(Ordering::Acquire)
            );
            let success = NodeBuilder::new("success").build();
            client.handle_success(&success.as_node_ref()).await;

            let sent_snapshot_request = tokio::time::timeout(Duration::from_secs(5), async {
                let mut handled = 0;
                loop {
                    let frames =
                        crate::test_utils::decrypt_wire_frames(&transport.sent(), &[0; 32]);
                    for frame in &frames[handled..] {
                        let unpacked = wacore_binary::util::unpack(frame).unwrap();
                        let owned =
                            wacore_binary::OwnedNodeRef::new(unpacked.into_owned()).unwrap();
                        let node = owned.get();
                        if node.tag.as_ref() != StanzaTag::Iq.as_str() {
                            continue;
                        }
                        if node.attrs().optional_string("xmlns").as_deref()
                            == Some("w:sync:app:state")
                        {
                            return true;
                        }
                        if let Some(id) = node.attrs().optional_string("id") {
                            let id = id.to_string();
                            if client.response_waiters_guard().contains_key(&id) {
                                let response = NodeBuilder::new("iq")
                                    .attr("from", "s.whatsapp.net")
                                    .attr("type", "result")
                                    .attr("id", id.as_str())
                                    .build();
                                crate::test_utils::answer_iq(&client, &id, &response).await;
                            }
                        }
                    }
                    handled = frames.len();
                    if events
                        .events()
                        .iter()
                        .any(|event| matches!(&**event, Event::Connected(_)))
                    {
                        return false;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("startup must reach bootstrap or readiness");
            assert_eq!(sent_snapshot_request, policy == SnapshotCompatible);
            assert!(
                client
                    .initial_app_state_keys_received
                    .load(Ordering::Acquire)
            );
            client.notify_connection_shutdown();
        }
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn primary_with_a_durable_key_becomes_ready_without_companion_bootstrap() {
        let client = primary_startup_client().await;
        let key_id = crate::AppStateKeyId::from_vec(vec![0, 0, 0, 0, 0, 1]);
        let mut fingerprint = waproto::whatsapp::message::AppStateSyncKeyFingerprint::default();
        fingerprint.raw_id = Some(7);
        fingerprint.current_index = Some(0);
        fingerprint.device_indexes = vec![0];
        client
            .persistence_manager
            .backend()
            .set_sync_key(
                &key_id,
                crate::store::traits::AppStateSyncKey {
                    key_data: crate::AppStateKeyData::from_vec(vec![7; 32]),
                    fingerprint: crate::AppStateKeyFingerprint::from_vec(
                        waproto::codec::app_state_sync_key_fingerprint_to_vec(&fingerprint),
                    ),
                    timestamp: 1000,
                },
            )
            .await
            .unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetPushName("New local profile".into()))
            .await;
        let events = Arc::new(crate::test_utils::TestEventCollector::default());
        client.subscribe_handler(events.clone()).detach();
        client.set_connected_for_test(true);
        client
            .needs_initial_full_sync
            .settle(client.connection_generation.load(Ordering::SeqCst), true);
        // The transport intentionally has no peer: a companion bootstrap would
        // block on its app-state request/key-share. A primary already owns its
        // durable key and must publish readiness after its offline drain.
        client.offline_sync_completed.store(true, Ordering::Relaxed);
        let success = NodeBuilder::new("success")
            .attr("display_name", "Older server profile")
            .build();
        client.handle_success(&success.as_node_ref()).await;
        for _ in 0..200 {
            if events
                .events()
                .iter()
                .any(|event| matches!(&**event, Event::Connected(_)))
            {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            events
                .events()
                .iter()
                .any(|event| matches!(&**event, Event::Connected(_)))
        );
        assert_eq!(
            client.persistence_manager.get_device_snapshot().push_name,
            "New local profile",
            "a stale success observation must not overwrite local intent"
        );
        client.notify_connection_shutdown();
    }

    #[tokio::test]
    async fn an_ack_capacity_retry_releases_its_source_and_keeps_its_original_scope() {
        use crate::test_utils::{create_iq_test_client, node_to_owned_ref};
        use wacore_binary::builder::NodeBuilder;
        let (client, _transport) = create_iq_test_client().await;
        let (tx, rx) = async_channel::bounded(1);
        assert!(client.inbound_queues().ack_queue().set(tx).is_ok());
        let receipt = || {
            node_to_owned_ref(
                &NodeBuilder::new("receipt")
                    .attr("from", "120363000000042@g.us")
                    .attr("id", "retry")
                    .bytes(vec![42; 128 * 1024])
                    .build(),
            )
        };
        let shutdown = client.connection_shutdown_signal();
        client.maybe_deferred_ack(receipt(), &shutdown, None).await;
        let node = receipt();
        let weak = Arc::downgrade(&node);
        let mut retry = Box::pin(client.maybe_deferred_ack(node, &shutdown, None));
        assert!(futures::poll!(&mut retry).is_pending());
        assert!(
            weak.upgrade().is_none(),
            "a capacity yield must not retain the payload"
        );
        client.reset_connection_shutdown();
        drop(rx.try_recv().unwrap());
        retry.await;
        assert!(rx.is_empty());
        assert_eq!(client.inbound_queues().ack.available(), 256 * 1024);
        assert!(!client.inbound_queues().draining.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn a_ready_ack_worker_can_drain_a_non_yielding_offline_burst() {
        ready_ack_backlog(false).await;
    }

    #[tokio::test]
    async fn reader_scheduled_ack_batches_progress_without_reconnecting() {
        ready_ack_backlog(true).await;
    }

    async fn ready_ack_backlog(reader_yields: bool) {
        use crate::test_utils::{create_iq_test_client, node_to_owned_ref};
        use wacore_binary::builder::NodeBuilder;
        let (client, transport) = create_iq_test_client().await;
        let shutdown = client.connection_shutdown_signal();
        let count = if reader_yields { 600 } else { 512 };
        for id in 0..count {
            let receipt = node_to_owned_ref(
                &NodeBuilder::new("receipt")
                    .attr("from", "120363000000042@g.us")
                    .attr("id", id.to_string())
                    .build(),
            );
            client.maybe_deferred_ack(receipt, &shutdown, None).await;
            assert!(
                !client.inbound_queues().draining.load(Ordering::Acquire),
                "healthy burst overloaded at {id}"
            );
            if reader_yields
                && ((id + 1) as u32).is_multiple_of(client.runtime.yield_frequency())
                && let Some(turn) = client.runtime.yield_now()
            {
                turn.await;
            }
        }
        client
            .outbound_flush
            .flush(&*client.runtime, Duration::from_secs(5))
            .await;
        let frames = transport.sent();
        assert_eq!(frames.len(), count);
        for (id, plaintext) in crate::test_utils::decrypt_wire_frames(&frames, &[0; 32])
            .into_iter()
            .enumerate()
        {
            let unpacked = wacore_binary::util::unpack(&plaintext).unwrap();
            let ack = wacore_binary::OwnedNodeRef::new(unpacked.into_owned()).unwrap();
            assert_eq!(ack.tag(), "ack");
            assert_eq!(
                ack.attrs().optional_string("id").as_deref(),
                Some(id.to_string().as_str())
            );
        }
        assert!(!shutdown.is_fired());
        assert_eq!(client.inbound_queues().ack.available(), 256 * 1024);
    }

    #[tokio::test]
    async fn deferred_ack_admission_rejects_the_dispatchers_retired_scope() {
        use crate::test_utils::{create_iq_test_client, node_to_owned_ref};
        use wacore_binary::builder::NodeBuilder;
        let (client, _transport) = create_iq_test_client().await;
        let (tx, rx) = async_channel::bounded(1);
        assert!(client.inbound_queues().ack_queue().set(tx).is_ok());
        let old = client.connection_shutdown_signal();
        client.reset_connection_shutdown();
        let receipt = node_to_owned_ref(
            &NodeBuilder::new("receipt")
                .attr("from", "120363000000042@g.us")
                .attr("id", "old-ack")
                .build(),
        );
        client.maybe_deferred_ack(receipt, &old, None).await;
        assert!(rx.is_empty());
        assert!(!client.inbound_queues().draining.load(Ordering::Acquire));
        assert!(client.outbound_flush.try_track().is_some());
        assert_eq!(client.inbound_queues().ack.available(), 256 * 1024);
    }

    #[tokio::test]
    async fn configured_ack_limit_sizes_the_worker_channel() {
        let client = crate::test_utils::create_test_client().await;
        let queues = crate::inbound_queue::QueueBudgets::with_ack_limits(
            crate::inbound_queue::AckQueueLimits {
                items: 4096,
                bytes: 1024 * 1024,
            },
        );
        assert!(client.inbound_queues.set(Box::new(queues)).is_ok());
        let tx = client.start_transport_ack_worker();
        assert_eq!(tx.capacity(), Some(4096));
        tx.close();
    }

    #[tokio::test]
    async fn production_ack_worker_has_a_bounded_channel() {
        let client = crate::test_utils::create_test_client().await;
        let largest = crate::test_alloc::min_max_block(usize::MAX, || {
            let tx = client.start_transport_ack_worker();
            assert_eq!(tx.capacity(), Some(offline_resume::MAX_PULL_WINDOW));
            tx.close();
        });
        // Inline ACK slots reserve 14 KiB on a 64-bit host even when empty.
        assert!(
            largest <= 12 * 1024,
            "idle ACK worker requested {largest} bytes"
        );
    }

    #[tokio::test]
    async fn stale_ack_burst_cannot_use_a_replacement_connection_scope() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let old = client.connection_shutdown_signal();
        client.notify_connection_shutdown();
        client.reset_connection_shutdown();
        let before = transport.sent().len();
        let mut frames = vec![bytes::Bytes::from_static(b"stale")];
        let mut results = Vec::new();
        assert!(matches!(
            client
                .send_raw_bytes_burst_scoped(&mut frames, &mut results, Some(&old))
                .await,
            Err(ClientError::NotConnected)
        ));
        assert!(frames.is_empty());
        assert!(results.is_empty());
        assert_eq!(transport.sent().len(), before);
    }

    #[tokio::test(start_paused = true)]
    async fn deferred_ack_queue_keeps_only_compact_records_and_overload_is_nonblocking() {
        use crate::test_utils::{create_iq_test_client, node_to_owned_ref};
        use wacore_binary::builder::NodeBuilder;
        let (client, _transport) = create_iq_test_client().await;
        let (tx, rx) = async_channel::bounded(1);
        assert!(client.inbound_queues().ack_queue().set(tx).is_ok());
        let receipt = || {
            node_to_owned_ref(
                &NodeBuilder::new("receipt")
                    .attr("from", "120363000000042@g.us")
                    .attr("id", "ack-source")
                    .bytes(vec![42; 128 * 1024])
                    .build(),
            )
        };
        let node = receipt();
        let weak = Arc::downgrade(&node);
        client
            .maybe_deferred_ack(node, &client.connection_shutdown_signal(), None)
            .await;
        assert!(
            weak.upgrade().is_none(),
            "ACK admission must release the payload node"
        );
        assert_eq!(rx.len(), 1);
        client
            .maybe_deferred_ack(receipt(), &client.connection_shutdown_signal(), None)
            .await;
        assert!(client.inbound_queues().draining.load(Ordering::Acquire));
        assert_eq!(rx.len(), 1);
        let ack = rx.try_recv().unwrap();
        assert!(ack.bytes.len() < 256);
        let decoded = wacore_binary::util::unpack(&ack.bytes).unwrap();
        let ack_node = wacore_binary::OwnedNodeRef::new(decoded.into_owned()).unwrap();
        assert_eq!(ack_node.tag(), "ack");
        assert!(ack_node.content_bytes().is_none());
        drop(ack);
        assert_eq!(client.inbound_queues().ack.available(), 256 * 1024);
    }

    #[tokio::test(start_paused = true)]
    async fn delayed_pair_device_handler_cannot_adopt_a_replacement_connection() {
        use crate::test_utils::{TestEventCollector, create_iq_test_client, node_to_owned_ref};
        use wacore_binary::builder::NodeBuilder;
        let (client, _transport) = create_iq_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();
        let node = NodeBuilder::new("iq")
            .attrs([
                ("from", "s.whatsapp.net"),
                ("type", "set"),
                ("id", "old-pair"),
            ])
            .children([NodeBuilder::new("pair-device")
                .children([NodeBuilder::new("ref").bytes(b"2@old-ref".to_vec()).build()])
                .build()])
            .build();
        let pending =
            client.process_decrypted_node(Arc::try_unwrap(node_to_owned_ref(&node)).unwrap());
        client.notify_connection_shutdown();
        client.reset_connection_shutdown();
        pending.await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert!(
            collector
                .events()
                .iter()
                .all(|e| !matches!(&**e, Event::PairingQrCode(_)))
        );
        assert!(!client.shutdown_signal().is_fired());
    }

    #[tokio::test]
    async fn group_reject_completion_signals_only_confirmed_rollback() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        let group: Jid = "120363000000000042@g.us".parse().unwrap();
        let member: Jid = "5511000000010@s.whatsapp.net".parse().unwrap();
        let unrelated: Jid = "5511000000011@s.whatsapp.net".parse().unwrap();

        async fn seeded_client(probe: ProbeBackend, group: &Jid, devices: &[Jid]) -> Arc<Client> {
            let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
            client
                .set_sender_key_status_for_devices(&group.to_string(), devices, true, true)
                .await
                .unwrap();
            client
        }

        async fn member_row(client: &Arc<Client>, group: &Jid, device: &Jid) -> Option<bool> {
            let rows = client
                .persistence_manager
                .get_sender_key_devices(&group.to_string())
                .await
                .unwrap();
            crate::sender_key_device_cache::SenderKeyDeviceMap::from_db_rows(&rows)
                .device_has_key(&device.user, device.device)
        }

        // Generation mismatch: no rollback work runs, so no success.
        {
            let (probe, _dropped) = ProbeBackend::new();
            let client = seeded_client(probe, &group, std::slice::from_ref(&member)).await;
            let generation = client.connection_generation.load(Ordering::Acquire);
            let (tx, rx) = futures::channel::oneshot::channel::<()>();
            client.spawn_group_send_rejected(
                group.clone(),
                vec![member.clone()],
                generation + 1,
                None,
                Some(tx),
                None,
            );
            let signaled = tokio::time::timeout(Duration::from_secs(5), rx).await;
            assert!(
                matches!(signaled, Ok(Err(_))),
                "stale generation must not signal confirmed rollback: {signaled:?}"
            );
            assert_eq!(member_row(&client, &group, &member).await, Some(true));
        }

        // Uncertain record whose rollback reread fails again: candidates
        // are neutralized to cold under the guard and eviction confirms,
        // so success is signaled despite the unavailable read.
        {
            let (mut probe, _dropped) = ProbeBackend::new();
            let reread_toggle = Arc::new(AtomicBool::new(false));
            probe.fail_before_method = Some(("get_sender_key_devices", reread_toggle.clone()));
            let client = seeded_client(probe, &group, &[member.clone(), unrelated.clone()]).await;
            let record: crate::send::MarkedDevicesRecord = Arc::new(std::sync::Mutex::new(Some(
                crate::send::MarkedDevicesState::Uncertain(vec![member.clone()]),
            )));
            reread_toggle.store(true, Ordering::Relaxed);
            let generation = client.connection_generation.load(Ordering::Acquire);
            let (tx, rx) = futures::channel::oneshot::channel::<()>();
            client.spawn_group_send_rejected(
                group.clone(),
                Vec::new(),
                generation,
                Some(record),
                Some(tx),
                None,
            );
            let signaled = tokio::time::timeout(Duration::from_secs(5), rx).await;
            assert!(
                matches!(signaled, Ok(Ok(()))),
                "neutralized candidates plus confirmed eviction signal success: {signaled:?}"
            );
            reread_toggle.store(false, Ordering::Relaxed);
            assert_eq!(member_row(&client, &group, &member).await, Some(false));
            assert_eq!(
                member_row(&client, &group, &unrelated).await,
                Some(true),
                "unrelated warm rows survive"
            );
        }

        // Uncertain record, reread fails again, and the cold write
        // itself fails: candidates land cold from the committed write
        // and unrelated rows survive, but nothing signals success
        // while the cleanup pends. A later confirmed retry of the
        // pending cold write settles it and signals.
        {
            let (mut probe, _dropped) = ProbeBackend::new();
            let set_toggle = Arc::new(AtomicBool::new(false));
            let reread_toggle = Arc::new(AtomicBool::new(false));
            probe.fail_after_method = Some("set_sender_key_status");
            probe.fail_after_enabled = Some(set_toggle.clone());
            probe.fail_before_method = Some(("delete_sender_key", Arc::new(AtomicBool::new(true))));
            probe.fail_before_method_2 = Some(("get_sender_key_devices", reread_toggle.clone()));
            let client = seeded_client(probe, &group, &[member.clone(), unrelated.clone()]).await;
            let record: crate::send::MarkedDevicesRecord = Arc::new(std::sync::Mutex::new(Some(
                crate::send::MarkedDevicesState::Uncertain(vec![member.clone()]),
            )));
            set_toggle.store(true, Ordering::Relaxed);
            reread_toggle.store(true, Ordering::Relaxed);
            let generation = client.connection_generation.load(Ordering::Acquire);
            let (tx, mut rx) = futures::channel::oneshot::channel::<()>();
            client.spawn_group_send_rejected(
                group.clone(),
                Vec::new(),
                generation,
                Some(record),
                Some(tx),
                None,
            );
            let deadline = wacore::time::Instant::now() + Duration::from_secs(5);
            while client
                .pending_sender_key_cold(&group.to_string())
                .is_empty()
            {
                assert!(
                    wacore::time::Instant::now() < deadline,
                    "the failed cold write must pend"
                );
                tokio::task::yield_now().await;
            }
            assert!(
                futures::poll!(&mut rx).is_pending(),
                "a failed cold write pends instead of signaling confirmed rollback"
            );
            set_toggle.store(false, Ordering::Relaxed);
            reread_toggle.store(false, Ordering::Relaxed);
            client
                .retry_pending_sender_key_cold(&group, &group.to_string(), None)
                .await
                .expect("pending retry must run after recovery");
            let signaled = tokio::time::timeout(Duration::from_secs(5), rx).await;
            assert!(
                matches!(signaled, Ok(Ok(()))),
                "confirmed pending cleanup signals success: {signaled:?}"
            );
            assert_eq!(member_row(&client, &group, &member).await, Some(false));
            assert_eq!(
                member_row(&client, &group, &unrelated).await,
                Some(true),
                "unrelated warm rows survive the failed cold write"
            );
        }

        // Ordinary path: the cold write fails after committing and the
        // wholesale reset also fails. No success may be signaled.
        {
            let (mut probe, _dropped) = ProbeBackend::new();
            let set_toggle = Arc::new(AtomicBool::new(false));
            probe.fail_after_method = Some("set_sender_key_status");
            probe.fail_after_enabled = Some(set_toggle.clone());
            probe.fail_before_method =
                Some(("clear_sender_key_devices", Arc::new(AtomicBool::new(true))));
            let client = seeded_client(probe, &group, &[member.clone(), unrelated.clone()]).await;
            set_toggle.store(true, Ordering::Relaxed);
            let generation = client.connection_generation.load(Ordering::Acquire);
            let (tx, rx) = futures::channel::oneshot::channel::<()>();
            client.spawn_group_send_rejected(
                group.clone(),
                vec![member.clone()],
                generation,
                None,
                Some(tx),
                None,
            );
            let signaled = tokio::time::timeout(Duration::from_secs(5), rx).await;
            assert!(
                matches!(signaled, Ok(Err(_))),
                "failed cold write plus failed reset must not signal success: {signaled:?}"
            );
        }

        // Failed cache eviction: the un-mark lands, but the stale
        // routing snapshot staying cached means rollback is not
        // confirmed, so no success is signaled. Once eviction works
        // again, the same rollback confirms.
        {
            use std::sync::Mutex as StdMutex;
            use std::sync::atomic::{AtomicBool, Ordering};

            struct ToggleStore {
                entries: StdMutex<HashMap<(String, String), Vec<u8>>>,
                fail_delete: Arc<AtomicBool>,
            }
            #[async_trait::async_trait]
            impl crate::cache_store::CacheStore for ToggleStore {
                async fn get(
                    &self,
                    namespace: &str,
                    key: &str,
                ) -> crate::cache_store::CacheResult<Option<Vec<u8>>> {
                    Ok(self
                        .entries
                        .lock()
                        .unwrap()
                        .get(&(namespace.to_owned(), key.to_owned()))
                        .cloned())
                }
                async fn set(
                    &self,
                    namespace: &str,
                    key: &str,
                    value: &[u8],
                    _ttl: Option<Duration>,
                ) -> crate::cache_store::CacheResult<()> {
                    self.entries
                        .lock()
                        .unwrap()
                        .insert((namespace.to_owned(), key.to_owned()), value.to_vec());
                    Ok(())
                }
                async fn delete(
                    &self,
                    namespace: &str,
                    key: &str,
                ) -> crate::cache_store::CacheResult<()> {
                    if self.fail_delete.load(Ordering::Relaxed) {
                        return Err(wacore::store::cache::CacheError::new(
                            std::io::Error::other("synthetic cache delete failure"),
                        ));
                    }
                    self.entries
                        .lock()
                        .unwrap()
                        .remove(&(namespace.to_owned(), key.to_owned()));
                    Ok(())
                }
                async fn clear(&self, namespace: &str) -> crate::cache_store::CacheResult<()> {
                    self.entries
                        .lock()
                        .unwrap()
                        .retain(|(ns, _), _| ns != namespace);
                    Ok(())
                }
            }

            let fail_delete = Arc::new(AtomicBool::new(false));
            let store = ToggleStore {
                entries: StdMutex::new(HashMap::new()),
                fail_delete: Arc::clone(&fail_delete),
            };
            let config = CacheConfig {
                cache_stores: crate::cache_config::CacheStores {
                    group_cache: Some(Arc::new(store)),
                    ..Default::default()
                },
                ..Default::default()
            };
            let client = crate::test_utils::create_test_client_with_config(
                "group_reject_eviction",
                Arc::new(MockHttpClient),
                config,
            )
            .await;
            client
                .set_sender_key_status_for_devices(
                    &group.to_string(),
                    std::slice::from_ref(&member),
                    true,
                    true,
                )
                .await
                .unwrap();
            client
                .get_group_cache()
                .insert(
                    group.clone(),
                    Arc::new(GroupRoutingInfo::new(
                        vec![member.clone()],
                        wacore::types::message::AddressingMode::Pn,
                    )),
                )
                .await;
            let generation = client.connection_generation.load(Ordering::Acquire);

            fail_delete.store(true, Ordering::Relaxed);
            let record: crate::send::MarkedDevicesRecord = Arc::new(std::sync::Mutex::new(Some(
                crate::send::MarkedDevicesState::Marked(vec![member.clone()]),
            )));
            let (tx, rx) = futures::channel::oneshot::channel::<()>();
            client.spawn_group_send_rejected(
                group.clone(),
                Vec::new(),
                generation,
                Some(record),
                Some(tx),
                None,
            );
            let signaled = tokio::time::timeout(Duration::from_secs(5), rx).await;
            assert!(
                matches!(signaled, Ok(Err(_))),
                "failed cache eviction must not signal confirmed rollback: {signaled:?}"
            );
            assert_eq!(member_row(&client, &group, &member).await, Some(false));
            assert!(
                client.get_group_cache().get(&group).await.is_some(),
                "the stale cache entry survives the failed eviction"
            );

            fail_delete.store(false, Ordering::Relaxed);
            let record: crate::send::MarkedDevicesRecord = Arc::new(std::sync::Mutex::new(Some(
                crate::send::MarkedDevicesState::Marked(vec![member.clone()]),
            )));
            let (tx, rx) = futures::channel::oneshot::channel::<()>();
            client.spawn_group_send_rejected(
                group.clone(),
                Vec::new(),
                generation,
                Some(record),
                Some(tx),
                None,
            );
            let signaled = tokio::time::timeout(Duration::from_secs(5), rx).await;
            assert!(
                matches!(signaled, Ok(Ok(()))),
                "successful eviction confirms the rollback: {signaled:?}"
            );
            assert!(client.get_group_cache().get(&group).await.is_none());
        }

        // Generation rotates while the rollback is parked in the
        // invalidation readback. The stale completion must not newly
        // initiate a cold write or reset against successor state.
        for marked in [true, false] {
            let (mut probe, _dropped) = ProbeBackend::new();
            let (unpark, parked) = async_channel::bounded(1);
            let (entered, entry) = async_channel::bounded(1);
            probe.gate_method = "after:get_group_metadata";
            probe.gate_once = true;
            probe.gate = Some(parked);
            probe.entered = Some(entered);
            let client = seeded_client(probe, &group, std::slice::from_ref(&member)).await;
            let generation = client.connection_generation.load(Ordering::Acquire);
            let record = marked.then(|| {
                Arc::new(std::sync::Mutex::new(Some(
                    crate::send::MarkedDevicesState::Marked(vec![member.clone()]),
                )))
            });
            let devices = if marked {
                Vec::new()
            } else {
                vec![member.clone()]
            };
            let (tx, rx) = futures::channel::oneshot::channel::<()>();
            client.spawn_group_send_rejected(
                group.clone(),
                devices,
                generation,
                record,
                Some(tx),
                None,
            );
            tokio::time::timeout(Duration::from_secs(5), entry.recv())
                .await
                .expect("rollback must park in the readback gate")
                .expect("entered channel must survive");
            client.set_generation_for_test(generation + 1, Ordering::Release);
            assert_eq!(
                member_row(&client, &group, &member).await,
                Some(true),
                "no write initiated while parked"
            );
            unpark.send(()).await.expect("gate receiver must live");
            let signaled = tokio::time::timeout(Duration::from_secs(5), rx).await;
            assert!(
                matches!(signaled, Ok(Err(_))),
                "stale completion after rotation must not signal success: {signaled:?}"
            );
            assert_eq!(
                member_row(&client, &group, &member).await,
                Some(true),
                "stale completion must not initiate a cold write or reset"
            );
        }

        // Ordinary rejects carry no completion sender, so they take
        // the plain invalidation path and never pay for a readback.
        {
            let (mut probe, _dropped) = ProbeBackend::new();
            let (entered, entry) = async_channel::bounded(1);
            probe.gate_method = "get_group_metadata";
            probe.gate_once = true;
            probe.entered = Some(entered);
            let client = seeded_client(probe, &group, std::slice::from_ref(&member)).await;
            let generation = client.connection_generation.load(Ordering::Acquire);
            client.spawn_group_send_rejected(
                group.clone(),
                vec![member.clone()],
                generation,
                None,
                None,
                None,
            );
            let deadline = wacore::time::Instant::now() + Duration::from_secs(5);
            while member_row(&client, &group, &member).await != Some(false) {
                assert!(
                    wacore::time::Instant::now() < deadline,
                    "ordinary rollback must un-mark without a readback"
                );
                tokio::task::yield_now().await;
            }
            assert!(
                matches!(entry.try_recv(), Err(async_channel::TryRecvError::Empty)),
                "ordinary rollback must not enter the verified readback"
            );
        }

        // Generation rotates while the cold write is parked after
        // committing. The admitted write stands, but the stale
        // completion must not signal or start a reset afterwards, and
        // a failed write must not register pending cleanup for the
        // successor generation either.
        for (marked, fail_write) in [(true, false), (true, true), (false, true)] {
            let (mut probe, _dropped) = ProbeBackend::new();
            let set_toggle = Arc::new(AtomicBool::new(false));
            let (unpark, parked) = async_channel::bounded(1);
            let (entered, entry) = async_channel::bounded(1);
            probe.gate_method = "after:set_sender_key_status";
            probe.gate_once = true;
            probe.gate = Some(parked);
            probe.entered = Some(entered);
            let gate_toggle = Arc::new(AtomicBool::new(false));
            probe.gate_enabled = Some(gate_toggle.clone());
            if fail_write {
                probe.fail_after_method = Some("set_sender_key_status");
                probe.fail_after_enabled = Some(set_toggle.clone());
            }
            let client = seeded_client(probe, &group, &[member.clone(), unrelated.clone()]).await;
            gate_toggle.store(true, Ordering::Relaxed);
            set_toggle.store(true, Ordering::Relaxed);
            let generation = client.connection_generation.load(Ordering::Acquire);
            let record = marked.then(|| {
                Arc::new(std::sync::Mutex::new(Some(
                    crate::send::MarkedDevicesState::Marked(vec![member.clone()]),
                )))
            });
            let devices = if marked {
                Vec::new()
            } else {
                vec![member.clone()]
            };
            let (tx, rx) = futures::channel::oneshot::channel::<()>();
            client.spawn_group_send_rejected(
                group.clone(),
                devices,
                generation,
                record,
                Some(tx),
                None,
            );
            tokio::time::timeout(Duration::from_secs(5), entry.recv())
                .await
                .expect("cold write must park at the gate")
                .expect("entered channel must survive");
            assert_eq!(
                member_row(&client, &group, &member).await,
                Some(false),
                "the admitted cold write landed before parking"
            );
            client.set_generation_for_test(generation + 1, Ordering::Release);
            unpark.send(()).await.expect("gate receiver must live");
            let signaled = tokio::time::timeout(Duration::from_secs(5), rx).await;
            assert!(
                matches!(signaled, Ok(Err(_))),
                "stale completion after rotation during the cold write must not signal: {signaled:?}"
            );
            assert_eq!(
                member_row(&client, &group, &member).await,
                Some(false),
                "the admitted cold write stands"
            );
            assert_eq!(
                member_row(&client, &group, &unrelated).await,
                Some(true),
                "no reset starts against successor state"
            );
            // A failed cold write leaves the cleanup owed (without
            // signaling the stale waiter); a confirmed write pends
            // nothing against successor state.
            let pending = client.pending_sender_key_cold(&group.to_string());
            if fail_write {
                assert_eq!(
                    pending,
                    vec![member.clone()],
                    "failed cold write must leave cleanup pending"
                );
            } else {
                assert!(
                    pending.is_empty(),
                    "stale-generation cleanup must not pend against successor state"
                );
            }
        }
    }

    #[test]
    fn group_repair_deadline_includes_task_and_property_delay() {
        let ack = wacore::time::Instant::ZERO;
        assert_eq!(
            group_repair_time_left(ack, ack + Duration::from_secs(299), 5),
            Duration::from_secs(1)
        );
        assert_eq!(
            group_repair_time_left(ack, ack + Duration::from_secs(300), 5),
            Duration::ZERO
        );
        assert_eq!(
            group_repair_time_left(ack, ack + Duration::from_secs(301), 5),
            Duration::ZERO
        );
        assert_eq!(
            group_repair_time_left(ack, ack + Duration::from_secs(299), 0),
            Duration::from_secs(1)
        );
    }

    #[tokio::test]
    async fn group_ack_removed_before_reconnect_cannot_start_new_connection_repair() {
        let client = crate::test_utils::create_test_client().await;
        let group = "120363000000000001@g.us".parse().unwrap();
        let waiter = PhashWaiter {
            expected: "2:old".into(),
            jid: group,
            invalidate_group_cache: true,
            dm_devices: None,
            ack_devices: Vec::new(),
            registered_epoch: 0,
        };
        let sent = crate::send::group_repair::GroupSendSnapshot {
            connection_generation: 1,
            identity: crate::send::group_repair::GroupIdentitySnapshot::capture(&client),
            devices: Arc::new(wacore::send::ResolvedGroupDevices::new(Vec::new())),
            message_secret: None,
            addressing_mode: wacore::types::message::AddressingMode::Pn,
            chain: None,
            pending_seq: 0,
            retry_payload: None,
            audience_permit: None,
        };
        client.set_generation_for_test(2, Ordering::Release);
        let ack = NodeBuilder::new("ack")
            .attr("id", "OLDGROUPACK")
            .attr("phash", "2:new")
            .build();
        let _rollback = client.check_phash_against_ack(
            &ack.as_node_ref(),
            waiter,
            PhashAudience {
                group: Some(sent),
                primary: None,
            },
            None,
            None,
            false,
        );
        assert_eq!(
            client.pending_group_device_resync.retained_message_count(),
            0
        );
        assert_eq!(client.pending_group_device_resync.len(), 0);
    }
    use super::*;
    use crate::runtime_impl::TokioRuntime;
    use crate::store::persistence_manager::PersistenceManager;
    use crate::test_utils::{MockHttpClient, create_test_backend};
    use crate::transport::mock::MockTransportFactory;
    use std::future::Future;
    use std::pin::Pin;
    use std::time::Duration;
    use wacore::runtime::{AbortHandle, Runtime};

    /// Records the concrete size of every spawned future without polling it.
    ///
    /// `size_of_val` on the unsized `dyn Future` behind the `Pin<Box<_>>` reads
    /// the vtable, so what it reports is exactly the coroutine layout the boxing
    /// allocated — the thing a task's resident cost is made of.
    struct SizingRuntime {
        inner: TokioRuntime,
        sizes: Arc<std::sync::Mutex<Vec<usize>>>,
    }

    #[async_trait::async_trait]
    impl Runtime for SizingRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: wacore::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) -> AbortHandle {
            self.sizes
                .lock()
                .expect("sizes mutex")
                .push(size_of_val(&*future));
            drop(future);
            AbortHandle::noop()
        }

        fn spawn_detached(&self, future: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) {
            self.sizes
                .lock()
                .expect("sizes mutex")
                .push(size_of_val(&*future));
            drop(future);
        }

        fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            self.inner.sleep(duration)
        }

        fn spawn_blocking(
            &self,
            f: Box<dyn FnOnce() + Send + 'static>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            self.inner.spawn_blocking(f)
        }

        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            self.inner.yield_now()
        }
    }

    /// The post-login task is spawned on every connection and stays parked in
    /// `wait_for_offline_delivery_end` for the whole offline drain, so its
    /// future is resident for minutes on a client with a backlog. Inlining the
    /// fresh-pairing arm made it 8,224 B. The active IQ also needs a box when
    /// tracing expands its future, as does primary LID/PN migration. None belongs
    /// in the drain's resident storage. This bounds the spawned task, not the
    /// temporary boxed work.
    /// Budget: rebaseline per [layout asserts](../../agent_docs/testing.md).
    #[tokio::test]
    async fn the_post_login_task_does_not_carry_the_fresh_pairing_arm() {
        const MAX_POST_LOGIN_FUTURE_BYTES: usize = 2048;

        let sizes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let persistence_manager = Arc::new(
            PersistenceManager::new(create_test_backend().await)
                .await
                .expect("persistence manager"),
        );
        let client = Client::builder()
            .with_runtime(SizingRuntime {
                inner: TokioRuntime,
                sizes: sizes.clone(),
            })
            .with_persistence_manager(persistence_manager)
            .with_transport_factory(MockTransportFactory::new())
            .with_http_client(MockHttpClient)
            .build()
            .await
            .expect("client build")
            .into_client();

        // `<success>` also starts the connection's keepalive, which is resident
        // for the whole connection whichever path spawns it, so it is not what
        // this budget is about. Sized through the same entry point, so it is
        // told apart by size rather than by spawn order.
        let before = sizes.lock().expect("sizes mutex").len();
        client.spawn_keepalive(0);
        let keepalive_size = sizes.lock().expect("sizes mutex")[before];

        // Only what `<success>` spawns: construction and `start_services` have
        // already recorded theirs.
        let before = sizes.lock().expect("sizes mutex").len();
        let success = NodeBuilder::new("success").build();
        client.set_connected_for_test(true);
        client.handle_success(&success.as_node_ref()).await;

        let mut spawned = sizes.lock().expect("sizes mutex")[before..].to_vec();
        let keepalive = spawned
            .iter()
            .position(|&size| size == keepalive_size)
            .expect("<success> must start the logged-in connection's keepalive");
        spawned.swap_remove(keepalive);
        assert!(
            !spawned.is_empty(),
            "<success> must spawn the post-login task"
        );
        let largest = spawned.iter().copied().max().unwrap_or(0);
        eprintln!("post-login spawned={spawned:?}");
        assert!(
            largest < MAX_POST_LOGIN_FUTURE_BYTES,
            "post-login future grew to {largest} B (spawned: {spawned:?}); \
             the limit is {MAX_POST_LOGIN_FUTURE_BYTES} B",
        );
    }

    #[tokio::test]
    async fn background_sync_bounds_both_spawn_and_first_poll_allocations() {
        let client = crate::test_utils::create_test_client().await;
        let generation = client.connection_generation.load(Ordering::Acquire);
        let future = client.clone().run_background_app_state_sync(
            generation,
            Vec::new(),
            false,
            None,
            #[cfg(feature = "bench-harness")]
            client.bench_startup.begin(),
        );
        let size = size_of_val(&future);
        assert!(size <= 512, "background sync task is {size} B");
        let mut future = Box::pin(future);
        let mut context = std::task::Context::from_waker(futures::task::noop_waker_ref());
        let largest =
            crate::test_alloc::min_max_block(usize::MAX, || future.as_mut().poll(&mut context));
        assert!(
            largest <= 2048,
            "background sync moved a {largest} B allocation into its first poll"
        );
    }

    #[tokio::test]
    async fn retired_background_sync_cannot_request_or_rearm_bootstrap() {
        let client = crate::test_utils::create_test_client().await;
        let generation = client.connection_generation.load(Ordering::Acquire);
        let armed_before = client.needs_initial_full_sync.is_armed();
        client
            .clone()
            .run_background_app_state_sync(
                generation.wrapping_add(1),
                vec![WAPatchName::CriticalBlock],
                true,
                None,
                #[cfg(feature = "bench-harness")]
                client.bench_startup.begin(),
            )
            .await;
        assert_eq!(client.needs_initial_full_sync.is_armed(), armed_before);
    }

    fn spawn_initial_server(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        first_code: &'static str,
        first_backoff: Option<&'static str>,
        hold_first_answer: bool,
        answers: Arc<tokio::sync::Semaphore>,
    ) -> tokio::task::JoinHandle<()> {
        crate::test_utils::spawn_scripted_iq_server(
            client,
            transport,
            vec![
                crate::test_utils::ScriptStep::Error(first_code, first_backoff),
                crate::test_utils::ScriptStep::Clean,
            ],
            if hold_first_answer { 0 } else { usize::MAX },
            answers,
        )
    }

    async fn asked_collections(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        frame: usize,
    ) -> Vec<String> {
        crate::test_utils::asked_collections(transport, frame).await
    }

    fn prepare_initial_client(client: &Client) {
        client.set_logged_in_for_test(true, Ordering::Relaxed);
        client.authenticated_generation.store(
            client.connection_generation.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        client
            .initial_app_state_keys_received
            .store(true, Ordering::Relaxed);
    }

    /// Test clock for the floor-assertion tests. Under instance-clock it
    /// is a manually advanced virtual clock driving both deadlines and
    /// sleeps, so a frame's position relative to the floor deadline is
    /// exact. Otherwise it is the gated sleep runtime, where the floor
    /// assertions stay behavioral (parked, then released) because real
    /// elapsed time makes the remaining duration nondeterministic.
    enum FloorTestClock {
        #[cfg(feature = "instance-clock")]
        Clocked(Arc<crate::VirtualClock>),
        #[cfg(not(feature = "instance-clock"))]
        Gated(Arc<crate::test_utils::GatedSleepRuntime>),
    }

    impl FloorTestClock {
        async fn client() -> (
            Arc<Client>,
            Arc<crate::transport::mock::CapturingMockTransport>,
            Arc<Self>,
        ) {
            #[cfg(feature = "instance-clock")]
            {
                let clock = Arc::new(
                    crate::VirtualClock::new(1_700_000_000_000, wacore::time::Instant::ZERO)
                        .unwrap(),
                );
                let backend: Arc<dyn wacore::store::traits::Backend> =
                    Arc::new(wacore::store::InMemoryBackend::new().with_clock(clock.clone()));
                let runtime = Arc::new(crate::ClockedRuntime::new(
                    Arc::new(TokioRuntime),
                    clock.clone(),
                ));
                let (client, transport) =
                    crate::test_utils::create_iq_test_client_with_runtime(backend, runtime).await;
                crate::test_utils::wait_for_lid_pn_startup(&client).await;
                prepare_initial_client(&client);
                (client, transport, Arc::new(Self::Clocked(clock)))
            }
            #[cfg(not(feature = "instance-clock"))]
            {
                let runtime = crate::test_utils::GatedSleepRuntime::new();
                let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime(
                    create_test_backend().await,
                    runtime.clone(),
                )
                .await;
                prepare_initial_client(&client);
                (client, transport, Arc::new(Self::Gated(runtime)))
            }
        }

        fn arm_next_sleep(&self) {
            #[cfg(not(feature = "instance-clock"))]
            {
                let Self::Gated(runtime) = self;
                runtime.arm_next_sleep();
            }
            #[cfg(feature = "instance-clock")]
            let _ = self;
        }

        #[cfg(not(feature = "instance-clock"))]
        fn release(&self, count: usize) {
            let Self::Gated(runtime) = self;
            runtime.release(count);
        }

        #[cfg(not(feature = "instance-clock"))]
        fn recorded(&self) -> Vec<Duration> {
            let Self::Gated(runtime) = self;
            runtime.recorded()
        }

        #[cfg(not(feature = "instance-clock"))]
        fn recorded_len(&self) -> usize {
            let Self::Gated(runtime) = self;
            runtime.recorded_len()
        }

        /// The floored owner's budget sleep has registered (gated
        /// runtime) or the frame count alone proves it is parked on
        /// virtual sleeps that cannot elapse unfrozen (clocked).
        fn budget_sleep_registered(&self) -> bool {
            #[cfg(feature = "instance-clock")]
            return true;
            #[cfg(not(feature = "instance-clock"))]
            {
                self.recorded_len() > 0
            }
        }

        /// Let the budget sleep elapse, confirm the retry is parked
        /// behind the floor with no frame sent, let the floor elapse,
        /// and wait for the retry frame. `frames` is the sent count
        /// while parked.
        async fn advance_past_floor(
            &self,
            transport: &Arc<crate::transport::mock::CapturingMockTransport>,
            frames: usize,
        ) {
            #[cfg(feature = "instance-clock")]
            {
                use wacore::time::Clock as _;
                let Self::Clocked(clock) = self;
                advance_to_floor(
                    clock,
                    transport,
                    clock.monotonic_time() + Duration::from_secs(2),
                    frames,
                )
                .await;
            }
            #[cfg(not(feature = "instance-clock"))]
            {
                // Gating the budget sleep does not freeze the monotonic
                // clock the floor deadline reads: if the floor already
                // expired while the budget sleep was held, the scheduler
                // registers no second sleep and sends at once. Either
                // witness — a directed floor sleep, or the retry frame
                // itself — proves the floor was honored; waiting only
                // for the sleep would hang on the expired case. Exact
                // deadline position is asserted under instance-clock.
                self.arm_next_sleep();
                self.release(1);
                crate::test_utils::poll_until(
                    "the directed floor sleep or the retry frame",
                    || self.recorded_len() >= 2 || transport.sent().len() > frames,
                )
                .await;
                if transport.sent().len() == frames {
                    let recorded = self.recorded();
                    assert!(
                        recorded[1] > Duration::ZERO,
                        "a floor sleep registered: {:?}",
                        recorded
                    );
                    assert_eq!(
                        transport.sent().len(),
                        frames,
                        "the critical retry is still floored"
                    );
                    self.release(1);
                }
            }
        }
    }

    /// Advance the virtual clock in bounded steps, asserting no new
    /// frame appears strictly before `deadline`. Mirrors the helper of
    /// the same name in the app_state floor tests.
    #[cfg(feature = "instance-clock")]
    async fn advance_to_floor(
        clock: &crate::VirtualClock,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        deadline: wacore::time::Instant,
        frames: usize,
    ) {
        use wacore::time::Clock as _;
        let hard_cap = deadline + Duration::from_secs(2);
        while transport.sent().len() == frames {
            let now = clock.monotonic_time();
            assert!(
                now <= hard_cap,
                "no frame within the grace after the floor deadline {deadline:?}"
            );
            if now < deadline {
                let remaining = deadline.saturating_duration_since(now);
                clock
                    .advance(remaining.min(Duration::from_millis(100)))
                    .unwrap();
            } else {
                tokio::task::yield_now().await;
                if transport.sent().len() > frames {
                    break;
                }
                clock.advance(Duration::from_millis(100)).unwrap();
            }
            tokio::task::yield_now().await;
            if clock.monotonic_time() < deadline {
                assert_eq!(
                    transport.sent().len(),
                    frames,
                    "a frame left before its floor deadline at {:?}",
                    clock.monotonic_time()
                );
            }
        }
    }

    /// A global 400 on the critical sync is fatal for those collections. The
    /// background sync that follows must not re-ask them, the consumer hears
    /// the refusal in `fatal`, and the bootstrap gate stays armed.
    #[tokio::test]
    async fn initial_global_400_is_fatal_for_critical_and_not_retried_in_background() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        prepare_initial_client(&client);
        let recorder = crate::test_utils::AppStateFailureRecorder::default();
        let _subscription = recorder.subscribe(&client);
        let server = spawn_initial_server(
            &client,
            &transport,
            "400",
            None,
            false,
            Arc::new(tokio::sync::Semaphore::new(0)),
        );
        let generation = client.connection_generation.load(Ordering::SeqCst);
        #[cfg(feature = "bench-harness")]
        let startup_task = client.bench_startup.begin();
        client
            .run_initial_app_state_sync(
                generation,
                false,
                false,
                #[cfg(feature = "bench-harness")]
                &startup_task,
            )
            .await;

        crate::test_utils::poll_until("the background frame", || transport.sent().len() >= 2).await;
        let asked = asked_collections(&transport, 1).await;
        assert!(
            !asked.iter().any(|name| name.starts_with("critical_")),
            "fatal critical collections must not be re-asked, asked {asked:?}"
        );
        assert!(asked.iter().any(|name| name == "regular_low"));

        crate::test_utils::poll_until("the fatal report", || !recorder.records().is_empty()).await;
        let records = recorder.records();
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0].fatal,
            vec![
                "critical_block".to_owned(),
                "critical_unblock_low".to_owned(),
            ]
        );
        assert!(records[0].retryable.is_empty());
        // Completion witness: the background round has applied every
        // collection it asked for and released its reservations. The
        // reservation guards drop as the fetch returns, and the settle
        // call follows in the same task slice with no await between,
        // so a drained registry means the settle has already run. A
        // scheduling yield alone would prove neither.
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let mut all_applied = true;
                for name in ["regular_low", "regular_high", "regular"] {
                    let stored = client
                        .persistence_manager
                        .backend()
                        .get_version(name)
                        .await
                        .expect("the test backend should stay readable");
                    all_applied &= stored.is_some();
                }
                if all_applied {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the background round must apply every collection it asked for");
        crate::test_utils::poll_until("the background round to release its reservations", || {
            ["regular_low", "regular_high", "regular"]
                .iter()
                .all(|name| {
                    !client
                        .app_state_syncing
                        .is_held(name.parse().expect("valid name"))
                })
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "a clean background round must not settle a fatally refused critical bootstrap"
        );
        server.abort();
    }

    /// The background round's fatal answer lands after its connection
    /// signal fired, with no generation change. The refusal belongs to
    /// the retiring socket: nothing publishes, the gate stays armed,
    /// and the owed regulars recover quietly on the replacement.
    #[tokio::test]
    async fn background_fatal_after_shutdown_signal_is_retained_quietly() {
        let runtime = crate::test_utils::GatedSleepRuntime::new();
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime(
            create_test_backend().await,
            runtime.clone(),
        )
        .await;
        prepare_initial_client(&client);
        let recorder = crate::test_utils::AppStateFailureRecorder::default();
        let _subscription = recorder.subscribe(&client);
        // The gate parks the background worker after the 400 is
        // classified and before it decides to report or retain. Firing
        // retirement while it is parked proves the answer was received
        // before the signal, with no reliance on task scheduling.
        let gate = FatalSyncOutcomeGate::new();
        client.install_fatal_sync_outcome_gate_for_test(Arc::clone(&gate));

        let answers = Arc::new(tokio::sync::Semaphore::new(0));
        let server = crate::test_utils::spawn_scripted_iq_server(
            &client,
            &transport,
            vec![
                crate::test_utils::ScriptStep::Clean,
                crate::test_utils::ScriptStep::Error("400", None),
            ],
            0,
            Arc::clone(&answers),
        );
        let generation = client.connection_generation.load(Ordering::SeqCst);
        let initial_client = Arc::clone(&client);
        let initial = tokio::spawn(async move {
            #[cfg(feature = "bench-harness")]
            let startup_task = initial_client.bench_startup.begin();
            initial_client
                .run_initial_app_state_sync(
                    generation,
                    false,
                    false,
                    #[cfg(feature = "bench-harness")]
                    &startup_task,
                )
                .await;
        });
        crate::test_utils::poll_until("the critical frame", || !transport.sent().is_empty()).await;
        answers.add_permits(1);
        crate::test_utils::poll_until("the background frame", || transport.sent().len() >= 2).await;
        let asked = asked_collections(&transport, 1).await;
        assert!(
            asked.iter().any(|name| name == "regular_low"),
            "the background round asks for the regulars, asked {asked:?}"
        );

        runtime.arm_next_sleep();
        answers.add_permits(1);
        tokio::time::timeout(Duration::from_secs(5), gate.wait_until_classified())
            .await
            .expect("the background 400 must be classified behind the gate");
        assert!(
            recorder.records().is_empty(),
            "nothing publishes while the caller decision is parked: {:?}",
            recorder.records()
        );
        client.notify_connection_shutdown();
        gate.release_worker();

        // Completion witness: the retained scheduler's gated budget
        // sleep registers only once the background round has handed
        // its owed work over instead of reporting the fatal.
        crate::test_utils::poll_until("the retained scheduler budget sleep", || {
            runtime.has_recorded(Duration::from_secs(1))
        })
        .await;
        assert!(
            recorder.records().is_empty(),
            "a fatal that lands after shutdown publishes nothing: {:?}",
            recorder.records()
        );
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the bootstrap stays armed while the retained work is owed"
        );

        let generation = client.connection_generation.load(Ordering::SeqCst);
        client.set_generation_for_test(generation + 1, Ordering::SeqCst);
        client
            .authenticated_generation
            .store(generation + 1, Ordering::SeqCst);
        client.reset_connection_shutdown();
        runtime.release(1);
        crate::test_utils::poll_until("the quietly retained recovery frame", || {
            transport.sent().len() >= 3
        })
        .await;
        answers.add_permits(1);
        // The recovery scheduler lost its settle authority when the
        // generation moved, by design. Its persisted version is the
        // completion witness that the retained work actually recovered.
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let stored = client
                    .persistence_manager
                    .backend()
                    .get_version(WAPatchName::Regular.as_str())
                    .await
                    .expect("the test backend should stay readable");
                if stored.is_some() {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the retained recovery must persist a version");
        assert!(
            recorder.records().is_empty(),
            "quiet retention publishes nothing at any point: {:?}",
            recorder.records()
        );
        initial.abort();
        server.abort();
    }

    /// A retryable global answer with a backoff hint floors only the
    /// refused critical collections, through the shared retry scheduler.
    /// Unrelated collections in the background sync go out immediately,
    /// and the bootstrap stands down only once the floored critical
    /// retry also lands clean.
    #[tokio::test]
    async fn initial_global_503_backoff_floors_only_the_refused_critical_collections() {
        let (client, transport, runtime) = FloorTestClock::client().await;
        let answers = Arc::new(tokio::sync::Semaphore::new(0));
        let server = spawn_initial_server(
            &client,
            &transport,
            "503",
            Some("2"),
            true,
            Arc::clone(&answers),
        );
        let generation = client.connection_generation.load(Ordering::SeqCst);
        let initial_client = Arc::clone(&client);
        let initial = tokio::spawn(async move {
            #[cfg(feature = "bench-harness")]
            let startup_task = initial_client.bench_startup.begin();
            initial_client
                .run_initial_app_state_sync(
                    generation,
                    false,
                    false,
                    #[cfg(feature = "bench-harness")]
                    &startup_task,
                )
                .await;
        });

        crate::test_utils::poll_until("the critical frame", || !transport.sent().is_empty()).await;
        runtime.arm_next_sleep();
        answers.add_permits(1);

        // The unrelated background collections are not floored: their
        // frame goes out before any directed sleep is released, and it
        // does not re-ask the refused critical collections, which the
        // shared scheduler now owns behind the hint.
        crate::test_utils::poll_until("the immediate background frame", || {
            transport.sent().len() >= 2
        })
        .await;
        let asked = asked_collections(&transport, 1).await;
        assert!(
            asked.iter().any(|name| name == "regular_low"),
            "unrelated collections sync immediately, asked {asked:?}"
        );
        assert!(
            !asked.iter().any(|name| name.starts_with("critical_")),
            "refused critical collections stay with the floored scheduler, asked {asked:?}"
        );
        answers.add_permits(1);

        crate::test_utils::poll_until("the floored scheduler to park", || {
            runtime.budget_sleep_registered()
        })
        .await;
        #[cfg(not(feature = "instance-clock"))]
        assert_eq!(runtime.recorded(), vec![Duration::from_secs(1)]);
        assert_eq!(
            transport.sent().len(),
            2,
            "no critical retry goes out ahead of the floor"
        );

        runtime.advance_past_floor(&transport, 2).await;
        crate::test_utils::poll_until("the floored critical frame", || transport.sent().len() >= 3)
            .await;
        let asked = asked_collections(&transport, 2).await;
        assert!(
            asked.iter().any(|name| name == "critical_block"),
            "a retryable critical refusal is retried by the scheduler, asked {asked:?}"
        );
        answers.add_permits(1);

        crate::test_utils::poll_until("the bootstrap to settle on a clean round", || {
            !client.needs_initial_full_sync.is_armed()
        })
        .await;
        initial.abort();
        server.abort();
    }

    /// Concurrent-owner cover for the directed floor: when a retry
    /// scheduler already owns the refused critical collections, the
    /// floor merges into that owner instead of spawning a detached
    /// sleep or a second scheduler. No new budget sleep is recorded
    /// while the existing owner sits parked, the floor wait is the
    /// existing owner's next sleep, and the retry it eventually sends
    /// settles the bootstrap together with the background slice.
    #[tokio::test]
    async fn initial_global_503_floor_merges_into_an_existing_critical_owner() {
        let (client, transport, runtime) = FloorTestClock::client().await;
        let recorder = crate::test_utils::AppStateFailureRecorder::default();
        let _subscription = recorder.subscribe(&client);

        runtime.arm_next_sleep();
        let owner_scope = client.sync_scope(None);
        client.schedule_app_state_retry(
            vec![WAPatchName::CriticalBlock, WAPatchName::CriticalUnblockLow],
            owner_scope,
            SyncSettles::JustTheCollections,
            false,
        );
        crate::test_utils::poll_until("the existing owner budget sleep", || {
            runtime.budget_sleep_registered()
        })
        .await;
        #[cfg(not(feature = "instance-clock"))]
        assert_eq!(runtime.recorded(), vec![Duration::from_secs(1)]);

        let answers = Arc::new(tokio::sync::Semaphore::new(0));
        let server = spawn_initial_server(
            &client,
            &transport,
            "503",
            Some("2"),
            true,
            Arc::clone(&answers),
        );
        let generation = client.connection_generation.load(Ordering::SeqCst);
        let initial_client = Arc::clone(&client);
        let initial = tokio::spawn(async move {
            #[cfg(feature = "bench-harness")]
            let startup_task = initial_client.bench_startup.begin();
            initial_client
                .run_initial_app_state_sync(
                    generation,
                    false,
                    false,
                    #[cfg(feature = "bench-harness")]
                    &startup_task,
                )
                .await;
        });
        crate::test_utils::poll_until("the critical frame", || !transport.sent().is_empty()).await;
        answers.add_permits(1);

        crate::test_utils::poll_until("the immediate background frame", || {
            transport.sent().len() >= 2
        })
        .await;
        let asked = asked_collections(&transport, 1).await;
        assert!(
            asked.iter().any(|name| name == "regular_low"),
            "unrelated collections sync immediately, asked {asked:?}"
        );
        assert!(
            !asked.iter().any(|name| name.starts_with("critical_")),
            "refused critical collections stay with the existing owner, asked {asked:?}"
        );
        answers.add_permits(1);
        // Completion witness, not a yield count: the background round
        // applied its collections and released its reservations, which
        // is past every point where a detached sleep could register.
        crate::test_utils::poll_until("the background round to finish", || {
            ["regular_low", "regular_high", "regular"]
                .iter()
                .all(|name| {
                    !client
                        .app_state_syncing
                        .is_held(name.parse().expect("valid name"))
                })
        })
        .await;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let mut all_applied = true;
                for name in ["regular_low", "regular_high", "regular"] {
                    let stored = client
                        .persistence_manager
                        .backend()
                        .get_version(name)
                        .await
                        .expect("the test backend should stay readable");
                    all_applied &= stored.is_some();
                }
                if all_applied {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the background round must apply every collection it asked for");
        #[cfg(not(feature = "instance-clock"))]
        assert_eq!(
            runtime.recorded(),
            vec![Duration::from_secs(1)],
            "no second scheduler or detached sleep was registered"
        );

        runtime.advance_past_floor(&transport, 2).await;
        crate::test_utils::poll_until("the floored critical frame", || transport.sent().len() >= 3)
            .await;
        let asked = asked_collections(&transport, 2).await;
        assert!(
            asked.iter().any(|name| name == "critical_block"),
            "the existing owner retries the refused collections, asked {asked:?}"
        );
        answers.add_permits(1);

        crate::test_utils::poll_until("the bootstrap to settle on a clean round", || {
            !client.needs_initial_full_sync.is_armed()
        })
        .await;
        initial.abort();
        server.abort();
    }

    /// Two pre-existing critical owners parked on gated budget sleeps,
    /// an initial critical sync refused with a 2s hint, and the
    /// background frame already on the wire with its answer held.
    /// Critical completions are driven one owner at a time, by name.
    struct TwoCriticalOwners {
        client: Arc<Client>,
        transport: Arc<crate::transport::mock::CapturingMockTransport>,
        recorder: crate::test_utils::AppStateFailureRecorder,
        _subscription: crate::types::events::Subscription,
        answers: Arc<tokio::sync::Semaphore>,
        initial: tokio::task::JoinHandle<()>,
        server: tokio::task::JoinHandle<()>,
        answered: std::sync::Mutex<HashSet<usize>>,
    }

    impl TwoCriticalOwners {
        async fn start(
            first: WAPatchName,
            second: WAPatchName,
            background_step: crate::test_utils::ScriptStep,
        ) -> Self {
            let runtime = crate::test_utils::GatedSleepRuntime::new();
            let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime(
                create_test_backend().await,
                runtime.clone(),
            )
            .await;
            prepare_initial_client(&client);
            let recorder = crate::test_utils::AppStateFailureRecorder::default();
            let _subscription = recorder.subscribe(&client);

            // Owners park on their real budget sleeps; completion order
            // is chosen by which frame the test answers first, matched
            // by collection name, never by wake order.
            client.schedule_app_state_retry(
                vec![first],
                client.sync_scope(None),
                SyncSettles::JustTheCollections,
                false,
            );
            client.schedule_app_state_retry(
                vec![second],
                client.sync_scope(None),
                SyncSettles::JustTheCollections,
                false,
            );

            let answers = Arc::new(tokio::sync::Semaphore::new(0));
            let server = crate::test_utils::spawn_scripted_iq_server(
                &client,
                &transport,
                vec![
                    crate::test_utils::ScriptStep::Error("503", Some("2")),
                    background_step,
                ],
                0,
                Arc::clone(&answers),
            );
            let generation = client.connection_generation.load(Ordering::SeqCst);
            let initial_client = Arc::clone(&client);
            let initial = tokio::spawn(async move {
                #[cfg(feature = "bench-harness")]
                let startup_task = initial_client.bench_startup.begin();
                initial_client
                    .run_initial_app_state_sync(
                        generation,
                        false,
                        false,
                        #[cfg(feature = "bench-harness")]
                        &startup_task,
                    )
                    .await;
            });
            crate::test_utils::poll_until("the critical frame", || !transport.sent().is_empty())
                .await;
            answers.add_permits(1);
            crate::test_utils::poll_until("the immediate background frame", || {
                transport.sent().len() >= 2
            })
            .await;
            let asked = asked_collections(&transport, 1).await;
            assert!(
                asked.iter().any(|name| name == "regular_low"),
                "unrelated collections sync immediately, asked {asked:?}"
            );
            assert!(
                !asked.iter().any(|name| name.starts_with("critical_")),
                "refused critical collections stay with their owners, asked {asked:?}"
            );
            Self {
                client,
                transport,
                recorder,
                _subscription,
                answers,
                initial,
                server,
                answered: std::sync::Mutex::new(HashSet::new()),
            }
        }

        async fn find_unanswered_frame(
            &self,
            what: &str,
            mut wanted: impl FnMut(&[String]) -> bool,
        ) -> usize {
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    for index in 2..self.transport.sent().len() {
                        let already = self
                            .answered
                            .lock()
                            .expect("answered frames mutex")
                            .contains(&index);
                        if already {
                            continue;
                        }
                        if wanted(&asked_collections(&self.transport, index).await) {
                            return index;
                        }
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{what} must reach the wire"))
        }

        fn mark_answered(&self, index: usize) {
            self.answered
                .lock()
                .expect("answered frames mutex")
                .insert(index);
        }

        async fn complete_critical(&self, name: &str, fatal: bool) {
            let frame_index = self
                .find_unanswered_frame("the floored critical frame", |asked| {
                    asked == [name.to_owned()]
                })
                .await;
            self.mark_answered(frame_index);
            let sent = crate::test_utils::decode_sent_iq(&self.transport, frame_index).await;
            let id = sent
                .get()
                .attrs()
                .optional_string("id")
                .expect("every IQ carries an id")
                .into_owned();
            if fatal {
                let response = NodeBuilder::new("iq")
                    .attr("type", "error")
                    .attr("id", &id)
                    .attr("from", "s.whatsapp.net")
                    .children([NodeBuilder::new("error")
                        .attr("code", "400")
                        .attr("text", "global")
                        .build()])
                    .build();
                crate::test_utils::answer_iq(&self.client, &id, &response).await;
                crate::test_utils::poll_until("the fatal dispatch", || {
                    self.recorder
                        .records()
                        .iter()
                        .any(|record| record.fatal.iter().any(|failed| failed == name))
                })
                .await;
            } else {
                let response = batch_result(&id, &[(name, None)]);
                crate::test_utils::answer_iq(&self.client, &id, &response).await;
                self.wait_version(name).await;
            }
        }

        async fn wait_version(&self, name: &str) {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let stored = self
                        .client
                        .persistence_manager
                        .backend()
                        .get_version(name)
                        .await
                        .expect("the test backend should stay readable");
                    if stored.is_some() {
                        return;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{name} must persist a version"));
        }

        async fn finish_background_clean(&self) {
            self.answers.add_permits(1);
            for name in ["regular_low", "regular_high", "regular"] {
                self.wait_version(name).await;
            }
        }

        fn assert_armed(&self, context: &str) {
            assert!(
                self.client.needs_initial_full_sync.is_armed(),
                "bootstrap gate must stay armed: {context}"
            );
        }

        fn abort(self) {
            self.initial.abort();
            self.server.abort();
        }
    }

    /// Both floored critical owners complete clean while the background
    /// answer is still held. The gate must not stand down on the
    /// critical slices alone.
    #[tokio::test]
    async fn two_floored_owners_complete_before_regular_gate_stays_armed() {
        let fixture = TwoCriticalOwners::start(
            WAPatchName::CriticalBlock,
            WAPatchName::CriticalUnblockLow,
            crate::test_utils::ScriptStep::Clean,
        )
        .await;
        fixture.complete_critical("critical_block", false).await;
        fixture.assert_armed("one critical owner outstanding");
        fixture
            .complete_critical("critical_unblock_low", false)
            .await;
        fixture.assert_armed("background slice outstanding");
        fixture.finish_background_clean().await;
        crate::test_utils::poll_until("the bootstrap to settle", || {
            !fixture.client.needs_initial_full_sync.is_armed()
        })
        .await;
        fixture.abort();
    }

    /// Reverse owner order: the unblock owner was scheduled first and
    /// completes first. The settlement rule is order-independent.
    #[tokio::test]
    async fn two_floored_owners_reverse_order_gate_stays_armed() {
        let fixture = TwoCriticalOwners::start(
            WAPatchName::CriticalUnblockLow,
            WAPatchName::CriticalBlock,
            crate::test_utils::ScriptStep::Clean,
        )
        .await;
        fixture
            .complete_critical("critical_unblock_low", false)
            .await;
        fixture.assert_armed("one critical owner outstanding");
        fixture.complete_critical("critical_block", false).await;
        fixture.assert_armed("background slice outstanding");
        fixture.finish_background_clean().await;
        crate::test_utils::poll_until("the bootstrap to settle", || {
            !fixture.client.needs_initial_full_sync.is_armed()
        })
        .await;
        fixture.abort();
    }

    /// One floored owner fails fatally. Even with every other slice
    /// clean, the gate stays armed.
    #[tokio::test]
    async fn two_floored_owners_one_failed_gate_stays_armed() {
        let fixture = TwoCriticalOwners::start(
            WAPatchName::CriticalBlock,
            WAPatchName::CriticalUnblockLow,
            crate::test_utils::ScriptStep::Clean,
        )
        .await;
        fixture.complete_critical("critical_block", true).await;
        fixture
            .complete_critical("critical_unblock_low", false)
            .await;
        fixture.assert_armed("background slice outstanding");
        fixture.finish_background_clean().await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        fixture.assert_armed("a failed floored slice poisons the settlement");
        fixture.abort();
    }

    /// Retryable regulars in the background are recovery work, not
    /// permanent stranded evidence. After the floored criticals and
    /// the regular recovery all land clean, the gate settles.
    #[tokio::test]
    async fn retryable_regular_background_eventually_settles_the_gate() {
        let fixture = TwoCriticalOwners::start(
            WAPatchName::CriticalBlock,
            WAPatchName::CriticalUnblockLow,
            crate::test_utils::ScriptStep::Error("503", None),
        )
        .await;
        // The regular recovery lands FIRST, while both critical
        // owners are still floored. Its clean completion must not
        // disarm the bootstrap on its own: the background slice was
        // transferred to it through the obligation, so the gate
        // settles only when the critical slices resolve too.
        fixture.answers.add_permits(1);
        let frame_index = fixture
            .find_unanswered_frame("the regular recovery frame", |asked| {
                asked.iter().any(|name| name == "regular_low")
                    && !asked.iter().any(|name| name.starts_with("critical_"))
            })
            .await;
        fixture.mark_answered(frame_index);
        let sent = crate::test_utils::decode_sent_iq(&fixture.transport, frame_index).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        let response = batch_result(
            &id,
            &[
                ("regular", None),
                ("regular_high", None),
                ("regular_low", None),
            ],
        );
        crate::test_utils::answer_iq_if_waiting(&fixture.client, &id, &response).await;
        fixture.wait_version("regular").await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        fixture.assert_armed("critical slices still floored after regular recovery");

        fixture.complete_critical("critical_block", false).await;
        fixture.assert_armed("one critical slice outstanding");
        fixture
            .complete_critical("critical_unblock_low", false)
            .await;
        crate::test_utils::poll_until("the bootstrap to settle after recovery", || {
            !fixture.client.needs_initial_full_sync.is_armed()
        })
        .await;
        fixture.abort();
    }

    /// Mixed background evidence: a fatal regular sibling plus
    /// retryable regulars. The fatal evidence stays stranded through
    /// the transfer, so clean critical and recovery rounds still
    /// leave the gate armed.
    #[tokio::test]
    async fn mixed_fatal_and_retryable_regular_background_stays_armed() {
        let fixture = TwoCriticalOwners::start(
            WAPatchName::CriticalBlock,
            WAPatchName::CriticalUnblockLow,
            crate::test_utils::ScriptStep::Clean,
        )
        .await;
        // Answer the background frame manually (its scripted answer is
        // still held by the gate): one fatal, the rest retryable.
        let sent = crate::test_utils::decode_sent_iq(&fixture.transport, 1).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        let response = batch_result(
            &id,
            &[
                ("regular", Some("500")),
                ("regular_high", Some("404")),
                ("regular_low", Some("500")),
            ],
        );
        crate::test_utils::answer_iq_if_waiting(&fixture.client, &id, &response).await;

        let frame_index = fixture
            .find_unanswered_frame("the regular recovery frame", |asked| {
                asked.iter().any(|name| name == "regular_low")
                    && !asked.iter().any(|name| name.starts_with("critical_"))
            })
            .await;
        fixture.mark_answered(frame_index);
        let sent = crate::test_utils::decode_sent_iq(&fixture.transport, frame_index).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        let response = batch_result(
            &id,
            &[
                ("regular", None),
                ("regular_high", None),
                ("regular_low", None),
            ],
        );
        crate::test_utils::answer_iq_if_waiting(&fixture.client, &id, &response).await;
        fixture.wait_version("regular").await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        fixture.assert_armed("fatal regular evidence is stranded");

        fixture.complete_critical("critical_block", false).await;
        fixture
            .complete_critical("critical_unblock_low", false)
            .await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        fixture.assert_armed("mixed fatal evidence poisons the settlement");
        fixture.abort();
    }

    /// Unclassified background failure: the report fallback schedules
    /// everything that was requested. That recovery slice carries the
    /// transferred background vote, so it cannot disarm the gate
    /// before the criticals resolve, and clears it after they do.
    #[tokio::test]
    async fn unclassified_background_failure_transfers_to_recovery() {
        let fixture = TwoCriticalOwners::start(
            WAPatchName::CriticalBlock,
            WAPatchName::CriticalUnblockLow,
            crate::test_utils::ScriptStep::Clean,
        )
        .await;
        let sent = crate::test_utils::decode_sent_iq(&fixture.transport, 1).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", &id)
            .attr("from", "s.whatsapp.net")
            .build();
        crate::test_utils::answer_iq_if_waiting(&fixture.client, &id, &response).await;

        let frame_index = fixture
            .find_unanswered_frame("the regular recovery frame", |asked| {
                asked.iter().any(|name| name == "regular_low")
                    && !asked.iter().any(|name| name.starts_with("critical_"))
            })
            .await;
        fixture.mark_answered(frame_index);
        let sent = crate::test_utils::decode_sent_iq(&fixture.transport, frame_index).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        let response = batch_result(
            &id,
            &[
                ("regular", None),
                ("regular_high", None),
                ("regular_low", None),
            ],
        );
        crate::test_utils::answer_iq_if_waiting(&fixture.client, &id, &response).await;
        fixture.wait_version("regular").await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        fixture.assert_armed("critical slices still floored after recovery");

        fixture.complete_critical("critical_block", false).await;
        fixture
            .complete_critical("critical_unblock_low", false)
            .await;
        crate::test_utils::poll_until("the bootstrap to settle after recovery", || {
            !fixture.client.needs_initial_full_sync.is_armed()
        })
        .await;
        fixture.abort();
    }

    /// One streaming IQ on a client whose transport is a channel the test
    /// feeds: the request goes out through the real socket, and the response
    /// comes back through the real read loop.
    mod streaming_iq {
        use super::*;
        use crate::client::ResponseWaiter;
        use crate::test_utils::{create_iq_test_client, poll_until};
        use std::sync::atomic::Ordering;
        use wacore::handshake::NoiseCipher;
        use wacore::iq::props::PropsSpec;
        use wacore::net::DisconnectReason;
        use wacore_binary::builder::NodeBuilder;
        use wacore_binary::marshal::marshal;
        use wacore_binary::util::FORMAT_COMPRESSED;

        /// The test socket runs one zero key on independent counters, so the
        /// first request decrypts with counter 0 and the first injected frame
        /// must be encrypted with counter 0.
        fn cipher() -> NoiseCipher {
            NoiseCipher::new(&[0u8; 32]).expect("32-byte key")
        }

        fn request_id(framed: &[u8]) -> String {
            let mut plain = framed[wacore::framing::FRAME_LENGTH_SIZE..].to_vec();
            cipher()
                .decrypt_in_place_with_counter(0, &mut plain)
                .expect("the captured request decrypts with the test key");
            let node = wacore_binary::marshal::unmarshal_packed_ref(&plain).expect("an <iq>");
            node.attrs()
                .optional_string("id")
                .expect("an id")
                .into_owned()
        }

        fn frame(packed: Vec<u8>, counter: u32) -> bytes::Bytes {
            let mut ciphertext = packed;
            cipher()
                .encrypt_in_place_with_counter(counter, &mut ciphertext)
                .expect("encrypt");
            bytes::Bytes::from(wacore::framing::encode_frame(&ciphertext, None).expect("frame"))
        }

        fn compressed(packed: &[u8]) -> Vec<u8> {
            use std::io::Write;
            let mut e = flate2::write::ZlibEncoder::new(
                vec![FORMAT_COMPRESSED],
                flate2::Compression::default(),
            );
            e.write_all(&packed[1..]).expect("compress");
            e.finish().expect("compress")
        }

        fn props_result(id: &str, count: u32) -> Vec<u8> {
            let props = NodeBuilder::new("props")
                .attr("protocol", "1")
                .attr("hash", "h")
                .children((1..=count).map(|code| {
                    NodeBuilder::new("prop")
                        .attr("config_code", code)
                        .attr("config_value", if code % 2 == 0 { "true" } else { "0" })
                        .build()
                }))
                .build();
            marshal(
                &NodeBuilder::new("iq")
                    .attr("from", "s.whatsapp.net")
                    .attr("type", "result")
                    .attr("id", id)
                    .children(vec![props])
                    .build(),
            )
            .expect("marshal")
        }

        struct Harness {
            client: Arc<Client>,
            transport: Arc<crate::transport::mock::CapturingMockTransport>,
            events: async_channel::Sender<crate::transport::TransportEvent>,
        }

        impl Harness {
            async fn new() -> Self {
                let (client, transport) = create_iq_test_client().await;
                let (events, receiver) = async_channel::bounded(8);
                *client.transport_events.lock().await = Some(receiver);
                Self {
                    client,
                    transport,
                    events,
                }
            }

            /// Start the request, and hand back its id once it is on the wire.
            async fn start<S>(
                &self,
                spec: S,
            ) -> (
                tokio::task::JoinHandle<Result<S::Response, crate::request::IqError>>,
                String,
            )
            where
                S: wacore::iq::spec::IqStreamSpec + Send + 'static,
                S::Response: Send + 'static,
            {
                let client = Arc::clone(&self.client);
                let pending = tokio::spawn(async move { client.execute_streaming(spec).await });
                let transport = Arc::clone(&self.transport);
                poll_until("the props request to be written", || {
                    transport.sent_count() >= 1
                })
                .await;
                let id = request_id(&self.transport.sent().remove(0));
                (pending, id)
            }

            /// Start the read loop and feed it one response frame. The loop
            /// keeps running until [`Self::close`]: a close sent right behind
            /// the frame would tear the waiter map down under a response
            /// still being processed off the loop.
            async fn deliver(&self, packed: Vec<u8>) -> tokio::task::JoinHandle<()> {
                let client = Arc::clone(&self.client);
                let reader = tokio::spawn(async move {
                    client.connection_for_test().read_until_disconnected().await;
                });
                self.events
                    .send(crate::transport::TransportEvent::DataReceived(frame(
                        packed, 0,
                    )))
                    .await
                    .expect("frame accepted");
                reader
            }

            async fn close(&self, reader: tokio::task::JoinHandle<()>) {
                self.events
                    .send(crate::transport::TransportEvent::Disconnected(
                        DisconnectReason::StreamEnded,
                    ))
                    .await
                    .expect("close accepted");
                tokio::time::timeout(Duration::from_secs(10), reader)
                    .await
                    .expect("the read loop ends at the close")
                    .expect("the reader task");
            }
        }

        /// The frame path: a compressed result for a streaming waiter is
        /// consumed inside the decode and resolves the request, filtered to
        /// the retained codes, with no tree ever built for it.
        #[tokio::test]
        async fn a_compressed_result_is_streamed_to_its_waiter() {
            let h = Harness::new().await;
            let (pending, id) = h.start(PropsSpec::new().retaining([2, 3, 4000])).await;
            assert_eq!(h.client.stream_waiter_count.load(Ordering::Acquire), 1);

            let reader = h.deliver(compressed(&props_result(&id, 3000))).await;

            let response = pending.await.expect("task").expect("the response resolves");
            h.close(reader).await;
            assert_eq!(response.hash.as_deref(), Some("h"));
            assert_eq!(
                response.experiment_props,
                vec![(2, "true".into()), (3, "0".into())]
            );
            assert_eq!(
                h.client.stream_waiter_count.load(Ordering::Acquire),
                0,
                "the map must give the count back once the waiter is taken"
            );
            assert!(h.client.response_waiters_guard().is_empty());
        }

        /// A plain (uncompressed) result takes the same route.
        #[tokio::test]
        async fn a_plain_result_is_streamed_too() {
            let h = Harness::new().await;
            let (pending, id) = h.start(PropsSpec::new().retaining([1])).await;
            let reader = h.deliver(props_result(&id, 50)).await;
            let response = pending.await.expect("task").expect("the response resolves");
            h.close(reader).await;
            assert_eq!(response.experiment_props, vec![(1, "0".into())]);
        }

        /// With a raw-node observer attached every frame has to become a tree
        /// anyway, so the response is decoded whole, reaches the observer, and
        /// still resolves the streaming waiter through the tree parser.
        #[tokio::test]
        async fn an_observed_session_decodes_the_result_whole_and_still_resolves() {
            let h = Harness::new().await;
            let raw = Arc::new(crate::test_utils::TestEventCollector::default());
            h.client
                .core
                .event_bus
                .subscribe_handler(raw.clone())
                .detach();
            let _lease = h.client.acquire_raw_node_forwarding();

            let (pending, id) = h.start(PropsSpec::new().retaining([5])).await;
            let reader = h.deliver(compressed(&props_result(&id, 300))).await;

            let response = pending.await.expect("task").expect("the response resolves");
            h.close(reader).await;
            assert_eq!(response.experiment_props, vec![(5, "0".into())]);
            let observed: Vec<String> = raw
                .events()
                .iter()
                .filter_map(|event| match &**event {
                    Event::RawNode(node) => Some(node.tag().to_string()),
                    _ => None,
                })
                .collect();
            assert_eq!(observed, vec!["iq".to_string()]);
        }

        fn device_result(id: &str) -> Vec<u8> {
            marshal(
                &NodeBuilder::new("iq")
                    .attr("type", "result")
                    .attr("id", id)
                    .children([NodeBuilder::new("usync")
                        .children([NodeBuilder::new("list")
                            .children([NodeBuilder::new("user")
                                .attr("jid", Jid::pn("15550000101"))
                                .children([NodeBuilder::new("devices")
                                    .children([NodeBuilder::new("device-list")
                                        .children([NodeBuilder::new("device")
                                            .attr("id", 0u16)
                                            .build()])
                                        .build()])
                                    .build()])
                                .build()])
                            .build()])
                        .build()])
                    .build(),
            )
            .expect("marshal device response")
        }

        #[tokio::test]
        async fn device_list_streaming_preserves_raw_observer_replay() {
            use wacore::iq::usync::DeviceListSpec;
            for observed in [false, true] {
                for packed in [false, true] {
                    let h = Harness::new().await;
                    let raw = Arc::new(crate::test_utils::TestEventCollector::default());
                    let _lease = if observed {
                        h.client
                            .core
                            .event_bus
                            .subscribe_handler(raw.clone())
                            .detach();
                        Some(h.client.acquire_raw_node_forwarding())
                    } else {
                        None
                    };
                    let spec = DeviceListSpec::new(vec![Jid::pn("15550000101")], "fixture")
                        .require_complete_response();
                    let (pending, id) = h.start(spec).await;
                    let plain = device_result(&id);
                    let reader = h
                        .deliver(if packed { compressed(&plain) } else { plain })
                        .await;
                    let response = pending.await.expect("task").expect("device response");
                    h.close(reader).await;
                    assert_eq!(response.device_lists.len(), 1);
                    assert_eq!(response.device_lists[0].devices[0].device, 0);
                    assert_eq!(
                        raw.events()
                            .iter()
                            .filter(|event| matches!(&***event, Event::RawNode(_)))
                            .count(),
                        usize::from(observed)
                    );
                    assert_eq!(h.client.stream_waiter_count.load(Ordering::Acquire), 0);
                }
            }
        }

        #[tokio::test]
        async fn device_list_streaming_rejects_a_corrupt_compression_trailer() {
            use wacore::iq::usync::DeviceListSpec;
            let h = Harness::new().await;
            let (pending, id) = h.start(DeviceListSpec::new(vec![], "fixture")).await;
            // Put the trailer beyond the initial inflate window, so the read
            // loop can identify the waiter before it encounters the corruption.
            let plain = marshal(
                &NodeBuilder::new("iq")
                    .attr("type", "result")
                    .attr("id", id)
                    .children([
                        NodeBuilder::new("usync")
                            .children([NodeBuilder::new("list").build()])
                            .build(),
                        NodeBuilder::new("ignored").bytes(vec![7; 8192]).build(),
                    ])
                    .build(),
            )
            .expect("marshal padded response");
            let mut packed = compressed(&plain);
            *packed.last_mut().expect("trailer") ^= 1;
            let reader = h.deliver(packed).await;
            let error = pending.await.expect("task").expect_err("corrupt trailer");
            h.close(reader).await;
            assert!(
                matches!(error, crate::request::IqError::ParseError(_)),
                "{error:?}"
            );
            assert_eq!(h.client.stream_waiter_count.load(Ordering::Acquire), 0);
        }

        /// An error stanza is never streamed: it is decoded whole and reported
        /// exactly as it is for a tree-parsed request.
        #[tokio::test]
        async fn an_error_result_is_reported_as_a_server_error() {
            let h = Harness::new().await;
            let (pending, id) = h.start(PropsSpec::new()).await;
            let error = marshal(
                &NodeBuilder::new("iq")
                    .attr("from", "s.whatsapp.net")
                    .attr("type", "error")
                    .attr("id", id.as_str())
                    .children(vec![
                        NodeBuilder::new("error")
                            .attr("code", "503")
                            .attr("text", "service-unavailable")
                            .build(),
                    ])
                    .build(),
            )
            .expect("marshal");
            let reader = h.deliver(compressed(&error)).await;
            let err = pending.await.expect("task").expect_err("a rejection");
            h.close(reader).await;
            assert!(
                matches!(err, crate::request::IqError::ServerError { code: 503, .. }),
                "{err:?}"
            );
            assert_eq!(h.client.stream_waiter_count.load(Ordering::Acquire), 0);
        }

        /// Cancelling the request removes the waiter and its count with it.
        #[tokio::test]
        async fn a_cancelled_streaming_request_leaves_no_count_behind() {
            let h = Harness::new().await;
            let (pending, _id) = h.start(PropsSpec::new()).await;
            assert_eq!(h.client.stream_waiter_count.load(Ordering::Acquire), 1);
            pending.abort();
            let _ = pending.await;
            assert_eq!(h.client.stream_waiter_count.load(Ordering::Acquire), 0);
            assert!(h.client.response_waiters_guard().is_empty());

            // And a waiter of another kind under the same id is left alone.
            let (tx, _rx) = futures::channel::oneshot::channel();
            h.client
                .response_waiters_guard()
                .try_insert_guarded("x".to_string(), ResponseWaiter::Iq(tx));
            assert!(h.client.response_waiters_guard().take_stream("x").is_none());
            assert!(!h.client.response_waiters_guard().is_empty());
        }
    }

    fn ack(attrs: &[(&'static str, &str)]) -> Node {
        attrs
            .iter()
            .fold(NodeBuilder::new("ack"), |b, (k, v)| b.attr(k, *v))
            .build()
    }

    /// The flag is what asks for a refresh. Every other ack -- which is nearly
    /// all of them -- must cost nothing beyond the attribute lookup.
    #[test]
    fn an_ack_without_the_flag_asks_for_no_refresh() {
        for attrs in [
            &[("from", "5511987650001@s.whatsapp.net")][..],
            &[
                ("from", "5511987650001@s.whatsapp.net"),
                ("refresh_lid", "false"),
            ][..],
        ] {
            let node = ack(attrs);
            assert!(
                Client::refresh_lid_peer_from_ack(&node.as_node_ref()).is_none(),
                "{attrs:?} must not request a refresh"
            );
        }
    }

    /// The peer to re-resolve is the ack's sender, not the local device: the
    /// server is telling us which mapping it disagrees with.
    #[test]
    fn a_flagged_ack_names_its_sender_as_the_peer() {
        let node = ack(&[
            ("from", "111000011112222@lid"),
            ("refresh_lid", "true"),
            ("id", "ACK-REFRESH-1"),
        ]);
        assert_eq!(
            Client::refresh_lid_peer_from_ack(&node.as_node_ref()),
            Some(Jid::new("111000011112222", wacore_binary::Server::Lid)),
        );
    }

    /// A flag with no sender names nobody to refresh.
    #[test]
    fn a_flagged_ack_without_a_sender_asks_for_no_refresh() {
        let node = ack(&[("refresh_lid", "true"), ("id", "ACK-REFRESH-2")]);
        assert!(Client::refresh_lid_peer_from_ack(&node.as_node_ref()).is_none());
    }
}
