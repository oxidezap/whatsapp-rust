// SPDX-License-Identifier: MIT
//! PQXDH (session version 4) against WhatsApp Web output and between two
//! instances of this crate. `vectors/pqxdh-wa.json` holds ciphertexts and
//! signatures made by WhatsApp Web 2.3000.1055010747 for synthetic keys; see
//! `vectors/pqxdh-wa.NOTICE` for its source and license. The same file backs
//! the Go port's tests, so both implementations decrypt identical bytes.
use async_trait::async_trait;
use rand::{SeedableRng as _, rngs::StdRng};
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use wacore_libsignal::engine::kem;
use wacore_libsignal::protocol::{
    CiphertextMessage, DecryptionResult, Direction, IdentityChange, IdentityKey, IdentityKeyPair,
    IdentityKeyStore, KYBER_PRE_KEY_ID_LIMIT, KeyPair, KyberPreKeyId, KyberPreKeyRecord,
    KyberPreKeyStore, PqIdentityChanges, PreKeyBundle, PreKeyId, PreKeyRecord, PreKeySignalMessage,
    PreKeyStore, PrivateKey, ProtocolAddress, SessionCheckoutKey, SessionCheckoutStoreResult,
    SessionRecord, SessionStore, SignalMessage, SignalProtocolError, SignedPreKeyId,
    SignedPreKeyRecord, SignedPreKeyStore, Timestamp, UsePQRatchet, error::Result, message_decrypt,
    message_encrypt, process_prekey_bundle,
};

fn vectors() -> Value {
    serde_json::from_str(include_str!("vectors/pqxdh-wa.json")).unwrap()
}
fn hex_field(value: &Value, key: &str) -> Vec<u8> {
    hex::decode(value[key].as_str().unwrap()).unwrap()
}
/// The 64-byte ML-KEM seed `d || z` inside a PKCS#8 "both" private key:
/// OCTET STRING { SEQUENCE { OCTET STRING(64) seed, ... } }.
fn seed_from_pkcs8(der: &[u8]) -> [u8; 64] {
    let at = der
        .windows(2)
        .position(|w| w == [0x04, 0x40])
        .expect("64-byte seed in PKCS#8 key");
    der[at + 2..at + 66].try_into().unwrap()
}
fn block_on<F: Future>(future: F) -> F::Output {
    futures::executor::block_on(future)
}

struct Identities {
    pair: IdentityKeyPair,
    registration: u32,
    known: HashMap<ProtocolAddress, IdentityKey>,
    pq_identity_changes: Option<Arc<PqIdentityChanges>>,
}
#[async_trait]
impl IdentityKeyStore for Identities {
    async fn get_identity_key_pair(&self) -> Result<IdentityKeyPair> {
        Ok(self.pair.clone())
    }
    async fn get_local_registration_id(&self) -> Result<u32> {
        Ok(self.registration)
    }
    async fn save_identity(
        &mut self,
        address: &ProtocolAddress,
        identity: &IdentityKey,
    ) -> Result<IdentityChange> {
        Ok(match self.known.insert(address.clone(), *identity) {
            Some(previous) if previous != *identity => IdentityChange::ReplacedExistingWithKeys {
                previous,
                current: *identity,
            },
            _ => IdentityChange::NewOrUnchanged,
        })
    }
    async fn is_trusted_identity(
        &self,
        _: &ProtocolAddress,
        _: &IdentityKey,
        _: Direction,
    ) -> Result<bool> {
        Ok(true)
    }
    async fn get_identity(&self, address: &ProtocolAddress) -> Result<Option<IdentityKey>> {
        Ok(self.known.get(address).copied())
    }
    fn pq_identity_changes(&self) -> Option<Arc<PqIdentityChanges>> {
        self.pq_identity_changes.clone()
    }
}

/// Classic and Kyber prekeys. One-time Kyber keys are deleted when marked
/// used; last-resort keys stay.
#[derive(Default)]
struct PreKeys {
    classic: HashMap<PreKeyId, PreKeyRecord>,
    kyber: Arc<Mutex<KyberKeys>>,
}

#[derive(Default)]
struct KyberKeys {
    keys: HashMap<KyberPreKeyId, KyberPreKeyRecord>,
    used: Vec<KyberPreKeyId>,
    fail_retirement: bool,
    restore_rejected_pq: bool,
}

