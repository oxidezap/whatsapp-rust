//! Core incoming-message pipeline: classify, decrypt and process.
use wacore::types::byte_roles::IdentityKeyBytes;

use super::*;
use crate::client::PermitSuspension;
use smallvec::SmallVec;
use wacore::telemetry::LiveAdmissionRefusal;
use wacore_binary::diagnostics::{ObservedId, ProtocolText};
use wacore_binary::jid::ObservedJid;

#[derive(Debug, thiserror::Error)]
enum CompanionCertificateError {
    #[error("companion message omits ADV certificate")]
    Missing,
    #[error("companion message ADV validation failed")]
    Invalid,
}

#[derive(Debug)]
enum CompanionAccountRecheckError {
    StaleGeneration,
    Unavailable,
    Rejected(usize),
}

enum RetainedFlushFailure {
    Reconnected,
    Undurable,
}

/// Parsed session envelope with explicit retry/ownership semantics.
///
/// Pre-key payloads are the large history-sync path and can safely donate
/// their uniquely-owned wire allocation after authentication. Ordinary Signal
/// messages retain their ciphertext because identity and PN/LID recovery may
/// need to retry them after a successful cryptographic decrypt.
enum ParsedSessionMessage {
    Retained(CiphertextMessage),
    Consumable(OwnedCiphertextMessage),
}

impl ParsedSessionMessage {
    fn is_available(&self) -> bool {
        match self {
            Self::Retained(_) => true,
            Self::Consumable(message) => message.is_available(),
        }
    }
}

/// Append to one of the three per-kind enc buckets, allocating that bucket only
/// once it actually receives a payload.
///
/// A stanza's enc nodes are overwhelmingly all one kind, so reserving all three
/// buckets up front spent two allocations per message on buffers that stayed
/// empty for their whole lifetime. Reserving the stanza's full enc count on the
/// first push keeps a mixed stanza at one allocation per non-empty bucket,
/// exactly as before.
fn push_enc_payload(bucket: &mut Vec<EncPayload>, stanza_enc_count: usize, payload: EncPayload) {
    if bucket.capacity() == 0 {
        bucket.reserve_exact(stanza_enc_count);
    }
    bucket.push(payload);
}

/// A `StdRng` that seeds itself on first draw.
///
/// The decrypt loop needs a CSPRNG only on the DH-ratchet step, which most
/// stanzas never take; an eagerly seeded `StdRng` pulled 32 bytes of entropy
/// and ran a ChaCha key schedule per stanza for a generator that was then
/// dropped unused. `ThreadRng` would avoid the seeding but is `!Send`, and
/// this lives across the awaits of a spawned lane worker.
#[derive(Default)]
struct LazyStdRng(Option<rand::rngs::StdRng>);

impl LazyStdRng {
    #[inline]
    fn get(&mut self) -> &mut rand::rngs::StdRng {
        self.0
            .get_or_insert_with(rand::make_rng::<rand::rngs::StdRng>)
    }
}

impl rand::TryRng for LazyStdRng {
    type Error = std::convert::Infallible;

    #[inline]
    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        self.get().try_next_u32()
    }

    #[inline]
    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        self.get().try_next_u64()
    }

    #[inline]
    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Self::Error> {
        self.get().try_fill_bytes(dst)
    }
}

impl rand::TryCryptoRng for LazyStdRng {}

async fn decrypt_session_message(
    message: &mut ParsedSessionMessage,
    signal_address: &wacore::libsignal::protocol::ProtocolAddress,
    adapter: &mut crate::store::signal_adapter::SignalProtocolStoreAdapter,
    rng: &mut LazyStdRng,
    client: &Client,
) -> Result<DecryptionResult, SignalProtocolError> {
    let _kyber_guard = if matches!(
        message,
        ParsedSessionMessage::Consumable(message) if message.has_kyber_prekey()
    ) {
        Some(client.signal_cache.lock_kyber_receive().await)
    } else {
        None
    };
    let crypto_provider = client.runtime.crypto_provider();
    match (message, crypto_provider.as_deref()) {
        (ParsedSessionMessage::Retained(message), Some(provider)) => {
            wacore::libsignal::protocol::message_decrypt_with_provider(
                provider,
                message,
                signal_address,
                &mut adapter.session_store,
                &mut adapter.identity_store,
                &mut adapter.pre_key_store,
                &adapter.signed_pre_key_store,
                rng,
                UsePQRatchet::No,
            )
            .await
        }
        (ParsedSessionMessage::Consumable(message), Some(provider)) => {
            wacore::libsignal::protocol::message_decrypt_owned_with_provider(
                provider,
                message,
                signal_address,
                &mut adapter.session_store,
                &mut adapter.identity_store,
                &mut adapter.pre_key_store,
                &adapter.signed_pre_key_store,
                rng,
                UsePQRatchet::No,
            )
            .await
        }
        (ParsedSessionMessage::Retained(message), None) => {
            message_decrypt(
                message,
                signal_address,
                &mut adapter.session_store,
                &mut adapter.identity_store,
                &mut adapter.pre_key_store,
                &adapter.signed_pre_key_store,
                rng,
                UsePQRatchet::No,
            )
            .await
        }
        (ParsedSessionMessage::Consumable(message), None) => {
            message_decrypt_owned(
                message,
                signal_address,
                &mut adapter.session_store,
                &mut adapter.identity_store,
                &mut adapter.pre_key_store,
                &adapter.signed_pre_key_store,
                rng,
                UsePQRatchet::No,
            )
            .await
        }
    }
}

fn wasa_receive_commit_failed(error: &SignalProtocolError) -> bool {
    matches!(
        error,
        SignalProtocolError::ApplicationCallbackError(msg_secret::WASA_RECEIVE_COMMIT, _)
    )
}

/// A durable anchor failure leaves the receive uncommitted and the
/// ciphertext unjudged, so the stanza must stay recoverable instead of
/// taking the terminal catch-all NACK.
fn pq_anchor_write_failed(error: &SignalProtocolError) -> bool {
    matches!(
        error,
        SignalProtocolError::BackendError("load account anchor" | "store account anchor", _)
    )
}

pub(super) struct PlaintextSlot<'a> {
    pub index: usize,
    pub annotations: EncNodeAnnotations<'a>,
    pub producer: raw_pending::StanzaOrigin,
    pub receipt: Option<Arc<live_retention::ReceiptScope>>,
    // True when this slot replays retained plaintext instead of genuine
    // first decryption. History slot completion keys on it, so a replay
    // cannot complete an ask made after the first answer.
    pub history_replay: bool,
}

#[inline(never)]
fn poll_inbound_phase<F: Future>(
    future: std::pin::Pin<&mut F>,
    cx: &mut std::task::Context<'_>,
) -> std::task::Poll<F::Output> {
    future.poll(cx)
}

#[inline(never)]
fn defer_plaintext(
    deferred: &mut Vec<DeferredPlaintext>,
    enc_type: &'static str,
    plaintext: bytes::Bytes,
    padding_version: u8,
    enc_index: usize,
    annotations: EncNodeAnnotations<'_>,
) {
    deferred.push(DeferredPlaintext {
        enc_type,
        plaintext,
        padding_version,
        enc_index,
        state: annotations.state.map(str::to_owned),
        session_type: annotations.session_type.map(str::to_owned),
    });
}

#[derive(Default)]
struct IncomingAccountFence {
    guard: Option<async_lock::MutexGuardArc<()>>,
    retired: bool,
    address: Option<wacore::libsignal::protocol::ProtocolAddress>,
}

#[derive(Default)]
struct GroupBatchOutcome {
    expired_only: bool,
    skdm_only: bool,
    unanswered_validation_failure: Option<NackReason>,
    retry_reason: Option<RetryReason>,
    device_sync_binding: Option<(Option<Jid>, u64)>,
}

