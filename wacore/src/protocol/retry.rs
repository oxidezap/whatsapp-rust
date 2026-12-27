//! Pure helpers for retry receipt protocol logic.
//!
//! Constants and utility functions for parsing retry receipts. These have no
//! runtime dependencies (`self`, `Client`, spawn, sleep). All orchestration
//! (session management, message resend, cache interaction) remains in
//! `whatsapp-rust/src/retry.rs`.
use crate::types::byte_roles::{DeviceIdentityBytes, SignedPreKeySignature};

use crate::iq::prekeys::{OneTimePreKeyNode, SignedPreKeyNode};
use crate::libsignal::protocol::PublicKey;
use crate::protocol::ProtocolNode;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Node, NodeContent, NodeRef};

/// Maximum retry attempts we'll honor (matches WhatsApp Web's MAX_RETRY = 5).
/// We refuse to resend if the requester has already retried this many times.
pub const MAX_RETRY_COUNT: u8 = 5;

/// Minimum retry count before we include keys in retry receipts.
/// WhatsApp Web only includes keys when retryCount >= 2, giving the first
/// retry a chance to succeed without key exchange overhead.
pub const MIN_RETRY_COUNT_FOR_KEYS: u8 = 2;

/// Minimum retry count before we start tracking base keys.
/// WhatsApp Web saves base key on retry 2, checks on retry > 2.
pub const MIN_RETRY_FOR_BASE_KEY_CHECK: u8 = 2;

pub const RECREATE_SESSION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3600);

/// Admission verdict for a retry receipt's self-declared `count`.
///
/// The count is remote-controlled, so it is parsed as a wide integer and
/// refused at [`MAX_RETRY_COUNT`] before it can narrow to the `u8` the rest
/// of the retry path carries: a `u8` parse would fail on `count="256"` and
/// a fallback would resurrect it as a first retry, escaping the cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryCount {
    /// Below the cap; `0` is WA Web's missing-attribute value.
    Admitted(u8),
    /// At or above the cap, however large the declared value, or a present
    /// count with no integer prefix to parse.
    Refused,
}

/// Parse a present `count` value the way JS `parseInt(value, 10)` does:
/// skip leading JS whitespace, take an optional sign, then the longest
/// ASCII digit run, ignoring the rest. `None` means the value held no
/// digit run at all, which is where WA Web's `attrInt` throws.
fn parse_declared_count(raw: &str) -> Option<RetryCount> {
    // JS whitespace is Rust's Unicode `White_Space` set plus U+FEFF and
    // minus U+0085.
    let raw =
        raw.trim_start_matches(|c: char| (c.is_whitespace() && c != '\u{0085}') || c == '\u{feff}');
    let (negative, digits) = match raw.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, raw.strip_prefix('+').unwrap_or(raw)),
    };
    let mut digit_bytes = digits.bytes();
    let first = digit_bytes.next().filter(|b| b.is_ascii_digit())?;
    if negative {
        // WA Web admits a negative count (it is below the cap); every
        // downstream decision treats it like the missing-attribute `0`.
        return Some(RetryCount::Admitted(0));
    }
    // Saturating accumulation with an early cap exit: a digit run too wide
    // for any integer is still a declared count far above the cap.
    let mut count = u32::from(first - b'0');
    if count >= u32::from(MAX_RETRY_COUNT) {
        return Some(RetryCount::Refused);
    }
    for digit in digit_bytes.take_while(|b| b.is_ascii_digit()) {
        count = count
            .saturating_mul(10)
            .saturating_add(u32::from(digit - b'0'));
        if count >= u32::from(MAX_RETRY_COUNT) {
            return Some(RetryCount::Refused);
        }
    }
    // The loop only reaches here below the cap, so narrowing cannot wrap.
    Some(RetryCount::Admitted(count as u8))
}

/// Parse a retry receipt `count` the way WA Web's parser does
/// (`WAWebRetryRequestParser`: `maybeAttrInt("count") ?? 0`; `attrInt` is
/// `parseInt(value, 10)`, refused at `MAX_RETRY` in
/// `WAWebHandleRetryRequest`): a missing attribute is `0`, a present value
/// with no digit run is refused rather than admitted as `0`, and otherwise
/// the leading digit run decides, so `"1.5"` is `1` and `"5abc"` is refused.
pub fn parse_retry_count(raw: Option<&str>) -> RetryCount {
    let Some(raw) = raw else {
        return RetryCount::Admitted(0);
    };
    parse_declared_count(raw).unwrap_or(RetryCount::Refused)
}

