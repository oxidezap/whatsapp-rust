//! Post-quantum Noise handshake state machines (`XXkem-FS`, `IKkem-FS`,
//! `XXkem-FSfallback`) using X25519 + FIPS 203 ML-KEM-512.
//!
//! Pattern identifiers reported for WhatsApp Android `2.26.48.75`:
//! - `Noise_XXkem-FS_25519_MLKEM512_AESGCM_SHA256`
//! - `Noise_IKkem-FS+X25519+MLKEM512+AESGCM256+SHA256`
//! - `Noise_XXkem-FSfallback_25519_MLKEM512_AESGCM_SHA256`
//!
//! ML-KEM-512 backend selection mirrors PQXDH: on x86-64, libcrux AVX2
//! directly when available and RustCrypto otherwise, so the portable libcrux
//! instantiation never links next to AVX2; other targets keep libcrux's
//! native dispatch. The RustCrypto fallback has no independent audit, the
//! same tradeoff PQXDH already accepts. Miri runs libcrux portable on every
//! target, since it can execute neither AVX2 intrinsics nor runtime feature
//! detection. An ephemeral decapsulation key is
//! kept as its 64-byte FIPS 203 seed `d || z` and expanded when needed; the
//! expansion is deterministic, so the seed alone reproduces the public key
//! and every shared secret.

use crate::handshake::{
    ChainAcceptance, HandshakeError, HandshakeUtils, IkHandshakeOutcome, NoiseCertPolicy,
    NoiseHandshake, Result, VerifiedServerCertChain,
};
use crate::state::NoiseCipher;
#[cfg(all(not(libcrux_avx2), not(miri)))]
use libcrux_ml_kem::mlkem512 as native;
#[cfg(all(libcrux_avx2, not(miri)))]
use libcrux_ml_kem::mlkem512::avx2 as native;
// Miri cannot execute AVX2 intrinsics or libcrux's runtime feature detection,
// so it runs libcrux portable, as it did before the RustCrypto fallback. The
// fallback under the interpreter is far slower and timed the noise leg out.
#[cfg(miri)]
use libcrux_ml_kem::mlkem512::portable as native;
use libcrux_ml_kem::mlkem512::{MlKem512Ciphertext, MlKem512PrivateKey, MlKem512PublicKey};
use rand::{CryptoRng, RngExt};
use wacore_libsignal::protocol::KeyPair;
use waproto::protobuf::MessageField;
use waproto::whatsapp::{self as wa, HandshakeMessage};
use zeroize::{Zeroize, Zeroizing};

/// FIPS 203 ML-KEM-512 encapsulation (public) key length in bytes.
pub const MLKEM512_PUBLIC_KEY_LEN: usize = 800;
/// FIPS 203 ML-KEM-512 ciphertext length in bytes.
pub const MLKEM512_CIPHERTEXT_LEN: usize = 768;
/// FIPS 203 ML-KEM-512 shared secret length in bytes.
pub const MLKEM512_SHARED_SECRET_LEN: usize = 32;
/// FIPS 203 ML-KEM-512 decapsulation-key seed (`d || z`) length in bytes.
const MLKEM512_SEED_LEN: usize = 64;

#[cfg(target_arch = "x86_64")]
mod portable {
    use super::{
        HandshakeError, MLKEM512_CIPHERTEXT_LEN, MLKEM512_PUBLIC_KEY_LEN, MLKEM512_SEED_LEN,
        MLKEM512_SHARED_SECRET_LEN, Result,
    };
    use ml_kem::{
        Decapsulate, KeyExport,
        ml_kem_512::{DecapsulationKey, EncapsulationKey},
    };
    use rand::{CryptoRng, RngExt};
    use zeroize::Zeroizing;

    pub(super) fn required() -> bool {
        // libcrux's direct AVX2 functions assume the caller checked CPU and OS support.
        // Miri never requires the fallback because `native` is libcrux portable there.
        !cfg!(miri) && (!cfg!(libcrux_avx2) || !std::is_x86_feature_detected!("avx2"))
    }

    pub(super) fn public_key(seed: &[u8; MLKEM512_SEED_LEN]) -> [u8; MLKEM512_PUBLIC_KEY_LEN] {
        let private = DecapsulationKey::from_seed((*seed).into());
        private.encapsulation_key().to_bytes().into()
    }

    pub(super) fn encapsulate(
        public: &[u8; MLKEM512_PUBLIC_KEY_LEN],
        rng: &mut impl CryptoRng,
    ) -> Result<(
        [u8; MLKEM512_CIPHERTEXT_LEN],
        Zeroizing<[u8; MLKEM512_SHARED_SECRET_LEN]>,
    )> {
        let key = EncapsulationKey::new(public.into()).map_err(|_| invalid_public_key())?;
        // Supply fresh coins only after validating the key.
        let mut randomness = Zeroizing::new([0u8; MLKEM512_SHARED_SECRET_LEN]);
        rng.fill(&mut *randomness);
        Ok(encapsulate_with_coins(&key, *randomness))
    }

    #[cfg(test)]
    pub(super) fn encapsulate_with_randomness(
        public: &[u8; MLKEM512_PUBLIC_KEY_LEN],
        randomness: [u8; MLKEM512_SHARED_SECRET_LEN],
    ) -> Result<(
        [u8; MLKEM512_CIPHERTEXT_LEN],
        Zeroizing<[u8; MLKEM512_SHARED_SECRET_LEN]>,
    )> {
        let key = EncapsulationKey::new(public.into()).map_err(|_| invalid_public_key())?;
        Ok(encapsulate_with_coins(&key, randomness))
    }

    fn encapsulate_with_coins(
        key: &EncapsulationKey,
        randomness: [u8; MLKEM512_SHARED_SECRET_LEN],
    ) -> (
        [u8; MLKEM512_CIPHERTEXT_LEN],
        Zeroizing<[u8; MLKEM512_SHARED_SECRET_LEN]>,
    ) {
        let (ciphertext, shared) = key.encapsulate_deterministic((&randomness).into());
        (ciphertext.into(), Zeroizing::new(shared.into()))
    }

    pub(super) fn decapsulate(
        seed: &[u8; MLKEM512_SEED_LEN],
        ciphertext: &[u8; MLKEM512_CIPHERTEXT_LEN],
    ) -> Zeroizing<[u8; MLKEM512_SHARED_SECRET_LEN]> {
        let private = DecapsulationKey::from_seed((*seed).into());
        Zeroizing::new(private.decapsulate(ciphertext.into()).into())
    }

    fn invalid_public_key() -> HandshakeError {
        HandshakeError::Crypto("Invalid ML-KEM-512 encapsulation key".into())
    }
}

const TLV_TAG_KEM_NAME: u8 = 0x01;
const TLV_TAG_KEM_PUBLIC_KEY: u8 = 0x02;
const TLV_TAG_CLIENT_IK_CIPHERTEXT: u8 = 0x01;
const TLV_TAG_CLIENT_IK_EPHEMERAL: u8 = 0x03;
const TLV_TAG_SERVER_IK_CIPHERTEXT: u8 = 0x04;

const KEM_NAME_MLKEM512: &[u8] = b"MLKEM512";
const CLIENT_KEM_EPHEMERAL_PREFIX: [u8; 2] = [0x11, 0x00];

/// Length of the 814-byte TLV prefix prepended to `CertChain` inside PQ
/// `ServerHello.payload`:
/// `[0x01, 0x00, 0x08] || "MLKEM512" || [0x02, 0x03, 0x20] || ek(800B)`.
pub const PQ_SERVER_HELLO_TLV_PREFIX_LEN: usize =
    3 + KEM_NAME_MLKEM512.len() + 3 + MLKEM512_PUBLIC_KEY_LEN;

const IK_CIPHERTEXT_TLV_LEN: usize = 3 + MLKEM512_CIPHERTEXT_LEN;
const IK_EPHEMERAL_PAYLOAD_LEN: usize = CLIENT_KEM_EPHEMERAL_PREFIX.len() + MLKEM512_PUBLIC_KEY_LEN;
const IK_EPHEMERAL_TLV_LEN: usize = 3 + IK_EPHEMERAL_PAYLOAD_LEN;

/// Parse the 814-byte ML-KEM-512 TLV prefix from a decrypted PQ
/// `ServerHello.payload`, returning `(server_mlkem512_pub, cert_chain_bytes)`.
pub fn parse_pq_server_hello_payload(
    payload: &[u8],
) -> Result<([u8; MLKEM512_PUBLIC_KEY_LEN], &[u8])> {
    if payload.len() <= PQ_SERVER_HELLO_TLV_PREFIX_LEN {
        return Err(HandshakeError::CertVerification(format!(
            "PQ ServerHello payload too short: got {} bytes, need > {PQ_SERVER_HELLO_TLV_PREFIX_LEN}",
            payload.len()
        )));
    }
    if payload[0] != TLV_TAG_KEM_NAME {
        return Err(HandshakeError::CertVerification(format!(
            "Unexpected PQ ServerHello KEM name TLV tag: expected 0x{TLV_TAG_KEM_NAME:02x}, got 0x{:02x}",
            payload[0]
        )));
    }
    let name_len = u16::from_be_bytes([payload[1], payload[2]]) as usize;
    if name_len != KEM_NAME_MLKEM512.len() || &payload[3..3 + name_len] != KEM_NAME_MLKEM512 {
        return Err(HandshakeError::CertVerification(
            "Unexpected PQ ServerHello KEM algorithm name (expected MLKEM512)".into(),
        ));
    }
    let pk_offset = 3 + name_len;
    if payload[pk_offset] != TLV_TAG_KEM_PUBLIC_KEY {
        return Err(HandshakeError::CertVerification(format!(
            "Unexpected PQ ServerHello public key TLV tag: expected 0x{TLV_TAG_KEM_PUBLIC_KEY:02x}, got 0x{:02x}",
            payload[pk_offset]
        )));
    }
    let pk_len = u16::from_be_bytes([payload[pk_offset + 1], payload[pk_offset + 2]]) as usize;
    if pk_len != MLKEM512_PUBLIC_KEY_LEN {
        return Err(HandshakeError::InvalidLength {
            name: "PQ ServerHello ML-KEM-512 public key".into(),
            expected: MLKEM512_PUBLIC_KEY_LEN,
            got: pk_len,
        });
    }
    let pk_start = pk_offset + 3;
    let pk_end = pk_start + pk_len;
    let mut pk = [0u8; MLKEM512_PUBLIC_KEY_LEN];
    pk.copy_from_slice(&payload[pk_start..pk_end]);
    Ok((pk, &payload[pk_end..]))
}

