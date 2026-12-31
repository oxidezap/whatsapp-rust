//! Client construction and connection lifecycle: connect, run, reconnect, shutdown.

use super::*;
use crate::cache_config::CacheConfig;
pub use crate::flush_scope::DrainOutcome;
use crate::keepalive::client_log;
pub use crate::msg_secret_buffer::SecretFlushReport;
use wacore::net::DisconnectReason;

/// Observations made by this invocation of terminal shutdown.
/// This is not a global durability fence: concurrent producers, callbacks,
/// detached work and other teardown invocations are not joined by this report.
/// Device and message-secret flushes have no total shutdown deadline here.
/// A host timeout does not confirm cleanup or backend I/O has stopped.
#[derive(Debug)]
#[non_exhaustive]
#[must_use = "inspect shutdown drains and persistence failures before releasing the store"]
pub struct ShutdownReport {
    /// Pre-close inbound rows/Signal durability decision. Hook failure can
    /// still mean Completed: durable replay rows remain, not successful callbacks.
    pub inbound: DrainOutcome,
    /// Tracked outbound guards drained (including cancellation), not delivery.
    pub outbound: DrainOutcome,
    /// This call's device snapshot flush, with the original storage error.
    pub device: Result<(), crate::store::error::StoreError>,
    /// Post-close permit-held inbound/Signal cache settle in this cleanup.
    pub signal_settle: DrainOutcome,
    /// Cumulative secret write failures, including earlier detached writes.
    pub message_secrets: SecretFlushReport,
}

impl ShutdownReport {
    /// Whether all reported drains completed and no persistence failure was observed.
    pub fn is_clean(&self) -> bool {
        self.inbound == DrainOutcome::Completed
            && self.outbound == DrainOutcome::Completed
            && self.signal_settle == DrainOutcome::Completed
            && self.device.is_ok()
            && self.message_secrets.failed_batches == 0
            && self.message_secrets.first_error.is_none()
    }
}

/// Observations from [`Client::logout`], not a credential-deletion report or
/// a join of the run loop, callbacks or backend owners.
#[derive(Debug)]
#[non_exhaustive]
#[must_use = "inspect deregistration and local shutdown outcomes"]
pub struct LogoutReport {
    /// The best-effort deregistration request's actual outcome.
    pub deregistration: DeregistrationOutcome,
    /// Local terminal cleanup performed by this invocation, even if IQ failed.
    pub shutdown: ShutdownReport,
}

/// Whether logout attempted and confirmed companion deregistration.
#[derive(Debug)]
#[non_exhaustive]
pub enum DeregistrationOutcome {
    /// The request was not invoked; no server confirmation was received.
    NotAttempted(DeregistrationSkipReason),
    /// The deregistration IQ returned success (not proof of credential erasure).
    Confirmed,
    /// The executor was invoked but did not confirm deregistration. This can
    /// include a local send failure; it does not prove a frame reached a server.
    Failed {
        /// Original typed IQ error, including its source chain.
        source: crate::request::IqError,
    },
}

/// Why logout did not invoke the deregistration request.
#[derive(Debug)]
#[non_exhaustive]
pub enum DeregistrationSkipReason {
    /// A registered phone is the primary account, not a companion to unlink.
    MobilePrimary,
    /// The socket was disconnected when logout checked it.
    Offline,
    /// No phone-number identity was available for the companion request.
    MissingIdentity {
        /// The original identity lookup error.
        source: ClientError,
    },
}

/// Why [`Client::run`] stopped supervising the session.
#[derive(Debug)]
#[non_exhaustive]
pub enum RunCompletionReason {
    /// A terminal shutdown was requested through `shutdown`, `logout`, or drop.
    ShutdownRequested,
    /// The current connection ended while automatic reconnection was disabled.
    /// Logout may publish this observation while its best-effort deregistration
    /// request is still in flight; the terminal shutdown latch follows that IQ.
    AutoReconnectDisabled {
        /// The final reader outcome, when a connection was established.
        connection: Option<DisconnectReason>,
        /// The final connect failure, when no connection was established.
        connect_error: Option<ConnectError>,
        /// Terminal stream or connect-failure code, when the reader captured one.
        protocol_error: Option<ProtocolTerminalReason>,
    },
    /// The supervision flag was observed cleared without a classified terminal
    /// verdict. The source may be a concurrent teardown or an internal stop,
    /// so this carries no claim about the protocol cause.
    Stopped,
    /// Another task already owns the client's read loop, whether it is the
    /// supervision loop or a directly driven connection.
    AlreadyRunning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProtocolTerminalReason {
    StreamErrorCode(u16),
    ConnectFailure(ConnectFailureReason),
    /// The authenticated server supplied an invalid primary account identity.
    /// This is a local validation failure, not a fabricated server error code.
    InvalidPrimaryIdentity,
    /// A nonempty stream-conflict type, classified without retaining its text.
    Conflict(ConflictKind),
}

/// The cause carried by a terminal stream conflict.
///
/// This classification does not prescribe credential deletion or reconnection.
/// Unknown types remain distinct from a confirmed device removal.
///
/// ```
/// use whatsapp_rust::{ConflictKind, ProtocolTerminalReason};
///
/// fn conflict_cause(reason: ProtocolTerminalReason) -> &'static str {
///     match reason {
///         ProtocolTerminalReason::Conflict(ConflictKind::Replaced) => "replaced",
///         ProtocolTerminalReason::Conflict(ConflictKind::DeviceRemoved) => "device removed",
///         ProtocolTerminalReason::Conflict(_) => "unrecognized conflict",
///         _ => "not a conflict",
///     }
/// }
/// assert_eq!(conflict_cause(ProtocolTerminalReason::Conflict(ConflictKind::Replaced)), "replaced");
/// let _: whatsapp_rust::prelude::ConflictKind = ConflictKind::Unknown;
/// let _: whatsapp_rust::client::ConflictKind = ConflictKind::Unknown;
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConflictKind {
    /// Another session replaced this stream (`replaced`).
    Replaced,
    /// This companion device was removed (`device_removed`).
    DeviceRemoved,
    /// A nonempty conflict type this client does not recognize.
    Unknown,
}

#[derive(Clone, Copy)]
enum CleanupRequest {
    Owner(Option<wacore::session_engine::lifecycle::TransportTicket>),
    Orphaned,
}

struct ConnectionEnd {
    unexpected: Option<DisconnectReason>,
    terminal_reason: Option<ProtocolTerminalReason>,
}

/// `authenticated_generation` when no connection has published one.
///
/// Not zero: that is a real generation, the one a freshly built client is on,
/// so zero would read as authenticated before anything had authenticated.
/// `connection_generation` only ever counts up, so this can never collide.
pub(crate) const NO_AUTHENTICATED_GENERATION: u64 = u64::MAX;

impl Drop for Client {
    fn drop(&mut self) {
        self.signal_shutdown_sync();
    }
}

impl Client {
    #[cfg(feature = "mobile-core")]
    pub(crate) fn primary_mobile_session(&self) -> Option<&Arc<crate::RegisteredMobileSession>> {
        self.mobile_session
            .as_ref()
            .and_then(|session| session.primary())
    }

    #[cfg(feature = "mobile-core")]
    pub(crate) fn mobile_companion_session(&self) -> Option<&Arc<crate::MobileCompanionSession>> {
        self.mobile_session
            .as_ref()
            .and_then(|session| session.companion())
    }

    pub(crate) fn is_native_mobile(&self) -> bool {
        #[cfg(feature = "mobile-core")]
        {
            self.mobile_session.is_some()
        }
        #[cfg(not(feature = "mobile-core"))]
        {
            false
        }
    }

    /// Whether this client was explicitly configured as a registered mobile primary.
    pub fn is_mobile_primary(&self) -> bool {
        #[cfg(feature = "mobile-core")]
        {
            self.primary_mobile_session().is_some()
        }
        #[cfg(not(feature = "mobile-core"))]
        {
            false
        }
    }

