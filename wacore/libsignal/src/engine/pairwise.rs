// SPDX-License-Identifier: MIT
//! X3DH, PQXDH and the WhatsApp Double Ratchet profile. Parameters are
//! explicit; the caller resolves prekey IDs and applies its identity trust
//! policy before initialization.
//!
//! PQXDH follows WhatsApp's `WASignalPQXDH`: the ML-KEM-1024 shared secret is
//! appended to the X3DH transcript and the HKDF info becomes
//! [`PQXDH_INFO`]. The resulting session is version 4. Everything after
//! session setup is the classic Double Ratchet.
use crate::curve::montgomery::PreKeyBaseKey;
use crate::engine::{
    CryptoProvider, Engine, Error, RandomSource, Result,
    crypto::{authenticate, root_step},
    state::*,
    wire::{self, PreKeySignalMessage, PreKeySignalMessageView, SignalMessage, SignalMessageView},
};
use subtle::{Choice, ConstantTimeEq};
use zeroize::{Zeroize, Zeroizing};
/// HKDF info of a PQXDH master secret (`WASignalPQXDH`).
pub const PQXDH_INFO: &[u8] = b"WhisperText_X25519_SHA-256_CRYSTALS-KYBER-1024";
/// Session version of a PQXDH session (`WASignalSessions.PQXDH_FORMAT_VERSION`).
pub const PQXDH_VERSION: u32 = 4;
/// A peer's signed Kyber prekey from a bundle.
#[derive(Clone, Debug)]
pub struct RemoteKyberPreKey {
    pub id: u32,
    /// The raw 1568-byte ML-KEM-1024 encapsulation key.
    pub public: Vec<u8>,
    /// The peer identity's XEdDSA signature over `public`, without a type byte.
    pub signature: [u8; 64],
}
/// The local Kyber prekey a PQXDH prekey message named, with its ciphertext.
#[derive(Clone)]
pub struct LocalKyberPreKey {
    pub seed: Zeroizing<[u8; super::kem::SEED_SIZE]>,
    pub ciphertext: Vec<u8>,
}
#[derive(Clone)]
pub struct InitiatorParameters {
    pub local_identity: KeyPair,
    pub local_registration: u32,
    pub remote_identity: [u8; 32],
    pub remote_registration: u32,
    pub remote_signed_pre_key: [u8; 32],
    pub remote_signed_pre_key_id: u32,
    pub remote_signed_pre_key_signature: [u8; 64],
    pub remote_one_time_pre_key: Option<(u32, [u8; 32])>,
    /// Present for PQXDH. The caller decides whether a bundle's Kyber prekey
    /// is used; WhatsApp uses it only for 1:1 chats with PQ sending enabled.
    pub remote_kyber_pre_key: Option<RemoteKyberPreKey>,
    pub base_key: KeyPair,
}
#[derive(Clone)]
pub struct ResponderParameters {
    pub local_identity: KeyPair,
    pub local_registration: u32,
    pub local_signed_pre_key: KeyPair,
    pub local_one_time_pre_key: Option<KeyPair>,
    pub remote_identity: [u8; 32],
    pub remote_base_key: [u8; 32],
    pub remote_registration: u32,
    /// Present when the prekey message carries Kyber fields.
    pub local_kyber_pre_key: Option<LocalKyberPreKey>,
}

pub(crate) struct PreparedReceive {
    pub plaintext: Vec<u8>,
    pub update: ReceiveUpdate,
}

pub(crate) struct ReceiveUpdate {
    receiver: ReceiverUpdate,
    chain: ChainUpdate,
}

enum ReceiverUpdate {
    Existing(usize),
    Ratchet {
        remote: [u8; 32],
        fresh: KeyPair,
        root: Zeroizing<[u8; 32]>,
        sending: Zeroizing<[u8; 32]>,
        previous_counter: u32,
    },
}

