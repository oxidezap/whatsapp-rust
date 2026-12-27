//! Signal/sender-key store adapters, per-session locks and noise socket access.

use super::*;

/// Own the receive quiescence before acquiring session/mapping/registry locks.
/// Pending rows are committed before this scope is exposed, so its flushes
/// cannot persist a drain ratchet whose message is still only in memory.
/// Holding every drain permit is what excludes other stanzas mid-decrypt —
/// one permit proves nothing once the drain pool is wider than one.
pub(crate) struct SignalMaintenance<'a> {
    client: &'a Client,
    _permits: Vec<async_lock::SemaphoreGuardArc>,
    connection_generation: u64,
    semaphore_generation: u64,
}

impl SignalMaintenance<'_> {
    /// Retain admission's identity when a publisher releases its permit for
    /// host code, then enters maintenance again.
    pub(crate) fn generation(&self) -> (u64, u64) {
        (self.connection_generation, self.semaphore_generation)
    }

    pub(crate) fn ensure_current(&self) -> Result<(), SignalMaintenanceError> {
        if self.client.connection_generation.load(Ordering::Acquire) != self.connection_generation
            || self
                .client
                .message_semaphore_generation
                .load(Ordering::SeqCst)
                != self.semaphore_generation
        {
            return Err(SignalMaintenanceError::ConnectionChanged);
        }
        Ok(())
    }

    // Keep the cache-flush polling body shared by recovery and notifications.
    #[inline(never)]
    pub(crate) fn flush(
        &self,
    ) -> wacore::runtime::BoxFuture<'_, Result<(), SignalMaintenanceError>> {
        Box::pin(async move {
            self.ensure_current()?;
            self.client.flush_signal_cache().await?;
            self.ensure_current()
        })
    }

    #[inline(never)]
    pub(crate) fn clear_device_record<'a>(
        &'a self,
        user: &'a str,
        record: &'a wacore::store::traits::DeviceListRecord,
    ) -> wacore::runtime::BoxFuture<'a, Result<(), SignalMaintenanceError>> {
        Box::pin(async move {
            self.ensure_current()?;
            let _change = self
                .client
                .signal_cache
                .identity_continuity
                .changing([user]);
            self.client
                .clear_device_record_unflushed(user, record)
                .await;
            self.flush().await
        })
    }

    /// Lookup-carrying variant for callers that resolved aliases
    /// before taking Mapping: retirement must not resolve again
    /// under the guards, because that resolution awaits the custom
    /// mapping cache a reentrant learn would stall on.
    #[inline(never)]
    pub(crate) fn clear_device_record_for_lookup<'a>(
        &'a self,
        user: &'a str,
        lookup: &'a UserLookupKeys,
        record: &'a wacore::store::traits::DeviceListRecord,
    ) -> wacore::runtime::BoxFuture<'a, Result<(), SignalMaintenanceError>> {
        Box::pin(async move {
            self.ensure_current()?;
            let _change = self
                .client
                .signal_cache
                .identity_continuity
                .changing([user]);
            self.client
                .clear_device_record_for_lookup_unflushed(lookup, record)
                .await;
            self.flush().await
        })
    }
}

impl Client {
    /// Pairwise identity writes must take the account anchor before the device.
    pub(crate) async fn lock_companion_account(
        &self,
        jid: &Jid,
    ) -> Option<async_lock::MutexGuardArc<()>> {
        use wacore::types::jid::JidExt as _;
        if jid.device == 0 {
            return None;
        }
        let primary = wacore::types::jid::adv_account_jid(jid).to_protocol_address();
        Some(
            self.session_lock_for(primary.as_str())
                .await
                .lock_arc()
                .await,
        )
    }

    /// Drain buffered rows before taking any Signal or topology locks. Never
    /// call batch-safe flushing inside the returned scope: it would reacquire
    /// the same non-reentrant quiescence during offline delivery.
    #[inline(never)]
    pub(crate) fn begin_signal_maintenance(
        self: &Arc<Self>,
    ) -> wacore::runtime::BoxFuture<'_, Result<SignalMaintenance<'_>, SignalMaintenanceError>> {
        self.begin_signal_maintenance_in_scope(None)
    }

