use super::*;
use crate::voip::rtp::VIDEO_TS_STRIDE_15FPS;
use crate::voip::ssrc::VIDEO_SSRC_SLOT_WORD;
use crate::voip::warp::WARP_MI_TAG_LEN;
use wacore_binary::Server;

fn device(user: &str, device: u16, pid: u32) -> GroupCallParticipant {
    GroupCallParticipant {
        jid: Jid::new(user, Server::Lid),
        pn: None,
        state: Some("connected".to_string()),
        participant_type: None,
        error: None,
        devices: vec![GroupCallDevice {
            jid: Jid::new(user, Server::Lid).with_device(device),
            platform: None,
            pid: Some(pid),
            capability_version: None,
            capability: Vec::new(),
        }],
    }
}

fn update(transaction: u32, participants: Vec<GroupCallParticipant>) -> GroupCallUpdate {
    GroupCallUpdate {
        call_id: "CALL".to_string(),
        call_creator: Jid::new("100001", Server::Lid).with_device(1),
        group_jid: None,
        transaction_id: transaction,
        media: "video".to_string(),
        connected_limit: 32,
        joinable: true,
        av_upgradable: true,
        rekey_requested: false,
        participants,
        relay: None,
    }
}

fn registry() -> GroupMediaRegistry {
    GroupMediaRegistry::new(
        "CALL",
        Jid::new("100001", Server::Lid).with_device(1),
        &Jid::new("100001", Server::Lid).with_device(1),
        960,
        WARP_MI_TAG_LEN,
        VIDEO_TS_STRIDE_15FPS,
    )
    .unwrap()
}

fn peer_sender(key: &crate::types::byte_roles::GroupEpochKey, peer: &Jid) -> MediaPipeline {
    let participant = format_e2e_srtp_participant_id(&peer.to_string());
    MediaPipeline::new(&MediaPipelineParams {
        key_material: key.into(),
        self_lid: &participant,
        peer_lid: "100001:1@lid",
        ssrc: derive_wasm_participant_ssrc("CALL", &participant, 0),
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    })
    .unwrap()
}

fn peer_video_sender(key: &crate::types::byte_roles::GroupEpochKey, peer: &Jid) -> VideoPipeline {
    let participant = format_e2e_srtp_participant_id(&peer.to_string());
    VideoPipeline::new(&VideoPipelineParams {
        key_material: key.into(),
        self_lid: &peer.to_string(),
        peer_lid: "100001:1@lid",
        ssrc: derive_video_participant_ssrc("CALL", &participant),
        ts_stride: VIDEO_TS_STRIDE_15FPS,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    })
    .unwrap()
}

#[test]
fn creator_receiver_pid_zero_survives_a_pidless_roster_and_decrypts_media() {
    use crate::voip_control::group::{GroupCallState, GroupStateApply};

    let epoch = crate::types::byte_roles::GroupEpochKey::from_vec(vec![0x42; 32]);
    let local = Jid::new("100001", Server::Lid).with_device(1);
    let creator = Jid::new("200002", Server::Lid).with_device(2);
    let mut first = update(7, vec![device("100001", 1, 1), device("200002", 2, 0)]);
    first.call_creator = creator.clone();
    let mut state = GroupCallState::new("CALL", creator.clone());
    assert_eq!(state.apply_update(first.clone()), GroupStateApply::Applied);
    let mut media = GroupMediaRegistry::new(
        "CALL",
        creator.clone(),
        &local,
        960,
        WARP_MI_TAG_LEN,
        VIDEO_TS_STRIDE_15FPS,
    )
    .unwrap();
    assert_eq!(
        media.apply_raw_epoch(7, epoch.as_slice()).unwrap(),
        GroupEpochApply::Buffered
    );
    assert_eq!(
        media.apply_group_update(state.snapshot().unwrap()).unwrap(),
        GroupRosterApply::Applied
    );
    assert_eq!(
        media.active_pids(),
        [0],
        "the creator is a genuine remote receiver"
    );
    let payload = [0x50, 1, 2, 3, 4, 5, 6, 7];
    let mut sender = peer_sender(&epoch, &creator);
    assert_eq!(
        media
            .unprotect_audio(&sender.protect_audio(&payload))
            .unwrap()
            .payload,
        payload
    );

    let mut next = first;
    next.transaction_id = 8;
    for participant in &mut next.participants {
        for device in &mut participant.devices {
            device.pid = None;
        }
    }
    assert_eq!(state.apply_update(next), GroupStateApply::Applied);
    assert_eq!(
        media.apply_group_update(state.snapshot().unwrap()).unwrap(),
        GroupRosterApply::Applied
    );
    assert_eq!(media.active_pids(), [0]);
    assert_eq!(media.installed_epoch_transaction(), Some(7));
    let received = media
        .unprotect_audio(&sender.protect_audio(&payload))
        .unwrap();
    assert_eq!(
        received.device_jid, creator,
        "crypto keeps the authoritative LID device namespace"
    );
    assert_eq!(received.payload, payload);
}