#[derive(thiserror::Error)]
enum CompanionValidationError {
    #[error("{0}")]
    Store(#[from] wacore::store::error::StoreError),
    #[error("{0}")]
    CachedAdv(#[from] crate::prekeys::CachedAdvIdentityError),
    #[error("{0}")]
    AdvBootstrap(#[from] crate::prekeys::AdvBootstrapError),
    #[error("{0}")]
    Certificate(#[from] CompanionCertificateError),
    #[error("companion account identity unavailable after locking")]
    AccountIdentityUnavailableAfterLock,
}

impl std::fmt::Debug for CompanionValidationError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

#[derive(thiserror::Error)]
pub(crate) enum PlaintextHandleError {
    #[error("{0}")]
    Padding(#[from] wacore::messages::PaddingError),
    #[error("{0}")]
    Decode(#[from] wacore::messages::PlaintextDecodeError),
    #[error("{0}")]
    InvalidEncIndex(#[from] std::num::TryFromIntError),
    #[error("{0}")]
    Signal(#[from] crate::features::SignalError),
}

impl std::fmt::Debug for PlaintextHandleError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

/// Values of the `<unavailable>` `type` attribute that WA Web's parser
/// flags separately. `sender_drop` is the ACP fanout. It stays internal
/// because the public `UnavailableType` event payload has no ACP arm, so a
/// `sender_drop` stub still reports as `Unknown` there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, wacore::WireEnum)]
enum UnavailableFanoutAttr {
    #[wire_default]
    #[wire = "unknown"]
    Unknown,
    #[wire = "view_once"]
    ViewOnce,
    #[wire = "sender_drop"]
    SenderDrop,
}

impl Client {
    async fn preseed_sender_retry_count(&self, info: &MessageInfo, sender_count: u8) {
        if sender_count == 0 {
            return;
        }
        let cache_key = self
            .make_retry_cache_key(&info.source.chat, &info.id, &info.source.sender)
            .await;
        self.preseed_retry_count(&cache_key, sender_count).await;
        log::debug!(
            "[msg:{}] Sender retry count {} pre-seeded into cache",
            ObservedId::new(info.id.as_str()),
            sender_count
        );
    }

    /// The session a pairwise message decrypts in. A status scope wins;
    /// otherwise an `<enc session_type="pq">` selects the PQ session
    /// (`WAWebHandleMsg`). Decryption is not gated on the PQ policy, so a
    /// peer that used one of our Kyber keys can always reach us.
    async fn incoming_signal_address(
        &self,
        info: &MessageInfo,
        sender: &Jid,
        payloads: &[EncPayload],
    ) -> wacore::libsignal::protocol::ProtocolAddress {
        let ordinary = sender.to_protocol_address();
        if !info.uses_status_session(3) {
            if payloads
                .iter()
                .any(|payload| payload.session_type.as_deref() == Some("pq"))
                && let Some(pq) = wacore::types::jid::pq_session_address(&ordinary)
            {
                return pq;
            }
            return ordinary;
        }
        let state = self
            .ab_props
            .get_int(wacore::iq::abprops::web::STATUS_INFRA_1_1_SESSION_SPLIT)
            .await;
        if info.uses_status_session(state) {
            wacore::types::jid::status_session_address(&ordinary).unwrap_or(ordinary)
        } else {
            ordinary
        }
    }

    #[cfg(test)]
    async fn validate_incoming_companion_identity(
        &self,
        sender: &Jid,
        certificate: Option<&[u8]>,
        identity: &IdentityKeyBytes,
    ) -> Result<(), CompanionValidationError> {
        self.validate_incoming_companion_identity_at_address(
            sender,
            &sender.to_protocol_address(),
            certificate,
            identity,
        )
        .await
    }

    #[cfg(test)]
    async fn validate_incoming_companion_identity_at_address(
        &self,
        sender: &Jid,
        address: &wacore::libsignal::protocol::ProtocolAddress,
        certificate: Option<&[u8]>,
        identity: &IdentityKeyBytes,
    ) -> Result<(), CompanionValidationError> {
        self.validate_incoming_companion_identity_inner(
            sender,
            address,
            certificate,
            identity,
            false,
        )
        .await
    }

    /// Find the first unverifiable companion prekey before acquiring a processing permit.
    async fn preflight_incoming_companion_identity(
        &self,
        sender: &Jid,
        address: &wacore::libsignal::protocol::ProtocolAddress,
        certificate: Option<&[u8]>,
        payloads: &[EncPayload],
    ) -> Option<usize> {
        self.preflight_incoming_companion_identity_inner(
            sender,
            address,
            certificate,
            payloads,
            false,
        )
        .await
    }

    /// Validate prekey certificates without advancing sessions; account-locked callers use cached trust only.
    async fn preflight_incoming_companion_identity_inner(
        &self,
        sender: &Jid,
        address: &wacore::libsignal::protocol::ProtocolAddress,
        certificate: Option<&[u8]>,
        payloads: &[EncPayload],
        account_locked: bool,
    ) -> Option<usize> {
        if sender.device == 0 {
            return None;
        }
        for payload in payloads {
            if payload.enc_type != EncType::PreKeyMessage {
                continue;
            }
            let Ok(message) = PreKeySignalMessage::try_from(payload.ciphertext.clone()) else {
                continue;
            };
            let identity = IdentityKeyBytes::from_bytes(
                *message.identity_key().public_key().public_key_bytes(),
            );
            drop(message);
            let validation = self
                .validate_incoming_companion_identity_inner(
                    sender,
                    address,
                    certificate,
                    &identity,
                    account_locked,
                )
                .await;
            if validation.is_err() {
                return Some(payload.enc_index);
            }
        }
        None
    }

    async fn validate_incoming_companion_identity_inner(
        &self,
        sender: &Jid,
        address: &wacore::libsignal::protocol::ProtocolAddress,
        certificate: Option<&[u8]>,
        identity: &IdentityKeyBytes,
        account_locked: bool,
    ) -> Result<(), CompanionValidationError> {
        let backend = self
            .persistence_manager
            .get_device_snapshot()
            .backend
            .clone();
        match self.signal_cache.get_identity(address, &*backend).await? {
            Some(known) if known.as_ref() == identity.as_bytes() as &[u8] => return Ok(()),
            None => {
                let ordinary = sender.to_protocol_address();
                if address != &ordinary
                    && self
                        .signal_cache
                        .get_identity(&ordinary, &*backend)
                        .await?
                        .is_some_and(|known| known.as_ref() == identity.as_bytes() as &[u8])
                {
                    return Ok(());
                }
            }
            // A conflicting scoped identity must be authenticated again. A
            // stale ordinary identity cannot authorize rolling this scope back.
            Some(_) => {}
        }
        let certificate = certificate.ok_or(CompanionCertificateError::Missing)?;
        let primary = if account_locked {
            self.cached_adv_account_identity(sender)
                .await?
                .ok_or(CompanionValidationError::AccountIdentityUnavailableAfterLock)?
        } else {
            self.ensure_adv_account_identity(sender).await?
        };
        if wacore::adv::validate_adv_with_identity_key(
            certificate,
            identity,
            Some(&primary),
            sender,
        ) != wacore::adv::AdvValidation::Valid
        {
            return Err(CompanionCertificateError::Invalid.into());
        }
        Ok(())
    }

    #[cfg(test)]
    async fn lock_incoming_companion_account(
        &self,
        sender: &Jid,
        address: &wacore::libsignal::protocol::ProtocolAddress,
        certificate: Option<&[u8]>,
        payloads: &[EncPayload],
    ) -> Result<IncomingAccountFence, CompanionAccountRecheckError> {
        self.recheck_incoming_companion_account(
            sender,
            address,
            certificate,
            payloads,
            self.connection_generation.load(Ordering::Acquire),
        )
        .await
    }

    /// Recheck prekeys after cold bootstrap and fence every companion decrypt:
    /// even a regular msg saves identity before committing its session checkout.
    async fn recheck_incoming_companion_account(
        &self,
        sender: &Jid,
        address: &wacore::libsignal::protocol::ProtocolAddress,
        certificate: Option<&[u8]>,
        payloads: &[EncPayload],
        lane_generation: u64,
    ) -> Result<IncomingAccountFence, CompanionAccountRecheckError> {
        if sender.device == 0 || payloads.is_empty() {
            return Ok(IncomingAccountFence {
                address: Some(address.clone()),
                ..Default::default()
            });
        }
        let guard = self.lock_companion_account(sender).await;
        if self.connection_generation.load(Ordering::Acquire) != lane_generation {
            return Err(CompanionAccountRecheckError::StaleGeneration);
        }
        for payload in payloads
            .iter()
            .filter(|payload| payload.enc_type == EncType::PreKeyMessage)
        {
            if let Ok(message) = PreKeySignalMessage::try_from(payload.ciphertext.clone()) {
                let identity = IdentityKeyBytes::from_bytes(
                    *message.identity_key().public_key().public_key_bytes(),
                );
                let validation = self
                    .validate_incoming_companion_identity_inner(
                        sender,
                        address,
                        certificate,
                        &identity,
                        true,
                    )
                    .await;
                if self.connection_generation.load(Ordering::Acquire) != lane_generation {
                    return Err(CompanionAccountRecheckError::StaleGeneration);
                }
                validation.map_err(|error| {
                    if matches!(error, CompanionValidationError::Certificate(_)) {
                        CompanionAccountRecheckError::Rejected(payload.enc_index)
                    } else {
                        CompanionAccountRecheckError::Unavailable
                    }
                })?;
            }
        }
        Ok(IncomingAccountFence {
            guard,
            retired: false,
            address: Some(address.clone()),
        })
    }

    #[inline(never)]
    pub(super) fn stage_retained_plaintext(
        &self,
        info: &Arc<MessageInfo>,
        producer: raw_pending::StanzaOrigin,
        slot: (usize, &'static str, u8),
        plaintext: &bytes::Bytes,
    ) {
        if self.inbound_journal_enabled() {
            self.inbound_commit_batch.live_retention.stage_owned(
                info,
                producer,
                slot,
                plaintext.clone(),
            );
        }
    }

    #[inline(never)]
    pub(super) fn finish_retained_raw(&self, origin: raw_pending::DeliveryOrigin) {
        if self.inbound_journal_enabled() {
            self.inbound_commit_batch.live_retention.finish_raw(origin);
        }
    }

    /// Test and bench convenience: scope to the current generation. Production
    /// inbound traffic always goes through the chat-lane worker, which passes
    /// its own spawn generation.
    #[cfg(any(test, feature = "bench-harness"))]
    pub(crate) async fn handle_incoming_message(self: Arc<Self>, node: Arc<OwnedNodeRef>) {
        let generation = self.connection_generation.load(Ordering::Acquire);
        let shutdown = self.connection_shutdown_signal();
        self.handle_incoming_message_scoped(node, generation, shutdown)
            .await
    }

    /// `lane_generation` is the generation the CALLER validated (the chat-lane
    /// worker's spawn generation) — not re-read here, so a teardown bump that
    /// lands mid-classification still trips the post-permit re-check instead
    /// of being absorbed into a fresher capture.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.recv.incoming", level = "debug", skip_all)
    )]
    pub(crate) async fn handle_incoming_message_scoped(
        self: Arc<Self>,
        node: Arc<OwnedNodeRef>,
        lane_generation: u64,
        shutdown: wacore::runtime::ShutdownSignal,
    ) {
        // Classification is not side-effect-free (newsletter dispatch,
        // unavailable-only acks, PDO scheduling), so a stale stanza must be
        // dropped BEFORE it — this pairs with the post-permit re-check, which
        // covers a bump landing between here and the decrypt.
        if self.connection_generation.load(Ordering::Acquire) != lane_generation {
            log::debug!(
                "Connection torn down before classification; leaving the stanza for redelivery"
            );
            return;
        }
        // Phase 1: classify borrows the node tree, extracts owned payloads, returns quickly.
        // Phase 2: process_classified_message holds no node borrows across heavy .await points,
        // keeping the async state machine small.
        let classified = match self
            .classify_incoming_message_scoped(&node, lane_generation, shutdown)
            .await
        {
            Some(c) => c,
            None => return,
        };
        // node is no longer borrowed here -- drop it before the heavy phase
        drop(node);
        self.process_classified_message(classified, lane_generation)
            .await;
    }

    #[cfg(test)]
    pub(crate) async fn classify_incoming_message(
        self: &Arc<Self>,
        node: &OwnedNodeRef,
    ) -> Option<ClassifiedMessage> {
        let generation = self.connection_generation.load(Ordering::Acquire);
        let shutdown = self.connection_shutdown_signal();
        self.classify_incoming_message_scoped(node, generation, shutdown)
            .await
    }

    /// Classification scoped to the lane that queued the stanza. The
    /// generation and shutdown signal are the lane worker's own, captured
    /// when it dequeued the message, so a reset between classification and
    /// any response cannot swap in a replacement connection's scope.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.recv.classify", level = "debug", skip_all)
    )]
    pub(crate) async fn classify_incoming_message_scoped(
        self: &Arc<Self>,
        node: &OwnedNodeRef,
        lane_generation: u64,
        shutdown: wacore::runtime::ShutdownSignal,
    ) -> Option<ClassifiedMessage> {
        let nr = node.get();
        let classification_generation = lane_generation;

        // The `<enc>` nodes are enumerated before the parse so the media type
        // they declare lands on `MessageInfo` while it is still owned. Every
        // holder of the Arc -- a custom enc handler, a per-node failure event,
        // the classified message -- then sees the same finished struct, which
        // finishing the field after the decrypt loop could not promise.
        let own_jid = nr
            .get_optional_child("participants")
            .and_then(|_| self.pn());
        // Four inline slots: a fan-out addressed to us carries one `<enc>` per
        // copy we can read (pkmsg/msg, plus the media-type variants), so the
        // stanza shapes that actually reach here never spill to the heap.
        let mut all_enc_nodes: SmallVec<[&NodeRef<'_>; 4]> = SmallVec::new();
        let mut media_type: Option<crate::types::message::EncMediaType> = None;
        for enc_node in message_enc_nodes_for_device(nr, own_jid.as_ref()) {
            // The declared media type belongs to the message, not to a device
            // copy, so the first `<enc>` carrying one settles it for the whole
            // stanza and a divergent later value is dropped.
            if media_type.is_none()
                && let Some(value) = enc_node.attrs().optional_string("mediatype")
            {
                media_type = Some(crate::types::message::EncMediaType::from(value.as_ref()));
            }
            all_enc_nodes.push(enc_node);
        }

        let info = match self.parse_message_info(nr).await {
            Ok(mut info) => {
                info.media_type = media_type;
                if info.is_status_stanza || info.source.chat.is_status_broadcast() {
                    let hide = all_enc_nodes.iter().any(|enc| {
                        enc.attrs().optional_string("decrypt-fail").as_deref() == Some("hide")
                    });
                    let mode = if hide {
                        crate::types::events::DecryptFailMode::Hide
                    } else {
                        crate::types::events::DecryptFailMode::Show
                    };
                    let can_nack = wacore::types::message::envelope_is_coherent(
                        info.r#type.as_ref(),
                        info.meta_info.as_deref().and_then(|meta| meta.poll_type),
                        mode,
                    );
                    info.meta_info
                        .get_or_insert_with(Default::default)
                        .status_can_nack = can_nack;
                }
                Arc::new(info)
            }
            Err(error) => {
                // The common view retains protocol context without quoting
                // rejected attributes or eagerly formatting identifiers.
                log::warn!(
                    "Failed to parse message info: {}; {}",
                    wacore::diagnostics::ErrorSummary(&error),
                    crate::logging::StanzaSummary::from(nr)
                );
                self.spawn_stanza_nack(nr, NackReason::ParsingError, None);
                return None;
            }
        };

        if info.is_status_stanza {
            let is_user = |jid: &Jid| {
                !jid.user.is_empty()
                    && (jid.server.is_pn_family() || jid.server.is_lid_family() || jid.is_bot())
            };
            let from = nr.attrs().optional_jid("from");
            let recipient = nr.attrs().optional_jid("recipient");
            let invalid_address = !is_user(&info.source.sender)
                || from.as_ref().is_none_or(|from| {
                    from.user.is_empty()
                        || (!is_user(from)
                            && !from.is_group()
                            && from.server != wacore_binary::Server::Broadcast)
                })
                || (nr.get_attr("recipient").is_some()
                    && (!info.source.is_from_me
                        || recipient
                            .as_ref()
                            .is_none_or(|recipient| !is_user(recipient))));
            // Web's incomingMsgParser calls contentBytes() for every enc before
            // processing any slot; a missing binary rejects the whole envelope.
            let malformed_payload = nr.get_optional_child("plaintext").is_some()
                || (all_enc_nodes.is_empty() && nr.get_optional_child("unavailable").is_none())
                || all_enc_nodes.iter().any(|enc| {
                    !matches!(
                        enc.attrs().optional_string("type").as_deref(),
                        Some("msg" | "pkmsg" | "skmsg" | "msmsg")
                    ) || enc.content_bytes().is_none()
                });
            let reason = if malformed_payload || invalid_address {
                Some(NackReason::ParsingError)
            } else if info.r#type.as_ref().is_none_or(|kind| {
                matches!(kind, crate::types::message::StanzaMessageType::Unknown(_))
            }) {
                Some(NackReason::UnrecognizedStanzaType)
            } else if nr
                .attrs()
                .optional_string("t")
                .is_none_or(|t| t.parse::<u64>().is_err())
            {
                Some(NackReason::ParsingError)
            } else {
                None
            };
            if let Some(reason) = reason {
                self.spawn_stanza_nack(nr, reason, None);
                return None;
            }
        }

        // Web's parser rejects hosted participants in broadcasts/groups. The
        // hosted Signal-address exception applies to valid direct contexts;
        // it is not permission to admit an invalid hosted status participant.
        if info.source.sender.is_hosted()
            && (info.source.chat.is_status_broadcast()
                || (info.is_status_stanza && info.source.is_group))
        {
            self.spawn_stanza_nack(nr, NackReason::InvalidHostedCompanionStanza, None);
            return None;
        }

        // Newsletters use <plaintext> instead of <enc> because they are not E2E encrypted.
        // This branch owns their transport ack: dispatch cancelled the generic
        // enqueue ack, so the ack goes out only after handling reaches a
        // terminal outcome, and never for a retired generation. A withheld
        // ack leaves the stanza for server redelivery. Eligibility stays
        // pinned to the dispatch predicate, so a stanza whose parsed chat is
        // a newsletter only through our own from plus a recipient attr gets
        // no ack, exactly as it got no generic ack before.
        if info.source.chat.is_newsletter() {
            let acknowledge = self.handle_newsletter_message(nr, &info, &shutdown).await;
            let eligible = Self::should_ack_stanza(
                wacore::stanza::wire_tags::StanzaTag::try_from(nr.tag.as_ref()).ok(),
                nr,
            );
            if acknowledge
                && eligible
                && self.connection_generation.load(Ordering::Acquire) == classification_generation
            {
                let offline = self
                    .offline_batch
                    .track_extra_ack(classification_generation, nr);
                self.maybe_deferred_ack_borrowed(node, &shutdown, offline)
                    .await;
            }
            return None;
        }

        self.cache_lid_pn_from_message(
            &info.source.sender,
            info.source.sender_alt.as_ref(),
            info.is_offline,
        )
        .await;
        if info.source.is_self_fanout() {
            self.cache_lid_pn_from_message(
                &info.source.chat,
                info.source.recipient_alt.as_ref(),
                info.is_offline,
            )
            .await;
        }
        let sender_encryption_jid = self.resolve_encryption_jid(&info.source.sender).await;
        let ack_recipient = if info.source.recipient.is_none() {
            nr.attrs().optional_jid("recipient")
        } else {
            None
        };

        let unavailable_node = nr.get_optional_child("unavailable");

        if all_enc_nodes.is_empty() && unavailable_node.is_none() {
            log::warn!(
                "[msg:{}] Received non-newsletter message without <enc> child: {}",
                ObservedId::new(info.id.as_str()),
                ProtocolText::new(nr.tag.as_ref())
            );
            // Classic statuses bypass the dispatcher's generic ACK. Web rejects
            // a status without locally selected enc/unavailable content before
            // decryption, so this early return must own its parsing NACK too.
            if info.source.chat.is_status_broadcast()
                && !info.is_status_stanza
                && self.connection_generation.load(Ordering::Acquire) == classification_generation
            {
                self.spawn_stanza_nack(nr, NackReason::ParsingError, None);
            }
            return None;
        }

        if let Some(unavailable) = unavailable_node
            && all_enc_nodes.is_empty()
        {
            // WA Web skips placeholder resend for bot, hosted, view-once and
            // ACP fanouts, because the phone will not share that content with
            // a companion. Detect them as its parser does and ack directly,
            // still dispatching the event. Sender_drop has no public event
            // arm, so it reports as Unknown. A plain fanout stays recoverable.
            let is_bot = nr.get_optional_child("bot").is_some();
            // `hosted` is a wire boolean (server sends "true"/"1"), so coerce it
            // instead of matching one spelling and misclassifying the rest.
            let is_hosted = unavailable.attrs().optional_bool("hosted");
            let unavailable_attr = unavailable
                .get_attr("type")
                .map(|v| v.as_str())
                .as_deref()
                .and_then(|value| UnavailableFanoutAttr::try_from(value).ok())
                .unwrap_or_default();
            let is_view_once = unavailable_attr == UnavailableFanoutAttr::ViewOnce;
            let is_sender_drop = unavailable_attr == UnavailableFanoutAttr::SenderDrop;
            let unavailable_type = crate::types::events::UnavailableType::from_fanout_flags(
                is_bot,
                is_hosted,
                is_view_once,
            );
            // WA Web ranks ACP after bot, hosted and view_once. A bot or
            // hosted marker already makes the subtype unrecoverable, and one
            // `type` attr cannot be both view_once and sender_drop, so this
            // OR keeps that precedence for the event type above.
            let unrecoverable = unavailable_type.is_unrecoverable_fanout() || is_sender_drop;

            if unrecoverable {
                log::info!(
                    "[msg:{}] Message has unrecoverable <unavailable> child (type: {:?}, attr: {:?}); \
                     skipping futile PDO placeholder-resend and acking directly",
                    ObservedId::new(info.id.as_str()),
                    unavailable_type,
                    unavailable_attr,
                );
            } else {
                log::info!(
                    "[msg:{}] Message has <unavailable> child (type: {:?}, attr: {:?}), requesting from phone via PDO",
                    ObservedId::new(info.id.as_str()),
                    unavailable_type,
                    unavailable_attr,
                );
            }

            self.dispatch_undecryptable_event(
                Arc::clone(&info),
                true,
                unavailable_type,
                crate::types::events::DecryptFailMode::Show,
            )
            .await;
            let client = Arc::clone(self);
            let info2 = Arc::clone(&info);
            self.outbound_flush.spawn(&*self.runtime, async move {
                // Unrecoverable fanouts have no content the phone will resend, so
                // ack directly. Otherwise PDO is the only recovery (no retry
                // receipt): ack only once the request is out, or skipped as
                // ancient, so a transient send failure leaves it queued.
                let should_ack = if unrecoverable {
                    true
                } else {
                    client.run_pdo_request(&info2).await
                };
                if should_ack {
                    client
                        .send_transport_ack(&info2, ack_recipient.as_ref())
                        .await;
                }
            });
            return None;
        }

        let mut session_payloads = Vec::new();
        let mut group_payloads = Vec::new();
        let mut bot_payloads = Vec::new();
        let mut max_sender_retry_count = 0;
        let mut enc_hide_fail = None;
        let mut had_unknown_enc = false;
        let mut had_custom_handler = false;

        // Custom enc handlers are set once at Bot::build and immutable after, so
        // read the map lock-free once instead of acquiring an async RwLock guard
        // per enc node. `None` (the common zero-handler bot) skips the lookup.
        let custom_enc_handlers = self.custom_enc_handlers.as_ref();

        for (enc_index, enc_node) in all_enc_nodes.iter().enumerate() {
            max_sender_retry_count = max_sender_retry_count.max(sender_retry_count(enc_node));

            // Parse decrypt-fail attribute (WA Web: e.maybeAttrString("decrypt-fail") === "hide").
            // Any `<enc>` that hides settles it. The stanza's `<meta>` speaks only
            // when none of them carries a value, the fallback whatsmeow applies.
            if let Some(mode) = enc_node.get_attr("decrypt-fail") {
                enc_hide_fail = Some(enc_hide_fail == Some(true) || *mode == "hide");
            }

            let enc_type = match enc_node.attrs().optional_string("type") {
                Some(t) => t,
                None => {
                    log::warn!("Enc node missing 'type' attribute, skipping");
                    self.report_raw_enc_decrypt_failure(
                        &info,
                        enc_index,
                        None,
                        EncDecryptFailureReason::MalformedNode,
                    );
                    had_unknown_enc = true;
                    continue;
                }
            };

            if let Some(handler) =
                custom_enc_handlers.and_then(|m| m.get(enc_type.as_ref()).cloned())
            {
                let handler_clone = handler;
                let client_clone = self.clone();
                let info_arc = Arc::clone(&info);
                // Custom enc handlers take &Node (public API); convert from NodeRef here.
                let enc_node_owned = (*enc_node).to_owned();
                let enc_type_owned = enc_type.to_string();

                self.runtime
                    .spawn(Box::pin(async move {
                        if let Err(e) = handler_clone
                            .handle(client_clone, &enc_node_owned, &info_arc)
                            .await
                        {
                            log::warn!(
                                "Custom handler for enc type '{}' failed: {e:?}",
                                enc_type_owned
                            );
                        }
                    }))
                    .detach();
                had_custom_handler = true;
                continue;
            }

            // `had_unknown_enc` means "produced no usable payload": either the
            // type is unrecognized or it's known but the body is empty.
            // Either way the stanza needs the fallback ack or the server replays.
            let Some(parsed_enc_type) = EncType::from_wire(enc_type.as_ref()) else {
                log::warn!("Enc node has unknown type: {enc_type}");
                self.report_raw_enc_decrypt_failure(
                    &info,
                    enc_index,
                    Some(enc_type.as_ref()),
                    EncDecryptFailureReason::UnsupportedEncType,
                );
                had_unknown_enc = true;
                continue;
            };

            let payload =
                match EncPayload::from_owned_node(node, enc_node, enc_index, parsed_enc_type) {
                    Some(p) => p,
                    None => {
                        log::warn!("Enc node {enc_type} has no content");
                        self.report_raw_enc_decrypt_failure(
                            &info,
                            enc_index,
                            Some(enc_type.as_ref()),
                            EncDecryptFailureReason::MalformedNode,
                        );
                        had_unknown_enc = true;
                        continue;
                    }
                };

            let bucket = if payload.enc_type.is_bot_secret() {
                &mut bot_payloads
            } else if payload.enc_type.is_session() {
                &mut session_payloads
            } else {
                &mut group_payloads
            };
            push_enc_payload(bucket, all_enc_nodes.len(), payload);
        }

        // WA Web diagnostic: validate skmsg is not first in multi-enc messages.
        if !session_payloads.is_empty()
            && !group_payloads.is_empty()
            && all_enc_nodes.first().is_some_and(|n| {
                n.get_attr("type")
                    .map(|v| v.as_str())
                    .is_some_and(|s| s == EncType::SenderKey.as_wire_str())
            })
        {
            log::error!(
                "[msg:{}] Protocol violation: skmsg is first in multi-enc message from {}. \
                 Expected pkmsg/msg first (containing SKDM).",
                ObservedId::new(info.id.as_str()),
                info.source.sender.observe()
            );
        }

        // Unknown-only stanzas have no built-in decrypt work. Ack from `nr`
        // so `recipient` survives. Skip when any
        // bucket has usable payloads (including msmsg) so the regular dispatch
        // path runs and the valid enc still decrypts.
        if session_payloads.is_empty()
            && group_payloads.is_empty()
            && bot_payloads.is_empty()
            && had_unknown_enc
            && !had_custom_handler
        {
            log::info!(
                "[msg:{}] All enc payloads unrecognized; transport-acking to drop from offline queue",
                ObservedId::new(info.id.as_str())
            );
            if self.connection_generation.load(Ordering::Acquire) == classification_generation {
                self.spawn_node_transport_ack(nr).await;
            }
            return None;
        }

        // Preserve the classic status fallback for empty/custom-only payloads.
        // Supported encrypted content instead owns its response below.
        if info.source.chat.is_status_broadcast()
            && !info.is_status_stanza
            && session_payloads.is_empty()
            && group_payloads.is_empty()
            && bot_payloads.is_empty()
        {
            if self.connection_generation.load(Ordering::Acquire) == classification_generation {
                self.spawn_node_transport_ack(nr).await;
            }
            return None;
        }

        Some(ClassifiedMessage {
            device_identity: nr
                .get_optional_child("device-identity")
                .and_then(NodeRef::content_bytes)
                .map(|bytes| node.slice_bytes(bytes)),
            info,
            sender_encryption_jid,
            session_payloads,
            group_payloads,
            bot_payloads,
            had_custom_handler,
            max_sender_retry_count,
            decrypt_fail_mode: if enc_hide_fail
                .unwrap_or_else(|| wacore::message_processing::meta_hides_decrypt_failure(nr))
            {
                crate::types::events::DecryptFailMode::Hide
            } else {
                crate::types::events::DecryptFailMode::Show
            },
            ack_recipient,
        })
    }

    /// Report every payload of an abandoned stanza as not attempted, before
    /// bailing. Classification already reported any node it set aside: staying
    /// silent would leave a stanza whose malformed `<enc>` was reported and
    /// whose decryptable siblings were not, which is the one shape this event
    /// promises not to produce. The stanza is unacked and will come back, and
    /// the event repeats with it.
    fn report_stanza_not_attempted(
        &self,
        info: &Arc<MessageInfo>,
        session_payloads: &[EncPayload],
        group_payloads: &[EncPayload],
        bot_payloads: &[EncPayload],
    ) {
        self.report_abandoned_payloads(
            info,
            session_payloads
                .iter()
                .chain(group_payloads)
                .chain(bot_payloads),
            None,
        );
    }

    fn flush_retained_before_decrypt<'a>(
        self: &'a Arc<Self>,
        processing_permit: &'a mut Option<async_lock::SemaphoreGuardArc>,
        lane_generation: u64,
    ) -> impl Future<Output = (PermitSuspension, bool)> + 'a {
        self.with_stanza_permit_suspended(processing_permit, lane_generation, move || {
            self.commit_inbound_batch_quiesced(Some(lane_generation))
        })
    }

    fn check_retained_flush(
        &self,
        (suspension, durable): (PermitSuspension, bool),
        info: &Arc<MessageInfo>,
        payloads: [&[EncPayload]; 3],
    ) -> Result<(), RetainedFlushFailure> {
        if suspension == PermitSuspension::Reconnected {
            let [session, group, bot] = payloads;
            self.report_stanza_not_attempted(info, session, group, bot);
            return Err(RetainedFlushFailure::Reconnected);
        }
        if !durable {
            wacore::telemetry::live_admission_refused(LiveAdmissionRefusal::RetainedWrite);
            return Err(RetainedFlushFailure::Undurable);
        }
        Ok(())
    }

    fn report_abandoned_payloads<'a>(
        &self,
        info: &Arc<MessageInfo>,
        payloads: impl Iterator<Item = &'a EncPayload>,
        rejected: Option<usize>,
    ) {
        for payload in payloads {
            let reason = if rejected == Some(payload.enc_index) {
                EncDecryptFailureReason::UntrustedIdentity
            } else {
                EncDecryptFailureReason::NotAttempted
            };
            self.report_enc_decrypt_failure(
                info,
                payload.enc_index,
                payload.enc_type.as_wire_str(),
                reason,
            );
        }
    }

    async fn report_companion_account_recheck_failure(
        &self,
        info: &Arc<MessageInfo>,
        payloads: [&[EncPayload]; 3],
        failure: CompanionAccountRecheckError,
        lane_generation: u64,
        decrypt_fail_mode: crate::types::events::DecryptFailMode,
    ) {
        let rejected = match failure {
            CompanionAccountRecheckError::Rejected(index)
                if self.connection_generation.load(Ordering::Acquire) == lane_generation =>
            {
                Some(index)
            }
            _ => None,
        };
        self.report_abandoned_payloads(info, payloads.into_iter().flatten(), rejected);
        // Report an authentication failure locally. This path leaves the
        // stanza queued, including when local state could not be read.
        if rejected.is_some()
            && self.connection_generation.load(Ordering::Acquire) == lane_generation
        {
            self.dispatch_undecryptable_event(
                Arc::clone(info),
                false,
                crate::types::events::UnavailableType::Unknown,
                decrypt_fail_mode,
            )
            .await;
        }
    }

    /// Phase 2: preflight account trust, acquire a processing permit, decrypt,
    /// then suspend admission for any quiesced flush. No node borrows.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.recv.process", level = "debug", skip_all)
    )]
    pub(crate) async fn process_classified_message(
        self: Arc<Self>,
        msg: ClassifiedMessage,
        lane_generation: u64,
    ) {
        let ClassifiedMessage {
            device_identity,
            info,
            sender_encryption_jid,
            session_payloads,
            group_payloads,
            bot_payloads,
            had_custom_handler,
            max_sender_retry_count,
            decrypt_fail_mode,
            ack_recipient,
        } = msg;

        // Web's registered-login path restores props before starting its backend.
        // Our cache is volatile and background refresh follows the offline
        // drain, so a cold session-capable status must prime it independently.
        // skmsg does not use this address. Fetch opt-out leaves an unseeded
        // session decision pending until the application fetches props itself.
        if !session_payloads.is_empty()
            && info.uses_status_session(3)
            && !sender_encryption_jid.is_hosted()
            && !self.ab_props.is_seeded()
        {
            if self.connection_generation.load(Ordering::Acquire) != lane_generation {
                self.report_stanza_not_attempted(
                    &info,
                    &session_payloads,
                    &group_payloads,
                    &bot_payloads,
                );
                return;
            }
            // Keep this rare network future out of the ordinary receive frame.
            let fetched = self.ab_props_fetch_enabled()
                && matches!(
                    Box::pin(wacore::runtime::timeout(
                        &*self.runtime,
                        std::time::Duration::from_secs(10),
                        self.fetch_initial_props(),
                    ))
                    .await,
                    Ok(Ok(()))
                );
            if self.connection_generation.load(Ordering::Acquire) != lane_generation {
                self.report_stanza_not_attempted(
                    &info,
                    &session_payloads,
                    &group_payloads,
                    &bot_payloads,
                );
                return;
            }
            if !fetched || !self.ab_props.is_seeded() {
                log::warn!(
                    "Status-session props unavailable; leaving incoming sessions untouched and requesting retry"
                );
                self.report_stanza_not_attempted(
                    &info,
                    &session_payloads,
                    &group_payloads,
                    &bot_payloads,
                );
                self.preseed_sender_retry_count(&info, max_sender_retry_count)
                    .await;
                self.dispatch_undecryptable_event(
                    Arc::clone(&info),
                    false,
                    crate::types::events::UnavailableType::Unknown,
                    decrypt_fail_mode,
                )
                .await;
                let client = Arc::clone(&self);
                let info = Arc::clone(&info);
                self.outbound_flush.spawn(&*self.runtime, async move {
                    // No decrypt was attempted: even a stopped retry must not
                    // clear this stanza with an ACK based on unknown configuration.
                    client
                        .run_retry_receipt_outcome(
                            &info,
                            RetryReason::UnknownError,
                            decrypt_fail_mode,
                            #[cfg(feature = "metrics")]
                            None,
                        )
                        .await;
                });
                return;
            }
        }

        // A first catalog response can also latch LID migration. Resolve again
        // before freezing the address used by ADV, account admission and decrypt.
        let sender_encryption_jid = if !session_payloads.is_empty() && info.uses_status_session(3) {
            self.resolve_encryption_jid(&info.source.sender).await
        } else {
            sender_encryption_jid
        };
        let signal_address = if session_payloads.is_empty() {
            sender_encryption_jid.to_protocol_address()
        } else {
            self.incoming_signal_address(&info, &sender_encryption_jid, &session_payloads)
                .await
        };

        // Cold ADV may wait for an IQ. Keep that wait outside the drain permit
        // so one unavailable account cannot stop every chat. This preflight
        // never advances a ratchet; the account fence rechecks trust under the
        // primary lock before decrypting. Stale lanes skip even the preflight.
        let invalid_companion_enc =
            if self.connection_generation.load(Ordering::Acquire) == lane_generation {
                self.preflight_incoming_companion_identity(
                    &sender_encryption_jid,
                    &signal_address,
                    device_identity.as_deref(),
                    &session_payloads,
                )
                .await
            } else {
                None
            };

        // Acquire one permit from the current bounded processing pool.
        // The helper re-acquires across a drain→live semaphore swap:
        // without that, a task waiting on the old processing pool would be
        // silently dropped, losing pkmsg messages carrying SKDM (sender key
        // distribution) — and a lost SKDM fails ALL subsequent skmsg from that
        // sender with "No sender key state".
        let mut processing_permit = Some(self.acquire_message_processing_permit().await);
        if self.connection_generation.load(Ordering::Acquire) != lane_generation {
            // Teardown bumped the generation while this stanza waited for the
            // permit; its cache settle must be the LAST Signal-cache activity
            // of the connection. Decrypting now would advance ratchets with
            // no committable entry — bail unacked, the server redelivers.
            log::debug!(
                "Connection torn down while awaiting the processing permit; leaving message {} for redelivery",
                ObservedId::new(info.id.as_str())
            );
            self.report_stanza_not_attempted(
                &info,
                &session_payloads,
                &group_payloads,
                &bot_payloads,
            );
            return;
        }

        // A recovery may publish while the offline permit is unavailable.
        // Recheck negative preflight results under the account fence, using
        // cached trust only so no network wait enters processing admission.
        let invalid_companion_enc = if invalid_companion_enc.is_some() {
            let _account = self.lock_companion_account(&sender_encryption_jid).await;
            self.preflight_incoming_companion_identity_inner(
                &sender_encryption_jid,
                &signal_address,
                device_identity.as_deref(),
                &session_payloads,
                true,
            )
            .await
        } else {
            None
        };

        if let Some(invalid_companion_enc) = invalid_companion_enc {
            // WA Web answers this with a retry receipt (reason
            // AdvFailure). A bare return leaves the stanza unacked
            // and the server redelivers it every reconnect, then
            // closes the stream with `<stream:error><ack/>`.
            log::warn!(
                "Companion prekey message with an unverifiable ADV identity; requesting retry"
            );
            self.report_abandoned_payloads(
                &info,
                session_payloads
                    .iter()
                    .chain(&group_payloads)
                    .chain(&bot_payloads),
                Some(invalid_companion_enc),
            );
            // Otherwise a sender-echoed count is lost after a restart or
            // eviction and the retry cap restarts at 1.
            self.preseed_sender_retry_count(&info, max_sender_retry_count)
                .await;
            self.handle_decrypt_failure(
                &info,
                RetryReason::AdvFailure,
                decrypt_fail_mode,
                ack_recipient.as_ref(),
                #[cfg(feature = "metrics")]
                None,
            )
            .await;
            return;
        }

        let stanza_origin = raw_pending::StanzaOrigin::new();
        let mut receipt_producer = None;
        // A pre-decrypt flush can release the permit before any ratchet advances.
        if self.inbound_journal_enabled()
            && self.inbound_commit_batch.is_active()
            && self.inbound_commit_batch.has_entries()
            && self
                .inbound_commit_batch
                .live_retention
                .has_owned_for_message(&info)
        {
            let flush = self
                .flush_retained_before_decrypt(&mut processing_permit, lane_generation)
                .await;
            if self
                .check_retained_flush(
                    flush,
                    &info,
                    [&session_payloads, &group_payloads, &bot_payloads],
                )
                .is_err()
            {
                return;
            }
        }
        if self.inbound_journal_enabled()
            && self
                .inbound_commit_batch
                .live_retention
                .has_raw_for_message(&info)
        {
            // Resume the older plaintext using its existing charge. A full
            // budget must not require a second admission to make progress.
            // Its hook may stream, but this arrival cannot ACK by identity:
            // the current ciphertext still has to finish below.
            receipt_producer = match self
                .inbound_commit_batch
                .live_retention
                .begin_receipts(&info)
            {
                Ok(producer) => Some(producer),
                Err(error) => {
                    wacore::telemetry::live_admission_refused(LiveAdmissionRefusal::Receipts);
                    log::warn!("Receipt admission refused before decrypt: {error:?}");
                    return;
                }
            };
            if !self.ack_or_replay_to_hook(&info).await {
                wacore::telemetry::live_admission_refused(LiveAdmissionRefusal::RetainedWrite);
                return;
            }
            if self.inbound_commit_batch.is_active() && self.inbound_commit_batch.has_entries() {
                let flush = self
                    .flush_retained_before_decrypt(&mut processing_permit, lane_generation)
                    .await;
                if self
                    .check_retained_flush(
                        flush,
                        &info,
                        [&session_payloads, &group_payloads, &bot_payloads],
                    )
                    .is_err()
                {
                    return;
                }
            }
        }
        // Admission precedes every ratchet mutation. Refusal leaves ciphertext
        // untouched for server redelivery; reset never evicts a retained live row.
        let _live_admission = if self.inbound_journal_enabled() {
            if let Err(error) = self.persist_live_retained_before_decrypt(&info).await {
                wacore::telemetry::live_admission_refused(LiveAdmissionRefusal::RetainedWrite);
                log::warn!(
                    "Retained live write is still unavailable; leaving ciphertext untouched: {error:?}"
                );
                return;
            }
            let payloads = session_payloads
                .iter()
                .chain(&group_payloads)
                .chain(&bot_payloads);
            let (wire_bytes, slots) = payloads.fold((0usize, 0usize), |(bytes, count), payload| {
                (
                    bytes.saturating_add(payload.ciphertext.len()),
                    count.saturating_add(1),
                )
            });
            let mut admission = self.inbound_commit_batch.live_retention.reserve_with_info(
                stanza_origin,
                wire_bytes,
                slots,
                &info,
            );
            if admission.is_err()
                && self.inbound_commit_batch.is_active()
                && self.inbound_commit_batch.has_entries()
            {
                let flush = self
                    .flush_retained_before_decrypt(&mut processing_permit, lane_generation)
                    .await;
                if let Err(error) = self.check_retained_flush(
                    flush,
                    &info,
                    [&session_payloads, &group_payloads, &bot_payloads],
                ) {
                    if let RetainedFlushFailure::Undurable = error {
                        log::warn!("Live pending batch flush failed before decrypt");
                    }
                    return;
                }
                admission = self.inbound_commit_batch.live_retention.reserve_with_info(
                    stanza_origin,
                    wire_bytes,
                    slots,
                    &info,
                );
            }
            match admission {
                Ok(admission) => Some(admission),
                Err(error) => {
                    wacore::telemetry::live_admission_refused(LiveAdmissionRefusal::Capacity);
                    log::warn!("Live pending capacity exhausted before decrypt: {error:?}");
                    return;
                }
            }
        } else {
            None
        };
        // Scope only receipts; predecessor hooks continue streaming.
        if receipt_producer.is_none() && self.inbound_journal_enabled() {
            receipt_producer = match self
                .inbound_commit_batch
                .live_retention
                .begin_receipts(&info)
            {
                Ok(producer) => Some(producer),
                Err(error) => {
                    wacore::telemetry::live_admission_refused(LiveAdmissionRefusal::Receipts);
                    log::warn!("Receipt admission refused before decrypt: {error:?}");
                    return;
                }
            };
        }
        if let (Some(admission), Some(producer)) = (&_live_admission, &receipt_producer) {
            admission.attach_receipts(producer);
        }
        self.preseed_sender_retry_count(&info, max_sender_retry_count)
            .await;

        log::debug!(
            "Starting PASS 1: Processing {} session establishment messages (pkmsg/msg)",
            session_payloads.len()
        );

        // Skip session processing for group/broadcast JIDs — they use sender keys, not 1:1 sessions.
        let is_group_sender = sender_encryption_jid.is_group()
            || sender_encryption_jid.is_broadcast_list()
            || sender_encryption_jid.is_status_broadcast();
        let session_payload_count = session_payloads.len();
        let session_payloads_empty = session_payloads.is_empty();

        let session_outcome = if !is_group_sender && !session_payloads_empty {
            let account_fence = match self
                .recheck_incoming_companion_account(
                    &sender_encryption_jid,
                    &signal_address,
                    device_identity.as_deref(),
                    &session_payloads,
                    lane_generation,
                )
                .await
            {
                Ok(fence) => fence,
                Err(failure) => {
                    log::debug!("Companion account recheck stopped decryption: {failure:?}");
                    self.report_companion_account_recheck_failure(
                        &info,
                        [&session_payloads, &group_payloads, &bot_payloads],
                        failure,
                        lane_generation,
                        decrypt_fail_mode,
                    )
                    .await;
                    return;
                }
            };
            self.clone()
                .process_session_enc_batch_with_origin(
                    session_payloads,
                    &info,
                    &sender_encryption_jid,
                    decrypt_fail_mode,
                    ack_recipient.as_ref(),
                    (stanza_origin, account_fence),
                    &mut processing_permit,
                    lane_generation,
                )
                .await
        } else {
            if is_group_sender && !session_payloads_empty {
                log::debug!(
                    "Skipping {} session messages from group sender {}",
                    session_payload_count,
                    sender_encryption_jid.observe()
                );
                for payload in &session_payloads {
                    self.report_enc_decrypt_failure(
                        &info,
                        payload.enc_index,
                        payload.enc_type.as_wire_str(),
                        EncDecryptFailureReason::NotAttempted,
                    );
                }
            }
            SessionBatchOutcome::default()
        };
        if session_outcome.interrupted || session_outcome.recovery_deferred {
            self.report_stanza_not_attempted(&info, &[], &group_payloads, &bot_payloads);
            return;
        }
        if session_outcome.had_failure && self.inbound_journal_enabled() {
            self.inbound_commit_batch.live_retention.fail_receipt(&info);
        }
        let session_decrypted_successfully = session_outcome.decrypted;
        let session_had_duplicates = session_outcome.duplicate;
        let session_dispatched_undecryptable = session_outcome.undecryptable;

        log::debug!(
            "Starting PASS 2: Processing {} group content messages (skmsg)",
            group_payloads.len()
        );

        // Only process group content if:
        // 1. There were no session messages (session already exists), OR
        // 2. Session messages were successfully decrypted, OR
        // 3. Session messages were duplicates (already processed, so session exists)
        // Skip only if session messages FAILED to decrypt (not duplicates, not absent).
        // Matches WA Web's `canDecryptNext` pattern: if pkmsg fails with a retriable error,
        // the SKDM it carried is lost, so skmsg will always fail with NoSenderKey — skip it
        // to avoid unnecessary retry receipts. The retry for the pkmsg will cause the sender
        // to resend the entire message including SKDM.
        let mut group_outcome = GroupBatchOutcome::default();
        if !group_payloads.is_empty() {
            let should_process_skmsg =
                should_process_skmsg_after_session(session_payloads_empty, session_outcome);

            if should_process_skmsg {
                match self
                    .clone()
                    .process_group_enc_batch(
                        &group_payloads,
                        &info,
                        &sender_encryption_jid,
                        decrypt_fail_mode,
                        ack_recipient.as_ref(),
                        stanza_origin,
                    )
                    .await
                {
                    Ok(outcome) => {
                        group_outcome = outcome;
                    }
                    Err(e) => {
                        log::warn!(
                            "[msg:{}] Batch group decrypt from {} in {} failed: {e:?}",
                            ObservedId::new(info.id.as_str()),
                            info.source.sender.observe(),
                            info.source.chat.observe()
                        );
                    }
                }
            } else {
                // Reported outside the duplicate guard below, unlike the log.
                // The duplicate rule that keeps redelivery out of this event does
                // not reach here: `should_process_skmsg_after_session` already
                // returns true for a batch whose session `<enc>` were duplicates
                // and nothing else, so that stanza never takes this branch. What
                // does take it with `session_had_duplicates` set is a batch that
                // ALSO had a genuine failure — and that failure skipped this
                // skmsg on the first delivery too, so it has produced no
                // plaintext on any delivery and there is no earlier success for
                // the redelivery to stand in for.
                for payload in &group_payloads {
                    self.report_enc_decrypt_failure(
                        &info,
                        payload.enc_index,
                        payload.enc_type.as_wire_str(),
                        EncDecryptFailureReason::NotAttempted,
                    );
                }
                // Only show warning if session messages actually FAILED (not duplicates)
                if !session_had_duplicates {
                    if info.is_expired_status_with(|| self.runtime.wall_time_utc()) {
                        log::debug!(
                            "[msg:{}] Silently dropping expired status from {}",
                            ObservedId::new(info.id.as_str()),
                            info.source.sender.observe()
                        );
                    } else {
                        // WA Web skips the skmsg silently after a retryable
                        // pkmsg failure (canDecryptNext in
                        // WAWebMsgProcessingDecryptionHandler); the pkmsg
                        // failure itself is already logged and retried.
                        log::debug!(
                            "Skipping skmsg decryption for message {} from {} because pkmsg failed to decrypt.",
                            ObservedId::new(info.id.as_str()),
                            info.source.sender.observe()
                        );
                        if !session_dispatched_undecryptable {
                            self.dispatch_undecryptable_event(
                                Arc::clone(&info),
                                false,
                                crate::types::events::UnavailableType::Unknown,
                                decrypt_fail_mode,
                            )
                            .await;
                        }
                    }

                    // Do NOT send a delivery receipt for undecryptable messages.
                    // Per whatsmeow's implementation, delivery receipts are only sent for
                    // successfully decrypted/handled messages. Sending a receipt here would
                    // tell the server we processed it, incrementing the offline counter.
                    // The transport <ack> is sufficient for acknowledgment.
                }
                // If session_had_duplicates is true, we skip the warning and the
                // UndecryptableMessage because the message was already processed
                // in a previous session. The per-`<enc>` reports above are not
                // skipped with them: they answer whether an index produced
                // plaintext, and the skipped skmsg produced none on this
                // delivery or the first.
            }
        } else if !session_decrypted_successfully
            && !session_had_duplicates
            && !session_payloads_empty
        {
            // Edge case: message with only msg/pkmsg that failed to decrypt, no skmsg.
            // The announcement shares the guard with the dispatch it announces:
            // when the session batch already dispatched for this id, nothing is
            // emitted here and the line would otherwise contradict the batch.
            if !session_dispatched_undecryptable {
                log::log!(
                    decrypt_fail_log_level(decrypt_fail_mode),
                    "Message {} from {} failed to decrypt and has no group content. Dispatching UndecryptableMessage event.",
                    ObservedId::new(info.id.as_str()),
                    info.source.sender.observe()
                );
                self.dispatch_undecryptable_event(
                    Arc::clone(&info),
                    false,
                    crate::types::events::UnavailableType::Unknown,
                    decrypt_fail_mode,
                )
                .await;
            }
            // Do NOT send delivery receipt - transport ack is sufficient
        } else if session_had_duplicates
            && !session_decrypted_successfully
            && !session_dispatched_undecryptable
        {
            // Duplicate (already-processed) with no group content: ack it so the
            // server drops it from the offline queue (whatsmeow/WA Web treat
            // old-counter like success). Both status formats own their response here.
            // With a durability hook, a buffered copy here
            // means the original commit never acked, so replay it instead.
            self.ack_or_replay_to_hook(&info).await;
        } else if should_ack_skdm_only_session_fallback(session_outcome, bot_payloads.is_empty()) {
            // SKDM-only session decrypts skip dispatch, so this stanza would
            // otherwise stay queued. WA Web and whatsmeow ack every decrypted
            // message; the ack shape still comes from the message source.
            // Status is intentionally not filtered here, so its success receipt
            // still follows the normal WA Web path.
            self.ack_received_message(&info);
        }

        // Discovery is an independent side effect: a later Signal failure can
        // select another retry reason without cancelling this refresh.
        if let Some((account, account_revision)) = group_outcome.device_sync_binding {
            self.handle_unknown_device_sync_bound(&info, (account, account_revision))
                .await;
        }

        // Bot-secret (msmsg) payloads run inline here so they're serialised
        // with the session/group decrypt batches under the same global
        // permit + per-chat enqueue lock acquired upstream.
        group_outcome.expired_only &= bot_payloads.is_empty();
        group_outcome.skdm_only &= bot_payloads.is_empty();
        group_outcome.unanswered_validation_failure = group_outcome
            .unanswered_validation_failure
            .filter(|_| bot_payloads.is_empty());
        group_outcome.retry_reason = group_outcome
            .retry_reason
            .filter(|_| bot_payloads.is_empty());
        // A stanza of bot payloads alone has nothing else to stand for it in
        // the chat when they fail to open.
        let bot_placeholder =
            (session_payloads_empty && group_payloads.is_empty() && !had_custom_handler)
                .then_some(decrypt_fail_mode);
        for payload in bot_payloads {
            // Keep the bot-only decrypt frame out of every chat lane future.
            Box::pin(self.handle_msmsg_payload_in_scope(
                &info,
                payload,
                stanza_origin,
                bot_placeholder,
            ))
            .await;
        }

        // A failing sibling cannot acknowledge content whose commit still owns
        // this stanza. Successful/duplicate siblings own their normal response.
        let retained = (group_outcome.expired_only
            || group_outcome.unanswered_validation_failure.is_some()
            || group_outcome.retry_reason.is_some())
            && self.inbound_journal_enabled()
            && self
                .inbound_commit_batch
                .live_retention
                .has_owned_for_message(&info);
        // A group Signal failure invalidates this arrival's shared receipt
        // scope. A session sibling's dispatch/duplicate cannot own a response
        // that the failed scope suppresses; retained ownership still gates it.
        let failed_journal_receipt = (group_outcome.retry_reason.is_some()
            || group_outcome.unanswered_validation_failure == Some(NackReason::ParsingError))
            && self.inbound_journal_enabled();
        if (info.is_status_stanza || info.source.chat.is_status_broadcast())
            && (group_outcome.unanswered_validation_failure.is_some()
                || group_outcome.retry_reason.is_some())
            && (!session_outcome.dispatched || failed_journal_receipt)
            && !session_outcome.had_failure
            && (!session_had_duplicates || failed_journal_receipt)
            && !session_dispatched_undecryptable
            && !retained
        {
            if let Some(reason) = group_outcome.retry_reason {
                // Web's CryptoLibrary wraps every non-duplicate group decrypt
                // failure in SignalDecryptionError, including malformed binary
                // ciphertext. Its decryption handler retries these; they are
                // not decrypted-protobuf validation failures or terminal NACKs.
                self.handle_decrypt_failure(
                    &info,
                    reason,
                    decrypt_fail_mode,
                    ack_recipient.as_ref(),
                    #[cfg(feature = "metrics")]
                    None,
                )
                .await;
            } else if let Some(reason) = group_outcome.unanswered_validation_failure {
                if reason == NackReason::InvalidProtobuf {
                    self.handle_plaintext_failure(&info, decrypt_fail_mode)
                        .await;
                } else {
                    self.dispatch_undecryptable_event(
                        Arc::clone(&info),
                        false,
                        crate::types::events::UnavailableType::Unknown,
                        decrypt_fail_mode,
                    )
                    .await;
                    self.spawn_nack(&info, reason, None);
                }
            }
        } else if group_outcome.expired_only
            && should_ack_skdm_only_session_fallback(session_outcome, true)
        {
            self.ack_received_message(&info);
        } else if group_outcome.expired_only
            && !session_decrypted_successfully
            && !session_had_duplicates
            && !retained
        {
            self.spawn_message_ack(&info);
        } else if group_outcome.skdm_only
            && !session_outcome.dispatched
            && !session_outcome.had_failure
            && !session_outcome.plaintext_failed
            && !session_dispatched_undecryptable
        {
            // Protocol-only skmsg has no consumer delivery. Request its
            // response through the shared receipt scope so the journal's
            // producer sends it once, as for clean SKDM-only session payloads.
            self.ack_received_message(&info);
        }

        if let Some(producer) = &receipt_producer
            && producer.finish()
        {
            self.ack_received_message_unscoped(producer.info());
        }

        // Live: coalesce the receive-side flush. A lost advance re-derives
        // forward, so unlike the send path this tolerates the window (see
        // `signal_flush.rs`). During the offline drain the commit batcher owns
        // the flush instead, so only the batch size/byte triggers run here.
        if self.inbound_commit_batch.is_active() {
            if self.inbound_commits_over_capacity() {
                // The stanza's entries are all enqueued, so its permit can
                // stay released for the quiesced flush — nothing after this
                // point needs it.
                drop(processing_permit.take());
                self.flush_inbound_commits_quiesced(Some(lane_generation))
                    .await;
            }
        } else {
            self.schedule_signal_flush(lane_generation);
        }
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.session_decrypt", level = "debug", skip_all, fields(chat = %info.source.chat.observe(), sender = %sender_encryption_jid.observe(), msg_id = %ObservedId::new(info.id.as_str()))))]
    #[cfg(test)]
    pub(crate) async fn process_session_enc_batch(
        self: Arc<Self>,
        payloads: Vec<EncPayload>,
        info: &Arc<MessageInfo>,
        sender_encryption_jid: &Jid,
        decrypt_fail_mode: crate::types::events::DecryptFailMode,
    ) -> SessionBatchOutcome {
        // Test shim: process as if holding a stanza permit so mid-batch
        // recovery paths can release-and-reacquire like production.
        let mut permit_slot = Some(self.acquire_message_processing_permit().await);
        let lane_generation = self.connection_generation.load(Ordering::Acquire);
        self.process_session_enc_batch_with_origin(
            payloads,
            info,
            sender_encryption_jid,
            decrypt_fail_mode,
            None,
            (
                raw_pending::StanzaOrigin::new(),
                IncomingAccountFence::default(),
            ),
            &mut permit_slot,
            lane_generation,
        )
        .await
    }

    /// Exercise the production account-fenced decrypt phase from crypto fixtures.
    #[cfg(test)]
    pub(crate) async fn process_session_enc_batch_account_fenced(
        self: Arc<Self>,
        payloads: Vec<EncPayload>,
        info: &Arc<MessageInfo>,
        sender: &Jid,
    ) -> SessionBatchOutcome {
        let fence = self
            .lock_incoming_companion_account(
                sender,
                &self.incoming_signal_address(info, sender, &payloads).await,
                None,
                &payloads,
            )
            .await
            .unwrap();
        let mut permit_slot = Some(self.acquire_message_processing_permit().await);
        let lane_generation = self.connection_generation.load(Ordering::Acquire);
        self.process_session_enc_batch_with_origin(
            payloads,
            info,
            sender,
            crate::types::events::DecryptFailMode::Show,
            None,
            (raw_pending::StanzaOrigin::new(), fence),
            &mut permit_slot,
            lane_generation,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn process_session_enc_batch_with_origin(
        self: Arc<Self>,
        payloads: Vec<EncPayload>,
        info: &Arc<MessageInfo>,
        sender_encryption_jid: &Jid,
        decrypt_fail_mode: crate::types::events::DecryptFailMode,
        ack_recipient: Option<&Jid>,
        scope: (raw_pending::StanzaOrigin, IncomingAccountFence),
        permit_slot: &mut Option<async_lock::SemaphoreGuardArc>,
        lane_generation: u64,
    ) -> SessionBatchOutcome {
        let stanza_origin = scope.0;
        // Decrypt and projection are sequential phases. Keeping their state in
        // separate futures lets idle lanes reuse the frame without a per-batch box.
        let (mut outcome, deferred, _timer) = {
            let mut future = std::pin::pin!(self.clone().decrypt_session_enc_batch_with_origin(
                payloads,
                info,
                sender_encryption_jid,
                decrypt_fail_mode,
                ack_recipient,
                scope,
                permit_slot,
                lane_generation,
            ));
            std::future::poll_fn(|cx| poll_inbound_phase(future.as_mut(), cx)).await
        };

        if outcome.interrupted {
            return outcome;
        }

        let prefix_receipt = outcome
            .recovery_deferred
            .then(|| live_retention::ReceiptScope::withheld(info));

        for DeferredPlaintext {
            enc_type,
            plaintext,
            padding_version,
            enc_index,
            state,
            session_type,
        } in deferred
        {
            match self
                .handle_decrypted_plaintext_in_scope(
                    enc_type,
                    plaintext,
                    padding_version,
                    PlaintextSlot {
                        index: enc_index,
                        annotations: EncNodeAnnotations {
                            state: state.as_deref(),
                            session_type: session_type.as_deref(),
                        },
                        producer: stanza_origin,
                        receipt: prefix_receipt.clone(),
                        history_replay: false,
                    },
                    info,
                )
                .await
            {
                Ok(plaintext_outcome) => {
                    outcome.dispatched |= plaintext_outcome.dispatched;
                    outcome.skdm_only |= plaintext_outcome.skdm_only;
                }
                Err(e) => {
                    log::warn!(
                        "[msg:{}] Failed processing plaintext from {}: {e:?}",
                        ObservedId::new(info.id.as_str()),
                        info.source.sender.observe()
                    );
                    outcome.plaintext_failed = true;
                    outcome.had_failure = true;
                    // The one report that can follow a DecryptedPayload for the
                    // same enc: the bytes existed, they just could not be made
                    // into a message. Unpadding fails ahead of that event, so
                    // there this is the only signal.
                    self.report_enc_decrypt_failure(
                        info,
                        enc_index,
                        enc_type,
                        EncDecryptFailureReason::PlaintextUnusable,
                    );
                    if outcome.recovery_deferred {
                        // A NACK would also discard the unprocessed suffix.
                        outcome.undecryptable |= self
                            .dispatch_undecryptable_event(
                                Arc::clone(info),
                                false,
                                crate::types::events::UnavailableType::Unknown,
                                decrypt_fail_mode,
                            )
                            .await;
                    } else {
                        outcome.undecryptable |=
                            self.handle_plaintext_failure(info, decrypt_fail_mode).await;
                    }
                }
            }
        }

        outcome
    }

    fn defer_wasa_root_receive(
        &self,
        info: &Arc<MessageInfo>,
        outcome: &mut SessionBatchOutcome,
        enc_index: usize,
        enc_type: &'static str,
        error: SignalProtocolError,
        remaining: &[EncPayload],
    ) {
        self.report_enc_decrypt_failure(
            info,
            enc_index,
            enc_type,
            EncDecryptFailureReason::StorageFailure,
        );
        warn!("Deferring receive after failed WASA root persistence: {error}");
        self.defer_receive_tail(info, outcome, remaining);
    }

    fn defer_receive_tail(
        &self,
        info: &Arc<MessageInfo>,
        outcome: &mut SessionBatchOutcome,
        remaining: &[EncPayload],
    ) {
        outcome.had_failure = true;
        outcome.recovery_deferred = true;
        self.report_stanza_not_attempted(info, remaining, &[], &[]);
    }

    #[allow(clippy::too_many_arguments)]
    async fn decrypt_session_enc_batch_with_origin(
        self: Arc<Self>,
        payloads: Vec<EncPayload>,
        info: &Arc<MessageInfo>,
        sender_encryption_jid: &Jid,
        decrypt_fail_mode: crate::types::events::DecryptFailMode,
        ack_recipient: Option<&Jid>,
        scope: (raw_pending::StanzaOrigin, IncomingAccountFence),
        permit_slot: &mut Option<async_lock::SemaphoreGuardArc>,
        lane_generation: u64,
    ) -> (
        SessionBatchOutcome,
        Vec<DeferredPlaintext>,
        Option<wacore::telemetry::Timer>,
    ) {
        let (stanza_origin, mut account_fence) = scope;
        let Some(first) = payloads.first() else {
            return (SessionBatchOutcome::default(), Vec::new(), None);
        };
        let pq = first.session_type.as_deref() == Some("pq");
        if payloads
            .iter()
            .skip(1)
            .any(|payload| (payload.session_type.as_deref() == Some("pq")) != pq)
        {
            log::warn!("Ignoring a pairwise stanza with mixed Signal session scopes");
            self.report_stanza_not_attempted(info, &payloads, &[], &[]);
            self.spawn_nack(info, NackReason::ParsingError, None);
            return (
                SessionBatchOutcome {
                    had_failure: true,
                    ..SessionBatchOutcome::default()
                },
                Vec::new(),
                None,
            );
        }

        // Acquire a per-sender session lock to prevent race conditions when
        // multiple messages from the same sender are processed concurrently.
        // Use the full Signal protocol address string as the lock key so it matches
        // the SignalProtocolStoreAdapter's per-session locks (prevents ratchet counter races).
        // Keep decrypt in the scope authenticated by preflight, even if an
        // AB-prop refresh changes the split flag while admission is parked.
        let signal_address = match &account_fence.address {
            Some(address) => address.clone(),
            None => {
                self.incoming_signal_address(info, sender_encryption_jid, &payloads)
                    .await
            }
        };

        // `session_guard` is held across the decrypt loop (and released before the
        // plaintext drain below); it's also dropped around calls into
        // `try_pn_to_lid_migration_decrypt` because that function's migration loop
        // re-enters this same mutex (non-reentrant).
        // A primary PQ receive can update the ordinary account anchor.
        // Acquire that lock before the scoped session lock, as on PQ installs.
        let pq_primary_anchor = (sender_encryption_jid.device == 0
            && signal_address.name().ends_with("_pq"))
        .then(|| sender_encryption_jid.to_protocol_address());
        if let Some(anchor) = &pq_primary_anchor {
            account_fence.guard = Some(
                self.session_lock_for(anchor.as_str())
                    .await
                    .lock_arc()
                    .await,
            );
        }
        let session_mutex = self.session_lock_for(signal_address.as_str()).await;
        let mut session_guard: Option<async_lock::MutexGuardArc<()>> =
            Some(session_mutex.lock_arc().await);

        // Started after the lock so the histogram excludes lock/queue wait.
        let timer = wacore::telemetry::timer(wacore::telemetry::DECRYPT_DURATION);

        let mut adapter = self.signal_adapter();
        let mut rng = LazyStdRng::default();
        let mut outcome = SessionBatchOutcome::default();
        // Buffer plaintexts to handle after the ratchet lock drops (see the drain
        // below for why that's safe).
        let mut deferred: Vec<DeferredPlaintext> = Vec::new();
        // Local identity-change detection fires once per batch: the first pkmsg
        // saves the new key (ReplacedExisting); the rest are NewOrUnchanged.
        let mut local_identity_reacted = false;

        // Iterator, not `for payload in payloads`: the identity-recovery bail
        // reports every remaining payload as unattempted.
        let mut payloads_iter = payloads.into_iter();
        while let Some(payload) = payloads_iter.next() {
            if account_fence.retired {
                outcome.had_failure = true;
                break;
            }
            let EncPayload {
                ciphertext,
                enc_type,
                padding_version,
                enc_index,
                state,
                session_type,
                #[cfg(feature = "metrics")]
                diag_enc_count,
            } = payload;
            let is_prekey = enc_type == EncType::PreKeyMessage;
            let enc_type = enc_type.as_wire_str();
            #[cfg(feature = "tracing")]
            let ciphertext_len = ciphertext.len();

            if is_prekey {
                // Capture before parsing moves the wire buffer into the owned
                // decrypt path; this feature exists to reproduce BadMac reports.
                #[cfg(feature = "debug-snapshots")]
                {
                    use base64::prelude::*;
                    let content_bytes = {
                        let payload = serde_json::json!({
                            "id": info.id,
                            "sender_jid": sender_encryption_jid.to_string(),
                            "timestamp": info.timestamp,
                            "enc_type": enc_type,
                            "payload_base64": BASE64_STANDARD.encode(ciphertext.as_ref()),
                        });

                        serde_json::to_vec_pretty(&payload).unwrap_or_default()
                    };

                    if let Err(e) = self
                        .persistence_manager
                        .create_snapshot(&format!("pre_pkmsg_{}", info.id), Some(&content_bytes))
                        .await
                    {
                        log::warn!("Failed to create snapshot for pkmsg: {}", e);
                    }
                }
            }

            // WA Web `MsgSendReceipt.js` nacks PARSE_ERROR; without it the
            // server retransmits the malformed stanza forever. Mirrors the
            // `handle_decrypt_failure` shape (dispatch event + spawn wire I/O
            // so the session lock isn't held across the send).
            let parsed_message = {
                #[cfg(feature = "tracing")]
                let _parse_span = tracing::trace_span!(
                    "wa.recv.session_parse",
                    ciphertext_bytes = ciphertext_len as u64,
                    enc_type = enc_type
                )
                .entered();
                if is_prekey {
                    PreKeySignalMessage::try_from(ciphertext)
                        .map(CiphertextMessage::PreKeySignalMessage)
                        .map(OwnedCiphertextMessage::from)
                        .map(ParsedSessionMessage::Consumable)
                } else {
                    SignalMessage::try_from(ciphertext)
                        .map(CiphertextMessage::SignalMessage)
                        .map(ParsedSessionMessage::Retained)
                }
            };
            let mut parsed_message = match parsed_message {
                Ok(message) => message,
                Err(e) => {
                    log::error!(
                        "[msg:{}] Failed to parse {enc_type} Signal envelope from {}: {e:?}. Sending nack.",
                        ObservedId::new(info.id.as_str()),
                        info.source.sender.observe()
                    );
                    // |= so a later dedup'd return (false) can't clobber a true
                    // set by a prior iteration in this batch.
                    outcome.had_failure = true;
                    self.report_enc_decrypt_failure(
                        info,
                        enc_index,
                        enc_type,
                        EncDecryptFailureReason::MalformedCiphertext,
                    );
                    outcome.undecryptable |= self
                        .dispatch_undecryptable_event(
                            Arc::clone(info),
                            false,
                            crate::types::events::UnavailableType::Unknown,
                            decrypt_fail_mode,
                        )
                        .await;
                    self.spawn_nack(info, NackReason::ParsingError, None);
                    continue;
                }
            };

            let decrypt_res = {
                adapter.session_store.2 = (info.source.is_from_me
                    && self.cache_config.msg_secret_policy.persists())
                .then(|| Arc::new(WasaReceiveCommit::new(&self, info, padding_version)));
                let decrypt_res = decrypt_session_message(
                    &mut parsed_message,
                    &signal_address,
                    &mut adapter,
                    &mut rng,
                    &self,
                );
                #[cfg(feature = "tracing")]
                let decrypt_res = tracing::Instrument::instrument(
                    decrypt_res,
                    tracing::trace_span!(
                        "wa.recv.session_crypto",
                        ciphertext_bytes = ciphertext_len as u64,
                        enc_type = enc_type
                    ),
                );
                decrypt_res
            }
            .await;

            match decrypt_res {
                Ok(decrypted) => {
                    let plaintext = bytes::Bytes::from(decrypted.plaintext);
                    self.stage_retained_plaintext(
                        info,
                        stanza_origin,
                        (enc_index, enc_type, padding_version),
                        &plaintext,
                    );
                    if let Some(anchor) = &pq_primary_anchor
                        && decrypted.identity_change.is_changed()
                    {
                        self.signal_cache.delete_session(anchor).await;
                    } else if pq_primary_anchor.is_none()
                        && sender_encryption_jid.device == 0
                        && decrypted.identity_change.is_changed()
                    {
                        // The mirror image: an authenticated classic
                        // replacement retires a PQ primary session still
                        // bound to the previous identity, while one already
                        // established for the new identity stays.
                        let current = match decrypted.identity_change.keys() {
                            Some((_, current)) => Some(current),
                            None => {
                                let backend = self
                                    .persistence_manager
                                    .get_device_snapshot()
                                    .backend
                                    .clone();
                                match self
                                    .signal_cache
                                    .get_identity(&signal_address, &*backend)
                                    .await
                                {
                                    Ok(Some(bytes)) => {
                                        wacore::libsignal::protocol::PublicKey::from_djb_public_key_bytes(
                                            &bytes,
                                        )
                                        .ok()
                                        .map(wacore::libsignal::protocol::IdentityKey::new)
                                    }
                                    _ => None,
                                }
                            }
                        };
                        if let Some(current) = current {
                            self.retire_stale_pq_primary_session(&signal_address, &current)
                                .await;
                        }
                    }
                    #[cfg(test)]
                    self.inbound_commit_batch
                        .live_retention
                        .pause_after_stage()
                        .await;
                    // The checkout commit already coupled consumed-prekey deletion
                    // intent to this session. Cancellation after staging cannot lose it.
                    if !local_identity_reacted {
                        let change = decrypted.identity_change;
                        if change.is_changed() {
                            local_identity_reacted = true;
                            self.react_to_local_identity_change(sender_encryption_jid, change);
                        }
                    }
                    // Decrypt succeeded (the ratchet advanced); defer the
                    // plaintext handling until the lock is dropped.
                    outcome.decrypted = true;
                    #[cfg(feature = "metrics")]
                    self.diag_pairwise_success(info);
                    if deferred.is_empty() && payloads_iter.as_slice().is_empty() {
                        deferred.reserve_exact(1);
                    }
                    defer_plaintext(
                        &mut deferred,
                        enc_type,
                        plaintext,
                        padding_version,
                        enc_index,
                        EncNodeAnnotations {
                            state: state.as_deref(),
                            session_type: session_type.as_deref(),
                        },
                    );
                }
                Err(e) if wasa_receive_commit_failed(&e) => {
                    self.defer_wasa_root_receive(
                        info,
                        &mut outcome,
                        enc_index,
                        enc_type,
                        e,
                        payloads_iter.as_slice(),
                    );
                    break;
                }
                Err(e) if pq_primary_anchor.is_some() && pq_anchor_write_failed(&e) => {
                    self.report_enc_decrypt_failure(
                        info,
                        enc_index,
                        enc_type,
                        EncDecryptFailureReason::StorageFailure,
                    );
                    log::warn!("Deferring primary PQ receive after anchor store failure: {e}");
                    self.defer_receive_tail(info, &mut outcome, payloads_iter.as_slice());
                    break;
                }
                Err(e) => {
                    // Handle DuplicatedMessage: This is expected when messages are redelivered during reconnection
                    if let SignalProtocolError::DuplicatedMessage(chain, counter) = e {
                        log::debug!(
                            "Skipping already-processed message from {} (chain {}, counter {}). This is normal during reconnection.",
                            info.source.sender.observe(),
                            chain,
                            counter
                        );
                        // Mark that we saw a duplicate so we can skip skmsg without showing error
                        outcome.duplicate = true;
                        continue;
                    }
                    // Handle UntrustedIdentity: This happens when a user re-installs WhatsApp or changes devices.
                    // The Signal Protocol's security policy rejects messages from new identity keys by default.
                    // We handle this by clearing the old identity (to trust the new one), then retrying decryption.
                    // IMPORTANT: We do NOT delete the session! When the PreKeySignalMessage is processed,
                    // libsignal's `promote_state` will archive the old session as a "previous state".
                    // This allows us to decrypt any in-flight messages that were encrypted with the old session.
                    if let SignalProtocolError::UntrustedIdentity(ref address) = e {
                        log::warn!(
                            "[msg:{}] Received message from untrusted identity: {}. This typically means the sender re-installed WhatsApp or changed their device. Clearing old identity to trust new key (keeping session for in-flight messages).",
                            ObservedId::new(info.id.as_str()),
                            address.observe()
                        );

                        if !deferred.is_empty() {
                            // A whole-cache flush could persist these ratchets
                            // before their plaintexts reach projection. Keep our
                            // permit, project the successful prefix, and leave
                            // recovery to redelivery of the remaining payloads.
                            outcome.recovery_deferred = true;
                            outcome.had_failure = true;
                            self.report_enc_decrypt_failure(
                                info,
                                enc_index,
                                enc_type,
                                EncDecryptFailureReason::NotAttempted,
                            );
                            for remaining in payloads_iter {
                                self.report_enc_decrypt_failure(
                                    info,
                                    remaining.enc_index,
                                    remaining.enc_type.as_wire_str(),
                                    EncDecryptFailureReason::NotAttempted,
                                );
                            }
                            return (outcome, deferred, Some(timer));
                        }

                        // Delete the old, untrusted identity through the signal cache.
                        // NOTE: We intentionally do NOT delete the session here. The session will be
                        // archived (not deleted) when the new PreKeySignalMessage is processed,
                        // allowing decryption of any in-flight messages encrypted with the old session.
                        self.signal_cache.delete_identity(address).await;
                        // The full-cache flush below would otherwise persist
                        // ratchet advances for accumulated drain entries that
                        // have no durable row yet — commit them first. During
                        // the drain that requires the whole quiescence, so this
                        // stanza releases its permit AND its session lock (a
                        // peer stanza may be waiting on the same sender) and
                        // runs commit+flush suspended; its own advances are
                        // already enqueued per-payload, so the release exposes
                        // nothing. A failed commit restores the entries, so the
                        // flush must be skipped too: the retry then fails and
                        // the message is redelivered.
                        if self.inbound_commit_batch.is_active() {
                            // A companion in another lane can hold a permit
                            // while waiting on this account lock. Release both
                            // locks before waiting for the full permit pool.
                            let account_identity =
                                if pq_primary_anchor.is_none() && account_fence.guard.is_some() {
                                    Some(
                                        self.cached_adv_account_identity(sender_encryption_jid)
                                            .await
                                            .ok()
                                            .flatten(),
                                    )
                                } else {
                                    None
                                };
                            drop(session_guard.take());
                            account_fence.guard = None;
                            let (suspension, flushed) = self
                                .with_stanza_permit_suspended(
                                    permit_slot,
                                    lane_generation,
                                    || async {
                                        if !self.commit_inbound_batch_holding_permit().await {
                                            return false;
                                        }
                                        // Flush immediately so the backend is
                                        // updated BEFORE the retry decrypt:
                                        // `is_trusted_identity` reads the
                                        // backend, not the cache.
                                        if self.connection_generation.load(Ordering::Acquire)
                                            != lane_generation
                                        {
                                            return false;
                                        }
                                        self.flush_signal_cache().await.is_ok()
                                    },
                                )
                                .await;
                            if suspension == PermitSuspension::Reconnected {
                                outcome.interrupted = true;
                                self.report_enc_decrypt_failure(
                                    info,
                                    enc_index,
                                    enc_type,
                                    EncDecryptFailureReason::NotAttempted,
                                );
                                for remaining in payloads_iter {
                                    self.report_enc_decrypt_failure(
                                        info,
                                        remaining.enc_index,
                                        remaining.enc_type.as_wire_str(),
                                        EncDecryptFailureReason::NotAttempted,
                                    );
                                }
                                return (outcome, deferred, Some(timer));
                            }
                            let mut account_valid = true;
                            if let Some(previous) = account_identity {
                                account_fence.guard =
                                    self.lock_companion_account(sender_encryption_jid).await;
                                let current = self
                                    .cached_adv_account_identity(sender_encryption_jid)
                                    .await;
                                if previous.is_none() || current.ok().flatten() != previous {
                                    account_valid = false;
                                }
                            } else if let Some(anchor) = &pq_primary_anchor {
                                account_fence.guard = Some(
                                    self.session_lock_for(anchor.as_str())
                                        .await
                                        .lock_arc()
                                        .await,
                                );
                            }
                            session_guard = Some(session_mutex.lock_arc().await);
                            if !account_valid
                                || self.connection_generation.load(Ordering::Acquire)
                                    != lane_generation
                            {
                                outcome.interrupted = true;
                                outcome.had_failure = true;
                                self.report_enc_decrypt_failure(
                                    info,
                                    enc_index,
                                    enc_type,
                                    EncDecryptFailureReason::NotAttempted,
                                );
                                for remaining in payloads_iter {
                                    self.report_enc_decrypt_failure(
                                        info,
                                        remaining.enc_index,
                                        remaining.enc_type.as_wire_str(),
                                        EncDecryptFailureReason::NotAttempted,
                                    );
                                }
                                return (outcome, deferred, Some(timer));
                            }
                            if !flushed {
                                log::warn!(
                                    "Deferring identity-change flush for {}: the drain batch commit or cache flush failed and its entries must stay unflushed",
                                    address.observe()
                                );
                                outcome.had_failure = true;
                                self.report_enc_decrypt_failure(
                                    info,
                                    enc_index,
                                    enc_type,
                                    EncDecryptFailureReason::StorageFailure,
                                );
                                continue;
                            }
                        } else if let Err(e) = self.flush_signal_cache().await {
                            log::warn!(
                                "Failed to flush identity deletion for {}: {e:?}",
                                address.observe()
                            );
                            outcome.had_failure = true;
                            self.report_enc_decrypt_failure(
                                info,
                                enc_index,
                                enc_type,
                                EncDecryptFailureReason::StorageFailure,
                            );
                            continue;
                        }
                        log::info!(
                            "Cleared old identity for {} from cache and backend",
                            address.observe()
                        );

                        // Re-attempt decryption with the new identity
                        log::info!(
                            "[msg:{}] Retrying message decryption for {} after clearing untrusted identity",
                            ObservedId::new(info.id.as_str()),
                            address.observe()
                        );

                        let retry_decrypt_res = decrypt_session_message(
                            &mut parsed_message,
                            &signal_address,
                            &mut adapter,
                            &mut rng,
                            &self,
                        )
                        .await;

                        match retry_decrypt_res {
                            Ok(decrypted) => {
                                let plaintext = bytes::Bytes::from(decrypted.plaintext);
                                self.stage_retained_plaintext(
                                    info,
                                    stanza_origin,
                                    (enc_index, enc_type, padding_version),
                                    &plaintext,
                                );
                                log::debug!(
                                    "[msg:{}] Successfully decrypted message from {} after handling untrusted identity",
                                    ObservedId::new(info.id.as_str()),
                                    address.observe()
                                );
                                // Normally NewOrUnchanged here (the untrusted
                                // identity was deleted+flushed before the retry),
                                // but mirror the main-decode gate so a concurrent
                                // re-save can't drop the signal.
                                if !local_identity_reacted {
                                    let change = decrypted.identity_change;
                                    if change.is_changed() {
                                        local_identity_reacted = true;
                                        self.react_to_local_identity_change(
                                            sender_encryption_jid,
                                            change,
                                        );
                                    }
                                }
                                // Decrypt succeeded after the identity retry;
                                // defer plaintext handling until the lock drops.
                                outcome.decrypted = true;
                                #[cfg(feature = "metrics")]
                                self.diag_pairwise_success(info);
                                defer_plaintext(
                                    &mut deferred,
                                    enc_type,
                                    plaintext,
                                    padding_version,
                                    enc_index,
                                    EncNodeAnnotations {
                                        state: state.as_deref(),
                                        session_type: session_type.as_deref(),
                                    },
                                );
                            }
                            Err(retry_err) if wasa_receive_commit_failed(&retry_err) => {
                                self.defer_wasa_root_receive(
                                    info,
                                    &mut outcome,
                                    enc_index,
                                    enc_type,
                                    retry_err,
                                    payloads_iter.as_slice(),
                                );
                                break;
                            }
                            Err(retry_err) => {
                                // Handle DuplicatedMessage in retry path: This commonly happens during reconnection
                                // when the same message is redelivered by the server after we already processed it.
                                // The first attempt triggered UntrustedIdentity, we cleared the session, but meanwhile
                                // another message from the same sender re-established the session and consumed the counter.
                                // This is benign - the message was already successfully processed.
                                if let SignalProtocolError::DuplicatedMessage(chain, counter) =
                                    retry_err
                                {
                                    log::debug!(
                                        "Message from {} was already processed (chain {}, counter {}) - detected during untrusted identity retry. This is normal during reconnection.",
                                        address.observe(),
                                        chain,
                                        counter
                                    );
                                    outcome.duplicate = true;
                                } else if matches!(retry_err, SignalProtocolError::InvalidPreKeyId)
                                {
                                    // Session may exist under PN address after identity change
                                    let migration = {
                                        let mut future =
                                            std::pin::pin!(self.try_pn_to_lid_migration_decrypt(
                                                sender_encryption_jid,
                                                &signal_address,
                                                &mut parsed_message,
                                                &mut adapter,
                                                &mut rng,
                                                enc_type,
                                                padding_version,
                                                enc_index,
                                                EncNodeAnnotations {
                                                    state: state.as_deref(),
                                                    session_type: session_type.as_deref(),
                                                },
                                                info,
                                                &session_mutex,
                                                &mut session_guard,
                                                &mut account_fence,
                                                &mut deferred,
                                                stanza_origin,
                                            ));
                                        std::future::poll_fn(|cx| {
                                            poll_inbound_phase(future.as_mut(), cx)
                                        })
                                        .await
                                    };
                                    match migration {
                                        MigrationDecryptResult::Decrypted => {
                                            outcome.decrypted = true;
                                            #[cfg(feature = "metrics")]
                                            self.diag_pairwise_success(info);
                                        }
                                        MigrationDecryptResult::Duplicate => {
                                            outcome.duplicate = true;
                                        }
                                        MigrationDecryptResult::Deferred => {
                                            self.defer_receive_tail(
                                                info,
                                                &mut outcome,
                                                payloads_iter.as_slice(),
                                            );
                                            break;
                                        }
                                        MigrationDecryptResult::NotDecrypted(
                                            terminal,
                                            retry_reason,
                                        ) => {
                                            log::debug!(
                                                "[msg:{}] InvalidPreKeyId after identity change for {}. \
                                                 Sending retry receipt with fresh keys.",
                                                ObservedId::new(info.id.as_str()),
                                                address.observe()
                                            );
                                            outcome.had_failure = true;
                                            self.report_enc_decrypt_failure(
                                                info,
                                                enc_index,
                                                enc_type,
                                                terminal.unwrap_or(
                                                    EncDecryptFailureReason::UnknownPreKey,
                                                ),
                                            );
                                            outcome.undecryptable |= self
                                                .handle_decrypt_failure(
                                                    info,
                                                    retry_reason
                                                        .unwrap_or(RetryReason::InvalidKeyId),
                                                    decrypt_fail_mode,
                                                    ack_recipient,
                                                    #[cfg(feature = "metrics")]
                                                    None,
                                                )
                                                .await;
                                        }
                                    }
                                } else {
                                    log::error!(
                                        "[msg:{}] Decryption failed even after clearing untrusted identity for {}: {:?}",
                                        ObservedId::new(info.id.as_str()),
                                        address.observe(),
                                        retry_err
                                    );
                                    // Send retry receipt so the sender resends with a PreKeySignalMessage
                                    // to establish a new session with the new identity
                                    outcome.had_failure = true;
                                    // The retry can fail for a reason that has
                                    // nothing to do with the identity that sent
                                    // it here — a MAC that would not verify, a
                                    // store that would not answer, a signed
                                    // pre-key we no longer hold. `session_error_reason`
                                    // names those the way the sibling arms do.
                                    // What it leaves unclassified keeps
                                    // `UntrustedIdentity`, which on this path is
                                    // the more specific of the two: the retry
                                    // ran after the identity was cleared, and
                                    // nothing else explains it failing.
                                    let reported_reason = match session_error_reason(&retry_err) {
                                        EncDecryptFailureReason::SignalError => {
                                            EncDecryptFailureReason::UntrustedIdentity
                                        }
                                        reason => reason,
                                    };
                                    #[cfg(feature = "metrics")]
                                    let diag_badmac_ctx = (reported_reason
                                        == EncDecryptFailureReason::BadMac)
                                        .then_some(crate::diag::BadMacContext {
                                            enc_kind: if is_prekey {
                                                wacore::telemetry::DiagEncKind::Pkmsg
                                            } else {
                                                wacore::telemetry::DiagEncKind::Msg
                                            },
                                            enc_count: diag_enc_count,
                                        });
                                    #[cfg(feature = "metrics")]
                                    if let Some(ctx) = diag_badmac_ctx {
                                        self.diag_badmac_final(ctx, info);
                                    }
                                    self.report_enc_decrypt_failure(
                                        info,
                                        enc_index,
                                        enc_type,
                                        reported_reason,
                                    );
                                    outcome.undecryptable |= self
                                        .handle_decrypt_failure(
                                            info,
                                            local_crypto_retry_reason(&retry_err)
                                                .unwrap_or(RetryReason::InvalidKey),
                                            decrypt_fail_mode,
                                            ack_recipient,
                                            #[cfg(feature = "metrics")]
                                            diag_badmac_ctx,
                                        )
                                        .await;
                                }
                            }
                        }

                        // Re-issue tctoken so the contact still has a valid token for us.
                        // WA Web ties re-issuance to a primary-device (device 0) identity
                        // change (sendTcTokenWhenDeviceIdentityChange); companion-device
                        // changes don't trigger it.
                        let sender_jid = info.source.sender.clone();
                        if sender_jid.device == 0
                            && !sender_jid.is_bot()
                            && !sender_jid.is_status_broadcast()
                        {
                            let client = self.clone();
                            self.runtime
                                .spawn(Box::pin(async move {
                                    client
                                        .reissue_tc_token_after_identity_change(&sender_jid)
                                        .await;
                                }))
                                .detach();
                        }

                        continue;
                    }

                    // A fresh LID session may hide the PN ratchet, which can still
                    // decrypt a prekey message after its one-time key was consumed.
                    let migration_retry = match e {
                        SignalProtocolError::SessionNotFound(_) => Some(RetryReason::NoSession),
                        SignalProtocolError::BadMac(_) => Some(RetryReason::BadMac),
                        SignalProtocolError::InvalidMessage(_, _) => {
                            Some(RetryReason::InvalidMessage)
                        }
                        SignalProtocolError::InvalidPreKeyId => Some(RetryReason::InvalidKeyId),
                        _ => None,
                    };
                    if let Some(opening_reason) = migration_retry {
                        let migration = {
                            let mut future = std::pin::pin!(self.try_pn_to_lid_migration_decrypt(
                                sender_encryption_jid,
                                &signal_address,
                                &mut parsed_message,
                                &mut adapter,
                                &mut rng,
                                enc_type,
                                padding_version,
                                enc_index,
                                EncNodeAnnotations {
                                    state: state.as_deref(),
                                    session_type: session_type.as_deref(),
                                },
                                info,
                                &session_mutex,
                                &mut session_guard,
                                &mut account_fence,
                                &mut deferred,
                                stanza_origin,
                            ));
                            std::future::poll_fn(|cx| poll_inbound_phase(future.as_mut(), cx)).await
                        };
                        let (terminal, retry_override) = match migration {
                            MigrationDecryptResult::Decrypted => {
                                outcome.decrypted = true;
                                #[cfg(feature = "metrics")]
                                self.diag_pairwise_success(info);
                                continue;
                            }
                            MigrationDecryptResult::Duplicate => {
                                outcome.duplicate = true;
                                continue;
                            }
                            MigrationDecryptResult::Deferred => {
                                self.defer_receive_tail(
                                    info,
                                    &mut outcome,
                                    payloads_iter.as_slice(),
                                );
                                break;
                            }
                            MigrationDecryptResult::NotDecrypted(reason, retry) => (reason, retry),
                        };

                        match opening_reason {
                            RetryReason::NoSession => debug!(
                                "[msg:{}] No session found for {} message from {}. Sending retry receipt to request session establishment.",
                                ObservedId::new(info.id.as_str()),
                                enc_type,
                                info.source.sender.observe()
                            ),
                            RetryReason::InvalidKeyId => log::debug!(
                                "[msg:{}] Decryption failed for {} message from {} due to InvalidPreKeyId. \
                                 Sender is using a prekey we don't have (likely session established while offline). \
                                 Sending retry receipt with fresh prekeys.",
                                ObservedId::new(info.id.as_str()),
                                enc_type,
                                info.source.sender.observe()
                            ),
                            _ => log::log!(
                                decrypt_fail_log_level(decrypt_fail_mode),
                                "[msg:{}] Decryption failed for {} message from {} due to {opening_reason:?}. \
                                 Sending retry receipt.",
                                ObservedId::new(info.id.as_str()),
                                enc_type,
                                info.source.sender.observe()
                            ),
                        }
                        outcome.had_failure = true;
                        let reported_reason = terminal.unwrap_or_else(|| session_error_reason(&e));
                        #[cfg(feature = "metrics")]
                        let diag_badmac_ctx = (reported_reason == EncDecryptFailureReason::BadMac)
                            .then_some(crate::diag::BadMacContext {
                                enc_kind: if is_prekey {
                                    wacore::telemetry::DiagEncKind::Pkmsg
                                } else {
                                    wacore::telemetry::DiagEncKind::Msg
                                },
                                enc_count: diag_enc_count,
                            });
                        #[cfg(feature = "metrics")]
                        if let Some(ctx) = diag_badmac_ctx {
                            self.diag_badmac_final(ctx, info);
                        }
                        self.report_enc_decrypt_failure(info, enc_index, enc_type, reported_reason);
                        outcome.undecryptable |= self
                            .handle_decrypt_failure(
                                info,
                                retry_override.unwrap_or(opening_reason),
                                decrypt_fail_mode,
                                ack_recipient,
                                #[cfg(feature = "metrics")]
                                diag_badmac_ctx,
                            )
                            .await;
                        continue;
                    } else if matches!(
                        e,
                        SignalProtocolError::InvalidSignedPreKeyId
                            | SignalProtocolError::InvalidKyberPreKeyId
                    ) {
                        // WA Web classifies this as SignalRetryable; the catch-all
                        // nack would permanently drop the stanza from the offline
                        // queue. Mirrors the sibling InvalidPreKeyId arm. A
                        // missing Kyber prekey ends the same way in WA Web
                        // (`WASignalCipher` falls back to a classic derivation
                        // that cannot match), and skips the PN migration: that
                        // only moves classic sessions.
                        log::debug!(
                            "[msg:{}] Decryption failed for {} message from {} due to {:?}. \
                             Sender used a prekey we no longer hold. Sending retry receipt with fresh prekeys.",
                            ObservedId::new(info.id.as_str()),
                            enc_type,
                            info.source.sender.observe(),
                            e
                        );

                        outcome.had_failure = true;
                        self.report_enc_decrypt_failure(
                            info,
                            enc_index,
                            enc_type,
                            EncDecryptFailureReason::UnknownPreKey,
                        );
                        outcome.undecryptable |= self
                            .handle_decrypt_failure(
                                info,
                                RetryReason::InvalidKeyId,
                                decrypt_fail_mode,
                                ack_recipient,
                                #[cfg(feature = "metrics")]
                                None,
                            )
                            .await;
                        continue;
                    } else if let Some(reason) = local_crypto_retry_reason(&e) {
                        // Our backend did not judge the ciphertext. Keep the
                        // same packet recoverable after a transient outage.
                        outcome.had_failure = true;
                        self.report_enc_decrypt_failure(
                            info,
                            enc_index,
                            enc_type,
                            EncDecryptFailureReason::LocalCryptoFailure,
                        );
                        outcome.undecryptable |= self
                            .handle_decrypt_failure(
                                info,
                                reason,
                                decrypt_fail_mode,
                                ack_recipient,
                                #[cfg(feature = "metrics")]
                                None,
                            )
                            .await;
                        continue;
                    } else {
                        // Catch-all → WA Web's UnhandledError nack (500).
                        log::error!(
                            "[msg:{}] Batch session decrypt failed (type: {}) from {}: {:?}. Sending nack.",
                            ObservedId::new(info.id.as_str()),
                            enc_type,
                            info.source.sender.observe(),
                            e
                        );
                        outcome.had_failure = true;
                        self.report_enc_decrypt_failure(
                            info,
                            enc_index,
                            enc_type,
                            signal_error_reason(&e),
                        );
                        outcome.undecryptable |= self
                            .dispatch_undecryptable_event(
                                Arc::clone(info),
                                false,
                                crate::types::events::UnavailableType::Unknown,
                                decrypt_fail_mode,
                            )
                            .await;
                        self.spawn_nack(info, NackReason::UnhandledError, None);
                        continue;
                    }
                }
            }
        }

        // Release the per-sender session lock before handling plaintext:
        // handle_decrypted_plaintext never touches this session's ratchet (only the
        // decrypt above does), so a concurrent same-sender stanza can decrypt while
        // this one dispatches. Safe because the buffer drains before we return (SKDM
        // still precedes PASS 2's group decrypt) and per-chat order is owned by the
        // serial chat-lane worker, not this guard. Matches whatsmeow.
        drop(session_guard);
        drop(account_fence);

        // Keep the existing measurement boundary through plaintext projection.
        (outcome, deferred, Some(timer))
    }

    #[cfg(all(test, feature = "instance-clock"))]
    pub(super) async fn group_expiry_outcome_for_test(
        self: Arc<Self>,
        payloads: &[EncPayload],
        info: &Arc<MessageInfo>,
    ) -> bool {
        self.process_group_enc_batch(
            payloads,
            info,
            &info.source.sender,
            crate::types::events::DecryptFailMode::Show,
            None,
            raw_pending::StanzaOrigin::new(),
        )
        .await
        .unwrap()
        .expired_only
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.group_decrypt", level = "debug", skip_all, fields(chat = %info.source.chat.observe(), sender = %info.source.sender.observe(), msg_id = %ObservedId::new(info.id.as_str())), err(Debug)))]
    async fn process_group_enc_batch(
        self: Arc<Self>,
        payloads: &[EncPayload],
        info: &Arc<MessageInfo>,
        _sender_encryption_jid: &Jid,
        decrypt_fail_mode: crate::types::events::DecryptFailMode,
        ack_recipient: Option<&Jid>,
        stanza_origin: raw_pending::StanzaOrigin,
    ) -> Result<GroupBatchOutcome, DecryptionError> {
        if payloads.is_empty() {
            return Ok(GroupBatchOutcome::default());
        }
        // Web's decryptEnc only admits skmsg for a group or broadcast from.
        // This is a per-payload validation result, not a Signal error: reject
        // before consulting any sender key, while preserving useful session
        // siblings and their durable ownership in the outer response plan.
        if info.is_status_stanza
            && !info.source.chat.is_group()
            && info.source.chat.server != wacore_binary::Server::Broadcast
        {
            for payload in payloads {
                self.report_enc_decrypt_failure(
                    info,
                    payload.enc_index,
                    payload.enc_type.as_wire_str(),
                    EncDecryptFailureReason::NotAttempted,
                );
            }
            return Ok(GroupBatchOutcome {
                unanswered_validation_failure: Some(NackReason::ParsingError),
                ..Default::default()
            });
        }
        let mut adapter = self.signal_adapter();

        let sender_address = info.source.sender.to_protocol_address();
        let sender_key_name = make_sender_key_name(&info.source.chat, &sender_address);

        // Two workers for the same (group, sender) can coexist after a chat-lane
        // eviction; without a lock they race the ratchet advance and drop a chain
        // step, leaving later skmsg undecryptable until the sender rotates an SKDM.
        // The 1:1 path holds the analogous session_lock_for around its decrypt.
        let chain_lock = adapter
            .sender_key_store
            .sender_key_lock(&sender_key_name)
            .await;

        // Derive the terminal outcome from the decisions made for each slot;
        // time may cross expiry while a decrypt waits for the sender-key lock.
        let status_context = info.is_status_stanza || info.source.chat.is_status_broadcast();
        let mut expired_only = status_context;
        let mut skdm_only = true;
        let mut plaintext_failed = false;
        let mut pending_retry = None;
        let mut device_sync_binding: Option<(Option<Jid>, u64)> = None;
        let mut response_claimed = false;

        for payload in payloads {
            let padding_version = payload.padding_version;
            let enc_index = payload.enc_index;
            let enc_type = payload.enc_type.as_wire_str();

            log::debug!(
                "Looking up sender key for group {} with sender address {} (from sender JID: {})",
                info.source.chat.observe(),
                sender_address.observe(),
                info.source.sender.observe()
            );

            let decrypt_result = {
                let _chain_guard = chain_lock.lock().await;
                // A refcount bump: the skmsg stays a slice of the frame buffer
                // through parsing rather than being copied per message.
                if let Some(provider) = self.runtime.crypto_provider() {
                    wacore::libsignal::protocol::group_decrypt_shared_with_provider(
                        &*provider,
                        payload.ciphertext.clone(),
                        &mut adapter.sender_key_store,
                        &sender_key_name,
                    )
                    .await
                } else {
                    group_decrypt_shared(
                        payload.ciphertext.clone(),
                        &mut adapter.sender_key_store,
                        &sender_key_name,
                    )
                    .await
                }
            };

            match decrypt_result {
                Ok(padded_plaintext) => {
                    expired_only = false;
                    let padded_plaintext = bytes::Bytes::from(padded_plaintext);
                    self.stage_retained_plaintext(
                        info,
                        stanza_origin,
                        (enc_index, enc_type, padding_version),
                        &padded_plaintext,
                    );
                    #[cfg(test)]
                    self.inbound_commit_batch
                        .live_retention
                        .pause_after_stage()
                        .await;
                    // Sync device list if sender is unknown, but still process
                    // the message. Signal decryption success already proves the
                    // sender holds the session key — discarding would only add
                    // latency via an unnecessary retry round-trip.
                    let sync_binding = self.device_sync_account_and_revision();
                    if !self.is_from_known_device(&info.source.sender).await {
                        debug!(
                            "[msg:{}] Unknown device {}, triggering device sync",
                            ObservedId::new(info.id.as_str()),
                            info.source.sender.observe()
                        );
                        self.handle_unknown_device_sync_bound(info, sync_binding)
                            .await;
                    }

                    match self
                        .handle_decrypted_plaintext_in_scope(
                            "skmsg",
                            padded_plaintext,
                            padding_version,
                            PlaintextSlot {
                                index: enc_index,
                                annotations: payload.annotations(),
                                producer: stanza_origin,
                                receipt: None,
                                history_replay: false,
                            },
                            info,
                        )
                        .await
                    {
                        Ok(outcome) => {
                            skdm_only &= outcome.skdm_only;
                            response_claimed |= !outcome.skdm_only;
                        }
                        Err(e) => {
                            skdm_only = false;
                            plaintext_failed = true;
                            log::warn!("Failed processing group plaintext (batch): {e:?}");
                            self.report_enc_decrypt_failure(
                                info,
                                enc_index,
                                enc_type,
                                EncDecryptFailureReason::PlaintextUnusable,
                            );
                        }
                    }
                }
                Err(SignalProtocolError::DuplicatedMessage(iteration, counter)) => {
                    skdm_only = false;
                    expired_only = false;
                    response_claimed = true;
                    log::debug!(
                        "Skipping already-processed sender key message from {} in group {} (iteration {}, counter {}). This is normal during reconnection.",
                        info.source.sender.observe(),
                        info.source.chat.observe(),
                        iteration,
                        counter
                    );
                    // Redelivered duplicate: ack it so the server drops it from the
                    // offline queue. Raw status stanzas use this same durable
                    // response path. With a durability hook,
                    // a buffered copy means the original commit never acked: replay it.
                    self.ack_or_replay_to_hook(info).await;
                }
                Err(SignalProtocolError::NoSenderKeyState(msg)) => {
                    if info.is_expired_status_with(|| self.runtime.wall_time_utc()) {
                        // Expiry deliberately ends recovery for this slot, but
                        // cannot poison a useful sibling's durable receipt.
                        self.report_raw_enc_decrypt_failure(
                            info,
                            enc_index,
                            Some(enc_type),
                            EncDecryptFailureReason::NoSenderKey,
                        );
                        log::debug!(
                            "[msg:{}] Skipping retry for expired status from {}",
                            ObservedId::new(info.id.as_str()),
                            info.source.sender.observe()
                        );
                        continue;
                    }

                    // An intentionally ignored expired error must not erase
                    // a protocol-only sibling's successful response.
                    skdm_only = false;
                    expired_only = false;
                    self.report_enc_decrypt_failure(
                        info,
                        enc_index,
                        enc_type,
                        EncDecryptFailureReason::NoSenderKey,
                    );

                    let sync_binding = self.device_sync_account_and_revision();
                    let is_unknown_device = !self.is_from_known_device(&info.source.sender).await;
                    let retry_reason = if is_unknown_device {
                        RetryReason::UnknownCompanionNoPrekey
                    } else {
                        RetryReason::NoSession
                    };

                    debug!(
                        "No sender key state for group message [msg:{}] from {}: {}. Sending retry receipt.",
                        ObservedId::new(info.id.as_str()),
                        info.source.sender.observe(),
                        msg
                    );

                    if status_context {
                        if is_unknown_device {
                            device_sync_binding = Some(sync_binding);
                        }
                        pending_retry = Some(retry_reason);
                        continue;
                    }
                    response_claimed = true;
                    if is_unknown_device {
                        self.handle_unknown_device_sync_bound(info, sync_binding)
                            .await;
                    }

                    self.handle_decrypt_failure(
                        info,
                        retry_reason,
                        decrypt_fail_mode,
                        ack_recipient,
                        #[cfg(feature = "metrics")]
                        None,
                    )
                    .await;
                }
                Err(e) => {
                    // Envelope and storage failures are named by the shared
                    // classifier; only what it leaves unnamed is refined by the
                    // same predicate the retry decision uses, so the reported
                    // cause and the recovery the client chose cannot disagree.
                    let reason = match signal_error_reason(&e) {
                        EncDecryptFailureReason::SignalError
                            if group_decrypt_retry_reason(&e).is_some() =>
                        {
                            EncDecryptFailureReason::InvalidMessage
                        }
                        reason => reason,
                    };
                    if info.is_expired_status_with(|| self.runtime.wall_time_utc()) {
                        self.report_raw_enc_decrypt_failure(
                            info,
                            enc_index,
                            Some(enc_type),
                            reason,
                        );
                        log::debug!(
                            "[msg:{}] Ignoring decrypt error for expired status from {}: {:?}",
                            ObservedId::new(info.id.as_str()),
                            info.source.sender.observe(),
                            e
                        );
                        continue;
                    }
                    skdm_only = false;
                    expired_only = false;
                    self.report_enc_decrypt_failure(info, enc_index, enc_type, reason);

                    // Recoverable sender-key desync: retry receipt (prompts an SKDM
                    // resend), not a 500 NACK that would drop the message permanently.
                    if let Some(reason) = group_decrypt_retry_reason(&e) {
                        if status_context {
                            pending_retry = Some(reason);
                            continue;
                        }
                        response_claimed = true;
                        log::log!(
                            decrypt_fail_log_level(decrypt_fail_mode),
                            "Group batch decrypt failed [msg:{}] for group {} sender {}: {:?}. Sending retry receipt.",
                            ObservedId::new(info.id.as_str()),
                            ObservedJid::from(sender_key_name.group_id()),
                            sender_address.observe(),
                            e
                        );
                        self.handle_decrypt_failure(
                            info,
                            reason,
                            decrypt_fail_mode,
                            ack_recipient,
                            #[cfg(feature = "metrics")]
                            None,
                        )
                        .await;
                        continue;
                    }

                    log::log!(
                        decrypt_fail_log_level(decrypt_fail_mode),
                        "Group batch decrypt failed [msg:{}] for group {} sender {}: {:?}",
                        ObservedId::new(info.id.as_str()),
                        ObservedJid::from(sender_key_name.group_id()),
                        sender_address.observe(),
                        e
                    );
                    // Web retries even unclassified Signal decrypt failures.
                    // Aggregate the status response first so a useful sibling
                    // can reach its durable owner before requesting recovery.
                    // Ordinary messages keep their existing NACK path.
                    if status_context {
                        pending_retry = Some(RetryReason::UnknownError);
                        continue;
                    }
                    response_claimed = true;
                    self.dispatch_undecryptable_event(
                        Arc::clone(info),
                        false,
                        crate::types::events::UnavailableType::Unknown,
                        decrypt_fail_mode,
                    )
                    .await;
                    self.spawn_nack(info, NackReason::UnhandledError, None);
                }
            }
        }
        Ok(GroupBatchOutcome {
            expired_only,
            skdm_only,
            unanswered_validation_failure: (plaintext_failed && !response_claimed)
                .then_some(NackReason::InvalidProtobuf),
            // Web chooses one recovery result after processing all encrypted
            // children and flushing Signal writes. Do not spend retry attempts
            // or emit a cap ACK while a useful sibling still owns its commit.
            // Failed journal scopes suppress successful/duplicate receipts too.
            retry_reason: pending_retry
                .filter(|_| !response_claimed || self.inbound_journal_enabled()),
            device_sync_binding,
        })
    }

    /// WA Web: online → `syncDeviceListJob`, offline → `OfflinePendingDeviceCache`.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.unknown_device_sync", level = "debug", skip_all, fields(sender = %info.source.sender.observe(), msg_id = %ObservedId::new(info.id.as_str()))))]
    async fn handle_unknown_device_sync_bound(
        self: &Arc<Self>,
        info: &MessageInfo,
        (account, account_revision): (Option<Jid>, u64),
    ) {
        self.schedule_unknown_device_sync_bound(
            info.source.sender.to_non_ad(),
            info.is_offline,
            account,
            account_revision,
        )
        .await;
    }

    /// Refresh a user's device list after encountering one of their devices that
    /// is missing from our registry. Offline arrivals queue for the deferred
    /// `doPendingDeviceSync` batch; online arrivals invalidate + usync
    /// immediately. WA Web: online `syncDeviceListJob`, offline
    /// `OfflinePendingDeviceCache`.
    ///
    /// The paths dedup separately. Queued offline work stays queued until a
    /// flush succeeds, so it must never block an online refresh for the same
    /// user, and an online refresh in flight dedups only other online
    /// arrivals for that user on the same connection. The online claim
    /// leaves when the refresh finishes: left in place, it would outlive
    /// the refresh by the whole connection, and a user who added a second
    /// new device weeks later would never get another refresh. WA Web's
    /// `syncDeviceListJob` is likewise keyed only while the job runs.
    #[cfg(test)]
    pub(crate) async fn schedule_unknown_device_sync(
        self: &Arc<Self>,
        user_jid: Jid,
        is_offline: bool,
    ) {
        let (account, account_revision) = self.device_sync_account_and_revision();
        self.schedule_unknown_device_sync_bound(user_jid, is_offline, account, account_revision)
            .await;
    }

    /// Admission under the producer's account binding, captured when
    /// the producer accepted the event. A producer that waits (a
    /// detached retry handler behind a device lookup) must not
    /// sample the account after the wait: its contact would be
    /// queued or claimed under a replacement account that never
    /// produced the event. Offline work stays eligible across a
    /// connection change while the binding is unchanged.
    #[inline(never)]
    pub(crate) async fn schedule_unknown_device_sync_bound(
        self: &Arc<Self>,
        user_jid: Jid,
        is_offline: bool,
        account: Option<Jid>,
        account_revision: u64,
    ) {
        if is_offline {
            if self.pending_device_sync.add_offline(
                &user_jid,
                account.as_ref(),
                account_revision,
                || self.device_sync_account_and_revision(),
            ) {
                log::debug!(
                    "Queueing {} for pending device sync (offline)",
                    user_jid.observe()
                );
            }
            let generation = self.connection_generation.load(Ordering::Acquire);
            if self.pending_device_sync.offline_flush_started(generation) {
                crate::usync::spawn_offline_device_followups(
                    self.clone(),
                    vec![user_jid],
                    (account, account_revision),
                );
            }
            return;
        }

        let generation = self.connection_generation.load(Ordering::SeqCst);
        let Some((epoch, bound_account, bound_revision)) = self.pending_device_sync.add_online(
            &user_jid,
            generation,
            account.as_ref(),
            account_revision,
            || {
                let (account, revision) = self.device_sync_account_and_revision();
                (
                    account,
                    revision,
                    self.connection_generation.load(Ordering::SeqCst),
                )
            },
        ) else {
            return;
        };
        // Bind the refresh scope here, at schedule time and in the same
        // synchronous section as the claim. Capturing it on the task's
        // first poll would bind a delayed task to whatever connection
        // replaced this one meanwhile.
        let scope =
            self.capture_device_refresh_scope(&bound_account, epoch, bound_revision, generation);

        log::debug!(
            "Triggering immediate device sync for {}",
            user_jid.observe()
        );
        // A guard, not a trailing call, and built before the spawn rather
        // than inside the task: the refresh can fail, be cancelled with the
        // runtime, or be dropped before its first poll, and in every case
        // the claim must not outlive the work it was deduplicating. The
        // guard carries the client, so the task needs no second clone.
        // The task rechecks the schedule-time scope (originating
        // generation, shutdown signal, socket, and binding) before
        // querying and at send time inside the scoped fetch: the claim
        // guard only protects the removal, and a delayed task must not act
        // on a replacement connection or account. The fetch bypasses
        // cache reads, so no pre-fetch deletion is needed and the
        // previous record survives a failed reply.
        let release_jid = user_jid.clone();
        let release = scopeguard::guard(Arc::clone(self), move |client| {
            client
                .pending_device_sync
                .remove_online(&release_jid, generation, epoch);
        });
        self.runtime
            .spawn(Box::pin(async move {
                let _release = release;
                let Some(scope) = &scope else {
                    return;
                };
                // A hash-only device update records a data touch for
                // its contact while this refresh is in flight, so the
                // reply loses the topology compare-and-publish and the
                // scoped fetch fails stale. The offline flush retains
                // that work in its queue, but this online claim has no
                // queue behind it: retry boundedly while the scope is
                // still live, or the update is dropped. A retired
                // scope fails the liveness check and never retries on
                // a replacement connection or account.
                for attempt in 0..crate::usync::DEVICE_REFRESH_MAX_ATTEMPTS {
                    if !scope.is_live(&_release) {
                        return;
                    }
                    match Box::pin(
                        _release.get_user_devices_scoped(std::slice::from_ref(&user_jid), scope),
                    )
                    .await
                    {
                        Ok(_) => return,
                        Err(e)
                            if e.is_stale_device_response()
                                && attempt + 1 < crate::usync::DEVICE_REFRESH_MAX_ATTEMPTS => {}
                        Err(e) => {
                            log::warn!("Immediate device sync failed: {e:?}");
                            return;
                        }
                    }
                }
            }))
            .detach();
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.handle_plaintext", level = "debug", skip_all, fields(chat = %info.source.chat.observe(), sender = %info.source.sender.observe(), msg_id = %ObservedId::new(info.id.as_str()), enc_type = %enc_type), err(Debug)))]
    #[cfg(any(test, feature = "bench-harness"))]
    pub(crate) async fn handle_decrypted_plaintext(
        self: &Arc<Self>,
        enc_type: &'static str,
        padded_plaintext: Vec<u8>,
        padding_version: u8,
        enc_index: usize,
        annotations: EncNodeAnnotations<'_>,
        info: &Arc<MessageInfo>,
    ) -> Result<PlaintextHandleOutcome, PlaintextHandleError> {
        self.handle_decrypted_plaintext_in_scope(
            enc_type,
            padded_plaintext.into(),
            padding_version,
            PlaintextSlot {
                index: enc_index,
                annotations,
                producer: raw_pending::StanzaOrigin::new(),
                receipt: None,
                history_replay: false,
            },
            info,
        )
        .await
    }

    pub(super) async fn handle_decrypted_plaintext_in_scope(
        self: &Arc<Self>,
        enc_type: &'static str,
        padded_plaintext: bytes::Bytes,
        padding_version: u8,
        slot: PlaintextSlot<'_>,
        info: &Arc<MessageInfo>,
    ) -> Result<PlaintextHandleOutcome, PlaintextHandleError> {
        let PlaintextSlot {
            index: enc_index,
            annotations,
            producer: stanza_origin,
            receipt,
            history_replay,
        } = slot;
        let origin = raw_pending::DeliveryOrigin {
            stanza: stanza_origin,
            position: enc_index,
        };
        let unpadded_len = wacore::messages::MessageUtils::unpadded_message_len(
            &padded_plaintext,
            padding_version,
        )
        .inspect_err(|_| self.finish_retained_raw(origin))?;
        let mut source = padded_plaintext;
        source.truncate(unpadded_len);

        // Emitted before decoding, so a payload this build cannot decode still
        // reaches a consumer that wants it. Nothing is cloned while no lease is
        // held, and a `Bytes` clone is a refcount bump when one is.
        if self.decrypted_payload_forwarding_enabled() {
            self.core.event_bus.dispatch(Event::DecryptedPayload(
                wacore::types::events::DecryptedPayload::builder()
                    .info(Arc::clone(info))
                    .enc_index(enc_index)
                    .enc_type(enc_type)
                    .maybe_state(annotations.state.map(str::to_owned))
                    .maybe_session_type(annotations.session_type.map(str::to_owned))
                    .payload(source.clone())
                    .build(),
            ));
        }

        // Retain the exact unpadded carrier before detached-history decode,
        // DSM unwrapping or consumer projection construction can discard it.
        let carrier = self
            .inbound_journal_enabled()
            .then(|| u32::try_from(enc_index).map(|index| (Some(index), source.clone())))
            .transpose()?;
        // Recognize canonical SKDM carriers without walking every decoded field.
        // The owned decoder still validates the complete message below.
        const SKDM_TAG: u32 = (waproto::tags::message::SENDER_KEY_DISTRIBUTION_MESSAGE << 3) | 2;
        let skdm_carrier = source
            .first()
            .is_some_and(|&byte| u32::from(byte) == SKDM_TAG)
            && wacore::messages::has_only_sender_key_distribution_top_level_fields(&source)
                .unwrap_or(false);
        let (original_msg, history_sync_taken) =
            wacore::messages::decode_unpadded_detached_history_sync(source)
                .inspect_err(|_| self.finish_retained_raw(origin))?;
        // Genuine trusted live intake completes the matching on-demand
        // slot immediately after decode, before any auxiliary handling
        // below can fail or return and strand the answered ask in its
        // slot until expiry. Retained raw replay carries provenance
        // instead, so redelivery cannot complete a fresh ask.
        if !history_replay
            && info.source.is_from_me
            && info.source.sender.device == 0
            && let Some(history_sync) = history_sync_taken.as_ref()
        {
            crate::history_sync::complete_on_demand_history_slot(self, history_sync);
        }
        log::debug!(
            "[msg:{}] Successfully decrypted message from {}: type={} [batch path]",
            ObservedId::new(info.id.as_str()),
            info.source.sender.observe(),
            enc_type
        );

        // Validate DSM presence against sender identity
        // (WAWebHandleMsgError.DeviceSentMessageError)
        if original_msg.device_sent_message.is_set() && !info.source.is_from_me {
            warn!(
                "[msg:{}] DeviceSentMessage present but sender {} is not self",
                ObservedId::new(info.id.as_str()),
                info.source.sender.observe(),
            );
        }

        // WA Web validateBclHash: a self-synced broadcast/status carries a
        // phashV2 of the broadcast recipients in deviceSentMessage.phash.
        // Recompute over our <participants> view and warn on divergence. We log
        // only (no drop) until the participant hash form is confirmed live.
        if let Some(dsm) = original_msg.device_sent_message.as_option()
            && let Some(expected) = dsm.phash.as_deref()
            && !info.bcl_participants.is_empty()
            && !wacore::messages::MessageUtils::validate_bcl_hash(&info.bcl_participants, expected)
        {
            warn!(
                "[msg:{}] bcl hash mismatch on device-sent broadcast (expected={expected}); \
                 keeping message (validate-only)",
                ObservedId::new(info.id.as_str()),
            );
        }

        // Unwrap DeviceSentMessage wrapper (self-sent messages synced from
        // the primary device). The actual content (reactions, text, etc.)
        // is nested inside device_sent_message.message and must be
        // extracted before protocol checks or dispatch.
        let mut msg = wacore::messages::unwrap_device_sent(original_msg);
        let skdm_only = skdm_carrier || wacore::messages::is_sender_key_distribution_only(&mut msg);

        if info.source.chat.is_group()
            && let Some(protocol) = msg.protocol_message.as_option()
            && protocol.r#type == Some(wa::message::protocol_message::Type::REVOKE)
            && let Some(key) = protocol.key.as_option()
            && let Some(id) = key.id.as_deref().filter(|id| !id.is_empty())
            && key
                .remote_jid
                .as_deref()
                .and_then(|jid| jid.parse::<Jid>().ok())
                .is_some_and(|chat| chat == info.source.chat)
        {
            let snapshot = self.persistence_manager.get_device_snapshot();
            let participant = key
                .participant
                .as_deref()
                .and_then(|jid| jid.parse::<Jid>().ok());
            let targets_self = participant.as_ref().is_some_and(|participant| {
                snapshot
                    .pn
                    .iter()
                    .chain(snapshot.lid.iter())
                    .any(|own| wacore::types::jid::same_account_user(own, participant))
            });
            // Sender revokes use the authenticated sender's perspective of fromMe.
            // Admin revokes name the original author explicitly.
            let own_revoke = info.source.is_from_me
                && key.from_me == Some(true)
                && (key.participant.is_none() || targets_self);
            let admin_revoke =
                info.edit == wacore::types::message::EditAttribute::AdminRevoke && targets_self;
            if own_revoke || admin_revoke {
                self.cancel_group_message_repair(&info.source.chat, id);
            }
        }

        // Post-decryption logic (SKDM, sync keys, etc.)
        if let Some(skdm) = msg.sender_key_distribution_message.as_option()
            && let Some(axolotl_bytes) = &skdm.axolotl_sender_key_distribution_message
        {
            let result = self
                .handle_sender_key_distribution_message(
                    &info.source.chat,
                    &info.source.sender,
                    &info.id,
                    axolotl_bytes,
                )
                .await;
            if let Err(error) = result {
                if matches!(error, crate::features::SignalError::InvalidInput(_)) {
                    if skdm_only {
                        self.finish_retained_raw(origin);
                        return Err(error.into());
                    }
                    // Renderable content has independent ownership from an
                    // invalid auxiliary sender-key distribution. Its original
                    // carrier remains retained until consumer commit succeeds.
                    warn!(
                        "[msg:{}] Ignoring malformed auxiliary SKDM: {error}",
                        ObservedId::new(info.id.as_str())
                    );
                } else {
                    return Err(error.into());
                }
            }
        }

        // A peer-provided key could forge app-state mutations, so match WA Web's
        // `isMeAccount(from)` gate before accepting a share.
        if let Some(protocol_msg) = msg.protocol_message.as_option()
            && let Some(keys) = protocol_msg.app_state_sync_key_share.as_option()
        {
            if info.source.is_from_me {
                self.handle_app_state_sync_key_share(keys).await;
            } else {
                warn!(
                    "[msg:{}] Dropping app_state_sync_key_share from non-self sender {}",
                    ObservedId::new(info.id.as_str()),
                    info.source.sender.observe()
                );
            }
        }

        let mut app_state_key_share_job = None;
        if let Some(protocol_msg) = msg.protocol_message.as_option()
            && let Some(request) = protocol_msg.app_state_sync_key_request.as_option()
        {
            if info.source.is_from_me {
                app_state_key_share_job = Some((info.source.sender.clone(), request.clone()));
            } else {
                warn!(
                    "[msg:{}] Dropping app_state_sync_key_request from non-self sender {}",
                    ObservedId::new(info.id.as_str()),
                    info.source.sender.observe()
                );
            }
        }

        // 1:1 LID-migration mappings are pushed by the primary to its own
        // companions (WA Web HandleMsgProcess -> setLidMigrationMappings).
        // Self-only: a peer could otherwise flip the account to LID addressing
        // and poison the LID-PN cache.
        if let Some(protocol_msg) = msg.protocol_message.as_option()
            && let Some(mapping_sync) = protocol_msg.lid_migration_mapping_sync_message.as_option()
        {
            if info.source.is_from_me {
                self.handle_lid_migration_mapping_sync(mapping_sync).await;
            } else {
                warn!(
                    "[msg:{}] Dropping lid_migration_mapping_sync from non-self sender {}",
                    ObservedId::new(info.id.as_str()),
                    info.source.sender.observe()
                );
            }
        }

        // PDO responses come from our own account (is_from_me) via device 0 (primary phone)
        if info.source.is_from_me
            && let Some(protocol_msg) = msg.protocol_message.as_option()
            && let Some(pdo_response) = protocol_msg
                .peer_data_operation_request_response_message
                .as_option()
        {
            // PDO recovery holds a decoded WebMessageInfo across storage awaits.
            // Allocate that rare future here so every chat lane need not carry it.
            Box::pin(self.handle_pdo_response(pdo_response, info)).await;
        }

        // history_sync_notification is self-only (our phone drives history sync).
        // A spoofed one from a peer would force a download of attacker-controlled
        // history, so honour it only from self. WA Web
        // `WAWebHandleHistorySyncNotification` gates on `isMePrimaryNonLid`.
        if let Some(history_sync) = history_sync_taken {
            if info.source.is_from_me
                && info.source.sender.device == 0
                && self.history_sync_durability_hook().is_none()
            {
                self.handle_history_sync(info.id.to_string(), history_sync)
                    .await;
            } else if !info.source.is_from_me || info.source.sender.device != 0 {
                warn!(
                    "[msg:{}] Dropping history_sync_notification from non-self sender {}",
                    ObservedId::new(info.id.as_str()),
                    info.source.sender.observe()
                );
            }
        }

        // Skip dispatch for messages that only carry sender key distribution
        // (protocol-level key exchange) with no user-visible content.
        // These arrive as a separate pkmsg enc node alongside the actual
        // group message (skmsg) and would otherwise surface as "unknown".
        if skdm_only {
            log::debug!(
                "[msg:{}] Skipping event dispatch for sender key distribution message",
                ObservedId::new(info.id.as_str())
            );
            // This protocol-only slot never enters the commit path. Failed or
            // canceled processing leaves its retained plaintext for replay.
            self.finish_retained_raw(origin);
            Ok(PlaintextHandleOutcome {
                skdm_only: true,
                ..Default::default()
            })
        } else {
            // The probe may have already materialized a secret envelope while
            // fingerprinting; hand it to dispatch instead of resolving the
            // parent secret a second time.
            let producer = self
                .inbound_journal_enabled()
                .then(|| DispatchKey::new(stanza_origin));
            let (delivered, commit_state) = match self
                .probe_message_dispatch(info, &msg, producer)
                .await
            {
                ProbeOutcome::Rejected => {
                    self.drop_rejected_edit_revoke(info, Some(origin), receipt.as_ref());
                    (true, Some(InboundCommitState::Durable))
                }
                ProbeOutcome::Suppress { decrypted } => {
                    // The event is a duplicate; the message secret it carries may not
                    // be. Capture is write-behind and can drop an entry when its
                    // backend is down, and this branch skips `dispatch_parsed_message`,
                    // which is the only other caller: without this the resend is the
                    // second chance we would have thrown away, and every later
                    // encrypted edit, reaction or comment on that parent stays
                    // unopenable. It is a no-op for a message carrying no secret.
                    self.maybe_capture_inbound_msg_secret(&msg, info).await;
                    // The sender resent a message we already handed to consumers. Ack
                    // it the way the ratchet-level duplicate is acked, so a registered
                    // durability hook still gets its replay instead of a bare ack.
                    // A hook whose buffered copy
                    // survived replays instead of being acked, which dispatches the
                    // message again: that is the documented at-least-once shape, not a
                    // suppression, so it is not counted as one.
                    let (replayed, commit_state) = if self.inbound_journal_enabled()
                        && carrier.is_some()
                    {
                        // A consumer claim does not prove that this raw occurrence
                        // is stored. Commit it directly instead of recursively
                        // replaying the raw entry that is currently being prepared.
                        match self
                            .establish_edit_origin(&msg, decrypted.as_deref(), info)
                            .await
                        {
                            Ok(edit_origin) => {
                                let state = self
                                    .commit_or_batch_pending(
                                        raw_pending::PendingDelivery {
                                            item: wacore::types::events::InboundMessage::builder()
                                                .message(decrypted.unwrap_or_else(|| Arc::new(msg)))
                                                .info(Arc::clone(info))
                                                .maybe_edit_origin(edit_origin)
                                                .build(),
                                            carrier,
                                            origin: Some(origin),
                                            retention: None,
                                            receipt: receipt.clone(),
                                            storage_sender: None,
                                            consumer_claimed: true,
                                            receipt_pending: false,
                                        },
                                        app_state_key_share_job.is_some(),
                                    )
                                    .await;
                                (matches!(state, InboundCommitState::Durable), Some(state))
                            }
                            // The same verdict live dispatch drops on:
                            // this occurrence must not reach the journal
                            // under a provenance it never established.
                            Err(reason) => {
                                log::debug!(
                                    "[msg:{}] dropping suppressed duplicate edit/revoke rejected on establishment: {reason:?}",
                                    info.id
                                );
                                self.drop_rejected_edit_revoke(
                                    info,
                                    Some(origin),
                                    receipt.as_ref(),
                                );
                                (false, None)
                            }
                        }
                    } else if receipt.as_ref().is_some_and(|scope| scope.defer()) {
                        (false, None)
                    } else {
                        (self.ack_or_replay_to_hook(info).await, None)
                    };
                    if !replayed {
                        self.duplicate_dispatch_suppressed
                            .fetch_add(1, Ordering::Relaxed);
                        wacore::telemetry::recv("duplicate_resend");
                        log::debug!(
                            "[msg:{}] already dispatched for this sender; suppressing the resend's event",
                            ObservedId::new(info.id.as_str())
                        );
                    }
                    (replayed, commit_state)
                }
                ProbeOutcome::Proceed { decrypted } => {
                    let state = self
                        .dispatch_shared_message_with_carrier(
                            Arc::new(msg),
                            info,
                            app_state_key_share_job.is_some(),
                            decrypted,
                            carrier,
                            (Some(origin), receipt, None),
                        )
                        .await;
                    (matches!(state, InboundCommitState::Durable), Some(state))
                }
            };
            // A duplicate message can still be a fresh request for keys the
            // phone never received. A queued commit must finish before reply.
            if let Some((requester, request)) = app_state_key_share_job {
                match commit_state {
                    Some(InboundCommitState::Durable | InboundCommitState::Buffered) | None => {
                        self.schedule_app_state_sync_key_share(requester, request, None);
                    }
                    Some(InboundCommitState::Deferred(Some(ticket))) => {
                        self.schedule_app_state_sync_key_share(requester, request, Some(ticket));
                    }
                    Some(InboundCommitState::Deferred(None) | InboundCommitState::Failed) => {
                        warn!(
                            "[msg:{}] Deferring app-state key-share until durable retry",
                            ObservedId::new(info.id.as_str())
                        );
                    }
                }
            }
            Ok(PlaintextHandleOutcome {
                dispatched: true,
                delivered,
                ..Default::default()
            })
        }
    }

    /// Attempt PN→LID session migration and retry decryption. On success the
    /// plaintext is pushed onto `deferred` for post-lock handling by the caller
    /// (see `process_session_enc_batch`), so this returns only the decrypt
    /// disposition.
    ///
    /// Manages the per-address session lock around the migration loop:
    /// drops the caller's guard (migration re-enters that mutex and
    /// async_lock is non-reentrant), then reacquires it for the retry
    /// decrypt and replaces the caller's `session_guard` on the way out
    /// so the next payload in the batch stays serialized.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.pn_lid_migration_decrypt", level = "debug", skip_all, fields(sender = %sender_jid.observe(), msg_id = %ObservedId::new(info.id.as_str()), enc_type = %enc_type)))]
    async fn try_pn_to_lid_migration_decrypt(
        self: &Arc<Self>,
        sender_jid: &Jid,
        signal_address: &wacore::libsignal::protocol::ProtocolAddress,
        parsed_message: &mut ParsedSessionMessage,
        adapter: &mut crate::store::signal_adapter::SignalProtocolStoreAdapter,
        rng: &mut LazyStdRng,
        enc_type: &'static str,
        padding_version: u8,
        enc_index: usize,
        annotations: EncNodeAnnotations<'_>,
        info: &Arc<MessageInfo>,
        session_mutex: &Arc<async_lock::Mutex<()>>,
        session_guard: &mut Option<async_lock::MutexGuardArc<()>>,
        account_fence: &mut IncomingAccountFence,
        deferred: &mut Vec<DeferredPlaintext>,
        stanza_origin: raw_pending::StanzaOrigin,
    ) -> MigrationDecryptResult {
        // Ordinary PN/LID migration has no scoped-session contract. Never use
        // its default-session ratchet to recover a split status or PQ
        // session: it moves only the classic session, and the retry would
        // still read the scoped address.
        if signal_address.name().ends_with("_status")
            || signal_address.name().ends_with("_pq")
            || !parsed_message.is_available()
            || !sender_jid.is_lid()
        {
            return MigrationDecryptResult::NotDecrypted(None, None);
        }

        let Some(pn) = self.lid_pn_cache.get_phone_number(&sender_jid.user).await else {
            return MigrationDecryptResult::NotDecrypted(None, None);
        };

        // Release the address lock so the migration loop can acquire it for
        // the matching device without re-entering.
        let account_identity = if account_fence.guard.is_some() {
            match self
                .cached_migration_account_identity(sender_jid, &pn)
                .await
            {
                Ok(identity) => Some(identity),
                Err(_) => {
                    account_fence.retired = true;
                    return MigrationDecryptResult::NotDecrypted(None, None);
                }
            }
        } else {
            None
        };
        *session_guard = None;
        account_fence.guard = None;
        let migrated = self
            .migrate_signal_sessions_on_lid_discovery(&pn, &sender_jid.user)
            .await;
        // Re-acquire for the retry decrypt and hand the guard back to the caller
        // for subsequent payloads in the batch. Every return below is past this
        // reacquire, so the caller always gets the guard back as `Some`; losing
        // that would silently drop same-sender serialization.
        if account_identity.is_some() {
            account_fence.guard = self.lock_companion_account(sender_jid).await;
        }
        *session_guard = Some(session_mutex.lock_arc().await);
        if let Some(previous) = account_identity
            && self
                .cached_migration_account_identity(sender_jid, &pn)
                .await
                .ok()
                != Some(previous)
        {
            account_fence.retired = true;
            return MigrationDecryptResult::NotDecrypted(None, None);
        }

        // Nothing moved namespaces, so the retry would hit the exact same
        // state, fail identically, and log a second decrypt failure for
        // every redelivered copy of an undecryptable message.
        if !migrated {
            log::debug!(
                "[msg:{}] No PN state to migrate for {}; skipping migration retry decrypt",
                ObservedId::new(info.id.as_str()),
                info.source.sender.observe()
            );
            return MigrationDecryptResult::NotDecrypted(None, None);
        }

        match decrypt_session_message(parsed_message, signal_address, adapter, rng, self).await {
            // PN→LID migration re-addresses an existing peer; the LID address gets
            // the identity for the first time (NewOrUnchanged), so no local
            // identity-change reaction is warranted here.
            Ok(decrypted) => {
                let plaintext = bytes::Bytes::from(decrypted.plaintext);
                self.stage_retained_plaintext(
                    info,
                    stanza_origin,
                    (enc_index, enc_type, padding_version),
                    &plaintext,
                );
                log::info!(
                    "[msg:{}] Decrypted after PN→LID session migration for {}",
                    ObservedId::new(info.id.as_str()),
                    info.source.sender.observe()
                );
                // Buffer for post-lock handling, keeping the same ordering as the
                // batch's main path.
                defer_plaintext(
                    deferred,
                    enc_type,
                    plaintext,
                    padding_version,
                    enc_index,
                    annotations,
                );
                MigrationDecryptResult::Decrypted
            }
            Err(SignalProtocolError::DuplicatedMessage(chain, counter)) => {
                log::debug!(
                    "[msg:{}] Already processed (chain {chain}, counter {counter}) after migration",
                    ObservedId::new(info.id.as_str())
                );
                MigrationDecryptResult::Duplicate
            }
            Err(error) if wasa_receive_commit_failed(&error) => {
                self.report_enc_decrypt_failure(
                    info,
                    enc_index,
                    enc_type,
                    EncDecryptFailureReason::StorageFailure,
                );
                warn!("Deferring receive after failed WASA root persistence: {error}");
                MigrationDecryptResult::Deferred
            }
            Err(retry_err) => {
                log::warn!(
                    "[msg:{}] Decryption still failed after PN→LID migration: {retry_err:?}",
                    ObservedId::new(info.id.as_str())
                );
                // A session was found and moved; whatever failed now is the
                // terminal cause, not the error that opened the migration.
                MigrationDecryptResult::NotDecrypted(
                    Some(session_error_reason(&retry_err)),
                    local_crypto_retry_reason(&retry_err),
                )
            }
        }
    }

    /// LID wins when present, but cold namespace migration may legitimately
    /// move the only trusted primary from PN into the previously empty LID.
    async fn cached_migration_account_identity(
        &self,
        lid: &Jid,
        pn: &str,
    ) -> Result<Option<IdentityKeyBytes>, crate::prekeys::CachedAdvIdentityError> {
        if let Some(identity) = self.cached_adv_account_identity(lid).await? {
            return Ok(Some(identity));
        }
        self.cached_adv_account_identity(&Jid::pn(pn)).await
    }

    pub(crate) async fn cache_lid_pn_from_message(
        self: &Arc<Self>,
        sender: &Jid,
        alt: Option<&Jid>,
        is_offline: bool,
    ) {
        let (lid_user, pn_user, source) = if sender.server.is_lid_family() {
            if let Some(alt_jid) = alt
                && alt_jid.server.is_pn_family()
            {
                (
                    &sender.user,
                    &alt_jid.user,
                    crate::lid_pn_cache::LearningSource::PeerLidMessage,
                )
            } else {
                return;
            }
        } else if sender.server.is_pn_family() {
            if let Some(alt_jid) = alt
                && alt_jid.server.is_lid_family()
            {
                (
                    &alt_jid.user,
                    &sender.user,
                    crate::lid_pn_cache::LearningSource::PeerPnMessage,
                )
            } else {
                return;
            }
        } else {
            return;
        };

        self.learn_lid_pn_mapping_fast(lid_user, pn_user, source, is_offline)
            .await;
    }

    #[inline(never)]
    pub(crate) async fn parse_message_info(
        &self,
        node: &NodeRef<'_>,
    ) -> Result<MessageInfo, wacore::messages::MessageInfoError> {
        // Per-message path: borrow pn/lid from the snapshot, no lock, no clones.
        let device_snapshot = self.persistence_manager.get_device_snapshot();
        let default_jid = Jid::default();
        let own_jid = device_snapshot.pn.as_ref().unwrap_or(&default_jid);
        wacore::messages::parse_message_info(node, own_jid, device_snapshot.lid.as_ref())
    }
}

#[cfg(test)]
mod enc_bucket_tests {
    use super::push_enc_payload;
    use crate::message::EncPayload;
    use wacore::message_processing::EncType;

    fn payload(enc_type: EncType) -> EncPayload {
        EncPayload {
            enc_index: 0,
            ciphertext: bytes::Bytes::from_static(b"ct"),
            enc_type,
            padding_version: 2,
            state: None,
            session_type: None,
            #[cfg(feature = "metrics")]
            diag_enc_count: wacore::protocol::retry::SenderRetryCountBucket::Absent,
        }
    }

    /// The DM shape: one enc node, one bucket used, two buckets untouched. The
    /// used bucket must be sized to the stanza exactly (not to `Vec`'s default
    /// growth step) and the unused ones must own no buffer at all.
    #[test]
    fn a_one_enc_stanza_sizes_one_bucket_exactly_and_leaves_the_rest_empty() {
        let mut used: Vec<EncPayload> = Vec::new();
        let unused: Vec<EncPayload> = Vec::new();

        push_enc_payload(&mut used, 1, payload(EncType::Message));

        assert_eq!(used.len(), 1);
        assert_eq!(
            used.capacity(),
            1,
            "the bucket must be reserved to the stanza's enc count, not grown"
        );
        assert_eq!(unused.capacity(), 0, "an empty bucket must own no buffer");
        assert!(unused.is_empty());
    }

    /// The first push must reserve the stanza's whole enc count, so a multi-enc
    /// stanza still pays exactly one allocation for the bucket it fills. Eight
    /// is past `Vec`'s own first growth step, so plain pushes would reallocate.
    #[test]
    fn the_first_push_reserves_the_whole_stanza() {
        const ENC_COUNT: usize = 8;
        let mut bucket: Vec<EncPayload> = Vec::new();
        push_enc_payload(&mut bucket, ENC_COUNT, payload(EncType::Message));
        let reserved = bucket.as_ptr();
        assert_eq!(bucket.capacity(), ENC_COUNT);

        for _ in 1..ENC_COUNT {
            push_enc_payload(&mut bucket, ENC_COUNT, payload(EncType::PreKeyMessage));
        }
        assert_eq!(bucket.len(), ENC_COUNT);
        assert_eq!(
            bucket.as_ptr(),
            reserved,
            "filling up to the stanza's enc count must not reallocate"
        );
        assert_eq!(bucket[0].enc_type, EncType::Message);
        assert_eq!(bucket[ENC_COUNT - 1].enc_type, EncType::PreKeyMessage);
    }

    /// A degenerate count must not make the helper skip its reservation and
    /// leave the bucket re-reserving on every later push.
    #[test]
    fn a_zero_count_still_stores_the_payload() {
        let mut bucket: Vec<EncPayload> = Vec::new();
        push_enc_payload(&mut bucket, 0, payload(EncType::SenderKey));
        assert_eq!(bucket.len(), 1);
        push_enc_payload(&mut bucket, 0, payload(EncType::SenderKey));
        assert_eq!(bucket.len(), 2);
    }
}

#[cfg(test)]
mod tests {
    use crate::test_utils::create_test_client_with_failing_http;
    use wacore_binary::Jid;

    // The offline path batches the user for a deferred usync and dedups repeated
    // requests, so a retry storm from one unknown device cannot fan out into a
    // usync storm.
    #[tokio::test]
    async fn schedule_unknown_device_sync_batches_and_dedups() {
        let client = create_test_client_with_failing_http("schedule_resync").await;
        let user: Jid = "12345678901234@lid".parse().unwrap();

        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;
        // Same user again is deduped, not enqueued twice.
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        let (queued, epoch, revision) = client
            .pending_device_sync
            .queued_binding()
            .expect("user queued");
        let pending = client
            .pending_device_sync
            .take_offline_scoped(queued.as_ref(), epoch, revision, || (None, revision))
            .expect("current binding takes");
        assert_eq!(pending, vec![user]);
    }
}

#[cfg(test)]
#[path = "hosted_adv_tests.rs"]
mod hosted_adv_tests;

#[cfg(test)]
mod adv_tests {
    use super::*;

    #[tokio::test]
    async fn companion_recheck_reports_only_current_generation_certificate_rejections() {
        use crate::test_utils::{TestEventCollector, create_iq_test_client};
        let (client, transport) = create_iq_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        let _subscription = client.subscribe_handler(collector.clone());
        let _forwarding = client.acquire_enc_decrypt_failed_forwarding();
        let generation = client.connection_generation.load(Ordering::Acquire);
        let payloads = [EncType::PreKeyMessage, EncType::Message].map(|enc_type| EncPayload {
            ciphertext: Default::default(),
            enc_type,
            padding_version: 2,
            enc_index: usize::from(enc_type != EncType::PreKeyMessage),
            state: None,
            session_type: None,
            #[cfg(feature = "metrics")]
            diag_enc_count: wacore::protocol::retry::SenderRetryCountBucket::Absent,
        });
        for (id, failure, lane_generation, rejected) in [
            (
                "unavailable",
                CompanionAccountRecheckError::Unavailable,
                generation,
                false,
            ),
            (
                "stale",
                CompanionAccountRecheckError::Rejected(0),
                generation.wrapping_add(1),
                false,
            ),
            (
                "rejected",
                CompanionAccountRecheckError::Rejected(0),
                generation,
                true,
            ),
        ] {
            let info = Arc::new(MessageInfo {
                id: id.into(),
                ..Default::default()
            });
            client
                .report_companion_account_recheck_failure(
                    &info,
                    [&payloads, &[], &[]],
                    failure,
                    lane_generation,
                    crate::types::events::DecryptFailMode::Show,
                )
                .await;
            let events = collector.events();
            let reasons: Vec<_> = events
                .iter()
                .filter_map(|event| match &**event {
                    Event::EncDecryptFailed(event) if event.info.id == id => Some(event.reason),
                    _ => None,
                })
                .collect();
            assert_eq!(
                reasons,
                [
                    if rejected {
                        EncDecryptFailureReason::UntrustedIdentity
                    } else {
                        EncDecryptFailureReason::NotAttempted
                    },
                    EncDecryptFailureReason::NotAttempted,
                ]
            );
            assert_eq!(
                events.iter().filter(|event| matches!(&***event, Event::UndecryptableMessage(event) if event.info.id == id)).count(),
                usize::from(rejected),
            );
        }
        assert_eq!(transport.sent_count(), 0);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn companion_recheck_rejects_a_generation_change_while_waiting_for_the_account_lock() {
        let client = crate::test_utils::create_test_client().await;
        let sender = Jid::pn_device("12025550129", 7);
        let address = sender.to_protocol_address();
        let account_guard = client.lock_companion_account(&sender).await;
        let payloads = [EncPayload {
            ciphertext: Default::default(),
            enc_type: EncType::Message,
            padding_version: 2,
            enc_index: 0,
            state: None,
            session_type: None,
            #[cfg(feature = "metrics")]
            diag_enc_count: wacore::protocol::retry::SenderRetryCountBucket::Absent,
        }];
        let generation = client.connection_generation.load(Ordering::Acquire);
        let mut recheck = std::pin::pin!(client.recheck_incoming_companion_account(
            &sender, &address, None, &payloads, generation,
        ));
        assert!(futures::poll!(&mut recheck).is_pending());
        client.connection_generation.fetch_add(1, Ordering::AcqRel);
        drop(account_guard);
        assert!(matches!(
            recheck.await,
            Err(CompanionAccountRecheckError::StaleGeneration)
        ));
        client.signal_shutdown_sync();
    }

    /// Real parsable Signal envelopes and a valid ADV certificate; crypto
    /// failure is sufficient for the lock-lifetime test and changes no trust.
    fn companion_payload_fixture() -> (Vec<EncPayload>, Vec<u8>, IdentityKeyBytes) {
        use wacore::libsignal::protocol::{IdentityKey, KeyPair};
        let device = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        let identity = IdentityKey::new(device.public_key);
        let inner = SignalMessage::new(
            3,
            &[0; 32],
            device.public_key,
            0,
            0,
            &[0; 16],
            &identity,
            &identity,
        )
        .unwrap();
        let message =
            PreKeySignalMessage::new(3, 1234, None, 1.into(), device.public_key, identity, inner)
                .unwrap();
        let certificate = waproto::codec::adv_signed_device_identity_to_vec(
            &wacore::adv::test_util::signed_identity(
                crate::test_utils::adv_test_account(),
                &device,
                b"\x18\x07",
                &[6, 0],
                Some(&[6, 1]),
                true,
            ),
        );
        (
            vec![EncPayload {
                ciphertext: message.serialize().into(),
                enc_type: EncType::PreKeyMessage,
                padding_version: 2,
                enc_index: 0,
                state: None,
                session_type: None,
                #[cfg(feature = "metrics")]
                diag_enc_count: wacore::protocol::retry::SenderRetryCountBucket::Absent,
            }],
            certificate,
            IdentityKeyBytes::from_bytes(*device.public_key.public_key_bytes()),
        )
    }

    /// An unanswered cold IQ must leave offline admission available to a warm companion.
    #[tokio::test]
    async fn cold_adv_preflight_leaves_drain_and_warm_companion_unblocked() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_drain_mode_for_tests();
        let cold = Jid::pn_device("12025550126", 7);
        let warm = cold.with_device(9);
        let (payloads, certificate, _) = companion_payload_fixture();
        let (warm_payloads, warm_certificate, warm_identity) = companion_payload_fixture();
        client
            .signal_cache
            .put_identity(&warm.to_protocol_address(), warm_identity.as_bytes())
            .await;
        let generation = client.connection_generation.load(Ordering::Acquire);
        let incoming = {
            let client = client.clone();
            let cold = cold.clone();
            tokio::spawn(async move {
                client
                    .process_classified_message(
                        ClassifiedMessage {
                            device_identity: Some(certificate.into()),
                            info: Arc::new(MessageInfo {
                                id: "COLD_ADV_PREFLIGHT".into(),
                                source: crate::types::message::MessageSource {
                                    chat: cold.to_non_ad(),
                                    sender: cold.clone(),
                                    ..Default::default()
                                },
                                ..Default::default()
                            }),
                            sender_encryption_jid: cold,
                            session_payloads: payloads,
                            group_payloads: vec![],
                            bot_payloads: vec![],
                            had_custom_handler: false,
                            max_sender_retry_count: 0,
                            decrypt_fail_mode: crate::types::events::DecryptFailMode::Show,
                            ack_recipient: None,
                        },
                        generation,
                    )
                    .await;
            })
        };
        // Leave the real IQ unanswered. A warm message in another chat may
        // now own the drain permits, even if its companion shares this account.
        let _request = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let permits = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.acquire_message_quiescence(),
        )
        .await
        .expect("cold ADV must leave every offline processing permit available");
        assert!(
            client
                .validate_incoming_companion_identity(
                    &warm,
                    Some(&warm_certificate),
                    &warm_identity,
                )
                .await
                .is_ok()
        );
        let fence = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.lock_incoming_companion_account(
                &warm,
                &warm.to_protocol_address(),
                Some(&warm_certificate),
                &warm_payloads,
            ),
        )
        .await
        .expect("cold ADV must not own the warm companion's primary lock")
        .unwrap();
        assert!(
            client
                .cached_adv_account_identity(&cold)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            transport.sent_count(),
            1,
            "no ACK before trust/decrypt persistence"
        );
        drop(fence);
        drop(permits);
        incoming.abort();
        assert!(incoming.await.unwrap_err().is_cancelled());
        assert!(client.response_waiters_guard().is_empty());
        client.signal_shutdown_sync();
    }

    /// A negative preflight can become valid before offline admission opens.
    #[tokio::test]
    async fn negative_adv_preflight_uses_recovered_trust_after_admission() {
        use wacore::libsignal::protocol::KeyPair;
        let client = crate::test_utils::create_test_client().await;
        client.enter_drain_mode_for_tests();
        let sender = Jid::pn_device("12025550129", 7);
        let (payloads, certificate, _) = companion_payload_fixture();
        let stale = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        client
            .signal_cache
            .put_identity(
                &sender.with_device(0).to_protocol_address(),
                stale.public_key.public_key_bytes(),
            )
            .await;
        let permits = client.acquire_message_quiescence().await;
        assert_eq!(
            client
                .preflight_incoming_companion_identity(
                    &sender,
                    &sender.to_protocol_address(),
                    Some(&certificate),
                    &payloads,
                )
                .await,
            Some(0)
        );
        crate::test_utils::seed_adv_primary(&client, &sender).await;
        drop(permits);
        let _permit = client.acquire_message_processing_permit().await;
        let _account = client.lock_companion_account(&sender).await;
        assert_eq!(
            client
                .preflight_incoming_companion_identity_inner(
                    &sender,
                    &sender.to_protocol_address(),
                    Some(&certificate),
                    &payloads,
                    true,
                )
                .await,
            None
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn queued_companion_receive_rechecks_trust_after_recovery_publication() {
        use wacore::libsignal::protocol::KeyPair;
        let client = crate::test_utils::create_test_client().await;
        let sender = Jid::pn_device("12025550128", 7);
        crate::test_utils::seed_adv_primary(&client, &sender).await;
        let (payloads, certificate, identity) = companion_payload_fixture();
        client
            .validate_incoming_companion_identity(&sender, Some(&certificate), &identity)
            .await
            .unwrap();
        let primary = sender.with_device(0).to_protocol_address();
        let lock = client.session_lock_for(primary.as_str()).await;
        let recovery = lock.lock_arc().await;
        let (entered, started) = futures::channel::oneshot::channel();
        let receive = {
            let client = client.clone();
            let sender = sender.clone();
            tokio::spawn(async move {
                entered.send(()).unwrap();
                client
                    .lock_incoming_companion_account(
                        &sender,
                        &sender.to_protocol_address(),
                        Some(&certificate),
                        &payloads,
                    )
                    .await
                    .map(|_| ())
            })
        };
        started.await.unwrap();
        client
            .signal_cache
            .delete_session(&sender.to_protocol_address())
            .await;
        client
            .signal_cache
            .delete_identity(&sender.to_protocol_address())
            .await;
        let replacement = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        client
            .signal_cache
            .put_identity(&primary, replacement.public_key.public_key_bytes())
            .await;
        drop(recovery);
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(5), receive)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
        assert_eq!(
            client.cached_adv_account_identity(&sender).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes(
                *replacement.public_key.public_key_bytes()
            ))
        );
        client.signal_shutdown_sync();
    }

    async fn check_inbound_account_fence(regular_message: bool) {
        let client = crate::test_utils::create_test_client().await;
        let sender = Jid::pn_device("12025550129", 7);
        crate::test_utils::seed_adv_primary(&client, &sender).await;
        let (mut payloads, certificate, identity) = companion_payload_fixture();
        if regular_message {
            let message = PreKeySignalMessage::try_from(payloads[0].ciphertext.clone()).unwrap();
            payloads[0].ciphertext = bytes::Bytes::copy_from_slice(message.message().serialized());
            payloads[0].enc_type = EncType::Message;
        }
        client
            .validate_incoming_companion_identity(&sender, Some(&certificate), &identity)
            .await
            .unwrap();
        let fence = client
            .lock_incoming_companion_account(
                &sender,
                &sender.to_protocol_address(),
                Some(&certificate),
                &payloads,
            )
            .await
            .unwrap();
        let primary = client
            .session_lock_for(sender.with_device(0).to_protocol_address().as_str())
            .await;
        let device = client
            .session_lock_for(sender.to_protocol_address().as_str())
            .await;
        let device_guard = device.lock_arc().await;
        let receive = {
            let client = client.clone();
            tokio::spawn(async move {
                let info = Arc::new(MessageInfo {
                    id: "INBOUND_ACCOUNT_FENCE".into(),
                    source: crate::types::message::MessageSource {
                        chat: sender.to_non_ad(),
                        sender: sender.clone(),
                        ..Default::default()
                    },
                    ..Default::default()
                });
                let mut permit_slot = Some(client.acquire_message_processing_permit().await);
                let lane_generation = client.connection_generation.load(Ordering::Acquire);
                client
                    .decrypt_session_enc_batch_with_origin(
                        payloads,
                        &info,
                        &sender,
                        crate::types::events::DecryptFailMode::Show,
                        None,
                        (raw_pending::StanzaOrigin::new(), fence),
                        &mut permit_slot,
                        lane_generation,
                    )
                    .await
            })
        };
        assert!(primary.try_lock().is_none());
        drop(device_guard);
        tokio::time::timeout(std::time::Duration::from_secs(5), receive)
            .await
            .unwrap()
            .unwrap();
        assert!(primary.try_lock().is_some());
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn inbound_companion_keeps_account_fence_while_waiting_on_its_device() {
        check_inbound_account_fence(false).await;
    }

    #[tokio::test]
    async fn regular_companion_receive_keeps_account_fence_through_session_commit() {
        check_inbound_account_fence(true).await;
    }

    #[tokio::test]
    async fn scoped_adv_identity_requires_reverification_after_reset_or_conflict() {
        let client = crate::test_utils::create_test_client().await;
        let sender = Jid::pn_device("15550000002", 7);
        let ordinary = sender.to_protocol_address();
        let status = wacore::types::jid::status_session_address(&ordinary).unwrap();
        let identity = IdentityKeyBytes::from_bytes([7; 32]);
        assert!(
            client
                .validate_incoming_companion_identity_at_address(&sender, &status, None, &identity)
                .await
                .is_err()
        );
        client
            .signal_cache
            .put_identity(&ordinary, identity.as_bytes())
            .await;
        assert!(
            client
                .validate_incoming_companion_identity_at_address(&sender, &status, None, &identity)
                .await
                .is_ok()
        );
        client.signal_cache.put_identity(&status, &[8; 32]).await;
        assert!(
            client
                .validate_incoming_companion_identity_at_address(&sender, &status, None, &identity)
                .await
                .is_err(),
            "a conflicting scoped key must not fall back to a stale ordinary key"
        );
        client
            .signal_cache
            .put_identity(&status, identity.as_bytes())
            .await;
        client.signal_cache.delete_identity(&ordinary).await;
        assert!(
            client
                .validate_incoming_companion_identity_at_address(&sender, &status, None, &identity)
                .await
                .is_ok()
        );
        client.delete_sessions_for_devices(&sender.user, &[7]).await;
        assert!(
            client
                .validate_incoming_companion_identity_at_address(&sender, &status, None, &identity)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn incoming_companions_require_adv_before_trusting_a_new_identity() {
        let client = crate::test_utils::create_test_client().await;
        let sender = Jid::pn_device("12025550127", 7);
        crate::test_utils::seed_adv_primary(&client, &sender).await;
        let device = wacore::libsignal::protocol::KeyPair::generate(&mut rand::make_rng::<
            rand::rngs::StdRng,
        >());
        let identity = IdentityKeyBytes::from_bytes(*device.public_key.public_key_bytes());
        assert!(
            client
                .validate_incoming_companion_identity(&sender, None, &identity)
                .await
                .is_err()
        );
        let certificate = waproto::codec::adv_signed_device_identity_to_vec(
            &wacore::adv::test_util::signed_identity(
                crate::test_utils::adv_test_account(),
                &device,
                b"\x18\x07",
                &[6, 0],
                Some(&[6, 1]),
                true,
            ),
        );
        assert!(
            client
                .validate_incoming_companion_identity(&sender, Some(&certificate), &identity)
                .await
                .is_ok()
        );
        assert!(
            client
                .validate_incoming_companion_identity(
                    &sender,
                    Some(&certificate),
                    &IdentityKeyBytes::from_bytes([0; 32])
                )
                .await
                .is_err()
        );
        client
            .signal_cache
            .put_identity(&sender.to_protocol_address(), identity.as_bytes())
            .await;
        assert!(
            client
                .validate_incoming_companion_identity(&sender, None, &identity)
                .await
                .is_ok()
        );
        client.delete_sessions_for_devices(&sender.user, &[7]).await;
        assert!(
            client
                .validate_incoming_companion_identity(&sender, None, &identity)
                .await
                .is_err(),
            "revoked device identities must not retain the known-key shortcut"
        );
        client.signal_shutdown_sync();
    }
}
