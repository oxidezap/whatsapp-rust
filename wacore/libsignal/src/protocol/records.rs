// SPDX-License-Identifier: MIT
use super::error::Result;
use super::*;
use crate::curve::montgomery::PreKeyBaseKey;
use crate::engine::{self, CryptoProvider};
use std::sync::Arc;
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, Zeroizing};
pub(crate) fn raw_pair(pair: &KeyPair) -> engine::KeyPair {
    engine::KeyPair {
        public: *pair.public_key.public_key_bytes(),
        private: *pair.private_key.serialize(),
    }
}
pub(crate) fn identity_pair(pair: &IdentityKeyPair) -> engine::KeyPair {
    engine::KeyPair {
        public: *pair.identity_key().public_key().public_key_bytes(),
        private: *pair.private_key().serialize(),
    }
}
pub(crate) fn public(raw: &[u8; 32]) -> Result<PublicKey> {
    Ok(PublicKey::from_djb_public_key_bytes(raw)?)
}
#[derive(Clone)]
pub struct RootKey([u8; 32]);
impl Zeroize for RootKey {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}
impl Drop for RootKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}
impl RootKey {
    pub fn new(key: [u8; 32]) -> Self {
        Self(key)
    }
    pub fn key(&self) -> &[u8; 32] {
        &self.0
    }
}
#[derive(Clone)]
pub struct ChainKey {
    key: [u8; 32],
    index: u32,
}
impl Zeroize for ChainKey {
    fn zeroize(&mut self) {
        self.key.zeroize();
    }
}
impl Drop for ChainKey {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}
impl ChainKey {
    pub fn new(key: [u8; 32], index: u32) -> Self {
        Self { key, index }
    }
    pub fn key(&self) -> &[u8; 32] {
        &self.key
    }
    pub fn index(&self) -> u32 {
        self.index
    }
    pub fn next_chain_key(&self) -> Result<Self> {
        let index = self
            .index
            .checked_add(1)
            .ok_or(engine::Error::CounterExhausted)?;
        Ok(Self {
            key: engine::RustCrypto.hmac_sha256_array(&self.key, &[2]),
            index,
        })
    }
    pub fn message_keys(&self) -> MessageKeyGenerator {
        MessageKeyGenerator {
            seed: engine::RustCrypto.hmac_sha256_array(&self.key, &[1]),
            counter: self.index,
        }
    }
}