#[test]
fn future_epoch_activates_when_roster_arrives_and_routes_by_ssrc() {
    let epoch = crate::types::byte_roles::GroupEpochKey::from_vec(vec![0x42; 32]);
    let alice = Jid::new("200002", Server::Lid).with_device(2);
    let bob = Jid::new("300003", Server::Lid).with_device(3);
    let mut registry = registry();
    assert_eq!(
        registry.apply_raw_epoch(7, epoch.as_slice()).unwrap(),
        GroupEpochApply::Buffered
    );
    assert_eq!(
        registry
            .apply_group_update(&update(
                7,
                vec![
                    device("100001", 1, 1),
                    device("200002", 2, 2),
                    device("300003", 3, 3),
                ],
            ))
            .unwrap(),
        GroupRosterApply::Applied
    );
    assert_eq!(registry.installed_epoch_transaction(), Some(7));

    let payload = [0x50, 1, 2, 3, 4, 5, 6, 7];
    for peer in [&alice, &bob] {
        let packet = peer_sender(&epoch, peer).protect_audio(&payload);
        let decoded = registry.unprotect_audio(&packet).unwrap();
        assert_eq!(decoded.device_jid, *peer);
        assert_eq!(decoded.payload, payload);
    }
    let mut unknown = peer_sender(&epoch, &Jid::new("400004", Server::Lid).with_device(4));
    assert!(
        registry
            .unprotect_audio(&unknown.protect_audio(&payload))
            .is_err()
    );
}

// The group outcome mapping is a pure dispatch on the receive error value: only
// the media layer's padding refusal keeps its own internal outcome, every
// failure from the earlier shared step keeps the internal outcome it had
// before, and the public projection rejects all of them alike.
#[test]
fn group_audio_reject_dispatches_only_padding_internally() {
    assert_eq!(
        group_audio_reject_for(SrtpReceiveError::InvalidPadding),
        GroupAudioRejectInternal::InvalidPadding
    );
    assert_eq!(
        group_audio_reject_for(SrtpReceiveError::InvalidPacket),
        GroupAudioRejectInternal::Unprotect
    );
    assert_eq!(
        group_audio_reject_for(SrtpReceiveError::AuthenticationFailed),
        GroupAudioRejectInternal::Unprotect
    );
    assert_eq!(
        group_audio_reject_for(SrtpReceiveError::Rejected),
        GroupAudioRejectInternal::Unprotect
    );
    assert_eq!(
        public_group_audio_reject(GroupAudioRejectInternal::InvalidPadding),
        GroupAudioReject::Unprotect,
        "the public outcome rejects padding failures without a new variant"
    );
    assert_eq!(
        public_group_audio_reject(GroupAudioRejectInternal::Unprotect),
        GroupAudioReject::Unprotect
    );
    assert_eq!(
        public_group_audio_reject(GroupAudioRejectInternal::Unroutable),
        GroupAudioReject::Unroutable
    );
}

