//! Inbound msg-secret capture and secret-encrypted message decryption.

use super::*;

/// Map a bot-payload failure onto the cause reported for its `<enc>`.
///
/// The stage comes from [`BotMessageError::stage`] rather than from matching
/// variants here, so a new variant upstream cannot quietly land in the wrong
/// bucket. An envelope rejected on shape never reached the cipher, so calling
/// it a MAC failure would make malformed wire data count as an authentication
/// failure against the peer.
///
/// A `Secret` stage is `StorageFailure`, not `NoMessageSecret`: we found a row
/// and it would not yield a key. `NoMessageSecret` is for the lookups that came
/// back empty, which is the companion's state; a stored secret of the wrong
/// length is ours.
pub(super) fn msmsg_failure_reason(
    error: &wacore::bot_message::BotMessageError,
) -> EncDecryptFailureReason {
    use wacore::bot_message::BotMessageFailure;
    match error.stage() {
        BotMessageFailure::Envelope => EncDecryptFailureReason::MalformedCiphertext,
        BotMessageFailure::Secret => EncDecryptFailureReason::StorageFailure,
        BotMessageFailure::Authentication => EncDecryptFailureReason::BadMac,
    }
}

impl Client {
    /// Capture embedded `MessageContextInfo.message_secret` for add-on
    /// decrypts. Bot DMs keep the legacy LID key as a second entry.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.capture_secret", level = "debug", skip_all, fields(chat = %info.source.chat.observe(), msg_id = %info.id)))]
    pub(crate) async fn maybe_capture_inbound_msg_secret(
        self: &Arc<Self>,
        msg: &wa::Message,
        info: &Arc<MessageInfo>,
    ) {
        use wacore::proto_helpers::MessageExt;

        let mci = msg.message_context_info.as_option().or_else(|| {
            msg.device_sent_message
                .as_option()
                .and_then(|d| d.message.as_option())
                .and_then(|inner| inner.message_context_info.as_option())
        });
        let Some(secret_bytes) = mci.and_then(|m| m.message_secret.as_deref()) else {
            return;
        };
        if msg.is_forwarded() {
            return;
        }

        let policy = self.cache_config.msg_secret_policy;
        if !policy.persists() {
            return;
        }

        // WASA root secret distributed live via RootSecretDistributeMessage (from me).
        let distribute_chat = if info.source.is_from_me {
            msg.root_secret_distribute_message
                .as_option()
                .and_then(|r| r.chat_jid.as_deref())
                .or_else(|| {
                    msg.device_sent_message
                        .as_option()
                        .and_then(|d| d.message.as_option())
                        .and_then(|inner| inner.root_secret_distribute_message.as_option())
                        .and_then(|r| r.chat_jid.as_deref())
                })
        } else {
            None
        };
        if let Some(target_chat_str) = distribute_chat
            && let Ok(target_chat) = target_chat_str.parse::<Jid>()
            && target_chat.server == wacore_binary::Server::Bot
            && !target_chat.user.is_empty()
            && let Ok(secret_arr) =
                <&[u8; wacore::reporting_token::MESSAGE_SECRET_SIZE]>::try_from(secret_bytes)
        {
            let target_non_ad = target_chat.to_non_ad();
            let own_sender = self
                .lid()
                .map(|j| j.to_non_ad())
                .unwrap_or_else(|| info.source.sender.to_non_ad());
            let now = info.timestamp.as_secs();
            let entry = wacore::store::traits::MsgSecretEntry::new(
                &target_non_ad,
                &own_sender,
                &info.id,
                *secret_arr,
                0,
                now,
            );
            let target_str = target_non_ad.to_string();
            let backend = self.persistence_manager.backend();
            let bot_lock = self.wasa_bot_lock(&target_str);
            let _bot_guard = bot_lock.lock().await;
            let incoming = wacore::store::traits::WasaActiveRoot {
                root_id: info.id.to_string(),
                epoch: None,
                live_ts: Some(now),
            };
            if let Err(err) = backend.put_msg_secrets(vec![entry]).await {
                // Keep secret-before-pointer durability invariant: never advance the
                // durable pointer when its secret failed to persist (a restart would
                // otherwise hit WasaRootSecretNotFound). Keep it volatile for the
                // current session if it is newer than any known baseline.
                warn!(
                    target: "Client/MsgSecret",
                    "Failed to persist live WASA root secret for {}: {err}; retaining in volatile session cache without advancing durable pointer",
                    target_non_ad.observe()
                );
                let baseline = match self.cached_wasa_active_root(&target_str) {
                    Some(c) => Some(c.root),
                    None if backend.supports_wasa_active_root() => {
                        match backend.get_wasa_active_root(&target_str).await {
                            Ok(stored) => stored,
                            Err(read_err) => {
                                warn!(
                                    target: "Client/MsgSecret",
                                    "Failed to read active WASA root pointer for {}: {read_err}; not installing volatile root",
                                    target_non_ad.observe()
                                );
                                return;
                            }
                        }
                    }
                    None => None,
                };
                if let Some(merged) =
                    wacore::store::traits::WasaActiveRoot::merge(baseline.as_ref(), &incoming)
                {
                    self.set_wasa_active_root_exact(target_str, merged, Some(*secret_arr));
                }
                return;
            }
            if !backend.supports_wasa_active_root() {
                warn!(
                    target: "Client/MsgSecret",
                    "Backend does not support durable WASA active-root pointers for {}; caching live root in memory",
                    target_non_ad.observe()
                );
                self.merge_wasa_active_root_in_memory(target_str, incoming, None);
                return;
            }
            if let Err(err) = self
                .commit_durable_wasa_active_root(target_str.clone(), incoming.clone())
                .await
            {
                warn!(
                    target: "Client/MsgSecret",
                    "Failed to persist active WASA root pointer for {}: {err}; updating in-memory cache",
                    target_non_ad.observe()
                );
                let cached = self.cached_wasa_active_root(&target_str);
                let baseline = match &cached {
                    Some(c) => Some(c.root.clone()),
                    None => match backend.get_wasa_active_root(&target_str).await {
                        Ok(stored) => stored,
                        Err(read_err) => {
                            warn!(
                                target: "Client/MsgSecret",
                                "Failed to read active WASA root pointer for {}: {read_err}; not updating cache",
                                target_non_ad.observe()
                            );
                            return;
                        }
                    },
                };
                if let Some(merged) =
                    wacore::store::traits::WasaActiveRoot::merge(baseline.as_ref(), &incoming)
                {
                    let retained_volatile = cached
                        .as_ref()
                        .filter(|c| c.root.root_id == merged.root_id)
                        .and_then(|c| c.volatile_secret);
                    self.set_wasa_active_root_exact(target_str, merged, retained_volatile);
                }
            }
            return;
        }
        let chat_is_bot = info.source.chat.is_bot();
        // BotOnly enforcement lives in build_msg_secret_entry (the chokepoint),
        // which keys off the classified bot context including group bot prompts.
        let class = wacore::msg_secret::classify(msg, chat_is_bot);
        let message_ts = u64::try_from(info.timestamp.as_secs()).ok();

        let primary = self.build_msg_secret_entry(
            &info.source.chat,
            &info.source.sender,
            &info.id,
            secret_bytes,
            class,
            message_ts,
        );
        // The bot-DM LID key is the only alias a capture ever adds, so a plain
        // chat writes exactly one row. Deciding that before touching a Vec keeps
        // the common capture off the batch allocation entirely.
        let mut bot_alias = None;
        if chat_is_bot
            && let Some(sender) = self.dm_sender_identity_for(&info.source.chat).await
            && sender.to_non_ad() != info.source.sender.to_non_ad()
        {
            bot_alias = self.build_msg_secret_entry(
                &info.source.chat,
                &sender,
                &info.id,
                secret_bytes,
                class,
                message_ts,
            );
        }

        match (primary, bot_alias) {
            // Both aliases go out in one batch so a partial write can't leave
            // only one of them stored.
            (Some(primary), Some(alias)) => {
                self.persist_msg_secret_entries(vec![primary, alias]).await
            }
            (Some(entry), None) | (None, Some(entry)) => {
                self.msg_secret_buffer.queue_one(entry).await
            }
            (None, None) => {}
        }
    }