    fn clear_protocol_terminal_reason(&self) {
        *self
            .protocol_terminal_reason
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    pub(crate) fn record_protocol_terminal_reason(&self, reason: ProtocolTerminalReason) {
        *self
            .protocol_terminal_reason
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(reason);
    }

    fn take_protocol_terminal_reason(&self) -> Option<ProtocolTerminalReason> {
        self.protocol_terminal_reason
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
    /// WA Web `resetDelay: 30000` — only after a connection has stayed up this
    /// long is the reconnect backoff counter reset to its base.
    #[cfg(test)]
    pub(crate) const STABLE_CONNECTION_RESET: Duration =
        wacore::protocol::reconnect::STABLE_CONNECTION_RESET;

    /// How long a teardown waits for the socket to close before walking away
    /// from it.
    ///
    /// A close is a network write that shares the transport's sink with every
    /// send, so it queues behind whatever is already in flight there; on a
    /// black-holed connection that write is not refused, it is retried by the
    /// kernel until `tcp_retries2` runs out (~15 minutes on Linux). Every
    /// teardown path here runs on the caller's thread of control — the run loop
    /// for a reconnect, the application's for `shutdown()` — so an untimed
    /// close parks the whole client behind a socket the OS has not finished
    /// failing. Two seconds is far past what a live socket needs (the close
    /// frame is one small write) and far short of what a dead one costs.
    ///
    /// Walking away is safe: the transport is dropped with the connection
    /// state, and the close is best-effort anyway — the server drops a session
    /// whose socket stops answering.
    pub(crate) const TRANSPORT_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

    /// Close `transport`, bounded by [`Self::TRANSPORT_CLOSE_TIMEOUT`].
    async fn close_transport_bounded(&self, transport: &Arc<dyn crate::transport::Transport>) {
        if rt_timeout(
            &*self.runtime,
            Self::TRANSPORT_CLOSE_TIMEOUT,
            transport.disconnect(),
        )
        .await
        .is_err()
        {
            warn!(
                "Transport close did not finish in {:?}; abandoning the socket",
                Self::TRANSPORT_CLOSE_TIMEOUT
            );
        }
    }

    /// Create a runtime-validated low-level client builder.
    ///
    /// Configure dependencies with the concrete or `*_arc` setters, then call
    /// `build().await?`. Use [`ClientBuild::into_client`] for the default sync
    /// worker, or [`ClientBuild::into_parts`] to retain manual worker ownership.
    /// Version and cache settings belong to the builder, not a positional
    /// constructor; the low-level default does not start a periodic saver.
    pub fn builder() -> ClientBuilder {
        ClientBuilder::new()
    }

    pub fn shutdown_signal(&self) -> wacore::runtime::ShutdownSignal {
        self.shutdown_notifier.subscribe()
    }

    /// Synchronous flag-only equivalent of the first lines of `shutdown()`.
    /// Spawned tasks watching `is_shutting_down()` / `shutdown_notifier` exit
    /// on their next poll. Does NOT flush, close the transport, or touch
    /// persistence — prefer `shutdown()` whenever you can `await`. Exists
    /// for `Drop` impls on FFI wrappers (e.g. `WasmWhatsAppClient`) that
    /// can't run async cleanup synchronously.
    pub fn signal_shutdown_sync(&self) {
        self.publish_terminal_verdict();
        self.shutdown_notifier.notify();
        self.notify_session_state();
        #[cfg(feature = "client-lifecycle")]
        if let Some(lifecycle) = &self.lifecycle {
            lifecycle.signal_shutdown_sync();
        }
        self.notify_connection_shutdown();
    }

    pub(crate) fn connection_shutdown_signal(&self) -> wacore::runtime::ShutdownSignal {
        self.connection_shutdown
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .subscribe()
    }

    /// Fire the per-connection shutdown. Per-connection subscribers exit;
    /// the terminal shutdown_notifier is untouched so reconnects still work.
    pub(crate) fn notify_connection_shutdown(&self) {
        self.connection_shutdown
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .notify();
        // Also the session signal, because this is the one point every
        // connection ends through — planned or fatal. `handle_stream_error`
        // makes a client terminal by setting `session_state` and
        // `expected_disconnect` and then calling only this; work parked in
        // `await_connection` would otherwise wait for the run loop to unwind far
        // enough to announce it, and the invariant on `is_terminal` promises
        // better than "eventually, if some other loop gets there".
        //
        // A teardown that a reconnect follows wakes the wait for nothing, which
        // costs a state re-read and a re-park. That is the trade this notifier
        // is built for.
        self.notify_session_state();
    }

    // A canceled drain may wake the reader only if no other caller is
    // still flushing this connection. Reset fires the old signal first.
    fn defer_reader_cleanup(&self) -> impl Drop + '_ {
        let signal = {
            let connection = self
                .connection_shutdown
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let signal = connection.subscribe();
            if !signal.is_fired() {
                let owners = self.reader_drain_owners.load(Ordering::Relaxed);
                self.reader_drain_owners.store(
                    owners.checked_add(1).expect("too many concurrent drains"),
                    Ordering::Release,
                );
            }
            signal
        };
        scopeguard::guard(signal, |signal| {
            let connection = self
                .connection_shutdown
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if signal.is_fired() || self.reader_drain_owners.fetch_sub(1, Ordering::Release) != 1 {
                return;
            }
            connection.notify();
            drop(connection);
            self.notify_session_state();
        })
    }

    /// Reset the per-connection notifier. Call at the start of each new
    /// connection so subscribers registered afterwards see a fresh signal.
    /// The previous notifier's subscribers have already been woken (either
    /// by notify on disconnect, or by falling out of scope).
    pub(crate) fn reset_connection_shutdown(&self) {
        let mut connection = self
            .connection_shutdown
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        connection.notify();
        *connection = wacore::runtime::ShutdownNotifier::new();
        self.reader_drain_owners.store(0, Ordering::Release);
        self.inbound_queues().work.reopen();
        self.inbound_queues()
            .draining
            .store(false, Ordering::Release);
    }

    pub(crate) fn is_shutting_down(&self) -> bool {
        self.expected_session_disconnect(Ordering::Relaxed)
            || !self.driver_running(Ordering::Relaxed)
    }

    /// A permanent verdict, independent of whether the host has started a run
    /// loop or enabled reconnects. Local durable replay also works before run.
    pub(crate) fn is_permanently_stopped(&self) -> bool {
        self.shutdown_signal().is_fired() || self.session_state.is_terminal()
    }

    /// Whether the client is finished for good, as opposed to being between
    /// connections.
    ///
    /// [`is_shutting_down`](Self::is_shutting_down) answers both at once, which
    /// is a trap for work that outlives a connection: a planned reconnect makes
    /// it true, so anything reading it as "stop" throws itself away instead of
    /// waiting for the replacement.
    ///
    /// Built from the signals that actually mean *terminal*. The shutdown
    /// notifier is deliberately left untouched by reconnects, and it is fired by
    /// `shutdown`, `logout` and `signal_shutdown_sync`. A protocol-terminal
    /// verdict is sticky in the reconnect state even after its diagnostic reason
    /// is consumed, and cannot be undone by changing the host preference.
    ///
    /// Not `is_running` on its own: that tracks whether anything is driving the
    /// client, which a client that only connected never has, so a healthy one
    /// would look permanently stopped the moment its application expressed a
    /// reconnect preference.
    ///
    /// Every transition that can make this true fires
    /// [`session_state_notifier`](Client::session_state_notifier), because a
    /// waiter parked on a connection that is never coming has no other way to
    /// learn that it should stop.
    pub(crate) fn is_terminal(&self) -> bool {
        if self.is_permanently_stopped() {
            return true;
        }
        // The reconnect preference alone is not proof: an application may
        // disable it on a healthy connection to mean "do
        // not come back after this one ends". The internal paths that really do
        // end the session — conflict, 516, an unrecoverable connect failure —
        // always set `expected_disconnect` alongside it, so the pair is what
        // separates a policy from a verdict.
        //
        // The second half is the run loop's own exit: it stops by clearing
        // `is_running` and breaking, without firing the notifier or touching
        // `expected_disconnect`, so that pairing has to count too. It is read
        // together with a dead socket, because `is_running` is also false for a
        // direct-connect client that never started a supervision loop — and one
        // of those with a live connection is not finished, it just never had a
        // loop to end. By the time the run loop breaks, `cleanup_connection_state`
        // has already cleared `is_connected`, so the real exit still reads as one.
        !self.session_state.load(Ordering::Relaxed)
            && (self.expected_session_disconnect(Ordering::Relaxed)
                || (!self.driver_running(Ordering::Relaxed) && !self.is_socket_connected()))
    }

    /// Wake everything waiting on whether this client can still do work.
    ///
    /// Call after any store that may have flipped [`is_terminal`](Self::is_terminal)
    /// or completed authentication. Spurious calls are free: every waiter
    /// re-reads the state and parks again, so this is only ever a hint that the
    /// answer is worth asking for again.
    pub(crate) fn notify_session_state(&self) {
        self.session_state_notifier.notify(usize::MAX);
    }

    /// The reader of this client (the supervision loop, or a directly driven
    /// connection) stopping for good.
    ///
    /// A named transition rather than two stores at the branch, because the
    /// notify is not optional here and there is nowhere else to learn of it:
    /// this is the only terminal transition that fires no notifier — a later
    /// `run()` must stay possible, so the shutdown one is deliberately left
    /// alone — and announces no socket, ever again. Work parked waiting for a
    /// connection finds out here or not at all.
    pub(crate) fn stop_supervision_loop(&self) {
        self.stop_driver_state();
        self.notify_session_state();
    }

    /// Returns `true` when the client has completed its full startup: transport
    /// connected, server authenticated, and the critical app state sync settled
    /// one way or the other. This is the condition `wait_for_session_ready` uses to
    /// resolve.
    fn is_fully_ready(&self) -> bool {
        self.session_state.ready()
    }

    /// Dispatch the Connected event and notify waiters for the originating connection.
    pub(crate) async fn dispatch_connected(&self, expected_generation: u64) {
        #[cfg(feature = "client-lifecycle")]
        {
            if let Some(lifecycle) = &self.lifecycle {
                if !lifecycle.ready(expected_generation).await {
                    debug!(
                        "Skipping Connected dispatch for retired generation {expected_generation}"
                    );
                    return;
                }

                // Cleanup takes the same lock before retiring the generation, so the final
                // validation and publication form one transition with its generation bump.
                let _login_transition = self
                    .login_transition
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if !self.still_announceable(expected_generation) {
                    debug!(
                        "Skipping Connected dispatch after generation {expected_generation} retired"
                    );
                    return;
                }
                if !lifecycle.publish_ready(expected_generation, || {
                    self.publish_connected(expected_generation)
                }) {
                    debug!("Skipping Connected dispatch after lifecycle cancellation");
                }
                return;
            }
        }

        #[cfg(feature = "client-lifecycle")]
        let _login_transition = self
            .login_transition
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !self.still_announceable(expected_generation) {
            debug!("Skipping Connected dispatch after its connection retired");
            return;
        }
        self.publish_connected(expected_generation);
    }

    /// Whether `expected_generation` is still a connection worth announcing.
    ///
    /// With `client-lifecycle`, the readiness callback runs before this check
    /// and `login_transition` serializes publication with cleanup. Without
    /// that lock, cleanup can advance the generation between this check and
    /// publication, so `mark_session_ready` rechecks it inside the transition.
    ///
    /// `paused` alongside the retirement checks: a pause spends up to four
    /// seconds flushing before it closes the socket, and a post-login task
    /// finishing in that window passes its generation check and would announce a
    /// session that is being taken offline. `is_logged_in` for the case that has
    /// no flag of its own: 429 and 503 mark the session rejected inline and fall
    /// through without retiring the generation, so every other condition here
    /// still reads as a healthy connection.
    fn still_announceable(&self, expected_generation: u64) -> bool {
        self.connection_generation.load(Ordering::SeqCst) == expected_generation
            && !self.expected_session_disconnect(Ordering::Acquire)
            && !self.is_paused()
            && self.is_logged_in()
    }

    fn publish_connected(&self, expected_generation: u64) {
        if !self.mark_session_ready(expected_generation) {
            return;
        }
        wacore::telemetry::set_connected(true);
        let app_version_fallback = self
            .app_version_fallback
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        self.dispatch_guaranteed_detached(Event::Connected(
            crate::types::events::Connected::builder()
                .maybe_app_version_fallback(app_version_fallback)
                .build(),
        ));
        self.connected_notifier.notify(usize::MAX);
    }

    #[cfg(feature = "client-lifecycle")]
    pub(super) async fn shutdown_lifecycle(&self) {
        if let Some(lifecycle) = &self.lifecycle {
            let _ = lifecycle.shutdown().await;
        }
    }

    #[cfg(feature = "client-lifecycle")]
    fn request_lifecycle_shutdown(&self) {
        if let Some(lifecycle) = &self.lifecycle {
            lifecycle.request_shutdown();
        }
    }

    pub(super) fn assemble(
        runtime: Arc<dyn Runtime>,
        persistence_manager: Arc<PersistenceManager>,
        transport_factory: Arc<dyn crate::transport::TransportFactory>,
        http_client: crate::http::AnyHttpClient,
        override_version: Option<(u32, u32, u32)>,
        cache_config: CacheConfig,
        extensions: ClientExtensions,
    ) -> ClientAssembly {
        let ClientExtensions {
            #[cfg(feature = "mobile-core")]
            mobile_session,
            #[cfg(feature = "client-lifecycle")]
            lifecycle,
            #[cfg(feature = "plugins")]
            plugin_host,
            inbound_durability_hook,
            history_sync_capture_hook,
            history_sync_durability_hook,
            group_notification_durability_hook,
            custom_enc_handlers,
            retry_admission,
            decrypt_failure_admission,
            noise_cert_policy,
            additional_static_media_hosts,
            history_sync_admission,
            connect_admission,
            offline_drain_permits,
        } = extensions;
        let offline_drain_permits = resolve_offline_drain_permits(offline_drain_permits);
        let mut unique_id_bytes = [0u8; 2];
        rand::make_rng::<rand::rngs::StdRng>().fill_bytes(&mut unique_id_bytes);

        let core = ClientCore {
            event_bus: wacore::types::events::CoreEventBus::new(),
        };

        // `MajorSyncTask` queue. 8 slots, not 32: `async_channel` allocates the
        // whole ring up front (~66 B/slot), so the depth is always-resident
        // structure on every client, and this queue is empty on every idle one.
        // The producers are history-sync and app-state notifications — rare, and
        // history sync is separately concurrency-capped at 2 in the worker — so a
        // backlog deeper than 8 means the worker is wedged, in which case
        // back-pressuring a detached notification handler is the better answer
        // than buffering more of them.
        let (tx, rx) = async_channel::bounded(8);

        let device_topology = device_topology::DeviceTopology::new();
        let sent_frame_tap = Arc::new(wacore::socket::SentFrameTap::new(core.event_bus.clone()));
        let stream_waiter_count = Arc::new(AtomicUsize::new(0));
        let runtime_cache_config = RuntimeCacheConfig::from(&cache_config);
        let snapshot = persistence_manager.get_device_snapshot();
        let mobile_bootstrap_pending = snapshot.pn.is_some()
            && snapshot.mobile_session.as_ref().is_some_and(|binding| {
                binding.role == wacore::store::StoredMobileRole::Companion
                    && !binding.companion_bootstrap_complete
            });
        let this = Self {
            runtime: runtime.clone(),
            core,
            msg_secret_buffer: crate::msg_secret_buffer::MsgSecretWriteBuffer::new(
                persistence_manager.backend_lease(),
                runtime.clone(),
            ),
            wasa: std::sync::OnceLock::new(),
            persistence_manager: persistence_manager.clone(),
            media_conn: RwLock::new(None),
            media_conn_flight: Arc::new(std::sync::Mutex::new(None)),
            media_conn_seq: AtomicU64::new(0),
            #[cfg(test)]
            media_conn_test_block_store: AtomicBool::new(false),
            #[cfg(test)]
            media_conn_test_in_store: AtomicU32::new(0),
            #[cfg(test)]
            fatal_sync_outcome_gate: std::sync::Mutex::new(None),
            #[cfg(feature = "client-lifecycle")]
            login_transition: std::sync::Mutex::new(()),
            send_active_receipts: AtomicU32::new(0),
            ik_handshake_failures: AtomicU32::new(0),
            noise_cert_policy,
            #[cfg(feature = "mobile-core")]
            mobile_session,
            #[cfg(feature = "mobile-core")]
            mobile_handshake_attempts: AtomicU32::new(0),
            additional_static_media_hosts,
            shutdown_notifier: wacore::runtime::ShutdownNotifier::new(),
            connection_shutdown: std::sync::Mutex::new(wacore::runtime::ShutdownNotifier::new()),
            reader_drain_owners: AtomicU32::new(0),
            protocol_terminal_reason: std::sync::Mutex::new(None),
            #[cfg(feature = "client-lifecycle")]
            lifecycle,
            #[cfg(feature = "plugins")]
            plugin_host,
            stats: Arc::new(wacore::stats::SessionStats::new()),

            transport: Arc::new(Mutex::new(None)),
            transport_events: Mutex::new(None),
            transport_factory,
            noise_socket: Arc::new(std::sync::Mutex::new(None)),

            response_waiters: Arc::new(std::sync::Mutex::new(
                ResponseWaiterMap::with_stream_counter(Arc::clone(&stream_waiter_count)),
            )),
            stream_waiter_count,
            media_reuploads: std::sync::Mutex::new(HashMap::new()),
            node_waiters: Arc::new(std::sync::Mutex::new(Vec::new())),
            node_waiter_count: Arc::new(AtomicUsize::new(0)),
            sent_node_waiters: Arc::new(std::sync::Mutex::new(Vec::new())),
            sent_node_waiter_count: Arc::new(AtomicUsize::new(0)),
            request_utils: wacore::request::RequestUtils::new(format!(
                "{}.{}",
                unique_id_bytes[0], unique_id_bytes[1]
            )),
            unified_session: crate::unified_session::UnifiedSessionManager::new(),

            signal_cache: {
                let signal_cache: Arc<crate::store::signal_cache::SignalStoreCache> =
                    Arc::new(cache_config.signal_cache_max_entries.map_or_else(
                        crate::store::signal_cache::SignalStoreCache::new,
                        crate::store::signal_cache::SignalStoreCache::with_max_entries,
                    ));
                signal_cache
            },
            message_processing_semaphore: std::sync::Mutex::new(MessagePermitSemaphore::drain(
                offline_drain_permits,
            )),
            message_semaphore_generation: AtomicU64::new(0),
            offline_drain_permits,
            // Coordination caches: capacity-only eviction, no TTL/TTI.
            // These hold live mutexes and channel senders; time-based eviction
            // while tasks hold references would silently break serialisation.
            // The evict_guard also blocks capacity eviction of a mutex a task is
            // holding (strong_count > 1) — evicting it would mint a second mutex
            // and let two writers race the same Signal session.
            session_locks: Cache::builder()
                .max_capacity(cache_config.session_locks_capacity.max(1))
                .evict_guard(|m| Arc::strong_count(m) <= 1)
                .build(),
            ensure_inflight: Arc::default(),
            group_metadata_inflight: Arc::default(),
            chat_lanes: Cache::builder()
                .max_capacity(cache_config.chat_lanes_capacity.max(1))
                .evict_guard(|lane: &ChatLane| Arc::strong_count(&lane.enqueue_lock) <= 1)
                .build(),
            lid_pn_cache: Arc::new(LidPnCache::with_config_on(
                &cache_config.lid_pn_cache,
                cache_config.cache_stores.lid_pn_cache.clone(),
                &runtime,
            )),
            pending_call_offers: crate::handlers::call::pending_offers::PendingOffers::default(),
            ab_props: Arc::new(wacore::store::ab_props::AbPropsCache::new()),
            lazy_caches: std::sync::OnceLock::new(),

            connection_generation: Arc::new(AtomicU64::new(0)),
            #[cfg(feature = "bench-harness")]
            bench_startup: Arc::default(),

            recent_messages: cache_config.recent_messages.build_with_ttl_on(&runtime),

            sender_key_device_cache: crate::sender_key_device_cache::SenderKeyDeviceCache::new_on(
                &cache_config.sender_key_devices_cache,
                &runtime,
            ),

            pending_device_sync: crate::pending_device_sync::PendingDeviceSync::new(),

            pending_group_device_resync: crate::send::group_repair::GroupRepair::new(),

            #[cfg(test)]
            fail_next_device_list_write: AtomicBool::new(false),

            pending_retries: Arc::new(std::sync::Mutex::new(
                crate::retry::PendingRetries::default(),
            )),

            retry_task_permits: Arc::new(async_lock::Semaphore::new(
                crate::retry::RETRY_TASK_CAPACITY,
            )),

            retry_task_saturation_drops: AtomicUsize::new(0),

            history_payload_ids: Default::default(),

            pending_lid_refreshes: Arc::new(std::sync::Mutex::new(HashSet::new())),

            message_retry_counts: cache_config
                .message_retry_counts
                .build_with_ttl_on(&runtime),

            #[cfg(feature = "metrics")]
            diag_recovery: std::sync::OnceLock::new(),

            session_recreate_history: cache_config
                .session_recreate_history
                .build_with_ttl_on(&runtime),

            resend_rate_limiter: crate::resend_rate_limiter::ResendRateLimiter::new(
                cache_config.resend_rate_limiter_capacity,
                crate::resend_rate_limiter::DEFAULT_RESEND_BURST,
                crate::resend_rate_limiter::DEFAULT_RESEND_REFILL_PER_MIN,
            ),

            undecryptable_dispatched: cache_config
                .undecryptable_dispatched
                .build_with_ttl_on(&runtime),

            dispatched_messages: crate::portable_cache::SyncTtlCache::new(
                cache_config.dispatched_messages.capacity,
                cache_config.dispatched_messages.timeout,
            )
            .on_runtime(&runtime),
            duplicate_dispatch_suppressed: AtomicU64::new(0),

            offline_sync_metrics: Arc::new(OfflineSyncMetrics {
                active: AtomicBool::new(false),
                total_messages: AtomicUsize::new(0),
                processed_messages: AtomicUsize::new(0),
                start_time: std::sync::Mutex::new(None),
            }),
            offline_batch: Arc::new(offline_resume::OfflineBatchCoordinator::new()),

            session_state: SessionState::new(true),
            pause_state_notifier: event_listener::Event::new(),
            immediate_reconnect_notifier: event_listener::Event::new(),
            pause_generation: AtomicU64::new(0),
            connection_publish: Mutex::new(()),

            needs_initial_full_sync: Arc::new(app_state::BootstrapGate::new(
                mobile_bootstrap_pending,
            )),

            app_state_processor: std::sync::OnceLock::new(),
            app_state_key_requests: Mutex::new(HashMap::new()),
            app_state_syncing: SyncInFlight::new(),
            app_state_send_lock: Mutex::new(()),
            #[cfg(test)]
            app_state_send_wait_checkpoint: std::sync::Mutex::new(None),
            catalog_owner_token: std::sync::OnceLock::new(),
            snapshot_recovery: std::sync::OnceLock::new(),
            initial_keys_synced_notifier: Arc::new(event_listener::Event::new()),
            initial_app_state_keys_received: AtomicBool::new(false),
            prekey_upload_lock: Mutex::new(()),
            signed_pre_key_rotation_lock: Mutex::new(()),
            offline_sync_notifier: event_listener::Event::new(),
            offline_sync_completed: AtomicBool::new(false),
            offline_sync_finish_started: AtomicU64::new(0),
            offline_terminal_reported: AtomicU64::new(0),
            offline_receipt_buffer: Default::default(),
            offline_receipt_epoch: AtomicU64::new(0),
            inbound_commit_batch: Default::default(),
            history_sync_activity: Arc::new(crate::sync_task::HistorySyncActivity::new()),
            outbound_flush: Arc::new(crate::flush_scope::FlushScope::new()),
            delivery_receipt_queue: std::sync::OnceLock::new(),
            inbound_queues: std::sync::OnceLock::new(),
            presence_subscriptions: std::sync::Mutex::new(HashMap::new()),
            presence_ops: Mutex::new(()),
            socket_ready_notifier: event_listener::Event::new(),
            connected_notifier: event_listener::Event::new(),
            authenticated_generation: AtomicU64::new(NO_AUTHENTICATED_GENERATION),
            session_state_notifier: event_listener::Event::new(),
            major_sync_task_sender: tx,
            pairing_cancellation_tx: Mutex::new(None),
            pairing_qr_refresh_tx: Mutex::new(None),
            pair_code_state: Mutex::new(wacore::pair_code::PairCodeState::default()),
            subsystems: subsystem::Subsystems::default(),
            signal_flush_state: AtomicU64::new(0),
            signal_flush_lifecycle: Mutex::new(()),
            offline_terminal_lock: Mutex::new(()),
            #[cfg(test)]
            signal_flush_test_failures: AtomicU32::new(0),
            #[cfg(test)]
            signal_flush_test_block: AtomicBool::new(false),
            #[cfg(test)]
            offline_terminal_gate_reached: AtomicBool::new(false),
            #[cfg(test)]
            signal_flush_test_in_attempt: AtomicU32::new(0),
            #[cfg(test)]
            app_state_key_share_prepare_test_failures: AtomicU32::new(0),
            #[cfg(test)]
            chatstate_events_built: AtomicU32::new(0),
            custom_enc_handlers,
            inbound_durability_hook: inbound_durability_hook
                .map(std::sync::OnceLock::from)
                .unwrap_or_default(),
            history_sync_durability_registration: history_sync_durability_hook
                .map(|hook| {
                    std::sync::OnceLock::from(Box::new(
                        crate::types::history_sync_durability::HistoryDurabilityRegistration::new(
                            hook,
                        ),
                    ))
                })
                .unwrap_or_default(),
            history_sync_capture_hook: history_sync_capture_hook
                .map(std::sync::OnceLock::from)
                .unwrap_or_default(),
            group_notification_durability_hook: group_notification_durability_hook
                .map(std::sync::OnceLock::from)
                .unwrap_or_default(),
            #[cfg(feature = "generated-group-notifications")]
            group_notification_facts_provider: std::sync::OnceLock::new(),
            retry_admission,
            decrypt_failure_admission,
            history_sync_admission,
            connect_admission,
            chatstate_handler_count: Arc::new(AtomicUsize::new(0)),
            pdo_pending_requests: cache_config
                .pdo_pending_requests
                .build_with_ttl_on(&runtime),
            pdo_requested: cache_config.pdo_requested.build_with_ttl_on(&runtime),
            pdo_explicit_published: AtomicBool::new(false),
            device_registry_cache: device_topology::DeviceRegistryCache::new(
                cache_config.device_registry_cache.build_typed_ttl_on(
                    cache_config.cache_stores.device_registry_cache.clone(),
                    "device_registry",
                    &runtime,
                ),
                Arc::clone(&device_topology),
            ),
            device_topology,
            device_memos_enabled: cache_config.cache_stores.device_registry_cache.is_none()
                && cache_config.cache_stores.lid_pn_cache.is_none(),
            group_devices_memo: Cache::builder()
                .max_capacity(cache_config.group_devices_memo_capacity)
                .build(),
            dm_devices_memo: Cache::builder()
                .max_capacity(cache_config.dm_devices_memo_capacity)
                .build(),
            #[cfg(test)]
            dm_devices_memo_recomputes: AtomicU64::new(0),
            device_memo_counters: DeviceMemoCounters::default(),
            // A live lane also protects recipient-tracker reset/update ordering.
            group_distribution_locks: Cache::builder()
                .max_capacity(cache_config.group_distribution_locks_capacity.max(1))
                .evict_guard(|m| Arc::strong_count(m) <= 1)
                .build(),
            skdm_warm_memo: Cache::builder()
                .max_capacity(cache_config.group_devices_memo_capacity)
                .build(),
            unsupported_ib_warnings: AtomicU8::new(0),
            synchronous_ack: false,
            // The erased arm hands back the caller's own Arc, so accessor
            // identity and single-box dispatch match the pre-typed layout;
            // only the direct arms need the forwarding wrapper.
            #[cfg(feature = "ureq-client")]
            http_client_erased: match &http_client {
                crate::http::AnyHttpClient::Erased(inner) => inner.clone(),
                _ => Arc::new(http_client.clone()),
            },
            http_client,
            override_version,
            app_version_fallback: std::sync::Mutex::new(None),
            skip_history_sync: AtomicBool::new(false),
            ab_props_fetch: AtomicBool::new(true),
            automatic_presence: AtomicBool::new(true),
            pq_follow_server: AtomicBool::new(false),
            wanted_pre_key_count: AtomicUsize::new(crate::prekeys::DEFAULT_WANTED_PRE_KEY_COUNT),
            cache_config: runtime_cache_config,
            self_weak: std::sync::OnceLock::new(),
            saver_handle: std::sync::OnceLock::new(),
            alloc_meter: std::sync::OnceLock::new(),
            raw_node_forwarding: AtomicUsize::new(0),
            decrypted_payload_forwarding: AtomicUsize::new(0),
            enc_decrypt_failed_forwarding: AtomicUsize::new(0),
            sent_frame_tap,
            stanza_interceptors: std::sync::RwLock::new(Arc::new(Vec::new())),
            stanza_interceptor_count: AtomicUsize::new(0),
            next_interceptor_id: AtomicU64::new(0),
        };

        let arc = Arc::new(this);
        // Mapping changes alter which canonical record a device lookup
        // resolves to, so LidPnCache records into the same topology tracker.
        arc.lid_pn_cache
            .attach_topology(Arc::clone(&arc.device_topology));
        let _ = arc.self_weak.set(Arc::downgrade(&arc));
        // A custom store may hold group data before the first cache read.
        arc.register_custom_group_cache();

        ClientAssembly::new(arc, rx)
    }

    pub(super) fn start_services(self: &Arc<Self>) {
        let warm_up_arc = self.clone();
        #[cfg(feature = "bench-harness")]
        let startup_task = self.bench_startup.begin();
        self.runtime
            .spawn(Box::pin(async move {
                #[cfg(feature = "bench-harness")]
                let _startup_task = startup_task;
                if let Err(e) = warm_up_arc.warm_up_lid_pn_cache().await {
                    warn!("Failed to warm up LID-PN cache: {e}");
                }
            }))
            .detach();
        // Reap rows that expired while the process was closed, without waiting
        // for a connection to reach the keepalive tick. Detached and behind the
        // store's write permit, so it neither delays construction nor races the
        // migrations the store already ran before this client existed. See
        // `Client::run_startup_maintenance`.
        self.run_startup_maintenance();
    }

    /// Run the session: connect, read the socket until the connection ends,
    /// reconnect, repeat.
    ///
    /// This is the call that reads. [`connect`](Self::connect) only establishes
    /// the socket and hands back a [`Connection`]; until that connection is
    /// driven, by this loop or by [`Connection::read_until_disconnected`], no
    /// frame is decoded and no event is emitted.
    ///
    /// Returns when the session is over for good: [`shutdown`](Self::shutdown),
    /// [`logout`](Self::logout), or a connection ending with auto-reconnect off.
    /// [`pause`](Self::pause) does not end it — the loop parks and this call
    /// keeps running until [`resume`](Self::resume) or one of the above.
    ///
    /// Preserves this loop's observed outcome, independently of shutdown reports.
    /// An optional [`crate::ConnectAdmission`] policy paces each attempt before
    /// `connect()`, including the first, without using the transport timeout.
    /// A policy stop can race another teardown: this is the branch that ended
    /// this run, not a durability report or a join of every worker.
    // Deliberately NOT instrumented: this span would live for the entire client
    // lifetime, distorting duration/throughput metrics just like the removed
    // keepalive-loop span. Identity (lid/pn) attribution comes from the
    // per-operation spans and fresh identity fields on each direct loop event.
    pub async fn run(self: &Arc<Self>) -> RunCompletionReason {
        #[cfg(feature = "client-lifecycle")]
        if let Some(lifecycle) = &self.lifecycle
            && !lifecycle.wait_until_active().await
        {
            client_log!(
                self,
                warn,
                "Client `run` rejected before construction completed."
            );
            return RunCompletionReason::ShutdownRequested;
        }
        let shutdown = self.shutdown_signal();
        if shutdown.is_fired() {
            client_log!(self, warn, "Client `run` called after shutdown.");
            return RunCompletionReason::ShutdownRequested;
        }
        let driver =
            match self.claim_driver(wacore::session_engine::lifecycle::DriveKind::Supervisor) {
                Ok(lease) => lease,
                Err(wacore::session_engine::lifecycle::LifecycleError::AlreadyDriving) => {
                    client_log!(
                        self,
                        warn,
                        "Client `run` method called while already running."
                    );
                    return RunCompletionReason::AlreadyRunning;
                }
                Err(error) => {
                    client_log!(self, error, "Client driver claim failed: {error}");
                    return RunCompletionReason::Stopped;
                }
            };
        let _driver = scopeguard::guard(driver, |lease| self.cancel_driver(lease));
        if self.session_state.is_terminal() {
            self.stop_supervision_loop();
            return RunCompletionReason::AutoReconnectDisabled {
                connection: None,
                connect_error: None,
                protocol_error: self.take_protocol_terminal_reason(),
            };
        }
        if shutdown.is_fired() {
            self.stop_driver_state();
            return RunCompletionReason::ShutdownRequested;
        }
        if self.needs_orphan_cleanup() {
            // Cancellation drops the reader's partial frame buffer. Retire its transport before redial.
            let _ =
                Box::pin(self.cleanup_connection_state_requested(CleanupRequest::Orphaned)).await;
        }
        // Count only at the attempt boundary, after admission: abandoned host
        // reservations are not reconnect attempts.
        let mut first_connect = true;
        let mut last_connect_error: Option<ConnectError> = None;
        let mut last_disconnect_reason: Option<DisconnectReason> = None;
        let mut last_protocol_reason: Option<ProtocolTerminalReason> = None;
        let mut completion = RunCompletionReason::Stopped;
        while self.driver_running(Ordering::Relaxed) {
            // The one place a pause is honoured, and it is before the attempt
            // rather than after one fails: a `pause()` can land during a
            // reconnect backoff as easily as during a live connection, and
            // either way the next thing this loop must not do is connect.
            // Parking here rather than where the connection ended is what makes
            // that true for both. `continue` re-tests `is_running`, so a
            // `shutdown()` during the pause ends the session from here.
            if self.is_paused() {
                client_log!(self, info, "Session paused; not connecting until resumed.");
                self.wait_while_paused().await;
                continue;
            }
            if let Some(admission) = &self.connect_admission {
                // Snapshot before the inline callback: even a pause/resume
                // entirely inside it invalidates this reservation.
                let pause_generation = self.pause_generation.load(Ordering::SeqCst);
                let delay = admission.delay();
                if !self
                    .wait_for_connect_admission(
                        admission.as_ref(),
                        delay,
                        pause_generation,
                        &shutdown,
                    )
                    .await
                {
                    if self.is_paused()
                        || self.pause_generation.load(Ordering::SeqCst) != pause_generation
                    {
                        // No attempt consumed this pause's teardown fact. Do
                        // not let it waive backoff for a later real failure.
                        self.consume_pause_exit_pending();
                        self.clear_connection_backoff_state();
                    }
                    continue;
                }
            }
            if !first_connect {
                if !self.auto_reconnect_enabled() {
                    self.stop_supervision_loop();
                    completion = RunCompletionReason::AutoReconnectDisabled {
                        connection: last_disconnect_reason,
                        connect_error: last_connect_error,
                        protocol_error: last_protocol_reason,
                    };
                    break;
                }
                self.stats.record_reconnect();
            }
            first_connect = false;
            last_connect_error = None;
            last_disconnect_reason = None;
            *self
                .protocol_terminal_reason
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
            self.clear_expected_session_disconnect();

            match self.connect().await {
                Err(connect_err) => {
                    wacore::telemetry::connect("fail");
                    match &connect_err {
                        // The loop is about to exit on the same shutdown, so this
                        // is the teardown reporting itself, not a failure.
                        ConnectError::Shutdown => {
                            client_log!(
                                self,
                                debug,
                                "Connect abandoned, the client is shutting down."
                            );
                        }
                        // The other requested refusal, and the same shape: the
                        // loop is about to park on the pause that caused it, so
                        // this is the teardown reporting itself.
                        ConnectError::Paused => {
                            client_log!(self, debug, "Connect abandoned, the session is paused.");
                            // Retracted by a pause, so no backoff is owed even
                            // if a resume has already cleared the flag this
                            // branch cannot see any more.
                            self.mark_pause_exit_pending();
                        }
                        ConnectError::Handshake(e) if e.is_transient() => {
                            client_log!(
                                self,
                                debug,
                                "Transient connect failure, will retry: {connect_err:#}"
                            );
                        }
                        // `{:#}` on a thiserror enum prints only its own message and
                        // drops `#[source]`, which is where the real cause lives.
                        _ => client_log!(
                            self,
                            error,
                            "Failed to connect: {}. Will retry...",
                            connect_chain(&connect_err)
                        ),
                    }
                    last_connect_error = Some(connect_err);
                    last_protocol_reason = self.take_protocol_terminal_reason();
                }
                Ok(connection) => {
                    wacore::telemetry::connect("ok");
                    let end = connection.read_until_disconnected_with_outcome().await;
                    last_disconnect_reason = end.unexpected;
                    last_protocol_reason = end.terminal_reason;
                }
            }

            // The application having asked this client to stop, which
            // `expected_disconnect` cannot answer on its own — twice over. The
            // post-pairing 515 sets that flag too, and every attempt *clears* it
            // at the top of this loop, so a `shutdown()` landing during the
            // attempt (a window as wide as the 20s connect timeout) leaves no
            // trace in it at all. Left to it, the loop announced a reconnect
            // that the shutdown had already ruled out, then fell straight out of
            // the `while` — the log claiming the opposite of what had happened.
            //
            // Asked instead from the two signals a per-attempt reset cannot
            // reach: the shutdown latch, set once and never cleared by
            // `shutdown`, `logout` and `signal_shutdown_sync`, and
            // `is_running`, this loop's own stop condition. The trailing pair is
            // the same question at the ordering the flags are published in — the
            // Acquire pairs with the Release in `publish_terminal_verdict`,
            // which clears the reader flag *before* publishing the verdict, so a
            // verdict read here guarantees the cleared flag is visible to the
            // load beside it. That covers the window where the stores have
            // landed but the latch's notify has not.
            //
            // What is left is a `shutdown()` that *begins* after this question
            // has been answered, and no check placed earlier can observe one:
            // the lines below report the state at the moment they are written,
            // which is all a log can do. The loop is still correct there — the
            // `while` condition, and the shutdown the backoff races, both see
            // it — so the cost is one already-stale line, not a session that
            // fails to end.
            let reconnect = wacore::protocol::reconnect::reconnect_action(
                shutdown.is_fired()
                    || !self.driver_running(Ordering::Relaxed)
                    || (self.expected_session_disconnect(Ordering::Acquire)
                        && !self.driver_running(Ordering::Relaxed)),
                false,
            );
            if reconnect == wacore::protocol::reconnect::ReconnectAction::Stop {
                self.clear_connection_backoff_state();
                client_log!(
                    self,
                    info,
                    "Disconnect requested, shutting down without reconnecting."
                );
                completion = RunCompletionReason::ShutdownRequested;
                break;
            }

            if !self.session_state.load(Ordering::Relaxed) {
                client_log!(self, info, "Auto-reconnect disabled, shutting down.");
                self.stop_supervision_loop();
                completion = RunCompletionReason::AutoReconnectDisabled {
                    connection: last_disconnect_reason,
                    connect_error: last_connect_error,
                    protocol_error: last_protocol_reason,
                };
                break;
            }

            // Registered before the expected-disconnect flag is read, for the
            // same edge-trigger reason as `pause_changed` below: a
            // `reconnect_immediately()` that sets the flag just after this read
            // fires its notify later, after its teardown, and only a listener
            // that already exists catches it. Without one the loop parks for a
            // delay the caller asked it to skip.
            let immediate_reconnect = self.immediate_reconnect_notifier.listen();

            // If this was an expected disconnect (e.g., 515 after pairing), reconnect immediately
            if wacore::protocol::reconnect::reconnect_action(
                false,
                self.expected_session_disconnect(Ordering::Relaxed),
            ) == wacore::protocol::reconnect::ReconnectAction::Immediate
            {
                self.clear_connection_backoff_state();
                client_log!(
                    self,
                    info,
                    "Expected disconnect (e.g., 515), reconnecting immediately..."
                );
                continue;
            }

            // Registered before the pause state is read, not at the `select!`
            // below: `event_listener` is edge-triggered, so a pause and resume
            // that both land in the gap between the read and a later
            // registration are lost, and the loop then serves a delay of up to
            // the 900s cap that `resume` promised it would not.
            let pause_changed = self.pause_state_notifier.listen();

            // A `pause()` is what ended this connection, so no backoff is owed
            // and none is announced: the wait belongs to the park at the top of
            // the loop, and computing a delay here would only log a reconnect
            // time that a resume is free to beat.
            //
            // Read as a one-shot fact about the connection that just ended, not
            // as current state: `pause()` returns once the socket is closed,
            // which is before this loop has finished unwinding, so a `resume()`
            // in that window would otherwise leave this reading `paused` as
            // false and charging the ordinary backoff for a teardown the
            // application requested.
            if self.consume_pause_exit_pending() || self.is_paused() {
                self.clear_connection_backoff_state();
                continue;
            }

            let Some((delay, error_count)) = self.next_reconnect_delay() else {
                continue;
            };
            client_log!(
                self,
                info,
                "Will attempt to reconnect in {:?} (attempt {})",
                delay,
                error_count + 1
            );
            // Race the wait against the terminal shutdown: the loop only tests
            // `is_running` at the top, so a bare sleep would hold a shutdown
            // unobserved for as long as the backoff runs — up to the 900s cap,
            // which a 429 reaches in a couple of stream errors. Falling through
            // is the whole fix; the loop condition handles the exit.
            //
            // Fresh listener per iteration (event_listener is edge-triggered);
            // `shutdown` itself is subscribed once above and holds the notifier
            // alive. Deliberately NOT `connection_shutdown_signal()`: that one
            // fires on every disconnect the loop is here to reconnect from, so
            // watching it would collapse the backoff instead of interrupting it.
            let shutdown_fired = wacore::runtime::wait_for_shutdown(&shutdown);
            let reconnect_disabled = self.wait_for_auto_reconnect_disabled();
            let immediate_reconnect =
                self.wait_for_unpenalized_immediate_reconnect(immediate_reconnect);
            // Third arm for the pause state, on the listener registered
            // above. `pause()` landing here must not wait out a delay before
            // parking, and `resume()` must not wait one out at all — the
            // contract is that a pause owes no backoff, and the cap is 900s.
            // A bare session-state notification must not complete this arm:
            // every teardown fires it and would collapse the backoff. The
            // separate policy future filters those hints, completing only when
            // reconnect is disabled. This arm still shortens delay only on pause.
            futures::select! {
                _ = self.runtime.sleep(delay).fuse() => {}
                _ = shutdown_fired.fuse() => {
                    client_log!(self, debug, "Shutdown signalled during reconnect backoff, exiting run loop.");
                }
                _ = reconnect_disabled.fuse() => {
                    self.stop_supervision_loop();
                    completion = RunCompletionReason::AutoReconnectDisabled {
                        connection: last_disconnect_reason,
                        connect_error: last_connect_error,
                        protocol_error: last_protocol_reason,
                    };
                    break;
                }
                _ = pause_changed.fuse() => {
                    client_log!(self, debug, "Pause state changed during reconnect backoff, re-reading it.");
                }
                // The application asked to skip the backoff while it was
                // already running, and no server penalty stands behind it (see
                // `wait_for_unpenalized_immediate_reconnect`). Forgiven the same
                // way the expected-disconnect branch above forgives it; the top
                // of the loop still honours a pause and any installed admission
                // policy before dialling. The reset itself happened in that
                // future, under the same lock as its penalty check.
                _ = immediate_reconnect.fuse() => {
                    client_log!(self, info, "Immediate reconnect requested during reconnect backoff, reconnecting now.");
                }
            }
        }
        #[cfg(feature = "client-lifecycle")]
        self.shutdown_lifecycle().await;
        client_log!(self, info, "Client run loop has shut down.");
        self.release_driver(scopeguard::ScopeGuard::into_inner(_driver));
        if matches!(completion, RunCompletionReason::Stopped) && shutdown.is_fired() {
            RunCompletionReason::ShutdownRequested
        } else {
            completion
        }
    }

    /// Completes on a `reconnect_immediately()` the backoff may honour, having
    /// reset that backoff.
    ///
    /// Not while a backoff penalty is pending: that delay is one the server
    /// asked for (a 429 adds five Fibonacci steps) or a manual `reconnect()`
    /// imposed, not one accrued from local failures. The callers that land here
    /// are the repeating ones (a host watchdog, a wake handler, a Reconnect
    /// button), so releasing on them would turn a rate-limit backoff into a dial
    /// per call. Such a request is ignored and the backoff runs on, which is
    /// what it did before this arm existed. The penalty clears only on the next
    /// authenticated connection, so it cannot lapse during the wait.
    async fn wait_for_unpenalized_immediate_reconnect(
        &self,
        mut listener: event_listener::EventListener,
    ) {
        loop {
            listener.await;
            // Checks the penalty and resets the backoff under one lock; see
            // `release_unpenalized_backoff`.
            if self.release_unpenalized_backoff() {
                return;
            }
            client_log!(
                self,
                debug,
                "Immediate reconnect ignored during a penalised reconnect backoff."
            );
            listener = self.immediate_reconnect_notifier.listen();
        }
    }

    async fn wait_for_auto_reconnect_disabled(&self) {
        loop {
            // Register before reading: a disable between the read and park must
            // not leave the run loop asleep for the whole backoff. Re-enabling
            // alone never cancels or shortens that backoff.
            let changed = self.session_state_notifier.listen();
            if !self.auto_reconnect_enabled() {
                return;
            }
            changed.await;
        }
    }

    /// Serve a host reservation without starting a connect attempt. Unrelated
    /// session notifications merely re-check state; unlike the backoff, this
    /// wait may watch the session notifier because it never collapses on an
    /// ordinary teardown wake. The generation catches a rapid pause/resume.
    async fn wait_for_connect_admission(
        &self,
        admission: &dyn crate::ConnectAdmission,
        mut delay: Duration,
        pause_generation: u64,
        shutdown: &wacore::runtime::ShutdownSignal,
    ) -> bool {
        let can_dial = || {
            !shutdown.is_fired()
                && self.driver_running(Ordering::Relaxed)
                && !self.is_paused()
                && self.pause_generation.load(Ordering::SeqCst) == pause_generation
        };
        loop {
            if !delay.is_zero() {
                let sleep = self.runtime.sleep(delay).fuse();
                let stopped = wacore::runtime::wait_for_shutdown(shutdown).fuse();
                futures::pin_mut!(sleep, stopped);
                loop {
                    // Register before checking; unrelated wakes retain this timer.
                    let changed = self.session_state_notifier.listen();
                    if !can_dial() {
                        return false;
                    }
                    futures::select! {
                        _ = sleep => break,
                        _ = stopped => return false,
                        _ = changed.fuse() => {}
                    }
                }
            }
            if !can_dial() {
                return false;
            }
            // Keep the reservation and pause generation across extensions.
            // Calling delay() again would book another slot in host budgets.
            delay = admission.recheck();
            if delay.is_zero() {
                return can_dial();
            }
        }
    }

    /// Open one connection and hand it back for the caller to read.
    ///
    /// The handshake is done when this returns and that is all it does: the
    /// server's frames queue in the transport channel until the returned
    /// [`Connection`] is driven. [`run`](Self::run) is that read plus the
    /// reconnect loop, and is what a session normally wants.
    ///
    /// This used to resolve to `Result<(), ConnectError>`, and a caller that
    /// awaited it and then waited for events waited forever. The old call is
    /// now an `unused_must_use`:
    ///
    /// ```compile_fail
    /// #![deny(unused_must_use)]
    /// # use std::sync::Arc;
    /// # use whatsapp_rust::{Client, ConnectError};
    /// # async fn before(client: &Arc<Client>) -> Result<(), ConnectError> {
    /// client.connect().await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// ```no_run
    /// # use std::sync::Arc;
    /// # use whatsapp_rust::{Client, ConnectError};
    /// # async fn after(client: &Arc<Client>) -> Result<(), ConnectError> {
    /// client.connect().await?.read_until_disconnected().await;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// Boxed barrier: see [`crate::bot::Bot::run`]. Coroutines are LocalCopy
    /// across crates, so consumers awaiting the connect graph directly would
    /// re-codegen it; the box makes them poll through a vtable instead.
    pub async fn connect(self: &Arc<Self>) -> Result<Connection<'_>, ConnectError> {
        #[cfg(feature = "client-lifecycle")]
        if let Some(lifecycle) = &self.lifecycle
            && !lifecycle.wait_until_active().await
        {
            return Err(ConnectError::NotActivated);
        }
        // Same refusal `run` makes: a shutdown is published once and for good,
        // and a connection established after it would be one the application
        // has already been told does not exist. A new client is the way back.
        if self.shutdown_signal().is_fired() || self.session_state.is_terminal() {
            return Err(ConnectError::Shutdown);
        }
        // A pause is a standing instruction that no connection exists, and it
        // has to bind the act of connecting rather than the loop that calls it:
        // a flag only the loop consults is one an in-flight attempt can outrun,
        // publishing a live socket for a client the application has parked.
        // Refused here and re-read at every step below, `pause()` means what it
        // says. Not final, unlike a shutdown — `resume()` lifts it.
        if self.is_paused() {
            return Err(ConnectError::Paused);
        }
        self.connect_boxed().await
    }

    /// Why this connection attempt must not go on, if it must not.
    ///
    /// Re-asked at each checkpoint and under the publication lock. Shutdown
    /// also interrupts network waits, while pause generations must survive a
    /// pause/resume pair that completes during an attempt.
    fn connect_refusal(&self, attempt_pause_generation: u64) -> Option<ConnectError> {
        if self.shutdown_signal().is_fired() || self.session_state.is_terminal() {
            return Some(ConnectError::Shutdown);
        }
        // The generation, not just the flag: a `pause()` and `resume()` that
        // both complete while this attempt is awaiting its handshake leave every
        // level-triggered read of the flag saying `false`, and the attempt sails
        // on — carrying an `outbound_flush` scope it reopened before the pause
        // closed, so its receipts, retries and transport acks would be dropped
        // for the life of the connection. An attempt that spanned a pause is not
        // the connection the resume asked for; the next one is.
        if self.is_paused()
            || self.pause_generation.load(Ordering::SeqCst) != attempt_pause_generation
        {
            return Some(ConnectError::Paused);
        }
        None
    }

    #[inline(never)]
    fn connect_boxed(
        self: &Arc<Self>,
    ) -> wacore::runtime::BoxFuture<'_, Result<Connection<'_>, ConnectError>> {
        Box::pin(self.connect_graph())
    }

    /// One connection from its first frame to its teardown: read until the
    /// socket ends, clear the connection state, and announce an end nobody
    /// asked for. Shared by [`run`](Self::run)'s loop body and by the
    /// single-connection [`Connection::read_until_disconnected`], so the two
    /// cannot drift on what a connection ending means.
    async fn drive_connection_with_outcome(self: &Arc<Self>) -> ConnectionEnd {
        let owner = self.connection_owner();
        // Started here rather than at the end of connect: its ping goes through
        // `can_reach_server`, so a tick taken before anything reads is refused
        // as NotConnected, which the loop classifies as fatal and exits on,
        // leaving the connection with no idle ping and no dead-socket watchdog.
        //
        // It only covers the connection until it logs in: `<success>` moves the
        // generation on, which retires this loop, and starts the one that runs
        // for the rest of the connection (see `handle_success`).
        self.spawn_keepalive(self.connection_generation.load(Ordering::Acquire));

        let loop_result = self.read_messages_loop().await;
        // Consume intentional_reconnect on EVERY exit, reading it AFTER the loop
        // ends (reconnect() sets it while the loop runs, then tears down via the
        // shutdown signal — the Expected path). Consuming it only on some paths
        // left it stale for the next connection, misclassifying the next genuine
        // disconnect as intentional and swallowing its Disconnected event.
        let intentional = self.consume_intentional_session_disconnect();
        // Consumed on every exit, like intentional above: a close cause left
        // standing would be inherited by the next connection.
        let (close_cause, stream_error_code) = self.take_close_cause_with_stream_error();
        // Some(reason) = unexpected disconnect worth a `Disconnected` event; the
        // reason distinguishes a routine server recycle from a real failure so
        // consumers don't have to.
        let terminal_reason = self.take_protocol_terminal_reason();
        // The pending SDK-local outcome shares the lifecycle lock with
        // generation retirement. A replaced driver's owner cannot consume it.
        #[cfg(feature = "mobile-core")]
        let primary_app_state_failure = {
            let state = self
                .session_state
                .lifecycle_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.connection_owner() == owner
                && self
                    .session_state
                    .status
                    .fetch_and(!SessionState::PRIMARY_APP_STATE_FAILURE, Ordering::Relaxed)
                    & SessionState::PRIMARY_APP_STATE_FAILURE
                    != 0
        };
        #[cfg(not(feature = "mobile-core"))]
        let primary_app_state_failure = false;
        let unexpected_disconnect = if primary_app_state_failure {
            if self.expected_session_disconnect(Ordering::Relaxed) || intentional {
                None
            } else {
                Some(DisconnectReason::PrimaryAppStateInitializationFailed)
            }
        } else {
            match loop_result {
                Ok(node_io::ReadLoopExit::Expected) => {
                    if close_cause != wacore::session_engine::lifecycle::CloseCause::Unmarked
                        && !self.expected_session_disconnect(Ordering::Relaxed)
                        && !intentional
                    {
                        // The loop exits through the per-connection shutdown
                        // the stream-error handler or watchdog fired, so
                        // report it instead of swallowing it, with the
                        // stream error code when that is what retired it.
                        Some(match stream_error_code {
                            Some(code) => DisconnectReason::StreamError {
                                code: code.map(|code| code.to_string()),
                            },
                            None => DisconnectReason::Unknown,
                        })
                    } else {
                        debug!("Message loop exited gracefully (expected disconnect).");
                        None
                    }
                }
                Ok(node_io::ReadLoopExit::ServerRecycle(reason)) => {
                    if self.expected_session_disconnect(Ordering::Relaxed) || intentional {
                        debug!("Message loop exited during expected disconnect.");
                        None
                    } else {
                        // read_messages_loop already logged this at info; a clean
                        // recycle stays quiet here too.
                        Some(reason)
                    }
                }
                Err(e) => {
                    if self.expected_session_disconnect(Ordering::Relaxed) || intentional {
                        debug!("Message loop exited during expected disconnect.");
                        None
                    } else {
                        // read_messages_loop already logged the cause at warn; keep
                        // this at debug to avoid double-reporting.
                        debug!("Message loop exited, will reconnect if enabled: {e:#}");
                        Some(e.into_reason())
                    }
                }
            }
        };

        self.cleanup_connection_state_requested(CleanupRequest::Owner(owner))
            .await;

        // Dispatch after cleanup so handlers see cleared connection state.
        if let Some(reason) = unexpected_disconnect.clone() {
            self.dispatch_guaranteed_detached(Event::Disconnected(
                crate::types::events::Disconnected::builder()
                    .reason(reason)
                    .build(),
            ));
        }
        ConnectionEnd {
            unexpected: unexpected_disconnect,
            terminal_reason,
        }
    }