#[derive(Default)]
struct PlaintextRecorder {
    commits: Mutex<Vec<Vec<u8>>>,
    fail: std::sync::atomic::AtomicBool,
}
#[async_trait]
impl wacore_libsignal::protocol::ReceivePlaintextCommit for PlaintextRecorder {
    async fn commit_plaintext(&self, plaintext: &[u8]) -> Result<()> {
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(SignalProtocolError::InvalidState(
                "test plaintext commit",
                "synthetic failure".into(),
            ));
        }
        self.commits.lock().unwrap().push(plaintext.to_vec());
        Ok(())
    }
}
#[async_trait]
impl PreKeyStore for PreKeys {
    async fn get_pre_key(&self, id: PreKeyId) -> Result<PreKeyRecord> {
        self.classic
            .get(&id)
            .cloned()
            .ok_or(SignalProtocolError::InvalidPreKeyId)
    }
    async fn save_pre_key(&mut self, id: PreKeyId, record: &PreKeyRecord) -> Result<()> {
        self.classic.insert(id, record.clone());
        Ok(())
    }
    async fn remove_pre_key(&mut self, id: PreKeyId) -> Result<()> {
        self.classic.remove(&id);
        Ok(())
    }
    fn kyber_prekeys(&mut self) -> Option<&mut dyn KyberPreKeyStore> {
        Some(self)
    }
}

#[async_trait]
impl KyberPreKeyStore for PreKeys {
    async fn get_kyber_pre_key(&self, id: KyberPreKeyId) -> Result<KyberPreKeyRecord> {
        self.kyber
            .lock()
            .unwrap()
            .keys
            .get(&id)
            .cloned()
            .ok_or(SignalProtocolError::InvalidKyberPreKeyId)
    }
}

#[derive(Default)]
struct SignedKeys(HashMap<SignedPreKeyId, SignedPreKeyRecord>);
#[async_trait]
impl SignedPreKeyStore for SignedKeys {
    async fn get_signed_pre_key(&self, id: SignedPreKeyId) -> Result<SignedPreKeyRecord> {
        self.0
            .get(&id)
            .cloned()
            .ok_or(SignalProtocolError::InvalidSignedPreKeyId)
    }
    async fn save_signed_pre_key(
        &mut self,
        id: SignedPreKeyId,
        record: &SignedPreKeyRecord,
    ) -> Result<()> {
        self.0.insert(id, record.clone());
        Ok(())
    }
}

#[derive(Default)]
struct Sessions(
    HashMap<ProtocolAddress, SessionRecord>,
    Arc<Mutex<KyberKeys>>,
    Arc<PlaintextRecorder>,
);
#[async_trait]
impl SessionStore for Sessions {
    async fn load_session(&self, address: &ProtocolAddress) -> Result<Option<SessionRecord>> {
        Ok(self.0.get(address).cloned())
    }
    async fn has_session(&self, address: &ProtocolAddress) -> Result<bool> {
        Ok(self.0.contains_key(address))
    }
    async fn store_session(
        &mut self,
        address: &ProtocolAddress,
        record: SessionRecord,
    ) -> Result<()> {
        self.0.insert(address.clone(), record);
        Ok(())
    }
    fn supports_atomic_kyber_retirement(&self) -> bool {
        true
    }
    fn receive_plaintext_commit(
        &self,
    ) -> Option<&dyn wacore_libsignal::protocol::ReceivePlaintextCommit> {
        Some(self.2.as_ref())
    }
    fn try_store_received_pq_session_from_checkout(
        &mut self,
        address: &ProtocolAddress,
        record: SessionRecord,
        _checkout: Option<SessionCheckoutKey>,
        _had_session: bool,
        _consumed_prekey: Option<PreKeyId>,
        consumed_kyber: KyberPreKeyId,
    ) -> SessionCheckoutStoreResult {
        let mut kyber = self.1.lock().unwrap();
        if kyber.fail_retirement {
            if kyber.restore_rejected_pq {
                // Emulate a queued checkout restore landing after the
                // receive failed: the candidate record is in the store
                // even though this attempt reports failure.
                self.0.insert(address.clone(), record);
            }
            return SessionCheckoutStoreResult::Rejected;
        }
        self.0.insert(address.clone(), record);
        kyber.used.push(consumed_kyber);
        kyber.keys.remove(&consumed_kyber);
        SessionCheckoutStoreResult::Stored
    }
}