    /// Build one retention entry, applying the policy gates and computing the
    /// per-row deadline. Returns `None` when the policy skips this write (not
    /// persisting, or `BotOnly` and the class isn't `Bot`) or the secret isn't
    /// 32 bytes. Pure (no I/O) so callers can batch several aliases atomically.
    fn build_msg_secret_entry(
        &self,
        chat: &Jid,
        sender: &Jid,
        msg_id: &str,
        secret_bytes: &[u8],
        class: wacore::msg_secret::RetentionClass,
        message_ts: Option<u64>,
    ) -> Option<wacore::store::traits::MsgSecretEntry> {
        const SECRET_LEN: usize = wacore::reporting_token::MESSAGE_SECRET_SIZE;
        let secret = <&[u8; SECRET_LEN]>::try_from(secret_bytes).ok()?;
        let policy = self.cache_config.msg_secret_policy;
        if !policy.persists() {
            return None;
        }
        // Single chokepoint for the BotOnly invariant: only bot-context secrets
        // (class == Bot) are persisted, no matter which write path got here.
        if policy.bot_only() && class != wacore::msg_secret::RetentionClass::Bot {
            return None;
        }
        let expires_at = wacore::msg_secret::expires_at(
            policy,
            &self.cache_config.msg_secret_retention,
            class,
            message_ts,
            self.runtime.wall_time_secs(),
        );
        Some(wacore::store::traits::MsgSecretEntry::new(
            chat,
            sender,
            msg_id,
            *secret,
            expires_at,
            message_ts.and_then(|t| i64::try_from(t).ok()).unwrap_or(0),
        ))
    }

    /// Queue a batch of secret aliases on the write-behind buffer: immediately
    /// visible to lookups, durably written off the receive lane in one batched
    /// upsert (a multi-alias capture still lands in a single batch).
    async fn persist_msg_secret_entries(
        &self,
        entries: Vec<wacore::store::traits::MsgSecretEntry>,
    ) {
        self.msg_secret_buffer.queue(entries).await;
    }