pub struct MessageKeyGenerator {
    seed: [u8; 32],
    counter: u32,
}
impl Drop for MessageKeyGenerator {
    fn drop(&mut self) {
        self.seed.zeroize();
    }
}
impl MessageKeyGenerator {
    pub fn generate_keys(&self) -> MessageKeys {
        let mut expanded = Zeroizing::new([0; 80]);
        engine::RustCrypto
            .hkdf_sha256_zero_salt(&self.seed, b"WhisperMessageKeys", expanded.as_mut())
            .expect("80 bytes are within the SHA-256 HKDF output limit");
        let mut cipher_key = [0; 32];
        let mut mac_key = [0; 32];
        let mut iv = [0; 16];
        cipher_key.copy_from_slice(&expanded[..32]);
        mac_key.copy_from_slice(&expanded[32..64]);
        iv.copy_from_slice(&expanded[64..]);
        MessageKeys {
            cipher_key,
            mac_key,
            iv,
            counter: self.counter,
        }
    }
}
pub struct MessageKeys {
    cipher_key: [u8; 32],
    mac_key: [u8; 32],
    iv: [u8; 16],
    counter: u32,
}
impl Drop for MessageKeys {
    fn drop(&mut self) {
        self.cipher_key.zeroize();
        self.mac_key.zeroize();
        self.iv.zeroize();
    }
}
impl MessageKeys {
    pub fn cipher_key(&self) -> &[u8; 32] {
        &self.cipher_key
    }
    pub fn mac_key(&self) -> &[u8; 32] {
        &self.mac_key
    }
    pub fn iv(&self) -> &[u8; 16] {
        &self.iv
    }
    pub fn counter(&self) -> u32 {
        self.counter
    }
}
#[derive(Clone)]
pub struct SessionState {
    pub(crate) inner: engine::SessionState,
}
impl SessionState {
    pub fn new(
        version: u32,
        local: &IdentityKey,
        remote: &IdentityKey,
        root: &RootKey,
        base: &PublicKey,
    ) -> Self {
        Self {
            inner: engine::SessionState {
                metadata: Arc::new(engine::SessionMetadata {
                    version,
                    local_identity: *local.public_key().public_key_bytes(),
                    remote_identity: *remote.public_key().public_key_bytes(),
                    root: root.0,
                    previous_counter: 0,
                    local_registration: 0,
                    remote_registration: 0,
                    needs_refresh: false,
                    alice_base_key: Some(*base.public_key_bytes()),
                    alice_base_key_tagged: true,
                    pending_key_exchange: None,
                }),
                sender: None,
                receivers: Vec::new(),
                pending_pre_key: None,
            },
        }
    }
    /// Public ratchet keys and available chain positions for session diagnostics.
    pub fn all_receiver_chain_logging_info(&self) -> Vec<(Vec<u8>, Option<u32>)> {
        self.inner
            .receivers
            .iter()
            .map(|chain| {
                (
                    engine::wire::tagged_key(&chain.ratchet).to_vec(),
                    Some(chain.index),
                )
            })
            .collect()
    }
    pub fn session_version(&self) -> Result<u32> {
        Ok(self.inner.version)
    }
    pub fn local_identity_key(&self) -> Result<IdentityKey> {
        Ok(IdentityKey::new(public(&self.inner.local_identity)?))
    }
    pub fn remote_identity_key(&self) -> Result<Option<IdentityKey>> {
        Ok(Some(IdentityKey::new(public(&self.inner.remote_identity)?)))
    }
    pub fn set_sender_chain(&mut self, key: &KeyPair, chain: &ChainKey) {
        let mut sender = engine::Chain::new(
            *key.public_key.public_key_bytes(),
            Some(*key.private_key.serialize()),
            chain.key,
        );
        sender.index = chain.index;
        self.inner.sender = Some(sender);
    }
    pub fn get_sender_chain_key(&self) -> Result<ChainKey> {
        let chain =
            self.inner.sender.as_ref().ok_or_else(|| {
                SignalProtocolError::InvalidSessionStructure("sender absent".into())
            })?;
        Ok(ChainKey::new(chain.key, chain.index))
    }
    pub fn set_sender_chain_key(&mut self, key: &ChainKey) -> Result<()> {
        let chain =
            self.inner.sender.as_mut().ok_or_else(|| {
                SignalProtocolError::InvalidSessionStructure("sender absent".into())
            })?;
        chain.key = key.key;
        chain.index = key.index;
        chain.exhausted = false;
        Ok(())
    }
    pub fn sender_ratchet_key(&self) -> Result<PublicKey> {
        public(
            &self
                .inner
                .sender
                .as_ref()
                .ok_or_else(|| {
                    SignalProtocolError::InvalidSessionStructure("sender absent".into())
                })?
                .ratchet,
        )
    }
    pub fn sender_ratchet_key_for_logging(&self) -> Result<String> {
        Ok(hex::encode(self.sender_ratchet_key()?.serialize()))
    }
    pub fn get_root_key(&self) -> Result<RootKey> {
        Ok(RootKey::new(self.inner.root))
    }
    pub fn set_root_key(&mut self, key: &RootKey) {
        self.inner.root = key.0;
    }
    pub fn local_registration_id(&self) -> Result<u32> {
        Ok(self.inner.local_registration)
    }
    pub fn remote_registration_id(&self) -> Result<u32> {
        Ok(self.inner.remote_registration)
    }
    pub fn set_local_registration_id(&mut self, id: u32) {
        self.inner.local_registration = id;
    }
    pub fn set_remote_registration_id(&mut self, id: u32) {
        self.inner.remote_registration = id;
    }
    pub fn alice_base_key(&self) -> Result<&[u8]> {
        self.inner
            .alice_base_key
            .as_ref()
            .map(|key| key.as_slice())
            .ok_or_else(|| SignalProtocolError::InvalidSessionStructure("base key absent".into()))
    }
    pub fn unacknowledged_pre_key_message_items(
        &self,
    ) -> Result<Option<UnacknowledgedPreKeyMessageItems>> {
        self.inner
            .pending_pre_key
            .as_ref()
            .map(|p| {
                Ok(UnacknowledgedPreKeyMessageItems {
                    pre_key_id: p.pre_key_id.map(Into::into),
                    signed_pre_key_id: (p.signed_pre_key_id.ok_or_else(|| {
                        SignalProtocolError::InvalidState(
                            "pending prekey",
                            "signed prekey id absent".into(),
                        )
                    })? as u32)
                        .into(),
                    base_key: public(&p.base_key)?,
                })
            })
            .transpose()
    }
    pub fn set_unacknowledged_pre_key_message(
        &mut self,
        pre_key_id: Option<PreKeyId>,
        signed_pre_key_id: SignedPreKeyId,
        base: &PublicKey,
    ) {
        self.inner.pending_pre_key = Some(Arc::new(engine::PendingPreKey {
            pre_key_id: pre_key_id.map(Into::into),
            signed_pre_key_id: Some(signed_pre_key_id.0 as i32),
            base_key: *base.public_key_bytes(),
            kyber_pre_key_id: None,
            kyber_ciphertext: None,
        }));
    }
    pub fn clear_unacknowledged_pre_key_message(&mut self) {
        self.inner.pending_pre_key = None;
    }
    pub fn has_sender_chain(&self) -> bool {
        self.inner.sender.is_some()
    }
}
#[derive(Clone, Debug)]
pub struct UnacknowledgedPreKeyMessageItems {
    pub pre_key_id: Option<PreKeyId>,
    pub signed_pre_key_id: SignedPreKeyId,
    pub base_key: PublicKey,
}
#[derive(Clone, Default)]
pub(crate) struct RecordMetadata {
    pub previous: engine::ArchivedSessions,
    pub reservation: engine::Reservation,
}
#[derive(Clone, Default)]
pub struct SessionRecord {
    pub(crate) inner: RecordMetadata,
    pub(crate) current: Option<SessionState>,
    pending_reservation: bool,
}
pub(crate) enum SessionMatch {
    Current,
    Archived {
        index: usize,
        state: engine::SessionState,
    },
}
// Provider callbacks can unwind. Return moved state before the outer checkout
// hands the record back to its store, without cloning caches on the hot path.
struct SessionOperation<'a> {
    target: &'a mut SessionRecord,
    record: engine::SessionRecord,
    previous_sender: Option<[u8; 32]>,
    previous_root: Option<Zeroizing<[u8; 32]>>,
}
impl<'a> SessionOperation<'a> {
    // Ownership transfer and durability checks do not depend on the operation's
    // closure or result type. Share them across the specialized crypto paths.
    #[inline(never)]
    fn new(target: &'a mut SessionRecord) -> Self {
        let previous_sender = target
            .current
            .as_ref()
            .and_then(|state| state.inner.sender.as_ref())
            .map(|chain| chain.ratchet);
        let previous_root = target
            .current
            .as_ref()
            .map(|state| Zeroizing::new(state.inner.root));
        let record = engine::SessionRecord {
            current: target.current.take().map(|s| s.inner),
            previous: core::mem::take(&mut target.inner.previous),
            reservation: core::mem::take(&mut target.inner.reservation),
        };
        Self {
            target,
            record,
            previous_sender,
            previous_root,
        }
    }
    #[inline(never)]
    fn complete(&mut self, success: bool) {
        let selected_sender = self
            .record
            .current
            .as_ref()
            .and_then(|state| state.sender.as_ref())
            .map(|chain| chain.ratchet);
        let root_changed = match (self.previous_root.as_deref(), self.record.current.as_ref()) {
            (Some(previous), Some(current)) => !bool::from(previous.ct_eq(&current.root)),
            (None, None) => false,
            _ => true,
        };
        if success
            && (self.previous_sender != selected_sender || root_changed)
            && self.record.reservation.requires_durable_commit()
        {
            self.target.pending_reservation = true;
        }
    }
}
impl Drop for SessionOperation<'_> {
    #[inline(never)]
    fn drop(&mut self) {
        self.target.current = self
            .record
            .current
            .take()
            .map(|inner| SessionState { inner });
        self.target.inner.previous = core::mem::take(&mut self.record.previous);
        self.target.inner.reservation = core::mem::take(&mut self.record.reservation);
    }
}
impl core::fmt::Debug for SessionRecord {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SessionRecord")
            .field("has_current", &self.current.is_some())
            .field("archived", &self.inner.previous.len())
            .finish()
    }
}
impl SessionRecord {
    pub fn new_fresh() -> Self {
        Self::default()
    }
    pub fn new(state: SessionState) -> Self {
        Self {
            current: Some(state),
            ..Self::default()
        }
    }
    pub(crate) fn from_engine(mut inner: engine::SessionRecord) -> Self {
        let current = inner.current.take().map(|inner| SessionState { inner });
        Self {
            inner: RecordMetadata {
                previous: core::mem::take(&mut inner.previous),
                reservation: core::mem::take(&mut inner.reservation),
            },
            current,
            pending_reservation: false,
        }
    }
    pub(crate) fn operate<T>(
        &mut self,
        f: impl FnOnce(&mut engine::SessionRecord) -> engine::Result<T>,
    ) -> engine::Result<T> {
        // Move ownership through the engine without cloning active caches or
        // retaining a second inline Option<SessionState> in every stored record.
        let mut operation = SessionOperation::new(self);
        let result = f(&mut operation.record);
        operation.complete(result.is_ok());
        result
    }
    pub(crate) fn commit_current_receive(&mut self, update: engine::pairwise::ReceiveUpdate) {
        let state = self
            .current
            .as_mut()
            .expect("current session selected for receive");
        self.pending_reservation |= update.commit(&mut state.inner, &mut self.inner.reservation);
    }
    pub fn alice_base_key(&self) -> Result<Vec<u8>> {
        let state = self.current.as_ref().ok_or_else(|| {
            SignalProtocolError::InvalidSessionStructure("current state absent".into())
        })?;
        let key = state.inner.alice_base_key.as_ref().ok_or_else(|| {
            SignalProtocolError::InvalidSessionStructure("base key absent".into())
        })?;
        Ok(if state.inner.alice_base_key_tagged {
            engine::wire::tagged_key(key).to_vec()
        } else {
            key.to_vec()
        })
    }
    pub fn remote_registration_id(&self) -> Result<u32> {
        self.current
            .as_ref()
            .map(|s| s.inner.remote_registration)
            .ok_or_else(|| {
                SignalProtocolError::InvalidSessionStructure("current state absent".into())
            })
    }
    pub fn local_registration_id(&self) -> Result<u32> {
        self.current
            .as_ref()
            .map(|s| s.inner.local_registration)
            .ok_or_else(|| {
                SignalProtocolError::InvalidSessionStructure("current state absent".into())
            })
    }
    pub fn session_state(&self) -> Option<&SessionState> {
        self.current.as_ref()
    }
    pub fn session_state_mut(&mut self) -> Option<&mut SessionState> {
        self.current.as_mut()
    }
    pub fn previous_session_count(&self) -> usize {
        self.inner.previous.len()
    }
    pub fn previous_session_states(&self) -> impl Iterator<Item = Result<SessionState>> + '_ {
        self.inner.previous.iter().map(|archive| {
            archive
                .decode()
                .map(|inner| SessionState { inner })
                .map_err(Into::into)
        })
    }
    pub fn rebase_lease_after_sender_chain_reset(&mut self) {
        self.inner.reservation.rebase();
        self.pending_reservation |= self.inner.reservation.requires_durable_commit();
    }
    pub fn set_session_state(&mut self, state: SessionState) {
        self.current = Some(state);
        let waived = self.inner.reservation.is_waived();
        self.inner.reservation = engine::Reservation::default();
        if waived {
            self.inner.reservation.waive();
        }
        self.pending_reservation = false;
    }
    pub fn archive_current_state(&mut self) -> Result<()> {
        // The record-level ceiling belongs to this sending chain. Embed its
        // consumed position before the ceiling is reset for another session.
        self.materialize_sender_reservation();
        if let Some(state) = self.current.as_ref() {
            let mut bytes = Vec::new();
            put_bytes(
                &mut bytes,
                2,
                &engine::codec::encode_session_state(&state.inner),
            );
            let mut archive = engine::codec::decode_session_record(&engine::RustCrypto, &bytes)?;
            self.inner.previous.push_latest(archive.previous.remove(0));
            self.current = None;
        }
        let waived = self.inner.reservation.is_waived();
        self.inner.reservation = engine::Reservation::default();
        if waived {
            self.inner.reservation.waive();
        }
        Ok(())
    }
    pub fn deserialize(bytes: &[u8]) -> Result<Self> {
        Ok(Self::from_engine(engine::codec::decode_session_record(
            &engine::RustCrypto,
            bytes,
        )?))
    }
    pub fn deserialize_for_store(bytes: &[u8], incarnation: &[u8; 16]) -> Result<Self> {
        Ok(Self::from_engine(
            engine::codec::decode_session_record_live(&engine::RustCrypto, bytes, incarnation)?,
        ))
    }
    fn encode_with_token(&self, token: Option<&[u8; 16]>) -> Vec<u8> {
        engine::codec::encode_session_record_parts(
            self.current.as_ref().map(|s| &s.inner),
            &self.inner.previous,
            &self.inner.reservation,
            token,
        )
    }
    pub fn serialize(&self) -> Result<Vec<u8>> {
        Ok(self.encode_with_token(None))
    }
    /// Replace the buffer with this record while retaining its allocation.
    pub fn serialize_into(&self, out: &mut Vec<u8>) {
        out.clear();
        engine::codec::encode_session_record_parts_into(
            self.current.as_ref().map(|s| &s.inner),
            &self.inner.previous,
            &self.inner.reservation,
            None,
            out,
        );
    }
    /// Replace the buffer with the record and its live cache incarnation.
    pub fn serialize_into_for_store(&self, out: &mut Vec<u8>, incarnation: &[u8; 16]) {
        out.clear();
        engine::codec::encode_session_record_parts_into(
            self.current.as_ref().map(|s| &s.inner),
            &self.inner.previous,
            &self.inner.reservation,
            Some(incarnation),
            out,
        );
    }
    /// Opt out of counter reservations for this in-memory object. Any existing
    /// reservation is consumed first, so this does not revive published counters.
    /// Serialization does not carry this policy into another object.
    pub fn waive_counter_lease(&mut self) {
        self.materialize_sender_reservation();
        self.inner.reservation.waive();
        self.pending_reservation = false;
    }
    fn materialize_sender_reservation(&mut self) {
        if let Some(ceiling) = self.inner.reservation.ceiling
            && let Some(state) = self.current.as_mut()
            && let Some(sender) = state.inner.sender.as_mut()
        {
            let gap = ceiling.saturating_sub(sender.index);
            if gap > consts::MAX_RESERVATION_FAST_FORWARD || gap > 0 && sender.exhausted {
                state.inner.sender = None;
            } else {
                while sender.index < ceiling {
                    sender.key = engine::RustCrypto.hmac_sha256_array(&sender.key, &[2]);
                    sender.index += 1;
                }
            }
        }
    }
    pub fn reserve_sender_chain_counters(&mut self, index: u32) {
        if self.inner.reservation.is_waived() {
            return;
        }
        let ceiling = index.saturating_add(consts::SENDER_CHAIN_RESERVATION_BATCH);
        if self
            .inner
            .reservation
            .ceiling
            .is_none_or(|old| old < ceiling)
        {
            self.inner.reservation.ceiling = Some(ceiling);
            self.pending_reservation = true;
        }
    }
    pub fn reserved_sender_chain_index(&self) -> u32 {
        self.inner.reservation.ceiling.unwrap_or(0)
    }
    pub fn has_pending_reservation(&self) -> bool {
        self.pending_reservation
    }
    pub fn clear_pending_reservation(&mut self) {
        self.pending_reservation = false;
    }
    pub fn estimated_heap_bytes(&self) -> usize {
        self.inner.previous.allocation_overhead()
            + self.inner.previous.capacity() * size_of::<engine::ArchivedSession>()
            + self
                .inner
                .previous
                .iter()
                .map(|s| s.encoded().len() + 2 * size_of::<usize>())
                .sum::<usize>()
            + self.current.as_ref().map_or(0, |s| {
                let state = &s.inner;
                size_of::<engine::SessionMetadata>()
                    + 2 * size_of::<usize>()
                    + state.receivers.capacity() * size_of::<engine::Chain>()
                    + state
                        .receivers
                        .iter()
                        .chain(state.sender.iter())
                        .map(|c| {
                            c.skipped.allocation_overhead()
                                + c.skipped.capacity() * size_of::<engine::MessageKey>()
                                + c.skipped
                                    .iter()
                                    .map(engine::MessageKey::extra_heap_bytes)
                                    .sum::<usize>()
                        })
                        .sum::<usize>()
                    + state.pending_key_exchange.as_ref().map_or(0, Vec::capacity)
                    + state.pending_pre_key.as_ref().map_or(0, |pending| {
                        size_of::<engine::PendingPreKey>()
                            + 2 * size_of::<usize>()
                            + pending.kyber_ciphertext.as_ref().map_or(0, Vec::capacity)
                    })
            })
    }
    pub fn estimated_size(&self) -> usize {
        size_of::<Self>() + self.estimated_heap_bytes()
    }
    /// Whether a version 3 or 4 session was set up from `base_key`. Sessions
    /// match on the base key alone, as `WASignalCipher.findMatchingSession`
    /// does, since a PQXDH (v4) session can receive v3-framed messages.
    pub fn has_session_state(&self, version: u32, base_key: &PublicKey) -> Result<bool> {
        Ok(matches!(version, 3 | 4) && self.matching_session(base_key)?.is_some())
    }
    /// A stored state of any other version never matches: v3 and v4 are
    /// interchangeable here, older states are not.
    pub(crate) fn matching_session(&self, base_key: &PublicKey) -> Result<Option<SessionMatch>> {
        let base_key = PreKeyBaseKey::new(base_key.public_key_bytes());
        if self.current.as_ref().is_some_and(|s| {
            matches!(s.inner.version, 3 | 4) && base_key.matches(s.inner.alice_base_key.as_ref())
        }) {
            return Ok(Some(SessionMatch::Current));
        }
        for (index, archive) in self.inner.previous.iter().enumerate() {
            let state = archive.decode()?;
            if matches!(state.version, 3 | 4) && base_key.matches(state.alice_base_key.as_ref()) {
                return Ok(Some(SessionMatch::Archived { index, state }));
            }
        }
        Ok(None)
    }
}
fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 128 {
        out.push((value as u8) | 128);
        value >>= 7;
    }
    out.push(value as u8);
}
fn put_bytes(out: &mut Vec<u8>, field: u32, value: &[u8]) {
    put_varint(out, (u64::from(field) << 3) | 2);
    put_varint(out, value.len() as u64);
    out.extend_from_slice(value);
}
#[derive(Clone)]
pub struct PreKeyRecord {
    pub(crate) inner: engine::PreKeyRecord,
}
impl core::fmt::Debug for PreKeyRecord {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PreKeyRecord")
            .field("id", &self.inner.id)
            .finish_non_exhaustive()
    }
}
impl PreKeyRecord {
    pub fn new(id: PreKeyId, key: &KeyPair) -> Self {
        Self {
            inner: engine::PreKeyRecord {
                id: id.0,
                key_pair: raw_pair(key),
            },
        }
    }
    pub fn id(&self) -> Result<PreKeyId> {
        Ok(self.inner.id.into())
    }
    pub fn key_pair(&self) -> Result<KeyPair> {
        Ok(KeyPair::new(
            public(&self.inner.key_pair.public)?,
            PrivateKey::deserialize(&self.inner.key_pair.private)?,
        ))
    }
    pub fn public_key(&self) -> Result<PublicKey> {
        public(&self.inner.key_pair.public)
    }
    pub fn private_key(&self) -> Result<PrivateKey> {
        Ok(PrivateKey::deserialize(&self.inner.key_pair.private)?)
    }
    pub fn serialize(&self) -> Result<Vec<u8>> {
        Ok(engine::codec::encode_pre_key(&self.inner))
    }
    pub fn deserialize(bytes: &[u8]) -> Result<Self> {
        Ok(Self {
            inner: engine::codec::decode_pre_key(bytes)?,
        })
    }
}
/// Exclusive upper bound of a Kyber prekey ID: three bytes on the wire, and
/// WhatsApp refuses `2^24 - 1` itself (`WASignalPQKeys`).
pub const KYBER_PRE_KEY_ID_LIMIT: u32 = engine::KYBER_PRE_KEY_ID_LIMIT;
/// Length of a raw ML-KEM-1024 encapsulation key as WhatsApp sends it.
pub const KYBER_PUBLIC_KEY_SIZE: usize = engine::kem::PUBLIC_KEY_SIZE;
/// A signed ML-KEM-1024 (Kyber-1024) prekey owned by this device.
#[derive(Clone, PartialEq, Eq)]
pub struct KyberPreKeyRecord {
    pub(crate) inner: engine::KyberPreKeyRecord,
}
impl core::fmt::Debug for KyberPreKeyRecord {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("KyberPreKeyRecord")
            .field("id", &self.inner.id)
            .field("last_resort", &self.inner.last_resort)
            .finish_non_exhaustive()
    }
}
impl KyberPreKeyRecord {
    /// Generate a key and sign its raw 1568-byte public key with the
    /// identity key, as `WASignalPQKeys.generateKyberPreKey` does.
    pub fn generate<R: rand::Rng + rand::CryptoRng>(
        id: KyberPreKeyId,
        identity: &IdentityKeyPair,
        timestamp: Timestamp,
        last_resort: bool,
        rng: &mut R,
    ) -> Result<Self> {
        Self::generate_with_public_key(id, identity, timestamp, last_resort, rng)
            .map(|(record, _)| record)
    }

