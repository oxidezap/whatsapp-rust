use crate::AppStateError;
use crate::hash::{
    content_mac_with, generate_content_mac, validate_index_mac, validate_index_mac_with,
};
use crate::keys::ExpandedAppStateKeys;
use crate::processor::{AppStateIndexMac, AppStateValueMac};
use hmac::{Hmac, KeyInit as _};
use sha2::{Sha256, Sha512};
use std::sync::Arc;
use subtle::ConstantTimeEq;
use wacore_libsignal::crypto::{PreparedAes256CbcDecryptor, aes_256_cbc_decrypt_into};
use waproto::whatsapp as wa;

/// Whether record MACs are validated while decoding/processing app-state
/// patches and snapshots. The disabled form exists for paths that already
/// proved the bytes another way; naming it keeps a bare `false` from
/// silently skipping integrity checks at a call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacValidation {
    Enabled,
    Disabled,
}

impl MacValidation {
    #[inline]
    pub fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }
}

/// A decoded mutation from an app state record.
#[derive(Debug, Clone)]
pub struct Mutation {
    /// The decoded action value.
    pub action_value: Option<wa::SyncActionValue>,
    /// The parsed index components (JSON array of strings).
    pub index: Vec<String>,
    /// The operation type (Set or Remove).
    pub operation: wa::syncd_mutation::SyncdOperation,
}

/// Index/value MACs extracted from a record, returned alongside the decoded
/// [`Mutation`]. Kept out of `Mutation` so the MACs live only in the persisted
/// MAC list rather than being duplicated on every returned mutation.
/// The value blob's trailing MAC, fixed-size because decode already
/// guarantees the length. Distinct from the stored [`AppStateValueMac`],
/// whose persisted form is variable-length; converting allocates only when
/// a caller actually persists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct AppStateRecordValueMac([u8; 32]);

impl AppStateRecordValueMac {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub const fn into_bytes(self) -> [u8; 32] {
        self.0
    }

    pub fn is_empty(&self) -> bool {
        false
    }
}

impl AsRef<[u8]> for AppStateRecordValueMac {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl From<AppStateRecordValueMac> for AppStateValueMac {
    fn from(mac: AppStateRecordValueMac) -> Self {
        Self::from_vec(mac.0.to_vec())
    }
}

#[derive(Debug, Clone)]
pub struct RecordMacs {
    pub index_mac: AppStateIndexMac,
    pub value_mac: AppStateRecordValueMac,
}

#[derive(Clone, Copy)]
pub(crate) struct RecordParts<'a> {
    pub(crate) index_mac: Option<&'a [u8]>,
    pub(crate) value_blob: Option<&'a [u8]>,
    pub(crate) key_id: Option<&'a [u8]>,
}

impl<'a> From<&'a wa::SyncdRecord> for RecordParts<'a> {
    fn from(record: &'a wa::SyncdRecord) -> Self {
        Self {
            index_mac: record.index.blob.as_deref(),
            value_blob: record.value.blob.as_deref(),
            key_id: record.key_id.id.as_deref(),
        }
    }
}

impl<'a> From<&wa::SyncdRecordView<'a>> for RecordParts<'a> {
    fn from(record: &wa::SyncdRecordView<'a>) -> Self {
        Self {
            index_mac: record.index.blob,
            value_blob: record.value.blob,
            key_id: record.key_id.id,
        }
    }
}

/// Decode a single encrypted record into a mutation.
///
/// This is a pure, synchronous function that takes the expanded keys directly,
/// avoiding any async key lookup.
///
/// # Arguments
/// * `operation` - The operation type (Set or Remove)
/// * `record` - The encrypted SyncdRecord to decode
/// * `keys` - The pre-expanded app state keys for decryption
/// * `key_id` - The key ID used for MAC validation
/// * `mac_validation` - Whether to validate MACs during decoding
///
/// # Returns
/// The decoded `Mutation` together with its index/value MACs, or an error if
/// decoding/validation fails.
pub fn decode_record(
    operation: wa::syncd_mutation::SyncdOperation,
    record: &wa::SyncdRecord,
    keys: &ExpandedAppStateKeys,
    key_id: &[u8],
    mac_validation: MacValidation,
) -> Result<(Mutation, RecordMacs), AppStateError> {
    decode_record_into(
        operation,
        record.into(),
        keys,
        key_id,
        mac_validation,
        &mut Vec::new(),
        None,
    )
}

