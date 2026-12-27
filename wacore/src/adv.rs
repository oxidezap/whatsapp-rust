//! ADV (Advanced Device Verification) key index utilities.
//!
//! Decodes `ADVSignedKeyIndexList` protobuf from `key-index-list` elements
//! and filters device lists by `valid_indexes`.
//!
//! Reference: WAWebHandleAdvDeviceNotificationUtils.decodeSignedKeyIndexBytes()

use smallvec::SmallVec;
use wacore_binary::{Jid, JidExt};
use waproto::protobuf::view::MessageView as _;
use waproto::whatsapp::ADVEncryptionType;

use crate::libsignal::protocol::PublicKey;
use crate::store::traits::DeviceInfo;
use crate::types::byte_roles::IdentityKeyBytes;

const ADV_PREFIX_LEN: usize = 2;

// WAWebAdvSignatureConstants.
pub(crate) const ADV_PREFIX_ACCOUNT_SIGNATURE: [u8; ADV_PREFIX_LEN] = [6, 0];
const ADV_PREFIX_DEVICE_SIGNATURE: [u8; ADV_PREFIX_LEN] = [6, 1];
pub(crate) const ADV_HOSTED_PREFIX_ACCOUNT_SIGNATURE: [u8; ADV_PREFIX_LEN] = [6, 5];
const ADV_HOSTED_PREFIX_DEVICE_SIGNATURE: [u8; ADV_PREFIX_LEN] = [6, 6];

fn account_signature_prefix(
    device_type: Option<ADVEncryptionType>,
) -> &'static [u8; ADV_PREFIX_LEN] {
    // WAWebAdvSignatureApi uses the signed deviceType, independently of accountType.
    if device_type == Some(ADVEncryptionType::HOSTED) {
        &ADV_HOSTED_PREFIX_ACCOUNT_SIGNATURE
    } else {
        &ADV_PREFIX_ACCOUNT_SIGNATURE
    }
}

type AdvSigBuffer = SmallVec<[u8; 256]>;

#[derive(Clone, Copy)]
pub(crate) enum DeviceSignatureKind {
    Companion,
    Hosted,
}

pub(crate) struct AccountSignatureMessage(AdvSigBuffer);

impl AccountSignatureMessage {
    pub(crate) fn new(
        details: &[u8],
        identity: &PublicKey,
        device_type: Option<ADVEncryptionType>,
    ) -> Self {
        let identity = identity.public_key_bytes();
        let mut message =
            AdvSigBuffer::with_capacity(ADV_PREFIX_LEN + details.len() + identity.len());
        message.extend_from_slice(account_signature_prefix(device_type));
        message.extend_from_slice(details);
        message.extend_from_slice(identity);
        Self(message)
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub(crate) fn for_device(
        &self,
        account_key: &PublicKey,
        kind: DeviceSignatureKind,
    ) -> AdvSigBuffer {
        let account_key = account_key.public_key_bytes();
        let mut message = AdvSigBuffer::with_capacity(self.0.len() + account_key.len());
        message.extend_from_slice(&self.0);
        message[..ADV_PREFIX_LEN].copy_from_slice(match kind {
            DeviceSignatureKind::Companion => &ADV_PREFIX_DEVICE_SIGNATURE,
            DeviceSignatureKind::Hosted => &ADV_HOSTED_PREFIX_DEVICE_SIGNATURE,
        });
        message.extend_from_slice(account_key);
        message
    }
}

#[cfg(any(test, feature = "test-util"))]
#[doc(hidden)]
pub mod test_util;

/// Outcome of validating a fetched companion device's `ADVSignedDeviceIdentity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvValidation {
    /// Both signatures verified against an available account key — trusted.
    Valid,
    /// The blob is malformed, or the signatures failed to verify against an
    /// available account key. A relay swapping in a forged identity lands here;
    /// the caller must reject the bundle.
    Invalid,
    /// The blob is structurally well-formed, but no account key is available.
    /// Neither the blob nor the fallback supplies one, so the signatures cannot
    /// be verified. The caller decides whether to proceed without verification.
    NoAccountKey,
}

/// Verify a fetched companion device's `ADVSignedDeviceIdentity` binds the
/// fetched identity key to the account's ADV chain, mirroring WA Web
/// `WAWebAdvSignatureApi.validateADVwithIdentityKey`.
///
/// The account prefix follows the signed `ADVDeviceIdentity.device_type`; the
/// device prefix follows `device_jid.is_hosted()`. Both signatures must verify
/// with those exact prefixes, including mixed hosted-account/regular-device chains.
/// An in-blob account key must match a known `account_identity_fallback`.
/// Callers must supply the fetched device's JID, preserving its hosting identity.
pub fn validate_adv_with_identity_key(
    device_identity_bytes: &[u8],
    fetched_identity_key: &IdentityKeyBytes,
    account_identity_fallback: Option<&IdentityKeyBytes>,
    device_jid: &Jid,
) -> AdvValidation {
    let Ok(signed) =
        waproto::whatsapp::ADVSignedDeviceIdentityView::decode_view(device_identity_bytes)
    else {
        return AdvValidation::Invalid;
    };
    let (Some(details), Some(account_sig), Some(device_sig)) = (
        signed.details,
        signed.account_signature,
        signed.device_signature,
    ) else {
        return AdvValidation::Invalid;
    };
    let (Ok(account_sig), Ok(device_sig)) = (
        <&[u8; 64]>::try_from(account_sig),
        <&[u8; 64]>::try_from(device_sig),
    ) else {
        return AdvValidation::Invalid;
    };
    let Ok(identity_details) = waproto::whatsapp::ADVDeviceIdentityView::decode_view(details)
    else {
        return AdvValidation::Invalid;
    };
    // WA Web `e.accountSignatureKey || t`: prefer the in-blob key, else the
    // caller-supplied trusted identity. An empty field counts as absent.
    let account_key: &[u8] = match signed.account_signature_key {
        Some(k) if !k.is_empty() => k,
        _ => match account_identity_fallback {
            Some(f) => f.as_bytes() as &[u8],
            None => return AdvValidation::NoAccountKey,
        },
    };
    // A self-consistent certificate must not replace an already trusted primary.
    if let Some(trusted) = account_identity_fallback
        && account_key != trusted.as_bytes() as &[u8]
    {
        return AdvValidation::Invalid;
    }
    let (Ok(account_pub), Ok(device_pub)) = (
        PublicKey::from_djb_public_key_bytes(account_key),
        PublicKey::from_djb_public_key_bytes(fetched_identity_key.as_bytes()),
    ) else {
        return AdvValidation::Invalid;
    };

    let account_msg =
        AccountSignatureMessage::new(details, &device_pub, identity_details.device_type);
    if !account_pub.verify_signature(account_msg.as_bytes(), account_sig) {
        return AdvValidation::Invalid;
    }

    let kind = if device_jid.is_hosted() {
        DeviceSignatureKind::Hosted
    } else {
        DeviceSignatureKind::Companion
    };
    let device_msg = account_msg.for_device(&account_pub, kind);
    let verified = device_pub.verify_signature(&device_msg, device_sig);

    if verified {
        AdvValidation::Valid
    } else {
        AdvValidation::Invalid
    }
}

