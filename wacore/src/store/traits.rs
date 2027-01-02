//! Storage traits for the WhatsApp client.
//!
//! This module defines 4 domain-grouped traits that together form the `Backend` trait:
//!
//! - [`SignalStore`]: Signal protocol cryptographic operations (identity, sessions, keys)
//! - [`AppSyncStore`]: WhatsApp app state synchronization
//! - [`ProtocolStore`]: WhatsApp Web protocol alignment (SKDM, LID mapping, device registry)
//! - [`DeviceStore`]: Device persistence operations
use crate::types::byte_roles::{
    AppStateKeyData, AppStateKeyFingerprint, AppStateKeyId, GroupRetirementToken, IdentityKeyBytes,
    TcToken,
};

use crate::appstate::hash::HashState;
pub use crate::store::device_registry_changes::{
    DeviceRegistryChange, DeviceRegistryDelta, device_registry_batch,
};
use crate::store::error::Result;
pub use crate::store::lid_pn_changes::{LidPnDelta, LidPnMappingEntry, LidPnMappingSnapshot};
use crate::types::labels::{ChatLabelsView, LabelCommit};
use async_trait::async_trait;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use wacore_appstate::processor::{AppStateIndexMac, AppStateMutationMAC, AppStateValueMac};
use wacore_binary::Jid;
use waproto::whatsapp::ADVEncryptionType;

/// Whether a stored prekey has been uploaded to the server yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PreKeyUploadState {
    Pending,
    Uploaded,
}

impl PreKeyUploadState {
    pub fn is_uploaded(self) -> bool {
        self == Self::Uploaded
    }

    /// Boundary conversion for storage columns and upstream traits that
    /// still spell this as a bool.
    pub fn from_uploaded(uploaded: bool) -> Self {
        if uploaded {
            Self::Uploaded
        } else {
            Self::Pending
        }
    }
}

/// Whether a Kyber prekey survives use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum KyberKeyKind {
    /// Deleted after use.
    OneTime,
    /// Survives use; the fallback when no one-time key is available.
    LastResort,
}

impl KyberKeyKind {
    pub fn is_last_resort(self) -> bool {
        self == Self::LastResort
    }

    /// Boundary conversion for storage columns and record generation,
    /// which still spell this as a bool.
    pub fn from_last_resort(last_resort: bool) -> Self {
        if last_resort {
            Self::LastResort
        } else {
            Self::OneTime
        }
    }
}

/// A stored Kyber (ML-KEM-1024) prekey of this device.
///
/// `record` is a serialized `KyberPreKeyRecord`: the 64-byte decapsulation
/// seed, the identity key's signature over the public key, its timestamp and
/// whether it is the last-resort key. The other fields duplicate what a
/// backend needs to query without parsing the record.
#[derive(Clone, PartialEq, Eq)]
pub struct KyberPreKeyRow {
    /// Below 2^24 - 1, the 3-byte wire limit.
    pub id: u32,
    pub record: Bytes,
    pub kind: KyberKeyKind,
    pub upload_state: PreKeyUploadState,
    /// Creation time in milliseconds. IDs wrap, so recency is ordered by this.
    pub created_at_ms: i64,
}

impl std::fmt::Debug for KyberPreKeyRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KyberPreKeyRow")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("upload_state", &self.upload_state)
            .field("created_at_ms", &self.created_at_ms)
            .finish_non_exhaustive()
    }
}

/// The reserved range and batch size of one persisted Kyber SET.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KyberSetPlan {
    pub start: u32,
    pub max_keys: u32,
    pub batch: u32,
}

fn kyber_unsupported() -> crate::store::error::StoreError {
    crate::store::error::StoreError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "backend does not store Kyber prekeys",
    ))
}

/// Encoded prekeys with consecutive IDs held in one buffer.
pub struct PackedPreKeys {
    pub(crate) first: u32,
    bytes: Bytes,
    ends: Box<[u32]>,
}

impl PackedPreKeys {
    // A removed record's end is still the next record's start.
    const REMOVED: u32 = 1 << 31;

    /// Build a batch from the exclusive byte ends of its nonempty records.
    /// IDs starting at `first` must fit in `u32`.
    pub fn new(first: u32, bytes: Bytes, ends: Vec<u32>) -> Result<Self> {
        if ends.is_empty()
            || ends[0] == 0
            || ends.last().map(|&end| end as usize) != Some(bytes.len())
            || bytes.len() >= Self::REMOVED as usize
            || ends.windows(2).any(|pair| pair[0] >= pair[1])
            || u32::try_from(ends.len() - 1)
                .ok()
                .and_then(|last| first.checked_add(last))
                .is_none()
        {
            return Err(crate::store::error::StoreError::Validation(
                "invalid packed prekey batch".into(),
            ));
        }
        Ok(Self {
            first,
            bytes,
            ends: ends.into_boxed_slice(),
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.ends.len()
    }

    pub(crate) fn get(&self, index: usize) -> Option<Bytes> {
        Some(self.bytes.slice(self.range(index)?))
    }

    fn range(&self, index: usize) -> Option<std::ops::Range<usize>> {
        let end = self.ends[index];
        if end & Self::REMOVED != 0 {
            return None;
        }
        let start = if index == 0 {
            0
        } else {
            self.ends[index - 1] & !Self::REMOVED
        };
        Some(start as usize..end as usize)
    }

    pub(crate) fn remove(&mut self, index: usize) -> bool {
        let end = &mut self.ends[index];
        let removed = *end & Self::REMOVED != 0;
        *end |= Self::REMOVED;
        !removed
    }

    pub(crate) fn compact_sparse_payload(&mut self) {
        let live_bytes = self.records().map(|(_, record)| record.len()).sum();
        if live_bytes > self.bytes.len() / 2 {
            return;
        }
        let mut payload = Vec::with_capacity(live_bytes);
        let mut start = 0;
        for marker in &mut self.ends {
            let end = (*marker & !Self::REMOVED) as usize;
            let removed = *marker & Self::REMOVED;
            if removed == 0 {
                payload.extend_from_slice(&self.bytes[start..end]);
            }
            *marker = payload.len() as u32 | removed;
            start = end;
        }
        self.bytes = Bytes::from(payload);
    }

    pub(crate) fn last_present(&self) -> Option<usize> {
        self.ends.iter().rposition(|end| end & Self::REMOVED == 0)
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.bytes.len() + size_of_val(self.ends.as_ref())
    }

    /// Borrow the IDs and encoded payloads without creating per-row buffers.
    pub fn records(&self) -> impl Iterator<Item = (u32, &[u8])> {
        (0..self.len()).filter_map(|index| {
            self.range(index)
                .map(|range| (self.first + index as u32, &self.bytes[range]))
        })
    }

    /// Convert this batch to individual ID and encoded-record pairs.
    pub fn into_records(self) -> Vec<(u32, Bytes)> {
        let mut records = Vec::with_capacity(self.len());
        records.extend((0..self.len()).filter_map(|index| {
            self.get(index)
                .map(|bytes| (self.first + index as u32, bytes))
        }));
        records
    }
}

#[cfg(test)]
mod packed_prekey_tests {
    use super::*;

    #[test]
    fn packed_prekeys_reject_invalid_offsets_and_overflowing_ids() {
        let bytes = Bytes::from_static(b"abc");
        for ends in [vec![], vec![0, 3], vec![1, 1, 3], vec![2, 1, 3], vec![2]] {
            assert!(PackedPreKeys::new(1, bytes.clone(), ends).is_err());
        }
        assert!(PackedPreKeys::new(u32::MAX, bytes, vec![1, 3]).is_err());
    }

    #[test]
    fn packed_prekeys_accept_the_last_representable_id() {
        let batch =
            PackedPreKeys::new(u32::MAX - 1, Bytes::from_static(b"abc"), vec![1, 3]).unwrap();
        assert_eq!(
            batch.records().collect::<Vec<_>>(),
            vec![(u32::MAX - 1, &b"a"[..]), (u32::MAX, &b"bc"[..])],
        );
    }
}

pub use crate::types::message_secret::{InvalidMessageSecret, MessageSecret};

/// A validated stored secret and the parent's event time in Unix seconds.
/// `None` means unknown, not the Unix epoch. Retention deadlines remain a
/// separate persisted property and are not changed by this read projection.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct StoredMessageSecret {
    pub secret: MessageSecret,
    pub message_ts: Option<i64>,
}

impl StoredMessageSecret {
    pub fn new(secret: MessageSecret, message_ts: Option<i64>) -> Self {
        Self {
            secret,
            message_ts: message_ts.filter(|ts| *ts != 0),
        }
    }

    /// Validate bytes read from storage, mapping malformed rows to a typed
    /// invalid-data error without truncating, padding or logging their contents.
    pub fn from_stored_bytes(secret: &[u8], message_ts: i64) -> Result<Self> {
        Ok(Self::new(
            MessageSecret::try_from(secret)
                .map_err(crate::store::error::StoreError::InvalidMessageSecret)?,
            Some(message_ts),
        ))
    }
}

/// App state synchronization key for WhatsApp's app state protocol.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppStateSyncKey {
    pub key_data: AppStateKeyData,
    pub fingerprint: AppStateKeyFingerprint,
    pub timestamp: i64,
}

impl AppStateSyncKey {
    /// How many replaced keys to keep per id. Two under one id is what has been
    /// seen; the bound is only there so a primary cannot grow a row forever.
    pub const MAX_REPLACED: usize = 3;

    /// The replaced keys to keep once `self` is stored over `current`, most
    /// recently replaced first. Storing a key that is already held, current or
    /// replaced, loses none of the others.
    pub fn replacing(&self, current: Self, replaced: Vec<Self>) -> Vec<Self> {
        std::iter::once(current)
            .chain(replaced)
            .filter(|held| held.key_data != self.key_data)
            .take(Self::MAX_REPLACED)
            .collect()
    }
}

/// Trusted contact privacy token entry.
///
/// Matches WhatsApp Web's Chat.tcToken / tcTokenTimestamp / tcTokenSenderTimestamp.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TcTokenEntry {
    /// Raw token bytes received from the server.
    pub token: TcToken,
    /// Unix timestamp (seconds) when the token was received.
    pub token_timestamp: i64,
    /// Unix timestamp (seconds) when we last issued our token to this contact.
    pub sender_timestamp: Option<i64>,
}

/// Message-secret write entry keyed by chat, sender, and message ID.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MsgSecretEntry {
    /// Canonical non-AD chat JID. Shared across entries from the same history
    /// conversation instead of allocating one identical string per message.
    pub chat: Arc<str>,
    /// Canonical non-AD sender JID. Often aliases `chat` for direct messages.
    pub sender: Arc<str>,
    /// Message identifier. `Arc<str>` keeps entry clones used by buffered
    /// persistence cheap without changing the serialized representation.
    pub msg_id: Arc<str>,
    pub secret: MessageSecret,
    /// Absolute unix-seconds retention deadline. `0` means never expire.
    /// Computed by the caller from the parent message's event time plus a
    /// per-add-on-kind horizon (see `MsgSecretRetention`). The store prunes
    /// rows whose deadline has passed; it does not know the horizon itself.
    #[serde(default)]
    pub expires_at: i64,
    /// Parent message event time (unix seconds), or `0` when unknown. Kept so
    /// the receive path can enforce the edit-processing window
    /// (`editTs < message_ts + window`) the same way WhatsApp Web does.
    #[serde(default)]
    pub message_ts: i64,
}

impl MsgSecretEntry {
    /// The canonical non-AD sender identifier for a row whose chat identifier is
    /// already in hand, sharing that allocation whenever both JIDs address the
    /// same user. That covers every direct message (chat and sender are the peer)
    /// and every self-authored history row, which is what the `sender` field doc
    /// means by "often aliases `chat`".
    pub fn sender_id_for(chat: &Jid, chat_id: &Arc<str>, sender: &Jid) -> Arc<str> {
        if sender.is_same_chat_as(chat) {
            Arc::clone(chat_id)
        } else {
            sender.to_non_ad_arc_str()
        }
    }

    /// Build a row from the JIDs the send and receive paths already carry.
    ///
    /// Single chokepoint for how a row's three identifiers are derived, so the
    /// inbound capture and the outbound persist cannot drift on either the
    /// canonicalisation or the aliasing above.
    pub fn new(
        chat: &Jid,
        sender: &Jid,
        msg_id: &str,
        secret: MessageSecret,
        expires_at: i64,
        message_ts: i64,
    ) -> Self {
        let chat_id = chat.to_non_ad_arc_str();
        let sender_id = Self::sender_id_for(chat, &chat_id, sender);
        Self {
            chat: chat_id,
            sender: sender_id,
            msg_id: Arc::from(msg_id),
            secret,
            expires_at,
            message_ts,
        }
    }
}

/// Device information for registry tracking.
///
/// Packed into 8 bytes rather than the 16 the obvious three fields occupy: a
/// `u32` device id, an `Option<u32>` key index and a `bool` carry 5 bytes of
/// information and 11 bytes of alignment padding, and a device registry holds
/// one of these per device per known contact. The device id is a `u16`
/// because that is what it is on the wire — [`Jid::device`] has always been
/// one — and the hosted flag and the key index's presence share one byte.
///
/// Serialized as the `{device_id, key_index, is_hosted}` object the previous
/// layout wrote, so stored device-list blobs are unchanged in both directions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "DeviceInfoDe", into = "DeviceInfoDe")]
pub struct DeviceInfo {
    device_id: u16,
    flags: u8,
    /// Meaningful only when [`Self::HAS_KEY_INDEX`] is set.
    key_index: u32,
}