    #[inline(never)]
    pub(crate) fn begin_signal_maintenance_in_scope<'a>(
        self: &'a Arc<Self>,
        scope: Option<&'a crate::usync::DeviceRefreshScope>,
    ) -> wacore::runtime::BoxFuture<'a, Result<SignalMaintenance<'a>, SignalMaintenanceError>> {
        // Share this state machine across recovery, refresh and notification
        // callers instead of duplicating the commit/permit polling branches.
        Box::pin(async move {
            self.ensure_signal_maintenance_context()?;
            let connection_generation = self.connection_generation.load(Ordering::Acquire);
            loop {
                let (semaphore_generation, _) = self.read_message_semaphore();
                let admission = self.acquire_message_quiescence();
                // A retired caller may drop its partial permit collection.
                // Once the drain takes buffered rows, finish its commit.
                let permits = match scope {
                    Some(scope) => self
                        .wait_in_refresh_scope(scope, admission)
                        .await
                        .map_err(|_| SignalMaintenanceError::ConnectionChanged)?,
                    None => admission.await,
                };
                if self.connection_generation.load(Ordering::Acquire) != connection_generation {
                    return Err(SignalMaintenanceError::ConnectionChanged);
                }
                if self.message_semaphore_generation.load(Ordering::SeqCst) != semaphore_generation
                {
                    drop(permits);
                    continue;
                }
                if !self
                    .commit_inbound_batch_quiesced(Some(connection_generation))
                    .await
                {
                    return Err(SignalMaintenanceError::DrainCommitFailed);
                }
                if self.connection_generation.load(Ordering::Acquire) != connection_generation {
                    return Err(SignalMaintenanceError::ConnectionChanged);
                }
                // Completing a deferred drain can widen the semaphore. Re-enter
                // on the new instance before exposing a permit ownership proof.
                if self.message_semaphore_generation.load(Ordering::SeqCst) != semaphore_generation
                {
                    drop(permits);
                    continue;
                }
                return Ok(SignalMaintenance {
                    client: self.as_ref(),
                    _permits: permits,
                    connection_generation,
                    semaphore_generation,
                });
            }
        })
    }

    /// Maintenance scope for LID-discovery migration. A public
    /// mapping learned inside an inbound durability hook already
    /// runs under the drain permit the hook's caller owns, so
    /// acquiring every permit would deadlock against that caller;
    /// the hook scope carries no permits and its flush is the raw
    /// cache flush that permit-holding paths already use. Outside
    /// the hook this is exactly [`Self::begin_signal_maintenance`].
    /// `hook` carries the context across the detached mapping
    /// worker, which loses the hook's poll-scoped marker.
    #[inline(never)]
    pub(crate) fn begin_signal_maintenance_for_migration(
        self: &Arc<Self>,
        hook: HookContext,
    ) -> wacore::runtime::BoxFuture<'_, Result<SignalMaintenance<'_>, SignalMaintenanceError>> {
        Box::pin(async move {
            let context = self.ensure_signal_maintenance_context();
            if hook.is_in_hook()
                || matches!(
                    context,
                    Err(SignalMaintenanceError::InInboundDurabilityHook)
                )
            {
                return Ok(SignalMaintenance {
                    client: self.as_ref(),
                    _permits: Vec::new(),
                    connection_generation: self.connection_generation.load(Ordering::Acquire),
                    semaphore_generation: self.message_semaphore_generation.load(Ordering::SeqCst),
                });
            }
            match context {
                Ok(()) => self.begin_signal_maintenance().await,
                Err(error) => Err(error),
            }
        })
    }

    /// Build a [`SignalProtocolStoreAdapter`] from the current device state and signal cache.
    pub(crate) fn signal_adapter(
        &self,
    ) -> crate::store::signal_adapter::SignalProtocolStoreAdapter {
        self.signal_adapter_from(self.persistence_manager.clone())
    }

    /// Build a standalone [`SenderKeyAdapter`] from the current device state and
    /// signal cache, avoiding the full five-store adapter on the SKDM path.
    pub(crate) fn sender_key_adapter(&self) -> crate::store::signal_adapter::SenderKeyAdapter {
        crate::store::signal_adapter::SenderKeyAdapter::new(
            self.persistence_manager.clone(),
            self.signal_cache.clone(),
        )
    }

    /// Build a [`SignalProtocolStoreAdapter`] from a pre-fetched persistence handle.
    pub(crate) fn signal_adapter_from(
        &self,
        device_store: Arc<PersistenceManager>,
    ) -> crate::store::signal_adapter::SignalProtocolStoreAdapter {
        crate::store::signal_adapter::SignalProtocolStoreAdapter::new(
            device_store,
            self.signal_cache.clone(),
        )
        .with_runtime(self.runtime.clone())
    }

    /// Get the per-address session mutex from the lock cache.
    pub(crate) async fn session_lock_for(&self, signal_addr_str: &str) -> Arc<Mutex<()>> {
        self.session_locks
            .get_with_by_ref(signal_addr_str, async { Arc::new(Mutex::new(())) })
            .await
    }

    /// The cached per-group distribution mutex, shared by the blocking
    /// and try forms below so the cache lookup exists once.
    #[inline(never)]
    async fn group_distribution_mutex(&self, group: &Jid) -> Arc<Mutex<()>> {
        self.group_distribution_locks
            .get_with_by_ref(group, async { Arc::new(Mutex::new(())) })
            .await
    }

    /// Acquire the per-group cold-distribution single-flight guard.
    pub(crate) async fn group_distribution_lock(
        &self,
        group: &Jid,
    ) -> async_lock::MutexGuardArc<()> {
        self.group_distribution_mutex(group).await.lock_arc().await
    }

    /// Non-blocking form of [`Self::group_distribution_lock`]: `None`
    /// when another operation already holds the group's guard.
    pub(crate) async fn try_group_distribution_lock(
        &self,
        jid: &Jid,
    ) -> Option<async_lock::MutexGuardArc<()>> {
        self.group_distribution_mutex(jid).await.try_lock_arc()
    }

    /// Get the active noise socket, or error if not connected.
    pub(crate) fn get_noise_socket(&self) -> Result<Arc<NoiseSocket>, ClientError> {
        self.noise_socket
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .ok_or(ClientError::NotConnected)
    }

    /// Force any pending write-behind Signal cache state to the backend,
    /// returning once the flush completes (or fails).
    ///
    /// The live receive path schedules a coalesced flush (see `signal_flush.rs`)
    /// instead of writing through, and lease-covered sends do the same. Only a
    /// send that raises a session or sender-key counter lease flushes
    /// synchronously. On success, the
    /// backend normally trails the cache by about the coalescing window, but
    /// that is not a hard wall-clock bound — the timer can slip under runtime
    /// starvation and the flush can wait on locks or slow/failing storage (a
    /// backend outage extends it until the retry loop succeeds). Use this to
    /// settle durability deterministically before reading persisted state or
    /// ahead of a non-graceful shutdown — and check the returned `Result`, as a
    /// failure leaves state pending.
    ///
    /// Call from a control task, never from inside an event handler or an
    /// [`InboundDurabilityHook`]: during an offline-sync drain those run while
    /// the processing permit is held, and settling routes through that same
    /// permit — re-entering it would deadlock.
    ///
    /// [`InboundDurabilityHook`]: crate::types::durability_hook::InboundDurabilityHook
    pub async fn flush_pending_signal_state(&self) -> Result<(), SignalMaintenanceError> {
        self.flush_signal_cache_batch_safe().await
    }

    /// Flush the in-memory signal cache to the database backend. Invoked by the
    /// send path (synchronously, pre-wire), the receive-path coalescer, and the
    /// drain/retry/teardown recovery paths — not unconditionally per message.
    pub(crate) async fn flush_signal_cache(
        &self,
    ) -> Result<(), wacore::store::signal_cache::SignalCacheFlushError> {
        // Clone the backend before awaiting so a slow write cannot retain the
        // device guard and stall every concurrent Device write.
        let backend = self
            .persistence_manager
            .get_device_snapshot()
            .backend
            .clone();
        self.signal_cache.flush(&*backend).await
    }

    /// Signal-cache flush that is safe while the offline drain is active.
    ///
    /// [`flush_signal_cache`](Self::flush_signal_cache) is safe only when the
    /// caller holds the message processing permit or the batcher is known
    /// inactive: it persists the WHOLE cache, including ratchet advances of
    /// drain entries that may not have a durable buffered row yet. Everything
    /// else must go through this `_batch_safe` variant.
    ///
    /// During the drain, decrypted messages accumulate in the commit batcher
    /// with no durable buffered copy; flushing the cache from an unrelated
    /// path (a retry receipt, a send, an identity change) would persist their
    /// ratchet advances, and a crash/teardown that then drops the entries
    /// turns each redelivery into an ackable duplicate — silent loss for hook
    /// consumers. So in drain mode this routes through the batcher: commit
    /// the pending entries (rows first) and flush under the processing
    /// permit. Outside the drain it is exactly [`Self::flush_signal_cache`].
    ///
    /// Must NOT be called while holding the processing permit (it acquires
    /// it); permit-holding paths commit via the batcher directly.
    pub(crate) async fn flush_signal_cache_batch_safe(&self) -> Result<(), SignalMaintenanceError> {
        // Under the permit the commit ALWAYS flushes the Signal cache (an empty
        // batch still flushes — see flush_inbound_commits_under_permit), so a
        // successful call is proof the out-of-band advance is persisted; no
        // stale is_active() re-check needed even if the drain finisher
        // deactivated while we waited for the permit.
        let drain_active = self.inbound_commit_batch.is_active();
        if drain_active && let Some(client) = self.self_weak.get().and_then(|w| w.upgrade()) {
            // Boxed: the commit future is ~1.3 KB and would otherwise be inlined
            // into every caller's state, including the flush worker that each
            // receive spawns, while only the drain branch ever polls it.
            return if Box::pin(client.flush_inbound_commits_under_permit(false, None, None)).await {
                Ok(())
            } else {
                Err(SignalMaintenanceError::DrainCommitFailed)
            };
        } else if drain_active {
            // Drain active but no live client to route the permit-held flush
            // through (practically unreachable — the run loop holds a strong
            // Arc). Fail closed regardless of has_entries(): an empty drain can
            // still carry dirty SKDM-only advances with no rows, and a raw
            // flush here would persist them rowless — the exact loss this
            // batch-safe path exists to prevent. Leaving the cache unflushed
            // makes the server redeliver.
            return Err(SignalMaintenanceError::DrainShuttingDown);
        }
        self.flush_signal_cache()
            .await
            .map_err(SignalMaintenanceError::Storage)
    }

    /// Pre-wire durability gate for the send path. Flushes synchronously only
    /// when an outbound crypto advance actually demands it — a raised session
    /// counter lease or a raised sender-key lease not yet persisted (see
    /// `SignalStoreCache::needs_pre_wire_flush`). Otherwise the dirty state is
    /// covered by an existing durable lease, so it only needs to land
    /// eventually: it rides the same coalesced write-behind as the receive
    /// path instead of paying a serialize + storage transaction per message.
    /// A failure must abort the send — transmitting a ciphertext whose lease
    /// could not be persisted reintroduces the counter-reuse window.
    ///
    /// A memoized DM fanout carries the full set of possible Signal addresses.
    /// Other sends still use the global predicate unless they can name the
    /// exact sender-key chain they encrypted under (see
    /// `confirm_signal_state_pre_wire_for_sender_key`).
    pub(crate) async fn confirm_signal_state_pre_wire(
        &self,
        dm_devices: Option<&wacore::send::ResolvedDmDevices>,
    ) -> Result<wacore::session_engine::publication::SignalCommitOutcome, SignalMaintenanceError>
    {
        use wacore::session_engine::publication::SignalCommitOutcome;
        let immediate = match dm_devices {
            Some(devices) => self.signal_cache.try_needs_pre_wire_flush_for_dm(devices),
            None => self.signal_cache.try_needs_pre_wire_flush(),
        };
        let needs_flush = match immediate {
            Some(needs_flush) => needs_flush,
            // A rare deferred check must not grow every send's future.
            None => {
                Box::pin(async {
                    match dm_devices {
                        Some(devices) => {
                            self.signal_cache.needs_pre_wire_flush_for_dm(devices).await
                        }
                        None => self.signal_cache.needs_pre_wire_flush().await,
                    }
                })
                .await
            }
        };
        if needs_flush {
            Box::pin(self.flush_signal_cache_batch_safe()).await?;
            return Ok(SignalCommitOutcome::CommittedWrite);
        }
        self.schedule_signal_flush(self.connection_generation.load(Ordering::Acquire));
        Ok(SignalCommitOutcome::DurableLease)
    }

    /// Pre-wire gate for a publication encrypted under one sender-key chain.
    ///
    /// The flush itself stays the batch-safe whole-cache flush, so an active
    /// drain still commits its entries under the permit before anything is
    /// persisted and a failed drain commit still blocks here. What is scoped
    /// is only the verdict on a sender-key deletion failure. Once the
    /// outgoing chain and session leases are durable, a failed deletion
    /// stays pending for the coalesced flush.
    pub(crate) async fn confirm_signal_state_pre_wire_for_sender_key(
        &self,
        sender_key_cache_key: &str,
    ) -> Result<wacore::session_engine::publication::SignalCommitOutcome, SignalMaintenanceError>
    {
        use wacore::session_engine::publication::SignalCommitOutcome;
        if !self
            .signal_cache
            .needs_pre_wire_flush_for_sender_key(sender_key_cache_key)
            .await
        {
            self.schedule_signal_flush(self.connection_generation.load(Ordering::Acquire));
            return Ok(SignalCommitOutcome::DurableLease);
        }
        match Box::pin(self.flush_signal_cache_batch_safe()).await {
            Ok(()) => Ok(SignalCommitOutcome::CommittedWrite),
            Err(error) => {
                if matches!(
                    error,
                    SignalMaintenanceError::Storage(
                        wacore::store::signal_cache::SignalCacheFlushError::SenderKeyDeletion(_)
                    )
                ) && !self
                    .signal_cache
                    .needs_pre_wire_flush_for_sender_key(sender_key_cache_key)
                    .await
                {
                    log::warn!(
                        "Sender-key deletion stays pending after committing the outgoing chain: {error:?}"
                    );
                    self.schedule_signal_flush(self.connection_generation.load(Ordering::Acquire));
                    Ok(SignalCommitOutcome::CommittedWrite)
                } else {
                    Err(error)
                }
            }
        }
    }

    pub(crate) async fn confirm_signal_state_pre_wire_for_group(
        &self,
        group: &Jid,
        sender: &Jid,
    ) -> Result<wacore::session_engine::publication::SignalCommitOutcome, SignalMaintenanceError>
    {
        use wacore::session_engine::publication::SignalCommitOutcome;
        if self.signal_cache.try_needs_pre_wire_flush() == Some(false) {
            self.schedule_signal_flush(self.connection_generation.load(Ordering::Acquire));
            return Ok(SignalCommitOutcome::DurableLease);
        }
        Box::pin(async {
            let sender_key = wacore::types::jid::make_sender_key_name_for_jid(group, sender);
            self.confirm_signal_state_pre_wire_for_sender_key(sender_key.cache_key())
                .await
        })
        .await
    }

    /// [`flush_signal_cache_batch_safe`](Self::flush_signal_cache_batch_safe)
    /// with error logging instead of propagation.
    pub(crate) async fn flush_signal_cache_batch_safe_logged(
        &self,
        context: &str,
        id: Option<&str>,
    ) {
        if let Err(e) = self.flush_signal_cache_batch_safe().await {
            log_signal_flush_error(context, id, &e);
        }
    }
}