    async fn own_jid_for_secret_encrypted(&self, info: &MessageInfo) -> Option<Jid> {
        use wacore::types::message::AddressingMode;

        if info.source.is_from_me {
            return Some(info.source.sender.to_non_ad());
        }

        match info.source.addressing_mode {
            Some(AddressingMode::Lid) => match self.lid() {
                Some(jid) => Some(jid),
                None => self.pn(),
            },
            Some(AddressingMode::Pn) => match self.pn() {
                Some(jid) => Some(jid),
                None => self.lid(),
            },
            None if info.source.sender.is_lid() || info.source.chat.is_lid() => match self.lid() {
                Some(jid) => Some(jid),
                None => self.pn(),
            },
            None => match self.pn() {
                Some(jid) => Some(jid),
                None => self.lid(),
            },
        }
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.decrypt_secret", level = "debug", skip_all, fields(chat = %info.source.chat.observe(), msg_id = %info.id)))]
    pub(crate) async fn maybe_decrypt_secret_encrypted_message(
        self: &Arc<Self>,
        msg: &wa::Message,
        info: &Arc<MessageInfo>,
    ) -> Option<wa::Message> {
        use crate::features::message_edit::{self, SecretEncKind};

        let env = message_edit::extract_secret_encrypted(msg)?;
        let target_id = env.target_id()?;

        let my_jid = self.own_jid_for_secret_encrypted(info).await?;
        let original_sender = match env.original_sender_for_dispatch(
            info.source.is_from_me,
            &info.source.sender,
            &my_jid,
        ) {
            Ok(jid) => jid,
            Err(_) => return None,
        };

        let backend = self.persistence_manager.backend();
        let chat_for_lookup = info.source.chat.to_non_ad_string();
        let original_sender_str = original_sender.to_non_ad_string();
        let fallback_original_sender = self
            .alternate_msg_secret_jid(&backend, &original_sender)
            .await
            .unwrap_or_default();

        // Look up the secret AND the parent's event time (for the edit window
        // check below): write-behind buffer first (a not-yet-flushed capture
        // from this very lane), then the store; primary sender, then the
        // LID/PN alternate.
        let buffered = self
            .msg_secret_buffer
            .lookup_stored(&chat_for_lookup, &original_sender_str, target_id)
            .or_else(|| {
                fallback_original_sender.as_ref().and_then(|alt| {
                    self.msg_secret_buffer.lookup_stored(
                        &chat_for_lookup,
                        &alt.to_non_ad_string(),
                        target_id,
                    )
                })
            });
        let store_secret = match buffered {
            Some(found) => Some(found),
            None => match backend
                .get_stored_msg_secret(&chat_for_lookup, &original_sender_str, target_id)
                .await
            {
                Ok(Some(found)) => Some(found),
                Ok(None) => match fallback_original_sender.as_ref() {
                    Some(alt) => {
                        let alt_str = alt.to_non_ad_string();
                        match backend
                            .get_stored_msg_secret(&chat_for_lookup, &alt_str, target_id)
                            .await
                        {
                            Ok(found) => found,
                            Err(e) => {
                                log::warn!(
                                    "[msg:{}] secret_encrypted_message alternate secret lookup failed: {e:?}",
                                    info.id
                                );
                                None
                            }
                        }
                    }
                    None => None,
                },
                Err(e) => {
                    log::warn!(
                        "[msg:{}] backend error reading secret_encrypted_message secret: {e:?}",
                        info.id
                    );
                    None
                }
            },
        };
        // On a total store miss, ask the app-supplied resolver (if any) for the
        // parent secret. This is what lets the Disabled policy still decrypt. A
        // resolver that reports the parent's event time feeds it into the same
        // edit-window check a store row uses; a legacy resolver that reports no
        // timestamp yields `0` here, which the check reads as unknown and
        // leaves permissive.
        let (secret, parent_ts) = match store_secret {
            Some(stored) => (
                stored.secret.into_bytes().to_vec(),
                stored.message_ts.unwrap_or(0),
            ),
            None => {
                let alternate = fallback_original_sender
                    .as_ref()
                    .map(|j| j.to_non_ad_string());
                match self
                    .resolve_msg_secret_via_app(
                        &chat_for_lookup,
                        &original_sender_str,
                        alternate.as_deref(),
                        target_id,
                    )
                    .await
                {
                    Some(found) => (found.secret.to_vec(), found.message_ts_or_zero()),
                    None => return None,
                }
            }
        };

        let fallback_editor = match info.source.sender_alt.clone() {
            Some(jid) => Some(jid),
            None => self
                .alternate_msg_secret_jid(&backend, &info.source.sender)
                .await
                .unwrap_or_default(),
        };

        let mut inner = match message_edit::decrypt_secret_encrypted(
            env.enc_payload,
            env.enc_iv,
            &secret,
            env.kind,
            target_id,
            &original_sender,
            &info.source.sender,
        ) {
            Ok(inner) => inner,
            Err(primary_err) => {
                let mut last_err = primary_err;
                let mut decrypted = None;

                if let Some(fallback_original) = fallback_original_sender.as_ref() {
                    match message_edit::decrypt_secret_encrypted(
                        env.enc_payload,
                        env.enc_iv,
                        &secret,
                        env.kind,
                        target_id,
                        fallback_original,
                        &info.source.sender,
                    ) {
                        Ok(inner) => decrypted = Some(inner),
                        Err(e) => last_err = e,
                    }
                }

                if decrypted.is_none()
                    && let Some(fallback_editor) = fallback_editor.as_ref()
                {
                    match message_edit::decrypt_secret_encrypted(
                        env.enc_payload,
                        env.enc_iv,
                        &secret,
                        env.kind,
                        target_id,
                        &original_sender,
                        fallback_editor,
                    ) {
                        Ok(inner) => decrypted = Some(inner),
                        Err(e) => last_err = e,
                    }
                }

                if decrypted.is_none()
                    && let (Some(fallback_original), Some(fallback_editor)) =
                        (fallback_original_sender.as_ref(), fallback_editor.as_ref())
                {
                    match message_edit::decrypt_secret_encrypted(
                        env.enc_payload,
                        env.enc_iv,
                        &secret,
                        env.kind,
                        target_id,
                        fallback_original,
                        fallback_editor,
                    ) {
                        Ok(inner) => decrypted = Some(inner),
                        Err(e) => last_err = e,
                    }
                }

                match decrypted {
                    Some(inner) => inner,
                    None => {
                        log::warn!(
                            "[msg:{}] secret_encrypted_message {:?} decrypt failed: {last_err:?}",
                            info.id,
                            env.kind
                        );
                        return None;
                    }
                }
            }
        };

        // The reaction plaintext carries only text + timestamp; the target key
        // lives in the envelope, so the surfaced plaintext-shape reaction gets
        // it from there (parity with a plaintext reaction_message).
        if env.kind == SecretEncKind::EncReaction
            && let Some(rm) = inner.reaction_message.as_option_mut()
            && rm.key.is_unset()
        {
            rm.key = waproto::protobuf::MessageField::some(env.target_message_key.clone());
        }

        // A comment's own messageSecret rides the OUTER envelope (WA Web puts
        // it on the comment msgData), which substitution would drop. Carry it
        // onto the dispatched body (merging into an existing secret-less inner
        // context) so app-managed secret storage (Disabled policy) can still
        // learn it for add-ons targeting the comment.
        if env.kind == SecretEncKind::EncComment
            && let Some(outer_secret) = msg
                .message_context_info
                .as_option()
                .and_then(|m| m.message_secret.as_ref())
        {
            let inner_mci = inner.message_context_info.get_or_insert_default();
            if inner_mci.message_secret.is_none() {
                inner_mci.message_secret = Some(outer_secret.clone());
            }
        }

        // Mirror WA Web `ProcessEditProtocolMsgs`: drop a MESSAGE_EDIT authored
        // outside the parent's edit-processing window (editTs >= parentTs + 20m).
        // The check is on authored time, not "now", so a validly-authored edit
        // still applies after an offline delivery gap. Only enforceable when we
        // know the parent's event time; resolver-supplied secrets carry none
        // (parent_ts == 0), so we stay permissive there.
        if env.kind == SecretEncKind::MessageEdit && parent_ts > 0 {
            let edit_ts = info.timestamp.as_secs();
            if edit_ts >= parent_ts + wacore::msg_secret::EDIT_PROCESSING_WINDOW_SECS {
                log::debug!(
                    "[msg:{}] secret edit authored outside the {}s window (editTs={edit_ts}, parentTs={parent_ts}); dropping",
                    info.id,
                    wacore::msg_secret::EDIT_PROCESSING_WINDOW_SECS
                );
                return None;
            }
        }

        if let Some(secret_bytes) = inner
            .message_context_info
            .as_option()
            .and_then(|m| m.message_secret.as_deref())
        {
            // The re-persisted secret keys the NEXT add-on. For the edit/poll
            // kinds the inner message IS the parent (same id, same author), so
            // it re-keys the parent. A comment is a NEW message: its secret
            // keys add-ons on the COMMENT itself, so it is stored under the
            // envelope's own id and sender, never the parent's.
            let (persist_id, persist_sender, persist_alt, class) = match env.kind {
                SecretEncKind::MessageEdit => (
                    target_id,
                    &original_sender,
                    fallback_original_sender.as_ref(),
                    wacore::msg_secret::RetentionClass::Text,
                ),
                SecretEncKind::EncComment => (
                    info.id.as_str(),
                    &info.source.sender,
                    fallback_editor.as_ref(),
                    wacore::msg_secret::RetentionClass::Text,
                ),
                _ => (
                    target_id,
                    &original_sender,
                    fallback_original_sender.as_ref(),
                    wacore::msg_secret::RetentionClass::PollEvent,
                ),
            };
            let message_ts = if parent_ts > 0 && env.kind != SecretEncKind::EncComment {
                u64::try_from(parent_ts).ok()
            } else {
                u64::try_from(info.timestamp.as_secs()).ok()
            };
            // Primary + LID/PN alternate in one batch so both survive together.
            let mut entries = Vec::with_capacity(2);
            if let Some(entry) = self.build_msg_secret_entry(
                &info.source.chat,
                persist_sender,
                persist_id,
                secret_bytes,
                class,
                message_ts,
            ) {
                entries.push(entry);
            }
            if let Some(alternate_sender) = persist_alt
                && let Some(entry) = self.build_msg_secret_entry(
                    &info.source.chat,
                    alternate_sender,
                    persist_id,
                    secret_bytes,
                    class,
                    message_ts,
                )
            {
                entries.push(entry);
            }
            self.persist_msg_secret_entries(entries).await;
        }

        if env.kind != SecretEncKind::MessageEdit {
            return Some(inner);
        }

        match message_edit::rewrap_as_legacy_edit(inner) {
            Some(rewrapped) => Some(rewrapped),
            None => {
                log::warn!(
                    "[msg:{}] decrypted MESSAGE_EDIT missing protocol_message.edited_message",
                    info.id
                );
                None
            }
        }
    }

    /// Decrypt and dispatch a `<enc type="msmsg">` bot reply. Looks up the
    /// outbound `messageSecret` we persisted at send time and runs the
    /// dual-HKDF + AES-GCM open from [`wacore::bot_message`]. Failures
    /// (missing secret, GCM tag fail, malformed proto) nack with code 495.
    ///
    /// `placeholder` is the stanza's fail mode when this payload is all the
    /// stanza carries. A failure then also dispatches an
    /// [`UndecryptableMessage`](crate::types::events::UndecryptableMessage)
    /// of type [`Bot`](crate::types::events::UnavailableType::Bot), as the
    /// Signal paths do for theirs: the nack stops the server replaying it and
    /// the secret never reaches this device, so without the event the reply
    /// would vanish with nothing in the chat to say it exists.
    pub(super) async fn handle_msmsg_payload_in_scope(
        self: &Arc<Self>,
        info: &Arc<MessageInfo>,
        payload: EncPayload,
        producer: raw_pending::StanzaOrigin,
        placeholder: Option<crate::types::events::DecryptFailMode>,
    ) {
        if !self.open_msmsg_payload(info, payload, producer).await
            && let Some(mode) = placeholder
        {
            self.dispatch_undecryptable_event(
                Arc::clone(info),
                false,
                crate::types::events::UnavailableType::Bot,
                mode,
            )
            .await;
        }
    }

    /// [`Self::handle_msmsg_payload_in_scope`]'s decrypt and dispatch. False
    /// when the payload could not be opened into a message.
    async fn open_msmsg_payload(
        self: &Arc<Self>,
        info: &Arc<MessageInfo>,
        payload: EncPayload,
        producer: raw_pending::StanzaOrigin,
    ) -> bool {
        use wacore::bot_message::{BotMessageContext, decrypt_bot_message};
        use wacore::protocol::nack::NackReason;

        // Read off before the payload is consumed below.
        let enc_index = payload.enc_index;
        let enc_type = payload.enc_type.as_wire_str();
        let enc_state = payload.state.clone();
        let enc_session_type = payload.session_type.clone();

        let ms_msg = match waproto::codec::message_secret_message_decode(&payload.ciphertext) {
            Ok(m) => m,
            Err(e) => {
                log::warn!(
                    "[msg:{}] failed to decode MessageSecretMessage: {e:?}",
                    info.id
                );
                self.report_enc_decrypt_failure(
                    info,
                    enc_index,
                    enc_type,
                    EncDecryptFailureReason::MalformedCiphertext,
                );
                self.spawn_nack(info, NackReason::ParsingError, None);
                return false;
            }
        };
        let (Some(enc_iv), Some(enc_payload)) =
            (ms_msg.enc_iv.as_deref(), ms_msg.enc_payload.as_deref())
        else {
            log::warn!(
                "[msg:{}] MessageSecretMessage missing enc_iv/enc_payload",
                info.id
            );
            self.report_enc_decrypt_failure(
                info,
                enc_index,
                enc_type,
                EncDecryptFailureReason::MalformedCiphertext,
            );
            self.spawn_nack(info, NackReason::ParsingError, None);
            return false;
        };

        // Target sender (us): meta echoes our LID/PN. Falls back to our LID
        // when sender is on the bot server, our PN otherwise (whatsmeow
        // `decryptBotMessage`).
        let target_sender = match self.resolve_msmsg_target_sender(info).await {
            Some(j) => j,
            None => {
                log::warn!("[msg:{}] msmsg: no target_sender resolvable", info.id);
                self.report_enc_decrypt_failure(
                    info,
                    enc_index,
                    enc_type,
                    EncDecryptFailureReason::NoMessageSecret,
                );
                self.spawn_nack(info, NackReason::MissingMessageSecret, None);
                return false;
            }
        };

        // Chat scope for the secret lookup: prefer <meta target_chat_jid>;
        // fall back to the stanza's chat (matches WA Web `decryptMsmsgBotMessage`).
        let chat_for_lookup = info
            .meta()
            .target_chat
            .as_ref()
            .unwrap_or(&info.source.chat)
            .to_non_ad()
            .to_string();
        let target_sender_str = target_sender.to_non_ad_string();

        // The id used for the SECRET LOOKUP is `meta.target_id` (our outbound
        // id); the id used as HKDF input is the bot reply id (or
        // `bot_info.edit_target_id` when the bot is editing a prior reply).
        let target_id = match info.meta().target_id.as_deref() {
            Some(id) => id,
            None => {
                log::warn!(
                    "[msg:{}] msmsg: <meta> missing target_id; cannot look up secret",
                    info.id
                );
                self.report_enc_decrypt_failure(
                    info,
                    enc_index,
                    enc_type,
                    EncDecryptFailureReason::NoMessageSecret,
                );
                self.spawn_nack(info, NackReason::MissingMessageSecret, None);
                return false;
            }
        };

        // Mirror WA Web `C()` in `WAWebBotMessageSecret.js`: primary lookup
        // plus an alternate (PN ↔ LID swap via lid_pn_mapping) so a row
        // stored under one identity family is still found if `<meta
        // target_sender_jid>` echoes the other. Covers LID migration windows
        // and asymmetric outbound/inbound identities.
        let backend = self.persistence_manager.backend();
        // Store lookup: primary, then the LID/PN alternate. A backend error is
        // logged and treated as a miss (not a hard nack) so the resolver still
        // gets a chance — mirrors the secret-encrypted edit path.
        //
        // Treated as a miss for control flow, but not for reporting: "the store
        // would not answer" is ours and "no secret here" is the companion's,
        // and by the time the cause is named nothing else remembers which of
        // the two emptied the lookup.
        let mut lookup_failed = false;
        let buffered = self
            .msg_secret_buffer
            .lookup(&chat_for_lookup, &target_sender_str, target_id)
            .map(|(secret, _)| secret);
        let store_secret = match buffered {
            Some(s) => Some(s),
            None => match backend
                .get_msg_secret(&chat_for_lookup, &target_sender_str, target_id)
                .await
            {
                Ok(Some(s)) => Some(s),
                Ok(None) => match self
                    .alternate_msg_secret_lookup(
                        &backend,
                        &chat_for_lookup,
                        &target_sender,
                        target_id,
                    )
                    .await
                {
                    Ok(found) => found,
                    Err(e) => {
                        log::warn!("[msg:{}] msmsg: alternate lookup failed: {e:?}", info.id);
                        lookup_failed = true;
                        None
                    }
                },
                Err(e) => {
                    log::warn!(
                        "[msg:{}] backend error reading message_secret: {e:?}",
                        info.id
                    );
                    lookup_failed = true;
                    None
                }
            },
        };
        let secret = match store_secret {
            Some(s) => s,
            None => {
                let alternate = match self
                    .alternate_msg_secret_jid(&backend, &target_sender)
                    .await
                {
                    Ok(jid) => jid.map(|j| j.to_non_ad_string()),
                    Err(e) => {
                        // The resolver still gets its chance without the
                        // alternate identity, so this stays a miss for control
                        // flow. But it is a store that would not answer, and the
                        // reported cause has to say so: without this the resolver
                        // returning `None` would be named `NoMessageSecret`,
                        // blaming the companion for our own mapping table.
                        log::warn!(
                            "[msg:{}] msmsg: alternate jid lookup failed: {e:?}",
                            info.id
                        );
                        lookup_failed = true;
                        None
                    }
                };
                match self
                    .resolve_msg_secret_via_app(
                        &chat_for_lookup,
                        &target_sender_str,
                        alternate.as_deref(),
                        target_id,
                    )
                    .await
                {
                    Some(found) => found.secret.to_vec(),
                    None => {
                        // For a group bot invocation initiated by our PRIMARY
                        // device, the messageSecret lives in the bot-addressed
                        // copy the primary sent directly to the bot — it is NOT
                        // mirrored to companions in the group skmsg. So a
                        // companion legitimately never holds the secret; this
                        // miss is expected and benign (we nack 495 and the server
                        // stops replaying). A miss in a 1:1 bot chat is unexpected
                        // and worth a warn.
                        log::log!(
                            if info.source.is_group {
                                log::Level::Debug
                            } else {
                                log::Level::Warn
                            },
                            "[msg:{}] msmsg: no message_secret stored for target_id={target_id} (primary or alternate)",
                            info.id
                        );
                        self.report_enc_decrypt_failure(
                            info,
                            enc_index,
                            enc_type,
                            if lookup_failed {
                                EncDecryptFailureReason::StorageFailure
                            } else {
                                EncDecryptFailureReason::NoMessageSecret
                            },
                        );
                        self.spawn_nack(info, NackReason::MissingMessageSecret, None);
                        return false;
                    }
                }
            }
        };

        let bot_user_jid = info.source.sender.to_non_ad_string();
        // WA Web `decryptMsmsgBotMessage` dispatches on `isFbidBot()`:
        //   * fbid path pre-resolves to `edit_target_id` for INNER/LAST edits,
        //     `externalId` (info.id) otherwise. Single AES-GCM attempt.
        //   * regular path tries `externalId` first, falls back to
        //     `edit_target_id` on AES-GCM failure.
        // We don't have `isFbidBot()` detection; instead, we unify the two as
        // try-then-fallback with the fbid-style id as primary. That's a strict
        // superset: for INNER/LAST it usually succeeds on the first try (fbid
        // outcome); for any other case primary is `info.id` so we mirror the
        // regular path's first attempt. The fallback is only attempted if
        // `bot_info.edit_target_id` is present.
        let info_id = info.id.as_str();
        let primary_msg_id = info
            .bot_info
            .as_ref()
            .filter(|bi| {
                matches!(
                    bi.edit_type,
                    Some(
                        crate::types::message::BotEditType::Inner
                            | crate::types::message::BotEditType::Last
                    )
                )
            })
            .and_then(|bi| bi.edit_target_id.as_deref())
            .unwrap_or(info_id);
        let fallback_msg_id = if primary_msg_id == info_id {
            info.bot_info
                .as_ref()
                .and_then(|bi| bi.edit_target_id.as_deref())
        } else {
            Some(info_id)
        }
        .filter(|fb| *fb != primary_msg_id);

        let attempt = |msg_id: &str| {
            let ctx = BotMessageContext {
                msg_id,
                target_sender_user_jid: &target_sender_str,
                bot_user_jid: &bot_user_jid,
            };
            decrypt_bot_message(&secret, enc_iv, enc_payload, &ctx)
        };

        let plaintext = match attempt(primary_msg_id) {
            Ok(p) => p,
            Err(primary_err) => match fallback_msg_id {
                Some(fb) => match attempt(fb) {
                    Ok(p) => p,
                    Err(fallback_err) => {
                        log::warn!(
                            "[msg:{}] msmsg AES-GCM open failed both attempts (primary={primary_err:?}, fallback={fallback_err:?})",
                            info.id
                        );
                        // Both attempts see the same iv/payload, so a shape
                        // rejection is identical on either and the primary
                        // error decides.
                        self.report_enc_decrypt_failure(
                            info,
                            enc_index,
                            enc_type,
                            msmsg_failure_reason(&primary_err),
                        );
                        self.spawn_nack(info, NackReason::MissingMessageSecret, None);
                        return false;
                    }
                },
                None => {
                    log::warn!(
                        "[msg:{}] msmsg AES-GCM open failed and no fallback msg_id: {primary_err:?}",
                        info.id
                    );
                    self.report_enc_decrypt_failure(
                        info,
                        enc_index,
                        enc_type,
                        msmsg_failure_reason(&primary_err),
                    );
                    self.spawn_nack(info, NackReason::MissingMessageSecret, None);
                    return false;
                }
            },
        };

        // Forwarded before decoding, like the Signal path: a bot payload that
        // opens but does not decode is nacked and dropped, and the secret it
        // was opened with is single-use, so nothing can ask for it again.
        // `Bytes::from` takes the buffer over rather than copying it.
        let plaintext = bytes::Bytes::from(plaintext);
        self.stage_retained_plaintext(info, producer, (enc_index, "msmsg", 3), &plaintext);
        #[cfg(test)]
        self.inbound_commit_batch
            .live_retention
            .pause_after_stage()
            .await;
        if self.decrypted_payload_forwarding_enabled() {
            self.core.event_bus.dispatch(Event::DecryptedPayload(
                wacore::types::events::DecryptedPayload::builder()
                    .info(Arc::clone(info))
                    .enc_index(enc_index)
                    .enc_type(enc_type)
                    .maybe_state(enc_state.clone())
                    .maybe_session_type(enc_session_type.clone())
                    .payload(plaintext.clone())
                    .build(),
            ));
        }

        let msg = match waproto::codec::message_decode(&plaintext) {
            Ok(m) => m,
            Err(e) => {
                log::warn!(
                    "[msg:{}] msmsg plaintext is not a Message proto: {e:?}",
                    info.id
                );
                self.report_enc_decrypt_failure(
                    info,
                    enc_index,
                    enc_type,
                    EncDecryptFailureReason::PlaintextUnusable,
                );
                self.spawn_nack(info, NackReason::ParsingError, None);
                self.finish_retained_raw(raw_pending::DeliveryOrigin {
                    stanza: producer,
                    position: enc_index,
                });
                return false;
            }
        };

        log::info!(
            "[msg:{}] Successfully decrypted msmsg bot reply from {}",
            info.id,
            info.source.sender.observe()
        );
        let index = match u32::try_from(enc_index) {
            Ok(index) => index,
            Err(_) => {
                self.finish_retained_raw(raw_pending::DeliveryOrigin {
                    stanza: producer,
                    position: enc_index,
                });
                return true;
            }
        };
        self.dispatch_shared_message_with_carrier(
            Arc::new(msg),
            info,
            false,
            None,
            self.inbound_journal_enabled()
                .then_some((Some(index), plaintext)),
            (
                Some(raw_pending::DeliveryOrigin {
                    stanza: producer,
                    position: enc_index,
                }),
                None,
            ),
        )
        .await;
        true
    }

    /// Resolve `target_sender` for a msmsg stanza: echo from `<meta>` when
    /// present, else fall back to our LID (sender on bot server) or PN.
    async fn resolve_msmsg_target_sender(&self, info: &Arc<MessageInfo>) -> Option<Jid> {
        if let Some(ts) = info.meta().target_sender.as_ref() {
            return Some(ts.clone());
        }
        if info.source.sender.server == wacore_binary::Server::Bot {
            self.lid()
        } else {
            self.pn()
        }
    }

    /// Second-chance lookup with the alternate identity family. Mirrors
    /// `WAWebLidMigrationUtils.getAlternateMsgKey`: swap PN ↔ LID via the
    /// `lid_pn_mapping` store and retry. Returns `Ok(None)` when no mapping
    /// is known or the alternate row is absent — the caller treats that as
    /// a terminal miss.
    pub(crate) async fn alternate_msg_secret_jid(
        &self,
        _backend: &Arc<dyn crate::store::traits::Backend>,
        primary_sender: &Jid,
    ) -> Result<Option<Jid>, crate::store::error::StoreError> {
        // Cache-aside, like every other LID<->PN question the client asks:
        // the mapping cache is warmed from the whole table at startup and
        // never expires, so this went to SQLite — on the write queue, twice
        // per secret-encrypted message — for an answer already in memory.
        let is_lid = match primary_sender.server {
            wacore_binary::Server::Lid => true,
            wacore_binary::Server::Pn => false,
            _ => return Ok(None),
        };
        let entry = self
            .get_lid_pn_entry_by_user(&primary_sender.user, is_lid)
            .await
            .map_err(|e| crate::store::error::StoreError::Database(e.into()))?;
        Ok(entry.map(|entry| {
            if is_lid {
                Jid::new(&*entry.phone_number, wacore_binary::Server::Pn)
            } else {
                Jid::new(&*entry.lid, wacore_binary::Server::Lid)
            }
        }))
    }

    async fn alternate_msg_secret_lookup(
        &self,
        backend: &Arc<dyn crate::store::traits::Backend>,
        chat_for_lookup: &str,
        primary_sender: &Jid,
        target_id: &str,
    ) -> Result<Option<Vec<u8>>, crate::store::error::StoreError> {
        let Some(alternate) = self
            .alternate_msg_secret_jid(backend, primary_sender)
            .await?
        else {
            return Ok(None);
        };
        let alternate_str = alternate.to_non_ad_string();
        if let Some((secret, _)) =
            self.msg_secret_buffer
                .lookup(chat_for_lookup, &alternate_str, target_id)
        {
            return Ok(Some(secret));
        }
        backend
            .get_msg_secret(chat_for_lookup, &alternate_str, target_id)
            .await
    }

    /// Resolve the parent message's author and `messageSecret` for an OUTGOING
    /// addon (CAG reaction/comment). The author comes from the target key
    /// (`participant`, else ourselves for `from_me`); the secret is looked up
    /// under the author, then the LID/PN alternate, then the app resolver.
    pub(crate) async fn resolve_outgoing_addon_parent(
        &self,
        chat: &Jid,
        target_key: &wa::MessageKey,
    ) -> Result<(Jid, Vec<u8>), crate::send::SendError> {
        use crate::send::SendError;
        use wacore_binary::JidExt;

        let target_id = target_key
            .id
            .as_deref()
            .ok_or_else(|| SendError::InvalidRequest("target message key missing id".into()))?;
        let author: Jid = if let Some(p) = target_key.participant.as_deref() {
            p.parse().map_err(|e| {
                SendError::InvalidRequest(format!("invalid participant in target key: {e}"))
            })?
        } else if target_key.from_me == Some(true) {
            self.addon_self_jid_for_chat(chat)
                .await
                .ok_or(SendError::NotLoggedIn)?
        } else if chat.is_group() {
            // For group parents remote_jid is the group, not the author, so it
            // can't identify the sender whose messageSecret we need.
            return Err(SendError::InvalidRequest(
                "target message key missing participant for group parent".into(),
            ));
        } else {
            target_key
                .remote_jid
                .as_deref()
                .ok_or_else(|| {
                    SendError::InvalidRequest(
                        "target message key missing participant and remote_jid".into(),
                    )
                })?
                .parse()
                .map_err(|e| {
                    SendError::InvalidRequest(format!("invalid remote_jid in target key: {e}"))
                })?
        };

        let backend = self.persistence_manager.backend();
        let chat_str = chat.to_non_ad_string();
        let author_str = author.to_non_ad_string();
        let buffered = self
            .msg_secret_buffer
            .lookup(&chat_str, &author_str, target_id)
            .map(|(secret, _)| secret);
        let secret = match buffered {
            Some(s) => Some(s),
            None => match backend
                .get_msg_secret(&chat_str, &author_str, target_id)
                .await
            {
                Ok(Some(s)) => Some(s),
                Ok(None) => self
                    .alternate_msg_secret_lookup(&backend, &chat_str, &author, target_id)
                    .await
                    .unwrap_or(None),
                Err(e) => {
                    log::warn!("backend error reading message_secret for addon send: {e:?}");
                    None
                }
            },
        };
        let secret = match secret {
            Some(s) => s,
            None => {
                let alternate = self
                    .alternate_msg_secret_jid(&backend, &author)
                    .await
                    .ok()
                    .flatten()
                    .map(|j| j.to_non_ad_string());
                self.resolve_msg_secret_via_app(
                    &chat_str,
                    &author_str,
                    alternate.as_deref(),
                    target_id,
                )
                .await
                .map(|found| found.secret.to_vec())
                .ok_or_else(|| {
                    SendError::InvalidRequest(format!(
                        "no messageSecret stored for target {target_id}; the parent \
                         message was not captured (received before this session, or \
                         msg_secret_policy disabled without a resolver)"
                    ))
                })?
            }
        };
        Ok((author, secret))
    }

    /// Our own JID in the namespace the chat addresses us under: the group's
    /// addressing mode for groups (outbound group secrets are persisted under
    /// the group sender identity), the peer's namespace for DMs.
    pub(crate) async fn addon_self_jid_for_chat(&self, chat: &Jid) -> Option<Jid> {
        use wacore_binary::JidExt;
        if chat.is_group() {
            let lid_mode = match self.groups().routing_info(chat).await {
                Ok(info) => info.addressing_mode == wacore::types::message::AddressingMode::Lid,
                Err(e) => {
                    log::warn!("addon self identity: group info lookup failed: {e:?}");
                    false
                }
            };
            return if lid_mode {
                self.lid().or_else(|| self.pn())
            } else {
                self.pn().or_else(|| self.lid())
            }
            .map(|j| j.to_non_ad());
        }
        self.addon_self_jid(chat)
    }

    /// Our own JID in the namespace matching `reference` (the parent author or
    /// chat addressing): LID identities key the HKDF of LID-addressed addons.
    pub(crate) fn addon_self_jid(&self, reference: &Jid) -> Option<Jid> {
        if reference.is_lid() {
            self.lid().or_else(|| self.pn())
        } else {
            self.pn().or_else(|| self.lid())
        }
        .map(|j| j.to_non_ad())
    }

    /// On a total store miss, consult the app-supplied resolver for the parent
    /// secret, trying the primary then the LID/PN alternate sender. Bounded by a
    /// timeout because it runs inside the per-chat receive lane, so a slow app
    /// callback degrades to a miss instead of stalling the chat.
    pub(crate) async fn resolve_msg_secret_via_app(
        &self,
        chat: &str,
        primary_sender: &str,
        alternate_sender: Option<&str>,
        msg_id: &str,
    ) -> Option<wacore::msg_secret::ResolvedMessageSecret> {
        let resolver = self.cache_config.original_message_resolver.as_ref()?;
        let lookup = async {
            if let Some(found) = resolver
                .resolve_msg_secret_with_metadata(chat, primary_sender, msg_id)
                .await
            {
                return Some(found);
            }
            if let Some(alt) = alternate_sender
                && alt != primary_sender
                && let Some(found) = resolver
                    .resolve_msg_secret_with_metadata(chat, alt, msg_id)
                    .await
            {
                return Some(found);
            }
            None
        };
        match wacore::runtime::timeout(
            &*self.runtime,
            self.cache_config.msg_secret_resolver_timeout,
            lookup,
        )
        .await
        {
            Ok(Some(found)) => Some(found),
            Ok(None) => None,
            Err(_) => {
                log::warn!("[msg:{msg_id}] original_message_resolver timed out");
                None
            }
        }
    }
}

#[cfg(test)]
mod wasa_live_root_tests {
    use super::*;
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::time::Timestamp;
    use wacore::types::message::{MessageInfo, MessageSource};

