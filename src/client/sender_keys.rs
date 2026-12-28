//! Sender key tracking and message cache methods for Client.

use smallvec::SmallVec;
use wacore::types::message::ChatMessageId;
use wacore_binary::Jid;
use waproto::whatsapp as wa;

use super::Client;

pub(crate) struct RetryRecord {
    pub(crate) message: wa::Message,
    pub(crate) scheduled: Option<crate::features::scheduled::ScheduledRetry>,
    pub(crate) history: Option<crate::retry::HistoryPayloadProvenance>,
    /// Full stored bytes when this record carries an audience
    /// envelope, so consuming lookups can restore the exact unit.
    pub(crate) audience_envelope: Option<std::sync::Arc<Vec<u8>>>,
    pub(crate) consumed: bool,
}

impl RetryRecord {
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, waproto::protobuf::DecodeError> {
        let (scheduled, history, audience_envelope, payload) =
            match crate::retry::HistoryPayloadProvenance::split(bytes) {
                Some((history, payload)) => (None, Some(history), None, payload),
                None => {
                    let stripped = crate::retry::strip_group_audience(bytes);
                    let payload = stripped.unwrap_or(bytes);
                    let (scheduled, payload) =
                        crate::features::scheduled::ScheduledRetry::split(payload);
                    (
                        scheduled,
                        None,
                        stripped.map(|_| std::sync::Arc::new(bytes.to_vec())),
                        payload,
                    )
                }
            };
        Ok(Self {
            message: waproto::codec::message_decode(payload)?,
            scheduled,
            history,
            audience_envelope,
            consumed: false,
        })
    }
}

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum SenderKeyResetError {
    #[error("{0}")]
    Store(#[from] wacore::store::error::StoreError),
    #[error("sender-key tracker clear failed ({clear}); fallback read failed: {fallback}")]
    FallbackRead {
        #[source]
        clear: wacore::store::error::StoreError,
        fallback: wacore::store::error::StoreError,
    },
    #[error("sender-key tracker clear failed ({clear}); cold-mark fallback failed: {fallback}")]
    FallbackWrite {
        #[source]
        clear: wacore::store::error::StoreError,
        fallback: wacore::store::error::StoreError,
    },
}

impl std::fmt::Debug for SenderKeyResetError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl Client {
    /// Register devices owing a confirmed cold write (see
    /// `PendingColdState`). The generation counter rides along so a
    /// waiter can only ever fire for its own connection generation.
    #[inline(never)]
    pub(crate) fn pend_sender_key_cold(
        &self,
        group_jid: &str,
        devices: &[Jid],
        generation: u64,
        notify: Option<futures::channel::oneshot::Sender<()>>,
        chain: Option<wacore::send::SenderChainIdentity>,
    ) {
        self.device_topology.pend_sender_key_cold(
            group_jid,
            devices,
            generation,
            std::sync::Arc::clone(&self.connection_generation),
            notify,
            chain,
        );
    }

    /// Register devices whose warm marking write is in flight, so
    /// warm reads treat them as cold until the pass reconciles.
    /// Pend cold cleanup and flip the cached map cold in one
    /// step, for continuations that owe both after a failed or
    /// unconfirmable marking write.
    #[inline(never)]
    pub(crate) async fn pend_sender_key_cold_and_forget(
        &self,
        group_jid: &str,
        devices: &[Jid],
        chain: Option<wacore::send::SenderChainIdentity>,
    ) {
        self.pend_sender_key_cold(
            group_jid,
            devices,
            self.connection_generation
                .load(std::sync::atomic::Ordering::Acquire),
            None,
            chain,
        );
        self.sender_key_device_cache
            .mark_forgotten(group_jid, devices.iter())
            .await;
    }

    #[inline(never)]
    pub(crate) fn pend_sender_key_reconciling(
        &self,
        group_jid: &str,
        devices: &[Jid],
        chain: Option<wacore::send::SenderChainIdentity>,
    ) {
        self.device_topology
            .pend_sender_key_reconciling(group_jid, devices, chain);
    }

    #[cfg(test)]
    pub(crate) fn pending_sender_key_cold(&self, group_jid: &str) -> Vec<Jid> {
        self.device_topology.pending_sender_key_devices(group_jid)
    }

    #[inline(never)]
    pub(crate) fn owed_sender_key_cold(
        &self,
        group_jid: &str,
    ) -> Vec<(Jid, Option<wacore::send::SenderChainIdentity>)> {
        self.device_topology.owed_sender_key_devices(group_jid)
    }

    #[inline(never)]
    pub(crate) fn has_pending_sender_key_cold(&self, group_jid: &str) -> bool {
        self.device_topology.has_pending_sender_key(group_jid)
    }

    /// Settle pending devices after a confirmed cold write, firing
    /// any rollback waiter whose cleanup is now complete under its
    /// generation.
    #[inline(never)]
    pub(crate) fn confirm_sender_key_cold(&self, group_jid: &str, done: &[Jid]) {
        self.device_topology.confirm_sender_key_pending(
            group_jid,
            done,
            crate::sender_key_device_cache::PendingSettle::ColdWrite,
        );
    }

    /// Settle owed cleanup after the server acked a replacement
    /// delivery to these devices. An optimistic warm mark never
    /// settles it: a nack can still undo that mark, and the waiter
    /// it would fire restores a wire whose retry would then skip
    /// the SKDM the nack un-marked.
    #[inline(never)]
    pub(crate) fn confirm_sender_key_delivery(
        &self,
        group_jid: &str,
        done: &[Jid],
        chain: Option<wacore::send::SenderChainIdentity>,
        through_seq: u64,
    ) {
        if done.is_empty() {
            return;
        }
        self.device_topology.confirm_sender_key_pending(
            group_jid,
            done,
            crate::sender_key_device_cache::PendingSettle::Delivery(chain, through_seq),
        );
    }

    /// Pend sequence a delivery sent now may settle through.
    #[inline(never)]
    pub(crate) fn sender_key_pending_seq(&self) -> u64 {
        self.device_topology.sender_key_pending_seq()
    }

    /// Settle only the reconciling debt of a marking pass that
    /// reconciled cleanly; owed cleanup from an earlier rejection
    /// stays until a cold write or an acked delivery proves it.
    #[inline(never)]
    pub(crate) fn clear_sender_key_reconciling(&self, group_jid: &str, done: &[Jid]) {
        self.device_topology.confirm_sender_key_pending(
            group_jid,
            done,
            crate::sender_key_device_cache::PendingSettle::Reconciled,
        );
    }

    /// Flip pending devices cold in a freshly loaded device map.
    #[inline(never)]
    pub(crate) fn apply_pending_sender_key_cold(
        &self,
        group_jid: &str,
        map: &crate::sender_key_device_cache::SenderKeyDeviceMap,
    ) {
        self.device_topology
            .apply_sender_key_pending(group_jid, map);
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.session.set_sender_key_status", level = "debug", skip_all, fields(count = device_jids.len(), has_key = has_key), err(Debug)))]
    pub(crate) async fn set_sender_key_status_for_devices(
        &self,
        group_jid: &str,
        device_jids: &[Jid],
        has_key: bool,
        exclude_own_devices: bool,
    ) -> Result<(), wacore::store::error::StoreError> {
        let snapshot = if exclude_own_devices {
            Some(self.persistence_manager.get_device_snapshot())
        } else {
            None
        };
        let keep = |jid: &&Jid| {
            snapshot.as_ref().is_none_or(|own| {
                !crate::retry::is_own_account_jid(jid, own.pn.as_ref(), own.lid.as_ref())
            })
        };
        // The retry repair marks exactly one device, and it runs once per inbound
        // retry receipt; inline capacity keeps that case off the heap entirely
        // while a real send's device list spills like the Vec it replaces.
        let device_ids: SmallVec<[String; 4]> = device_jids
            .iter()
            .filter(keep)
            .map(ToString::to_string)
            .collect();
        if device_ids.is_empty() {
            return Ok(());
        }

        let entries: SmallVec<[(&str, bool); 4]> =
            device_ids.iter().map(|s| (s.as_str(), has_key)).collect();
        self.persistence_manager
            .set_sender_key_status(group_jid, &entries)
            .await?;

        if has_key {
            // Marking devices warm can introduce (user, device) pairs the cached
            // map doesn't have yet, so drop it and let the next send rebuild from
            // the DB write above.
            self.sender_key_device_cache.invalidate(group_jid).await;
        } else {
            // Marking cold flips existing entries in place and bumps the map's
            // generation (no whole-group re-read on the next send), matching WA
            // Web's per-device markForgetSenderKey. The generation bump is what
            // the skdm_warm_memo compares, so a warm send re-runs its target
            // filter and re-sends the now-cold device's SKDM — no separate memo
            // invalidation, hence no cross-cache ordering window.
            self.sender_key_device_cache
                .mark_forgotten(group_jid, device_jids.iter().filter(keep))
                .await;
        }
        Ok(())
    }

    #[inline(never)]
    fn external_sender_key_devices(&self, devices: &[Jid]) -> Vec<Jid> {
        let snapshot = self.persistence_manager.get_device_snapshot();
        let mut external = Vec::new();
        for jid in devices {
            if !crate::retry::is_own_account_jid(jid, snapshot.pn.as_ref(), snapshot.lid.as_ref()) {
                external.push(jid.clone());
            }
        }
        external
    }

    /// Mark device JIDs as needing fresh SKDM (has_key = false).
    /// Filters out our own devices (WA Web: `!isMeDevice(e)` check).
    /// Called from handle_retry_receipt for group/status messages.
    pub(crate) fn mark_forget_sender_key(
        &self,
        group_jid: &str,
        device_jids: &[Jid],
    ) -> impl Future<Output = Result<(), crate::send::SendError>> {
        self.mark_forget_sender_key_scoped(group_jid, device_jids, None)
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.session.mark_forget_sender_key", level = "debug", skip_all, fields(count = device_jids.len()), err(Debug)))]
    pub(crate) async fn mark_forget_sender_key_scoped(
        &self,
        group_jid: &str,
        device_jids: &[Jid],
        history_generation: Option<u64>,
    ) -> Result<(), crate::send::SendError> {
        if group_jid == Jid::status_broadcast().to_string() {
            self.response_waiters_guard().bump_status_forget_epoch();
        }
        // Serialized with sends and ack marking under the distribution lock:
        // a cold mark landing between an ack's epoch check and its warm
        // writes would be overwritten by the older ack. The wait is
        // bounded: a stalled marking pass retaining the lane must not
        // hang every retry repair behind it. On timeout the cold mark
        // is owed (warm reads treat the devices as cold meanwhile, so
        // the retransmission still redistributes) and a detached
        // continuation lands it under the lane when it frees.
        let group = group_jid.parse::<Jid>().ok();
        let _distribution_guard = if let Some(group) = &group {
            let acquired = self.group_distribution_lock_bounded(group).await;
            // A public notice cannot leave a deferred mark on a replacement connection.
            if history_generation.is_some_and(|generation| {
                !super::NotificationScope::new(generation, &self.connection_shutdown_signal())
                    .is_current(self)
            }) {
                return Err(crate::retry::RetryPrepareError::HistoryConnectionChanged.into());
            }
            match acquired {
                Ok(guard) => Some(guard),
                Err(_) if history_generation.is_some() => {
                    return Err(crate::retry::RetryPrepareError::HistoryRoutingTimeout.into());
                }
                Err(_) => {
                    let owed = self.external_sender_key_devices(device_jids);
                    let generation = self
                        .connection_generation
                        .load(std::sync::atomic::Ordering::Acquire);
                    self.pend_sender_key_cold(group_jid, &owed, generation, None, None);
                    if let Some(client) = self.self_weak.get().and_then(std::sync::Weak::upgrade) {
                        let group = group.clone();
                        let group_jid = group_jid.to_string();
                        let shutdown = self.connection_shutdown_signal();
                        let runtime = std::sync::Arc::clone(&self.runtime);
                        runtime.spawn_detached(Box::pin(async move {
                            client
                                .sender_key_device_cache
                                .mark_forgotten(&group_jid, owed.iter())
                                .await;
                            // Bounded lane waits, rechecked against
                            // shutdown and generation: a wedged lane
                            // must not pin this continuation (and the
                            // client it holds) past teardown. The
                            // owed debt itself stays pended, so a
                            // later send still redistributes.
                            let Some(_guard) = client
                                .wait_distribution_lane_bounded(&group, &shutdown, generation)
                                .await
                            else {
                                return;
                            };
                            // A newer send may have redistributed and
                            // settled this debt while the continuation
                            // queued: only devices still owed get the
                            // cold write, never erasing a replacement
                            // delivery's confirmed marks.
                            let owed: std::collections::HashSet<Jid> = owed.into_iter().collect();
                            let still_owed: Vec<Jid> = client
                                .owed_sender_key_cold(&group_jid)
                                .into_iter()
                                .map(|(device, _)| device)
                                .filter(|device| owed.contains(device))
                                .collect();
                            if still_owed.is_empty() {
                                return;
                            }
                            match client
                                .set_sender_key_status_for_devices(
                                    &group_jid,
                                    &still_owed,
                                    false,
                                    true,
                                )
                                .await
                            {
                                Ok(()) => client.confirm_sender_key_cold(&group_jid, &still_owed),
                                Err(error) => {
                                    log::warn!("deferred sender-key cold mark failed: {error:?}")
                                }
                            }
                        }));
                    }
                    return Ok(());
                }
            }
        } else {
            None
        };
        self.set_sender_key_status_for_devices(group_jid, device_jids, false, true)
            .await?;
        // The landed cold write proves any older owed cleanup for
        // the devices it actually updated; own devices were
        // filtered out of the write and settle nothing.
        let updated = self.external_sender_key_devices(device_jids);
        if !updated.is_empty() {
            self.confirm_sender_key_cold(group_jid, &updated);
        }
        Ok(())
    }

    /// Redistribution must not inherit delivery marks from an earlier pass.
    pub(crate) async fn reset_sender_key_device_tracking(
        &self,
        group_jid: &str,
    ) -> Result<(), SenderKeyResetError> {
        self.reset_sender_key_device_tracking_scoped(group_jid, None)
            .await
    }

    #[inline(never)]
    async fn reset_sender_key_device_tracking_scoped(
        &self,
        group_jid: &str,
        scope: Option<super::NotificationScope<'_>>,
    ) -> Result<(), SenderKeyResetError> {
        if scope.is_some_and(|scope| !scope.is_current(self)) {
            return Ok(());
        }
        if let Err(clear_error) = self
            .persistence_manager
            .clear_sender_key_devices(group_jid)
            .await
        {
            // Cold marks preserve the reset when row deletion is unavailable.
            if scope.is_some_and(|scope| !scope.is_current(self)) {
                return Ok(());
            }
            let rows = match self
                .persistence_manager
                .get_sender_key_devices(group_jid)
                .await
            {
                Ok(rows) => rows,
                Err(fallback) => {
                    return Err(SenderKeyResetError::FallbackRead {
                        clear: clear_error,
                        fallback,
                    });
                }
            };
            if !rows.is_empty() {
                if scope.is_some_and(|scope| !scope.is_current(self)) {
                    return Ok(());
                }
                let entries: Vec<(&str, bool)> = rows
                    .iter()
                    .map(|(device_jid, _)| (device_jid.as_str(), false))
                    .collect();
                if let Err(fallback) = self
                    .persistence_manager
                    .set_sender_key_status(group_jid, &entries)
                    .await
                {
                    return Err(SenderKeyResetError::FallbackWrite {
                        clear: clear_error,
                        fallback,
                    });
                }
            }
            log::warn!(
                "reset_sender_key_device_tracking: clear failed for {group_jid}; \
                 marked {} existing rows cold",
                rows.len(),
                group_jid = wacore_binary::jid::ObservedJid::from(group_jid)
            );
        }
        if scope.is_none_or(|scope| scope.is_current(self)) {
            self.sender_key_device_cache.invalidate(group_jid).await;
        }
        Ok(())
    }

    /// Forward-secrecy rotation when participants leave a group. Mirrors WA
    /// Web's `removeParticipantInfo` (`GroupParticipantHelpers.js`): if any
    /// removed user has a tracked device, delete the bot's own sender key for
    /// the group and wipe `sender_key_devices` so the next send takes the
    /// `force_skdm=true` path (`!key_exists`) and redistributes to all
    /// remaining participants.
    pub(crate) async fn rotate_sender_key_on_participant_remove(
        &self,
        group_jid: &Jid,
        removed_user_ids: &[&str],
    ) {
        self.rotate_sender_key_on_participant_remove_scoped(group_jid, removed_user_ids, None)
            .await;
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.session.rotate_sender_key_on_remove", level = "debug", skip_all, fields(removed = removed_user_ids.len())))]
    pub(crate) async fn rotate_sender_key_on_participant_remove_scoped(
        &self,
        group_jid: &Jid,
        removed_user_ids: &[&str],
        scope: Option<super::NotificationScope<'_>>,
    ) {
        if removed_user_ids.is_empty() {
            return;
        }
        let distribution_guard = if let Some(scope) = scope {
            let Some(guard) = scope
                .run(self, self.group_distribution_lock(group_jid))
                .await
            else {
                return;
            };
            guard
        } else {
            self.group_distribution_lock(group_jid).await
        };
        if scope.is_some_and(|scope| !scope.is_current(self)) {
            return;
        }

        if let Err(error) = self
            .rotate_sender_key_on_participant_remove_locked(group_jid, removed_user_ids)
            .await
        {
            log::warn!(
                "Failed to retire group sender keys for {}: {error}",
                group_jid.observe()
            );
        }
        drop(distribution_guard);
    }

    /// A cold row counts: a retry cools a device that may already hold the
    /// key, so only the absence of a row shows it was never sent.
    pub(crate) fn sender_key_row_matches_removed(
        row: &(String, bool),
        removed_user_ids: &[&str],
    ) -> bool {
        row.0
            .parse::<Jid>()
            .ok()
            .is_some_and(|jid| removed_user_ids.iter().any(|u| *u == jid.user.as_str()))
    }

    /// Caller holds the group's metadata/distribution lock. Once admitted,
    /// membership and both identities' key retirement are one transition.
    pub(crate) async fn rotate_sender_key_on_participant_remove_locked(
        &self,
        group_jid: &Jid,
        removed_user_ids: &[&str],
    ) -> Result<(), SenderKeyResetError> {
        if removed_user_ids.is_empty() {
            return Ok(());
        }
        let group_id = group_jid.to_string();
        // Read failure → rotate anyway. Better to pay the redistribute cost
        // than leave the sender key in place after a removal we couldn't audit.
        let (rows, read_failed) = match self
            .persistence_manager
            .get_sender_key_devices(&group_id)
            .await
        {
            Ok(r) => (r, false),
            Err(e) => {
                log::warn!(
                    "rotate_sender_key_on_participant_remove: read failed for {group_jid}: {e} \
                     — rotating conservatively",
                    group_jid = group_jid.observe()
                );
                (Vec::new(), true)
            }
        };

        let any_tracked = rows
            .iter()
            .any(|row| Self::sender_key_row_matches_removed(row, removed_user_ids));
        if !read_failed && !any_tracked {
            return Ok(());
        }

        self.rotate_own_sender_key_state(&group_id).await
    }

    /// Unconditional forward-secrecy rotation: delete the bot's own sender key
    /// for the group and wipe `sender_key_devices` so the next send takes the
    /// `force_skdm=true` path and regenerates + redistributes a fresh key.
    /// Used by the removal audit and by the `<modify>` (number/LID migration)
    /// path, which WA Web (`modifyParticipantInfo`) rotates unconditionally.
    #[cfg(test)]
    pub(crate) async fn force_rotate_own_sender_key(&self, group_jid: &Jid) {
        self.force_rotate_own_sender_key_scoped(group_jid, None)
            .await;
    }

    #[cfg(test)]
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.session.force_rotate_sender_key",
            level = "debug",
            skip_all
        )
    )]
    pub(crate) async fn force_rotate_own_sender_key_scoped(
        &self,
        group_jid: &Jid,
        scope: Option<super::NotificationScope<'_>>,
    ) {
        let distribution_guard = if let Some(scope) = scope {
            let Some(guard) = scope
                .run(self, self.group_distribution_lock(group_jid))
                .await
            else {
                return;
            };
            guard
        } else {
            self.group_distribution_lock(group_jid).await
        };
        if scope.is_some_and(|scope| !scope.is_current(self)) {
            return;
        }
        if let Err(error) = self.force_rotate_own_sender_key_locked(group_jid).await {
            log::warn!(
                "Failed to retire group sender keys for {}: {error}",
                group_jid.observe()
            );
        }
        drop(distribution_guard);
    }

    pub(crate) async fn force_rotate_own_sender_key_locked(
        &self,
        group_jid: &Jid,
    ) -> Result<(), SenderKeyResetError> {
        self.rotate_own_sender_key_state(&group_jid.to_string())
            .await
    }

    /// Caller holds `group_distribution_lock`. Retire only these outbound
    /// chains: a global flush would take the drain's message permit while this
    /// caller holds the group lock, which a message holder can itself need. It
    /// would also flush unrelated inbound state.
    pub(crate) async fn rotate_own_sender_key_state(
        &self,
        group_id: &str,
    ) -> Result<(), SenderKeyResetError> {
        use wacore::libsignal::store::sender_key_name::SenderKeyName;
        use wacore::types::jid::JidExt;
        let snapshot = self.persistence_manager.get_device_snapshot();
        let backend = self.persistence_manager.backend();
        let mut failure = None;
        for own_jid in snapshot.lid.iter().chain(snapshot.pn.iter()) {
            let name = SenderKeyName::from_parts(group_id, own_jid.to_protocol_address().as_str());
            if let Err(error) = self
                .signal_cache
                .delete_sender_key_durable(&name, backend.as_ref())
                .await
            {
                failure.get_or_insert(error);
            }
        }
        // Keep warm rows until every deletion is confirmed. Otherwise a
        // redelivered remove would see no recipient with the retired chain
        // and skip retrying a backend deletion that may not have committed.
        // A failed durable delete leaves an in-process dirty tombstone.
        // A restart before it is flushed can recover the old chain with
        // incomplete delivery marks.
        match failure {
            Some(error) => Err(error.into()),
            None => self.reset_sender_key_device_tracking(group_id).await,
        }
    }

    /// Identity of our current sending chain for `group_id` under `own_jid`,
    /// or `None` when no chain is stored. Lets a deferred delivery mark prove
    /// it still belongs to the chain that was distributed.
    pub(crate) async fn own_sender_chain(
        &self,
        group_id: &str,
        own_jid: &Jid,
    ) -> Option<wacore::send::SenderChainIdentity> {
        self.own_sender_chain_checked(group_id, own_jid)
            .await
            .ok()
            .flatten()
    }

    /// Chain lookup keeping a storage failure distinct from a
    /// confirmed absent chain: callers settling stamped debt must
    /// not read an error as proof the chain was superseded.
    pub(crate) async fn own_sender_chain_checked(
        &self,
        group_id: &str,
        own_jid: &Jid,
    ) -> Result<
        Option<wacore::send::SenderChainIdentity>,
        wacore::store::signal_cache::SenderKeyCacheError,
    > {
        use wacore::libsignal::store::sender_key_name::SenderKeyName;
        use wacore::types::jid::JidExt;
        let name = SenderKeyName::from_parts(group_id, own_jid.to_protocol_address().as_str());
        let snapshot = self.persistence_manager.get_device_snapshot();
        let record = self
            .signal_cache
            .get_sender_key(&name, &*snapshot.backend)
            .await?;
        Ok(record
            .as_deref()
            .and_then(wacore::send::SenderChainIdentity::from_record))
    }

    #[cfg(test)]
    pub(crate) async fn take_recent_message(
        &self,
        to: &Jid,
        id: &str,
    ) -> Option<(wa::Message, Option<Jid>)> {
        self.lookup_retry_record(to, id, true)
            .await
            .map(|(record, alt)| (record.message, alt))
    }

    /// Take a sent message for retry handling. Checks L1 cache first (if enabled),
    /// then falls back to DB. On miss, tries an alternate PN/LID key to handle
    /// mapping changes between send time and retry time (WAWebLidMigrationUtils
    /// `getAlternateMsgKey`).
    /// Returns `(message, alternate_chat)`. When the message was found via the
    /// alternate PN/LID key, `alternate_chat` contains the namespace that
    /// matched -- the caller should use it for session operations instead of
    /// `resolve_encryption_jid` (which would map back to the primary).
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.session.take_recent_message", level = "debug", skip_all, fields(peer = %to.observe())))]
    pub(crate) async fn lookup_retry_record(
        &self,
        to: &Jid,
        id: &str,
        consume: bool,
    ) -> Option<(RetryRecord, Option<Jid>)> {
        let primary_key = self.make_chat_message_id(to, id).await;
        if let Some(bytes) = self.pending_history_retry_bytes(to, id, consume).await
            && let Ok(record) = RetryRecord::decode(&bytes)
        {
            return Some((record, None));
        }
        if let Some(msg) = self.retry_by_key(&primary_key, consume).await {
            return Some((msg, None));
        }

        // Primary miss -- try alternate PN<->LID key.
        // If resolve_encryption_jid changed the namespace (PN→LID), the
        // original `to` is already the alternate -- skip the cache lookup.
        // Otherwise (LID input), swap via cache to try the PN form.
        let alt_chat = if primary_key.chat.server != to.server {
            Some(to.clone())
        } else {
            self.swap_pn_lid_namespace(&primary_key.chat).await
        };

        if let Some(alt_chat) = alt_chat {
            log::debug!(
                "Primary key miss for {}:{}, trying alternate {}",
                primary_key.chat.observe(),
                id,
                alt_chat.observe()
            );
            let alt_key = ChatMessageId {
                chat: alt_chat,
                id: primary_key.id,
            };
            if let Some(msg) = self.retry_by_key(&alt_key, consume).await {
                return Some((msg, Some(alt_key.chat)));
            }
        }

        None
    }

    async fn retry_by_key(&self, key: &ChatMessageId, consume: bool) -> Option<RetryRecord> {
        use wacore::store::error::StoreError;
        if consume {
            return self.try_take_by_key(key).await;
        }
        if let Some(record) = self.peek_by_key(key).await {
            return Some(record);
        }
        let chat = key.chat.to_string();
        match self
            .persistence_manager
            .backend()
            .get_sent_message(&chat, &key.id)
            .await
        {
            Ok(Some(bytes)) => RetryRecord::decode(&bytes)
                .inspect_err(|error| {
                    log::warn!(
                        "Failed to decode DB message for {}:{}: {error}",
                        key.chat.observe(),
                        key.id
                    );
                })
                .ok(),
            Ok(None) => None,
            Err(StoreError::Io(error)) if error.kind() == std::io::ErrorKind::Unsupported => {
                self.try_take_by_key(key).await
            }
            Err(error) => {
                log::warn!(
                    "Failed to read sent message from DB for {}:{}: {error}",
                    key.chat.observe(),
                    key.id
                );
                None
            }
        }
    }

    /// Look up and consume a message by exact `ChatMessageId` (L1 cache then DB).
    async fn try_take_by_key(&self, key: &ChatMessageId) -> Option<RetryRecord> {
        let chat_str = key.chat.to_string();
        let has_l1_cache = self.cache_config.recent_messages_enabled;

        // L1 cache check (if capacity > 0)
        if has_l1_cache && let Some(bytes) = self.recent_messages.remove(key).await {
            if let Ok(mut msg) = RetryRecord::decode(bytes.as_slice()) {
                // A schedule inserted between peek and take already has a durable
                // copy. A detached delete can race the retry handler's re-store.
                if msg.scheduled.is_some() {
                    return Some(msg);
                }
                // Cache hit — consume the DB row in the background to avoid orphans.
                let backend = self.persistence_manager.backend_lease();
                let mid = key.id.clone();
                self.runtime
                    .spawn(Box::pin(async move {
                        if let Err(e) = backend.take_sent_message(&chat_str, &mid).await {
                            log::warn!(
                                "Failed to clean up sent message {}:{mid}: {e}",
                                wacore_binary::jid::ObservedJid::from(&chat_str)
                            );
                        }
                    }))
                    .detach();
                msg.consumed = true;
                return Some(msg);
            }
            log::warn!(
                "Failed to decode cached message for {}:{}, trying DB",
                key.chat.observe(),
                key.id
            );
        }

        // DB path (primary when cache capacity = 0, fallback when cache misses)
        match self
            .persistence_manager
            .backend()
            .take_sent_message(&chat_str, &key.id)
            .await
        {
            Ok(Some(bytes)) => match RetryRecord::decode(bytes.as_slice()) {
                Ok(mut msg) => {
                    msg.consumed = true;
                    Some(msg)
                }
                Err(e) => {
                    log::warn!(
                        "Failed to decode DB message for {}:{}: {}",
                        key.chat.observe(),
                        key.id,
                        e
                    );
                    None
                }
            },
            Ok(None) => None,
            Err(e) => {
                log::warn!(
                    "Failed to read sent message from DB for {}:{}: {}",
                    key.chat.observe(),
                    key.id,
                    e
                );
                None
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn peek_recent_message(
        &self,
        to: &Jid,
        id: &str,
    ) -> Option<(wa::Message, Option<Jid>)> {
        self.peek_retry_record(to, id)
            .await
            .map(|(record, alt)| (record.message, alt))
    }

    #[cfg(test)]
    pub(crate) async fn peek_retry_record(
        &self,
        to: &Jid,
        id: &str,
    ) -> Option<(RetryRecord, Option<Jid>)> {
        let primary_key = self.make_chat_message_id(to, id).await;
        if let Some(msg) = self.peek_by_key(&primary_key).await {
            return Some((msg, None));
        }

        let alt_chat = if primary_key.chat.server != to.server {
            Some(to.clone())
        } else {
            self.swap_pn_lid_namespace(&primary_key.chat).await
        };

        if let Some(alt_chat) = alt_chat {
            let alt_key = ChatMessageId {
                chat: alt_chat,
                id: primary_key.id,
            };
            if let Some(msg) = self.peek_by_key(&alt_key).await {
                return Some((msg, Some(alt_key.chat)));
            }
        }

        None
    }

    /// Non-consuming lookup in the optional L1 cache.
    async fn peek_by_key(&self, key: &ChatMessageId) -> Option<RetryRecord> {
        if !self.cache_config.recent_messages_enabled {
            return None;
        }
        let bytes = self.recent_messages.get(key).await?;
        match RetryRecord::decode(bytes.as_slice()) {
            Ok(msg) => Some(msg),
            Err(e) => {
                log::warn!(
                    "Failed to decode cached message for {}:{}: {e}",
                    key.chat.observe(),
                    key.id
                );
                None
            }
        }
    }

    /// Read the stored bytes without consuming the message or refreshing its
    /// expiry. Cancellation cannot remove either the L1 entry or the DB row.
    /// Returns `None` on a miss or backend error, including unsupported reads.
    pub(crate) async fn recent_message_bytes(
        &self,
        to: &Jid,
        id: &str,
    ) -> Option<std::sync::Arc<Vec<u8>>> {
        let primary_key = self.make_chat_message_id(to, id).await;
        if let Some(bytes) = self.pending_history_retry_bytes(to, id, false).await {
            return Some(bytes);
        }
        if let Some(bytes) = self.recent_message_bytes_by_key(&primary_key).await {
            return Some(bytes);
        }

        let alt_chat = if primary_key.chat.server != to.server {
            Some(to.clone())
        } else {
            self.swap_pn_lid_namespace(&primary_key.chat).await
        }?;
        self.recent_message_bytes_by_key(&ChatMessageId {
            chat: alt_chat,
            id: primary_key.id,
        })
        .await
    }

    async fn recent_message_bytes_by_key(
        &self,
        key: &ChatMessageId,
    ) -> Option<std::sync::Arc<Vec<u8>>> {
        if self.cache_config.recent_messages_enabled
            && let Some(bytes) = self.recent_messages.get(key).await
        {
            return Some(bytes);
        }
        match self
            .persistence_manager
            .backend()
            .get_sent_message(&key.chat.to_string(), &key.id)
            .await
        {
            Ok(bytes) => bytes.map(std::sync::Arc::new),
            Err(e) => {
                log::warn!(
                    "Failed to read sent message from DB for {}:{}: {e}",
                    key.chat.observe(),
                    key.id
                );
                None
            }
        }
    }

    /// Write the one retry record for a group send whose ack was
    /// accepted: the already serialized payload bytes plus the
    /// exact admitted device list, in a single unit. Called only
    /// from that ack path. For a scheduled publish the caller
    /// passes the exact stored scheduled bytes captured before
    /// publication, wrapped whole so classification and bytes are
    /// reused as stored. A store failure propagates as `false`
    /// and leaves no new record, so the gate fails closed instead
    /// of presuming admission.
    pub(crate) async fn store_group_audience_record(
        &self,
        chat: &Jid,
        id: &str,
        payload: &[u8],
        devices: &[Jid],
    ) -> bool {
        // A same-id resend of the same payload addresses devices
        // the first stanza missed, so its bind unions into the
        // bound list instead of reporting success over it. A
        // different payload under the same id is not this send's
        // record to rewrite.
        let mut devices = devices.to_vec();
        if let Some(existing) = self.recent_message_bytes(chat, id).await
            && let Some(inner) = crate::retry::strip_group_audience(&existing)
        {
            if inner != payload {
                return true;
            }
            let Some(bound) = crate::retry::group_audience_devices(&existing) else {
                return false;
            };
            if devices.iter().all(|device| bound.contains(device)) {
                return true;
            }
            // Bound order is the order devices were first
            // admitted; only genuinely new devices append.
            let mut union = bound;
            for device in devices {
                if !union.contains(&device) {
                    union.push(device);
                }
            }
            devices = union;
        }
        let Some(encoded) = crate::retry::wrap_group_audience(payload, &devices) else {
            log::warn!("Audience evidence exceeds encoding limits");
            return false;
        };
        self.store_wrapped_audience_record(chat, id, encoded).await
    }

    pub(crate) async fn store_wrapped_audience_record(
        &self,
        chat: &Jid,
        id: &str,
        encoded: Vec<u8>,
    ) -> bool {
        let key = self.make_chat_message_id(chat, id).await;
        let backend = self.persistence_manager.backend();
        let inner = crate::retry::strip_group_audience(&encoded).unwrap_or(&encoded);
        let scheduled_at = crate::features::scheduled::ScheduledRetry::split(inner)
            .0
            .map(|retry| retry.scheduled_at);
        let stored = match scheduled_at {
            Some(at) => {
                backend
                    .store_scheduled_sent_message(
                        &key.chat.to_string(),
                        key.id.as_str(),
                        &encoded,
                        at,
                    )
                    .await
            }
            None => {
                backend
                    .store_sent_message(&key.chat.to_string(), key.id.as_str(), &encoded)
                    .await
            }
        };
        if let Err(error) = stored {
            log::warn!("Audience record store failed: {error}");
            return false;
        }
        if self.cache_config.recent_messages_enabled {
            self.recent_messages
                .insert(key, std::sync::Arc::new(encoded))
                .await;
        }
        true
    }

    pub(crate) async fn store_scheduled_retry(
        &self,
        to: &Jid,
        id: &str,
        message: &wa::Message,
        retry: crate::features::scheduled::ScheduledRetry,
    ) -> Result<(), wacore::store::error::StoreError> {
        let key = self.make_chat_message_id(to, id).await;
        let bytes = retry.encode(message);
        self.persistence_manager
            .backend()
            .store_scheduled_sent_message(
                &key.chat.to_string(),
                &key.id,
                &bytes,
                retry.scheduled_at,
            )
            .await?;
        if self.cache_config.recent_messages_enabled {
            self.recent_messages
                .insert(key, std::sync::Arc::new(bytes))
                .await;
        }
        Ok(())
    }

    /// Store a sent message for retry handling. Always writes to DB; when L1 cache
    /// is enabled (capacity > 0) also stores in-memory for fast retrieval.
    /// In DB-only mode (capacity = 0), the DB write is awaited to guarantee persistence.
    /// With L1 cache, the DB write is backgrounded since the cache serves reads immediately.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.session.add_recent_message", level = "debug", skip_all, fields(peer = %to.observe())))]
    pub(crate) async fn add_recent_message(
        &self,
        to: &Jid,
        id: &str,
        msg: &wa::Message,
        // Avoids re-encoding when the send path already serialized `msg`.
        encoded: Option<std::sync::Arc<Vec<u8>>>,
    ) {
        let shared =
            encoded.unwrap_or_else(|| std::sync::Arc::new(waproto::codec::message_to_vec(msg)));
        let has_l1_cache = self.cache_config.recent_messages_enabled;

        if has_l1_cache {
            // L1 cache serves reads immediately; DB write can be backgrounded.
            // Share the serialized bytes via Arc so the cache and the DB task
            // hold the same buffer instead of memcpy-ing the whole message.
            let key = self.make_chat_message_id(to, id).await;
            let chat_str = key.chat.to_string();
            let msg_id = key.id.clone();
            self.recent_messages
                .insert(key, std::sync::Arc::clone(&shared))
                .await;
            let backend = self.persistence_manager.backend_lease();
            self.runtime
                .spawn(Box::pin(async move {
                    if let Err(e) = backend
                        .store_sent_message(&chat_str, &msg_id, &shared)
                        .await
                    {
                        log::warn!("Failed to store sent message to DB: {e}");
                    }
                }))
                .detach();
        } else {
            // DB-only mode: await to guarantee the row exists before returning.
            // Only chat + id are borrowed here, so resolve the chat directly and
            // pass the caller's `id`, skipping make_chat_message_id's owned
            // ChatMessageId whose id.to_owned() would just be borrowed away.
            let chat = self.resolve_encryption_jid(to).await;
            let chat_str = chat.to_string();
            if let Err(e) = self
                .persistence_manager
                .backend()
                .store_sent_message(&chat_str, id, &shared)
                .await
            {
                log::warn!("Failed to store sent message to DB: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::sender_key_device_cache::SenderKeyDeviceMap;
    use crate::test_utils::create_test_client;
    use std::sync::Arc;
    use wacore_binary::Jid;

    #[test]
    fn recent_message_bytes_cancellation_keeps_sqlite_row() {
        use std::future::Future;
        use std::task::{Context, Waker};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            for cancel_before_query in [true, false] {
                let client = create_test_client().await;
                assert!(!client.cache_config.recent_messages_enabled);
                let chat: Jid = "120363000000000001@g.us".parse().unwrap();
                let backend = client.persistence_manager.backend();
                let payload = b"\x0a\x05hello";
                backend
                    .store_sent_message(&chat.to_string(), "CANCEL_READ", payload)
                    .await
                    .unwrap();

                // Occupy the sole blocking worker so the first poll must suspend
                // after dispatching SQLite, before it can return any bytes.
                let (release, blocked) = std::sync::mpsc::channel();
                let blocker = tokio::task::spawn_blocking(move || {
                    blocked
                        .recv_timeout(std::time::Duration::from_secs(5))
                        .unwrap();
                });
                let mut read = Some(Box::pin(client.recent_message_bytes(&chat, "CANCEL_READ")));
                assert!(
                    read.as_mut()
                        .unwrap()
                        .as_mut()
                        .poll(&mut Context::from_waker(Waker::noop()))
                        .is_pending()
                );
                if cancel_before_query {
                    drop(read.take());
                }
                release.send(()).unwrap();
                blocker.await.unwrap();
                // The single worker runs this fence after the queued SQL job.
                // Do not poll the read again, even when its query has finished.
                tokio::task::spawn_blocking(|| ()).await.unwrap();
                drop(read);

                assert_eq!(
                    backend
                        .take_sent_message(&chat.to_string(), "CANCEL_READ")
                        .await
                        .unwrap()
                        .as_deref(),
                    Some(payload.as_slice()),
                    "cancellation must not consume the row, before_query={cancel_before_query}"
                );
            }
        });
    }

    #[tokio::test]
    async fn scheduled_retry_lookup_leaves_durable_record_in_place() {
        use crate::features::scheduled::{ScheduledKind, ScheduledRetry};
        let client = create_test_client().await;
        assert!(!client.cache_config.recent_messages_enabled);
        let chat: Jid = "120363000000000001@g.us".parse().unwrap();
        let message = waproto::whatsapp::Message::default();
        let scheduled_at = client.runtime.wall_time_secs() + 1_000;
        let retry = ScheduledRetry {
            kind: ScheduledKind::Video,
            scheduled_at,
        };
        let id = "SCHEDULE-READ";
        client
            .store_scheduled_retry(&chat, id, &message, retry)
            .await
            .unwrap();
        let original = client.recent_message_bytes(&chat, id).await.unwrap();
        for _ in 0..2 {
            let (record, _) = client.lookup_retry_record(&chat, id, false).await.unwrap();
            assert!(!record.consumed);
            let retry = record.scheduled.unwrap();
            assert_eq!(retry.kind, ScheduledKind::Video);
            assert_eq!(retry.scheduled_at, scheduled_at);
            assert_eq!(
                client.recent_message_bytes(&chat, id).await.unwrap(),
                original
            );
        }
    }

    #[tokio::test]
    async fn recent_message_bytes_shares_l1_and_preserves_db_bytes() {
        let mut config = crate::cache_config::CacheConfig::default();
        config.recent_messages.capacity = 10;
        let client = crate::test_utils::create_test_client_with_config(
            "recent_message_bytes",
            Arc::new(crate::test_utils::MockHttpClient),
            config,
        )
        .await;
        let chat: Jid = "120363000000000001@g.us".parse().unwrap();
        let key = client.make_chat_message_id(&chat, "READ").await;
        // An unknown protobuf field must survive without decode/re-encode.
        let bytes = Arc::new(b"\x0a\x05hello\xf8\x7f\x01".to_vec());
        client
            .recent_messages
            .insert(key.clone(), Arc::clone(&bytes))
            .await;
        let cached = client.recent_message_bytes(&chat, "READ").await.unwrap();
        assert!(Arc::ptr_eq(&cached, &bytes));
        assert!(Arc::ptr_eq(
            &client.recent_messages.get(&key).await.unwrap(),
            &bytes
        ));

        client.recent_messages.remove(&key).await;
        let backend = client.persistence_manager.backend();
        backend
            .store_sent_message(&chat.to_string(), "READ", &bytes)
            .await
            .unwrap();
        for _ in 0..2 {
            assert_eq!(
                client.recent_message_bytes(&chat, "READ").await.unwrap(),
                bytes
            );
        }
        assert_eq!(
            backend
                .take_sent_message(&chat.to_string(), "READ")
                .await
                .unwrap(),
            Some(bytes.as_ref().clone())
        );
        assert!(client.recent_message_bytes(&chat, "READ").await.is_none());
    }

    #[tokio::test]
    async fn recent_message_bytes_keeps_alternate_namespace() {
        let client = create_test_client().await;
        let pn: Jid = "15550000001@s.whatsapp.net".parse().unwrap();
        let lid: Jid = "100000000000001@lid".parse().unwrap();
        let backend = client.persistence_manager.backend();
        backend
            .store_sent_message(&pn.to_string(), "ALT", b"payload")
            .await
            .unwrap();
        client
            .lid_pn_cache
            .add(&wacore::types::lid_pn::LidPnEntry {
                lid: lid.user.as_str().into(),
                phone_number: pn.user.as_str().into(),
                created_at: 0,
                learning_source: wacore::types::lid_pn::LearningSource::Usync,
            })
            .await;
        for chat in [&pn, &lid] {
            assert_eq!(
                client
                    .recent_message_bytes(chat, "ALT")
                    .await
                    .unwrap()
                    .as_slice(),
                b"payload"
            );
        }
        assert!(
            backend
                .get_sent_message(&lid.to_string(), "ALT")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            backend
                .get_sent_message(&pn.to_string(), "ALT")
                .await
                .unwrap()
                .as_deref(),
            Some(b"payload".as_slice())
        );
    }

    // A cold mark flips has_key in place, keeping the same cached_map Arc, so the
    // skdm_warm_memo cannot notice via pointer identity. It bumps the map's
    // generation instead; this asserts the client cold path advances that
    // generation (and flips the device) so a warm send re-runs its target filter
    // and re-sends the now-cold device's SKDM.
    #[tokio::test]
    async fn cold_mark_bumps_map_generation() {
        let client = create_test_client().await;
        let group = "120363000000000001@g.us";

        let map = client
            .sender_key_device_cache
            .get_or_init(group, async {
                Arc::new(SenderKeyDeviceMap::from_db_rows(&[(
                    "111:0@lid".to_string(),
                    true,
                )]))
            })
            .await;
        let gen_before = map.generation();

        let device: Jid = "111:0@lid".parse().unwrap();
        client
            .mark_forget_sender_key(group, std::slice::from_ref(&device))
            .await
            .unwrap();

        // Same Arc (in-place) but a fresh generation, so any memo stamped with
        // gen_before is now detectably stale.
        let map_after = client
            .sender_key_device_cache
            .get_or_init(group, async { panic!("cache should still hold the group") })
            .await;
        assert!(
            Arc::ptr_eq(&map, &map_after),
            "in-place flip keeps the same Arc"
        );
        assert_ne!(
            map_after.generation(),
            gen_before,
            "cold mark must advance the generation"
        );
        assert_eq!(
            map_after.device_has_key("111", 0),
            Some(false),
            "device flipped cold"
        );
    }

    // A retry receipt for a group we're in can name our own device alongside the
    // broken member. WA Web marks fresh SKDM only for other members
    // (`!isMeDevice`), so the cold mark must flip the member and never our own
    // device — otherwise an inbound retry could tear down our own group session.
    #[tokio::test]
    async fn cold_mark_excludes_own_devices() {
        let client = create_test_client().await;
        let own_lid: Jid = "888000888000888:3@lid".parse().unwrap();
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
                own_lid.clone(),
            )))
            .await;

        let group = "120363000000000001@g.us";
        let map = client
            .sender_key_device_cache
            .get_or_init(group, async {
                Arc::new(SenderKeyDeviceMap::from_db_rows(&[
                    ("888000888000888:3@lid".to_string(), true), // our own device
                    ("111000111000111:0@lid".to_string(), true), // broken member
                ]))
            })
            .await;
        let gen_before = map.generation();

        let member: Jid = "111000111000111:0@lid".parse().unwrap();
        client
            .mark_forget_sender_key(group, &[own_lid.clone(), member])
            .await
            .unwrap();

        assert_eq!(
            map.device_has_key("111000111000111", 0),
            Some(false),
            "the member device is flipped cold"
        );
        assert_eq!(
            map.device_has_key("888000888000888", 3),
            Some(true),
            "our own device is excluded, never marked cold"
        );
        assert_ne!(
            map.generation(),
            gen_before,
            "the member flip still advances the generation"
        );
    }

    // The WARM mark also excludes own devices (mirrors WA Web's `!isMeDevice` guard,
    // applied to markHasSenderKey too). Our own companions must never be memoized, or
    // the forget path (which also excludes own) could never un-mark one whose single
    // SKDM encryption failed — a permanent orphan. The external member IS marked warm.
    #[tokio::test]
    async fn warm_mark_excludes_own_devices() {
        let client = create_test_client().await;
        let own_lid: Jid = "888000888000888:3@lid".parse().unwrap();
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
                own_lid.clone(),
            )))
            .await;

        let group = "120363000000000001@g.us";
        let own_companion: Jid = "888000888000888:5@lid".parse().unwrap();
        let member: Jid = "111000111000111:0@lid".parse().unwrap();

        client
            .set_sender_key_status_for_devices(group, &[own_companion, member], true, true)
            .await
            .unwrap();

        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        let map = SenderKeyDeviceMap::from_db_rows(&rows);
        assert_eq!(
            map.device_has_key("111000111000111", 0),
            Some(true),
            "the external member is marked warm"
        );
        assert_eq!(
            map.device_has_key("888000888000888", 5),
            None,
            "our own companion is never memoized"
        );
    }

    #[tokio::test]
    async fn clear_failure_uses_durable_cold_mark_fallback() {
        let client = create_test_client().await;
        let group = "120363000000000005@g.us";
        let device = "111000111000112:0@lid";
        client
            .persistence_manager
            .set_sender_key_status(group, &[(device, true)])
            .await
            .unwrap();

        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        let cached = client
            .sender_key_device_cache
            .get_or_init(group, async {
                Arc::new(SenderKeyDeviceMap::from_db_rows(&rows))
            })
            .await;

        client
            .persistence_manager
            .fail_sender_key_device_clears_for_tests(true);
        client
            .persistence_manager
            .fail_sender_key_device_status_writes_for_tests(true);
        assert!(
            client
                .reset_sender_key_device_tracking(group)
                .await
                .is_err()
        );
        let after_failure = client
            .sender_key_device_cache
            .get_or_init(group, async { panic!("failed clear must not invalidate") })
            .await;
        assert!(Arc::ptr_eq(&cached, &after_failure));
        assert_eq!(
            client
                .persistence_manager
                .get_sender_key_devices(group)
                .await
                .unwrap(),
            vec![(device.to_string(), true)]
        );

        client
            .persistence_manager
            .fail_sender_key_device_status_writes_for_tests(false);
        client
            .reset_sender_key_device_tracking(group)
            .await
            .unwrap();
        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        let after_fallback = client
            .sender_key_device_cache
            .get_or_init(group, async {
                Arc::new(SenderKeyDeviceMap::from_db_rows(&rows))
            })
            .await;
        assert!(!Arc::ptr_eq(&cached, &after_fallback));
        assert_eq!(
            after_fallback.device_has_key("111000111000112", 0),
            Some(false)
        );
    }

    // When every named device is our own, nothing is kept: no DB write, no flip,
    // and (crucially) no generation bump that would churn the warm memo.
    #[tokio::test]
    async fn cold_mark_of_only_own_devices_is_noop() {
        let client = create_test_client().await;
        let own_lid: Jid = "888000888000888:3@lid".parse().unwrap();
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
                own_lid.clone(),
            )))
            .await;

        let group = "120363000000000001@g.us";
        let map = client
            .sender_key_device_cache
            .get_or_init(group, async {
                Arc::new(SenderKeyDeviceMap::from_db_rows(&[(
                    "888000888000888:3@lid".to_string(),
                    true,
                )]))
            })
            .await;
        let gen_before = map.generation();

        client
            .mark_forget_sender_key(group, std::slice::from_ref(&own_lid))
            .await
            .unwrap();

        assert_eq!(map.device_has_key("888000888000888", 3), Some(true));
        assert_eq!(
            map.generation(),
            gen_before,
            "excluding all named devices leaves the map untouched"
        );
    }
    #[tokio::test]
    async fn completed_sender_key_deletion_resets_tracking_after_retirement() {
        use std::sync::atomic::Ordering;
        use wacore::libsignal::protocol::SenderKeyRecord;
        use wacore::libsignal::store::sender_key_name::SenderKeyName;
        use wacore::types::jid::JidExt;
        let client = create_test_client().await;
        let lid: Jid = "888000888000888:3@lid".parse().unwrap();
        let pn: Jid = "12025550101:3@s.whatsapp.net".parse().unwrap();
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
                lid.clone(),
            )))
            .await;
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetId(Some(
                pn.clone(),
            )))
            .await;
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let group_id = group.to_string();
        let member: Jid = "12025550102:0@s.whatsapp.net".parse().unwrap();
        client
            .set_sender_key_status_for_devices(&group_id, &[member], true, false)
            .await
            .unwrap();
        let pn_key = SenderKeyName::from_parts(&group_id, pn.to_protocol_address().as_str());
        let lid_key = SenderKeyName::from_parts(&group_id, lid.to_protocol_address().as_str());
        client
            .signal_cache
            .put_sender_key(&lid_key, SenderKeyRecord::new_empty())
            .await;
        client
            .signal_cache
            .put_sender_key(&pn_key, SenderKeyRecord::new_empty())
            .await;
        let lock = client.signal_cache.sender_key_lock(&lid_key).await;
        let guard = lock.lock().await;
        let baseline = Arc::strong_count(&lock);
        let task = tokio::spawn({
            let client = client.clone();
            let group = group.clone();
            async move {
                let shutdown = client.connection_shutdown_signal();
                let scope = super::super::NotificationScope::new(
                    client.connection_generation.load(Ordering::Acquire),
                    &shutdown,
                );
                client
                    .force_rotate_own_sender_key_scoped(&group, Some(scope))
                    .await;
            }
        });
        crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
        client.notify_connection_shutdown();
        drop(guard);
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
        let backend = client.persistence_manager.backend();
        assert!(
            client
                .signal_cache
                .get_sender_key(&lid_key, &*backend)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            client
                .signal_cache
                .get_sender_key(&pn_key, &*backend)
                .await
                .unwrap()
                .is_none(),
            "retirement must not leave a surviving PN sender key"
        );
        let rows = client
            .persistence_manager
            .get_sender_key_devices(&group_id)
            .await
            .unwrap();
        assert!(
            rows.iter().all(|(_, has_key)| !has_key),
            "completed deletion requires fresh SKDM even after retirement"
        );
    }
}
