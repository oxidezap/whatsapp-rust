//! Decrypt-failure handling, retry receipts and undecryptable events.

use super::*;
use wacore::stanza::wire_tags::StanzaTag;

/// Outcome of the atomic retry-count reservation in
/// [`Client::reserve_retry_count`].
enum RetryCountReservation {
    /// The count was charged and is the value to encode in the receipt.
    Charged(u8),
    /// The stored count had already reached the cap.
    LimitReached,
    /// A precomputed local prerequisite failure covers the would-be next
    /// count, so nothing was charged. Carries that count and the cause.
    BlockedByIdentity {
        next_count: u8,
        error: wacore::send::DeviceIdentityError,
    },
}

/// A missing local device identity prerequisite, precomputed without
/// serializing an identity that is present. The flag fields are the key
/// inclusion inputs for the actual reserved count, tested inside the atomic
/// reservation.
struct IdentityBlock {
    error: wacore::send::DeviceIdentityError,
    force_include_keys: bool,
    hosted: bool,
}

/// The identity failure preparation would hit for this role and account
/// presence, mirroring `needs_device_identity_for_role` without building
/// the identity bytes.
fn identity_preflight_error(
    role: wacore::send::SenderIdentityRole,
    account_present: bool,
) -> Option<wacore::send::DeviceIdentityError> {
    if let Err(error) = role.validate() {
        return Some(error);
    }
    match role {
        wacore::send::SenderIdentityRole::Companion if !account_present => {
            Some(wacore::send::DeviceIdentityError::MissingAccount)
        }
        _ => None,
    }
}