#[test]
fn first_empty_group_roster_removes_the_seeded_direct_peer() {
    let epoch = crate::types::byte_roles::GroupEpochKey::from_vec(vec![0x42; 32]);
    let peer = Jid::new("200002", Server::Lid).with_device(2);
    let mut sender = peer_sender(&epoch, &peer);
    let mut registry = registry();
    registry
        .seed_direct_peer(
            &CallKey::from_vec(epoch.as_slice().to_vec()),
            &peer.to_non_ad(),
            &peer,
            true,
        )
        .expect("direct peer");
    assert!(
        registry
            .unprotect_audio(&sender.protect_audio(&[0x50; 20]))
            .is_ok(),
        "the direct fallback is active before the first roster"
    );

    registry
        .apply_group_update(&update(1, vec![device("100001", 1, 1)]))
        .expect("authoritative empty remote roster");
    assert!(registry.active_participant_ids().is_empty());
    assert!(
        registry
            .unprotect_audio(&sender.protect_audio(&[0x51; 20]))
            .is_err(),
        "the first authoritative roster must revoke a departed direct peer"
    );
}

#[test]
fn seeded_direct_peer_keeps_keys_when_adopting_its_first_pid() {
    let epoch = crate::types::byte_roles::GroupEpochKey::from_vec(vec![0x43; 32]);
    let peer = Jid::new("200002", Server::Lid).with_device(2);
    let mut sender = peer_sender(&epoch, &peer);
    let mut registry = registry();
    registry
        .seed_direct_peer(
            &CallKey::from_vec(epoch.as_slice().to_vec()),
            &peer.to_non_ad(),
            &peer,
            true,
        )
        .expect("direct peer");
    assert!(
        registry
            .unprotect_audio(&sender.protect_audio(&[0x50; 20]))
            .is_ok()
    );

    registry
        .apply_group_update(&update(
            1,
            vec![device("100001", 1, 1), device("200002", 2, 2)],
        ))
        .expect("first PID-bearing roster");
    assert!(
        registry
            .unprotect_audio(&sender.protect_audio(&[0x51; 20]))
            .is_ok(),
        "None-to-Some PID adoption must retain the authenticated direct receiver"
    );
}

#[test]
fn colliding_routes_do_not_advance_or_replace_the_roster() {
    let mut registry = registry();
    registry
        .apply_group_update(&update(
            1,
            vec![device("100001", 1, 1), device("200002", 2, 2)],
        ))
        .expect("initial roster");
    registry
        .apply_raw_epoch(1, &[0x42; 32])
        .expect("initial epoch");
    let previous_participants = registry.active_participant_ids();

    let collisions = [
        ("audio", 0, "37774", "53838"),
        ("video", VIDEO_SSRC_SLOT_WORD, "52371", "59782"),
        ("app-data", APP_DATA_SSRC_SLOT_WORD, "19671", "43135"),
        ("RTCP", 1, "25851", "41568"),
    ];
    for (route, slot_word, first, second) in collisions {
        let first_id = format_e2e_srtp_participant_id(
            &Jid::new(first, Server::Lid).with_device(1).to_string(),
        );
        let second_id = format_e2e_srtp_participant_id(
            &Jid::new(second, Server::Lid).with_device(1).to_string(),
        );
        assert_eq!(
            derive_wasm_participant_ssrc("CALL", &first_id, slot_word),
            derive_wasm_participant_ssrc("CALL", &second_id, slot_word),
            "{route} collision fixture no longer exercises the intended route"
        );

        let colliding = update(
            2,
            vec![
                device("100001", 1, 1),
                device(first, 1, 2),
                device(second, 1, 3),
            ],
        );
        assert_eq!(
            registry.apply_group_update(&colliding),
            Err(GroupMediaError::InvalidSnapshot),
            "{route} route collision must reject the snapshot"
        );
        assert_eq!(registry.roster_transaction(), Some(1));
        assert_eq!(
            registry.active_participant_ids(),
            previous_participants,
            "{route} route collision must preserve the active roster"
        );
    }
}