    /// Hand a connection to a test without a server to handshake with.
    #[cfg(test)]
    pub(crate) fn connection_for_test(self: &Arc<Self>) -> Connection<'_> {
        Connection { client: self }
    }

    /// Both terminal shutdown publishers also fire the session wake. Share
    /// that wake with connected work instead of retaining another lazy event
    /// for a temporary connect wait. Register before the final sticky check;
    /// pause, readiness and reconnect hints must only cause a re-check.
    async fn wait_for_connect_shutdown(&self, shutdown: &wacore::runtime::ShutdownSignal) {
        while !shutdown.is_fired() {
            let changed = self.session_state_notifier.listen();
            if shutdown.is_fired() {
                return;
            }
            changed.await;
        }
    }

    // err(level = "warn", ...): run()'s caller already classifies failures here itself
    // (debug! for a transient HandshakeError worth a quiet retry, error! otherwise — see
    // run()'s connect_err handling) — the default ERROR level on this span ignored that
    // and turned every transient handshake retry into its own GlitchTip issue. A genuine
    // failure still surfaces via that caller's error! call, independent of this span's level.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.conn.connect",
            level = "info",
            skip_all,
            fields(lid = tracing::field::Empty, pn = tracing::field::Empty),
            err(level = "warn", Debug)
        )
    )]
    async fn connect_graph(self: &Arc<Self>) -> Result<Connection<'_>, ConnectError> {
        // Persisted role is checked on every reconnect, before version or transport I/O.
        if self
            .persistence_manager
            .get_device_snapshot()
            .mobile_session
            .is_some()
            != self.is_native_mobile()
        {
            return Err(ConnectError::InvalidSessionRole);
        }
        #[cfg(feature = "mobile-core")]
        if let Some(session) = &self.mobile_session {
            session
                .validate_device(&self.persistence_manager.get_device_snapshot())
                .map_err(handshake::HandshakeError::Mobile)?;
            let clock = self
                .runtime
                .instance_clock()
                .ok_or(handshake::HandshakeError::Mobile(
                    wacore::mobile::MobileSessionError::MissingClock,
                ))?;
            let reading = clock.reading().map_err(|_| {
                handshake::HandshakeError::Mobile(
                    wacore::mobile::MobileSessionError::MalformedClock,
                )
            })?;
            if reading.wall_time_millis() < 0 {
                return Err(handshake::HandshakeError::Mobile(
                    wacore::mobile::MobileSessionError::MalformedClock,
                )
                .into());
            }
        }

        #[cfg(feature = "tracing")]
        self.record_identity_on_current_span("wa.conn.connect", module_path!());

        let attempt = self.begin_connection_attempt()?;
        let _guard = scopeguard::guard(attempt, |ticket| self.finish_connection_attempt(ticket));
        #[cfg(feature = "mobile-core")]
        if self.is_native_mobile() {
            let flush = self.persistence_manager.flush().fuse();
            let shutdown = self.shutdown_signal();
            let stopped = wacore::runtime::wait_for_shutdown(&shutdown).fuse();
            futures::pin_mut!(flush, stopped);
            futures::select_biased! {
                _ = stopped => return Err(ConnectError::Shutdown),
                result = flush => result.map_err(ConnectError::Persistence)?,
            }
        }
        #[cfg(feature = "mobile-core")]
        if let Some(session) = self.primary_mobile_session() {
            self.ensure_primary_app_state_key(session.app_state_key())
                .await?;
        }

        self.clear_protocol_terminal_reason();
        let _t = wacore::telemetry::timer(wacore::telemetry::CONNECT_DURATION);
        // Read once, compared at every checkpoint below: this is the attempt's
        // claim to belong to the current pause era.
        let attempt_pause_generation = self.pause_generation.load(Ordering::SeqCst);

        // Reset login state for new connection attempt. This ensures that
        // handle_success will properly process the <success> stanza even if
        // a previous connection's post-login task bailed out early.
        self.invalidate_session_authentication();
        self.clear_session_readiness();
        // The retired connection's verdict, not this one's. Inherited, it makes
        // the read loop exit on the first frame it decodes and `handle_success`
        // refuse the login. `run` already clears it before each attempt; a
        // caller driving connections itself has nowhere else to learn of it.
        self.clear_expected_session_disconnect();
        // Under the same lock as the teardown's resets: the previous
        // connection's finisher is detached and can still be publishing, and
        // its writes must not interleave with the state this attempt is
        // establishing.
        //
        // Runs before the flags it reads are cleared below. Teardown normally
        // reported the interruption already and this is a no-op; it covers the
        // paths that reach a new attempt without one. The current generation
        // is the right stamp here: this connection has not logged in yet, so
        // its own drain arms at a higher one.
        let terminal_gate = self.offline_terminal_lock.lock().await;
        self.abandon_offline_sync_if_interrupted(
            self.connection_generation.load(Ordering::Acquire),
        );
        self.offline_sync_completed.store(false, Ordering::Relaxed);
        self.clear_offline_receipt_buffer();
        // Uncommitted batch entries were never acked; the server redelivers
        // them on this fresh connection. The cache decision is coupled to the
        // drop: entries present here mean their cache-only ratchet advances
        // have no rows (e.g. a stanza that outlived the teardown settle and
        // enqueued late), and flushing those later would make each redelivery
        // an ackable duplicate — so the cache falls with them. With nothing
        // dropped, anything resident is state a failed teardown flush
        // deliberately retained (committed/acked, never redelivered) for the
        // next successful flush to persist.
        if self.inbound_commit_batch.reset() {
            log::warn!(
                "connect: dropping unflushed Signal state along with late uncommitted drain entries"
            );
            self.signal_cache.clear().await;
        }
        self.offline_batch.reset();
        drop(terminal_gate);
        self.outbound_flush.reopen();

        // WA Web: both MQTT and DGW transports use a 20s connect timeout.
        // Without this, a dead network blocks on the OS TCP SYN timeout (~60-75s).
        // Version fetch is also wrapped so a hung HTTP request doesn't block connect().
        let version_future = rt_timeout(&*self.runtime, TRANSPORT_CONNECT_TIMEOUT, async {
            if self.is_native_mobile() {
                return Ok(None);
            }
            crate::version::resolve_and_update_version_on(
                &self.persistence_manager,
                &self.http_client,
                self.override_version,
                &self.runtime,
            )
            .await
        });
        // Retain a completed transport while the version fetch is pending so
        // cancellation can explicitly close it before dropping the attempt.
        let mut opened_transport = None;
        let transport_future = async {
            let result = rt_timeout(
                &*self.runtime,
                TRANSPORT_CONNECT_TIMEOUT,
                self.transport_factory.create_transport(),
            )
            .await;
            if let Ok(Ok((transport, _))) = &result {
                opened_transport = Some(transport.clone());
            }
            result
        };

        if self.is_native_mobile() {
            debug!("Connecting registered mobile transport with explicit application version");
        } else {
            debug!("Connecting WebSocket and fetching latest client version in parallel...");
        }
        let shutdown = self.shutdown_signal();
        let connected = {
            let connecting = futures::future::join(version_future, transport_future).fuse();
            let stopped = self.wait_for_connect_shutdown(&shutdown).fuse();
            futures::pin_mut!(connecting, stopped);
            futures::select_biased! {
                _ = stopped => None,
                result = connecting => Some(result),
            }
        };
        let Some((version_result, transport_result)) = connected else {
            if let Some(transport) = opened_transport {
                self.close_transport_bounded(&transport).await;
            }
            return Err(ConnectError::Shutdown);
        };

        let version_fallback = match version_result {
            Ok(resolved) => resolved.map_err(|error| {
                ConnectError::Version(wacore::error::BoxedErrorSource::new(error))
            })?,
            // A source that hangs until the timeout is unreachable, just more
            // slowly, so it settles for the same fallback a refused one does
            // rather than failing the connect a blocked host would survive.
            Err(_) if self.is_native_mobile() => {
                return Err(ConnectError::Timeout {
                    stage: ConnectStage::VersionFetch,
                    timeout: TRANSPORT_CONNECT_TIMEOUT,
                });
            }
            Err(_) => crate::version::fallback_for_unreachable_source(
                &self.persistence_manager.get_device_snapshot(),
            )
            .ok_or(ConnectError::Timeout {
                stage: ConnectStage::VersionFetch,
                timeout: TRANSPORT_CONNECT_TIMEOUT,
            })
            .map(Some)?,
        };
        *self
            .app_version_fallback
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = version_fallback;
        let (transport, mut transport_events) = transport_result
            .map_err(|_| ConnectError::Timeout {
                stage: ConnectStage::Transport,
                timeout: TRANSPORT_CONNECT_TIMEOUT,
            })?
            .map_err(ConnectError::Transport)?;
        debug!("Client version selected and transport connection established.");

        // The check in `connect` cannot stand for the whole attempt: a version
        // fetch, a transport and a handshake are awaited after it, and a
        // shutdown landing in that window would otherwise be published over.
        // Re-read before each remaining step, and hand back the socket opened
        // for a client that is no longer there.
        if let Some(refusal) = self.connect_refusal(attempt_pause_generation) {
            self.close_transport_bounded(&transport).await;
            return Err(refusal);
        }

        let handshake_result = {
            let handshaking = async {
                #[cfg(feature = "mobile-core")]
                if let Some(session) = &self.mobile_session {
                    let attempt = self
                        .mobile_handshake_attempts
                        .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                            current.checked_add(1)
                        })
                        .map_err(|_| {
                            handshake::HandshakeError::Mobile(
                                wacore::mobile::MobileSessionError::InvalidProfile(
                                    "mobile_handshake_attempts_exhausted",
                                ),
                            )
                        })?;
                    return handshake::do_mobile_handshake_for_session(
                        self.runtime.clone(),
                        &self.persistence_manager,
                        transport.clone(),
                        &mut transport_events,
                        crate::socket::noise_socket::SendObservers::with_stats(self.stats.clone())
                            .with_sent_frames(self.sent_frame_tap.clone()),
                        session.view(),
                        attempt,
                    )
                    .await;
                }
                handshake::do_handshake_with_cert_policy(
                    self.runtime.clone(),
                    &self.persistence_manager,
                    &self.ik_handshake_failures,
                    transport.clone(),
                    &mut transport_events,
                    crate::socket::noise_socket::SendObservers::with_stats(self.stats.clone())
                        .with_sent_frames(self.sent_frame_tap.clone()),
                    self.noise_cert_policy,
                )
                .await
            }
            .fuse();
            let stopped = self.wait_for_connect_shutdown(&shutdown).fuse();
            futures::pin_mut!(handshaking, stopped);
            futures::select_biased! {
                _ = stopped => None,
                result = handshaking => Some(result),
            }
        };
        let Some(handshake_result) = handshake_result else {
            self.close_transport_bounded(&transport).await;
            return Err(ConnectError::Shutdown);
        };
        let noise_socket = match handshake_result {
            Ok(socket) => socket,
            Err(e) => {
                self.close_transport_bounded(&transport).await;
                return Err(e.into());
            }
        };

        if let Some(refusal) = self.connect_refusal(attempt_pause_generation) {
            self.close_transport_bounded(&transport).await;
            return Err(refusal);
        }

        // Fresh per-connection shutdown so subscribers registered during this
        // connection see a clean signal; the previous notifier was already
        // fired on the prior cleanup_connection_state.
        self.reset_connection_shutdown();

        // Invalidated before the socket is published, not after `<success>`
        // lands. `handle_success` sets `is_logged_in` one step before it
        // increments the generation, and the value left behind by the *previous*
        // connection equals the generation still in place during that step — so
        // without this the window reads as authenticated on a generation the
        // next instruction retires. Nothing is authenticated until this
        // connection says so itself.
        self.authenticated_generation
            .store(NO_AUTHENTICATED_GENERATION, Ordering::SeqCst);

        // The final refusal, the publish and the connected flag are one section,
        // taken against `pause()`'s own capture. Checked and then published
        // without it, a pause landing between the two reads `is_connected` as
        // false and captures no transport, while this goes on to publish and
        // flag a connection nothing will ever tear down. Nothing here awaits
        // network I/O — the slot writes are the whole of it — so this is not the
        // hazard the pause/resume ordering lock was.
        let orphan = {
            let _publish = self.connection_publish.lock().await;

            *self.transport.lock().await = Some(transport);
            *self.transport_events.lock().await = Some(transport_events);
            *self.noise_socket.lock().unwrap_or_else(|p| p.into_inner()) = Some(noise_socket);

            // Nothing has been announced yet, so undoing the publish is the
            // whole retraction.
            match self.connect_refusal(attempt_pause_generation) {
                Some(refusal) => {
                    let orphan = self.transport.lock().await.take();
                    *self.transport_events.lock().await = None;
                    *self.noise_socket.lock().unwrap_or_else(|p| p.into_inner()) = None;
                    Some((orphan, refusal))
                }
                None => match self.publish_connection(attempt) {
                    Ok(()) => None,
                    Err(refusal) => {
                        let orphan = self.transport.lock().await.take();
                        *self.transport_events.lock().await = None;
                        *self.noise_socket.lock().unwrap_or_else(|p| p.into_inner()) = None;
                        Some((orphan, refusal))
                    }
                },
            }
        };
        // Closed outside the section: this one does write to the network.
        if let Some((orphan, refusal)) = orphan {
            if let Some(orphan) = orphan {
                self.close_transport_bounded(&orphan).await;
            }
            return Err(refusal);
        }

        // Notify waiters that socket is ready (before login)
        self.socket_ready_notifier.notify(usize::MAX);

        Ok(Connection { client: self })
    }

    /// Best-effort companion deregistration followed by terminal local shutdown.
    /// Registered mobile primaries perform local shutdown and retain credentials;
    /// there is no companion membership for device zero to remove.
    ///
    /// The report distinguishes skipped requests, confirmed IQ responses and
    /// failures, and retains this invocation's shutdown observations. Even a
    /// confirmed response is not evidence of erased credentials: this method
    /// does not delete keys or reset the storage backend. Cancelling the future
    /// before it returns does not guarantee that local shutdown completed.
    ///
    /// ```no_run
    /// # async fn example(client: std::sync::Arc<whatsapp_rust::Client>) {
    /// use whatsapp_rust::{DeregistrationOutcome, DeregistrationSkipReason};
    /// let report = client.logout().await;
    /// match report.deregistration {
    ///     DeregistrationOutcome::Confirmed => { /* IQ success, keys retained */ }
    ///     DeregistrationOutcome::Failed { source } => eprintln!("{source}"),
    ///     DeregistrationOutcome::NotAttempted(DeregistrationSkipReason::Offline) => {}
    ///     _ => { /* another skip reason or future outcome */ }
    /// }
    /// let local_persistence = report.shutdown.device;
    /// # }
    /// ```
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.conn.logout", level = "info", skip_all, fields(lid = tracing::field::Empty, pn = tracing::field::Empty))
    )]
    pub async fn logout(self: &Arc<Self>) -> LogoutReport {
        #[cfg(feature = "tracing")]
        self.record_identity_on_current_span("wa.conn.logout", module_path!());
        use wacore::iq::devices::RemoveCompanionDeviceSpec;

        self.session_state.store(false, Ordering::Relaxed);

        // Preserve the existing socket/identity gate, not a new authentication
        // or reachability policy. An attempt can still fail before a frame is
        // written; only a successful IQ response confirms deregistration.
        let deregistration =
            if self.is_mobile_primary()
                || self
                    .persistence_manager
                    .get_device_snapshot()
                    .mobile_session
                    .as_ref()
                    .is_some_and(|binding| binding.role == wacore::store::StoredMobileRole::Primary)
            {
                DeregistrationOutcome::NotAttempted(DeregistrationSkipReason::MobilePrimary)
            } else if !self.is_socket_connected() {
                DeregistrationOutcome::NotAttempted(DeregistrationSkipReason::Offline)
            } else {
                match self.require_pn() {
                    Err(source) => DeregistrationOutcome::NotAttempted(
                        DeregistrationSkipReason::MissingIdentity { source },
                    ),
                    Ok(jid) => match self.execute(RemoveCompanionDeviceSpec::new(&jid)).await {
                        Ok(()) => DeregistrationOutcome::Confirmed,
                        Err(source) => {
                            crate::keepalive::client_log!(
                                self,
                                warn,
                                "Failed to send logout IQ: {source}"
                            );
                            DeregistrationOutcome::Failed { source }
                        }
                    },
                }
            };

        self.core.event_bus.dispatch(Event::LoggedOut(Box::new(
            crate::types::events::LoggedOut::builder()
                .on_connect(false)
                .reason(ConnectFailureReason::LoggedOut)
                .build(),
        )));

        let shutdown = self.shutdown().await;
        LogoutReport {
            deregistration,
            shutdown,
        }
    }

    /// End this client's session for good: close the socket, stop the run
    /// loop, and flush what is still pending.
    ///
    /// The report covers SDK-owned inbound/outbound buffers and persistence.
    /// Detached [`EncHandler`] tasks are
    /// not joined or cancelled. Applications own their completion and can use
    /// [`Self::shutdown_signal`] to coordinate it.
    ///
    /// Terminal, not a pause. The shutdown it fires is published once and for
    /// all, so afterwards [`run`](Self::run) returns immediately and
    /// [`connect`](Self::connect) refuses with [`ConnectError::Shutdown`] — a
    /// new [`Client`] over the same store is the way back. That is the semantics
    /// [`logout`](Self::logout) relies on by ending with this call, and the one
    /// [`signal_shutdown_sync`](Self::signal_shutdown_sync) reproduces for
    /// `Drop`.
    ///
    /// What it does **not** offer is a session you can pick up again. To drop
    /// the current connection and have the client come back on its own, use
    /// [`reconnect`](Self::reconnect) or
    /// [`reconnect_immediately`](Self::reconnect_immediately): those leave the
    /// run loop in place, which is what makes them reversible.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.conn.shutdown", level = "info", skip_all, fields(lid = tracing::field::Empty, pn = tracing::field::Empty))
    )]
    pub async fn shutdown(self: &Arc<Self>) -> ShutdownReport {
        #[cfg(feature = "tracing")]
        self.record_identity_on_current_span("wa.conn.shutdown", module_path!());
        info!("Disconnecting client intentionally.");
        wacore::telemetry::set_connected(false);
        let _drain = self.defer_reader_cleanup();
        self.publish_terminal_verdict();
        self.shutdown_notifier.notify();
        self.notify_session_state();
        #[cfg(feature = "client-lifecycle")]
        self.request_lifecycle_shutdown();

        // Drain buffered offline receipts into the flush window before
        // closing it, so a disconnect mid-offline-sync still acks the
        // already-processed backlog (issue #571 semantics). close() only stops
        // outbound task spawns, not buffering, so a message still in flight can
        // re-buffer after this drain; those entries are dropped by the
        // connection-state reset (clear_offline_receipt_buffer) and the server
        // redelivers their messages on the next connect, where they are
        // re-acked fresh.
        //
        // Commit any accumulated drain batch first so its acks land in this
        // receipt drain. Bounded like the outbound flush below: on timeout the
        // entries simply stay unacked and the server redelivers them — and the
        // buffered receipts stay unsent too, because their SKDM/session state
        // may not be durable yet (receipting an SKDM whose sender key only
        // lives in the cache would lose it to a crash with no redelivery).
        let inbound = self
            .flush_inbound_commits_bounded(Duration::from_secs(5))
            .await;
        // Prevent late receipt producers from escaping the drain window.
        self.outbound_flush.close();
        let outbound = self
            .outbound_flush
            .flush(&*self.runtime, Duration::from_secs(5))
            .await;
        self.notify_connection_shutdown();
        self.pending_group_device_resync.clear();

        let device = self.persistence_manager.flush().await;
        if let Err(e) = &device {
            log::error!("Failed to flush device state during shutdown: {e}");
        }

        // Close after flush; cleanup may also win this race on the run loop.
        // Guard dropped first: edition 2024 keeps an `if let` scrutinee temporary alive
        // for the whole matching arm, so holding it across `disconnect()` (an untimed
        // socket write) would park `connect_internal`, which installs through this mutex.
        let transport = self.transport.lock().await.clone();
        if let Some(transport) = transport {
            self.close_transport_bounded(&transport).await;
        }
        let signal_settle = self.cleanup_connection_state().await;

        // Shutdown is terminal and logout ends here, so queued offline
        // device-sync work has no next connection to flush on. Drop it
        // rather than carry one account's queue into a dead client.
        self.pending_device_sync.clear_all();

        // The write-behind secret drain is detached; a clean exit right after
        // a capture must not lose the only copy. Sealing first degrades any
        // straggler capture (a lane worker still draining its backlog) to an
        // inline write, so nothing can land on the detached drain after the
        // final flush below and then be acked.
        self.msg_secret_buffer.seal();
        let message_secrets = self.msg_secret_buffer.flush().await;
        #[cfg(feature = "client-lifecycle")]
        self.shutdown_lifecycle().await;
        ShutdownReport {
            inbound,
            outbound,
            device,
            signal_settle,
            message_secrets,
        }
    }

    /// Drop the current connection and trigger the auto-reconnect loop.
    ///
    /// Unlike [`shutdown`](Self::shutdown), this does **not** stop the run loop. The client
    /// will reconnect automatically using the same persisted identity/store,
    /// just as it would after a network interruption. Use
    /// [`wait_for_session_ready`](Self::wait_for_session_ready) to wait for the new connection to be ready.
    ///
    /// This is useful for:
    /// - Handling network changes (e.g., Wi-Fi → cellular)
    /// - Forcing a fresh server session
    /// - Testing offline message delivery
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.conn.reconnect", level = "info", skip_all, fields(lid = tracing::field::Empty, pn = tracing::field::Empty))
    )]
    pub async fn reconnect(self: &Arc<Self>) {
        #[cfg(feature = "tracing")]
        self.record_identity_on_current_span("wa.conn.reconnect", module_path!());
        info!("Reconnecting: dropping transport for auto-reconnect.");
        #[cfg(feature = "client-lifecycle")]
        if let Some(lifecycle) = &self.lifecycle {
            lifecycle.cancel_active_scope();
        }
        wacore::telemetry::reconnect();
        self.request_manual_reconnect();

        self.teardown_for_reconnect().await;
    }

    /// Drop the current connection and skip the reconnect backoff.
    ///
    /// Unlike [`reconnect`](Self::reconnect), which introduces a deliberate offline window,
    /// this method sets the `expected_disconnect` flag so the run loop
    /// skips the backoff delay and reconnects as fast as possible. Called while
    /// the run loop is already waiting out a reconnect backoff (the connection
    /// is gone, so there is nothing to tear down), it ends that wait and resets
    /// the backoff, unless that backoff carries a penalty (a 429 rate limit, or
    /// a manual [`reconnect`](Self::reconnect)): then it is kept, and the call
    /// does not shorten it. An installed
    /// [`crate::ConnectAdmission`] policy still reserves that run-loop attempt.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.conn.reconnect_immediately", level = "info", skip_all, fields(lid = tracing::field::Empty, pn = tracing::field::Empty))
    )]
    pub async fn reconnect_immediately(self: &Arc<Self>) {
        #[cfg(feature = "tracing")]
        self.record_identity_on_current_span("wa.conn.reconnect_immediately", module_path!());
        info!("Reconnecting immediately (expected disconnect).");
        #[cfg(feature = "client-lifecycle")]
        if let Some(lifecycle) = &self.lifecycle {
            lifecycle.cancel_active_scope();
        }
        let _drain = self.defer_reader_cleanup();
        self.expect_session_disconnect();

        self.teardown_for_reconnect().await;
        // After the teardown, not before: a backoff released while this call
        // was still closing the transport could dial, and the teardown's
        // connection shutdown would then end the attempt it had just released.
        // When a live connection was torn down, the flag set above is what the
        // run loop reads; this notify then finds no listener, or at worst
        // releases one backoff of a redial that already failed, which is
        // still the immediate retry the caller asked for.
        self.immediate_reconnect_notifier.notify(usize::MAX);
    }

    /// Recycle a connection the watchdog declared dead. Unlike
    /// [`reconnect_immediately`](Self::reconnect_immediately) this is not an
    /// expected disconnect: the expected flag stays clear and the immediate
    /// notifier stays silent, so the run loop serves the reconnect backoff
    /// instead of clearing it. A server that accepts the handshake and then
    /// silences would otherwise cycle every watchdog period forever with no
    /// Fibonacci growth — WA Web returns to its retry loop here.
    pub(crate) async fn recycle_connection_unexpected(self: &Arc<Self>, generation: u64) {
        // The probe that declared this connection dead awaited without
        // observing shutdown, so by now the reader may already have ended
        // it — or a newer connection may own the client. Either way this
        // watchdog's verdict names a connection that is gone: marking the
        // close cause or tearing down would land on the wrong connection.
        if self.connection_generation.load(Ordering::Acquire) != generation
            || self.connection_shutdown_signal().is_fired()
        {
            return;
        }
        // Before the teardown, so the run loop cannot sample the backoff
        // while this connection still reads as stable.
        self.forfeit_stable_connection();
        self.mark_unexpected_close();
        self.teardown_for_reconnect().await;
    }

    async fn teardown_for_reconnect(self: &Arc<Self>) {
        // Preserve durable commits before receipts and bound every flush before
        // closing the transport, even when storage or the socket stalls.
        self.flush_inbound_commits_bounded(Duration::from_secs(2))
            .await;
        self.outbound_flush.close();
        self.outbound_flush
            .flush(&*self.runtime, Duration::from_secs(2))
            .await;
        self.notify_connection_shutdown();
        let transport = self.transport.lock().await.clone();
        if let Some(transport) = transport {
            self.close_transport_bounded(&transport).await;
        }
    }

    /// Drop the current connection and stay offline until [`resume`](Self::resume).
    ///
    /// The middle of the range between [`reconnect`](Self::reconnect), which
    /// comes back on the library's schedule, and [`shutdown`](Self::shutdown),
    /// which does not come back at all. The supervision loop started by
    /// [`run`](Self::run) stays alive and parked, so the future a caller is
    /// awaiting keeps running and the client is **not** terminal — it is between
    /// connections, on purpose, for as long as the application wants.
    ///
    /// What it guarantees: once this returns, the socket is closed, pending
    /// receipts and Signal state have been flushed on the same terms as
    /// `shutdown()`, and **no connection will be opened by anyone** until
    /// resumed. [`connect`](Self::connect) is refused with
    /// [`ConnectError::Paused`] for as long as it holds — including an attempt
    /// already in flight when this was called, which is retracted rather than
    /// published. A guarantee the run loop alone could not give: it consults
    /// its state between attempts, and an attempt can outrun that. Idempotent —
    /// pausing a paused client just tears down again.
    ///
    /// One qualification on "the socket is closed": an attempt still inside its
    /// handshake holds its transport in that future, where this call cannot
    /// reach it. That socket is closed by the attempt itself at its next
    /// refusal check, which can land just after this returns. What holds
    /// unconditionally is the part a caller can act on — no such attempt ever
    /// becomes a published, readable connection.
    ///
    /// What it does **not** do. It dispatches no
    /// [`Event::Disconnected`](crate::types::events::Event) — the application
    /// ended this connection, so the teardown is not news, the same reasoning
    /// `reconnect()` applies. It is not a protocol-level presence change: the
    /// account stays registered and other devices see nothing. And it does not
    /// override `session_state`: a client whose application has already
    /// asked it not to come back still stops when its connection ends, pause or
    /// no pause, because that is the same preference the stream errors that end
    /// a session for good are read through.
    ///
    /// Resuming reconnects like any other reconnect — new connection
    /// generation, fresh `<success>`, app state re-synced. Nothing is carried
    /// across the pause that a network drop would not also have taken.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.conn.pause", level = "info", skip_all, fields(lid = tracing::field::Empty, pn = tracing::field::Empty))
    )]
    pub async fn pause(self: &Arc<Self>) {
        #[cfg(feature = "tracing")]
        self.record_identity_on_current_span("wa.conn.pause", module_path!());
        // Deliberately NOT serialised against `resume` with a lock. The obvious
        // way to keep a resume from cutting across this teardown is to hold one
        // for the whole of it — and that parks `resume` behind an untimed
        // socket close, so a transport that never answers turns "come back on
        // my word" into a session that never comes back at all. The ordering
        // that actually mattered is the reconnect backoff, and
        // `pause_teardown_pending` below settles that as a fact about the
        // connection rather than a race between two callers.
        info!("Pausing the session: dropping the connection until resumed.");
        #[cfg(feature = "client-lifecycle")]
        if let Some(lifecycle) = &self.lifecycle {
            lifecycle.cancel_active_scope();
        }
        // One section with `connect_graph`'s publish, so this call cannot read
        // "no connection" from an attempt that is a statement away from
        // publishing one. Everything in here is a flag or a slot read; the
        // flushes and the socket close are outside it.
        let (had_connection, torn_down, owner) = {
            let _publish = self.connection_publish.lock().await;

            // Before the teardown, so the run loop cannot reach its
            // post-connection branches and start a backoff for a connection that
            // is not coming back on its own. Bumped with it, so an attempt
            // already in flight is refused at its next checkpoint whether or not
            // a resume has landed by then.
            self.pause_session_state();

            let had_connection = self.is_socket_connected();
            // `intentional_reconnect` keeps a requested drop out of
            // `Event::Disconnected`, and is set only when there is a connection
            // to consume it: with no reader running it would stand into the
            // connection *after* the resume, whose first genuine drop would then
            // go unreported.
            if had_connection {
                self.request_intentional_session_disconnect();
            }
            // Not conditional on that, though. It says "the end of this attempt
            // owes no backoff", and an attempt refused before it ever published
            // a connection owes one just as little — otherwise a pause and
            // resume that both land mid-connect leave the loop serving a delay
            // of up to the 900s cap for a retraction the application asked for.
            self.mark_pause_exit_pending();

            // Bound to the connection this call is ending, before the first
            // await. The flushes below are bounded but not instant, and a
            // `resume()` landing across them can have the run loop publish a
            // replacement into this slot — a lookup made afterwards would close
            // the connection the resume just asked for.
            let torn_down = self.transport.lock().await.clone();
            (had_connection, torn_down, self.connection_owner())
        };
        // Two audiences: `session_state_notifier` for work parked in
        // `await_connection`, which must re-read a reachability that this call
        // has just changed, and the pause notifier for a run loop sitting in a
        // reconnect backoff it should no longer be serving.
        self.notify_session_state();
        self.pause_state_notifier.notify(usize::MAX);

        // Same durable-before-receipts gate as disconnect().
        self.flush_inbound_commits_bounded(Duration::from_secs(2))
            .await;
        // Everything from here touches connection-scoped shared state, and a
        // `resume()` across the await above can have a replacement installed
        // that has already reopened the outbound scope and reset the
        // per-connection notifier for itself. Fencing unconditionally would
        // silence the connection the resume asked for — its receipts, retries
        // and transport acks rejected for the life of the connection, its
        // subscribers told to stand down. Asked under the publish section, so a
        // replacement cannot appear between the question and the act it gates.
        let fenced = {
            let _publish = self.connection_publish.lock().await;
            let ours = self.still_owns_connection(torn_down.as_ref()).await;
            if ours {
                self.outbound_flush.close();
            }
            ours
        };
        if fenced {
            self.outbound_flush
                .flush(&*self.runtime, Duration::from_secs(2))
                .await;
            // Re-asked: the drain is another await, and the notifier is the one
            // piece of this that a replacement would feel immediately.
            let _publish = self.connection_publish.lock().await;
            if self.still_owns_connection(torn_down.as_ref()).await {
                self.notify_connection_shutdown();
            }
        }

        if let Some(transport) = &torn_down {
            self.close_transport_bounded(transport).await;
        }

        // A connection nobody is reading has no `drive_connection` to run the
        // teardown behind it, and `connect()` publishes `is_connected` before
        // handing the `Connection` back — so a caller that connected directly
        // and never drove it would be left flagged connected for good, and
        // every later `connect()` refused as `AlreadyConnected`. `is_running`
        // is how the client asks whether anything is reading; when nothing is,
        // this call owns the cleanup.
        //
        // Gated on identity, not on the pause still standing: cleanup clears
        // connection state wholesale, so the question is whether the state still
        // belongs to the connection this call tore down. Asking "am I still
        // paused" instead got that wrong in both directions — it skipped the
        // cleanup after an overlapping resume, leaving a direct caller flagged
        // connected for good, and it would have run it for a replacement.
        if had_connection
            && !self.driver_running(Ordering::Relaxed)
            && self.still_owns_connection(torn_down.as_ref()).await
        {
            self.cleanup_connection_state_requested(CleanupRequest::Owner(owner))
                .await;
        }
    }

    /// Whether the connection a teardown captured is still the published one.
    ///
    /// The question every step of [`pause`](Self::pause) after its first await
    /// has to ask before touching anything connection-scoped. A `resume()` can
    /// have a replacement installed by then, and that replacement has already
    /// claimed the shared state — the outbound scope, the per-connection
    /// notifier, the connected flag — for itself.
    async fn still_owns_connection(
        &self,
        torn_down: Option<&Arc<dyn crate::transport::Transport>>,
    ) -> bool {
        match (torn_down, &*self.transport.lock().await) {
            (Some(mine), Some(published)) => Arc::ptr_eq(mine, published),
            _ => false,
        }
    }

    /// Release a [`pause`](Self::pause): the run loop reconnects at once, with
    /// no backoff owed for an offline window the application chose. An installed
    /// [`crate::ConnectAdmission`] policy still reserves the next attempt anew.
    ///
    /// Returns once the loop has been told, not once it is connected — wait for
    /// that with [`wait_for_session_ready`](Self::wait_for_session_ready). A no-op on a
    /// client that is not paused, and on one that has since been disconnected:
    /// this clears the pause, it does not undo a shutdown.
    ///
    /// Safe to call while a [`pause`](Self::pause) is still tearing down, and
    /// deliberately does not wait for one: the teardown ends in an untimed
    /// socket close, and a resume that queued behind it could be held off for
    /// as long as an unresponsive transport cared to take. "No backoff is owed"
    /// does not depend on the two being ordered — the run loop reads that from
    /// the connection that ended, not from whichever call landed first.
    pub fn resume(&self) {
        if !self.resume_session_state() {
            return;
        }
        info!("Resuming the session.");
        self.notify_session_state();
        self.pause_state_notifier.notify(usize::MAX);
    }

    /// Whether [`pause`](Self::pause) is in effect and no connection will be
    /// opened by [`run`](Self::run) until [`resume`](Self::resume).
    pub fn is_paused(&self) -> bool {
        self.session_state.status.load(Ordering::Relaxed) & SessionState::PAUSED != 0
    }

    /// Park the supervision loop for the length of a pause.
    ///
    /// Returns when the pause is released or when nothing is driving the client
    /// any more — `shutdown()` and `logout()` clear `is_running`, and the
    /// caller re-tests it, so a session ended mid-pause ends here rather than
    /// waiting for a resume that is never coming.
    ///
    /// `session_state_notifier` is the wake for both, which is why no notifier
    /// of its own is needed: every transition that changes either answer already
    /// fires it, and a wake that settles nothing simply re-parks.
    async fn wait_while_paused(&self) {
        loop {
            // Registered before the re-check, so a resume landing in the gap
            // between the two is not missed and parked-for-good.
            let changed = self.session_state_notifier.listen();
            if !self.is_paused() || !self.driver_running(Ordering::Relaxed) {
                return;
            }
            changed.await;
        }
    }

    pub(crate) async fn cleanup_connection_state(self: &Arc<Self>) -> DrainOutcome {
        self.cleanup_connection_state_requested(CleanupRequest::Owner(self.connection_owner()))
            .await
    }

    #[cfg(not(feature = "client-lifecycle"))]
    fn cleanup_connection_state_requested(
        self: &Arc<Self>,
        request: CleanupRequest,
    ) -> wacore::runtime::BoxFuture<'_, DrainOutcome> {
        Box::pin(self.run_connection_cleanup(request))
    }

    /// A pairing ref belongs to the connection that carried it.
    async fn clear_connection_scoped_pair_code(&self) {
        *self.pair_code_state.lock().await = wacore::pair_code::PairCodeState::Idle;
    }

    #[cfg(feature = "client-lifecycle")]
    fn cleanup_connection_state_requested(
        self: &Arc<Self>,
        request: CleanupRequest,
    ) -> impl Future<Output = DrainOutcome> + '_ {
        use futures::future::Either;
        if self.lifecycle.is_none() {
            return Either::Left(Box::pin(self.run_connection_cleanup(request))
                as wacore::runtime::BoxFuture<'_, DrainOutcome>);
        }
        let (completed, completion) = futures::channel::oneshot::channel();
        let client = Arc::clone(self);
        self.runtime
            .spawn(Box::pin(async move {
                let result = std::panic::AssertUnwindSafe(client.run_connection_cleanup(request))
                    .catch_unwind()
                    .await;
                let _ = completed.send(result);
            }))
            .detach();
        Either::Right(async move {
            match completion.await {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(panic)) => std::panic::resume_unwind(panic),
                Err(_) => {
                    client_log!(
                        self,
                        error,
                        "Detached connection cleanup stopped before completion"
                    );
                    DrainOutcome::Unobserved
                }
            }
        })
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.conn.cleanup", level = "debug", skip_all, fields(lid = tracing::field::Empty, pn = tracing::field::Empty)))]
    async fn run_connection_cleanup(&self, request: CleanupRequest) -> DrainOutcome {
        #[cfg(feature = "tracing")]
        self.record_identity_on_current_span("wa.conn.cleanup", module_path!());
        let _serial = self.session_state.cleanup_serial.lock().await;
        let owner = match request {
            CleanupRequest::Owner(owner) => owner,
            CleanupRequest::Orphaned => {
                if !self.needs_orphan_cleanup() {
                    return DrainOutcome::Completed;
                }
                self.connection_owner()
            }
        };
        let ticket = match self.begin_connection_cleanup(owner) {
            Ok(ticket) => ticket,
            Err(error) => {
                debug!("Connection cleanup no longer owns its target: {error}");
                return DrainOutcome::Unobserved;
            }
        };
        let _cancelled = scopeguard::guard(ticket, |ticket| self.cancel_connection_cleanup(ticket));
        let outcome = self.cleanup_connection_state_inner().await;
        self.clear_connection_scoped_pair_code().await;
        self.complete_connection_cleanup(scopeguard::ScopeGuard::into_inner(_cancelled));
        outcome
    }

    async fn cleanup_connection_state_inner(&self) -> DrainOutcome {
        #[cfg(feature = "client-lifecycle")]
        let login_transition = self
            .login_transition
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Bump the generation FIRST: it is the "this connection is over"
        // signal every per-connection loop already polls. Chat-lane workers
        // stop draining their queues (their remaining stanzas were never
        // acked and redeliver), stale finishers/timers stand down, and —
        // combined with the post-permit generation re-check in
        // process_classified_message — no decrypt can START after the
        // permit-held cache settle below, so no rowless ratchet advances can
        // dirty the cache behind teardown's back.
        let closed_generation = self.advance_session_generation();
        self.pending_group_device_resync.clear();
        #[cfg(feature = "client-lifecycle")]
        let scope_close = self.lifecycle.as_ref().map(|lifecycle| {
            let lifecycle = Arc::clone(lifecycle);
            scopeguard::guard((lifecycle, closed_generation), |(lifecycle, generation)| {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    lifecycle.close_scope(generation);
                }))
                .is_err()
                {
                    error!("Client lifecycle scope closure panicked");
                }
            })
        });
        #[cfg(feature = "client-lifecycle")]
        if let Some(lifecycle) = &self.lifecycle {
            lifecycle.cancel_scope(closed_generation);
        }
        self.notify_connection_shutdown();
        // The coalesced-flush scheduler needs no explicit reset: its state is
        // generation-scoped, so the bump above already hands ownership to the
        // next connection's first request and retires any stale worker.
        // Note: node_waiters are intentionally NOT cleared here — they are
        // cross-connection (callers may register a waiter before an action that
        // completes on a subsequent connection, e.g. after 515 reconnect).
        // sent_node_waiters ARE cleared because they match pre-encryption
        // outgoing stanzas, which are transport-scoped.
        self.clear_sent_node_waiters();
        self.invalidate_session_authentication();
        #[cfg(feature = "client-lifecycle")]
        drop(login_transition);
        self.clear_session_readiness();
        // Publish the disconnected state BEFORE draining VoIP calls (it used to be cleared only after
        // the socket teardown below): a concurrent accept()/call() setup that finishes its async work
        // in this window must see `!is_socket_connected()` and bail instead of registering/connecting a call
        // after this sweep.
        self.retire_connection();
        // Let each attached subsystem release what this connection owned.
        subsystem::on_connection_cleanup(self).await;
        // Close the socket as part of cleanup so this path is authoritative
        // even when reached via the run loop's graceful-exit flow (not just
        // `Client::shutdown()`). Transport impls make `disconnect()`
        // idempotent, so the redundant call from `Client::shutdown()` is
        // safe.
        // All three slots are cleared before the close is awaited, not after. The guard on
        // `transport` no longer spans that await, so a `connect()` racing this teardown can
        // publish its own transport, events and socket while the close is in flight; clearing
        // afterwards would strip the replacement connection instead of the one being torn down.
        let transport = self.transport.lock().await.take();
        *self.transport_events.lock().await = None;
        let noise_socket = self
            .noise_socket
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        // Stop the noise sender explicitly rather than leaving it to the last
        // `Arc` clone. Its callers hold the socket across their awaits, so a
        // send parked on a dead transport keeps the task — and the transport's
        // sink — alive well past this teardown, and the close below would then
        // queue behind a write the kernel is still retrying. Done before the
        // close for that reason, and after the caller's bounded outbound flush,
        // so nothing that was still allowed to go out is cancelled here.
        if let Some(noise_socket) = noise_socket {
            noise_socket.abort_sender();
        }
        if let Some(transport) = transport {
            self.close_transport_bounded(&transport).await;
        }
        // Authoritative point for the gauge: every disconnect (intentional or a
        // run-loop drop/reconnect) funnels through here, so shutdown()'s early
        // set is just a prompt redundant signal. (`is_connected` was already cleared above, before
        // the VoIP drain, so no task can observe is_connected==true with a cleared socket.)
        wacore::telemetry::set_connected(false);
        // Presence doesn't survive reconnects: demote presence-driven active
        // receipts (1 -> 0), leaving a forced value (2) untouched.
        let _ =
            self.send_active_receipts
                .compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire);
        // Drop per-chat lanes so workers exit via channel close. Reliable
        // (awaited) clear: a skipped invalidation would leave a stale ChatLane
        // whose worker exits on the generation check after reconnect.
        self.chat_lanes.clear().await;
        // Clear pending retries so stale keys from detached scopeguard
        // cleanup don't suppress the first retry after reconnect.
        self.pending_retries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        // `pending_lid_refreshes` is deliberately NOT cleared here. Its keys are
        // released by a `scopeguard` that runs on drop as well as on completion,
        // so a refresh whose query dies with the socket still frees its own key,
        // and there is nothing stale left to sweep. Clearing anyway would drop a
        // reservation belonging to a live task: a refresh spanning a reconnect
        // would release a key the new connection had since taken, and the peer
        // would get the duplicate query the set exists to prevent.
        // Commit any accumulated drain batch and settle the Signal cache in
        // ONE permit-held section (see teardown_inbound_commits_bounded):
        // persisting ratchet advances while dropping their uncommitted batch
        // entries — or while an old lane worker is mid-decrypt — would turn
        // redeliveries into ackable duplicates with no buffered copy.
        // Acks/events from this commit are best-effort (the socket is gone);
        // the durable hook commit is what matters. Reached on every teardown
        // path, including the run loop's unexpected read-loop exit, which
        // never goes through shutdown().
        //
        // Hold the coalesced-flush barrier across the whole settle: a stale flush
        // worker that already passed its generation check must not interleave a
        // backend write between our commit and the next connection's drain, or it
        // could persist that drain's rowless advances. The worker re-checks the
        // generation (bumped above) once it gets the gate, so it stands down.
        let flush_gate = self.signal_flush_lifecycle.lock().await;
        let mut signal_settle = if let Some(client) = self.self_weak.get().and_then(|w| w.upgrade())
        {
            client
                .teardown_inbound_commits_bounded(Duration::from_secs(5))
                .await
        } else {
            // Same class of bug as the complete_offline_sync twin: a silent
            // skip here is the acked-before-committed loss — make it loud,
            // and drop the dirty cache with the entries it covers.
            log::error!(
                "cleanup_connection_state: self_weak upgrade failed; dropping uncommitted drain entries and their unflushed Signal state"
            );
            self.signal_cache.clear().await;
            DrainOutcome::Unobserved
        };
        // Everything the drain-to-live transition also writes goes under the
        // lock the finisher publishes beneath, starting with the permit count:
        // whichever of the two wins the stamp, its writes land wholly before
        // or wholly after the other's. Outside it, a finisher that had already
        // claimed its stamp could widen the semaphore back to 64 after this
        // reset, and the next connection would drain its backlog concurrently
        // with no permit serializing the Signal state.
        #[cfg(test)]
        self.offline_terminal_gate_reached
            .store(true, Ordering::Release);
        let terminal_gate = self.offline_terminal_lock.lock().await;
        // Reset to the drain pool for the next offline sync.
        self.swap_to_drain_semaphore();
        // Reset dead-socket timestamps so stale values from the previous
        // connection don't trigger an immediate reconnect on the next one.
        self.stats.reset_connection_activity();
        // Online device-sync claims die with the connection. Queued offline
        // work deliberately survives: a flush that failed or never ran
        // retries on the next connection's flush or the next online arrival
        // for that user, under the same account (binding is rechecked
        // there). Terminal shutdown clears the queue instead.
        self.pending_device_sync.clear_online();
        // The report is stamped with the generation being retired, not the one
        // just installed, so it silences that drain's own stale finisher
        // without claiming the slot the next drain will need.
        self.abandon_offline_sync_if_interrupted(closed_generation);
        self.offline_sync_completed.store(false, Ordering::Relaxed);
        self.clear_offline_receipt_buffer();
        // Same rule as receipts: uncommitted entries drop here and the server
        // redelivers them on the next connect. The cache falls with dropped
        // entries (rowless advances — including a timed-out settle's restored
        // batch); with nothing dropped it survives for the next flush.
        if self.inbound_commit_batch.reset() {
            log::warn!(
                "cleanup_connection_state: dropping unflushed Signal state along with late uncommitted drain entries"
            );
            self.signal_cache.clear().await;
            if signal_settle == DrainOutcome::Completed {
                signal_settle = DrainOutcome::Failed;
            }
        }
        // Cache is settled and any dropped entries cleared; a worker may run again.
        drop(flush_gate);
        self.offline_batch.reset();
        self.offline_sync_metrics
            .active
            .store(false, Ordering::Release);
        self.offline_sync_metrics
            .total_messages
            .store(0, Ordering::Release);
        self.offline_sync_metrics
            .processed_messages
            .store(0, Ordering::Release);
        match self.offline_sync_metrics.start_time.lock() {
            Ok(mut guard) => *guard = None,
            Err(poison) => *poison.into_inner() = None,
        }
        drop(terminal_gate);
        // Durable hooks and blocking leases can outlive this socket. Their
        // trackers must remain in the accounting generation until they drop.
        if self.history_sync_durability_hook().is_none() {
            self.history_sync_activity.reset();
        }
        // Drain all pending IQ waiters so they fail fast with InternalChannelClosed
        // instead of hanging until the 75s timeout.
        // Scoped so the sync guard is dropped before the awaits below (a
        // std::sync::MutexGuard held across an await would make this future !Send).
        let waiter_count = {
            let mut waiters_map = self.response_waiters_guard();
            let count = waiters_map.len();
            // Release the backing storage while preserving the generation
            // sequence; an old request guard may drop after reconnect and must
            // not match a new waiter that reused the same explicit ID.
            waiters_map.clear();
            count
        };
        if waiter_count > 0 {
            debug!(
                "Dropping {} orphaned IQ response waiter(s) on disconnect",
                waiter_count
            );
        }

        // Clear app state tracking maps to prevent unbounded growth across reconnections.
        // Replace with new collections to release backing storage.
        *self.app_state_key_requests.lock().await = HashMap::new();
        self.app_state_syncing.clear();

        // Drop stale media connection (auth tokens become invalid on reconnect)
        *self.media_conn.write().await = None;

        #[cfg(feature = "client-lifecycle")]
        drop(scope_close);
        signal_settle
    }

    /// Waits for the noise socket to be established.
    ///
    /// Returns `Ok(())` when the socket is ready, or `Err` on timeout.
    /// This is useful for code that needs to send messages before login,
    /// such as requesting a pair code during initial pairing.
    ///
    /// If the socket is already connected, returns immediately.
    /// Wait only for the Noise socket, including pre-login pairing.
    pub async fn wait_for_socket_ready(&self, timeout: Duration) -> Result<(), ConnectError> {
        if self.is_socket_ready() {
            return Ok(());
        }
        rt_timeout(&*self.runtime, timeout, async {
            loop {
                let changed = self.socket_ready_notifier.listen();
                if self.is_socket_ready() {
                    return;
                }
                changed.await;
            }
        })
        .await
        .map_err(|_| ConnectError::Timeout {
            stage: ConnectStage::Socket,
            timeout,
        })
    }

    /// A usable socket, not proof of authentication or critical sync readiness.
    pub fn is_socket_ready(&self) -> bool {
        self.is_socket_connected() && !self.is_paused()
    }

    /// Waits for the client to establish a connection and complete login.
    ///
    /// Returns `Ok(())` when connected, or `Err` on timeout.
    /// This is useful for code that needs to run after connection is established
    /// and authentication is complete.
    ///
    /// If the client is already connected and logged in, returns immediately.
    /// Wait for authentication and critical app-state sync to settle (including
    /// its existing failure policy), not just the pre-login socket.
    pub async fn wait_for_session_ready(&self, timeout: Duration) -> Result<(), ConnectError> {
        if self.is_session_ready() {
            return Ok(());
        }
        rt_timeout(&*self.runtime, timeout, async {
            loop {
                let changed = self.connected_notifier.listen();
                if self.is_session_ready() {
                    return;
                }
                changed.await;
            }
        })
        .await
        .map_err(|_| ConnectError::Timeout {
            stage: ConnectStage::Ready,
            timeout,
        })
    }

    pub fn is_session_ready(&self) -> bool {
        self.is_fully_ready()
    }

    /// Whether the Noise socket is connected. This does not imply login or
    /// critical sync readiness; use [`Self::is_session_ready`] for that.
    pub fn is_socket_connected(&self) -> bool {
        self.session_state.status.load(Ordering::Acquire) & SessionState::CONNECTED != 0
    }

    /// Force the connected flag for tests that exercise connected-only
    /// operations. Also reached by the `bench-harness` fixture, which drives
    /// the same connected-only send path with no socket behind it.
    #[cfg(any(test, feature = "bench-harness"))]
    pub(crate) fn set_connected_for_test(&self, connected: bool) {
        if connected {
            if !self.is_socket_connected() {
                let attempt = self
                    .begin_connection_attempt()
                    .expect("fixture connection attempt");
                self.publish_connection(attempt).expect("fixture handshake");
                self.finish_connection_attempt(attempt);
            }
        } else {
            self.retire_connection();
        }
    }

    pub fn is_logged_in(&self) -> bool {
        self.session_state.status.load(Ordering::Relaxed) & SessionState::LOGGED_IN != 0
    }

    /// Whether an IQ sent right now could actually be answered.
    ///
    /// Three separate conditions that were once asked as one, each of which
    /// alone admits a request that cannot come back: a socket, so there is
    /// somewhere to send it; authentication, because `<success>` both makes the
    /// server willing to answer and fixes the generation the answer is admitted
    /// under; and a reader, because an answer nobody decodes is a request that
    /// times out. `is_running` is set by `run` and by
    /// `Connection::read_until_disconnected`, the two calls that read.
    ///
    /// Authentication is read as *the generation is final*, not as
    /// `is_logged_in` alone: that flag is set by the duplicate-`<success>` guard
    /// one step before the increment, and a caller that binds a scope in between
    /// binds a generation the next instruction retires.
    pub(crate) fn can_reach_server(&self) -> bool {
        self.session_state.reachable()
            && self.authenticated_generation.load(Ordering::SeqCst)
                == self.connection_generation.load(Ordering::SeqCst)
            && self.session_state.reachable()
    }

    /// What the client's connection state means for work handed to it now.
    ///
    /// The one place the connection state is turned into an answer, so a
    /// caller never has to assemble one from the individual flags — and so a
    /// condition added later is classified once rather than once per reader.
    ///
    /// Terminal is asked first. The two are not mutually exclusive during a
    /// teardown: the stream-error paths set the terminal flags before they
    /// clear `is_logged_in` and close the transport, so asking about
    /// reachability first hands out a connection that is already ending.
    ///
    /// Reads flags and nothing else, so it costs the same whether the answer
    /// is acted on or discarded.
    pub fn reachability(&self) -> Reachability {
        if self.is_terminal() {
            return Reachability::Finished;
        }
        if self.can_reach_server() {
            return Reachability::Reachable;
        }
        // A client with no supervision loop has no reader, so nothing will ever
        // answer an IQ and no `<success>` will ever arrive. Not terminal — the
        // connection is fine and the application may still use it — but nothing
        // is going to change it either.
        if !self.driver_running(Ordering::Relaxed) {
            return Reachability::Unsupervised;
        }
        if self.is_paused() {
            return Reachability::Paused;
        }
        Reachability::Reconnecting
    }

    /// Wait until this client can reach the server again, or until waiting
    /// stops being the answer.
    ///
    /// Returns the state that ended the wait: [`Reachability::Reachable`] when
    /// one arrived, and otherwise the reason none will without the caller doing
    /// something about it. [`Reachability::Reconnecting`] is never returned,
    /// because it is the one state this waits out.
    ///
    /// Bounded by the client's own lifetime rather than by a duration: the
    /// reconnect backoff is jittered, capped at 900s, and followed by a
    /// handshake, so any constant here would be wrong in one direction or the
    /// other. Cancellation belongs to the caller, who is the one that knows how
    /// long the operation behind the wait is worth: drop the future, or wrap it
    /// in a timeout of your own.
    ///
    /// Waiting restores the ability to ask, never the request that was refused.
    /// Nothing is re-sent, so a caller that wants its call to happen issues it
    /// again after this returns — and issues it knowing the answer can be stale
    /// the moment it is given, since a connection can be lost again between
    /// this returning and the next call reaching the socket.
    ///
    /// Not from an event handler: the bus dispatches on the read loop, so a
    /// handler that waits here blocks the connection it is waiting for.
    ///
    /// A [`pause`](Self::pause) ends the wait rather than being waited out: the
    /// client does come back, but on [`resume`](Self::resume) rather than on
    /// its own, and the caller is the side that knows when that is. Sitting
    /// through it would mean parking for as long as the application cared to
    /// stay offline, and a caller holding this client is also holding the drop
    /// that would otherwise have been the only other way out.
    #[must_use = "the return value says whether a connection arrived or why none will"]
    pub async fn wait_until_reachable(&self) -> Reachability {
        self.wait_for_reachability(false).await
    }

    /// Park until [`Self::reachability`] settles, per
    /// [`Reachability::settles`].
    ///
    /// Both notifiers are registered before the re-check, so a transition
    /// landing in the gap is not missed. Socket readiness alone is not enough
    /// to wait on: it fires before login, and nothing fires at all when the
    /// client stops without a replacement socket. A notification that does not
    /// settle the question simply loops — the wait ends on the state, never on
    /// one event, which is also what keeps a wait won just before a teardown
    /// from being handed a connection that is already going.
    pub(crate) async fn wait_for_reachability(&self, park_through_pause: bool) -> Reachability {
        loop {
            let verdict = self.reachability();
            if verdict.settles(park_through_pause) {
                return verdict;
            }
            let ready = self.socket_ready_notifier.listen();
            let session = self.session_state_notifier.listen();
            let verdict = self.reachability();
            if verdict.settles(park_through_pause) {
                return verdict;
            }
            futures::pin_mut!(ready);
            futures::pin_mut!(session);
            futures::future::select(ready, session).await;
        }
    }
}