/// An echoed `<enc count>` at or above the cap exhausts the local retry budget.
///
/// A present value with no digit run declares no integer. WA Web's message
/// parser throws on it rather than treating it as an exhausted budget, so
/// this consumer keeps its established `0` fallback for that case.
pub fn parse_sender_retry_count(raw: Option<&str>) -> u8 {
    let Some(raw) = raw else {
        return 0;
    };
    match parse_declared_count(raw) {
        Some(RetryCount::Admitted(count)) => count,
        Some(RetryCount::Refused) => MAX_RETRY_COUNT,
        None => 0,
    }
}

/// Closed bucket for a declared `<enc count>` on a received stanza. The
/// production parser above folds absent, malformed and negative values into
/// `0`, which is the right budget behaviour and useless for diagnosing one.
/// This keeps those cases apart for the opt-in diagnostic counters only.
#[cfg(feature = "metrics")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SenderRetryCountBucket {
    /// No `count` attribute on the enc node.
    Absent,
    /// A `count` attribute was present but held no digit run to parse.
    Malformed,
    /// Declared count `0` (including a negative declared value, which the
    /// parser admits as `0`).
    Zero,
    One,
    Two,
    Three,
    Four,
    /// Declared count at or above [`MAX_RETRY_COUNT`].
    AtOrAboveCap,
}

#[cfg(feature = "metrics")]
impl SenderRetryCountBucket {
    /// Stable, low-cardinality label for metrics.
    pub fn label(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Malformed => "malformed",
            Self::Zero => "0",
            Self::One => "1",
            Self::Two => "2",
            Self::Three => "3",
            Self::Four => "4",
            Self::AtOrAboveCap => "ge5",
        }
    }
}

/// Classify a raw `<enc count>` attribute value for diagnostic reporting.
/// Parsing follows [`parse_sender_retry_count`] exactly, except that absent
/// and malformed stay distinct instead of collapsing to `0`.
#[cfg(feature = "metrics")]
pub fn classify_sender_retry_count(raw: Option<&str>) -> SenderRetryCountBucket {
    let Some(raw) = raw else {
        return SenderRetryCountBucket::Absent;
    };
    match parse_declared_count(raw) {
        Some(RetryCount::Admitted(0)) => SenderRetryCountBucket::Zero,
        Some(RetryCount::Admitted(1)) => SenderRetryCountBucket::One,
        Some(RetryCount::Admitted(2)) => SenderRetryCountBucket::Two,
        Some(RetryCount::Admitted(3)) => SenderRetryCountBucket::Three,
        Some(RetryCount::Admitted(4)) => SenderRetryCountBucket::Four,
        Some(RetryCount::Admitted(_)) => SenderRetryCountBucket::AtOrAboveCap,
        Some(RetryCount::Refused) => SenderRetryCountBucket::AtOrAboveCap,
        None => SenderRetryCountBucket::Malformed,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionRecreation {
    Missing,
    Expired,
}

impl SessionRecreation {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Missing => "we don't have a Signal session with them",
            Self::Expired => "retry count > 1 and over an hour since last recreation",
        }
    }
}

pub fn session_recreation(
    retry_count: u8,
    has_session: bool,
    last_recreated: Option<crate::time::Instant>,
    now: crate::time::Instant,
) -> Option<SessionRecreation> {
    if !has_session {
        return Some(SessionRecreation::Missing);
    }
    if retry_count < MIN_RETRY_FOR_BASE_KEY_CHECK
        || last_recreated
            .is_some_and(|at| now.saturating_duration_since(at) < RECREATE_SESSION_TIMEOUT)
    {
        return None;
    }
    Some(SessionRecreation::Expired)
}