/// Serialization shadow: the field-per-value shape the blobs carry.
///
/// `device_id` is a `u16` here too, so a corrupt blob claiming a device
/// beyond the wire's range is rejected by serde with its own message instead
/// of being silently truncated into a different device.
#[derive(Serialize, Deserialize)]
struct DeviceInfoDe {
    device_id: u16,
    key_index: Option<u32>,
    #[serde(default)]
    is_hosted: bool,
}

impl From<DeviceInfoDe> for DeviceInfo {
    fn from(d: DeviceInfoDe) -> Self {
        Self::new(d.device_id, d.key_index).with_hosting(d.is_hosted)
    }
}

impl From<DeviceInfo> for DeviceInfoDe {
    fn from(d: DeviceInfo) -> Self {
        Self {
            device_id: d.device_id(),
            key_index: d.key_index(),
            is_hosted: d.is_hosted(),
        }
    }
}

impl DeviceInfo {
    const IS_HOSTED: u8 = 1 << 0;
    const HAS_KEY_INDEX: u8 = 1 << 1;

    /// Construct a regular device entry.
    pub const fn new(device_id: u16, key_index: Option<u32>) -> Self {
        let (flags, key_index) = match key_index {
            Some(index) => (Self::HAS_KEY_INDEX, index),
            None => (0, 0),
        };
        Self {
            device_id,
            flags,
            key_index,
        }
    }

    /// Apply the hosted bit reported by the device-list source.
    pub const fn with_hosting(mut self, is_hosted: bool) -> Self {
        if is_hosted {
            self.flags |= Self::IS_HOSTED;
        } else {
            self.flags &= !Self::IS_HOSTED;
        }
        self
    }

    /// The device ID (0 = primary device, 1+ = companion devices).
    pub const fn device_id(&self) -> u16 {
        self.device_id
    }

    /// The key index, if known.
    pub const fn key_index(&self) -> Option<u32> {
        if self.flags & Self::HAS_KEY_INDEX != 0 {
            Some(self.key_index)
        } else {
            None
        }
    }

    /// Whether the device uses the hosted PN/LID address space.
    pub const fn is_hosted(&self) -> bool {
        self.flags & Self::IS_HOSTED != 0
    }
}

#[cfg(test)]
mod device_info_tests {
    use super::DeviceInfo;

    /// The packed layout is the whole point; a field added carelessly would
    /// undo it silently. Exact: the packing is the contract. Rebaseline per
    /// [layout asserts](../../../agent_docs/testing.md).
    #[test]
    fn a_device_entry_is_eight_bytes() {
        assert_eq!(size_of::<DeviceInfo>(), 8);
    }

    #[test]
    fn accessors_round_trip_every_combination() {
        for device_id in [0u16, 1, 7, u16::MAX] {
            for key_index in [None, Some(0), Some(1), Some(u32::MAX)] {
                for is_hosted in [false, true] {
                    let info = DeviceInfo::new(device_id, key_index).with_hosting(is_hosted);
                    assert_eq!(info.device_id(), device_id);
                    assert_eq!(info.key_index(), key_index, "key_index {key_index:?}");
                    assert_eq!(info.is_hosted(), is_hosted);
                }
            }
        }
    }

    /// `key_index: Some(0)` and `None` share the same stored word, so only the
    /// presence bit tells them apart — the case a sentinel value would break.
    #[test]
    fn a_zero_key_index_is_not_an_absent_one() {
        assert_eq!(DeviceInfo::new(3, Some(0)).key_index(), Some(0));
        assert_eq!(DeviceInfo::new(3, None).key_index(), None);
    }

    #[test]
    fn hosted_flag_is_backward_compatible_with_persisted_json() {
        let legacy: DeviceInfo = serde_json::from_str(r#"{"device_id":7,"key_index":3}"#).unwrap();
        assert!(!legacy.is_hosted());

        let hosted = DeviceInfo::new(7, Some(3)).with_hosting(true);
        let roundtrip: DeviceInfo =
            serde_json::from_str(&serde_json::to_string(&hosted).unwrap()).unwrap();
        assert!(roundtrip.is_hosted());
    }

    /// Device-list blobs already on disk were written by the three-field
    /// layout, and are read back by the packed one. Both directions have to
    /// hold, including `is_hosted` absent from a blob predating that field.
    #[test]
    fn the_persisted_shape_is_unchanged() {
        let info = DeviceInfo::new(3, Some(42)).with_hosting(true);
        let json = serde_json::to_value(info).expect("serialize");
        assert_eq!(
            json,
            serde_json::json!({ "device_id": 3, "key_index": 42, "is_hosted": true })
        );

        let stored: DeviceInfo = serde_json::from_value(serde_json::json!({
            "device_id": 5,
            "key_index": null,
            "is_hosted": false
        }))
        .expect("deserialize");
        assert_eq!(stored, DeviceInfo::new(5, None));

        // Predates `is_hosted`, which has always been `#[serde(default)]`.
        let legacy: DeviceInfo =
            serde_json::from_value(serde_json::json!({ "device_id": 9, "key_index": 4 }))
                .expect("deserialize legacy");
        assert_eq!(legacy, DeviceInfo::new(9, Some(4)));
        assert!(!legacy.is_hosted());
    }

    /// The record is held per known contact for the life of a cache entry, so
    /// its inline size is part of the budget: `Arc<str>` + `Box<[_]>` +
    /// `Option<Box<str>>` rather than `String` + `Vec` + `Option<String>` is
    /// what keeps it within 64 bytes instead of 88. Budget, not contract:
    /// a smaller record is never a failure. Rebaseline per
    /// [layout asserts](../../../agent_docs/testing.md).
    #[test]
    fn a_device_list_record_fits_sixty_four_bytes() {
        assert!(
            size_of::<super::DeviceListRecord>() <= 64,
            "DeviceListRecord grew to {} B (budget 64)",
            size_of::<super::DeviceListRecord>()
        );
    }

    /// The record now serializes through a shadow struct; the blob it writes
    /// and reads has to stay exactly what the owned-field layout produced.
    #[test]
    fn a_device_list_record_keeps_its_persisted_shape() {
        use super::DeviceListRecord;

        let record = DeviceListRecord {
            user: "5511999999999".into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(2, Some(9))].into(),
            timestamp: 1234,
            phash: Some("2:abcdef".into()),
            raw_id: Some(7),
        };

        let json = serde_json::to_value(record.clone()).expect("serialize");
        assert_eq!(
            json,
            serde_json::json!({
                "user": "5511999999999",
                "devices": [
                    { "device_id": 0, "key_index": null, "is_hosted": false },
                    { "device_id": 2, "key_index": 9, "is_hosted": false },
                ],
                "timestamp": 1234,
                "phash": "2:abcdef",
                "raw_id": 7,
            })
        );

        let round: DeviceListRecord = serde_json::from_value(json).expect("deserialize");
        assert_eq!(&*round.user, "5511999999999");
        assert_eq!(round.devices, record.devices);
        assert_eq!(round.phash.as_deref(), Some("2:abcdef"));
        assert_eq!(round.raw_id, Some(7));

        // `raw_id` has always been optional, and a record without a phash
        // writes an explicit null the way it always did.
        let legacy: DeviceListRecord = serde_json::from_value(serde_json::json!({
            "user": "5511888888888",
            "devices": [],
            "timestamp": 0,
            "phash": null,
        }))
        .expect("deserialize legacy");
        assert!(legacy.devices.is_empty());
        assert_eq!(legacy.raw_id, None);
    }

    /// A device id is a `u16` on the wire and in a `Jid`. A blob claiming a
    /// wider one is corrupt, and has to be rejected rather than truncated into
    /// a different device — which is what a plain `as u16` would have done.
    #[test]
    fn a_device_id_beyond_the_wire_range_is_rejected() {
        let err = serde_json::from_value::<DeviceInfo>(serde_json::json!({
            "device_id": u32::from(u16::MAX) + 1,
            "key_index": null
        }))
        .expect_err("a device id past u16 must not decode");
        assert!(
            err.to_string().contains("u16"),
            "the error should name the range it violated: {err}"
        );
    }
}

#[cfg(test)]
mod msg_secret_entry_tests {
    use super::{Jid, MsgSecretEntry};
    use std::sync::Arc;

    fn jid(s: &str) -> Jid {
        s.parse().unwrap_or_else(|e| panic!("parse {s}: {e}"))
    }

    /// A direct message names the same user as chat and as sender (the sender
    /// only adds a device suffix), so the row must carry one shared allocation
    /// rather than two identical strings.
    #[test]
    fn direct_message_shares_one_identifier_allocation() {
        let entry = MsgSecretEntry::new(
            &jid("5511987650001@s.whatsapp.net"),
            &jid("5511987650001:33@s.whatsapp.net"),
            "3EB0AABBCCDDEEFF0011",
            crate::types::message_secret::MessageSecret::from_bytes([7u8; 32]),
            0,
            0,
        );

        assert_eq!(&*entry.chat, "5511987650001@s.whatsapp.net");
        assert_eq!(&*entry.sender, "5511987650001@s.whatsapp.net");
        assert!(
            Arc::ptr_eq(&entry.chat, &entry.sender),
            "chat and sender must share the allocation when they are the same user"
        );
        assert_eq!(&*entry.msg_id, "3EB0AABBCCDDEEFF0011");
    }

    /// A group row (and an outbound row, where the sender is us) names two
    /// different users, which must stay two distinct identifiers.
    #[test]
    fn distinct_users_keep_separate_identifiers() {
        let entry = MsgSecretEntry::new(
            &jid("120363021033254949@g.us"),
            &jid("5511987650001:2@s.whatsapp.net"),
            "M1",
            crate::types::message_secret::MessageSecret::from_bytes([0u8; 32]),
            123,
            456,
        );

        assert_eq!(&*entry.chat, "120363021033254949@g.us");
        assert_eq!(&*entry.sender, "5511987650001@s.whatsapp.net");
        assert!(!Arc::ptr_eq(&entry.chat, &entry.sender));
        assert_eq!((entry.expires_at, entry.message_ts), (123, 456));
    }

    /// Same user part, different namespace: the LID and PN forms are distinct
    /// lookup keys and must never be collapsed into one.
    #[test]
    fn same_user_across_namespaces_is_not_aliased() {
        let chat = jid("100000012345678@lid");
        let entry = MsgSecretEntry::new(
            &chat,
            &jid("100000012345678@s.whatsapp.net"),
            "",
            crate::types::message_secret::MessageSecret::from_bytes([0u8; 32]),
            0,
            0,
        );

        assert_eq!(&*entry.chat, "100000012345678@lid");
        assert_eq!(&*entry.sender, "100000012345678@s.whatsapp.net");
        assert!(!Arc::ptr_eq(&entry.chat, &entry.sender));
        // An empty message id is a degenerate but representable key, not a panic.
        assert_eq!(&*entry.msg_id, "");

        // The standalone helper must make the same call as the constructor.
        let chat_id: Arc<str> = Arc::from("100000012345678@lid");
        let aliased = MsgSecretEntry::sender_id_for(&chat, &chat_id, &jid("100000012345678:9@lid"));
        assert!(Arc::ptr_eq(&aliased, &chat_id));
    }
}

/// Device list record matching WhatsApp Web's DeviceListRecord structure.
///
/// Serialized through a private shadow struct whose fields are the `String`,
/// `Vec` and `Option<String>` the previous layout used. Deriving serde on the
/// compact fields directly would stamp a second set of `Box<[T]>` and
/// `Option<Box<str>>` codecs into every crate that persists a record, for a
/// blob that is byte-for-byte the same either way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "DeviceListRecordDe", into = "DeviceListRecordDe")]
pub struct DeviceListRecord {
    /// The user part of the JID (phone number or LID)
    /// `Arc<str>`, so the registry cache can key the record by exactly this
    /// string instead of allocating a second copy of it: every write stores
    /// the record under its own `user`, and the two used to be separate
    /// `String` allocations of identical content.
    pub user: Arc<str>,
    /// List of known devices for this user.
    ///
    /// Boxed rather than a `Vec`: the list is built once and then read for the
    /// life of the cache entry, so the capacity field is dead weight — and
    /// worse, `retain_devices_by_key_index` shortens it without releasing the
    /// capacity, leaving the dropped devices' slots resident. Mutations go
    /// through [`DeviceListRecord::edit_devices`].
    pub devices: Box<[DeviceInfo]>,
    /// Timestamp when this record was last updated
    pub timestamp: i64,
    /// Participant hash from usync, if available
    pub phash: Option<Box<str>>,
    /// ADV raw_id from `ADVKeyIndexList` — used to detect identity changes.
    /// When this changes, all sessions and sender keys for the user must be cleared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_id: Option<u32>,
}

/// Serialization shadow: the owned-collection shape the blobs carry.
#[derive(Serialize, Deserialize)]
struct DeviceListRecordDe {
    user: String,
    devices: Vec<DeviceInfo>,
    timestamp: i64,
    phash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    raw_id: Option<u32>,
}

impl From<DeviceListRecordDe> for DeviceListRecord {
    fn from(d: DeviceListRecordDe) -> Self {
        Self {
            user: Arc::from(d.user),
            devices: d.devices.into_boxed_slice(),
            timestamp: d.timestamp,
            phash: d.phash.map(String::into_boxed_str),
            raw_id: d.raw_id,
        }
    }
}

impl From<DeviceListRecord> for DeviceListRecordDe {
    fn from(d: DeviceListRecord) -> Self {
        Self {
            user: d.user.to_string(),
            devices: d.devices.into_vec(),
            timestamp: d.timestamp,
            phash: d.phash.map(String::from),
            raw_id: d.raw_id,
        }
    }
}

impl DeviceListRecord {
    /// Mutate the device list in place.
    ///
    /// The field is a `Box<[_]>`, so an edit moves through a `Vec` and back.
    /// Every caller is a notification path (a device added, removed or
    /// key-index filtered), never a send, and the round trip is what keeps a
    /// filtered list from retaining the slots it dropped.
    pub fn edit_devices(&mut self, edit: impl FnOnce(&mut Vec<DeviceInfo>)) {
        let mut devices = std::mem::take(&mut self.devices).into_vec();
        edit(&mut devices);
        self.devices = devices.into_boxed_slice();
    }
}

