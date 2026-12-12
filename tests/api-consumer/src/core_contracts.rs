//! Core shapes that changed after v0.8.0, exercised as a downstream adapter
//! would use them. Inputs come from the caller and results keep their types.
use std::collections::HashMap;
use std::sync::Arc;
use wacore::appstate::AppStateError;
use wacore::appstate::hash::HashState;
use wacore::appstate::keys::ExpandedAppStateKeys;
use wacore::appstate::patch_decode::{PatchList, PatchSnapshot, WAPatchName};
use wacore::appstate::processor::ProcessedSnapshot;
use wacore::appstate_sync::preparation::prepare_snapshot;
use wacore::send::{
    DmStanzaRequest, PairwiseRetryDestination, PairwiseRetryRequest, ResolvedDmDevices,
};
use wacore_binary::Jid;
use waproto::protobuf::DecodeError;
use waproto::whatsapp as wa;

// Snapshot assembly and preparation.

pub fn patch_list_with_snapshot(
    name: WAPatchName,
    has_more_patches: bool,
    patches: Vec<wa::SyncdPatch>,
    snapshot: PatchSnapshot,
    snapshot_ref: Option<wa::ExternalBlobReference>,
) -> PatchList {
    PatchList {
        name,
        has_more_patches,
        patches,
        snapshot: Some(snapshot),
        snapshot_ref,
        error: None,
    }
}

pub fn downloaded_snapshot(owned: &wa::SyncdSnapshot) -> Result<PatchSnapshot, DecodeError> {
    Ok(PatchSnapshot::Downloaded(
        wa::SyncdSnapshotOwnedView::from_owned(owned)?,
    ))
}

pub fn snapshot_record_count(snapshot: &PatchSnapshot) -> usize {
    match snapshot {
        PatchSnapshot::Owned(snapshot) => snapshot.records.len(),
        PatchSnapshot::Downloaded(snapshot) => snapshot.records().len(),
    }
}

pub fn prepare_snapshot_for_publication(
    snapshot: PatchSnapshot,
    keys: &HashMap<Vec<u8>, Arc<ExpandedAppStateKeys>>,
    validate_macs: bool,
    collection: &str,
) -> Result<(PatchSnapshot, HashState, ProcessedSnapshot), AppStateError> {
    prepare_snapshot(snapshot, keys, validate_macs, collection)
        .map(|prepared| prepared.into_parts())
}

// Send request assembly.

pub fn dm_devices(own_jid: &Jid, devices: Vec<Jid>) -> ResolvedDmDevices {
    ResolvedDmDevices::new(devices, own_jid, None)
}

pub fn dm_stanza_request<'a>(
    own_jid: &'a Jid,
    to: &'a Jid,
    message: &'a wa::Message,
    message_id: &'a str,
    devices: &'a ResolvedDmDevices,
    pq_fanout: bool,
) -> DmStanzaRequest<'a> {
    DmStanzaRequest {
        own_jid,
        own_lid: None,
        account: None,
        to,
        peer_recipient_pn: None,
        message,
        message_id,
        edit: None,
        extra_nodes: &[],
        devices,
        pre_encoded: None,
        pq_fanout,
    }
}

pub fn pairwise_retry_request<'a>(
    destination: PairwiseRetryDestination,
    encryption_jid: Jid,
    message: &'a wa::Message,
    message_id: String,
    retry_count: u8,
    pq_session: bool,
) -> PairwiseRetryRequest<'a> {
    PairwiseRetryRequest {
        destination,
        encryption_jid,
        message,
        message_id,
        retry_count,
        account: None,
        edit: None,
        pre_encoded: None,
        pq_session,
    }
}

#[cfg(test)]
mod tests {
    use wacore::session_engine::retry::RetransmissionRoute;

    #[test]
    fn group_retry_path_admits_and_publishes_route() {
        let device_known = true;
        let keys_present = true;
        let history_bundle = false;
        let participant_known = true;

        let lookup = RetransmissionRoute::Group
            .device_checked(device_known, keys_present)
            .expect("a known group device is admitted")
            .admitted();
        assert!(lookup.install_missing_keys());
        assert!(lookup.repair_missing_sender_key(history_bundle));

        let session = lookup.found(history_bundle).admitted();
        assert!(session.refresh_sender_key());
        assert!(!session.rotate_sender_key(/* requester_is_lid */ false, participant_known));
        assert_eq!(session.reconciled().route(), RetransmissionRoute::Group);
    }
}