/// The offer ack's partial roster carries transaction zero, and media startup is where the
/// registry holds no roster yet: it is admitted exactly there. Startup then queues that same
/// committed roster once more, which must be ignored as a replay — stale, not a rejection of
/// a roster this registry already accepted — and zero must never displace an ordered roster.
#[test]
fn a_transaction_zero_roster_is_admitted_only_as_the_first() {
    let mut registry = registry();
    let partial = update(0, vec![device("100001", 1, 1)]);
    assert_eq!(
        registry.apply_group_update(&partial),
        Ok(GroupRosterApply::Applied),
        "the ack's partial roster is the registry's first roster"
    );
    assert_eq!(registry.roster_transaction(), Some(0));

    assert_eq!(
        registry.apply_group_update(&partial),
        Ok(GroupRosterApply::Stale),
        "the startup replay of the accepted roster is stale, not a rejection event"
    );
    assert_eq!(registry.roster_transaction(), Some(0));

    assert_eq!(
        registry.apply_group_update(&update(1, vec![device("100001", 1, 1)])),
        Ok(GroupRosterApply::Applied),
        "the first ordered roster still advances it"
    );
    assert_eq!(registry.roster_transaction(), Some(1));

    assert_eq!(
        registry.apply_group_update(&partial),
        Ok(GroupRosterApply::Stale),
        "a zero-transaction roster can never replace an ordered one"
    );
    assert_eq!(registry.roster_transaction(), Some(1));
}

#[test]
fn same_device_receiver_survives_roster_update_and_departure_removes_route() {
    let epoch = crate::types::byte_roles::GroupEpochKey::from_vec(vec![0x24; 32]);
    let alice = Jid::new("200002", Server::Lid).with_device(2);
    let mut sender = peer_sender(&epoch, &alice);
    let mut registry = registry();
    registry
        .apply_group_update(&update(
            2,
            vec![device("100001", 1, 1), device("200002", 2, 2)],
        ))
        .unwrap();
    registry.apply_raw_epoch(2, epoch.as_slice()).unwrap();
    let first = sender.protect_audio(&[0x50; 20]);
    assert!(registry.unprotect_audio(&first).is_ok());

    registry
        .apply_group_update(&update(
            3,
            vec![
                device("100001", 1, 1),
                device("200002", 2, 2),
                device("300003", 3, 3),
            ],
        ))
        .unwrap();
    let second = sender.protect_audio(&[0x51; 20]);
    assert!(registry.unprotect_audio(&second).is_ok());

    registry
        .apply_group_update(&update(4, vec![device("100001", 1, 1)]))
        .unwrap();
    assert!(
        registry
            .unprotect_audio(&sender.protect_audio(&[0x52; 20]))
            .is_err()
    );
}