    fn make_distribute_msg(
        bot_jid: &str,
        id: &str,
        ts_secs: i64,
        secret_byte: u8,
        wrap_dsm: bool,
    ) -> (wa::Message, Arc<MessageInfo>) {
        let mut dist = wa::message::RootSecretDistributeMessage::default();
        dist.chat_jid = Some(bot_jid.to_owned());
        let mut mci = wa::MessageContextInfo::default();
        mci.message_secret = Some(vec![secret_byte; 32]);
        let mut inner = wa::Message::default();
        inner.root_secret_distribute_message = waproto::protobuf::MessageField::some(dist);
        inner.message_context_info = waproto::protobuf::MessageField::some(mci);

        let msg = if wrap_dsm {
            let mut dsm = wa::message::DeviceSentMessage::default();
            dsm.destination_jid = Some(bot_jid.to_owned());
            dsm.message = waproto::protobuf::MessageField::some(inner);
            let mut wrapper = wa::Message::default();
            wrapper.device_sent_message = waproto::protobuf::MessageField::some(dsm);
            wrapper
        } else {
            inner
        };

        let info = Arc::new(MessageInfo {
            id: id.into(),
            timestamp: Timestamp::from_secs(ts_secs).unwrap(),
            source: MessageSource {
                chat: "100000010@lid".parse().unwrap(),
                sender: "100000010@lid".parse().unwrap(),
                is_from_me: true,
                ..Default::default()
            },
            ..Default::default()
        });
        (msg, info)
    }