/// Encode TLV `[0x01, 0x03, 0x00] || ct1_768` for `ClientHello.extended_ciphertext`.
pub fn encode_pq_ik_client_ciphertext_tlv(ct: &[u8; MLKEM512_CIPHERTEXT_LEN]) -> Vec<u8> {
    let mut out = Vec::with_capacity(IK_CIPHERTEXT_TLV_LEN);
    out.push(TLV_TAG_CLIENT_IK_CIPHERTEXT);
    out.extend_from_slice(&(MLKEM512_CIPHERTEXT_LEN as u16).to_be_bytes());
    out.extend_from_slice(ct);
    out
}

/// Encode TLV `[0x03, 0x03, 0x22] || [0x11, 0x00] || ek_eph_800` for
/// `ClientHello.extended_ephemeral`.
pub fn encode_pq_ik_client_ephemeral_tlv(eph_payload: &[u8; IK_EPHEMERAL_PAYLOAD_LEN]) -> Vec<u8> {
    let mut out = Vec::with_capacity(IK_EPHEMERAL_TLV_LEN);
    out.push(TLV_TAG_CLIENT_IK_EPHEMERAL);
    out.extend_from_slice(&(IK_EPHEMERAL_PAYLOAD_LEN as u16).to_be_bytes());
    out.extend_from_slice(eph_payload);
    out
}

/// Decode TLV `[0x04, 0x03, 0x00] || ct2_768` from `ServerHello.extended_ciphertext`.
pub fn decode_pq_ik_server_ciphertext_tlv(tlv: &[u8]) -> Result<[u8; MLKEM512_CIPHERTEXT_LEN]> {
    if tlv.len() != IK_CIPHERTEXT_TLV_LEN {
        return Err(HandshakeError::InvalidLength {
            name: "PQ ServerHello extended_ciphertext TLV".into(),
            expected: IK_CIPHERTEXT_TLV_LEN,
            got: tlv.len(),
        });
    }
    if tlv[0] != TLV_TAG_SERVER_IK_CIPHERTEXT {
        return Err(HandshakeError::Crypto(format!(
            "Unexpected PQ ServerHello extended_ciphertext TLV tag: expected 0x{TLV_TAG_SERVER_IK_CIPHERTEXT:02x}, got 0x{:02x}",
            tlv[0]
        )));
    }
    let ct_len = u16::from_be_bytes([tlv[1], tlv[2]]) as usize;
    if ct_len != MLKEM512_CIPHERTEXT_LEN {
        return Err(HandshakeError::InvalidLength {
            name: "PQ ServerHello ML-KEM-512 ciphertext".into(),
            expected: MLKEM512_CIPHERTEXT_LEN,
            got: ct_len,
        });
    }
    let mut ct = [0u8; MLKEM512_CIPHERTEXT_LEN];
    ct.copy_from_slice(&tlv[3..]);
    Ok(ct)
}

fn encapsulate_mlkem512(
    raw_public_key: &[u8; MLKEM512_PUBLIC_KEY_LEN],
    rng: &mut impl CryptoRng,
) -> Result<(
    [u8; MLKEM512_CIPHERTEXT_LEN],
    Zeroizing<[u8; MLKEM512_SHARED_SECRET_LEN]>,
)> {
    #[cfg(target_arch = "x86_64")]
    if portable::required() {
        return portable::encapsulate(raw_public_key, rng);
    }
    let pk = validated_public_key(raw_public_key)?;
    // Supply fresh coins only after validating the key.
    let mut randomness = Zeroizing::new([0u8; MLKEM512_SHARED_SECRET_LEN]);
    rng.fill(&mut *randomness);
    let (ct, ss) = native::encapsulate(&pk, *randomness);
    Ok((*ct.as_slice(), Zeroizing::new(ss)))
}

#[cfg(test)]
fn encapsulate_mlkem512_with_randomness(
    raw_public_key: &[u8; MLKEM512_PUBLIC_KEY_LEN],
    randomness: [u8; MLKEM512_SHARED_SECRET_LEN],
) -> Result<(
    [u8; MLKEM512_CIPHERTEXT_LEN],
    Zeroizing<[u8; MLKEM512_SHARED_SECRET_LEN]>,
)> {
    #[cfg(target_arch = "x86_64")]
    if portable::required() {
        return portable::encapsulate_with_randomness(raw_public_key, randomness);
    }
    let pk = validated_public_key(raw_public_key)?;
    let (ct, ss) = native::encapsulate(&pk, randomness);
    Ok((*ct.as_slice(), Zeroizing::new(ss)))
}

fn validated_public_key(
    raw_public_key: &[u8; MLKEM512_PUBLIC_KEY_LEN],
) -> Result<MlKem512PublicKey> {
    let pk = MlKem512PublicKey::from(raw_public_key);
    if !native::validate_public_key(&pk) {
        return Err(HandshakeError::Crypto(
            "Invalid ML-KEM-512 encapsulation key".into(),
        ));
    }
    Ok(pk)
}

struct ExpandedPrivateKey(MlKem512PrivateKey);

impl Drop for ExpandedPrivateKey {
    fn drop(&mut self) {
        self.0[0..MlKem512PrivateKey::len()].zeroize();
    }
}

fn expand(seed: &[u8; MLKEM512_SEED_LEN]) -> (ExpandedPrivateKey, MlKem512PublicKey) {
    let (private, public) = native::generate_key_pair(*seed).into_parts();
    (ExpandedPrivateKey(private), public)
}

enum EphemeralKemPrivateKey {
    Seed(Zeroizing<[u8; MLKEM512_SEED_LEN]>),
    // The pinned reference fixtures carry expanded decapsulation keys, whose
    // seed is unrecoverable; production keys are always seeds.
    #[cfg(test)]
    Expanded(Box<ExpandedPrivateKey>),
}

impl EphemeralKemPrivateKey {
    fn decapsulate(
        &self,
        ciphertext: &[u8; MLKEM512_CIPHERTEXT_LEN],
    ) -> Zeroizing<[u8; MLKEM512_SHARED_SECRET_LEN]> {
        match self {
            Self::Seed(seed) => decapsulate_mlkem512(seed, ciphertext),
            #[cfg(test)]
            Self::Expanded(private) => {
                Zeroizing::new(libcrux_ml_kem::mlkem512::portable::decapsulate(
                    &private.0,
                    &MlKem512Ciphertext::from(ciphertext),
                ))
            }
        }
    }
}

fn decapsulate_mlkem512(
    seed: &[u8; MLKEM512_SEED_LEN],
    ciphertext: &[u8; MLKEM512_CIPHERTEXT_LEN],
) -> Zeroizing<[u8; MLKEM512_SHARED_SECRET_LEN]> {
    #[cfg(target_arch = "x86_64")]
    if portable::required() {
        return portable::decapsulate(seed, ciphertext);
    }
    let (private, _) = expand(seed);
    Zeroizing::new(native::decapsulate(
        &private.0,
        &MlKem512Ciphertext::from(ciphertext),
    ))
}

fn generate_ephemeral_mlkem512(
    rng: &mut impl CryptoRng,
) -> (EphemeralKemPrivateKey, [u8; MLKEM512_PUBLIC_KEY_LEN]) {
    let mut seed = Zeroizing::new([0u8; MLKEM512_SEED_LEN]);
    rng.fill(&mut *seed);
    generate_ephemeral_mlkem512_from_seed(*seed)
}

fn generate_ephemeral_mlkem512_from_seed(
    seed: [u8; MLKEM512_SEED_LEN],
) -> (EphemeralKemPrivateKey, [u8; MLKEM512_PUBLIC_KEY_LEN]) {
    #[cfg(target_arch = "x86_64")]
    let public = if portable::required() {
        portable::public_key(&seed)
    } else {
        *expand(&seed).1.as_slice()
    };
    #[cfg(not(target_arch = "x86_64"))]
    let public = *expand(&seed).1.as_slice();
    (EphemeralKemPrivateKey::Seed(Zeroizing::new(seed)), public)
}

/// Completed PQ `XXkem-FS` or `XXkem-FSfallback` handshake outcome.
pub struct XxKemFsHandshakeOutcome {
    pub write_cipher: NoiseCipher,
    pub read_cipher: NoiseCipher,
    /// `Some` when the server certificate chain passed strict XEdDSA
    /// verification; `None` under `NoiseCertPolicy::DangerSkipCertChainVerify`.
    pub server_cert_chain: Option<VerifiedServerCertChain>,
    /// Server's X25519 static public key from the handshake transcript.
    /// Authenticated only when `server_cert_chain` is `Some`: under
    /// `NoiseCertPolicy::DangerSkipCertChainVerify` the leaf binding is
    /// structural and the signatures were skipped, so this key is
    /// unauthenticated and must not be cached for resumption.
    pub server_static_pub: [u8; 32],
    /// Server's 800-byte FIPS 203 ML-KEM-512 static encapsulation key extracted
    /// from the `ServerHello.payload` TLV prefix. Same provenance rule as
    /// `server_static_pub`: cacheable only with a verified chain.
    pub server_mlkem512_pub: [u8; MLKEM512_PUBLIC_KEY_LEN],
}

/// PQ `ClientFinish` frame paired with the finalized symmetric state.
pub struct XxKemFsClientFinish {
    message: Vec<u8>,
    noise: NoiseHandshake,
    cert_chain: ChainAcceptance,
    server_static_pub: [u8; 32],
    server_mlkem512_pub: [u8; MLKEM512_PUBLIC_KEY_LEN],
}

impl XxKemFsClientFinish {
    pub fn message(&self) -> &[u8] {
        &self.message
    }

    pub fn finish(self) -> Result<XxKemFsHandshakeOutcome> {
        finish_pq_xx_outcome(
            self.noise,
            self.cert_chain,
            self.server_static_pub,
            self.server_mlkem512_pub,
        )
    }
}

fn finish_pq_xx_outcome(
    noise: NoiseHandshake,
    cert_chain: ChainAcceptance,
    server_static_pub: [u8; 32],
    server_mlkem512_pub: [u8; MLKEM512_PUBLIC_KEY_LEN],
) -> Result<XxKemFsHandshakeOutcome> {
    let server_cert_chain = match cert_chain {
        ChainAcceptance::Trusted(chain) => Some(chain),
        ChainAcceptance::Untrusted => None,
    };
    let (write_cipher, read_cipher) = noise.finish()?;
    Ok(XxKemFsHandshakeOutcome {
        write_cipher,
        read_cipher,
        server_cert_chain,
        server_static_pub,
        server_mlkem512_pub,
    })
}