impl ReceiveUpdate {
    fn apply(self, session: &mut SessionState) {
        session.pending_pre_key = None;
        match self.receiver {
            ReceiverUpdate::Existing(index) => {
                self.chain.apply(&mut session.receivers[index]);
            }
            ReceiverUpdate::Ratchet {
                remote,
                fresh,
                root,
                sending,
                previous_counter,
            } => {
                let mut receiver = Chain::new(remote, None, [0; 32]);
                self.chain.apply(&mut receiver);
                if session.receivers.len() >= MAX_RECEIVER_CHAINS {
                    session.receivers.remove(0);
                } else if session.receivers.len() == MAX_RECEIVER_CHAINS - 1 {
                    session.receivers.reserve_exact(1);
                }
                session.receivers.push(receiver);
                let metadata = std::sync::Arc::make_mut(&mut session.metadata);
                metadata.previous_counter = previous_counter;
                metadata.root = *root;
                session.sender = Some(Chain::new(fresh.public, Some(fresh.private), *sending));
            }
        }
    }

    /// Apply only after all fallible receive steps, including the SDK's identity check.
    pub(crate) fn commit(self, session: &mut SessionState, reservation: &mut Reservation) -> bool {
        let sender_changed = if let ReceiverUpdate::Ratchet { fresh, root, .. } = &self.receiver {
            reservation.rebase();
            !bool::from(root.ct_eq(&session.root))
                || session
                    .sender
                    .as_ref()
                    .is_none_or(|sender| sender.ratchet != fresh.public)
        } else {
            false
        };
        self.apply(session);
        sender_changed && reservation.requires_durable_commit()
    }
}

struct AuthenticatedReceive {
    update: ChainUpdate,
    cipher: [u8; 32],
    iv: [u8; 16],
}