    /// Return the signed record and the exact public bytes used for its
    /// signature. An uploader can send them without expanding the seed again.
    pub fn generate_with_public_key<R: rand::Rng + rand::CryptoRng>(
        id: KyberPreKeyId,
        identity: &IdentityKeyPair,
        timestamp: Timestamp,
        last_resort: bool,
        rng: &mut R,
    ) -> Result<(Self, Vec<u8>)> {
        if id.0 >= KYBER_PRE_KEY_ID_LIMIT {
            return Err(SignalProtocolError::InvalidArgument(format!(
                "kyber prekey id {id} out of range"
            )));
        }
        let mut random = RandomAdapter(rng);
        let seed = engine::kem::generate_seed(&mut random)?;
        let public: Box<[u8]> = engine::kem::public_key(&seed);
        let signature = identity
            .private_key()
            .calculate_signature(&public, random.0)?;
        let record = Self {
            inner: engine::KyberPreKeyRecord {
                id: id.0,
                seed: *seed,
                signature,
                timestamp: timestamp.epoch_millis(),
                last_resort,
            },
        };
        Ok((record, public.into_vec()))
    }
    /// Rebuild a record from its seed, for keys held outside this crate.
    pub fn from_seed(
        id: KyberPreKeyId,
        seed: [u8; engine::kem::SEED_SIZE],
        signature: [u8; 64],
        timestamp: Timestamp,
        last_resort: bool,
    ) -> Result<Self> {
        if id.0 >= KYBER_PRE_KEY_ID_LIMIT {
            return Err(SignalProtocolError::InvalidArgument(format!(
                "kyber prekey id {id} out of range"
            )));
        }
        Ok(Self {
            inner: engine::KyberPreKeyRecord {
                id: id.0,
                seed,
                signature,
                timestamp: timestamp.epoch_millis(),
                last_resort,
            },
        })
    }
    pub fn id(&self) -> KyberPreKeyId {
        self.inner.id.into()
    }
    /// The raw 1568-byte ML-KEM-1024 encapsulation key that is uploaded.
    pub fn public_key(&self) -> Vec<u8> {
        let public: Box<[u8]> = engine::kem::public_key(&self.inner.seed);
        public.into_vec()
    }
    /// The 64-byte FIPS 203 decapsulation seed `d || z`.
    pub fn seed(&self) -> &[u8; engine::kem::SEED_SIZE] {
        &self.inner.seed
    }
    pub fn signature(&self) -> &[u8; 64] {
        &self.inner.signature
    }
    pub fn timestamp(&self) -> Timestamp {
        Timestamp::from_epoch_millis(self.inner.timestamp)
    }
    pub fn is_last_resort(&self) -> bool {
        self.inner.last_resort
    }
    pub fn serialize(&self) -> Vec<u8> {
        engine::codec::encode_kyber_pre_key(&self.inner)
    }
    pub fn deserialize(bytes: &[u8]) -> Result<Self> {
        Ok(Self {
            inner: engine::codec::decode_kyber_pre_key(bytes)?,
        })
    }
}
#[derive(Clone)]
pub struct SignedPreKeyRecord {
    pub(crate) inner: engine::SignedPreKeyRecord,
}
pub trait GenericSignedPreKey {
    fn id(&self) -> Result<SignedPreKeyId>;
    fn key_pair(&self) -> Result<KeyPair>;
    fn public_key(&self) -> Result<PublicKey>;
    fn private_key(&self) -> Result<PrivateKey>;
    fn signature(&self) -> Result<Vec<u8>>;
    fn timestamp(&self) -> Result<u64>;
    fn serialize(&self) -> Result<Vec<u8>>;
}
impl SignedPreKeyRecord {
    pub fn new(
        id: SignedPreKeyId,
        timestamp: impl Into<u64>,
        key: &KeyPair,
        signature: &[u8],
    ) -> Result<Self> {
        Ok(Self {
            inner: engine::SignedPreKeyRecord {
                id: id.0,
                key_pair: raw_pair(key),
                signature: signature
                    .try_into()
                    .map_err(|_| SignalProtocolError::InvalidArgument("signature length".into()))?,
                timestamp: timestamp.into(),
            },
        })
    }
    pub fn deserialize(bytes: &[u8]) -> Result<Self> {
        Ok(Self {
            inner: engine::codec::decode_signed_pre_key(bytes)?,
        })
    }
}
impl GenericSignedPreKey for SignedPreKeyRecord {
    fn id(&self) -> Result<SignedPreKeyId> {
        Ok(self.inner.id.into())
    }
    fn key_pair(&self) -> Result<KeyPair> {
        Ok(KeyPair::new(
            public(&self.inner.key_pair.public)?,
            PrivateKey::deserialize(&self.inner.key_pair.private)?,
        ))
    }
    fn public_key(&self) -> Result<PublicKey> {
        public(&self.inner.key_pair.public)
    }
    fn private_key(&self) -> Result<PrivateKey> {
        Ok(PrivateKey::deserialize(&self.inner.key_pair.private)?)
    }
    fn signature(&self) -> Result<Vec<u8>> {
        Ok(self.inner.signature.to_vec())
    }
    fn timestamp(&self) -> Result<u64> {
        Ok(self.inner.timestamp)
    }
    fn serialize(&self) -> Result<Vec<u8>> {
        Ok(engine::codec::encode_signed_pre_key(&self.inner))
    }
}
/// Caller-owned prepared group crypto, independent of the stored record format.
/// Retain it with one logical sender-key cache entry and drop it when that entry
/// is evicted. It can retain private signing material, is bounded to the sender
/// history limit, and deliberately has no serialization or diagnostic formatter.
#[derive(Clone, Default)]
pub struct SenderKeyCryptoContext {
    inner: Option<Arc<group_crypto::GroupCryptoCache>>,
}
#[derive(Clone, Default)]
pub struct SenderKeyRecord {
    pub(crate) inner: engine::SenderKeyRecord,
    group_crypto: Option<Arc<group_crypto::GroupCryptoCache>>,
}
impl SenderKeyRecord {
    pub fn new_empty() -> Self {
        Self::default()
    }
    pub fn disable_legacy_receiver_recovery(&mut self) {
        self.inner.legacy_receiver_recovery_disabled = true;
    }
    pub fn legacy_receiver_recovery_disabled(&self) -> bool {
        self.inner.legacy_receiver_recovery_disabled
    }
    /// Retain prepared crypto across component-backed store handoffs.
    pub fn crypto_context(&self) -> SenderKeyCryptoContext {
        SenderKeyCryptoContext {
            inner: self.group_crypto.clone(),
        }
    }
    /// Prepare the current state's roles without advancing any protocol state.
    pub fn prepare_crypto_context(&mut self) -> SenderKeyCryptoContext {
        self.warm_current_signer();
        self.warm_current_verifier();
        self.crypto_context()
    }
    /// Reuse prepared work for matching keys, discarding unrelated cached keys.
    /// No counters, message keys, wire gate or reservation state are restored.
    pub fn restore_crypto_context(&mut self, context: &SenderKeyCryptoContext) {
        self.group_crypto = context.inner.clone();
        self.prune_prepared_crypto();
    }
    /// Opt out of reservations for this in-memory record after consuming its
    /// current lease. The waiver is deliberately not serialized.
    pub fn waive_counter_lease(&mut self) -> Result<()> {
        if let (Some(ceiling), Some(state)) = (
            self.inner.reservation.ceiling,
            self.inner.states.first_mut(),
        ) {
            if ceiling.saturating_sub(state.iteration) > engine::PEER_FUTURE_LIMIT {
                return Err(
                    engine::Error::Encoding("sender reservation burn exceeds limit").into(),
                );
            }
            while state.iteration < ceiling {
                state.chain_key = engine::RustCrypto.hmac_sha256_array(&state.chain_key, &[2]);
                state.iteration += 1;
            }
        }
        self.inner.reservation.waive();
        self.clear_wire_gated();
        Ok(())
    }
    pub fn reserved_iteration(&self) -> u32 {
        self.inner.reservation.ceiling.unwrap_or(0)
    }
    pub fn reserve_iterations(&mut self, index: u32) {
        if self.inner.reservation.is_waived() {
            return;
        }
        let ceiling = index.saturating_add(consts::SENDER_CHAIN_RESERVATION_BATCH);
        if self
            .inner
            .reservation
            .ceiling
            .is_none_or(|old| old < ceiling)
        {
            self.inner.reservation.ceiling = Some(ceiling);
            self.mark_wire_gated();
        }
    }
    pub fn deserialize(bytes: &[u8]) -> Result<Self> {
        Ok(Self {
            inner: engine::codec::decode_sender_key_record(&engine::RustCrypto, bytes)?,
            group_crypto: None,
        })
    }
    pub fn deserialize_for_store(bytes: &[u8], token: &[u8; 16]) -> Result<Self> {
        Ok(Self {
            inner: engine::codec::decode_sender_key_record_live(&engine::RustCrypto, bytes, token)?,
            group_crypto: None,
        })
    }
    pub fn serialize(&self) -> Result<Vec<u8>> {
        Ok(engine::codec::encode_sender_key_record(&self.inner))
    }
    pub(crate) fn prune_prepared_crypto(&mut self) {
        let states = &self.inner.states;
        group_crypto::GroupCryptoCache::prune(&mut self.group_crypto, |public, private| {
            states.iter().any(|state| {
                state.signing_public == *public
                    && (private.is_none()
                        || group_crypto::private_keys_match(
                            state.signing_private.as_ref(),
                            private,
                        ))
            })
        });
    }
    pub(crate) fn warm_current_signer(&mut self) {
        self.prune_prepared_crypto();
        if let Some(state) = self.inner.states.first()
            && let Some(private) = &state.signing_private
        {
            group_crypto::GroupCryptoCache::prepare(
                &mut self.group_crypto,
                &state.signing_public,
                Some(private),
            );
        }
    }
    pub(crate) fn warm_current_verifier(&mut self) {
        self.prune_prepared_crypto();
        if let Some(state) = self.inner.states.first() {
            group_crypto::GroupCryptoCache::prepare(
                &mut self.group_crypto,
                &state.signing_public,
                None,
            );
        }
    }
    pub(crate) fn prepared_signer(
        &mut self,
        index: usize,
    ) -> Result<group_crypto::PreparedGroupProvider> {
        self.prune_prepared_crypto();
        let state = self
            .inner
            .states
            .get(index)
            .ok_or(SignalProtocolError::InvalidSenderKeySession)?;
        let private = state
            .signing_private
            .as_ref()
            .ok_or(engine::Error::MissingKey)?;
        Ok(group_crypto::GroupCryptoCache::prepare(
            &mut self.group_crypto,
            &state.signing_public,
            Some(private),
        ))
    }
    pub(crate) fn prepared_verifier(
        &mut self,
        index: usize,
    ) -> Result<group_crypto::PreparedGroupProvider> {
        self.prune_prepared_crypto();
        let state = self
            .inner
            .states
            .get(index)
            .ok_or(SignalProtocolError::InvalidSenderKeySession)?;
        Ok(group_crypto::GroupCryptoCache::prepare(
            &mut self.group_crypto,
            &state.signing_public,
            None,
        ))
    }
    pub fn serialize_for_store(&self, token: &[u8; 16]) -> Result<Vec<u8>> {
        Ok(engine::codec::encode_sender_key_record_for_store(
            &self.inner,
            token,
        ))
    }
    pub fn is_empty(&self) -> bool {
        self.inner.states.is_empty()
    }
    pub fn estimated_size(&self) -> usize {
        size_of::<Self>() + self.estimated_heap_bytes()
    }
    pub fn mark_wire_gated(&mut self) {
        self.inner.reservation.publication_pending = true;
    }
    pub fn clear_wire_gated(&mut self) {
        self.inner.reservation.publication_pending = false;
    }
    pub fn is_wire_gated(&self) -> bool {
        self.inner.reservation.publication_pending
    }
    pub fn estimated_heap_bytes(&self) -> usize {
        self.inner.states.capacity() * size_of::<engine::SenderKeyState>()
            + self
                .inner
                .states
                .iter()
                .map(|s| {
                    s.skipped.allocation_overhead()
                        + s.skipped.capacity() * size_of::<engine::SenderMessageKey>()
                })
                .sum::<usize>()
            + self
                .group_crypto
                .as_ref()
                .map_or(0, |cache| cache.estimated_heap_bytes())
    }
    pub fn add_sender_key_state(
        &mut self,
        version: u8,
        id: u32,
        iteration: u32,
        chain_key: &[u8],
        public: PublicKey,
        private: Option<PrivateKey>,
    ) -> Result<()> {
        if version != 3 {
            return Err(SignalProtocolError::UnrecognizedMessageVersion(
                version.into(),
            ));
        }
        let chain_key = Zeroizing::new(
            <[u8; 32]>::try_from(chain_key)
                .map_err(|_| SignalProtocolError::InvalidSenderKeySession)?,
        );
        let same_active = self.inner.states.first().is_some_and(|state| {
            state.id == id && state.signing_public == *public.public_key_bytes()
        });
        let retained = self
            .inner
            .states
            .iter()
            .position(|state| state.id == id && state.signing_public == *public.public_key_bytes())
            .map(|index| self.inner.states.remove(index));
        self.inner.states.retain(|state| state.id != id);
        let state = retained.unwrap_or_else(|| engine::SenderKeyState {
            id,
            iteration,
            chain_key: *chain_key,
            signing_public: *public.public_key_bytes(),
            signing_private: private.map(|p| *p.serialize()),
            skipped: engine::SharedDeque::new(),
        });
        self.inner.states.insert(0, state);
        self.inner.states.truncate(engine::MAX_SENDER_STATES);
        if !same_active {
            // Reservations and publication proof belong to the active chain.
            self.inner.reservation.reset_chain();
            if self.inner.states[0].signing_private.is_some() {
                self.mark_wire_gated();
            }
        }
        if self.inner.states[0].signing_private.is_some() {
            self.warm_current_signer();
        } else {
            self.warm_current_verifier();
        }
        Ok(())
    }