/// Whether work handed to the client right now can reach the server, and when
/// it cannot, what a caller should do about it.
///
/// Reported by [`Client::reachability`] and settled by
/// [`Client::wait_until_reachable`]. The error a refused call returns says what
/// happened to that attempt; this says what the client is, which is the only
/// thing that answers "is it worth asking again".
///
/// Deliberately a state and not a property of the error. A refusal is a fact
/// about one instant, and by the time a caller reads it the client may already
/// have moved on — the connection lost right after a call was admitted, or
/// restored right after one was refused. Anything derived from the error would
/// be a snapshot that is stale on arrival; this is re-read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Reachability {
    /// A request sent now has a socket, an authenticated session and a reader
    /// to decode the answer.
    Reachable,
    /// Between connections, with something driving the client back to one.
    /// Nothing is re-sent by that: recovery restores the ability to ask, not
    /// the request that was refused.
    ///
    /// The one state [`Client::wait_until_reachable`] waits out, so it is the
    /// one that call never returns; only [`Client::reachability`] reports it.
    ///
    /// Covers a first connection that has not landed yet as well as a session
    /// being restored, and does not separate them. What a client holds about
    /// its past does not answer the question a caller is asking about its
    /// future: a device that authenticated yesterday and has been revoked
    /// since will never connect again, and one whose first attempt lands
    /// during a brief outage connects on the next. It is also the state every
    /// healthy client sits in for the whole of a normal start.
    ///
    /// So this says an attempt is being made, never that one will land. Causes
    /// the client cannot attribute are retried indefinitely by design, a
    /// handshake torn down before `<success>` reading the same as a server
    /// that is momentarily unreachable, and a wait on this can go on for as
    /// long as the process does. The bound belongs to the caller: see
    /// [`Client::wait_until_reachable`].
    Reconnecting,
    /// [`Client::pause`] is in effect. Like [`Self::Reconnecting`] the client
    /// is not finished, but the thing that ends it is [`Client::resume`], and
    /// only the application knows when that comes.
    Paused,
    /// Nothing is reading this client, so no answer would be decoded and no
    /// reconnect will be attempted. Not terminal — the application may still
    /// drive it — but waiting cannot be what fixes it.
    ///
    /// Outranks [`Self::Paused`] where both hold: a paused client with no
    /// reader has nothing to reconnect it either way, and reporting the pause
    /// would park a wait on a resume that cannot end it. [`Client::run`] parks
    /// on a pause rather than refusing it, so starting a reader is safe here.
    Unsupervised,
    /// The session is over for good: shut down, logged out, replaced, or
    /// refused in a way no reconnect recovers. Nothing brings one back on its
    /// own.
    Finished,
}

impl Reachability {
    /// Whether a request sent now can be answered.
    pub fn is_reachable(self) -> bool {
        matches!(self, Self::Reachable)
    }

    /// Whether the client is expected to become [`Self::Reachable`] again with
    /// no further action from the caller, which is what makes waiting the right
    /// response rather than giving up.
    ///
    /// False for [`Self::Paused`]: the client does come back, but on the
    /// application's word rather than on its own.
    ///
    /// An expectation and not a promise, for the reason given on
    /// [`Self::Reconnecting`]: true says something is driving the client back,
    /// and the client cannot tell a cause a retry fixes from one it never
    /// will.
    ///
    /// Matched exhaustively for the same reason the wait's own `settles`
    /// classifier is: a state added later has to be classified here rather
    /// than taking an answer by omission.
    pub fn recovers_on_its_own(self) -> bool {
        match self {
            Self::Reconnecting => true,
            Self::Reachable | Self::Paused | Self::Unsupervised | Self::Finished => false,
        }
    }