/// How a typed device-list write treats the stored account type.
///
/// `Store` carries the effective type from a verified ADV update, with
/// a wire-absent field already mapped to E2EE by the caller. `Clear`
/// stores unknown, for a replacement row whose source epoch carried
/// no verified type. `Preserve` leaves any stored type untouched and
/// stores unknown for a new row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceAccountTypeUpdate {
    Preserve,
    Store(ADVEncryptionType),
    Clear,
}

impl crate::stats::HeapSize for DeviceListRecord {
    /// The `user` string is shared with the registry cache's key, so the
    /// report must not also count it there.
    fn heap_bytes(&self) -> usize {
        self.user.len()
            + self.devices.len() * size_of::<DeviceInfo>()
            + self.phash.as_ref().map_or(0, |p| p.len())
    }
}

/// Signal protocol cryptographic storage operations.
///
/// Handles identity keys, sessions, pre-keys, signed pre-keys, and sender keys
/// for end-to-end encryption.
///
/// Default batch writes run individual operations in order and stop on the
/// first error. Earlier writes may already have committed. Implementations
/// used with [`crate::store::SignalStoreCache`] must allow the same snapshot
/// to be written again after a failed flush. This does not make a batch atomic.
/// Serialize session ratchet operations separately, as required by the sending
/// context; a backend's per-method lock does not cover a read-modify-write cycle.
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
pub trait SignalStore: Send + Sync {
    // --- Identity Operations ---

    /// Store an identity key for a remote address.
    async fn put_identity(&self, address: &str, key: IdentityKeyBytes) -> Result<()>;

    /// Store multiple identity keys in a single batch operation.
    /// Default implementation falls back to individual `put_identity` calls.
    /// Addresses are `Arc<str>` so callers (the flush path) pass shared keys
    /// without allocating a `String` per entry.
    async fn put_identities_batch(
        &self,
        identities: &[(Arc<str>, IdentityKeyBytes)],
    ) -> Result<()> {
        for (address, key) in identities {
            self.put_identity(address, *key).await?;
        }
        Ok(())
    }

    /// Load an identity key for a remote address (always 32 bytes).
    async fn load_identity(&self, address: &str) -> Result<Option<IdentityKeyBytes>>;

    /// Load only the stored identities for the requested addresses.
    /// Returns `None` when the backend does not provide a batch read.
    async fn load_identities_batch(
        &self,
        _addresses: &[Arc<str>],
    ) -> Result<Option<Vec<(Arc<str>, IdentityKeyBytes)>>> {
        Ok(None)
    }

    /// Delete an identity key.
    async fn delete_identity(&self, address: &str) -> Result<()>;

    /// Delete several identity keys. The flush issues one call per address
    /// it dropped, and an identity reset drops many at once, so a backend with
    /// transactions should override this with a single one; the default is the
    /// per-address loop.
    async fn delete_identities_batch(&self, addresses: &[Arc<str>]) -> Result<()> {
        for address in addresses {
            self.delete_identity(address).await?;
        }
        Ok(())
    }

    // --- Session Operations ---

    /// Get an encrypted session for an address.
    async fn get_session(&self, address: &str) -> Result<Option<Bytes>>;

    /// Store an encrypted session.
    async fn put_session(&self, address: &str, session: &[u8]) -> Result<()>;

    /// Store multiple encrypted sessions in a single batch operation.
    /// Default implementation falls back to individual `put_session` calls.
    async fn put_sessions_batch(&self, sessions: &[(Arc<str>, Bytes)]) -> Result<()> {
        for (address, session) in sessions {
            self.put_session(address, session).await?;
        }
        Ok(())
    }

    /// Whether this backend publishes a session and retires its consumed
    /// one-time Kyber prekey in a single durable operation.
    fn supports_atomic_kyber_retirement(&self) -> bool {
        false
    }

    /// Publish sessions and retire their consumed one-time Kyber keys in
    /// one durable operation. A backend that enables Kyber must implement it.
    async fn put_sessions_and_retire_kyber_prekeys(
        &self,
        sessions: &[(Arc<str>, Bytes)],
        consumed: &[u32],
    ) -> Result<()> {
        if !consumed.is_empty() {
            return Err(kyber_unsupported());
        }
        self.put_sessions_batch(sessions).await
    }

    /// Load multiple encrypted sessions in a single backend operation.
    /// Returns only the addresses that exist, like [`Self::load_prekeys_batch`].
    /// Default implementation falls back to individual `get_session` calls.
    /// Addresses are `Arc<str>` so a caller holding the cache's keys passes
    /// shared refs without allocating a `String` per entry.
    async fn get_sessions_batch(&self, addresses: &[Arc<str>]) -> Result<Vec<(Arc<str>, Bytes)>> {
        let mut result = Vec::with_capacity(addresses.len());
        for address in addresses {
            if let Some(session) = self.get_session(address).await? {
                result.push((address.clone(), session));
            }
        }
        Ok(result)
    }

    /// Delete a session.
    async fn delete_session(&self, address: &str) -> Result<()>;

    /// Delete several sessions in one backend operation. Same contract as
    /// [`Self::delete_identities_batch`]: the default loops, a transactional
    /// backend should not.
    async fn delete_sessions_batch(&self, addresses: &[Arc<str>]) -> Result<()> {
        for address in addresses {
            self.delete_session(address).await?;
        }
        Ok(())
    }

    /// Check if a session exists. Default implementation uses `get_session`.
    async fn has_session(&self, address: &str) -> Result<bool> {
        Ok(self.get_session(address).await?.is_some())
    }

    /// Whether any session or identity exists for `user` across all device ids.
    /// Addresses are keyed `user@server` (device 0) or `user:dev@server`. Used
    /// to skip the per-device PN->LID migration scan for users we've never had
    /// Signal state with. Default is conservative (`true`) so a backend that
    /// doesn't implement it keeps the caller's full per-device scan.
    async fn has_signal_state_for_user(&self, user: &str) -> Result<bool> {
        let _ = user;
        Ok(true)
    }

    /// Enumerate this user's addresses retained in sessions, identities or
    /// sender-key device tracking, across all address namespaces. Recovery uses
    /// this only when a verified account key changes without an old device list.
    /// Backends without enumeration fail closed rather than retaining orphaned
    /// companion state under the replacement key.
    async fn get_signal_addresses_for_user(&self, user: &str) -> Result<Vec<Arc<str>>> {
        let _ = user;
        Err(crate::store::error::StoreError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "backend cannot enumerate orphaned device state for hosted identity recovery",
        )))
    }

    // --- PreKey Operations ---

    /// Store a pre-key.
    async fn store_prekey(&self, id: u32, record: &[u8], uploaded: PreKeyUploadState)
    -> Result<()>;

    /// Store multiple pre-keys in a single batch operation.
    /// Default implementation falls back to individual `store_prekey` calls.
    async fn store_prekeys_batch(
        &self,
        keys: &[(u32, Bytes)],
        uploaded: PreKeyUploadState,
    ) -> Result<()> {
        for (id, record) in keys {
            self.store_prekey(*id, record, uploaded).await?;
        }
        Ok(())
    }

    /// Store a generated batch. Backends without packed storage use their
    /// existing batch write, including any atomicity guarantees it provides.
    async fn store_packed_prekeys(
        &self,
        keys: PackedPreKeys,
        uploaded: PreKeyUploadState,
    ) -> Result<()> {
        self.store_prekeys_batch(&keys.into_records(), uploaded)
            .await
    }

    /// Load a pre-key by ID.
    async fn load_prekey(&self, id: u32) -> Result<Option<Bytes>>;

    /// Load multiple pre-keys by ID in a single batch operation.
    /// Returns only the keys that exist.
    async fn load_prekeys_batch(&self, ids: &[u32]) -> Result<Vec<(u32, Bytes)>> {
        let mut result = Vec::with_capacity(ids.len());
        for &id in ids {
            if let Some(record) = self.load_prekey(id).await? {
                result.push((id, record));
            }
        }
        Ok(result)
    }

    /// Mark already-stored pre-keys as uploaded WITHOUT inserting. UPDATE
    /// semantics on purpose: a key consumed (deleted) between the upload
    /// snapshot and this call must stay deleted, never be resurrected by an
    /// upsert.
    async fn mark_prekeys_uploaded(&self, ids: &[u32]) -> Result<()>;

    /// Remove a pre-key.
    async fn remove_prekey(&self, id: u32) -> Result<()>;

    /// Remove several pre-keys in one backend operation: an offline drain
    /// consumes one per `pkmsg`, and the flush deletes them together once
    /// their sessions are durable. The default loops.
    async fn remove_prekeys_batch(&self, ids: &[u32]) -> Result<()> {
        for id in ids {
            self.remove_prekey(*id).await?;
        }
        Ok(())
    }

    /// Get the maximum pre-key ID currently stored, or 0 if none exist.
    /// Used for migration when `next_pre_key_id` counter is not yet initialized.
    async fn get_max_prekey_id(&self) -> Result<u32>;

    // --- Signed PreKey Operations ---

    /// Store a signed pre-key.
    async fn store_signed_prekey(&self, id: u32, record: &[u8]) -> Result<()>;

    /// Load a signed pre-key by ID.
    async fn load_signed_prekey(&self, id: u32) -> Result<Option<Vec<u8>>>;

    /// Load all signed pre-keys. Returns (id, record) pairs.
    async fn load_all_signed_prekeys(&self) -> Result<Vec<(u32, Vec<u8>)>>;

    /// Remove a signed pre-key.
    async fn remove_signed_prekey(&self, id: u32) -> Result<()>;

    // --- Sender Key Operations ---

    /// Store a sender key for group messaging.
    async fn put_sender_key(&self, address: &str, record: &[u8]) -> Result<()>;

    /// Store multiple sender keys in a single batch operation.
    /// Default implementation falls back to individual `put_sender_key` calls.
    async fn put_sender_keys_batch(&self, sender_keys: &[(Arc<str>, Bytes)]) -> Result<()> {
        for (address, record) in sender_keys {
            self.put_sender_key(address, record).await?;
        }
        Ok(())
    }

    /// Get a sender key.
    async fn get_sender_key(&self, address: &str) -> Result<Option<Vec<u8>>>;

    /// Delete a sender key.
    async fn delete_sender_key(&self, address: &str) -> Result<()>;

    /// Delete several sender keys in one backend operation. The default loops.
    async fn delete_sender_keys_batch(&self, addresses: &[Arc<str>]) -> Result<()> {
        for address in addresses {
            self.delete_sender_key(address).await?;
        }
        Ok(())
    }

    // --- Kyber PreKey Operations (post-quantum Signal) ---
    //
    // A backend that leaves these at their defaults keeps the client classic:
    // it never uploads Kyber prekeys or starts PQXDH sessions, and a PQXDH
    // prekey message addressed to it fails like one naming an unknown prekey.

    /// Whether this backend implements every Kyber prekey operation below.
    fn supports_kyber_prekeys(&self) -> bool {
        false
    }

    /// Insert keys, not yet uploaded. Storing the same record again under its
    /// ID is a no-op; an ID that holds a different key is an error, which can
    /// only follow an ID counter wrap.
    async fn store_kyber_prekeys(&self, keys: &[KyberPreKeyRow]) -> Result<()> {
        let _ = keys;
        Err(kyber_unsupported())
    }

    /// Load a Kyber prekey by ID.
    async fn load_kyber_prekey(&self, id: u32) -> Result<Option<KyberPreKeyRow>> {
        let _ = id;
        Ok(None)
    }

    /// Mark stored keys as uploaded. UPDATE semantics, like
    /// [`Self::mark_prekeys_uploaded`]: a deleted key stays deleted.
    async fn mark_kyber_prekeys_uploaded(&self, ids: &[u32]) -> Result<()> {
        let _ = ids;
        Err(kyber_unsupported())
    }

    /// Delete Kyber prekeys: one-time keys after use, and keys the server
    /// rejected.
    async fn remove_kyber_prekeys(&self, ids: &[u32]) -> Result<()> {
        let _ = ids;
        Err(kyber_unsupported())
    }

    /// The most recently created last-resort key in `upload_state`. An
    /// uploaded one is what a retry receipt carries; a
    /// not-uploaded one heads a SET whose outcome was unknown, which the
    /// client sends again. Ordered by creation time because IDs wrap.
    async fn load_latest_kyber_last_resort(
        &self,
        upload_state: PreKeyUploadState,
    ) -> Result<Option<KyberPreKeyRow>> {
        let _ = upload_state;
        Ok(None)
    }

    /// Advance the persistent ID counter by `count` and return the first
    /// reserved ID. The counter starts at 1 and wraps below 2^24 - 1, as
    /// `WAWebUploadPQPrekeysJob` does; reserved IDs are `(start + i) % limit`.
    async fn reserve_kyber_prekey_ids(&self, count: u32) -> Result<u32> {
        let _ = count;
        Err(kyber_unsupported())
    }

    async fn load_kyber_set_plan(&self) -> Result<Option<KyberSetPlan>> {
        Ok(None)
    }

    /// Persist the exact reserved IDs before sending the SET.
    async fn set_kyber_set_plan(&self, plan: Option<KyberSetPlan>) -> Result<()> {
        if plan.is_some() {
            Err(kyber_unsupported())
        } else {
            Ok(())
        }
    }

    /// Whether the Kyber upload completed after the last classic prekey SET.
    async fn load_pq_migrated(&self) -> Result<bool> {
        Ok(false)
    }

    /// Record the Kyber upload state. Cleared before every classic SET.
    async fn set_pq_migrated(&self, migrated: bool) -> Result<()> {
        let _ = migrated;
        Err(kyber_unsupported())
    }
}