    pub fn has_sender_key_state(&self, id: u32, signing_public: &PublicKey) -> bool {
        self.inner.states.iter().any(|state| {
            state.id == id && state.signing_public == *signing_public.public_key_bytes()
        })
    }

    /// Retain receive counters and skipped keys only for the same authenticated
    /// distribution. Signing private keys never cross this recovery boundary.
    pub fn inherit_receiver_state(
        &mut self,
        previous: &Self,
        id: u32,
        signing_public: &PublicKey,
    ) -> bool {
        if self.legacy_receiver_recovery_disabled() || self.has_sender_key_state(id, signing_public)
        {
            return false;
        }
        let Some(state) = previous.inner.states.iter().find(|state| {
            state.id == id
                && state.signing_public == *signing_public.public_key_bytes()
                && state.signing_private.is_none()
        }) else {
            return false;
        };
        self.inner.states.retain(|state| state.id != id);
        self.inner.states.insert(0, state.clone());
        self.inner.states.truncate(engine::MAX_SENDER_STATES);
        true
    }

    pub fn process_distribution(&mut self, message: &SenderKeyDistributionMessage) -> Result<()> {
        engine::Engine::new(&engine::RustCrypto, &mut NoRandomSource)
            .process_sender_distribution(&mut self.inner, &message.bytes)?;
        self.warm_current_verifier();
        Ok(())
    }
    pub fn sender_key_state(&self) -> Result<SenderKeyState<'_>> {
        self.inner
            .states
            .first()
            .map(SenderKeyState)
            .ok_or_else(|| SignalProtocolError::NoSenderKeyState("empty record".into()))
    }
}
pub struct SenderKeyState<'a>(&'a engine::SenderKeyState);
impl SenderKeyState<'_> {
    pub fn chain_id(&self) -> u32 {
        self.0.id
    }
    pub fn sender_key_id(&self) -> Result<u32> {
        Ok(self.0.id)
    }
    pub fn sender_chain_key(&self) -> Option<SenderChainKey> {
        Some(SenderChainKey {
            iteration: self.0.iteration,
            seed: self.0.chain_key,
        })
    }
    pub fn signing_key_public(&self) -> Result<PublicKey> {
        public(&self.0.signing_public)
    }
}

