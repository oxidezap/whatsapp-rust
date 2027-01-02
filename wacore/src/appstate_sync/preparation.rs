//! Owned app-state preparation without storage access or task scheduling.

use super::IndexMac;
use crate::appstate::hash::HashState;
use crate::appstate::keys::{AppStateKeyVersions, ExpandedAppStateKeys};
use crate::appstate::patch_decode::PatchSnapshot;
use crate::appstate::processor::{PatchProcessingResult, ProcessedSnapshot};
use crate::appstate::{
    AppStateError, Mutation, process_patch_with_versions, process_snapshot_with_versions,
};
use crate::types::byte_roles::AppStateKeyId;
use std::{collections::HashMap, sync::Arc};
use waproto::whatsapp as wa;

fn lookup_app_state_key(
    keys_map: &HashMap<AppStateKeyId, AppStateKeyVersions>,
    key_id: &[u8],
) -> Result<AppStateKeyVersions, AppStateError> {
    // A clone is a refcount bump, not a copy of the 160-byte
    // ExpandedAppStateKeys; the callback runs once per mutation (up to ~1000/patch).
    keys_map
        .get(key_id)
        .cloned()
        .ok_or(AppStateError::KeyNotFound)
}

fn single_versions(
    keys: &HashMap<AppStateKeyId, Arc<ExpandedAppStateKeys>>,
) -> HashMap<AppStateKeyId, AppStateKeyVersions> {
    keys.iter()
        .map(|(id, keys)| (id.clone(), Arc::clone(keys).into()))
        .collect()
}

pub struct PreparedPatch {
    patch: wa::SyncdPatch,
    result: PatchProcessingResult,
}

impl PreparedPatch {
    pub fn mark_bootstrapped(&mut self) {
        self.result.state.bootstrap = crate::appstate::hash::CollectionBootstrap::Complete;
    }

    pub fn result(&self) -> &PatchProcessingResult {
        &self.result
    }
    pub fn into_parts(self) -> (wa::SyncdPatch, PatchProcessingResult) {
        (self.patch, self.result)
    }
}

pub fn prepare_patch(
    patch: wa::SyncdPatch,
    state: HashState,
    keys: &HashMap<AppStateKeyId, Arc<ExpandedAppStateKeys>>,
    previous_macs: &HashMap<IndexMac, crate::appstate::processor::AppStateValueMac>,
    mac_validation: crate::appstate::MacValidation,
    collection: &str,
) -> Result<PreparedPatch, AppStateError> {
    prepare_patch_with_versions(
        patch,
        state,
        &single_versions(keys),
        previous_macs,
        mac_validation,
        collection,
    )
}

pub(super) fn prepare_patch_with_versions(
    patch: wa::SyncdPatch,
    mut state: HashState,
    keys: &HashMap<AppStateKeyId, AppStateKeyVersions>,
    previous_macs: &HashMap<IndexMac, crate::appstate::processor::AppStateValueMac>,
    mac_validation: crate::appstate::MacValidation,
    collection: &str,
) -> Result<PreparedPatch, AppStateError> {
    let result = process_patch_with_versions(
        &patch,
        &mut state,
        |id| lookup_app_state_key(keys, id),
        |index| {
            Ok(<&IndexMac>::try_from(index)
                .ok()
                .and_then(|k| previous_macs.get(k))
                .map(|mac| mac.as_slice().to_vec()))
        },
        mac_validation,
        collection,
    )?;
    Ok(PreparedPatch { patch, result })
}

pub struct PreparedSnapshot {
    snapshot: PatchSnapshot,
    state: HashState,
    result: ProcessedSnapshot,
}

impl PreparedSnapshot {
    pub fn into_parts(self) -> (PatchSnapshot, HashState, ProcessedSnapshot) {
        (self.snapshot, self.state, self.result)
    }
}

pub fn prepare_snapshot(
    snapshot: PatchSnapshot,
    keys: &HashMap<AppStateKeyId, Arc<ExpandedAppStateKeys>>,
    mac_validation: crate::appstate::MacValidation,
    collection: &str,
) -> Result<PreparedSnapshot, AppStateError> {
    prepare_snapshot_with_versions(snapshot, &single_versions(keys), mac_validation, collection)
}

pub(super) fn prepare_snapshot_with_versions(
    snapshot: PatchSnapshot,
    keys: &HashMap<AppStateKeyId, AppStateKeyVersions>,
    mac_validation: crate::appstate::MacValidation,
    collection: &str,
) -> Result<PreparedSnapshot, AppStateError> {
    let mut state = HashState::default();
    let result = process_snapshot_with_versions(
        &snapshot,
        &mut state,
        |id| lookup_app_state_key(keys, id),
        mac_validation,
        collection,
    )?;
    Ok(PreparedSnapshot {
        snapshot,
        state,
        result,
    })
}

// Publication is a separate consuming step, called only after all required
// mutation effects and the backend cursor/MAC commit have succeeded.
pub(super) fn publish_patch(
    prepared: PreparedPatch,
    state: &mut HashState,
    committed_state: &mut HashState,
    mutations: &mut Vec<Mutation>,
) -> wa::SyncdPatch {
    let (patch, result) = prepared.into_parts();
    *state = result.state;
    *committed_state = state.clone();
    mutations.extend(result.mutations);
    patch
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_version_does_not_prepare_a_patch_or_change_the_held_cursor() {
        let held = HashState {
            version: 7,
            ..HashState::default()
        };
        let patch = wa::SyncdPatch::default();
        assert!(
            prepare_patch(
                patch,
                held.clone(),
                &HashMap::new(),
                &HashMap::new(),
                crate::appstate::MacValidation::Enabled,
                "regular",
            )
            .is_err()
        );
        assert_eq!(held.version, 7);
        assert!(!held.bootstrap.is_complete());
    }

    #[test]
    fn publication_moves_only_confirmed_results() {
        let mut state = HashState::default();
        let mut committed = state.clone();
        let mut mutations = Vec::new();
        let mut next = state.clone();
        next.version = 4;
        next.bootstrap = crate::appstate::hash::CollectionBootstrap::Complete;
        let prepared = PreparedPatch {
            patch: wa::SyncdPatch::default(),
            result: PatchProcessingResult {
                state: next,
                mutations: Vec::new(),
                added_macs: Vec::new(),
                removed_index_macs: Vec::new(),
            },
        };
        assert_eq!(state.version, 0);
        publish_patch(prepared, &mut state, &mut committed, &mut mutations);
        assert_eq!(state.version, 4);
        assert_eq!(committed.version, 4);
        assert!(committed.bootstrap.is_complete());
    }
}
