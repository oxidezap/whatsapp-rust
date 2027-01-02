//! Two different keys can be shared under one key id, and a collection then
//! holds records sealed with either of them.

use std::sync::Arc;
use wacore_appstate::hash::{HashState, generate_patch_mac};
use wacore_appstate::patch_decode::PatchSnapshot;
use wacore_appstate::{
    AppStateError, AppStateKeyVersions, ExpandedAppStateKeys, MacValidation, encode_record,
    expand_app_state_keys, process_patch_with_versions, process_snapshot_with_versions,
};
use waproto::protobuf::MessageField;
use waproto::whatsapp as wa;
use waproto::whatsapp::syncd_mutation::SyncdOperation;

const KEY_ID: &[u8] = b"reused";
const COLLECTION: &str = "regular";

fn keys(seed: u8) -> Arc<ExpandedAppStateKeys> {
    Arc::new(expand_app_state_keys(&[seed; 32]))
}

fn key_id() -> MessageField<wa::KeyId> {
    let mut id = wa::KeyId::default();
    id.id = Some(KEY_ID.to_vec());
    MessageField::some(id)
}

fn version(number: u64) -> MessageField<wa::SyncdVersion> {
    let mut version = wa::SyncdVersion::default();
    version.version = Some(number);
    MessageField::some(version)
}

fn first_version() -> HashState {
    HashState {
        version: 1,
        ..HashState::default()
    }
}

fn mutation(index: &str, keys: &ExpandedAppStateKeys) -> wa::SyncdMutation {
    let mut value = wa::SyncActionValue::default();
    value.timestamp = Some(1);
    let index = format!("[\"{index}\"]");
    let set = SyncdOperation::SET;
    encode_record(set, index.as_bytes(), &value, keys, KEY_ID, &[0; 16], 1).0
}

/// A snapshot with one record per entry of `records`, authenticated by `signer`.
fn snapshot(records: &[&ExpandedAppStateKeys], signer: &ExpandedAppStateKeys) -> PatchSnapshot {
    let mut snapshot = wa::SyncdSnapshot::default();
    snapshot.version = version(1);
    snapshot.key_id = key_id();
    snapshot.records = records
        .iter()
        .enumerate()
        .map(|(n, keys)| mutation(&n.to_string(), keys).record.unwrap())
        .collect();
    let mut state = first_version();
    state.update_hash_from_records(&snapshot.records);
    snapshot.mac = Some(state.generate_snapshot_mac(COLLECTION, signer.snapshot_mac.as_bytes()));
    PatchSnapshot::Owned(snapshot)
}

fn read(
    snapshot: &PatchSnapshot,
    held: &AppStateKeyVersions,
    mac_validation: MacValidation,
) -> Result<Vec<String>, AppStateError> {
    process_snapshot_with_versions(
        snapshot,
        &mut HashState::default(),
        |id| {
            assert_eq!(id, KEY_ID);
            Ok(held.clone())
        },
        mac_validation,
        COLLECTION,
    )
    .map(|read| {
        let indexes = read.mutations.into_iter();
        indexes.map(|mutation| mutation.index.concat()).collect()
    })
}

#[test]
fn a_snapshot_mixing_both_keys_reads_whole() {
    let (old, new) = (keys(1), keys(2));
    let held = AppStateKeyVersions::new(new.clone(), [old.clone()]);
    for signer in [&old, &new] {
        let snapshot = snapshot(&[&old, &new, &old], signer);
        for mac_validation in [MacValidation::Enabled, MacValidation::Disabled] {
            assert_eq!(
                read(&snapshot, &held, mac_validation).unwrap(),
                ["0", "1", "2"]
            );
        }
    }
}

#[test]
fn a_record_no_held_key_sealed_is_still_refused() {
    let (old, new, unknown) = (keys(1), keys(2), keys(3));
    let held = AppStateKeyVersions::new(new.clone(), [old]);
    let validation = MacValidation::Enabled;
    assert!(matches!(
        read(&snapshot(&[&new, &unknown], &new), &held, validation),
        Err(AppStateError::MismatchingContentMAC)
    ));
    assert!(matches!(
        read(&snapshot(&[&new], &unknown), &held, validation),
        Err(AppStateError::SnapshotMACMismatch)
    ));
}

#[test]
fn a_patch_mixing_both_keys_reads_whole() {
    let (old, new) = (keys(1), keys(2));
    let held = AppStateKeyVersions::new(new.clone(), [old.clone()]);
    for signer in [&old, &new] {
        let mut patch = wa::SyncdPatch::default();
        patch.version = version(1);
        patch.key_id = key_id();
        patch.mutations = vec![mutation("0", &old), mutation("1", &new)];
        let mut state = first_version();
        let (_, folded) = state.update_hash(&patch.mutations, |_, _| Ok(None));
        folded.unwrap();
        let snapshot_mac = state.generate_snapshot_mac(COLLECTION, signer.snapshot_mac.as_bytes());
        patch.snapshot_mac = Some(snapshot_mac);
        let patch_mac = generate_patch_mac(&patch, COLLECTION, signer.patch_mac.as_bytes(), 1);
        patch.patch_mac = Some(patch_mac);

        let mut state = HashState::default();
        let read = process_patch_with_versions(
            &patch,
            &mut state,
            |_| Ok(held.clone()),
            |_| Ok(None),
            MacValidation::Enabled,
            COLLECTION,
        )
        .unwrap();
        assert_eq!(read.mutations.len(), 2);
        assert!(!read.state.mac_trust.is_mismatch_fatal());
    }
}

/// With this IV the wrong key decrypts the record to bytes that still parse, as
/// an action with nothing in it.
#[test]
fn a_wrong_key_that_still_parses_is_not_taken_for_the_right_one() {
    let (old, new) = (keys(1), keys(2));
    let mut value = wa::SyncActionValue::default();
    value.timestamp = Some(1);
    value.push_name_setting.get_or_insert_default().name = Some("Example".into());
    let mut iv = [0; 16];
    iv[..3].copy_from_slice(&[0xd1, 0x91, 0x09]);
    let index = br#"["setting_pushName"]"#;
    let (record, _) = encode_record(SyncdOperation::SET, index, &value, &old, KEY_ID, &iv, 1);
    let mut snapshot = wa::SyncdSnapshot::default();
    snapshot.version = version(1);
    snapshot.key_id = key_id();
    snapshot.records = vec![record.record.unwrap()];
    let snapshot = PatchSnapshot::Owned(snapshot);

    let wrong_only = AppStateKeyVersions::from(new.clone());
    assert_eq!(
        read(&snapshot, &wrong_only, MacValidation::Disabled).unwrap(),
        [""],
        "the record no longer shows the problem"
    );
    let held = AppStateKeyVersions::new(new, [old]);
    assert_eq!(
        read(&snapshot, &held, MacValidation::Disabled).unwrap(),
        ["setting_pushName"]
    );
}