    #[tokio::test]
    async fn live_wasa_root_rejects_older_resend_and_survives_write_failures() {
        let bot_jid = format!("{}@bot", crate::client::MUSE_BOT_USER);

        // Part 1: Newer distribution (including DeviceSentMessage wrapper) must not be
        // overwritten by an older resend.
        let client = crate::test_utils::create_test_client().await;
        client
            .persistence_manager
            .modify_device(|d| {
                d.lid = Some("100000010@lid".parse().unwrap());
            })
            .await;

        let (msg_new, info_new) = make_distribute_msg(&bot_jid, "LIVE-NEW", 200, 0x22, true);
        client
            .maybe_capture_inbound_msg_secret(&msg_new, &info_new)
            .await;
        assert_eq!(
            client.wasa_active_root(&bot_jid).map(|r| r.root_id),
            Some("LIVE-NEW".into())
        );

        let (msg_old, info_old) = make_distribute_msg(&bot_jid, "LIVE-OLD", 100, 0x11, false);
        client
            .maybe_capture_inbound_msg_secret(&msg_old, &info_old)
            .await;
        assert_eq!(
            client.wasa_active_root(&bot_jid).map(|r| r.root_id),
            Some("LIVE-NEW".into())
        );
        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_wasa_active_root(&bot_jid)
                .await
                .unwrap()
                .map(|r| r.root_id),
            Some("LIVE-NEW".into())
        );