#[test]
fn a_same_transaction_roster_that_only_completes_pids_is_applied() {
    let mut registry = registry();
    let mut late = device("300003", 3, 3);
    late.devices[0].pid = None;
    let partial = update(
        5,
        vec![device("100001", 1, 1), device("200002", 2, 2), late.clone()],
    );
    assert_eq!(
        registry.apply_group_update(&partial),
        Ok(GroupRosterApply::Applied)
    );
    assert_eq!(registry.receivers.len(), 1);

    let completed = update(
        5,
        vec![
            device("100001", 1, 1),
            device("200002", 2, 2),
            device("300003", 3, 3),
        ],
    );
    assert_eq!(
        registry.apply_group_update(&completed),
        Ok(GroupRosterApply::Applied),
        "the device that gained its PID gets a receiver"
    );
    assert_eq!(registry.receivers.len(), 2);
    assert_eq!(
        registry.apply_group_update(&completed),
        Ok(GroupRosterApply::Stale),
        "a repeat completes nothing"
    );
    assert_eq!(
        registry.apply_group_update(&update(
            5,
            vec![
                device("100001", 1, 1),
                device("200002", 2, 9),
                device("300003", 3, 3),
                device("400004", 4, 4),
            ],
        )),
        Ok(GroupRosterApply::Stale),
        "a same-transaction PID change is not a completion"
    );
    assert_eq!(
        registry.apply_group_update(&update(
            5,
            vec![
                device("100001", 1, 1),
                device("200002", 2, 2),
                device("300003", 3, 3),
                device("400004", 4, 4),
            ],
        )),
        Ok(GroupRosterApply::Stale),
        "a device the roster never named is a membership change, not a completion"
    );
    assert_eq!(registry.receivers.len(), 2);
}

#[test]
fn device_pid_change_rebuilds_its_receive_session() {
    let epoch = crate::types::byte_roles::GroupEpochKey::from_vec(vec![0x25; 32]);
    let alice = Jid::new("200002", Server::Lid).with_device(2);
    let participants = vec![device("100001", 1, 1), device("200002", 2, 2)];
    let mut registry = registry();
    registry
        .apply_group_update(&update(1, participants.clone()))
        .expect("initial roster");
    registry
        .apply_raw_epoch(1, epoch.as_slice())
        .expect("initial epoch");

    let mut first_session = peer_sender(&epoch, &alice);
    assert!(
        registry
            .unprotect_audio(&first_session.protect_audio(&[0x50; 20]))
            .is_ok()
    );

    let mut migrated = participants;
    migrated[1].devices[0].pid = Some(9);
    registry
        .apply_group_update(&update(2, migrated))
        .expect("PID migration");

    let mut replacement_session = peer_sender(&epoch, &alice);
    assert!(
        registry
            .unprotect_audio(&replacement_session.protect_audio(&[0x51; 20]))
            .is_ok(),
        "a new PID must start with fresh ROC, replay, and depacketization state"
    );
}

#[test]
fn audio_only_roster_update_disables_retained_video_receiver() {
    let epoch = crate::types::byte_roles::GroupEpochKey::from_vec(vec![0x35; 32]);
    let alice = Jid::new("200002", Server::Lid).with_device(2);
    let participants = vec![device("100001", 1, 1), device("200002", 2, 2)];
    let mut registry = registry();
    registry
        .apply_group_update(&update(1, participants.clone()))
        .unwrap();
    registry.apply_raw_epoch(1, epoch.as_slice()).unwrap();
    let mut sender = peer_video_sender(&epoch, &alice);
    let access_unit = [0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21];
    let initial = sender.protect_video(&access_unit);
    assert!(
        initial
            .iter()
            .any(|packet| registry.unprotect_video(packet).is_some())
    );

    let mut audio_only = update(2, participants.clone());
    audio_only.media = "audio".to_string();
    registry.apply_group_update(&audio_only).unwrap();
    assert!(
        sender
            .protect_video(&access_unit)
            .iter()
            .all(|packet| registry.unprotect_video(packet).is_none()),
        "PT-97 must be dropped while the authoritative media mode is audio"
    );

    registry
        .apply_group_update(&update(3, participants))
        .unwrap();
    assert!(
        sender
            .protect_video(&access_unit)
            .iter()
            .any(|packet| registry.unprotect_video(packet).is_some()),
        "a later video roster may reactivate the retained receiver"
    );
}

