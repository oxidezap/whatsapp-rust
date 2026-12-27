use crate::libsignal::protocol::{IdentityKey, PreKeyBundle, PreKeyId, PublicKey, SignedPreKeyId};
use crate::types::byte_roles::{
    IdentityKeyBytes, KyberPreKeySignature, KyberPublicKey, PreKeyBundleHash,
    SignedPreKeyPublicKey, SignedPreKeySignature,
};
use std::collections::HashMap;
use wacore_binary::CompactString;
use wacore_binary::Jid;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Node, NodeRef};
use waproto::protobuf::MessageView as _;

/// A device the server refused to hand a bundle for, named individually.
#[derive(Debug, Clone)]
pub struct RejectedDevice {
    pub jid: Jid,
    /// The `<error code>` the server attached; `406` means unregistered.
    pub code: u16,
}

/// What one prekey fetch produced: the bundles it did return, and the devices
/// it named as rejected.
///
/// Kept apart because they call for opposite responses. A missing bundle is
/// ambiguous and the device is simply skipped this round; a rejected one is the
/// server telling us which cached device is gone, which is the only per-device
/// signal a batch-wide failure cannot give.
#[derive(Default)]
pub struct PreKeyFetchOutcome {
    pub bundles: HashMap<Jid, PreKeyBundle>,
    pub rejected: Vec<RejectedDevice>,
}

pub struct PreKeyUtils;

pub(crate) fn companion_identity_bytes<'a>(node: &'a NodeRef<'_>) -> Option<&'a [u8]> {
    let keys = node.get_optional_child("keys").unwrap_or(node);
    node.get_optional_child("device-identity")
        .or_else(|| keys.get_optional_child("device-identity"))
        .and_then(|node| node.content_bytes())
}

#[derive(Debug, thiserror::Error)]
#[error("<list> not found in pre-key response")]
pub struct MissingPreKeyList;

#[derive(thiserror::Error)]
enum PreKeyBundleError {
    #[error("Expected bytes in node content")]
    ExpectedBytes,
    #[error("Error getting prekeys: {0}")]
    Server(String),
    #[error("Invalid registration ID length")]
    InvalidRegistrationLength,
    #[error("Invalid identity key length: got {0}, expected 32")]
    InvalidIdentityLength(usize),
    #[error("Missing signed prekey")]
    MissingSignedPreKey,
    #[error("companion ADV account identity unavailable")]
    MissingAccountIdentity,
    #[error("device-identity ADV validation failed for companion {0}")]
    InvalidDeviceIdentity(Jid),
    #[error("companion prekey bundle omits device identity")]
    MissingDeviceIdentity,
    #[error("Missing pre-key value")]
    MissingPreKeyValue,
    #[error("Invalid pre-key value length")]
    InvalidPreKeyLength,
    #[error("Signed pre-key is missing ID or value")]
    MissingSignedPreKeyFields,
    #[error("Missing signed pre-key signature")]
    MissingSignature,
    #[error("Invalid signature length")]
    InvalidSignatureLength,
    #[error("{0}")]
    Signal(#[from] crate::libsignal::protocol::SignalProtocolError),
    #[error("{0}")]
    Curve(#[from] crate::libsignal::core::CurveError),
    #[error("{0}")]
    Decode(#[from] waproto::protobuf::DecodeError),
}

debug_as_display!(PreKeyBundleError);

/// Compute SHA-1 digest of a key bundle for validation against server.
///
/// Matches WA Web's `validateLocalKeyBundle` hash computation:
/// SHA-1(identity_pub_key || signed_prekey_pub || signed_prekey_signature || prekey_pub_1 || ...)
pub fn compute_key_bundle_digest(
    identity_pub_key: &IdentityKeyBytes,
    signed_prekey_pub: &SignedPreKeyPublicKey,
    signed_prekey_signature: &SignedPreKeySignature,
    prekey_pubkeys: &[&[u8]],
) -> PreKeyBundleHash {
    let digest = try_compute_key_bundle_digest(
        identity_pub_key,
        signed_prekey_pub,
        signed_prekey_signature,
        prekey_pubkeys
            .iter()
            .copied()
            .map(Ok::<_, std::convert::Infallible>),
    );
    match digest {
        Ok(digest) => digest,
        Err(error) => match error {},
    }
}

/// Hash the bundle in order, stopping at the first unavailable public key.
pub fn try_compute_key_bundle_digest<'a, E>(
    identity_pub_key: &IdentityKeyBytes,
    signed_prekey_pub: &SignedPreKeyPublicKey,
    signed_prekey_signature: &SignedPreKeySignature,
    prekey_pubkeys: impl IntoIterator<Item = Result<&'a [u8], E>>,
) -> Result<PreKeyBundleHash, E> {
    use sha1::Digest;
    let mut hasher = sha1::Sha1::new();
    hasher.update(identity_pub_key.as_bytes());
    hasher.update(signed_prekey_pub.as_bytes());
    hasher.update(signed_prekey_signature.as_bytes());
    for pk in prekey_pubkeys {
        hasher.update(pk?);
    }
    Ok(PreKeyBundleHash::from_vec(hasher.finalize().to_vec()))
}

/// SHA-256 digest of a key bundle that includes Kyber keys, as
/// `WARequestPreKeyDigestProtocol` computes it for a 32-byte server hash:
/// identity, signed prekey, its signature, the listed classic prekeys in
/// server order, then the Kyber last-resort key and its signature, then the
/// listed one-time Kyber keys sorted by ID. The caller sorts `kyber_pubkeys`.
pub fn try_compute_pq_key_bundle_digest<'a, E>(
    identity_pub_key: &IdentityKeyBytes,
    signed_prekey_pub: &SignedPreKeyPublicKey,
    signed_prekey_signature: &SignedPreKeySignature,
    prekey_pubkeys: impl IntoIterator<Item = Result<&'a [u8], E>>,
    kyber_last_resort: Option<(&KyberPublicKey, &KyberPreKeySignature)>,
    kyber_pubkeys: impl IntoIterator<Item = &'a KyberPublicKey>,
) -> Result<PreKeyBundleHash, E> {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(identity_pub_key.as_bytes());
    hasher.update(signed_prekey_pub.as_bytes());
    hasher.update(signed_prekey_signature.as_bytes());
    for pk in prekey_pubkeys {
        hasher.update(pk?);
    }
    if let Some((public, signature)) = kyber_last_resort {
        hasher.update(public.as_slice());
        hasher.update(signature.as_bytes());
    }
    for pk in kyber_pubkeys {
        hasher.update(pk.as_slice());
    }
    Ok(PreKeyBundleHash::from_vec(hasher.finalize().to_vec()))
}

/// Schema wire type for a `PreKeyRecordStructure` field, if known: `id` is
/// varint (0), `publicKey`/`privateKey` are length-delimited (2). Unknown
/// fields carry no expectation and keep skip-by-wire-type handling.
fn expected_prekey_wire_type(field_number: u32) -> Option<u32> {
    match field_number {
        1 => Some(0),
        2 | 3 => Some(2),
        _ => None,
    }
}

/// Extract the `publicKey` field (tag 2) from a protobuf-encoded
/// PreKeyRecordStructure without a full prost decode.
///
/// Validates the record framing end-to-end: a malformed varint, a truncated
/// length-delimited/fixed field, or an unsupported wire type (e.g. the
/// deprecated group types) yields `None` — the same records a full
/// `PreKeyRecordStructure::decode` rejects. This keeps callers that skip on
/// `None` (the pre-key upload and the digestKey check) from admitting a record
/// this device could not later decode. Uses last-one-wins semantics for a
/// repeated `publicKey` field, per the protobuf spec.
pub fn extract_prekey_public_key(record: &[u8]) -> Option<&[u8]> {
    let mut pos = 0;
    let mut result: Option<&[u8]> = None;
    while pos < record.len() {
        let (tag, consumed) = decode_varint(&record[pos..])?;
        let tag = u32::try_from(tag).ok()?;
        let field_number = tag >> 3;
        if field_number == 0 {
            return None;
        }
        let wire_type = tag & 0x7;
        // Fail closed on a known field with a mismatched wire type, matching
        // the reference decoder; unknown fields are skipped by wire type.
        if expected_prekey_wire_type(field_number).is_some_and(|e| e != wire_type) {
            return None;
        }
        pos += consumed;
        match wire_type {
            // varint
            0 => {
                let (_, c) = decode_varint(&record[pos..])?;
                pos += c;
            }
            // length-delimited
            2 => {
                let (len, c) = decode_varint(&record[pos..])?;
                pos += c;
                // Checked: an attacker-chosen length must not overflow `pos + len`
                // (or truncate on 32-bit targets) before the bounds check.
                let len = usize::try_from(len).ok()?;
                let end = pos.checked_add(len).filter(|&end| end <= record.len())?;
                if field_number == 2 {
                    result = Some(&record[pos..end]);
                }
                pos = end;
            }
            // fixed64
            1 => {
                if pos + 8 > record.len() {
                    return None;
                }
                pos += 8;
            }
            // fixed32
            5 => {
                if pos + 4 > record.len() {
                    return None;
                }
                pos += 4;
            }
            // Unsupported / invalid wire type (groups, reserved): reject the record.
            _ => return None,
        }
    }
    result
}

fn decode_varint(buf: &[u8]) -> Option<(u64, usize)> {
    let mut result: u64 = 0;
    for (i, &byte) in buf.iter().enumerate().take(10) {
        // The 10th byte (i==9) carries the highest bits; only the low bit
        // is valid payload (64 - 9*7 = 1). Reject if more bits are set.
        if i == 9 && (byte & 0x7F) > 1 {
            return None;
        }
        result |= ((byte & 0x7F) as u64) << (i * 7);
        if byte & 0x80 == 0 {
            return Some((result, i + 1));
        }
    }
    None
}

impl PreKeyUtils {
    pub fn build_fetch_prekeys_request(jids: &[Jid], reason: Option<&str>) -> Node {
        Self::build_fetch_prekeys_request_with_pq(jids, reason, false)
    }