#[allow(clippy::too_many_arguments)]
fn process_pq_xx_server_hello_into(
    noise: &mut NoiseHandshake,
    ephemeral_kp: &KeyPair,
    static_kp: &KeyPair,
    payload: &[u8],
    response_bytes: &[u8],
    cert_policy: NoiseCertPolicy,
    cert_chain_out: &mut Option<ChainAcceptance>,
    server_static_out: &mut Option<[u8; 32]>,
    server_mlkem512_out: &mut Option<[u8; MLKEM512_PUBLIC_KEY_LEN]>,
    rng: &mut impl CryptoRng,
) -> Result<Vec<u8>> {
    let (server_ephemeral_raw, server_static_ciphertext, payload_ciphertext) =
        HandshakeUtils::parse_server_hello(response_bytes).map_err(|e| {
            HandshakeError::CertVerification(format!("Error parsing PQ server hello: {e}"))
        })?;

    let server_ephemeral: [u8; 32] = server_ephemeral_raw
        .try_into()
        .map_err(|_| HandshakeError::InvalidKeyLength)?;

    noise.authenticate(&server_ephemeral);
    noise.mix_shared_secret(ephemeral_kp.private_key.serialize(), &server_ephemeral)?;

    let static_decrypted = noise.decrypt(&server_static_ciphertext)?;
    let static_decrypted_arr: [u8; 32] = static_decrypted
        .try_into()
        .map_err(|_| HandshakeError::InvalidKeyLength)?;

    noise.mix_shared_secret(ephemeral_kp.private_key.serialize(), &static_decrypted_arr)?;

    let payload_decrypted = noise.decrypt(&payload_ciphertext)?;
    let (server_mlkem512_pub, cert_decrypted) = parse_pq_server_hello_payload(&payload_decrypted)?;

    let chain = HandshakeUtils::verify_chain(cert_decrypted, &static_decrypted_arr, cert_policy)
        .map_err(|e| {
            HandshakeError::CertVerification(format!("Error verifying server cert: {e}"))
        })?;

    // KEM step runs immediately after decrypting ServerHello.payload and BEFORE
    // encrypting ClientFinish.static: mixHash(ct_768) then mixKey(ss_32).
    let (ct_768, ss_32) = encapsulate_mlkem512(&server_mlkem512_pub, rng)?;
    noise.authenticate(&ct_768);
    noise.mix_into_key(&ss_32[..])?;
    drop(ss_32);

    let encrypted_pubkey = noise.encrypt(static_kp.public_key.public_key_bytes())?;
    noise.mix_shared_secret(static_kp.private_key.serialize(), &server_ephemeral)?;
    let encrypted_payload = noise.encrypt(payload)?;

    *cert_chain_out = Some(chain);
    *server_static_out = Some(static_decrypted_arr);
    *server_mlkem512_out = Some(server_mlkem512_pub);

    let mut client_finish_body = wa::handshake_message::ClientFinish::default();
    client_finish_body.r#static = Some(encrypted_pubkey);
    client_finish_body.payload = Some(encrypted_payload);
    client_finish_body.extended_ciphertext = Some(ct_768.to_vec());

    let mut client_finish = HandshakeMessage::default();
    client_finish.client_finish = MessageField::some(client_finish_body);
    Ok(waproto::codec::handshake_message_to_vec(&client_finish))
}

/// Handshake state for **Noise_XXkem-FS_25519_MLKEM512_AESGCM_SHA256**.
pub struct XxKemFsHandshakeState {
    noise: NoiseHandshake,
    ephemeral_kp: KeyPair,
    static_kp: KeyPair,
    payload: Vec<u8>,
    cert_policy: NoiseCertPolicy,
    cert_chain: Option<ChainAcceptance>,
    server_static_pub: Option<[u8; 32]>,
    server_mlkem512_pub: Option<[u8; MLKEM512_PUBLIC_KEY_LEN]>,
    server_hello_started: bool,
}

impl XxKemFsHandshakeState {
    pub fn new(
        static_kp: KeyPair,
        client_payload: Vec<u8>,
        prologue: &[u8],
        cert_policy: NoiseCertPolicy,
        rng: &mut impl CryptoRng,
    ) -> Result<Self> {
        let ephemeral_kp = KeyPair::generate(rng);
        let mut noise =
            NoiseHandshake::new(wacore_binary::consts::NOISE_PATTERN_XXKEM_FS, prologue)?;
        noise.authenticate(ephemeral_kp.public_key.public_key_bytes());

        Ok(Self {
            noise,
            ephemeral_kp,
            static_kp,
            payload: client_payload,
            cert_policy,
            cert_chain: None,
            server_static_pub: None,
            server_mlkem512_pub: None,
            server_hello_started: false,
        })
    }

    pub fn build_client_hello(&self) -> Result<Vec<u8>> {
        let mut ch = wa::handshake_message::ClientHello::default();
        ch.ephemeral = Some(self.ephemeral_kp.public_key.public_key_bytes().to_vec());
        ch.pq_mode = Some(wa::handshake_message::HandshakePqMode::XXKEM_FS);

        let mut msg = HandshakeMessage::default();
        msg.client_hello = MessageField::some(ch);
        Ok(waproto::codec::handshake_message_to_vec(&msg))
    }

    pub fn read_server_hello_and_build_client_finish(
        &mut self,
        response_bytes: &[u8],
        rng: &mut impl CryptoRng,
    ) -> Result<Vec<u8>> {
        if self.server_hello_started {
            return Err(HandshakeError::Crypto(
                "XXkem-FS ServerHello already processed".into(),
            ));
        }
        self.server_hello_started = true;
        process_pq_xx_server_hello_into(
            &mut self.noise,
            &self.ephemeral_kp,
            &self.static_kp,
            &self.payload,
            response_bytes,
            self.cert_policy,
            &mut self.cert_chain,
            &mut self.server_static_pub,
            &mut self.server_mlkem512_pub,
            rng,
        )
    }

    pub fn into_client_finish(
        mut self,
        response_bytes: &[u8],
        rng: &mut impl CryptoRng,
    ) -> Result<XxKemFsClientFinish> {
        let message = self.read_server_hello_and_build_client_finish(response_bytes, rng)?;
        Ok(XxKemFsClientFinish {
            message,
            noise: self.noise,
            cert_chain: self.cert_chain.ok_or(HandshakeError::IncompleteResponse)?,
            server_static_pub: self
                .server_static_pub
                .ok_or(HandshakeError::IncompleteResponse)?,
            server_mlkem512_pub: self
                .server_mlkem512_pub
                .ok_or(HandshakeError::IncompleteResponse)?,
        })
    }

    pub fn finish(self) -> Result<XxKemFsHandshakeOutcome> {
        finish_pq_xx_outcome(
            self.noise,
            self.cert_chain.ok_or(HandshakeError::IncompleteResponse)?,
            self.server_static_pub
                .ok_or(HandshakeError::IncompleteResponse)?,
            self.server_mlkem512_pub
                .ok_or(HandshakeError::IncompleteResponse)?,
        )
    }
}

/// Carryover inputs when the server rejects `IKkem-FS` and pivots to
/// `Noise_XXkem-FSfallback_25519_MLKEM512_AESGCM_SHA256`.
pub struct IkKemFsFallbackInputs {
    pub(crate) ephemeral_kp: KeyPair,
    pub(crate) static_kp: KeyPair,
    pub(crate) client_payload: Vec<u8>,
    pub(crate) server_hello_bytes: Vec<u8>,
}

/// Result of processing `ServerHello` after an `IKkem-FS` `ClientHello`.
pub enum IkKemFsServerHelloOutcome {
    /// Server accepted 0-RTT `IKkem-FS` resume.
    Continue(Box<IkHandshakeOutcome>),
    /// Server rejected resume (`ServerHello.static` set); pivot to `XXkem-FSfallback`.
    Fallback(Box<IkKemFsFallbackInputs>),
}

/// `IKkem-FS` transcript awaiting `ServerHello`.
pub struct IkKemFsAwaitingServerHello(IkKemFsHandshakeState);

impl IkKemFsAwaitingServerHello {
    pub fn read_server_hello(self, response_bytes: &[u8]) -> Result<IkKemFsServerHelloOutcome> {
        self.0.read_server_hello(response_bytes)
    }
}

/// Handshake state for **Noise_IKkem-FS+X25519+MLKEM512+AESGCM256+SHA256**.
pub struct IkKemFsHandshakeState {
    noise: NoiseHandshake,
    ephemeral_kp: KeyPair,
    ephemeral_kem_priv: Option<EphemeralKemPrivateKey>,
    static_kp: KeyPair,
    server_static_pub: [u8; 32],
    server_mlkem512_pub: [u8; MLKEM512_PUBLIC_KEY_LEN],
    payload: Vec<u8>,
    client_hello_failed: bool,
}

impl IkKemFsHandshakeState {
    pub fn new(
        static_kp: KeyPair,
        server_static_pub: [u8; 32],
        server_mlkem512_pub: [u8; MLKEM512_PUBLIC_KEY_LEN],
        client_payload: Vec<u8>,
        prologue: &[u8],
        rng: &mut impl CryptoRng,
    ) -> Result<Self> {
        let ephemeral_kp = KeyPair::generate(rng);
        let noise = NoiseHandshake::new(wacore_binary::consts::NOISE_PATTERN_IKKEM_FS, prologue)?;

        Ok(Self {
            noise,
            ephemeral_kp,
            ephemeral_kem_priv: None,
            static_kp,
            server_static_pub,
            server_mlkem512_pub,
            payload: client_payload,
            client_hello_failed: false,
        })
    }

    pub fn into_client_hello(
        mut self,
        rng: &mut impl CryptoRng,
    ) -> Result<(Vec<u8>, IkKemFsAwaitingServerHello)> {
        let message = self.build_client_hello(rng)?;
        Ok((message, IkKemFsAwaitingServerHello(self)))
    }

    pub fn build_client_hello(&mut self, rng: &mut impl CryptoRng) -> Result<Vec<u8>> {
        if self.ephemeral_kem_priv.is_some() || self.client_hello_failed {
            return Err(HandshakeError::Crypto(
                "IKkem-FS ClientHello already built".into(),
            ));
        }
        match self.build_client_hello_inner(rng) {
            Ok(message) => Ok(message),
            Err(err) => {
                self.client_hello_failed = true;
                Err(err)
            }
        }
    }