    /// Whether this is an answer a wait can stop on.
    ///
    /// `park_through_pause` is the one policy the two waits differ by. Work
    /// the client re-issues for itself has nothing to hand a caller and nobody
    /// to re-issue it later, so it sits through a pause the same way it sits
    /// through a 900s backoff. A caller waiting on its own behalf is the side
    /// that decides to resume, so it is told instead.
    ///
    /// Matched exhaustively so a state added later has to be classified here
    /// rather than defaulting to "keep waiting" unnoticed.
    fn settles(self, park_through_pause: bool) -> bool {
        match self {
            Self::Reachable | Self::Finished | Self::Unsupervised => true,
            Self::Paused => !park_through_pause,
            Self::Reconnecting => false,
        }
    }
}

/// An established connection that nothing is reading yet.
///
/// [`Client::connect`] stops at the handshake. The frames the server sends next
/// sit in the transport channel, and it takes
/// [`read_until_disconnected`](Self::read_until_disconnected) to turn them into
/// nodes and events. Hence `#[must_use]`: a connection nobody drives fails by
/// staying silent, with no timeout, error or log to say so.
///
/// [`Client::run`] does the same read inside its reconnect loop. Reach for this
/// instead when the session must not outlive its first connection.
#[must_use = "this connection is not being read: nothing decodes frames or emits events until \
              `read_until_disconnected` drives it (or use `Client::run`)"]
pub struct Connection<'a> {
    client: &'a Arc<Client>,
}

impl Connection<'_> {
    /// Read this connection until it ends, then tear it down.
    ///
    /// Returns the reason an unexpected end carried (the same one dispatched
    /// as `Event::Disconnected` just before returning), or `None` when the end
    /// was not one to report: a requested disconnect, or a protocol step that
    /// ends the stream on purpose, such as the 515 that follows pairing and
    /// expects another connection. No reconnect happens here either way, so a
    /// caller that wants one connects again.
    ///
    /// Dropping this future releases the reader claim and leaves the socket
    /// for cleanup. [`Client::run`] retires that unread connection before
    /// dialing again, since the cancelled reader lost its partial frame buffer.
    /// Direct callers can use [`Client::pause`] or [`Client::shutdown`] to
    /// release it before another [`Client::connect`].
    pub async fn read_until_disconnected(self) -> Option<DisconnectReason> {
        self.read_until_disconnected_with_outcome().await.unexpected
    }

    async fn read_until_disconnected_with_outcome(self) -> ConnectionEnd {
        // Reading is what the Drop warning asks for, so the drop that ends this
        // call must not fire it.
        let this = std::mem::ManuallyDrop::new(self);
        // `is_running` is how the rest of the client asks whether anything is
        // reading (`can_reach_server`, `is_terminal`). Left false, a request
        // sent over this connection would be refused for want of the reader
        // that is right here. `run` sets it before connecting and owns clearing
        // it, so only a directly driven connection claims it.
        // Guarded, not a store after the await: a caller that drops this future
        // (a wrapping timeout, an aborted task) stops reading too, and a flag
        // left standing would advertise a reader that no longer exists.
        let release_reader = match this
            .client
            .claim_driver(wacore::session_engine::lifecycle::DriveKind::DirectReader)
        {
            Ok(lease) => Some(scopeguard::guard(lease, |lease| {
                this.client.cancel_driver(lease)
            })),
            Err(wacore::session_engine::lifecycle::LifecycleError::AlreadyDriving) => None,
            Err(error) => {
                log::warn!("Direct reader claim failed: {error}");
                return ConnectionEnd {
                    unexpected: None,
                    terminal_reason: None,
                };
            }
        };
        let end = this.client.drive_connection_with_outcome().await;
        if let Some(guard) = release_reader {
            this.client
                .release_driver(scopeguard::ScopeGuard::into_inner(guard));
        }
        end
    }
}

impl std::fmt::Debug for Connection<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection").finish_non_exhaustive()
    }
}

impl Drop for Connection<'_> {
    fn drop(&mut self) {
        warn!(
            "Connection dropped without being read; nothing will be decoded from it. Drive it with `read_until_disconnected`, or use `Client::run`."
        );
    }
}

#[cfg(test)]
mod admission_tests;