        // Part 2: Permanent `put_msg_secrets` failure keeps prior durable pointer intact
        // across buffer flush and restart while allowing current-session encryption via
        // the volatile secret.
        let fail_secret = Arc::new(AtomicBool::new(false));
        let (mut probe, _) = ProbeBackend::new();
        probe.fail_before_method = Some(("put_msg_secrets", fail_secret.clone()));
        let secret_fail_client =
            crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        secret_fail_client
            .persistence_manager
            .modify_device(|d| {
                d.lid = Some("100000010@lid".parse().unwrap());
            })
            .await;

        let (msg_prev, info_prev) = make_distribute_msg(&bot_jid, "ROOT-PREV", 150, 0x21, false);
        secret_fail_client
            .maybe_capture_inbound_msg_secret(&msg_prev, &info_prev)
            .await;
        assert_eq!(
            secret_fail_client
                .persistence_manager
                .backend()
                .get_wasa_active_root(&bot_jid)
                .await
                .unwrap()
                .map(|r| r.root_id),
            Some("ROOT-PREV".into())
        );

        fail_secret.store(true, Ordering::SeqCst);
        let (msg_unpersisted, info_unpersisted) =
            make_distribute_msg(&bot_jid, "ROOT-UNPERSISTED", 300, 0x33, false);
        secret_fail_client
            .maybe_capture_inbound_msg_secret(&msg_unpersisted, &info_unpersisted)
            .await;
        secret_fail_client.msg_secret_buffer.flush().await;