fn initial_secrets<C: CryptoProvider>(
    crypto: &C,
    pairs: [(&[u8; 32], &[u8; 32]); 3],
    one_time: Option<(&[u8; 32], &[u8; 32])>,
    kem: Option<&[u8; 32]>,
) -> Result<([u8; 32], [u8; 32])> {
    // 0xFF * 32, DH1..DH3, optional DH4 and optional KEM secret.
    let mut input = Zeroizing::new([[0; 32]; 6]);
    let [prefix, shared @ ..] = &mut *input;
    *prefix = [255; 32];
    let shared_count = if let Some(one_time) = one_time {
        let [first, second, third] = pairs;
        let shared = shared
            .first_chunk_mut::<4>()
            .expect("four X3DH secrets fit");
        crypto.agreement_batch(&[first, second, third, one_time], shared)?;
        4
    } else {
        let shared = shared
            .first_chunk_mut::<3>()
            .expect("three X3DH secrets fit");
        crypto.agreement_batch(&pairs, shared)?;
        3
    };
    let has_zero = input[1..=shared_count]
        .iter()
        .fold(Choice::from(0), |found, secret| {
            found | secret.ct_eq(&[0; 32])
        });
    if bool::from(has_zero) {
        return Err(Error::Crypto);
    }
    let (transcript_len, info): (usize, &[u8]) = if let Some(kem) = kem {
        input[shared_count + 1] = *kem;
        (shared_count + 2, PQXDH_INFO)
    } else {
        (shared_count + 1, b"WhisperText")
    };
    let transcript = &input[..transcript_len];

    let mut expanded = [0; 64];
    crypto.hkdf_sha256_zero_salt(transcript.as_flattened(), info, &mut expanded)?;
    let mut root = [0; 32];
    let mut chain = [0; 32];
    root.copy_from_slice(&expanded[..32]);
    chain.copy_from_slice(&expanded[32..]);
    expanded.zeroize();
    Ok((root, chain))
}
fn state(
    version: u32,
    local: &KeyPair,
    remote: [u8; 32],
    local_registration: u32,
    remote_registration: u32,
    root: [u8; 32],
) -> SessionState {
    SessionState {
        metadata: std::sync::Arc::new(SessionMetadata {
            version,
            local_identity: local.public,
            remote_identity: remote,
            root,
            previous_counter: 0,
            local_registration,
            remote_registration,
            needs_refresh: false,
            alice_base_key: None,
            alice_base_key_tagged: true,
            pending_key_exchange: None,
        }),
        sender: None,
        receivers: Vec::new(),
        pending_pre_key: None,
    }
}
impl<C: CryptoProvider, R: RandomSource> Engine<'_, C, R> {
    pub fn initialize_initiator(&mut self, p: &InitiatorParameters) -> Result<SessionState> {
        self.crypto.verify(
            &p.remote_identity,
            &wire::tagged_key(&p.remote_signed_pre_key),
            &p.remote_signed_pre_key_signature,
        )?;
        // WACryptoPQSession checks the Kyber signature after the signed
        // prekey's, over the raw key, and before encapsulating.
        let kem = if let Some(kyber) = &p.remote_kyber_pre_key {
            if kyber.id >= KYBER_PRE_KEY_ID_LIMIT {
                return Err(Error::Encoding("kyber prekey id out of range"));
            }
            self.crypto
                .verify(&p.remote_identity, &kyber.public, &kyber.signature)?;
            Some(super::kem::encapsulate(&kyber.public, &mut *self.random)?)
        } else {
            None
        };
        let pairs = [
            (&p.local_identity.private, &p.remote_signed_pre_key),
            (&p.base_key.private, &p.remote_identity),
            (&p.base_key.private, &p.remote_signed_pre_key),
        ];
        let one_time = p
            .remote_one_time_pre_key
            .as_ref()
            .map(|(_, public)| (&p.base_key.private, public));
        let (root, initial_chain) = initial_secrets(
            self.crypto,
            pairs,
            one_time,
            kem.as_ref().map(|(_, shared)| &**shared),
        )?;
        let (ratchet, next_root, sending) =
            self.fresh_root_step(&root, &p.remote_signed_pre_key)?;
        let mut session = state(
            if kem.is_some() { PQXDH_VERSION } else { 3 },
            &p.local_identity,
            p.remote_identity,
            p.local_registration,
            p.remote_registration,
            next_root,
        );
        session
            .receivers
            .push(Chain::new(p.remote_signed_pre_key, None, initial_chain));
        session.sender = Some(Chain::new(ratchet.public, Some(ratchet.private), sending));
        session.alice_base_key = Some(p.base_key.public);
        session.pending_pre_key = Some(std::sync::Arc::new(PendingPreKey {
            pre_key_id: p.remote_one_time_pre_key.as_ref().map(|(id, _)| *id),
            signed_pre_key_id: Some(p.remote_signed_pre_key_id as i32),
            base_key: p.base_key.public,
            kyber_pre_key_id: p.remote_kyber_pre_key.as_ref().map(|kyber| kyber.id),
            kyber_ciphertext: kem.map(|(ciphertext, _)| ciphertext),
        }));
        Ok(session)
    }
    pub fn initialize_responder(&mut self, p: &ResponderParameters) -> Result<SessionState> {
        if !crate::curve::is_canonical_public_key(&p.remote_base_key) {
            return Err(Error::NonCanonicalBaseKey);
        }
        self.initialize_responder_with_validated_base_key(p)
    }

    fn initialize_responder_with_validated_base_key(
        &mut self,
        p: &ResponderParameters,
    ) -> Result<SessionState> {
        let pairs = [
            (&p.local_signed_pre_key.private, &p.remote_identity),
            (&p.local_identity.private, &p.remote_base_key),
            (&p.local_signed_pre_key.private, &p.remote_base_key),
        ];
        let one_time = p
            .local_one_time_pre_key
            .as_ref()
            .map(|key| (&key.private, &p.remote_base_key));
        let kem = p
            .local_kyber_pre_key
            .as_ref()
            .map(|kyber| super::kem::decapsulate(&kyber.seed, &kyber.ciphertext))
            .transpose()?;
        let (root, chain) = initial_secrets(self.crypto, pairs, one_time, kem.as_deref())?;
        let mut session = state(
            if kem.is_some() { PQXDH_VERSION } else { 3 },
            &p.local_identity,
            p.remote_identity,
            p.local_registration,
            p.remote_registration,
            root,
        );
        session.sender = Some(Chain::new(
            p.local_signed_pre_key.public,
            Some(p.local_signed_pre_key.private),
            chain,
        ));
        session.alice_base_key = Some(p.remote_base_key);
        Ok(session)
    }
    /// Returns prepared ciphertext. The caller must persist this transition before
    /// publishing it. A committed counter reservation must already cover its index.
    pub fn encrypt(&mut self, record: &mut SessionRecord, plaintext: &[u8]) -> Result<Vec<u8>> {
        let session = record.current.as_ref().ok_or(Error::MissingKey)?;
        if !matches!(session.version, 3 | 4) {
            return Err(Error::Version);
        }
        let mut sender = session.sender.as_ref().ok_or(Error::MissingKey)?.clone();
        if !record.reservation.permits(sender.index) {
            return Err(Error::ReservationRequired);
        }
        let key = sender.step(self.crypto)?;
        let (cipher, mac, iv) = key.expanded(self.crypto)?;
        let ciphertext_len = super::crypto::cbc_ciphertext_len(plaintext.len())?;
        let wrapper = session
            .pending_pre_key
            .as_ref()
            .map(|pending| PreKeySignalMessage {
                registration: session.local_registration,
                pre_key_id: pending.pre_key_id,
                // Validate after encryption to preserve provider/error precedence.
                signed_pre_key_id: pending.signed_pre_key_id.unwrap_or_default() as u32,
                base_key: pending.base_key,
                identity: session.local_identity,
                message: Vec::new(),
                kyber_pre_key_id: pending.kyber_pre_key_id,
                kyber_ciphertext: pending.kyber_ciphertext.clone(),
            });
        let mut output = wrapper.as_ref().map_or_else(Vec::new, |wrapper| {
            wrapper.prefix(
                session.version as u8,
                SignalMessage::encoded_len(key.index(), session.previous_counter, ciphertext_len),
            )
        });
        let inner_start = output.len();
        if wrapper.is_none() {
            output.reserve(SignalMessage::encoded_len(
                key.index(),
                session.previous_counter,
                ciphertext_len,
            ));
        }
        SignalMessage::write_prefix(
            &mut output,
            session.version as u8,
            &sender.ratchet,
            key.index(),
            session.previous_counter,
            ciphertext_len,
        );
        let prefix_len = output.len();
        self.crypto
            .encrypt_cbc_into(&cipher, &iv, plaintext, &mut output)?;
        if output.len().checked_sub(prefix_len) != Some(ciphertext_len) {
            return Err(Error::Crypto);
        }
        let authentication = self.crypto.hmac_sha256(
            &mac,
            &[
                &wire::tagged_key(&session.local_identity),
                &wire::tagged_key(&session.remote_identity),
                &output[inner_start..],
            ],
        )?;
        output.extend_from_slice(&authentication[..8]);
        // Match the decoder budget: exclude the version byte and trailing MAC.
        if output.len() - inner_start - 9 > wire::MAX_MESSAGE_SIZE {
            return Err(Error::Encoding("protobuf size limit"));
        }
        if let Some(pending) = &session.pending_pre_key {
            if pending.kyber_pre_key_id.is_some() != pending.kyber_ciphertext.is_some() {
                return Err(Error::MissingKey);
            }
            pending.signed_pre_key_id.ok_or(Error::MissingKey)?;
            if let Some(wrapper) = &wrapper {
                wrapper.write_suffix(&mut output);
            }
            if output.len() - 1 > wire::MAX_MESSAGE_SIZE {
                return Err(Error::Encoding("protobuf size limit"));
            }
        }
        record.current.as_mut().ok_or(Error::MissingKey)?.sender = Some(sender);
        Ok(output)
    }
    pub fn decrypt(&mut self, record: &mut SessionRecord, input: &[u8]) -> Result<Vec<u8>> {
        self.decrypt_selected(record, input, None)
    }
    pub(crate) fn decrypt_existing_pre_key(
        &mut self,
        record: &mut SessionRecord,
        input: &[u8],
        base_key: [u8; 32],
    ) -> Result<Vec<u8>> {
        self.decrypt_selected(record, input, Some(&PreKeyBaseKey::new(&base_key)))
    }
    fn decrypt_selected(
        &mut self,
        record: &mut SessionRecord,
        input: &[u8],
        selection: Option<&PreKeyBaseKey<'_>>,
    ) -> Result<Vec<u8>> {
        let message = SignalMessageView::decode(input)?;
        let mut failure = Error::MissingKey;
        if let Some(current) = record.current.as_mut()
            && matches_selection(current, selection)
        {
            match self.prepare_receive(current, &message) {
                Ok(PreparedReceive { plaintext, update }) => {
                    update.commit(current, &mut record.reservation);
                    return Ok(plaintext);
                }
                Err(error) => failure = error,
            }
            if selection.is_some() {
                return Err(failure);
            }
        }
        self.decrypt_previous(record, &message, selection, failure)
    }

    pub(crate) fn decrypt_previous(
        &mut self,
        record: &mut SessionRecord,
        message: &SignalMessageView<'_>,
        selection: Option<&PreKeyBaseKey<'_>>,
        mut failure: Error,
    ) -> Result<Vec<u8>> {
        for index in 0..record.previous.len() {
            let mut candidate = record.previous[index].decode()?;
            if !matches_selection(&candidate, selection) {
                continue;
            }
            match self.prepare_receive(&candidate, message) {
                Ok(PreparedReceive { plaintext, update }) => {
                    update.apply(&mut candidate);
                    self.promote_archive(record, index, candidate)?;
                    return Ok(plaintext);
                }
                Err(error) => {
                    // A prekey identifies one session. Searching stale copies
                    // after its failure could accept an already consumed packet.
                    if selection.is_some() {
                        return Err(error);
                    }
                    if error == Error::Duplicate || failure == Error::MissingKey {
                        failure = error;
                    }
                }
            }
        }
        Err(failure)
    }
    pub(crate) fn decrypt_archived_pre_key(
        &mut self,
        record: &mut SessionRecord,
        input: &[u8],
        index: usize,
        mut candidate: SessionState,
    ) -> Result<Vec<u8>> {
        let message = SignalMessageView::decode(input)?;
        let PreparedReceive { plaintext, update } = self.prepare_receive(&candidate, &message)?;
        update.apply(&mut candidate);
        self.promote_archive(record, index, candidate)?;
        Ok(plaintext)
    }
    fn promote_archive(
        &self,
        record: &mut SessionRecord,
        index: usize,
        candidate: SessionState,
    ) -> Result<()> {
        record.materialize_reservation(self.crypto)?;
        record.previous.remove(index);
        record.install(candidate);
        Ok(())
    }
    fn authenticate_receive(
        &self,
        session: &SessionState,
        chain: &Chain,
        message: &SignalMessageView<'_>,
    ) -> Result<AuthenticatedReceive> {
        let limit = if session.local_identity == session.remote_identity {
            SELF_FUTURE_LIMIT
        } else {
            PEER_FUTURE_LIMIT
        };
        let ChainAdvance {
            message: key,
            update,
        } = chain.plan(self.crypto, message.counter, limit)?;
        let (cipher, mac, iv) = key.expanded(self.crypto)?;
        authenticate(
            &self.crypto.hmac_sha256(
                &mac,
                &[
                    &wire::tagged_key(&session.remote_identity),
                    &wire::tagged_key(&session.local_identity),
                    message.unsigned(),
                ],
            )?[..8],
            &message.mac,
        )?;
        Ok(AuthenticatedReceive { update, cipher, iv })
    }
    /// The caller must select the local prekeys by the wrapper's IDs, and delete
    /// the one-time prekey only after persisting a successful returned transition.
    pub fn decrypt_pre_key(
        &mut self,
        record: &mut SessionRecord,
        input: &[u8],
        p: &ResponderParameters,
    ) -> Result<Vec<u8>> {
        let wrapper = PreKeySignalMessageView::decode(input)?;
        if wrapper.identity != p.remote_identity
            || wrapper.base_key != p.remote_base_key
            || wrapper.registration != p.remote_registration
        {
            return Err(Error::IdentityChanged);
        }
        // WASignalCipher.findMatchingSession matches on the base key alone:
        // a PQXDH session is version 4, but a sender with its PQ gate off
        // frames the same session's messages as version 3.
        let base_key = PreKeyBaseKey::new(&wrapper.base_key);
        let mut existing = record.current.as_ref().is_some_and(|s| {
            s.remote_identity == wrapper.identity && base_key.matches(s.alice_base_key.as_ref())
        });
        if !existing {
            for archive in &record.previous {
                let s = archive.decode()?;
                if s.remote_identity == wrapper.identity
                    && base_key.matches(s.alice_base_key.as_ref())
                {
                    existing = true;
                    break;
                }
            }
        }
        if existing {
            return self.decrypt_existing_pre_key(record, wrapper.message, wrapper.base_key);
        }
        if wrapper.pre_key_id.is_some() != p.local_one_time_pre_key.is_some() {
            return Err(Error::MissingKey);
        }
        match (&wrapper.kyber_ciphertext, &p.local_kyber_pre_key) {
            (None, None) => {}
            (Some(sent), Some(local)) if *sent == local.ciphertext.as_slice() => {}
            _ => return Err(Error::MissingKey),
        }
        // WASignalCipher.decryptPkMsgWithNewSession refuses a base key that is
        // not a canonical prime-order point before deriving anything from it.
        if !crate::curve::is_canonical_public_key(&wrapper.base_key) {
            return Err(Error::NonCanonicalBaseKey);
        }
        if record
            .current
            .as_ref()
            .is_some_and(|s| s.remote_identity != wrapper.identity)
        {
            return Err(Error::IdentityChanged);
        }
        let mut candidate = record.clone();
        candidate.materialize_reservation(self.crypto)?;
        let mut state = self.initialize_responder_with_validated_base_key(p)?;
        if p.local_kyber_pre_key.is_none() {
            state.version = u32::from(wrapper.bytes[0] >> 4);
        }
        candidate.install(state);
        let plaintext =
            self.decrypt_existing_pre_key(&mut candidate, wrapper.message, wrapper.base_key)?;
        *record = candidate;
        Ok(plaintext)
    }
    pub(crate) fn prepare_receive(
        &mut self,
        session: &SessionState,
        message: &SignalMessageView<'_>,
    ) -> Result<PreparedReceive> {
        // WASignalCipher.readContent accepts versions 3 and 4 on any session.
        // The MAC covers the received version byte, so it cannot be altered.
        if !matches!(session.version, 3 | 4) || !matches!(message.bytes[0] >> 4, 3 | 4) {
            return Err(Error::Version);
        }
        let (receiver, authenticated) = if let Some(index) = session
            .receivers
            .iter()
            .position(|c| c.ratchet == message.ratchet)
        {
            (
                ReceiverUpdate::Existing(index),
                self.authenticate_receive(session, &session.receivers[index], message)?,
            )
        } else {
            let old = session.sender.as_ref().ok_or(Error::MissingKey)?;
            let private = old.private.as_ref().ok_or(Error::MissingKey)?;
            let (receiving_root, receiving) =
                root_step(self.crypto, &session.root, private, &message.ratchet)?;
            let receiving_root = Zeroizing::new(receiving_root);
            let chain = Chain::new(message.ratchet, None, receiving);
            let authenticated = self.authenticate_receive(session, &chain, message)?;
            // Authenticate before drawing fresh randomness or doing the reply DH.
            let (fresh, root, sending) = self.fresh_root_step(&receiving_root, &message.ratchet)?;
            (
                ReceiverUpdate::Ratchet {
                    remote: message.ratchet,
                    fresh,
                    root: Zeroizing::new(root),
                    sending: Zeroizing::new(sending),
                    previous_counter: old.index.saturating_sub(1),
                },
                authenticated,
            )
        };
        let AuthenticatedReceive {
            update: chain,
            cipher,
            iv,
        } = authenticated;
        let plaintext = self.crypto.decrypt_cbc(&cipher, &iv, message.ciphertext)?;
        Ok(PreparedReceive {
            plaintext,
            update: ReceiveUpdate { receiver, chain },
        })
    }
}

