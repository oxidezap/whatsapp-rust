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

pub(super) const WASA_RECEIVE_COMMIT: &str = "WASA root publication";

#[cfg(not(target_arch = "wasm32"))]
type WasaReceiveClient = Arc<Client>;
#[cfg(target_arch = "wasm32")]
type WasaReceiveClient = send_wrapper::SendWrapper<Arc<Client>>;

pub(super) struct WasaReceiveCommit {
    client: WasaReceiveClient,
    info: Arc<MessageInfo>,
    padding_version: u8,
}

impl WasaReceiveCommit {
    pub(super) fn new(client: &Arc<Client>, info: &Arc<MessageInfo>, padding_version: u8) -> Self {
        let client = Arc::clone(client);
        // The WASM executor polls the receive commit on the client's owning thread.
        #[cfg(target_arch = "wasm32")]
        let client = send_wrapper::SendWrapper::new(client);
        Self {
            client,
            info: Arc::clone(info),
            padding_version,
        }
    }
}

#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
impl wacore::libsignal::protocol::ReceivePlaintextCommit for WasaReceiveCommit {
    async fn commit_plaintext(&self, plaintext: &[u8]) -> Result<(), SignalProtocolError> {
        let Ok(unpadded) =
            wacore::messages::MessageUtils::unpad_message_ref(plaintext, self.padding_version)
        else {
            return Ok(());
        };
        if !wacore::messages::contains_wasa_root_distribution(unpadded) {
            return Ok(());
        }
        let Ok(message) = waproto::codec::message_decode(unpadded) else {
            return Ok(());
        };
        let message = wacore::messages::unwrap_device_sent(message);
        let Some((target, secret)) = live_wasa_root(&message, &self.info) else {
            return Ok(());
        };
        let info = &self.info;
        let persistence = &self.client.persistence_manager;
        let own_sender = persistence
            .get_device_snapshot()
            .lid
            .as_ref()
            .map(|jid| jid.to_non_ad())
            .unwrap_or_else(|| info.source.sender.to_non_ad());
        let timestamp = info.timestamp.as_secs();
        let update = wacore::store::traits::WasaRootUpdate::Live {
            root_id: info.id.to_string(),
            sender_jid: own_sender.to_string(),
            secret,
            live_ts: timestamp,
        };
        self.client
            .wasa()
            .apply_update(
                persistence.backend().as_ref(),
                &target.to_string(),
                update,
                timestamp,
            )
            .await
            .map_err(|error| {
                SignalProtocolError::ApplicationCallbackError(WASA_RECEIVE_COMMIT, Box::new(error))
            })
    }
}

