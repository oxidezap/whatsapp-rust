use super::*;
use wacore::appstate::hash::{HashState, generate_patch_mac};
use wacore::appstate::keys::ExpandedAppStateKeys;
use wacore::appstate::patch_decode::PatchList;
use wacore::appstate::{MacValidation, encode_record, expand_app_state_keys};
use waproto::whatsapp::syncd_mutation::SyncdOperation;

const KEY_ID: &[u8] = b"reused";

async fn share_key(client: &Client, seed: u8) {
    let mut key = wa::message::AppStateSyncKey::default();
    key.key_id.get_or_insert_default().key_id = Some(KEY_ID.to_vec());
    let data = key.key_data.get_or_insert_default();
    data.key_data = Some(vec![seed; 32]);
    data.fingerprint.get_or_insert_default().raw_id = Some(1);
    let mut share = wa::message::AppStateSyncKeyShare::default();
    share.keys.push(key);
    client.handle_app_state_sync_key_share(&share).await;
}

/// A patch with one record per entry of `sealed_with`, signed by the last one.
fn patch_on(state: &mut HashState, sealed_with: &[&ExpandedAppStateKeys]) -> PatchList {
    state.version += 1;
    let version = state.version;
    let mut patch = wa::SyncdPatch::default();
    patch.version.get_or_insert_default().version = Some(version);
    patch.key_id.get_or_insert_default().id = Some(KEY_ID.to_vec());
    for (n, keys) in sealed_with.iter().enumerate() {
        let index = format!("[\"test\",\"{version}-{n}\"]");
        let value = wa::SyncActionValue::default();
        let set = SyncdOperation::SET;
        let (mutation, _) = encode_record(set, index.as_bytes(), &value, keys, KEY_ID, &[0; 16], 1);
        patch.mutations.push(mutation);
    }
    let (_, folded) = state.update_hash(&patch.mutations, |_, _| Ok(None));
    folded.unwrap();

    let name = WAPatchName::RegularLow;
    let signer = sealed_with.last().unwrap();
    let snapshot_mac = state.generate_snapshot_mac(name.as_str(), signer.snapshot_mac.as_bytes());
    patch.snapshot_mac = Some(snapshot_mac);
    let patch_mac = generate_patch_mac(&patch, name.as_str(), signer.patch_mac.as_bytes(), version);
    patch.patch_mac = Some(patch_mac);
    PatchList {
        name,
        has_more_patches: false,
        patches: vec![patch],
        snapshot: None,
        snapshot_ref: None,
        error: None,
    }
}

/// The primary shares a second, different key under an id already in use. The
/// running client has to read records sealed with either one from then on, so
/// neither the store nor the expanded-key cache may be left with just one.
#[tokio::test]
async fn records_sealed_with_either_key_of_a_reused_id_keep_syncing() {
    let client = crate::test_utils::create_test_client().await;
    let (first, second) = (
        expand_app_state_keys(&[1; 32]),
        expand_app_state_keys(&[2; 32]),
    );
    let mut state = HashState::default();
    let only_first = patch_on(&mut state, &[&first]);
    let mixed = patch_on(&mut state, &[&first, &second]);

    share_key(&client, 1).await;
    let processor = client.get_app_state_processor().clone();
    processor
        .process_patch_list(only_first, MacValidation::Enabled)
        .await
        .unwrap();

    share_key(&client, 2).await;
    let (mutations, state, _) = processor
        .process_patch_list(mixed, MacValidation::Enabled)
        .await
        .unwrap();
    assert_eq!(mutations.len(), 2);
    assert_eq!(state.version, 2);
    assert!(!state.mac_trust.is_mismatch_fatal());
}