    /// [`Self::build_fetch_prekeys_request`] with `pqsupport="true"` on the
    /// `<key>` node when `pq_support` is set.
    pub fn build_fetch_prekeys_request_with_pq(
        jids: &[Jid],
        reason: Option<&str>,
        pq_support: bool,
    ) -> Node {
        let user_nodes = jids.iter().map(|jid| {
            let mut user_builder = NodeBuilder::new("user").attr("jid", jid);
            if let Some(r) = reason {
                user_builder = user_builder.attr("reason", r);
            }
            user_builder.build()
        });

        let mut key = NodeBuilder::new("key");
        if pq_support {
            key = key.attr("pqsupport", "true");
        }
        key.children(user_nodes).build()
    }

    pub fn build_upload_prekeys_request<'a>(
        registration_id: u32,
        identity_key_bytes: &[u8],
        signed_pre_key_id: u32,
        signed_pre_key_public_bytes: &[u8],
        signed_pre_key_signature: &[u8],
        pre_keys: impl IntoIterator<Item = (u32, &'a [u8])>,
    ) -> Vec<Node> {
        let pre_keys = pre_keys.into_iter();
        let (lower, upper) = pre_keys.size_hint();
        let mut pre_key_nodes = Vec::with_capacity(upper.unwrap_or(lower));
        for (pre_key_id, public_bytes) in pre_keys {
            let node = NodeBuilder::new("key")
                .children([
                    NodeBuilder::new("id")
                        .bytes(pre_key_id.to_be_bytes()[1..].to_vec())
                        .build(),
                    NodeBuilder::new("value").bytes(public_bytes).build(),
                ])
                .build();
            pre_key_nodes.push(node);
        }

        let signed_pre_key_node = NodeBuilder::new("skey")
            .children([
                NodeBuilder::new("id")
                    .bytes(signed_pre_key_id.to_be_bytes()[1..].to_vec())
                    .build(),
                NodeBuilder::new("value")
                    .bytes(signed_pre_key_public_bytes)
                    .build(),
                NodeBuilder::new("signature")
                    .bytes(signed_pre_key_signature)
                    .build(),
            ])
            .build();

        vec![
            NodeBuilder::new("registration")
                .bytes(registration_id.to_be_bytes().to_vec())
                .build(),
            NodeBuilder::new("type").bytes(vec![5u8]).build(),
            NodeBuilder::new("identity")
                .bytes(identity_key_bytes)
                .build(),
            NodeBuilder::new("list").children(pre_key_nodes).build(),
            signed_pre_key_node,
        ]
    }

