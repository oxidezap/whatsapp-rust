//! Post-decrypt dispatch: event emission, acks and delivery receipts.

use super::*;

#[inline]
fn delivery_receipt_burst_warning(
    result: &crate::socket::error::EncryptSendResult,
) -> Option<&crate::socket::error::EncryptSendError> {
    match result {
        Err(error) if !error.is_transport_unavailable() => Some(error),
        Ok(()) | Err(_) => None,
    }
}

/// The other PN/LID spelling of `user` this stanza authenticated: the
/// sender's alternate when `user` is the sender in either family, or our
/// own other identity. Anything else has no authenticated alias here.
fn alternate_spelling(info: &MessageInfo, own: [Option<&Jid>; 2], user: &Jid) -> Option<Jid> {
    let sender = &info.source.sender;
    let stanza = if sender.to_non_ad() == user.to_non_ad() {
        info.source.sender_alt.clone()
    } else if info
        .source
        .sender_alt
        .as_ref()
        .is_some_and(|alt| alt.to_non_ad() == user.to_non_ad())
    {
        Some(sender.clone())
    } else {
        None
    };
    stanza
        .filter(|alt| alt.to_non_ad() != user.to_non_ad())
        .or_else(|| {
            // A group stanza can name our own account as sender without
            // carrying sender_alt; the own PN/LID pair is then the only
            // authenticated alias, and skipping it reads a parent
            // retained under the other spelling as unknown.
            if !own
                .into_iter()
                .flatten()
                .any(|own| own.to_non_ad() == user.to_non_ad())
            {
                return None;
            }
            own.into_iter()
                .flatten()
                .find(|own| own.to_non_ad() != user.to_non_ad())
                .cloned()
        })
}

impl Client {
    fn with_message_dispatch(
        &self,
        info: &Arc<MessageInfo>,
        pdo: bool,
        mut update: impl FnMut(&mut DispatchClaim) -> bool,
    ) -> bool {
        self.with_message_dispatch_inner(info, pdo, &mut update)
    }

    #[inline(never)]
    fn with_message_dispatch_inner(
        &self,
        info: &Arc<MessageInfo>,
        pdo: bool,
        update: &mut dyn FnMut(&mut DispatchClaim) -> bool,
    ) -> bool {
        let key = Self::dispatch_key(info);
        self.dispatched_messages
            .with(|cache| Self::update_dispatch_claim(cache, key, info, pdo, update))
    }

    // All callers return a claim decision. Erase only their stack callback,
    // sharing the locked lookup without allocating or extending the guard.
    #[inline(never)]
    fn update_dispatch_claim(
        cache: &mut crate::portable_cache::SyncTtlGuard<'_, DispatchKey, DispatchClaim>,
        key: DispatchKey,
        info: &Arc<MessageInfo>,
        pdo: bool,
        update: &mut dyn FnMut(&mut DispatchClaim) -> bool,
    ) -> bool {
        let empty = match cache.get(&key) {
            Some(claim) => {
                claim.prune();
                if !claim.payloads.is_empty() {
                    if !pdo && claim.alias.is_none() {
                        claim.alias = Self::dispatch_alias(info);
                    }
                    return update(claim);
                }
                true
            }
            None => false,
        };
        if empty {
            cache.remove(&key);
        }
        let mut alias = None;
        let recovery_key = if pdo {
            // Only PDO misses scan. A claim's alias is the identity its
            // message carries under the alternate spelling, so naming this
            // recovery is the whole match. Two claims naming it are
            // ambiguous, so neither may suppress the recovered event.
            cache.find_unique_key(|_, claim| claim.has_deliveries() && claim.alias == Some(key))
        } else {
            alias = Self::dispatch_alias(info);
            alias.and_then(|alternate| {
                let claim = cache.get(&alternate)?;
                claim.prune();
                if !claim.has_recovery() || claim.alias.is_some_and(|bound| bound != key) {
                    return None;
                }
                // Bind only the direct evidence in this stanza. A later
                // conflicting primary cannot reuse the PDO claim.
                claim.alias.get_or_insert(key);
                Some(alternate)
            })
        };
        if let Some(claim) = recovery_key.as_ref().and_then(|key| cache.get(key)) {
            claim.prune();
            return update(claim);
        }
        let mut claim = DispatchClaim {
            alias: alias.or_else(|| Self::dispatch_alias(info)),
            ..Default::default()
        };
        let result = update(&mut claim);
        if !claim.payloads.is_empty() {
            cache.insert_absent(key, claim);
        }
        result
    }