#[test]
fn audio_downgrade_discards_partial_video_access_units() {
    let epoch = crate::types::byte_roles::GroupEpochKey::from_vec(vec![0x35; 32]);
    let alice = Jid::new("200002", Server::Lid).with_device(2);
    let participants = vec![device("100001", 1, 1), device("200002", 2, 2)];
    let mut registry = registry();
    registry
        .apply_group_update(&update(1, participants.clone()))
        .unwrap();
    registry.apply_raw_epoch(1, epoch.as_slice()).unwrap();
    let mut sender = peer_video_sender(&epoch, &alice);
    let mut fragmented = vec![0, 0, 0, 1, 0x65];
    fragmented.resize(3_005, 0x88);
    let packets = sender.protect_video(&fragmented);
    assert!(packets.len() > 1, "fixture must create a fragmented AU");
    for packet in &packets[..packets.len() - 1] {
        assert!(
            registry
                .unprotect_video(packet)
                .is_some_and(|video| video.access_units.is_empty())
        );
    }

    let mut audio_only = update(2, participants.clone());
    audio_only.media = "audio".to_string();
    registry.apply_group_update(&audio_only).unwrap();
    registry
        .apply_group_update(&update(3, participants))
        .unwrap();
    assert!(
        registry
            .unprotect_video(packets.last().unwrap())
            .is_some_and(|video| video.access_units.is_empty()),
        "reactivation must not complete an access unit retained before the downgrade"
    );

    let fresh = [0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21];
    assert!(
        sender.protect_video(&fresh).iter().any(|packet| registry
            .unprotect_video(packet)
            .is_some_and(|video| !video.access_units.is_empty())),
        "resetting the depacketizer must preserve the receiver's SRTP state"
    );
}

#[test]
fn duplicate_and_conflicting_epochs_are_distinguished() {
    let mut registry = registry();
    registry
        .apply_group_update(&update(5, vec![device("200002", 2, 2)]))
        .unwrap();
    assert_eq!(
        registry.apply_raw_epoch(5, &[0x11; 32]).unwrap(),
        GroupEpochApply::Installed
    );
    assert_eq!(
        registry.apply_raw_epoch(5, &[0x11; 32]).unwrap(),
        GroupEpochApply::Duplicate
    );
    assert_eq!(
        registry.apply_raw_epoch(5, &[0x22; 32]),
        Err(GroupMediaError::ConflictingEpoch)
    );
    assert_eq!(
        registry.apply_raw_epoch(4, &[0x33; 32]).unwrap(),
        GroupEpochApply::Stale
    );
}

#[test]
fn future_epoch_buffer_preserves_the_nearest_usable_transaction() {
    let mut registry = registry();
    for transaction in 100..100 + MAX_BUFFERED_EPOCHS as u32 {
        assert_eq!(
            registry
                .apply_raw_epoch(transaction, &[transaction as u8; 32])
                .unwrap(),
            GroupEpochApply::Buffered
        );
    }
    assert_eq!(
        registry.apply_raw_epoch(1, &[0x42; 32]).unwrap(),
        GroupEpochApply::Buffered
    );
    assert_eq!(registry.pending_epochs.len(), MAX_BUFFERED_EPOCHS);
    assert!(
        registry.pending_epochs.contains_key(&1),
        "a legitimate next epoch must displace the farthest speculative key"
    );
    assert!(
        !registry
            .pending_epochs
            .contains_key(&(100 + MAX_BUFFERED_EPOCHS as u32 - 1))
    );
    registry
        .apply_group_update(&update(1, vec![device("200002", 2, 2)]))
        .expect("next roster");
    assert_eq!(
        registry.installed_epoch_transaction(),
        Some(1),
        "far-future epochs must not suppress the next authoritative key"
    );
}