/// Identity of one sender chain, captured when a send decides from warm
/// recipient rows that no full distribution is needed. A recreated chain has
/// a different identity even though it occupies the same store slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SenderChainIdentity {
    chain_id: u32,
    signing_public: [u8; 32],
}

impl SenderChainIdentity {
    /// The active sending chain's identity, or `None` for a receive-only or empty record.
    pub fn from_record(record: &SenderKeyRecord) -> Option<Self> {
        let state = record.inner.states.first()?;
        state.signing_private.as_ref()?;
        Some(Self {
            chain_id: state.id,
            signing_public: state.signing_public,
        })
    }
}
pub struct SenderChainKey {
    iteration: u32,
    seed: [u8; 32],
}
impl SenderChainKey {
    pub fn iteration(&self) -> u32 {
        self.iteration
    }
    pub fn seed(&self) -> &[u8; 32] {
        &self.seed
    }
    pub fn sender_message_key(&self) -> SenderMessageKey {
        let seed = Zeroizing::new(engine::RustCrypto.hmac_sha256_array(&self.seed, &[1]));
        let mut expanded = Zeroizing::new([0; 48]);
        engine::RustCrypto
            .hkdf_sha256_zero_salt(seed.as_ref(), b"WhisperGroup", expanded.as_mut())
            .expect("48 bytes are within the SHA-256 HKDF output limit");
        let mut iv = [0; 16];
        let mut cipher_key = [0; 32];
        iv.copy_from_slice(&expanded[..16]);
        cipher_key.copy_from_slice(&expanded[16..]);
        SenderMessageKey {
            cipher_key,
            iv,
            iteration: self.iteration,
        }
    }
}
pub struct SenderMessageKey {
    cipher_key: [u8; 32],
    iv: [u8; 16],
    iteration: u32,
}
impl Drop for SenderMessageKey {
    fn drop(&mut self) {
        self.cipher_key.zeroize();
        self.iv.zeroize();
    }
}
impl SenderMessageKey {
    pub fn cipher_key(&self) -> &[u8] {
        &self.cipher_key
    }
    pub fn iv(&self) -> &[u8] {
        &self.iv
    }
    pub fn iteration(&self) -> u32 {
        self.iteration
    }
}
#[derive(Clone, Debug)]
pub struct PreKeyBundle {
    pub(crate) registration: u32,
    pub(crate) device: DeviceId,
    pub(crate) pre_key: Option<(PreKeyId, PublicKey)>,
    pub(crate) signed_id: SignedPreKeyId,
    pub(crate) signed_public: PublicKey,
    pub(crate) signature: Vec<u8>,
    pub(crate) identity: IdentityKey,
    pub(crate) kyber: Option<engine::RemoteKyberPreKey>,
    account_identity: Option<IdentityKey>,
    identity_snapshot: Option<Option<[u8; 32]>>,
}
impl PreKeyBundle {
    #[allow(clippy::too_many_arguments)]
    pub fn new<S: Into<Vec<u8>>>(
        registration: u32,
        device: DeviceId,
        pre_key: Option<(PreKeyId, PublicKey)>,
        signed_id: SignedPreKeyId,
        signed_public: PublicKey,
        signature: S,
        identity: IdentityKey,
    ) -> Result<Self> {
        let signature = signature.into();
        if signature.len() != 64 {
            return Err(SignalProtocolError::InvalidArgument(
                "signature length".into(),
            ));
        }
        Ok(Self {
            registration,
            device,
            pre_key,
            signed_id,
            signed_public,
            signature,
            identity,
            kyber: None,
            account_identity: None,
            identity_snapshot: None,
        })
    }
    /// Attach the peer's signed Kyber prekey (`<pqkey>`). A bundle with one
    /// builds a PQXDH session; the signature is checked when it is processed.
    pub fn with_kyber_pre_key(
        mut self,
        id: KyberPreKeyId,
        public: impl Into<Vec<u8>>,
        signature: &[u8],
    ) -> Result<Self> {
        let public = public.into();
        if id.0 >= KYBER_PRE_KEY_ID_LIMIT {
            return Err(SignalProtocolError::InvalidArgument(
                "kyber prekey id".into(),
            ));
        }
        if public.len() != engine::kem::PUBLIC_KEY_SIZE {
            return Err(SignalProtocolError::InvalidArgument(
                "kyber public key length".into(),
            ));
        }
        let signature = signature
            .try_into()
            .map_err(|_| SignalProtocolError::InvalidArgument("kyber signature length".into()))?;
        self.kyber = Some(engine::RemoteKyberPreKey {
            id: id.0,
            public,
            signature,
        });
        Ok(self)
    }
    /// The same bundle without its Kyber prekey, for a classic X3DH session.
    pub fn without_kyber_pre_key(mut self) -> Self {
        self.kyber = None;
        self
    }
    pub fn has_kyber_pre_key(&self) -> bool {
        self.kyber.is_some()
    }
    pub fn kyber_pre_key_id(&self) -> Option<KyberPreKeyId> {
        self.kyber.as_ref().map(|kyber| kyber.id.into())
    }
    pub fn kyber_pre_key_public(&self) -> Option<&[u8]> {
        self.kyber.as_ref().map(|kyber| kyber.public.as_slice())
    }
    pub fn kyber_pre_key_signature(&self) -> Option<&[u8; 64]> {
        self.kyber.as_ref().map(|kyber| &kyber.signature)
    }
    /// Retain the parent identity that authenticated an upper-layer device
    /// certificate. Hosts recheck this binding under their session locks before
    /// installation; it is not part of Signal's X3DH wire material.
    pub fn with_account_identity(mut self, identity: IdentityKey) -> Self {
        self.account_identity = Some(identity);
        self
    }