        // Current session encrypts using ROOT-UNPERSISTED from volatile memory.
        let mut out_msg = wa::Message::default();
        out_msg.conversation = Some("hi".into());
        let wrapped = secret_fail_client
            .encrypt_wasa_message(&bot_jid.parse().unwrap(), "M-FAIL-1", &out_msg)
            .await
            .expect("volatile secret + live cache must still encrypt");
        assert_eq!(
            wrapped
                .secret_encrypted_message
                .as_option()
                .and_then(|s| s.target_message_key.as_option())
                .and_then(|k| k.id.as_deref()),
            Some("ROOT-UNPERSISTED")
        );

        // Durable storage must NEVER advance past ROOT-PREV while ROOT-UNPERSISTED's secret failed.
        assert_eq!(
            secret_fail_client
                .persistence_manager
                .backend()
                .get_wasa_active_root(&bot_jid)
                .await
                .unwrap()
                .map(|r| r.root_id),
            Some("ROOT-PREV".into())
        );

        // Storage recovers, then an older resend (ts=200) arrives. Backend advances
        // 150 -> 200, while memory must retain newer volatile ROOT-UNPERSISTED (ts=300)
        // and its secret until ROOT-UNPERSISTED itself is redelivered.
        fail_secret.store(false, Ordering::SeqCst);
        let (msg_mid, info_mid) = make_distribute_msg(&bot_jid, "ROOT-MID", 200, 0x25, false);
        secret_fail_client
            .maybe_capture_inbound_msg_secret(&msg_mid, &info_mid)
            .await;
        assert_eq!(
            secret_fail_client
                .persistence_manager
                .backend()
                .get_wasa_active_root(&bot_jid)
                .await
                .unwrap()
                .map(|r| r.root_id),
            Some("ROOT-MID".into())
        );
        let wrapped_still_unpersisted = secret_fail_client
            .encrypt_wasa_message(&bot_jid.parse().unwrap(), "M-STILL-300", &out_msg)
            .await
            .expect("newer volatile root must stay active over older durable resend");
        assert_eq!(
            wrapped_still_unpersisted
                .secret_encrypted_message
                .as_option()
                .and_then(|s| s.target_message_key.as_option())
                .and_then(|k| k.id.as_deref()),
            Some("ROOT-UNPERSISTED")
        );

        // Redelivery of ROOT-UNPERSISTED (ts=300) persists its secret + pointer and
        // promotes the cache entry from volatile to durable across restarts.
        secret_fail_client
            .maybe_capture_inbound_msg_secret(&msg_unpersisted, &info_unpersisted)
            .await;
        assert_eq!(
            secret_fail_client
                .persistence_manager
                .backend()
                .get_wasa_active_root(&bot_jid)
                .await
                .unwrap()
                .map(|r| r.root_id),
            Some("ROOT-UNPERSISTED".into())
        );

        secret_fail_client.clear_wasa_active_root(&bot_jid);
        let wrapped_after_restart = secret_fail_client
            .encrypt_wasa_message(&bot_jid.parse().unwrap(), "M-AFTER-RESTART", &out_msg)
            .await
            .expect("restart must recover promoted ROOT-UNPERSISTED");
        assert_eq!(
            wrapped_after_restart
                .secret_encrypted_message
                .as_option()
                .and_then(|s| s.target_message_key.as_option())
                .and_then(|k| k.id.as_deref()),
            Some("ROOT-UNPERSISTED")
        );