/// A prepared directory write: its bytes plus the completion
/// lease the backend worker must hold until the write lands.
pub struct DirectoryWrite {
    pub bytes: Vec<u8>,
    pub lease: Option<crate::appstate_sync::DirectoryCommitLease>,
}

/// One app-state cursor commit, carrying the inputs its existing
/// `commit_*_with_labels` and `set_version_with_labels` methods take. The
/// snapshot batch variant keeps the optimized MAC transfer: the caller must
/// discard the vector even on error or cancellation.
pub enum AppStateCommit<'a> {
    Patch {
        removed_index_macs: &'a [AppStateIndexMac],
        added: &'a [AppStateMutationMAC],
    },
    Snapshot {
        mutation_macs: &'a mut Vec<AppStateMutationMAC>,
    },
    Version,
}

/// WhatsApp app state synchronization storage.
///
/// Handles sync keys, version tracking, and mutation MACs for the app state protocol.
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
pub trait AppSyncStore: Send + Sync {
    /// Optional per-device business directory. Older backends return `None`
    /// and retain assignments only in memory. There is deliberately no
    /// standalone setter: the directory is written by
    /// [`Self::commit_app_state_with_directory`], atomically with the cursor
    /// commit it belongs to, so it can never get ahead of that cursor.
    async fn read_business_directory(&self) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    /// Replace the stored directory bytes only if they still equal
    /// `expected`, atomically under the same lock or transaction that
    /// guards directory writes. Used to discharge a snapshot comparison
    /// after its removals were announced, without touching the cursor,
    /// MACs, or a newer obligation that landed meanwhile. Returns
    /// whether the replacement happened. Backends without directory
    /// storage return `Ok(false)`.
    async fn replace_business_directory_if_match(
        &self,
        _expected: &[u8],
        _replacement: &[u8],
    ) -> Result<bool> {
        Ok(false)
    }

    /// Commit a collection state change, optionally writing the prepared
    /// `regular` business directory in the same atomic unit. Backends that
    /// persist a directory must override this so the directory and the
    /// cursor become visible together; the default delegates to the
    /// existing `commit_*_with_labels` methods and drops `directory`, which
    /// keeps pre-directory backends working with in-memory assignments.
    async fn commit_app_state_with_directory(
        &self,
        name: &str,
        state: HashState,
        commit: AppStateCommit<'_>,
        label_commit: Option<LabelCommit<'_>>,
        _directory: Option<Vec<u8>>,
    ) -> Result<()> {
        match commit {
            AppStateCommit::Patch {
                removed_index_macs,
                added,
            } => {
                self.commit_patch_with_labels(name, state, removed_index_macs, added, label_commit)
                    .await
            }
            AppStateCommit::Snapshot { mutation_macs } => {
                self.commit_snapshot_batch(name, state, mutation_macs, label_commit)
                    .await
            }
            AppStateCommit::Version => {
                self.set_version_with_labels(name, state, label_commit)
                    .await
            }
        }
    }

    /// Like [`Self::commit_app_state_with_directory`], additionally
    /// holding the write's completion lease for the whole commit so
    /// a backend worker that outlives a cancelled caller still owns
    /// the completion signal assignments waiters need. Backends
    /// that detach their writes must clone the lease into the
    /// worker (the SQLite backend does so via its write record);
    /// in-line backends get this default, which holds it in this
    /// future until the commit returns.
    async fn commit_app_state_with_directory_and_lease(
        &self,
        name: &str,
        state: HashState,
        commit: AppStateCommit<'_>,
        label_commit: Option<LabelCommit<'_>>,
        directory: Option<DirectoryWrite>,
    ) -> Result<()> {
        let _lease = directory.as_ref().and_then(|write| write.lease.clone());
        self.commit_app_state_with_directory(
            name,
            state,
            commit,
            label_commit,
            directory.map(|write| write.bytes),
        )
        .await
    }

    /// Get an app state sync key by ID.
    async fn get_sync_key(&self, key_id: &AppStateKeyId) -> Result<Option<AppStateSyncKey>>;

    /// Set an app state sync key.
    ///
    /// The id may already hold a different key that live records are still sealed
    /// with. Keep it for [`Self::get_replaced_sync_keys`], choosing what to keep
    /// with [`AppStateSyncKey::replacing`].
    async fn set_sync_key(&self, key_id: &AppStateKeyId, key: AppStateSyncKey) -> Result<()>;

    /// Earlier, different keys that [`Self::set_sync_key`] replaced under this
    /// id, most recently replaced first.
    ///
    /// The default reports none, which is what a store that overwrites has: a
    /// collection with records sealed by a replaced key then fails to sync.
    async fn get_replaced_sync_keys(
        &self,
        _key_id: &AppStateKeyId,
    ) -> Result<Vec<AppStateSyncKey>> {
        Ok(Vec::new())
    }

    /// Get the app state version for a collection, or `None` if it has never
    /// synced.
    ///
    /// The absence is the point. WA Web treats "no record" as bootstrap
    /// (`isBootstrap = version == null`) and asks for a snapshot; a collection
    /// that synced and is legitimately empty sits at version 0 with a record and
    /// asks for patches. Collapsing the two into `HashState::default()` made
    /// every empty collection re-request a snapshot forever.
    async fn get_version(&self, name: &str) -> Result<Option<HashState>>;

    /// Forget a collection's version, returning it to the never-synced state.
    ///
    /// This is how a rebuild is expressed: the collection has nothing, so the
    /// next sync bootstraps it from a snapshot.
    async fn delete_version(&self, name: &str) -> Result<()>;

    /// Set the app state version for a collection.
    async fn set_version(&self, name: &str, state: HashState) -> Result<()>;

    /// Store mutation MACs for a version.
    async fn put_mutation_macs(
        &self,
        name: &str,
        version: u64,
        mutations: &[AppStateMutationMAC],
    ) -> Result<()>;

    /// Get a mutation MAC by index.
    async fn get_mutation_mac(
        &self,
        name: &str,
        index_mac: &AppStateIndexMac,
    ) -> Result<Option<AppStateValueMac>>;

    /// Batch variant of [`get_mutation_mac`](Self::get_mutation_mac): fetch many previous-MAC values in a
    /// single backend round-trip. The default delegates to per-item lookups;
    /// backends with a set-membership query (SQL `IN (...)`) should override to
    /// avoid an N+1 (one DB round-trip per mutation in appstate sync).
    ///
    /// Index MACs are full HMAC-SHA256 outputs, so the batch path passes them as
    /// inline `[u8; 32]` arrays ([`crate::appstate_sync::IndexMac`]) — no per-MAC
    /// heap allocation on either side of the call.
    async fn get_mutation_macs(
        &self,
        name: &str,
        index_macs: &[[u8; 32]],
    ) -> Result<std::collections::HashMap<[u8; 32], AppStateValueMac>> {
        let mut out = std::collections::HashMap::with_capacity(index_macs.len());
        for index_mac in index_macs {
            if let Some(mac) = self
                .get_mutation_mac(name, &AppStateIndexMac::from_vec(index_mac.to_vec()))
                .await?
            {
                out.insert(*index_mac, mac);
            }
        }
        Ok(out)
    }

    /// Delete mutation MACs by their index MACs.
    async fn delete_mutation_macs(&self, name: &str, index_macs: &[AppStateIndexMac])
    -> Result<()>;

    /// Persist one applied patch as a unit: the collection's new version, the
    /// index MACs the patch removed and the MACs it added.
    ///
    /// Required atomic operation: the version and MAC changes must become visible
    /// together within this backend's device scope. Apply removals before additions
    /// when an index occurs in both. Even after an error or cancellation, storage
    /// must contain either the previous state or the complete new patch, never a
    /// new version paired with only some of its MAC changes.
    ///
    /// Use one transaction or one shared state lock, not separate get/set calls,
    /// a non-transactional batch, or a later flush. `Ok` confirms the backend's
    /// persistence boundary. An error is not a rollback guarantee: a post-commit
    /// durability barrier can fail after the complete patch became visible. Keep
    /// that cause observable; do not report such a failure as success. Recovering
    /// delivery after a post-commit failure requires more than atomicity alone.
    async fn commit_patch(
        &self,
        name: &str,
        state: HashState,
        removed_index_macs: &[AppStateIndexMac],
        added: &[AppStateMutationMAC],
    ) -> Result<()>;

    /// Delete every mutation MAC for a collection. Called on snapshot re-sync so the
    /// MAC store is rebuilt from the snapshot, matching the ltHash baseline; leftover
    /// entries would corrupt the next patch's ltHash.
    async fn clear_mutation_macs(&self, name: &str) -> Result<()>;

    /// Get the most recently stored app state sync key ID.
    async fn get_latest_sync_key_id(&self) -> Result<Option<AppStateKeyId>>;

    /// Atomically commit a patch alongside materialized chat label mutations for
    /// the `regular` collection. Backends without dedicated label tables may use
    /// the default delegation to [`Self::commit_patch`].
    async fn commit_patch_with_labels(
        &self,
        name: &str,
        state: HashState,
        removed_index_macs: &[AppStateIndexMac],
        added: &[AppStateMutationMAC],
        _label_commit: Option<LabelCommit<'_>>,
    ) -> Result<()> {
        self.commit_patch(name, state, removed_index_macs, added)
            .await
    }

    /// Atomically commit a snapshot baseline (clearing prior MACs, inserting new
    /// MACs, updating collection version, and replacing materialized chat labels
    /// when applicable). Backends must perform this in a single transaction or
    /// shared lock so snapshot MACs, version state, and label projection commit
    /// atomically.
    ///
    /// For `regular`, `None` invalidates the projection. Pass a replacement
    /// commit with no operations to record a confirmed empty projection.
    async fn commit_snapshot_with_labels(
        &self,
        name: &str,
        state: HashState,
        mutation_macs: &[AppStateMutationMAC],
        label_commit: Option<LabelCommit<'_>>,
    ) -> Result<()>;

    /// Same atomic commit as [`Self::commit_snapshot_with_labels`]. The caller
    /// has finished with the rows, so a backend can take the buffers for its
    /// worker. The caller must discard the vector even on error or cancellation.
    fn commit_snapshot_batch<'a>(
        &'a self,
        name: &'a str,
        state: HashState,
        mutation_macs: &'a mut Vec<AppStateMutationMAC>,
        label_commit: Option<LabelCommit<'a>>,
    ) -> crate::runtime::BoxFuture<'a, Result<()>> {
        self.commit_snapshot_with_labels(name, state, mutation_macs, label_commit)
    }

    /// Atomically update collection version state alongside materialized label
    /// state (used when confirming an empty `regular` bootstrap or finalizing a
    /// snapshot without delta patches).
    async fn set_version_with_labels(
        &self,
        name: &str,
        state: HashState,
        _label_commit: Option<LabelCommit<'_>>,
    ) -> Result<()> {
        self.set_version(name, state).await
    }

    /// Read custom chat labels and current memberships anchored at this device's
    /// verified `regular` collection position.
    async fn read_chat_labels(&self) -> Result<ChatLabelsView> {
        Ok(ChatLabelsView::uninitialized())
    }

    /// Read all persisted chat labels (including predefined, favorites, and
    /// system lists) and all persisted memberships anchored at this device's
    /// verified `regular` collection position.
    async fn read_all_chat_labels(&self) -> Result<ChatLabelsView> {
        Ok(ChatLabelsView::uninitialized())
    }
}

/// Error returned by the default pending-inbound methods so a backend that does
/// not implement the durability buffer fails closed (no silent at-most-once).
fn unsupported_pending_inbound() -> crate::store::error::StoreError {
    crate::store::error::StoreError::Validation(
        "backend does not support the pending inbound buffer required by the durability hook"
            .to_string(),
    )
}

/// WhatsApp Web protocol alignment storage.
///
/// Handles SKDM tracking, LID-PN mapping, base key collision detection,
/// device registry, and sender key status.
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
pub trait ProtocolStore: Send + Sync {
    /// The clock used for locally generated storage timestamps.
    #[cfg(feature = "instance-clock")]
    fn clock(&self) -> Option<&Arc<dyn crate::time::Clock>> {
        None
    }

    // --- Per-Device Sender Key Tracking (matches WA Web's participant.senderKey Map) ---

    /// Get the sender key distribution status for all known devices in a group.
    /// Returns `(device_jid_string, has_key)` pairs where `has_key` indicates
    /// whether the device has a valid sender key (`true`) or needs fresh SKDM (`false`).
    async fn get_sender_key_devices(&self, group_jid: &str) -> Result<Vec<(String, bool)>>;

    /// Set sender key status for devices. Called with `has_key=true` after successful
    /// SKDM distribution (WA Web: `markHasSenderKey`), or `has_key=false` to mark
    /// devices as needing fresh SKDM (WA Web: `markForgetSenderKey`).
    async fn set_sender_key_status(&self, group_jid: &str, entries: &[(&str, bool)]) -> Result<()>;

    /// Clear all sender key device tracking for a group (on sender key rotation).
    async fn clear_sender_key_devices(&self, group_jid: &str) -> Result<()>;

    /// Delete specific `sender_key_devices` rows by device JID across all groups.
    /// Mirrors WA Web's per-group `senderKey.delete(deviceJid)` cleanup.
    async fn delete_sender_key_device_rows(&self, device_jids: &[&str]) -> Result<()>;

    /// Clear all sender key device tracking across ALL groups.
    /// Called on identity change (raw_id mismatch) to force SKDM redistribution.
    async fn clear_all_sender_key_devices(&self) -> Result<()>;

    // --- LID-PN Mapping ---

    /// Get a mapping by LID.
    async fn get_lid_mapping(&self, lid: &str) -> Result<Option<LidPnMappingEntry>>;