fn live_wasa_root(
    message: &wa::Message,
    info: &MessageInfo,
) -> Option<(Jid, wacore::store::traits::MessageSecret)> {
    use wacore::proto_helpers::MessageExt;

    if !info.source.is_from_me || info.id.is_empty() || message.is_forwarded() {
        return None;
    }
    let target = message
        .root_secret_distribute_message
        .as_option()?
        .chat_jid
        .as_deref()?;
    let target: Jid = target.parse().ok()?;
    if target.server != wacore_binary::Server::Bot || target.user.is_empty() {
        return None;
    }
    let bytes = message
        .message_context_info
        .as_option()?
        .message_secret
        .as_deref()?;
    let secret = wacore::store::traits::MessageSecret::try_from(bytes).ok()?;
    Some((target.to_non_ad(), secret))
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

        // The Signal receive commit owns live WASA distributions.
        if live_wasa_root(msg, info).is_some() {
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
            wacore::store::traits::MessageSecret::from_bytes(*secret),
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

    /// Whether a secret edit was authored inside its processing window
    /// (AB-prop duration, newsletter fixed, note-to-self forever exempt).
    async fn secret_edit_within_window(&self, info: &MessageInfo, parent_ts: i64) -> bool {
        let chat = &info.source.chat;
        let note_to_self = {
            let device = self.persistence_manager.get_device_snapshot();
            [device.pn.as_ref(), device.lid.as_ref()]
                .into_iter()
                .flatten()
                .any(|own| edit_revoke::same_user(own, chat))
        };
        let (window, note_to_self_forever) = self.edit_window(chat, note_to_self).await;
        let edit_ts = info.timestamp.as_secs();
        if !note_to_self_forever && edit_ts >= parent_ts.saturating_add(window) {
            log::debug!(
                "[msg:{}] secret edit authored outside the {window}s window (editTs={edit_ts}, parentTs={parent_ts}); dropping",
                info.id
            );
            return false;
        }
        true
    }

    /// Outlined: the own-identity snapshot and verdict setup belong to
    /// the rare secret-edit candidate, not the materialization frame
    /// every secret envelope carries.
    #[inline(never)]
    fn secret_edit_validated(
        &self,
        msg: &wa::Message,
        inner: &wa::Message,
        info: &MessageInfo,
        sender_alt: Option<&Jid>,
    ) -> bool {
        let device = self.persistence_manager.get_device_snapshot();
        matches!(
            edit_revoke::secret_edit_verdict(
                msg,
                inner,
                info,
                sender_alt,
                [device.pn.as_ref(), device.lid.as_ref()],
            ),
            edit_revoke::SecretEditVerdict::Validated
        )
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.decrypt_secret", level = "debug", skip_all, fields(chat = %info.source.chat.observe(), msg_id = %info.id)))]
    pub(super) async fn decrypt_secret_envelope(
        self: &Arc<Self>,
        msg: &wa::Message,
        info: &Arc<MessageInfo>,
        env: crate::features::message_edit::SecretEncrypted<'_>,
    ) -> Result<Option<wa::Message>, edit_revoke::RejectReason> {
        use crate::features::message_edit::{self, SecretEncKind};

        let Some(target_id) = env.target_id() else {
            return Ok(None);
        };

        let Some(my_jid) = self.own_jid_for_secret_encrypted(info).await else {
            return Ok(None);
        };
        let original_sender = match env.original_sender_for_dispatch(
            info.source.is_from_me,
            &info.source.sender,
            &my_jid,
        ) {
            Ok(jid) => jid,
            Err(_) => return Ok(None),
        };

        let backend = self.persistence_manager.backend();
        let chat_for_lookup = info.source.chat.to_non_ad_string();
        let original_sender_str = original_sender.to_non_ad_string();
        let needs_alias =
            env.kind == SecretEncKind::MessageEdit && edit_revoke::needs_group_alias(info);
        let fallback_original_sender = if needs_alias {
            self.known_history_recipient_alias(&original_sender).await
        } else {
            self.alternate_msg_secret_jid(&original_sender)
                .await
                .unwrap_or_default()
        };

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
                    Some(found) => (found.secret.as_bytes().to_vec(), found.message_ts_or_zero()),
                    None => return Ok(None),
                }
            }
        };

        let cached_editor;
        let fallback_editor = if let Some(alt) = &info.source.sender_alt {
            Some(alt)
        } else if needs_alias {
            fallback_original_sender.as_ref()
        } else {
            cached_editor = self
                .alternate_msg_secret_jid(&info.source.sender)
                .await
                .unwrap_or_default();
            cached_editor.as_ref()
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
                    && let Some(fallback_editor) = fallback_editor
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
                        (fallback_original_sender.as_ref(), fallback_editor)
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
                        return Ok(None);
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
        // outside the parent's edit-processing window. The window is the
        // `message_edit_window_duration_seconds` AB prop (1200s fallback, 30d
        // for newsletters), exempting note-to-self when its forever prop is
        // on. The check is on authored time, not "now", so a validly-authored
        // edit still applies after an offline delivery gap. Only enforceable
        // when we know the parent's event time; resolver-supplied secrets
        // carry none (parent_ts == 0), so we stay permissive there.
        if env.kind == SecretEncKind::MessageEdit && parent_ts > 0 {
            // Type-erased box, as in dispatch authorization: a concrete
            // `Pin<Box<F>>` poll would inline the AB-prop snapshot state
            // machine into this materialization frame. `BoxFuture`
            // keeps the `Send` bound off wasm32, where it cannot hold.
            let within_window: wacore::runtime::BoxFuture<'_, bool> =
                Box::pin(self.secret_edit_within_window(info, parent_ts));
            if !within_window.await {
                return Err(edit_revoke::RejectReason::OutsideWindow);
            }
        }

        // Check the original shape before rewrapping can strip a conflicting
        // wrapper and before a replacement becomes visible to the next edit.
        if env.kind == SecretEncKind::MessageEdit {
            let sender_alt = if needs_alias {
                fallback_editor
            } else {
                info.source.sender_alt.as_ref()
            };
            if !self.secret_edit_validated(msg, &inner, info, sender_alt) {
                return Err(edit_revoke::RejectReason::DivergentSecretEdit);
            }
            if !inner
                .protocol_message
                .as_option()
                .is_some_and(|p| p.edited_message.is_set())
            {
                return Err(edit_revoke::RejectReason::MissingEditContent);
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
                    fallback_editor,
                    wacore::msg_secret::RetentionClass::Text,
                ),
                _ => (
                    target_id,
                    &original_sender,
                    fallback_original_sender.as_ref(),
                    wacore::msg_secret::RetentionClass::PollEvent,
                ),
            };
            let message_ts = if env.kind == SecretEncKind::EncComment {
                u64::try_from(info.timestamp.as_secs()).ok()
            } else {
                u64::try_from(parent_ts).ok().filter(|ts| *ts > 0)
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
            return Ok(Some(inner));
        }
        message_edit::rewrap_as_legacy_edit(inner)
            .map(Some)
            .ok_or(edit_revoke::RejectReason::MissingEditContent)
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
                let alternate = match self.alternate_msg_secret_jid(&target_sender).await {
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
                    Some(found) => found.secret.as_bytes().to_vec(),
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
    async fn alternate_msg_secret_jid(
        &self,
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
        let InboundWork { work, poll } = self.secret_alias_entry(&primary_sender.user, is_lid);
        let mut work = std::pin::pin!(work);
        let entry = std::future::poll_fn(move |cx| poll(work.as_mut(), cx))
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

    // Bind the mapping lookup here so downstream callers share the same
    // cache-miss code without boxing a future for every secret envelope.
    #[inline(never)]
    fn secret_alias_entry<'a>(
        &'a self,
        user: &'a str,
        is_lid: bool,
    ) -> InboundWork<
        impl Future<Output = wacore::store::error::Result<Option<crate::lid_pn_cache::LidPnEntry>>> + 'a,
    > {
        InboundWork {
            work: self.get_lid_pn_entry_by_user(user, is_lid),
            poll: Future::poll,
        }
    }

    async fn alternate_msg_secret_lookup(
        &self,
        backend: &Arc<dyn crate::store::traits::Backend>,
        chat_for_lookup: &str,
        primary_sender: &Jid,
        target_id: &str,
    ) -> Result<Option<Vec<u8>>, crate::store::error::StoreError> {
        let Some(alternate) = self.alternate_msg_secret_jid(primary_sender).await? else {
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

        let target_id = target_key.id.as_deref().ok_or_else(|| {
            SendError::InvalidRequest(crate::error::InvalidSendRequest::MissingKeyField(
                crate::error::KeyField::MessageId,
            ))
        })?;
        let author: Jid = if let Some(p) = target_key.participant.as_deref() {
            p.parse::<Jid>().map_err(|_| {
                SendError::InvalidRequest(crate::error::InvalidSendRequest::InvalidKeyFieldValue {
                    field: crate::error::KeyField::Participant,
                    value: p.to_owned(),
                })
            })?
        } else if target_key.from_me == Some(true) {
            self.addon_self_jid_for_chat(chat)
                .await
                .ok_or(SendError::NotLoggedIn)?
        } else if chat.is_group() {
            // For group parents remote_jid is the group, not the author, so it
            // can't identify the sender whose messageSecret we need.
            return Err(SendError::InvalidRequest(
                crate::error::InvalidSendRequest::MissingKeyField(
                    crate::error::KeyField::Participant,
                ),
            ));
        } else {
            let remote_jid = target_key.remote_jid.as_deref().ok_or_else(|| {
                SendError::InvalidRequest(crate::error::InvalidSendRequest::MissingKeyField(
                    crate::error::KeyField::ParticipantAndRemoteJid,
                ))
            })?;
            remote_jid.parse::<Jid>().map_err(|_| {
                SendError::InvalidRequest(crate::error::InvalidSendRequest::InvalidKeyFieldValue {
                    field: crate::error::KeyField::RemoteJid,
                    value: remote_jid.to_owned(),
                })
            })?
        };

        let backend = self.persistence_manager.backend();
        let chat_str = chat.to_non_ad_string();
        let author_str = author.to_non_ad_string();
        let buffered = self
            .msg_secret_buffer
            .lookup(&chat_str, &author_str, target_id)
            .map(|(secret, _)| secret);
        // A store failure is not a miss, but a recovered one is not a
        // failure either. Each stage keeps its own failure slot, and a
        // later successful read of the same datum clears that stage: a
        // mapping read that fails for the alternate lookup but succeeds
        // for the resolver must not mask the real outcome, which is that
        // no secret is stored anywhere. Only a failure no later good read
        // covered is reported, as Store, instead of MissingMaterial.
        let mut primary_failure: Option<crate::store::error::StoreError> = None;
        let mut alternate_failure: Option<crate::store::error::StoreError> = None;
        let mut mapping_failure: Option<crate::store::error::StoreError> = None;
        let mut alternate_read: Option<String> = None;
        let primary = match buffered {
            Some(s) => Some(s),
            None => match backend
                .get_msg_secret(&chat_str, &author_str, target_id)
                .await
            {
                Ok(found) => found,
                Err(e) => {
                    log::warn!("backend error reading message_secret for addon send: {e:?}");
                    primary_failure = Some(e);
                    None
                }
            },
        };
        let secret = match primary {
            Some(s) => Some(s),
            None => {
                let alternate_jid = match self.alternate_msg_secret_jid(&author).await {
                    Ok(jid) => {
                        mapping_failure = None;
                        jid
                    }
                    Err(e) => {
                        mapping_failure = Some(e);
                        None
                    }
                };
                match alternate_jid {
                    Some(alternate) => {
                        let alternate_str = alternate.to_non_ad_string();
                        alternate_read = Some(alternate_str.clone());
                        match self
                            .msg_secret_buffer
                            .lookup(&chat_str, &alternate_str, target_id)
                            .map(|(secret, _)| secret)
                        {
                            Some(s) => Some(s),
                            None => match backend
                                .get_msg_secret(&chat_str, &alternate_str, target_id)
                                .await
                            {
                                Ok(found) => found,
                                Err(e) => {
                                    alternate_failure = Some(e);
                                    None
                                }
                            },
                        }
                    }
                    None => None,
                }
            }
        };
        let secret = match secret {
            Some(s) => s,
            None => {
                let alternate_jid = match self.alternate_msg_secret_jid(&author).await {
                    Ok(jid) => {
                        mapping_failure = None;
                        jid
                    }
                    Err(e) => {
                        mapping_failure.get_or_insert(e);
                        None
                    }
                };
                // A mapping that only recovered on this second read names
                // an alternate whose stored secret nobody has consulted
                // yet. Read it now, under the recovered identity, before
                // the resolver: otherwise a stored secret sits unread
                // while the caller is told it is missing.
                // Skipping is keyed by identity, not by a done flag: the
                // mapping can change between the two reads, and a secret
                // stored under the new identity must not be skipped just
                // because the old one was already consulted (and its
                // failure, if any, belongs to the old identity's read).
                let recovered = match &alternate_jid {
                    Some(jid) => {
                        let alternate_str = jid.to_non_ad_string();
                        if alternate_read.as_deref() == Some(alternate_str.as_str()) {
                            None
                        } else {
                            match self
                                .msg_secret_buffer
                                .lookup(&chat_str, &alternate_str, target_id)
                                .map(|(secret, _)| secret)
                            {
                                // A miss under this identity says nothing
                                // about the previous identity's failed read
                                // (secrets are keyed by sender), so it must
                                // not clear that failure. Only a found
                                // secret settles the lookup, by succeeding.
                                Some(s) => Some(s),
                                None => match backend
                                    .get_msg_secret(&chat_str, &alternate_str, target_id)
                                    .await
                                {
                                    Ok(found) => found,
                                    Err(e) => {
                                        alternate_failure = Some(e);
                                        None
                                    }
                                },
                            }
                        }
                    }
                    None => None,
                };
                let alternate = alternate_jid.map(|jid| jid.to_non_ad_string());
                match recovered {
                    Some(s) => s,
                    None => match self
                        .resolve_msg_secret_via_app(
                            &chat_str,
                            &author_str,
                            alternate.as_deref(),
                            target_id,
                        )
                        .await
                        .map(|found| found.secret.as_bytes().to_vec())
                    {
                        Some(s) => s,
                        None => {
                            return Err(
                                match primary_failure.or(alternate_failure).or(mapping_failure) {
                                    Some(e) => {
                                        SendError::Store(wacore::error::BoxedErrorSource::new(e))
                                    }
                                    None => SendError::InvalidRequest(
                                        crate::error::InvalidSendRequest::MissingMaterial(
                                            crate::error::MissingMaterial::StoredMessageSecret {
                                                target_id: target_id.to_owned(),
                                            },
                                        ),
                                    ),
                                },
                            );
                        }
                    },
                }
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
    use crate::store::commands::DeviceCommand;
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
            wrapper.message_context_info =
                waproto::protobuf::MessageField::some(wa::MessageContextInfo::default());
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

    async fn commit_test_wasa_distribution(
        client: &Arc<Client>,
        msg: &wa::Message,
        info: &Arc<MessageInfo>,
    ) -> Result<(), SignalProtocolError> {
        use wacore::libsignal::protocol::ReceivePlaintextCommit as _;
        let padded = wacore::messages::MessageUtils::encode_and_pad(msg);
        WasaReceiveCommit::new(client, info, 2)
            .commit_plaintext(&padded)
            .await
    }

    #[tokio::test]
    async fn live_wasa_root_rejects_older_resend_and_survives_write_failures() {
        let bot_jid = format!("{}@bot", crate::client::MUSE_BOT_USER);

        // Part 1: Newer distribution (including DeviceSentMessage wrapper) must not be
        // overwritten by an older resend.
        let client = crate::test_utils::create_test_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000010"))))
            .await;

        let (msg_new, info_new) = make_distribute_msg(&bot_jid, "LIVE-NEW", 200, 0x22, true);
        commit_test_wasa_distribution(&client, &msg_new, &info_new)
            .await
            .unwrap();
        assert_eq!(
            client
                .wasa()
                .cached(&bot_jid)
                .and_then(|h| h.state.active.map(|a| a.root_id)),
            Some("LIVE-NEW".into())
        );

        let (msg_old, info_old) = make_distribute_msg(&bot_jid, "LIVE-OLD", 100, 0x11, false);
        commit_test_wasa_distribution(&client, &msg_old, &info_old)
            .await
            .unwrap();
        assert_eq!(
            client
                .wasa()
                .cached(&bot_jid)
                .and_then(|h| h.state.active.map(|a| a.root_id)),
            Some("LIVE-NEW".into())
        );
        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_wasa_active_root_with_secret(&bot_jid)
                .await
                .unwrap()
                .and_then(|h| h.state.active.map(|a| a.root_id)),
            Some("LIVE-NEW".into())
        );

        // Part 2: DB write failure records failure, does not advance storage, and does not revive stale cache.
        let fail_update = Arc::new(AtomicBool::new(false));
        let (mut probe, _) = ProbeBackend::new();
        probe.fail_before_method = Some(("apply_wasa_root_update", fail_update.clone()));
        let secret_fail_client =
            crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        secret_fail_client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000010"))))
            .await;

        let (msg_prev, info_prev) = make_distribute_msg(&bot_jid, "ROOT-PREV", 150, 0x21, false);
        commit_test_wasa_distribution(&secret_fail_client, &msg_prev, &info_prev)
            .await
            .unwrap();
        assert_eq!(secret_fail_client.wasa().db_failure_count(), 0);

        fail_update.store(true, Ordering::SeqCst);
        let (msg_fail, info_fail) = make_distribute_msg(&bot_jid, "ROOT-FAIL", 300, 0x33, false);
        assert!(
            commit_test_wasa_distribution(&secret_fail_client, &msg_fail, &info_fail)
                .await
                .is_err()
        );
        assert_eq!(secret_fail_client.wasa().db_failure_count(), 1);
        let (msg_newest, info_newest) =
            make_distribute_msg(&bot_jid, "ROOT-NEWEST", 400, 0x44, false);
        assert!(
            commit_test_wasa_distribution(&secret_fail_client, &msg_newest, &info_newest)
                .await
                .is_err()
        );
        assert_eq!(secret_fail_client.wasa().db_failure_count(), 2);
        assert_eq!(
            secret_fail_client
                .persistence_manager
                .backend()
                .get_wasa_active_root_with_secret(&bot_jid)
                .await
                .unwrap()
                .and_then(|h| h.state.active.map(|a| a.root_id)),
            Some("ROOT-PREV".into())
        );
        let bot = bot_jid.parse().unwrap();
        let mut prompt = wa::Message::default();
        prompt.conversation = Some("prompt".into());
        assert!(
            secret_fail_client
                .encrypt_wasa_message(&bot, "M-PENDING", &prompt, None)
                .await
                .is_err()
        );
        fail_update.store(false, Ordering::SeqCst);
        commit_test_wasa_distribution(&secret_fail_client, &msg_newest, &info_newest)
            .await
            .unwrap();
        let wrapped = secret_fail_client
            .encrypt_wasa_message(&bot, "M-RECOVERED", &prompt, None)
            .await
            .unwrap();
        let wrapped = waproto::codec::message_decode(wrapped.as_slice()).unwrap();
        assert_eq!(
            wrapped
                .secret_encrypted_message
                .as_option()
                .and_then(|s| s.target_message_key.as_option())
                .and_then(|key| key.id.as_deref()),
            Some("ROOT-NEWEST")
        );

        // Part 3: Fallback PN write when LID is initially unset must still hydrate on later LID read.
        let pn_client = crate::test_utils::create_test_client().await;
        let (msg_pn, info_pn) = make_distribute_msg(&bot_jid, "ROOT-PN", 250, 0x55, false);
        commit_test_wasa_distribution(&pn_client, &msg_pn, &info_pn)
            .await
            .unwrap();
        pn_client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000010"))))
            .await;
        pn_client.wasa().clear_cache(&bot_jid);
        let mut out_msg = wa::Message::default();
        out_msg.conversation = Some("after lid".into());
        let wrapped = pn_client
            .encrypt_wasa_message(&bot_jid.parse().unwrap(), "M-PN-LID", &out_msg, None)
            .await
            .expect("stored sender_jid must hydrate even after LID is set");
        let wrapped = waproto::codec::message_decode(wrapped.as_slice()).unwrap();
        assert_eq!(
            wrapped
                .secret_encrypted_message
                .as_option()
                .and_then(|s| s.target_message_key.as_option())
                .and_then(|k| k.id.as_deref()),
            Some("ROOT-PN")
        );
    }

    #[tokio::test]
    async fn serialized_app_state_and_live_updates_converge_cache_with_storage() {
        let client = crate::test_utils::create_test_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000010"))))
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
                commit_test_wasa_distribution(&c_live, &msg, &info)
                    .await
                    .unwrap();
            }));

            let c_app = Arc::clone(&client);
            let bot2 = bot_jid.clone();
            tasks.push(tokio::spawn(async move {
                let update = wacore::store::traits::WasaRootUpdate::AppState {
                    revision: wacore::store::traits::WasaAppStateRevision::complete(i as u64),
                    sender_jid: "100000010@lid".into(),
                    entries: vec![wacore::store::traits::WasaAppStateRootEntry {
                        id: format!("APP-{i}"),
                        secret: wacore::store::traits::MessageSecret::from_bytes(
                            [0x80 + i as u8; 32],
                        ),
                        epoch: i,
                        is_active: true,
                    }],
                };
                c_app
                    .wasa()
                    .apply_update(
                        c_app.persistence_manager.backend().as_ref(),
                        &bot2,
                        update,
                        100 + i,
                    )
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
            .get_wasa_active_root_with_secret(&bot_jid)
            .await
            .unwrap();
        let cached = client.wasa().cached(&bot_jid);
        assert_eq!(cached, stored);
    }

    #[tokio::test]
    async fn bot_request_welcome_exempt_without_root_while_ordinary_prompt_requires_key() {
        let client = crate::test_utils::create_test_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000010"))))
            .await;
        let muse_bot: Jid = format!("{}@bot", crate::client::MUSE_BOT_USER)
            .parse()
            .unwrap();

        let mut direct_welcome = wa::Message::default();
        direct_welcome
            .protocol_message
            .get_or_insert_default()
            .r#type = Some(wa::message::protocol_message::Type::RequestWelcomeMessage);
        assert!(wacore::send::is_bot_request_welcome_message(
            &direct_welcome
        ));

        let mut wrapped_welcome = wa::Message::default();
        wrapped_welcome
            .bot_invoke_message
            .get_or_insert_default()
            .message = waproto::protobuf::MessageField::some(direct_welcome.clone());
        assert!(wacore::send::is_bot_request_welcome_message(
            &wrapped_welcome
        ));

        // Sending without a root secret: welcome is exempt, ordinary prompt is rejected.
        let mut ordinary_prompt = wa::Message::default();
        ordinary_prompt.conversation = Some("hello muse".into());
        assert!(!wacore::send::is_bot_request_welcome_message(
            &ordinary_prompt
        ));

        let prompt_err = client
            .encrypt_wasa_message(&muse_bot, "M-PROMPT", &ordinary_prompt, None)
            .await;
        assert!(prompt_err.is_err());
    }
    #[tokio::test]
    async fn store_failure_is_not_reported_as_a_missing_secret() {
        let (mut probe, _) = ProbeBackend::new();
        probe.fail_before_method = Some(("get_msg_secret", Arc::new(AtomicBool::new(true))));
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        let chat: Jid = "12020700001@g.us".parse().unwrap();
        let mut key = wa::MessageKey::default();
        key.id = Some("STORE-FAIL-SECRET".into());
        key.participant = Some("15550000001@s.whatsapp.net".into());
        let error = client
            .resolve_outgoing_addon_parent(&chat, &key)
            .await
            .unwrap_err();
        assert!(
            matches!(error, crate::SendError::Store(_)),
            "a failing secret store must surface as Store, got {error:?}"
        );
    }
    #[tokio::test]
    async fn recovered_mapping_failure_is_reported_as_a_missing_secret() {
        let failing = Arc::new(AtomicBool::new(false));
        let gate_enabled = Arc::new(AtomicBool::new(false));
        let (unpark, parked) = async_channel::bounded(1);
        let (entered, entry) = async_channel::bounded(1);
        let (mut probe, _) = ProbeBackend::new();
        probe.fail_before_method = Some(("get_pn_mapping", Arc::clone(&failing)));
        probe.gate_method = "get_pn_mapping";
        probe.gate_skip = 1;
        probe.gate_once = true;
        probe.gate_enabled = Some(Arc::clone(&gate_enabled));
        probe.gate = Some(parked);
        probe.entered = Some(entered);
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        failing.store(true, Ordering::SeqCst);
        gate_enabled.store(true, Ordering::SeqCst);
        let chat: Jid = "12020700001@g.us".parse().unwrap();
        let task_client = Arc::clone(&client);
        let task = tokio::spawn(async move {
            let mut key = wa::MessageKey::default();
            key.id = Some("RECOVERED-MAPPING".into());
            key.participant = Some("15550000001@s.whatsapp.net".into());
            task_client.resolve_outgoing_addon_parent(&chat, &key).await
        });
        // The first mapping read fails (gate skipped), the second parks.
        // Recovering the flag before unparking makes the retry succeed, so
        // the mapping failure must not mask the real outcome: no secret.
        tokio::time::timeout(std::time::Duration::from_secs(10), entry.recv())
            .await
            .expect("second mapping read must park")
            .expect("entered signal");
        failing.store(false, Ordering::SeqCst);
        unpark.send(()).await.unwrap();
        let error = task.await.expect("resolve task").unwrap_err();
        assert!(
            matches!(
                error,
                crate::SendError::InvalidRequest(
                    crate::error::InvalidSendRequest::MissingMaterial(
                        crate::error::MissingMaterial::StoredMessageSecret { .. }
                    )
                )
            ),
            "a recovered mapping failure must not mask the miss, got {error:?}"
        );
    }
    #[tokio::test]
    async fn recovered_mapping_reads_the_alternate_secret() {
        let failing = Arc::new(AtomicBool::new(false));
        let gate_enabled = Arc::new(AtomicBool::new(false));
        let (unpark, parked) = async_channel::bounded(1);
        let (entered, entry) = async_channel::bounded(1);
        let (mut probe, _) = ProbeBackend::new();
        let inner = probe.backend.clone();
        probe.fail_before_method = Some(("get_pn_mapping", Arc::clone(&failing)));
        probe.gate_method = "get_pn_mapping";
        probe.gate_skip = 1;
        probe.gate_once = true;
        probe.gate_enabled = Some(Arc::clone(&gate_enabled));
        probe.gate = Some(parked);
        probe.entered = Some(entered);
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        // Startup warming runs to completion before the seed lands, so it
        // cannot cache the row and skip the backend reads below.
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !client.lid_pn_cache.startup_finished_for_tests() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("lid-pn startup warm-up must finish");
        // Seed after creation so startup cache warming cannot see the row:
        // the first mapping read must miss the cache and hit the backend.
        inner
            .put_lid_mapping(&wacore::store::traits::LidPnMappingEntry {
                lid: "10000000001".into(),
                phone_number: "15550000001".into(),
                created_at: 1,
                updated_at: 1,
                learning_source: "usync".into(),
            })
            .await
            .unwrap();
        inner
            .put_msg_secret(
                "12020700001@g.us",
                "10000000001@lid",
                "RECOVERED-ALTERNATE",
                &crate::MessageSecret::from_bytes([7u8; 32]),
            )
            .await
            .unwrap();
        failing.store(true, Ordering::SeqCst);
        gate_enabled.store(true, Ordering::SeqCst);
        let chat: Jid = "12020700001@g.us".parse().unwrap();
        let task_client = Arc::clone(&client);
        let task = tokio::spawn(async move {
            let mut key = wa::MessageKey::default();
            key.id = Some("RECOVERED-ALTERNATE".into());
            key.participant = Some("15550000001@s.whatsapp.net".into());
            task_client.resolve_outgoing_addon_parent(&chat, &key).await
        });
        // First mapping read fails (gate skipped), the retry parks and,
        // once the failure flag drops, succeeds with the alternate. The
        // secret stored under that alternate must then be read, not
        // reported missing behind the resolver's miss.
        entry.recv().await.expect("second mapping read must park");
        failing.store(false, Ordering::SeqCst);
        unpark.send(()).await.unwrap();
        let (author, secret) = task
            .await
            .expect("resolve task")
            .expect("recovered alternate secret resolves");
        assert_eq!(author.to_non_ad_string(), "15550000001@s.whatsapp.net");
        assert_eq!(secret.as_slice(), &[7u8; 32]);
    }
    #[tokio::test]
    async fn mapping_identity_change_between_reads_reads_the_new_alternate() {
        // The alternate identity is read twice in one lookup (once for the
        // alternate secret read, once for the resolver). If the mapping
        // changes in between, the recovered identity's stored secret must
        // be read instead of being skipped behind the first identity's
        // miss. The gate parks the alternate read under the first identity
        // while the test rewrites the mapping, so the change lands
        // deterministically between the two mapping reads.
        let gate_enabled = Arc::new(AtomicBool::new(false));
        let (unpark, parked) = async_channel::bounded(1);
        let (entered, entry) = async_channel::bounded(1);
        let (mut probe, _) = ProbeBackend::new();
        let inner = probe.backend.clone();
        probe.gate_method = "get_msg_secret";
        probe.gate_skip = 1;
        probe.gate_once = true;
        probe.gate_enabled = Some(Arc::clone(&gate_enabled));
        probe.gate = Some(parked);
        probe.entered = Some(entered);
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !client.lid_pn_cache.startup_finished_for_tests() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("lid-pn startup warm-up must finish");
        inner
            .put_lid_mapping(&wacore::store::traits::LidPnMappingEntry {
                lid: "10000000001".into(),
                phone_number: "15550000001".into(),
                created_at: 1,
                updated_at: 1,
                learning_source: "usync".into(),
            })
            .await
            .unwrap();
        inner
            .put_msg_secret(
                "12020700001@g.us",
                "10000000002@lid",
                "IDENTITY-CHANGE",
                &crate::MessageSecret::from_bytes([9u8; 32]),
            )
            .await
            .unwrap();
        gate_enabled.store(true, Ordering::SeqCst);
        let chat: Jid = "12020700001@g.us".parse().unwrap();
        let task_client = Arc::clone(&client);
        let task = tokio::spawn(async move {
            let mut key = wa::MessageKey::default();
            key.id = Some("IDENTITY-CHANGE".into());
            key.participant = Some("15550000001@s.whatsapp.net".into());
            task_client.resolve_outgoing_addon_parent(&chat, &key).await
        });
        tokio::time::timeout(std::time::Duration::from_secs(10), entry.recv())
            .await
            .expect("alternate read under the first identity must park")
            .expect("entered signal");
        client
            .add_lid_pn_mapping(
                "10000000002",
                "15550000001",
                wacore::types::LearningSource::Usync,
            )
            .await
            .unwrap();
        unpark.send(()).await.unwrap();
        let (author, secret) = task
            .await
            .expect("resolve task")
            .expect("secret under the recovered identity resolves");
        assert_eq!(author.to_non_ad_string(), "15550000001@s.whatsapp.net");
        assert_eq!(secret.as_slice(), &[9u8; 32]);
    }
    #[tokio::test]
    async fn alternate_failure_survives_identity_change_to_a_miss() {
        // The alternate read under the first identity fails in the store.
        // The mapping then changes, and the read under the new identity
        // succeeds but misses. That miss proves nothing about the first
        // identity (secrets are keyed by sender), so the first failure
        // must still be reported as Store, not as a missing secret.
        let failing = Arc::new(AtomicBool::new(false));
        let gate_enabled = Arc::new(AtomicBool::new(false));
        let (unpark, parked) = async_channel::bounded(1);
        let (entered, entry) = async_channel::bounded(1);
        let (mut probe, _) = ProbeBackend::new();
        let inner = probe.backend.clone();
        probe.fail_before_method = Some(("get_msg_secret", Arc::clone(&failing)));
        probe.gate_method = "get_msg_secret";
        probe.gate_skip = 1;
        probe.gate_enabled = Some(Arc::clone(&gate_enabled));
        probe.gate = Some(parked);
        probe.entered = Some(entered);
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !client.lid_pn_cache.startup_finished_for_tests() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("lid-pn startup warm-up must finish");
        inner
            .put_lid_mapping(&wacore::store::traits::LidPnMappingEntry {
                lid: "10000000001".into(),
                phone_number: "15550000001".into(),
                created_at: 1,
                updated_at: 1,
                learning_source: "usync".into(),
            })
            .await
            .unwrap();
        gate_enabled.store(true, Ordering::SeqCst);
        let chat: Jid = "12020700001@g.us".parse().unwrap();
        let task_client = Arc::clone(&client);
        let task = tokio::spawn(async move {
            let mut key = wa::MessageKey::default();
            key.id = Some("ALTERNATE-FAIL-SURVIVES".into());
            key.participant = Some("15550000001@s.whatsapp.net".into());
            task_client.resolve_outgoing_addon_parent(&chat, &key).await
        });
        // First park: alternate read under the first identity. Fail it,
        // rewrite the mapping, then release.
        tokio::time::timeout(std::time::Duration::from_secs(10), entry.recv())
            .await
            .expect("alternate read under first identity must park")
            .expect("entered signal");
        failing.store(true, Ordering::SeqCst);
        client
            .add_lid_pn_mapping(
                "10000000002",
                "15550000001",
                wacore::types::LearningSource::Usync,
            )
            .await
            .unwrap();
        unpark.send(()).await.unwrap();
        // Second park: alternate read under the recovered identity.
        // Let it succeed (as a miss): the first identity's failure must
        // survive it.
        tokio::time::timeout(std::time::Duration::from_secs(10), entry.recv())
            .await
            .expect("alternate read under second identity must park")
            .expect("entered signal");
        failing.store(false, Ordering::SeqCst);
        unpark.send(()).await.unwrap();
        let error = task.await.expect("resolve task").unwrap_err();
        assert!(
            matches!(error, crate::SendError::Store(_)),
            "a miss under another identity must not hide the failed read, got {error:?}"
        );
    }
}