pub fn registration_mismatch(stored: u32, received: u32) -> bool {
    stored != 0 && stored != received
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseKeyAction {
    Keep,
    Save,
    Check,
}

pub fn base_key_action(retry_count: u8) -> BaseKeyAction {
    match retry_count.cmp(&MIN_RETRY_FOR_BASE_KEY_CHECK) {
        std::cmp::Ordering::Less => BaseKeyAction::Keep,
        std::cmp::Ordering::Equal => BaseKeyAction::Save,
        std::cmp::Ordering::Greater => BaseKeyAction::Check,
    }
}

/// Retry reason codes matching WhatsApp Web's RetryReason enum.
/// These are included in the retry receipt to help the sender understand
/// why the message couldn't be decrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
#[allow(dead_code)] // All variants defined for WhatsApp Web compatibility
pub enum RetryReason {
    /// Unknown or unspecified error
    UnknownError = 0,
    /// No session exists with the sender (SessionNotFound)
    NoSession = 1,
    /// Invalid key in the message
    InvalidKey = 2,
    /// PreKey ID not found (InvalidPreKeyId)
    InvalidKeyId = 3,
    /// Invalid message format or content (InvalidMessage)
    InvalidMessage = 4,
    /// Invalid signature
    InvalidSignature = 5,
    /// Message from the future (timestamp issue)
    FutureMessage = 6,
    /// MAC verification failed (bad MAC)
    BadMac = 7,
    /// Invalid session state
    InvalidSession = 8,
    /// Invalid message key
    InvalidMsgKey = 9,
    /// Bad broadcast ephemeral setting
    BadBroadcastEphemeralSetting = 10,
    /// Unknown companion device, not in our device list
    UnknownCompanionNoPrekey = 11,
    /// ADV signature or device identity failure
    AdvFailure = 12,
    /// Status revoke delay exceeded
    StatusRevokeDelay = 13,
}

impl RetryReason {
    /// Stable, low-cardinality label for metrics and logs.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::UnknownError => "unknown",
            Self::NoSession => "no_session",
            Self::InvalidKey => "invalid_key",
            Self::InvalidKeyId => "invalid_key_id",
            Self::InvalidMessage => "invalid_message",
            Self::InvalidSignature => "invalid_signature",
            Self::FutureMessage => "future_message",
            Self::BadMac => "bad_mac",
            Self::InvalidSession => "invalid_session",
            Self::InvalidMsgKey => "invalid_msg_key",
            Self::BadBroadcastEphemeralSetting => "bad_broadcast_ephemeral",
            Self::UnknownCompanionNoPrekey => "unknown_companion",
            Self::AdvFailure => "adv_failure",
            Self::StatusRevokeDelay => "status_revoke_delay",
        }
    }
}

/// Helper to extract bytes content from a Node.
pub fn get_bytes_content(node: &Node) -> Option<&[u8]> {
    match &node.content {
        Some(NodeContent::Bytes(b)) => Some(b.as_slice()),
        _ => None,
    }
}

/// Parses a `<registration>` payload as a big-endian `u32`. Registration IDs are
/// u32, so payloads longer than 4 bytes are rejected rather than silently
/// truncated; shorter payloads (1-3 bytes) are left-zero-padded.
fn parse_registration_id(bytes: &[u8]) -> Option<u32> {
    match bytes.len() {
        4 => Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
        // Reject oversized payloads rather than silently truncating.
        n if n > 4 => None,
        0 => None,
        _ => {
            let mut arr = [0u8; 4];
            let start = 4 - bytes.len();
            arr[start..].copy_from_slice(bytes);
            Some(u32::from_be_bytes(arr))
        }
    }
}

/// Helper to extract registration ID from a node (4 bytes big-endian).
///
/// Looks for a `<registration>` child node and parses its bytes content
/// as a big-endian `u32`. See `parse_registration_id` for the parse rules.
pub fn extract_registration_id_from_node(node: &Node) -> Option<u32> {
    let registration_node = node.get_optional_child("registration")?;
    parse_registration_id(get_bytes_content(registration_node)?)
}

/// `NodeRef` counterpart of [`extract_registration_id_from_node`]; shares the
/// same parse rules via `parse_registration_id`.
pub fn extract_registration_id_from_node_ref(node: &NodeRef<'_>) -> Option<u32> {
    let registration_node = node.get_optional_child("registration")?;
    parse_registration_id(registration_node.content_bytes()?)
}

/// Whether a normal stateful retry receipt carries the local key bundle.
///
/// The diagnostic reason does not affect key distribution. Use
/// [`should_include_keys_with_policy`] when the caller has an explicit force
/// request or stateless destination.
pub fn should_include_keys(retry_count: u8, _reason: RetryReason) -> bool {
    should_include_keys_with_policy(retry_count, false, false)
}

/// Whether a retry receipt carries the local key bundle under the full policy.
///
/// The observed sender has only two early-inclusion inputs: an explicit force
/// request and stateless addressing. The retry reason remains an independent
/// diagnostic attribute and does not affect key distribution.
pub fn should_include_keys_with_policy(
    retry_count: u8,
    force_include_keys: bool,
    is_stateless: bool,
) -> bool {
    force_include_keys || is_stateless || retry_count >= MIN_RETRY_COUNT_FOR_KEYS
}