    /// Get a mapping by phone number (returns the most recent LID for that phone).
    async fn get_pn_mapping(&self, phone: &str) -> Result<Option<LidPnMappingEntry>>;

    /// Read both directions for precedence. Stores with snapshot reads can
    /// answer both from one committed view, independently of unrelated writes.
    async fn get_lid_pn_mapping_snapshot(
        &self,
        phone: &str,
        lid: &str,
    ) -> Result<LidPnMappingSnapshot> {
        let (by_phone, by_lid) =
            futures::future::try_join(self.get_pn_mapping(phone), self.get_lid_mapping(lid))
                .await?;
        Ok(LidPnMappingSnapshot { by_phone, by_lid })
    }

    /// Store or update one LID-PN mapping and return its committed changes.
    async fn put_lid_mapping(&self, entry: &LidPnMappingEntry) -> Result<LidPnDelta> {
        self.put_lid_mappings(std::slice::from_ref(entry)).await
    }

    /// Store LID-PN mappings atomically and return the net changes.
    ///
    /// The last entry for each LID wins. The first write sets its creation
    /// time. Phone ownership is ordered by `(updated_at, lid)`, greatest
    /// first. Unchanged associations produce
    /// no delta. Compute the result inside the write transaction or lock so
    /// concurrent writers cannot appear in it.
    async fn put_lid_mappings(&self, entries: &[LidPnMappingEntry]) -> Result<LidPnDelta>;

    /// Get all LID-PN mappings (for cache warm-up).
    async fn get_all_lid_mappings(&self) -> Result<Vec<LidPnMappingEntry>>;

    // --- Base Key Collision Detection ---

    /// Save the base key for a session address during retry collision detection.
    async fn save_base_key(&self, address: &str, message_id: &str, base_key: &[u8]) -> Result<()>;

    /// Check if the current session has the same base key as the saved one.
    async fn has_same_base_key(
        &self,
        address: &str,
        message_id: &str,
        current_base_key: &[u8],
    ) -> Result<bool>;

    /// Delete a base key entry.
    async fn delete_base_key(&self, address: &str, message_id: &str) -> Result<()>;

    /// Delete base keys recorded before `cutoff_timestamp` (unix seconds).
    /// Returns the count deleted.
    ///
    /// A benign `Ok(0)` default rather than an `unsupported` error, for the same
    /// reason as [`delete_expired_pending_inbound`](Self::delete_expired_pending_inbound):
    /// the keepalive sweep calls it unconditionally for every backend.
    async fn delete_expired_base_keys(&self, _cutoff_timestamp: i64) -> Result<u32> {
        Ok(0)
    }

    // --- Device Registry ---

    /// Update the device list for a user (called after usync responses).
    async fn update_device_list(&self, record: DeviceListRecord) -> Result<DeviceRegistryDelta>;

    /// Batched variant of `update_device_list`. Backends should override with
    /// a single transaction. The default writes each row separately and
    /// returns acknowledged changes in [`crate::store::error::StoreError::PartialDeviceRegistryWrite`]
    /// if a later row fails. Important on
    /// usync of large groups, where the per-row commit + spawn_blocking
    /// overhead dominates wall-clock time when called once per participant.
    async fn update_device_lists(
        &self,
        records: Vec<DeviceListRecord>,
    ) -> Result<DeviceRegistryDelta> {
        let updates = std::iter::repeat_n(DeviceAccountTypeUpdate::Preserve, records.len());
        let mut changes = Vec::new();
        for (record, _) in device_registry_batch(records, updates) {
            match self.update_device_list(record).await {
                Ok(delta) => changes.extend(delta.into_changes()),
                Err(error) => return Err(DeviceRegistryDelta::from(changes).with_failure(error)),
            }
        }
        Ok(changes.into())
    }

    /// Get all known devices for a user.
    async fn get_devices(&self, user: &str) -> Result<Option<DeviceListRecord>>;

    /// Batched variant of `get_devices`: the records stored under any of
    /// `users`, in no particular order, with absent users left out. Backends
    /// should override with one query; the default loops for correctness.
    /// Resolving a cold large group reads one record per member, and a
    /// round trip per member through the write queue cost ~30x one
    /// `IN (...)` query at 256 members on SQLite.
    async fn get_devices_batch(&self, users: &[&str]) -> Result<Vec<DeviceListRecord>> {
        let mut records = Vec::with_capacity(users.len());
        for user in users {
            if let Some(record) = self.get_devices(user).await? {
                records.push(record);
            }
        }
        Ok(records)
    }

    /// Whether this backend persists verified account types beside
    /// device registry rows. Callers must check this before trusting
    /// an unknown read. Without the gate, a non-persisting backend
    /// would report unknown forever and a missing-to-HOSTED check
    /// could fire on every sync for the same user.
    ///
    /// Opting into typed storage also requires orphan enumeration:
    /// type transitions recover companion state through
    /// [`SignalStore::get_signal_addresses_for_user`], and an opted-in
    /// backend that cannot enumerate fails those transitions closed
    /// instead of publishing over unretired state. Override
    /// [`Self::supports_signal_address_enumeration`] only when the
    /// backend implements that method.
    fn supports_device_account_types(&self) -> bool {
        false
    }

    /// Whether [`SignalStore::get_signal_addresses_for_user`] is implemented
    /// by this backend. Backends that opt into typed device storage
    /// must return `true` here so type-transition cleanup can prove
    /// it enumerated orphan companion state.
    fn supports_signal_address_enumeration(&self) -> bool {
        false
    }

    /// Account encryption type last observed from a verified ADV update
    /// for `user`, stored beside the device registry row.
    ///
    /// This is account-level metadata. It is distinct from per-device
    /// hosted flags on [`DeviceInfo`] and from the row's `raw_id`.
    /// `None` means unknown. On a supporting backend that covers a
    /// legacy row with no stored type and an absent row. Callers that
    /// must tell those apart also check record presence. On a backend
    /// without support, from [`Self::supports_device_account_types`],
    /// every read is unknown. Unknown must never be read as observed
    /// E2EE.
    ///
    /// Backends that override the typed updates below must preserve
    /// the stored value when plain [`Self::update_device_list`]
    /// rewrites the row, and must clear it in [`Self::delete_devices`].
    async fn get_device_account_type(&self, _user: &str) -> Result<Option<ADVEncryptionType>> {
        Ok(None)
    }

    /// Batched variant of [`Self::get_device_account_type`]. The result
    /// is aligned with `users`, in the order asked, with `None`
    /// wherever the type is unknown or the row is absent. The default
    /// loops over the single read.
    async fn get_device_account_types(
        &self,
        users: &[&str],
    ) -> Result<Vec<Option<ADVEncryptionType>>> {
        let mut types = Vec::with_capacity(users.len());
        for user in users {
            types.push(self.get_device_account_type(user).await?);
        }
        Ok(types)
    }

    /// Write a device record together with its verified account type
    /// update. See [`DeviceAccountTypeUpdate`] for the three modes.
    /// Callers pass `Preserve` for writes that observed no verified
    /// type, such as remove and update notifications and own-account
    /// sync. Backends that support the metadata must apply the record
    /// and the type treatment in one operation, so a failure cannot
    /// publish one without the other.
    ///
    /// The default forwards to [`Self::update_device_list`] and drops
    /// the type treatment. Legacy backends then keep reporting
    /// unknown forever, distinguishable through
    /// [`Self::supports_device_account_types`].
    async fn update_device_list_with_account_type(
        &self,
        record: DeviceListRecord,
        _update: DeviceAccountTypeUpdate,
    ) -> Result<DeviceRegistryDelta> {
        self.update_device_list(record).await
    }

    /// Batched variant of [`Self::update_device_list_with_account_type`].
    /// `updates` aligns with `records` by position. A length mismatch
    /// is a validation error before any write. Backends that support
    /// the metadata should override with a single transaction. The
    /// default forwards the whole batch to
    /// [`Self::update_device_lists`] in one call, so a legacy
    /// optimized batch override keeps its single transaction instead
    /// of degrading into per-record writes. Types are dropped on that
    /// path, exactly as the single default drops them.
    async fn update_device_lists_with_account_types(
        &self,
        records: Vec<DeviceListRecord>,
        updates: Vec<DeviceAccountTypeUpdate>,
    ) -> Result<DeviceRegistryDelta> {
        if records.len() != updates.len() {
            return Err(crate::store::error::StoreError::Validation(format!(
                "device list and account type counts differ (records: {}, updates: {})",
                records.len(),
                updates.len()
            )));
        }
        self.update_device_lists(records).await
    }

    /// Delete a device list record, forcing a network re-fetch on next query.
    /// Implementations that store account types clear the type with the row.
    async fn delete_devices(&self, user: &str) -> Result<DeviceRegistryDelta>;

    // --- Group Metadata Cache (WA Web participant-phash re-query skip) ---