/// Decoded fields from `ADVKeyIndexList` protobuf.
#[derive(Debug, Clone)]
pub struct DecodedKeyIndex {
    pub raw_id: u32,
    pub timestamp: u64,
    pub current_index: u32,
    pub valid_indexes: Vec<u32>,
}

/// Decode a key-index list without authenticating it.
///
/// For diagnostics and fixtures only. Network device lists must go through
/// [`verify_key_index_list`] against the account's trusted primary identity.
pub fn decode_key_index_list(signed_bytes: &[u8]) -> Option<DecodedKeyIndex> {
    let signed = waproto::codec::adv_signed_key_index_list_decode(signed_bytes).ok()?;
    let details_bytes = signed.details.as_ref()?;
    let key_index = waproto::codec::adv_key_index_list_decode(details_bytes.as_slice()).ok()?;

    let raw_id = key_index.raw_id?;
    let timestamp = key_index.timestamp?;
    let current_index = key_index.current_index.unwrap_or(0);

    Some(DecodedKeyIndex {
        raw_id,
        timestamp,
        current_index,
        valid_indexes: key_index.valid_indexes,
    })
}

/// A verified key-index list plus the signed `accountType` from its
/// authenticated details. `account_type` is `None` when the signed
/// field is absent or carries an unknown number the codec drops. Use
/// [`effective_adv_account_type`] for the value Web predicates see.
/// The fields are private so downstream code cannot construct a
/// trust claim. The diagnostic [`decode_key_index_list`] deliberately
/// carries no account type, since nothing it returns is authenticated.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct VerifiedKeyIndexList {
    decoded: DecodedKeyIndex,
    account_type: Option<ADVEncryptionType>,
}

impl VerifiedKeyIndexList {
    pub fn decoded(&self) -> &DecodedKeyIndex {
        &self.decoded
    }

    pub fn account_type(&self) -> Option<ADVEncryptionType> {
        self.account_type
    }
}

fn verify_key_index_list_inner(
    signed_bytes: &[u8],
    account_identity: &IdentityKeyBytes,
) -> Option<VerifiedKeyIndexList> {
    let signed = waproto::whatsapp::ADVSignedKeyIndexListView::decode_view(signed_bytes).ok()?;
    verify_key_index_list_from_view(&signed, account_identity)
}

fn verify_key_index_list_from_view(
    signed: &waproto::whatsapp::ADVSignedKeyIndexListView<'_>,
    account_identity: &IdentityKeyBytes,
) -> Option<VerifiedKeyIndexList> {
    let details = signed.details?;
    let signature: &[u8; 64] = signed.account_signature?.try_into().ok()?;
    let public = PublicKey::from_djb_public_key_bytes(account_identity.as_bytes()).ok()?;
    let mut message = AdvSigBuffer::with_capacity(2 + details.len());
    message.extend_from_slice(&[6, 2]);
    message.extend_from_slice(details);
    if !public.verify_signature(&message, signature) {
        return None;
    }
    let list = waproto::codec::adv_key_index_list_decode(details).ok()?;
    Some(VerifiedKeyIndexList {
        decoded: DecodedKeyIndex {
            raw_id: list.raw_id?,
            timestamp: list.timestamp?,
            current_index: list.current_index.unwrap_or(0),
            valid_indexes: list.valid_indexes,
        },
        account_type: list.account_type,
    })
}

/// Authenticate the device list against the trusted primary identity before decoding.
/// WA Web `WAWebAdvKeyIndexSignatureVerify` signs `[6, 2] || details`.
/// Ordinary lists ignore the envelope key; only the supplied trusted key can
/// authenticate them. Hosted callers explicitly select the envelope key instead.
pub fn verify_key_index_list(
    signed_bytes: &[u8],
    account_identity: &IdentityKeyBytes,
) -> Option<DecodedKeyIndex> {
    verify_key_index_list_inner(signed_bytes, account_identity).map(|verified| verified.decoded)
}

/// Authenticate an ordinary list and return its signed account type
/// from the same authenticated parse.
pub fn verify_key_index_list_typed(
    signed_bytes: &[u8],
    account_identity: &IdentityKeyBytes,
) -> Option<VerifiedKeyIndexList> {
    verify_key_index_list_inner(signed_bytes, account_identity)
}

fn verify_hosted_key_index_list_inner(
    signed_bytes: &[u8],
) -> Option<(VerifiedKeyIndexList, IdentityKeyBytes)> {
    let signed = waproto::whatsapp::ADVSignedKeyIndexListView::decode_view(signed_bytes).ok()?;
    let identity = IdentityKeyBytes::try_from(signed.account_signature_key?).ok()?;
    let verified = verify_key_index_list_from_view(&signed, &identity)?;
    Some((verified, identity))
}

/// Verify the hosted USync branch with the envelope's account signature key.
///
/// WA Web `WAWebHandleAdvKeyIndexResultApi` selects this trust policy only
/// when the returned device list contains `isHosted`. A valid result authorizes
/// saving this account identity. Never use it as fallback for an ordinary list.
pub fn verify_hosted_key_index_list(
    signed_bytes: &[u8],
) -> Option<(DecodedKeyIndex, IdentityKeyBytes)> {
    verify_hosted_key_index_list_inner(signed_bytes)
        .map(|(verified, identity)| (verified.decoded, identity))
}

/// Authenticate a hosted list through its envelope key and return its
/// signed account type from the same authenticated parse.
pub fn verify_hosted_key_index_list_typed(
    signed_bytes: &[u8],
) -> Option<(VerifiedKeyIndexList, IdentityKeyBytes)> {
    verify_hosted_key_index_list_inner(signed_bytes)
}