    /// Parse a prekey-fetch response into bundles.
    ///
    /// `account_identities` maps a (normalized) companion JID to its account's
    /// primary (device 0) identity key, used as the ADV `account_signature_key`
    /// fallback when the server omits that field from `<device-identity>` (the
    /// normal case for a contact's companion device). The caller pre-loads these
    /// from the identity store; pass an empty map when no fallback is available.
    pub fn parse_prekeys_response(
        resp_node: &NodeRef<'_>,
        account_identities: &HashMap<Jid, IdentityKeyBytes>,
    ) -> Result<PreKeyFetchOutcome, MissingPreKeyList> {
        let list_node = resp_node
            .get_optional_child("list")
            .ok_or(MissingPreKeyList)?;

        let children = list_node.children().unwrap_or_default();
        // A normal fanout fetch includes the primary and companions together.
        // Authenticate the primary's signed prekey first so trimmed companion
        // certificates can use the same first-contact identity as Signal.
        let mut primary_identities = HashMap::new();
        for user in children {
            let Some(jid) = user.attrs().optional_jid("jid") else {
                continue;
            };
            if jid.device != 0 || jid.user.contains(':') {
                continue;
            }
            let Ok(bundle) = Self::node_to_pre_key_bundle_ref(&jid, user, None) else {
                continue;
            };
            let Ok(identity) = bundle.identity_key() else {
                continue;
            };
            let (Ok(prekey), Ok(signature)) = (
                bundle.signed_pre_key_public(),
                bundle.signed_pre_key_signature(),
            ) else {
                continue;
            };
            if identity
                .public_key()
                .verify_signature(&prekey.serialize(), signature)
            {
                primary_identities.insert(
                    jid,
                    IdentityKeyBytes::from_bytes(*identity.public_key().public_key_bytes()),
                );
            }
        }
        let mut outcome = PreKeyFetchOutcome {
            bundles: HashMap::with_capacity(children.len()),
            rejected: Vec::new(),
        };
        for user_node_ref in children {
            if user_node_ref.tag != "user" {
                continue;
            }
            // A `<user>` whose jid is missing or unparseable names no device, and
            // the default would name device 0 of an empty user -- an address a
            // rejection must never be recorded against.
            let Some(named) = user_node_ref.attrs().optional_jid("jid") else {
                log::warn!("prekey response carried a <user> with no usable jid; skipping");
                continue;
            };
            let mut jid = named;
            if jid.device == 0
                && matches!(
                    jid.server,
                    wacore_binary::Server::Pn | wacore_binary::Server::Lid
                )
                && let Some((user_base, device_str)) = jid.user.split_once(':')
                && let Ok(device) = device_str.parse::<u16>()
            {
                jid.user = CompactString::from(user_base);
                jid.device = device;
            }
            // A rejected device answers with an `<error>` in place of its key
            // material, which is how the server names the one device a
            // batch-wide failure cannot. Distinguished from a malformed bundle
            // because only this one means "this device is gone": the caller
            // refreshes that device list, and the rest of the batch is
            // unaffected. Mirrors WA Web's `FetchKeyBundlesUserError` arm,
            // which collects per-item errors alongside the bundles.
            if let Some(error_node) = user_node_ref.get_optional_child("error") {
                // Narrowed, not truncated: `65942 as u16` is 406, so a cast
                // would let an out-of-range code arrive as the one value that
                // makes us refresh a device list. A code we cannot read names
                // nothing we can act on, so the entry is dropped rather than
                // guessed at.
                match error_node
                    .attrs()
                    .optional_u64("code")
                    .and_then(|raw| u16::try_from(raw).ok())
                {
                    Some(code) => {
                        log::debug!("prekey fetch rejected {} with code {code}", jid.observe());
                        outcome.rejected.push(RejectedDevice { jid, code });
                    }
                    None => log::warn!(
                        "prekey fetch rejected {} with an unreadable code; ignoring",
                        jid.observe()
                    ),
                }
                continue;
            }
            let account_identity = account_identities
                .get(&jid)
                .or_else(|| primary_identities.get(&crate::types::jid::adv_account_jid(&jid)));
            let bundle =
                match Self::node_to_pre_key_bundle_ref(&jid, user_node_ref, account_identity) {
                    Ok(b) => b,
                    Err(e) => {
                        log::warn!("Failed to parse prekey bundle for {}: {}", jid, e);
                        continue;
                    }
                };
            outcome.bundles.insert(jid, bundle);
        }

        Ok(outcome)
    }

    fn node_to_pre_key_bundle_ref(
        jid: &Jid,
        node: &NodeRef<'_>,
        account_identity: Option<&IdentityKeyBytes>,
    ) -> Result<PreKeyBundle, PreKeyBundleError> {
        use crate::xml::DisplayableNodeRef;
        use wacore_binary::NodeContentRef;

        // Borrows out of the decoded node instead of copying: every value in a
        // bundle is fixed-width and ends up in an array, so the owned `Vec` this
        // used to hand back was allocated only to be length-checked, copied out
        // and dropped. With the `<value>` and `<signature>` reads below that is
        // five allocations per device, on a path that runs for every device of
        // every user in a fetch.
        fn extract_bytes_ref<'a>(
            node: Option<&'a NodeRef<'_>>,
        ) -> Result<&'a [u8], PreKeyBundleError> {
            match node.and_then(|n| n.content.as_ref()) {
                Some(NodeContentRef::Bytes(b)) => Ok(b.as_ref()),
                _ => Err(PreKeyBundleError::ExpectedBytes),
            }
        }