    /// Get the persisted, opaque serialized group metadata blob for `group_jid`.
    /// The blob is a caller-serialized GroupRoutingInfo snapshot; backends without group
    /// persistence return `None` (the group is then re-queried in full).
    async fn get_group_metadata(&self, _group_jid: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    /// Persist (upsert) the serialized group metadata blob for `group_jid`.
    /// No-op by default; backends override to enable the phash re-query skip.
    async fn put_group_metadata(&self, _group_jid: &str, _blob: &[u8]) -> Result<()> {
        Ok(())
    }

    /// Remove the persisted group metadata blob for `group_jid` (e.g. on leave),
    /// so the next query re-fetches in full instead of comparing a stale phash.
    /// No-op by default.
    async fn delete_group_metadata(&self, _group_jid: &str) -> Result<()> {
        Ok(())
    }

    /// Record that a forced sender-key retirement is owed for `group_jid`
    /// under the opaque `token` until both durable key deletion and
    /// device tracking reset succeed. Recording replaces any prior token
    /// for the group. The default reports unsupported so callers can
    /// distinguish stores without durable confirmation from stores that
    /// confirm no intent.
    async fn put_group_retirement_intent(
        &self,
        _group_jid: &str,
        _token: &GroupRetirementToken,
    ) -> Result<()> {
        Err(crate::store::error::StoreError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "group retirement intent unsupported",
        )))
    }

    /// The pending retirement intent token for `group_jid`, if any. The
    /// default reports unsupported, never a durable confirmation.
    async fn group_retirement_intent(
        &self,
        _group_jid: &str,
    ) -> Result<Option<GroupRetirementToken>> {
        Err(crate::store::error::StoreError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "group retirement intent unsupported",
        )))
    }

    /// Clear the retirement intent for `group_jid` only when it still
    /// carries `token`, returning whether a row was cleared. A newer
    /// duty recorded under a different token is left untouched. The
    /// default reports unsupported, never a success.
    async fn clear_group_retirement_intent(
        &self,
        _group_jid: &str,
        _token: &GroupRetirementToken,
    ) -> Result<bool> {
        Err(crate::store::error::StoreError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "group retirement intent unsupported",
        )))
    }

    // --- TcToken Storage ---

    /// Get a trusted contact token for a JID (stored under LID).
    async fn get_tc_token(&self, jid: &str) -> Result<Option<TcTokenEntry>>;

    /// Get the trusted contact tokens for several JIDs at once, in the order
    /// asked, `None` where the backend holds no row.
    ///
    /// The reconnect presence re-subscribe looks one of these up per tracked
    /// contact, which is a query per contact against one store — the shape this
    /// exists to collapse. The default is a loop for third-party backends; the
    /// built-in stores override it with a single query.
    async fn get_tc_tokens(&self, jids: &[String]) -> Result<Vec<Option<TcTokenEntry>>> {
        let mut entries = Vec::with_capacity(jids.len());
        for jid in jids {
            entries.push(self.get_tc_token(jid).await?);
        }
        Ok(entries)
    }

    /// Store or update a trusted contact token for a JID.
    async fn put_tc_token(&self, jid: &str, entry: &TcTokenEntry) -> Result<()>;

    /// Delete a trusted contact token for a JID.
    async fn delete_tc_token(&self, jid: &str) -> Result<()>;

    /// Get all JIDs that have stored tc tokens.
    async fn get_all_tc_token_jids(&self) -> Result<Vec<String>>;

    /// Delete tc tokens that have no live state left. A row is removed only when
    /// its received token is expired-or-absent (`token_timestamp < token_cutoff`
    /// or empty) **and** its sender bucket is expired-or-absent
    /// (`sender_timestamp < sender_cutoff` or null), so recent sender state is
    /// never dropped just because the received token expired. Returns count deleted.
    async fn delete_expired_tc_tokens(&self, token_cutoff: i64, sender_cutoff: i64) -> Result<u32>;

    /// Advance `sender_timestamp` toward `sender_timestamp` for a contact,
    /// inserting a byte-less placeholder when absent and preserving any existing
    /// token bytes. The stored value only ever moves forward (max), so
    /// concurrent writers (post-send issuance, history sync) converge regardless
    /// of ordering and never regress the sender bucket.
    ///
    /// Required atomic merge, serialized against all writers of this row, including
    /// [`store_received_tc_token`](Self::store_received_tc_token) and
    /// [`put_tc_token`](Self::put_tc_token). Preserve the received token's bytes and
    /// timestamp; a new placeholder uses `sender_timestamp` for its token timestamp.
    /// A read followed by a write can lose a concurrent token or sender update.
    /// Use a transaction, conditional update/CAS retry, or a lock shared by every
    /// writer in the backend's device scope. An adapter-local lock is insufficient
    /// if another adapter or process can write the same row.
    async fn touch_tc_token_sender_timestamp(&self, jid: &str, sender_timestamp: i64)
    -> Result<()>;

    /// Store a token received from a contact, preserving any existing
    /// `sender_timestamp`. The symmetric counterpart of
    /// [`touch_tc_token_sender_timestamp`](Self::touch_tc_token_sender_timestamp):
    /// each writer owns its own field, so the notification path never drops a
    /// sender bucket that the issuance path wrote concurrently.
    ///
    /// **Newer-wins**: the token pair is overwritten only when the stored token
    /// is a byte-less placeholder or the incoming `token_timestamp` is at least
    /// as new; a stale write must not clobber a fresher real token. Equal timestamps
    /// accept the incoming bytes. On insertion, `sender_timestamp` is `None`.
    ///
    /// Required atomic merge with the same backend-wide serialization requirement
    /// as [`touch_tc_token_sender_timestamp`](Self::touch_tc_token_sender_timestamp).
    /// The comparison and preservation must observe the row at the atomic update,
    /// not a stale snapshot obtained through a separate read.
    async fn store_received_tc_token(
        &self,
        jid: &str,
        token: &TcToken,
        token_timestamp: i64,
    ) -> Result<()>;

    // --- Sent Message Store (retry support, matches WA Web's getMessageTable) ---

    /// Store a sent message's serialized payload for retry handling.
    /// The payload is opaque to the backend. Ordinary sends store a protobuf-encoded
    /// Message. Scheduled sends prefix it with local retry metadata.
    async fn store_sent_message(
        &self,
        chat_jid: &str,
        message_id: &str,
        payload: &[u8],
    ) -> Result<()>;

    /// Store a scheduled retry record with expiration measured from publication.
    /// Backends with timestamp-based expiry can use `scheduled_at` as the earliest
    /// insertion timestamp. Scheduled records require non-consuming reads via
    /// [`Self::get_sent_message`]. The default checks read support and uses the
    /// backend's usual expiry policy.
    async fn store_scheduled_sent_message(
        &self,
        chat_jid: &str,
        message_id: &str,
        payload: &[u8],
        _scheduled_at: i64,
    ) -> Result<()> {
        self.get_sent_message(chat_jid, message_id).await?;
        self.store_sent_message(chat_jid, message_id, payload).await
    }

    /// Read a sent payload without removing it or refreshing its expiry.
    /// Cancellation, including detached backend I/O, must leave the row unchanged.
    /// Backends without this read return an error rather than emulate it with
    /// take + store, which can lose the payload on cancellation.
    async fn get_sent_message(
        &self,
        _chat_jid: &str,
        _message_id: &str,
    ) -> Result<Option<Vec<u8>>> {
        Err(crate::store::error::StoreError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "backend does not support non-consuming sent-message reads",
        )))
    }

    /// Retrieve and delete a sent message (atomic take). Returns serialized payload.
    /// Called when a retry receipt arrives; consuming prevents double-retry.
    async fn take_sent_message(&self, chat_jid: &str, message_id: &str) -> Result<Option<Vec<u8>>>;

    /// Delete sent messages older than cutoff (unix timestamp seconds). Returns count deleted.
    async fn delete_expired_sent_messages(&self, cutoff_timestamp: i64) -> Result<u32>;

    // --- Pending Inbound Buffer (inbound durability hook) ---
    //
    // Backs the at-least-once inbound durability hook: a decrypted message is
    // buffered here (keyed by its stanza id) before the Signal ratchet is
    // flushed, so a crash or failed commit before the hook acks replays the
    // message on redelivery instead of dropping it. The defaults are non-breaking
    // for backends that do not implement the hook, but fail CLOSED rather than
    // no-op: an unsupported backend used with a hook surfaces an error (and the
    // message stays unacked) instead of silently degrading to at-most-once.

    /// Persist a decrypted inbound message awaiting a durability-hook commit.
    /// Scoped by `(chat, sender, id)` because stanza ids are only unique within
    /// a `(chat, sender)`.
    async fn store_pending_inbound(
        &self,
        _chat: &str,
        _sender: &str,
        _id: &str,
        _message: &[u8],
    ) -> Result<()> {
        Err(unsupported_pending_inbound())
    }

    /// Read a buffered inbound message by `(chat, sender, id)` without removing it.
    async fn get_pending_inbound(
        &self,
        _chat: &str,
        _sender: &str,
        _id: &str,
    ) -> Result<Option<Vec<u8>>> {
        Err(unsupported_pending_inbound())
    }

    /// Remove a buffered inbound message once its durability hook has committed.
    async fn delete_pending_inbound(&self, _chat: &str, _sender: &str, _id: &str) -> Result<()> {
        Err(unsupported_pending_inbound())
    }

    /// Delete buffered inbound messages older than cutoff (unix seconds). Returns
    /// count deleted. Unlike the other defaults this is a benign `Ok(0)`: the
    /// keepalive sweep calls it unconditionally for every backend, so it must not
    /// error when the buffer is unsupported.
    async fn delete_expired_pending_inbound(&self, _cutoff_timestamp: i64) -> Result<u32> {
        Ok(0)
    }

    /// Read a pending row without allocating its payload above `max_bytes`.
    /// Oversized or non-BLOB rows are errors, distinct from absence. Empty bytes
    /// are a present row; envelope validation belongs to the decoder. The length
    /// check and read must observe the same row. This optional contract has no
    /// fallback to the unbounded getter. The supplied lease must cover the
    /// maximum returned payload before this operation starts.
    async fn read_pending_inbound_bounded(
        &self,
        _key: PendingInboundKey<'_>,
        _max_bytes: usize,
        _lease: PendingInboundLease,
    ) -> Result<Option<PendingInboundRecord>> {
        Err(unsupported_pending_inbound())
    }

    /// Read the unique physical row for a group's non-device sender identity.
    /// Return its actual sender spelling for subsequent CAS. Discover at most
    /// 400 same-chat/id sender keys, each at most 128 bytes, before copying any
    /// payload. Ambiguous aliases, invalid/oversized metadata and oversized
    /// payloads are errors, never absence. Discovery and payload must share a
    /// snapshot, and detached readers retain the supplied mutation-owner lease.
    async fn read_pending_inbound_group_bounded(
        &self,
        _key: PendingInboundKey<'_>,
        _max_bytes: usize,
        _lease: PendingInboundLease,
    ) -> Result<Option<(String, PendingInboundRecord)>> {
        Err(unsupported_pending_inbound())
    }

    /// Replace only the exact revision observed by the owner. Absence is an
    /// explicit expected revision. Backends must compare and write atomically,
    /// and reject oversized existing or replacement payloads before copying. An
    /// already installed identical replacement is an idempotent success only
    /// because each new envelope carries its unique operation identifier.
    /// The owned payload and its lease stay alive through all detached workers.
    ///
    /// The caller must retain exclusive ownership until detached workers and
    /// retries finish, including after cancellation. Revision checks alone do
    /// not prevent an absent-row ABA after a successor creates and deletes it.
    async fn replace_pending_inbound_if(
        &self,
        _key: PendingInboundKey<'_>,
        _expected: PendingInboundRevision,
        _replacement: PendingInboundPayload,
        _max_bytes: usize,
    ) -> Result<PendingInboundMutation> {
        Err(unsupported_pending_inbound())
    }

    /// Whether this backend can insert fresh journal rows in one transaction.
    fn supports_pending_insert_batch(&self) -> bool {
        false
    }

    /// Insert rows in order while their keys are absent. Identical revisions
    /// are idempotent. A conflict leaves that row untouched and commits only the preceding rows.
    async fn insert_pending_batch_if_missing(
        &self,
        _rows: &[(PendingInboundKey<'_>, &PendingInboundPayload)],
        _max_bytes: usize,
    ) -> Result<PendingInboundMutation> {
        Err(unsupported_pending_inbound())
    }

    /// Delete only the exact stored bytes observed by the current owner, in one
    /// atomic operation. Missing expected and stored revisions are a no-op
    /// success; a present expected revision against absence is a conflict.
    /// The same worker-terminal ownership rule as conditional
    /// replacement applies. A conflicting revision must remain untouched.
    async fn delete_pending_inbound_if(
        &self,
        _key: PendingInboundKey<'_>,
        _expected: PendingInboundRevision,
        _max_bytes: usize,
        _lease: PendingInboundLease,
    ) -> Result<PendingInboundMutation> {
        Err(unsupported_pending_inbound())
    }

    /// Conditionally clean a group of pending rows, retaining the mutation lease.
    /// An applied result means every revision matched. A conflict leaves that
    /// row untouched while still deleting the other matching revisions.
    /// Backends without this operation return `None`.
    async fn delete_pending_inbound_batch_if(
        &self,
        _rows: &[(PendingInboundKey<'_>, PendingInboundRevision)],
        _max_bytes: usize,
        _lease: PendingInboundLease,
    ) -> Result<Option<PendingInboundMutation>> {
        Ok(None)
    }

    /// Batched [`store_pending_inbound`](Self::store_pending_inbound): the
    /// offline drain buffers one commit-batch of messages per call, so backends
    /// should override this with a single transaction (the bundled SqliteStore
    /// does). The default iterates the single-row method, preserving behavior
    /// for third-party backends.
    async fn store_pending_inbound_batch(&self, rows: &[PendingInboundRow<'_>]) -> Result<()> {
        for row in rows {
            self.store_pending_inbound(row.chat, row.sender, row.id, row.message)
                .await?;
        }
        Ok(())
    }

    /// Batched [`delete_pending_inbound`](Self::delete_pending_inbound); same
    /// override guidance as [`store_pending_inbound_batch`](Self::store_pending_inbound_batch).
    async fn delete_pending_inbound_batch(&self, keys: &[PendingInboundKey<'_>]) -> Result<()> {
        for key in keys {
            self.delete_pending_inbound(key.chat, key.sender, key.id)
                .await?;
        }
        Ok(())
    }
}

/// One row of a pending-inbound batch write. Fields borrow from the in-flight
/// commit batch so building a batch allocates nothing per row.
#[derive(Debug, Clone, Copy)]
pub struct PendingInboundRow<'a> {
    pub chat: &'a str,
    pub sender: &'a str,
    pub id: &'a str,
    pub message: &'a [u8],
}

/// Key of a buffered pending-inbound row, for batched deletes.
#[derive(Debug, Clone, Copy)]
pub struct PendingInboundKey<'a> {
    pub chat: &'a str,
    pub sender: &'a str,
    pub id: &'a str,
}

/// Revision of the exact stored bytes, including legacy encodings. New raw
/// envelopes must include a distinct operation identifier so successive writes
/// with equal plaintext still have different revisions. No decode or re-encode
/// participates in this identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingInboundRevision(Option<[u8; 32]>);

impl PendingInboundRevision {
    pub const fn missing() -> Self {
        Self(None)
    }

    pub fn for_bytes(bytes: &[u8]) -> Self {
        use sha2::Digest;
        Self(Some(sha2::Sha256::digest(bytes).into()))
    }
}

/// Opaque ownership retained by every detached pending-row worker and result.
/// The caller supplies its identity lock and byte-budget reservation together.
/// Cloning this token must not reacquire the lock or release its reservation.
/// Backends must capture a clone in every retry factory and detached worker.
#[derive(Clone)]
pub struct PendingInboundLease {
    _keepalive: Arc<dyn crate::sync_marker::MaybeSendSync>,
}

impl PendingInboundLease {
    pub fn new(owner: Arc<dyn crate::sync_marker::MaybeSendSync>) -> Self {
        Self { _keepalive: owner }
    }
}

impl std::fmt::Debug for PendingInboundLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingInboundLease")
            .finish_non_exhaustive()
    }
}

/// Immutable replacement bytes and the ownership that accounts for them.
/// The caller reserves before allocating; the lease must also cover bounded
/// prior-row scratch. SQLite's internal copies need separate peak accounting.
#[derive(Debug, Clone)]
pub struct PendingInboundPayload {
    bytes: Bytes,
    revision: PendingInboundRevision,
    // Fields drop in declaration order: bytes must die before their charge.
    lease: PendingInboundLease,
}

impl PendingInboundPayload {
    pub fn new(bytes: Bytes, lease: PendingInboundLease) -> Self {
        let revision = PendingInboundRevision::for_bytes(&bytes);
        Self {
            bytes,
            revision,
            lease,
        }
    }

    /// Revision computed once from the immutable replacement bytes.
    pub const fn revision(&self) -> PendingInboundRevision {
        self.revision
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn lease(&self) -> PendingInboundLease {
        self.lease.clone()
    }
}

/// One bounded pending row, with its revision computed from the original bytes.
/// Keep this wrapper, or a clone of its lease, while decoded data remains live.
#[derive(Debug)]
pub struct PendingInboundRecord {
    bytes: Vec<u8>,
    revision: PendingInboundRevision,
    lease: PendingInboundLease,
}

impl PendingInboundRecord {
    pub fn new(bytes: Vec<u8>, lease: PendingInboundLease) -> Self {
        let revision = PendingInboundRevision::for_bytes(&bytes);
        Self {
            bytes,
            revision,
            lease,
        }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Transfer the owned backing without copying it. Keep the returned lease
    /// through decoding, then release mutation exclusion before a new write.
    pub fn into_bytes(self) -> (Bytes, PendingInboundLease) {
        (Bytes::from(self.bytes), self.lease)
    }

    pub const fn revision(&self) -> PendingInboundRevision {
        self.revision
    }

    pub fn lease(&self) -> PendingInboundLease {
        self.lease.clone()
    }
}

/// Select a unique non-device group sender from bounded physical metadata.
/// `None` marks metadata withheld by a backend's preallocation length check.
#[inline(never)]
pub fn pending_group_sender(
    senders: &mut dyn Iterator<Item = Option<&str>>,
    sender: &str,
) -> Result<Option<String>> {
    let invalid = |message: &str| crate::store::error::StoreError::Validation(message.to_owned());
    if sender.len() > 128 {
        return Err(invalid("group pending sender exceeds bound"));
    }
    let canonical = sender
        .parse::<Jid>()
        .map_err(|_| invalid("invalid group pending sender"))?
        .to_non_ad();
    let mut selected = None;
    for (index, spelling) in senders.enumerate() {
        if index >= 400 {
            return Err(invalid("pending group sender count exceeds bound"));
        }
        let spelling = spelling
            .filter(|value| value.len() <= 128)
            .ok_or_else(|| invalid("pending group sender metadata exceeds bound"))?;
        let physical = spelling
            .parse::<Jid>()
            .map_err(|_| invalid("invalid pending group sender metadata"))?;
        if physical.to_non_ad() == canonical {
            if selected.is_some() {
                return Err(invalid("ambiguous pending group sender aliases"));
            }
            selected = Some(spelling);
        }
    }
    Ok(selected.map(str::to_owned))
}

/// Result of an atomic conditional pending-row mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PendingInboundMutation {
    Applied,
    Conflict,
}

/// Persisted link-preview settings for one account: the
/// disable-link-previews preference, the primary's synced support bits,
/// and their millisecond sync timestamps. Kept outside `Device` so the
/// public device record shape does not grow for preview-only state.
/// `disabled: None` means app-state sync has never established the
/// preference, which is not the same as previews turned on. Timestamps
/// are zero while the matching value is unset.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoredLinkPreviewSettings {
    pub disabled: Option<bool>,
    pub disabled_at_ms: i64,
    /// Bit 0 once any flag list has synced, bit 1 when `link_preview`
    /// was present, bit 2 when `link_preview_hq_thumbnail` was present,
    /// bit 3 once a whole `regular` replay has settled the settings,
    /// bit 4 while such a replay has applied its snapshot but later
    /// pages are still owed.
    pub flags: u8,
    pub flags_at_ms: i64,
}

impl StoredLinkPreviewSettings {
    /// Record the preference at `at_ms`. Returns whether the write
    /// applied: a write older than the stored timestamp is ignored, so
    /// a re-sync replay or a setter racing a newer remote toggle cannot
    /// regress it.
    pub fn record_link_previews_disabled(&mut self, disabled: bool, at_ms: i64) -> bool {
        if self.disabled.is_some() && at_ms < self.disabled_at_ms {
            return false;
        }
        self.disabled = Some(disabled);
        self.disabled_at_ms = at_ms;
        true
    }

    /// The primary's link-preview support from its last synced flag
    /// list: `(link_preview, link_preview_hq_thumbnail)` presence
    /// bits, or `None` when no list has synced yet.
    pub fn primary_link_preview_support(&self) -> Option<(bool, bool)> {
        if self.flags & 0b001 != 0 {
            Some((self.flags & 0b010 != 0, self.flags & 0b100 != 0))
        } else {
            None
        }
    }

    /// Whether the one-time startup backfill for these settings has run.
    pub fn link_preview_bootstrapped(&self) -> bool {
        self.flags & 0b1000 != 0
    }

    pub fn mark_link_preview_bootstrapped(&mut self) -> bool {
        if self.link_preview_bootstrapped() && !self.link_preview_snapshot_pending() {
            return false;
        }
        self.flags = (self.flags & !0b10000) | 0b1000;
        true
    }

    /// Whether a whole `regular` replay applied its snapshot but has
    /// not reached the final page, so a later page can still carry a
    /// newer setting. Settling then only needs an incremental sync to
    /// the head, not another replay.
    pub fn link_preview_snapshot_pending(&self) -> bool {
        self.flags & 0b10000 != 0
    }

    pub fn mark_link_preview_snapshot_pending(&mut self) -> bool {
        if self.link_preview_bootstrapped() || self.link_preview_snapshot_pending() {
            return false;
        }
        self.flags |= 0b10000;
        true
    }

    /// Record primary flag bits (`link_preview`, HQ) at `at_ms`, with
    /// the same older-write guard as the preference. Returns whether
    /// it applied.
    pub fn record_primary_link_preview_flags(
        &mut self,
        link_preview: bool,
        hq_thumbnail: bool,
        at_ms: i64,
    ) -> bool {
        if self.flags & 0b001 != 0 && at_ms < self.flags_at_ms {
            return false;
        }
        self.flags = (self.flags & 0b11000)
            | 0b001
            | if link_preview { 0b010 } else { 0 }
            | if hq_thumbnail { 0b100 } else { 0 };
        self.flags_at_ms = at_ms;
        true
    }
}

/// Device data persistence operations.
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
pub trait DeviceStore: Send + Sync {
    /// Save device data.
    async fn save(&self, device: &crate::store::Device) -> Result<()>;

    /// Atomically initialize an entirely empty namespace with supplied mobile keys.
    /// Backends must reject any existing device or scoped protocol material.
    async fn initialize_mobile_device(&self, _device: &crate::store::Device) -> Result<()> {
        Err(crate::store::error::StoreError::InvalidConfig(
            "atomic mobile initialization is unsupported by this backend".into(),
        ))
    }

    /// Store the status audience and return its committed change.
    ///
    /// The default loads and saves the whole device row. Backends with
    /// field-level writes should override it to compare and update in one step.
    async fn put_status_privacy(
        &self,
        action: Arc<waproto::whatsapp::sync_action_value::StatusPrivacyAction>,
    ) -> Result<Option<crate::types::events::StatusPrivacyChanged>> {
        crate::store::device::status_privacy_serde::validate_write(&action)?;
        let mut device = self.load().await?.ok_or_else(|| {
            crate::store::error::StoreError::InvalidConfig("device is not initialized".into())
        })?;
        if device.status_privacy.as_deref() == Some(action.as_ref()) {
            return Ok(None);
        }
        super::commands::apply_command_to_device(
            &mut device,
            super::commands::DeviceCommand::SetStatusPrivacy(Arc::clone(&action)),
        );
        self.save(&device).await?;
        Ok(Some(
            crate::types::events::StatusPrivacyChanged::builder()
                .action(action)
                .build(),
        ))
    }

    /// Load device data.
    async fn load(&self) -> Result<Option<crate::store::Device>>;

    /// Load the persisted link-preview settings record, when one was
    /// stored. The default reports none stored. That is truthful only
    /// alongside the save default below, which refuses instead of
    /// pretending to persist: a backend on the defaults has never
    /// stored anything, so unknown is the correct state for it until
    /// its first save fails loudly instead of losing the preference
    /// silently.
    async fn load_link_preview_settings(&self) -> Result<Option<StoredLinkPreviewSettings>> {
        Ok(None)
    }

    /// Persist the link-preview settings record durably enough to
    /// survive a restart. The default refuses rather than reporting
    /// success for storage that would be lost, so callers surface the
    /// failure instead of advancing state on a preference that was
    /// never actually stored.
    async fn save_link_preview_settings(
        &self,
        _settings: &StoredLinkPreviewSettings,
    ) -> Result<()> {
        Err(crate::store::error::StoreError::InvalidConfig(
            "link preview settings storage is unsupported by this backend".into(),
        ))
    }

    /// Check if a device exists.
    async fn exists(&self) -> Result<bool>;

    /// Create a new device row and return its generated device_id.
    async fn create(&self) -> Result<i32>;

    /// Create a snapshot of the database state.
    /// The argument `name` can be used to label the snapshot file.
    /// `extra_content` can be used to save a related binary blob (e.g. the message that caused the failure).
    async fn snapshot_db(&self, _name: &str, _extra_content: Option<&[u8]>) -> Result<()> {
        Ok(())
    }

    /// Best-effort process-local memory this backend attributes to the session
    /// (e.g. a SQLite page cache — often the single largest per-session chunk,
    /// living entirely outside the `Client`). Defaults to an all-`None`
    /// [`StorageResourceReport`](crate::stats::StorageResourceReport) ("not reported"); backends that can introspect
    /// their memory override it, and remote/store-backed backends report
    /// `memory_bytes: Some(0)` (their data isn't process memory).
    ///
    /// This is a defaulted method on `DeviceStore` — an already-implemented,
    /// non-blanket sub-trait of `Backend` — rather than an inherent method
    /// (which wouldn't compose through the `Arc<dyn Backend>` the client holds)
    /// or a new `Backend` supertrait (which would force *every* backend,
    /// including external ones, to add an impl). The default keeps it fully
    /// non-breaking, exactly like [`Self::snapshot_db`].
    async fn resource_report(&self) -> crate::stats::StorageResourceReport {
        crate::stats::StorageResourceReport::default()
    }

    /// Periodic engine upkeep the client calls on a coarse timer (roughly
    /// hourly) while connected — statistics refresh, log truncation, whatever a
    /// backend needs to stay in shape across a session measured in weeks rather
    /// than minutes.
    ///
    /// Defaulted to a no-op and placed on `DeviceStore` for the same reason as
    /// [`Self::resource_report`]: a default on an already-implemented sub-trait
    /// composes through `Arc<dyn Backend>` without forcing every external
    /// backend to add an impl. It must be cheap enough to run on a live
    /// connection and safe to call when nothing has changed; anything that takes
    /// an exclusive lock on the whole database (SQLite's `VACUUM`) belongs in an
    /// explicit embedder call, not here.
    async fn maintenance(&self) -> Result<()> {
        Ok(())
    }
}

/// Per-outbound-message secret storage for addon-style decryption.
///
/// Persists the 32-byte `MessageContextInfo.messageSecret` we send out so that
/// later inbound replies (poll votes, reactions, msmsg bot responses, edits)
/// referencing the original message ID can be decrypted. Mirrors WA Web's
/// `WAWebMsmsgMsgSecretCache` + the `messageSecret` field on the DB message row.
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
pub trait MsgSecretStore: Send + Sync {
    /// Persist the protocol-sized `secret` under the composite key with NO
    /// expiry (`expires_at = 0`). Convenience wrapper over [`put_msg_secrets`].
    /// `chat`, `sender`, and `msg_id` are JID strings / message ID strings;
    /// callers should pass non-AD (no-device) form for the JIDs so lookups
    /// match regardless of which device echo'd the stanza back.
    ///
    /// Real call sites that compute a retention deadline build
    /// [`MsgSecretEntry`] directly and call [`put_msg_secrets`].
    ///
    /// [`put_msg_secrets`]: MsgSecretStore::put_msg_secrets
    async fn put_msg_secret(
        &self,
        chat: &str,
        sender: &str,
        msg_id: &str,
        secret: &MessageSecret,
    ) -> Result<()> {
        self.put_msg_secrets(vec![MsgSecretEntry {
            chat: Arc::from(chat),
            sender: Arc::from(sender),
            msg_id: Arc::from(msg_id),
            secret: *secret,
            expires_at: 0,
            message_ts: 0,
        }])
        .await?;
        Ok(())
    }

    /// Batched upsert carrying a per-row `expires_at` deadline. On key conflict
    /// implementations merge deterministically via [`merge_msg_secret_expiry`]
    /// (later deadline wins, `0` = "never" = infinity) so a redelivery or edit
    /// re-persist never shortens a window, and via [`merge_msg_secret_message_ts`]
    /// (the later non-zero parent time wins; a `0` never clobbers a known one).
    async fn put_msg_secrets(&self, entries: Vec<MsgSecretEntry>) -> Result<usize>;

    /// Read a validated secret and all available parent timestamp metadata.
    ///
    /// Required deliberately: an adapter migration must choose whether its
    /// timestamp is known, rather than inheriting a default that silently loses
    /// it. Backends without timestamps explicitly return `message_ts: None`.
    /// Malformed persisted bytes must return `StoreError::InvalidMessageSecret`.
    async fn get_stored_msg_secret(
        &self,
        chat: &str,
        sender: &str,
        msg_id: &str,
    ) -> Result<Option<StoredMessageSecret>>;

    /// Secret-only projection. Prefer [`Self::get_stored_msg_secret`] when
    /// the parent time matters.
    async fn get_msg_secret(
        &self,
        chat: &str,
        sender: &str,
        msg_id: &str,
    ) -> Result<Option<MessageSecret>> {
        Ok(self
            .get_stored_msg_secret(chat, sender, msg_id)
            .await?
            .map(|stored| stored.secret))
    }

    /// Delete rows whose non-zero `expires_at` is at or before
    /// `cutoff_timestamp` (absolute unix seconds; callers pass "now"). Rows
    /// with `expires_at = 0` (never) are kept. Returns the number removed so
    /// the keepalive cleanup can log/throttle.
    async fn delete_expired_msg_secrets(&self, cutoff_timestamp: i64) -> Result<u32>;

    /// Whether this backend persists active WASA root pointers.
    /// Backends that do not override the WASA active-root methods return
    /// `false` so unrelated AppState syncs are not blocked while direct calls
    /// to the WASA methods still fail closed.
    fn supports_wasa_active_root(&self) -> bool {
        false
    }

    /// Hydrate the persisted WASA root state together with the validated active
    /// `MessageSecret` (if an active root is selected) for a `@bot` JID.
    async fn get_wasa_active_root_with_secret(
        &self,
        _bot_jid: &str,
    ) -> Result<Option<WasaHydratedRoot>> {
        Err(unsupported_wasa_active_root())
    }

    /// Atomically apply a WASA root state transition (AppState sync or live
    /// distribution), upserting listed secrets, retiring removed historical
    /// WASA roots, and updating the persisted selection/ordering state.
    async fn apply_wasa_root_update(
        &self,
        _bot_jid: &str,
        _update: &WasaRootUpdate,
        _now: i64,
    ) -> Result<WasaApplyResult> {
        Err(unsupported_wasa_active_root())
    }
}

/// Merge two `expires_at` deadlines on key conflict: `0` ("never") wins,
/// otherwise the later (larger) deadline is kept so windows never shrink.
pub fn merge_msg_secret_expiry(existing: i64, incoming: i64) -> i64 {
    if existing == 0 || incoming == 0 {
        0
    } else {
        existing.max(incoming)
    }
}

/// Merge two parent `message_ts` values on key conflict: the later (larger)
/// non-zero value wins, so a `0` ("unknown") never clobbers a known parent
/// time. `max` already yields this because every real timestamp is `> 0`.
pub fn merge_msg_secret_message_ts(existing: i64, incoming: i64) -> i64 {
    existing.max(incoming)
}

/// Currently selected active WASA root and the `msg_secrets` sender key it was
/// stored under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasaSelectedRoot {
    pub root_id: String,
    pub sender_jid: String,
}