/// Filter a device list using `valid_indexes` and `current_index` from an
/// `ADVKeyIndexList`, matching WA Web's filtering algorithm.
///
/// Retention rules (from `AdvDeviceNotificationApi` and `AdvKeyIndexResultApi`):
/// - Primary device (id=0): **always kept**
/// - Device with `key_index ∈ valid_indexes`: kept
/// - Device with `key_index > current_index`: kept (newer than server knows)
/// - Everything else: removed
pub fn filter_devices_by_key_index(
    devices: &[DeviceInfo],
    decoded: &DecodedKeyIndex,
) -> Vec<DeviceInfo> {
    devices
        .iter()
        .filter(|device| should_retain_device(device, decoded))
        .cloned()
        .collect()
}

/// Filter a device list in place using the same ADV key-index rules as
/// [`filter_devices_by_key_index`]. This avoids allocating and copying a second
/// list when the caller already owns its device snapshot.
pub fn retain_devices_by_key_index(devices: &mut Vec<DeviceInfo>, decoded: &DecodedKeyIndex) {
    devices.retain(|device| should_retain_device(device, decoded));
}

fn should_retain_device(device: &DeviceInfo, decoded: &DecodedKeyIndex) -> bool {
    device.device_id() == 0 || is_key_index_valid(device.key_index(), decoded)
}

/// Check if a key_index is accepted by the decoded ADV list.
/// Used to validate a newly-notified device before adding it to the registry.
///
/// WA Web `AdvDeviceNotificationApi`: device added only if
/// `keyIndex != null && (validIndexes.has(keyIndex) || keyIndex > currentIndex)`
pub fn is_key_index_valid(key_index: Option<u32>, decoded: &DecodedKeyIndex) -> bool {
    match key_index {
        Some(ki) => decoded.valid_indexes.contains(&ki) || ki > decoded.current_index,
        None => false,
    }
}

/// Account type Web predicates compare against.
///
/// Web's protobuf spec defaults `accountType` to E2EE and discards enum
/// assignments that fail the enum cast, so an absent field and an unknown
/// number both arrive as E2EE. This codec maps both to `None`, so the
/// effective value matches once `None` becomes E2EE here.
pub fn effective_adv_account_type(wire: Option<ADVEncryptionType>) -> ADVEncryptionType {
    wire.unwrap_or(ADVEncryptionType::E2EE)
}

/// Whether a device-add notification must clear the stored record for an
/// account-type change. `stored` is the type last observed for the
/// account, or `None` when no type was ever stored (a legacy record).
/// Web `WAWebHandleAdvDeviceNotificationApi.handleDeviceAddNotification`
/// clears only when a stored type exists and differs from the incoming
/// effective type, so a missing stored type never clears on this path.
pub fn notification_adv_account_type_changed(
    stored: Option<ADVEncryptionType>,
    incoming_wire: Option<ADVEncryptionType>,
) -> bool {
    stored.is_some_and(|stored| stored != effective_adv_account_type(incoming_wire))
}