        if let Some(error_node) = node.get_optional_child("error") {
            return Err(PreKeyBundleError::Server(
                DisplayableNodeRef(error_node).to_string(),
            ));
        }

        let reg_id_bytes = extract_bytes_ref(node.get_optional_child("registration"))?;
        let registration_id = u32::from_be_bytes(
            <[u8; 4]>::try_from(reg_id_bytes)
                .map_err(|_| PreKeyBundleError::InvalidRegistrationLength)?,
        );

        let keys_node = node.get_optional_child("keys").unwrap_or(node);

        let identity_key_bytes = extract_bytes_ref(keys_node.get_optional_child("identity"))?;
        let identity_key_array: [u8; 32] = identity_key_bytes
            .try_into()
            .map_err(|_| PreKeyBundleError::InvalidIdentityLength(identity_key_bytes.len()))?;
        let identity_key =
            IdentityKey::new(PublicKey::from_djb_public_key_bytes(&identity_key_array)?);

        let mut pre_key_tuple = None;
        if let Some(pre_key_node) = keys_node.get_optional_child("key")
            && let Some((id, key_bytes)) = Self::node_to_pre_key_ref(pre_key_node)?
        {
            let pre_key_id: PreKeyId = id.into();
            let pre_key_public = PublicKey::from_djb_public_key_bytes(&key_bytes)?;
            pre_key_tuple = Some((pre_key_id, pre_key_public));
        }

        let signed_pre_key_node = keys_node
            .get_optional_child("skey")
            .ok_or(PreKeyBundleError::MissingSignedPreKey)?;
        let (signed_pre_key_id_u32, signed_pre_key_public_bytes, signed_pre_key_signature) =
            Self::node_to_signed_pre_key_ref(signed_pre_key_node)?;

        let signed_pre_key_id: SignedPreKeyId = signed_pre_key_id_u32.into();
        let signed_pre_key_public =
            PublicKey::from_djb_public_key_bytes(&signed_pre_key_public_bytes)?;

        let mut bundle = PreKeyBundle::new(
            registration_id,
            (jid.device as u32).into(),
            pre_key_tuple,
            signed_pre_key_id,
            signed_pre_key_public,
            signed_pre_key_signature.to_vec(),
            identity_key,
        )?;

        // Only a `pqsupport` fetch returns `<pqkey>`. Its signature is checked
        // when the bundle is processed, where a forged key fails the session.
        if let Some(kyber) = crate::iq::prekeys::KyberPreKeyNode::from_bundle_node(keys_node)
            .or_else(|| crate::iq::prekeys::KyberPreKeyNode::from_bundle_node(node))
        {
            bundle = bundle.with_kyber_pre_key(
                kyber.id.into(),
                kyber.public.into_vec(),
                kyber.signature.as_bytes(),
            )?;
        }

        // Companion devices (device != 0) carry a <device-identity> that ADV-binds
        // the fetched identity key to the account, so a relay can't substitute a
        // fabricated identity. Matches WA Web SessionApi.createSignalSession. The
        // account key is the in-blob `account_signature_key` or, when the server
        // omits it (the normal case for a contact's companion), the account's
        // primary identity from the store (`account_identity`). Invalid → reject
        // the bundle. A missing certificate or primary identity also fails closed.
        if jid.device != 0 {
            let device_identity = companion_identity_bytes(node);
            match device_identity {
                Some(di) => match crate::adv::validate_adv_with_identity_key(
                    di,
                    &IdentityKeyBytes::from_bytes(identity_key_array),
                    account_identity,
                    jid,
                ) {
                    crate::adv::AdvValidation::Valid => {
                        let signed =
                            waproto::whatsapp::ADVSignedDeviceIdentityView::decode_view(di)?;
                        let key = account_identity
                            .map(|key| key.as_bytes() as &[u8])
                            .or(signed.account_signature_key.filter(|key| !key.is_empty()))
                            .ok_or(PreKeyBundleError::MissingAccountIdentity)?;
                        let parent = IdentityKey::new(PublicKey::from_djb_public_key_bytes(key)?);
                        bundle = bundle.with_account_identity(parent);
                    }
                    crate::adv::AdvValidation::Invalid => {
                        return Err(PreKeyBundleError::InvalidDeviceIdentity(jid.clone()));
                    }
                    crate::adv::AdvValidation::NoAccountKey => {
                        return Err(PreKeyBundleError::MissingAccountIdentity);
                    }
                },
                None => return Err(PreKeyBundleError::MissingDeviceIdentity),
            }
        }