    pub(crate) fn complete_dispatch_publication<'a>(
        &self,
        publication: PublicationGuard,
        messages: impl IntoIterator<Item = &'a Arc<MessageInfo>>,
        pdo: bool,
    ) {
        let tracked = publication.owner.is_some();
        publication.complete();
        if tracked && self.dispatch_gate_enabled() {
            self.dispatched_messages.with_metadata(|cache| {
                for info in messages {
                    let key = Self::dispatch_key(info);
                    if let Some(claim) = cache.get_mut(&key) {
                        claim.prune();
                    } else if pdo {
                        cache.for_each_mut(|_, claim| {
                            if claim.alias == Some(key) {
                                claim.prune();
                            }
                        });
                    } else if let Some(alias) = Self::dispatch_alias(info)
                        && let Some(claim) = cache.get_mut(&alias)
                    {
                        claim.prune();
                    }
                }
            });
        }
    }

    pub(crate) fn admit_message_dispatch(
        &self,
        info: &Arc<MessageInfo>,
        pdo: bool,
        fingerprint: Option<DispatchFingerprint>,
        hook_committed: bool,
        publication: &mut PublicationGuard,
    ) -> bool {
        self.admit_producer_dispatch(info, pdo, fingerprint, hook_committed, None, publication)
    }

    pub(crate) fn admit_producer_dispatch(
        &self,
        info: &Arc<MessageInfo>,
        pdo: bool,
        fingerprint: Option<DispatchFingerprint>,
        hook_committed: bool,
        producer: Option<DispatchKey>,
        publication: &mut PublicationGuard,
    ) -> bool {
        let Some(fingerprint) = fingerprint else {
            return false;
        };
        self.with_message_dispatch(info, pdo, |claim| {
            claim.admit(fingerprint, pdo, hook_committed, producer, publication)
        })
    }

    pub(super) fn completed_hook_publication(
        &self,
        info: &Arc<MessageInfo>,
        fingerprint: &DispatchFingerprint,
    ) -> bool {
        self.with_message_dispatch(info, false, |claim| {
            claim.payloads.iter().any(|payload| {
                payload.fingerprint == *fingerprint
                    && payload.hook_committed
                    && payload.publication.state() == PUBLICATION_COMPLETE
            })
        })
    }

    pub(super) fn hook_publication_from_producer(
        &self,
        info: &Arc<MessageInfo>,
        origin: raw_pending::StanzaOrigin,
    ) -> bool {
        let producer = Some(DispatchKey::new(origin));
        self.with_message_dispatch(info, false, |claim| {
            claim.payloads.iter().any(|payload| {
                payload.producer == producer
                    && payload.hook_committed
                    && payload.publication.state() == PUBLICATION_COMPLETE
            })
        })
    }

    pub(crate) async fn probe_message_dispatch(
        self: &Arc<Self>,
        info: &Arc<MessageInfo>,
        message: &wa::Message,
        producer: Option<DispatchKey>,
    ) -> ProbeOutcome {
        if !self.dispatch_gate_enabled()
            || !self.with_message_dispatch(info, false, |claim| claim.has_deliveries())
        {
            return ProbeOutcome::Proceed { decrypted: None };
        }
        // A message we cannot materialize compares as its envelope; dispatch
        // retries the lookup after capturing, so an undecryptable probe must
        // not suppress.
        let decrypted = if crate::features::message_edit::carries_secret_encrypted(message) {
            match self
                .materialize_secret_encrypted_message(message, info)
                .await
            {
                Some(inner) => Some(inner),
                None => return ProbeOutcome::Proceed { decrypted: None },
            }
        } else {
            None
        };
        let candidate = decrypted.as_ref().map_or(message, |inner| inner);
        let fingerprint = MessageDispatch::fingerprint(candidate);
        if self.with_message_dispatch(info, false, |claim| {
            let sibling = self.inbound_journal_enabled()
                && producer.is_some()
                && claim.payloads.iter().any(|payload| {
                    payload.fingerprint == fingerprint
                        && payload.producer == producer
                        && payload.state == MessageDispatch::Decrypted
                        && payload.publication.state() == PUBLICATION_COMPLETE
                });
            !sibling
                && claim.state(&fingerprint).is_some_and(|state| {
                    state != MessageDispatch::Recovered || !self.inbound_journal_enabled()
                })
        }) {
            ProbeOutcome::Suppress { decrypted }
        } else {
            ProbeOutcome::Proceed { decrypted }
        }
    }

    #[cfg(test)]
    pub(crate) async fn message_already_dispatched(&self, info: &Arc<MessageInfo>) -> bool {
        self.dispatched_messages
            .get(&Self::dispatch_key(info))
            .is_some_and(|claim| claim.has_deliveries())
    }

    /// Whether the dispatch-once gate is on. Capacity 0 is its documented off
    /// switch, and it has to turn off the batch collapse too, or the switch
    /// would restore the old behaviour for live traffic only.
    pub(crate) fn dispatch_gate_enabled(&self) -> bool {
        self.dispatched_messages.configured_capacity() != Some(0)
    }

    #[cfg(test)]
    pub(crate) async fn mark_message_dispatched(
        &self,
        info: &Arc<MessageInfo>,
        message: &wa::Message,
    ) {
        let mut publication = PublicationGuard::default();
        self.admit_message_dispatch(
            info,
            false,
            Some(MessageDispatch::fingerprint(message)),
            false,
            &mut publication,
        );
        self.complete_dispatch_publication(publication, [info], false);
    }

    /// The message's identity includes direction and, outside DMs, its author.
    ///
    /// Dropping the device matches WA Web, whose `MsgKey` for a group message
    /// takes `participant: asUserWidOrThrow(author)`, a device-less wid. It
    /// also has to: the server sends `skmsg` with a bare participant and
    /// `pkmsg` with a device-qualified one, so a resend bundling a rotated
    /// SKDM would otherwise be spelled differently from the delivery it
    /// repeats and slip past the gate.
    ///
    /// The PN/LID namespace stays as it arrived, deliberately unresolved, for
    /// the reasons [`Self::dispatch_undecryptable_event`] states at length.
    /// PDO alternate evidence is stored beside the claim, never folded into
    /// this primary key or followed through another claim.
    pub(crate) fn dispatch_key(info: &Arc<MessageInfo>) -> DispatchKey {
        let source = &info.source;
        let participant = Self::dispatch_participant(info);
        DispatchKey::new((&source.chat, &info.id, &participant, source.is_from_me))
    }

    /// The author an identity carries outside DMs, device dropped.
    fn dispatch_participant(info: &Arc<MessageInfo>) -> Option<Jid> {
        let chat = &info.source.chat;
        (chat.is_group() || chat.is_broadcast_list() || chat.is_status_broadcast())
            .then(|| info.source.sender.to_non_ad())
    }

    /// The identity this same message carries under the alternate PN/LID
    /// spelling, when the stanza spelled both out.
    ///
    /// Substituting the spelling here rather than retaining the alternate
    /// `Jid` is what lets every later comparison be one identity equality: the
    /// PDO scan asks whether a claim names the recovery it is holding, and the
    /// ordinary path asks whether the claim it found names this stanza. Both
    /// asked the same question of a `Jid` before, spelled out field by field.
    fn dispatch_alias(info: &Arc<MessageInfo>) -> Option<DispatchKey> {
        let source = &info.source;
        let participant = Self::dispatch_participant(info);
        let (primary, alternate) = if let Some(participant) = &participant {
            (participant, source.sender_alt.as_ref()?)
        } else if source.is_from_me {
            (&source.chat, source.recipient_alt.as_ref()?)
        } else {
            let alternate = source.sender_alt.as_ref()?;
            if source.sender.to_non_ad() != source.chat {
                return None;
            }
            (&source.chat, alternate)
        };
        if !(primary.server.is_pn_family() && alternate.server.is_lid_family()
            || primary.server.is_lid_family() && alternate.server.is_pn_family())
        {
            return None;
        }
        let alternate = alternate.to_non_ad();
        Some(if participant.is_some() {
            DispatchKey::new((&source.chat, &info.id, &Some(alternate), source.is_from_me))
        } else {
            DispatchKey::new((&alternate, &info.id, &None::<Jid>, source.is_from_me))
        })
    }

    /// Dispatches a successfully parsed message to the event bus and sends a delivery receipt.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.dispatch", level = "debug", skip_all, fields(chat = %info.source.chat.observe(), sender = %info.source.sender.observe(), msg_id = %info.id)))]
    pub(crate) async fn dispatch_parsed_message(
        self: &Arc<Self>,
        msg: wa::Message,
        info: &Arc<MessageInfo>,
        track_commit: bool,
    ) -> InboundCommitState {
        self.dispatch_shared_message_with_decrypted(Arc::new(msg), info, track_commit, None)
            .await
    }

    /// Ordinary messages do not need this state machine: resolving a secret
    /// envelope holds a decoded Message across storage/resolver awaits. Keep
    /// that state off the inline receive future, allocating only for envelopes
    /// and returning the final event handle rather than a large value.
    async fn materialize_secret_encrypted_message(
        self: &Arc<Self>,
        message: &wa::Message,
        info: &Arc<MessageInfo>,
    ) -> Option<Arc<wa::Message>> {
        if !crate::features::message_edit::carries_secret_encrypted(message) {
            return None;
        }
        Box::pin(async {
            self.maybe_decrypt_secret_encrypted_message(message, info)
                .await
                .map(Arc::new)
        })
        .await
    }

    /// Dispatch an already-shared plaintext, reusing any envelope the duplicate
    /// probe materialized instead of resolving the parent secret a second time.
    pub(crate) async fn dispatch_shared_message_with_decrypted(
        self: &Arc<Self>,
        msg: Arc<wa::Message>,
        info: &Arc<MessageInfo>,
        track_commit: bool,
        pre_decrypted: Option<Arc<wa::Message>>,
    ) -> InboundCommitState {
        self.dispatch_shared_message_with_carrier(
            msg,
            info,
            track_commit,
            pre_decrypted,
            None,
            (None, None),
        )
        .await
    }

    pub(super) async fn dispatch_shared_message_with_carrier(
        self: &Arc<Self>,
        msg: Arc<wa::Message>,
        info: &Arc<MessageInfo>,
        track_commit: bool,
        pre_decrypted: Option<Arc<wa::Message>>,
        carrier: Option<(Option<u32>, bytes::Bytes)>,
        (origin, receipt): (
            Option<raw_pending::DeliveryOrigin>,
            Option<Arc<live_retention::ReceiptScope>>,
        ),
    ) -> InboundCommitState {
        let Some(item) = self
            .prepare_shared_inbound_message(msg, info, pre_decrypted)
            .await
        else {
            self.drop_rejected_edit_revoke(info, origin, receipt.as_ref());
            return InboundCommitState::Durable;
        };
        // Newsletters were already transport-acked before the processing permit.
        if info.source.chat.is_newsletter() {
            self.core.event_bus.dispatch(Event::Messages(
                wacore::types::events::MessageBatch::builder()
                    .messages(Arc::from([item]))
                    .origin(wacore::types::events::BatchOrigin::Live)
                    .build(),
            ));
            return InboundCommitState::Durable;
        }
        self.commit_or_batch_pending(
            raw_pending::PendingDelivery {
                item,
                carrier,
                origin,
                retention: None,
                receipt,
                storage_sender: None,
                consumer_claimed: false,
                receipt_pending: false,
            },
            track_commit,
        )
        .await
    }

    /// Unauthorized legacy edit/revoke: dropped before dispatch, as WA
    /// Web drops it in its DB processors; nothing reaches the consumer.
    /// This is terminal protocol-only processing, so retire the staged
    /// raw slot exactly as the SKDM-only path does — bypassing the
    /// commit path must not leak bounded retention one rejected stanza
    /// at a time. The commit path also owns the stanza's ack, and the
    /// caller counts the Durable return as dispatched, so no
    /// protocol-only fallback will ask for one: request it here through
    /// the existing receipt scope, whose failed/withheld state still
    /// suppresses it when a sibling owns the stanza's response.
    /// Outlined cold: this tail must not grow the dispatch poll frame
    /// every receive lane carries.
    #[cold]
    #[inline(never)]
    pub(super) fn drop_rejected_edit_revoke(
        self: &Arc<Self>,
        info: &Arc<MessageInfo>,
        origin: Option<raw_pending::DeliveryOrigin>,
        receipt: Option<&Arc<live_retention::ReceiptScope>>,
    ) {
        if let Some(origin) = origin {
            self.finish_retained_raw(origin);
        }
        match receipt {
            Some(scope) if scope.defer() => {}
            Some(_) => self.ack_received_message_unscoped(info),
            None => self.ack_received_message(info),
        }
    }

    /// Prepare the consumer projection before entering the existing commit path.
    pub(crate) async fn prepare_shared_inbound_message(
        self: &Arc<Self>,
        msg: Arc<wa::Message>,
        info: &Arc<MessageInfo>,
        pre_decrypted: Option<Arc<wa::Message>>,
    ) -> Option<wacore::types::events::InboundMessage> {
        use wacore::proto_helpers::MessageExt;
        wacore::telemetry::recv("decrypted");
        self.stats.record_message_received();

        // Both ride on the `InboundMessage`, not the shared `MessageInfo`:
        // writing them into the `Arc` every `<enc>` of the stanza holds
        // deep-copied the whole info on every disappearing-chat message.
        let base = msg.get_base_message();
        let ephemeral_expiration = base.get_ephemeral_expiration();
        // The gate verdict for the undecrypted projection, from the base
        // just resolved: re-walking the wrappers after materialization
        // would tax every ordinary message for a rare candidate.
        let plain_needs_authorization = edit_revoke::needs_authorization_with_base(&msg, base);

        // Keep this ordered with dispatch; add-on messages can immediately
        // reference the secret from the stanza just processed.
        self.maybe_capture_inbound_msg_secret(&msg, info).await;
        let decrypted = match pre_decrypted {
            Some(inner) => Some(inner),
            None => self.materialize_secret_encrypted_message(&msg, info).await,
        };
        // A decrypted comment surfaces as its inner body Message, which has no
        // slot for the parent post key; carry the threading link beside it.
        let comment_target = if decrypted.is_some() {
            msg.enc_comment_message
                .as_option()
                .and_then(|c| c.target_message_key.as_option().cloned())
                .map(Box::new)
        } else {
            None
        };
        // Only a decrypted secret envelope pays for the own-identity
        // snapshot its inner-key check normalizes against.
        let secret_edit = match &decrypted {
            Some(inner) => {
                let device = self.persistence_manager.get_device_snapshot();
                edit_revoke::secret_edit_verdict(
                    &msg,
                    Some(inner),
                    info,
                    [device.pn.as_ref(), device.lid.as_ref()],
                )
            }
            None => edit_revoke::SecretEditVerdict::NotApplicable,
        };
        if matches!(secret_edit, edit_revoke::SecretEditVerdict::Divergent) {
            log::debug!(
                "[msg:{}] dropping secret edit whose inner key diverges from the authenticated target",
                info.id
            );
            return None;
        }
        let was_decrypted = decrypted.is_some();
        let dispatch_msg = decrypted.unwrap_or(msg);

        // A secret edit was authenticated by the parent secret and window-
        // checked while decrypting; a legacy edit/revoke is authorized
        // from the envelope here, before any consumer sees it. Only that
        // rare candidate pays for authorization: the gate is synchronous,
        // and the boxed future keeps the parent lookup and AB-prop state
        // out of every receive lane's frame. An undecrypted projection
        // reuses the gate verdict computed from its base above; only a
        // decrypted inner message needs its own walk.
        let edit_origin = if matches!(secret_edit, edit_revoke::SecretEditVerdict::Validated) {
            edit_revoke::established_origin(&dispatch_msg, true)
        } else if (was_decrypted && edit_revoke::needs_authorization(&dispatch_msg))
            || (!was_decrypted && plain_needs_authorization)
        {
            // Type-erased, not just boxed: a concrete `Pin<Box<F>>` poll
            // still inlines the whole authorization state machine into
            // this poll frame, taxing every ordinary message's icache
            // for a rare candidate. The vtable poll keeps it outlined;
            // the allocation is the one the box already paid.
            // `BoxFuture` carries the target-correct bound: `Send` on
            // native, none on wasm32, where the store traits are
            // `?Send` and an unconditional `+ Send` would not build.
            let authorize: wacore::runtime::BoxFuture<
                '_,
                Result<
                    Option<wacore::types::message::MessageEditOrigin>,
                    edit_revoke::RejectReason,
                >,
            > = Box::pin(self.authorize_legacy_edit_revoke(&dispatch_msg, info));
            match authorize.await {
                Ok(origin) => origin,
                Err(reason) => {
                    log::debug!(
                        "[msg:{}] dropping unauthorized legacy edit/revoke: {reason:?}",
                        info.id
                    );
                    return None;
                }
            }
        } else {
            None
        };

        Some(
            wacore::types::events::InboundMessage::builder()
                .message(dispatch_msg)
                .info(Arc::clone(info))
                .maybe_ephemeral_expiration(ephemeral_expiration)
                .maybe_comment_target(comment_target)
                .maybe_edit_origin(edit_origin)
                .build(),
        )
    }

    /// Edit origin for a suppressed duplicate committed directly from
    /// its carrier, established exactly as live prepare establishes it.
    /// A fingerprint match proves only that this projection was
    /// dispatched before, not how: a divergent secret resend of an
    /// accepted edit, or a plaintext resend of a secret edit whose
    /// forwarded content the legacy gate would reject, must not be
    /// journaled as `Legacy` — persisted provenance may never claim an
    /// authorization that did not occur for this occurrence. Rejection
    /// here is the same verdict live dispatch drops on, so the caller
    /// must not commit the occurrence at all.
    pub(super) async fn suppressed_duplicate_origin(
        &self,
        msg: &wa::Message,
        decrypted: Option<&wa::Message>,
        info: &MessageInfo,
    ) -> Result<Option<wacore::types::message::MessageEditOrigin>, edit_revoke::RejectReason> {
        let projection = decrypted.unwrap_or(msg);
        // Only a decrypted secret envelope pays for the own-identity
        // snapshot its inner-key check normalizes against, as in
        // prepare; only an edit/revoke candidate pays for legacy
        // authorization. An ordinary suppressed duplicate pays neither.
        let secret_edit = match decrypted {
            Some(inner) => {
                let device = self.persistence_manager.get_device_snapshot();
                edit_revoke::secret_edit_verdict(
                    msg,
                    Some(inner),
                    info,
                    [device.pn.as_ref(), device.lid.as_ref()],
                )
            }
            None => edit_revoke::SecretEditVerdict::NotApplicable,
        };
        match secret_edit {
            edit_revoke::SecretEditVerdict::Divergent => {
                Err(edit_revoke::RejectReason::DivergentSecretEdit)
            }
            edit_revoke::SecretEditVerdict::Validated => {
                Ok(edit_revoke::established_origin(projection, true))
            }
            edit_revoke::SecretEditVerdict::NotApplicable
                if edit_revoke::needs_authorization(projection) =>
            {
                self.authorize_legacy_edit_revoke(projection, info).await
            }
            edit_revoke::SecretEditVerdict::NotApplicable => Ok(None),
        }
    }

    /// Envelope authorization for a legacy edit/revoke, resolving the
    /// parent event time from the retained message secret when present.
    async fn authorize_legacy_edit_revoke(
        &self,
        msg: &wa::Message,
        info: &MessageInfo,
    ) -> Result<Option<wacore::types::message::MessageEditOrigin>, edit_revoke::RejectReason> {
        let device = self.persistence_manager.get_device_snapshot();
        let own = [device.pn.as_ref(), device.lid.as_ref()];
        let target = match edit_revoke::authorize(msg, info, own) {
            edit_revoke::Verdict::NotApplicable => return Ok(None),
            edit_revoke::Verdict::Accept(target) => target,
            edit_revoke::Verdict::Reject(reason) => return Err(reason),
        };
        let chat = &info.source.chat;
        let note_to_self = own
            .into_iter()
            .flatten()
            .any(|own| own.to_non_ad() == chat.to_non_ad());
        // The parent was retained under the addressing family its own
        // stanza arrived in, which need not be this stanza's: an edit
        // naming the author's LID alternate must still find the row a
        // PN-addressed parent left, or its window check reads a known
        // parent time as unknown and stays permissive. Only spellings
        // this envelope authenticated (sender/recipient alternates, our
        // own pair) may alias the lookup.
        let author_alt = alternate_spelling(info, own, &target.author);
        let chat_alt = alternate_spelling(info, own, chat).or_else(|| {
            info.source
                .is_from_me
                .then(|| info.source.recipient_alt.clone())
                .flatten()
                .filter(|alt| alt.to_non_ad() != chat.to_non_ad())
        });
        drop(device);
        let parent_ts = self
            .retained_parent_ts(
                chat,
                chat_alt.as_ref(),
                &target.author,
                author_alt.as_ref(),
                &target.id,
            )
            .await;
        // The AB props only shape the edit window; a revoke never reads them.
        let (window, note_to_self_forever) = if target.kind == edit_revoke::EditRevokeKind::Edit {
            let props = self.ab_props.snapshot().await;
            (
                edit_revoke::edit_window_secs(
                    chat,
                    props.get_int(wacore::iq::abprops::web::MESSAGE_EDIT_WINDOW_DURATION_SECONDS),
                ),
                note_to_self
                    && props.is_enabled(
                        wacore::iq::abprops::web::MESSAGE_YOURSELF_EDIT_WINDOW_IS_FOREVER_ENABLED,
                    ),
            )
        } else {
            (0, false)
        };
        target.within_window(chat, parent_ts, window, note_to_self_forever)?;
        Ok(edit_revoke::established_origin(msg, false))
    }

    async fn retained_parent_ts(
        &self,
        chat: &Jid,
        chat_alt: Option<&Jid>,
        author: &Jid,
        author_alt: Option<&Jid>,
        id: &str,
    ) -> Option<i64> {
        // Primary spelling first; the alternate families only on a miss,
        // so a parent retained under this stanza's own addressing costs
        // exactly the lookup it did before.
        for chat in [Some(chat), chat_alt].into_iter().flatten() {
            let chat = chat.to_non_ad_string();
            for author in [Some(author), author_alt].into_iter().flatten() {
                let author = author.to_non_ad_string();
                if let Some(ts) = self
                    .msg_secret_buffer
                    .lookup_stored(&chat, &author, id)
                    .and_then(|stored| stored.message_ts)
                {
                    return Some(ts);
                }
                if let Some(ts) = self
                    .persistence_manager
                    .backend()
                    .get_stored_msg_secret(&chat, &author, id)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|stored| stored.message_ts)
                {
                    return Some(ts);
                }
            }
        }
        None
    }

    /// Respond with a delivery receipt when applicable (including the
    /// `type="sender"` receipt for own-account self-fanouts), else a transport
    /// ACK. Status responses are owned here; newsletters/empty ids need nothing.
    pub(crate) fn ack_received_message(self: &Arc<Self>, info: &Arc<MessageInfo>) {
        if self.inbound_journal_enabled()
            && self.inbound_commit_batch.live_retention.defer_receipt(info)
        {
            return;
        }
        self.ack_received_message_unscoped(info);
    }

    pub(super) fn ack_received_message_unscoped(self: &Arc<Self>, info: &Arc<MessageInfo>) {
        if info.id.is_empty() || info.source.chat.is_newsletter() {
            return;
        }
        if (info.is_status_stanza || info.source.chat.is_status_broadcast())
            && info.r#type == Some(wacore::types::message::StanzaMessageType::MediaNotify)
        {
            self.spawn_message_ack(info);
            return;
        }
        // WA Web `sendAggregateReceipts`: for a DELIVERY where the chat is NOT
        // a bot but the author IS a bot (a bot reply inside a group), it emits
        // a bare `<ack class="message">` via `sendBotInvokeResponseAcks`, not a
        // `<receipt>`. A 1:1 bot chat keeps the normal receipt (chat.isBot() →
        // the branch's `v` is false). Our transport ack is that bare
        // `<ack class="message">` (group form carries `participant`).
        if info.source.is_bot_authored_non_bot_chat() {
            self.spawn_message_ack(info);
            return;
        }
        if Self::should_send_delivery_receipt(info) {
            self.spawn_delivery_receipt(info);
        } else {
            self.spawn_message_ack(info);
        }
    }

    /// Queue a delivery receipt, tracked so `disconnect()` can flush it (issue #571).
    ///
    /// Live receipts feed a single persistent worker instead of one spawned
    /// task each: the per-message cost drops to a channel slot plus a
    /// [`crate::flush_scope::FlushGuard`], and `flush()` still waits because
    /// the guard rides the queue until the send completes.
    ///
    /// Offline-drained messages are buffered until a durable drain flush.
    /// Ordinary receipts aggregate per (chat, author) (WA Web
    /// `sendAggregateOfflineReceipts`); peer receipts and live messages stay 1:1.
    fn spawn_delivery_receipt(self: &Arc<Self>, info: &Arc<MessageInfo>) {
        if info.is_offline && self.try_buffer_offline_receipt(info) {
            return;
        }
        // A closed scope (disconnect in progress) drops the receipt, exactly
        // like the previous spawn-per-receipt path.
        let Some(guard) = self.outbound_flush.try_track() else {
            return;
        };
        let tx = self
            .delivery_receipt_queue
            .get_or_init(|| self.start_delivery_receipt_worker());
        // Only fails if the worker exited (client teardown); dropping the
        // guard here keeps `flush()` honest.
        let _ = tx.try_send((Arc::clone(info), guard));
    }

    /// How many queued receipts one burst may take; mirrors the ack worker's
    /// [`MAX_ACK_BURST`](Client::MAX_ACK_BURST), where the tradeoff is measured.
    const MAX_RECEIPT_BURST: usize = 4;

    /// Worker task shared by every live delivery receipt. Holds only a `Weak`
    /// so a dropped `Client` closes the channel and ends the task instead of
    /// keeping the client alive.
    fn start_delivery_receipt_worker(
        self: &Arc<Self>,
    ) -> async_channel::Sender<(Arc<MessageInfo>, crate::flush_scope::FlushGuard)> {
        let (tx, rx) =
            async_channel::unbounded::<(Arc<MessageInfo>, crate::flush_scope::FlushGuard)>();
        let client = Arc::downgrade(self);
        self.runtime
            .spawn(Box::pin(async move {
                // Reuse the bounded control buffers for the worker's lifetime.
                // Encoded payload allocations still move into `Bytes`; only
                // the outer storage stays here.
                let mut batch = Vec::with_capacity(Self::MAX_RECEIPT_BURST);
                let mut frames = Vec::with_capacity(Self::MAX_RECEIPT_BURST);
                let mut guards = Vec::with_capacity(Self::MAX_RECEIPT_BURST);
                let mut results = Vec::with_capacity(Self::MAX_RECEIPT_BURST);
                while let Ok(first) = rx.recv().await {
                    let Some(client) = client.upgrade() else {
                        break;
                    };

                    // Same reasoning as the ack worker: awaiting each receipt
                    // before reading the next means the noise sender never has
                    // two frames to coalesce. `try_recv` only, so nothing waits
                    // on work that has not arrived.
                    batch.push(first);
                    while batch.len() < Self::MAX_RECEIPT_BURST
                        && let Ok(next) = rx.try_recv()
                    {
                        batch.push(next);
                    }

                    // No teardown gate here, unlike the ack worker: the
                    // single-receipt path never had one either (it relies on
                    // the socket reporting NotConnected), and adding one for
                    // symmetry would silently start dropping receipts that
                    // today still go out.
                    for (info, guard) in batch.drain(..) {
                        // Building the node is synchronous, so the burst is
                        // fully prepared before anything reaches the socket.
                        if let Some(frame) = client.prepare_delivery_receipt(&info) {
                            frames.push(frame);
                            guards.push(guard);
                        }
                    }
                    if frames.is_empty() {
                        continue;
                    }

                    // Spans the await *and* the result inspection: a receipt
                    // that stalls or fails in the transport has to show up
                    // inside the span, not after it closed. The per-receipt
                    // `wa.receipt.send_delivery` span stays on the
                    // single-receipt path, which this one does not use.
                    let frame_count = frames.len();
                    let send_and_report = async {
                        match client.send_raw_bytes_burst(&mut frames, &mut results).await {
                            Ok(()) => {
                                for result in results.drain(..) {
                                    if let Some(error) = delivery_receipt_burst_warning(&result) {
                                        log::warn!(target: "Client/Receipt", "Failed to send delivery receipt: {error:?}");
                                    }
                                }
                            }
                            Err(e) => {
                                if !matches!(e, crate::client::ClientError::NotConnected) {
                                    log::warn!(target: "Client/Receipt", "Failed to send delivery receipt burst: {e:?}");
                                }
                            }
                        }
                    };
                    #[cfg(feature = "tracing")]
                    {
                        use tracing::Instrument;
                        send_and_report
                            .instrument(tracing::debug_span!(
                                "wa.receipt.delivery_burst",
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
            }))
            .detach();
        tx
    }
}

#[cfg(test)]
mod tests {
    use super::delivery_receipt_burst_warning;
    use crate::socket::error::EncryptSendError;

    #[test]
    fn receipt_burst_logging_is_quiet_for_success_and_reconnect_failures() {
        let reconnect_failures = [
            Ok(()),
            Err(EncryptSendError::transport(anyhow::anyhow!(
                "transport unavailable"
            ))),
            Err(EncryptSendError::channel_closed()),
            Err(EncryptSendError::poisoned()),
        ];

        for result in &reconnect_failures {
            assert!(
                delivery_receipt_burst_warning(result).is_none(),
                "success and reconnect-related failures must stay quiet: {result:?}"
            );
        }
    }

    #[test]
    fn receipt_burst_logging_keeps_actionable_local_failures_visible() {
        let actionable_failures = [
            Err(EncryptSendError::crypto(anyhow::anyhow!(
                "encryption failed"
            ))),
            Err(EncryptSendError::framing(anyhow::anyhow!("framing failed"))),
            Err(EncryptSendError::join(anyhow::anyhow!(
                "sender join failed"
            ))),
        ];

        for result in &actionable_failures {
            assert!(
                delivery_receipt_burst_warning(result).is_some(),
                "local send failures must remain visible: {result:?}"
            );
        }
    }
}
