pub mod decode;
pub mod encode;
pub mod errors;
pub mod hash;
pub mod keys;
pub mod lthash;
pub mod patch_decode;
pub mod processor;
pub mod schemas;
pub mod schemas_unlisted;

pub use decode::{
    AppStateRecordValueMac, MacValidation, Mutation, RecordMacs,
    collect_key_id_refs_from_patch_list, collect_key_ids_from_patch_list, decode_record,
};
pub use encode::encode_record;
pub use errors::*;
pub use hash::AppStateLtHash;
pub use keys::{
    AppStateIndexKey, AppStateKeyVersions, AppStatePatchMacKey, AppStateSnapshotMacKey,
    AppStateValueEncryptionKey, AppStateValueMacKey, ExpandedAppStateKeys, expand_app_state_keys,
};
pub use lthash::{LTHash, WAPATCH_INTEGRITY};
pub use processor::{
    AppStateIndexMac, AppStateMutationMAC, AppStateValueMac, PatchMacVerdict,
    PatchProcessingResult, ProcessedSnapshot, process_patch, process_patch_with_versions,
    process_snapshot, process_snapshot_with_versions, validate_patch_macs, validate_snapshot_mac,
};

pub mod validation;
#[allow(clippy::all)]
mod validation_batch_generated;
#[allow(clippy::all)]
mod validation_generated;
#[allow(dead_code)]
mod validation_value;

#[cfg(test)]
mod validation_conformance;
