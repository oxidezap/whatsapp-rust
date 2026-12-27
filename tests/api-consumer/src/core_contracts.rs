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
use wacore::client::context::{AnchorBindings, SessionLockGuard};
use wacore::messages::MessageUtils;
use wacore::send::{
    DmStanzaRequest, PairwiseRetryDestination, PairwiseRetryRequest, ResolvedDmDevices,
};
use wacore::sync_marker::MaybeSendSync;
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
    keys: &HashMap<wacore::types::byte_roles::AppStateKeyId, Arc<ExpandedAppStateKeys>>,
    mac_validation: wacore::appstate::MacValidation,
    collection: &str,
) -> Result<(PatchSnapshot, HashState, ProcessedSnapshot), AppStateError> {
    prepare_snapshot(snapshot, keys, mac_validation, collection)
        .map(|prepared| prepared.into_parts())
}

// Send request assembly.

/// Guarded fan-out as a downstream host builds it: anchor bindings captured
/// with the locks, then the held session guards attached to them.
pub fn guarded_session_guard(
    anchors: AnchorBindings,
    guards: Box<dyn MaybeSendSync>,
) -> SessionLockGuard {
    SessionLockGuard::with_anchors(anchors).holding(guards)
}

pub fn dm_devices(own_jid: &Jid, devices: Vec<Jid>) -> ResolvedDmDevices {
    ResolvedDmDevices::new(devices, own_jid, None)
}

pub fn dm_stanza_request<'a>(
    own_jid: &'a Jid,
    to: &'a Jid,
    message: &'a wa::Message,
    message_id: &'a str,
    devices: &'a ResolvedDmDevices,
    pq_fanout: wacore::send::PqFanout,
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
        session_guard: SessionLockGuard::none(),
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

pub fn own_device_retry_wire_bytes(
    message: &wa::Message,
    pre_encoded: Option<&[u8]>,
    destination_jid: &Jid,
) -> Vec<u8> {
    MessageUtils::encode_own_device_wire_bytes(message, pre_encoded, destination_jid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wacore::session_engine::retry::RetransmissionRoute;

    #[test]
    fn own_device_retry_wire_bytes_feeds_pairwise_retry_request() {
        let mut message = wa::Message::default();
        message.conversation = Some("contract retry".into());
        let destination: Jid = "15550000020@s.whatsapp.net".parse().unwrap();
        let own_device: Jid = "15550000010:2@s.whatsapp.net".parse().unwrap();

        let wrapped = own_device_retry_wire_bytes(&message, None, &destination);
        assert!(!wrapped.is_empty());

        let mut request = pairwise_retry_request(
            PairwiseRetryDestination::Direct {
                to: own_device.clone(),
                recipient: Some(destination),
            },
            own_device,
            &message,
            "CONTRACT-RETRY-1".into(),
            1,
            false,
        );
        request.pre_encoded = Some(&wrapped);
        assert_eq!(request.pre_encoded, Some(wrapped.as_slice()));
    }

    #[test]
    fn guarded_session_guard_binds_anchors_and_releases_locks() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct Held(Arc<AtomicBool>);
        impl Drop for Held {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let account: Jid = "15550000020@s.whatsapp.net".parse().unwrap();
        let alias: Jid = "15550000020@lid".parse().unwrap();
        let released = Arc::new(AtomicBool::new(false));
        let guard = guarded_session_guard(
            vec![(account.clone(), Some(alias.clone()))],
            Box::new(Held(released.clone())),
        );
        assert!(guard.is_bound());
        assert_eq!(guard.anchor_alias(&account), Some(Some(&alias)));
        assert_eq!(guard.anchor_alias(&alias), None);
        assert!(!released.load(Ordering::SeqCst));
        drop(guard);
        assert!(released.load(Ordering::SeqCst));
    }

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