    fn build_client_hello_inner(&mut self, rng: &mut impl CryptoRng) -> Result<Vec<u8>> {
        // Pre-message `<- s`: X25519 static public key ONLY.
        self.noise.authenticate(&self.server_static_pub);

        // -> e
        let ephemeral_pub_bytes = self.ephemeral_kp.public_key.public_key_bytes();
        self.noise.authenticate(ephemeral_pub_bytes);

        // -> ekem: encapsulate to server static ML-KEM-512 public key
        let (ct1, ss1) = encapsulate_mlkem512(&self.server_mlkem512_pub, rng)?;
        self.noise.authenticate(&ct1);
        self.noise.mix_into_key(&ss1[..])?;
        drop(ss1);

        // -> ekem_eph: generate ephemeral ML-KEM-512 keypair, mix [0x11, 0x00] || pk_800
        let (eph_kem_priv, eph_kem_pub) = generate_ephemeral_mlkem512(rng);
        let mut eph_payload = [0u8; IK_EPHEMERAL_PAYLOAD_LEN];
        eph_payload[..2].copy_from_slice(&CLIENT_KEM_EPHEMERAL_PREFIX);
        eph_payload[2..].copy_from_slice(&eph_kem_pub);
        self.noise.authenticate(&eph_payload);

        // -> es
        self.noise.mix_shared_secret(
            self.ephemeral_kp.private_key.serialize(),
            &self.server_static_pub,
        )?;

        // -> combined s || payload (ClientHello.static is unset)
        let mut combined = Vec::with_capacity(32 + self.payload.len());
        combined.extend_from_slice(self.static_kp.public_key.public_key_bytes());
        combined.extend_from_slice(&self.payload);
        let encrypted_combined = self.noise.encrypt(&combined)?;

        // -> ss
        self.noise.mix_shared_secret(
            self.static_kp.private_key.serialize(),
            &self.server_static_pub,
        )?;

        let mut ch = wa::handshake_message::ClientHello::default();
        ch.ephemeral = Some(ephemeral_pub_bytes.to_vec());
        ch.r#static = None;
        ch.payload = Some(encrypted_combined);
        ch.extended_ciphertext = Some(encode_pq_ik_client_ciphertext_tlv(&ct1));
        ch.extended_ephemeral = Some(encode_pq_ik_client_ephemeral_tlv(&eph_payload));
        ch.pq_mode = Some(wa::handshake_message::HandshakePqMode::IKKEM_FS);

        let mut msg = HandshakeMessage::default();
        msg.client_hello = MessageField::some(ch);
        let message = waproto::codec::handshake_message_to_vec(&msg);
        self.ephemeral_kem_priv = Some(eph_kem_priv);
        Ok(message)
    }

    pub fn read_server_hello(self, response_bytes: &[u8]) -> Result<IkKemFsServerHelloOutcome> {
        let Some(eph_kem_priv) = self.ephemeral_kem_priv else {
            return Err(HandshakeError::Crypto(
                "IKkem-FS read_server_hello requires a completed ClientHello".into(),
            ));
        };
        let server_hello = HandshakeUtils::parse_server_hello_body(response_bytes)?;

        if server_hello.r#static.is_some() {
            return Ok(IkKemFsServerHelloOutcome::Fallback(Box::new(
                IkKemFsFallbackInputs {
                    ephemeral_kp: self.ephemeral_kp,
                    static_kp: self.static_kp,
                    client_payload: self.payload,
                    server_hello_bytes: response_bytes.to_vec(),
                },
            )));
        }

        let server_ephemeral = server_hello
            .ephemeral
            .ok_or(HandshakeError::IncompleteResponse)?;
        let server_payload = server_hello
            .payload
            .ok_or(HandshakeError::IncompleteResponse)?;
        let ext_ct_tlv = server_hello
            .extended_ciphertext
            .ok_or(HandshakeError::IncompleteResponse)?;
        let server_ephemeral: [u8; 32] = server_ephemeral
            .try_into()
            .map_err(|_| HandshakeError::InvalidKeyLength)?;

        let mut noise = self.noise;

        // <- e
        noise.authenticate(&server_ephemeral);

        // <- kem_fs: decapsulate TLV 0x04 ciphertext with ephemeral ML-KEM-512 key
        let ct2 = decode_pq_ik_server_ciphertext_tlv(&ext_ct_tlv)?;
        let ss2 = eph_kem_priv.decapsulate(&ct2);
        noise.authenticate(&ct2);
        noise.mix_into_key(&ss2[..])?;
        drop(ss2);

        // <- ee, se
        noise.mix_shared_secret(self.ephemeral_kp.private_key.serialize(), &server_ephemeral)?;
        noise.mix_shared_secret(self.static_kp.private_key.serialize(), &server_ephemeral)?;

        // <- payload (empty [] -> 16B AEAD tag)
        let _server_payload_plaintext = noise.decrypt(&server_payload)?;

        let (write_cipher, read_cipher) = noise.finish()?;
        Ok(IkKemFsServerHelloOutcome::Continue(Box::new(
            IkHandshakeOutcome {
                write_cipher,
                read_cipher,
            },
        )))
    }
}

/// Handshake state for **Noise_XXkem-FSfallback_25519_MLKEM512_AESGCM_SHA256**.
pub struct XxKemFsFallbackHandshakeState {
    noise: NoiseHandshake,
    ephemeral_kp: KeyPair,
    static_kp: KeyPair,
    payload: Vec<u8>,
    server_hello_bytes: Vec<u8>,
    cert_policy: NoiseCertPolicy,
    cert_chain: Option<ChainAcceptance>,
    server_static_pub: Option<[u8; 32]>,
    server_mlkem512_pub: Option<[u8; MLKEM512_PUBLIC_KEY_LEN]>,
    client_finish_started: bool,
}

impl XxKemFsFallbackHandshakeState {
    pub fn from_ik_failure(
        inputs: IkKemFsFallbackInputs,
        prologue: &[u8],
        cert_policy: NoiseCertPolicy,
    ) -> Result<Self> {
        let mut noise = NoiseHandshake::new(
            wacore_binary::consts::NOISE_PATTERN_XXKEM_FS_FALLBACK,
            prologue,
        )?;
        noise.authenticate(inputs.ephemeral_kp.public_key.public_key_bytes());

        Ok(Self {
            noise,
            ephemeral_kp: inputs.ephemeral_kp,
            static_kp: inputs.static_kp,
            payload: inputs.client_payload,
            server_hello_bytes: inputs.server_hello_bytes,
            cert_policy,
            cert_chain: None,
            server_static_pub: None,
            server_mlkem512_pub: None,
            client_finish_started: false,
        })
    }

    pub fn build_client_finish(&mut self, rng: &mut impl CryptoRng) -> Result<Vec<u8>> {
        if self.client_finish_started {
            return Err(HandshakeError::Crypto(
                "XXkem-FSfallback ClientFinish already built".into(),
            ));
        }
        self.client_finish_started = true;
        process_pq_xx_server_hello_into(
            &mut self.noise,
            &self.ephemeral_kp,
            &self.static_kp,
            &self.payload,
            &self.server_hello_bytes,
            self.cert_policy,
            &mut self.cert_chain,
            &mut self.server_static_pub,
            &mut self.server_mlkem512_pub,
            rng,
        )
    }

    pub fn into_client_finish(mut self, rng: &mut impl CryptoRng) -> Result<XxKemFsClientFinish> {
        let message = self.build_client_finish(rng)?;
        Ok(XxKemFsClientFinish {
            message,
            noise: self.noise,
            cert_chain: self.cert_chain.ok_or(HandshakeError::IncompleteResponse)?,
            server_static_pub: self
                .server_static_pub
                .ok_or(HandshakeError::IncompleteResponse)?,
            server_mlkem512_pub: self
                .server_mlkem512_pub
                .ok_or(HandshakeError::IncompleteResponse)?,
        })
    }