/// Reject unknown devices even when a retry carries its own keys. A bundle
/// authenticates a key, not membership in the account's verified device list.
pub fn should_drop_unknown_device_retry(_keys_present: bool, device_known: bool) -> bool {
    !device_known
}

/// The `HID_FAILED_DECRYPT` bit of a receipt's `<meta mode>` bitmask.
///
/// It says the failure that prompted the receipt came from an
/// `<enc decrypt-fail="hide">`, so the sender knows the receiver showed the
/// user nothing for it. The catalog stores bit *positions* rather than values,
/// and the generated constant is already shifted, so nothing here repeats it.
///
/// The other two positions the catalog defines (`ORPHAN`, `NO_CHECKMARK_UX`)
/// name states this client does not model, so it never sets them.
pub use crate::types::wire_enums::RECEIPT_MODE_HID_FAILED_DECRYPT;

/// The `<meta mode="…">` child of a receipt, or `None` when no bit is set.
///
/// An all-zero bitmask carries nothing the server does not already assume, and
/// WA Web omits the node rather than sending a zero, so the empty case is
/// `None` instead of `<meta mode="0"/>`.
pub fn build_receipt_meta_node(mode: u32) -> Option<Node> {
    (mode != 0).then(|| NodeBuilder::new("meta").attr("mode", mode).build())
}

/// Builds the `<keys>` bundle embedded in a retry receipt (type, identity, one-time prekey,
/// signed prekey, device identity) so a peer can re-establish the Signal session.
///
/// Every public key `<value>` is the raw 32-byte curve key (`public_key_bytes`), not the
/// 33-byte Signal-serialized form: this matches WA Web's xmppPreKey/xmppSignedPreKey and the
/// prekey upload path, and is what a peer's prekey parser expects.
pub fn build_retry_keys_node(
    identity_pub: &PublicKey,
    prekey_id: u32,
    prekey_pub: &PublicKey,
    signed_prekey_id: u32,
    signed_prekey_pub: &PublicKey,
    signed_prekey_signature: SignedPreKeySignature,
    device_identity: DeviceIdentityBytes,
) -> Node {
    build_retry_keys_node_with_device_identity(
        identity_pub,
        prekey_id,
        prekey_pub,
        signed_prekey_id,
        signed_prekey_pub,
        signed_prekey_signature,
        Some(device_identity),
    )
}

/// Build a retry key bundle after the caller has validated the sending role and
/// selected its ADV policy. Omitting ADV never omits the Signal identity or prekeys.
pub fn build_retry_keys_node_with_device_identity(
    identity_pub: &PublicKey,
    prekey_id: u32,
    prekey_pub: &PublicKey,
    signed_prekey_id: u32,
    signed_prekey_pub: &PublicKey,
    signed_prekey_signature: SignedPreKeySignature,
    device_identity: Option<DeviceIdentityBytes>,
) -> Node {
    build_retry_keys_node_with_kyber(
        identity_pub,
        prekey_id,
        prekey_pub,
        signed_prekey_id,
        signed_prekey_pub,
        signed_prekey_signature,
        None,
        device_identity,
    )
}