struct Peer {
    address: ProtocolAddress,
    identities: Identities,
    prekeys: PreKeys,
    signed: SignedKeys,
    sessions: Sessions,
    one_time: Option<(PreKeyId, KeyPair)>,
    signed_id: SignedPreKeyId,
    signed_pair: KeyPair,
    signed_signature: Vec<u8>,
    rng: StdRng,
}
impl Peer {
    fn new(name: &str, seed: u64) -> Self {
        let mut rng = StdRng::seed_from_u64(seed);
        let pair = IdentityKeyPair::generate(&mut rng);
        let one_time = KeyPair::generate(&mut rng);
        let signed_pair = KeyPair::generate(&mut rng);
        let signed_signature = pair
            .private_key()
            .calculate_signature(&signed_pair.public_key.serialize(), &mut rng)
            .unwrap()
            .to_vec();
        let prekeys = PreKeys::default();
        let sessions = Sessions(
            HashMap::new(),
            prekeys.kyber.clone(),
            Arc::new(PlaintextRecorder::default()),
        );
        let mut peer = Self {
            address: ProtocolAddress::new(name, 1.into()),
            identities: Identities {
                pair,
                registration: 1000 + seed as u32,
                known: HashMap::new(),
                pq_identity_changes: Some(Arc::new(PqIdentityChanges::new(16.try_into().unwrap()))),
            },
            prekeys,
            signed: SignedKeys::default(),
            sessions,
            one_time: Some((7.into(), one_time.clone())),
            signed_id: 3.into(),
            signed_pair: signed_pair.clone(),
            signed_signature,
            rng,
        };
        peer.prekeys
            .classic
            .insert(7.into(), PreKeyRecord::new(7.into(), &one_time));
        peer.signed.0.insert(
            peer.signed_id,
            SignedPreKeyRecord::new(peer.signed_id, 0u64, &signed_pair, &peer.signed_signature)
                .unwrap(),
        );
        peer
    }
    fn add_kyber(&mut self, id: u32, last_resort: bool) -> KyberPreKeyRecord {
        let key = KyberPreKeyRecord::generate(
            id.into(),
            &self.identities.pair,
            Timestamp::from_epoch_millis(0),
            last_resort,
            &mut self.rng,
        )
        .unwrap();
        self.prekeys
            .kyber
            .lock()
            .unwrap()
            .keys
            .insert(key.id(), key.clone());
        key
    }
    fn bundle(&self, kyber: Option<&KyberPreKeyRecord>) -> PreKeyBundle {
        let bundle = PreKeyBundle::new(
            self.identities.registration,
            1.into(),
            self.one_time
                .as_ref()
                .map(|(id, key)| (*id, key.public_key)),
            self.signed_id,
            self.signed_pair.public_key,
            self.signed_signature.clone(),
            *self.identities.pair.identity_key(),
        )
        .unwrap();
        match kyber {
            Some(key) => bundle
                .with_kyber_pre_key(key.id(), key.public_key(), key.signature())
                .unwrap(),
            None => bundle,
        }
    }
    fn start(&mut self, to: &ProtocolAddress, bundle: &PreKeyBundle) -> Result<IdentityChange> {
        block_on(process_prekey_bundle(
            to,
            &mut self.sessions,
            &mut self.identities,
            bundle,
            &mut self.rng,
            UsePQRatchet::No,
        ))
    }
    fn send(&mut self, to: &ProtocolAddress, plaintext: &[u8]) -> CiphertextMessage {
        block_on(message_encrypt(
            plaintext,
            to,
            &mut self.sessions,
            &mut self.identities,
        ))
        .unwrap()
    }
    fn receive(
        &mut self,
        from: &ProtocolAddress,
        message: &CiphertextMessage,
    ) -> Result<DecryptionResult> {
        block_on(message_decrypt(
            message,
            from,
            &mut self.sessions,
            &mut self.identities,
            &mut self.prekeys,
            &self.signed,
            &mut self.rng,
            UsePQRatchet::No,
        ))
    }
    fn session_version(&self, with: &ProtocolAddress) -> u32 {
        self.sessions.0[with]
            .session_state()
            .unwrap()
            .session_version()
            .unwrap()
    }
}

fn prekey_message(message: &CiphertextMessage) -> &PreKeySignalMessage {
    match message {
        CiphertextMessage::PreKeySignalMessage(message) => message,
        _ => panic!("expected a prekey message"),
    }
}
fn reparse(bytes: &[u8]) -> CiphertextMessage {
    CiphertextMessage::PreKeySignalMessage(PreKeySignalMessage::try_from(bytes).unwrap())
}

#[test]
fn wa_web_kem_vector_decapsulates() {
    let all = vectors();
    let v = &all["kem"];
    let seed = seed_from_pkcs8(&hex_field(v, "pkcs8Hex"));
    assert_eq!(
        kem::public_key(&seed).as_slice(),
        hex_field(v, "publicKeyHex")
    );
    let shared = kem::decapsulate(&seed, &hex_field(v, "ciphertextHex")).unwrap();
    assert_eq!(shared.as_slice(), hex_field(v, "sharedSecretHex"));
}