#[test]
fn video_routes_are_participant_specific_for_multiple_devices() {
    let epoch = crate::types::byte_roles::GroupEpochKey::from_vec(vec![0x57; 32]);
    let alice = Jid::new("200002", Server::Lid).with_device(2);
    let bob = Jid::new("300003", Server::Lid).with_device(3);
    let mut registry = registry();
    registry
        .apply_group_update(&update(
            1,
            vec![
                device("100001", 1, 1),
                device("200002", 2, 2),
                device("300003", 3, 3),
            ],
        ))
        .unwrap();
    registry.apply_raw_epoch(1, epoch.as_slice()).unwrap();

    let access_unit = [0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21];
    for peer in [&alice, &bob] {
        let packets = peer_video_sender(&epoch, peer).protect_video(&access_unit);
        let decoded = packets
            .iter()
            .find_map(|packet| registry.unprotect_video(packet))
            .expect("participant video packet");
        assert_eq!(decoded.device_jid, *peer);
        assert_eq!(decoded.access_units.len(), 1);
        assert_eq!(decoded.access_units[0].0, decoded.header.timestamp);
        assert_eq!(decoded.access_units[0].1, access_unit);
    }
}

#[test]
fn pid_migration_rule_is_shared_by_receiver_and_mixer_updates() {
    assert!(!pid_migrated(None, None));
    assert!(!pid_migrated(None, Some(7)));
    assert!(!pid_migrated(Some(7), Some(7)));
    assert!(pid_migrated(Some(7), Some(8)));
    assert!(pid_migrated(Some(7), None));
}

#[test]
fn group_local_device_compares_phone_numbers_and_lids_in_their_own_namespace() {
    use crate::types::group_call::{GroupCallDevice, GroupCallParticipant};

    let local = Jid::new("15550001111", Server::Lid).with_device(1);
    let participant = |jid: Jid, pn: Option<Jid>, device: Jid| GroupCallParticipant {
        jid,
        pn,
        state: Some("connected".to_string()),
        participant_type: None,
        error: None,
        devices: vec![GroupCallDevice {
            jid: device,
            platform: None,
            pid: Some(3),
            capability_version: None,
            capability: Vec::new(),
        }],
    };
    let is_local = |p: &GroupCallParticipant| group_device_is_local(p, &p.devices[0], &local);

    // Our own LID device.
    let own = participant(local.to_non_ad(), None, local.clone());
    assert!(is_local(&own));

    // Our LID participant with our device listed under its PN alias.
    let own_pn = Jid::new("12025550111", Server::Pn);
    let own_alias = participant(
        local.to_non_ad(),
        Some(own_pn.clone()),
        own_pn.with_device(1),
    );
    assert!(is_local(&own_alias));

    // Another device of our account is not this device.
    let own_other_device = participant(local.to_non_ad(), None, local.with_device(2));
    assert!(!is_local(&own_other_device));

    // A peer whose phone number has the digits of our LID is not us.
    let peer_lid = Jid::new("200000000000002", Server::Lid);
    let colliding_pn = Jid::new("15550001111", Server::Pn);
    let peer_by_pn = participant(
        peer_lid.clone(),
        Some(colliding_pn.clone()),
        colliding_pn.with_device(1),
    );
    assert!(!is_local(&peer_by_pn));

    // A peer whose participant JID is a phone number with the digits of our LID is not us.
    let peer_pn_jid = participant(colliding_pn.clone(), None, colliding_pn.with_device(1));
    assert!(!is_local(&peer_pn_jid));

    // When we are addressed by phone number, our PN alias identifies us.
    let local_pn = own_pn.clone().with_device(1);
    assert!(group_device_is_local(
        &own_alias,
        &own_alias.devices[0],
        &local_pn
    ));

    // A peer whose LID has the digits of our phone number is not us either.
    let colliding_lid = Jid::new("12025550111", Server::Lid);
    let peer_by_lid = participant(colliding_lid.clone(), None, colliding_lid.with_device(1));
    assert!(!group_device_is_local(
        &peer_by_lid,
        &peer_by_lid.devices[0],
        &local_pn
    ));

    // A device listed under our participant must still belong to that participant.
    let mismatched = participant(local.to_non_ad(), None, colliding_pn.with_device(1));
    assert!(!is_local(&mismatched));
}