/// Persisted WASA root selection and ordering state per `(device_id, bot_jid)`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WasaRootState {
    pub active: Option<WasaSelectedRoot>,
    /// Authoritative AppState epoch, if any AppState sync has been applied.
    pub epoch: Option<i64>,
    /// Server timestamp (unix seconds) of the newest accepted live
    /// `RootSecretDistributeMessage`, kept separate from AppState epoch.
    pub live_ts: Option<i64>,
    pub history: WasaRootHistory,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WasaRootHistory {
    /// Root IDs and the sender keys of their retained secret rows.
    pub known: BTreeMap<String, String>,
    /// Omitted root IDs remain revoked even after the secret is pruned.
    pub retired: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_app_state: Option<WasaAppStateRevision>,
}

/// The verified AppState collection version and the progress for one bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct WasaAppStateRevision {
    version: u64,
    progress: WasaAppStateProgress,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum WasaAppStateProgress {
    Mutation(u64),
    Complete,
}

impl WasaAppStateRevision {
    pub fn mutation(version: u64, index: u64) -> Self {
        Self {
            version,
            progress: WasaAppStateProgress::Mutation(index),
        }
    }

    pub fn complete(version: u64) -> Self {
        Self {
            version,
            progress: WasaAppStateProgress::Complete,
        }
    }
}