#[test]
fn wa_web_kyber_signature_covers_the_raw_public_key() {
    let all = vectors();
    let v = &all["signature"];
    let identity = IdentityKey::decode(&hex_field(v, "identityPublicKey33Hex")).unwrap();
    let public = hex_field(v, "kyberPublicKeyHex");
    let mut signature = hex_field(v, "signatureHex");
    assert_eq!(public.len(), kem::PUBLIC_KEY_SIZE);
    assert!(identity.public_key().verify_signature(&public, &signature));
    signature[0] ^= 1;
    assert!(!identity.public_key().verify_signature(&public, &signature));
}

/// Bob from the vector file, with or without the Kyber prekey WA Web used.
fn wa_bob(with_kyber: bool) -> (Peer, ProtocolAddress, Value) {
    let all = vectors();
    let b = &all["pkmsg"]["bob"];
    let private = PrivateKey::deserialize(&hex_field(b, "identityPrivateKeyHex")).unwrap();
    let pair = IdentityKeyPair::new(IdentityKey::new(private.public_key().unwrap()), private);
    assert_eq!(
        pair.identity_key().serialize().as_slice(),
        hex_field(b, "identityPublicKey33Hex")
    );
    let mut bob = Peer::new("bob", 1);
    bob.identities.pair = pair;
    bob.identities.registration = b["registrationId"].as_u64().unwrap() as u32;
    bob.prekeys.classic.clear();
    bob.signed.0.clear();

    let spk = &b["signedPreKey"];
    let spk_private = PrivateKey::deserialize(&hex_field(spk, "privateKeyHex")).unwrap();
    let spk_pair = KeyPair::new(spk_private.public_key().unwrap(), spk_private);
    let spk_id: SignedPreKeyId = (spk["id"].as_u64().unwrap() as u32).into();
    bob.signed.0.insert(
        spk_id,
        SignedPreKeyRecord::new(spk_id, 0u64, &spk_pair, &hex_field(spk, "signatureHex")).unwrap(),
    );
    let otk = &b["oneTimePreKey"];
    let otk_private = PrivateKey::deserialize(&hex_field(otk, "privateKeyHex")).unwrap();
    let otk_id: PreKeyId = (otk["id"].as_u64().unwrap() as u32).into();
    bob.prekeys.classic.insert(
        otk_id,
        PreKeyRecord::new(
            otk_id,
            &KeyPair::new(otk_private.public_key().unwrap(), otk_private),
        ),
    );
    if with_kyber {
        let k = &b["kyberPreKey"];
        let key = KyberPreKeyRecord::from_seed(
            (k["id"].as_u64().unwrap() as u32).into(),
            seed_from_pkcs8(&hex_field(k, "pkcs8Hex")),
            hex_field(k, "signatureHex").try_into().unwrap(),
            Timestamp::from_epoch_millis(0),
            false,
        )
        .unwrap();
        assert_eq!(key.public_key(), hex_field(k, "publicKeyHex"));
        bob.prekeys.kyber.lock().unwrap().keys.insert(key.id(), key);
    }
    (bob, ProtocolAddress::new("alice", 0.into()), all)
}

/// Two prekey messages WA Web sent as Alice. Both carry the same Kyber
/// ciphertext and build one version 4 session.
#[test]
fn wa_web_prekey_messages_decrypt_into_a_v4_session() {
    let (mut bob, alice, all) = wa_bob(true);
    let pkmsg = &all["pkmsg"];
    let kyber_id: KyberPreKeyId =
        (pkmsg["bob"]["kyberPreKey"]["id"].as_u64().unwrap() as u32).into();
    for (index, m) in pkmsg["messages"].as_array().unwrap().iter().enumerate() {
        let raw = hex_field(m, "pkmsgHex");
        assert_eq!(raw[0], 0x44, "message {index} version byte");
        let message = reparse(&raw);
        let parsed = prekey_message(&message);
        assert_eq!(parsed.message_version(), 4);
        assert_eq!(parsed.kyber_pre_key_id(), Some(kyber_id));
        assert_eq!(
            parsed.kyber_ciphertext().unwrap(),
            hex_field(pkmsg, "kemCiphertextHex")
        );
        assert_eq!(
            u64::from(parsed.registration_id()),
            pkmsg["alice"]["registrationId"].as_u64().unwrap()
        );
        let result = bob.receive(&alice, &message).unwrap();
        assert_eq!(
            result.plaintext,
            hex_field(m, "plaintextHex"),
            "message {index}"
        );
        let expected = (index == 0).then_some(kyber_id);
        assert_eq!(result.used_kyber_prekey_id, expected, "message {index}");
    }
    assert_eq!(bob.session_version(&alice), 4);
    // The one-time Kyber key is used once, by the message that built the session.
    assert_eq!(bob.prekeys.kyber.lock().unwrap().used, [kyber_id]);
    assert!(bob.prekeys.kyber.lock().unwrap().keys.is_empty());

    let reply = bob.send(&alice, b"reply");
    assert!(matches!(reply, CiphertextMessage::SignalMessage(_)));
    assert_eq!(reply.serialize()[0], 0x44);
}