#[derive(Default)]
pub(crate) struct BatchRecordDecoder {
    plaintext: Vec<u8>,
    prepared: Option<PreparedRecordCrypto>,
}

struct PreparedRecordCrypto {
    keys: Arc<ExpandedAppStateKeys>,
    cipher: PreparedAes256CbcDecryptor,
    macs: Option<PreparedRecordMacs>,
}

struct PreparedRecordMacs {
    content: Hmac<Sha512>,
    index: Hmac<Sha256>,
}

impl BatchRecordDecoder {
    pub(crate) fn decode(
        &mut self,
        operation: wa::syncd_mutation::SyncdOperation,
        record: &wa::SyncdRecord,
        keys: &Arc<ExpandedAppStateKeys>,
        key_id: &[u8],
        mac_validation: MacValidation,
    ) -> Result<(Mutation, RecordMacs), AppStateError> {
        self.decode_parts(operation, record.into(), keys, key_id, mac_validation)
    }

    pub(crate) fn decode_parts(
        &mut self,
        operation: wa::syncd_mutation::SyncdOperation,
        record: RecordParts<'_>,
        keys: &Arc<ExpandedAppStateKeys>,
        key_id: &[u8],
        mac_validation: MacValidation,
    ) -> Result<(Mutation, RecordMacs), AppStateError> {
        if self.prepared.as_ref().is_none_or(|prepared| {
            !Arc::ptr_eq(&prepared.keys, keys)
                || (mac_validation.is_enabled() && prepared.macs.is_none())
        }) {
            self.prepared = Some(PreparedRecordCrypto {
                keys: Arc::clone(keys),
                cipher: PreparedAes256CbcDecryptor::new(keys.value_encryption.as_bytes()),
                macs: mac_validation.is_enabled().then(|| PreparedRecordMacs {
                    content: Hmac::new_from_slice(keys.value_mac.as_bytes())
                        .expect("valid HMAC key"),
                    index: Hmac::new_from_slice(keys.index.as_bytes()).expect("valid HMAC key"),
                }),
            });
        }
        decode_record_into(
            operation,
            record,
            keys,
            key_id,
            mac_validation,
            &mut self.plaintext,
            self.prepared.as_ref(),
        )
    }
}