        Ok(bundle)
    }

    fn node_to_pre_key_ref(
        node: &NodeRef<'_>,
    ) -> Result<Option<(u32, [u8; 32])>, PreKeyBundleError> {
        use wacore_binary::NodeContentRef;

        let id_content = node
            .get_optional_child("id")
            .and_then(|n| n.content.as_ref());

        let id = match id_content {
            Some(NodeContentRef::Bytes(b)) if !b.is_empty() => {
                if b.len() == 3 {
                    Some(u32::from_be_bytes([0, b[0], b[1], b[2]]))
                } else if let Ok(s) = std::str::from_utf8(b.as_ref()) {
                    let trimmed_s = s.trim();
                    if trimmed_s.is_empty() {
                        None
                    } else {
                        u32::from_str_radix(trimmed_s, 16).ok()
                    }
                } else {
                    None
                }
            }
            _ => None,
        };

        let id = match id {
            Some(val) => val,
            None => return Ok(None),
        };

        let value_bytes = node
            .get_optional_child("value")
            .and_then(|n| n.content.as_ref())
            .and_then(|c| {
                if let NodeContentRef::Bytes(b) = c {
                    Some(b.as_ref())
                } else {
                    None
                }
            })
            .ok_or(PreKeyBundleError::MissingPreKeyValue)?;
        let value_arr = <[u8; 32]>::try_from(value_bytes)
            .map_err(|_| PreKeyBundleError::InvalidPreKeyLength)?;
        Ok(Some((id, value_arr)))
    }

    fn node_to_signed_pre_key_ref(
        node: &NodeRef<'_>,
    ) -> Result<(u32, [u8; 32], [u8; 64]), PreKeyBundleError> {
        use wacore_binary::NodeContentRef;

        let (id, public_key_bytes) = match Self::node_to_pre_key_ref(node)? {
            Some((id, key)) => (id, key),
            None => return Err(PreKeyBundleError::MissingSignedPreKeyFields),
        };
        let signature_bytes = node
            .get_optional_child("signature")
            .and_then(|n| n.content.as_ref())
            .and_then(|c| {
                if let NodeContentRef::Bytes(b) = c {
                    Some(b.as_ref())
                } else {
                    None
                }
            })
            .ok_or(PreKeyBundleError::MissingSignature)?;
        let sig_arr = <[u8; 64]>::try_from(signature_bytes)
            .map_err(|_| PreKeyBundleError::InvalidSignatureLength)?;
        Ok((id, public_key_bytes, sig_arr))
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use crate::iq::prekeys::PreKeyBundleUserNode;
    use crate::libsignal::protocol::KeyPair;
    use crate::protocol::ProtocolNode;

    use wacore_binary::NodeValue;

    #[test]
    fn extract_prekey_public_key_rejects_overflowing_length() {
        let max_len = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01];

        // Field 2 (publicKey), length-delimited, length u64::MAX.
        let mut record = vec![0x12];
        record.extend_from_slice(&max_len);
        record.push(0x00);
        assert_eq!(extract_prekey_public_key(&record), None);

        // Skipped field 1, length-delimited, length u64::MAX.
        let mut record = vec![0x0A];
        record.extend_from_slice(&max_len);
        record.push(0x00);
        assert_eq!(extract_prekey_public_key(&record), None);
    }

    #[test]
    fn extract_prekey_public_key_rejects_invalid_tags() {
        use waproto::protobuf::Message;

        fn encode_varint(mut v: u64) -> Vec<u8> {
            let mut out = Vec::new();
            loop {
                let mut b = (v & 0x7F) as u8;
                v >>= 7;
                if v != 0 {
                    b |= 0x80;
                }
                out.push(b);
                if v == 0 {
                    break;
                }
            }
            out
        }

        let valid_record = {
            let mut proto_ = waproto::whatsapp::PreKeyRecordStructure::default();
            proto_.id = Some(1);
            proto_.public_key = Some(vec![0x05u8; 33]);
            proto_.private_key = Some(vec![0x09u8; 32]);
            proto_
        }
        .encode_to_vec();

        // Tag whose low 32 bits of (tag >> 3) alias field 2 (publicKey).
        let aliased_tag = (((1u64 << 32) | 2) << 3) | 2;
        let mut aliased = encode_varint(aliased_tag);
        aliased.push(4);
        aliased.extend_from_slice(&[0xAA; 4]);
        assert!(waproto::whatsapp::PreKeyRecordStructure::decode(&mut aliased.as_slice()).is_err());
        assert_eq!(extract_prekey_public_key(&aliased), None);

        // Trailing invalid tags after an otherwise valid record must also be rejected:
        // field 0, first tag above u32::MAX (2^32), and MAX_FIELD_NUMBER + 1.
        for bad_tag in [0u64, 1u64 << 32, (1u64 << 29) << 3] {
            let mut malformed = valid_record.clone();
            malformed.extend_from_slice(&encode_varint(bad_tag));
            malformed.push(0x00); // varint value 0
            assert!(
                waproto::whatsapp::PreKeyRecordStructure::decode(&mut malformed.as_slice())
                    .is_err(),
                "prost must reject tag {bad_tag:#x}"
            );
            assert_eq!(
                extract_prekey_public_key(&malformed),
                None,
                "extractor must reject tag {bad_tag:#x}"
            );
        }
    }

    #[test]
    fn prekey_response_requires_list() {
        let response = NodeBuilder::new("iq").build();
        assert!(matches!(
            PreKeyUtils::parse_prekeys_response(&response.as_node_ref(), &HashMap::new()),
            Err(MissingPreKeyList)
        ));
    }

    #[test]
    fn extract_prekey_public_key_matches_full_decode_validation() {
        use waproto::protobuf::Message;
        let public_key = vec![0x05u8; 33];
        let record = {
            let mut proto_ = waproto::whatsapp::PreKeyRecordStructure::default();
            proto_.id = Some(1);
            proto_.public_key = Some(public_key.clone());
            proto_.private_key = Some(vec![0x09u8; 32]);
            proto_
        }
        .encode_to_vec();

        // Well-formed record: the extractor returns the public key.
        assert_eq!(
            extract_prekey_public_key(&record),
            Some(public_key.as_slice())
        );

        // Truncating into the trailing private_key field leaves a valid publicKey
        // earlier in the buffer but a malformed tail. A full prost decode rejects
        // it; the extractor must agree (return None) so the upload path never ships
        // a record the consume path's full decode would later reject.
        let truncated = &record[..record.len() - 1];
        assert!(waproto::whatsapp::PreKeyRecordStructure::decode_from_slice(truncated).is_err());
        assert_eq!(extract_prekey_public_key(truncated), None);

        // A malformed varint in a trailing field (10 continuation bytes that never
        // terminate): a full decode errors on the bad varint, and the extractor
        // agrees even though a valid publicKey precedes it.
        let mut bad_varint = record.clone();
        bad_varint.push(0x08); // field 1, wire type 0 (varint)
        bad_varint.extend_from_slice(&[0xFF; 10]);
        assert!(
            waproto::whatsapp::PreKeyRecordStructure::decode_from_slice(&bad_varint[..]).is_err()
        );
        assert_eq!(extract_prekey_public_key(&bad_varint), None);

        // An unsupported wire type (3 = start group): prost rejects the dangling
        // group, and the extractor rejects every wire type it cannot frame.
        let mut bad_wire = record.clone();
        bad_wire.push(0x0B); // field 1, wire type 3 (start group)
        assert!(
            waproto::whatsapp::PreKeyRecordStructure::decode_from_slice(&bad_wire[..]).is_err()
        );
        assert_eq!(extract_prekey_public_key(&bad_wire), None);

        fn encode_varint(mut v: u64) -> Vec<u8> {
            let mut out = Vec::new();
            loop {
                let mut b = (v & 0x7F) as u8;
                v >>= 7;
                if v != 0 {
                    b |= 0x80;
                }
                out.push(b);
                if v == 0 {
                    break;
                }
            }
            out
        }

        // Unknown fields keep protobuf forward compatibility: well-formed
        // unknown fields of every framable wire type are skipped and the
        // valid record behind them still yields its public key.
        let unknown_prefixes: Vec<Vec<u8>> = vec![
            {
                let mut v = encode_varint(99 << 3);
                v.push(0x2A);
                v
            },
            {
                let mut v = encode_varint((99 << 3) | 2);
                v.push(0x01);
                v.push(0xAA);
                v
            },
            {
                let mut v = encode_varint((99 << 3) | 1);
                v.extend_from_slice(&[0u8; 8]);
                v
            },
            {
                let mut v = encode_varint((99 << 3) | 5);
                v.extend_from_slice(&[0u8; 4]);
                v
            },
        ];
        for prefix in unknown_prefixes {
            let mut with_unknown = prefix;
            with_unknown.extend_from_slice(&record);
            assert!(
                waproto::whatsapp::PreKeyRecordStructure::decode_from_slice(&with_unknown).is_ok(),
                "reference decoder must accept well-formed unknown fields"
            );
            assert_eq!(
                extract_prekey_public_key(&with_unknown),
                Some(public_key.as_slice())
            );
        }
    }

    #[test]
    fn expected_prekey_wire_type_matches_schema() {
        // whatsapp.proto PreKeyRecordStructure: id=1 uint32 (varint),
        // publicKey=2 / privateKey=3 bytes (length-delimited). Field 0 is
        // invalid and any other field is unknown, so neither carries an
        // expectation.
        assert_eq!(expected_prekey_wire_type(1), Some(0));
        assert_eq!(expected_prekey_wire_type(2), Some(2));
        assert_eq!(expected_prekey_wire_type(3), Some(2));
        assert_eq!(expected_prekey_wire_type(0), None);
        assert_eq!(expected_prekey_wire_type(99), None);
    }

    fn mock_device_key() -> &'static KeyPair {
        static KEY: std::sync::OnceLock<KeyPair> = std::sync::OnceLock::new();
        KEY.get_or_init(|| KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>()))
    }

    fn mock_certificate() -> Vec<u8> {
        use waproto::protobuf::Message;
        let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        crate::adv::test_util::signed_identity(
            &account,
            mock_device_key(),
            b"\x18\x01",
            &[6, 0],
            Some(&[6, 1]),
            true,
        )
        .encode_to_vec()
    }

    fn create_mock_bundle(device_id: u32) -> PreKeyBundle {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let signed_prekey_pair = KeyPair::generate(&mut rng);
        let prekey_pair = KeyPair::generate(&mut rng);

        PreKeyBundle::new(
            1,
            device_id.into(),
            Some((1u32.into(), prekey_pair.public_key)),
            2u32.into(),
            signed_prekey_pair.public_key,
            vec![0u8; 64],
            IdentityKey::new(mock_device_key().public_key),
        )
        .expect("Failed to create PreKeyBundle")
    }

    #[test]
    fn test_parse_prekeys_response_normalizes_lid_device_jid() {
        let base_jid = Jid::lid_device("100000012345678", 33);
        let bundle = create_mock_bundle(33);
        let mut user_node = PreKeyBundleUserNode::from_bundle(
            base_jid.clone(),
            &bundle,
            Some(crate::types::byte_roles::DeviceIdentityBytes::from_vec(
                mock_certificate(),
            )),
        )
        .expect("build bundle node")
        .into_node();

        let raw_jid = Jid {
            user: "100000012345678:33".into(),
            server: wacore_binary::Server::Lid,
            agent: 1,
            device: 0,
            integrator: 0,
        };
        user_node
            .attrs
            .insert("jid".to_string(), NodeValue::Jid(raw_jid.clone()));

        let response = NodeBuilder::new("iq")
            .children([NodeBuilder::new("list").children([user_node]).build()])
            .build();

        let bundles = PreKeyUtils::parse_prekeys_response(&response.as_node_ref(), &HashMap::new())
            .expect("parse bundles")
            .bundles;
        assert!(bundles.contains_key(&base_jid));
        assert!(!bundles.contains_key(&raw_jid));

        let parsed_jid = bundles.keys().next().expect("parsed jid");
        assert_eq!(parsed_jid.user, base_jid.user);
        assert_eq!(parsed_jid.device, base_jid.device);
        // The server's stray agent byte rides along on the parsed key rather than
        // being scrubbed off it. It is inert on a LID, so it never reaches
        // identity — which is what the two `contains_key` assertions above prove,
        // and what the scrubbing used to be needed for.
        assert_eq!(parsed_jid.agent, 1);
    }

    /// The server names a rejected device inside its own `<user>`, which is the
    /// per-device signal a batch-wide `406` cannot give. The rest of the batch
    /// must come back intact, or one absent device would cost the send every
    /// other device in it.
    #[test]
    fn a_rejected_user_is_named_without_costing_the_rest_of_the_batch() {
        let good_jid = Jid::lid_device("100000012345678", 1);
        let gone_jid = Jid::lid_device("100000087654321", 2);

        let good = PreKeyBundleUserNode::from_bundle(
            good_jid.clone(),
            &create_mock_bundle(1),
            Some(crate::types::byte_roles::DeviceIdentityBytes::from_vec(
                mock_certificate(),
            )),
        )
        .expect("build bundle node")
        .into_node();

        // What the server sends in place of key material for a device it no
        // longer knows: an <error> where the bundle would be.
        let gone = NodeBuilder::new("user")
            .attr("jid", NodeValue::Jid(gone_jid.clone()))
            .children([NodeBuilder::new("error")
                .attr("code", "406")
                .attr("text", "not-acceptable")
                .build()])
            .build();

        let response = NodeBuilder::new("iq")
            .children([NodeBuilder::new("list").children([good, gone]).build()])
            .build();

        let outcome = PreKeyUtils::parse_prekeys_response(&response.as_node_ref(), &HashMap::new())
            .expect("a rejected user must not fail the whole parse");

        assert!(
            outcome.bundles.contains_key(&good_jid),
            "the healthy device still gets its bundle"
        );
        assert!(
            !outcome.bundles.contains_key(&gone_jid),
            "the rejected device has no bundle to give"
        );
        assert_eq!(outcome.rejected.len(), 1);
        assert_eq!(outcome.rejected[0].jid, gone_jid);
        assert_eq!(
            outcome.rejected[0].code, 406,
            "the code is what separates an unregistered device from another refusal"
        );
    }

    /// `65942 as u16` is exactly 406, so a truncating cast turns an
    /// out-of-range code into the one value that makes the caller refresh a
    /// device list. The rejection is dropped instead of being invented.
    #[test]
    fn an_out_of_range_error_code_is_not_narrowed_into_a_406() {
        let gone_jid = Jid::lid_device("100000087654321", 2);
        assert_eq!(65942_u64 as u16, 406, "the cast this guards against");

        let gone = NodeBuilder::new("user")
            .attr("jid", NodeValue::Jid(gone_jid.clone()))
            .children([NodeBuilder::new("error").attr("code", "65942").build()])
            .build();
        let response = NodeBuilder::new("iq")
            .children([NodeBuilder::new("list").children([gone]).build()])
            .build();

        let outcome = PreKeyUtils::parse_prekeys_response(&response.as_node_ref(), &HashMap::new())
            .expect("parse");

        assert!(
            outcome.rejected.is_empty(),
            "an unreadable code must not be recorded as a rejection"
        );
        assert!(outcome.bundles.is_empty());
    }

    /// A `<user>` with no usable jid names no device. Defaulting it would record
    /// the rejection against device 0 of an empty user and refresh whatever
    /// that resolves to.
    #[test]
    fn a_user_without_a_usable_jid_is_skipped_rather_than_defaulted() {
        for attrs in [None, Some("not a jid")] {
            let mut builder = NodeBuilder::new("user");
            if let Some(raw) = attrs {
                builder = builder.attr("jid", raw);
            }
            let user = builder
                .children([NodeBuilder::new("error").attr("code", "406").build()])
                .build();
            let response = NodeBuilder::new("iq")
                .children([NodeBuilder::new("list").children([user]).build()])
                .build();

            let outcome =
                PreKeyUtils::parse_prekeys_response(&response.as_node_ref(), &HashMap::new())
                    .expect("parse");

            assert!(
                outcome.rejected.is_empty(),
                "a rejection with no device to name must not be recorded ({attrs:?})"
            );
        }
    }

    /// The code travels intact for values that do fit, since it is what decides
    /// whether the caller acts at all.
    #[test]
    fn a_rejection_keeps_the_code_the_server_sent() {
        for code in [400_u16, 406, 503] {
            let jid = Jid::lid_device("100000011112222", 3);
            let user = NodeBuilder::new("user")
                .attr("jid", NodeValue::Jid(jid.clone()))
                .children([NodeBuilder::new("error")
                    .attr("code", code.to_string())
                    .build()])
                .build();
            let response = NodeBuilder::new("iq")
                .children([NodeBuilder::new("list").children([user]).build()])
                .build();

            let outcome =
                PreKeyUtils::parse_prekeys_response(&response.as_node_ref(), &HashMap::new())
                    .expect("parse");

            assert_eq!(outcome.rejected.len(), 1);
            assert_eq!(outcome.rejected[0].code, code);
        }
    }

    fn parse_one(
        jid: Jid,
        device_identity: Option<crate::types::byte_roles::DeviceIdentityBytes>,
    ) -> HashMap<Jid, PreKeyBundle> {
        let bundle = create_mock_bundle(jid.device as u32);
        let user_node = PreKeyBundleUserNode::from_bundle(jid, &bundle, device_identity)
            .expect("build bundle node")
            .into_node();
        let response = NodeBuilder::new("iq")
            .children([NodeBuilder::new("list").children([user_node]).build()])
            .build();
        PreKeyUtils::parse_prekeys_response(&response.as_node_ref(), &HashMap::new())
            .expect("parse bundles")
            .bundles
    }

    /// Hosted companion bundles require an authenticated ordinary primary from the same response.
    #[test]
    fn hosted_prekey_bootstrap_uses_the_ordinary_primary_in_the_same_response() {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let device = KeyPair::generate(&mut rng);
        for primary in [Jid::pn("12025550186"), Jid::lid("100000000000186")] {
            for hosted in [false, true] {
                let companion = primary.with_device_hosting(if hosted { 99 } else { 7 }, hosted);
                let make_bundle = |key: &KeyPair| {
                    let mut rng = rand::make_rng::<rand::rngs::StdRng>();
                    let signed = KeyPair::generate(&mut rng);
                    PreKeyBundle::new(
                        1,
                        0u32.into(),
                        None,
                        1u32.into(),
                        signed.public_key,
                        key.private_key
                            .calculate_signature(&signed.public_key.serialize(), &mut rng)
                            .unwrap()
                            .to_vec(),
                        IdentityKey::new(key.public_key),
                    )
                    .unwrap()
                };
                let certificate = waproto::codec::adv_signed_device_identity_to_vec(
                    &crate::adv::test_util::signed_identity(
                        &account,
                        &device,
                        b"\x18\x07",
                        &[6, 0],
                        Some(if hosted { &[6, 6] } else { &[6, 1] }),
                        false,
                    ),
                );
                let device_node = PreKeyBundleUserNode::from_bundle(
                    companion.clone(),
                    &make_bundle(&device),
                    Some(crate::types::byte_roles::DeviceIdentityBytes::from_vec(
                        certificate,
                    )),
                )
                .unwrap()
                .into_node();
                let primary_node = PreKeyBundleUserNode::from_bundle(
                    primary.clone(),
                    &make_bundle(&account),
                    None,
                )
                .unwrap()
                .into_node();
                let response = NodeBuilder::new("iq")
                    .children([NodeBuilder::new("list")
                        .children([device_node, primary_node])
                        .build()])
                    .build();
                let outcome =
                    PreKeyUtils::parse_prekeys_response(&response.as_node_ref(), &HashMap::new())
                        .unwrap();
                let bundle = outcome
                    .bundles
                    .get(&companion)
                    .expect("companion certified by ordinary primary");
                assert_eq!(
                    bundle
                        .account_identity()
                        .unwrap()
                        .public_key()
                        .public_key_bytes(),
                    account.public_key.public_key_bytes()
                );
                assert!(outcome.bundles.contains_key(&primary));
                if hosted {
                    assert!(!outcome.bundles.contains_key(&companion.with_device(0)));
                }
            }
        }
    }

    #[test]
    fn prekey_fetch_validates_mixed_and_hosted_adv_chains() {
        use crate::adv::test_util;
        use waproto::protobuf::Message;
        use waproto::whatsapp as wa;
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let device = KeyPair::generate(&mut rng);
        let account_key = account.public_key.public_key_bytes();
        for (jid, hosted_device) in test_util::device_cases() {
            let bundle = PreKeyBundle::new(
                1,
                u32::from(jid.device).into(),
                Some((1u32.into(), device.public_key)),
                2u32.into(),
                device.public_key,
                vec![0; 64],
                IdentityKey::new(device.public_key),
            )
            .unwrap();
            for device_type in test_util::ENCRYPTION_TYPES {
                let details = {
                    let mut proto = wa::ADVDeviceIdentity::default();
                    proto.key_index = Some(0);
                    proto.device_type = device_type;
                    proto
                }
                .encode_to_vec();
                let acct_prefix = test_util::account_prefix(device_type);
                for include_account_key in [false, true] {
                    for correct_device_prefix in [false, true] {
                        let dev_prefix: &[u8; 2] = if hosted_device == correct_device_prefix {
                            &[6, 6]
                        } else {
                            &[6, 1]
                        };
                        let signed = test_util::signed_identity(
                            &account,
                            &device,
                            &details,
                            acct_prefix,
                            Some(dev_prefix),
                            include_account_key,
                        );
                        let user = PreKeyBundleUserNode::from_bundle(
                            jid.clone(),
                            &bundle,
                            Some(crate::types::byte_roles::DeviceIdentityBytes::from_vec(
                                signed.encode_to_vec(),
                            )),
                        )
                        .unwrap()
                        .into_node();
                        let response = NodeBuilder::new("iq")
                            .children([NodeBuilder::new("list").children([user]).build()])
                            .build();
                        let fallbacks = HashMap::from([(
                            jid.clone(),
                            IdentityKeyBytes::from_bytes(*account_key),
                        )]);
                        let outcome = PreKeyUtils::parse_prekeys_response(
                            &response.as_node_ref(),
                            &fallbacks,
                        )
                        .unwrap();
                        assert_eq!(
                            outcome.bundles.contains_key(&jid),
                            correct_device_prefix,
                            "jid={jid} device_type={device_type:?} in_blob={include_account_key}"
                        );
                        if let Some(bundle) = outcome.bundles.get(&jid) {
                            assert_eq!(
                                bundle
                                    .account_identity()
                                    .unwrap()
                                    .public_key()
                                    .public_key_bytes(),
                                account_key
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn parse_skips_companion_bundle_with_invalid_device_identity() {
        let companion = Jid::lid_device("100000012345678", 33);
        let bundles = parse_one(
            companion.clone(),
            Some(crate::types::byte_roles::DeviceIdentityBytes::from_vec(
                vec![0xDE, 0xAD, 0xBE, 0xEF],
            )),
        );
        assert!(
            !bundles.contains_key(&companion),
            "companion bundle with an unverifiable device-identity must be dropped"
        );
    }

    #[test]
    fn parse_rejects_companion_without_a_trusted_account_key() {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let device = KeyPair::generate(&mut rng);
        let companion = Jid::lid_device("100000012345678", 33);
        let di = trimmed_device_identity(&account, &device, b"\x18\x01");
        assert!(
            !parse_one(
                companion,
                Some(crate::types::byte_roles::DeviceIdentityBytes::from_vec(di))
            )
            .contains_key(&Jid::lid_device("100000012345678", 33))
        );
    }

    #[test]
    fn parse_rejects_companion_without_a_certificate() {
        let companion = Jid::lid_device("100000012345678", 33);
        assert!(!parse_one(companion.clone(), None).contains_key(&companion));
    }

    #[test]
    fn parse_keeps_primary_bundle_ignoring_device_identity() {
        // device 0 is the account's primary: ADV validation does not apply, so a
        // junk device-identity must not get it dropped.
        let primary = Jid::lid_device("100000012345678", 0);
        let bundles = parse_one(
            primary.clone(),
            Some(crate::types::byte_roles::DeviceIdentityBytes::from_vec(
                vec![0xDE, 0xAD, 0xBE, 0xEF],
            )),
        );
        assert!(bundles.contains_key(&primary));
    }

    /// Encode an ADVSignedDeviceIdentity without the account_signature_key field.
    fn trimmed_device_identity(account: &KeyPair, device: &KeyPair, details: &[u8]) -> Vec<u8> {
        use waproto::protobuf::Message;
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let identity = device.public_key.public_key_bytes();
        let account_key = account.public_key.public_key_bytes();
        let account_sig = account
            .private_key
            .calculate_signature(&[&[6u8, 0][..], details, identity].concat(), &mut rng)
            .unwrap()
            .to_vec();
        let device_sig = device
            .private_key
            .calculate_signature(
                &[&[6u8, 1][..], details, identity, account_key].concat(),
                &mut rng,
            )
            .unwrap()
            .to_vec();
        {
            let mut proto_ = waproto::whatsapp::ADVSignedDeviceIdentity::default();
            proto_.details = Some(details.to_vec());
            proto_.account_signature_key = None;
            proto_.account_signature = Some(account_sig);
            proto_.device_signature = Some(device_sig);
            proto_
        }
        .encode_to_vec()
    }
}