/// Every message in the error's source chain, nearest first. A message already
/// contained in the previous one is a repeat and is skipped; one that extends it
/// carries extra detail and replaces it.
fn connect_chain(e: &ConnectError) -> String {
    use crate::error::ErrorChainExt;
    let mut out: Vec<String> = Vec::new();
    for m in e.sources().map(|c| c.to_string()) {
        match out.last_mut() {
            Some(l) if l.contains(m.as_str()) => {}
            Some(l) if m.contains(l.as_str()) => *l = m,
            _ => out.push(m),
        }
    }
    out.join(": ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn connect_chain_includes_the_source_behind_the_top_message() {
        let e = ConnectError::Transport(
            anyhow::anyhow!("dns failure")
                .context("fetching sw.js")
                .into_boxed_dyn_error(),
        );
        assert_eq!(
            connect_chain(&e),
            "failed to open transport: fetching sw.js: dns failure"
        );
        assert_eq!(connect_chain(&ConnectError::Paused), "client is paused");
    }

    #[test]
    fn connect_chain_keeps_a_cause_that_extends_its_wrapper() {
        // The cause adds text to the wrapper's message: it must survive.
        let e = ConnectError::Transport(
            anyhow::anyhow!("proxy connect failed: connection refused")
                .context("proxy connect failed")
                .into_boxed_dyn_error(),
        );
        assert_eq!(
            connect_chain(&e),
            "failed to open transport: proxy connect failed: connection refused"
        );
    }

    #[test]
    fn connect_chain_skips_a_cause_the_wrapper_already_prints() {
        let e = ConnectError::Transport(
            anyhow::anyhow!("dns failure")
                .context("lookup failed: dns failure")
                .into_boxed_dyn_error(),
        );
        assert_eq!(
            connect_chain(&e),
            "failed to open transport: lookup failed: dns failure"
        );
    }

    /// Install a socket over `transport` on `client` as a published connection,
    /// the way `connect_internal` would.
    async fn publish_transport_for_test(
        client: &Arc<Client>,
        transport: Arc<crate::transport::mock::StallingMockTransport>,
    ) -> Arc<NoiseSocket> {
        use wacore::handshake::NoiseCipher;

        let noise_socket = Arc::new(NoiseSocket::new(
            client.runtime.clone(),
            transport.clone() as Arc<dyn crate::transport::Transport>,
            NoiseCipher::new(&[0u8; 32]).expect("32-byte key"),
            NoiseCipher::new(&[0u8; 32]).expect("32-byte key"),
        ));
        *client.transport.lock().await = Some(transport as Arc<dyn crate::transport::Transport>);
        *client
            .noise_socket
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(Arc::clone(&noise_socket));
        client.set_connected_for_test(true);
        noise_socket
    }

    /// A teardown may not park on a socket that never closes.
    ///
    /// This is the shape a long-lived session hits: the peer disappears without
    /// a FIN, the write the noise sender is parked in is retried by the kernel
    /// for another quarter of an hour, and the close queues behind it because
    /// both share the transport's sink. Untimed, `shutdown()` — and every
    /// reconnect, which tears down the same way — inherits that wait, so the
    /// run loop stops driving anything for as long as the OS takes to give up.
    #[tokio::test(start_paused = true)]
    async fn teardown_is_bounded_when_the_socket_never_closes() {
        let client = crate::test_utils::create_test_client().await;
        let transport = Arc::new(crate::transport::mock::StallingMockTransport::new());
        let noise_socket = publish_transport_for_test(&client, Arc::clone(&transport)).await;

        // A send parked inside the transport, holding the sink the close needs.
        // Spawned with its own clone of the socket, which is what makes the
        // refcount alone unable to stop the sender task.
        let parked_send = tokio::spawn({
            let noise_socket = Arc::clone(&noise_socket);
            async move {
                noise_socket
                    .encrypt_and_send(bytes::Bytes::from_static(b"parked"))
                    .await
            }
        });
        crate::test_utils::poll_until("the noise sender to park in the transport", || {
            transport.sends_started() >= 1
        })
        .await;

        let started = tokio::time::Instant::now();
        let _ = tokio::time::timeout(Duration::from_secs(600), client.shutdown())
            .await
            .expect("shutdown() must not wait on a socket that never closes");
        assert!(
            transport.disconnects_started() >= 1,
            "the teardown must still have asked the transport to close"
        );
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "teardown took {:?}; it is supposed to be bounded by a handful of \
             {:?} windows",
            started.elapsed(),
            Client::TRANSPORT_CLOSE_TIMEOUT,
        );

        // The other half: the sender task is stopped outright, so the caller
        // parked on it is failed rather than left waiting on a socket nobody
        // will ever read again.
        let sent = tokio::time::timeout(Duration::from_secs(30), parked_send)
            .await
            .expect("the parked send must be released by the teardown")
            .expect("the sending task must not panic");
        assert!(
            sent.is_err(),
            "a send the teardown cancelled must report failure, not success"
        );
    }

    /// What one `Client` costs before it has connected, cached or received
    /// anything: pure structure, shared `PersistenceManager` and backend
    /// excluded (they are one per client only in the simplest deployments).
    ///
    /// The guard is what keeps the per-client footprint from drifting upward a
    /// field at a time on a host running hundreds of sessions in one process.
    /// Bounds, not exact figures: allocator sizes and struct layout are not the
    /// contract, the order of magnitude is.
    #[tokio::test]
    async fn one_client_costs_a_bounded_amount_of_fixed_structure() {
        // Generous enough that a layout change does not fail this, tight enough
        // that a new eager `Arc` per cache (the shape this replaced) would: that
        // shape cost ~20 allocations and ~3.9 KB more. The allocation count is
        // the looser of the two on purpose: the minimum this window observes
        // moved by 20 between one machine and CI (112 against 132), so the
        // bound leaves room for that without letting the replaced shape back in.
        #[cfg(feature = "generated-group-notifications")]
        const GROUP_FACTS_PROVIDER_BYTES: i64 = size_of::<
            std::sync::OnceLock<
                Arc<dyn crate::types::group_notification_facts::GroupNotificationFactsProvider>,
            >,
        >() as i64;
        #[cfg(not(feature = "generated-group-notifications"))]
        const GROUP_FACTS_PROVIDER_BYTES: i64 = 0;
        // Retain the fixed base; charge the opt-in cell by its representation,
        // consistently with client_size_pins_runtime_cache_config_saving.
        const MAX_BYTES_PER_CLIENT: i64 = 17_000 + GROUP_FACTS_PROVIDER_BYTES;
        const MAX_ALLOCS_PER_CLIENT: u64 = 160;
        const CLIENTS: usize = 16;

        let persistence_manager = Arc::new(
            PersistenceManager::new(crate::test_utils::create_test_backend().await)
                .await
                .expect("persistence manager"),
        );
        let runtime: Arc<dyn Runtime> = Arc::new(crate::runtime_impl::TokioRuntime);
        let transport_factory: Arc<dyn crate::transport::TransportFactory> =
            Arc::new(crate::transport::mock::MockTransportFactory::new());
        let http_client: Arc<dyn crate::http::HttpClient> =
            Arc::new(crate::test_utils::MockHttpClient);
        let http_client = crate::http::AnyHttpClient::erased(http_client);
        let cache_config = CacheConfig::default();

        let build = || {
            Client::assemble(
                runtime.clone(),
                persistence_manager.clone(),
                transport_factory.clone(),
                http_client.clone(),
                None,
                cache_config.clone(),
                ClientExtensions {
                    #[cfg(feature = "client-lifecycle")]
                    lifecycle: None,
                    #[cfg(feature = "plugins")]
                    plugin_host: None,
                    noise_cert_policy: wacore::handshake::NoiseCertPolicy::default(),
                    history_sync_admission: None,
                    connect_admission: None,
                    ..Default::default()
                },
            )
        };

        // One client first, so process-wide lazies a first construction happens
        // to fill are not charged to the steady state.
        drop(build());

        // A stack array, not a `Vec`: the collection holding the clients must not
        // allocate inside the measured window.
        let (bytes, allocs) = crate::test_alloc::min_live(
            (
                MAX_BYTES_PER_CLIENT * CLIENTS as i64,
                MAX_ALLOCS_PER_CLIENT * CLIENTS as u64,
            ),
            || std::array::from_fn::<_, CLIENTS, _>(|_| build()),
        );

        // The aggregate is what is compared: dividing first would let a total
        // up to `CLIENTS - 1` over the scaled budget round down into it.
        let bytes_per_client = bytes / CLIENTS as i64;
        let allocs_per_client = allocs / CLIENTS as u64;
        eprintln!(
            "fixed structure {bytes_per_client} B {allocs_per_client} allocations; totals={bytes}/{allocs}"
        );
        assert!(
            bytes <= MAX_BYTES_PER_CLIENT * CLIENTS as i64
                && allocs <= MAX_ALLOCS_PER_CLIENT * CLIENTS as u64,
            "a Client costs {bytes_per_client} B in {allocs_per_client} allocations; \
             the budget is {MAX_BYTES_PER_CLIENT} B / {MAX_ALLOCS_PER_CLIENT} allocations",
        );
    }

    /// A connection with one frame already waiting on it, and everything needed
    /// to see whether that frame ever becomes a node.
    ///
    /// The frame is one the client encrypted itself: both directions run the
    /// same test key on independent counters, so the first write decrypts as
    /// the first read.
    struct PendingFrame {
        client: Arc<Client>,
        transport: Arc<crate::transport::mock::CapturingMockTransport>,
        events: async_channel::Sender<crate::transport::TransportEvent>,
        decoded: Arc<crate::test_utils::TestEventCollector>,
        _raw_nodes: RawNodeLease,
    }

    impl PendingFrame {
        async fn new() -> Self {
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
            let decoded = Arc::new(crate::test_utils::TestEventCollector::default());
            client
                .core
                .event_bus
                .subscribe_handler(decoded.clone())
                .detach();
            let raw_nodes = client.acquire_raw_node_forwarding();

            client
                .send_node(NodeBuilder::new("ib").build())
                .await
                .expect("the fixture frame must reach the mock transport");
            crate::test_utils::poll_until("the fixture frame to be written", || {
                transport.sent_count() >= 1
            })
            .await;
            let frame = transport.sent().remove(0);

            let (events, receiver) = async_channel::bounded(4);
            *client.transport_events.lock().await = Some(receiver);
            events
                .send(crate::transport::TransportEvent::DataReceived(frame))
                .await
                .expect("the fixture channel must accept the frame");

            Self {
                client,
                transport,
                events,
                decoded,
                _raw_nodes: raw_nodes,
            }
        }

        fn decoded_tags(&self) -> Vec<String> {
            self.decoded
                .events()
                .iter()
                .filter_map(|event| match &**event {
                    Event::RawNode(node) => Some(node.tag().to_string()),
                    _ => None,
                })
                .collect()
        }
    }

    #[tokio::test]
    async fn a_frame_during_shutdown_cannot_cancel_a_queued_receipt() {
        let fixture = PendingFrame::new().await;
        assert_receipt_drained_before_cleanup(&fixture, async {
            assert_eq!(
                fixture.client.shutdown().await.outbound,
                DrainOutcome::Completed
            );
        })
        .await;
    }

    #[tokio::test]
    async fn a_frame_during_immediate_reconnect_cannot_cancel_a_queued_receipt() {
        let fixture = PendingFrame::new().await;
        assert_receipt_drained_before_cleanup(&fixture, fixture.client.reconnect_immediately())
            .await;
    }

    #[tokio::test]
    async fn canceling_one_disconnect_does_not_interrupt_another_drain() {
        let fixture = PendingFrame::new().await;
        let client = &fixture.client;
        assert_receipt_drained_before_cleanup(&fixture, async {
            let mut shutdown = std::pin::pin!(client.shutdown());
            assert!(futures::poll!(shutdown.as_mut()).is_pending());
            {
                let mut reconnect = std::pin::pin!(client.reconnect_immediately());
                assert!(futures::poll!(reconnect.as_mut()).is_pending());
            }
            assert!(!client.connection_shutdown_signal().is_fired());
            assert_eq!(shutdown.await.outbound, DrainOutcome::Completed);
        })
        .await;
    }

    async fn assert_receipt_drained_before_cleanup(
        fixture: &PendingFrame,
        disconnect: impl Future<Output = ()>,
    ) {
        use crate::types::message::{MessageInfo, MessageSource};

        let client = &fixture.client;
        let peer = Jid::pn("15550000001");
        let mut receipt =
            client.wait_for_sent_node(NodeFilter::tag("receipt").attr("id", "queued"));
        client.ack_received_message(&Arc::new(MessageInfo {
            id: "queued".into(),
            source: MessageSource {
                chat: peer.clone(),
                sender: peer,
                ..Default::default()
            },
            ..Default::default()
        }));

        // Start the drain, then read the queued frame before the single-thread
        // runtime can poll the receipt worker.
        tokio::time::timeout(Duration::from_secs(15), async {
            tokio::join!(biased; disconnect, client.drive_connection_with_outcome())
        })
        .await
        .expect("the reader and disconnect must finish");
        assert_eq!(fixture.decoded_tags(), ["ib"]);
        assert_eq!(fixture.transport.sent_count(), 2, "fixture and receipt");
        let node = crate::test_utils::decode_sent_iq(&fixture.transport, 1).await;
        assert_eq!(node.tag(), "receipt");
        assert_eq!(
            node.get().attrs().optional_string("id").as_deref(),
            Some("queued")
        );
        assert!(receipt.try_recv().unwrap().is_some());
    }

    #[tokio::test]
    async fn canceling_the_last_local_drain_releases_the_reader() {
        let fixture = PendingFrame::new().await;
        let client = &fixture.client;
        let _in_flight = client.outbound_flush.try_track().unwrap();
        let mut reader = std::pin::pin!(client.drive_connection_with_outcome());
        {
            let mut shutdown = std::pin::pin!(client.shutdown());
            assert!(futures::poll!(shutdown.as_mut()).is_pending());
            assert!(futures::poll!(reader.as_mut()).is_pending());
            assert_eq!(fixture.decoded_tags(), ["ib"]);
            {
                let mut other = std::pin::pin!(client.shutdown());
                assert!(futures::poll!(other.as_mut()).is_pending());
            }
            assert!(!client.connection_shutdown_signal().is_fired());
        }
        tokio::time::timeout(Duration::from_secs(5), reader)
            .await
            .expect("canceled shutdown stranded the reader");
    }

    #[tokio::test]
    async fn a_protocol_disconnect_does_not_inherit_a_previous_drain() {
        let fixture = PendingFrame::new().await;
        let old_drain = fixture.client.defer_reader_cleanup();
        fixture.client.reset_connection_shutdown();
        drop(old_drain);
        assert!(!fixture.client.connection_shutdown_signal().is_fired());

        fixture.client.expect_session_disconnect();
        tokio::time::timeout(
            Duration::from_secs(5),
            fixture.client.drive_connection_with_outcome(),
        )
        .await
        .expect("an expected protocol exit must not wait on a local drain");
        assert_eq!(fixture.decoded_tags(), ["ib"]);
    }

    /// The symptom this contract exists for: the connection is up, the server's
    /// bytes have arrived, and reading them is what turns them into a node.
    #[tokio::test]
    async fn a_driven_connection_decodes_the_first_frame_and_reports_its_end() {
        let fixture = PendingFrame::new().await;
        fixture
            .events
            .send(crate::transport::TransportEvent::Disconnected(
                DisconnectReason::StreamEnded,
            ))
            .await
            .expect("the fixture channel must accept the close");

        let reason = tokio::time::timeout(
            Duration::from_secs(10),
            fixture
                .client
                .connection_for_test()
                .read_until_disconnected(),
        )
        .await
        .expect("reading must end once the transport reports the close");

        assert_eq!(
            fixture.decoded_tags(),
            vec!["ib".to_string()],
            "the first frame of a driven connection must be decoded"
        );
        assert!(
            matches!(reason, Some(DisconnectReason::StreamEnded)),
            "an unannounced close must come back as the reason, got {reason:?}"
        );
    }

    #[tokio::test]
    async fn a_terminal_stream_error_reaches_connection_outcome_before_cleanup() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client
            .send_node(NodeBuilder::new("stream:error").attr("code", "401").build())
            .await
            .expect("the terminal fixture frame must reach the mock transport");
        crate::test_utils::poll_until("the terminal fixture frame to be written", || {
            transport.sent_count() >= 1
        })
        .await;
        let frame = transport.sent().remove(0);
        let (events, receiver) = async_channel::bounded(2);
        *client.transport_events.lock().await = Some(receiver);
        events
            .send(crate::transport::TransportEvent::DataReceived(frame))
            .await
            .expect("the fixture channel must accept the terminal frame");

        let end = client
            .connection_for_test()
            .read_until_disconnected_with_outcome()
            .await;
        assert_eq!(
            end.terminal_reason,
            Some(ProtocolTerminalReason::StreamErrorCode(401))
        );
        assert!(
            !client.is_socket_connected(),
            "cleanup retires the connection"
        );

        client.clear_protocol_terminal_reason();
        assert_eq!(
            client.protocol_terminal_reason.lock().unwrap().clone(),
            None
        );
    }

    /// A responsive peer does not rescue a rate-limited session. Two 429
    /// frames arrive in one batch, as a peer that keeps sending would deliver
    /// them: the first retires the socket through the normal shutdown path,
    /// the second is never processed, and the driven connection ends at once
    /// with the penalty paid exactly once.
    #[tokio::test]
    async fn a_rate_limited_stream_error_ends_the_driven_connection() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let collector = Arc::new(crate::test_utils::TestEventCollector::default());
        client
            .core
            .event_bus
            .subscribe_handler(collector.clone())
            .detach();
        client.set_logged_in_for_test(true, Ordering::Relaxed);
        let before = client.reconnect_errors(Ordering::Relaxed);
        for _ in 0..2 {
            client
                .send_node(NodeBuilder::new("stream:error").attr("code", "429").build())
                .await
                .expect("the rate-limit fixture frame must reach the mock transport");
        }
        assert_eq!(
            transport.sent_count(),
            2,
            "each send waits for its write, so both frames are captured"
        );
        let mut batch = bytes::BytesMut::new();
        for frame in transport.sent() {
            batch.extend_from_slice(&frame);
        }
        let (events, receiver) = async_channel::bounded(2);
        *client.transport_events.lock().await = Some(receiver);
        events
            .send(crate::transport::TransportEvent::DataReceived(batch.into()))
            .await
            .expect("the fixture channel must accept the rate-limit batch");

        let end = tokio::time::timeout(
            Duration::from_secs(5),
            client
                .connection_for_test()
                .read_until_disconnected_with_outcome(),
        )
        .await
        .expect("a 429 must end the driven connection without waiting for the peer");

        assert_eq!(
            end.unexpected,
            Some(DisconnectReason::StreamError {
                code: Some("429".to_string()),
            })
        );
        assert_eq!(end.terminal_reason, None);
        assert!(!client.is_socket_connected(), "cleanup retires the socket");
        assert!(!client.is_logged_in());
        assert!(!client.is_terminal(), "429 keeps the session reconnectable");
        assert!(
            client.session_state.load(Ordering::Relaxed),
            "429 keeps auto-reconnect enabled"
        );
        assert!(
            !client.expected_session_disconnect(Ordering::Relaxed),
            "429 owes its reconnect backoff"
        );
        assert_eq!(
            client.reconnect_errors(Ordering::Relaxed),
            before + 5,
            "repeated 429 frames on one connection pay the penalty once"
        );
        assert!(
            client.backoff_penalty_pending(Ordering::Relaxed),
            "the rate-limit penalty stays pending for the supervisor backoff"
        );
        let events = collector.events();
        let stream_errors: Vec<_> = events
            .iter()
            .filter_map(|event| match &**event {
                Event::StreamError(stream_error) => Some(stream_error),
                _ => None,
            })
            .collect();
        assert_eq!(
            stream_errors.len(),
            1,
            "only the first 429 in the batch is processed, got {events:?}"
        );
        assert_eq!(stream_errors[0].code, "429");
        let disconnects: Vec<_> = events
            .iter()
            .filter_map(|event| match &**event {
                Event::Disconnected(disconnected) => Some(disconnected),
                _ => None,
            })
            .collect();
        assert_eq!(
            disconnects.len(),
            1,
            "the driven connection reports its unexpected end once, got {events:?}"
        );
        assert_eq!(
            disconnects[0].reason,
            DisconnectReason::StreamError {
                code: Some("429".to_string()),
            }
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(**event, Event::LoggedOut(_) | Event::StreamReplaced(_))),
            "429 is neither a logout nor a replacement, got {events:?}"
        );
    }

    #[tokio::test]
    async fn closing_stream_errors_report_stream_error_disconnect_reason_and_event() {
        let cases = [
            (
                NodeBuilder::new("stream:error").attr("code", "503").build(),
                "503",
                Some("503"),
            ),
            (
                NodeBuilder::new("stream:error").attr("code", "500").build(),
                "500",
                Some("500"),
            ),
            (
                NodeBuilder::new("stream:error")
                    .children([NodeBuilder::new("xml-not-well-formed").build()])
                    .build(),
                "",
                None,
            ),
        ];

        for (node, expected_event_code, expected_reason_code) in cases {
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
            let collector = Arc::new(crate::test_utils::TestEventCollector::default());
            client
                .core
                .event_bus
                .subscribe_handler(collector.clone())
                .detach();
            client.set_logged_in_for_test(true, Ordering::Relaxed);
            client
                .send_node(node)
                .await
                .expect("stream error fixture frame must reach mock transport");
            let frame = transport
                .sent()
                .into_iter()
                .next()
                .expect("mock transport must capture the frame");
            let (events_tx, receiver) = async_channel::bounded(2);
            *client.transport_events.lock().await = Some(receiver);
            events_tx
                .send(crate::transport::TransportEvent::DataReceived(frame))
                .await
                .expect("fixture channel must accept the stream error frame");

            let end = tokio::time::timeout(
                Duration::from_secs(5),
                client
                    .connection_for_test()
                    .read_until_disconnected_with_outcome(),
            )
            .await
            .expect("closing stream error must end the driven connection");

            let expected_reason = DisconnectReason::StreamError {
                code: expected_reason_code.map(str::to_string),
            };
            assert_eq!(end.unexpected, Some(expected_reason.clone()));
            assert_eq!(end.terminal_reason, None);

            let events = collector.events();
            let stream_errors: Vec<_> = events
                .iter()
                .filter_map(|event| match &**event {
                    Event::StreamError(stream_error) => Some(stream_error),
                    _ => None,
                })
                .collect();
            assert_eq!(
                stream_errors.len(),
                1,
                "expected one StreamError for {expected_reason_code:?}, got {events:?}"
            );
            assert_eq!(stream_errors[0].code, expected_event_code);

            let disconnects: Vec<_> = events
                .iter()
                .filter_map(|event| match &**event {
                    Event::Disconnected(disconnected) => Some(disconnected),
                    _ => None,
                })
                .collect();
            assert_eq!(
                disconnects.len(),
                1,
                "expected one Disconnected for {expected_reason_code:?}, got {events:?}"
            );
            assert_eq!(disconnects[0].reason, expected_reason);
        }
    }

    #[tokio::test]
    async fn stream_conflicts_survive_reader_cleanup_and_keep_their_events() {
        for (conflict_type, kind) in [
            ("replaced", ConflictKind::Replaced),
            ("device_removed", ConflictKind::DeviceRemoved),
            ("future_conflict", ConflictKind::Unknown),
        ] {
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
            let collector = Arc::new(crate::test_utils::TestEventCollector::default());
            client
                .core
                .event_bus
                .subscribe_handler(collector.clone())
                .detach();
            client.set_logged_in_for_test(true, Ordering::Relaxed);
            client
                .send_node(
                    NodeBuilder::new("stream:error")
                        .children([NodeBuilder::new("conflict")
                            .attr("type", conflict_type)
                            .build()])
                        .build(),
                )
                .await
                .unwrap();
            crate::test_utils::poll_until("the conflict frame to be written", || {
                transport.sent_count() >= 1
            })
            .await;
            let frame = transport.sent().remove(0);
            let (events, receiver) = async_channel::bounded(2);
            *client.transport_events.lock().await = Some(receiver);
            events
                .send(crate::transport::TransportEvent::DataReceived(frame))
                .await
                .unwrap();

            let end = tokio::time::timeout(
                Duration::from_secs(5),
                client
                    .connection_for_test()
                    .read_until_disconnected_with_outcome(),
            )
            .await
            .expect("a conflict must end the reader");
            assert_eq!(
                end.terminal_reason,
                Some(ProtocolTerminalReason::Conflict(kind))
            );
            assert!(end.unexpected.is_none());
            assert!(!client.is_socket_connected());
            assert!(!client.is_logged_in());
            assert!(!client.session_state.load(Ordering::Relaxed));
            assert!(client.expected_session_disconnect(Ordering::Relaxed));
            let events = collector.events();
            let terminal_events: Vec<_> = events
                .iter()
                .filter(|event| matches!(***event, Event::StreamReplaced(_) | Event::LoggedOut(_)))
                .collect();
            assert_eq!(terminal_events.len(), 1);
            match &**terminal_events[0] {
                Event::StreamReplaced(_) => assert_eq!(kind, ConflictKind::Replaced),
                Event::LoggedOut(logged_out) => {
                    assert_ne!(kind, ConflictKind::Replaced);
                    assert!(!logged_out.on_connect);
                    assert_eq!(logged_out.reason, ConnectFailureReason::LoggedOut);
                    assert_eq!(logged_out.raw.as_ref().unwrap().tag, "stream:error");
                }
                other => panic!("unexpected event: {other:?}"),
            }
        }
    }

    /// The other half of the contract: connecting alone still guarantees a live
    /// socket, and guarantees nothing about reading it. The frame stays queued,
    /// no node is decoded, and no error says so, which is why the connection
    /// is `#[must_use]`.
    #[tokio::test]
    async fn a_connection_nobody_reads_leaves_the_frame_queued() {
        let fixture = PendingFrame::new().await;

        drop(fixture.client.connection_for_test());
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }

        assert!(
            fixture.client.is_socket_connected(),
            "connecting alone still leaves the socket up"
        );
        assert!(
            fixture.decoded_tags().is_empty(),
            "nothing may decode a frame while no reader is running"
        );
        assert_eq!(
            fixture.events.len(),
            1,
            "the frame must still be waiting for a reader"
        );
        assert!(
            fixture.client.transport_events.lock().await.is_some(),
            "the reader's inlet must be untouched"
        );
    }

    /// Shutdown is published once and for good, and `run` refuses to start
    /// after it. Connecting has to refuse too, or the connection this hands
    /// back revives a client the application was told was finished.
    #[tokio::test]
    async fn connecting_is_refused_after_the_client_is_shut_down() {
        let client = crate::test_utils::create_test_client().await;
        let _ = client.shutdown().await;

        let error = tokio::time::timeout(Duration::from_millis(500), client.connect())
            .await
            .expect("the refusal must be immediate, with no I/O attempted")
            .expect_err("a shut-down client must refuse to connect");
        assert!(matches!(error, ConnectError::Shutdown));
    }

    /// The post-pairing 515 ends a connection with `expected_disconnect` set,
    /// and the read loop exits on the first frame it decodes while that holds.
    /// `run` clears it at the top of each attempt; a caller driving connections
    /// itself gets the same start, or its second connection dies on arrival.
    #[tokio::test]
    async fn connecting_clears_the_retired_connection_expected_disconnect() {
        let client = crate::test_utils::create_test_client().await;
        client.expect_session_disconnect();

        // The reset runs before any I/O, so the attempt itself need not finish.
        let _ = tokio::time::timeout(Duration::from_millis(500), client.connect()).await;

        assert!(
            !client.expected_session_disconnect(Ordering::Relaxed),
            "a new connection must not inherit the previous one's disconnect verdict"
        );
    }

    /// A read that is dropped mid-connection has stopped reading, so the flag
    /// that says otherwise has to come back. Left standing it would refuse the
    /// next `run()` as already running and admit requests to a dead reader.
    #[tokio::test]
    async fn a_cancelled_read_gives_the_reader_flag_back() {
        let fixture = PendingFrame::new().await;
        // The fixture client is pre-marked as driven; this one does the driving.
        fixture
            .client
            .set_driver_running_for_test(false, Ordering::SeqCst);

        let cancelled = tokio::time::timeout(
            Duration::from_millis(200),
            fixture
                .client
                .connection_for_test()
                .read_until_disconnected(),
        )
        .await;

        assert!(
            cancelled.is_err(),
            "the read must still be waiting for frames when the timeout cancels it"
        );
        assert!(
            !fixture.client.driver_running(Ordering::SeqCst),
            "a cancelled read must not leave the client advertising a reader"
        );
    }

    /// The connection handed back by `connect` is a borrow, so the happy path
    /// carries the same bytes and the same allocations it did when connecting
    /// resolved to `()`. Compositional, so widths and repacks do not matter.
    /// Rebaseline per [layout asserts](../../agent_docs/testing.md).
    #[test]
    fn handing_back_a_connection_costs_the_caller_nothing() {
        assert_eq!(
            size_of::<Result<Connection<'static>, ConnectError>>(),
            size_of::<Result<(), ConnectError>>()
        );
    }

    #[tokio::test]
    async fn wait_for_socket_ready_resolves_immediately_once_connected() {
        let client = crate::test_utils::create_test_client().await;
        client.set_connected_for_test(true);

        client
            .wait_for_socket_ready(Duration::from_millis(50))
            .await
            .expect("an already connected client must not wait");
    }

    #[tokio::test]
    async fn wait_for_socket_ready_times_out_at_the_socket_stage() {
        let client = crate::test_utils::create_test_client().await;

        let timeout = Duration::from_millis(50);
        let error = client
            .wait_for_socket_ready(timeout)
            .await
            .expect_err("a disconnected client must time out");
        assert!(matches!(
            error,
            ConnectError::Timeout {
                stage: ConnectStage::Socket,
                timeout: waited,
            } if waited == timeout
        ));
    }

    #[tokio::test]
    async fn wait_for_session_ready_resolves_immediately_once_fully_ready() {
        let client = crate::test_utils::create_test_client().await;
        client.set_connected_for_test(true);
        client.set_logged_in_for_test(true, Ordering::Relaxed);
        client.set_ready_for_test(true, Ordering::Relaxed);

        client
            .wait_for_session_ready(Duration::from_millis(50))
            .await
            .expect("a fully ready client must not wait");
    }

    #[tokio::test]
    async fn wait_for_session_ready_times_out_at_the_ready_stage() {
        let client = crate::test_utils::create_test_client().await;
        // Connected but never logged in: readiness, not the socket, is missing.
        client.set_connected_for_test(true);

        let timeout = Duration::from_millis(50);
        let error = client
            .wait_for_session_ready(timeout)
            .await
            .expect_err("a client that never logged in must time out");
        assert!(matches!(
            error,
            ConnectError::Timeout {
                stage: ConnectStage::Ready,
                timeout: waited,
            } if waited == timeout
        ));
    }

    #[tokio::test]
    async fn stale_generation_publication_cannot_mark_replacement_ready() {
        let client = crate::test_utils::create_test_client().await;
        let events = Arc::new(crate::test_utils::TestEventCollector::default());
        client.subscribe_handler(events.clone()).detach();
        client.set_connected_for_test(true);
        let first = client
            .claim_session_authentication()
            .expect("first authentication claim");
        let stale_generation = first.generation().get();
        assert!(client.admit_session_authentication(first));
        // The stale finisher passed its announcement check here.
        assert!(client.still_announceable(stale_generation));

        let mut survivor = std::pin::pin!(client.wait_for_session_ready(Duration::from_secs(5)));
        let mut cancelled = Box::pin(client.wait_for_session_ready(Duration::from_secs(5)));
        assert!(futures::poll!(survivor.as_mut()).is_pending());
        assert!(futures::poll!(cancelled.as_mut()).is_pending());
        drop(cancelled);

        // Cleanup retires the first generation and a replacement admits.
        client.invalidate_session_authentication();
        client.advance_session_generation();
        let replacement = client
            .claim_session_authentication()
            .expect("replacement authentication claim");
        let current_generation = replacement.generation().get();
        assert!(client.admit_session_authentication(replacement));

        // The descheduled finisher publishes now, for its own generation.
        client.publish_connected(stale_generation);
        assert!(!client.is_session_ready());
        assert!(futures::poll!(survivor.as_mut()).is_pending());
        assert_eq!(
            events
                .events()
                .iter()
                .filter(|event| matches!(&***event, Event::Connected(_)))
                .count(),
            0
        );

        client.publish_connected(current_generation);
        assert!(client.is_session_ready());
        assert!(matches!(
            futures::poll!(survivor.as_mut()),
            std::task::Poll::Ready(Ok(()))
        ));
        assert_eq!(
            events
                .events()
                .iter()
                .filter(|event| matches!(&***event, Event::Connected(_)))
                .count(),
            1
        );
    }

    fn assert_logout_shutdown(client: &Client, report: &LogoutReport) {
        assert!(!client.session_state.load(Ordering::Relaxed));
        assert!(!client.is_socket_connected());
        assert!(client.shutdown_signal().is_fired());
        assert_eq!(report.shutdown.inbound, DrainOutcome::Completed);
        assert_eq!(report.shutdown.outbound, DrainOutcome::Completed);
        assert_eq!(report.shutdown.signal_settle, DrainOutcome::Completed);
        assert!(report.shutdown.device.is_ok());
        assert_eq!(report.shutdown.message_secrets.failed_batches, 0);
    }

    async fn seed_logout_identity(client: &Client) -> Jid {
        let jid = Jid::pn("15550000001").with_device(7);
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(jid.clone())))
            .await;
        jid
    }

    #[tokio::test]
    async fn logout_tears_down_an_offline_client_without_sending_the_iq() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        seed_logout_identity(&client).await;
        client.set_connected_for_test(false);
        let report = tokio::time::timeout(Duration::from_secs(5), client.logout())
            .await
            .expect("logout must not block on an offline client");
        assert!(matches!(
            report.deregistration,
            DeregistrationOutcome::NotAttempted(DeregistrationSkipReason::Offline)
        ));
        assert!(transport.sent().is_empty(), "offline logout must not send");
        assert_logout_shutdown(&client, &report);
    }

    #[tokio::test]
    async fn primary_logout_closes_locally_without_unlinking_device_zero() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let pn = Jid::new("15550000001", wacore_binary::Server::Pn);
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(pn)))
            .await;
        let snapshot = client.persistence_manager.get_device_snapshot();
        let binding = wacore::store::MobileSessionBinding::new(
            wacore::types::byte_roles::EnvironmentHash::from_bytes([1; 32]),
            snapshot.mobile_identity_hash(),
            wacore::store::StoredMobilePlatform::Android,
            wacore::types::byte_roles::MobileRegistrationContext::default(),
            None,
        )
        .expect("synthetic primary binding");
        client
            .persistence_manager
            .process_command(DeviceCommand::SetMobileSessionBinding(binding))
            .await;
        let report = tokio::time::timeout(Duration::from_secs(5), client.logout())
            .await
            .expect("local primary logout must terminate");
        assert!(matches!(
            report.deregistration,
            DeregistrationOutcome::NotAttempted(DeregistrationSkipReason::MobilePrimary)
        ));
        assert!(
            transport.sent().is_empty(),
            "primary logout must not unlink a companion"
        );
        assert_logout_shutdown(&client, &report);
        assert!(
            client
                .persistence_manager
                .get_device_snapshot()
                .mobile_session
                .is_some(),
            "local shutdown must retain registered phone credentials"
        );
    }

    #[tokio::test]
    async fn logout_without_identity_reports_no_attempt_even_with_a_socket() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let report = tokio::time::timeout(Duration::from_secs(5), client.logout())
            .await
            .expect("missing identity must not block logout");
        match &report.deregistration {
            DeregistrationOutcome::NotAttempted(DeregistrationSkipReason::MissingIdentity {
                source,
            }) => assert!(matches!(source, ClientError::NotLoggedIn)),
            other => panic!("unexpected deregistration: {other:?}"),
        }
        assert!(transport.sent().is_empty(), "no identity means no IQ");
        assert_logout_shutdown(&client, &report);
    }

    #[tokio::test]
    async fn logout_still_tears_down_when_the_deregistration_iq_fails() {
        let client = crate::test_utils::create_test_client().await;
        seed_logout_identity(&client).await;
        // Flagged connected with identity but no socket: invoke the executor,
        // then preserve its local failure rather than claiming a wire send.
        client.set_connected_for_test(true);
        let report = tokio::time::timeout(Duration::from_secs(5), client.logout())
            .await
            .expect("a failed deregistration IQ must not block logout");
        match &report.deregistration {
            DeregistrationOutcome::Failed { source } => {
                assert!(matches!(source, crate::request::IqError::NotConnected));
            }
            other => panic!("IQ failure lost: {other:?}"),
        }
        assert_logout_shutdown(&client, &report);
    }

    #[tokio::test]
    async fn logout_preserves_the_failed_transport_send_source() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        seed_logout_identity(&client).await;
        transport.fail_next_sends(1);
        let report = tokio::time::timeout(Duration::from_secs(5), client.logout())
            .await
            .expect("transport failure must not block local shutdown");
        match &report.deregistration {
            DeregistrationOutcome::Failed { source } => {
                assert!(matches!(source, crate::request::IqError::EncryptSend(_)));
                let error = std::error::Error::source(source).expect("typed send source");
                let original = error.source().expect("original transport source");
                assert_eq!(original.to_string(), "injected transport failure");
            }
            other => panic!("transport source lost: {other:?}"),
        }
        assert_eq!(transport.failed_sends(), 1);
        assert!(
            transport.sent().is_empty(),
            "failed send must not be confirmed"
        );
        assert_logout_shutdown(&client, &report);
    }

    #[tokio::test]
    async fn logout_preserves_synthetic_iq_success_and_rejection_without_erasing_keys() {
        use crate::test_utils::{answer_iq, decode_sent_iq};
        use wacore_binary::builder::NodeBuilder;

        for rejected in [false, true] {
            let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
            let (client, transport) =
                crate::test_utils::create_iq_test_client_with_backend(backend.clone()).await;
            let jid = seed_logout_identity(&client).await;
            let before = client.persistence_manager.get_device_snapshot();
            let logout = tokio::spawn({
                let client = Arc::clone(&client);
                async move { client.logout().await }
            });
            let request = decode_sent_iq(&transport, 0).await;
            let request = request.get();
            assert_eq!(request.tag.as_ref(), "iq");
            assert_eq!(
                request.attrs().optional_string("xmlns").as_deref(),
                Some("md")
            );
            assert_eq!(
                request.attrs().optional_string("type").as_deref(),
                Some("set")
            );
            let child = request
                .get_optional_child("remove-companion-device")
                .expect("logout child");
            assert_eq!(child.attrs().optional_jid("jid"), Some(jid));
            assert_eq!(
                child.attrs().optional_string("reason").as_deref(),
                Some("user_initiated")
            );
            let id = request
                .attrs()
                .optional_string("id")
                .expect("IQ id")
                .into_owned();
            let mut response = NodeBuilder::new("iq")
                .attr("id", id.as_str())
                .attr("type", if rejected { "error" } else { "result" });
            if rejected {
                response = response.children([NodeBuilder::new("error")
                    .attr("code", "503")
                    .attr("text", "synthetic rejection")
                    .attr("type", "wait")
                    .attr("backoff", "17")
                    .build()]);
            }
            let delivered = answer_iq(&client, &id, &response.build()).await;
            let report = tokio::time::timeout(Duration::from_secs(5), logout)
                .await
                .expect("synthetic response must complete logout")
                .expect("logout task");
            match (&report.deregistration, rejected) {
                (DeregistrationOutcome::Confirmed, false) => {}
                (
                    DeregistrationOutcome::Failed {
                        source:
                            crate::request::IqError::ServerError {
                                code,
                                text,
                                error_type,
                                backoff,
                                response,
                            },
                    },
                    true,
                ) => {
                    assert_eq!(*code, 503);
                    assert_eq!(text, "synthetic rejection");
                    assert_eq!(error_type.as_deref(), Some("wait"));
                    assert_eq!(*backoff, Some(17));
                    assert!(Arc::ptr_eq(&delivered, response.as_arc()));
                }
                other => panic!("incorrect IQ observation: {other:?}"),
            }
            assert_eq!(transport.sent().len(), 1, "no extra network policy");
            assert_logout_shutdown(&client, &report);
            assert!(matches!(
                client.run().await,
                RunCompletionReason::ShutdownRequested
            ));
            assert!(matches!(
                client.connect().await,
                Err(ConnectError::Shutdown)
            ));
            let reloaded = PersistenceManager::new(backend)
                .await
                .expect("reload store");
            let after = reloaded.get_device_snapshot();
            assert_eq!(after.pn, before.pn, "logout must not erase identity");
            assert_eq!(after.adv_secret_key, before.adv_secret_key);
        }
    }

    #[tokio::test]
    async fn connect_rejects_an_already_connected_client() {
        let client = crate::test_utils::create_test_client().await;
        client.set_connected_for_test(true);

        let error = client
            .connect()
            .await
            .expect_err("connecting twice must be refused");
        assert!(matches!(error, ConnectError::AlreadyConnected));
    }

    /// Where the run loop's own account of itself lands.
    const RUN_LOOP_LOG: &str = "whatsapp_rust::client::lifecycle";

    /// A transport factory that parks in `create_transport()` until released,
    /// holding the run loop inside a connect attempt. That is the window a
    /// caller's `shutdown()` lands in, and parking it makes the interleaving
    /// a fixture instead of a race.
    struct ParkedConnect {
        entered: async_channel::Sender<()>,
        release: async_channel::Receiver<()>,
    }

    #[async_trait::async_trait]
    impl crate::transport::TransportFactory for ParkedConnect {
        async fn create_transport(
            &self,
        ) -> Result<
            (
                Arc<dyn crate::transport::Transport>,
                async_channel::Receiver<crate::transport::TransportEvent>,
            ),
            crate::transport::TransportError,
        > {
            let _ = self.entered.send(()).await;
            let _ = self.release.recv().await;
            // No socket is ever opened: what these tests are about is the
            // branch the loop takes once an attempt has ended, and a failed
            // attempt reaches it by the same route a dropped connection does.
            Err("this factory never opens a transport".into())
        }
    }

    /// A client whose every connect attempt parks. `entered` yields one item
    /// per attempt reached; each `release` item lets one attempt fail, and
    /// dropping the sender releases all the rest.
    async fn client_parked_in_connect() -> (
        Arc<Client>,
        async_channel::Receiver<()>,
        async_channel::Sender<()>,
    ) {
        let (entered_tx, entered_rx) = async_channel::bounded(4);
        let (release_tx, release_rx) = async_channel::bounded(4);
        let client =
            crate::test_utils::create_test_client_with_transport_factory(Arc::new(ParkedConnect {
                entered: entered_tx,
                release: release_rx,
            }))
            .await;
        (client, entered_rx, release_tx)
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_live_reader_can_start_a_new_supervisor() {
        let (client, entered, _release) = client_parked_in_connect().await;
        let transport = Arc::new(crate::transport::mock::StallingMockTransport::new());
        let _socket = publish_transport_for_test(&client, transport).await;
        let (_events, receiver) = async_channel::bounded(1);
        *client.transport_events.lock().await = Some(receiver);
        let reader = tokio::spawn({
            let client = Arc::clone(&client);
            async move { client.connection_for_test().read_until_disconnected().await }
        });
        loop {
            if client.driver_running(Ordering::Acquire)
                && client.transport_events.lock().await.is_none()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
        reader.abort();
        assert!(reader.await.unwrap_err().is_cancelled());
        assert!(!client.driver_running(Ordering::Acquire));
        assert!(client.is_socket_connected());

        let run = tokio::spawn({
            let client = Arc::clone(&client);
            async move { client.run().await }
        });
        let redial = tokio::time::timeout(Duration::from_secs(5), entered.recv()).await;
        run.abort();
        let _ = run.await;
        assert!(
            redial.is_ok(),
            "a restarted supervisor must retire the unread connection and reach the next dial"
        );
    }

    #[tokio::test]
    async fn cancelling_run_releases_its_driver_claim() {
        let (client, entered, _release) = client_parked_in_connect().await;
        let run = tokio::spawn({
            let client = client.clone();
            async move { client.run().await }
        });
        tokio::time::timeout(Duration::from_secs(5), entered.recv())
            .await
            .unwrap()
            .unwrap();
        run.abort();
        assert!(run.await.unwrap_err().is_cancelled());
        assert!(
            !client.driver_running(Ordering::SeqCst),
            "cancelled supervision retained the driver claim"
        );
    }

    /// A successful dial held behind a barrier, with a close that never
    /// acknowledges cancellation. No connection is opened outside the mock.
    struct AbandonedDial {
        entered: async_channel::Sender<()>,
        release: async_channel::Receiver<()>,
        transport: Arc<dyn crate::transport::Transport>,
        invalid_handshake: bool,
    }

    #[async_trait::async_trait]
    impl crate::transport::TransportFactory for AbandonedDial {
        async fn create_transport(
            &self,
        ) -> Result<
            (
                Arc<dyn crate::transport::Transport>,
                async_channel::Receiver<crate::transport::TransportEvent>,
            ),
            crate::transport::TransportError,
        > {
            self.entered.send(()).await.expect("observe dial");
            self.release.recv().await.expect("release dial");
            let (events, receiver) = async_channel::bounded(1);
            if self.invalid_handshake {
                // Empty protobuf ServerHello is invalid, independently of
                // certificates, identities and the generated ephemeral key.
                events
                    .send(crate::transport::TransportEvent::DataReceived(
                        bytes::Bytes::from_static(&[0, 0, 0]),
                    ))
                    .await
                    .expect("enqueue malformed handshake");
            }
            Ok((self.transport.clone(), receiver))
        }
    }

    fn abandoned_dial(
        transport: Arc<dyn crate::transport::Transport>,
        invalid_handshake: bool,
    ) -> (
        Arc<AbandonedDial>,
        async_channel::Receiver<()>,
        async_channel::Sender<()>,
    ) {
        let (entered, observer) = async_channel::bounded(4);
        let (release, barrier) = async_channel::bounded(4);
        (
            Arc::new(AbandonedDial {
                entered,
                release: barrier,
                transport,
                invalid_handshake,
            }),
            observer,
            release,
        )
    }

    async fn client_with_abandoned_dial(factory: Arc<AbandonedDial>) -> Arc<Client> {
        client_with_mock_dial(factory, handshake::NoiseCertPolicy::Strict).await
    }

    async fn client_with_mock_dial(
        factory: Arc<dyn crate::transport::TransportFactory>,
        cert_policy: handshake::NoiseCertPolicy,
    ) -> Arc<Client> {
        let persistence = Arc::new(
            PersistenceManager::new(crate::test_utils::create_test_backend().await)
                .await
                .expect("test persistence"),
        );
        let (client, _) = Client::builder()
            .with_runtime(crate::runtime_impl::TokioRuntime)
            .with_persistence_manager(persistence)
            .with_transport_factory_arc(factory)
            .with_noise_cert_policy(cert_policy)
            .with_http_client(crate::test_utils::MockHttpClient)
            .with_version_override((2, 3000, 123456789))
            .build()
            .await
            .expect("test client")
            .into_parts();
        client.enter_live_mode_for_tests();
        client
    }

    async fn assert_abandoned_attempt_cleared(client: &Client) {
        assert!(!client.connection_attempt_active(Ordering::SeqCst));
        assert!(!client.is_socket_connected());
        assert!(client.transport.lock().await.is_none());
        assert!(client.transport_events.lock().await.is_none());
        assert!(
            client
                .noise_socket
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_none()
        );
    }

    #[tokio::test]
    async fn connect_cancellation_does_not_retain_an_additional_event() {
        let client = crate::test_utils::create_test_client().await;
        // Model the session event already used by connected work.
        drop(client.session_state_notifier.listen());
        let shutdown = client.shutdown_signal();
        let (sample, ()) = crate::test_alloc::heap_sample(|| {
            let mut waiter = std::pin::pin!(client.wait_for_connect_shutdown(&shutdown));
            let mut context = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(waiter.as_mut().poll(&mut context).is_pending());
        });
        assert_eq!(
            sample.retained, 0,
            "a transient connect wait retained heap: {sample:?}"
        );
    }

    #[tokio::test]
    async fn connect_cancellation_filters_session_hints_and_catches_sticky_shutdown() {
        let client = crate::test_utils::create_test_client().await;
        let shutdown = client.shutdown_signal();
        let mut waiter = std::pin::pin!(client.wait_for_connect_shutdown(&shutdown));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(waiter.as_mut().poll(&mut context).is_pending());
        client.notify_session_state();
        assert!(waiter.as_mut().poll(&mut context).is_pending());
        client.signal_shutdown_sync();
        assert!(waiter.as_mut().poll(&mut context).is_ready());
        let mut late = std::pin::pin!(client.wait_for_connect_shutdown(&shutdown));
        assert!(late.as_mut().poll(&mut context).is_ready());
    }

    struct ShutdownConnectHttp(async_channel::Sender<&'static str>);

    #[async_trait::async_trait]
    impl crate::http::HttpClient for ShutdownConnectHttp {
        async fn execute(
            &self,
            _: crate::http::HttpRequest,
        ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
            self.0.send("version").await.unwrap();
            std::future::pending().await
        }
    }

    struct ShutdownConnectTransport {
        entered: async_channel::Sender<&'static str>,
        pending_send: bool,
        stalled_close: bool,
        closes: AtomicU32,
    }

    #[async_trait::async_trait]
    impl crate::transport::Transport for ShutdownConnectTransport {
        async fn send(&self, _: bytes::Bytes) -> Result<(), crate::transport::TransportError> {
            self.entered.send("handshake").await.unwrap();
            if self.pending_send {
                std::future::pending::<()>().await;
            }
            Ok(())
        }

        async fn disconnect(&self) {
            self.closes.fetch_add(1, Ordering::SeqCst);
            if self.stalled_close {
                std::future::pending::<()>().await;
            }
        }
    }

    struct ShutdownConnectFactory {
        transport: Arc<ShutdownConnectTransport>,
        pending_dial: bool,
        // Keep the receiver open without supplying a server hello.
        events: async_channel::Receiver<crate::transport::TransportEvent>,
        _sender: async_channel::Sender<crate::transport::TransportEvent>,
    }

    #[async_trait::async_trait]
    impl crate::transport::TransportFactory for ShutdownConnectFactory {
        async fn create_transport(
            &self,
        ) -> Result<
            (
                Arc<dyn crate::transport::Transport>,
                async_channel::Receiver<crate::transport::TransportEvent>,
            ),
            crate::transport::TransportError,
        > {
            self.transport.entered.send("transport").await.unwrap();
            if self.pending_dial {
                std::future::pending::<()>().await;
            }
            Ok((self.transport.clone(), self.events.clone()))
        }
    }

    async fn shutdown_interrupts_connect(
        pending_version: bool,
        pending_dial: bool,
        pending_send: bool,
        stalled_close: bool,
    ) {
        let (entered, observed) = async_channel::unbounded();
        let transport = Arc::new(ShutdownConnectTransport {
            entered: entered.clone(),
            pending_send,
            stalled_close,
            closes: AtomicU32::new(0),
        });
        let (sender, events) = async_channel::bounded(1);
        let factory = Arc::new(ShutdownConnectFactory {
            transport: transport.clone(),
            pending_dial,
            events,
            _sender: sender,
        });
        let persistence = Arc::new(
            PersistenceManager::new(crate::test_utils::create_test_backend().await)
                .await
                .unwrap(),
        );
        let builder = Client::builder()
            .with_runtime(crate::runtime_impl::TokioRuntime)
            .with_persistence_manager(persistence)
            .with_transport_factory_arc(factory)
            .with_http_client(ShutdownConnectHttp(entered));
        let (client, _) = if pending_version {
            builder.build().await
        } else {
            builder.with_version_override((2, 3000, 1)).build().await
        }
        .unwrap()
        .into_parts();
        let attempt = tokio::spawn({
            let client = client.clone();
            async move { client.connect().await.map(|_| ()) }
        });
        // Await actual entry into each pending stage, without advancing time.
        let expected = if pending_version || pending_dial {
            "transport"
        } else {
            "handshake"
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut version_seen = !pending_version;
            let mut stage_seen = false;
            while !version_seen || !stage_seen {
                let stage = observed.recv().await.unwrap();
                version_seen |= stage == "version";
                stage_seen |= stage == expected;
            }
        })
        .await
        .expect("connect must reach the pending stage");
        let started = tokio::time::Instant::now();
        let _report = client.shutdown().await;
        let result = tokio::time::timeout(Duration::from_secs(3), attempt)
            .await
            .expect("shutdown must interrupt connect before its 20s timeout")
            .unwrap();
        assert!(matches!(result, Err(ConnectError::Shutdown)));
        assert_eq!(
            transport.closes.load(Ordering::SeqCst),
            u32::from(!pending_dial)
        );
        assert_eq!(
            started.elapsed(),
            if stalled_close {
                Client::TRANSPORT_CLOSE_TIMEOUT
            } else {
                Duration::ZERO
            }
        );
        assert_abandoned_attempt_cleared(&client).await;
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_interrupts_pending_transport() {
        shutdown_interrupts_connect(false, true, false, false).await;
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_interrupts_pending_version_and_transport() {
        shutdown_interrupts_connect(true, true, false, false).await;
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_interrupts_pending_version_and_closes_open_transport() {
        shutdown_interrupts_connect(true, false, false, false).await;
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_interrupts_pending_handshake_send_with_bounded_close() {
        shutdown_interrupts_connect(false, false, true, true).await;
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_interrupts_pending_handshake_response() {
        shutdown_interrupts_connect(false, false, false, false).await;
    }

    #[tokio::test(start_paused = true)]
    async fn abandoned_dial_stalled_close_preserves_pause_and_resume_generation() {
        for resume_before_dial_returns in [false, true] {
            let transport = Arc::new(crate::transport::mock::StallingMockTransport::new());
            let (factory, entered, release) = abandoned_dial(transport.clone(), false);
            let client = client_with_abandoned_dial(factory).await;
            let attempt = tokio::spawn({
                let client = client.clone();
                async move { client.connect().await.map(|_| ()) }
            });
            next_connect_attempt(&entered).await;
            client.pause().await;
            if resume_before_dial_returns {
                client.resume();
            }
            release.send(()).await.expect("release dial");
            let started = tokio::time::Instant::now();
            let result = tokio::time::timeout(Duration::from_secs(3), attempt)
                .await
                .expect("stalled close must respect the two-second deadline")
                .expect("connect task");
            assert!(matches!(result, Err(ConnectError::Paused)));
            assert_eq!(started.elapsed(), Client::TRANSPORT_CLOSE_TIMEOUT);
            assert_eq!(transport.disconnects_started(), 1);
            assert_abandoned_attempt_cleared(&client).await;

            // The RAII connecting guard must admit the next generation after
            // resume. Shut it down while dial is parked to avoid a handshake.
            client.resume();
            let next = tokio::spawn({
                let client = client.clone();
                async move { client.connect().await.map(|_| ()) }
            });
            next_connect_attempt(&entered).await;
            let _ = client.shutdown().await;
            assert!(matches!(
                tokio::time::timeout(Duration::from_secs(3), next)
                    .await
                    .expect("next generation bounded close")
                    .expect("next connect task"),
                Err(ConnectError::Shutdown)
            ));
            assert_eq!(transport.disconnects_started(), 1, "next dial never opened");
            assert_abandoned_attempt_cleared(&client).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_cancels_dial_before_transport_opens() {
        let transport = Arc::new(crate::transport::mock::StallingMockTransport::new());
        let (factory, entered, _release) = abandoned_dial(transport.clone(), false);
        let client = client_with_abandoned_dial(factory).await;
        let attempt = tokio::spawn({
            let client = client.clone();
            async move { client.connect().await.map(|_| ()) }
        });
        next_connect_attempt(&entered).await;
        let _ = client.shutdown().await;
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(3), attempt)
                .await
                .expect("shutdown refusal must outlive only the close budget")
                .expect("connect task"),
            Err(ConnectError::Shutdown)
        ));
        assert_eq!(
            transport.disconnects_started(),
            0,
            "dial was cancelled before opening"
        );
        assert_abandoned_attempt_cleared(&client).await;
    }

    #[tokio::test(start_paused = true)]
    async fn bot_shutdown_joins_pending_dial_without_releasing_it() {
        let transport = Arc::new(crate::transport::mock::StallingMockTransport::new());
        let (factory, entered, _release) = abandoned_dial(transport.clone(), false);
        let bot = crate::bot::Bot::builder()
            .with_backend_arc(crate::test_utils::create_test_backend().await)
            .with_transport_factory_arc(factory)
            .with_http_client(crate::test_utils::MockHttpClient)
            .with_runtime(crate::runtime_impl::TokioRuntime)
            .with_version((2, 3000, 123456789))
            .build()
            .await
            .expect("test bot");
        let client = bot.client();
        let handle = bot.spawn();
        next_connect_attempt(&entered).await;
        let shutdown = tokio::spawn(handle.shutdown());
        crate::test_utils::poll_until("terminal shutdown requested", || client.is_terminal()).await;
        let report = tokio::time::timeout(Duration::from_secs(3), shutdown)
            .await
            .expect("BotHandle must join the abandoned attempt after bounded close")
            .expect("shutdown task");
        assert!(matches!(
            report.run,
            crate::bot::BotRunOutcome::Completed(RunCompletionReason::ShutdownRequested)
        ));
        assert_eq!(
            transport.disconnects_started(),
            0,
            "dial was cancelled before opening"
        );
        assert_abandoned_attempt_cleared(&client).await;
    }

    #[tokio::test(start_paused = true)]
    async fn abandoned_dial_stalled_close_preserves_invalid_handshake_error() {
        let (transport, _close_entered, _close_release, closes) = parked_transport();
        let (factory, entered, release) = abandoned_dial(transport, true);
        let client = client_with_abandoned_dial(factory).await;
        let attempt = tokio::spawn({
            let client = client.clone();
            async move { client.connect().await.map(|_| ()) }
        });
        next_connect_attempt(&entered).await;
        release.send(()).await.expect("release dial");
        let result = tokio::time::timeout(Duration::from_secs(3), attempt)
            .await
            .expect("handshake failure cleanup must respect the close deadline")
            .expect("connect task");
        assert!(
            matches!(
                &result,
                Err(ConnectError::Handshake(handshake::HandshakeError::Core(
                    handshake::CoreHandshakeError::CertVerification(message)
                ))) if message == "Error parsing server hello: Handshake response is missing required parts"
            ),
            "the original malformed handshake error must survive cleanup: {result:?}"
        );
        assert_eq!(closes.load(Ordering::SeqCst), 1);
        assert_abandoned_attempt_cleared(&client).await;
    }

    /// Synthetic XX peer using the same transcript and unsigned certificate
    /// fixture as the handshake integration tests. ClientFinish is decrypted
    /// before the test barrier, so releasing it completes a real handshake.
    struct SuccessfulHandshakeTransport {
        state: std::sync::Mutex<
            Option<(
                wacore_noise::NoiseHandshake,
                wacore::libsignal::protocol::KeyPair,
            )>,
        >,
        events: async_channel::Sender<crate::transport::TransportEvent>,
        finish_validated: async_channel::Sender<()>,
        release_finish: async_channel::Receiver<()>,
        closes: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl crate::transport::Transport for SuccessfulHandshakeTransport {
        async fn send(&self, data: bytes::Bytes) -> Result<(), crate::transport::TransportError> {
            use wacore::libsignal::protocol::KeyPair;
            use wacore_binary::consts::{NOISE_PATTERN_XX, WA_CONN_HEADER};
            use waproto::whatsapp as wa;

            let framed = data.strip_prefix(&WA_CONN_HEADER).unwrap_or(&data);
            assert!(framed.len() >= 3, "one length-prefixed handshake frame");
            let length = (usize::from(framed[0]) << 16)
                | (usize::from(framed[1]) << 8)
                | usize::from(framed[2]);
            assert_eq!(framed.len(), length + 3, "complete single handshake frame");
            let message = waproto::codec::handshake_message_decode(&framed[3..])?;
            let response = {
                let mut state = self.state.lock().unwrap();
                if let Some(hello) = message.client_hello.into_option() {
                    assert!(state.is_none(), "exactly one ClientHello");
                    let peer: [u8; 32] = hello
                        .ephemeral
                        .expect("client ephemeral")
                        .try_into()
                        .unwrap();
                    let identity = KeyPair::generate(&mut rand::rng());
                    let ephemeral = KeyPair::generate(&mut rand::rng());
                    let identity_pub: [u8; 32] = *identity.public_key.public_key_bytes();
                    let mut noise =
                        wacore_noise::NoiseHandshake::new(NOISE_PATTERN_XX, &WA_CONN_HEADER)?;
                    noise.authenticate(&peer);
                    noise.authenticate(ephemeral.public_key.public_key_bytes());
                    noise.mix_shared_secret(ephemeral.private_key.serialize(), &peer)?;
                    let encrypted_static = noise.encrypt(&identity_pub)?;
                    noise.mix_shared_secret(identity.private_key.serialize(), &peer)?;
                    let payload = noise.encrypt(
                        &wacore_noise::test_util::build_cert_chain_bytes(&identity_pub),
                    )?;
                    let mut response = wa::HandshakeMessage::default();
                    let mut hello = wa::handshake_message::ServerHello::default();
                    hello.ephemeral = Some(ephemeral.public_key.public_key_bytes().to_vec());
                    hello.r#static = Some(encrypted_static);
                    hello.payload = Some(payload);
                    response.server_hello = waproto::protobuf::MessageField::some(hello);
                    *state = Some((noise, ephemeral));
                    Some(waproto::codec::handshake_message_to_vec(&response))
                } else {
                    let finish = message.client_finish.into_option().expect("ClientFinish");
                    let (mut noise, ephemeral) = state.take().expect("ServerHello sent");
                    let peer: [u8; 32] = noise
                        .decrypt(&finish.r#static.expect("encrypted client static"))?
                        .try_into()
                        .unwrap();
                    noise.mix_shared_secret(ephemeral.private_key.serialize(), &peer)?;
                    let payload =
                        noise.decrypt(&finish.payload.expect("encrypted client payload"))?;
                    #[allow(clippy::disallowed_methods)]
                    let _payload =
                        <wa::ClientPayload as waproto::protobuf::Message>::decode_from_slice(
                            &payload,
                        )?;
                    let _ciphers = noise.finish()?;
                    None
                }
            };
            if let Some(response) = response {
                self.events
                    .send(crate::transport::TransportEvent::DataReceived(
                        wacore::framing::encode_frame(&response, None)?.into(),
                    ))
                    .await?;
            } else {
                self.finish_validated.send(()).await?;
                self.release_finish.recv().await?;
            }
            Ok(())
        }

        async fn disconnect(&self) {
            self.closes.fetch_add(1, Ordering::SeqCst);
            std::future::pending::<()>().await;
        }
    }

    struct SuccessfulHandshakeDial {
        transport: Arc<SuccessfulHandshakeTransport>,
        events: async_channel::Receiver<crate::transport::TransportEvent>,
    }

    #[async_trait::async_trait]
    impl crate::transport::TransportFactory for SuccessfulHandshakeDial {
        async fn create_transport(
            &self,
        ) -> Result<
            (
                Arc<dyn crate::transport::Transport>,
                async_channel::Receiver<crate::transport::TransportEvent>,
            ),
            crate::transport::TransportError,
        > {
            Ok((self.transport.clone(), self.events.clone()))
        }
    }

    async fn successful_handshake_client() -> (
        Arc<Client>,
        Arc<SuccessfulHandshakeTransport>,
        async_channel::Receiver<()>,
        async_channel::Sender<()>,
    ) {
        let (events, receiver) = async_channel::bounded(1);
        let (finish_validated, validated) = async_channel::bounded(1);
        let (release, release_finish) = async_channel::bounded(1);
        let transport = Arc::new(SuccessfulHandshakeTransport {
            state: std::sync::Mutex::new(None),
            events,
            finish_validated,
            release_finish,
            closes: AtomicUsize::new(0),
        });
        let factory = Arc::new(SuccessfulHandshakeDial {
            transport: transport.clone(),
            events: receiver,
        });
        let client = client_with_mock_dial(
            factory,
            handshake::NoiseCertPolicy::DangerSkipCertChainVerify,
        )
        .await;
        (client, transport, validated, release)
    }

    #[tokio::test(start_paused = true)]
    async fn abandoned_successful_handshake_stalled_close_preserves_pause() {
        let (client, transport, validated, release) = successful_handshake_client().await;
        let attempt = tokio::spawn({
            let client = client.clone();
            async move { client.connect().await.map(|_| ()) }
        });
        next_connect_attempt(&validated).await;
        client.pause().await;
        release.send(()).await.expect("complete ClientFinish send");
        let started = tokio::time::Instant::now();
        let result = tokio::time::timeout(Duration::from_secs(3), attempt)
            .await
            .expect("post-handshake refusal close must respect its deadline")
            .expect("connect task");
        assert!(matches!(result, Err(ConnectError::Paused)), "{result:?}");
        assert_eq!(started.elapsed(), Client::TRANSPORT_CLOSE_TIMEOUT);
        assert_eq!(transport.closes.load(Ordering::SeqCst), 1);
        assert_abandoned_attempt_cleared(&client).await;
    }

    #[tokio::test(start_paused = true)]
    async fn abandoned_publication_stalled_close_preserves_shutdown() {
        let (client, transport, validated, release) = successful_handshake_client().await;
        let publication = client.connection_publish.lock().await;
        let attempt = tokio::spawn({
            let client = client.clone();
            async move { client.connect().await.map(|_| ()) }
        });
        next_connect_attempt(&validated).await;
        // This sentinel is overwritten only after successful handshake and
        // the preceding refusal check. Holding publication keeps all slots
        // unpublished while we observe that exact checkpoint.
        client.authenticated_generation.store(17, Ordering::SeqCst);
        release.send(()).await.expect("complete ClientFinish send");
        crate::test_utils::poll_until("post-handshake refusal check passed", || {
            client.authenticated_generation.load(Ordering::SeqCst) == NO_AUTHENTICATED_GENERATION
        })
        .await;
        assert!(client.transport.lock().await.is_none());
        client.signal_shutdown_sync();
        drop(publication);
        let started = tokio::time::Instant::now();
        let result = tokio::time::timeout(Duration::from_secs(3), attempt)
            .await
            .expect("publication retraction close must respect its deadline")
            .expect("connect task");
        assert!(matches!(result, Err(ConnectError::Shutdown)), "{result:?}");
        assert_eq!(started.elapsed(), Client::TRANSPORT_CLOSE_TIMEOUT);
        assert_eq!(transport.closes.load(Ordering::SeqCst), 1);
        assert_abandoned_attempt_cleared(&client).await;
    }

    /// Blocks until the run loop has reached its next connect attempt.
    async fn next_connect_attempt(entered: &async_channel::Receiver<()>) {
        tokio::time::timeout(Duration::from_secs(5), entered.recv())
            .await
            .expect("the run loop must reach a connect attempt")
            .expect("the observer channel must stay open");
    }

    #[tokio::test]
    async fn shutdown_report_preserves_device_and_signal_failure() {
        use crate::store::commands::DeviceCommand;
        use crate::store::error::StoreError;
        use whatsapp_rust_sqlite_storage::{SqliteDatabase, SqliteDatabaseConfig};
        let fail = Arc::new(AtomicBool::new(false));
        let barrier_fail = fail.clone();
        // Same named shared-memory URI supported by create_test_backend.
        let database_url = format!(
            "file:lifecycle-flush-{}?mode=memory&cache=shared",
            std::process::id()
        );
        let database = SqliteDatabase::open(
            &database_url,
            SqliteDatabaseConfig::default().with_commit_barrier(Arc::new(move || {
                let fail = barrier_fail.clone();
                Box::pin(async move {
                    if fail.load(Ordering::Acquire) {
                        Err(StoreError::Io(std::io::Error::other(
                            "synthetic persistence failure",
                        )))
                    } else {
                        Ok(())
                    }
                })
            })),
        )
        .await
        .unwrap();
        let client =
            crate::test_utils::create_test_client_with_backend(Arc::new(database.store(1))).await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetPushName("fictional".into()))
            .await;
        let address = wacore::libsignal::protocol::ProtocolAddress::new("15550000001", 1.into());
        assert!(
            client
                .signal_cache
                .try_put_session(
                    &address,
                    wacore::libsignal::protocol::SessionRecord::new_fresh(),
                )
                .is_ok()
        );
        fail.store(true, Ordering::Release);
        let report = client.shutdown().await;
        assert!(
            report.device.is_err(),
            "logged storage failure must remain observable"
        );
        assert_eq!(report.inbound, DrainOutcome::Failed);
        assert_eq!(report.signal_settle, DrainOutcome::Failed);
        assert_eq!(report.outbound, DrainOutcome::Completed);
        assert!(matches!(
            client.run().await,
            RunCompletionReason::ShutdownRequested
        ));
        assert!(matches!(
            client.connect().await,
            Err(ConnectError::Shutdown)
        ));
        client.resume();
        assert!(matches!(
            client.connect().await,
            Err(ConnectError::Shutdown)
        ));
        fail.store(false, Ordering::Release);
        let fresh =
            crate::test_utils::create_test_client_with_backend(Arc::new(database.store(1))).await;
        assert!(!fresh.shutdown_signal().is_fired());
        let _ = fresh.shutdown().await;
    }

    #[tokio::test]
    async fn inbound_deadline_is_observed_in_shutdown_report() {
        let client = crate::test_utils::create_test_client().await;
        client.swap_message_semaphore(1);
        let permit = client.acquire_message_processing_permit().await;
        let outbound_guard = client.outbound_flush.try_track().unwrap();
        let report = client.shutdown().await;
        assert_eq!(report.inbound, DrainOutcome::TimedOut);
        assert_eq!(report.outbound, DrainOutcome::TimedOut);
        assert_eq!(report.signal_settle, DrainOutcome::TimedOut);
        drop(permit);
        drop(outbound_guard);
        assert_eq!(report.inbound, DrainOutcome::TimedOut);
    }

    #[tokio::test]
    async fn socket_pairing_and_session_ready_are_distinct() {
        let client = crate::test_utils::create_test_client().await;
        client.set_connected_for_test(true);
        client.set_logged_in_for_test(false, Ordering::Relaxed);
        client.set_ready_for_test(false, Ordering::Relaxed);
        client
            .wait_for_socket_ready(Duration::from_secs(1))
            .await
            .unwrap();
        assert!(client.is_socket_ready());
        assert!(!client.is_session_ready());
        let waiter = tokio::spawn({
            let client = client.clone();
            async move { client.wait_for_session_ready(Duration::from_secs(5)).await }
        });
        crate::test_utils::wait_for_notifier_listeners(&client.connected_notifier, 1).await;
        client.set_logged_in_for_test(true, Ordering::Relaxed);
        // Authentication and even a spurious notification are not critical-sync completion.
        client.connected_notifier.notify(usize::MAX);
        tokio::task::yield_now().await;
        crate::test_utils::wait_for_notifier_listeners(&client.connected_notifier, 1).await;
        assert!(!waiter.is_finished());
        client.publish_connected(client.connection_generation.load(Ordering::SeqCst));
        waiter.await.unwrap().unwrap();
        assert!(client.is_session_ready());
        client.wait_for_socket_ready(Duration::ZERO).await.unwrap();
        client.wait_for_session_ready(Duration::ZERO).await.unwrap();
        let _ = client.shutdown().await;
    }

    #[tokio::test]
    async fn canonical_run_preserves_stopped_and_pause_remains_reversible() {
        let client = crate::test_utils::create_test_client().await;
        client.pause().await;
        assert!(client.is_paused());
        assert!(!client.shutdown_signal().is_fired());
        let runner = tokio::spawn({
            let client = client.clone();
            async move { client.run().await }
        });
        crate::test_utils::wait_for_notifier_listeners(&client.session_state_notifier, 1).await;
        client.stop_supervision_loop();
        assert!(matches!(
            runner.await.unwrap(),
            RunCompletionReason::Stopped
        ));
        client.resume();
        assert!(!client.is_paused());
        assert!(!client.shutdown_signal().is_fired());
        let _ = client.shutdown().await;
    }

    #[tokio::test]
    async fn a_second_run_reports_already_running_without_stopping_the_first() {
        let (client, entered, release) = client_parked_in_connect().await;
        let first_client = Arc::clone(&client);
        let first = tokio::spawn(async move { first_client.run().await });
        next_connect_attempt(&entered).await;

        assert!(matches!(
            client.run().await,
            RunCompletionReason::AlreadyRunning
        ));
        assert!(!first.is_finished());

        let _ = client.shutdown().await;
        drop(release);
        assert!(matches!(
            first.await.unwrap(),
            RunCompletionReason::ShutdownRequested
        ));
    }

    #[tokio::test]
    async fn disabling_reconnect_after_a_connect_failure_preserves_the_error() {
        let (client, entered, release) = client_parked_in_connect().await;
        client.session_state.store(false, Ordering::Relaxed);
        client.record_protocol_terminal_reason(ProtocolTerminalReason::StreamErrorCode(401));
        let runner = Arc::clone(&client);
        let run = tokio::spawn(async move { runner.run().await });
        next_connect_attempt(&entered).await;
        release.send(()).await.unwrap();

        let reason = run.await.unwrap();
        match reason {
            RunCompletionReason::AutoReconnectDisabled {
                connection: None,
                connect_error: Some(error),
                protocol_error: None,
                ..
            } => assert!(!error.to_string().is_empty()),
            other => panic!("unexpected completion: {other:?}"),
        }
    }

    #[tokio::test]
    async fn expected_stream_flag_during_failed_connect_preserves_no_transport_cause() {
        for code in [401, 409, 516] {
            for conflict in [
                None,
                Some(NodeBuilder::new("conflict").build()),
                Some(NodeBuilder::new("conflict").attr("type", "").build()),
            ] {
                let (client, entered, release) = client_parked_in_connect().await;
                let node = NodeBuilder::new("stream:error")
                    .attr("code", code.to_string())
                    .children(conflict)
                    .build();
                let runner = Arc::clone(&client);
                let run = tokio::spawn(async move { runner.run().await });
                next_connect_attempt(&entered).await;
                client.handle_stream_error(&node.as_node_ref()).await;
                release.send(()).await.unwrap();
                match run.await.unwrap() {
                    RunCompletionReason::AutoReconnectDisabled {
                        connection: None,
                        connect_error: Some(ConnectError::Version(_)),
                        protocol_error,
                    } => assert_eq!(
                        protocol_error,
                        Some(ProtocolTerminalReason::StreamErrorCode(code))
                    ),
                    other => panic!("unexpected completion: {other:?}"),
                }
            }
        }
    }

    // Drive the real handler while a synthetic connect is parked, then consume
    // the run's return directly: no event subscription or cached reason is needed.
    #[tokio::test]
    async fn stream_conflicts_reach_run_completion() {
        for (conflict_type, kind) in [
            ("replaced", ConflictKind::Replaced),
            ("device_removed", ConflictKind::DeviceRemoved),
            ("future_conflict", ConflictKind::Unknown),
        ] {
            let (client, entered, release) = client_parked_in_connect().await;
            let node = NodeBuilder::new("stream:error")
                .children([NodeBuilder::new("conflict")
                    .attr("type", conflict_type)
                    .build()])
                .build();
            let runner = Arc::clone(&client);
            let run = tokio::spawn(async move { runner.run().await });
            next_connect_attempt(&entered).await;
            client.handle_stream_error(&node.as_node_ref()).await;
            release.send(()).await.unwrap();
            match run.await.unwrap() {
                RunCompletionReason::AutoReconnectDisabled {
                    connection: None,
                    connect_error: Some(ConnectError::Version(_)),
                    protocol_error,
                } => assert_eq!(protocol_error, Some(ProtocolTerminalReason::Conflict(kind))),
                other => panic!("unexpected completion for {conflict_type}: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn empty_or_absent_conflict_types_do_not_create_a_terminal_reason() {
        for conflict in [
            None,
            Some(NodeBuilder::new("conflict").build()),
            Some(NodeBuilder::new("conflict").attr("type", "").build()),
        ] {
            let client = crate::test_utils::create_test_client().await;
            client.set_logged_in_for_test(true, Ordering::Relaxed);
            let collector = Arc::new(crate::test_utils::TestEventCollector::default());
            client
                .core
                .event_bus
                .subscribe_handler(collector.clone())
                .detach();
            let node = NodeBuilder::new("stream:error").children(conflict).build();
            client.handle_stream_error(&node.as_node_ref()).await;
            assert_eq!(client.take_protocol_terminal_reason(), None);
            assert!(client.session_state.load(Ordering::Relaxed));
            assert!(client.is_logged_in());
            assert!(!client.expected_session_disconnect(Ordering::Relaxed));
            assert!(
                !collector
                    .events()
                    .iter()
                    .any(|event| matches!(**event, Event::StreamReplaced(_) | Event::LoggedOut(_)))
            );
        }
    }

    #[tokio::test]
    async fn expected_disconnect_during_failed_connect_has_no_connection_cause() {
        let (client, entered, release) = client_parked_in_connect().await;
        client.session_state.store(false, Ordering::Relaxed);
        let runner = Arc::clone(&client);
        let run = tokio::spawn(async move { runner.run().await });
        next_connect_attempt(&entered).await;
        client.expect_session_disconnect();
        release.send(()).await.unwrap();

        let reason = run.await.unwrap();
        match reason {
            RunCompletionReason::AutoReconnectDisabled {
                connection: None,
                connect_error: Some(ConnectError::Version(error)),
                ..
            } => assert!(
                error
                    .to_string()
                    .contains("Failed to fetch latest WhatsApp version")
            ),
            other => panic!("unexpected completion: {other:?}"),
        }
    }

    /// The misreport this branch's guard exists for. `shutdown()` is
    /// terminal: it clears `is_running`, which is the loop's own stop
    /// condition. Landing it while a connect attempt is in flight used to make
    /// the loop announce an immediate reconnect on its way out — and that line
    /// is the only account a reader has of a session that never came back.
    #[tokio::test]
    async fn a_requested_disconnect_is_not_announced_as_a_reconnect() {
        if crate::test_utils::log_capture::delegated_to_child(
            "client::lifecycle::tests::a_requested_disconnect_is_not_announced_as_a_reconnect",
        ) {
            return;
        }
        let logs = crate::test_utils::log_capture::session();
        let (client, entered, release) = client_parked_in_connect().await;

        let runner = Arc::clone(&client);
        let run = tokio::spawn(async move { runner.run().await });
        next_connect_attempt(&entered).await;

        // Parked, so this is guaranteed to land before the loop reaches the
        // branch that reports what happens next.
        let _ = client.shutdown().await;
        drop(release);

        let reason = tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("run() must return once the client has been disconnected")
            .expect("the run task must not panic");
        assert!(matches!(reason, RunCompletionReason::ShutdownRequested));

        let said = logs.records_for(RUN_LOOP_LOG);
        assert!(
            !said
                .iter()
                .any(|(_, message)| message.contains("reconnecting immediately")),
            "a requested disconnect must not announce a reconnect the shutdown forbids: {said:?}",
        );
        assert!(
            said.iter()
                .any(|(_, message)| message.contains("Disconnect requested")),
            "the loop must still say why it stopped: {said:?}",
        );
    }

    /// The case the branch is really for, kept intact: a connection that ended
    /// with `expected_disconnect` set while the loop is still running — the
    /// post-pairing 515 — is announced as an immediate reconnect, and the
    /// attempt that follows is what makes the announcement true.
    #[tokio::test]
    async fn a_protocol_reconnect_is_still_announced_and_still_made() {
        if crate::test_utils::log_capture::delegated_to_child(
            "client::lifecycle::tests::a_protocol_reconnect_is_still_announced_and_still_made",
        ) {
            return;
        }
        let logs = crate::test_utils::log_capture::session();
        let (client, entered, release) = client_parked_in_connect().await;

        let runner = Arc::clone(&client);
        let run = tokio::spawn(async move { runner.run().await });
        next_connect_attempt(&entered).await;

        // What a 515 leaves behind: the end was planned, and nobody asked the
        // client to stop. Set from inside the attempt, so it survives the reset
        // `connect` performs on entry.
        client.expect_session_disconnect();
        release
            .send(())
            .await
            .expect("the release channel must stay open");

        next_connect_attempt(&entered).await;
        let said = logs.records_for(RUN_LOOP_LOG);
        assert!(
            said.iter()
                .any(|(_, message)| message.contains("reconnecting immediately")),
            "an expected disconnect that leaves the loop running still reconnects: {said:?}",
        );

        let _ = client.shutdown().await;
        drop(release);
        tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("run() must return once the client has been disconnected")
            .expect("the run task must not panic");
    }

    /// The wider half of the same window. `run` clears `expected_disconnect` at
    /// the top of every attempt, so a `shutdown()` that lands just before that
    /// reset — anywhere in a window as wide as the 20s connect timeout — leaves
    /// the flag false by the time the branch reads it. Judged on that flag alone
    /// the loop announces a backoff for a reconnect `connect()` is already
    /// refusing, which is the same untrue line one branch further down.
    ///
    /// The clear here stands in for the reset, because the reset runs before the
    /// factory parks and the state it leaves is the whole of what the loop sees.
    #[tokio::test]
    async fn a_disconnect_the_attempt_reset_erased_still_stops_the_loop() {
        if crate::test_utils::log_capture::delegated_to_child(
            "client::lifecycle::tests::a_disconnect_the_attempt_reset_erased_still_stops_the_loop",
        ) {
            return;
        }
        let logs = crate::test_utils::log_capture::session();
        let (client, entered, release) = client_parked_in_connect().await;

        let runner = Arc::clone(&client);
        let run = tokio::spawn(async move { runner.run().await });
        next_connect_attempt(&entered).await;

        let _ = client.shutdown().await;
        client.clear_expected_session_disconnect();
        drop(release);

        let reason = tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("run() must return even with its verdict flag erased")
            .expect("the run task must not panic");
        assert!(matches!(reason, RunCompletionReason::ShutdownRequested));

        let said = logs.records_for(RUN_LOOP_LOG);
        assert!(
            !said
                .iter()
                .any(|(_, message)| message.contains("Will attempt to reconnect in")),
            "a shut-down client owes no backoff, so none may be announced: {said:?}",
        );
        assert!(
            said.iter()
                .any(|(_, message)| message.contains("Disconnect requested")),
            "the loop must still say why it stopped: {said:?}",
        );
    }

    /// The branch's per-connection reset runs whichever exit it takes. Doing it
    /// only on the reconnecting side would leave `stats().reconnect_errors`
    /// reporting failures from before the connection that succeeded — a public
    /// number a change about a log line has no business moving.
    #[tokio::test]
    async fn a_requested_disconnect_still_clears_the_connection_counters() {
        let (client, entered, release) = client_parked_in_connect().await;
        // What a session that struggled and then settled leaves behind.
        client.set_reconnect_errors_for_test(7, Ordering::Relaxed);
        client.set_authenticated_at_for_test(wacore::time::Instant::now());

        let runner = Arc::clone(&client);
        let run = tokio::spawn(async move { runner.run().await });
        next_connect_attempt(&entered).await;

        let _ = client.shutdown().await;
        drop(release);
        tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("run() must return once the client has been disconnected")
            .expect("the run task must not panic");

        assert_eq!(
            client.stats().reconnect_errors,
            0,
            "a planned end owes no backoff, so its counter is cleared on both exits"
        );
        assert!(
            client.authenticated_at_for_test().is_none(),
            "and the auth timestamp is consumed, so no later connect reads it as stable"
        );
    }

    /// The capability the disconnect/reconnect pair left out: go offline, stay
    /// offline for as long as the application wants, come back on its word. The
    /// run loop must open no connection in between, and `run()` must still be
    /// running when it does.
    #[tokio::test]
    async fn a_paused_session_stops_connecting_and_resumes_on_request() {
        let (client, entered, release) = client_parked_in_connect().await;

        let runner = Arc::clone(&client);
        let run = tokio::spawn(async move { runner.run().await });
        next_connect_attempt(&entered).await;

        client.pause().await;
        assert!(client.is_paused(), "the pause is in effect once it returns");
        release
            .send(())
            .await
            .expect("the release channel must stay open");

        // Parked on the session notifier is the loop's own observable for
        // "waiting out a pause" — no sleep can stand in for it.
        crate::test_utils::wait_for_notifier_listeners(&client.session_state_notifier, 1).await;
        assert!(
            entered.is_empty(),
            "a paused loop must not open a connection while it waits"
        );
        assert!(
            !client.is_terminal(),
            "a paused client is between connections, not finished"
        );
        assert!(
            !run.is_finished(),
            "and `run()` is still the call driving it"
        );

        client.resume();
        assert!(!client.is_paused());
        next_connect_attempt(&entered).await;

        let _ = client.shutdown().await;
        drop(release);
        tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("run() must return once the client has been disconnected")
            .expect("the run task must not panic");
    }

    /// A pause is not a failure, so it is not announced as one. The loop owes no
    /// backoff for an offline window the application chose, and a delay logged
    /// here would be a reconnect time any `resume()` is free to beat — the same
    /// class of untrue line the terminal-disconnect branch was fixed for.
    #[tokio::test]
    async fn pausing_announces_no_backoff_it_will_not_wait() {
        if crate::test_utils::log_capture::delegated_to_child(
            "client::lifecycle::tests::pausing_announces_no_backoff_it_will_not_wait",
        ) {
            return;
        }
        let logs = crate::test_utils::log_capture::session();
        let (client, entered, release) = client_parked_in_connect().await;
        // A session that already struggled: without the skip, this is the
        // counter the post-connection branch would build a delay from.
        client.set_reconnect_errors_for_test(6, Ordering::Relaxed);

        let runner = Arc::clone(&client);
        let run = tokio::spawn(async move { runner.run().await });
        next_connect_attempt(&entered).await;

        client.pause().await;
        release
            .send(())
            .await
            .expect("the release channel must stay open");
        // Connecting also listens to session hints so shutdown can cancel it.
        // Wait for this transition's log, rather than a listener that may still
        // belong to the in-flight connect attempt.
        crate::test_utils::poll_until("the run loop to announce the pause", || {
            logs.records_for(RUN_LOOP_LOG)
                .iter()
                .any(|(_, message)| message.contains("Session paused"))
        })
        .await;

        let said = logs.records_for(RUN_LOOP_LOG);
        assert!(
            !said
                .iter()
                .any(|(_, message)| message.contains("Will attempt to reconnect in")),
            "a pause owes no backoff, so none may be announced: {said:?}",
        );
        assert!(
            said.iter()
                .any(|(_, message)| message.contains("Session paused")),
            "the loop must say why it stopped connecting: {said:?}",
        );

        client.resume();
        let _ = client.shutdown().await;
        drop(release);
        tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("run() must return once the client has been disconnected")
            .expect("the run task must not panic");
    }

    /// A pause parks the loop, so `shutdown()` has to reach it there — the
    /// wait is on the session notifier, which every path that clears
    /// `is_running` fires. Missed, the run future outlives the shutdown for as
    /// long as the pause does, which is forever.
    #[tokio::test]
    async fn disconnecting_a_paused_session_still_ends_the_run_loop() {
        let (client, entered, release) = client_parked_in_connect().await;

        let runner = Arc::clone(&client);
        let run = tokio::spawn(async move { runner.run().await });
        next_connect_attempt(&entered).await;

        client.pause().await;
        drop(release);
        crate::test_utils::wait_for_notifier_listeners(&client.session_state_notifier, 1).await;

        let _ = client.shutdown().await;
        let reason = tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("a paused run loop must still return when the client is disconnected")
            .expect("the run task must not panic");
        assert!(matches!(reason, RunCompletionReason::ShutdownRequested));
        assert!(client.is_terminal(), "and the client is finished for good");
    }

    /// The guarantee a loop-only flag could not give. `pause()` returning means
    /// no connection exists and none will be opened — by the run loop or by a
    /// caller reaching for `connect()` directly — until `resume()` lifts it.
    /// Refused, not queued, and not final: the error says so.
    #[tokio::test]
    async fn connecting_is_refused_while_the_session_is_paused() {
        let client = crate::test_utils::create_test_client().await;
        client.pause().await;

        let error = tokio::time::timeout(Duration::from_millis(500), client.connect())
            .await
            .expect("the refusal must be immediate, with no I/O attempted")
            .expect_err("a paused client must refuse to connect");
        assert!(matches!(error, ConnectError::Paused));
        assert!(
            !client.is_terminal(),
            "and refusing is not the same as being finished"
        );

        client.resume();
        // Not `Paused` any more: this one gets as far as the transport the
        // fixture has no server behind, which is the refusal being lifted.
        let after = tokio::time::timeout(Duration::from_secs(5), client.connect()).await;
        assert!(
            !matches!(after, Ok(Err(ConnectError::Paused))),
            "resuming must lift the refusal, got {after:?}"
        );
    }

    /// The half the run loop cannot cover on its own: a `pause()` landing while
    /// an attempt is already opening a transport. Nothing is published for the
    /// teardown to close, so without the re-check inside the connect graph the
    /// attempt goes on to publish a live socket for a client the application
    /// has parked, and `is_paused()` stays true over a session that is online.
    #[tokio::test]
    async fn a_pause_mid_attempt_retracts_the_connection_it_would_have_published() {
        let (client, entered, release) = client_parked_in_connect().await;

        let connecting = tokio::spawn({
            let client = Arc::clone(&client);
            async move { client.connect().await.map(|_| ()) }
        });
        next_connect_attempt(&entered).await;

        // Parked inside the attempt, exactly the window where no transport has
        // been published yet.
        client.pause().await;
        drop(release);

        let refused = tokio::time::timeout(Duration::from_secs(10), connecting)
            .await
            .expect("the attempt must finish once the transport call returns")
            .expect("the connect task must not panic");
        assert!(
            refused.is_err(),
            "an attempt overtaken by a pause must not hand back a connection"
        );
        assert!(
            !client.is_socket_connected(),
            "and must leave nothing published behind it"
        );
        assert!(client.transport.lock().await.is_none());
    }

    /// `connect()` publishes `is_connected` before it hands the `Connection`
    /// back, so a caller that connected directly and has not started reading is
    /// flagged connected with no `drive_connection` behind it to run a teardown.
    /// Pausing there has to do the cleanup itself, or the flag stands for good
    /// and every later `connect()` is refused as `AlreadyConnected` — a pause
    /// that cannot be resumed from.
    #[tokio::test]
    async fn pausing_an_undriven_connection_still_clears_the_connected_flag() {
        let client = crate::test_utils::create_test_client().await;
        let (transport, _entered_rx, release_tx, closes) = parked_transport();
        drop(release_tx); // an ordinary prompt close
        *client.transport.lock().await = Some(transport);
        // What `connect()` leaves behind for a `Connection` nobody drives.
        client.set_connected_for_test(true);
        assert!(!client.driver_running(Ordering::Relaxed), "and no reader");

        tokio::time::timeout(Duration::from_secs(10), client.pause())
            .await
            .expect("pause must not block");

        // At least once: the cleanup closes the socket too, and transports make
        // `disconnect()` idempotent for exactly this overlap — the same one
        // `Client::shutdown()` has.
        assert!(closes.load(Ordering::SeqCst) >= 1, "the socket is closed");
        assert!(
            !client.is_socket_connected(),
            "and the client no longer claims a connection nothing was reading"
        );
        assert!(client.transport.lock().await.is_none());

        client.resume();
        let after = tokio::time::timeout(Duration::from_secs(5), client.connect()).await;
        assert!(
            !matches!(after, Ok(Err(ConnectError::AlreadyConnected))),
            "so resuming can connect again, got {after:?}"
        );
    }

    /// The cleanup for an unread connection has to survive a `resume()` landing
    /// across the teardown. Gated on the pause still standing, it did not: the
    /// resume cleared the flag, the only cleanup path was skipped, and a caller
    /// who had connected directly was left flagged connected for good with every
    /// later `connect()` refused as `AlreadyConnected` — a resume that cannot
    /// reconnect. Identity is the right question, and the answer is the same
    /// either way: the state is this call's to clear because the socket it tore
    /// down is still the published one.
    #[tokio::test]
    async fn a_resume_across_the_teardown_does_not_strand_an_unread_connection() {
        let client = crate::test_utils::create_test_client().await;
        let (transport, _entered, release, _closes) = parked_transport();
        drop(release);
        *client.transport.lock().await = Some(transport);
        // What `connect()` leaves for a `Connection` nobody drives.
        client.set_connected_for_test(true);
        assert!(!client.driver_running(Ordering::Relaxed), "and no reader");

        let in_flight = client
            .outbound_flush
            .try_track()
            .expect("the flush scope must be open on a fresh client");
        let pausing = tokio::spawn({
            let client = Arc::clone(&client);
            async move { client.pause().await }
        });
        crate::test_utils::poll_until("the pause to reach its outbound flush", || {
            client.outbound_flush.flush_waiters() >= 1
        })
        .await;

        // The overlap: the application changes its mind mid-teardown.
        client.resume();

        drop(in_flight);
        tokio::time::timeout(Duration::from_secs(10), pausing)
            .await
            .expect("the pause must finish once its flush drains")
            .expect("the pause task must not panic");

        assert!(
            !client.is_socket_connected(),
            "the torn-down connection must not be left published"
        );
        assert!(client.transport.lock().await.is_none());
        let after = tokio::time::timeout(Duration::from_secs(5), client.connect()).await;
        assert!(
            !matches!(after, Ok(Err(ConnectError::AlreadyConnected))),
            "so the resumed session can connect, got {after:?}"
        );
    }

    /// A teardown must stop fencing the moment it stops owning the connection.
    /// `outbound_flush` and the per-connection shutdown notifier are shared and
    /// unversioned, and a replacement installed by a resume has already reopened
    /// and reset them for itself — so an old pause finishing its drain and then
    /// firing them would reject that connection's receipts, retries and
    /// transport acks for its whole life and stand its subscribers down.
    #[tokio::test]
    async fn a_teardown_that_lost_the_connection_stops_fencing_it() {
        let client = crate::test_utils::create_test_client().await;
        let (torn_down, _entered, release, _closes) = parked_transport();
        drop(release);
        *client.transport.lock().await = Some(torn_down);

        let in_flight = client
            .outbound_flush
            .try_track()
            .expect("the flush scope must be open on a fresh client");
        let pausing = tokio::spawn({
            let client = Arc::clone(&client);
            async move { client.pause().await }
        });
        crate::test_utils::poll_until("the pause to reach its outbound flush", || {
            client.outbound_flush.flush_waiters() >= 1
        })
        .await;

        // Exactly what a resume plus a fresh connection do on their way up.
        client.resume();
        let (replacement, _r_entered, r_release, _r_closes) = parked_transport();
        drop(r_release);
        *client.transport.lock().await = Some(replacement);
        client.outbound_flush.reopen();
        client.reset_connection_shutdown();
        let replacement_shutdown = client.connection_shutdown_signal();

        drop(in_flight);
        tokio::time::timeout(Duration::from_secs(10), pausing)
            .await
            .expect("the pause must finish once its flush drains")
            .expect("the pause task must not panic");

        assert!(
            !replacement_shutdown.is_fired(),
            "the old teardown must not shut down the connection the resume asked for"
        );
        assert!(
            client.outbound_flush.try_track().is_some(),
            "and must leave its outbound scope open, or it sends nothing for its whole life"
        );
    }

    /// Which socket a pause owns is decided when it starts, not when it gets
    /// round to closing one. Its flushes are bounded but not instant, and a
    /// `resume()` landing across them lets the run loop publish a replacement
    /// into the same slot — so a teardown that looked the slot up afterwards
    /// would close the connection the resume had just asked for, and the
    /// resumed session would die on arrival.
    #[tokio::test]
    async fn a_pause_closes_the_socket_it_started_with_not_whatever_replaced_it() {
        let client = crate::test_utils::create_test_client().await;
        let (torn_down, _torn_entered, torn_release, torn_closes) = parked_transport();
        drop(torn_release); // the ordinary prompt close
        let (replacement, _repl_entered, repl_release, repl_closes) = parked_transport();
        drop(repl_release);
        *client.transport.lock().await = Some(torn_down);

        // Holds the outbound flush open, which is where `pause()` waits — the
        // window a resume and a fresh connection fit into.
        let in_flight = client
            .outbound_flush
            .try_track()
            .expect("the flush scope must be open on a fresh client");

        let pausing = tokio::spawn({
            let client = Arc::clone(&client);
            async move { client.pause().await }
        });
        crate::test_utils::poll_until("the pause to reach its outbound flush", || {
            client.outbound_flush.flush_waiters() >= 1
        })
        .await;

        // Exactly what a resume plus a fresh connection leave behind.
        client.resume();
        *client.transport.lock().await = Some(replacement);

        drop(in_flight);
        tokio::time::timeout(Duration::from_secs(10), pausing)
            .await
            .expect("the pause must finish once its flush drains")
            .expect("the pause task must not panic");

        assert_eq!(
            torn_closes.load(Ordering::SeqCst),
            1,
            "the pause closes the socket it set out to close"
        );
        assert_eq!(
            repl_closes.load(Ordering::SeqCst),
            0,
            "and never the one the resume asked for"
        );
        assert!(
            client.transport.lock().await.is_some(),
            "which is left published for the resumed session to use"
        );
    }

    /// The teardown ends in an untimed socket close, so a `resume()` that had to
    /// queue behind it would be held off for as long as an unresponsive
    /// transport cared to take — turning "come back on my word" into a session
    /// that never comes back. It must not wait, and the guarantee it exists for
    /// must not depend on its waiting: the loop reads the no-backoff fact off
    /// the connection that ended, not off which caller won.
    #[tokio::test]
    async fn resuming_does_not_queue_behind_a_stalled_teardown() {
        let client = crate::test_utils::create_test_client().await;
        let (transport, entered_rx, release_tx, _closes) = parked_transport();
        *client.transport.lock().await = Some(transport);
        client.set_connected_for_test(true);

        let pausing = tokio::spawn({
            let client = Arc::clone(&client);
            async move { client.pause().await }
        });
        // Parked in the close, which is where a dead transport leaves it.
        tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("the pause must reach the socket close")
            .expect("the observer channel must stay open");

        client.resume();
        assert!(
            !client.is_paused(),
            "resuming must take effect while the socket close is still hanging"
        );
        assert!(
            client.pause_exit_pending(Ordering::Relaxed),
            "and the teardown still owes the run loop its no-backoff answer, \
             which is what makes waiting unnecessary"
        );

        drop(release_tx);
        tokio::time::timeout(Duration::from_secs(5), pausing)
            .await
            .expect("the pause must finish once the close returns")
            .expect("the pause task must not panic");
    }

    /// `resume()` clears a pause and nothing else. On a client that has been
    /// disconnected in the meantime there is nothing to go back to, and saying
    /// otherwise would make the pair look like a way out of a shutdown.
    #[tokio::test]
    async fn resuming_does_not_undo_a_shutdown() {
        let client = crate::test_utils::create_test_client().await;

        client.pause().await;
        let _ = client.shutdown().await;
        client.resume();

        assert!(!client.is_paused(), "the pause itself is cleared");
        assert!(
            client.is_terminal(),
            "but a resumed client is still a shut-down one"
        );
        let error = client
            .connect()
            .await
            .expect_err("and it still refuses to connect");
        assert!(matches!(error, ConnectError::Shutdown));
    }

    /// The promise the branch above now keeps: `shutdown()` ends the session,
    /// not just the socket. There is no way back for this client — `run()`
    /// refuses to start another supervision loop — which is exactly why the
    /// loop must not advertise one on its way out.
    #[tokio::test]
    async fn a_disconnected_client_cannot_be_run_again() {
        let client = crate::test_utils::create_test_client().await;
        let _ = client.shutdown().await;

        assert!(
            client.is_terminal(),
            "a disconnected client is finished, not between connections"
        );
        tokio::time::timeout(Duration::from_secs(5), client.run())
            .await
            .expect("run() must refuse at once after a disconnect, not start a session");
        assert!(
            !client.driver_running(Ordering::SeqCst),
            "a refused run() must not leave the client advertising a reader"
        );
    }

    /// Far enough up the Fibonacci sequence that the next backoff is the 900s
    /// cap. The cap is what makes these tests decisive: an uninterruptible
    /// wait parks the loop for 15 minutes, so a prompt return can only come
    /// from the wait racing the shutdown signal.
    const CAPPED_BACKOFF_ATTEMPTS: u32 = 40;

    /// Starts `run()` and returns once the loop has actually reached its
    /// reconnect backoff. The attempt counter is bumped immediately before the
    /// wait, so observing the bump is proof the loop is parked there — no
    /// timed guess involved.
    async fn run_until_parked_in_backoff(
        client: &Arc<Client>,
    ) -> tokio::task::JoinHandle<RunCompletionReason> {
        client.set_reconnect_errors_for_test(CAPPED_BACKOFF_ATTEMPTS, Ordering::Relaxed);

        let runner = client.clone();
        let run = tokio::spawn(async move { runner.run().await });

        crate::test_utils::poll_until("the run loop to reach its reconnect backoff", || {
            client.reconnect_errors(Ordering::Relaxed) > CAPPED_BACKOFF_ATTEMPTS
        })
        .await;

        run
    }

    /// A shutdown that lands *during* the reconnect backoff must be observed
    /// then, not when the sleep happens to expire. `shutdown()` returns
    /// promptly either way; what the consumer awaits is the run future, and
    /// with an uninterruptible wait that future outlives the shutdown by up to
    /// the 900s cap — long enough that a supervisor awaiting `Bot::run` reads
    /// it as a hang.
    #[tokio::test]
    async fn disconnect_interrupts_the_reconnect_backoff() {
        let client = crate::test_utils::create_test_client().await;
        let run = run_until_parked_in_backoff(&client).await;

        let _ = client.shutdown().await;

        tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("run() must return when shutdown() fires, not after the 900s backoff")
            .expect("the run task must not panic");
    }

    #[tokio::test]
    async fn transient_connect_failures_do_not_latch_a_terminal_reconnect_state() {
        for code in [500, 503] {
            let client = crate::test_utils::create_test_client().await;
            let failure = NodeBuilder::new("failure")
                .attr("reason", code.to_string())
                .build();
            client.handle_connect_failure(&failure.as_node_ref()).await;
            assert!(client.auto_reconnect_enabled());
            assert!(!client.session_state.is_terminal());
            client.set_auto_reconnect(false);
            client.set_auto_reconnect(true);
            assert!(client.auto_reconnect_enabled());
            assert!(!client.is_terminal());
        }
    }

    #[tokio::test]
    async fn concurrent_run_cannot_consume_the_active_runs_terminal_reason() {
        let (client, entered, release) = client_parked_in_connect().await;
        let runner = Arc::clone(&client);
        let active = tokio::spawn(async move { runner.run().await });
        next_connect_attempt(&entered).await;
        let error = NodeBuilder::new("stream:error")
            .children([NodeBuilder::new("conflict")
                .attr("type", "replaced")
                .build()])
            .build();
        client.handle_stream_error(&error.as_node_ref()).await;
        assert!(matches!(
            client.run().await,
            RunCompletionReason::AlreadyRunning
        ));
        release.send(()).await.unwrap();
        assert!(matches!(
            active.await.unwrap(),
            RunCompletionReason::AutoReconnectDisabled {
                connect_error: Some(ConnectError::Version(_)),
                protocol_error: Some(ProtocolTerminalReason::Conflict(ConflictKind::Replaced)),
                ..
            }
        ));
    }

    #[tokio::test]
    async fn reenable_cannot_erase_a_consumed_protocol_terminal_verdict() {
        let client = crate::test_utils::create_test_client().await;
        let error = NodeBuilder::new("stream:error")
            .children([NodeBuilder::new("conflict")
                .attr("type", "replaced")
                .build()])
            .build();
        client.handle_stream_error(&error.as_node_ref()).await;
        assert!(client.is_terminal());
        client.set_auto_reconnect(true);
        assert!(!client.auto_reconnect_enabled());
        assert!(matches!(
            client.connect().await,
            Err(ConnectError::Shutdown)
        ));
        assert!(matches!(
            client.run().await,
            RunCompletionReason::AutoReconnectDisabled {
                protocol_error: Some(ProtocolTerminalReason::Conflict(ConflictKind::Replaced)),
                ..
            }
        ));
        // run consumed the diagnostic reason, not the irreversible state.
        client.set_auto_reconnect(true);
        assert!(client.is_terminal());
        assert!(!client.auto_reconnect_enabled());
        assert!(matches!(
            client.run().await,
            RunCompletionReason::AutoReconnectDisabled {
                connect_error: None,
                protocol_error: None,
                ..
            }
        ));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn terminal_verdict_wins_concurrent_host_reenable() {
        for _ in 0..32 {
            let policy = Arc::new(SessionState::new(true));
            let host = Arc::clone(&policy);
            std::thread::scope(|scope| {
                scope.spawn(move || {
                    for _ in 0..1000 {
                        host.swap(true, Ordering::AcqRel);
                    }
                });
                policy.stop_permanently();
            });
            assert!(policy.is_terminal());
            assert!(!policy.load(Ordering::Acquire));
        }
    }

    #[tokio::test]
    async fn reconnect_policy_wait_ignores_unrelated_session_notifications() {
        let client = crate::test_utils::create_test_client().await;
        let mut disabled = std::pin::pin!(client.wait_for_auto_reconnect_disabled());
        assert!(futures::poll!(disabled.as_mut()).is_pending());
        client.notify_session_state();
        assert!(futures::poll!(disabled.as_mut()).is_pending());
        client.set_auto_reconnect(false);
        assert!(futures::poll!(disabled.as_mut()).is_ready());
    }

    /// `signal_shutdown_sync()` is the flag-only path taken by `Drop` impls on
    /// FFI wrappers, and its contract is the same: watchers exit on their next
    /// poll. The run loop is a watcher, so the parked backoff must wake here
    /// too — it is the path a `Drop` cannot follow up with an `await`.
    #[tokio::test]
    async fn signal_shutdown_sync_interrupts_the_reconnect_backoff() {
        let client = crate::test_utils::create_test_client().await;
        let run = run_until_parked_in_backoff(&client).await;

        client.signal_shutdown_sync();

        tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("run() must return when signal_shutdown_sync() fires")
            .expect("the run task must not panic");
    }

    /// The counterpart guard: the *per-connection* shutdown fires on every
    /// disconnect the loop is supposed to reconnect from, so the backoff must
    /// not watch it. Subscribing to the wrong signal would pass the two tests
    /// above while silently turning every backoff into a no-op and hammering
    /// the server — this pins the normal path down.
    #[tokio::test]
    async fn a_connection_level_shutdown_does_not_cut_the_backoff_short() {
        let client = crate::test_utils::create_test_client().await;
        let run = run_until_parked_in_backoff(&client).await;

        client.notify_connection_shutdown();

        // Still parked: the loop must not have come back around to bump the
        // counter for another attempt.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            client.reconnect_errors(Ordering::Relaxed),
            CAPPED_BACKOFF_ATTEMPTS + 1,
            "a per-connection shutdown must not release the reconnect backoff"
        );

        let _ = client.shutdown().await;
        tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("run() must still return on a terminal shutdown")
            .expect("the run task must not panic");
    }

    /// `reconnect_immediately()` promises to skip the backoff, and the case
    /// where that matters most is the one where the connection is already gone
    /// and the loop is parked at the cap: a host watchdog or a user's
    /// "Reconnect" lands there after any long outage. With nothing to tear
    /// down, only the backoff racing the request can keep that promise.
    /// The watchdog's recycle is a failure, not an expected disconnect:
    /// marking it expected would clear the backoff and let a
    /// handshake-then-silence server cycle at watchdog period forever.
    #[tokio::test]
    async fn watchdog_recycle_does_not_mark_the_disconnect_expected() {
        let client = crate::test_utils::create_test_client().await;
        client.set_authenticated_at_for_test(wacore::time::Instant::now());
        let generation = client.connection_generation.load(Ordering::Acquire);
        client.recycle_connection_unexpected(generation).await;
        assert!(
            !client.expected_session_disconnect(Ordering::Relaxed),
            "watchdog recycle must leave the reconnect backoff in place"
        );
        assert_eq!(
            client.authenticated_at_for_test(),
            None,
            "a silenced connection must not read as stable uptime"
        );
        assert_eq!(
            client.close_cause(),
            wacore::session_engine::lifecycle::CloseCause::Unexpected,
            "watchdog recycle must report as an unexpected disconnect"
        );
        assert_eq!(
            client.take_close_cause(),
            wacore::session_engine::lifecycle::CloseCause::Unexpected
        );
        assert_eq!(
            client.close_cause(),
            wacore::session_engine::lifecycle::CloseCause::Unmarked,
            "the close cause is consumed, not inherited by the next connection"
        );
        // A watchdog verdict for a retired generation marks nothing.
        client
            .recycle_connection_unexpected(generation.wrapping_add(1))
            .await;
        assert_eq!(
            client.close_cause(),
            wacore::session_engine::lifecycle::CloseCause::Unmarked,
            "a stale watchdog must not mark the next connection"
        );
    }

    #[tokio::test]
    async fn reconnect_immediately_interrupts_the_reconnect_backoff() {
        let client = crate::test_utils::create_test_client().await;
        let run = run_until_parked_in_backoff(&client).await;

        client.reconnect_immediately().await;

        // Released and reset: the loop dials again at once, and the attempt
        // counter restarts from zero instead of climbing past the cap.
        crate::test_utils::poll_until(
            "the run loop to leave the capped backoff and redial",
            || client.reconnect_errors(Ordering::Relaxed) <= CAPPED_BACKOFF_ATTEMPTS,
        )
        .await;

        let _ = client.shutdown().await;
        tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("run() must still return on a terminal shutdown")
            .expect("the run task must not panic");
    }

    /// A backoff the server asked for is not the caller's to skip. A 429 adds
    /// five steps and marks the penalty; the callers this arm serves repeat, so
    /// releasing on them would turn the rate-limit backoff into a dial per
    /// watchdog tick against a server that just said to slow down.
    #[tokio::test]
    async fn reconnect_immediately_keeps_a_rate_limit_penalty_backoff() {
        let client = crate::test_utils::create_test_client().await;
        client.set_backoff_penalty_for_test(true, Ordering::Relaxed);
        let run = run_until_parked_in_backoff(&client).await;

        client.reconnect_immediately().await;
        client.reconnect_immediately().await;

        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            client.reconnect_errors(Ordering::Relaxed),
            CAPPED_BACKOFF_ATTEMPTS + 1,
            "a penalised backoff must neither be released nor reset"
        );
        assert!(
            client.backoff_penalty_pending(Ordering::Relaxed),
            "the penalty survives the request"
        );

        let _ = client.shutdown().await;
        tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("run() must still return on a terminal shutdown")
            .expect("the run task must not panic");
    }

    /// The penalty check and the reset are one transition: a penalty, whether
    /// from a 429 or from a manual `reconnect()` racing the request, keeps its
    /// attempt instead of being zeroed between a separate check and reset.
    #[tokio::test]
    async fn the_immediate_release_checks_the_penalty_and_resets_under_one_lock() {
        let client = crate::test_utils::create_test_client().await;

        client.set_reconnect_errors_for_test(CAPPED_BACKOFF_ATTEMPTS, Ordering::Relaxed);
        client.set_backoff_penalty_for_test(true, Ordering::Relaxed);
        assert!(!client.release_unpenalized_backoff());
        assert_eq!(
            client.reconnect_errors(Ordering::Relaxed),
            CAPPED_BACKOFF_ATTEMPTS,
            "a penalised backoff keeps its attempt"
        );

        client.set_backoff_penalty_for_test(false, Ordering::Relaxed);
        assert!(client.release_unpenalized_backoff());
        assert_eq!(client.reconnect_errors(Ordering::Relaxed), 0);
    }

    /// The counterpart guard for the arm above: it must answer only
    /// `reconnect_immediately()`. A plain session-state hint fires on every
    /// teardown, so a backoff that woke on it would never wait at all.
    #[tokio::test]
    async fn a_session_state_hint_does_not_release_the_backoff_as_an_immediate_reconnect() {
        let client = crate::test_utils::create_test_client().await;
        let run = run_until_parked_in_backoff(&client).await;

        client.notify_session_state();

        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            client.reconnect_errors(Ordering::Relaxed),
            CAPPED_BACKOFF_ATTEMPTS + 1,
            "a session-state hint must not release the reconnect backoff"
        );

        let _ = client.shutdown().await;
        tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("run() must still return on a terminal shutdown")
            .expect("the run task must not panic");
    }

    /// A transport whose `disconnect()` parks until released, standing in for the real
    /// close-frame write: a TLS write with no timeout, behind the sender's own mutex.
    struct ParkedDisconnect {
        entered: async_channel::Sender<()>,
        release: async_channel::Receiver<()>,
        closes: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl crate::transport::Transport for ParkedDisconnect {
        async fn send(&self, _data: bytes::Bytes) -> Result<(), crate::transport::TransportError> {
            Ok(())
        }

        async fn disconnect(&self) {
            self.closes.fetch_add(1, Ordering::SeqCst);
            let _ = self.entered.send(()).await;
            let _ = self.release.recv().await;
        }
    }

    fn parked_transport() -> (
        Arc<ParkedDisconnect>,
        async_channel::Receiver<()>,
        async_channel::Sender<()>,
        Arc<AtomicUsize>,
    ) {
        let (entered_tx, entered_rx) = async_channel::bounded(4);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let closes = Arc::new(AtomicUsize::new(0));
        let transport = Arc::new(ParkedDisconnect {
            entered: entered_tx,
            release: release_rx,
            closes: closes.clone(),
        });
        (transport, entered_rx, release_tx, closes)
    }

    /// The teardown paths must not hold the `transport` mutex across the socket close:
    /// `connect_internal` installs the next connection's transport through that same mutex,
    /// so a close that never returns would take the whole reconnect down with it.
    #[tokio::test]
    async fn an_in_flight_socket_close_does_not_park_the_transport_slot() {
        let client = crate::test_utils::create_test_client().await;
        let (transport, entered_rx, release_tx, _closes) = parked_transport();
        *client.transport.lock().await = Some(transport);

        let cleanup = tokio::spawn({
            let client = Arc::clone(&client);
            async move { client.cleanup_connection_state().await }
        });
        tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("cleanup must reach the socket close")
            .expect("the observer channel must stay open");

        // Exactly what `connect_internal` does once the next socket is up.
        tokio::time::timeout(Duration::from_secs(5), async {
            *client.transport.lock().await = Some(Arc::new(crate::transport::mock::MockTransport));
        })
        .await
        .expect("installing the next transport must not wait on the in-flight close");

        drop(release_tx);
        tokio::time::timeout(Duration::from_secs(5), cleanup)
            .await
            .expect("cleanup must finish once the close returns")
            .expect("cleanup must not panic");
    }

    /// The other half of releasing the guard: now that a `connect()` can publish its own
    /// connection while the old close is still in flight, cleanup must not come back and
    /// strip the replacement's state. Everything cleanup clears, it clears before the close.
    #[tokio::test]
    async fn a_connection_published_during_cleanup_is_not_stripped_by_it() {
        let client = crate::test_utils::create_test_client().await;
        let (transport, entered_rx, release_tx, _closes) = parked_transport();
        *client.transport.lock().await = Some(transport);
        *client.transport_events.lock().await = Some(async_channel::bounded(1).1);

        let cleanup = tokio::spawn({
            let client = Arc::clone(&client);
            async move { client.cleanup_connection_state().await }
        });
        tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("cleanup must reach the socket close")
            .expect("the observer channel must stay open");

        // The publish half of `connect_internal`, minus the handshake.
        *client.transport.lock().await = Some(Arc::new(crate::transport::mock::MockTransport));
        *client.transport_events.lock().await = Some(async_channel::bounded(1).1);

        drop(release_tx);
        tokio::time::timeout(Duration::from_secs(5), cleanup)
            .await
            .expect("cleanup must finish once the close returns")
            .expect("cleanup must not panic");

        assert!(
            client.transport.lock().await.is_some(),
            "the replacement transport must survive the teardown it did not belong to"
        );
        assert!(
            client.transport_events.lock().await.is_some(),
            "the replacement's event receiver must survive too, or its read loop never starts"
        );
    }

    /// The happy path the fix must preserve: cleanup still closes the socket it owns and
    /// still leaves the slot empty for the next connection.
    #[tokio::test]
    async fn cleanup_closes_the_transport_and_clears_the_slot() {
        let client = crate::test_utils::create_test_client().await;
        let (transport, _entered_rx, release_tx, closes) = parked_transport();
        drop(release_tx); // never park: this is the ordinary, prompt close
        *client.transport.lock().await = Some(transport);

        tokio::time::timeout(Duration::from_secs(5), client.cleanup_connection_state())
            .await
            .expect("cleanup must not block");

        assert_eq!(
            closes.load(Ordering::SeqCst),
            1,
            "the socket must be closed"
        );
        assert!(
            client.transport.lock().await.is_none(),
            "cleanup owns the teardown and must leave the slot free"
        );
    }

    /// The stream-error handler retires the socket through a detached close,
    /// so that close needs the same deadline as every other bounded close. A
    /// second cleanup close cannot bound the first one, because the sink is
    /// already gone by then. The handler still signals shutdown at once, and
    /// the parked transport is dropped when the deadline passes, with the
    /// release sender still held so only the timeout can have ended it.
    #[tokio::test(start_paused = true)]
    async fn a_stream_error_close_is_bounded_by_the_close_deadline() {
        let client = crate::test_utils::create_test_client().await;
        let (transport, entered_rx, release_tx, closes) = parked_transport();
        let parked = Arc::downgrade(&transport);
        *client.transport.lock().await = Some(transport);

        let error = NodeBuilder::new("stream:error").attr("code", "429").build();
        client.handle_stream_error(&error.as_node_ref()).await;
        assert!(
            client.connection_shutdown_signal().is_fired(),
            "the handler signals shutdown without waiting for the close"
        );

        tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("the detached close must start")
            .expect("the observer channel must stay open");
        assert_eq!(closes.load(Ordering::SeqCst), 1);

        // The slot is the only strong reference outside the detached task.
        let taken = client.transport.lock().await.take();
        drop(taken);
        assert!(
            parked.upgrade().is_some(),
            "the parked close still owns the transport before the deadline"
        );

        tokio::time::advance(Client::TRANSPORT_CLOSE_TIMEOUT).await;
        for _ in 0..100 {
            if parked.upgrade().is_none() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            parked.upgrade().is_none(),
            "the close deadline drops the parked transport even though \
             the release sender is still held"
        );
        drop(release_tx);
    }

    /// Same for the user-facing path: `shutdown()` closes the socket and hands a cleared
    /// slot back, so nothing from the dead connection survives into the next one.
    #[tokio::test]
    async fn disconnect_closes_the_transport_and_clears_the_slot() {
        let client = crate::test_utils::create_test_client().await;
        let (transport, _entered_rx, release_tx, closes) = parked_transport();
        drop(release_tx);
        *client.transport.lock().await = Some(transport);

        let _ = tokio::time::timeout(Duration::from_secs(10), client.shutdown())
            .await
            .expect("disconnect must not block");

        assert!(
            closes.load(Ordering::SeqCst) >= 1,
            "the socket must be closed"
        );
        assert!(client.transport.lock().await.is_none());
    }
}