    pub fn finish(self) -> Result<XxKemFsHandshakeOutcome> {
        finish_pq_xx_outcome(
            self.noise,
            self.cert_chain.ok_or(HandshakeError::IncompleteResponse)?,
            self.server_static_pub
                .ok_or(HandshakeError::IncompleteResponse)?,
            self.server_mlkem512_pub
                .ok_or(HandshakeError::IncompleteResponse)?,
        )
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use wacore_binary::consts::{
        NOISE_PATTERN_IKKEM_FS, NOISE_PATTERN_XXKEM_FS, NOISE_PATTERN_XXKEM_FS_FALLBACK,
        WA_CONN_HEADER,
    };

    struct PqTestResponder {
        identity_kp: KeyPair,
        kem_priv: EphemeralKemPrivateKey,
        kem_pub: [u8; MLKEM512_PUBLIC_KEY_LEN],
        cert_chain_bytes: Vec<u8>,
    }

    impl PqTestResponder {
        fn new() -> Self {
            let identity_kp = KeyPair::generate(&mut rand::rng());
            let server_static_pub: [u8; 32] = *identity_kp.public_key.public_key_bytes();
            let (kem_priv, kem_pub) = generate_ephemeral_mlkem512(&mut rand::rng());
            let cert_chain_bytes = crate::test_util::build_cert_chain_bytes(&server_static_pub);
            Self {
                identity_kp,
                kem_priv,
                kem_pub,
                cert_chain_bytes,
            }
        }

        fn server_static_pub(&self) -> [u8; 32] {
            *self.identity_kp.public_key.public_key_bytes()
        }

        fn encode_server_hello_payload(&self) -> Vec<u8> {
            let mut out =
                Vec::with_capacity(PQ_SERVER_HELLO_TLV_PREFIX_LEN + self.cert_chain_bytes.len());
            out.push(TLV_TAG_KEM_NAME);
            out.extend_from_slice(&(KEM_NAME_MLKEM512.len() as u16).to_be_bytes());
            out.extend_from_slice(KEM_NAME_MLKEM512);
            out.push(TLV_TAG_KEM_PUBLIC_KEY);
            out.extend_from_slice(&(MLKEM512_PUBLIC_KEY_LEN as u16).to_be_bytes());
            out.extend_from_slice(&self.kem_pub);
            out.extend_from_slice(&self.cert_chain_bytes);
            out
        }

        fn respond_xx(
            &self,
            pattern: &str,
            client_hello_bytes: &[u8],
            prologue: &[u8],
        ) -> (Vec<u8>, NoiseHandshake, KeyPair) {
            let msg = waproto::codec::handshake_message_decode(client_hello_bytes).unwrap();
            let ch = msg.client_hello.into_option().unwrap();
            let ce_pub: [u8; 32] = ch.ephemeral.unwrap().try_into().unwrap();
            let se_kp = KeyPair::generate(&mut rand::rng());

            let mut nh = NoiseHandshake::new(pattern, prologue).unwrap();
            nh.authenticate(&ce_pub);
            nh.authenticate(se_kp.public_key.public_key_bytes());
            nh.mix_shared_secret(se_kp.private_key.serialize(), &ce_pub)
                .unwrap();
            let enc_s = nh
                .encrypt(self.identity_kp.public_key.public_key_bytes())
                .unwrap();
            nh.mix_shared_secret(self.identity_kp.private_key.serialize(), &ce_pub)
                .unwrap();
            let enc_payload = nh.encrypt(&self.encode_server_hello_payload()).unwrap();

            let mut sh_body = wa::handshake_message::ServerHello::default();
            sh_body.ephemeral = Some(se_kp.public_key.public_key_bytes().to_vec());
            sh_body.r#static = Some(enc_s);
            sh_body.payload = Some(enc_payload);

            let mut sh = HandshakeMessage::default();
            sh.server_hello = MessageField::some(sh_body);
            (waproto::codec::handshake_message_to_vec(&sh), nh, se_kp)
        }

        fn finish_xx(
            &self,
            mut nh: NoiseHandshake,
            se_kp: &KeyPair,
            client_finish_bytes: &[u8],
        ) -> (NoiseCipher, NoiseCipher, Vec<u8>) {
            let msg = waproto::codec::handshake_message_decode(client_finish_bytes).unwrap();
            let cf = msg.client_finish.into_option().unwrap();
            let ct: [u8; MLKEM512_CIPHERTEXT_LEN] =
                cf.extended_ciphertext.unwrap().try_into().unwrap();
            let ss = self.kem_priv.decapsulate(&ct);
            nh.authenticate(&ct);
            nh.mix_into_key(&ss[..]).unwrap();
            drop(ss);

            let cs: [u8; 32] = nh
                .decrypt(&cf.r#static.unwrap())
                .unwrap()
                .try_into()
                .unwrap();
            nh.mix_shared_secret(se_kp.private_key.serialize(), &cs)
                .unwrap();
            let payload = nh.decrypt(&cf.payload.unwrap()).unwrap();
            let (client_write, client_read) = nh.finish().unwrap();
            (client_read, client_write, payload)
        }

        fn respond_ikkem_fs(
            &self,
            client_hello_bytes: &[u8],
            prologue: &[u8],
        ) -> std::result::Result<(Vec<u8>, NoiseCipher, NoiseCipher, Vec<u8>), ()> {
            let msg = waproto::codec::handshake_message_decode(client_hello_bytes).unwrap();
            let ch = msg.client_hello.into_option().unwrap();
            assert_eq!(
                ch.pq_mode,
                Some(wa::handshake_message::HandshakePqMode::IKKEM_FS)
            );
            assert!(ch.r#static.is_none());

            let ce_pub: [u8; 32] = ch.ephemeral.unwrap().try_into().unwrap();
            let ext_ct = ch.extended_ciphertext.unwrap();
            assert_eq!(ext_ct[0], TLV_TAG_CLIENT_IK_CIPHERTEXT);
            assert_eq!(
                &ext_ct[1..3],
                &(MLKEM512_CIPHERTEXT_LEN as u16).to_be_bytes()
            );
            assert_eq!(ext_ct.len(), IK_CIPHERTEXT_TLV_LEN);
            let ct1: [u8; MLKEM512_CIPHERTEXT_LEN] = ext_ct[3..].try_into().unwrap();
            let ext_eph = ch.extended_ephemeral.unwrap();
            assert_eq!(ext_eph[0], TLV_TAG_CLIENT_IK_EPHEMERAL);
            assert_eq!(
                &ext_eph[1..3],
                &(IK_EPHEMERAL_PAYLOAD_LEN as u16).to_be_bytes()
            );
            assert_eq!(ext_eph.len(), IK_EPHEMERAL_TLV_LEN);
            let eph_payload = &ext_eph[3..];
            assert_eq!(&eph_payload[..2], &CLIENT_KEM_EPHEMERAL_PREFIX);
            let ckem_eph_pub: [u8; MLKEM512_PUBLIC_KEY_LEN] = eph_payload[2..].try_into().unwrap();

            let mut nh = NoiseHandshake::new(NOISE_PATTERN_IKKEM_FS, prologue).unwrap();
            nh.authenticate(self.identity_kp.public_key.public_key_bytes());
            nh.authenticate(&ce_pub);
            let ss1 = self.kem_priv.decapsulate(&ct1);
            nh.authenticate(&ct1);
            nh.mix_into_key(&ss1[..]).unwrap();
            drop(ss1);
            nh.authenticate(eph_payload);
            nh.mix_shared_secret(self.identity_kp.private_key.serialize(), &ce_pub)
                .unwrap();

            let combined = nh.decrypt(&ch.payload.unwrap()).map_err(|_| ())?;
            let cs: [u8; 32] = combined[..32].try_into().unwrap();
            let client_payload = combined[32..].to_vec();
            nh.mix_shared_secret(self.identity_kp.private_key.serialize(), &cs)
                .unwrap();

            let se_kp = KeyPair::generate(&mut rand::rng());
            nh.authenticate(se_kp.public_key.public_key_bytes());
            let (ct2, ss2) = encapsulate_mlkem512(&ckem_eph_pub, &mut rand::rng()).unwrap();
            nh.authenticate(&ct2);
            nh.mix_into_key(&ss2[..]).unwrap();
            drop(ss2);
            nh.mix_shared_secret(se_kp.private_key.serialize(), &ce_pub)
                .unwrap();
            nh.mix_shared_secret(se_kp.private_key.serialize(), &cs)
                .unwrap();
            let enc_sp = nh.encrypt(&[]).unwrap();

            let mut ct2_tlv = Vec::with_capacity(IK_CIPHERTEXT_TLV_LEN);
            ct2_tlv.push(TLV_TAG_SERVER_IK_CIPHERTEXT);
            ct2_tlv.extend_from_slice(&(MLKEM512_CIPHERTEXT_LEN as u16).to_be_bytes());
            ct2_tlv.extend_from_slice(&ct2);

            let mut sh_body = wa::handshake_message::ServerHello::default();
            sh_body.ephemeral = Some(se_kp.public_key.public_key_bytes().to_vec());
            sh_body.r#static = None;
            sh_body.payload = Some(enc_sp);
            sh_body.extended_ciphertext = Some(ct2_tlv);

            let mut sh = HandshakeMessage::default();
            sh.server_hello = MessageField::some(sh_body);
            let (client_write, client_read) = nh.finish().unwrap();
            Ok((
                waproto::codec::handshake_message_to_vec(&sh),
                client_read,
                client_write,
                client_payload,
            ))
        }
    }

    fn assert_transport_round_trip(
        client_write: &NoiseCipher,
        client_read: &NoiseCipher,
        server_write: &NoiseCipher,
        server_read: &NoiseCipher,
    ) {
        let mut c2s = client_write
            .encrypt_with_counter(0, b"pq client -> server")
            .unwrap();
        server_read
            .decrypt_in_place_with_counter(0, &mut c2s)
            .unwrap();
        assert_eq!(c2s.as_slice(), b"pq client -> server");

        let mut s2c = server_write
            .encrypt_with_counter(0, b"pq server -> client")
            .unwrap();
        client_read
            .decrypt_in_place_with_counter(0, &mut s2c)
            .unwrap();
        assert_eq!(s2c.as_slice(), b"pq server -> client");
    }

    #[test]
    fn injected_rng_makes_ikkem_fs_client_hello_deterministic() {
        use rand::SeedableRng;

        let server = PqTestResponder::new();
        let client_static = KeyPair::generate(&mut rand::rngs::StdRng::seed_from_u64(41));
        let hello = |seed: u64| {
            let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
            let ik = IkKemFsHandshakeState::new(
                client_static.clone(),
                server.server_static_pub(),
                server.kem_pub,
                b"deterministic-payload".to_vec(),
                &WA_CONN_HEADER,
                &mut rng,
            )
            .unwrap();
            ik.into_client_hello(&mut rng).unwrap().0
        };

        // Ephemeral, encapsulation coins and the KEM ephemeral seed all come
        // from the injected RNG: same seed, same wire bytes.
        assert_eq!(hello(42), hello(42));
        assert_ne!(hello(42), hello(43));
    }

    #[test]
    fn xxkem_fs_round_trip_and_encrypted_transport() {
        let server = PqTestResponder::new();
        let client_static = KeyPair::generate(&mut rand::rng());
        let payload = b"xxkem-fs-login-payload".to_vec();

        let state = XxKemFsHandshakeState::new(
            client_static,
            payload.clone(),
            &WA_CONN_HEADER,
            NoiseCertPolicy::DangerSkipCertChainVerify,
            &mut rand::rng(),
        )
        .unwrap();
        let ch = state.build_client_hello().unwrap();
        let (sh, server_nh, server_eph) =
            server.respond_xx(NOISE_PATTERN_XXKEM_FS, &ch, &WA_CONN_HEADER);

        let cf = state.into_client_finish(&sh, &mut rand::rng()).unwrap();
        let (server_write, server_read, got_payload) =
            server.finish_xx(server_nh, &server_eph, cf.message());
        let outcome = cf.finish().unwrap();

        assert_eq!(got_payload, payload);
        assert_eq!(outcome.server_static_pub, server.server_static_pub());
        assert_eq!(outcome.server_mlkem512_pub, server.kem_pub);
        assert!(outcome.server_cert_chain.is_none());
        assert_transport_round_trip(
            &outcome.write_cipher,
            &outcome.read_cipher,
            &server_write,
            &server_read,
        );
    }

    #[test]
    fn ikkem_fs_round_trip_and_encrypted_transport() {
        let server = PqTestResponder::new();
        let client_static = KeyPair::generate(&mut rand::rng());
        let payload = b"ikkem-fs-0rtt-payload".to_vec();

        let ik = IkKemFsHandshakeState::new(
            client_static,
            server.server_static_pub(),
            server.kem_pub,
            payload.clone(),
            &WA_CONN_HEADER,
            &mut rand::rng(),
        )
        .unwrap();
        let (ch, awaiting) = ik.into_client_hello(&mut rand::rng()).unwrap();
        let (sh, server_write, server_read, got_payload) =
            server.respond_ikkem_fs(&ch, &WA_CONN_HEADER).unwrap();

        assert_eq!(got_payload, payload);
        let outcome = match awaiting.read_server_hello(&sh).unwrap() {
            IkKemFsServerHelloOutcome::Continue(ok) => ok,
            IkKemFsServerHelloOutcome::Fallback(_) => {
                panic!("matching server keys must accept IKkem-FS")
            }
        };
        assert_transport_round_trip(
            &outcome.write_cipher,
            &outcome.read_cipher,
            &server_write,
            &server_read,
        );
    }

    // Twin of `ikkem_fs_falls_back_when_only_mlkem_key_rotated` below. That
    // one runs under Miri, so this rotation variant is ignored there.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn ikkem_fs_falls_back_to_xxkem_fs_fallback_on_rotated_keys() {
        let stale_server = PqTestResponder::new();
        let current_server = PqTestResponder::new();
        let client_static = KeyPair::generate(&mut rand::rng());
        let payload = b"fallback-payload".to_vec();

        let ik = IkKemFsHandshakeState::new(
            client_static,
            stale_server.server_static_pub(),
            stale_server.kem_pub,
            payload.clone(),
            &WA_CONN_HEADER,
            &mut rand::rng(),
        )
        .unwrap();
        let (ch, awaiting) = ik.into_client_hello(&mut rand::rng()).unwrap();

        // Current server cannot decrypt IKkem-FS -> responds with XXkem-FSfallback.
        assert!(
            current_server
                .respond_ikkem_fs(&ch, &WA_CONN_HEADER)
                .is_err()
        );
        let (sh, server_nh, server_eph) =
            current_server.respond_xx(NOISE_PATTERN_XXKEM_FS_FALLBACK, &ch, &WA_CONN_HEADER);

        let inputs = match awaiting.read_server_hello(&sh).unwrap() {
            IkKemFsServerHelloOutcome::Fallback(inputs) => *inputs,
            IkKemFsServerHelloOutcome::Continue(_) => {
                panic!("stale keys must trigger XXkem-FSfallback")
            }
        };

        let fb = XxKemFsFallbackHandshakeState::from_ik_failure(
            inputs,
            &WA_CONN_HEADER,
            NoiseCertPolicy::DangerSkipCertChainVerify,
        )
        .unwrap();
        let cf = fb.into_client_finish(&mut rand::rng()).unwrap();
        let (server_write, server_read, got_payload) =
            current_server.finish_xx(server_nh, &server_eph, cf.message());
        let outcome = cf.finish().unwrap();

        assert_eq!(got_payload, payload);
        assert_eq!(
            outcome.server_static_pub,
            current_server.server_static_pub()
        );
        assert_eq!(outcome.server_mlkem512_pub, current_server.kem_pub);
        assert_transport_round_trip(
            &outcome.write_cipher,
            &outcome.read_cipher,
            &server_write,
            &server_read,
        );
    }

    #[test]
    fn ikkem_fs_falls_back_when_only_mlkem_key_rotated() {
        let current_server = PqTestResponder::new();
        let (_, stale_kem_pub) = generate_ephemeral_mlkem512(&mut rand::rng());
        let client_static = KeyPair::generate(&mut rand::rng());
        let payload = b"kem-rotated-payload".to_vec();

        let ik = IkKemFsHandshakeState::new(
            client_static,
            current_server.server_static_pub(),
            stale_kem_pub,
            payload.clone(),
            &WA_CONN_HEADER,
            &mut rand::rng(),
        )
        .unwrap();
        let (ch, awaiting) = ik.into_client_hello(&mut rand::rng()).unwrap();
        assert!(
            current_server
                .respond_ikkem_fs(&ch, &WA_CONN_HEADER)
                .is_err()
        );

        let (sh, server_nh, server_eph) =
            current_server.respond_xx(NOISE_PATTERN_XXKEM_FS_FALLBACK, &ch, &WA_CONN_HEADER);
        let inputs = match awaiting.read_server_hello(&sh).unwrap() {
            IkKemFsServerHelloOutcome::Fallback(inputs) => *inputs,
            IkKemFsServerHelloOutcome::Continue(_) => {
                panic!("rotated ML-KEM key must trigger XXkem-FSfallback")
            }
        };
        let fb = XxKemFsFallbackHandshakeState::from_ik_failure(
            inputs,
            &WA_CONN_HEADER,
            NoiseCertPolicy::DangerSkipCertChainVerify,
        )
        .unwrap();
        let cf = fb.into_client_finish(&mut rand::rng()).unwrap();
        let (server_write, server_read, got_payload) =
            current_server.finish_xx(server_nh, &server_eph, cf.message());
        let outcome = cf.finish().unwrap();
        assert_eq!(got_payload, payload);
        assert_eq!(outcome.server_mlkem512_pub, current_server.kem_pub);
        assert_transport_round_trip(
            &outcome.write_cipher,
            &outcome.read_cipher,
            &server_write,
            &server_read,
        );
    }

    #[test]
    fn xxkem_fs_second_read_is_rejected_and_first_finish_still_matches_server() {
        let server = PqTestResponder::new();
        let client_static = KeyPair::generate(&mut rand::rng());
        let payload = b"xxkem-fs-login-payload".to_vec();

        let mut state = XxKemFsHandshakeState::new(
            client_static,
            payload.clone(),
            &WA_CONN_HEADER,
            NoiseCertPolicy::DangerSkipCertChainVerify,
            &mut rand::rng(),
        )
        .unwrap();
        let ch = state.build_client_hello().unwrap();
        let (sh, server_nh, server_eph) =
            server.respond_xx(NOISE_PATTERN_XXKEM_FS, &ch, &WA_CONN_HEADER);

        let cf_bytes = state
            .read_server_hello_and_build_client_finish(&sh, &mut rand::rng())
            .unwrap();
        let err = state
            .read_server_hello_and_build_client_finish(&sh, &mut rand::rng())
            .unwrap_err();
        assert!(
            matches!(err, HandshakeError::Crypto(_)),
            "second read must be rejected before touching the transcript, got: {err:?}"
        );

        let (server_write, server_read, got_payload) =
            server.finish_xx(server_nh, &server_eph, &cf_bytes);
        assert_eq!(got_payload, payload);
        let outcome = state.finish().unwrap();
        assert_transport_round_trip(
            &outcome.write_cipher,
            &outcome.read_cipher,
            &server_write,
            &server_read,
        );
    }

    #[test]
    fn xxkem_fs_failed_read_is_terminal() {
        let server = PqTestResponder::new();
        let client_static = KeyPair::generate(&mut rand::rng());

        let mut state = XxKemFsHandshakeState::new(
            client_static,
            b"payload".to_vec(),
            &WA_CONN_HEADER,
            NoiseCertPolicy::DangerSkipCertChainVerify,
            &mut rand::rng(),
        )
        .unwrap();
        let ch = state.build_client_hello().unwrap();
        let (sh, _, _) = server.respond_xx(NOISE_PATTERN_XXKEM_FS, &ch, &WA_CONN_HEADER);

        assert!(
            state
                .read_server_hello_and_build_client_finish(&[0xff], &mut rand::rng())
                .is_err()
        );
        let err = state
            .read_server_hello_and_build_client_finish(&sh, &mut rand::rng())
            .unwrap_err();
        assert!(
            matches!(err, HandshakeError::Crypto(_)),
            "read after a failed read must be rejected, got: {err:?}"
        );
        assert!(matches!(
            state.finish(),
            Err(HandshakeError::IncompleteResponse)
        ));
    }

    #[test]
    fn ikkem_fs_read_before_client_hello_is_rejected_even_when_server_would_fallback() {
        let client_static = KeyPair::generate(&mut rand::rng());

        let mut sh_body = wa::handshake_message::ServerHello::default();
        sh_body.ephemeral = Some(vec![0xAA; 32]);
        sh_body.r#static = Some(vec![0xBB; 48]);
        let mut sh = HandshakeMessage::default();
        sh.server_hello = MessageField::some(sh_body);
        let sh_bytes = waproto::codec::handshake_message_to_vec(&sh);

        let state = IkKemFsHandshakeState::new(
            client_static,
            [0x11; 32],
            [0x22; MLKEM512_PUBLIC_KEY_LEN],
            b"x".to_vec(),
            &WA_CONN_HEADER,
            &mut rand::rng(),
        )
        .unwrap();
        let err = match state.read_server_hello(&sh_bytes) {
            Ok(_) => panic!("read before build must fail"),
            Err(err) => err,
        };
        assert!(
            matches!(err, HandshakeError::Crypto(_)),
            "read before build must not select fallback, got: {err:?}"
        );
    }

    #[test]
    fn ikkem_fs_failed_build_releases_the_ephemeral_kem_key() {
        let server = PqTestResponder::new();
        let mut state = IkKemFsHandshakeState::new(
            KeyPair::generate(&mut rand::rng()),
            [0; 32],
            server.kem_pub,
            b"payload".to_vec(),
            &WA_CONN_HEADER,
            &mut rand::rng(),
        )
        .unwrap();

        assert!(matches!(
            state.build_client_hello(&mut rand::rng()),
            Err(HandshakeError::Crypto(_))
        ));
        assert!(state.ephemeral_kem_priv.is_none());
        assert!(state.client_hello_failed);
    }

    #[test]
    fn ikkem_fs_second_client_hello_build_is_rejected() {
        let server = PqTestResponder::new();
        let client_static = KeyPair::generate(&mut rand::rng());

        let mut state = IkKemFsHandshakeState::new(
            client_static,
            server.server_static_pub(),
            server.kem_pub,
            b"x".to_vec(),
            &WA_CONN_HEADER,
            &mut rand::rng(),
        )
        .unwrap();
        state.build_client_hello(&mut rand::rng()).unwrap();
        let err = state.build_client_hello(&mut rand::rng()).unwrap_err();
        assert!(
            matches!(err, HandshakeError::Crypto(_)),
            "second build must be rejected, got: {err:?}"
        );
    }

    #[test]
    fn xxkem_fs_fallback_second_build_is_rejected_and_first_finish_still_matches() {
        let current_server = PqTestResponder::new();
        let (_, stale_kem_pub) = generate_ephemeral_mlkem512(&mut rand::rng());
        let client_static = KeyPair::generate(&mut rand::rng());
        let payload = b"kem-rotated-payload".to_vec();

        let ik = IkKemFsHandshakeState::new(
            client_static,
            current_server.server_static_pub(),
            stale_kem_pub,
            payload.clone(),
            &WA_CONN_HEADER,
            &mut rand::rng(),
        )
        .unwrap();
        let (ch, awaiting) = ik.into_client_hello(&mut rand::rng()).unwrap();
        assert!(
            current_server
                .respond_ikkem_fs(&ch, &WA_CONN_HEADER)
                .is_err()
        );

        let (sh, server_nh, server_eph) =
            current_server.respond_xx(NOISE_PATTERN_XXKEM_FS_FALLBACK, &ch, &WA_CONN_HEADER);
        let inputs = match awaiting.read_server_hello(&sh).unwrap() {
            IkKemFsServerHelloOutcome::Fallback(inputs) => *inputs,
            IkKemFsServerHelloOutcome::Continue(_) => panic!("expected Fallback"),
        };
        let mut fb = XxKemFsFallbackHandshakeState::from_ik_failure(
            inputs,
            &WA_CONN_HEADER,
            NoiseCertPolicy::DangerSkipCertChainVerify,
        )
        .unwrap();

        let cf_bytes = fb.build_client_finish(&mut rand::rng()).unwrap();
        let err = fb.build_client_finish(&mut rand::rng()).unwrap_err();
        assert!(
            matches!(err, HandshakeError::Crypto(_)),
            "second build must be rejected before touching the transcript, got: {err:?}"
        );

        let (server_write, server_read, got_payload) =
            current_server.finish_xx(server_nh, &server_eph, &cf_bytes);
        assert_eq!(got_payload, payload);
        let outcome = fb.finish().unwrap();
        assert_transport_round_trip(
            &outcome.write_cipher,
            &outcome.read_cipher,
            &server_write,
            &server_read,
        );
    }

    // Independent FIPS 203 known answers: RustCrypto `ml-kem` 0.3.7
    // (`DecapsulationKey::from_seed`, `encapsulate_deterministic`), generated
    // with seed bytes 0x00..0x3f and encapsulation randomness [0x07; 32].
    // Hashes pin the 800-byte public key and 768-byte ciphertext without
    // embedding either in full.
    #[test]
    fn mlkem512_matches_independent_fips203_vectors() {
        use sha2::{Digest, Sha256};

        let mut seed = [0u8; 64];
        for (i, v) in seed.iter_mut().enumerate() {
            *v = u8::try_from(i).unwrap();
        }
        let (_sk, pk) = generate_ephemeral_mlkem512_from_seed(seed);
        assert_eq!(
            Sha256::digest(pk).as_slice(),
            &[
                0x3a, 0xe2, 0x68, 0xdc, 0xcc, 0x54, 0x56, 0xac, 0x0d, 0x0f, 0x9b, 0x39, 0x25, 0x7d,
                0xc4, 0x8f, 0xe0, 0x81, 0x38, 0x3b, 0x97, 0xc4, 0x00, 0x51, 0x2d, 0x71, 0x2b, 0x73,
                0x97, 0x62, 0xda, 0xee
            ][..],
            "ML-KEM-512 public key for seed 0x00..0x3f must match the independent vector"
        );

        let (ct, ss) =
            encapsulate_mlkem512_with_randomness(&pk, [0x07; MLKEM512_SHARED_SECRET_LEN]).unwrap();
        assert_eq!(
            Sha256::digest(ct).as_slice(),
            &[
                0x94, 0x15, 0x7c, 0xd9, 0xd5, 0x3f, 0xd5, 0xf9, 0x4b, 0xdf, 0x8a, 0x4d, 0xca, 0xa7,
                0xfa, 0x81, 0x21, 0x63, 0x1d, 0x7d, 0x44, 0x1c, 0xfd, 0x6d, 0x94, 0xba, 0x18, 0x2a,
                0x2e, 0x57, 0x06, 0x9b
            ][..],
            "ML-KEM-512 ciphertext for randomness [0x07; 32] must match the independent vector"
        );
        assert_eq!(
            Sha256::digest(&ss[..]).as_slice(),
            &[
                0x15, 0xe5, 0x94, 0x10, 0x4f, 0x75, 0x42, 0xc1, 0x68, 0xbd, 0x72, 0x73, 0xa7, 0x29,
                0xb6, 0xf2, 0xae, 0x40, 0xcc, 0x7d, 0xe7, 0x20, 0xc0, 0x36, 0xae, 0xde, 0x25, 0x43,
                0x2e, 0x42, 0x38, 0xe2
            ][..],
            "ML-KEM-512 shared secret must match the independent vector"
        );
    }

    // The selected backend and the RustCrypto fallback must agree byte for
    // byte with libcrux portable (test-only reference), including implicit
    // rejection of a tampered ciphertext. Sixteen cases through both
    // backends takes minutes under Miri's interpreter, so it is ignored
    // there. The handshakes and FIPS vectors above still run the selected
    // backend under Miri, and the native run covers the agreement itself.
    #[cfg(target_arch = "x86_64")]
    #[test]
    #[cfg_attr(miri, ignore)]
    fn portable_and_native_agree_on_keys_ciphertexts_and_implicit_rejection() {
        use libcrux_ml_kem::mlkem512::portable as reference;

        for case in 0..16u8 {
            let seed: [u8; MLKEM512_SEED_LEN] =
                std::array::from_fn(|i| case.wrapping_add((i as u8).wrapping_mul(53)));
            let (private, public) = reference::generate_key_pair(seed).into_parts();
            let private = ExpandedPrivateKey(private);
            let (ephemeral, selected_public) = generate_ephemeral_mlkem512_from_seed(seed);
            assert_eq!(selected_public, *public.as_slice());
            assert_eq!(portable::public_key(&seed), selected_public);

            let coins = [case.wrapping_mul(29); MLKEM512_SHARED_SECRET_LEN];
            let (ciphertext, expected) = reference::encapsulate(&public, coins);
            let (selected, sent) =
                encapsulate_mlkem512_with_randomness(&selected_public, coins).unwrap();
            let (fallback, shared) =
                portable::encapsulate_with_randomness(&selected_public, coins).unwrap();
            assert_eq!(selected, *ciphertext.as_slice());
            assert_eq!(fallback, selected);
            assert!(*sent == expected && *shared == expected);
            assert!(*ephemeral.decapsulate(&fallback) == expected);
            assert!(*portable::decapsulate(&seed, ciphertext.as_slice()) == expected);

            let mut changed = *ciphertext.as_slice();
            changed[usize::from(case) * (MLKEM512_CIPHERTEXT_LEN - 1) / 15] ^= 1 << (case % 8);
            let rejected = reference::decapsulate(&private.0, &MlKem512Ciphertext::from(&changed));
            assert!(rejected != expected);
            assert!(*ephemeral.decapsulate(&changed) == rejected);
            assert!(*portable::decapsulate(&seed, &changed) == rejected);
        }
    }

    #[test]
    fn invalid_public_key_is_rejected_before_encapsulation() {
        let mut key = [0u8; MLKEM512_PUBLIC_KEY_LEN];
        // First 12-bit coefficient is q, then q - 1.
        key[..2].copy_from_slice(&3329u16.to_le_bytes());
        assert!(matches!(
            encapsulate_mlkem512(&key, &mut rand::rng()),
            Err(HandshakeError::Crypto(_))
        ));
        #[cfg(target_arch = "x86_64")]
        assert!(matches!(
            portable::encapsulate(&key, &mut rand::rng()),
            Err(HandshakeError::Crypto(_))
        ));
        key[0] -= 1;
        assert!(encapsulate_mlkem512(&key, &mut rand::rng()).is_ok());
    }

    #[test]
    fn pq_client_tlvs_have_exact_wire_headers() {
        let ct_tlv = encode_pq_ik_client_ciphertext_tlv(&[0xAB; MLKEM512_CIPHERTEXT_LEN]);
        assert_eq!(ct_tlv.len(), IK_CIPHERTEXT_TLV_LEN);
        assert_eq!(&ct_tlv[..3], &[0x01, 0x03, 0x00]);
        assert!(ct_tlv[3..].iter().all(|&b| b == 0xAB));

        let eph_tlv = encode_pq_ik_client_ephemeral_tlv(&[0xCD; IK_EPHEMERAL_PAYLOAD_LEN]);
        assert_eq!(eph_tlv.len(), IK_EPHEMERAL_TLV_LEN);
        assert_eq!(&eph_tlv[..3], &[0x03, 0x03, 0x22]);
        assert!(eph_tlv[3..].iter().all(|&b| b == 0xCD));
    }

    #[test]
    fn pq_tlv_parsers_reject_malformed_inputs() {
        // Too short
        assert!(parse_pq_server_hello_payload(&[0u8; PQ_SERVER_HELLO_TLV_PREFIX_LEN]).is_err());

        // Wrong tag 0x0a (classical CertChain without TLV)
        let mut bad_tag = vec![0u8; PQ_SERVER_HELLO_TLV_PREFIX_LEN + 8];
        bad_tag[0] = 0x0a;
        assert!(parse_pq_server_hello_payload(&bad_tag).is_err());

        // Wrong server ciphertext TLV tag / length
        let mut bad_ct = vec![0u8; IK_CIPHERTEXT_TLV_LEN];
        bad_ct[0] = 0x01;
        bad_ct[1..3].copy_from_slice(&(MLKEM512_CIPHERTEXT_LEN as u16).to_be_bytes());
        assert!(decode_pq_ik_server_ciphertext_tlv(&bad_ct).is_err());
        assert!(decode_pq_ik_server_ciphertext_tlv(&bad_ct[..IK_CIPHERTEXT_TLV_LEN - 1]).is_err());
    }

    // Recorded offline from the pinned Python reference implementation.
    // Provenance, fixture layout and limits live in
    // tests/fixtures/NOTICE-pq-python-reference.md. The standalone
    // XXkem-FS pattern has no reference transcript there, so only its
    // protocol name hash is pinned below.
    fn fixture_sections(data: &[u8]) -> Vec<&[u8]> {
        let mut sections = Vec::new();
        let mut pos = 0;
        while pos < data.len() {
            let len = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
            pos += 4;
            sections.push(&data[pos..pos + len]);
            pos += len;
        }
        sections
    }

    fn section_array<const N: usize>(section: &[u8]) -> [u8; N] {
        section
            .try_into()
            .expect("fixture section has fixed length")
    }

    fn fixed_keypair(private_bytes: &[u8; 32]) -> KeyPair {
        use wacore_libsignal::protocol::PrivateKey;
        let private = PrivateKey::deserialize(private_bytes).unwrap();
        let public = private.public_key().unwrap();
        KeyPair::new(public, private)
    }

    fn kem_priv_from_fixture(bytes: &[u8]) -> EphemeralKemPrivateKey {
        EphemeralKemPrivateKey::Expanded(Box::new(ExpandedPrivateKey(
            MlKem512PrivateKey::try_from(bytes).expect("fixture ML-KEM-512 private key length"),
        )))
    }

    #[test]
    fn pq_pattern_names_match_pinned_reference_init_hashes() {
        // Noise section 5.2 hashes names longer than HASHLEN before mixing
        // in the WA6 prologue. These hashes were computed with hashlib.
        // The reference names IK and fallback; the XX name comes from this PR.
        let cases: [(&str, [u8; 32]); 3] = [
            (
                NOISE_PATTERN_XXKEM_FS,
                [
                    0xb2, 0x49, 0xa5, 0x14, 0xf3, 0x9c, 0x57, 0x49, 0xb5, 0x2c, 0x93, 0x24, 0x7a,
                    0x3d, 0x7d, 0x18, 0x2b, 0xe7, 0x4a, 0x19, 0xa6, 0x06, 0x20, 0xa2, 0x7f, 0xcf,
                    0x44, 0xc6, 0x27, 0xf0, 0x43, 0x39,
                ],
            ),
            (
                NOISE_PATTERN_IKKEM_FS,
                [
                    0xab, 0x86, 0x6a, 0xd4, 0x44, 0x1c, 0x74, 0x5b, 0xc0, 0x9d, 0x2a, 0x14, 0x76,
                    0x83, 0xc1, 0xa7, 0x23, 0xe4, 0xc7, 0x30, 0xe7, 0x80, 0xf9, 0x18, 0x7c, 0x9d,
                    0x49, 0x24, 0x54, 0x6b, 0xad, 0xf0,
                ],
            ),
            (
                NOISE_PATTERN_XXKEM_FS_FALLBACK,
                [
                    0x10, 0x67, 0x6a, 0xd1, 0xdb, 0x3d, 0xe7, 0xbf, 0x6f, 0xe8, 0x91, 0xeb, 0x7a,
                    0xcf, 0x91, 0x7b, 0x73, 0x6c, 0xee, 0x44, 0xbc, 0x6d, 0xa0, 0xef, 0xf9, 0xc8,
                    0xb4, 0x40, 0xa0, 0x95, 0x2c, 0xfa,
                ],
            ),
        ];
        for (pattern, expected) in cases {
            let noise = NoiseHandshake::new(pattern, &WA_CONN_HEADER).unwrap();
            assert_eq!(
                noise.hash().as_slice(),
                &expected[..],
                "protocol name hash must stay pinned for {pattern:?}"
            );
        }
    }

    #[test]
    fn ikkem_fs_matches_pinned_python_reference_vector() {
        let data = include_bytes!("../tests/fixtures/pq_ikkem_fs_python_ref.bin");
        let s = fixture_sections(data);
        assert_eq!(s.len(), 13);
        let client_payload = b"independent-ik-payload";
        let client_static_kp = fixed_keypair(&section_array::<32>(s[0]));
        let client_eph_kp = fixed_keypair(&section_array::<32>(s[1]));
        let server_static_pub = section_array::<32>(s[4]);
        let server_mlkem512_pub = section_array::<800>(s[5]);
        let client_fs_pub = section_array::<800>(s[8]);

        let msg = waproto::codec::handshake_message_decode(s[9]).unwrap();
        let ch = msg.client_hello.into_option().unwrap();
        let ce_pub: [u8; 32] = ch.ephemeral.clone().unwrap().try_into().unwrap();
        assert_eq!(ce_pub, *client_eph_kp.public_key.public_key_bytes());
        let ext_ct = ch.extended_ciphertext.clone().unwrap();
        assert_eq!(ext_ct[0], TLV_TAG_CLIENT_IK_CIPHERTEXT);
        let ct1: [u8; MLKEM512_CIPHERTEXT_LEN] = ext_ct[3..].try_into().unwrap();
        let eph_tlv = ch.extended_ephemeral.clone().unwrap();
        assert_eq!(eph_tlv.len(), IK_EPHEMERAL_TLV_LEN);
        assert_eq!(eph_tlv[0], TLV_TAG_CLIENT_IK_EPHEMERAL);
        let eph_payload = &eph_tlv[3..];
        assert_eq!(&eph_payload[..2], &CLIENT_KEM_EPHEMERAL_PREFIX);
        assert_eq!(&eph_payload[2..], &client_fs_pub[..]);

        // Advance the transcript through the recorded ClientHello. The
        // order follows the reference transcript events for IKkem-FS.
        let mut noise = NoiseHandshake::new(NOISE_PATTERN_IKKEM_FS, &WA_CONN_HEADER).unwrap();
        noise.authenticate(&server_static_pub);
        noise.authenticate(&ce_pub);
        let ss1 = kem_priv_from_fixture(s[6]).decapsulate(&ct1);
        noise.authenticate(&ct1);
        noise.mix_into_key(&ss1[..]).unwrap();
        drop(ss1);
        noise.authenticate(eph_payload);
        noise
            .mix_shared_secret(client_eph_kp.private_key.serialize(), &server_static_pub)
            .unwrap();
        let mut combined = client_static_kp
            .public_key
            .public_key_bytes()
            .as_slice()
            .to_vec();
        combined.extend_from_slice(client_payload);
        let rebuilt = noise.encrypt(&combined).unwrap();
        assert_eq!(
            rebuilt,
            ch.payload.clone().unwrap(),
            "recorded ClientHello payload must rebuild byte for byte"
        );
        noise
            .mix_shared_secret(client_static_kp.private_key.serialize(), &server_static_pub)
            .unwrap();

        let state = IkKemFsHandshakeState {
            noise,
            ephemeral_kp: client_eph_kp,
            ephemeral_kem_priv: Some(kem_priv_from_fixture(s[7])),
            static_kp: client_static_kp,
            server_static_pub,
            server_mlkem512_pub,
            payload: client_payload.to_vec(),
            client_hello_failed: false,
        };
        let outcome = match state.read_server_hello(s[10]).unwrap() {
            IkKemFsServerHelloOutcome::Continue(ok) => ok,
            IkKemFsServerHelloOutcome::Fallback(_) => panic!("recorded IK ServerHello must accept"),
        };
        assert_eq!(
            outcome
                .write_cipher
                .encrypt_with_counter(0, b"pq independent client transport")
                .unwrap(),
            s[11],
            "client transport key must match the pinned Python responder"
        );
        let mut server_ct = s[12].to_vec();
        outcome
            .read_cipher
            .decrypt_in_place_with_counter(0, &mut server_ct)
            .unwrap();
        assert_eq!(server_ct.as_slice(), b"pq independent server transport");
    }

    #[test]
    fn xxkem_fs_fallback_matches_pinned_python_reference_vector() {
        let data = include_bytes!("../tests/fixtures/pq_xxkem_fs_fallback_python_ref.bin");
        let s = fixture_sections(data);
        assert_eq!(s.len(), 8);
        let client_payload = b"independent-fallback-payload";
        let client_static_kp = fixed_keypair(&section_array::<32>(s[0]));
        let client_eph_kp = fixed_keypair(&section_array::<32>(s[1]));
        let server_static_kp = fixed_keypair(&section_array::<32>(s[2]));
        let server_eph_kp = fixed_keypair(&section_array::<32>(s[3]));
        let server_static_pub = section_array::<32>(s[4]);
        let server_mlkem512_pub = section_array::<800>(s[5]);
        assert_eq!(
            *server_static_kp.public_key.public_key_bytes(),
            server_static_pub
        );

        let inputs = IkKemFsFallbackInputs {
            ephemeral_kp: client_eph_kp.clone(),
            static_kp: client_static_kp.clone(),
            client_payload: client_payload.to_vec(),
            server_hello_bytes: s[7].to_vec(),
        };
        let fb = XxKemFsFallbackHandshakeState::from_ik_failure(
            inputs,
            &WA_CONN_HEADER,
            NoiseCertPolicy::DangerSkipCertChainVerify,
        )
        .unwrap();
        let cf = fb.into_client_finish(&mut rand::rng()).unwrap();
        let client_finish_bytes = cf.message().to_vec();

        // Responder continuation in the reference _fallback order. A wrong
        // order in the production code fails the recorded ServerHello
        // decryptions below before this point.
        let (se_pub_raw, enc_static, enc_payload) =
            HandshakeUtils::parse_server_hello(s[7]).unwrap();
        let se_pub: [u8; 32] = se_pub_raw.try_into().unwrap();
        assert_eq!(se_pub, *server_eph_kp.public_key.public_key_bytes());
        let ce_pub: [u8; 32] = *client_eph_kp.public_key.public_key_bytes();
        let mut nh = NoiseHandshake::new(NOISE_PATTERN_XXKEM_FS_FALLBACK, &WA_CONN_HEADER).unwrap();
        nh.authenticate(&ce_pub);
        nh.authenticate(&se_pub);
        nh.mix_shared_secret(server_eph_kp.private_key.serialize(), &ce_pub)
            .unwrap();
        let decrypted_static = nh.decrypt(&enc_static).unwrap();
        assert_eq!(decrypted_static.as_slice(), &server_static_pub[..]);
        nh.mix_shared_secret(server_static_kp.private_key.serialize(), &ce_pub)
            .unwrap();
        let decrypted_payload = nh.decrypt(&enc_payload).unwrap();
        let (mlkem_pub, cert) = parse_pq_server_hello_payload(&decrypted_payload).unwrap();
        assert_eq!(mlkem_pub, server_mlkem512_pub);
        assert!(!cert.is_empty());

        let msg = waproto::codec::handshake_message_decode(&client_finish_bytes).unwrap();
        let finish = msg.client_finish.into_option().unwrap();
        let ct: [u8; MLKEM512_CIPHERTEXT_LEN] =
            finish.extended_ciphertext.unwrap().try_into().unwrap();
        let ss = kem_priv_from_fixture(s[6]).decapsulate(&ct);
        nh.authenticate(&ct);
        nh.mix_into_key(&ss[..]).unwrap();
        drop(ss);
        let cs: [u8; 32] = nh
            .decrypt(&finish.r#static.clone().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(cs, *client_static_kp.public_key.public_key_bytes());
        nh.mix_shared_secret(server_eph_kp.private_key.serialize(), &cs)
            .unwrap();
        let payload = nh.decrypt(&finish.payload.clone().unwrap()).unwrap();
        assert_eq!(payload.as_slice(), client_payload);
        let (client_write, client_read) = nh.finish().unwrap();
        let (server_write, server_read) = (client_read, client_write);

        let outcome = cf.finish().unwrap();
        assert_eq!(outcome.server_static_pub, server_static_pub);
        assert_eq!(outcome.server_mlkem512_pub, server_mlkem512_pub);
        assert_transport_round_trip(
            &outcome.write_cipher,
            &outcome.read_cipher,
            &server_write,
            &server_read,
        );
    }
}