fn matches_selection(session: &SessionState, selection: Option<&PreKeyBaseKey<'_>>) -> bool {
    selection.is_none_or(|base| base.matches(session.alice_base_key.as_ref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct BatchProvider(Option<usize>);

    impl CryptoProvider for BatchProvider {
        fn agreement_batch<const N: usize>(
            &self,
            _: &[(&[u8; 32], &[u8; 32]); N],
            output: &mut [[u8; 32]; N],
        ) -> Result<()> {
            output.fill([1; 32]);
            if let Some(slot) = self.0 {
                output[slot].fill(0);
            }
            Ok(())
        }

        fn hkdf_sha256(&self, _: &[u8], _: &[u8], _: &[u8], output: &mut [u8]) -> Result<()> {
            output.fill(7);
            Ok(())
        }

        fn public_key(&self, _: &[u8; 32]) -> Result<[u8; 32]> {
            unreachable!("the X3DH transcript does not generate public keys")
        }

        fn agreement(&self, _: &[u8; 32], _: &[u8; 32]) -> Result<[u8; 32]> {
            unreachable!("the X3DH transcript uses the batch override")
        }

        fn sign(&self, _: &[u8; 32], _: &[u8], _: &mut dyn RandomSource) -> Result<[u8; 64]> {
            unreachable!("the X3DH transcript does not sign")
        }

        fn verify(&self, _: &[u8; 32], _: &[u8], _: &[u8; 64]) -> Result<()> {
            unreachable!("the X3DH transcript does not verify signatures")
        }

        fn sha256(&self, _: &[u8]) -> [u8; 32] {
            unreachable!("the X3DH transcript uses HKDF")
        }

        fn hmac_sha256(&self, _: &[u8], _: &[&[u8]]) -> Result<[u8; 32]> {
            unreachable!("the X3DH transcript uses HKDF")
        }

        fn encrypt_cbc(&self, _: &[u8; 32], _: &[u8; 16], _: &[u8]) -> Result<Vec<u8>> {
            unreachable!("the X3DH transcript does not encrypt messages")
        }

        fn decrypt_cbc(&self, _: &[u8; 32], _: &[u8; 16], _: &[u8]) -> Result<Vec<u8>> {
            unreachable!("the X3DH transcript does not decrypt messages")
        }
    }

    #[test]
    fn x3dh_rejects_zero_output_from_batch_override() {
        let private = [3; 32];
        let public = [9; 32];
        let pair = (&private, &public);
        for one_time in [None, Some(pair)] {
            assert_eq!(
                initial_secrets(&BatchProvider(None), [pair; 3], one_time, None),
                Ok(([7; 32], [7; 32]))
            );
            for slot in 0..(3 + usize::from(one_time.is_some())) {
                assert_eq!(
                    initial_secrets(&BatchProvider(Some(slot)), [pair; 3], one_time, None),
                    Err(Error::Crypto)
                );
            }
        }
    }
}