fn log_signal_flush_error(context: &str, id: Option<&str>, e: &SignalMaintenanceError) {
    if let Some(id) = id {
        log::error!("Failed to flush signal cache ({context} {id}): {e:?}");
    } else {
        log::error!("Failed to flush signal cache ({context}): {e:?}");
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use wacore::store::in_memory::InMemoryBackend;
    use wacore_binary::{Jid, Server};

    #[tokio::test]
    async fn signal_flush_context_preserves_the_backend_error_chain() {
        let backend = Arc::new(InMemoryBackend::new());
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let peer = Jid::new("12025550111", Server::Pn).with_device(1);
        crate::test_utils::seed_peer_session(&client, &peer).await;
        backend.set_fail_session_writes(true);

        use crate::error::ErrorChainExt;
        let error = client
            .flush_signal_cache()
            .await
            .expect_err("injected backend failure must propagate");
        let chain: Vec<String> = error.sources().map(ToString::to_string).collect();

        assert!(
            chain
                .iter()
                .any(|cause| cause.contains("put_sessions_batch failing (test hook)")),
            "typed backend cause missing from {chain:?}"
        );
    }

    #[tokio::test]
    async fn flush_pending_signal_state_settles_a_healthy_backend() {
        let backend = Arc::new(InMemoryBackend::new());
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let peer = Jid::new("12025550112", Server::Pn).with_device(1);
        crate::test_utils::seed_peer_session(&client, &peer).await;

        client
            .flush_pending_signal_state()
            .await
            .expect("a healthy backend must settle");
    }

    #[tokio::test]
    async fn flush_pending_signal_state_reports_a_backend_failure_as_storage() {
        let backend = Arc::new(InMemoryBackend::new());
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let peer = Jid::new("12025550113", Server::Pn).with_device(1);
        crate::test_utils::seed_peer_session(&client, &peer).await;
        backend.set_fail_session_writes(true);

        let error = client
            .flush_pending_signal_state()
            .await
            .expect_err("injected backend failure must propagate");
        assert!(matches!(error, SignalMaintenanceError::Storage(_)));
        assert!(std::error::Error::source(&error).is_some());
    }

    /// A dirty sender-key tombstone whose backend delete keeps failing (the
    /// state a failed retirement leaves behind) must not block a cold send
    /// in another group: that group's chain is persisted and confirmed, the
    /// tombstone stays pending, and a later flush retries it. A tombstone
    /// that still carries its chain's wire gate blocks only its own chain.
    #[tokio::test]
    async fn sender_key_tombstone_for_one_group_does_not_block_another_groups_pre_wire() {
        use crate::store::release::tests::ProbeBackend;
        use wacore::libsignal::protocol::SenderKeyRecord;
        use wacore::libsignal::store::sender_key_name::SenderKeyName;
        use wacore::session_engine::publication::SignalCommitOutcome;

        let (mut probe, _dropped) = ProbeBackend::new();
        let raw = probe.backend.clone();
        let failing_deletes = Arc::new(AtomicBool::new(true));
        probe.fail_before_method = Some(("delete_sender_keys_batch", failing_deletes.clone()));
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;

        let sender = "15550001001@s.whatsapp.net:0";
        let stale = SenderKeyName::from_parts("120363000000000001@g.us", sender);
        let cold = SenderKeyName::from_parts("120363000000000002@g.us", sender);
        let gated_tombstone = SenderKeyName::from_parts("120363000000000003@g.us", sender);

        // Group 1's chain is durable, then retired in-process only, which is
        // the state a failed durable delete leaves behind.
        client
            .signal_cache
            .put_sender_key(&stale, SenderKeyRecord::new_empty())
            .await;
        client.signal_cache.flush(raw.as_ref()).await.unwrap();
        assert!(
            raw.get_sender_key(stale.cache_key())
                .await
                .unwrap()
                .is_some(),
            "group 1 chain is durable before its delete fails"
        );
        client
            .signal_cache
            .delete_sender_key(stale.cache_key())
            .await;

        // Group 2 cold send: a new chain whose lease is raised.
        let mut cold_record = SenderKeyRecord::new_empty();
        cold_record.mark_wire_gated();
        client.signal_cache.put_sender_key(&cold, cold_record).await;

        assert_eq!(
            client
                .confirm_signal_state_pre_wire_for_sender_key(cold.cache_key())
                .await
                .unwrap(),
            SignalCommitOutcome::CommittedWrite,
            "group 2 pre-wire must succeed despite group 1's failed tombstone delete"
        );
        assert!(
            raw.get_sender_key(cold.cache_key())
                .await
                .unwrap()
                .is_some(),
            "the outgoing chain is durable before publication"
        );
        assert!(
            raw.get_sender_key(stale.cache_key())
                .await
                .unwrap()
                .is_some(),
            "the failed tombstone delete is neither applied nor cleared"
        );

        // A tombstone that retained its chain's wire gate still blocks that
        // chain's own publication, and only that chain's.
        let mut gated_record = SenderKeyRecord::new_empty();
        gated_record.mark_wire_gated();
        client
            .signal_cache
            .put_sender_key(&gated_tombstone, gated_record)
            .await;
        client
            .signal_cache
            .delete_sender_key(gated_tombstone.cache_key())
            .await;
        assert!(
            client
                .confirm_signal_state_pre_wire_for_sender_key(gated_tombstone.cache_key())
                .await
                .is_err(),
            "a gated tombstone must block the chain it guards"
        );
        assert_eq!(
            client
                .confirm_signal_state_pre_wire_for_sender_key(cold.cache_key())
                .await
                .unwrap(),
            SignalCommitOutcome::DurableLease,
            "group 2 stays publishable while group 3's tombstone is gated"
        );

        // Once deletes succeed again, the pending tombstones retry and land.
        failing_deletes.store(false, Ordering::Relaxed);
        client.flush_signal_cache().await.unwrap();
        assert!(
            raw.get_sender_key(stale.cache_key())
                .await
                .unwrap()
                .is_none(),
            "the pending deletion retried and landed"
        );
        assert!(
            raw.get_sender_key(cold.cache_key())
                .await
                .unwrap()
                .is_some(),
            "the confirmed chain survives the retry flush"
        );
    }

    /// The scoped waiver must not become a blanket swallow: when the
    /// outgoing chain's own write fails, pre-wire confirmation still blocks.
    #[tokio::test]
    async fn sender_key_pre_wire_still_blocks_when_the_outgoing_chain_cannot_persist() {
        use wacore::libsignal::protocol::SenderKeyRecord;
        use wacore::libsignal::store::sender_key_name::SenderKeyName;
        use wacore::session_engine::publication::SignalCommitOutcome;
        use wacore::store::traits::SignalStore;

        let backend = Arc::new(InMemoryBackend::new());
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let cold =
            SenderKeyName::from_parts("120363000000000009@g.us", "15550001009@s.whatsapp.net:0");
        let mut record = SenderKeyRecord::new_empty();
        record.mark_wire_gated();
        client.signal_cache.put_sender_key(&cold, record).await;

        backend.set_fail_sender_key_writes(true);
        assert!(
            client
                .confirm_signal_state_pre_wire_for_sender_key(cold.cache_key())
                .await
                .is_err(),
            "an unpersisted outgoing chain must block publication"
        );
        assert!(
            backend
                .get_sender_key(cold.cache_key())
                .await
                .unwrap()
                .is_none(),
            "nothing was persisted for the blocked chain"
        );

        backend.set_fail_sender_key_writes(false);
        assert_eq!(
            client
                .confirm_signal_state_pre_wire_for_sender_key(cold.cache_key())
                .await
                .unwrap(),
            SignalCommitOutcome::CommittedWrite
        );
        assert!(
            backend
                .get_sender_key(cold.cache_key())
                .await
                .unwrap()
                .is_some(),
            "the chain persists once writes succeed again"
        );
    }

    #[tokio::test]
    async fn sender_key_pre_wire_propagates_a_write_failure_after_session_persistence() {
        use wacore::libsignal::protocol::{SenderKeyRecord, SessionRecord};
        use wacore::libsignal::store::sender_key_name::SenderKeyName;
        use wacore::types::jid::JidExt;

        let backend = Arc::new(InMemoryBackend::new());
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let sender = "15550001009@s.whatsapp.net:0";
        let outgoing = SenderKeyName::from_parts("120363000000000009@g.us", sender);
        let other = SenderKeyName::from_parts("120363000000000010@g.us", sender);

        client
            .signal_cache
            .put_sender_key(&outgoing, SenderKeyRecord::new_empty())
            .await;
        client.flush_signal_cache().await.unwrap();
        client
            .signal_cache
            .put_sender_key(&other, SenderKeyRecord::new_empty())
            .await;

        let peer = Jid::new("12025550114", Server::Pn).with_device(1);
        let mut session = SessionRecord::new_fresh();
        session.reserve_sender_chain_counters(0);
        client
            .signal_cache
            .put_session(&peer.to_protocol_address(), session)
            .await;
        assert!(
            client
                .signal_cache
                .needs_pre_wire_flush_for_sender_key(outgoing.cache_key())
                .await
        );

        backend.set_fail_sender_key_writes(true);
        let result = client
            .confirm_signal_state_pre_wire_for_sender_key(outgoing.cache_key())
            .await;
        assert!(
            !client
                .signal_cache
                .needs_pre_wire_flush_for_sender_key(outgoing.cache_key())
                .await,
            "the session lease was persisted before the sender-key write failed"
        );
        assert!(matches!(result, Err(SignalMaintenanceError::Storage(_))));
    }
}