fn decode_record_into(
    operation: wa::syncd_mutation::SyncdOperation,
    record: RecordParts<'_>,
    keys: &ExpandedAppStateKeys,
    key_id: &[u8],
    mac_validation: MacValidation,
    plaintext: &mut Vec<u8>,
    prepared: Option<&PreparedRecordCrypto>,
) -> Result<(Mutation, RecordMacs), AppStateError> {
    let value_blob = record.value_blob.ok_or(AppStateError::MissingValueBlob)?;

    if value_blob.len() < 16 + 32 {
        return Err(AppStateError::ValueBlobTooShort);
    }

    let (iv, rest) = value_blob.split_at(16);
    let (ciphertext, value_mac) = rest.split_at(rest.len() - 32);

    if mac_validation.is_enabled() {
        let data = &value_blob[..value_blob.len() - 32];
        let expected = match prepared.and_then(|prepared| prepared.macs.as_ref()) {
            Some(macs) => content_mac_with(operation, data, key_id, macs.content.clone()),
            None => generate_content_mac(operation, data, key_id, keys.value_mac.as_bytes()),
        };
        if !bool::from(expected.as_slice().ct_eq(value_mac)) {
            return Err(AppStateError::MismatchingContentMAC);
        }
    }

    plaintext.clear();
    plaintext.reserve_exact(ciphertext.len());
    match prepared {
        Some(prepared) => prepared.cipher.decrypt_into(ciphertext, iv, plaintext),
        None => {
            aes_256_cbc_decrypt_into(ciphertext, keys.value_encryption.as_bytes(), iv, plaintext)
        }
    }
    .map_err(|_| AppStateError::DecryptionFailed)?;

    // Owned decode (not a view): the `value` sub-message is needed owned, so a
    // view would parse it once into a view and copy it again into the owned
    // form — two passes over the largest field. Owned decode does it in one.
    // Via waproto::codec so this crate doesn't instantiate the decode tree.
    let action = waproto::codec::sync_action_data_decode(plaintext.as_slice())
        .map_err(|_| AppStateError::DecodeFailed)?;

    // WA Web (syncdDecryptMutation) computes the index MAC unconditionally over the
    // decoded index (empty buffer when the field is absent) and rejects on mismatch,
    // so an absent index must still match the stored MAC rather than bypass the check.
    if mac_validation.is_enabled() {
        let stored = record.index_mac.ok_or(AppStateError::MissingIndexMAC)?;
        let index = action.index.as_deref().unwrap_or(&[]);
        match prepared.and_then(|prepared| prepared.macs.as_ref()) {
            Some(macs) => validate_index_mac_with(index, stored, macs.index.clone())?,
            None => validate_index_mac(index, stored, keys.index.as_bytes())?,
        }
    }

    let mut index_list: Vec<String> = Vec::new();
    if let Some(idx_bytes) = action.index.as_deref()
        && let Ok(parsed) = serde_json::from_slice::<Vec<String>>(idx_bytes)
    {
        index_list = parsed;
    }

    // A record without an index MAC is malformed; never persist an empty MAC
    // (previously unwrap_or_default() let this through when mac validation disabled).
    let index_mac = AppStateIndexMac::from_vec(
        record
            .index_mac
            .ok_or(AppStateError::MissingIndexMAC)?
            .to_vec(),
    );
    Ok((
        Mutation {
            action_value: action.value.into_option(),
            index: index_list,
            operation,
        },
        RecordMacs {
            index_mac,
            value_mac: AppStateRecordValueMac::from_bytes(
                value_mac
                    .try_into()
                    .expect("split_at leaves exactly the trailing 32 bytes"),
            ),
        },
    ))
}

/// Extract all unique key IDs from a patch list that need to be fetched.
///
/// This is a pure function that collects key IDs from snapshots and patches
/// without checking against storage.
pub fn collect_key_ids_from_patch_list(
    snapshot: Option<&wa::SyncdSnapshot>,
    patches: &[wa::SyncdPatch],
) -> Vec<Vec<u8>> {
    collect_key_id_refs_from_patch_list(snapshot, patches)
        .into_iter()
        .map(<[u8]>::to_vec)
        .collect()
}

/// Borrowing variant for callers that only need to look up keys immediately.
pub fn collect_key_id_refs_from_patch_list<'a>(
    snapshot: Option<&'a wa::SyncdSnapshot>,
    patches: &'a [wa::SyncdPatch],
) -> Vec<&'a [u8]> {
    let mut key_ids = Vec::new();

    if let Some(snapshot) = snapshot {
        push_unique(&mut key_ids, snapshot.key_id.id.as_deref());
        for rec in &snapshot.records {
            push_unique(&mut key_ids, rec.key_id.id.as_deref());
        }
    }
    append_patch_key_ids(&mut key_ids, patches);
    key_ids
}

