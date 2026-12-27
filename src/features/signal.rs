//! Low-level Signal protocol and raw transport APIs.
//!
//! Encryption, decryption, session management, and participant node creation.
use wacore::types::byte_roles::SignalBaseKey;

use thiserror::Error;
use wacore::libsignal::protocol::{
    CiphertextMessage, DecryptionResult, IdentityChange, PreKeyBundle, PreKeySignalMessage,
    PublicKey, SENDERKEY_MESSAGE_CURRENT_VERSION, SenderKeyDistributionMessage, SenderKeyStore,
    SignalMessage, SignalProtocolError, UsePQRatchet, message_decrypt, message_encrypt,
};
use wacore::message_processing::EncType;
use wacore::messages::MessageUtils;
use wacore::types::jid::{JidExt, make_sender_key_name, pq_session_address};
use wacore_binary::Node;
use wacore_binary::{Jid, JidExt as _};

use crate::client::Client;

/// Error returned by the low-level Signal protocol operations.
#[derive(Error)]
#[non_exhaustive]
pub enum SignalError {
    /// A Signal protocol primitive (encrypt/decrypt/session) failed.
    #[error("{0}")]
    Protocol(#[from] SignalProtocolError),
    /// Failed to establish a session before encrypting for devices.
    #[error("{0}")]
    SessionSetup(#[from] wacore::send::SessionSetupError),
    #[error("{0}")]
    Store(#[from] wacore::store::error::StoreError),
    #[error("{0}")]
    SenderKeyCache(#[from] wacore::store::signal_cache::SenderKeyCacheError),
    #[error("session check failed: {0}")]
    SessionCheck(#[source] wacore::store::error::StoreError),
    /// The requested operation is not valid for this input (e.g. a sender-key
    /// or message-secret envelope passed to the pairwise decrypt path).
    #[error("unsupported signal operation: {0}")]
    Unsupported(String),
    /// The operation is supported but one of its inputs is malformed.
    #[error("invalid signal input: {0}")]
    InvalidInput(String),
    /// Catch-all for internal failures (device resolution, cache flush).
    #[error("{0}")]
    Internal(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl std::fmt::Debug for SignalError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl From<crate::client::SignalMaintenanceError> for SignalError {
    fn from(err: crate::client::SignalMaintenanceError) -> Self {
        match err {
            crate::client::SignalMaintenanceError::Signal(e) => SignalError::Protocol(e),
            other => SignalError::Internal(Box::new(other)),
        }
    }
}

impl From<crate::usync::DeviceSyncError> for SignalError {
    fn from(err: crate::usync::DeviceSyncError) -> Self {
        Self::Internal(Box::new(err))
    }
}

impl From<crate::client::SessionEnsureError> for SignalError {
    fn from(err: crate::client::SessionEnsureError) -> Self {
        Self::Internal(Box::new(err))
    }
}

/// Read-only information from a currently open pairwise session.
/// Additional session metadata may be exposed in future releases. Obtain this
/// result through [`Signal::session_info`] and read the fields needed by the host.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SignalSessionInfo {
    /// Local base key identifying the active session state.
    pub base_key: SignalBaseKey,
    /// Remote registration identifier recorded by the session.
    pub registration_id: u32,
}

/// Result of moving pairwise session state between address namespaces.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SignalSessionMigration {
    /// Pairwise sessions moved to the destination namespace.
    pub migrated: usize,
    /// Pairwise session lookups skipped after a storage error.
    pub skipped: usize,
    /// Pairwise sessions found or unsuccessfully queried.
    pub total: usize,
    /// Identity records moved when the destination had no identity.
    pub migrated_identities: usize,
    /// Source identity records removed in favor of an existing destination.
    pub discarded_identities: usize,
    /// Identity lookups skipped after a storage error.
    pub skipped_identities: usize,
}

impl SignalSessionMigration {
    /// Whether any source state was moved or removed.
    pub fn has_state_changes(self) -> bool {
        self.migrated != 0 || self.migrated_identities != 0 || self.discarded_identities != 0
    }
}

/// Fewest bytes either accepted sender-key distribution encoding can occupy.
///
/// Rejecting under it changes no outcome, only the message: the framed decoder
/// wants a version byte plus a type-prefixed 33-byte key on top of the same
/// fields, so it needs more than this, and the unframed one needs exactly this.
///
/// Both carry the same four protobuf fields and the unframed one is the
/// shorter: `id` and `iteration` are two bytes each at their smallest, the
/// 32-byte `chain_key` is 34 with its tag and length, and `signing_key` is a
/// bare 32-byte key on that path, so 34 as well. A payload under this floor is
/// not a distribution either decoder could have read, whatever the two of them
/// happen to say about it.
const MIN_SENDER_KEY_DISTRIBUTION_LEN: usize = 2 + 2 + 34 + 34;

/// Decode a sender-key distribution, tolerating the unframed encoding.
///
/// The primary parser reads WhatsApp's framed form: a version byte, then the
/// protobuf body with a type-prefixed signing key. Peers also send the body on
/// its own, and that shape reaches here as a version refusal rather than a
/// decode error, because the leading protobuf tag (`0x08`) has a zero high
/// nibble. So the fallback decodes the whole buffer and reads the signing key
/// bare. Neither half is redundant, and neither may be aligned to the other.
fn decode_sender_key_distribution(
    bytes: &[u8],
) -> Result<SenderKeyDistributionMessage, SignalError> {
    if bytes.len() < MIN_SENDER_KEY_DISTRIBUTION_LEN {
        return Err(SignalError::InvalidInput(format!(
            "sender-key distribution is {} bytes, under the {MIN_SENDER_KEY_DISTRIBUTION_LEN}-byte \
             minimum any accepted encoding needs",
            bytes.len()
        )));
    }
    match SenderKeyDistributionMessage::try_from(bytes) {
        Ok(message) => Ok(message),
        Err(primary_error) => {
            let fallback = waproto::codec::sender_key_distribution_message_decode(bytes)
                .map_err(|fallback_error| {
                    SignalError::InvalidInput(format!(
                        "sender-key distribution decode failed: primary={primary_error}; fallback={fallback_error}"
                    ))
                })?;
            let signing_key = fallback.signing_key.ok_or_else(|| {
                SignalError::InvalidInput("sender-key distribution is missing signing_key".into())
            })?;
            let id = fallback.id.ok_or_else(|| {
                SignalError::InvalidInput("sender-key distribution is missing id".into())
            })?;
            let iteration = fallback.iteration.ok_or_else(|| {
                SignalError::InvalidInput("sender-key distribution is missing iteration".into())
            })?;
            let chain_key: [u8; 32] = fallback
                .chain_key
                .ok_or_else(|| {
                    SignalError::InvalidInput("sender-key distribution is missing chain_key".into())
                })?
                .try_into()
                .map_err(|value: Vec<u8>| {
                    SignalError::InvalidInput(format!(
                        "sender-key distribution chain_key must be 32 bytes, got {}",
                        value.len()
                    ))
                })?;
            let signing_key =
                PublicKey::from_djb_public_key_bytes(&signing_key).map_err(|error| {
                    SignalError::InvalidInput(format!(
                        "sender-key distribution signing_key is invalid: {error}"
                    ))
                })?;
            Ok(SenderKeyDistributionMessage::new(
                SENDERKEY_MESSAGE_CURRENT_VERSION,
                id,
                iteration,
                chain_key,
                signing_key,
            )?)
        }
    }
}

/// Feature handle for Signal protocol operations.
pub struct Signal<'a> {
    client: &'a Client,
}

impl<'a> Signal<'a> {
    pub(crate) fn new(client: &'a Client) -> Self {
        Self { client }
    }

    async fn session_info_at(&self, jid: &Jid) -> Result<Option<SignalSessionInfo>, SignalError> {
        let address = jid.to_protocol_address();
        let session_mutex = self.client.session_lock_for(address.as_str()).await;
        let _session_guard = session_mutex.lock().await;
        let device = self.client.persistence_manager.get_device_snapshot();
        let Some(session) = self
            .client
            .signal_cache
            .peek_session(&address, &*device.backend)
            .await?
        else {
            return Ok(None);
        };
        let base_key = session.alice_base_key()?;
        let registration_id = session.remote_registration_id()?;
        Ok(Some(SignalSessionInfo {
            base_key: SignalBaseKey::from_vec(base_key.to_vec()),
            registration_id,
        }))
    }

    /// Move a legacy source-namespace session only after a resolved lookup
    /// misses. Successful steady-state operations therefore pay no migration
    /// preflight, while startup state stored under PN remains recoverable.
    async fn migrate_legacy_pairwise_state(
        &self,
        source: &Jid,
        resolved: &Jid,
    ) -> Result<bool, SignalError> {
        if source.server == resolved.server {
            return Ok(false);
        }
        Ok(self.migrate_sessions(source, resolved).await?.migrated != 0)
    }

    async fn encrypt_pairwise_at(
        &self,
        jid: &Jid,
        plaintext: &[u8],
    ) -> Result<CiphertextMessage, SignalError> {
        let address = jid.to_protocol_address();
        let _account_guard = self.client.lock_companion_account(jid).await;
        let lock = self.client.session_lock_for(address.as_str()).await;
        let _guard = lock.lock().await;
        let mut adapter = self.client.signal_adapter();
        let encrypted = if let Some(provider) = self.client.runtime.crypto_provider() {
            wacore::libsignal::protocol::message_encrypt_with_provider(
                &*provider,
                plaintext,
                &address,
                &mut adapter.session_store,
                &mut adapter.identity_store,
            )
            .await?
        } else {
            message_encrypt(
                plaintext,
                &address,
                &mut adapter.session_store,
                &mut adapter.identity_store,
            )
            .await?
        };
        Ok(encrypted)
    }

    async fn decrypt_pairwise_at(
        &self,
        jid: &Jid,
        parsed: &CiphertextMessage,
    ) -> Result<DecryptionResult, SignalError> {
        let address = jid.to_protocol_address();
        let _account_guard = self.client.lock_companion_account(jid).await;
        let lock = self.client.session_lock_for(address.as_str()).await;
        let _guard = lock.lock().await;
        let mut adapter = self.client.signal_adapter();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let decrypted = if let Some(provider) = self.client.runtime.crypto_provider() {
            wacore::libsignal::protocol::message_decrypt_with_provider(
                &*provider,
                parsed,
                &address,
                &mut adapter.session_store,
                &mut adapter.identity_store,
                &mut adapter.pre_key_store,
                &adapter.signed_pre_key_store,
                &mut rng,
                UsePQRatchet::No,
            )
            .await?
        } else {
            message_decrypt(
                parsed,
                &address,
                &mut adapter.session_store,
                &mut adapter.identity_store,
                &mut adapter.pre_key_store,
                &adapter.signed_pre_key_store,
                &mut rng,
                UsePQRatchet::No,
            )
            .await?
        };

        // The session checkout also owns consumed-prekey bookkeeping; its
        // durable deletion remains ordered behind the caller's session flush.
        Ok(decrypted)
    }

    async fn delete_pairwise_state_at(&self, jid: &Jid) {
        let address = jid.to_protocol_address();
        let pq = pq_session_address(&address);
        let _account_guard = self.client.lock_companion_account(jid).await;
        let lock = self.client.session_lock_for(address.as_str()).await;
        let _guard = lock.lock().await;
        let _pq_guard = if let Some(address) = &pq {
            Some(
                self.client
                    .session_lock_for(address.as_str())
                    .await
                    .lock_arc()
                    .await,
            )
        } else {
            None
        };
        for address in std::iter::once(&address).chain(pq.as_ref()) {
            self.client
                .signal_cache
                .delete_pairwise_state(address)
                .await;
        }
    }

    /// Install a supplied pairwise pre-key bundle and durably expose the new
    /// session before returning.
    pub async fn install_prekey_bundle(
        &self,
        jid: &Jid,
        bundle: &PreKeyBundle,
    ) -> Result<IdentityChange, SignalError> {
        let resolved = self.client.resolve_encryption_jid(jid).await;
        let mut adapter = self.client.signal_adapter();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let identity_change = self
            .client
            .install_prekey_bundle_cached(&resolved, bundle, &mut adapter, &mut rng)
            .await?;
        self.client.flush_signal_cache_batch_safe().await?;
        Ok(identity_change)
    }

    /// Process a sender-key distribution and durably expose it before return.
    /// The caller must authenticate the sender and distribution through the
    /// enclosing pairwise message before invoking this low-level operation.
    pub async fn process_sender_key_distribution(
        &self,
        group_jid: &Jid,
        sender_jid: &Jid,
        distribution: &[u8],
    ) -> Result<(), SignalError> {
        self.process_sender_key_distribution_cached(group_jid, sender_jid, distribution)
            .await?;
        self.client.flush_signal_cache_batch_safe().await?;
        Ok(())
    }

    /// Cache-only variant for the inbound message pipeline, whose enclosing
    /// commit owns the batched durability flush.
    pub(crate) async fn process_sender_key_distribution_cached(
        &self,
        group_jid: &Jid,
        sender_jid: &Jid,
        distribution: &[u8],
    ) -> Result<(), SignalError> {
        let distribution = decode_sender_key_distribution(distribution)?;
        let sender_address = sender_jid.to_protocol_address();
        let sender_key_name = make_sender_key_name(group_jid, &sender_address);
        let mut store = self.client.sender_key_adapter();
        let chain_lock = store.sender_key_lock(&sender_key_name).await;
        let chain_guard = chain_lock.lock().await;

        let mut record = store
            .load_sender_key(&sender_key_name)
            .await?
            .unwrap_or_else(wacore::libsignal::protocol::SenderKeyRecord::new_empty);
        if sender_jid.device != 0
            && !record.legacy_receiver_recovery_disabled()
            && !record.has_sender_key_state(distribution.id(), distribution.signing_key())
        {
            // Old receive rows discarded the companion device. Only an
            // authenticated redistribution can bind their ratchet to a device;
            // ciphertext alone must never authorize an address alias.
            let legacy =
                make_sender_key_name(group_jid, &sender_jid.to_non_ad().to_protocol_address());
            let device = self.client.persistence_manager.get_device_snapshot();
            if self
                .client
                .signal_cache
                .get_sender_key(&legacy, &*device.backend)
                .await?
                .is_some()
            {
                let legacy_lock = store.sender_key_lock(&legacy).await;
                let _legacy_guard = legacy_lock.lock().await;
                if let Some(previous) = self
                    .client
                    .signal_cache
                    .get_sender_key(&legacy, &*device.backend)
                    .await?
                {
                    record.inherit_receiver_state(
                        &previous,
                        distribution.id(),
                        distribution.signing_key(),
                    );
                }
            }
        }
        record.process_distribution(&distribution)?;
        store.store_sender_key(&sender_key_name, record).await?;
        drop(chain_guard);
        Ok(())
    }

    /// Create the current sender-key distribution for a group.
    pub async fn sender_key_distribution(
        &self,
        group_jid: &Jid,
        sender_jid: &Jid,
    ) -> Result<Vec<u8>, SignalError> {
        let sender_address = sender_jid.to_protocol_address();
        let sender_key_name = make_sender_key_name(group_jid, &sender_address);
        let mut store = self.client.sender_key_adapter();
        let chain_lock = store.sender_key_lock(&sender_key_name).await;
        let chain_guard = chain_lock.lock().await;
        let distribution = wacore::session_engine::publication::PreparedSignal::new(
            wacore::send::create_sender_key_distribution_message_for_group(
                &mut store,
                &sender_key_name,
            )
            .await?,
        )
        .begin_commit();
        drop(chain_guard);
        let confirmation = self
            .client
            .confirm_signal_state_pre_wire_for_sender_key(sender_key_name.cache_key())
            .await?;
        Ok(distribution.confirm(confirmation).into_payload())
    }

    /// Check whether sender-key state exists for a group and sender.
    pub async fn has_sender_key(
        &self,
        group_jid: &Jid,
        sender_jid: &Jid,
    ) -> Result<bool, SignalError> {
        let sender_address = sender_jid.to_protocol_address();
        let sender_key_name = make_sender_key_name(group_jid, &sender_address);
        let device = self.client.persistence_manager.get_device_snapshot();
        Ok(self
            .client
            .signal_cache
            .get_sender_key(&sender_key_name, &*device.backend)
            .await?
            .is_some_and(|record| !record.is_empty()))
    }

    /// Delete one sender-key chain and make the removal durable before returning.
    /// Companion resets retain an empty recovery fence so stale legacy rows
    /// cannot recreate the deleted receive position.
    pub async fn delete_sender_key(
        &self,
        group_jid: &Jid,
        sender_jid: &Jid,
    ) -> Result<(), SignalError> {
        let sender_address = sender_jid.to_protocol_address();
        let sender_key_name = make_sender_key_name(group_jid, &sender_address);
        let backend = self.client.persistence_manager.backend();
        if sender_jid.device == 0 {
            self.client
                .signal_cache
                .delete_sender_key_durable(&sender_key_name, backend.as_ref())
                .await?;
        } else {
            self.client
                .signal_cache
                .clear_sender_key_durable(&sender_key_name, backend.as_ref())
                .await?;
        }
        Ok(())
    }

    /// Inspect the currently open pairwise session for a JID.
    pub async fn session_info(&self, jid: &Jid) -> Result<Option<SignalSessionInfo>, SignalError> {
        let resolved = self.client.resolve_encryption_jid(jid).await;
        let info = self.session_info_at(&resolved).await?;
        if info.is_some() || !self.migrate_legacy_pairwise_state(jid, &resolved).await? {
            return Ok(info);
        }
        self.session_info_at(&resolved).await
    }

    /// Move pairwise session state from a phone-number namespace to its linked
    /// identifier namespace across known device slots.
    pub async fn migrate_sessions(
        &self,
        from: &Jid,
        to: &Jid,
    ) -> Result<SignalSessionMigration, SignalError> {
        if !matches!(
            (from.server, to.server),
            (wacore_binary::Server::Pn, wacore_binary::Server::Lid)
                | (
                    wacore_binary::Server::Hosted,
                    wacore_binary::Server::HostedLid
                )
        ) {
            return Err(SignalError::InvalidInput(
                "source and destination must be matching phone and linked-identifier namespaces"
                    .into(),
            ));
        }
        let outcome = self.client.migrate_signal_sessions(from, to).await;
        if outcome.has_state_changes()
            || self
                .client
                .signal_cache
                .has_pending_pairwise_writes_for_user(&from.user)
                .await
        {
            self.client.flush_signal_cache_batch_safe().await?;
        }
        Ok(outcome)
    }

    /// Encrypt plaintext for a single recipient using the Signal protocol.
    ///
    /// Returns `(EncType, ciphertext_bytes)`. The caller is responsible
    /// for padding if needed; this method encrypts raw bytes.
    ///
    /// PN JIDs are resolved to LID, with a legacy PN session migrated lazily
    /// if the resolved lookup misses.
    pub async fn encrypt_message(
        &self,
        jid: &Jid,
        plaintext: &[u8],
    ) -> Result<(EncType, Vec<u8>), SignalError> {
        let encryption_jid = self.client.resolve_encryption_jid(jid).await;
        let encrypted = wacore::session_engine::publication::PreparedSignal::new(
            match self.encrypt_pairwise_at(&encryption_jid, plaintext).await {
                Ok(encrypted) => encrypted,
                Err(error @ SignalError::Protocol(SignalProtocolError::SessionNotFound(_))) => {
                    if !self
                        .migrate_legacy_pairwise_state(jid, &encryption_jid)
                        .await?
                    {
                        return Err(error);
                    }
                    self.encrypt_pairwise_at(&encryption_jid, plaintext).await?
                }
                Err(error) => return Err(error),
            },
        )
        .begin_commit();

        // Same pre-wire gate as the send path: the caller transmits these
        // bytes, so a raised lease must be durable before they leave here.
        let confirmation = self.client.confirm_signal_state_pre_wire(None).await?;

        let (_, is_prekey, bytes) =
            wacore::send::extract_ciphertext(encrypted.confirm(confirmation).into_payload())
                .ok_or_else(|| SignalError::Unsupported("unexpected ciphertext variant".into()))?;
        let enc_type = if is_prekey {
            EncType::PreKeyMessage
        } else {
            EncType::Message
        };
        Ok((enc_type, bytes.into_vec()))
    }

    /// Decrypt a classic Signal protocol message from a sender.
    ///
    /// Returns raw padded plaintext. Use [`MessageUtils::unpad_message_ref`]
    /// with the stanza's `v` attribute if WhatsApp message unpadding is needed.
    ///
    /// PN JIDs are resolved to LID, with a legacy PN session migrated lazily
    /// if the resolved lookup misses.
    pub async fn decrypt_message(
        &self,
        jid: &Jid,
        enc_type: EncType,
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, SignalError> {
        let parsed = match enc_type {
            EncType::PreKeyMessage => {
                let message = PreKeySignalMessage::try_from(ciphertext)?;
                if message.kyber_pre_key_id().is_some() {
                    return Err(SignalError::Unsupported(
                        "PQ prekey messages require the scoped message receive path".into(),
                    ));
                }
                CiphertextMessage::PreKeySignalMessage(message)
            }
            EncType::Message => {
                CiphertextMessage::SignalMessage(SignalMessage::try_from(ciphertext)?)
            }
            EncType::SenderKey => {
                return Err(SignalError::Unsupported(
                    "use decrypt_group_message for sender-key messages".into(),
                ));
            }
            EncType::MessageSecret => {
                return Err(SignalError::Unsupported(
                    "msmsg envelopes are not Signal messages; use the bot_message path".into(),
                ));
            }
        };

        let encryption_jid = self.client.resolve_encryption_jid(jid).await;
        let decrypted = match self.decrypt_pairwise_at(&encryption_jid, &parsed).await {
            Ok(decrypted) => decrypted,
            Err(error @ SignalError::Protocol(SignalProtocolError::SessionNotFound(_))) => {
                if !self
                    .migrate_legacy_pairwise_state(jid, &encryption_jid)
                    .await?
                {
                    return Err(error);
                }
                self.decrypt_pairwise_at(&encryption_jid, &parsed).await?
            }
            Err(error) => return Err(error),
        };

        self.client.flush_signal_cache_batch_safe().await?;

        Ok(decrypted.plaintext)
    }

    /// Encrypt plaintext for a group using sender keys.
    ///
    /// Returns `(Option<skdm_bytes>, ciphertext_bytes)`. The SKDM is `Some`
    /// while a new sender key still requires distribution (first encrypt for
    /// this group, after key rotation, or a retry whose earlier durability
    /// gate failed). Callers must distribute the SKDM to all group participants
    /// when present.
    ///
    /// Concurrent calls for the same `(group, sender)` are serialized on the
    /// sender-key chain, so the SKDM and the skmsg can't be split across keys.
    pub async fn encrypt_group_message(
        &self,
        group_jid: &Jid,
        plaintext: &[u8],
    ) -> Result<(Option<Vec<u8>>, Vec<u8>), SignalError> {
        let own_jid = self
            .client
            .get_own_jid_for_group(group_jid)
            .await
            .map_err(|e| SignalError::Internal(e.into()))?;
        let sender_addr = own_jid.to_protocol_address();
        let sender_key_name = make_sender_key_name(group_jid, &sender_addr);

        // Serialize the key-existence check + SKDM creation + encrypt for this chain.
        let chain_lock = self
            .client
            .signal_cache
            .sender_key_lock(&sender_key_name)
            .await;
        let _chain_guard = chain_lock.lock().await;

        // Only create SKDM when no sender key exists (matches WA Web behavior)
        let device_snapshot = self.client.persistence_manager.get_device_snapshot();
        let key_exists = self
            .client
            .signal_cache
            .get_sender_key(&sender_key_name, &*device_snapshot.backend)
            .await?
            .is_some_and(|record| !record.is_empty());

        let mut store = self.client.sender_key_adapter();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();

        let pending_distribution = self
            .client
            .signal_cache
            .pending_sender_key_distribution(&sender_key_name)
            .await;
        let skdm_bytes = if let Some(distribution) = pending_distribution {
            Some(distribution.as_ref().to_vec())
        } else if !key_exists {
            let distribution = wacore::send::create_sender_key_distribution_message_for_group(
                &mut store,
                &sender_key_name,
            )
            .await?;
            self.client
                .signal_cache
                .cache_pending_sender_key_distribution(
                    &sender_key_name,
                    std::sync::Arc::from(distribution.clone()),
                )
                .await;
            Some(distribution)
        } else {
            None
        };

        let encrypted = if let Some(provider) = self.client.runtime.crypto_provider() {
            wacore::libsignal::protocol::group_encrypt_serialized_with_provider(
                &*provider,
                &mut store,
                &sender_key_name,
                plaintext,
                &mut rng,
            )
            .await?
        } else {
            wacore::send::encrypt_group_message(&mut store, &sender_key_name, plaintext, &mut rng)
                .await?
        };
        let ciphertext =
            wacore::session_engine::publication::PreparedSignal::new(encrypted).begin_commit();

        // The durability gate can need the processing permit, whose holder may
        // need this chain lock.
        drop(_chain_guard);
        let confirmation = self
            .client
            .confirm_signal_state_pre_wire_for_sender_key(sender_key_name.cache_key())
            .await?;

        let ciphertext = ciphertext.confirm(confirmation).into_payload();
        if let Some(distribution) = &skdm_bytes {
            self.client
                .signal_cache
                .clear_pending_sender_key_distribution(&sender_key_name, distribution)
                .await;
        }

        Ok((skdm_bytes, ciphertext.into_serialized()))
    }

    /// Decrypt a group (sender-key) message.
    ///
    /// Returns raw padded plaintext. Use [`MessageUtils::unpad_message_ref`]
    /// with the stanza's `v` attribute if WhatsApp message unpadding is needed.
    ///
    /// Concurrent mutations of the same sender-key chain are serialized.
    pub async fn decrypt_group_message(
        &self,
        group_jid: &Jid,
        sender_jid: &Jid,
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, SignalError> {
        let sender_key_name = make_sender_key_name(group_jid, &sender_jid.to_protocol_address());

        let mut store = self.client.sender_key_adapter();
        let chain_lock = store.sender_key_lock(&sender_key_name).await;
        let _chain_guard = chain_lock.lock().await;

        let plaintext = if let Some(provider) = self.client.runtime.crypto_provider() {
            wacore::libsignal::protocol::group_decrypt_shared_with_provider(
                &*provider,
                bytes::Bytes::copy_from_slice(ciphertext),
                &mut store,
                &sender_key_name,
            )
            .await?
        } else {
            wacore::libsignal::protocol::group_decrypt(ciphertext, &mut store, &sender_key_name)
                .await?
        };

        drop(_chain_guard);
        self.client.flush_signal_cache_batch_safe().await?;

        Ok(plaintext.to_vec())
    }

    /// Check whether a Signal session exists for `jid`.
    ///
    /// PN JIDs are resolved to LID when a LID mapping exists, matching
    /// the encrypt/decrypt paths.
    pub async fn validate_session(&self, jid: &Jid) -> Result<bool, SignalError> {
        let resolved = self.client.resolve_encryption_jid(jid).await;
        let signal_addr = resolved.to_protocol_address();
        let device_snapshot = self.client.persistence_manager.get_device_snapshot();
        let exists = self
            .client
            .signal_cache
            .has_session(&signal_addr, &*device_snapshot.backend)
            .await
            .map_err(SignalError::SessionCheck)?;
        if exists || !self.migrate_legacy_pairwise_state(jid, &resolved).await? {
            return Ok(exists);
        }
        self.client
            .signal_cache
            .has_session(&signal_addr, &*device_snapshot.backend)
            .await
            .map_err(SignalError::SessionCheck)
    }

    /// Delete Signal sessions and identity keys for the given JIDs.
    ///
    /// Matches WA Web's `deleteRemoteSession` which removes both session
    /// and identity as a paired operation. Changes are flushed to the
    /// persistent backend before returning.
    ///
    /// Eligible LID devices have both their ordinary and PQ state removed.
    ///
    /// When a supplied PN JID resolves to LID, both namespace representations
    /// are removed so legacy PN state cannot be migrated back after deletion.
    pub async fn delete_sessions(&self, jids: &[Jid]) -> Result<(), SignalError> {
        for jid in jids {
            let resolved = self.client.resolve_encryption_jid(jid).await;
            self.delete_pairwise_state_at(jid).await;
            if resolved != *jid {
                self.delete_pairwise_state_at(&resolved).await;
            }
        }

        self.client.flush_signal_cache_batch_safe().await?;
        Ok(())
    }

    /// Create encrypted participant `<to>` nodes for the given recipient JIDs.
    ///
    /// Resolves devices, ensures Signal sessions, encrypts the message for
    /// each device, and returns the resulting XML nodes.
    ///
    /// Returns `(nodes, should_include_device_identity)`.
    pub async fn create_participant_nodes(
        &self,
        recipient_jids: &[Jid],
        message: &waproto::whatsapp::Message,
    ) -> Result<(Vec<Node>, bool), SignalError> {
        let device_jids = self.client.get_user_devices(recipient_jids).await?;
        self.client.ensure_e2e_sessions(&device_jids).await?;

        // Acquire per-device session locks before encrypting (matches DM
        // send path), keeping the anchor bindings so a companion left cold
        // by the ensure above validates against the locked alias.
        let (session_guards, session_guard) =
            self.client.lock_device_session_guards(&device_jids).await;

        let plaintext = MessageUtils::encode_and_pad(message);
        let mediatype = wacore::send::media_type_from_message(message);
        let decrypt_fail = wacore::send::decrypt_fail_visibility(message);

        let result = {
            let mut adapter = self
                .client
                .signal_adapter()
                .with_session_fence(session_guards);
            let mut stores = adapter.as_signal_stores();
            wacore::session_engine::publication::PreparedSignal::new(
                wacore::send::encrypt_for_devices_guarded(
                    &*self.client.runtime,
                    &mut stores,
                    self.client,
                    &device_jids,
                    &plaintext,
                    decrypt_fail,
                    mediatype,
                    session_guard,
                )
                .await?,
            )
            .begin_commit()
        };
        let confirmation = self.client.confirm_signal_state_pre_wire(None).await?;

        let result = result.confirm(confirmation).into_payload();
        Ok((result.participant_nodes, result.includes_prekey_message))
    }

    /// Ensure E2E sessions exist for the given JIDs.
    pub async fn assert_sessions(&self, jids: &[Jid]) -> Result<(), SignalError> {
        self.client.ensure_e2e_sessions(jids).await?;
        Ok(())
    }

    /// Get all known device JIDs for the given user JIDs via usync.
    pub async fn get_user_devices(&self, jids: &[Jid]) -> Result<Vec<Jid>, SignalError> {
        Ok(self.client.get_user_devices(jids).await?)
    }
}

impl Client {
    /// Access low-level Signal protocol operations.
    pub fn signal(&self) -> Signal<'_> {
        Signal::new(self)
    }
}

/// Identifier convention for a WhatsApp numeric security code.
pub use wacore::identity_verification::SecurityCodeVersion;

impl Signal<'_> {
    /// Fetch a complete device list and return the chat's 60-digit security code.
    ///
    /// V3 is PN-based and V4 is LID-based. Compare the same version on both
    /// devices. This performs usync and may establish missing E2E sessions; it
    /// never marks a contact verified. Missing keys, incomplete device lists,
    /// hosted accounts and concurrent identity/device changes return an error
    /// instead of producing a partial code. The result is a point-in-time
    /// snapshot and must be refreshed after an identity or device-list change.
    pub async fn security_code(
        &self,
        peer: &Jid,
        version: SecurityCodeVersion,
    ) -> Result<String, SignalError> {
        use wacore::identity_verification::numeric_security_code;
        use wacore::libsignal::protocol::IdentityKey;
        if !(peer.is_pn() || peer.is_lid()) || peer.is_bot() {
            return Err(SignalError::InvalidInput(
                "security codes require a PN or LID contact".into(),
            ));
        }
        let device = self.client.persistence_manager.get_device_snapshot();
        let own = device
            .lid
            .as_ref()
            .or(device.pn.as_ref())
            .ok_or_else(|| SignalError::InvalidInput("own account identity is unavailable".into()))?
            .to_non_ad();
        let peer = peer.to_non_ad();
        self.client
            .refresh_user_devices(vec![own.clone(), peer.clone()])
            .await?;
        let topology = self.client.device_topology.current();
        let own_address = self.client.resolve_encryption_jid(&own).await;
        let peer_address = self.client.resolve_encryption_jid(&peer).await;
        let own_devices = self
            .client
            .get_devices_from_registry(&own_address)
            .await
            .ok_or_else(|| SignalError::InvalidInput("own device list is unavailable".into()))?;
        let peer_devices = self
            .client
            .get_devices_from_registry(&peer_address)
            .await
            .ok_or_else(|| SignalError::InvalidInput("peer device list is unavailable".into()))?;
        if own_devices.iter().chain(&peer_devices).any(Jid::is_hosted) {
            return Err(SignalError::Unsupported(
                "hosted account verification".into(),
            ));
        }
        if !own_devices.iter().any(|j| j.device == 0) || !peer_devices.iter().any(|j| j.device == 0)
        {
            return Err(SignalError::InvalidInput(
                "primary device is missing".into(),
            ));
        }
        let is_own_device = |j: &Jid| {
            device
                .pn
                .iter()
                .chain(device.lid.iter())
                .any(|own| own.device == j.device && own.is_same_user_as(j))
        };
        let mut session_devices: Vec<_> = own_devices
            .iter()
            .chain(&peer_devices)
            .filter(|j| !is_own_device(j))
            .cloned()
            .collect();
        wacore::types::jid::sort_dedup_by_device(&mut session_devices);
        self.client.ensure_e2e_sessions(&session_devices).await?;
        let continuity = self.client.signal_cache.identity_continuity.snapshot();
        let mut own_keys = vec![IdentityKey::new(device.identity_key.public_key)];
        let mut peer_keys = Vec::with_capacity(peer_devices.len());
        for (devices, keys, local) in [
            (&own_devices, &mut own_keys, true),
            (&peer_devices, &mut peer_keys, false),
        ] {
            for jid in devices {
                if is_own_device(jid) {
                    if local {
                        continue;
                    }
                    keys.push(IdentityKey::new(device.identity_key.public_key));
                } else {
                    let resolved = self.client.resolve_encryption_jid(jid).await;
                    let address = resolved.to_protocol_address();
                    let bytes = self
                        .client
                        .signal_cache
                        .get_identity(&address, device.backend.as_ref())
                        .await?
                        .ok_or_else(|| {
                            SignalError::InvalidInput("a device identity key is unavailable".into())
                        })?;
                    keys.push(IdentityKey::new(
                        PublicKey::from_djb_public_key_bytes(&bytes)
                            .map_err(SignalProtocolError::from)?,
                    ));
                }
            }
        }
        if peer_address.is_same_user_as(&own_address) {
            peer_keys.clone_from(&own_keys);
        }
        let local_identifier;
        let remote_identifier;
        match version {
            SecurityCodeVersion::V3 => {
                local_identifier = device.pn.clone().ok_or_else(|| {
                    SignalError::InvalidInput("own phone number is unavailable".into())
                })?;
                remote_identifier = if peer.is_pn() {
                    peer.clone()
                } else {
                    let phone = self
                        .client
                        .lid_pn_cache
                        .get_phone_number(&peer.user)
                        .await
                        .ok_or_else(|| {
                            SignalError::InvalidInput("peer phone number is unavailable".into())
                        })?;
                    if self
                        .client
                        .lid_pn_cache
                        .get_current_lid(&phone)
                        .await
                        .as_deref()
                        != Some(peer.user.as_str())
                    {
                        return Err(SignalError::InvalidInput(
                            "peer phone-number mapping is no longer current".into(),
                        ));
                    }
                    Jid::pn(phone)
                };
            }
            SecurityCodeVersion::V4 => {
                local_identifier = device
                    .lid
                    .clone()
                    .ok_or_else(|| SignalError::InvalidInput("own LID is unavailable".into()))?;
                remote_identifier = peer_address.clone();
                if !remote_identifier.is_lid() {
                    return Err(SignalError::InvalidInput("peer LID is unavailable".into()));
                }
            }
        }
        let code = wacore::runtime::blocking(&*self.client.runtime, move || {
            numeric_security_code(
                version,
                &local_identifier,
                &own_keys,
                &remote_identifier,
                &peer_keys,
            )
        })
        .await
        .map_err(|e| SignalError::InvalidInput(e.to_string()))?;
        let current_device = self.client.persistence_manager.get_device_snapshot();
        if current_device.identity_key.public_key != device.identity_key.public_key
            || current_device.pn != device.pn
            || current_device.lid != device.lid
            || self.client.device_topology.current() != topology
            || !self
                .client
                .signal_cache
                .identity_continuity
                .unchanged_for(continuity, [&own_address.user[..], &peer_address.user[..]])
        {
            return Err(SignalError::InvalidInput(
                "identities or devices changed during verification; retry".into(),
            ));
        }
        Ok(code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn direct_pairwise_decrypt_accepts_classic_v4_messages() {
        use wacore::libsignal::engine::{RustCrypto, codec};
        use wacore::libsignal::protocol::{IdentityKey, SessionRecord};

        let (sender, _) = crate::test_utils::create_iq_test_client().await;
        let (receiver, _) = crate::test_utils::create_iq_test_client().await;
        let peer = Jid::lid("100000000000089");
        let recipient = Jid::lid("100000000000090");
        let address = recipient.to_protocol_address();
        let device = receiver.persistence_manager.get_device_snapshot();
        let bundle = PreKeyBundle::new(
            device.registration_id,
            1.into(),
            None,
            device.signed_pre_key_id.into(),
            device.signed_pre_key.public_key,
            device.signed_pre_key_signature.as_bytes().to_vec(),
            IdentityKey::new(device.identity_key.public_key),
        )
        .unwrap();
        sender
            .signal()
            .install_prekey_bundle(&recipient, &bundle)
            .await
            .unwrap();
        let stored = sender
            .persistence_manager
            .backend_ref()
            .get_session(address.as_str())
            .await
            .unwrap()
            .unwrap();
        let mut record = codec::decode_session_record(&RustCrypto, &stored).unwrap();
        record.current.as_mut().unwrap().version = 4;
        sender
            .signal_cache
            .put_session(
                &address,
                SessionRecord::deserialize(&codec::encode_session_record(&record)).unwrap(),
            )
            .await;

        let (kind, wire) = sender
            .signal()
            .encrypt_message(&recipient, b"classic v4")
            .await
            .unwrap();
        assert_eq!(kind, EncType::PreKeyMessage);
        let plaintext = receiver
            .signal()
            .decrypt_message(&peer, kind, &wire)
            .await
            .unwrap();
        assert_eq!(plaintext, b"classic v4");

        let (_, wire) = sender
            .signal()
            .encrypt_message(&recipient, b"next")
            .await
            .unwrap();
        let wrapper = PreKeySignalMessage::try_from(wire.as_slice()).unwrap();
        let plaintext = receiver
            .signal()
            .decrypt_message(&peer, EncType::Message, wrapper.message().serialized())
            .await
            .unwrap();
        assert_eq!(plaintext, b"next");
    }

    /// Gate the real cold session read after encryption/decryption has taken
    /// its guards, so recovery cannot retire the account during identity writes.
    #[tokio::test]
    async fn direct_pairwise_writers_hold_account_before_cold_session_io() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::Arc;
        use wacore::libsignal::protocol::{IdentityKey, KeyPair};
        for decrypt in [false, true] {
            let (mut probe, _) = ProbeBackend::new();
            let (release, gate) = async_channel::unbounded();
            let (entered, arrived) = async_channel::unbounded();
            probe.gate = Some(gate);
            probe.entered = Some(entered);
            probe.gate_method = "get_session";
            let (client, _) =
                crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
            let user = Jid::pn_device("12025550132", 7);
            let operation = {
                let client = client.clone();
                let user = user.clone();
                tokio::spawn(async move {
                    if decrypt {
                        let key = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
                        let identity = IdentityKey::new(key.public_key);
                        let message = SignalMessage::new(
                            3,
                            &[0; 32],
                            key.public_key,
                            0,
                            0,
                            &[0; 16],
                            &identity,
                            &identity,
                        )
                        .unwrap();
                        client
                            .signal()
                            .decrypt_pairwise_at(&user, &CiphertextMessage::SignalMessage(message))
                            .await
                            .map(|_| ())
                    } else {
                        client
                            .signal()
                            .encrypt_pairwise_at(&user, b"fictitious plaintext")
                            .await
                            .map(|_| ())
                    }
                })
            };
            tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
                .await
                .unwrap()
                .unwrap();
            let primary = client
                .session_lock_for(user.with_device(0).to_protocol_address().as_str())
                .await;
            assert!(
                primary.try_lock().is_none(),
                "direct pairwise writers must fence the account before reading the session"
            );
            release.send(()).await.unwrap();
            assert!(
                tokio::time::timeout(std::time::Duration::from_secs(5), operation)
                    .await
                    .unwrap()
                    .unwrap()
                    .is_err()
            );
            assert!(primary.try_lock().is_some());
            client.signal_shutdown_sync();
        }
    }
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use wacore::store::in_memory::InMemoryBackend;
    use wacore::store::traits::{DeviceInfo, DeviceListRecord, SignalStore};
    use wacore_binary::Server;

    use crate::lid_pn_cache::LearningSource;
    #[cfg(not(target_arch = "wasm32"))]
    use crate::test_utils::seed_peer_session;

    async fn memory_client() -> (Arc<Client>, Arc<InMemoryBackend>) {
        let backend = Arc::new(InMemoryBackend::new());
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetId(Some(
                Jid::new("15550001000", Server::Pn),
            )))
            .await;
        (client, backend)
    }

    async fn companion_group_sender(group: &Jid, author: &Jid) -> (Arc<Client>, Vec<u8>) {
        use wacore::libsignal::protocol::{KeyPair, SenderKeyRecord};
        let (client, backend) = memory_client().await;
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetId(Some(
                author.clone(),
            )))
            .await;
        let pair = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        let mut record = SenderKeyRecord::new_empty();
        record
            .add_sender_key_state(3, 17, 0, &[7; 32], pair.public_key, Some(pair.private_key))
            .unwrap();
        let name = make_sender_key_name(group, &author.to_protocol_address());
        backend
            .put_sender_key(name.cache_key(), &record.serialize().unwrap())
            .await
            .unwrap();
        let distribution =
            SenderKeyDistributionMessage::new(3, 17, 0, [7; 32], pair.public_key).unwrap();
        (client, distribution.serialize())
    }

    #[tokio::test]
    async fn companion_sender_key_addresses_remain_independent() {
        let group = Jid::new("120363000000000001", Server::Group);
        let (receiver, backend) = memory_client().await;
        let mut previous_ciphertext: Option<Vec<u8>> = None;
        for device in [33, 81] {
            let author = Jid::pn_device("15550001000", device);
            let (sender, distribution) = companion_group_sender(&group, &author).await;
            receiver
                .signal()
                .process_sender_key_distribution(&group, &author, &distribution)
                .await
                .unwrap();
            let exact = make_sender_key_name(&group, &author.to_protocol_address());
            assert!(
                backend
                    .get_sender_key(exact.cache_key())
                    .await
                    .unwrap()
                    .is_some()
            );
            let (_, ciphertext) = sender
                .signal()
                .encrypt_group_message(&group, &[device as u8])
                .await
                .unwrap();
            if let Some(previous) = previous_ciphertext.as_ref() {
                assert!(matches!(
                    receiver
                        .signal()
                        .decrypt_group_message(&group, &author, previous)
                        .await,
                    Err(SignalError::Protocol(
                        SignalProtocolError::SignatureValidationFailed
                    ))
                ));
            }
            let mut tampered = ciphertext.clone();
            *tampered.last_mut().unwrap() ^= 1;
            assert!(matches!(
                receiver
                    .signal()
                    .decrypt_group_message(&group, &author, &tampered)
                    .await,
                Err(SignalError::Protocol(
                    SignalProtocolError::SignatureValidationFailed
                ))
            ));
            assert_eq!(
                receiver
                    .signal()
                    .decrypt_group_message(&group, &author, &ciphertext)
                    .await
                    .unwrap(),
                [device as u8]
            );
            assert!(
                receiver
                    .signal()
                    .decrypt_group_message(&group, &author, &ciphertext)
                    .await
                    .is_err()
            );
            previous_ciphertext = Some(ciphertext);
        }
        let bare = make_sender_key_name(&group, &Jid::pn("15550001000").to_protocol_address());
        assert!(
            backend
                .get_sender_key(bare.cache_key())
                .await
                .unwrap()
                .is_none()
        );
        for device in [33, 81] {
            assert!(
                receiver
                    .signal()
                    .has_sender_key(&group, &Jid::pn_device("15550001000", device))
                    .await
                    .unwrap()
            );
        }
        receiver
            .signal()
            .delete_sender_key(&group, &Jid::pn_device("15550001000", 33))
            .await
            .unwrap();
        assert!(
            !receiver
                .signal()
                .has_sender_key(&group, &Jid::pn_device("15550001000", 33))
                .await
                .unwrap()
        );
        assert!(
            receiver
                .signal()
                .has_sender_key(&group, &Jid::pn_device("15550001000", 81))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn companion_lid_sender_key_keeps_its_device() {
        let group = Jid::new("120363000000000001", Server::Group);
        let pn = Jid::pn_device("15550001000", 33);
        let lid = Jid::lid_device("100000000000001", 33);
        let (sender, distribution) = companion_group_sender(&group, &pn).await;
        let (receiver, backend) = memory_client().await;
        receiver
            .signal()
            .process_sender_key_distribution(&group, &lid, &distribution)
            .await
            .unwrap();
        let exact = make_sender_key_name(&group, &lid.to_protocol_address());
        let bare = make_sender_key_name(&group, &lid.to_non_ad().to_protocol_address());
        assert!(
            backend
                .get_sender_key(exact.cache_key())
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            backend
                .get_sender_key(bare.cache_key())
                .await
                .unwrap()
                .is_none()
        );
        let (_, ciphertext) = sender
            .signal()
            .encrypt_group_message(&group, b"LID companion")
            .await
            .unwrap();
        assert_eq!(
            receiver
                .signal()
                .decrypt_group_message(&group, &lid, &ciphertext)
                .await
                .unwrap(),
            b"LID companion"
        );
    }

    #[tokio::test]
    async fn companion_distribution_preserves_legacy_replay_and_skipped_keys() {
        let group = Jid::new("120363000000000001", Server::Group);
        let author = Jid::pn_device("15550001000", 33);
        let bare_author = author.to_non_ad();
        let (sender, distribution) = companion_group_sender(&group, &author).await;
        let (receiver, backend) = memory_client().await;
        receiver
            .signal()
            .process_sender_key_distribution(&group, &bare_author, &distribution)
            .await
            .unwrap();
        let mut ciphertexts = Vec::new();
        for value in 0..3u8 {
            ciphertexts.push(
                sender
                    .signal()
                    .encrypt_group_message(&group, &[value])
                    .await
                    .unwrap()
                    .1,
            );
        }
        for index in [0, 2] {
            assert_eq!(
                receiver
                    .signal()
                    .decrypt_group_message(&group, &bare_author, &ciphertexts[index])
                    .await
                    .unwrap(),
                [index as u8]
            );
        }
        let legacy = make_sender_key_name(&group, &bare_author.to_protocol_address());
        let before = backend
            .get_sender_key(legacy.cache_key())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            receiver
                .signal()
                .decrypt_group_message(&group, &author, &ciphertexts[1])
                .await,
            Err(SignalError::Protocol(
                SignalProtocolError::NoSenderKeyState(_)
            ))
        ));
        receiver
            .signal()
            .process_sender_key_distribution(&group, &author, &distribution)
            .await
            .unwrap();
        assert_eq!(
            backend
                .get_sender_key(legacy.cache_key())
                .await
                .unwrap()
                .unwrap(),
            before
        );
        for index in [0, 2] {
            assert!(
                receiver
                    .signal()
                    .decrypt_group_message(&group, &author, &ciphertexts[index])
                    .await
                    .is_err()
            );
        }
        assert_eq!(
            receiver
                .signal()
                .decrypt_group_message(&group, &author, &ciphertexts[1])
                .await
                .unwrap(),
            [1]
        );
        receiver.signal_shutdown_sync();
        let restarted = crate::test_utils::create_test_client_with_backend(backend).await;
        restarted
            .signal()
            .process_sender_key_distribution(&group, &author, &distribution)
            .await
            .unwrap();
        assert!(
            restarted
                .signal()
                .decrypt_group_message(&group, &author, &ciphertexts[1])
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn companion_distribution_does_not_inherit_another_signing_identity() {
        let group = Jid::new("120363000000000001", Server::Group);
        let author = Jid::pn_device("15550001000", 33);
        let (old_sender, old_distribution) = companion_group_sender(&group, &author).await;
        let (receiver, _) = memory_client().await;
        receiver
            .signal()
            .process_sender_key_distribution(&group, &author.to_non_ad(), &old_distribution)
            .await
            .unwrap();
        let (_, old_ciphertext) = old_sender
            .signal()
            .encrypt_group_message(&group, b"old")
            .await
            .unwrap();
        receiver
            .signal()
            .decrypt_group_message(&group, &author.to_non_ad(), &old_ciphertext)
            .await
            .unwrap();
        let (new_sender, new_distribution) = companion_group_sender(&group, &author).await;
        receiver
            .signal()
            .process_sender_key_distribution(&group, &author, &new_distribution)
            .await
            .unwrap();
        let (_, ciphertext) = new_sender
            .signal()
            .encrypt_group_message(&group, b"new")
            .await
            .unwrap();
        assert_eq!(
            receiver
                .signal()
                .decrypt_group_message(&group, &author, &ciphertext)
                .await
                .unwrap(),
            b"new"
        );
    }

    #[tokio::test]
    async fn companion_deletion_does_not_restore_stale_legacy_counters() {
        for restart in [false, true] {
            let group = Jid::new("120363000000000001", Server::Group);
            let author = Jid::pn_device("15550001000", 33);
            let (sender, distribution) = companion_group_sender(&group, &author).await;
            let (mut receiver, backend) = memory_client().await;
            receiver
                .signal()
                .process_sender_key_distribution(&group, &author.to_non_ad(), &distribution)
                .await
                .unwrap();
            let (_, first) = sender
                .signal()
                .encrypt_group_message(&group, b"before upgrade")
                .await
                .unwrap();
            receiver
                .signal()
                .decrypt_group_message(&group, &author.to_non_ad(), &first)
                .await
                .unwrap();
            receiver
                .signal()
                .process_sender_key_distribution(&group, &author, &distribution)
                .await
                .unwrap();
            let (_, second) = sender
                .signal()
                .encrypt_group_message(&group, b"after upgrade")
                .await
                .unwrap();
            receiver
                .signal()
                .decrypt_group_message(&group, &author, &second)
                .await
                .unwrap();
            let current_distribution = sender
                .signal()
                .sender_key_distribution(&group, &author)
                .await
                .unwrap();
            receiver
                .signal()
                .delete_sender_key(&group, &author)
                .await
                .unwrap();
            if restart {
                receiver.signal_shutdown_sync();
                receiver = crate::test_utils::create_test_client_with_backend(backend).await;
            }
            assert!(
                !receiver
                    .signal()
                    .has_sender_key(&group, &author)
                    .await
                    .unwrap()
            );
            let (_, replacement_distribution) = companion_group_sender(&group, &author).await;
            receiver
                .signal()
                .process_sender_key_distribution(&group, &author, &replacement_distribution)
                .await
                .unwrap();
            receiver
                .signal()
                .process_sender_key_distribution(&group, &author, &current_distribution)
                .await
                .unwrap();
            assert!(
                receiver
                    .signal()
                    .decrypt_group_message(&group, &author, &second)
                    .await
                    .is_err(),
                "a current redistribution must not resurrect an already consumed ciphertext; restart={restart}"
            );
        }
    }

    #[tokio::test]
    async fn companion_sender_can_encrypt_after_a_durable_clear() {
        let group = Jid::new("120363000000000001", Server::Group);
        let author = Jid::pn_device("15550001000", 33);
        let (sender, _) = companion_group_sender(&group, &author).await;
        sender
            .signal()
            .delete_sender_key(&group, &author)
            .await
            .unwrap();
        assert!(
            !sender
                .signal()
                .has_sender_key(&group, &author)
                .await
                .unwrap()
        );
        let (distribution, ciphertext) = sender
            .signal()
            .encrypt_group_message(&group, b"fresh chain")
            .await
            .unwrap();
        let (receiver, _) = memory_client().await;
        receiver
            .signal()
            .process_sender_key_distribution(
                &group,
                &author,
                &distribution.expect("fresh distribution"),
            )
            .await
            .unwrap();
        assert_eq!(
            receiver
                .signal()
                .decrypt_group_message(&group, &author, &ciphertext)
                .await
                .unwrap(),
            b"fresh chain"
        );
    }

    #[tokio::test]
    async fn companion_clear_reports_write_failure_and_retains_its_fence() {
        let group = Jid::new("120363000000000001", Server::Group);
        let author = Jid::pn_device("15550001000", 33);
        let (_, distribution) = companion_group_sender(&group, &author).await;
        let (receiver, backend) = memory_client().await;
        receiver
            .signal()
            .process_sender_key_distribution(&group, &author, &distribution)
            .await
            .unwrap();
        backend.set_fail_sender_key_writes(true);
        assert!(
            receiver
                .signal()
                .delete_sender_key(&group, &author)
                .await
                .is_err()
        );
        assert!(
            !receiver
                .signal()
                .has_sender_key(&group, &author)
                .await
                .unwrap()
        );
        backend.set_fail_sender_key_writes(false);
        receiver
            .signal()
            .delete_sender_key(&group, &author)
            .await
            .unwrap();
        receiver.signal_shutdown_sync();
        let restarted = crate::test_utils::create_test_client_with_backend(backend).await;
        assert!(
            !restarted
                .signal()
                .has_sender_key(&group, &author)
                .await
                .unwrap()
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn serialized_signal_output_uses_the_provider_and_rolls_back_failed_callbacks() {
        use crate::test_utils::{create_test_client_with_runtime, crypto::CountingCrypto};
        use wacore::libsignal::protocol::{SessionStore, message_encrypt_serialized_with_provider};
        use wacore::runtime::CryptoRuntime;
        let provider = Arc::new(CountingCrypto::default());
        let client = create_test_client_with_runtime(
            "serialized-crypto",
            Arc::new(CryptoRuntime::new(
                Arc::new(crate::TokioRuntime),
                provider.clone(),
            )),
        )
        .await;
        let peer = Jid::pn_device("15550003004", 1);
        seed_peer_session(&client, &peer).await;
        let address = peer.to_protocol_address();
        let mut stores = client.signal_adapter();
        let output = message_encrypt_serialized_with_provider(
            &*provider,
            &[7; 4096],
            &address,
            &mut stores.session_store,
            &mut stores.identity_store,
        )
        .await
        .unwrap();
        assert!(!output.serialized().is_empty());
        assert_eq!(provider.encrypts.load(Ordering::Relaxed), 1);
        assert!(provider.macs.load(Ordering::Relaxed) > 0);
        let before = stores
            .session_store
            .load_session(&address)
            .await
            .unwrap()
            .unwrap()
            .serialize()
            .unwrap();
        for fail_mac in [false, true] {
            provider.fail_encrypt.store(!fail_mac, Ordering::Relaxed);
            provider.fail_mac.store(fail_mac, Ordering::Relaxed);
            assert!(
                message_encrypt_serialized_with_provider(
                    &*provider,
                    b"failed callback",
                    &address,
                    &mut stores.session_store,
                    &mut stores.identity_store
                )
                .await
                .is_err()
            );
            assert_eq!(
                stores
                    .session_store
                    .load_session(&address)
                    .await
                    .unwrap()
                    .unwrap()
                    .serialize()
                    .unwrap(),
                before
            );
        }
        provider.fail_encrypt.store(false, Ordering::Relaxed);
        provider.fail_mac.store(false, Ordering::Relaxed);
        client.signal_shutdown_sync();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn device_fanout_forwards_the_runtime_provider_inline_and_in_spawned_chunks() {
        use crate::test_utils::{create_test_client_with_runtime, crypto::CountingCrypto};
        use wacore::runtime::CryptoRuntime;
        use wacore::send::{DecryptFailVisibility, SessionPlan, encrypt_for_devices_with_sessions};
        let provider = Arc::new(CountingCrypto::default());
        let client = create_test_client_with_runtime(
            "fanout-provider",
            Arc::new(CryptoRuntime::new(
                Arc::new(crate::TokioRuntime),
                provider.clone(),
            )),
        )
        .await;
        for count in [5, 6] {
            let devices: Vec<_> = (1..=count)
                .map(|id| Jid::pn_device("15550003004", id))
                .collect();
            for peer in &devices {
                seed_peer_session(&client, peer).await;
            }
            let before = provider.encrypts.load(Ordering::Relaxed);
            let macs = provider.macs.load(Ordering::Relaxed);
            let mut adapter = client.signal_adapter();
            let result = encrypt_for_devices_with_sessions(
                &*client.runtime,
                &mut adapter.as_signal_stores(),
                &devices,
                b"fanout provider contract",
                DecryptFailVisibility::Visible,
                None,
                SessionPlan::assume_ready(devices.len()),
            )
            .await;
            assert_eq!(result.encrypted_devices.len(), devices.len());
            assert_eq!(
                provider.encrypts.load(Ordering::Relaxed) - before,
                devices.len()
            );
            assert!(provider.macs.load(Ordering::Relaxed) > macs);
        }
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn explicit_crypto_provider_executes_signal_callbacks_and_rolls_back_failures() {
        use crate::test_utils::{create_test_client_with_runtime, crypto::CountingCrypto};
        use wacore::libsignal::protocol::SessionStore;
        use wacore::runtime::CryptoRuntime;
        let first = Arc::new(CountingCrypto::default());
        let second = Arc::new(CountingCrypto::default());
        let alice = create_test_client_with_runtime(
            "crypto-alice",
            Arc::new(CryptoRuntime::new(
                Arc::new(crate::TokioRuntime),
                first.clone(),
            )),
        )
        .await;
        let bob = create_test_client_with_runtime(
            "crypto-bob",
            Arc::new(CryptoRuntime::new(
                Arc::new(crate::TokioRuntime),
                second.clone(),
            )),
        )
        .await;
        let alice_jid = Jid::new("15550003001", Server::Pn);
        for (client, jid) in [
            (&alice, alice_jid.clone()),
            (&bob, Jid::new("15550003002", Server::Pn)),
        ] {
            client
                .persistence_manager
                .process_command(crate::store::commands::DeviceCommand::SetId(Some(jid)))
                .await;
        }
        let peer = Jid::pn_device("15550003003", 1);
        seed_peer_session(&alice, &peer).await;
        alice
            .signal()
            .encrypt_message(&peer, &vec![7; 4096])
            .await
            .unwrap();
        assert_eq!(first.encrypts.load(Ordering::Relaxed), 1);
        assert!(first.macs.load(Ordering::Relaxed) > 0);
        assert_eq!(second.encrypts.load(Ordering::Relaxed), 0);
        let address = peer.to_protocol_address();
        let before = alice
            .signal_adapter()
            .session_store
            .load_session(&address)
            .await
            .unwrap()
            .unwrap()
            .serialize()
            .unwrap();
        first.fail_encrypt.store(true, Ordering::Relaxed);
        assert!(
            alice
                .signal()
                .encrypt_message(&peer, b"failed callback")
                .await
                .is_err()
        );
        let after = alice
            .signal_adapter()
            .session_store
            .load_session(&address)
            .await
            .unwrap()
            .unwrap()
            .serialize()
            .unwrap();
        assert_eq!(before, after);
        first.fail_encrypt.store(false, Ordering::Relaxed);
        first.fail_mac.store(true, Ordering::Relaxed);
        assert!(
            alice
                .signal()
                .encrypt_message(&peer, b"failed MAC callback")
                .await
                .is_err()
        );
        let after = alice
            .signal_adapter()
            .session_store
            .load_session(&address)
            .await
            .unwrap()
            .unwrap()
            .serialize()
            .unwrap();
        assert_eq!(before, after);
        first.fail_mac.store(false, Ordering::Relaxed);
        // Exercise checkout cancellation when the failed operation would have
        // extended the durable reservation, not just a lease-covered index.
        for _ in 1..wacore::libsignal::protocol::consts::SENDER_CHAIN_RESERVATION_BATCH {
            alice
                .signal()
                .encrypt_message(&peer, b"advance to lease boundary")
                .await
                .unwrap();
        }
        let before_boundary = alice
            .signal_adapter()
            .session_store
            .load_session(&address)
            .await
            .unwrap()
            .unwrap()
            .serialize()
            .unwrap();
        first.fail_mac.store(true, Ordering::Relaxed);
        assert!(
            alice
                .signal()
                .encrypt_message(&peer, b"failed reservation extension")
                .await
                .is_err()
        );
        let after_boundary = alice
            .signal_adapter()
            .session_store
            .load_session(&address)
            .await
            .unwrap()
            .unwrap()
            .serialize()
            .unwrap();
        assert_eq!(before_boundary, after_boundary);
        first.fail_mac.store(false, Ordering::Relaxed);
        let group = Jid::new("120363000000000003", Server::Group);
        let plaintext = vec![9; 4096];
        let (distribution, ciphertext) = alice
            .signal()
            .encrypt_group_message(&group, &plaintext)
            .await
            .unwrap();
        bob.signal()
            .process_sender_key_distribution(&group, &alice_jid, &distribution.unwrap())
            .await
            .unwrap();
        assert_eq!(
            bob.signal()
                .decrypt_group_message(&group, &alice_jid, &ciphertext)
                .await
                .unwrap(),
            plaintext
        );
        assert_eq!(second.decrypts.load(Ordering::Relaxed), 1);
        assert!(second.macs.load(Ordering::Relaxed) > 0);
        assert_eq!(second.encrypts.load(Ordering::Relaxed), 0);
        alice.signal_shutdown_sync();
        bob.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn security_code_rejects_non_contact_and_offline_partial_state() {
        let (client, _) = memory_client().await;
        let invalid: Jid = "12345@g.us".parse().unwrap();
        assert!(matches!(
            client
                .signal()
                .security_code(&invalid, SecurityCodeVersion::V3)
                .await,
            Err(SignalError::InvalidInput(_))
        ));
        let peer = Jid::pn("15551234567");
        for user in ["15550001000", peer.user.as_str()] {
            client
                .update_device_list(DeviceListRecord {
                    user: user.into(),
                    devices: [DeviceInfo::new(0, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                })
                .await
                .unwrap();
        }
        assert!(
            matches!(
                client
                    .signal()
                    .security_code(&peer, SecurityCodeVersion::V3)
                    .await,
                Err(SignalError::Internal(_))
            ),
            "a cached primary-only record must not substitute for a failed authoritative refresh"
        );
    }

    async fn security_code_success(version: SecurityCodeVersion) {
        use wacore::identity_verification::numeric_security_code;
        use wacore::libsignal::protocol::{IdentityKey, IdentityKeyPair, PrivateKey};
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(InMemoryBackend::new()))
                .await;
        let own_pn = Jid::pn("15550001000");
        let peer_pn = Jid::pn("15550002000");
        let own_lid = Jid::lid("100000000000001");
        let peer_lid = Jid::lid("100000000000002");
        for command in [
            crate::store::commands::DeviceCommand::SetId(Some(own_pn.clone())),
            crate::store::commands::DeviceCommand::SetLid(Some(own_lid.clone())),
        ] {
            client.persistence_manager.process_command(command).await;
        }
        client
            .lid_pn_cache
            .warm_up([
                crate::lid_pn_cache::LidPnEntry::new(
                    own_lid.user.to_string(),
                    own_pn.user.to_string(),
                    LearningSource::Other,
                ),
                crate::lid_pn_cache::LidPnEntry::new(
                    peer_lid.user.to_string(),
                    peer_pn.user.to_string(),
                    LearningSource::Other,
                ),
            ])
            .await;
        let device = client.persistence_manager.get_device_snapshot();
        // The usync lists are authenticated by each account's primary identity.
        // Keep both signers so this fixture can supply complete signed lists.
        let own_primary = device.identity_key.clone();
        client
            .signal_cache
            .put_identity(
                &own_lid.to_protocol_address(),
                own_primary.public_key.public_key_bytes(),
            )
            .await;
        let peer_private = PrivateKey::deserialize(&[73; 32]).unwrap();
        let peer_primary = IdentityKeyPair::new(
            IdentityKey::new(peer_private.public_key().unwrap()),
            peer_private,
        );
        let mut own_keys = vec![IdentityKey::new(device.identity_key.public_key)];
        let mut peer_keys = Vec::new();
        for (jid, local) in [
            (own_lid.with_device(2), true),
            (peer_lid.clone(), false),
            (peer_lid.with_device(3), false),
        ] {
            let bundle = if jid == peer_lid {
                peer_prekey_bundle_with_identity(4242, u32::from(jid.device), &peer_primary)
            } else {
                peer_prekey_bundle(4242, u32::from(jid.device))
            };
            let keys = if local { &mut own_keys } else { &mut peer_keys };
            keys.push(*bundle.identity_key().unwrap());
            client
                .signal()
                .install_prekey_bundle(&jid, &bundle)
                .await
                .unwrap();
        }
        // A warm primary-only snapshot must still be replaced by the response.
        for user in [&own_lid, &peer_lid] {
            client
                .update_device_list(DeviceListRecord {
                    user: user.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                })
                .await
                .unwrap();
        }

        let signal = client.signal();
        let request = signal.security_code(&peer_lid, version);
        let server = async {
            let request = crate::test_utils::decode_sent_iq(&transport, 0).await;
            let request = request.get();
            assert_eq!(
                request.attrs().optional_string("xmlns").as_deref(),
                Some("usync")
            );
            let users = request
                .get_optional_child("usync")
                .unwrap()
                .get_optional_child("list")
                .unwrap();
            let mut requested: Vec<_> = users
                .children()
                .unwrap()
                .iter()
                .map(|user| user.attrs().optional_jid("jid").unwrap())
                .collect();
            requested.sort_by(|a, b| a.user.cmp(&b.user));
            assert_eq!(requested, [own_lid.clone(), peer_lid.clone()]);
            let id = request.attrs().optional_string("id").unwrap();
            let response = NodeBuilder::new("iq")
                .attr("type", "result")
                .attr("id", id.as_ref())
                .attr("from", Jid::pn(""))
                .children([NodeBuilder::new("usync")
                    .children([NodeBuilder::new("list")
                        .children([(&own_lid, 2u16), (&peer_lid, 3u16)].into_iter().map(
                            |(jid, companion)| {
                                let mut indexes = waproto::whatsapp::ADVKeyIndexList::default();
                                indexes.raw_id = Some(1);
                                indexes.timestamp = Some(1000);
                                indexes.current_index = Some(u32::from(companion));
                                indexes.valid_indexes = vec![0, u32::from(companion)];
                                let mut signed =
                                    waproto::whatsapp::ADVSignedKeyIndexList::default();
                                let details = waproto::codec::adv_key_index_list_to_vec(&indexes);
                                let signing_key = if jid == &own_lid {
                                    &own_primary.private_key
                                } else {
                                    peer_primary.private_key()
                                };
                                signed.account_signature_key = Some(
                                    signing_key.public_key().unwrap().public_key_bytes().to_vec(),
                                );
                                signed.account_signature = Some(
                                    signing_key
                                        .calculate_signature(
                                            &[&[6, 2], details.as_slice()].concat(),
                                            &mut rand::make_rng::<rand::rngs::StdRng>(),
                                        )
                                        .expect("synthetic primary key-index signature")
                                        .to_vec(),
                                );
                                signed.details = Some(details);
                                NodeBuilder::new("user")
                                    .attr("jid", jid)
                                    .children([NodeBuilder::new("devices")
                                        .children([
                                            NodeBuilder::new("device-list")
                                                .children([0, companion].map(|id| {
                                                    NodeBuilder::new("device")
                                                        .attr("id", id.to_string())
                                                        .attr("key-index", id.to_string())
                                                        .build()
                                                }))
                                                .build(),
                                            NodeBuilder::new("key-index-list")
                                                .attr("ts", "1000")
                                                .bytes(waproto::codec::adv_signed_key_index_list_to_vec(&signed))
                                                .build(),
                                        ])
                                        .build()])
                                    .build()
                            },
                        ))
                        .build()])
                    .build()])
                .build();
            crate::test_utils::answer_iq(&client, &id, &response).await;
        };
        let (code, ()) = tokio::join!(request, server);
        let code = code.expect("complete authoritative refresh must produce a security code");
        assert_eq!(code.len(), 60);
        assert!(code.bytes().all(|byte| byte.is_ascii_digit()));
        let (own, peer) = match version {
            SecurityCodeVersion::V3 => (&own_pn, &peer_pn),
            SecurityCodeVersion::V4 => (&own_lid, &peer_lid),
        };
        assert_eq!(
            code,
            numeric_security_code(version, own, &own_keys, peer, &peer_keys).unwrap()
        );
        for user in [&own_lid, &peer_lid] {
            assert_eq!(
                client.get_devices_from_registry(user).await.unwrap().len(),
                2
            );
        }
        assert_eq!(
            transport.sent().len(),
            1,
            "seeded sessions must not need an encrypt IQ"
        );
    }

    #[tokio::test]
    async fn security_code_v3_succeeds_after_complete_refresh() {
        security_code_success(SecurityCodeVersion::V3).await;
    }

    #[tokio::test]
    async fn security_code_v4_succeeds_after_complete_refresh() {
        security_code_success(SecurityCodeVersion::V4).await;
    }

    fn peer_prekey_bundle(registration_id: u32, device_id: u32) -> PreKeyBundle {
        use wacore::libsignal::protocol::IdentityKeyPair;

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let identity = IdentityKeyPair::generate(&mut rng);
        peer_prekey_bundle_with_identity(registration_id, device_id, &identity)
    }

    fn peer_prekey_bundle_with_identity(
        registration_id: u32,
        device_id: u32,
        identity: &wacore::libsignal::protocol::IdentityKeyPair,
    ) -> PreKeyBundle {
        use wacore::libsignal::protocol::KeyPair;

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let signed_prekey = KeyPair::generate(&mut rng);
        let prekey = KeyPair::generate(&mut rng);
        let signature = identity
            .private_key()
            .calculate_signature(&signed_prekey.public_key.serialize(), &mut rng)
            .expect("signed prekey signature");
        PreKeyBundle::new(
            registration_id,
            device_id.into(),
            Some((7u32.into(), prekey.public_key)),
            9u32.into(),
            signed_prekey.public_key,
            signature,
            *identity.identity_key(),
        )
        .expect("prekey bundle")
    }

    async fn seed_legacy_pn_session_with_mapping(
        client: &Arc<Client>,
        pn: &Jid,
        lid: &Jid,
        registration_id: u32,
    ) {
        client
            .signal()
            .install_prekey_bundle(
                pn,
                &peer_prekey_bundle(registration_id, u32::from(pn.device)),
            )
            .await
            .expect("install legacy PN session");
        client
            .lid_pn_cache
            .warm_up([crate::lid_pn_cache::LidPnEntry::new(
                lid.user.to_string(),
                pn.user.to_string(),
                LearningSource::Other,
            )])
            .await;
    }

    #[tokio::test]
    async fn supplied_prekey_bundle_exposes_session_info() {
        let (client, _) = memory_client().await;
        let peer = Jid::pn_device("15550002000", 2);
        let bundle = peer_prekey_bundle(4242, u32::from(peer.device));

        client
            .signal()
            .install_prekey_bundle(&peer, &bundle)
            .await
            .expect("install bundle");

        assert!(client.signal().validate_session(&peer).await.unwrap());
        let info = client
            .signal()
            .session_info(&peer)
            .await
            .unwrap()
            .expect("open session info");
        assert_eq!(info.registration_id, 4242);
        assert!(!info.base_key.is_empty());
    }

    #[tokio::test]
    async fn supplied_prekey_bundle_uses_known_lid_namespace() {
        let (client, backend) = memory_client().await;
        let pn = Jid::pn_device("15550002002", 2);
        let lid = Jid::lid_device("100000000000002", 2);
        client
            .add_lid_pn_mapping(&lid.user, &pn.user, LearningSource::PeerPnMessage)
            .await
            .unwrap();

        client
            .signal()
            .install_prekey_bundle(&pn, &peer_prekey_bundle(4244, u32::from(pn.device)))
            .await
            .expect("install mapped bundle");

        assert!(client.signal().validate_session(&pn).await.unwrap());
        assert!(
            backend
                .get_session(pn.to_protocol_address().as_str())
                .await
                .unwrap()
                .is_none(),
            "the obsolete phone-number slot must stay empty"
        );
        assert!(
            backend
                .get_session(lid.to_protocol_address().as_str())
                .await
                .unwrap()
                .is_some(),
            "the installed session must be durable in the resolved namespace"
        );
    }

    #[tokio::test]
    async fn facade_lookup_migrates_a_legacy_pn_session_on_lid_miss() {
        let (client, backend) = memory_client().await;
        let pn = Jid::pn_device("15550002003", 3);
        let lid = Jid::lid_device("100000000000003", 3);
        seed_legacy_pn_session_with_mapping(&client, &pn, &lid, 4245).await;

        assert!(
            backend
                .get_session(lid.to_protocol_address().as_str())
                .await
                .unwrap()
                .is_none(),
            "the fixture must begin with state only in the PN namespace"
        );
        assert!(client.signal().validate_session(&pn).await.unwrap());
        assert_eq!(
            client
                .signal()
                .session_info(&pn)
                .await
                .unwrap()
                .expect("migrated session info")
                .registration_id,
            4245
        );
        assert!(
            backend
                .get_session(pn.to_protocol_address().as_str())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            backend
                .get_session(lid.to_protocol_address().as_str())
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn facade_encrypt_retries_after_migrating_a_legacy_pn_session() {
        let (client, backend) = memory_client().await;
        let pn = Jid::pn_device("15550002004", 4);
        let lid = Jid::lid_device("100000000000004", 4);
        seed_legacy_pn_session_with_mapping(&client, &pn, &lid, 4246).await;

        let (_, ciphertext) = client
            .signal()
            .encrypt_message(&pn, b"legacy namespace")
            .await
            .expect("encrypt after lazy migration");
        assert!(!ciphertext.is_empty());
        assert!(
            backend
                .get_session(pn.to_protocol_address().as_str())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            backend
                .get_session(lid.to_protocol_address().as_str())
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn delete_sessions_removes_legacy_resolved_and_scoped_state() {
        let (client, backend) = memory_client().await;
        let pn = Jid::pn_device("15550002005", 5);
        let lid = Jid::lid_device("100000000000005", 5);
        seed_legacy_pn_session_with_mapping(&client, &pn, &lid, 4247).await;
        let pn_address = pn.to_protocol_address();
        let lid_address = lid.to_protocol_address();
        let pq_address = pq_session_address(&lid_address).unwrap();
        let session = backend
            .get_session(pn_address.as_str())
            .await
            .unwrap()
            .unwrap();
        let identity = backend
            .load_identity(pn_address.as_str())
            .await
            .unwrap()
            .unwrap();
        let addresses = [pn_address, lid_address, pq_address];
        for address in &addresses[1..] {
            backend
                .put_session(address.as_str(), &session)
                .await
                .unwrap();
            backend
                .put_identity(address.as_str(), identity)
                .await
                .unwrap();
        }

        client
            .signal()
            .delete_sessions(std::slice::from_ref(&pn))
            .await
            .expect("delete both known namespaces");

        for address in &addresses {
            assert!(
                backend
                    .get_session(address.as_str())
                    .await
                    .unwrap()
                    .is_none(),
                "session remained at {address:?}"
            );
            assert!(
                backend
                    .load_identity(address.as_str())
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        assert!(!client.signal().validate_session(&pn).await.unwrap());
    }

    #[tokio::test]
    async fn session_info_waits_for_pairwise_mutations() {
        let (client, _) = memory_client().await;
        let peer = Jid::pn_device("15550002001", 2);
        let bundle = peer_prekey_bundle(4243, u32::from(peer.device));

        client
            .signal()
            .install_prekey_bundle(&peer, &bundle)
            .await
            .expect("install bundle");

        let address = peer.to_protocol_address();
        let session_mutex = client.session_lock_for(address.as_str()).await;
        let session_guard = session_mutex.lock().await;
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(100),
                client.signal().session_info(&peer),
            )
            .await
            .is_err(),
            "inspection must not observe a session while a pairwise mutation owns it"
        );

        drop(session_guard);
        assert!(client.signal().session_info(&peer).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn session_migration_reports_moves_for_both_user_namespaces() {
        for (from_server, to_server) in [
            (Server::Pn, Server::Lid),
            (Server::Hosted, Server::HostedLid),
        ] {
            let (client, _) = memory_client().await;
            let from = Jid::new("15550003000", from_server).with_device(3);
            let to = Jid::new("100000000000003", to_server).with_device(3);
            let bundle = peer_prekey_bundle(4343, 3);
            client
                .signal()
                .install_prekey_bundle(&from, &bundle)
                .await
                .expect("install source session");

            let outcome = client
                .signal()
                .migrate_sessions(&from, &to)
                .await
                .expect("migrate session");
            assert_eq!(outcome.migrated, 1);
            assert_eq!(outcome.skipped, 0);
            assert_eq!(outcome.total, 1);
            assert_eq!(outcome.migrated_identities, 1);
            assert_eq!(outcome.discarded_identities, 0);
            assert_eq!(outcome.skipped_identities, 0);
            assert!(outcome.has_state_changes());
            assert!(client.signal().session_info(&from).await.unwrap().is_none());
            assert!(client.signal().session_info(&to).await.unwrap().is_some());
        }
    }

    #[tokio::test]
    async fn session_migration_rejects_mismatched_namespaces() {
        let (client, _) = memory_client().await;
        for (from, to) in [
            (
                Jid::new("15550003000", Server::Pn),
                Jid::new("100000000000003", Server::HostedLid),
            ),
            (
                Jid::new("15550003000", Server::Hosted),
                Jid::new("100000000000003", Server::Lid),
            ),
        ] {
            assert!(
                matches!(
                    client.signal().migrate_sessions(&from, &to).await,
                    Err(SignalError::InvalidInput(_))
                ),
                "mismatched namespace pair {from} -> {to} must be rejected"
            );
        }
    }

    #[tokio::test]
    async fn session_migration_retries_pending_durability_after_flush_failure() {
        let (client, backend) = memory_client().await;
        let from = Jid::new("15550003001", Server::Pn);
        let to = Jid::new("100000000000004", Server::Lid);
        let from_device = from.with_device(4);
        let to_device = to.with_device(4);
        client
            .signal()
            .install_prekey_bundle(&from_device, &peer_prekey_bundle(4344, 4))
            .await
            .expect("install source session");

        backend.set_fail_session_writes(true);
        assert!(
            client.signal().migrate_sessions(&from, &to).await.is_err(),
            "the injected durability failure must reach the caller"
        );
        assert!(
            client
                .signal_cache
                .has_pending_pairwise_writes_for_user(&from.user)
                .await
        );

        backend.set_fail_session_writes(false);
        let attempts_before_retry = backend.session_batch_write_count();
        let retry = client
            .signal()
            .migrate_sessions(&from, &to)
            .await
            .expect("retry pending migration flush");

        assert!(
            !retry.has_state_changes(),
            "the cache already reflects the move"
        );
        assert!(backend.session_batch_write_count() > attempts_before_retry);
        assert!(
            backend
                .get_session(from_device.to_protocol_address().as_str())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            backend
                .get_session(to_device.to_protocol_address().as_str())
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            !client
                .signal_cache
                .has_pending_pairwise_writes_for_user(&from.user)
                .await
        );
    }

    #[tokio::test]
    async fn sender_key_distribution_roundtrip_uses_shared_store() {
        let (sender, sender_backend) = memory_client().await;
        let (receiver, _) = memory_client().await;
        let group = Jid::new("120363000000000001", Server::Group);
        let author = Jid::new("15550001000", Server::Pn);

        assert!(
            !sender
                .signal()
                .has_sender_key(&group, &author)
                .await
                .unwrap()
        );

        let distribution = sender
            .signal()
            .sender_key_distribution(&group, &author)
            .await
            .expect("create distribution");
        assert!(!distribution.is_empty());
        assert!(
            sender
                .signal()
                .has_sender_key(&group, &author)
                .await
                .unwrap()
        );

        receiver
            .signal()
            .process_sender_key_distribution(&group, &author, &distribution)
            .await
            .expect("process distribution");

        let (_, ciphertext) = sender
            .signal()
            .encrypt_group_message(&group, b"sender-key payload")
            .await
            .expect("group encrypt");
        let plaintext = receiver
            .signal()
            .decrypt_group_message(&group, &author, &ciphertext)
            .await
            .expect("group decrypt");
        assert_eq!(plaintext, b"sender-key payload");

        let sender_key_name = make_sender_key_name(&group, &author.to_protocol_address());
        let chain_lock = sender.signal_cache.sender_key_lock(&sender_key_name).await;
        let chain_guard = chain_lock.lock().await;
        let signal = sender.signal();
        let mut deletion = Box::pin(signal.delete_sender_key(&group, &author));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut deletion)
                .await
                .is_err(),
            "deletion must wait for an in-flight chain mutation"
        );
        drop(chain_guard);
        tokio::time::timeout(std::time::Duration::from_secs(5), deletion)
            .await
            .expect("delete must finish after the chain unlocks")
            .expect("delete sender key");
        assert!(
            !sender
                .signal()
                .has_sender_key(&group, &author)
                .await
                .unwrap()
        );
        assert!(
            sender_backend
                .get_sender_key(sender_key_name.cache_key())
                .await
                .unwrap()
                .is_none(),
            "delete must be durable before returning"
        );
    }

    #[tokio::test]
    async fn group_encrypt_flushes_only_at_sender_key_lease_boundaries() {
        use wacore::libsignal::protocol::consts::SENDER_CHAIN_RESERVATION_BATCH;

        let (client, backend) = memory_client().await;
        let group = Jid::new("120363000000000000", Server::Group);

        let (skdm, _) = client
            .signal()
            .encrypt_group_message(&group, b"first")
            .await
            .expect("first group encrypt");
        assert!(skdm.is_some(), "the first encrypt must create an SKDM");
        assert_eq!(backend.sender_key_batch_write_count(), 1);

        client
            .signal_flush_test_block
            .store(true, Ordering::Release);
        for _ in 1..SENDER_CHAIN_RESERVATION_BATCH {
            let (skdm, _) = client
                .signal()
                .encrypt_group_message(&group, b"warm")
                .await
                .expect("lease-covered group encrypt");
            assert!(skdm.is_none(), "a warm chain must reuse its SKDM");
        }
        assert_eq!(
            backend.sender_key_batch_write_count(),
            1,
            "lease-covered iterations must not flush synchronously"
        );

        client
            .signal()
            .encrypt_group_message(&group, b"boundary")
            .await
            .expect("boundary group encrypt");
        assert_eq!(
            backend.sender_key_batch_write_count(),
            2,
            "raising the next lease must flush before returning ciphertext"
        );
        client
            .signal_flush_test_block
            .store(false, Ordering::Release);
    }

    #[tokio::test]
    async fn group_encrypt_retry_preserves_distribution_after_flush_failure() {
        let (sender, backend) = memory_client().await;
        let (receiver, _) = memory_client().await;
        let group = Jid::new("120363000000000002", Server::Group);
        let author = Jid::new("15550001000", Server::Pn);

        backend.set_fail_sender_key_writes(true);
        assert!(
            sender
                .signal()
                .encrypt_group_message(&group, b"failed attempt")
                .await
                .is_err(),
            "the injected durability failure must reach the caller"
        );

        backend.set_fail_sender_key_writes(false);
        let (distribution, ciphertext) = sender
            .signal()
            .encrypt_group_message(&group, b"retry payload")
            .await
            .expect("retry group encryption");
        let distribution = distribution.expect("retry must retain the pending distribution");
        receiver
            .signal()
            .process_sender_key_distribution(&group, &author, &distribution)
            .await
            .expect("process retained distribution");
        assert_eq!(
            receiver
                .signal()
                .decrypt_group_message(&group, &author, &ciphertext)
                .await
                .expect("decrypt retry ciphertext"),
            b"retry payload"
        );

        let (distribution, _) = sender
            .signal()
            .encrypt_group_message(&group, b"warm payload")
            .await
            .expect("warm group encryption");
        assert!(
            distribution.is_none(),
            "the retained distribution must clear after a successful retry"
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn participant_fanout_reuses_durable_session_leases() {
        let (client, backend) = memory_client().await;
        let recipient = Jid::new("15550002000", Server::Pn);
        client
            .update_device_list(DeviceListRecord {
                user: recipient.user.as_str().into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(1, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .expect("device registry");

        let devices = [recipient.with_device(0), recipient.with_device(1)];
        for device in &devices {
            seed_peer_session(&client, device).await;
            client
                .signal()
                .encrypt_message(device, b"warm lease")
                .await
                .expect("lease warmup");
        }
        let writes_before = backend.session_batch_write_count();

        client
            .signal_flush_test_block
            .store(true, Ordering::Release);
        let message = {
            let mut proto_ = waproto::whatsapp::Message::default();
            proto_.conversation = Some("fanout".into());
            proto_
        };
        let (nodes, _) = client
            .signal()
            .create_participant_nodes(std::slice::from_ref(&recipient), &message)
            .await
            .expect("participant fanout");
        assert_eq!(nodes.len(), devices.len());
        assert_eq!(
            backend.session_batch_write_count(),
            writes_before,
            "a warm fanout must not flush durable leases synchronously"
        );
        client
            .signal_flush_test_block
            .store(false, Ordering::Release);
    }

    /// Holds down the unframed encoding described on
    /// [`decode_sender_key_distribution`], which nothing covered before.
    #[tokio::test]
    async fn unframed_sender_key_distribution_is_still_accepted() {
        use wacore::libsignal::protocol::KeyPair;

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let signing = KeyPair::generate(&mut rng);

        // Hand-encoded, because this shape has no constructor: id, iteration,
        // chain_key, then the signing key with no type prefix.
        let mut unframed = vec![0x08, 7, 0x10, 0];
        unframed.extend_from_slice(&[0x1A, 32]);
        unframed.extend_from_slice(&[0x11; 32]);
        unframed.extend_from_slice(&[0x22, 32]);
        unframed.extend_from_slice(signing.public_key.public_key_bytes());

        assert!(
            matches!(
                SenderKeyDistributionMessage::try_from(&unframed[..]),
                Err(SignalProtocolError::LegacyCiphertextVersion(0))
            ),
            "the primary reads the leading protobuf tag as a version, which is \
             how this shape reaches the fallback at all"
        );

        let decoded = decode_sender_key_distribution(&unframed)
            .expect("the unframed encoding must keep decoding");
        assert_eq!(decoded.chain_id(), 7);
        assert_eq!(decoded.chain_key(), &[0x11u8; 32]);
        assert_eq!(decoded.signing_key(), &signing.public_key);
    }

    /// The shortest byte string either accepted encoding can produce: the
    /// unframed one, with both varint fields at their one-byte minimum. It is
    /// what makes `MIN_SENDER_KEY_DISTRIBUTION_LEN` a floor rather than a
    /// guess, so the guard can never reject a distribution the fallback would
    /// otherwise have accepted.
    fn shortest_unframed_distribution() -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&[0x08, 0x00]); // id = 0
        bytes.extend_from_slice(&[0x10, 0x00]); // iteration = 0
        bytes.extend_from_slice(&[0x1a, 0x20]); // chain_key, 32 bytes
        bytes.extend_from_slice(&[7u8; 32]);
        bytes.extend_from_slice(&[0x22, 0x20]); // signing_key, bare 32 bytes
        bytes.extend_from_slice(&[9u8; 32]);
        bytes
    }

    #[tokio::test]
    async fn shortest_accepted_distribution_sits_exactly_on_the_minimum() {
        let bytes = shortest_unframed_distribution();
        assert_eq!(bytes.len(), MIN_SENDER_KEY_DISTRIBUTION_LEN);

        let decoded = decode_sender_key_distribution(&bytes).expect("shortest unframed encoding");
        assert_eq!(decoded.chain_id(), 0);
        assert_eq!(decoded.iteration(), 0);
        assert_eq!(decoded.chain_key(), &[7u8; 32]);
    }

    #[tokio::test]
    async fn undersized_distribution_names_the_minimum_instead_of_two_parser_errors() {
        // 64 bytes is what a live peer sends: below the floor, and below it by
        // enough that no framing recovers it. The message has to say that, or
        // the two decoders' incidental protobuf errors read as a parser bug.
        let error = decode_sender_key_distribution(&[0xab; 64])
            .expect_err("64 bytes cannot hold a distribution");
        let text = error.to_string();
        assert!(text.contains("64"), "{text}");
        assert!(
            text.contains(&MIN_SENDER_KEY_DISTRIBUTION_LEN.to_string()),
            "{text}"
        );
        assert!(!text.contains("wire type"), "{text}");
    }

    /// The framed encoding keeps working through the primary, unchanged.
    #[tokio::test]
    async fn framed_sender_key_distribution_decodes_through_the_primary() {
        use wacore::libsignal::protocol::KeyPair;

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let signing = KeyPair::generate(&mut rng);
        let framed = SenderKeyDistributionMessage::new(
            SENDERKEY_MESSAGE_CURRENT_VERSION,
            7,
            0,
            [0x11; 32],
            signing.public_key,
        )
        .expect("distribution")
        .into_serialized();

        assert!(
            SenderKeyDistributionMessage::try_from(&framed[..]).is_ok(),
            "the framed shape must decode through the primary, not by falling back"
        );
        let decoded = decode_sender_key_distribution(&framed).expect("framed distribution");
        assert_eq!(decoded.chain_id(), 7);
        assert_eq!(decoded.signing_key(), &signing.public_key);
    }
}
