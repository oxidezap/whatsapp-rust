//! Role-typed byte strings: values that share a width or a `Vec<u8>`
//! representation but must never be swapped for one another.
//!
//! Every type here is `#[repr(transparent)]` over its raw representation, so
//! layout, size and alignment are identical to the bytes it replaces and the
//! conversion at a wire/storage boundary is free. There is deliberately no
//! `Deref` to the raw bytes: reading the material is an explicit `as_bytes` /
//! `as_slice` call at the boundary that needs it, which is also where a
//! reviewer can check the role is the right one. Secret roles redact their
//! `Debug` output; public roles (hashes, signatures, public keys) print
//! their bytes like the arrays they replace.
//!
//! Serde is transparent: each type serializes exactly as the `[u8; N]` or
//! `Vec<u8>` it replaces, so persisted records written before this typing
//! keep decoding byte for byte.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

macro_rules! fixed_role {
    ($(#[$meta:meta])* $name:ident, $len:expr, redacted) => {
        fixed_role!(@common $(#[$meta])* $name, $len);
        impl core::fmt::Debug for $name {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str(concat!(stringify!($name), "([redacted])"))
            }
        }
    };
    ($(#[$meta:meta])* $name:ident, $len:expr, debug) => {
        fixed_role!(@common $(#[$meta])* $name, $len);
        impl core::fmt::Debug for $name {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.debug_tuple(stringify!($name)).field(&self.0).finish()
            }
        }
    };
    (@common $(#[$meta:meta])* $name:ident, $len:expr) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[repr(transparent)]
        pub struct $name([u8; $len]);

        const _: () = assert!(core::mem::size_of::<$name>() == $len);
        const _: () = assert!(core::mem::align_of::<$name>() == 1);

        impl $name {
            pub const fn from_bytes(bytes: [u8; $len]) -> Self {
                Self(bytes)
            }

            pub const fn as_bytes(&self) -> &[u8; $len] {
                &self.0
            }

            pub const fn into_bytes(self) -> [u8; $len] {
                self.0
            }

            pub fn as_mut_bytes(&mut self) -> &mut [u8; $len] {
                &mut self.0
            }
        }

        impl crate::stats::HeapSize for $name {
            fn heap_bytes(&self) -> usize {
                0
            }
        }

        impl zeroize::Zeroize for $name {
            fn zeroize(&mut self) {
                self.0.zeroize();
            }
        }

        impl AsRef<[u8]> for $name {
            fn as_ref(&self) -> &[u8] {
                &self.0
            }
        }

        impl From<[u8; $len]> for $name {
            fn from(bytes: [u8; $len]) -> Self {
                Self(bytes)
            }
        }

        impl TryFrom<&[u8]> for $name {
            type Error = core::array::TryFromSliceError;

            fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
                Ok(Self(bytes.try_into()?))
            }
        }

        impl TryFrom<Vec<u8>> for $name {
            type Error = core::array::TryFromSliceError;

            fn try_from(bytes: Vec<u8>) -> Result<Self, Self::Error> {
                Self::try_from(bytes.as_slice())
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                // BigArray is the representation the persisted `[u8; N]`
                // fields already used for N > 32, and a plain sequence for
                // smaller N; either way the bytes on disk do not change.
                serde_big_array::BigArray::serialize(&self.0, serializer)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                Ok(Self(serde_big_array::BigArray::deserialize(deserializer)?))
            }
        }
    };
}

macro_rules! vec_role {
    ($(#[$meta:meta])* $name:ident, redacted) => {
        vec_role!(@common $(#[$meta])* $name);
        impl core::fmt::Debug for $name {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                write!(f, "{}([redacted; {} bytes])", stringify!($name), self.0.len())
            }
        }
    };
    ($(#[$meta:meta])* $name:ident, debug) => {
        vec_role!(@common $(#[$meta])* $name);
        impl core::fmt::Debug for $name {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.debug_tuple(stringify!($name)).field(&self.0).finish()
            }
        }
    };
    (@common $(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[repr(transparent)]
        #[serde(transparent)]
        pub struct $name(Vec<u8>);

        const _: () = assert!(core::mem::size_of::<$name>() == core::mem::size_of::<Vec<u8>>());

        impl $name {
            pub fn from_vec(bytes: Vec<u8>) -> Self {
                Self(bytes)
            }

            pub fn as_slice(&self) -> &[u8] {
                &self.0
            }

            pub fn into_vec(self) -> Vec<u8> {
                self.0
            }

            pub fn len(&self) -> usize {
                self.0.len()
            }

            pub fn is_empty(&self) -> bool {
                self.0.is_empty()
            }

            pub fn capacity(&self) -> usize {
                self.0.capacity()
            }

            pub fn reserve(&mut self, additional: usize) {
                self.0.reserve(additional);
            }

            pub fn as_mut_slice(&mut self) -> &mut [u8] {
                &mut self.0
            }

            pub fn clear(&mut self) {
                self.0.clear();
            }

            pub fn extend_from_slice(&mut self, bytes: &[u8]) {
                self.0.extend_from_slice(bytes);
            }
        }

        impl crate::stats::HeapSize for $name {
            fn heap_bytes(&self) -> usize {
                self.0.capacity()
            }
        }

        impl zeroize::Zeroize for $name {
            fn zeroize(&mut self) {
                self.0.zeroize();
            }
        }

        impl AsRef<[u8]> for $name {
            fn as_ref(&self) -> &[u8] {
                &self.0
            }
        }

        impl core::borrow::Borrow<[u8]> for $name {
            fn borrow(&self) -> &[u8] {
                &self.0
            }
        }

        impl TryFrom<Vec<u8>> for $name {
            type Error = core::convert::Infallible;

            fn try_from(bytes: Vec<u8>) -> Result<Self, Self::Error> {
                Ok(Self(bytes))
            }
        }

        impl From<Vec<u8>> for $name {
            fn from(bytes: Vec<u8>) -> Self {
                Self(bytes)
            }
        }

        impl From<&[u8]> for $name {
            fn from(bytes: &[u8]) -> Self {
                Self(bytes.to_vec())
            }
        }
    };
}

fixed_role!(
    /// The ADV secret generated at pairing, shared with the primary device.
    /// Distinct from the identity/noise/signed-pre-key key pairs it is stored
    /// beside in `Device`, all of which also carry 32-byte halves.
    AdvSecretKey,
    32,
    redacted
);

fixed_role!(
    /// XEdDSA signature over the signed pre-key public key, made by the
    /// identity key. Travels beside the 32-byte public key it signs; the
    /// Kyber pre-key signature is [`KyberPreKeySignature`], not this type.
    SignedPreKeySignature,
    64,
    debug
);

fixed_role!(
    /// XEdDSA signature over a Kyber pre-key public key. Same width as
    /// [`SignedPreKeySignature`]; the two sign different key material and a
    /// swap only fails at verification time on the peer.
    KyberPreKeySignature,
    64,
    debug
);

fixed_role!(
    /// A raw Curve25519 identity public key without the Signal type byte, as
    /// carried by identity-change events and pre-key bundles. Distinct from
    /// a signed pre-key public key of the same width.
    IdentityKeyBytes,
    32,
    debug
);

fixed_role!(
    /// SHA-256 of a poll option name; the key server-side and encrypted
    /// tallies are indexed by. Produced by `crate::poll::compute_option_hash`.
    PollOptionHash,
    32,
    debug
);

fixed_role!(
    /// SHA-256 of the mobile registration environment, persisted with the
    /// mobile session binding. Distinct from [`MobileIdentityHash`], which
    /// it is stored beside.
    EnvironmentHash,
    32,
    debug
);

fixed_role!(
    /// Hash of the mobile identity material, persisted beside
    /// [`EnvironmentHash`] in the mobile session binding.
    MobileIdentityHash,
    32,
    debug
);

fixed_role!(
    /// Identifier of the companion installation bound to a mobile session.
    CompanionInstallationId,
    32,
    debug
);

fixed_role!(
    /// Static key material of a mobile session. Distinct from the identity
    /// and environment hashes stored in the same binding.
    MobileStaticKey,
    32,
    redacted
);

fixed_role!(
    /// Durable group sender-key retirement intent token, generated locally
    /// and recorded in the store so a forced rotation clears exactly the
    /// intent it recorded. Distinct from any stanza-carried group token.
    GroupRetirementToken,
    16,
    redacted
);

fixed_role!(
    /// AES-GCM IV of a shortcake (passkey) payload. Distinct from the
    /// encrypted payload it prefixes.
    ShortcakeIv,
    12,
    debug
);

fixed_role!(
    /// AES-128 cipher key of an SRTP session (E2E or HBH). Distinct from
    /// [`SrtpSalt`] and [`SrtpAuthKey`], derived beside it.
    SrtpCipherKey,
    16,
    redacted
);

fixed_role!(
    /// SRTP session salt. Distinct from [`SrtpCipherKey`] and
    /// [`SrtpAuthKey`], derived beside it.
    SrtpSalt,
    14,
    redacted
);

fixed_role!(
    /// HMAC-SHA1 auth key of an SRTP session. Distinct from
    /// [`SrtpCipherKey`] and [`SrtpSalt`], derived beside it.
    SrtpAuthKey,
    20,
    redacted
);

fixed_role!(
    /// Hop-by-hop SRTP master key, before libsrtp session expansion.
    /// Distinct from the expanded [`SrtpCipherKey`].
    HbhMasterKey,
    16,
    redacted
);

fixed_role!(
    /// Hop-by-hop SRTP master salt, before libsrtp session expansion.
    /// Distinct from the expanded [`SrtpSalt`].
    HbhMasterSalt,
    14,
    redacted
);

fixed_role!(
    /// Truncated hash of a LID user part, used to match LID/PN pairs without
    /// storing either in the clear. Distinct from [`PhoneHash`].
    LidHash,
    3,
    debug
);

fixed_role!(
    /// Truncated hash of a phone-number user part. Distinct from
    /// [`LidHash`], which it is always compared beside.
    PhoneHash,
    3,
    debug
);

vec_role!(
    /// Trusted-contact token issued by the server for one chat. A credential:
    /// it is presented on message sends and stored per chat.
    TcToken,
    redacted
);

vec_role!(
    /// NCT salt provisioned by the server via app-state or history sync.
    NctSalt,
    redacted
);

vec_role!(
    /// Edge routing info received from the server, replayed as a pre-intro
    /// before the Noise handshake on reconnect.
    EdgeRoutingInfo,
    debug
);

vec_role!(
    /// App-state sync key material (the master key expanded into the
    /// per-collection sub-keys). Distinct from its [`AppStateKeyFingerprint`].
    AppStateKeyData,
    redacted
);

vec_role!(
    /// Fingerprint identifying an app-state sync key without revealing it.
    AppStateKeyFingerprint,
    debug
);

vec_role!(
    /// Identifier of an app-state sync key, as carried in patch `key_id`
    /// fields. Distinct from the key material and its fingerprint.
    AppStateKeyId,
    debug
);

vec_role!(
    /// The decrypted call key of a VoIP call, from which the E2E SRTP and
    /// SFrame keys derive. Length is validated at engine construction; the
    /// type only separates the role from the relay credentials beside it.
    CallKey,
    redacted
);

vec_role!(
    /// Relay allocate token (STUN `RELAY-TOKEN`), indexed by `token_id`.
    /// Distinct from [`VoipAuthToken`], a different indexed token set.
    RelayToken,
    redacted
);

vec_role!(
    /// Relay endpoint auth token, indexed by `auth_token_id` and used to
    /// build the ICE ufrag. Distinct from [`RelayToken`]; may be empty when
    /// the offer carries no matching token.
    VoipAuthToken,
    redacted
);

vec_role!(
    /// Relay `<key>` used as the STUN MESSAGE-INTEGRITY key.
    VoipIntegrityKey,
    redacted
);

vec_role!(
    /// Hop-by-hop key seed from the relay stanza (30 bytes when valid),
    /// expanded into the HBH SRTP master key and salt.
    HbhKey,
    redacted
);

vec_role!(
    /// Relay key from the relay stanza, distinct from [`HbhKey`] and from
    /// the ASCII form the stanza also carries.
    RelayKey,
    redacted
);

vec_role!(
    /// WebAuthn credential identifier of a passkey assertion.
    CredentialId,
    debug
);

vec_role!(
    /// WebAuthn challenge of a passkey ceremony. Distinct from the
    /// credential id and the assertion JSON carried beside it.
    PasskeyChallenge,
    debug
);

vec_role!(
    /// Opaque receiver-side token (`<rcat>`) on a newsletter message,
    /// carried verbatim and never interpreted.
    NewsletterRcat,
    redacted
);

vec_role!(
    /// Streaming-media sidecar: per-chunk MACs that let a receiver verify a
    /// media download before it completes. Distinct from the media key and
    /// digests it travels beside in an upload result.
    StreamingSidecar,
    debug
);

vec_role!(
    /// Serialized `ADVSignedDeviceIdentity` protobuf identifying a companion
    /// device. Distinct from the signed key-index list beside it.
    DeviceIdentityBytes,
    debug
);

vec_role!(
    /// Serialized signed key-index list of a companion device.
    SignedKeyIndexBytes,
    debug
);

vec_role!(
    /// Kyber (ML-KEM) pre-key public key. Variable on the wire; distinct
    /// from the classic 32-byte signed pre-key public key.
    KyberPublicKey,
    debug
);

vec_role!(
    /// Hash of a pre-key bundle: 20 bytes (SHA-1, classic keys) or 32 bytes
    /// (SHA-256, classic and Kyber keys).
    PreKeyBundleHash,
    debug
);

vec_role!(
    /// JPEG thumbnail bytes of a media message. Distinct from the waveform
    /// and from the media payload itself.
    JpegThumbnail,
    debug
);

vec_role!(
    /// Audio waveform samples of a voice message.
    AudioWaveform,
    debug
);

vec_role!(
    /// Profile picture bytes (own, contact or group), as uploaded or
    /// downloaded through the picture IQ.
    ProfilePictureBytes,
    debug
);

vec_role!(
    /// Business certificate bytes from a business stanza.
    BusinessCertificateBytes,
    debug
);

fixed_role!(
    /// X25519 public key from the cached Noise server certificate. Distinct
    /// from the device noise/identity public keys stored beside it.
    NoiseCertKey,
    32,
    debug
);

vec_role!(
    /// Local base key identifying an active pairwise Signal session state.
    SignalBaseKey,
    redacted
);

fixed_role!(
    /// Raw Curve25519 signed pre-key public key. Distinct from
    /// [`IdentityKeyBytes`] and from the one-time pre-key public key.
    SignedPreKeyPublicKey,
    32,
    debug
);

fixed_role!(
    /// Raw Curve25519 one-time pre-key public key. Distinct from
    /// [`SignedPreKeyPublicKey`], which it travels beside in a bundle.
    OneTimePreKeyPublicKey,
    32,
    debug
);

vec_role!(
    /// Decrypted group-call epoch key (keygen v2), from which per-participant
    /// SRTP/SRTCP keys derive. Distinct from the 1:1 [`CallKey`].
    GroupEpochKey,
    redacted
);

vec_role!(
    /// Mobile registration context blob, which may contain credentials.
    /// Distinct from the checkpoint and primary-state blobs stored beside it
    /// in the mobile session binding.
    MobileRegistrationContext,
    redacted
);

vec_role!(
    /// Mobile registration checkpoint blob. Distinct from
    /// [`MobileRegistrationContext`] and [`MobilePrimaryState`].
    MobileRegistrationCheckpoint,
    redacted
);

vec_role!(
    /// Persisted mobile primary state blob. Distinct from
    /// [`MobileRegistrationContext`] and [`MobileRegistrationCheckpoint`].
    MobilePrimaryState,
    redacted
);

vec_role!(
    /// Padded DM plaintext encrypted to the recipient's devices. Distinct
    /// from [`OwnDevicesPlaintext`], built from the same encode beside it.
    RecipientPlaintext,
    redacted
);

vec_role!(
    /// Padded DM plaintext encrypted to our own other devices (the
    /// DeviceSentMessage wrap). Distinct from [`RecipientPlaintext`].
    OwnDevicesPlaintext,
    redacted
);

vec_role!(
    /// WebAuthn assertion JSON bytes for the `<webauthn_assertion>` node.
    /// Distinct from the raw [`CredentialId`] carried beside it.
    PasskeyAssertionJson,
    redacted
);

fixed_role!(
    /// SHA-256 of a prepared external-history payload, binding the retained
    /// upload descriptor to the exact history bytes. Distinct from the
    /// message and media-key hashes stored beside it in the bootstrap journal.
    HistoryPayloadHash,
    32,
    debug
);

fixed_role!(
    /// SHA-256 fingerprint of a history media key. Distinct from
    /// [`HistoryPayloadHash`] and [`BootstrapMessageHash`].
    MediaKeyFingerprint,
    32,
    debug
);

fixed_role!(
    /// SHA-256 of a bootstrap protocol message (history or app-state share).
    /// Distinct from [`HistoryPayloadHash`] and [`MediaKeyFingerprint`].
    BootstrapMessageHash,
    32,
    debug
);

fixed_role!(
    /// Pair-device PEM key material. Distinct from the ADV secret and
    /// companion Noise key it is derived beside.
    PairDevicePemKey,
    32,
    redacted
);

fixed_role!(
    /// Mobile registration server public key (trust anchor). Distinct from
    /// [`MobileNoiseRoot`], which it is configured beside.
    MobileRegistrationKey,
    32,
    debug
);

fixed_role!(
    /// Mobile Noise certificate root public key. Distinct from
    /// [`MobileRegistrationKey`], which it is configured beside.
    MobileNoiseRoot,
    32,
    debug
);

fixed_role!(
    /// Registration experience identifier. Distinct from the identity/noise
    /// public keys it is submitted beside.
    ExperienceId,
    16,
    debug
);

fixed_role!(
    /// Digest binding a registration driver context to its profile/material.
    /// Distinct from [`EnvironmentHash`] and [`MobileIdentityHash`].
    RegistrationProfileFingerprint,
    32,
    debug
);

vec_role!(
    /// Registration CAPTCHA image bytes. Distinct from [`CaptchaAudio`],
    /// which it is delivered beside.
    CaptchaImage,
    debug
);

vec_role!(
    /// Registration CAPTCHA audio bytes. Distinct from [`CaptchaImage`],
    /// which it is delivered beside.
    CaptchaAudio,
    debug
);

vec_role!(
    /// Encoded Noise client-finish handshake message. Distinct from the
    /// server-hello bytes it answers.
    NoiseClientFinish,
    redacted
);

fixed_role!(
    /// Pair-code wrapped ephemeral public key: salt, IV and ciphertext.
    /// Distinct from the unwrapped ephemeral key it carries.
    WrappedEphemeralKey,
    80,
    redacted
);

fixed_role!(
    /// Digest binding a registration attempt token to its run, environment
    /// and identity. Distinct from the persisted registration context blob.
    RegistrationAttemptContext,
    32,
    debug
);

fixed_role!(
    /// Digest of a completed on-demand history notification, used only to
    /// coalesce exact copies. Distinct from [`HistoryPayloadHash`].
    OnDemandHistoryDigest,
    32,
    debug
);

fixed_role!(
    /// SHA-256 of a serialized group-metadata blob, binding a legacy
    /// record to its stored bytes.
    GroupMetadataBlobDigest,
    32,
    debug
);

fixed_role!(
    /// Random generation marker of a pending-message journal; a new
    /// generation cannot reuse a predecessor revision.
    PendingJournalGeneration,
    16,
    debug
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_role_serde_matches_raw_array() {
        let key = AdvSecretKey::from_bytes([7; 32]);
        assert_eq!(
            serde_json::to_string(&key).expect("serialize"),
            serde_json::to_string(&[7u8; 32]).expect("serialize raw")
        );
        let legacy: AdvSecretKey =
            serde_json::from_str(&serde_json::to_string(&[7u8; 32]).expect("raw"))
                .expect("legacy array decodes");
        assert_eq!(legacy, key);

        let sig = SignedPreKeySignature::from_bytes([9; 64]);
        let legacy_json = format!("[{}]", ["9"; 64].join(","));
        assert_eq!(serde_json::to_string(&sig).expect("serialize"), legacy_json);
        let legacy: SignedPreKeySignature =
            serde_json::from_str(&legacy_json).expect("legacy 64-byte array decodes");
        assert_eq!(legacy, sig);
    }

    #[test]
    fn vec_role_serde_matches_raw_vec() {
        let token = TcToken::from_vec(vec![1, 2, 3]);
        assert_eq!(
            serde_json::to_string(&token).expect("serialize"),
            serde_json::to_string(&vec![1u8, 2, 3]).expect("serialize raw")
        );
        let legacy: TcToken = serde_json::from_str("[1,2,3]").expect("legacy vec decodes");
        assert_eq!(legacy, token);
    }

    #[test]
    fn secret_debug_is_redacted() {
        assert_eq!(
            format!("{:?}", AdvSecretKey::from_bytes([7; 32])),
            "AdvSecretKey([redacted])"
        );
        assert_eq!(
            format!("{:?}", TcToken::from_vec(vec![1, 2, 3])),
            "TcToken([redacted; 3 bytes])"
        );
    }
}