pub(crate) fn collect_key_id_refs<'a>(
    snapshot: Option<&'a crate::patch_decode::PatchSnapshot>,
    patches: &'a [wa::SyncdPatch],
) -> Vec<&'a [u8]> {
    use crate::patch_decode::PatchSnapshot;
    match snapshot {
        Some(PatchSnapshot::Owned(snapshot)) => {
            collect_key_id_refs_from_patch_list(Some(snapshot), patches)
        }
        Some(PatchSnapshot::Downloaded(snapshot)) => {
            let mut key_ids = Vec::new();
            push_unique(&mut key_ids, snapshot.key_id().id);
            for record in snapshot.records() {
                push_unique(&mut key_ids, record.key_id.id);
            }
            append_patch_key_ids(&mut key_ids, patches);
            key_ids
        }
        None => collect_key_id_refs_from_patch_list(None, patches),
    }
}

fn append_patch_key_ids<'a>(key_ids: &mut Vec<&'a [u8]>, patches: &'a [wa::SyncdPatch]) {
    for patch in patches {
        push_unique(key_ids, patch.key_id.id.as_deref());
        for mutation in &patch.mutations {
            if mutation.record.is_set() {
                push_unique(key_ids, mutation.record.key_id.id.as_deref());
            }
        }
    }
}