#[test]
fn wa_web_prekey_message_without_the_kyber_key_fails_cleanly() {
    let (mut bob, alice, all) = wa_bob(false);
    let raw = hex_field(&all["pkmsg"]["messages"][0], "pkmsgHex");
    let error = bob.receive(&alice, &reparse(&raw)).err().unwrap();
    assert!(
        matches!(error, SignalProtocolError::InvalidKyberPreKeyId),
        "{error:?}"
    );
    assert!(bob.sessions.0.is_empty());
    assert_eq!(bob.prekeys.classic.len(), 1);
}

/// Alice's first message is lost and her session goes through storage
/// before the second. The pending Kyber fields must survive.
#[test]
fn pqxdh_round_trip_persists_pending_kyber_state() {
    let mut alice = Peer::new("alice", 10);
    let mut bob = Peer::new("bob", 11);
    let key = bob.add_kyber(4242, false);
    alice.start(&bob.address, &bob.bundle(Some(&key))).unwrap();
    let _lost = alice.send(&bob.address, b"lost");

    let stored = alice.sessions.0[&bob.address].serialize().unwrap();
    let restored = SessionRecord::deserialize(&stored).unwrap();
    alice.sessions.0.insert(bob.address.clone(), restored);

    let second = alice.send(&bob.address, b"second");
    assert_eq!(second.serialize()[0], 0x44);
    let parsed = prekey_message(&second);
    assert_eq!(parsed.kyber_pre_key_id(), Some(key.id()));
    assert_eq!(
        parsed.kyber_ciphertext().unwrap().len(),
        kem::CIPHERTEXT_SIZE
    );

    let result = bob.receive(&alice.address, &second).unwrap();
    assert_eq!(result.plaintext, b"second");
    assert_eq!(result.used_kyber_prekey_id, Some(key.id()));
    assert!(
        !bob.prekeys
            .kyber
            .lock()
            .unwrap()
            .keys
            .contains_key(&key.id())
    );
    assert_eq!(bob.session_version(&alice.address), 4);

    let reply = bob.send(&alice.address, b"reply");
    assert_eq!(reply.serialize()[0], 0x44);
    assert_eq!(
        alice.receive(&bob.address, &reply).unwrap().plaintext,
        b"reply"
    );
    let next = alice.send(&bob.address, b"next");
    assert!(matches!(next, CiphertextMessage::SignalMessage(_)));
    assert_eq!(next.serialize()[0], 0x44);
    assert_eq!(alice.session_version(&bob.address), 4);
}

#[test]
fn last_resort_kyber_key_survives_use() {
    let mut alice = Peer::new("alice", 12);
    let mut bob = Peer::new("bob", 13);
    let key = bob.add_kyber(1, true);
    alice.start(&bob.address, &bob.bundle(Some(&key))).unwrap();
    let first = alice.send(&bob.address, b"hi");
    bob.receive(&alice.address, &first).unwrap();
    assert!(bob.prekeys.kyber.lock().unwrap().used.is_empty());
    assert!(
        bob.prekeys
            .kyber
            .lock()
            .unwrap()
            .keys
            .contains_key(&key.id())
    );
}

#[test]
fn classic_bundle_keeps_session_version_3() {
    let mut alice = Peer::new("alice", 20);
    let mut bob = Peer::new("bob", 21);
    bob.add_kyber(4242, false);
    alice.start(&bob.address, &bob.bundle(None)).unwrap();
    let message = alice.send(&bob.address, b"classic");
    assert_eq!(message.serialize()[0], 0x33);
    let parsed = prekey_message(&message);
    assert_eq!(parsed.kyber_pre_key_id(), None);
    assert_eq!(parsed.kyber_ciphertext(), None);
    let result = bob.receive(&alice.address, &message).unwrap();
    assert_eq!(result.plaintext, b"classic");
    assert_eq!(result.used_kyber_prekey_id, None);
    assert!(bob.prekeys.kyber.lock().unwrap().used.is_empty());
    assert_eq!(bob.session_version(&alice.address), 3);
    assert_eq!(alice.session_version(&bob.address), 3);
}

#[test]
fn bad_kyber_signature_leaves_no_session() {
    let mut alice = Peer::new("alice", 30);
    let mut bob = Peer::new("bob", 31);
    let key = bob.add_kyber(4242, false);
    let mut signature = *key.signature();
    signature[10] ^= 0x80;
    let bundle = bob
        .bundle(None)
        .with_kyber_pre_key(key.id(), key.public_key(), &signature)
        .unwrap();
    let error = alice.start(&bob.address, &bundle).unwrap_err();
    assert!(
        matches!(error, SignalProtocolError::SignatureValidationFailed),
        "{error:?}"
    );
    assert!(alice.sessions.0.is_empty());
}