/// Whether a USync result must clear the stored record for an
/// account-type change. Web `WAWebHandleAdvKeyIndexResultApi` adds one
/// clause the notification path lacks. An incoming HOSTED also clears
/// against a missing stored type.
pub fn usync_adv_account_type_changed(
    stored: Option<ADVEncryptionType>,
    incoming_wire: Option<ADVEncryptionType>,
) -> bool {
    let incoming = effective_adv_account_type(incoming_wire);
    stored.is_some_and(|stored| stored != incoming)
        || (incoming == ADVEncryptionType::HOSTED && stored != Some(ADVEncryptionType::HOSTED))
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::test_util::{ENCRYPTION_TYPES, TEST_PN, device_cases};
    use super::*;
    use waproto::protobuf::Message;

    fn dev(id: u16, key_index: Option<u32>) -> DeviceInfo {
        DeviceInfo::new(id, key_index)
    }

    #[test]
    fn signed_key_index_list_rejects_tampering_missing_signature_and_foreign_primary() {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let foreign = KeyPair::generate(&mut rng);
        let mut list = waproto::whatsapp::ADVKeyIndexList::default();
        list.raw_id = Some(7);
        list.timestamp = Some(42);
        list.current_index = Some(2);
        list.valid_indexes = vec![1, 2];
        let details = list.encode_to_vec();
        let signature = account
            .private_key
            .calculate_signature(&[&[6, 2], details.as_slice()].concat(), &mut rng)
            .unwrap();
        let mut signed = waproto::whatsapp::ADVSignedKeyIndexList::default();
        signed.details = Some(details);
        signed.account_signature = Some(signature.to_vec());
        assert_eq!(
            verify_key_index_list(&signed.encode_to_vec(), &id32(&account))
                .unwrap()
                .valid_indexes,
            vec![1, 2]
        );
        assert!(verify_key_index_list(&signed.encode_to_vec(), &id32(&foreign)).is_none());
        // whatspec ae388092 / Web 2.3000.1052559453, verified bundle
        // 33f068d88cd48d1bc584bc03a3f68aa9a2332fa698616c0975d4aa84d69f04d8:
        // WAWebAdvKeyIndexSignatureVerify [730918,731530) verifies details and
        // signature with its explicit key; the ordinary decoder [731532,733849)
        // never compares accountSignatureKey. Metadata cannot veto valid trust.
        signed.account_signature_key = Some(id32(&foreign).as_bytes().to_vec());
        assert!(verify_key_index_list(&signed.encode_to_vec(), &id32(&account)).is_some());
        assert!(verify_key_index_list(&signed.encode_to_vec(), &id32(&foreign)).is_none());
        assert!(verify_hosted_key_index_list(&signed.encode_to_vec()).is_none());
        signed.account_signature_key = None;
        signed.details.as_mut().unwrap().push(0);
        assert!(verify_key_index_list(&signed.encode_to_vec(), &id32(&account)).is_none());
        signed.account_signature = None;
        assert!(verify_key_index_list(&signed.encode_to_vec(), &id32(&account)).is_none());
    }

    #[test]
    /// Hosted verification requires its key, signature and complete signed details.
    fn hosted_key_index_requires_embedded_key_and_authenticated_complete_details() {
        use crate::libsignal::protocol::KeyPair;
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let mut details = waproto::whatsapp::ADVKeyIndexList::default();
        details.raw_id = Some(7);
        details.timestamp = Some(42);
        details.current_index = Some(1);
        details.valid_indexes = vec![1];
        let mut signed = waproto::whatsapp::ADVSignedKeyIndexList::default();
        signed.details = Some(details.encode_to_vec());
        signed.account_signature_key = Some(account.public_key.public_key_bytes().to_vec());
        let sign = |signed: &mut waproto::whatsapp::ADVSignedKeyIndexList| {
            signed.account_signature = Some(
                account
                    .private_key
                    .calculate_signature(
                        &[&[6, 2], signed.details.as_deref().unwrap()].concat(),
                        &mut rand::make_rng::<rand::rngs::StdRng>(),
                    )
                    .unwrap()
                    .to_vec(),
            );
        };
        sign(&mut signed);
        let (_, key) = verify_hosted_key_index_list(&signed.encode_to_vec()).unwrap();
        assert_eq!(key.as_bytes(), account.public_key.public_key_bytes());
        let valid = signed.clone();
        for missing in [None, Some(vec![]), Some(vec![1; 31]), Some(vec![1; 33])] {
            signed = valid.clone();
            signed.account_signature_key = missing;
            assert!(verify_hosted_key_index_list(&signed.encode_to_vec()).is_none());
        }
        signed = valid.clone();
        signed.account_signature.as_mut().unwrap()[0] ^= 1;
        assert!(verify_hosted_key_index_list(&signed.encode_to_vec()).is_none());
        signed = valid.clone();
        signed.account_signature = None;
        assert!(verify_hosted_key_index_list(&signed.encode_to_vec()).is_none());
        for no_timestamp in [true, false] {
            let mut incomplete = details.clone();
            if no_timestamp {
                incomplete.timestamp = None;
            } else {
                incomplete.raw_id = None;
            }
            signed = valid.clone();
            signed.details = Some(incomplete.encode_to_vec());
            sign(&mut signed);
            assert!(verify_hosted_key_index_list(&signed.encode_to_vec()).is_none());
        }
        assert!(verify_hosted_key_index_list(&[255]).is_none());
    }

    #[test]
    fn signed_key_index_envelopes_preserve_wire_and_signature_semantics() {
        use waproto::protobuf::encoding::{put_bytes_field, put_varint};
        use waproto::whatsapp::{ADVKeyIndexList, ADVSignedKeyIndexListView};

        fn field(out: &mut Vec<u8>, number: u32, value: &[u8]) {
            put_bytes_field(number, value, out);
        }

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let foreign = KeyPair::generate(&mut rng);
        let account_key = id32(&account);
        let foreign_key = id32(&foreign);
        let mut list = ADVKeyIndexList::default();
        list.raw_id = Some(7);
        list.timestamp = Some(42);
        list.current_index = Some(2);
        list.valid_indexes = vec![1, 2];
        let first = list.encode_to_vec();
        list.raw_id = Some(9);
        let second = list.encode_to_vec();
        let sign = |details: &[u8]| {
            account
                .private_key
                .calculate_signature(
                    &[&[6, 2], details].concat(),
                    &mut rand::make_rng::<rand::rngs::StdRng>(),
                )
                .unwrap()
                .to_vec()
        };
        let first_signature = sign(&first);
        let second_signature = sign(&second);

        let mut cases: Vec<(Vec<u8>, Option<u32>, Option<u32>)> = Vec::new();
        let mut canonical = Vec::new();
        field(&mut canonical, 1, &first);
        field(&mut canonical, 2, &first_signature);
        field(&mut canonical, 3, account_key.as_bytes());
        cases.push((canonical.clone(), Some(7), Some(7)));

        let mut duplicate_details = canonical.clone();
        field(&mut duplicate_details, 1, &second);
        field(&mut duplicate_details, 2, &second_signature);
        cases.push((duplicate_details.clone(), Some(9), Some(9)));
        field(&mut duplicate_details, 1, &first);
        cases.push((duplicate_details, None, None));

        let mut duplicate_key = canonical.clone();
        field(&mut duplicate_key, 3, foreign_key.as_bytes());
        cases.push((duplicate_key.clone(), Some(7), None));
        field(&mut duplicate_key, 3, account_key.as_bytes());
        cases.push((duplicate_key, Some(7), Some(7)));

        let mut unknown = canonical.clone();
        put_varint(100 << 3, &mut unknown);
        put_varint(123, &mut unknown);
        cases.push((unknown, Some(7), Some(7)));

        let mut invalid_wire = canonical.clone();
        put_varint(1 << 3, &mut invalid_wire);
        put_varint(7, &mut invalid_wire);
        cases.push((invalid_wire, None, None));
        let mut truncated = canonical.clone();
        truncated.extend_from_slice(&[0x0a, 0x80]);
        cases.push((truncated, None, None));
        let mut empty_details = canonical.clone();
        field(&mut empty_details, 1, &[]);
        cases.push((empty_details, None, None));

        let mut overlong_tag = vec![0x8a, 0];
        put_varint(first.len() as u64, &mut overlong_tag);
        overlong_tag.extend_from_slice(&first);
        field(&mut overlong_tag, 2, &first_signature);
        field(&mut overlong_tag, 3, account_key.as_bytes());
        cases.push((overlong_tag, Some(7), Some(7)));

        let mut modified_details = first.clone();
        put_varint(100 << 3, &mut modified_details);
        put_varint(1, &mut modified_details);
        let mut signed_different_bytes = Vec::new();
        field(&mut signed_different_bytes, 1, &modified_details);
        field(&mut signed_different_bytes, 2, &first_signature);
        field(&mut signed_different_bytes, 3, account_key.as_bytes());
        cases.push((signed_different_bytes, None, None));
        let mut signed_exact_bytes = Vec::new();
        field(&mut signed_exact_bytes, 1, &modified_details);
        field(&mut signed_exact_bytes, 2, &sign(&modified_details));
        field(&mut signed_exact_bytes, 3, account_key.as_bytes());
        cases.push((signed_exact_bytes, Some(7), Some(7)));

        for (wire, ordinary, hosted) in cases {
            let view = ADVSignedKeyIndexListView::decode_view(&wire);
            let owned = waproto::codec::adv_signed_key_index_list_decode(&wire);
            assert_eq!(
                view.as_ref().err(),
                owned.as_ref().err(),
                "wire={wire:02x?}"
            );
            if let (Ok(view), Ok(owned)) = (view, owned) {
                assert_eq!(view.details, owned.details.as_deref());
                assert_eq!(view.account_signature, owned.account_signature.as_deref());
                assert_eq!(
                    view.account_signature_key,
                    owned.account_signature_key.as_deref()
                );
            }
            let actual = verify_key_index_list(&wire, &account_key);
            assert_eq!(
                actual.as_ref().map(|value| value.raw_id),
                ordinary,
                "wire={wire:02x?}"
            );
            if let Some(value) = actual {
                assert_eq!((value.timestamp, value.current_index), (42, 2));
                assert_eq!(value.valid_indexes, [1, 2]);
            }
            let actual_hosted = verify_hosted_key_index_list(&wire);
            assert_eq!(
                actual_hosted.as_ref().map(|(value, _)| value.raw_id),
                hosted
            );
            if let Some((_, key)) = actual_hosted {
                assert_eq!(key, account_key);
            }
        }
    }

    #[test]
    fn signed_key_index_owned_and_view_apply_the_same_decode_limits() {
        use waproto::protobuf::{DecodeOptions, encoding::put_varint};
        use waproto::whatsapp::{ADVSignedKeyIndexList, ADVSignedKeyIndexListView};

        let mut wire = vec![0x0a, 0];
        for _ in 0..3 {
            put_varint(100 << 3, &mut wire);
            put_varint(1, &mut wire);
        }
        for limit in [0, 1, 2, 3, 4] {
            let options = DecodeOptions::new().with_unknown_field_limit(limit);
            let owned = options.decode_from_slice::<ADVSignedKeyIndexList>(&wire);
            let view = options.decode_view::<ADVSignedKeyIndexListView<'_>>(&wire);
            assert_eq!(owned.as_ref().err(), view.as_ref().err(), "limit={limit}");
            assert_eq!(owned.is_ok(), limit >= 3);
        }
        for limit in [0, wire.len() - 1, wire.len(), wire.len() + 1] {
            let options = DecodeOptions::new().with_max_message_size(limit);
            let owned = options.decode_from_slice::<ADVSignedKeyIndexList>(&wire);
            let view = options.decode_view::<ADVSignedKeyIndexListView<'_>>(&wire);
            assert_eq!(owned.as_ref().err(), view.as_ref().err(), "limit={limit}");
            assert_eq!(owned.is_ok(), limit >= wire.len());
        }
        let group = [0x0a, 0, 0xa3, 0x06, 0x08, 1, 0xa4, 0x06];
        for limit in [0, 1, 2] {
            let options = DecodeOptions::new().with_recursion_limit(limit);
            let owned = options.decode_from_slice::<ADVSignedKeyIndexList>(&group);
            let view = options.decode_view::<ADVSignedKeyIndexListView<'_>>(&group);
            assert_eq!(owned.as_ref().err(), view.as_ref().err(), "limit={limit}");
            if limit == 0 {
                assert_eq!(
                    owned,
                    Err(waproto::protobuf::DecodeError::RecursionLimitExceeded)
                );
            } else {
                assert!(owned.is_ok(), "limit={limit}");
            }
        }
    }

    #[test]
    fn primary_device_always_kept() {
        let devices = vec![dev(0, None), dev(5, Some(3))];
        let decoded = DecodedKeyIndex {
            raw_id: 1,
            timestamp: 100,
            current_index: 10,
            valid_indexes: vec![], // empty — nothing valid
        };
        let result = filter_devices_by_key_index(&devices, &decoded);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].device_id(), 0);
    }

    #[test]
    fn valid_index_kept_invalid_removed() {
        let devices = vec![dev(0, None), dev(11, Some(5)), dev(12, Some(7))];
        let decoded = DecodedKeyIndex {
            raw_id: 1,
            timestamp: 100,
            current_index: 10,
            valid_indexes: vec![7], // only key_index=7 is valid
        };
        let result = filter_devices_by_key_index(&devices, &decoded);
        assert_eq!(result.len(), 2); // device 0 + device 12
        assert!(result.iter().any(|d| d.device_id() == 0));
        assert!(result.iter().any(|d| d.device_id() == 12));
        assert!(!result.iter().any(|d| d.device_id() == 11));
    }

    #[test]
    fn device_newer_than_current_index_kept() {
        let devices = vec![dev(0, None), dev(15, Some(20))];
        let decoded = DecodedKeyIndex {
            raw_id: 1,
            timestamp: 100,
            current_index: 10,
            valid_indexes: vec![7],
        };
        let result = filter_devices_by_key_index(&devices, &decoded);
        assert_eq!(result.len(), 2); // device 0 + device 15 (key_index 20 > current 10)
    }

    #[test]
    fn device_without_key_index_removed() {
        // WA Web: h.has(null) → false, null > y → false → device removed
        let devices = vec![dev(0, None), dev(5, None)];
        let decoded = DecodedKeyIndex {
            raw_id: 1,
            timestamp: 100,
            current_index: 10,
            valid_indexes: vec![7],
        };
        let result = filter_devices_by_key_index(&devices, &decoded);
        assert_eq!(result.len(), 1); // only primary device kept
        assert_eq!(result[0].device_id(), 0);
    }

    #[test]
    fn is_key_index_valid_in_valid_set() {
        let decoded = DecodedKeyIndex {
            raw_id: 1,
            timestamp: 100,
            current_index: 5,
            valid_indexes: vec![3, 7],
        };
        assert!(is_key_index_valid(Some(3), &decoded));
        assert!(is_key_index_valid(Some(7), &decoded));
    }

    #[test]
    fn is_key_index_valid_not_in_valid_set() {
        let decoded = DecodedKeyIndex {
            raw_id: 1,
            timestamp: 100,
            current_index: 5,
            valid_indexes: vec![3, 7],
        };
        assert!(!is_key_index_valid(Some(4), &decoded));
    }

    #[test]
    fn is_key_index_valid_newer_than_current() {
        let decoded = DecodedKeyIndex {
            raw_id: 1,
            timestamp: 100,
            current_index: 5,
            valid_indexes: vec![3],
        };
        assert!(is_key_index_valid(Some(10), &decoded));
    }

    #[test]
    fn is_key_index_valid_none_rejected() {
        let decoded = DecodedKeyIndex {
            raw_id: 1,
            timestamp: 100,
            current_index: 5,
            valid_indexes: vec![3, 7],
        };
        assert!(!is_key_index_valid(None, &decoded));
    }

    #[test]
    fn decode_roundtrip() {
        use waproto::protobuf::Message;

        let key_index = {
            let mut proto_ = waproto::whatsapp::ADVKeyIndexList::default();
            proto_.raw_id = Some(42);
            proto_.timestamp = Some(1000);
            proto_.current_index = Some(5);
            proto_.valid_indexes = vec![3, 5, 7];
            proto_
        };
        let details = key_index.encode_to_vec();

        let signed = {
            let mut proto_ = waproto::whatsapp::ADVSignedKeyIndexList::default();
            proto_.details = Some(details);
            proto_
        };
        let bytes = signed.encode_to_vec();

        let decoded = decode_key_index_list(&bytes).unwrap();
        assert_eq!(decoded.raw_id, 42);
        assert_eq!(decoded.timestamp, 1000);
        assert_eq!(decoded.current_index, 5);
        assert_eq!(decoded.valid_indexes, vec![3, 5, 7]);
    }

    #[test]
    fn verified_key_index_list_preserves_signed_account_type() {
        use waproto::protobuf::Message;

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let sign = |details: &[u8]| {
            let signature = account
                .private_key
                .calculate_signature(
                    &[&[6, 2], details].concat(),
                    &mut rand::make_rng::<rand::rngs::StdRng>(),
                )
                .unwrap()
                .to_vec();
            let mut signed = waproto::whatsapp::ADVSignedKeyIndexList::default();
            signed.details = Some(details.to_vec());
            signed.account_signature = Some(signature);
            signed.encode_to_vec()
        };
        for wire_type in [
            None,
            Some(ADVEncryptionType::E2EE),
            Some(ADVEncryptionType::HOSTED),
            Some(ADVEncryptionType::NON_E2EE),
        ] {
            let mut list = waproto::whatsapp::ADVKeyIndexList::default();
            list.raw_id = Some(7);
            list.timestamp = Some(42);
            list.current_index = Some(1);
            list.valid_indexes = vec![1];
            list.account_type = wire_type;
            let bytes = sign(&list.encode_to_vec());
            let verified = verify_key_index_list_typed(&bytes, &id32(&account)).unwrap();
            assert_eq!(verified.decoded().raw_id, 7);
            assert_eq!(verified.account_type(), wire_type, "wire={wire_type:?}");
            assert_eq!(
                effective_adv_account_type(verified.account_type()),
                wire_type.unwrap_or(ADVEncryptionType::E2EE),
                "effective for wire={wire_type:?}"
            );
            // The same account type from a foreign signer never verifies.
            let foreign = KeyPair::generate(&mut rng);
            assert!(verify_key_index_list_typed(&bytes, &id32(&foreign)).is_none());
        }
        // Rewriting the signed type after signing breaks authentication.
        let mut list = waproto::whatsapp::ADVKeyIndexList::default();
        list.raw_id = Some(7);
        list.timestamp = Some(42);
        list.account_type = Some(ADVEncryptionType::E2EE);
        let mut tampered =
            waproto::codec::adv_signed_key_index_list_decode(&sign(&list.encode_to_vec())).unwrap();
        list.account_type = Some(ADVEncryptionType::HOSTED);
        tampered.details = Some(list.encode_to_vec());
        assert!(
            verify_key_index_list_typed(&tampered.encode_to_vec(), &id32(&account)).is_none(),
            "an unsigned account-type rewrite must not verify"
        );
        // The hosted envelope path carries the same authenticated type.
        let mut hosted_signed =
            waproto::codec::adv_signed_key_index_list_decode(&sign(&list.encode_to_vec())).unwrap();
        hosted_signed.account_signature_key = Some(account.public_key.public_key_bytes().to_vec());
        let (hosted, key) =
            verify_hosted_key_index_list_typed(&hosted_signed.encode_to_vec()).unwrap();
        assert_eq!(key, id32(&account));
        assert_eq!(hosted.account_type(), Some(ADVEncryptionType::HOSTED));
    }

    #[test]
    fn verified_key_index_list_unknown_account_type_uses_the_absent_wire_value() {
        use waproto::protobuf::Message;

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let mut list = waproto::whatsapp::ADVKeyIndexList::default();
        list.raw_id = Some(7);
        list.timestamp = Some(42);
        list.current_index = Some(1);
        list.valid_indexes = vec![1];
        let mut details = list.encode_to_vec();
        details.extend_from_slice(&[0x28, 99]);
        let signature = account
            .private_key
            .calculate_signature(&[&[6, 2], details.as_slice()].concat(), &mut rng)
            .unwrap()
            .to_vec();
        let mut signed = waproto::whatsapp::ADVSignedKeyIndexList::default();
        signed.details = Some(details);
        signed.account_signature = Some(signature);
        let verified =
            verify_key_index_list_typed(&signed.encode_to_vec(), &id32(&account)).unwrap();
        assert_eq!(verified.account_type(), None);
        assert_eq!(
            effective_adv_account_type(verified.account_type()),
            ADVEncryptionType::E2EE
        );
    }

    #[test]
    fn account_type_change_predicates_match_web_notification_and_usync() {
        use ADVEncryptionType as Type;
        let incoming = [
            None,
            Some(Type::E2EE),
            Some(Type::HOSTED),
            Some(Type::NON_E2EE),
        ];
        // Rows are stored types in [missing, E2EE, HOSTED, NON_E2EE] order.
        // Columns are incoming wire values in the order above. The missing
        // row is the one place the paths differ, on incoming HOSTED only.
        let notification = [
            [false, false, false, false],
            [false, false, true, true],
            [true, true, false, true],
            [true, true, true, false],
        ];
        let usync = [
            [false, false, true, false],
            [false, false, true, true],
            [true, true, false, true],
            [true, true, true, false],
        ];
        let stored_values = [
            None,
            Some(Type::E2EE),
            Some(Type::HOSTED),
            Some(Type::NON_E2EE),
        ];
        for (row, stored) in stored_values.iter().enumerate() {
            for (column, wire) in incoming.iter().enumerate() {
                assert_eq!(
                    notification_adv_account_type_changed(*stored, *wire),
                    notification[row][column],
                    "notification stored={stored:?} incoming={wire:?}"
                );
                assert_eq!(
                    usync_adv_account_type_changed(*stored, *wire),
                    usync[row][column],
                    "usync stored={stored:?} incoming={wire:?}"
                );
            }
        }
    }

    use crate::libsignal::protocol::KeyPair;

    /// Build a signed device-identity. When `include_account_key` is false the
    /// `account_signature_key` field is omitted (the trimmed shape the real
    /// server sends for a contact's companion device); the signatures are still
    /// made with the account key so a fallback can verify them.
    fn signed_identity_opts(
        account: &KeyPair,
        device: &KeyPair,
        details: &[u8],
        hosted: bool,
        include_account_key: bool,
    ) -> Vec<u8> {
        signed_identity_with_prefixes(
            account,
            device,
            details,
            if hosted { &[6, 5] } else { &[6, 0] },
            if hosted { &[6, 6] } else { &[6, 1] },
            include_account_key,
        )
    }

    fn signed_identity_with_prefixes(
        account: &KeyPair,
        device: &KeyPair,
        details: &[u8],
        acct_prefix: &[u8; 2],
        dev_prefix: &[u8; 2],
        include_account_key: bool,
    ) -> Vec<u8> {
        test_util::signed_identity(
            account,
            device,
            details,
            acct_prefix,
            Some(dev_prefix),
            include_account_key,
        )
        .encode_to_vec()
    }

    fn signed_identity(
        account: &KeyPair,
        device: &KeyPair,
        details: &[u8],
        hosted: bool,
    ) -> Vec<u8> {
        signed_identity_opts(account, device, details, hosted, true)
    }

    fn id32(kp: &KeyPair) -> IdentityKeyBytes {
        IdentityKeyBytes::from_bytes(*kp.public_key.public_key_bytes())
    }

    #[test]
    fn adv_chain_hosted_account_signature_with_regular_device_signature() {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let device = KeyPair::generate(&mut rng);
        let details = &[0x28, 0x01];
        let bytes = signed_identity(&account, &device, details, true);
        let mut signed = waproto::codec::adv_signed_device_identity_decode(&bytes).unwrap();
        signed.device_signature = Some(
            device
                .private_key
                .calculate_signature(
                    &[
                        &[6, 1],
                        details.as_slice(),
                        device.public_key.public_key_bytes(),
                        account.public_key.public_key_bytes(),
                    ]
                    .concat(),
                    &mut rng,
                )
                .unwrap()
                .to_vec(),
        );
        assert_eq!(
            validate_adv_with_identity_key(
                &signed.encode_to_vec(),
                &id32(&device),
                None,
                &Jid::pn_device(TEST_PN, 1)
            ),
            AdvValidation::Valid
        );
    }

    #[test]
    fn adv_prefixes_follow_signed_device_type_and_address_independently() {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let device = KeyPair::generate(&mut rng);
        let types = ENCRYPTION_TYPES;
        let addresses = device_cases();
        for account_type in types {
            for device_type in types {
                let details = {
                    let mut proto_ = waproto::whatsapp::ADVDeviceIdentity::default();
                    proto_.key_index = Some(0);
                    proto_.account_type = account_type;
                    proto_.device_type = device_type;
                    proto_
                }
                .encode_to_vec();
                let account_prefix = test_util::account_prefix(device_type);
                let wrong_account_prefix = if device_type == Some(ADVEncryptionType::HOSTED) {
                    &[6, 0]
                } else {
                    &[6, 5]
                };
                for (jid, hosted) in &addresses {
                    let device_prefix = if *hosted { &[6, 6] } else { &[6, 1] };
                    let wrong_device_prefix = if *hosted { &[6, 1] } else { &[6, 6] };
                    for include_account_key in [false, true] {
                        let fallback = (!include_account_key).then(|| id32(&account));
                        for (acct, dev, expected) in [
                            (account_prefix, device_prefix, AdvValidation::Valid),
                            (wrong_account_prefix, device_prefix, AdvValidation::Invalid),
                            (account_prefix, wrong_device_prefix, AdvValidation::Invalid),
                        ] {
                            let bytes = signed_identity_with_prefixes(
                                &account,
                                &device,
                                &details,
                                acct,
                                dev,
                                include_account_key,
                            );
                            assert_eq!(
                                validate_adv_with_identity_key(
                                    &bytes,
                                    &id32(&device),
                                    fallback.as_ref(),
                                    jid
                                ),
                                expected,
                                "account={account_type:?} device={device_type:?} jid={jid} in_blob={include_account_key} prefixes={acct:?}/{dev:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn adv_rejects_invalid_signature_lengths_without_account_key() {
        let jid = Jid::pn_device(TEST_PN, 1);
        for account_len in [0, 63, 64, 65] {
            for device_len in [0, 63, 64, 65] {
                let signed = {
                    let mut proto_ = waproto::whatsapp::ADVSignedDeviceIdentity::default();
                    proto_.details = Some(vec![0x18, 0]);
                    proto_.account_signature = Some(vec![0; account_len]);
                    proto_.device_signature = Some(vec![0; device_len]);
                    proto_
                };
                let expected = if account_len == 64 && device_len == 64 {
                    AdvValidation::NoAccountKey
                } else {
                    AdvValidation::Invalid
                };
                assert_eq!(
                    validate_adv_with_identity_key(
                        &signed.encode_to_vec(),
                        &IdentityKeyBytes::from_bytes([0; 32]),
                        None,
                        &jid
                    ),
                    expected,
                    "account_len={account_len} device_len={device_len}"
                );
            }
        }
    }

    #[test]
    fn adv_rejects_signed_malformed_details_even_without_account_key() {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let device = KeyPair::generate(&mut rng);
        for include_key in [false, true] {
            let bytes = signed_identity_with_prefixes(
                &account,
                &device,
                &[0xff],
                &[6, 0],
                &[6, 1],
                include_key,
            );
            assert_eq!(
                validate_adv_with_identity_key(
                    &bytes,
                    &id32(&device),
                    None,
                    &Jid::pn_device(TEST_PN, 1)
                ),
                AdvValidation::Invalid
            );
        }
    }

    #[test]
    fn adv_empty_account_key_uses_fallback_and_rejects_tampering() {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let device = KeyPair::generate(&mut rng);
        for hosted in [false, true] {
            let jid = Jid::pn_device(TEST_PN, if hosted { 99 } else { 1 });
            let device_prefix = if hosted { &[6, 6] } else { &[6, 1] };
            let bytes = signed_identity_with_prefixes(
                &account,
                &device,
                &[0x28, 1],
                &[6, 5],
                device_prefix,
                false,
            );
            let mut signed = waproto::codec::adv_signed_device_identity_decode(&bytes).unwrap();
            signed.account_signature_key = Some(vec![]);
            assert_eq!(
                validate_adv_with_identity_key(
                    &signed.encode_to_vec(),
                    &id32(&device),
                    Some(&id32(&account)),
                    &jid
                ),
                AdvValidation::Valid
            );
            assert_eq!(
                validate_adv_with_identity_key(&signed.encode_to_vec(), &id32(&device), None, &jid),
                AdvValidation::NoAccountKey
            );
            for field in 0..3 {
                let mut corrupt = signed.clone();
                match field {
                    0 => corrupt.account_signature.as_mut().unwrap()[0] ^= 1,
                    1 => corrupt.device_signature.as_mut().unwrap()[0] ^= 1,
                    2 => corrupt.details = Some(vec![0x28, 0]),
                    _ => unreachable!(),
                }
                assert_eq!(
                    validate_adv_with_identity_key(
                        &corrupt.encode_to_vec(),
                        &id32(&device),
                        Some(&id32(&account)),
                        &jid
                    ),
                    AdvValidation::Invalid
                );
            }
        }
    }

    #[test]
    fn adv_chain_valid_accepted() {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let device = KeyPair::generate(&mut rng);
        let bytes = signed_identity(&account, &device, b"\x18\x01", false);
        assert_eq!(
            validate_adv_with_identity_key(
                &bytes,
                &id32(&device),
                None,
                &Jid::pn_device(TEST_PN, 1)
            ),
            AdvValidation::Valid
        );
    }

    #[test]
    fn adv_chain_hosted_prefix_accepted() {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let device = KeyPair::generate(&mut rng);
        let bytes = signed_identity(&account, &device, b"\x28\x01", true);
        assert_eq!(
            validate_adv_with_identity_key(
                &bytes,
                &id32(&device),
                None,
                &Jid::pn_device(TEST_PN, 99)
            ),
            AdvValidation::Valid
        );
    }

    #[test]
    fn adv_chain_rejects_substituted_identity() {
        // A relay swaps the bundle's <identity> to its own key, but the signed
        // device-identity still binds the real one: validation must fail.
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let device = KeyPair::generate(&mut rng);
        let attacker = KeyPair::generate(&mut rng);
        let bytes = signed_identity(&account, &device, b"\x18\x01", false);
        assert_eq!(
            validate_adv_with_identity_key(
                &bytes,
                &id32(&attacker),
                None,
                &Jid::pn_device(TEST_PN, 1)
            ),
            AdvValidation::Invalid
        );
    }

    #[test]
    fn adv_chain_rejects_missing_device_signature() {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let device = KeyPair::generate(&mut rng);
        let no_dev_sig = {
            let mut proto_ = waproto::whatsapp::ADVSignedDeviceIdentity::default();
            proto_.details = Some(b"\x18\x01".to_vec());
            proto_.account_signature_key = Some(account.public_key.public_key_bytes().to_vec());
            proto_.account_signature = Some(vec![0u8; 64]);
            proto_.device_signature = None;
            proto_
        }
        .encode_to_vec();
        assert_eq!(
            validate_adv_with_identity_key(
                &no_dev_sig,
                &id32(&device),
                None,
                &Jid::pn_device(TEST_PN, 1)
            ),
            AdvValidation::Invalid
        );
    }

    #[test]
    fn adv_chain_rejects_garbage() {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let device = KeyPair::generate(&mut rng);
        assert_eq!(
            validate_adv_with_identity_key(
                &[1, 2, 3, 4],
                &id32(&device),
                None,
                &Jid::pn_device(TEST_PN, 1)
            ),
            AdvValidation::Invalid
        );
    }

    // The real server omits account_signature_key for a contact's companion
    // device. With the contact's primary identity supplied as the fallback, the
    // chain verifies — this is the regression #772 broke (it rejected outright).
    #[test]
    fn adv_chain_missing_account_key_verifies_with_fallback() {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let device = KeyPair::generate(&mut rng);
        let bytes = signed_identity_opts(&account, &device, b"\x18\x01", false, false);
        assert_eq!(
            validate_adv_with_identity_key(
                &bytes,
                &id32(&device),
                Some(&id32(&account)),
                &Jid::pn_device(TEST_PN, 1)
            ),
            AdvValidation::Valid
        );
    }

    // No in-blob key and no fallback: the chain is unverifiable, so we must NOT
    // reject (that would drop a legitimate device); the caller proceeds.
    #[test]
    fn adv_chain_missing_account_key_no_fallback_is_no_account_key() {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let device = KeyPair::generate(&mut rng);
        let bytes = signed_identity_opts(&account, &device, b"\x18\x01", false, false);
        assert_eq!(
            validate_adv_with_identity_key(
                &bytes,
                &id32(&device),
                None,
                &Jid::pn_device(TEST_PN, 1)
            ),
            AdvValidation::NoAccountKey
        );
    }

    // A wrong fallback (relay-supplied account identity) must NOT verify: the
    // account signature was made by the real account key, so a mismatched
    // fallback yields Invalid, preserving the forgery protection.
    #[test]
    fn adv_chain_missing_account_key_wrong_fallback_is_invalid() {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let device = KeyPair::generate(&mut rng);
        let attacker = KeyPair::generate(&mut rng);
        let bytes = signed_identity_opts(&account, &device, b"\x18\x01", false, false);
        assert_eq!(
            validate_adv_with_identity_key(
                &bytes,
                &id32(&device),
                Some(&id32(&attacker)),
                &Jid::pn_device(TEST_PN, 1)
            ),
            AdvValidation::Invalid
        );
    }

    // A valid certificate signed by another account cannot replace local trust.
    #[test]
    fn adv_chain_rejects_in_blob_key_that_conflicts_with_trusted_account() {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let device = KeyPair::generate(&mut rng);
        let unrelated = KeyPair::generate(&mut rng);
        let bytes = signed_identity(&account, &device, b"\x18\x01", false);
        assert_eq!(
            validate_adv_with_identity_key(
                &bytes,
                &id32(&device),
                Some(&id32(&unrelated)),
                &Jid::pn_device(TEST_PN, 1)
            ),
            AdvValidation::Invalid
        );
    }
}