    /// The authenticated parent identity, if supplied by the certificate parser.
    pub fn account_identity(&self) -> Option<&IdentityKey> {
        self.account_identity.as_ref()
    }

    /// Record the host's primary identity before an asynchronous key fetch.
    /// The outer option distinguishes an observed absence from a bundle whose
    /// caller supplied no freshness metadata. This is never serialized.
    pub fn set_identity_snapshot(&mut self, identity: Option<[u8; 32]>) {
        self.identity_snapshot = Some(identity);
    }

    /// The primary identity observed before fetching this bundle, if recorded.
    pub fn identity_snapshot(&self) -> Option<Option<[u8; 32]>> {
        self.identity_snapshot
    }
    pub fn registration_id(&self) -> Result<u32> {
        Ok(self.registration)
    }
    pub fn device_id(&self) -> Result<DeviceId> {
        Ok(self.device)
    }
    pub fn identity_key(&self) -> Result<&IdentityKey> {
        Ok(&self.identity)
    }
    pub fn pre_key_id(&self) -> Result<Option<PreKeyId>> {
        Ok(self.pre_key.as_ref().map(|(id, _)| *id))
    }
    pub fn pre_key_public(&self) -> Result<Option<&PublicKey>> {
        Ok(self.pre_key.as_ref().map(|(_, key)| key))
    }
    pub fn signed_pre_key_id(&self) -> Result<SignedPreKeyId> {
        Ok(self.signed_id)
    }
    pub fn signed_pre_key_public(&self) -> Result<&PublicKey> {
        Ok(&self.signed_public)
    }
    pub fn signed_pre_key_signature(&self) -> Result<&[u8]> {
        Ok(&self.signature)
    }
}

impl UnacknowledgedPreKeyMessageItems {
    pub fn pre_key_id(&self) -> Option<PreKeyId> {
        self.pre_key_id
    }
    pub fn signed_pre_key_id(&self) -> SignedPreKeyId {
        self.signed_pre_key_id
    }
    pub fn base_key(&self) -> &PublicKey {
        &self.base_key
    }
}
