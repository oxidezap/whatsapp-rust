use super::*;
use wacore::appstate::hash::{HashState, generate_patch_mac};
use wacore::appstate::keys::ExpandedAppStateKeys;
use wacore::appstate::patch_decode::PatchList;
use wacore::appstate::{MacValidation, encode_record, expand_app_state_keys};
use waproto::whatsapp::syncd_mutation::SyncdOperation;

const KEY_ID: &[u8] = b"reused";

async fn share_key(client: &Client, seed: u8) {
    share_key_data(client, vec![seed; 32]).await;
}

async fn share_key_data(client: &Client, key_data: Vec<u8>) {
    let mut key = wa::message::AppStateSyncKey::default();
    key.key_id.get_or_insert_default().key_id = Some(KEY_ID.to_vec());
    let data = key.key_data.get_or_insert_default();
    data.key_data = Some(key_data);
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

/// A share landing between the reads of the current and the replaced keys must
/// not leave the batch that is being read without the key it brought.
#[tokio::test]
async fn a_key_shared_while_the_held_ones_are_read_is_not_missed() {
    use crate::store::release::tests::ProbeBackend;

    let (mut backend, _) = ProbeBackend::new();
    let (entered_tx, entered) = async_channel::bounded(1);
    let (resume, gate) = async_channel::bounded(1);
    backend.gate_method = "after:get_sync_key";
    backend.gate_once = true;
    backend.entered = Some(entered_tx);
    backend.gate = Some(gate);
    let store = backend.backend.clone();
    let processor = AppStateProcessor::new(
        Arc::new(backend),
        Arc::new(crate::runtime_impl::TokioRuntime),
    );
    let key = |seed: u8| wacore::store::traits::AppStateSyncKey {
        key_data: wacore::types::byte_roles::AppStateKeyData::from_vec(vec![seed; 32]),
        ..Default::default()
    };
    let id = wacore::types::byte_roles::AppStateKeyId::from_vec(KEY_ID.to_vec());
    store.set_sync_key(&id, key(1)).await.unwrap();

    let (first, second) = (
        expand_app_state_keys(&[1; 32]),
        expand_app_state_keys(&[2; 32]),
    );
    let mixed = patch_on(&mut HashState::default(), &[&first, &second]);
    let read = tokio::spawn(async move {
        processor
            .process_patch_list(mixed, MacValidation::Enabled)
            .await
    });
    entered.recv().await.unwrap();
    store.set_sync_key(&id, key(2)).await.unwrap();
    resume.send(()).await.unwrap();
    let (mutations, _, _) = read.await.unwrap().unwrap();
    assert_eq!(mutations.len(), 2);
}

/// A malformed key is not stored, so it cannot hide the keys held under its id.
/// A store that fails only after committing a key has still changed what is
/// held, so the expanded keys are read again.
#[tokio::test]
async fn a_malformed_or_half_failed_share_keeps_every_key_usable() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};

    let (mut backend, _) = ProbeBackend::new();
    let failing = Arc::new(AtomicBool::new(false));
    backend.fail_after_method = Some("set_sync_key");
    backend.fail_after_enabled = Some(failing.clone());
    let client = crate::test_utils::create_test_client_with_backend(Arc::new(backend)).await;
    let (first, second) = (
        expand_app_state_keys(&[1; 32]),
        expand_app_state_keys(&[2; 32]),
    );
    let mut state = HashState::default();
    let only_first = patch_on(&mut state, &[&first]);
    let mixed = patch_on(&mut state, &[&first, &second]);

    share_key(&client, 1).await;
    share_key_data(&client, vec![7; 16]).await;
    let id = wacore::types::byte_roles::AppStateKeyId::from_vec(KEY_ID.to_vec());
    let store = client.persistence_manager.backend();
    let held = store.get_sync_key(&id).await.unwrap().unwrap();
    assert_eq!(held.key_data.as_slice(), [1; 32]);
    let processor = client.get_app_state_processor().clone();
    processor
        .process_patch_list(only_first, MacValidation::Enabled)
        .await
        .unwrap();

    failing.store(true, Ordering::Relaxed);
    share_key(&client, 2).await;
    let (mutations, _, _) = processor
        .process_patch_list(mixed, MacValidation::Enabled)
        .await
        .unwrap();
    assert_eq!(mutations.len(), 2);
}
