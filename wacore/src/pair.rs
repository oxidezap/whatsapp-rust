use crate::adv::{
    ADV_HOSTED_PREFIX_ACCOUNT_SIGNATURE, ADV_PREFIX_ACCOUNT_SIGNATURE, AccountSignatureMessage,
    DeviceSignatureKind,
};
use crate::companion_reg::CompanionWebClientType;
use crate::libsignal::crypto::aes_256_gcm_encrypt;
use crate::libsignal::protocol::{KeyPair, PublicKey};
use crate::types::byte_roles::AdvSecretKey;
use base64::Engine as _;
use base64::prelude::*;
use hmac::{Hmac, Mac};

use sha2::Sha256;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Jid, SERVER_JID};
use wacore_binary::{Node, NodeRef};
use waproto::whatsapp as wa;
use waproto::whatsapp::ADVEncryptionType;

// Aliases for HMAC-SHA256
type HmacSha256 = Hmac<Sha256>;

#[derive(Debug)]
pub struct PairCryptoError {
    pub code: u16,
    pub text: &'static str,
    pub source: PairCryptoCause,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PairCryptoCause {
    #[error("{0}")]
    Decode(#[from] waproto::protobuf::DecodeError),
    #[error("{0}")]
    Curve(#[from] crate::libsignal::core::CurveError),
    #[error("{0}")]
    HmacInit(hmac::digest::InvalidLength),
    #[error("HMAC container missing details")]
    MissingHmacDetails,
    #[error("HMAC container missing hmac")]
    MissingHmac,
    #[error("ADV signed-device-identity HMAC verification failed")]
    HmacMismatch,
    #[error("ADVSignedDeviceIdentity missing details")]
    MissingIdentityDetails,
    #[error("libsignal signature verification failed")]
    SignatureMismatch,
    #[error("ADVDeviceIdentity missing key_index")]
    MissingKeyIndex,
}

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum PairQrError {
    #[error("Invalid QR code format: expected at least 4 comma-separated fields, got {0}")]
    TooFewFields(usize),
    #[error("Invalid QR code format: all comma-separated fields must be non-empty")]
    EmptyField,
    #[error("Invalid QR noise public key base64: {0}")]
    NoiseBase64(base64::DecodeError),
    #[error("Invalid QR identity public key base64: {0}")]
    IdentityBase64(base64::DecodeError),
    #[error("Invalid noise public key length")]
    NoiseLength,
    #[error("Invalid identity public key length")]
    IdentityLength,
}

impl std::fmt::Debug for PairQrError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum MasterPairingError {
    #[error("Failed to init HMAC for master pairing: {0}")]
    HmacInit(hmac::digest::InvalidLength),
    #[error("{0}")]
    Curve(#[from] crate::libsignal::core::CurveError),
    #[error("HKDF expand failed")]
    KeyDerivation,
    #[error("AES-GCM encryption failed: {0}")]
    Encryption(#[source] crate::libsignal::crypto::CryptoProviderError),
}

impl std::fmt::Debug for MasterPairingError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl std::fmt::Display for PairCryptoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "pairing crypto failed with code {}: {} (source: {})",
            self.code, self.text, self.source
        )
    }
}

impl std::error::Error for PairCryptoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Device state needed for pairing operations
pub struct DeviceState {
    pub identity_key: KeyPair,
    pub noise_key: KeyPair,
    pub adv_secret_key: AdvSecretKey,
}

/// Core pairing utilities that are platform-independent
pub struct PairUtils;

impl PairUtils {
    /// `<ref>,<noise>,<identity>,<adv>,<client_type>` per WA Web
    /// (`WAWebLinkDeviceQrcode.react`); 4-field form rejected since
    /// tulir/whatsmeow#1110.
    pub fn make_qr_data(
        noise_public_key: &PublicKey,
        identity_public_key: &PublicKey,
        adv_secret_key: &AdvSecretKey,
        ref_str: &str,
        client_type: CompanionWebClientType,
    ) -> String {
        Self::make_qr_data_with_platform(
            noise_public_key,
            identity_public_key,
            adv_secret_key,
            ref_str,
            client_type.into(),
        )
    }

    pub fn make_qr_data_with_platform(
        noise_public_key: &PublicKey,
        identity_public_key: &PublicKey,
        adv_secret_key: &AdvSecretKey,
        ref_str: &str,
        client_type: crate::companion_reg::CompanionQrPlatform,
    ) -> String {
        let noise_b64 = BASE64_STANDARD.encode(noise_public_key.public_key_bytes());
        let identity_b64 = BASE64_STANDARD.encode(identity_public_key.public_key_bytes());
        let adv_b64 = BASE64_STANDARD.encode(adv_secret_key);

        format!("{ref_str},{noise_b64},{identity_b64},{adv_b64},{client_type}")
    }

    /// Builds acknowledgment node for a pairing request
    ///
    /// The attributes are carried over by value rather than through
    /// `to_string()`: a `NodeValue` already holds either an inline
    /// `CompactString` or a structured `Jid`, so cloning it copies what is
    /// there, while rendering it to a `String` first heap-allocates a buffer
    /// per attribute only to hand the bytes straight back to a `CompactString`.
    /// `"result"` is short enough to live inline, so it needs no owned `String`
    /// either.
    pub fn build_ack_node(request_node: &Node) -> Option<Node> {
        if let (Some(to), Some(id)) = (request_node.attrs.get("from"), request_node.attrs.get("id"))
        {
            Some(
                NodeBuilder::new("iq")
                    .attr("to", to.clone())
                    .attr("id", id.clone())
                    .attr("type", "result")
                    .build(),
            )
        } else {
            None
        }
    }

    /// Builds acknowledgment node for a pairing request from a NodeRef.
    ///
    /// `to_node_value` keeps a decoded JID attribute a JID instead of routing
    /// it through its rendered form. The encoder classifies a JID-shaped string
    /// back into a JID token, so the `from` a pairing IQ carries -- the server,
    /// with no device and no integrator -- encodes to the same bytes either
    /// way; this only drops the round trip. See [`Self::build_ack_node`].
    pub fn build_ack_node_ref(request_node: &NodeRef<'_>) -> Option<Node> {
        let to = request_node.get_attr("from")?.to_node_value();
        let id = request_node.get_attr("id")?.to_node_value();
        Some(
            NodeBuilder::new("iq")
                .attr("to", to)
                .attr("id", id)
                .attr("type", "result")
                .build(),
        )
    }

    /// Builds pair error node
    pub fn build_pair_error_node(req_id: &str, code: u16, text: &str) -> Node {
        let error_node = NodeBuilder::new("error")
            .attrs([("code", code.to_string()), ("text", text.to_string())])
            .build();
        NodeBuilder::new("iq")
            .attrs([
                ("to", SERVER_JID.to_string()),
                ("type", "error".to_string()),
                ("id", req_id.to_string()),
            ])
            .children([error_node])
            .build()
    }

    /// Extract the `<device-identity>` bytes from a `pair-success` node, ignoring
    /// any extra children. SHORTCAKE_PASSKEY (QR-less) pair-success adds
    /// `<encryption-metadata>`, `<jurisdiction>`, `<client-props>` siblings; the
    /// companion completes linking purely via this `<device-identity>` (HMAC vs
    /// the ADV secret), never decrypting the metadata. Returns `None` when the
    /// child is absent or carries no byte content (caller maps that to a 500).
    ///
    /// This is the single production parse point shared by the live handler and
    /// the passkey regression test, so a child-parsing regression breaks both.
    pub fn extract_device_identity_bytes<'n, 'a>(
        success_node: &'n NodeRef<'a>,
    ) -> Option<&'n [u8]> {
        success_node
            .get_optional_child_by_tag(&["device-identity"])
            .and_then(|n| n.content_bytes())
    }

    /// Decode the optional `<client-props>` protobuf the primary attaches to
    /// `pair-success` (WA Web `parseSetRegRequestPairSuccessClientProps`).
    /// Carries account state such as `isChatDbLidMigrated`. A malformed
    /// payload is treated as absent: the props are advisory and must never
    /// fail the pairing itself.
    pub fn extract_pairing_props(success_node: &NodeRef<'_>) -> Option<wa::ClientPairingProps> {
        let bytes = success_node
            .get_optional_child_by_tag(&["client-props"])?
            .content_bytes()?;
        waproto::codec::client_pairing_props_decode(bytes).ok()
    }

    /// Pair-time `lid_migrated` write decision. `Some(true)` whenever the
    /// primary reports the account migrated; `Some(false)` only when a
    /// DIFFERENT account is being paired onto this store (WA Web starts those
    /// from prefs cleared at logout); `None` preserves the stored value on a
    /// same-account relink whose pair-success omitted client-props — WA Web's
    /// HandlePairSuccess never lowers the pref.
    pub fn lid_migrated_update(props_migrated: bool, account_changed: bool) -> Option<bool> {
        if props_migrated {
            Some(true)
        } else if account_changed {
            Some(false)
        } else {
            None
        }
    }

    /// Performs the cryptographic operations for pairing
    pub fn do_pair_crypto(
        device_state: &DeviceState,
        device_identity_bytes: &[u8],
    ) -> Result<(Vec<u8>, u32), PairCryptoError> {
        Self::do_pair_crypto_with(
            &device_state.identity_key,
            &device_state.adv_secret_key,
            device_identity_bytes,
        )
    }

    /// [`Self::do_pair_crypto`] with only the two secrets it uses, so a
    /// process that holds the identity key but never the noise key (an
    /// external Signal store) can complete pairing.
    pub fn do_pair_crypto_with(
        identity_key: &KeyPair,
        adv_secret_key: &AdvSecretKey,
        device_identity_bytes: &[u8],
    ) -> Result<(Vec<u8>, u32), PairCryptoError> {
        let hmac_container = waproto::codec::adv_signed_device_identity_hmac_decode(
            device_identity_bytes,
        )
        .map_err(|e| PairCryptoError {
            code: 500,
            text: "internal-error",
            source: e.into(),
        })?;

        let is_hosted_account = hmac_container.account_type == Some(ADVEncryptionType::HOSTED);

        let mut mac = <HmacSha256 as hmac::KeyInit>::new_from_slice(adv_secret_key.as_bytes())
            .map_err(|e| PairCryptoError {
                code: 500,
                text: "internal-error",
                source: PairCryptoCause::HmacInit(e),
            })?;
        let details_bytes = hmac_container.details.as_deref().ok_or(PairCryptoError {
            code: 500,
            text: "internal-error",
            source: PairCryptoCause::MissingHmacDetails,
        })?;
        let hmac_bytes = hmac_container.hmac.as_deref().ok_or(PairCryptoError {
            code: 500,
            text: "internal-error",
            source: PairCryptoCause::MissingHmac,
        })?;

        if is_hosted_account {
            mac.update(&ADV_HOSTED_PREFIX_ACCOUNT_SIGNATURE);
        }
        mac.update(details_bytes);
        // adv_secret is shared with the primary out-of-band (QR string or
        // pair-code DH). HMAC mismatch means the container is forged:
        // account_signature alone is not a backstop, since its key comes
        // from the same untrusted blob.
        mac.verify_slice(hmac_bytes).map_err(|_| PairCryptoError {
            code: 401,
            text: "hmac-mismatch",
            source: PairCryptoCause::HmacMismatch,
        })?;

        let mut signed_identity = waproto::codec::adv_signed_device_identity_decode(details_bytes)
            .map_err(|e| PairCryptoError {
                code: 500,
                text: "internal-error",
                source: e.into(),
            })?;

        let account_sig_key_bytes = signed_identity
            .account_signature_key
            .as_deref()
            .unwrap_or_default();
        let account_sig_bytes = signed_identity
            .account_signature
            .as_deref()
            .unwrap_or_default();
        let inner_details_bytes = signed_identity.details.as_deref().ok_or(PairCryptoError {
            code: 500,
            text: "internal-error",
            source: PairCryptoCause::MissingIdentityDetails,
        })?;
        let identity_details = waproto::codec::adv_device_identity_decode(inner_details_bytes)
            .map_err(|e| PairCryptoError {
                code: 500,
                text: "internal-error",
                source: e.into(),
            })?;

        let msg_to_verify = AccountSignatureMessage::new(
            inner_details_bytes,
            &identity_key.public_key,
            identity_details.device_type,
        );

        let account_public_key = PublicKey::from_djb_public_key_bytes(account_sig_key_bytes)
            .map_err(|e| PairCryptoError {
                code: 401,
                text: "invalid-key",
                source: e.into(),
            })?;

        if !account_public_key.verify_signature(msg_to_verify.as_bytes(), account_sig_bytes) {
            return Err(PairCryptoError {
                code: 401,
                text: "signature-mismatch",
                source: PairCryptoCause::SignatureMismatch,
            });
        }

        let key_index = identity_details.key_index.ok_or(PairCryptoError {
            code: 500,
            text: "internal-error",
            source: PairCryptoCause::MissingKeyIndex,
        })?;

        // WAWebAdvSignatureApi.generateDeviceSignature always signs a regular companion.
        let msg_to_sign =
            msg_to_verify.for_device(&account_public_key, DeviceSignatureKind::Companion);
        let device_signature = identity_key
            .private_key
            .calculate_signature(&msg_to_sign, &mut rand::make_rng::<rand::rngs::StdRng>())
            .map_err(|e| PairCryptoError {
                code: 500,
                text: "internal-error",
                source: e.into(),
            })?;
        signed_identity.device_signature = Some(device_signature.to_vec());

        let self_signed_identity_bytes =
            waproto::codec::adv_signed_device_identity_to_vec(&signed_identity);

        Ok((self_signed_identity_bytes, key_index))
    }

    /// Builds the pair-device-sign response node
    pub fn build_pair_success_response(
        req_id: &str,
        self_signed_identity_bytes: Vec<u8>,
        key_index: u32,
    ) -> Node {
        let response_content = NodeBuilder::new("pair-device-sign")
            .children([NodeBuilder::new("device-identity")
                .attr("key-index", key_index)
                .bytes(self_signed_identity_bytes)
                .build()])
            .build();
        NodeBuilder::new("iq")
            .attrs([
                ("to", SERVER_JID.to_string()),
                ("id", req_id.to_string()),
                ("type", "result".to_string()),
            ])
            .children([response_content])
            .build()
    }

    /// Permissive: accepts legacy 4-field, current 5-field, optional
    /// `https://wa.me/settings/linked_devices#` prefix, trailing FAQ URL,
    /// or any combination (used by e2e replay; WA Web only emits one shape
    /// at a time).
    pub fn parse_qr_code(qr_code: &str) -> Result<(String, [u8; 32], [u8; 32]), PairQrError> {
        let body = qr_code
            .strip_prefix(crate::companion_reg::NATIVE_CAMERA_DEEP_LINK_PREFIX)
            .unwrap_or(qr_code);
        let parts: Vec<&str> = body.split(',').collect();
        if parts.len() < 4 {
            return Err(PairQrError::TooFewFields(parts.len()));
        }
        let pairing_ref = parts[0].to_string();
        let dut_noise_pub_b64 = parts[1];
        let dut_identity_pub_b64 = parts[2];
        if pairing_ref.is_empty()
            || dut_noise_pub_b64.is_empty()
            || dut_identity_pub_b64.is_empty()
            || parts[3].is_empty()
            || parts.iter().skip(4).any(|p| p.is_empty())
        {
            return Err(PairQrError::EmptyField);
        }
        let dut_noise_pub_bytes = BASE64_STANDARD
            .decode(dut_noise_pub_b64)
            .map_err(PairQrError::NoiseBase64)?;
        let dut_identity_pub_bytes = BASE64_STANDARD
            .decode(dut_identity_pub_b64)
            .map_err(PairQrError::IdentityBase64)?;

        let dut_noise_pub: [u8; 32] = dut_noise_pub_bytes
            .try_into()
            .map_err(|_| PairQrError::NoiseLength)?;
        let dut_identity_pub: [u8; 32] = dut_identity_pub_bytes
            .try_into()
            .map_err(|_| PairQrError::IdentityLength)?;

        Ok((pairing_ref, dut_noise_pub, dut_identity_pub))
    }

    /// Prepares pairing message for master device (phone simulation)
    pub fn prepare_master_pairing_message(
        device_state: &DeviceState,
        pairing_ref: &str,
        dut_noise_pub: &[u8; 32],
        dut_identity_pub: &[u8; 32],
        master_ephemeral: KeyPair,
    ) -> Result<Vec<u8>, MasterPairingError> {
        // Perform the cryptographic exchange to create the shared secrets
        let adv_key = &device_state.adv_secret_key;
        let identity_key = &device_state.identity_key;

        let mut mac = <HmacSha256 as hmac::KeyInit>::new_from_slice(adv_key.as_bytes())
            .map_err(MasterPairingError::HmacInit)?;
        mac.update(&ADV_PREFIX_ACCOUNT_SIGNATURE);
        mac.update(dut_identity_pub);
        mac.update(master_ephemeral.public_key.public_key_bytes());
        let account_signature = mac.finalize().into_bytes();

        let their_public_key = PublicKey::from_djb_public_key_bytes(dut_noise_pub)?;
        let shared_secret = master_ephemeral
            .private_key
            .calculate_agreement(&their_public_key)?;

        let mut final_message = Vec::with_capacity(64 + 32 + 32);
        final_message.extend_from_slice(&account_signature);
        final_message.extend_from_slice(master_ephemeral.public_key.public_key_bytes());
        final_message.extend_from_slice(identity_key.public_key.public_key_bytes());

        // Encrypt the final message
        let mut encryption_key = [0u8; 32];
        crate::crypto::hkdf_sha256_into(&shared_secret, None, b"WA-Ads-Key", &mut encryption_key)
            .map_err(|_| MasterPairingError::KeyDerivation)?;
        let nonce = [0u8; 12];
        let mut encrypted = Vec::with_capacity(final_message.len() + 16);
        aes_256_gcm_encrypt(
            &encryption_key,
            &nonce,
            pairing_ref.as_bytes(),
            &final_message,
            &mut encrypted,
        )
        .map_err(MasterPairingError::Encryption)?;

        Ok(encrypted)
    }

    /// Builds pairing IQ for master device
    pub fn build_master_pair_iq(
        master_jid: &Jid,
        encrypted_message: Vec<u8>,
        req_id: String,
    ) -> Node {
        let response_content = NodeBuilder::new("pair-device-sign")
            .attr("jid", master_jid)
            .bytes(encrypted_message)
            .build();
        NodeBuilder::new("iq")
            .attrs([
                ("to", SERVER_JID.to_string()),
                ("type", "set".to_string()),
                ("id", req_id),
                ("xmlns", "md".to_string()),
            ])
            .children([response_content])
            .build()
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use crate::adv::test_util::{self, ENCRYPTION_TYPES, TEST_PN};
    use rand::RngExt;
    use waproto::protobuf::Message;

    fn dummy_device_state() -> DeviceState {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let mut adv = [0u8; 32];
        rng.fill(&mut adv);
        DeviceState {
            identity_key: KeyPair::generate(&mut rng),
            noise_key: KeyPair::generate(&mut rng),
            adv_secret_key: AdvSecretKey::from_bytes(adv),
        }
    }

    #[test]
    fn make_qr_data_has_five_fields_with_client_type_suffix() {
        let state = dummy_device_state();
        let qr = PairUtils::make_qr_data(
            &state.noise_key.public_key,
            &state.identity_key.public_key,
            &state.adv_secret_key,
            "the-ref",
            CompanionWebClientType::Chrome,
        );
        let parts: Vec<&str> = qr.split(',').collect();
        assert_eq!(parts.len(), 5, "expected 5 fields, got {qr:?}");
        assert_eq!(parts[0], "the-ref");
        assert_eq!(parts[4], "1", "Chrome wire value must be \"1\"");
    }

    #[test]
    fn make_qr_data_renders_each_client_type_wire_byte() {
        let state = dummy_device_state();
        for (ct, wire) in [
            (CompanionWebClientType::Chrome, "1"),
            (CompanionWebClientType::Edge, "2"),
            (CompanionWebClientType::Firefox, "3"),
            (CompanionWebClientType::Ie, "4"),
            (CompanionWebClientType::Opera, "5"),
            (CompanionWebClientType::Safari, "6"),
            (CompanionWebClientType::Electron, "7"),
            (CompanionWebClientType::Uwp, "8"),
            (CompanionWebClientType::OtherWebClient, "9"),
            (CompanionWebClientType::AndroidTablet, "d"),
            (CompanionWebClientType::AndroidPhone, "e"),
            (CompanionWebClientType::AndroidAmbiguous, "f"),
        ] {
            let qr = PairUtils::make_qr_data(
                &state.noise_key.public_key,
                &state.identity_key.public_key,
                &state.adv_secret_key,
                "r",
                ct,
            );
            assert_eq!(qr.rsplit(',').next(), Some(wire), "{ct:?}");
        }
    }

    #[test]
    fn parse_qr_code_accepts_new_five_field_format() {
        let noise_bytes = [9; 32];
        let identity_bytes = [8; 32];
        let noise_key = PublicKey::from_djb_public_key_bytes(&noise_bytes).unwrap();
        let identity_key = PublicKey::from_djb_public_key_bytes(&identity_bytes).unwrap();
        let qr = PairUtils::make_qr_data(
            &noise_key,
            &identity_key,
            &AdvSecretKey::from_bytes([7; 32]),
            "the-ref",
            CompanionWebClientType::OtherWebClient,
        );
        let (pairing_ref, noise, identity) = PairUtils::parse_qr_code(&qr).unwrap();
        assert_eq!(pairing_ref, "the-ref");
        assert_eq!(noise, noise_bytes);
        assert_eq!(identity, identity_bytes);
    }

    #[test]
    fn parse_qr_code_accepts_legacy_four_field_format() {
        let state = dummy_device_state();
        let legacy = [
            "ref".to_string(),
            BASE64_STANDARD.encode(state.noise_key.public_key.public_key_bytes()),
            BASE64_STANDARD.encode(state.identity_key.public_key.public_key_bytes()),
            BASE64_STANDARD.encode(state.adv_secret_key.as_bytes()),
        ]
        .join(",");
        let (pairing_ref, noise, identity) = PairUtils::parse_qr_code(&legacy).unwrap();
        assert_eq!(pairing_ref, "ref");
        assert_eq!(noise, *state.noise_key.public_key.public_key_bytes());
        assert_eq!(identity, *state.identity_key.public_key.public_key_bytes());
    }

    #[test]
    fn parse_qr_code_accepts_native_camera_prefix() {
        let state = dummy_device_state();
        let inner = PairUtils::make_qr_data(
            &state.noise_key.public_key,
            &state.identity_key.public_key,
            &state.adv_secret_key,
            "r",
            CompanionWebClientType::Chrome,
        );
        let prefixed = format!("https://wa.me/settings/linked_devices#{inner}");
        let (pairing_ref, _, _) = PairUtils::parse_qr_code(&prefixed).unwrap();
        assert_eq!(pairing_ref, "r");
    }

    #[test]
    fn parse_qr_code_accepts_faq_url_suffix() {
        let state = dummy_device_state();
        let inner = PairUtils::make_qr_data(
            &state.noise_key.public_key,
            &state.identity_key.public_key,
            &state.adv_secret_key,
            "r",
            CompanionWebClientType::Chrome,
        );
        let suffixed = format!("{inner},https://faq.whatsapp.com/r/ld");
        let (pairing_ref, _, _) = PairUtils::parse_qr_code(&suffixed).unwrap();
        assert_eq!(pairing_ref, "r");
    }

    #[test]
    fn parse_qr_code_rejects_too_few_fields() {
        let err = PairUtils::parse_qr_code("a,b,c").unwrap_err();
        assert!(
            err.to_string().contains("at least 4"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn parse_qr_code_rejects_empty_fields() {
        let err = PairUtils::parse_qr_code(",,,,").unwrap_err();
        assert!(
            err.to_string().contains("non-empty"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn parse_qr_code_rejects_empty_trailing_client_type() {
        let state = dummy_device_state();
        let noise = BASE64_STANDARD.encode(state.noise_key.public_key.public_key_bytes());
        let identity = BASE64_STANDARD.encode(state.identity_key.public_key.public_key_bytes());
        let adv = BASE64_STANDARD.encode(state.adv_secret_key);
        let qr = format!("ref,{noise},{identity},{adv},");
        let err = PairUtils::parse_qr_code(&qr).unwrap_err();
        assert!(
            err.to_string().contains("non-empty"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn parse_qr_code_rejects_malformed_base64() {
        let err = PairUtils::parse_qr_code("ref,!!notb64!!,!!notb64!!,advsecret").unwrap_err();
        assert!(
            err.to_string().contains("base64"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn parse_qr_code_rejects_wrong_key_length() {
        let state = dummy_device_state();
        let short_noise = BASE64_STANDARD.encode([0u8; 16]);
        let identity = BASE64_STANDARD.encode(state.identity_key.public_key.public_key_bytes());
        let adv = BASE64_STANDARD.encode(state.adv_secret_key);
        let qr = format!("ref,{short_noise},{identity},{adv}");
        let err = PairUtils::parse_qr_code(&qr).unwrap_err();
        assert!(
            err.to_string().contains("length"),
            "unexpected error: {err}"
        );
    }

    /// E2E: DeviceProps → auto-derive → QR wire id matches WA Web.
    #[test]
    fn auto_derive_from_device_props_round_trip() {
        use crate::companion_reg::companion_web_client_type_for_props;
        use waproto::whatsapp as wa;

        let cases = [
            (wa::device_props::PlatformType::CHROME, "1"),
            (wa::device_props::PlatformType::FIREFOX, "3"),
            (wa::device_props::PlatformType::SAFARI, "6"),
            (wa::device_props::PlatformType::EDGE, "2"),
            (wa::device_props::PlatformType::DESKTOP, "7"),
            (wa::device_props::PlatformType::UWP, "8"),
            (wa::device_props::PlatformType::ANDROID_PHONE, "1"),
            (wa::device_props::PlatformType::ANDROID_TABLET, "1"),
            (wa::device_props::PlatformType::ANDROID_AMBIGUOUS, "1"),
            (wa::device_props::PlatformType::IOS_PHONE, "9"),
            (wa::device_props::PlatformType::VR, "9"),
            (wa::device_props::PlatformType::UNKNOWN, "9"),
        ];
        let state = dummy_device_state();
        for (pt, expected_wire) in cases {
            let props = {
                let mut proto = wa::DeviceProps::default();
                proto.platform_type = Some(pt);
                proto
            };
            let ct = companion_web_client_type_for_props(&props);
            let qr = PairUtils::make_qr_data(
                &state.noise_key.public_key,
                &state.identity_key.public_key,
                &state.adv_secret_key,
                "ref",
                ct,
            );
            let trailing = qr.rsplit(',').next().unwrap();
            assert_eq!(trailing, expected_wire, "{pt:?}");
        }
    }

    #[test]
    fn auto_derive_default_device_props_yields_other_web_client_nine() {
        use crate::companion_reg::companion_web_client_type_for_props;
        use waproto::whatsapp as wa;

        let state = dummy_device_state();
        let ct = companion_web_client_type_for_props(&wa::DeviceProps::default());
        let qr = PairUtils::make_qr_data(
            &state.noise_key.public_key,
            &state.identity_key.public_key,
            &state.adv_secret_key,
            "ref",
            ct,
        );
        let parts: Vec<&str> = qr.split(',').collect();
        assert_eq!(parts.len(), 5);
        assert_eq!(parts[4], "9");
    }

    /// `make_qr_data` output must always round-trip through `parse_qr_code`.
    #[test]
    fn round_trip_make_then_parse_for_every_client_type() {
        let state = dummy_device_state();
        for ct in [
            CompanionWebClientType::Chrome,
            CompanionWebClientType::Edge,
            CompanionWebClientType::Firefox,
            CompanionWebClientType::Ie,
            CompanionWebClientType::Opera,
            CompanionWebClientType::Safari,
            CompanionWebClientType::Electron,
            CompanionWebClientType::Uwp,
            CompanionWebClientType::OtherWebClient,
            CompanionWebClientType::AndroidTablet,
            CompanionWebClientType::AndroidPhone,
            CompanionWebClientType::AndroidAmbiguous,
        ] {
            let qr = PairUtils::make_qr_data(
                &state.noise_key.public_key,
                &state.identity_key.public_key,
                &state.adv_secret_key,
                "the-ref",
                ct,
            );
            let (pairing_ref, noise, identity) = PairUtils::parse_qr_code(&qr)
                .unwrap_or_else(|e| panic!("{ct:?} round-trip failed: {e}"));
            assert_eq!(pairing_ref, "the-ref", "{ct:?}");
            assert_eq!(noise, *state.noise_key.public_key.public_key_bytes());
            assert_eq!(identity, *state.identity_key.public_key.public_key_bytes());
        }
    }

    fn build_pair_success_payload(
        state: &DeviceState,
        adv_secret_for_hmac: &AdvSecretKey,
        is_hosted: bool,
    ) -> Vec<u8> {
        build_pair_success_payload_with_key_index(state, adv_secret_for_hmac, is_hosted, Some(0))
    }

    fn build_pair_success_payload_with_key_index(
        state: &DeviceState,
        adv_secret_for_hmac: &AdvSecretKey,
        is_hosted: bool,
        key_index: Option<u32>,
    ) -> Vec<u8> {
        let account_type = if is_hosted {
            ADVEncryptionType::HOSTED
        } else {
            ADVEncryptionType::E2EE
        };
        build_pair_success_payload_with_types(state, adv_secret_for_hmac, Some(account_type), {
            let mut proto = wa::ADVDeviceIdentity::default();
            proto.raw_id = Some(1);
            proto.timestamp = Some(0);
            proto.key_index = key_index;
            proto.account_type = Some(account_type);
            proto.device_type = Some(account_type);
            proto
        })
    }

    fn build_pair_success_payload_with_types(
        state: &DeviceState,
        adv_secret_for_hmac: &AdvSecretKey,
        account_type: Option<ADVEncryptionType>,
        details: wa::ADVDeviceIdentity,
    ) -> Vec<u8> {
        use waproto::protobuf::Message;

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account_kp = KeyPair::generate(&mut rng);
        let mut inner = details.encode_to_vec();
        // Preserve unknown signed fields byte-for-byte, including noncanonical field order.
        inner.splice(0..0, [0xa0, 0x06, 0x01]);
        let signed = test_util::signed_identity(
            &account_kp,
            &state.identity_key,
            &inner,
            test_util::account_prefix(details.device_type),
            None,
            true,
        )
        .encode_to_vec();
        wrap_pair_success(adv_secret_for_hmac, account_type, signed)
    }

    fn wrap_pair_success(
        secret: &AdvSecretKey,
        account_type: Option<ADVEncryptionType>,
        signed: Vec<u8>,
    ) -> Vec<u8> {
        use waproto::protobuf::Message;
        let mut mac = <HmacSha256 as hmac::KeyInit>::new_from_slice(secret.as_bytes()).unwrap();
        if account_type == Some(ADVEncryptionType::HOSTED) {
            mac.update(&[6, 5]);
        }
        mac.update(&signed);
        {
            let mut proto = wa::ADVSignedDeviceIdentityHMAC::default();
            proto.details = Some(signed);
            proto.hmac = Some(mac.finalize().into_bytes().to_vec());
            proto.account_type = account_type;
            proto
        }
        .encode_to_vec()
    }

    #[test]
    fn pairing_account_and_device_types_are_independent() {
        use waproto::protobuf::Message;
        let state = dummy_device_state();
        let types = ENCRYPTION_TYPES;
        for outer in types {
            for account_type in types {
                for device_type in types {
                    let payload = build_pair_success_payload_with_types(
                        &state,
                        &state.adv_secret_key,
                        outer,
                        {
                            let mut proto = wa::ADVDeviceIdentity::default();
                            proto.key_index = Some(42);
                            proto.account_type = account_type;
                            proto.device_type = device_type;
                            proto
                        },
                    );
                    let (result, index) = PairUtils::do_pair_crypto(&state, &payload)
                        .unwrap_or_else(|e| panic!("outer={outer:?} account={account_type:?} device={device_type:?}: {e}"));
                    assert_eq!(index, 42);
                    let container =
                        waproto::codec::adv_signed_device_identity_hmac_decode(&payload).unwrap();
                    let mut wrong_account_type = container.clone();
                    wrong_account_type.account_type =
                        Some(if outer == Some(ADVEncryptionType::HOSTED) {
                            ADVEncryptionType::E2EE
                        } else {
                            ADVEncryptionType::HOSTED
                        });
                    let err =
                        PairUtils::do_pair_crypto(&state, &wrong_account_type.encode_to_vec())
                            .unwrap_err();
                    assert_eq!((err.code, err.text), (401, "hmac-mismatch"));
                    let original = waproto::codec::adv_signed_device_identity_decode(
                        container.details.as_deref().unwrap(),
                    )
                    .unwrap();
                    let signed =
                        waproto::codec::adv_signed_device_identity_decode(&result).unwrap();
                    assert_eq!(signed.details, original.details);
                    assert_eq!(signed.account_signature, original.account_signature);
                    assert_eq!(signed.account_signature_key, original.account_signature_key);
                    assert_eq!(
                        crate::adv::validate_adv_with_identity_key(
                            &result,
                            &crate::types::byte_roles::IdentityKeyBytes::from_bytes(
                                *state.identity_key.public_key.public_key_bytes()
                            ),
                            None,
                            &Jid::pn_device(TEST_PN, 1),
                        ),
                        crate::adv::AdvValidation::Valid
                    );
                    let details = signed.details.as_deref().unwrap();
                    let account_key = signed.account_signature_key.as_deref().unwrap();
                    let identity = state.identity_key.public_key.public_key_bytes();
                    let signature = signed.device_signature.as_deref().unwrap();
                    assert!(state.identity_key.public_key.verify_signature(
                        &[&[6, 1], details, identity, account_key].concat(),
                        signature,
                    ));
                    assert!(!state.identity_key.public_key.verify_signature(
                        &[&[6, 6], details, identity, account_key].concat(),
                        signature,
                    ));
                }
            }
        }
    }

    #[test]
    fn pairing_preserves_signed_details_when_signature_buffers_spill() {
        let state = dummy_device_state();
        let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        let mut details = {
            let mut proto = wa::ADVDeviceIdentity::default();
            proto.key_index = Some(0);
            proto.device_type = Some(ADVEncryptionType::HOSTED);
            proto
        }
        .encode_to_vec();
        // Unknown field 100 with a 512-byte payload forces both signature buffers to spill.
        details.extend_from_slice(&[0xa2, 0x06, 0x80, 0x04]);
        details.extend_from_slice(&[0xab; 512]);
        let original = test_util::signed_identity(
            &account,
            &state.identity_key,
            &details,
            &[6, 5],
            None,
            true,
        );
        let payload = wrap_pair_success(&state.adv_secret_key, None, original.encode_to_vec());
        let (result, index) = PairUtils::do_pair_crypto(&state, &payload).unwrap();
        assert_eq!(index, 0);
        let signed = waproto::codec::adv_signed_device_identity_decode(&result).unwrap();
        assert_eq!(signed.details.as_deref(), Some(details.as_slice()));
        assert!(
            state.identity_key.public_key.verify_signature(
                &[
                    &[6, 1],
                    details.as_slice(),
                    state.identity_key.public_key.public_key_bytes(),
                    account.public_key.public_key_bytes()
                ]
                .concat(),
                signed.device_signature.as_deref().unwrap(),
            )
        );
        assert_eq!(
            crate::adv::validate_adv_with_identity_key(
                &result,
                &crate::types::byte_roles::IdentityKeyBytes::from_bytes(
                    *state.identity_key.public_key.public_key_bytes()
                ),
                None,
                &Jid::pn_device(TEST_PN, 1),
            ),
            crate::adv::AdvValidation::Valid
        );
    }

    #[test]
    fn pairing_rejects_authenticated_invalid_identity() {
        use waproto::protobuf::Message;
        #[derive(Debug, Clone, Copy)]
        enum Corruption {
            Signature,
            Details,
            KeyLength,
            MissingSignature,
            MalformedDetails,
            MissingDetails,
            SubstitutedKey,
        }
        let state = dummy_device_state();
        for hosted in [false, true] {
            let payload = build_pair_success_payload(&state, &state.adv_secret_key, hosted);
            let container =
                waproto::codec::adv_signed_device_identity_hmac_decode(&payload).unwrap();
            let original = waproto::codec::adv_signed_device_identity_decode(
                container.details.as_deref().unwrap(),
            )
            .unwrap();
            for case in [
                Corruption::Signature,
                Corruption::Details,
                Corruption::KeyLength,
                Corruption::MissingSignature,
                Corruption::MalformedDetails,
                Corruption::MissingDetails,
                Corruption::SubstitutedKey,
            ] {
                let mut signed = original.clone();
                let (code, text) = match case {
                    Corruption::Signature => {
                        signed.account_signature.as_mut().unwrap()[0] ^= 1;
                        (401, "signature-mismatch")
                    }
                    Corruption::Details => {
                        signed.details.as_mut().unwrap()[2] ^= 1;
                        (401, "signature-mismatch")
                    }
                    Corruption::KeyLength => {
                        signed.account_signature_key = Some(vec![0; 31]);
                        (401, "invalid-key")
                    }
                    Corruption::MissingSignature => {
                        signed.account_signature = None;
                        (401, "signature-mismatch")
                    }
                    Corruption::MalformedDetails => {
                        signed.details = Some(vec![0xff]);
                        (500, "internal-error")
                    }
                    Corruption::MissingDetails => {
                        signed.details = None;
                        (500, "internal-error")
                    }
                    Corruption::SubstitutedKey => {
                        let key = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
                        signed.account_signature_key =
                            Some(key.public_key.public_key_bytes().to_vec());
                        (401, "signature-mismatch")
                    }
                };
                let payload = wrap_pair_success(
                    &state.adv_secret_key,
                    container.account_type,
                    signed.encode_to_vec(),
                );
                let err = PairUtils::do_pair_crypto(&state, &payload)
                    .expect_err("authenticated invalid identity");
                assert_eq!(
                    (err.code, err.text),
                    (code, text),
                    "hosted={hosted} case={case:?}"
                );
            }
            let other = dummy_device_state();
            let other = DeviceState {
                adv_secret_key: state.adv_secret_key,
                ..other
            };
            let err =
                PairUtils::do_pair_crypto(&other, &payload).expect_err("identity substitution");
            assert_eq!(err.text, "signature-mismatch");
        }
    }

    #[test]
    fn pairing_does_not_try_an_alternate_account_signature_prefix() {
        use waproto::protobuf::Message;
        let state = dummy_device_state();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        for outer in [ADVEncryptionType::E2EE, ADVEncryptionType::HOSTED] {
            for device_type in [ADVEncryptionType::E2EE, ADVEncryptionType::HOSTED] {
                let details = {
                    let mut proto = wa::ADVDeviceIdentity::default();
                    proto.key_index = Some(0);
                    proto.device_type = Some(device_type);
                    proto
                }
                .encode_to_vec();
                let wrong_prefix: &[u8; 2] = if device_type == ADVEncryptionType::HOSTED {
                    &[6, 0]
                } else {
                    &[6, 5]
                };
                let signed = test_util::signed_identity(
                    &account,
                    &state.identity_key,
                    &details,
                    wrong_prefix,
                    None,
                    true,
                );
                let payload =
                    wrap_pair_success(&state.adv_secret_key, Some(outer), signed.encode_to_vec());
                let err = PairUtils::do_pair_crypto(&state, &payload).unwrap_err();
                assert_eq!((err.code, err.text), (401, "signature-mismatch"));
            }
        }
    }

    #[test]
    fn pairing_authenticates_container_before_decoding_inner_identity() {
        use waproto::protobuf::Message;
        let state = dummy_device_state();
        for account_type in [
            None,
            Some(ADVEncryptionType::E2EE),
            Some(ADVEncryptionType::HOSTED),
        ] {
            let payload = wrap_pair_success(&state.adv_secret_key, account_type, vec![0xff]);
            let err = PairUtils::do_pair_crypto(&state, &payload).unwrap_err();
            assert_eq!((err.code, err.text), (500, "internal-error"));
            let mut container =
                waproto::codec::adv_signed_device_identity_hmac_decode(&payload).unwrap();
            container.hmac.as_mut().unwrap()[0] ^= 1;
            let err = PairUtils::do_pair_crypto(&state, &container.encode_to_vec()).unwrap_err();
            assert_eq!((err.code, err.text), (401, "hmac-mismatch"));
        }
    }

    #[test]
    fn do_pair_crypto_accepts_matching_hmac() {
        let state = dummy_device_state();
        let payload = build_pair_success_payload(&state, &state.adv_secret_key, false);
        PairUtils::do_pair_crypto(&state, &payload).expect("matching HMAC must verify");
    }

    #[test]
    fn do_pair_crypto_rejects_mismatched_hmac() {
        use std::error::Error;
        let state = dummy_device_state();
        // Different secret than the companion holds: tampered/forged pair-success.
        let wrong_secret = [0xCDu8; 32];
        let payload =
            build_pair_success_payload(&state, &AdvSecretKey::from_bytes(wrong_secret), false);
        let err = PairUtils::do_pair_crypto(&state, &payload)
            .expect_err("mismatched HMAC must abort pairing");
        assert_eq!(err.code, 401, "expected 401 unauthorized, got {}", err.code);
        assert_eq!(err.text, "hmac-mismatch");
        assert!(matches!(&err.source, PairCryptoCause::HmacMismatch));
        assert!(
            err.source()
                .is_some_and(|source| source.is::<PairCryptoCause>())
        );
    }

    // A SHORTCAKE_PASSKEY (QR-less) login converges to the SAME pair-success as the
    // classic QR flow, but the node carries extra children: <jurisdiction>, a new
    // <encryption-metadata algorithm="aes-256-gcm"> block, <client-props>, <platform>.
    // RE of WAWebHandlePairSuccess confirmed the
    // companion PARSES but never DECRYPTS <encryption-metadata> — linking completes
    // purely via the classic <device-identity> HMAC vs the ADV secret. This guards
    // that our handler still extracts device-identity (ignoring the new children) and
    // verifies, i.e. NO encryption-metadata decryption is needed.
    #[test]
    fn pair_success_with_passkey_encryption_metadata_completes_via_device_identity() {
        let state = dummy_device_state();
        let payload = build_pair_success_payload(&state, &state.adv_secret_key, false);

        let pair_success = NodeBuilder::new("pair-success")
            .children([
                NodeBuilder::new("jurisdiction")
                    .attr("iso", "BR")
                    .attr("cc", "55")
                    .build(),
                NodeBuilder::new("encryption-metadata")
                    .attr("version", "1")
                    .attr("algorithm", "aes-256-gcm")
                    .children([
                        NodeBuilder::new("encrypted_key")
                            .bytes(vec![0xAAu8; 48])
                            .build(),
                        NodeBuilder::new("nonce").bytes(vec![0xBBu8; 12]).build(),
                        NodeBuilder::new("encrypted_data")
                            .bytes(vec![0xCCu8; 280])
                            .build(),
                        NodeBuilder::new("auth_tag").bytes(vec![0xDDu8; 16]).build(),
                    ])
                    .build(),
                NodeBuilder::new("client-props")
                    .bytes(vec![0x08u8, 0x01])
                    .build(),
                NodeBuilder::new("platform").attr("name", "android").build(),
                NodeBuilder::new("device-identity")
                    .bytes(payload.clone())
                    .build(),
                NodeBuilder::new("device")
                    .attr("jid", "5511999999999:57@s.whatsapp.net")
                    .build(),
            ])
            .build();

        let success_ref = pair_success.as_node_ref();

        // The new passkey block is present in the stanza...
        assert!(
            success_ref
                .get_optional_child_by_tag(&["encryption-metadata"])
                .is_some(),
            "test fixture should include the new encryption-metadata block"
        );

        // ...but the PRODUCTION extraction (the same helper the live pair-success
        // handler calls) pulls <device-identity> by tag, ignoring all extras.
        let di_bytes = PairUtils::extract_device_identity_bytes(&success_ref)
            .expect("production extraction must find device-identity among passkey children");
        assert_eq!(di_bytes, payload.as_slice());

        // Classic crypto completes the passkey link (HMAC vs ADV secret) — no
        // decryption of <encryption-metadata> required.
        PairUtils::do_pair_crypto(&state, di_bytes)
            .expect("device-identity HMAC must verify for the passkey pair-success");
    }

    #[test]
    fn do_pair_crypto_rejects_missing_key_index() {
        let state = dummy_device_state();
        let payload =
            build_pair_success_payload_with_key_index(&state, &state.adv_secret_key, false, None);

        let err = PairUtils::do_pair_crypto(&state, &payload)
            .expect_err("missing key_index should abort pairing");

        assert_eq!(err.code, 500);
        assert!(err.source.to_string().contains("missing key_index"));
    }

    #[test]
    fn extract_pairing_props_decodes_client_props_child() {
        let pair_success = NodeBuilder::new("pair-success")
            .children([
                NodeBuilder::new("device-identity")
                    .bytes(vec![0x01u8])
                    .build(),
                NodeBuilder::new("client-props")
                    .bytes(
                        {
                            let mut proto = wa::ClientPairingProps::default();
                            proto.is_chat_db_lid_migrated = Some(true);
                            proto
                        }
                        .encode_to_vec(),
                    )
                    .build(),
            ])
            .build();

        let props = PairUtils::extract_pairing_props(&pair_success.as_node_ref())
            .expect("client-props child must decode");
        assert!(props.is_chat_db_lid_migrated.unwrap_or(false));
    }

    #[test]
    fn extract_pairing_props_explicit_false_decodes_as_unmigrated() {
        let pair_success = NodeBuilder::new("pair-success")
            .children([NodeBuilder::new("client-props")
                .bytes(
                    {
                        let mut proto = wa::ClientPairingProps::default();
                        proto.is_chat_db_lid_migrated = Some(false);
                        proto
                    }
                    .encode_to_vec(),
                )
                .build()])
            .build();

        let props = PairUtils::extract_pairing_props(&pair_success.as_node_ref())
            .expect("client-props child must decode");
        assert!(!props.is_chat_db_lid_migrated.unwrap_or(false));
    }

    #[test]
    fn extract_pairing_props_field_absent_defaults_to_unmigrated() {
        let pair_success = NodeBuilder::new("pair-success")
            .children([NodeBuilder::new("client-props")
                .bytes(wa::ClientPairingProps::default().encode_to_vec())
                .build()])
            .build();

        let props = PairUtils::extract_pairing_props(&pair_success.as_node_ref())
            .expect("client-props child must decode");
        assert!(!props.is_chat_db_lid_migrated.unwrap_or(false));
    }

    #[test]
    fn lid_migrated_update_only_lowers_on_account_change() {
        // Primary reports migrated: always raise.
        assert_eq!(PairUtils::lid_migrated_update(true, false), Some(true));
        assert_eq!(PairUtils::lid_migrated_update(true, true), Some(true));
        // Different account without (or with false) client-props: reset so the
        // new account never inherits the previous one's state.
        assert_eq!(PairUtils::lid_migrated_update(false, true), Some(false));
        // Same-account relink without client-props: preserve the stored value.
        assert_eq!(PairUtils::lid_migrated_update(false, false), None);
    }

    #[test]
    fn extract_pairing_props_absent_or_malformed_is_none() {
        let bare = NodeBuilder::new("pair-success").build();
        assert!(PairUtils::extract_pairing_props(&bare.as_node_ref()).is_none());

        let malformed = NodeBuilder::new("pair-success")
            .children([NodeBuilder::new("client-props")
                .bytes(vec![0xFFu8, 0xFF, 0xFF])
                .build()])
            .build();
        assert!(PairUtils::extract_pairing_props(&malformed.as_node_ref()).is_none());
    }

    #[test]
    fn do_pair_crypto_accepts_matching_hmac_for_hosted_account() {
        let state = dummy_device_state();
        let payload = build_pair_success_payload(&state, &state.adv_secret_key, true);
        PairUtils::do_pair_crypto(&state, &payload)
            .expect("hosted-account HMAC with matching secret must verify");
    }

    #[test]
    fn do_pair_crypto_rejects_mismatched_hmac_for_hosted_account() {
        let state = dummy_device_state();
        let wrong_secret = [0xCDu8; 32];
        let payload =
            build_pair_success_payload(&state, &AdvSecretKey::from_bytes(wrong_secret), true);
        let err = PairUtils::do_pair_crypto(&state, &payload)
            .expect_err("hosted-account HMAC with wrong secret must abort pairing");
        assert_eq!(err.code, 401, "expected 401 unauthorized, got {}", err.code);
        assert_eq!(err.text, "hmac-mismatch");
    }

    /// QR trailing field is the wire byte of `companion_platform_id`.
    #[test]
    fn qr_trailing_field_matches_companion_web_client_type_wire_byte() {
        let state = dummy_device_state();
        for ct in [
            CompanionWebClientType::Chrome,
            CompanionWebClientType::OtherWebClient,
            CompanionWebClientType::Uwp,
            CompanionWebClientType::AndroidPhone,
        ] {
            let qr = PairUtils::make_qr_data(
                &state.noise_key.public_key,
                &state.identity_key.public_key,
                &state.adv_secret_key,
                "r",
                ct,
            );
            let trailing = qr.rsplit(',').next().unwrap();
            assert_eq!(trailing, &(ct.wire_byte() as char).to_string());
        }
    }
}