fn push_unique<'a>(key_ids: &mut Vec<&'a [u8]>, key_id: Option<&'a [u8]>) {
    if let Some(key) = key_id
        && !key_ids.contains(&key)
    {
        key_ids.push(key);
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use crate::hash::{generate_content_mac, generate_index_mac};
    use crate::keys::expand_app_state_keys;
    use wacore_libsignal::crypto::aes_256_cbc_encrypt_into;
    use waproto::protobuf::Message;

    fn create_test_record(
        op: wa::syncd_mutation::SyncdOperation,
        keys: &ExpandedAppStateKeys,
        key_id: &[u8],
        action_data: &wa::SyncActionData,
    ) -> wa::SyncdRecord {
        let plaintext = action_data.encode_to_vec();
        let iv = vec![0u8; 16];
        let mut ciphertext = Vec::new();
        aes_256_cbc_encrypt_into(
            &plaintext,
            keys.value_encryption.as_bytes(),
            &iv,
            &mut ciphertext,
        )
        .expect("test encryption should succeed");

        let mut value_with_iv = iv;
        value_with_iv.extend_from_slice(&ciphertext);
        let value_mac = generate_content_mac(op, &value_with_iv, key_id, keys.value_mac.as_bytes());
        let mut value_blob = value_with_iv;
        value_blob.extend_from_slice(&value_mac);

        let index_bytes = action_data.index.as_deref().unwrap_or(&[]);
        {
            let mut proto = wa::SyncdRecord::default();
            proto.index = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdIndex::default();
                proto.blob = Some(generate_index_mac(index_bytes, keys.index.as_bytes()));
                proto
            });
            proto.value = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdValue::default();
                proto.blob = Some(value_blob);
                proto
            });
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.to_vec());
                proto
            });
            proto
        }
    }

    #[test]
    fn batch_decoder_uses_each_records_key() {
        let first = Arc::new(expand_app_state_keys(&[7; 32]));
        let second = Arc::new(expand_app_state_keys(&[8; 32]));
        let key_id = b"same-key-id";
        let op = wa::syncd_mutation::SyncdOperation::SET;
        let action = wa::SyncActionData::default();
        let first_record = create_test_record(op, &first, key_id, &action);
        let second_record = create_test_record(op, &second, key_id, &action);
        let mut decoder = BatchRecordDecoder::default();

        for (record, keys) in [
            (&first_record, &first),
            (&second_record, &second),
            (&first_record, &first),
        ] {
            let (_, expected) =
                decode_record(op, record, keys, key_id, MacValidation::Enabled).unwrap();
            let (_, actual) = decoder
                .decode(op, record, keys, key_id, MacValidation::Enabled)
                .unwrap();
            assert_eq!(actual.index_mac, expected.index_mac);
            assert_eq!(actual.value_mac, expected.value_mac);
        }
        assert!(matches!(
            decoder.decode(op, &first_record, &second, key_id, MacValidation::Enabled),
            Err(AppStateError::MismatchingContentMAC)
        ));
    }

    #[test]
    fn batch_decoder_reuses_key_for_distinct_records_and_rejects_bad_index_mac() {
        let keys = Arc::new(expand_app_state_keys(&[7; 32]));
        let key_id = b"shared-key";
        let op = wa::syncd_mutation::SyncdOperation::SET;
        let mut decoder = BatchRecordDecoder::default();

        for (component, timestamp) in [("first", 1), ("second", 2)] {
            let mut action = wa::SyncActionData::default();
            action.index = Some(serde_json::to_vec(&[component]).unwrap());
            let mut value = wa::SyncActionValue::default();
            value.timestamp = Some(timestamp);
            action.value = value.into();
            let record = create_test_record(op, &keys, key_id, &action);
            let (expected, expected_macs) =
                decode_record(op, &record, &keys, key_id, MacValidation::Enabled).unwrap();
            let (actual, actual_macs) = decoder
                .decode(op, &record, &keys, key_id, MacValidation::Enabled)
                .unwrap();
            assert_eq!(actual.index, [component]);
            assert_eq!(actual.index, expected.index);
            assert_eq!(actual.action_value, expected.action_value);
            assert_eq!(actual_macs.index_mac, expected_macs.index_mac);
            assert_eq!(actual_macs.value_mac, expected_macs.value_mac);

            if component == "second" {
                let mut tampered = record;
                let mut index = wa::SyncdIndex::default();
                let mut mac = actual_macs.index_mac.into_vec();
                mac[0] ^= 1;
                index.blob = Some(mac);
                tampered.index = index.into();
                assert!(matches!(
                    decoder.decode(op, &tampered, &keys, key_id, MacValidation::Enabled),
                    Err(AppStateError::MismatchingIndexMAC)
                ));
            }
        }
    }

    #[test]
    fn reused_plaintext_decodes_long_then_short_record() {
        let keys = expand_app_state_keys(&[7; 32]);
        let key_id = b"test-key";
        let op = wa::syncd_mutation::SyncdOperation::SET;
        let mut plaintext = Vec::new();

        for component in ["contact".repeat(64), "star".to_owned()] {
            let mut action = wa::SyncActionData::default();
            action.index = Some(serde_json::to_vec(&[&component]).unwrap());
            let record = create_test_record(op, &keys, key_id, &action);
            let (mutation, _) = decode_record_into(
                op,
                (&record).into(),
                &keys,
                key_id,
                MacValidation::Enabled,
                &mut plaintext,
                None,
            )
            .unwrap();
            assert_eq!(mutation.index, [component]);
            assert_eq!(plaintext, action.encode_to_vec());
        }
    }

    #[test]
    fn test_decode_record_basic() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"test_key_id".to_vec();

        let action_data = {
            let mut proto = wa::SyncActionData::default();
            proto.value = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncActionValue::default();
                proto.timestamp = Some(1234567890);
                proto
            });
            proto
        };

        let record = create_test_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &keys,
            &key_id,
            &action_data,
        );

        let (mutation, macs) = decode_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &record,
            &keys,
            &key_id,
            MacValidation::Disabled, // skip MAC validation for this test
        )
        .expect("test encryption should succeed");

        assert_eq!(
            mutation.action_value.as_ref().and_then(|v| v.timestamp),
            Some(1234567890)
        );
        assert_eq!(mutation.operation, wa::syncd_mutation::SyncdOperation::SET);
        // MACs are returned separately and must carry the real bytes, not empty
        // or swapped values: index_mac is the HMAC of the (absent here) index.
        assert_eq!(
            macs.index_mac.as_slice(),
            generate_index_mac(&[], keys.index.as_bytes()).as_slice()
        );
        assert!(!macs.value_mac.is_empty());
        assert_ne!(
            macs.index_mac.as_slice(),
            macs.value_mac.as_bytes().as_slice()
        );
    }

    #[test]
    fn test_decode_record_with_mac_validation() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"test_key_id".to_vec();

        let action_data = {
            let mut proto = wa::SyncActionData::default();
            proto.value = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncActionValue::default();
                proto.timestamp = Some(1234567890);
                proto
            });
            proto
        };

        let record = create_test_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &keys,
            &key_id,
            &action_data,
        );

        // No index field, but the stored index MAC matches the empty-index HMAC: passes.
        let result = decode_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &record,
            &keys,
            &key_id,
            MacValidation::Enabled,
        );
        assert!(result.is_ok());
    }

    #[test]
    fn index_mac_is_validated_even_when_index_field_absent() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"test_key_id".to_vec();

        let action_data = {
            let mut proto = wa::SyncActionData::default();
            proto.value = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncActionValue::default();
                proto.timestamp = Some(1234567890);
                proto
            });
            proto
        };
        let mut record = create_test_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &keys,
            &key_id,
            &action_data,
        );
        // Tamper the stored index MAC: with no index field the old code skipped the
        // check entirely and accepted this; WA Web (and now we) reject it.
        record.index = waproto::protobuf::MessageField::some({
            let mut proto = wa::SyncdIndex::default();
            proto.blob = Some(vec![0xFF; 32]);
            proto
        });

        let err = decode_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &record,
            &keys,
            &key_id,
            MacValidation::Enabled,
        )
        .unwrap_err();
        assert!(matches!(err, AppStateError::MismatchingIndexMAC));
    }

    // ── Negative cases ──────────────────────────────────────────────────────
    //
    // Every input here is server-controlled, so each rejection branch of
    // `decode_record` needs a test: a silently-accepted malformed record either
    // corrupts local app state or lets a tampered mutation through.

    const MASTER_KEY: [u8; 32] = [7u8; 32];

    fn test_keys() -> (ExpandedAppStateKeys, Vec<u8>) {
        (expand_app_state_keys(&MASTER_KEY), b"test_key_id".to_vec())
    }

    fn valid_action_data() -> wa::SyncActionData {
        {
            let mut proto = wa::SyncActionData::default();
            proto.index = Some(br#"["mute","1555550100@s.whatsapp.net"]"#.to_vec());
            proto.value = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncActionValue::default();
                proto.timestamp = Some(1234567890);
                proto
            });
            proto
        }
    }

    /// Build a record whose value blob wraps `plaintext` verbatim, so a test can
    /// hand `decode_record` bytes that decrypt fine but aren't a SyncActionData.
    fn record_from_plaintext(
        op: wa::syncd_mutation::SyncdOperation,
        keys: &ExpandedAppStateKeys,
        key_id: &[u8],
        plaintext: &[u8],
        index_bytes: &[u8],
    ) -> wa::SyncdRecord {
        let iv = vec![0u8; 16];
        let mut ciphertext = Vec::new();
        aes_256_cbc_encrypt_into(
            plaintext,
            keys.value_encryption.as_bytes(),
            &iv,
            &mut ciphertext,
        )
        .expect("test encryption should succeed");

        let mut value_with_iv = iv;
        value_with_iv.extend_from_slice(&ciphertext);
        let value_mac = generate_content_mac(op, &value_with_iv, key_id, keys.value_mac.as_bytes());
        let mut value_blob = value_with_iv;
        value_blob.extend_from_slice(&value_mac);

        {
            let mut proto = wa::SyncdRecord::default();
            proto.index = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdIndex::default();
                proto.blob = Some(generate_index_mac(index_bytes, keys.index.as_bytes()));
                proto
            });
            proto.value = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdValue::default();
                proto.blob = Some(value_blob);
                proto
            });
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.to_vec());
                proto
            });
            proto
        }
    }

    /// Rewrite a record's value blob through `f` (MessageField has no DerefMut).
    fn map_value_blob(record: &mut wa::SyncdRecord, f: impl FnOnce(&mut Vec<u8>)) {
        let mut blob = record
            .value
            .as_option()
            .and_then(|v| v.blob.clone())
            .expect("fixture record has a value blob");
        f(&mut blob);
        record.value = waproto::protobuf::MessageField::some({
            let mut proto = wa::SyncdValue::default();
            proto.blob = Some(blob);
            proto
        });
    }

    fn decode(
        record: &wa::SyncdRecord,
        mac_validation: MacValidation,
    ) -> Result<Mutation, AppStateError> {
        let (keys, key_id) = test_keys();
        decode_record(
            wa::syncd_mutation::SyncdOperation::SET,
            record,
            &keys,
            &key_id,
            mac_validation,
        )
        .map(|(mutation, _)| mutation)
    }

    #[test]
    fn decode_record_rejects_missing_value_blob() {
        let (keys, key_id) = test_keys();
        let mut record = create_test_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &keys,
            &key_id,
            &valid_action_data(),
        );
        record.value = waproto::protobuf::MessageField::some({
            let mut proto = wa::SyncdValue::default();
            proto.blob = None;
            proto
        });

        assert!(matches!(
            decode(&record, MacValidation::Enabled).unwrap_err(),
            AppStateError::MissingValueBlob
        ));
    }

    #[test]
    fn decode_record_rejects_truncated_value_blob() {
        let (keys, key_id) = test_keys();
        let mut record = create_test_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &keys,
            &key_id,
            &valid_action_data(),
        );

        // One byte short of the IV + MAC floor: the split_at calls below would
        // otherwise panic instead of erroring.
        map_value_blob(&mut record, |blob| blob.truncate(16 + 32 - 1));

        assert!(matches!(
            decode(&record, MacValidation::Enabled).unwrap_err(),
            AppStateError::ValueBlobTooShort
        ));
    }

    #[test]
    fn decode_record_rejects_tampered_content_mac() {
        let (keys, key_id) = test_keys();
        let mut record = create_test_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &keys,
            &key_id,
            &valid_action_data(),
        );

        map_value_blob(&mut record, |blob| {
            let last = blob.len() - 1;
            blob[last] ^= 0xFF;
        });

        assert!(matches!(
            decode(&record, MacValidation::Enabled).unwrap_err(),
            AppStateError::MismatchingContentMAC
        ));
        // Without validation the same record decodes: the rejection above comes
        // from the MAC check, not from a knock-on decrypt failure.
        assert!(decode(&record, MacValidation::Disabled).is_ok());
    }

    #[test]
    fn decode_record_rejects_corrupt_ciphertext() {
        let (keys, key_id) = test_keys();
        let mut record = create_test_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &keys,
            &key_id,
            &valid_action_data(),
        );

        // Drop a single ciphertext byte so the remainder is no longer
        // block-aligned — an unconditional CBC failure, unlike a bit flip whose
        // padding can survive by chance.
        map_value_blob(&mut record, |blob| {
            blob.remove(16);
        });

        assert!(matches!(
            decode(&record, MacValidation::Disabled).unwrap_err(),
            AppStateError::DecryptionFailed
        ));
    }

    #[test]
    fn decode_record_rejects_garbage_protobuf() {
        let (keys, key_id) = test_keys();
        // Field 1, length-delimited, length 255, no payload: decodes past the
        // buffer end whatever the field means.
        let record = record_from_plaintext(
            wa::syncd_mutation::SyncdOperation::SET,
            &keys,
            &key_id,
            &[0x0A, 0xFF],
            &[],
        );

        assert!(matches!(
            decode(&record, MacValidation::Disabled).unwrap_err(),
            AppStateError::DecodeFailed
        ));
    }

    #[test]
    fn decode_record_rejects_missing_index_mac_when_validating() {
        let (keys, key_id) = test_keys();
        let mut record = create_test_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &keys,
            &key_id,
            &valid_action_data(),
        );
        record.index = waproto::protobuf::MessageField::none();

        assert!(matches!(
            decode(&record, MacValidation::Enabled).unwrap_err(),
            AppStateError::MissingIndexMAC
        ));
    }

    #[test]
    fn decode_record_rejects_missing_index_mac_without_validation() {
        let (keys, key_id) = test_keys();
        let mut record = create_test_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &keys,
            &key_id,
            &valid_action_data(),
        );
        // Skipping MAC validation must not turn a MAC-less record into an
        // empty persisted MAC.
        record.index = waproto::protobuf::MessageField::some({
            let mut proto = wa::SyncdIndex::default();
            proto.blob = None;
            proto
        });

        assert!(matches!(
            decode(&record, MacValidation::Disabled).unwrap_err(),
            AppStateError::MissingIndexMAC
        ));
    }

    #[test]
    fn decode_record_parses_index_json_into_components() {
        let (keys, key_id) = test_keys();
        let record = create_test_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &keys,
            &key_id,
            &valid_action_data(),
        );

        let mutation = decode(&record, MacValidation::Enabled).expect("valid record should decode");
        assert_eq!(mutation.index, vec!["mute", "1555550100@s.whatsapp.net"]);
    }

    #[test]
    fn decode_record_tolerates_non_json_index() {
        let (keys, key_id) = test_keys();
        let action_data = {
            let mut proto = wa::SyncActionData::default();
            proto.index = Some(b"not-json".to_vec());
            proto.value = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncActionValue::default();
                proto.timestamp = Some(1);
                proto
            });
            proto
        };
        let record = create_test_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &keys,
            &key_id,
            &action_data,
        );

        // The index MAC still covers the raw bytes, so the record is authentic —
        // only the component split is skipped.
        let mutation =
            decode(&record, MacValidation::Enabled).expect("authentic record should decode");
        assert!(mutation.index.is_empty());
    }

    #[test]
    fn test_collect_key_ids_from_patch_list() {
        let key_id_1 = vec![1, 2, 3];
        let key_id_2 = vec![4, 5, 6];
        let key_id_3 = vec![7, 8, 9];
        let key_id_4 = vec![10, 11, 12];

        let snapshot = {
            let mut proto = wa::SyncdSnapshot::default();
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id_1.clone());
                proto
            });
            proto.records = vec![{
                let mut proto = wa::SyncdRecord::default();
                proto.key_id = waproto::protobuf::MessageField::some({
                    let mut proto = wa::KeyId::default();
                    proto.id = Some(key_id_2.clone());
                    proto
                });
                proto
            }];
            proto
        };

        let patches = vec![{
            let mut proto = wa::SyncdPatch::default();
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id_3.clone());
                proto
            });
            proto.mutations = vec![{
                let mut proto = wa::SyncdMutation::default();
                proto.record = waproto::protobuf::MessageField::some({
                    let mut proto = wa::SyncdRecord::default();
                    proto.key_id = waproto::protobuf::MessageField::some({
                        let mut proto = wa::KeyId::default();
                        proto.id = Some(key_id_4.clone());
                        proto
                    });
                    proto
                });
                proto
            }];
            proto
        }];

        let key_ids = collect_key_ids_from_patch_list(Some(&snapshot), &patches);

        assert_eq!(key_ids.len(), 4);
        assert!(key_ids.contains(&key_id_1));
        assert!(key_ids.contains(&key_id_2));
        assert!(key_ids.contains(&key_id_3));
        assert!(key_ids.contains(&key_id_4));
    }

    #[test]
    fn test_collect_key_ids_deduplicates() {
        let key_id = vec![1, 2, 3];

        let snapshot = {
            let mut proto = wa::SyncdSnapshot::default();
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            });
            proto.records = vec![{
                let mut proto = wa::SyncdRecord::default();
                proto.key_id = waproto::protobuf::MessageField::some({
                    let mut proto = wa::KeyId::default();
                    proto.id = Some(key_id.clone());
                    proto
                });
                proto
            }];
            proto
        };

        let patches = vec![{
            let mut proto = wa::SyncdPatch::default();
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            });
            proto
        }];

        let key_ids = collect_key_ids_from_patch_list(Some(&snapshot), &patches);

        // Should only have one entry since all key IDs are the same
        assert_eq!(key_ids.len(), 1);
        assert_eq!(key_ids[0], key_id);
    }
}