impl Client {
    /// Request retransmission of an inbound message stanza.
    ///
    /// The stanza is parsed once into the canonical message metadata model.
    /// This operation sends only the retry receipt; transport acknowledgement
    /// remains the caller's responsibility.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.recv.request_retry", level = "debug", skip_all, err(Debug))
    )]
    pub async fn request_message_retry(
        self: &Arc<Self>,
        stanza: &NodeRef<'_>,
        options: crate::features::RetryRequestOptions,
    ) -> Result<crate::features::RetryRequestOutcome, crate::features::RetryRequestError> {
        if stanza.tag.as_ref() != StanzaTag::Message.as_str() {
            return Err(crate::features::RetryRequestError::UnsupportedStanzaClass);
        }
        if stanza.get_attr("id").is_none() {
            return Err(crate::features::RetryRequestError::MissingAttribute("id"));
        }
        if stanza.get_attr("from").is_none() {
            return Err(crate::features::RetryRequestError::MissingAttribute("from"));
        }
        if !self.is_socket_connected() {
            return Err(crate::client::ClientError::NotConnected.into());
        }

        let device = self.persistence_manager.get_device_snapshot();
        let own_pn = device
            .pn
            .as_ref()
            .ok_or(crate::features::RetryRequestError::MissingLocalIdentity)?;
        let info = wacore::messages::parse_message_info(stanza, own_pn, device.lid.as_ref())
            .map_err(crate::features::RetryRequestError::InvalidStanza)?;
        let max_sender_retry_count = message_enc_nodes_for_device(stanza, Some(own_pn))
            .map(sender_retry_count)
            .max()
            .unwrap_or(0);
        let info = Arc::new(info);
        drop(device);

        self.request_retry_for_info(
            &info,
            options,
            (max_sender_retry_count > 0).then_some(max_sender_retry_count),
            false,
            #[cfg(feature = "metrics")]
            None,
        )
        .await
    }

    /// Report that one `<enc>` of a stanza produced no plaintext.
    ///
    /// Pure observation: it neither decides nor reflects what the receive path
    /// does next (retry receipt, nack, ack, or nothing). Every branch that
    /// abandons an `<enc>` **this client was going to decrypt** calls this
    /// exactly once for it, so a consumer holding the lease can pair each
    /// [`Event::DecryptedPayload`] with the failure of every sibling that
    /// produced none.
    ///
    /// Two kinds of `<enc>` are outside that pairing on purpose. A duplicate
    /// was decrypted on an earlier delivery, so neither event fires. And an
    /// `<enc>` claimed by a registered `EncHandler` is not this client's to
    /// decrypt at all: the consumer that registered the handler already sees
    /// its own `Err` directly, the handler runs in a detached task, and
    /// reporting from there would break the one ordering this event does
    /// promise — that a stanza's events all come from its receive task.
    ///
    /// Deliberately *not* deduplicated: `UndecryptableMessage` is single-flight
    /// per [`SenderMessageId`] because a UI must not show two placeholders for one
    /// message, and that is exactly what makes it silent on the second delivery
    /// of a stanza that keeps failing. This one reports each delivery.
    ///
    /// [`SenderMessageId`]: wacore::types::message::SenderMessageId
    pub(crate) fn report_enc_decrypt_failure(
        &self,
        info: &Arc<MessageInfo>,
        enc_index: usize,
        enc_type: &'static str,
        reason: EncDecryptFailureReason,
    ) {
        if self.inbound_journal_enabled() {
            self.inbound_commit_batch.live_retention.fail_receipt(info);
        }
        if !self.enc_decrypt_failed_forwarding_enabled() {
            return;
        }
        self.dispatch_enc_decrypt_failure(
            info,
            enc_index,
            Some(std::borrow::Cow::Borrowed(enc_type)),
            reason,
            None,
        );
    }

    /// [`Self::report_enc_decrypt_failure`] with the payload at hand, so that an
    /// `skmsg` names the chain it was encrypted under. The header is parsed only
    /// past the forwarding gate.
    pub(crate) fn report_payload_decrypt_failure(
        &self,
        info: &Arc<MessageInfo>,
        payload: &EncPayload,
        reason: EncDecryptFailureReason,
        fails_receipt: bool,
    ) {
        if fails_receipt && self.inbound_journal_enabled() {
            self.inbound_commit_batch.live_retention.fail_receipt(info);
        }
        if !self.enc_decrypt_failed_forwarding_enabled() {
            return;
        }
        let sender_key = if payload.enc_type == EncType::SenderKey {
            crate::types::events::SenderKeyPosition::from_skmsg(payload.ciphertext.clone())
        } else {
            None
        };
        self.dispatch_enc_decrypt_failure(
            info,
            payload.enc_index,
            Some(std::borrow::Cow::Borrowed(payload.enc_type.as_wire_str())),
            reason,
            sender_key,
        );
    }

    /// Report without failing the shared receipt scope: classification has no
    /// scope yet, and terminal expired slots must not block durable siblings.
    /// The wire type may be unknown or absent. Copy only past the forwarding
    /// gate, so an unheld lease still costs one atomic load.
    pub(crate) fn report_raw_enc_decrypt_failure(
        &self,
        info: &Arc<MessageInfo>,
        enc_index: usize,
        enc_type: Option<&str>,
        reason: EncDecryptFailureReason,
    ) {
        if !self.enc_decrypt_failed_forwarding_enabled() {
            return;
        }
        self.dispatch_enc_decrypt_failure(
            info,
            enc_index,
            enc_type.map(|enc_type| std::borrow::Cow::Owned(enc_type.to_owned())),
            reason,
            None,
        );
    }

    fn dispatch_enc_decrypt_failure(
        &self,
        info: &Arc<MessageInfo>,
        enc_index: usize,
        enc_type: Option<std::borrow::Cow<'static, str>>,
        reason: EncDecryptFailureReason,
        sender_key: Option<crate::types::events::SenderKeyPosition>,
    ) {
        self.core.event_bus.dispatch(Event::EncDecryptFailed(
            crate::types::events::EncDecryptFailed::builder()
                .info(Arc::clone(info))
                .enc_index(enc_index)
                .maybe_enc_type(enc_type)
                .reason(reason)
                .maybe_sender_key(sender_key)
                .build(),
        ));
    }

    /// Dispatch an `UndecryptableMessage` event at most once per
    /// [`SenderMessageId`] via the single-flight `get_with` semantic on
    /// `undecryptable_dispatched`.
    /// The atomic arm avoids the get-then-insert race where two concurrent
    /// callers would both dispatch. Mirrors WA Web's DB-level placeholder
    /// uniqueness in `WAWebMessageProcessPlaceholder`.
    ///
    /// [`SenderMessageId`]: wacore::types::message::SenderMessageId
    ///
    /// Returns `true` if this call dispatched the event, `false` if a
    /// previous call already did.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.undecryptable", level = "debug", skip_all, fields(chat = %info.source.chat.observe(), msg_id = %info.id)))]
    pub(crate) async fn dispatch_undecryptable_event(
        &self,
        info: Arc<MessageInfo>,
        is_unavailable: bool,
        unavailable_type: crate::types::events::UnavailableType,
        decrypt_fail_mode: crate::types::events::DecryptFailMode,
    ) -> bool {
        // Keyed by sender as well as id: an id is the sending client's to
        // choose, and one that two participants happen to share names two
        // messages, not one. See `SenderMessageId`.
        // Keyed on the wire spelling, deliberately unresolved.
        //
        // Resolving the sender to its encryption namespace looks like the
        // careful thing to do, and it is a trap: the resolution depends on a
        // LID mapping that is learned at runtime, so the key moves when the
        // mapping appears. Chasing that with a second alias key spawns a
        // problem per direction it can move — the chat migrates too in a 1:1,
        // hosted namespaces are outside `swap_pn_lid_namespace`, two keys
        // cannot be claimed under one atomic reservation, and every entry
        // costs two slots of a bounded cache.
        //
        // So this key does not move at all, at a cost stated plainly: a
        // redelivery that switches namespace mid-flight dispatches a second
        // `UndecryptableMessage` for one message. That is the lesser harm.
        // A duplicate placeholder is visible and recoverable; the alternative
        // this replaced — one sender's message swallowing another's because
        // they share an id — loses a message with nothing to say so.
        let dedup_key = wacore::types::message::SenderMessageId::new(
            info.source.chat.clone(),
            info.id.clone(),
            info.source.sender.clone(),
        );

        // The init future only runs for the winning caller. Others receive
        // the cached `()` and leave the flag as false.
        let fresh = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fresh_clone = fresh.clone();
        self.undecryptable_dispatched
            .get_with(dedup_key, async move {
                fresh_clone.store(true, Ordering::Release);
            })
            .await;
        let was_fresh = fresh.load(Ordering::Acquire);
        if was_fresh {
            wacore::telemetry::recv("undecryptable");
            self.core.event_bus.dispatch(Event::UndecryptableMessage(
                crate::types::events::UndecryptableMessage::builder()
                    .info(info)
                    .is_unavailable(is_unavailable)
                    .unavailable_type(unavailable_type)
                    .decrypt_fail_mode(decrypt_fail_mode)
                    .build(),
            ));
        } else {
            log::debug!(
                "[msg:{}] UndecryptableMessage already dispatched for this id; skipping duplicate event",
                info.id,
            );
        }
        was_fresh
    }

    /// Dispatch an undecryptable event and schedule outcome-dependent recovery.
    ///
    /// The retry receipt and any ACK share one `outbound_flush` task.
    /// A sent status retry owns the response;
    /// deliberately stopped retries need a terminal ACK. Other messages order
    /// the retry before their ACK within this same flush scope.
    ///
    /// Returns `true` to be assigned to `dispatched_undecryptable` flag.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.decrypt_failure", level = "debug", skip_all, fields(chat = %info.source.chat.observe(), sender = %info.source.sender.observe(), msg_id = %info.id, reason = ?reason)))]
    pub(crate) async fn handle_decrypt_failure(
        self: &Arc<Self>,
        info: &Arc<MessageInfo>,
        reason: RetryReason,
        decrypt_fail_mode: crate::types::events::DecryptFailMode,
        ack_recipient: Option<&Jid>,
        #[cfg(feature = "metrics")] diag_badmac_ctx: Option<crate::diag::BadMacContext>,
    ) -> bool {
        self.dispatch_undecryptable_event(
            Arc::clone(info),
            false,
            crate::types::events::UnavailableType::Unknown,
            decrypt_fail_mode,
        )
        .await;
        let client = Arc::clone(self);
        let info = Arc::clone(info);
        let ack_recipient = ack_recipient.cloned();
        self.outbound_flush.spawn(&*self.runtime, async move {
            // A self-fanout is our own message; retrying it to ourselves is
            // futile and the server's offline queue ignores a bare transport
            // ack, so it would replay forever. Clear it with the sender receipt
            // instead (same stanza the success/duplicate paths now emit). Mirror
            // ack_received_message: a bot-authored message in a non-bot chat
            // takes the bot-invoke-response bare ack (the retry path below), not
            // the sender receipt. Gate on the same eligibility as the ack path.
            if info.source.is_self_fanout()
                && !info.source.is_bot_authored_non_bot_chat()
                && Self::should_send_delivery_receipt(&info)
            {
                #[cfg(feature = "metrics")]
                client.diag_retry_outcome(
                    diag_badmac_ctx,
                    wacore::telemetry::DiagBadMacRetryOutcome::Suppressed,
                );
                client.send_delivery_receipt(&info).await;
                return;
            }
            // Failed sends stay queued. A sent status retry owns the response;
            // deliberately stopped retries still need a terminal ACK.
            let outcome = client
                .run_retry_receipt_outcome(
                    &info,
                    reason,
                    decrypt_fail_mode,
                    #[cfg(feature = "metrics")]
                    diag_badmac_ctx,
                )
                .await;
            if outcome.is_some()
                && (!(info.is_status_stanza || info.source.chat.is_status_broadcast())
                    || !matches!(
                        outcome,
                        Some(crate::features::RetryRequestOutcome::Sent { .. })
                    ))
            {
                client
                    .send_transport_ack(&info, ack_recipient.as_ref())
                    .await;
            }
        });
        true
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.plaintext_failure", level = "debug", skip_all, fields(chat = %info.source.chat.observe(), msg_id = %info.id)))]
    pub(crate) async fn handle_plaintext_failure(
        self: &Arc<Self>,
        info: &Arc<MessageInfo>,
        decrypt_fail_mode: crate::types::events::DecryptFailMode,
    ) -> bool {
        let dispatched = self
            .dispatch_undecryptable_event(
                Arc::clone(info),
                false,
                crate::types::events::UnavailableType::Unknown,
                decrypt_fail_mode,
            )
            .await;
        self.spawn_nack(info, NackReason::InvalidProtobuf, None);
        dispatched
    }

    /// Increments the retry count for a message and returns the new count.
    /// Returns `None` if max retries have been reached.
    ///
    #[cfg(any(test, feature = "bench-harness"))]
    pub(crate) async fn increment_retry_count(
        &self,
        cache_key: &str,
        reason: RetryReason,
    ) -> Option<u8> {
        match self.reserve_retry_count(cache_key, reason, None).await {
            RetryCountReservation::Charged(count) => Some(count),
            RetryCountReservation::LimitReached
            | RetryCountReservation::BlockedByIdentity { .. } => None,
        }
    }

    /// Atomically charge the next retry count unless a precomputed local
    /// prerequisite failure applies to the actual next count. The cap check
    /// runs first, so a capped entry still reports `LimitReached` rather
    /// than a preparation block. A block leaves the entry unchanged.
    async fn reserve_retry_count(
        &self,
        cache_key: &str,
        reason: RetryReason,
        preflight: Option<IdentityBlock>,
    ) -> RetryCountReservation {
        self.message_retry_counts
            .upsert_with_by_ref(cache_key, |current| {
                let current_count = current.map(|(count, _)| *count).unwrap_or(0);
                if current_count >= MAX_DECRYPT_RETRIES {
                    return (None, RetryCountReservation::LimitReached);
                }
                let next = current_count + 1;
                if let Some(block) = preflight
                    && wacore::protocol::retry::should_include_keys_with_policy(
                        next,
                        block.force_include_keys,
                        block.hosted,
                    )
                {
                    return (
                        None,
                        RetryCountReservation::BlockedByIdentity {
                            next_count: next,
                            error: block.error,
                        },
                    );
                }
                (
                    Some((next, Some(reason))),
                    RetryCountReservation::Charged(next),
                )
            })
            .await
    }

    /// Raise the local retry count to a sender-echoed count without allowing a
    /// concurrent local increment to be overwritten.
    pub(crate) async fn preseed_retry_count(&self, cache_key: &str, sender_count: u8) {
        self.message_retry_counts
            .upsert_with_by_ref(cache_key, |current| match current {
                Some((count, _)) if *count >= sender_count => (None, ()),
                Some((_, reason)) => (Some((sender_count, *reason)), ()),
                None => (Some((sender_count, None)), ()),
            })
            .await;
    }

    /// Generate consistent cache key for retry logic.
    pub(crate) async fn make_retry_cache_key(
        &self,
        chat: &Jid,
        msg_id: &str,
        sender: &Jid,
    ) -> String {
        // Two independent LID/PN resolves for different JIDs — run concurrently.
        let (chat, sender) = futures::join!(
            self.resolve_encryption_jid(chat),
            self.resolve_encryption_jid(sender),
        );
        // +40 covers @server suffixes, :device, separators for two JIDs
        let mut key =
            String::with_capacity(chat.user.len() + msg_id.len() + sender.user.len() + 40);
        chat.push_to(&mut key);
        key.push(':');
        key.push_str(msg_id);
        key.push(':');
        sender.push_to(&mut key);
        key
    }

    /// Spawns a task that sends a retry receipt for a failed decryption.
    ///
    /// This is used when sessions are not found or invalid to request the sender to resend
    /// the message with a PreKeySignalMessage to re-establish the session.
    ///
    /// # Retry Count Tracking
    ///
    /// This method tracks retry counts per message (keyed by `{chat}:{msg_id}:{sender}`)
    /// and stops sending retry receipts after `MAX_DECRYPT_RETRIES` (5) attempts to prevent
    /// infinite retry loops. This matches WhatsApp Web's behavior.
    ///
    /// # PDO Backup
    ///
    /// A PDO (Peer Data Operation) request is spawned only on the FIRST retry attempt.
    /// This asks our primary phone to share the already-decrypted message content.
    /// PDO is NOT spawned on subsequent retries to avoid duplicate requests.
    ///
    /// When max retries is reached, a PDO request is attempted as a last resort;
    /// the `pdo_requested` memo makes it a no-op if one already went out for
    /// this message, so capped redeliveries cannot re-ask the phone.
    ///
    /// # Arguments
    /// * `info` - The message info for the failed message
    /// * `reason` - The retry reason code (matches WhatsApp Web's RetryReason enum)
    #[cfg(test)]
    pub(crate) fn spawn_retry_receipt(
        self: &Arc<Self>,
        info: &Arc<MessageInfo>,
        reason: RetryReason,
    ) {
        let client = Arc::clone(self);
        let info = Arc::clone(info);
        self.outbound_flush.spawn(&*self.runtime, async move {
            client
                .run_retry_receipt(&info, reason, crate::types::events::DecryptFailMode::Show)
                .await;
        });
    }

    /// Increment the retry count and send the retry receipt (or, at the cap, a
    /// last-resort PDO). This is the shared operation used by explicit requests
    /// and the automatic decrypt-failure pipeline.
    async fn request_retry_for_info(
        self: &Arc<Self>,
        info: &Arc<MessageInfo>,
        options: crate::features::RetryRequestOptions,
        sender_retry_count: Option<u8>,
        automatic: bool,
        #[cfg(feature = "metrics")] diag_badmac_ctx: Option<crate::diag::BadMacContext>,
    ) -> Result<crate::features::RetryRequestOutcome, crate::features::RetryRequestError> {
        let reason = options.reason();
        let cache_key = self
            .make_retry_cache_key(&info.source.chat, &info.id, &info.source.sender)
            .await;

        // A missing socket certainly prevents submission, so do not charge
        // for it. The explicit API already refuses while disconnected; the
        // automatic path gets the same boundary here.
        if !self.is_socket_connected() || self.get_noise_socket().is_err() {
            #[cfg(feature = "metrics")]
            self.diag_retry_outcome(
                diag_badmac_ctx,
                wacore::telemetry::DiagBadMacRetryOutcome::NotConnected,
            );
            return Err(crate::client::ClientError::NotConnected.into());
        }

        if let Some(sender_retry_count) = sender_retry_count {
            self.preseed_retry_count(&cache_key, sender_retry_count)
                .await;
        }

        // Precompute only whether the device identity prerequisite for a
        // key-carrying receipt is missing, without serializing an identity
        // that is present. Skipped where a deliberate suppression decides
        // the outcome, so those paths keep their charged semantics. A
        // configured admission policy skips it too, even when the policy
        // would allow the retry, so configured-policy attempts keep their
        // existing callback and charging semantics exactly.
        let skip_identity_preflight = crate::retry::retry_receipt_always_suppressed(info)
            || (automatic && !info.source.is_from_me && self.decrypt_failure_admission.is_some());
        let identity_block = if skip_identity_preflight {
            None
        } else {
            let snapshot = self.persistence_manager.get_device_snapshot();
            identity_preflight_error(self.sending_identity_role(), snapshot.account.is_some()).map(
                |error| {
                    let receipt_to = if info.source.is_group {
                        &info.source.chat
                    } else {
                        &info.source.sender
                    };
                    IdentityBlock {
                        error,
                        force_include_keys: options.force_include_keys(),
                        hosted: receipt_to.is_hosted(),
                    }
                },
            )
        };

        let retry_count = match self
            .reserve_retry_count(&cache_key, reason, identity_block)
            .await
        {
            RetryCountReservation::Charged(count) => count,
            RetryCountReservation::LimitReached => {
                #[cfg(feature = "metrics")]
                self.diag_retry_outcome(
                    diag_badmac_ctx,
                    wacore::telemetry::DiagBadMacRetryOutcome::LimitReached,
                );
                log::debug!(
                    "Max retries ({}) reached for message {} from {} [{:?}]. Requesting PDO fallback.",
                    MAX_DECRYPT_RETRIES,
                    info.id,
                    info.source.sender.observe(),
                    reason
                );
                self.run_pdo_request(info).await;
                return Ok(crate::features::RetryRequestOutcome::LimitReached);
            }
            RetryCountReservation::BlockedByIdentity { next_count, error } => {
                #[cfg(feature = "metrics")]
                self.diag_retry_outcome(
                    diag_badmac_ctx,
                    wacore::telemetry::DiagBadMacRetryOutcome::BlockedIdentity,
                );
                if next_count == 1 {
                    self.run_pdo_request(info).await;
                }
                return Err(crate::features::RetryRequestError::DeviceIdentity(error));
            }
        };

        if retry_count > HIGH_RETRY_COUNT_THRESHOLD {
            log::warn!(
                "High retry count ({}) for message {} in chat {} from {} [{:?}]",
                retry_count,
                info.id,
                info.source.chat.observe(),
                info.source.sender.observe(),
                reason
            );
        }

        // Opt-in volume bound on automatic retries: the per-message cap above
        // does not bound a broken sender's aggregate. Gated after the cap so
        // capped redeliveries never spend admission budget; a refusal returns
        // Ok so the caller still acks and the server stops redelivering.
        if automatic
            && !info.source.is_from_me
            && !crate::retry::retry_receipt_always_suppressed(info)
            && let Some(policy) = self.decrypt_failure_admission.as_ref()
            && policy.decide(&crate::DecryptFailureContext {
                chat: &info.source.chat,
                sender: &info.source.sender,
                retry_count,
            }) == crate::DecryptFailureDecision::AcknowledgeWithoutRetry
        {
            debug!(
                "[msg:{}] retry receipt to {} in {} dropped by DecryptFailureAdmission policy",
                info.id,
                info.source.sender.observe(),
                info.source.chat.observe()
            );
            #[cfg(feature = "metrics")]
            self.diag_retry_outcome(
                diag_badmac_ctx,
                wacore::telemetry::DiagBadMacRetryOutcome::Suppressed,
            );
            if retry_count == 1 {
                self.run_pdo_request(info).await;
            }
            return Ok(crate::features::RetryRequestOutcome::Suppressed { retry_count });
        }

        let send_result = self
            .send_retry_receipt(
                info,
                retry_count,
                reason,
                options.force_include_keys(),
                options.decrypt_fail_mode(),
            )
            .await;

        // Count the actual sent result before the PDO wait below, so a slow
        // PDO cannot hide or delay a receipt that already went out. The
        // keys flag is the one from the stanza that was actually built and
        // sent in `send_retry_receipt`, not the intended one.
        #[cfg(feature = "metrics")]
        self.diag_retry_outcome(
            diag_badmac_ctx,
            match &send_result {
                Ok(crate::retry::RetryReceiptSendOutcome::Sent {
                    included_keys: true,
                }) => wacore::telemetry::DiagBadMacRetryOutcome::SentKeys,
                Ok(crate::retry::RetryReceiptSendOutcome::Sent {
                    included_keys: false,
                }) => wacore::telemetry::DiagBadMacRetryOutcome::SentNoKeys,
                Ok(crate::retry::RetryReceiptSendOutcome::Suppressed) => {
                    wacore::telemetry::DiagBadMacRetryOutcome::Suppressed
                }
                Err(_) => wacore::telemetry::DiagBadMacRetryOutcome::SendError,
            },
        );

        // PDO is an independent first-attempt recovery path. Preserve it even
        // when building or sending the retry receipt fails; the caller still
        // receives that failure and the automatic pipeline still withholds its
        // transport acknowledgement.
        if retry_count == 1 {
            self.run_pdo_request(info).await;
        }

        let send_outcome = send_result?;

        let outcome = match send_outcome {
            crate::retry::RetryReceiptSendOutcome::Sent { included_keys } => {
                wacore::telemetry::retry_receipt(reason.as_str());
                if retry_count >= MAX_DECRYPT_RETRIES {
                    wacore::telemetry::high_retry(reason.as_str());
                }
                debug!(
                    "Sent retry receipt #{} for message {} in chat {} from {} [{:?}]",
                    retry_count,
                    info.id,
                    info.source.chat.observe(),
                    info.source.sender.observe(),
                    reason
                );
                crate::features::RetryRequestOutcome::Sent {
                    retry_count,
                    included_keys,
                }
            }
            crate::retry::RetryReceiptSendOutcome::Suppressed => {
                crate::features::RetryRequestOutcome::Suppressed { retry_count }
            }
        };

        Ok(outcome)
    }

    /// Awaitable automatic wrapper so retry can be ordered before transport ack.
    ///
    /// Returns whether the caller should send the ack: `false` when we intended
    /// to retry but the send failed (so the stanza stays queued for another try),
    /// `true` when the resend went out or we deliberately gave up at the cap.
    #[cfg(test)]
    pub(crate) async fn run_retry_receipt(
        self: &Arc<Self>,
        info: &Arc<MessageInfo>,
        reason: RetryReason,
        decrypt_fail_mode: crate::types::events::DecryptFailMode,
    ) -> bool {
        self.run_retry_receipt_outcome(
            info,
            reason,
            decrypt_fail_mode,
            #[cfg(feature = "metrics")]
            None,
        )
        .await
        .is_some()
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.retry_receipt", level = "debug", skip_all, fields(chat = %info.source.chat.observe(), sender = %info.source.sender.observe(), msg_id = %info.id, reason = ?reason)))]
    pub(super) async fn run_retry_receipt_outcome(
        self: &Arc<Self>,
        info: &Arc<MessageInfo>,
        reason: RetryReason,
        decrypt_fail_mode: crate::types::events::DecryptFailMode,
        #[cfg(feature = "metrics")] diag_badmac_ctx: Option<crate::diag::BadMacContext>,
    ) -> Option<crate::features::RetryRequestOutcome> {
        match self
            .request_retry_for_info(
                info,
                crate::features::RetryRequestOptions::new()
                    .with_reason(reason)
                    .with_decrypt_fail_mode(decrypt_fail_mode),
                None,
                true,
                #[cfg(feature = "metrics")]
                diag_badmac_ctx,
            )
            .await
        {
            Ok(outcome) => Some(outcome),
            Err(error) => {
                log::error!(
                    "Failed to send retry receipt for message {} [{:?}]: {error:?}",
                    info.id,
                    reason
                );
                None
            }
        }
    }
}