        // Part 3: Pointer write failure after durable `put_msg_secrets` keeps live cache usable.
        let (mut probe2, _) = ProbeBackend::new();
        probe2.fail_before_method = Some(("put_wasa_active_root", Arc::new(AtomicBool::new(true))));
        let fail_ptr_client =
            crate::test_utils::create_test_client_with_backend(Arc::new(probe2)).await;
        fail_ptr_client
            .persistence_manager
            .modify_device(|d| {
                d.lid = Some("100000010@lid".parse().unwrap());
            })
            .await;
        let (msg_fail_p, info_fail_p) =
            make_distribute_msg(&bot_jid, "LIVE-FALLBACK-2", 400, 0x44, false);
        fail_ptr_client
            .maybe_capture_inbound_msg_secret(&msg_fail_p, &info_fail_p)
            .await;
        let wrapped2 = fail_ptr_client
            .encrypt_wasa_message(&bot_jid.parse().unwrap(), "M-FAIL-2", &out_msg)
            .await
            .expect("pointer write failure must still keep in-memory live root usable");
        assert_eq!(
            wrapped2
                .secret_encrypted_message
                .as_option()
                .and_then(|s| s.target_message_key.as_option())
                .and_then(|k| k.id.as_deref()),
            Some("LIVE-FALLBACK-2")
        );
    }

    #[tokio::test]
    async fn serialized_app_state_and_live_updates_converge_cache_with_storage() {
        let client = crate::test_utils::create_test_client().await;
        client
            .persistence_manager
            .modify_device(|d| {
                d.lid = Some("100000010@lid".parse().unwrap());
            })
            .await;
        let bot_jid = format!("{}@bot", crate::client::MUSE_BOT_USER);

        // Fire concurrent live distributions and AppState root updates for the same bot.
        let mut tasks = Vec::new();
        for i in 1..=8_i64 {
            let c_live = Arc::clone(&client);
            let bot = bot_jid.clone();
            tasks.push(tokio::spawn(async move {
                let (msg, info) =
                    make_distribute_msg(&bot, &format!("LIVE-{i}"), 100 + i, i as u8, false);
                c_live.maybe_capture_inbound_msg_secret(&msg, &info).await;
            }));

            let c_app = Arc::clone(&client);
            let bot2 = bot_jid.clone();
            tasks.push(tokio::spawn(async move {
                let mut e =
                    wa::sync_action_value::wasa_root_secret_action::RootSecretEntry::default();
                e.id = Some(format!("APP-{i}"));
                e.root_secret = Some(vec![0x80 + i as u8; 32]);
                e.epoch = Some(i);
                e.status = Some(
                    wa::sync_action_value::wasa_root_secret_action::root_secret_entry::Status::ACTIVE,
                );
                let mut act = wa::sync_action_value::WASARootSecretAction::default();
                act.secrets = vec![e];
                let bot_lock = c_app.wasa_bot_lock(&bot2);
                let _guard = bot_lock.lock().await;
                let incoming = wacore::store::traits::WasaActiveRoot {
                    root_id: format!("APP-{i}"),
                    epoch: Some(i),
                    live_ts: None,
                };
                c_app
                    .commit_durable_wasa_active_root(bot2, incoming)
                    .await
                    .unwrap();
            }));
        }
        for t in tasks {
            t.await.unwrap();
        }

        let stored = client
            .persistence_manager
            .backend()
            .get_wasa_active_root(&bot_jid)
            .await
            .unwrap();
        let cached = client.wasa_active_root(&bot_jid);
        assert_eq!(cached, stored);
    }

    #[tokio::test]
    async fn appstate_promotion_persists_live_watermark_and_cold_read_error_fails_closed() {
        let bot_jid = format!("{}@bot", crate::client::MUSE_BOT_USER);

        // 1. Durable root A (ts=100) -> failed secret write C (ts=300, volatile in cache)
        // -> AppState C (epoch=5, live_ts=None) persists live_ts=300 to storage
        // -> subsequent live B (ts=200) must be rejected by both storage and cache.
        let fail_secret = Arc::new(AtomicBool::new(false));
        let (mut probe, _) = ProbeBackend::new();
        probe.fail_before_method = Some(("put_msg_secrets", fail_secret.clone()));
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        client
            .persistence_manager
            .modify_device(|d| {
                d.lid = Some("100000010@lid".parse().unwrap());
            })
            .await;

        let (msg_a, info_a) = make_distribute_msg(&bot_jid, "ROOT-A", 100, 0x10, false);
        client
            .maybe_capture_inbound_msg_secret(&msg_a, &info_a)
            .await;

        fail_secret.store(true, Ordering::SeqCst);
        let (msg_c, info_c) = make_distribute_msg(&bot_jid, "ROOT-C", 300, 0x30, false);
        client
            .maybe_capture_inbound_msg_secret(&msg_c, &info_c)
            .await;
        fail_secret.store(false, Ordering::SeqCst);

        // Persist C's secret cleanly and promote C via AppState (epoch=5, live_ts=None).
        let backend = client.persistence_manager.backend();
        let own_lid: Jid = "100000010@lid".parse().unwrap();
        let bot_parsed: Jid = bot_jid.parse().unwrap();
        backend
            .put_msg_secrets(vec![wacore::store::traits::MsgSecretEntry::new(
                &bot_parsed,
                &own_lid,
                "ROOT-C",
                [0x30; 32],
                0,
                300,
            )])
            .await
            .unwrap();
        {
            let lock = client.wasa_bot_lock(&bot_jid);
            let _guard = lock.lock().await;
            client
                .commit_durable_wasa_active_root(
                    bot_jid.clone(),
                    wacore::store::traits::WasaActiveRoot {
                        root_id: "ROOT-C".into(),
                        epoch: Some(5),
                        live_ts: None,
                    },
                )
                .await
                .unwrap();
        }

        let stored = backend
            .get_wasa_active_root(&bot_jid)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.root_id, "ROOT-C");
        assert_eq!(stored.epoch, Some(5));
        assert_eq!(stored.live_ts, Some(300));

        // Older live root B (ts=200 < 300) must now be rejected.
        let (msg_b, info_b) = make_distribute_msg(&bot_jid, "ROOT-B", 200, 0x20, false);
        client
            .maybe_capture_inbound_msg_secret(&msg_b, &info_b)
            .await;
        assert_eq!(
            client.wasa_active_root(&bot_jid).map(|r| r.root_id),
            Some("ROOT-C".into())
        );
        assert_eq!(
            backend
                .get_wasa_active_root(&bot_jid)
                .await
                .unwrap()
                .map(|r| r.root_id),
            Some("ROOT-C".into())
        );

        // 2. Cold cache + `put_msg_secrets` error + `get_wasa_active_root` read error
        // must fail closed without installing a volatile root.
        let (mut inner, _) = ProbeBackend::new();
        inner.fail_before_method = Some(("get_wasa_active_root", Arc::new(AtomicBool::new(true))));
        let (mut outer, _) = ProbeBackend::new();
        outer.backend = Arc::new(inner);
        outer.fail_before_method = Some(("put_msg_secrets", Arc::new(AtomicBool::new(true))));
        let fail_read_client =
            crate::test_utils::create_test_client_with_backend(Arc::new(outer)).await;
        fail_read_client
            .persistence_manager
            .modify_device(|d| {
                d.lid = Some("100000010@lid".parse().unwrap());
            })
            .await;

        let (msg_old, info_old) = make_distribute_msg(&bot_jid, "ROOT-STALE", 50, 0x05, false);
        fail_read_client
            .maybe_capture_inbound_msg_secret(&msg_old, &info_old)
            .await;
        assert!(fail_read_client.wasa_active_root(&bot_jid).is_none());
    }
}