#[test]
fn invalid_kyber_public_key_leaves_no_session() {
    let mut alice = Peer::new("alice", 32);
    let mut bob = Peer::new("bob", 33);
    // A correctly signed key whose coefficients fail the FIPS 203 check.
    let public = vec![0xff; kem::PUBLIC_KEY_SIZE];
    let signature = bob
        .identities
        .pair
        .private_key()
        .calculate_signature(&public, &mut bob.rng)
        .unwrap();
    let bundle = bob
        .bundle(None)
        .with_kyber_pre_key(9.into(), public, &signature)
        .unwrap();
    assert!(alice.start(&bob.address, &bundle).is_err());
    assert!(alice.sessions.0.is_empty());
}

#[test]
fn version_byte_is_authenticated() {
    let mut alice = Peer::new("alice", 40);
    let mut bob = Peer::new("bob", 41);
    let key = bob.add_kyber(4242, false);
    alice.start(&bob.address, &bob.bundle(Some(&key))).unwrap();
    let first = alice.send(&bob.address, b"hi");
    bob.receive(&alice.address, &first).unwrap();
    let reply = bob.send(&alice.address, b"r");
    alice.receive(&bob.address, &reply).unwrap();

    let next = alice.send(&bob.address, b"x");
    let mut tampered = next.serialize().to_vec();
    tampered[0] = 0x33;
    let tampered =
        CiphertextMessage::SignalMessage(SignalMessage::try_from(&tampered[..]).unwrap());
    assert!(bob.receive(&alice.address, &tampered).is_err());
    assert_eq!(bob.receive(&alice.address, &next).unwrap().plaintext, b"x");
}

/// A prekey message whose base key is a low-order point is refused before
/// any session or Kyber key changes, as `WASignalCipher` does.
#[test]
fn non_canonical_base_key_is_refused_without_side_effects() {
    let mut alice = Peer::new("alice", 50);
    let mut bob = Peer::new("bob", 51);
    let key = bob.add_kyber(4242, false);
    alice.start(&bob.address, &bob.bundle(Some(&key))).unwrap();
    let message = alice.send(&bob.address, b"hi");
    let raw = message.serialize().to_vec();
    let base = *prekey_message(&message).base_key().public_key_bytes();
    let at = raw
        .windows(32)
        .position(|w| w == base)
        .expect("base key in wire bytes");
    for forged_key in [[0u8; 32], {
        let mut one = [0u8; 32];
        one[0] = 1;
        one
    }] {
        let mut forged = raw.clone();
        forged[at..at + 32].copy_from_slice(&forged_key);
        let error = bob
            .receive(&alice.address, &reparse(&forged))
            .err()
            .unwrap();
        assert!(
            matches!(&error, SignalProtocolError::InvalidMessage(_, reason) if reason.contains("non-canonical")),
            "{error:?}"
        );
        assert!(bob.prekeys.kyber.lock().unwrap().used.is_empty());
        assert!(
            bob.prekeys
                .kyber
                .lock()
                .unwrap()
                .keys
                .contains_key(&key.id())
        );
        assert!(bob.sessions.0.is_empty());
    }
    assert_eq!(
        bob.receive(&alice.address, &message).unwrap().plaintext,
        b"hi"
    );
}

#[test]
fn kyber_prekey_ids_stay_below_the_three_byte_limit() {
    let mut peer = Peer::new("alice", 60);
    assert_eq!(KYBER_PRE_KEY_ID_LIMIT, 16_777_215);
    let highest = peer.add_kyber(KYBER_PRE_KEY_ID_LIMIT - 1, true);
    assert!(
        KyberPreKeyRecord::generate(
            KYBER_PRE_KEY_ID_LIMIT.into(),
            &peer.identities.pair,
            Timestamp::from_epoch_millis(0),
            false,
            &mut peer.rng,
        )
        .is_err()
    );
    assert!(
        peer.bundle(None)
            .with_kyber_pre_key(
                KYBER_PRE_KEY_ID_LIMIT.into(),
                highest.public_key(),
                highest.signature()
            )
            .is_err()
    );
    let restored = KyberPreKeyRecord::deserialize(&highest.serialize()).unwrap();
    assert_eq!(restored, highest);
    assert!(restored.is_last_resort());
}