/// One validated entry from an AppState `WASARootSecretAction`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasaAppStateRootEntry {
    pub id: String,
    pub secret: MessageSecret,
    pub epoch: i64,
    pub is_active: bool,
}

/// Input to [`WasaRootState::apply_transition`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WasaRootUpdate {
    AppState {
        revision: WasaAppStateRevision,
        sender_jid: String,
        entries: Vec<WasaAppStateRootEntry>,
    },
    Live {
        root_id: String,
        sender_jid: String,
        secret: MessageSecret,
        live_ts: i64,
    },
}

/// Pure result of [`WasaRootState::apply_transition`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasaTransitionOutcome {
    pub accepted: bool,
    pub new_state: Option<WasaRootState>,
    pub upsert_secrets: Vec<(String, String, MessageSecret)>,
    pub retire_secrets: Vec<(String, String)>,
    pub active_secret: Option<MessageSecret>,
}

/// Hydrated WASA root state together with the validated active secret (if any).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasaHydratedRoot {
    pub state: WasaRootState,
    pub active_secret: Option<MessageSecret>,
}

/// Result of [`MsgSecretStore::apply_wasa_root_update`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasaApplyResult {
    pub accepted: bool,
    pub hydrated: WasaHydratedRoot,
}

impl WasaRootState {
    fn rejected() -> WasaTransitionOutcome {
        WasaTransitionOutcome {
            accepted: false,
            new_state: None,
            upsert_secrets: Vec::new(),
            retire_secrets: Vec::new(),
            active_secret: None,
        }
    }

    /// Single shared transition for AppState sync and live `RootSecretDistributeMessage`.
    ///
    /// - AppState selects only explicit `is_active` (`Status::ACTIVE`) entries,
    ///   rejects empty IDs, chooses the first entry on equal epoch (`>`),
    ///   retains inactive entries still listed, and retires IDs omitted from
    ///   the previous authoritative list.
    /// - Removing active selection retains ordering state and retired IDs.
    /// - AppState `epoch` and live `live_ts` are ordered independently.
    pub fn apply_transition(
        existing: Option<&Self>,
        update: &WasaRootUpdate,
    ) -> WasaTransitionOutcome {
        match update {
            WasaRootUpdate::AppState {
                revision,
                sender_jid,
                entries,
            } => {
                let action_max_epoch = entries
                    .iter()
                    .filter(|e| !e.id.is_empty())
                    .map(|e| e.epoch)
                    .max();
                let replayed = existing
                    .and_then(|state| state.history.last_app_state)
                    .is_some_and(|applied| *revision <= applied);
                let stale_epoch = existing
                    .and_then(|s| s.epoch)
                    .zip(action_max_epoch)
                    .is_some_and(|(current, incoming)| incoming < current);
                if replayed || stale_epoch {
                    return Self::rejected();
                }

                let mut selected: Option<(&str, i64, &MessageSecret)> = None;
                let mut upsert_secrets = Vec::with_capacity(entries.len());
                let mut history = WasaRootHistory {
                    known: BTreeMap::new(),
                    retired: existing.map_or_else(BTreeSet::new, |cur| cur.history.retired.clone()),
                    last_app_state: Some(*revision),
                };

                for entry in entries {
                    if entry.id.is_empty() || history.known.contains_key(&entry.id) {
                        continue;
                    }
                    history.known.insert(entry.id.clone(), sender_jid.clone());
                    history.retired.remove(&entry.id);
                    upsert_secrets.push((sender_jid.clone(), entry.id.clone(), entry.secret));
                    if entry.is_active
                        && selected
                            .as_ref()
                            .is_none_or(|(_, best_epoch, _)| entry.epoch > *best_epoch)
                    {
                        selected = Some((&entry.id, entry.epoch, &entry.secret));
                    }
                }

                let mut retire_secrets = Vec::new();
                if let Some(cur) = existing {
                    for (id, sender) in &cur.history.known {
                        match history.known.get(id) {
                            None => {
                                history.retired.insert(id.clone());
                                retire_secrets.push((sender.clone(), id.clone()));
                            }
                            Some(current_sender) if current_sender != sender => {
                                retire_secrets.push((sender.clone(), id.clone()));
                            }
                            Some(_) => {}
                        }
                    }
                }

                let next_epoch = match (existing.and_then(|s| s.epoch), action_max_epoch) {
                    (Some(cur), Some(new)) => Some(cur.max(new)),
                    (None, Some(new)) => Some(new),
                    (cur, None) => cur,
                };

                let (active, active_secret) = match selected {
                    Some((id, _, secret)) => (
                        Some(WasaSelectedRoot {
                            root_id: id.to_owned(),
                            sender_jid: sender_jid.clone(),
                        }),
                        Some(*secret),
                    ),
                    None => (None, None),
                };

                let new_state = Self {
                    active,
                    epoch: next_epoch,
                    live_ts: existing.and_then(|s| s.live_ts),
                    history,
                };

                WasaTransitionOutcome {
                    accepted: true,
                    new_state: Some(new_state),
                    upsert_secrets,
                    retire_secrets,
                    active_secret,
                }
            }
            WasaRootUpdate::Live {
                root_id,
                sender_jid,
                secret,
                live_ts,
            } => {
                if root_id.is_empty() {
                    return Self::rejected();
                }
                if let Some(cur) = existing {
                    if cur.live_ts.is_some_and(|cur_ts| *live_ts <= cur_ts) {
                        return Self::rejected();
                    }
                    if cur.history.retired.contains(root_id)
                        || (cur.history.known.contains_key(root_id)
                            && cur.active.as_ref().is_none_or(|a| a.root_id != *root_id))
                    {
                        return Self::rejected();
                    }
                }

                let mut history =
                    existing.map_or_else(WasaRootHistory::default, |s| s.history.clone());
                let retire_secrets = history
                    .known
                    .insert(root_id.clone(), sender_jid.clone())
                    .filter(|previous_sender| previous_sender != sender_jid)
                    .map_or_else(Vec::new, |sender| vec![(sender, root_id.clone())]);
                let new_state = Self {
                    active: Some(WasaSelectedRoot {
                        root_id: root_id.clone(),
                        sender_jid: sender_jid.clone(),
                    }),
                    epoch: existing.and_then(|s| s.epoch),
                    live_ts: Some(*live_ts),
                    history,
                };

                WasaTransitionOutcome {
                    accepted: true,
                    new_state: Some(new_state),
                    upsert_secrets: vec![(sender_jid.clone(), root_id.clone(), *secret)],
                    retire_secrets,
                    active_secret: Some(*secret),
                }
            }
        }
    }
}

/// Error returned by the default WASA active-root methods so a backend that
/// does not override them fails closed instead of silently losing roots.
fn unsupported_wasa_active_root() -> crate::store::error::StoreError {
    crate::store::error::StoreError::Validation(
        "backend does not support persisting active WASA root secrets".to_string(),
    )
}

/// Combined storage backend trait.
///
/// Any type implementing all domain traits automatically implements `Backend`.
pub trait Backend:
    SignalStore + AppSyncStore + ProtocolStore + MsgSecretStore + DeviceStore + Send + Sync
{
}

impl dyn Backend + '_ {
    #[inline]
    pub fn instance_clock(&self) -> Option<&Arc<dyn crate::time::Clock>> {
        #[cfg(feature = "instance-clock")]
        return self.clock();
        #[cfg(not(feature = "instance-clock"))]
        None
    }
}

impl<T> Backend for T where
    T: SignalStore + AppSyncStore + ProtocolStore + MsgSecretStore + DeviceStore + Send + Sync
{
}

#[cfg(test)]
mod pending_group_metadata_tests {
    use super::*;

    #[test]
    fn pending_bounded_group_metadata_rejects_ambiguity_and_limits() {
        assert_eq!(
            pending_group_sender(
                &mut [Some("200:75@lid"), Some("200:75@s.whatsapp.net")].into_iter(),
                "200@lid"
            )
            .unwrap(),
            Some("200:75@lid".into())
        );
        assert!(
            pending_group_sender(
                &mut [Some("200@lid"), Some("200:75@lid")].into_iter(),
                "200@lid"
            )
            .is_err()
        );
        assert!(pending_group_sender(&mut [None].into_iter(), "200@lid").is_err());
        let huge = format!("{}:75@lid", "2".repeat(129));
        assert!(pending_group_sender(&mut [Some(huge.as_str())].into_iter(), "200@lid").is_err());
        assert!(
            pending_group_sender(&mut std::iter::repeat_n(Some("300@lid"), 401), "200@lid")
                .is_err()
        );
        assert!(
            pending_group_sender(&mut std::iter::repeat_n(Some("300@lid"), 400), "200@lid")
                .unwrap()
                .is_none()
        );
    }
}

#[cfg(test)]
mod wasa_replay_regression {
    use super::*;

    #[test]
    fn replayed_app_state_does_not_replace_newer_live_root() {
        let app = WasaRootUpdate::AppState {
            revision: WasaAppStateRevision::complete(1),
            sender_jid: "100000010@lid".into(),
            entries: vec![WasaAppStateRootEntry {
                id: "root-a".into(),
                secret: MessageSecret::from_bytes([1; 32]),
                epoch: 1,
                is_active: true,
            }],
        };
        let state = WasaRootState::apply_transition(None, &app)
            .new_state
            .unwrap();
        let live = WasaRootUpdate::Live {
            root_id: "root-b".into(),
            sender_jid: "100000010@lid".into(),
            secret: MessageSecret::from_bytes([2; 32]),
            live_ts: 100,
        };
        let state = WasaRootState::apply_transition(Some(&state), &live)
            .new_state
            .unwrap();
        let replay = WasaRootState::apply_transition(Some(&state), &app);
        assert!(!replay.accepted);
    }

    #[test]
    fn completed_app_state_version_rejects_patch_and_snapshot_replays() {
        let update = |revision, id: &str| WasaRootUpdate::AppState {
            revision,
            sender_jid: "100000010@lid".into(),
            entries: vec![WasaAppStateRootEntry {
                id: id.into(),
                secret: MessageSecret::from_bytes([1; 32]),
                epoch: 1,
                is_active: true,
            }],
        };
        let apply = |state: Option<&WasaRootState>, update| {
            WasaRootState::apply_transition(state, &update)
                .new_state
                .unwrap()
        };
        let first = update(WasaAppStateRevision::mutation(5, 0), "first");
        let complete = update(WasaAppStateRevision::complete(5), "final");
        let state = apply(None, first.clone());
        assert!(!WasaRootState::apply_transition(Some(&state), &first).accepted);
        let state = apply(Some(&state), complete.clone());
        let state = apply(
            Some(&state),
            WasaRootUpdate::Live {
                root_id: "live".into(),
                sender_jid: "100000010@lid".into(),
                secret: MessageSecret::from_bytes([2; 32]),
                live_ts: 100,
            },
        );
        assert!(!WasaRootState::apply_transition(Some(&state), &first).accepted);
        assert!(!WasaRootState::apply_transition(Some(&state), &complete).accepted);
        let later = apply(
            Some(&state),
            update(WasaAppStateRevision::complete(6), "later"),
        );
        assert_eq!(later.active.unwrap().root_id, "later");
    }

    #[test]
    fn revoked_live_root_cannot_be_reactivated_by_later_delivery() {
        let live = |ts| WasaRootUpdate::Live {
            root_id: "old-live".into(),
            sender_jid: "100000010@lid".into(),
            secret: MessageSecret::from_bytes([1; 32]),
            live_ts: ts,
        };
        let state = WasaRootState::apply_transition(None, &live(100))
            .new_state
            .unwrap();
        let revoked = WasaRootState::apply_transition(
            Some(&state),
            &WasaRootUpdate::AppState {
                revision: WasaAppStateRevision::complete(1),
                sender_jid: "100000010@lid".into(),
                entries: vec![],
            },
        )
        .new_state
        .unwrap();
        assert!(!WasaRootState::apply_transition(Some(&revoked), &live(200)).accepted);
    }
}