/// [`build_retry_keys_node_with_device_identity`] with an optional `<pqkey>`
/// after `<skey>`, where `WAWebSendRetryReceiptJob` places this device's
/// Kyber last-resort key so the peer can rebuild a PQXDH session.
#[allow(clippy::too_many_arguments)]
pub fn build_retry_keys_node_with_kyber(
    identity_pub: &PublicKey,
    prekey_id: u32,
    prekey_pub: &PublicKey,
    signed_prekey_id: u32,
    signed_prekey_pub: &PublicKey,
    signed_prekey_signature: SignedPreKeySignature,
    kyber_pre_key: Option<&crate::iq::prekeys::KyberPreKeyNode>,
    device_identity: Option<DeviceIdentityBytes>,
) -> Node {
    let children = [
        NodeBuilder::new("type").bytes(vec![5u8]).build(),
        NodeBuilder::new("identity")
            .bytes(identity_pub.public_key_bytes().to_vec())
            .build(),
        OneTimePreKeyNode::new(
            prekey_id,
            crate::types::byte_roles::OneTimePreKeyPublicKey::from_bytes(
                *prekey_pub.public_key_bytes(),
            ),
        )
        .into_node(),
        SignedPreKeyNode::new(
            signed_prekey_id,
            crate::types::byte_roles::SignedPreKeyPublicKey::from_bytes(
                *signed_prekey_pub.public_key_bytes(),
            ),
            signed_prekey_signature,
        )
        .into_node(),
    ];
    NodeBuilder::new("keys")
        .children(
            children
                .into_iter()
                .chain(kyber_pre_key.map(|kyber| kyber.to_node("pqkey")))
                .chain(device_identity.map(|identity| {
                    NodeBuilder::new("device-identity")
                        .bytes(identity.into_vec())
                        .build()
                })),
        )
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;
    use wacore_binary::Attrs;

    #[test]
    fn a_retry_receipt_puts_the_kyber_key_before_the_device_identity() {
        use crate::libsignal::protocol::KeyPair;
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let key = KeyPair::generate(&mut rng).public_key;
        let kyber = crate::iq::prekeys::KyberPreKeyNode {
            id: 201,
            public: crate::types::byte_roles::KyberPublicKey::from_vec(
                vec![7; crate::libsignal::protocol::KYBER_PUBLIC_KEY_SIZE],
            ),
            signature: crate::types::byte_roles::KyberPreKeySignature::from_bytes([9; 64]),
        };
        let tags = |node: Node| -> Vec<String> {
            node.children()
                .unwrap_or_default()
                .iter()
                .map(|child| child.tag.to_string())
                .collect()
        };
        let with = build_retry_keys_node_with_kyber(
            &key,
            1,
            &key,
            2,
            &key,
            SignedPreKeySignature::from_bytes([0; 64]),
            Some(&kyber),
            Some(DeviceIdentityBytes::from_vec(vec![1, 2, 3])),
        );
        assert_eq!(
            tags(with.clone()),
            [
                "type",
                "identity",
                "key",
                "skey",
                "pqkey",
                "device-identity"
            ]
        );
        assert_eq!(
            crate::iq::prekeys::KyberPreKeyNode::from_bundle_node(&with.as_node_ref()),
            Some(kyber)
        );
        let without = build_retry_keys_node_with_device_identity(
            &key,
            1,
            &key,
            2,
            &key,
            SignedPreKeySignature::from_bytes([0; 64]),
            None,
        );
        assert_eq!(tags(without), ["type", "identity", "key", "skey"]);
    }

    #[test]
    fn get_bytes_content_extracts_bytes() {
        let node = Node {
            tag: Cow::Borrowed("test"),
            attrs: Attrs::new(),
            content: Some(NodeContent::Bytes(vec![1, 2, 3, 4])),
        };
        assert_eq!(get_bytes_content(&node), Some(&[1, 2, 3, 4][..]));
    }

    #[test]
    fn get_bytes_content_returns_none_for_string() {
        let node = Node {
            tag: Cow::Borrowed("test"),
            attrs: Attrs::new(),
            content: Some(NodeContent::String("hello".into())),
        };
        assert_eq!(get_bytes_content(&node), None);
    }

    #[test]
    fn get_bytes_content_returns_none_for_empty() {
        let node = Node {
            tag: Cow::Borrowed("test"),
            attrs: Attrs::new(),
            content: None,
        };
        assert_eq!(get_bytes_content(&node), None);
    }

    #[test]
    fn extract_registration_id_4_bytes() {
        let reg_node = Node {
            tag: Cow::Borrowed("registration"),
            attrs: Attrs::new(),
            content: Some(NodeContent::Bytes(vec![0x00, 0x01, 0x02, 0x03])),
        };
        let parent = Node {
            tag: Cow::Borrowed("receipt"),
            attrs: Attrs::new(),
            content: Some(NodeContent::Nodes(vec![reg_node])),
        };
        assert_eq!(extract_registration_id_from_node(&parent), Some(0x00010203));
    }

    #[test]
    fn extract_registration_id_3_bytes() {
        let reg_node = Node {
            tag: Cow::Borrowed("registration"),
            attrs: Attrs::new(),
            content: Some(NodeContent::Bytes(vec![0x01, 0x02, 0x03])),
        };
        let parent = Node {
            tag: Cow::Borrowed("receipt"),
            attrs: Attrs::new(),
            content: Some(NodeContent::Nodes(vec![reg_node])),
        };
        assert_eq!(extract_registration_id_from_node(&parent), Some(0x00010203));
    }

    #[test]
    fn extract_registration_id_missing() {
        let parent = Node {
            tag: Cow::Borrowed("receipt"),
            attrs: Attrs::new(),
            content: Some(NodeContent::Nodes(vec![])),
        };
        assert_eq!(extract_registration_id_from_node(&parent), None);
    }

    #[test]
    fn extract_registration_id_empty_bytes() {
        let reg_node = Node {
            tag: Cow::Borrowed("registration"),
            attrs: Attrs::new(),
            content: Some(NodeContent::Bytes(vec![])),
        };
        let parent = Node {
            tag: Cow::Borrowed("receipt"),
            attrs: Attrs::new(),
            content: Some(NodeContent::Nodes(vec![reg_node])),
        };
        assert_eq!(extract_registration_id_from_node(&parent), None);
    }

    // Registration IDs are u32; an oversized payload must be rejected, not truncated
    // to its first 4 bytes.
    #[test]
    fn extract_registration_id_rejects_oversized() {
        let reg_node = Node {
            tag: Cow::Borrowed("registration"),
            attrs: Attrs::new(),
            content: Some(NodeContent::Bytes(vec![0x01, 0x02, 0x03, 0x04, 0x05])),
        };
        let parent = Node {
            tag: Cow::Borrowed("receipt"),
            attrs: Attrs::new(),
            content: Some(NodeContent::Nodes(vec![reg_node])),
        };
        assert_eq!(extract_registration_id_from_node(&parent), None);
        assert_eq!(
            extract_registration_id_from_node_ref(&parent.as_node_ref()),
            None
        );
    }

    #[test]
    fn extract_registration_id_from_node_ref_matches_owned() {
        let reg_node = Node {
            tag: Cow::Borrowed("registration"),
            attrs: Attrs::new(),
            content: Some(NodeContent::Bytes(vec![0x00, 0x01, 0x02, 0x03])),
        };
        let parent = Node {
            tag: Cow::Borrowed("receipt"),
            attrs: Attrs::new(),
            content: Some(NodeContent::Nodes(vec![reg_node])),
        };
        assert_eq!(
            extract_registration_id_from_node_ref(&parent.as_node_ref()),
            Some(0x00010203)
        );

        // Variable-length (3-byte) payloads zero-pad on the left, same as the owned path.
        let reg_node_short = Node {
            tag: Cow::Borrowed("registration"),
            attrs: Attrs::new(),
            content: Some(NodeContent::Bytes(vec![0x01, 0x02, 0x03])),
        };
        let parent_short = Node {
            tag: Cow::Borrowed("receipt"),
            attrs: Attrs::new(),
            content: Some(NodeContent::Nodes(vec![reg_node_short])),
        };
        assert_eq!(
            extract_registration_id_from_node_ref(&parent_short.as_node_ref()),
            Some(0x00010203)
        );
    }

    #[test]
    fn should_not_include_keys_on_first_normal_retry() {
        assert!(!should_include_keys(1, RetryReason::NoSession));
        assert!(!should_include_keys(1, RetryReason::InvalidMessage));
    }

    #[test]
    fn should_include_keys_when_forced() {
        assert!(should_include_keys_with_policy(1, true, false));
    }

    #[test]
    fn should_include_keys_for_stateless_recipient() {
        assert!(should_include_keys_with_policy(1, false, true));
    }

    // The stateless escape hatch is the only input that can carry a bundle on a
    // first retry without an explicit force. It is a destination category, not a
    // chat kind: everything else has to earn the bundle by reaching the count
    // threshold, which needs the same message id to come back.
    #[test]
    fn stateless_early_inclusion_covers_only_hosted_destinations() {
        use wacore_binary::{Jid, JidExt as _};

        for (raw, is_stateless) in [
            ("5511999887766:99@s.whatsapp.net", true),
            ("5511999887766:7@hosted", true),
            ("100000012345678:7@hosted.lid", true),
            ("status@broadcast", false),
            ("120363021033254949@g.us", false),
            ("5511999887766:7@s.whatsapp.net", false),
            ("100000012345678:7@lid", false),
        ] {
            let jid: Jid = raw.parse().expect("test JID should be valid");
            assert_eq!(jid.is_hosted(), is_stateless, "is_hosted() for {raw}");
            assert_eq!(
                should_include_keys_with_policy(1, false, jid.is_hosted()),
                is_stateless,
                "first-retry key inclusion for {raw}"
            );
            // Past the threshold every destination carries the bundle.
            assert!(should_include_keys_with_policy(
                MIN_RETRY_COUNT_FOR_KEYS,
                false,
                jid.is_hosted()
            ));
        }
    }

    #[test]
    fn should_include_keys_at_retry_threshold() {
        assert!(should_include_keys(2, RetryReason::UnknownError));
    }

    #[test]
    fn should_include_keys_after_retry_threshold() {
        assert!(should_include_keys(3, RetryReason::BadMac));
    }

    #[test]
    fn drop_unknown_device_retry_even_with_a_bundle() {
        assert!(should_drop_unknown_device_retry(true, false));
        // No bundle and unknown device: nothing to recover from, so drop.
        assert!(should_drop_unknown_device_retry(false, false));
        // A known device is always handled, bundle or not.
        assert!(!should_drop_unknown_device_retry(true, true));
        assert!(!should_drop_unknown_device_retry(false, true));
    }

    #[test]
    fn retry_count_parse_refuses_at_and_above_the_cap() {
        for raw in [
            "5",
            "6",
            "255",
            "256",
            "99999999999999999999999999",
            "+5",
            "5abc",
            "\u{feff}5",
        ] {
            assert_eq!(parse_retry_count(Some(raw)), RetryCount::Refused, "{raw}");
        }
        // Present values with no digit run are refused, never the missing `0`.
        // U+0085 is Rust whitespace but not JS whitespace, so it starts no run.
        for raw in ["", "abc", " ", "+", "-", "-abc", ".5", "\u{0085}5"] {
            assert_eq!(parse_retry_count(Some(raw)), RetryCount::Refused, "{raw:?}");
        }
        for (raw, admitted) in [
            (None, 0),
            (Some("-1"), 0),
            (Some("-5abc"), 0),
            (Some("0"), 0),
            (Some("1"), 1),
            (Some("1.5"), 1),
            (Some("4abc"), 4),
            (Some(" 4 "), 4),
            (Some("04"), 4),
        ] {
            assert_eq!(
                parse_retry_count(raw),
                RetryCount::Admitted(admitted),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn sender_retry_count_agrees_with_the_receipt_parser_except_on_invalid() {
        // The `<enc>` echo keeps its established fallback: only a declared
        // integer at or above the cap exhausts the local budget.
        for (raw, expected) in [
            (None, 0),
            (Some(""), 0),
            (Some("abc"), 0),
            (Some("-1"), 0),
            (Some("0"), 0),
            (Some("1.5"), 1),
            (Some("4abc"), 4),
            (Some("5abc"), MAX_RETRY_COUNT),
            (Some("99999999999999999999999999"), MAX_RETRY_COUNT),
        ] {
            assert_eq!(parse_sender_retry_count(raw), expected, "{raw:?}");
        }
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn sender_retry_count_buckets_keep_absent_and_malformed_apart() {
        use SenderRetryCountBucket as B;
        for (raw, expected) in [
            (None, B::Absent),
            (Some(""), B::Malformed),
            (Some("abc"), B::Malformed),
            (Some("+"), B::Malformed),
            (Some("0"), B::Zero),
            (Some("-2"), B::Zero),
            (Some("1"), B::One),
            (Some("2"), B::Two),
            (Some("3"), B::Three),
            (Some("4"), B::Four),
            (Some("5"), B::AtOrAboveCap),
            (Some("5abc"), B::AtOrAboveCap),
            (Some("99999999999999999999999999"), B::AtOrAboveCap),
            (Some(" 3 "), B::Three),
        ] {
            assert_eq!(classify_sender_retry_count(raw), expected, "{raw:?}");
        }
        // Labels are metric label values. Drift silently breaks dashboards.
        assert_eq!(B::Absent.label(), "absent");
        assert_eq!(B::Malformed.label(), "malformed");
        assert_eq!(B::Zero.label(), "0");
        assert_eq!(B::AtOrAboveCap.label(), "ge5");
    }

    #[test]
    fn constants_match_wa_web() {
        assert_eq!(MAX_RETRY_COUNT, 5);
        assert_eq!(MIN_RETRY_COUNT_FOR_KEYS, 2);
        assert_eq!(MIN_RETRY_FOR_BASE_KEY_CHECK, 2);
    }

    #[test]
    fn retry_keys_bundle_emits_raw_32_byte_curve_values() {
        // WhatsApp Web's xmppPreKey / xmppSignedPreKey carry the raw 32-byte curve public key in
        // <value>; a peer parses the retry <keys> bundle expecting exactly that, so the prekey and
        // signed prekey values must parse with the prekey parsers (which require 32 bytes).
        use crate::libsignal::protocol::KeyPair;

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let identity = KeyPair::generate(&mut rng);
        let prekey = KeyPair::generate(&mut rng);
        let signed_prekey = KeyPair::generate(&mut rng);

        let keys = build_retry_keys_node(
            &identity.public_key,
            201,
            &prekey.public_key,
            100,
            &signed_prekey.public_key,
            SignedPreKeySignature::from_bytes([7u8; 64]),
            DeviceIdentityBytes::from_vec(vec![9u8; 16]),
        );

        let key_node = keys.get_optional_child("key").expect("<key> child present");
        let parsed_prekey =
            OneTimePreKeyNode::try_from_node(key_node).expect("one-time prekey should parse");
        assert_eq!(
            parsed_prekey.public_bytes.as_bytes(),
            prekey.public_key.public_key_bytes()
        );

        let skey_node = keys
            .get_optional_child("skey")
            .expect("<skey> child present");
        let parsed_skey =
            SignedPreKeyNode::try_from_node(skey_node).expect("signed prekey should parse");
        assert_eq!(
            parsed_skey.public_bytes.as_bytes(),
            signed_prekey.public_key.public_key_bytes()
        );
    }

    #[test]
    fn primary_retry_bundle_omits_only_the_optional_adv_identity() {
        use crate::libsignal::protocol::KeyPair;

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let identity = KeyPair::generate(&mut rng);
        let prekey = KeyPair::generate(&mut rng);
        let signed_prekey = KeyPair::generate(&mut rng);
        let keys = build_retry_keys_node_with_device_identity(
            &identity.public_key,
            201,
            &prekey.public_key,
            100,
            &signed_prekey.public_key,
            SignedPreKeySignature::from_bytes([7; 64]),
            None,
        );
        assert!(keys.get_optional_child("device-identity").is_none());
        assert!(keys.get_optional_child("identity").is_some());
        OneTimePreKeyNode::try_from_node(keys.get_optional_child("key").unwrap()).unwrap();
        SignedPreKeyNode::try_from_node(keys.get_optional_child("skey").unwrap()).unwrap();
    }

    // These strings are metric label values; drift silently breaks dashboards.
    #[test]
    fn retry_reason_as_str_is_stable() {
        let cases = [
            (RetryReason::UnknownError, "unknown"),
            (RetryReason::NoSession, "no_session"),
            (RetryReason::InvalidKey, "invalid_key"),
            (RetryReason::InvalidKeyId, "invalid_key_id"),
            (RetryReason::InvalidMessage, "invalid_message"),
            (RetryReason::InvalidSignature, "invalid_signature"),
            (RetryReason::FutureMessage, "future_message"),
            (RetryReason::BadMac, "bad_mac"),
            (RetryReason::InvalidSession, "invalid_session"),
            (RetryReason::InvalidMsgKey, "invalid_msg_key"),
            (
                RetryReason::BadBroadcastEphemeralSetting,
                "bad_broadcast_ephemeral",
            ),
            (RetryReason::UnknownCompanionNoPrekey, "unknown_companion"),
            (RetryReason::AdvFailure, "adv_failure"),
            (RetryReason::StatusRevokeDelay, "status_revoke_delay"),
        ];
        for (reason, expected) in cases {
            assert_eq!(reason.as_str(), expected);
        }
    }
}

#[cfg(test)]
mod session_policy_tests {
    use super::*;
    use crate::time::Instant;
    use std::time::Duration;

    #[test]
    fn recreation_matrix_includes_the_exact_expiry_boundary() {
        let previous = Instant::ZERO + Duration::from_secs(100);
        for count in 0..=u8::MAX {
            assert_eq!(
                session_recreation(count, false, Some(previous), previous),
                Some(SessionRecreation::Missing)
            );
            assert_eq!(
                session_recreation(count, true, Some(previous), previous),
                None
            );
            let expected = (count >= 2).then_some(SessionRecreation::Expired);
            assert_eq!(session_recreation(count, true, None, previous), expected);
            assert_eq!(
                session_recreation(
                    count,
                    true,
                    Some(previous),
                    previous + RECREATE_SESSION_TIMEOUT
                ),
                expected
            );
            assert_eq!(
                session_recreation(
                    count,
                    true,
                    Some(previous),
                    previous + RECREATE_SESSION_TIMEOUT - Duration::from_nanos(1)
                ),
                None
            );
            assert_eq!(
                session_recreation(count, true, Some(previous), Instant::ZERO),
                None
            );
        }
    }

    #[test]
    fn zero_registration_is_unknown_and_base_keys_start_at_retry_two() {
        assert!(!registration_mismatch(0, 42));
        assert!(!registration_mismatch(42, 42));
        assert!(registration_mismatch(42, 43));
        assert_eq!(base_key_action(1), BaseKeyAction::Keep);
        assert_eq!(base_key_action(2), BaseKeyAction::Save);
        assert_eq!(base_key_action(3), BaseKeyAction::Check);
        assert_eq!(base_key_action(u8::MAX), BaseKeyAction::Check);
    }
}