#[test]
fn failed_kyber_retirement_rolls_back_and_allows_message_retry() {
    let mut alice = Peer::new("alice", 70);
    let mut bob = Peer::new("bob", 71);
    let previous = Peer::new("previous-alice", 72);
    bob.identities.pq_identity_changes =
        Some(Arc::new(PqIdentityChanges::new(1.try_into().unwrap())));
    bob.identities.known.insert(
        alice.address.clone(),
        *previous.identities.pair.identity_key(),
    );
    let key = bob.add_kyber(4242, false);
    bob.prekeys.kyber.lock().unwrap().fail_retirement = true;
    alice.start(&bob.address, &bob.bundle(Some(&key))).unwrap();
    let message = alice.send(&bob.address, b"hi");
    assert!(bob.receive(&alice.address, &message).is_err());
    assert!(bob.sessions.0.is_empty());
    assert!(
        bob.prekeys
            .kyber
            .lock()
            .unwrap()
            .keys
            .contains_key(&key.id())
    );

    let mut other = Peer::new("other-sender", 73);
    let old_identity = *previous.identities.pair.identity_key();
    bob.identities
        .known
        .insert(other.address.clone(), old_identity);
    let other_key = bob.add_kyber(4243, false);
    other
        .start(&bob.address, &bob.bundle(Some(&other_key)))
        .unwrap();
    let other_message = other.send(&bob.address, b"other");
    // The one-entry tracker is full, but the unrelated peer is admitted
    // unreserved: it gets past identity publication and fails only at the
    // same retirement fault, not on recovery capacity.
    assert!(matches!(
        bob.receive(&other.address, &other_message),
        Err(SignalProtocolError::InvalidState(
            "SessionCheckout::commit",
            _
        ))
    ));
    assert_eq!(
        bob.identities.known[&other.address],
        *other.identities.pair.identity_key()
    );

    bob.prekeys.kyber.lock().unwrap().fail_retirement = false;
    let other_result = bob.receive(&other.address, &other_message).unwrap();
    assert_eq!(other_result.plaintext, b"other");
    assert_eq!(
        other_result.identity_change.keys(),
        Some((old_identity, *other.identities.pair.identity_key()))
    );
    let result = bob.receive(&alice.address, &message).unwrap();
    assert_eq!(result.plaintext, b"hi");
    assert_eq!(
        result.identity_change.keys(),
        Some((
            *previous.identities.pair.identity_key(),
            *alice.identities.pair.identity_key()
        ))
    );
    assert_eq!(result.used_kyber_prekey_id, Some(key.id()));
    assert!(
        !bob.prekeys
            .kyber
            .lock()
            .unwrap()
            .keys
            .contains_key(&key.id())
    );
    assert_eq!(bob.session_version(&alice.address), 4);
    let followup = alice.send(&bob.address, b"again");
    let result = bob.receive(&alice.address, &followup).unwrap();
    assert_eq!(result.plaintext, b"again");
    assert_eq!(result.identity_change, IdentityChange::NewOrUnchanged);
}

/// A classic and a PQ session with the same peer share one record on the
/// receiving side, and each prekey message finds its own by base key. Both
/// sessions are established first; a second prekey message from each then
/// decrypts through the archive without establishing anything new.
#[test]
fn prekey_messages_match_sessions_by_base_key_across_versions() {
    let mut alice = Peer::new("alice", 80);
    let mut bob = Peer::new("bob", 81);
    let key = bob.add_kyber(4242, true);
    // The classic session goes through bob's one-time prekey; the PQ
    // bundle omits it so the two bundles never compete for one key.
    alice.start(&bob.address, &bob.bundle(None)).unwrap();
    let classic_first = alice.send(&bob.address, b"classic first");
    let classic_second = alice.send(&bob.address, b"classic second");
    let established = bob.receive(&alice.address, &classic_first).unwrap();
    assert_eq!(established.plaintext, b"classic first");
    assert_eq!(established.used_kyber_prekey_id, None);
    assert_eq!(bob.session_version(&alice.address), 3);

    let pq_bundle = {
        let one_time = bob.one_time.take();
        let bundle = bob.bundle(Some(&key));
        bob.one_time = one_time;
        bundle
    };
    alice.start(&bob.address, &pq_bundle).unwrap();
    let pq_first = alice.send(&bob.address, b"pq first");
    let pq_second = alice.send(&bob.address, b"pq second");

    let first = bob.receive(&alice.address, &pq_first).unwrap();
    assert_eq!(first.plaintext, b"pq first");
    assert_eq!(first.used_kyber_prekey_id, Some(key.id()));
    assert_eq!(bob.session_version(&alice.address), 4);

    let late = bob.receive(&alice.address, &classic_second).unwrap();
    assert_eq!(late.plaintext, b"classic second");
    assert_eq!(late.used_kyber_prekey_id, None);
    assert_eq!(late.consumed_prekey_id, None);
    assert_eq!(bob.session_version(&alice.address), 3);

    let second = bob.receive(&alice.address, &pq_second).unwrap();
    assert_eq!(second.plaintext, b"pq second");
    // Found in the stored v4 state, so no prekey is consumed again.
    assert_eq!(second.used_kyber_prekey_id, None);
    assert_eq!(second.consumed_prekey_id, None);
    assert_eq!(bob.session_version(&alice.address), 4);
}

/// A second PQ prekey message reuses the stored session: the one-time
/// classic key it names is gone, and it still decrypts.
#[test]
fn a_repeated_pq_prekey_message_reuses_the_stored_session() {
    let mut alice = Peer::new("alice", 82);
    let mut bob = Peer::new("bob", 83);
    let key = bob.add_kyber(4242, true);
    alice.start(&bob.address, &bob.bundle(Some(&key))).unwrap();
    let pq_first = alice.send(&bob.address, b"pq first");
    bob.receive(&alice.address, &pq_first).unwrap();
    bob.identities.pq_identity_changes = None;
    bob.prekeys.classic.clear();
    let pq_second = alice.send(&bob.address, b"pq second");
    assert!(matches!(
        pq_second,
        CiphertextMessage::PreKeySignalMessage(_)
    ));
    assert_eq!(
        bob.receive(&alice.address, &pq_second).unwrap().plaintext,
        b"pq second"
    );
    assert_eq!(bob.session_version(&alice.address), 4);
}

/// The first PQ message runs the store's plaintext commit before its
/// session advances, like the classic path: a failure leaves no session
/// and does not retire the Kyber key, and a retry commits the plaintext.
#[test]
fn first_pq_message_runs_the_plaintext_commit() {
    use std::sync::atomic::Ordering;
    let mut alice = Peer::new("alice", 90);
    let mut bob = Peer::new("bob", 91);
    let key = bob.add_kyber(4242, false);
    bob.sessions.2.fail.store(true, Ordering::SeqCst);
    alice.start(&bob.address, &bob.bundle(Some(&key))).unwrap();
    let message = alice.send(&bob.address, b"hi");
    assert!(matches!(
        bob.receive(&alice.address, &message),
        Err(SignalProtocolError::InvalidState(
            "test plaintext commit",
            _
        ))
    ));
    assert!(bob.sessions.0.is_empty());
    assert!(
        bob.prekeys
            .kyber
            .lock()
            .unwrap()
            .keys
            .contains_key(&key.id())
    );
    assert!(bob.sessions.2.commits.lock().unwrap().is_empty());

    bob.sessions.2.fail.store(false, Ordering::SeqCst);
    let result = bob.receive(&alice.address, &message).unwrap();
    assert_eq!(result.plaintext, b"hi");
    assert_eq!(result.used_kyber_prekey_id, Some(key.id()));
    assert_eq!(*bob.sessions.2.commits.lock().unwrap(), [b"hi".to_vec()]);
    assert_eq!(bob.session_version(&alice.address), 4);
}

/// A receive that fails after saving the new identity retains the change;
/// when the candidate session is nevertheless restored, the next message
/// decrypting on that existing session surfaces it exactly once.
#[test]
fn retained_pq_identity_change_surfaces_on_existing_session_retry() {
    let mut alice = Peer::new("alice", 92);
    let mut bob = Peer::new("bob", 93);
    let previous = Peer::new("previous-alice", 94);
    bob.identities.known.insert(
        alice.address.clone(),
        *previous.identities.pair.identity_key(),
    );
    let key = bob.add_kyber(4242, false);
    {
        let mut kyber = bob.prekeys.kyber.lock().unwrap();
        kyber.fail_retirement = true;
        kyber.restore_rejected_pq = true;
    }
    alice.start(&bob.address, &bob.bundle(Some(&key))).unwrap();
    let first = alice.send(&bob.address, b"hi");
    assert!(matches!(
        bob.receive(&alice.address, &first),
        Err(SignalProtocolError::InvalidState(
            "SessionCheckout::commit",
            _
        ))
    ));
    assert_eq!(bob.session_version(&alice.address), 4);

    bob.prekeys.kyber.lock().unwrap().fail_retirement = false;
    let second = alice.send(&bob.address, b"second");
    let result = bob.receive(&alice.address, &second).unwrap();
    assert_eq!(result.plaintext, b"second");
    assert_eq!(result.used_kyber_prekey_id, None);
    assert_eq!(
        result.identity_change.keys(),
        Some((
            *previous.identities.pair.identity_key(),
            *alice.identities.pair.identity_key()
        ))
    );

    let third = alice.send(&bob.address, b"third");
    let result = bob.receive(&alice.address, &third).unwrap();
    assert_eq!(result.plaintext, b"third");
    assert_eq!(result.identity_change, IdentityChange::NewOrUnchanged);
}
