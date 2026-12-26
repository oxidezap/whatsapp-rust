use super::*;
use crate::voip::e2e_srtp::SRTCP_AUTH_TAG_LEN;
use crate::voip::warp::WARP_MI_TAG_LEN;
use wacore_binary::{Jid, Server};

fn peer() -> Jid {
    Jid::new("222222222222222", Server::Lid)
}
fn creator() -> Jid {
    Jid::new("111111111111111", Server::Lid).with_device(1)
}

#[test]
fn outgoing_lifecycle() {
    let mut s = CallSession::new_outgoing("CID", peer(), creator());
    assert_eq!(s.phase(), CallPhase::Idle);
    assert!(s.transition_to(CallPhase::Calling));
    assert!(s.transition_to(CallPhase::Ringing));
    assert!(s.transition_to(CallPhase::Connecting));
    assert!(s.transition_to(CallPhase::Active));
    assert!(s.is_active());
    // Illegal jump is rejected.
    assert!(!s.transition_to(CallPhase::Calling));
    assert!(s.transition_to(CallPhase::Ended));
    assert!(s.is_ended());
    // Nothing advances after Ended.
    assert!(!s.transition_to(CallPhase::Active));
}

#[test]
fn incoming_starts_ringing_and_cannot_call() {
    let mut s = CallSession::new_incoming("CID", peer(), creator());
    assert_eq!(s.phase(), CallPhase::Ringing);
    // Incoming can't go to Calling.
    assert!(!s.transition_to(CallPhase::Calling));
    assert!(s.transition_to(CallPhase::Connecting));
    assert!(s.transition_to(CallPhase::Active));
}

#[test]
fn call_link_waiting_room_advances_to_connecting_but_not_back() {
    let mut session = CallSession::new_outgoing("LINK", peer(), creator());
    assert!(session.transition_to(CallPhase::Calling));
    assert!(session.transition_to(CallPhase::WaitingRoom));
    assert!(session.transition_to(CallPhase::Connecting));
    assert!(!session.transition_to(CallPhase::WaitingRoom));
}

#[test]
fn forward_progress_may_skip_phases_but_not_go_backward() {
    // An accepted outgoing call commonly skips Ringing (Calling -> Connecting) and an immediate
    // accept can reach Active directly. Both are forward progress and must be allowed.
    let mut s = CallSession::new_outgoing("CID", peer(), creator());
    assert!(s.transition_to(CallPhase::Calling));
    assert!(
        s.transition_to(CallPhase::Connecting),
        "Calling->Connecting (ringing skipped) must be allowed"
    );
    assert!(s.transition_to(CallPhase::Active));

    let mut s2 = CallSession::new_outgoing("CID2", peer(), creator());
    assert!(s2.transition_to(CallPhase::Calling));
    assert!(
        s2.transition_to(CallPhase::Active),
        "Calling->Active (immediate accept) must be allowed"
    );

    // Idle still leaves only to Calling (outgoing), and backward moves stay rejected.
    let mut s3 = CallSession::new_outgoing("CID3", peer(), creator());
    assert!(
        !s3.transition_to(CallPhase::Connecting),
        "Idle cannot skip straight to Connecting"
    );
    assert!(s3.transition_to(CallPhase::Calling));
    assert!(s3.transition_to(CallPhase::Active));
    assert!(
        !s3.transition_to(CallPhase::Connecting),
        "no backward Active->Connecting"
    );
    assert!(
        !s3.transition_to(CallPhase::Ringing),
        "no backward Active->Ringing"
    );
}

#[test]
fn media_pipeline_round_trips_composition() {
    // Same LID both directions so the loopback exercises header+crypt+tag stitching. This
    // cannot catch a send/recv direction inversion (the scheme is symmetric between two
    // equally-configured peers); `protect_uses_self_lid_for_send` guards that.
    let call_key = CallKey::from_vec((0u8..32).collect());
    let lid = "222222222222222:0@lid";
    let params = MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: lid,
        peer_lid: lid,
        ssrc: 0x12345678,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    };
    let mut tx = MediaPipeline::new(&params).unwrap();
    let mut rx = MediaPipeline::new(&params).unwrap();

    let opus = vec![0x48u8, 0x11, 0x22, 0x33, 0x44, 0x55];
    let packet = tx.protect_audio(&opus);
    // First packet: seq=1 gives roc=0.
    let (header, payload) = rx.unprotect_audio(&packet).unwrap();
    assert_eq!(header.sequence_number, 1);
    assert_eq!(header.ssrc, 0x12345678);
    assert_eq!(header.payload_type, 120);
    assert_eq!(payload, opus);
}

#[test]
fn protect_uses_self_lid_for_send() {
    // The outbound keystream must be keyed by our *self* LID (the sender's id) so a real
    // WhatsApp peer, which derives its recv keys from our LID, can decrypt us. An inversion
    // back to the peer LID would re-key this body and break interop (was the garbled-audio /
    // reconnect bug). Round-trip tests can't see this; pinning the ciphertext can.
    let call_key = CallKey::from_vec((0u8..32).collect());
    let self_lid = "111111111111111:0@lid";
    let peer_lid = "222222222222222:0@lid";
    let ssrc = 0x12345678u32;
    let mut pipe = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid,
        peer_lid,
        ssrc,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    })
    .unwrap();
    let opus = vec![0x10u8, 0x21, 0x32, 0x43];
    let packet = pipe.protect_audio(&opus);

    let without_tag = &packet[..packet.len() - WARP_MI_TAG_LEN];
    let header_len = rtp_header_byte_length(without_tag).unwrap();
    let body = &without_tag[header_len..];
    // First packet is seq=1, roc=0.
    let expect = crypt_payload(
        &derive_e2e_keys(&call_key, self_lid).unwrap(),
        ssrc,
        1,
        0,
        &opus,
    );
    assert_eq!(
        body,
        expect.as_slice(),
        "send must encrypt under the self LID"
    );
    // And NOT under the peer LID (the inverted form).
    let inverted = crypt_payload(
        &derive_e2e_keys(&call_key, peer_lid).unwrap(),
        ssrc,
        1,
        0,
        &opus,
    );
    assert_ne!(body, inverted.as_slice());
}

#[test]
fn recv_uses_peer_lid_for_recv() {
    // The recv keystream must be keyed by the PEER's LID: a real peer encrypts under its own
    // (self) LID, which is our peer LID. A round-trip test can't catch a recv-direction key
    // inversion because the scheme is symmetric; this pins the direction.
    let call_key = CallKey::from_vec((0u8..32).collect());
    let self_lid = "111111111111111:0@lid";
    let peer_lid = "222222222222222:0@lid";
    let ssrc = 0x12345678u32;

    // Our recv pipe (keys self=self_lid / peer=peer_lid).
    let mut us = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid,
        peer_lid,
        ssrc,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    })
    .unwrap();
    // The peer's send pipe is OUR mirror: its self LID is our peer LID.
    let mut peer_tx = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: peer_lid,
        peer_lid: self_lid,
        ssrc,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    })
    .unwrap();

    let opus = vec![0x48u8, 0x01, 0x02, 0x03, 0x04, 0x05];
    let from_peer = peer_tx.protect_audio(&opus);
    let (_, recovered) = us
        .unprotect_audio(&from_peer)
        .expect("peer packet must decrypt under our recv (peer-LID) keys");
    assert_eq!(recovered, opus, "recv must use the peer-LID keystream");

    // A packet a mis-keyed peer would send under OUR self LID must NOT recover: that proves the
    // recv side is not silently keyed by the self LID.
    let mut self_keyed_tx = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid,
        peer_lid,
        ssrc,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    })
    .unwrap();
    let wrong = self_keyed_tx.protect_audio(&opus);
    let mut us2 = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid,
        peer_lid,
        ssrc,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    })
    .unwrap();
    assert!(
        us2.unprotect_audio(&wrong).is_none(),
        "recv must reject a self-LID-keyed packet (its MI tag fails to authenticate)"
    );
}

// The recv keystream is HKDF'd over the FULL peer LID INCLUDING the device suffix, so the caller
// must key its recv path to the device that ANSWERS, not the base/dialed LID. A multi-device callee
// whose companion (e.g. `:2`) answers sends under `derive(self=...:2)`; if the caller still keys
// recv from the base `...:0` (the dialed LID), every inbound frame decrypts to garbage. This is the
// rust↔rust "choppy audio" root cause (an Android phone answers from `:0`, so it never tripped).
#[test]
fn recv_keys_must_match_the_answering_device_lid() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let caller = "111111111111111:0@lid";
    let callee_base = "222222222222222:0@lid";
    let callee_answering = "222222222222222:2@lid"; // the companion that actually answered
    let ssrc = 0x12345678;
    let opus = vec![0x50u8, 0x11, 0x22, 0x33, 0x44, 0x55];

    // The answering companion's send pipe: self = its OWN device LID `:2`.
    let mut answerer_tx = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: callee_answering,
        peer_lid: caller,
        ssrc,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    })
    .unwrap();
    let from_answerer = answerer_tx.protect_audio(&opus);

    // Wrong keying: caller keys recv from the dialed BASE LID `:0`. The frame's
    // MI tag (keyed by the answering device) fails to authenticate, so it's rejected.
    let mut caller_base = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: caller,
        peer_lid: callee_base,
        ssrc,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    })
    .unwrap();
    assert!(
        caller_base.unprotect_audio(&from_answerer).is_none(),
        "base-LID recv keys must reject a companion-device-keyed frame"
    );

    // FIX: caller keys recv from the ANSWERING device LID `:2` -> recovers cleanly.
    let mut caller_fixed = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: caller,
        peer_lid: callee_answering,
        ssrc,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    })
    .unwrap();
    let (_, recovered) = caller_fixed.unprotect_audio(&from_answerer).unwrap();
    assert_eq!(
        recovered, opus,
        "recv keys derived from the answering device LID must recover the frame"
    );
}

// The fix: `rekey_recv` switches the caller's recv keys from the base LID to the answering device,
// so a companion's frames that decrypted to garbage start decrypting cleanly. Also asserts send keys
// are untouched (the round-trip the OTHER way still works after a rekey).
#[test]
fn rekey_recv_recovers_companion_keyed_frame() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let caller = "111111111111111:0@lid";
    let callee_base = "222222222222222:0@lid";
    let callee_answering = "222222222222222:2@lid";
    let ssrc = 0x12345678;
    let opus = vec![0x50u8, 0x11, 0x22, 0x33, 0x44, 0x55];

    // The companion that answers keys its send by its OWN device LID.
    let mut answerer_tx = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: callee_answering,
        peer_lid: caller,
        ssrc,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    })
    .unwrap();

    // Caller starts keyed to the dialed BASE LID (the bug state): the companion
    // frame's MI tag doesn't authenticate under the base-LID recv keys -> rejected.
    let mut caller_pipe = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: caller,
        peer_lid: callee_base,
        ssrc,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    })
    .unwrap();
    let frame1 = answerer_tx.protect_audio(&opus);
    assert!(
        caller_pipe.unprotect_audio(&frame1).is_none(),
        "pre-rekey: a companion-keyed frame is rejected"
    );

    // Rekey to the answering device; a subsequent frame now recovers cleanly.
    assert!(caller_pipe.rekey_recv(&call_key, callee_answering));
    let frame2 = answerer_tx.protect_audio(&opus);
    let (_, recovered) = caller_pipe.unprotect_audio(&frame2).unwrap();
    assert_eq!(
        recovered, opus,
        "post-rekey: the companion's frames decrypt"
    );

    // Send keys were not touched: our outbound still round-trips to a peer keyed on us.
    let mut peer_rx = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: callee_answering,
        peer_lid: caller,
        ssrc,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    })
    .unwrap();
    let ours = caller_pipe.protect_audio(&opus);
    let (_, got) = peer_rx.unprotect_audio(&ours).unwrap();
    assert_eq!(got, opus, "rekey_recv must not disturb send keys");
}

// An unauthenticated packet (bad WARP MI tag — an on-path relay can't forge it
// without the SRTP auth key) is rejected and must NOT fold the recv rollover
// counter, so a following legit frame still decrypts (RFC 3711 §3.3.1).
#[test]
fn forged_packet_is_rejected_and_does_not_desync_roc() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let ssrc = 0x0BADF00D;
    let opus = vec![0x50u8, 1, 2, 3, 4, 5, 6, 7];

    let params = |self_lid, peer_lid| MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid,
        peer_lid,
        ssrc,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    };
    let mut tx = MediaPipeline::new(&params(a, b)).unwrap();
    let mut rx = MediaPipeline::new(&params(b, a)).unwrap();

    // Legit frame seeds the recv tracker and decrypts cleanly.
    let f0 = tx.protect_audio(&opus);
    assert_eq!(rx.unprotect_audio(&f0).unwrap().1, opus);
    let base_seq = u16::from_be_bytes([f0[2], f0[3]]);

    // Forge a far-AHEAD packet: rewrite the RTP sequence field (bytes 2..4) to a
    // forward jump the pre-fix guess_roc would have folded into s_l. The rewrite
    // also invalidates the MI tag, so authentication rejects the packet.
    let mut forged = tx.protect_audio(&opus);
    forged[2..4].copy_from_slice(&base_seq.wrapping_add(0x4000).to_be_bytes());
    assert!(
        rx.unprotect_audio(&forged).is_none(),
        "an unauthenticated far-ahead packet must be rejected, not fold the ROC"
    );

    // The rejected packet left the recv tracker untouched, so a subsequent legit
    // frame still decrypts. (The exact roc-bump staircase is pinned by
    // e2e_srtp::unauthenticated_staircase_cannot_advance_roc_without_commit.)
    let f2 = tx.protect_audio(&opus);
    assert_eq!(
        rx.unprotect_audio(&f2).unwrap().1,
        opus,
        "recv keystream survives an injected forged packet"
    );
}

// A relay-advertised non-4 WARP MI tag length must round-trip: the tag the sender appends and the
// bytes the receiver strips must agree, or all inbound media silently fails to decode. Threads a
// configurable length through both pipelines and proves a payload survives at 6 and at the default 4.
#[test]
fn rejects_out_of_range_warp_mi_tag_len() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let lid = "222222222222222:0@lid";
    let params = |tag_len| MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: lid,
        peer_lid: lid,
        ssrc: 0x12345678,
        samples_per_packet: 960,
        warp_mi_tag_len: tag_len,
    };
    // The tag is a prefix of a 20-byte HMAC-SHA1 digest, so a longer one cannot exist and a
    // zero-length one would authenticate every packet. Rejecting both here is what keeps
    // `append_warp_mi_tag_in_place`'s clamp unreachable from a built pipeline.
    assert!(MediaPipeline::new(&params(21)).is_none());
    assert!(MediaPipeline::new(&params(0)).is_none());
    assert!(MediaPipeline::new(&params(WARP_MI_TAG_LEN)).is_some());
    assert!(MediaPipeline::new(&params(20)).is_some());

    // The video pipeline shares the tag helpers, so it has to reject the same range --
    // otherwise the audio guard alone would leave the send-side clamp reachable.
    let video = |tag_len| VideoPipelineParams {
        warp_mi_tag_len: tag_len,
        ..video_params(&call_key, lid, lid)
    };
    assert!(VideoPipeline::new(&video(21)).is_none());
    assert!(VideoPipeline::new(&video(0)).is_none());
    assert!(VideoPipeline::new(&video(WARP_MI_TAG_LEN)).is_some());
    assert!(VideoPipeline::new(&video(20)).is_some());
}

// Our video FEC authenticates under the keys the peer reads all our streams with, on its own
// stream, and what it carries rebuilds a lost video packet exactly as it was protected.
// The receiving half: a packet lost from a picture is rebuilt from the repair packets that
// follow it, and the picture comes out exactly as a lossless receiver assembles it.
#[test]
fn a_held_receiver_rebuilds_a_lost_packet_from_the_peers_repair() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let me = "111111111111111:0@lid";
    let peer = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&call_key, me, peer)).unwrap();
    tx.configure_fec(0x0bad_f00d, VideoFecConfig::default());
    let mut rx_media = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: peer,
        peer_lid: me,
        ssrc: 0x0102_0304,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    })
    .unwrap();
    let mut lossless = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();
    let mut held = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();

    let mut packets = tx.protect_video(&video_au(20_000));
    packets.extend(tx.protect_video(&video_au(20_000)));
    let mut expected = Vec::new();
    let mut rebuilt = Vec::new();
    let mut video_seen = 0;
    for (now, packet) in (0u64..).zip(&packets) {
        if packet[1] & 0x7f == RTP_PAYLOAD_TYPE_VIDEO_FEC {
            let (_, payload) = rx_media.unprotect_auxiliary(packet).unwrap();
            rebuilt.extend(held.repair_video(&payload, now).0);
            continue;
        }
        expected.extend(lossless.unprotect_video_packet_split(packet).unwrap().1);
        video_seen += 1;
        if video_seen == 3 {
            continue; // lost on the way
        }
        rebuilt.extend(held.unprotect_video_packet_held(packet, now).unwrap().1);
    }
    assert!(!expected.is_empty());
    assert_eq!(rebuilt, expected);
    let stats = held.take_reassembly_stats().fec;
    assert_eq!(stats.packets_recovered, 1);
    assert_eq!(stats.gaps_skipped, 0);
}

// A packet rebuilt behind a second gap is still held for ordered release, but reception
// statistics need its metadata at reconstruction time. Waiting for release makes the next
// report count a received packet as lost.
#[test]
fn recovered_video_metadata_is_available_before_ordered_release() {
    use crate::voip::fec::encode_fec_payload;
    use crate::voip::rtp::received_payload_len;

    let call_key = CallKey::from_vec((0u8..32).collect());
    let me = "111111111111111:0@lid";
    let peer = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&call_key, me, peer)).unwrap();
    let mut rx = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();
    let mut plain_rx = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();

    let packets = tx.protect_video(&video_au(20_000));
    assert!(packets.len() >= 5, "the AU must span at least five packets");
    let mut plaintexts = Vec::new();
    for packet in &packets {
        let (_, payload) = plain_rx.unprotect_without_picture(packet).unwrap();
        let header_len = rtp_header_byte_length(packet).unwrap();
        let mut plain = packet[..header_len].to_vec();
        plain.extend_from_slice(&payload);
        plaintexts.push(plain);
    }
    let sequence = |index: usize| parse_rtp_header(&packets[index]).unwrap().sequence_number;

    rx.unprotect_video_packet_held(&packets[0], 0).unwrap();
    // Packets 1 and 2 are missing. Packets 3 and 4 wait behind them.
    rx.unprotect_video_packet_held(&packets[3], 10).unwrap();
    rx.unprotect_video_packet_held(&packets[4], 11).unwrap();
    assert!(rx.take_recovered_video_packets().is_empty());

    let repair = encode_fec_payload(&[&plaintexts[2], &plaintexts[3], &plaintexts[4]]).unwrap();
    let completed = rx.repair_video(&repair, 20).0;
    assert!(
        completed.is_empty(),
        "packet 2 waits behind missing packet 1"
    );

    let recovered = rx.take_recovered_video_packets();
    assert_eq!(recovered.len(), 1, "packet 2 counts when it is rebuilt");
    assert_eq!(recovered[0].sequence_number, sequence(2));
    assert_eq!(
        recovered[0].ssrc,
        parse_rtp_header(&plaintexts[2]).unwrap().ssrc
    );
    let header_len = rtp_header_byte_length(&plaintexts[2]).unwrap();
    assert_eq!(
        recovered[0].payload_bytes,
        received_payload_len(&plaintexts[2], &plaintexts[2][header_len..])
    );

    // Packet 1 arriving releases packets 1 to 4. Packet 2 must not count again.
    rx.unprotect_video_packet_held(&packets[1], 30).unwrap();
    assert!(rx.take_recovered_video_packets().is_empty());
    assert_eq!(rx.take_reassembly_stats().fec.packets_recovered, 1);
}

// A repair short of two packets waits in pending. The late original that completes its group
// rebuilds the other missing packet during that arrival, and the rebuilt packet still waits
// behind packet 1. Its metadata is taken at that reconstruction, not at release.
#[test]
fn recovered_video_metadata_is_taken_when_a_late_original_enables_a_pending_repair() {
    use crate::voip::fec::encode_fec_payload;
    use crate::voip::rtp::received_payload_len;

    let call_key = CallKey::from_vec((0u8..32).collect());
    let me = "111111111111111:0@lid";
    let peer = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&call_key, me, peer)).unwrap();
    let mut rx = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();
    let mut plain_rx = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();

    let packets = tx.protect_video(&video_au(30_000));
    assert!(packets.len() >= 6, "the AU must span at least six packets");
    let mut plaintexts = Vec::new();
    for packet in &packets {
        let (_, payload) = plain_rx.unprotect_without_picture(packet).unwrap();
        let header_len = rtp_header_byte_length(packet).unwrap();
        let mut plain = packet[..header_len].to_vec();
        plain.extend_from_slice(&payload);
        plaintexts.push(plain);
    }
    let sequence = |index: usize| parse_rtp_header(&packets[index]).unwrap().sequence_number;

    rx.unprotect_video_packet_held(&packets[0], 0).unwrap();
    // Packets 1, 2 and 5 are missing. Packets 3 and 4 wait behind them.
    rx.unprotect_video_packet_held(&packets[3], 10).unwrap();
    rx.unprotect_video_packet_held(&packets[4], 11).unwrap();

    let repair = encode_fec_payload(&[
        &plaintexts[2],
        &plaintexts[3],
        &plaintexts[4],
        &plaintexts[5],
    ])
    .unwrap();
    assert!(rx.repair_video(&repair, 20).0.is_empty());
    assert!(rx.take_recovered_video_packets().is_empty());

    // Packet 5 arriving enables the pending repair to rebuild packet 2.
    rx.unprotect_video_packet_held(&packets[5], 30).unwrap();

    let recovered = rx.take_recovered_video_packets();
    assert_eq!(recovered.len(), 1, "packet 2 counts when it is rebuilt");
    assert_eq!(recovered[0].sequence_number, sequence(2));
    assert_eq!(
        recovered[0].ssrc,
        parse_rtp_header(&plaintexts[2]).unwrap().ssrc
    );
    let header_len = rtp_header_byte_length(&plaintexts[2]).unwrap();
    assert_eq!(
        recovered[0].payload_bytes,
        received_payload_len(&plaintexts[2], &plaintexts[2][header_len..])
    );

    // Packet 1 arriving releases packets 1 to 5. Packet 2 must not count again.
    rx.unprotect_video_packet_held(&packets[1], 40).unwrap();
    assert!(rx.take_recovered_video_packets().is_empty());
    assert_eq!(rx.take_reassembly_stats().fec.packets_recovered, 1);
}

// Packets of a multi-slice picture arrive out of order -- its marker before slices sent
// ahead of it, and the next picture's first packet before this one's last -- within the hold.
// The picture still comes out whole, once, and the next one after it: no late slice is
// discarded as belonging to a picture already completed.
#[test]
fn a_held_receiver_keeps_reordered_slices_of_a_multislice_picture() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let me = "111111111111111:0@lid";
    let peer = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&call_key, me, peer)).unwrap();
    let mut rx = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();
    // Three slices of one P picture, the middle one fragmented, then a one-slice picture.
    let slice = |first_mb: u8, len: usize| {
        let mut nal = vec![0x41, first_mb];
        nal.extend((0..len).map(|i| (i % 251) as u8 | 1));
        nal
    };
    let annex_b = |nals: &[Vec<u8>]| {
        nals.iter()
            .flat_map(|nal| [&[0, 0, 0, 1][..], nal].concat())
            .collect::<Vec<u8>>()
    };
    // `first_mb_in_slice` 0, 1 and 2.
    let picture = annex_b(&[slice(0x80, 300), slice(0x40, 3_000), slice(0x60, 300)]);
    let next = annex_b(&[slice(0x80, 200)]);
    // A picture before them, in order, so the stream is under way.
    let before = annex_b(&[slice(0x80, 100)]);
    let mut completed = Vec::new();
    for packet in tx.protect_video(&before) {
        let (_, aus, _, _) = rx.unprotect_video_packet_held(&packet, 0).unwrap();
        completed.extend(aus.into_iter().map(|(_, au, _)| au));
    }
    let mut packets = tx.protect_video(&picture);
    assert!(packets.len() >= 5, "the middle slice spans FU-A fragments");
    let last = packets.len() - 1;
    packets.extend(tx.protect_video(&next));
    // Marker first, then the rest of the picture backwards, with the next picture's packet
    // ahead of the picture's first.
    let mut order: Vec<usize> = (0..=last).rev().collect();
    order.insert(last, last + 1);
    for (now, index) in (0u64..).zip(order) {
        completed.extend(
            rx.unprotect_video_packet_held(&packets[index], now * 5)
                .unwrap()
                .1
                .into_iter()
                .map(|(_, au, _)| au),
        );
    }
    assert_eq!(completed, [before, picture, next]);
    let stats = rx.take_reassembly_stats();
    assert_eq!(stats.depacketizer.packets_completed_timestamp, 0);
    assert_eq!(stats.depacketizer.packets_stale_timestamp, 0);
    assert_eq!(stats.fec.gaps_skipped, 0);
}

// A received carrier's audio went out when it arrived; a rebuilt one's never did, and is
// handed over from reassembly instead.
#[test]
fn audio_on_a_rebuilt_carrier_is_handed_over() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let mut rx = VideoPipeline::new(&video_params(
        &call_key,
        "222222222222222:0@lid",
        "111111111111111:0@lid",
    ))
    .unwrap();
    use crate::voip::rtp::RTP_PAYLOAD_TYPE_H264;
    let media = [0x41, 1, 2, 3];
    let audio = [0x80, 120, 0, 9, 0, 0, 0, 1, 0, 0, 0, 2, 0xf8, 0xff];
    // 0xdebe with one word: the audio piggyback element, naming where the audio starts.
    let mut carrier = vec![
        0x90,
        RTP_PAYLOAD_TYPE_H264,
        0,
        7,
        0,
        0,
        0x23,
        0x28,
        0,
        0,
        0,
        5,
    ];
    carrier.extend_from_slice(&[0xde, 0xbe, 0, 1, 0x71, 0, media.len() as u8, 0]);
    carrier.extend_from_slice(&media);
    carrier.extend_from_slice(&audio);
    rx.reassemble(vec![Released {
        packet: carrier.clone(),
        rebuilt: false,
    }]);
    assert!(rx.take_recovered_audio().is_empty());
    rx.reassemble(vec![Released {
        packet: carrier,
        rebuilt: true,
    }]);
    assert_eq!(rx.take_recovered_audio(), vec![audio.to_vec()]);
}

#[test]
fn video_fec_authenticates_on_its_own_stream_and_rebuilds_a_lost_packet() {
    use crate::voip::fec::{FecHeader, recover_packet};

    let call_key = CallKey::from_vec((0u8..32).collect());
    let me = "111111111111111:0@lid";
    let peer = "222222222222222:0@lid";
    let fec_ssrc = 0x0bad_f00d;
    let mut tx = VideoPipeline::new(&video_params(&call_key, me, peer)).unwrap();
    tx.configure_fec(fec_ssrc, VideoFecConfig::default());
    assert_eq!(tx.fec_ssrc(), Some(fec_ssrc));
    // The peer's side: its audio pipeline reads our auxiliary streams, its video ours.
    let mut rx_media = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: peer,
        peer_lid: me,
        ssrc: 0x0102_0304,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    })
    .unwrap();
    let mut rx_video = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();

    let packets = tx.protect_video(&video_au(20_000));
    let mut plaintexts = Vec::new();
    let mut repairs = Vec::new();
    for packet in &packets {
        if packet[1] & 0x7f == RTP_PAYLOAD_TYPE_VIDEO_FEC {
            let (header, payload) = rx_media
                .unprotect_auxiliary(packet)
                .expect("FEC authenticates under our send keys");
            assert_eq!(header.ssrc, fec_ssrc);
            assert!(header.marker);
            assert_eq!(
                Some(header.timestamp),
                plaintexts
                    .last()
                    .map(|p: &Vec<u8>| parse_rtp_header(p).unwrap().timestamp),
                "the timestamp of the packet it follows"
            );
            assert_eq!(
                rtp_header_byte_length(packet),
                Some(28),
                "the video's header extension, as WhatsApp's FEC carries it"
            );
            repairs.push(payload);
        } else {
            let (_, payload) = rx_video
                .unprotect_without_picture(packet)
                .expect("video authenticates");
            let header_len = rtp_header_byte_length(packet).unwrap();
            let mut plain = packet[..header_len].to_vec();
            plain.extend_from_slice(&payload);
            plaintexts.push(plain);
        }
    }
    // A picture too large for one span of sixteen: whole spans, two interleaved groups each,
    // and the rest carried over to the next picture.
    let spans = plaintexts.len() / 16;
    assert!(spans >= 1 && plaintexts.len() % 16 != 0);
    assert_eq!(repairs.len(), 2 * spans);
    let mut protected = std::collections::HashSet::new();
    for (index, repair) in repairs.iter().enumerate() {
        let (header, _) = FecHeader::parse(repair).unwrap();
        assert_eq!(header.protected_ssrc, tx.send_ssrc());
        let members: Vec<u16> = header.protected().collect();
        assert!(
            members
                .windows(2)
                .all(|pair| pair[1].wrapping_sub(pair[0]) == 2),
            "an interleaved group's members are two apart"
        );
        let group: Vec<&Vec<u8>> = plaintexts
            .iter()
            .filter(|p| members.contains(&parse_rtp_header(p).unwrap().sequence_number))
            .collect();
        assert_eq!(group.len(), members.len());
        for sequence in &members {
            assert!(protected.insert(*sequence), "{sequence} protected twice");
        }
        // Lose a different packet of each group.
        let lost = index % group.len();
        let received: Vec<&[u8]> = group
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != lost)
            .map(|(_, p)| p.as_slice())
            .collect();
        assert_eq!(
            recover_packet(repair, &received).as_deref(),
            Some(group[lost].as_slice()),
            "group {index}"
        );
    }
    assert_eq!(
        protected.len(),
        16 * spans,
        "every video packet of a closed span is protected once"
    );
}

#[test]
fn non_default_warp_mi_tag_len_round_trips() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let lid = "222222222222222:0@lid";
    let opus = vec![0x48u8, 0x11, 0x22, 0x33, 0x44, 0x55];

    for tag_len in [WARP_MI_TAG_LEN, 6] {
        let params = MediaPipelineParams {
            key_material: (&call_key).into(),
            self_lid: lid,
            peer_lid: lid,
            ssrc: 0x12345678,
            samples_per_packet: 960,
            warp_mi_tag_len: tag_len,
        };
        let mut tx = MediaPipeline::new(&params).unwrap();
        let mut rx = MediaPipeline::new(&params).unwrap();
        let packet = tx.protect_audio(&opus);
        let (_, payload) = rx
            .unprotect_audio(&packet)
            .unwrap_or_else(|| panic!("tag_len {tag_len} must round-trip"));
        assert_eq!(payload, opus, "tag_len {tag_len} payload must survive");
    }

    // A mismatched recv tag length strips the wrong byte count and corrupts the payload, which is
    // exactly the failure this config plumbing prevents.
    let base = MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: lid,
        peer_lid: lid,
        ssrc: 0x12345678,
        samples_per_packet: 960,
        warp_mi_tag_len: 6,
    };
    let mut tx = MediaPipeline::new(&base).unwrap();
    let mut rx = MediaPipeline::new(&MediaPipelineParams {
        warp_mi_tag_len: 4,
        ..base
    })
    .unwrap();
    let packet = tx.protect_audio(&opus);
    let mismatched = rx.unprotect_audio(&packet).map(|(_, p)| p);
    assert_ne!(
        mismatched.as_deref(),
        Some(opus.as_slice()),
        "a recv/send tag-length mismatch must NOT recover the payload"
    );
}

#[test]
fn srtcp_recv_rekeys_to_the_answering_device() {
    use crate::voip::rtcp::build_compact_rtcp_208;

    let call_key = CallKey::from_vec((0u8..32).collect());
    let caller = "111111111111111:0@lid";
    let callee_base = "222222222222222:0@lid";
    let callee_answering = "222222222222222:2@lid";
    let params = MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: caller,
        peer_lid: callee_base,
        ssrc: 0x0102_0304,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    };
    let mut caller_rx = MediaPipeline::new(&params).unwrap();
    let peer_ssrc = 0x1122_3344;
    let plain = build_compact_rtcp_208(peer_ssrc, params.ssrc);
    let peer_keys = derive_srtcp_keys(&call_key, callee_answering).unwrap();
    let protected = protect_srtcp(&peer_keys, peer_ssrc, 0, &plain);

    assert!(caller_rx.unprotect_rtcp(&protected).is_none());
    assert!(caller_rx.rekey_recv(&call_key, callee_answering));
    assert_eq!(
        caller_rx.unprotect_rtcp(&protected).as_deref(),
        Some(plain.as_slice())
    );
}

#[test]
fn group_epoch_rotates_rtp_and_srtcp_without_resetting_stream_counters() {
    let old_epoch = crate::types::byte_roles::GroupEpochKey::from_vec(vec![0x11; 32]);
    let new_epoch = crate::types::byte_roles::GroupEpochKey::from_vec(vec![0x22; 32]);
    let alice = "100001:1@lid";
    let bob = "200002:2@lid";
    let ssrc = 0x1234_5678;
    fn params<'a>(
        key: &'a crate::types::byte_roles::GroupEpochKey,
        self_lid: &'a str,
        peer_lid: &'a str,
        ssrc: u32,
    ) -> MediaPipelineParams<'a> {
        MediaPipelineParams {
            key_material: key.into(),
            self_lid,
            peer_lid,
            ssrc,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        }
    }
    let mut tx = MediaPipeline::new(&params(&old_epoch, alice, bob, ssrc)).unwrap();
    let mut rx = MediaPipeline::new(&params(&old_epoch, bob, alice, ssrc)).unwrap();
    let mut old_rx = MediaPipeline::new(&params(&old_epoch, bob, alice, ssrc)).unwrap();
    let payload = [0x50, 1, 2, 3, 4, 5, 6, 7];

    let before = tx.protect_audio(&payload);
    let before_header = parse_rtp_header(&before).unwrap();
    assert_eq!(rx.unprotect_audio(&before).unwrap().1, payload);
    assert!(
        rx.unprotect_audio(&before).is_none(),
        "an authenticated RTP packet must be delivered only once"
    );
    let first_rtcp = tx.audio_sender_report(1_000, 1_000, 16_000, None);
    assert!(rx.unprotect_rtcp(&first_rtcp).is_some());
    let first_index = u32::from_be_bytes(
        first_rtcp
            [first_rtcp.len() - SRTCP_AUTH_TAG_LEN - 4..first_rtcp.len() - SRTCP_AUTH_TAG_LEN]
            .try_into()
            .unwrap(),
    ) & 0x7fff_ffff;

    assert!(tx.rekey_send_from_raw(&new_epoch, alice));
    assert!(rx.rekey_recv_from_raw_preserving_roc(&new_epoch, alice));
    let mut reset_sender = MediaPipeline::new(&params(&new_epoch, alice, bob, ssrc)).unwrap();
    assert!(
        rx.unprotect_audio(&reset_sender.protect_audio(&[0x51; 8]))
            .is_none(),
        "an ordinary epoch rekey must preserve the authenticated RTP replay window"
    );
    let after = tx.protect_audio(&payload);
    let after_header = parse_rtp_header(&after).unwrap();
    assert_eq!(
        after_header.sequence_number,
        before_header.sequence_number.wrapping_add(1)
    );
    assert_eq!(
        after_header.timestamp,
        before_header.timestamp.wrapping_add(960)
    );
    assert_eq!(rx.unprotect_audio(&after).unwrap().1, payload);
    assert!(old_rx.unprotect_audio(&after).is_none());

    let second_rtcp = tx.audio_sender_report(2_000, 2_000, 16_000, None);
    assert!(rx.unprotect_rtcp(&second_rtcp).is_some());
    let second_index = u32::from_be_bytes(
        second_rtcp
            [second_rtcp.len() - SRTCP_AUTH_TAG_LEN - 4..second_rtcp.len() - SRTCP_AUTH_TAG_LEN]
            .try_into()
            .unwrap(),
    ) & 0x7fff_ffff;
    assert_eq!(second_index, first_index.wrapping_add(1));
}

#[test]
fn srtcp_replay_window_handles_reorder_and_index_wrap() {
    let mut window = SrtcpReplayWindow::default();
    assert!(window.accept(100));
    assert!(window.accept(102));
    assert!(window.accept(101));
    assert!(
        !window.accept(101),
        "a reordered packet is accepted only once"
    );
    assert!(window.accept(40), "the oldest in-window packet is accepted");
    assert!(
        !window.accept(38),
        "packets outside the 64-index window are stale"
    );

    let mut wrapping = SrtcpReplayWindow::default();
    assert!(wrapping.accept(0x7fff_fffe));
    assert!(wrapping.accept(0x7fff_ffff));
    assert!(wrapping.accept(0));
    assert!(wrapping.accept(1));
    assert!(!wrapping.accept(0x7fff_ffff));
}

#[test]
fn srtcp_replay_is_rejected_only_after_authentication() {
    use crate::voip::rtcp::build_compact_rtcp_208;

    let call_key = CallKey::from_vec((0u8..32).collect());
    let caller = "111111111111111:0@lid";
    let peer = "222222222222222:0@lid";
    let params = MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: caller,
        peer_lid: peer,
        ssrc: 0x0102_0304,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    };
    let mut receiver = MediaPipeline::new(&params).unwrap();
    let peer_keys = derive_srtcp_keys(&call_key, peer).unwrap();
    let sender = 0x1122_3344;
    let plain = build_compact_rtcp_208(sender, params.ssrc);
    let packet = |index| protect_srtcp(&peer_keys, sender, index, &plain);

    assert_eq!(
        receiver.unprotect_rtcp(&packet(5)).as_deref(),
        Some(&plain[..])
    );
    assert!(receiver.unprotect_rtcp(&packet(5)).is_none());

    let mut forged = packet(6);
    *forged.last_mut().unwrap() ^= 1;
    assert!(receiver.unprotect_rtcp(&forged).is_none());
    assert_eq!(
        receiver.unprotect_rtcp(&packet(6)).as_deref(),
        Some(&plain[..]),
        "a forged packet must not consume the authenticated index"
    );

    assert_eq!(
        receiver.unprotect_rtcp(&packet(8)).as_deref(),
        Some(&plain[..])
    );
    assert_eq!(
        receiver.unprotect_rtcp(&packet(7)).as_deref(),
        Some(&plain[..])
    );
    assert!(receiver.unprotect_rtcp(&packet(7)).is_none());
    assert_eq!(
        receiver.unprotect_rtcp(&packet(80)).as_deref(),
        Some(&plain[..])
    );
    assert!(receiver.unprotect_rtcp(&packet(10)).is_none());

    let other_sender = 0x5566_7788;
    let other_plain = build_compact_rtcp_208(other_sender, params.ssrc);
    let other = protect_srtcp(&peer_keys, other_sender, 5, &other_plain);
    assert_eq!(
        receiver.unprotect_rtcp(&other).as_deref(),
        Some(&other_plain[..]),
        "replay state is independent per sender SSRC"
    );
}

fn video_params<'a>(
    call_key: &'a CallKey,
    self_lid: &'a str,
    peer_lid: &'a str,
) -> VideoPipelineParams<'a> {
    VideoPipelineParams {
        key_material: call_key.into(),
        self_lid,
        peer_lid,
        ssrc: 0x0055_AA33,
        ts_stride: crate::voip::rtp::VIDEO_TS_STRIDE_15FPS,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    }
}

/// A synthetic Annex-B AU big enough to force FU-A fragmentation.
fn video_au(nal_len: usize) -> Vec<u8> {
    let mut au = vec![0, 0, 0, 1, 0x65];
    au.extend((0..nal_len).map(|i| (i % 251) as u8));
    au
}

// The report form follows transmission in the interval: silence sends an RR, any video sent
// sends an SR, and forcing sends an SR even in silence. The reception extension rides both
// forms at block offsets 24 (bytes) and 44 (rate).
#[test]
fn report_form_follows_transmission_in_the_interval() {
    use crate::voip::e2e_srtp::{derive_srtcp_keys, unprotect_srtcp};
    use crate::voip::rtcp::{RTCP_PT_RR, RTCP_PT_SR};

    let key = CallKey::from_vec((0..32).collect());
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
    let own_ssrc = tx.send_ssrc();
    let transport = derive_srtcp_keys(&key, a).unwrap();
    let report = RtcpReceptionReport {
        ssrc: 0x1234_5678,
        fraction_lost: 85,
        cumulative_lost: 1,
        extended_highest_sequence: 23,
        jitter: 0,
        last_sender_report: 0,
        delay_since_last_sender_report: 0,
        bytes_received: 100,
        receive_rate_bps: 9_940,
        session_bwe: 6_789,
    };
    let plain = |tx: &mut VideoPipeline, at: u64| {
        let protected = tx.video_sender_report(at, at, Some(&report));
        unprotect_srtcp(&transport, own_ssrc, &protected).unwrap().0
    };

    let silent = plain(&mut tx, 1_000);
    assert_eq!(silent[1], RTCP_PT_RR, "nothing sent yet");
    assert_eq!(silent.len(), 56 + 32, "RR block plus SDES");
    assert_eq!(silent[12], 85);
    assert_eq!(&silent[32..36], &100u32.to_be_bytes());
    assert_eq!(&silent[52..56], &9_940u32.to_be_bytes());
    tx.finish_video_report_interval();

    let _ = tx.protect_video(&video_au(100));
    let active = plain(&mut tx, 2_500);
    assert_eq!(active[1], RTCP_PT_SR, "video went out in this interval");
    assert_eq!(active.len(), 76 + 32, "SR block plus SDES");
    assert_eq!(&active[52..56], &100u32.to_be_bytes());
    assert_eq!(&active[72..76], &9_940u32.to_be_bytes());
    tx.finish_video_report_interval();

    let silent_again = plain(&mut tx, 4_000);
    assert_eq!(silent_again[1], RTCP_PT_RR, "the SR committed its TX total");
    tx.finish_video_report_interval();

    let mut forced_tx = VideoPipeline::new_with_rtcp_cname_and_config(
        &video_params(&key, a, b),
        [0u8; WHATSAPP_RTCP_CNAME_LEN],
        SrtcpSenderConfig {
            profile_extension: true,
            force_sender_report: true,
        },
    )
    .unwrap();
    let forced = plain(&mut forced_tx, 5_500);
    assert_eq!(
        forced[1], RTCP_PT_SR,
        "forcing overrides the silent interval"
    );
}

#[test]
fn multi_report_form_follows_transmission_in_the_interval() {
    use crate::voip::e2e_srtp::{derive_srtcp_keys, unprotect_srtcp};
    use crate::voip::rtcp::{RTCP_PT_RR, RTCP_PT_SR, summarize_rtcp};

    let key = CallKey::from_vec((0..32).collect());
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
    let own_ssrc = tx.send_ssrc();
    let transport = derive_srtcp_keys(&key, a).unwrap();
    let reports = [
        RtcpReceptionReport {
            ssrc: 0x1234_5678,
            fraction_lost: 85,
            cumulative_lost: 1,
            extended_highest_sequence: 23,
            jitter: 0,
            last_sender_report: 0,
            delay_since_last_sender_report: 0,
            bytes_received: 100,
            receive_rate_bps: 9_940,
            session_bwe: 6_789,
        },
        RtcpReceptionReport {
            ssrc: 0x2345_6789,
            fraction_lost: 0,
            cumulative_lost: 0,
            extended_highest_sequence: 7,
            jitter: 0,
            last_sender_report: 0,
            delay_since_last_sender_report: 0,
            bytes_received: 200,
            receive_rate_bps: 19_880,
            session_bwe: 7_789,
        },
    ];
    let plain = |tx: &mut VideoPipeline, at: u64| {
        let protected = tx.video_sender_report_multi(at, at, &reports);
        unprotect_srtcp(&transport, own_ssrc, &protected).unwrap().0
    };

    let silent = plain(&mut tx, 1_000);
    assert_eq!(silent[1], RTCP_PT_RR, "nothing sent yet");
    assert_eq!(silent[0], 0x92, "video profile bit beside a count of two");
    assert_eq!(silent.len(), 8 + 2 * 32 + 32, "RR blocks plus SDES");
    assert_eq!(
        &silent[32..36],
        &100u32.to_be_bytes(),
        "first block bytes received"
    );
    assert_eq!(
        &silent[36..40],
        &6_789u32.to_be_bytes(),
        "first block session BWE"
    );
    assert_eq!(
        &silent[40..44],
        &0x2345_6789u32.to_be_bytes(),
        "second block SSRC"
    );
    assert_eq!(&silent[64..68], &200u32.to_be_bytes());
    assert_eq!(&silent[68..72], &7_789u32.to_be_bytes());
    let summary = summarize_rtcp(&silent).unwrap();
    assert_eq!(summary.report_blocks.len(), 2);
    assert!(
        summary
            .report_blocks
            .iter()
            .all(|block| block.profile_extension.len() == 8)
    );
    tx.finish_video_report_interval();

    let _ = tx.protect_video(&video_au(100));
    let active = plain(&mut tx, 2_500);
    assert_eq!(active[1], RTCP_PT_SR, "video went out in this interval");
    assert_eq!(active[0], 0x92);
    assert_eq!(active.len(), 28 + 2 * 32 + 32, "SR blocks plus SDES");
    assert_eq!(&active[52..56], &100u32.to_be_bytes());
    assert_eq!(&active[56..60], &6_789u32.to_be_bytes());
    let summary = summarize_rtcp(&active).unwrap();
    assert_eq!(summary.report_blocks.len(), 2);
    tx.finish_video_report_interval();

    let silent_again = plain(&mut tx, 4_000);
    assert_eq!(silent_again[1], RTCP_PT_RR, "the SR committed its TX total");
}

fn short_offsets(packets: &[Vec<u8>]) -> Vec<i16> {
    packets
        .iter()
        .map(|packet| {
            parse_rtp_header(packet)
                .and_then(|header| header.video_extension)
                .unwrap()
                .short_offset
        })
        .collect()
}

#[test]
fn captured_video_offsets_measure_to_packetization_then_departure() {
    let key = CallKey::from_vec(vec![42u8; 32]);
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
    let mut rx = VideoPipeline::new(&video_params(&key, b, a)).unwrap();

    let packets = tx.protect_video_captured(&video_au(4000), 1_018, Some(1_000));
    assert!(packets.len() > 1);
    assert!(short_offsets(&packets).iter().all(|&offset| offset == 18));

    // Leaving 40 ms after packetizing: the offset moves on, and the receiver still
    // authenticates the packet and reads the new value.
    let stamped = packets
        .iter()
        .map(|packet| tx.stamp_departure(1_058, packet).unwrap())
        .collect::<Vec<_>>();
    assert!(short_offsets(&stamped).iter().all(|&offset| offset == 58));
    for (original, stamped) in packets.iter().zip(&stamped) {
        assert_eq!(original.len(), stamped.len());
        let header = rx.unprotect_video_packet(stamped).unwrap().0;
        assert_eq!(header.video_extension.unwrap().short_offset, 58);
    }

    // Stamping is from the packet as built, so a stamped packet can be stamped again.
    let again = tx.stamp_departure(1_060, &stamped[0]).unwrap();
    assert_eq!(short_offsets(&[again])[0], 60);
    // Clamped to the field's positive range.
    let late = tx.stamp_departure(1_000 + 40_000, &packets[0]).unwrap();
    assert_eq!(short_offsets(&[late])[0], i16::MAX);
}

#[test]
fn uncaptured_or_foreign_video_is_not_restamped() {
    let key = CallKey::from_vec(vec![42u8; 32]);
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
    let mut other =
        VideoPipeline::new(&video_params(&CallKey::from_vec(vec![7u8; 32]), a, b)).unwrap();

    let plain = tx.protect_video(&video_au(100));
    assert_eq!(short_offsets(&plain), [0]);
    assert_eq!(tx.stamp_departure(5_000, &plain[0]), None);

    // Same SSRC and RTP timestamp as a captured AU of ours, under another key: signing it
    // with ours would forge it.
    let ours = tx.protect_video_captured(&video_au(100), 10, Some(0));
    let _ = other.protect_video(&video_au(100));
    let foreign = other.protect_video(&video_au(100));
    let stream = |packet: &[u8]| parse_rtp_header(packet).map(|h| (h.ssrc, h.timestamp));
    assert_eq!(stream(&foreign[0]), stream(&ours[0]));
    assert!(tx.stamp_departure(20, &ours[0]).is_some());
    assert_eq!(tx.stamp_departure(20, &foreign[0]), None);
    assert_eq!(tx.stamp_departure(20, &[0u8; 8]), None);
}

// The repair packets cover each packet's header as it was built, so a packet under FEC keeps
// its packetization offset: a departure stamp would rebuild a lost packet with a wrong one.
#[test]
fn video_under_fec_keeps_its_packetization_offset() {
    let key = CallKey::from_vec(vec![42u8; 32]);
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
    tx.configure_fec(0x0bad_f00d, VideoFecConfig::default());
    let packets = tx.protect_video_captured(&video_au(4000), 1_018, Some(1_000));
    let media: Vec<_> = packets
        .iter()
        .filter(|packet| parse_rtp_header(packet).is_some_and(|h| h.ssrc == tx.send_ssrc()))
        .cloned()
        .collect();
    assert!(media.len() > 1);
    assert!(short_offsets(&media).iter().all(|&offset| offset == 18));
    assert!(
        media
            .iter()
            .all(|packet| tx.stamp_departure(1_058, packet).is_none())
    );
}

// A video Sender Report maps the wall clock to the media clock from the newest picture's
// capture: 100 ms after a picture taken at 1 000 ms, the clock is 9 000 ticks past its
// timestamp, however late the picture was packetized.
#[test]
fn video_report_timestamp_runs_from_capture() {
    let key = CallKey::from_vec(vec![42u8; 32]);
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
    assert!(tx.set_video_timestamp(90_000));
    tx.protect_video_captured(&video_au(100), 1_060, Some(1_000));
    assert_eq!(tx.report_timestamp(1_100), 90_000 + 9_000);
    // Without a capture time, from when the picture was packetized.
    assert!(tx.set_video_timestamp(180_000));
    tx.protect_video_captured(&video_au(100), 2_000, None);
    assert_eq!(tx.report_timestamp(2_010), 180_000 + 900);
    // Across the timestamp's wrap.
    let mut wrapping = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
    assert!(wrapping.set_video_timestamp(u32::MAX - 99));
    wrapping.protect_video_captured(&video_au(100), 3_000, Some(2_999));
    assert_eq!(wrapping.report_timestamp(3_001), 80);
}

// An audio frame's first sample was taken one frame before it was handed over, so the next
// packet's timestamp stands for the hand-over and the report's clock runs on from it.
#[test]
fn audio_report_timestamp_runs_from_the_hand_over() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let lid = "222222222222222:0@lid";
    let mut tx = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: lid,
        peer_lid: lid,
        ssrc: 0x12345678,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    })
    .unwrap();
    // Nothing sent yet: the stream's own timestamp, as before.
    tx.note_audio_handed_over(500);
    assert_eq!(tx.audio_report_timestamp(1_000, 16_000), 0);
    let _ = tx.protect_audio(&[0x48, 1, 2, 3]);
    tx.note_audio_handed_over(1_000);
    assert_eq!(tx.audio_report_timestamp(1_000, 16_000), 960);
    assert_eq!(tx.audio_report_timestamp(1_030, 16_000), 960 + 480);
    // A hand-over that sent nothing moves no anchor.
    tx.note_audio_handed_over(1_020);
    assert_eq!(tx.audio_report_timestamp(1_030, 16_000), 960 + 480);
    let _ = tx.protect_audio(&[0x48, 1, 2, 3]);
    tx.note_audio_handed_over(1_060);
    assert_eq!(tx.audio_report_timestamp(1_060, 16_000), 1_920);
}

#[test]
fn outbound_rotation_round_trips_on_every_idr_and_delta_fragment() {
    let key = CallKey::from_vec(vec![42u8; 32]);
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
    let mut rx = VideoPipeline::new(&video_params(&key, b, a)).unwrap();
    for orientation in [1, 3, 2, 0, 0xff] {
        for (nal, kind) in [(0x65, 0x08), (0x41, 0x00)] {
            let mut au = video_au(3000);
            au[4] = nal;
            let packets = tx.protect_video_oriented(&au, 0, None, orientation);
            assert!(packets.len() > 1);
            let mut pictures = Vec::new();
            for packet in packets {
                let header = parse_rtp_header(&packet).unwrap();
                assert_eq!(
                    header.video_extension.unwrap().media_frame_info,
                    kind | (orientation & 3)
                );
                pictures.extend(rx.unprotect_video_packet(&packet).unwrap().1);
            }
            assert_eq!(pictures.len(), 1);
            assert_eq!(pictures[0].1, au);
            assert_eq!(pictures[0].2, Some(orientation & 3));
        }
    }
}

// A rotated multi-fragment AU loses one media packet on the wire. The
// sender's repair packets rebuild it, and the picture that comes out is
// the sender's AU byte for byte, at the sender's timestamp and rotation.
// The rebuilt packet's own media-frame-info byte is checked too, because
// the reassembled picture's rotation alone would also pass if a surviving
// fragment supplied the bits and the rebuilt packet lost its extension.
// The control receiver gets the same surviving media packets and no
// repair, and never delivers that AU.
#[test]
fn fec_repair_restores_a_rotated_multi_fragment_picture() {
    use crate::voip::rtp::RTP_PAYLOAD_TYPE_H264;
    use crate::voip_control::VideoOrientation;

    let key = CallKey::from_vec((0u8..32).collect());
    let me = "111111111111111:0@lid";
    let peer = "222222222222222:0@lid";
    // Signaling 1 stamps rotation 3 on its pictures. Signaling 3 stamps 1.
    for (signaling, nal, kind) in [(1u8, 0x65u8, 0x08u8), (3, 0x41, 0x00)] {
        let rotation = VideoOrientation::from_signaling(signaling)
            .expect("quarter turns in range")
            .frame_rotation();
        let mut tx = VideoPipeline::new(&video_params(&key, me, peer)).unwrap();
        tx.configure_fec(
            0x0bad_f00d,
            VideoFecConfig::builder()
                .clean_group(2)
                .lossy_group(2)
                .clean_interleave(1)
                .lossy_interleave(1)
                .build(),
        );
        let mut au = video_au(20_000);
        au[4] = nal;
        let packets = tx.protect_video_oriented(&au, 0, None, rotation);
        let media: Vec<&Vec<u8>> = packets
            .iter()
            .filter(|packet| packet[1] & 0x7f == RTP_PAYLOAD_TYPE_H264)
            .collect();
        assert!(
            media.len() >= 5,
            "the AU must span at least five media packets"
        );
        assert!(
            packets
                .iter()
                .any(|packet| packet[1] & 0x7f == RTP_PAYLOAD_TYPE_VIDEO_FEC),
            "the sender must emit repair packets for this AU"
        );
        let timestamp = parse_rtp_header(media[0]).unwrap().timestamp;
        for packet in &media {
            assert_eq!(
                parse_rtp_header(packet)
                    .unwrap()
                    .video_extension
                    .unwrap()
                    .media_frame_info,
                kind | rotation,
                "every fragment carries the IDR/delta bit and the rotation"
            );
        }
        // The third media fragment never arrives.
        let lost = 2usize;
        let lost_sequence = parse_rtp_header(media[lost]).unwrap().sequence_number;

        let mut rx_media = MediaPipeline::new(&MediaPipelineParams {
            key_material: (&key).into(),
            self_lid: peer,
            peer_lid: me,
            ssrc: 0x0102_0304,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        })
        .unwrap();
        let mut held = VideoPipeline::new(&video_params(&key, peer, me)).unwrap();
        let mut control = VideoPipeline::new(&video_params(&key, peer, me)).unwrap();

        let mut rebuilt = Vec::new();
        let mut control_pictures = Vec::new();
        let mut seen_media = 0usize;
        // The media-frame-info byte of the rebuilt lost packet itself,
        // captured through the same callback `repair_video` counts with.
        let mut rebuilt_lost_info = None;
        for (now, packet) in (0u64..).zip(&packets) {
            if packet[1] & 0x7f == RTP_PAYLOAD_TYPE_VIDEO_FEC {
                let (_, payload) = rx_media.unprotect_auxiliary(packet).unwrap();
                let ssrc = held
                    .inbound_ssrc()
                    .expect("the first media packet established the stream");
                let mut rebuilt_packets: Vec<Vec<u8>> = Vec::new();
                let ready =
                    held.inbound_fec
                        .repair_with(now, ssrc, &payload, &mut |packet: &[u8]| {
                            rebuilt_packets.push(packet.to_vec())
                        });
                for packet in &rebuilt_packets {
                    let header = parse_rtp_header(packet).expect("a rebuilt packet parses");
                    if header.sequence_number == lost_sequence {
                        rebuilt_lost_info = Some(
                            header
                                .video_extension
                                .expect("the rebuilt packet kept its extension")
                                .media_frame_info,
                        );
                    }
                }
                rebuilt.extend(held.reassemble(ready));
                continue;
            }
            let index = seen_media;
            seen_media += 1;
            if index == lost {
                continue;
            }
            rebuilt.extend(held.unprotect_video_packet_held(packet, now).unwrap().1);
            control_pictures.extend(control.unprotect_video_packet_held(packet, now).unwrap().1);
        }
        assert_eq!(
            rebuilt,
            vec![(timestamp, au.clone(), Some(rotation))],
            "repair rebuilds the lost fragment at the sender's timestamp and rotation"
        );
        assert_eq!(
            rebuilt_lost_info,
            Some(kind | rotation),
            "the rebuilt lost packet carries its own IDR/delta bit and rotation"
        );
        assert!(
            control_pictures.is_empty(),
            "without repair the same surviving packets never complete the AU"
        );
        assert_eq!(held.take_reassembly_stats().fec.packets_recovered, 1);
        assert_eq!(control.take_reassembly_stats().fec.packets_recovered, 0);
    }
}

#[test]
fn frame_orientation_survives_camera_changes_and_timestamp_boundaries() {
    let key = CallKey::from_vec(vec![42u8; 32]);
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
    let mut rx = VideoPipeline::new(&video_params(&key, b, a)).unwrap();
    let mut previous = None;
    for info in 0..=255u8 {
        let mut header = tx.rtp.next_video_packet(true, info);
        header.marker = info % 2 != 0;
        let packet = protect_srtp_packet(&tx.send_keys, &header, 0, WARP_MI_TAG_LEN, &[0x65, 0x88]);
        let completed = rx.unprotect_video_packet(&packet).unwrap().1;
        let mut expected = Vec::new();
        if let Some((stamp, orientation)) = previous.take() {
            expected.push((stamp, vec![0, 0, 0, 1, 0x65, 0x88], Some(orientation)));
        }
        if header.marker {
            expected.push((
                header.timestamp,
                vec![0, 0, 0, 1, 0x65, 0x88],
                Some(info & 3),
            ));
        } else {
            previous = Some((header.timestamp, info & 3));
        }
        assert_eq!(completed, expected, "info={info:#04x}");
    }

    let mut header = tx.rtp.next_video_packet(true, 3);
    header.video_extension = None;
    let packet = protect_srtp_packet(&tx.send_keys, &header, 0, WARP_MI_TAG_LEN, &[0x65, 0x88]);
    assert_eq!(
        rx.unprotect_video_packet(&packet).unwrap().1[0].2,
        Some(3),
        "a picture without the extension keeps the rotation the last one carried"
    );
}

// A phone held still in landscape leaves the frame-info extension off some pictures. Those
// keep the rotation the pictures around them carry instead of falling back to the signaling
// value, which made the remote picture swap between 90 and 270 degrees twice a second.
#[test]
fn pictures_without_the_extension_hold_the_last_rotation() {
    let key = CallKey::from_vec(vec![42u8; 32]);
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
    let mut rx = VideoPipeline::new(&video_params(&key, b, a)).unwrap();
    let mut send = |info: Option<u8>| {
        let mut header = tx.rtp.next_video_packet(true, info.unwrap_or(0));
        if info.is_none() {
            header.video_extension = None;
        }
        let packet = protect_srtp_packet(&tx.send_keys, &header, 0, WARP_MI_TAG_LEN, &[0x65, 0x88]);
        let completed = rx.unprotect_video_packet(&packet).unwrap().1;
        assert_eq!(completed.len(), 1);
        completed[0].2
    };
    assert_eq!(
        send(None),
        None,
        "nothing to hold before the first extension"
    );
    let rotations: Vec<_> = [Some(3), None, Some(3), None, None, Some(3)]
        .into_iter()
        .map(&mut send)
        .collect();
    assert_eq!(rotations, [Some(3); 6]);
    // A real turn still shows at once, and is what holds from then on.
    assert_eq!(send(Some(0)), Some(0));
    assert_eq!(send(None), Some(0));
}

// A picture an iPhone sent on its predecessor's RTP timestamp, told apart by a media time
// offset one frame interval later: reassembled as its own access unit, with its own rotation.
#[test]
fn picture_on_a_shared_timestamp_keeps_its_own_timestamp_and_rotation() {
    let key = CallKey::from_vec(vec![42u8; 32]);
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
    let mut rx = VideoPipeline::new(&video_params(&key, b, a)).unwrap();
    let mut send = |info: u8, offset: i16, timestamp: u32| {
        let mut header = tx.rtp.next_video_packet(true, info);
        header.timestamp = timestamp;
        if let Some(extension) = header.video_extension.as_mut() {
            extension.short_offset = offset;
        }
        let packet = protect_srtp_packet(&tx.send_keys, &header, 0, WARP_MI_TAG_LEN, &[0x65, 0x88]);
        rx.unprotect_video_packet(&packet).unwrap().1
    };
    let au = vec![0, 0, 0, 1, 0x65, 0x88];
    assert_eq!(send(1, 12, 9000), vec![(9000, au.clone(), Some(1))]);
    assert_eq!(
        send(2, 79, 9000),
        vec![(9000 + 67 * 90, au.clone(), Some(2))],
        "the second picture is neither discarded nor given the first one's rotation"
    );
    assert_eq!(send(3, 12, 21_000), vec![(21_000, au, Some(3))]);
}

#[test]
fn frame_orientation_preserves_presence_across_fragments_and_rejects_forgery() {
    let key = CallKey::from_vec(vec![42u8; 32]);
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
    let mut rx = VideoPipeline::new(&video_params(&key, b, a)).unwrap();
    for (index, (first, last, expected)) in [
        (Some(0), None, Some(0)),
        (None, Some(3), Some(3)),
        (Some(1), Some(1), Some(1)),
        // No extension on either packet: the previous picture's rotation holds.
        (None, None, Some(1)),
    ]
    .into_iter()
    .enumerate()
    {
        let timestamp = index as u32 * 6000;
        for (marker, info) in [(false, first), (true, last)] {
            let mut header = tx.rtp.next_video_packet(marker, info.unwrap_or(0));
            header.timestamp = timestamp;
            if info.is_none() {
                header.video_extension = None;
            }
            let payload: &[u8] = if marker {
                &[0x7c, 0x45, 0x99]
            } else {
                &[0x7c, 0x85, 0x88]
            };
            let packet = protect_srtp_packet(&tx.send_keys, &header, 0, WARP_MI_TAG_LEN, payload);
            let held = rx.frame_orientation;
            let mut forged = packet.clone();
            *forged.last_mut().unwrap() ^= 1;
            assert!(rx.unprotect_video_packet(&forged).is_none());
            assert_eq!(
                rx.frame_orientation, held,
                "forgery cannot change orientation or fall back"
            );
            let completed = rx.unprotect_video_packet(&packet).unwrap().1;
            if marker {
                assert_eq!(
                    completed,
                    [(timestamp, vec![0, 0, 0, 1, 0x65, 0x88, 0x99], expected)]
                );
            } else {
                assert!(completed.is_empty());
            }
        }
    }
}

#[test]
fn frame_info_only_packets_preserve_authenticated_rotation() {
    let key = CallKey::from_vec(vec![42u8; 32]);
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
    let mut rx = VideoPipeline::new(&video_params(&key, b, a)).unwrap();
    for info in 0..=255u8 {
        for marker in [false, true] {
            let mut header = tx.rtp.next_video_packet(marker, info);
            header.video_extension = None;
            header.extension_word = Some(u32::from_be_bytes([0x30, info, 0, 0]));
            let payload: &[u8] = if marker {
                &[0x7c, 0x45, 0x99]
            } else {
                &[0x7c, 0x85, 0x88]
            };
            let packet = protect_srtp_packet(&tx.send_keys, &header, 0, WARP_MI_TAG_LEN, payload);
            let held = rx.frame_orientation;
            let mut forged = packet.clone();
            forged[17] ^= 3;
            assert!(rx.unprotect_video_packet(&forged).is_none());
            assert_eq!(rx.frame_orientation, held);
            let completed = rx.unprotect_video_packet(&packet).unwrap().1;
            if marker {
                assert_eq!(
                    completed,
                    [(
                        header.timestamp,
                        vec![0, 0, 0, 1, 0x65, 0x88, 0x99],
                        Some(info & 3)
                    )]
                );
            } else {
                assert!(completed.is_empty());
            }
        }
    }
}

#[test]
fn frame_orientation_follows_wrap_reorder_and_stream_resets() {
    let key = CallKey::from_vec(vec![42u8; 32]);
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
    let mut rx = VideoPipeline::new(&video_params(&key, b, a)).unwrap();
    let au = vec![0, 0, 0, 1, 0x65, 0x88];
    for (timestamp, marker, info, expected) in [
        (u32::MAX - 5, false, 1, vec![]),
        (2, false, 3, vec![(u32::MAX - 5, au.clone(), Some(1))]),
        (u32::MAX - 4, true, 2, vec![]),
        (
            3,
            true,
            0,
            vec![(2, au.clone(), Some(3)), (3, au.clone(), Some(0))],
        ),
    ] {
        let mut header = tx.rtp.next_video_packet(marker, info);
        header.timestamp = timestamp;
        let packet = protect_srtp_packet(&tx.send_keys, &header, 0, WARP_MI_TAG_LEN, &[0x65, 0x88]);
        assert_eq!(rx.unprotect_video_packet(&packet).unwrap().1, expected);
    }
    for reset in 0..4 {
        let mut header = tx.rtp.next_video_packet(false, 3);
        let packet = protect_srtp_packet(&tx.send_keys, &header, 0, WARP_MI_TAG_LEN, &[0x65, 0x88]);
        assert!(rx.unprotect_video_packet(&packet).unwrap().1.is_empty());
        match reset {
            0 => rx.reset_reassembly(),
            1 => rx.reset_depacketizer(),
            2 => assert!(rx.rekey_recv(&key, a)),
            _ => header.ssrc ^= 0x100,
        }
        header.sequence_number += 1;
        header.marker = true;
        header.video_extension = None;
        let packet = protect_srtp_packet(&tx.send_keys, &header, 0, WARP_MI_TAG_LEN, &[0x65, 0x88]);
        assert_eq!(
            rx.unprotect_video_packet(&packet).unwrap().1,
            [(header.timestamp, au.clone(), None)],
            "reset {reset}"
        );
        tx.rtp.next_video_packet(true, 0);
    }
}

#[test]
fn video_pipeline_round_trips_multi_packet_au() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
    let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();

    let au = video_au(3000);
    let packets = tx.protect_video(&au);
    assert!(packets.len() >= 4, "3KB AU must fragment into FU-A packets");
    let mut got = None;
    for (i, p) in packets.iter().enumerate() {
        let out = rx.unprotect_video(p);
        if i < packets.len() - 1 {
            assert!(out.is_none(), "AU must only complete on the marker packet");
        } else {
            got = out;
        }
    }
    assert_eq!(got, Some(vec![au]), "AU must reassemble byte-identical");
    assert!(
        rx.unprotect_video(packets.last().unwrap()).is_none(),
        "replaying the marker packet must not redeliver the completed access unit"
    );

    // Second AU keeps flowing (sequencer + ROC state stay consistent).
    let au2 = video_au(100);
    let packets2 = tx.protect_video(&au2);
    assert_eq!(packets2.len(), 1);
    assert_eq!(rx.unprotect_video(&packets2[0]), Some(vec![au2]));
}

// The receive table authenticates a renumbered stream on its own rollover counter and replay
// window, but reassembly is keyed on the RTP timestamp, which restarts with the stream. Without
// committing the depacketizer to one SSRC at a time, the replacement stream's first frames read
// as reordered packets of the old one and the video freezes for as long as the peer keeps its
// new numbering -- which is forever.
#[test]
fn video_renumbering_peer_is_reassembled_on_its_own_timeline() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
    let mut renumbered = {
        let mut params = video_params(&call_key, a, b);
        params.ssrc ^= 0x0F0F_0F0F;
        VideoPipeline::new(&params).unwrap()
    };
    let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();

    // Three AUs on the original stream carry its clock well past zero.
    for _ in 0..3 {
        let au = video_au(60);
        let packet = tx.protect_video(&au).pop().expect("one packet");
        assert_eq!(rx.unprotect_video(&packet), Some(vec![au]));
    }
    // The replacement stream starts its own clock at zero.
    let au = video_au(60);
    let packet = renumbered.protect_video(&au).pop().expect("one packet");
    assert_eq!(
        rx.unprotect_video(&packet),
        Some(vec![au]),
        "a renumbered stream's first AU must not read as a reordered packet of the old one"
    );
}

// A renumbering is not instantaneous: packets from the old SSRC keep arriving while the new
// stream is already sending. Each straggler used to look like another stream commitment, taking
// the depacketizer back and discarding the fragments the new stream had assembled -- so the
// frames spanning the overlap were lost, on a stream whose packets all authenticated.
#[test]
fn a_straggler_from_the_retired_stream_does_not_discard_the_new_one() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut old = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
    let mut new = {
        let mut params = video_params(&call_key, a, b);
        params.ssrc ^= 0x0F0F_0F0F;
        VideoPipeline::new(&params).unwrap()
    };
    let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();

    // The old stream is established, and has one AU still in flight on the wire.
    let established = video_au(60);
    let packet = old.protect_video(&established).pop().expect("one packet");
    assert_eq!(rx.unprotect_video(&packet), Some(vec![established]));
    let straggler = old
        .protect_video(&video_au(60))
        .pop()
        .expect("the packet still in flight when the peer renumbers");

    // The new stream sends an AU large enough to span several packets.
    let au = video_au(4_000);
    let fragments = new.protect_video(&au);
    assert!(
        fragments.len() > 2,
        "the AU must span packets for the overlap to be observable"
    );

    // Its first fragments arrive, then the straggler, then the rest.
    for fragment in &fragments[..fragments.len() - 1] {
        assert_eq!(rx.unprotect_video(fragment), None, "still assembling");
    }
    assert_eq!(
        rx.unprotect_video(&straggler),
        None,
        "the straggler completes nothing: its own AU went with the stream it belonged to"
    );
    assert_eq!(
        rx.unprotect_video(fragments.last().expect("marker packet")),
        Some(vec![au]),
        "the new stream's access unit must survive the overlap intact"
    );
}

// Every way a stream change costs a picture is counted: the switch, the partial access unit it
// discards, and the stragglers from the stream it left.
#[test]
fn reassembly_counts_stream_switches_and_ignored_stragglers() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut old = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
    let mut new = {
        let mut params = video_params(&call_key, a, b);
        params.ssrc ^= 0x0F0F_0F0F;
        VideoPipeline::new(&params).unwrap()
    };
    let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();

    // The first stream to arrive is not a switch.
    let au = video_au(60);
    let packet = old.protect_video(&au).pop().expect("one packet");
    assert_eq!(rx.unprotect_video(&packet), Some(vec![au]));
    let first = rx.take_reassembly_stats();
    assert_eq!(first.ssrc_switches, 0);
    assert_eq!(first.depacketizer.access_units_completed, 1);

    // The old stream is part-way through an access unit when the new one takes over.
    let fragments = old.protect_video(&video_au(4_000));
    assert!(fragments.len() > 2);
    assert_eq!(rx.unprotect_video(&fragments[0]), None);
    let au = video_au(60);
    let packet = new.protect_video(&au).pop().expect("one packet");
    assert_eq!(rx.unprotect_video(&packet), Some(vec![au]));
    // The rest of the old access unit arrives late and is ignored.
    for fragment in &fragments[1..] {
        assert_eq!(rx.unprotect_video(fragment), None);
    }

    let stats = rx.take_reassembly_stats();
    assert_eq!(stats.ssrc_switches, 1);
    assert_eq!(stats.ssrc_switch_partial_dropped, 1);
    assert_eq!(
        stats.retired_ssrc_ignored,
        u32::try_from(fragments.len() - 1).unwrap()
    );
    assert_eq!(stats.depacketizer.access_units_completed, 1);
    assert_eq!(
        rx.take_reassembly_stats(),
        VideoReassemblyStats::default(),
        "taking the counters starts them again from zero"
    );

    // A switch with nothing half-assembled discards nothing.
    let au = video_au(60);
    let mut third = {
        let mut params = video_params(&call_key, a, b);
        params.ssrc ^= 0x00FF_00FF;
        VideoPipeline::new(&params).unwrap()
    };
    let packet = third.protect_video(&au).pop().expect("one packet");
    assert_eq!(rx.unprotect_video(&packet), Some(vec![au]));
    let stats = rx.take_reassembly_stats();
    assert_eq!(stats.ssrc_switches, 1);
    assert_eq!(stats.ssrc_switch_partial_dropped, 0);
}

// The grace has to end even when nothing but the retired stream arrives. A peer that sends one
// packet on a new SSRC and then goes back to the old one delivers only ignored packets, so a
// window counted in packets of the REPLACEMENT stream would never expire and that peer's video
// would be frozen for the rest of the call -- the permanent failure the bound exists to avoid.
#[test]
fn a_stream_that_resumes_past_the_grace_reclaims_reassembly() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut original = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
    let mut replacement = {
        let mut params = video_params(&call_key, a, b);
        params.ssrc ^= 0x0F0F_0F0F;
        VideoPipeline::new(&params).unwrap()
    };
    let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();

    let au = video_au(60);
    let packet = original.protect_video(&au).pop().expect("one packet");
    assert_eq!(rx.unprotect_video(&packet), Some(vec![au]));

    // One packet on the replacement SSRC, then the peer goes back to the original stream.
    let au = video_au(60);
    let packet = replacement.protect_video(&au).pop().expect("one packet");
    assert_eq!(rx.unprotect_video(&packet), Some(vec![au]));

    let mut delivered = 0;
    for _ in 0..(RETIRED_SSRC_GRACE_PACKETS + 4) {
        let au = video_au(60);
        let packet = original.protect_video(&au).pop().expect("one packet");
        if rx.unprotect_video(&packet) == Some(vec![au]) {
            delivered += 1;
        }
    }
    assert!(
        delivered >= 3,
        "the resumed stream must take reassembly back rather than stay ignored forever,              got {delivered} of {} delivered",
        RETIRED_SSRC_GRACE_PACKETS + 4
    );
}

// Expiring the grace must not turn ONE very late packet into a commitment to its stream. It
// would make the peer's actual stream the retired one, and that stream is then ignored for a
// whole fresh window -- a freeze caused by exactly the straggler the grace exists to absorb,
// arrived at from a third side.
#[test]
fn a_lone_straggler_past_the_grace_does_not_take_reassembly_from_the_live_stream() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut original = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
    let mut replacement = {
        let mut params = video_params(&call_key, a, b);
        params.ssrc ^= 0x0F0F_0F0F;
        VideoPipeline::new(&params).unwrap()
    };
    let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();

    let au = video_au(60);
    let packet = original.protect_video(&au).pop().expect("one packet");
    assert_eq!(rx.unprotect_video(&packet), Some(vec![au]));

    // The peer renumbers and stays there, well past the grace.
    for _ in 0..(RETIRED_SSRC_GRACE_PACKETS + 4) {
        let au = video_au(60);
        let packet = replacement.protect_video(&au).pop().expect("one packet");
        let _ = rx.unprotect_video(&packet);
    }

    // One very late packet from the retired stream, then the live stream continues.
    let au = video_au(60);
    let straggler = original.protect_video(&au).pop().expect("one packet");
    let _ = rx.unprotect_video(&straggler);

    let mut delivered = 0;
    for _ in 0..8 {
        let au = video_au(60);
        let packet = replacement.protect_video(&au).pop().expect("one packet");
        if rx.unprotect_video(&packet) == Some(vec![au]) {
            delivered += 1;
        }
    }
    assert_eq!(
        delivered, 8,
        "the live stream must keep reassembly; one latecomer is not a resumption"
    );
}

// A local downgrade and resume drops possession, which is what the run being built was counted
// against. Carried across the pause, two stragglers from a stream the peer had already
// renumbered away from -- one either side of the reset -- completed a single reclaim between
// them, and the resumed plane went to the stream nobody is sending.
//
// The live stream takes it back on its next packet, because the wrongly seated straggler
// retired nothing on the way in, so this is one discarded access unit rather than a freeze.
// The window matters anyway: a keyframe request made inside it names the wrong stream, which
// is the one thing this feature exists to get right.
#[test]
fn a_resumed_plane_does_not_complete_a_reclaim_begun_before_it() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut original = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
    let mut replacement = {
        let mut params = video_params(&call_key, a, b);
        params.ssrc ^= 0x0F0F_0F0F;
        VideoPipeline::new(&params).unwrap()
    };
    let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();

    let au = video_au(60);
    let packet = original.protect_video(&au).pop().expect("one packet");
    assert_eq!(rx.unprotect_video(&packet), Some(vec![au]));

    // The peer renumbers and stays there, well past the grace.
    for _ in 0..(RETIRED_SSRC_GRACE_PACKETS + 4) {
        let au = video_au(60);
        let packet = replacement.protect_video(&au).pop().expect("one packet");
        let _ = rx.unprotect_video(&packet);
    }

    // Part of a run from the retired stream, one short of reclaiming.
    for _ in 0..(RETIRED_SSRC_RESUME_PACKETS - 1) {
        let au = video_au(60);
        let straggler = original.protect_video(&au).pop().expect("one packet");
        let _ = rx.unprotect_video(&straggler);
    }

    rx.reset_reassembly();

    // One more straggler must not finish what the pause interrupted: seating it would deliver
    // its access unit, which is what taking the plane looks like from here.
    let au = video_au(60);
    let straggler = original.protect_video(&au).pop().expect("one packet");
    assert_eq!(
        rx.unprotect_video(&straggler),
        None,
        "a straggler must not take the resumed plane on a run built before the reset"
    );

    let mut delivered = 0;
    for _ in 0..8 {
        let au = video_au(60);
        let packet = replacement.protect_video(&au).pop().expect("one packet");
        if rx.unprotect_video(&packet) == Some(vec![au]) {
            delivered += 1;
        }
    }
    assert_eq!(
        delivered, 8,
        "the stream the peer is actually sending must take the resumed plane"
    );
}

// The guard asked only about the MOST RECENTLY retired SSRC, so a peer that renumbered twice had
// an older stream that met neither the grace nor the run: one straggler from it took reassembly
// outright, and the live stream then froze for a whole fresh grace window.
#[test]
fn a_straggler_from_an_older_stream_does_not_take_reassembly_either() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut first = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
    let mut second = {
        let mut params = video_params(&call_key, a, b);
        params.ssrc ^= 0x0F0F_0F0F;
        VideoPipeline::new(&params).unwrap()
    };
    let mut third = {
        let mut params = video_params(&call_key, a, b);
        params.ssrc ^= 0x00FF_00FF;
        VideoPipeline::new(&params).unwrap()
    };
    let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();

    let au = video_au(60);
    let packet = first.protect_video(&au).pop().expect("one packet");
    assert_eq!(rx.unprotect_video(&packet), Some(vec![au]));

    // Renumber once, then again, so `first` is now two streams back.
    for _ in 0..4 {
        let au = video_au(60);
        let packet = second.protect_video(&au).pop().expect("one packet");
        let _ = rx.unprotect_video(&packet);
    }
    for _ in 0..(RETIRED_SSRC_GRACE_PACKETS + 4) {
        let au = video_au(60);
        let packet = third.protect_video(&au).pop().expect("one packet");
        let _ = rx.unprotect_video(&packet);
    }

    // One very late packet from the OLDEST stream.
    let au = video_au(60);
    let straggler = first.protect_video(&au).pop().expect("one packet");
    let _ = rx.unprotect_video(&straggler);

    let mut delivered = 0;
    for _ in 0..8 {
        let au = video_au(60);
        let packet = third.protect_video(&au).pop().expect("one packet");
        if rx.unprotect_video(&packet) == Some(vec![au]) {
            delivered += 1;
        }
    }
    assert_eq!(
        delivered, 8,
        "an older stream's latecomer is no more a resumption than the last one's"
    );
}

#[test]
fn video_pipeline_rejects_oversized_au_before_packetization() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let mut pipe = VideoPipeline::new(&video_params(
        &call_key,
        "111111111111111:0@lid",
        "222222222222222:0@lid",
    ))
    .unwrap();
    let oversized = vec![0u8; H264_MAX_AU_BYTES + 1];
    assert!(pipe.protect_video(&oversized).is_empty());

    let packet = pipe.protect_video(&video_au(10)).pop().unwrap();
    assert_eq!(parse_rtp_header(&packet).unwrap().sequence_number, 0);
}

#[test]
fn video_pipeline_keeps_parameter_sets_first_on_the_wire() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
    let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();
    let au = [
        &[0, 0, 0, 1, 0x69, 0xf0][..],
        &[0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f][..],
        &[0, 0, 0, 1, 0x68, 0xce, 0x06, 0xe2][..],
        &[0, 0, 0, 1, 0x65, 1, 2, 3][..],
    ]
    .concat();

    let packets = tx.protect_video(&au);
    let mut received = None;
    for packet in &packets {
        if let Some(frame) = rx.unprotect_video(packet) {
            received = Some(frame);
        }
    }

    let mut received = received.expect("marker packet completes the access unit");
    assert_eq!(received.len(), 1);
    let received = received.remove(0);
    assert_eq!(
        crate::voip::h264::split_annexb(&received)
            .map(crate::voip::h264::nal_unit_type)
            .collect::<Vec<_>>(),
        [7, 8, 5]
    );
}

#[test]
fn video_protect_uses_self_lid_and_video_headers() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let self_lid = "111111111111111:0@lid";
    let peer_lid = "222222222222222:0@lid";
    let mut pipe = VideoPipeline::new(&video_params(&call_key, self_lid, peer_lid)).unwrap();
    let au = video_au(10);
    let packets = pipe.protect_video(&au);
    assert_eq!(packets.len(), 1);
    let packet = &packets[0];
    let without_tag = &packet[..packet.len() - WARP_MI_TAG_LEN];
    let header = parse_rtp_header(without_tag).unwrap();
    assert_eq!(header.payload_type, crate::voip::rtp::RTP_PAYLOAD_TYPE_H264);
    assert!(header.marker, "single-packet AU carries the marker");
    assert_eq!(header.sequence_number, 0, "video seq starts at 0");
    assert_eq!(
        header.video_extension.unwrap().media_frame_info,
        VIDEO_MEDIA_FRAME_INFO_IDR,
        "an IDR AU carries WhatsApp's keyframe bit without rotation"
    );

    // Pin the send keystream to the SELF lid (same inversion guard as audio).
    let header_len = rtp_header_byte_length(without_tag).unwrap();
    let body = &without_tag[header_len..];
    let nal = &au[4..];
    let expect = crypt_payload(
        &derive_e2e_keys(&call_key, self_lid).unwrap(),
        header.ssrc,
        0,
        0,
        nal,
    );
    assert_eq!(body, expect.as_slice(), "video send must key on self LID");
}

/// Lock the wire shape Android renders: an IDR AU leaves protect_video as
/// STAP-A(SPS, PPS) plus slice packets, with PT 97, the keyframe bit on
/// every fragment, and the marker on the last packet only. Production
/// preview confirmed Android decodes from the first such IDR with no PLI
/// storm, after never rendering the old single-NAL parameter sets.
#[test]
fn protected_idr_opens_with_stap_a_parameter_sets() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let self_lid = "111111111111111:0@lid";
    let peer_lid = "222222222222222:0@lid";
    let mut pipe = VideoPipeline::new(&video_params(&call_key, self_lid, peer_lid)).unwrap();
    let sps = [0x67, 0x42, 0xc0, 0x1f, 0x08, 0x80];
    let pps = [0x68, 0xce, 0x06, 0xe2];
    let mut au = vec![0, 0, 0, 1];
    au.extend_from_slice(&sps);
    au.extend_from_slice(&[0, 0, 0, 1]);
    au.extend_from_slice(&pps);
    au.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x01, 0x02, 0x03]);
    let packets = pipe.protect_video(&au);
    assert_eq!(packets.len(), 2, "STAP-A plus the IDR slice");

    let keys = derive_e2e_keys(&call_key, self_lid).unwrap();
    let first = &packets[0][..packets[0].len() - WARP_MI_TAG_LEN];
    let header = parse_rtp_header(first).unwrap();
    assert_eq!(header.payload_type, crate::voip::rtp::RTP_PAYLOAD_TYPE_H264);
    assert!(!header.marker, "only the last packet of the AU marks");
    assert_eq!(
        header.video_extension.unwrap().media_frame_info,
        VIDEO_MEDIA_FRAME_INFO_IDR
    );
    let header_len = rtp_header_byte_length(first).unwrap();
    let mut stap = vec![0x78]; // STAP-A, NRI 3: the unit tests pin the const mapping.
    stap.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    stap.extend_from_slice(&sps);
    stap.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    stap.extend_from_slice(&pps);
    let expect = crypt_payload(&keys, header.ssrc, 0, 0, &stap);
    assert_eq!(&first[header_len..], expect.as_slice());

    let last = &packets[1][..packets[1].len() - WARP_MI_TAG_LEN];
    let header = parse_rtp_header(last).unwrap();
    assert_eq!(header.payload_type, crate::voip::rtp::RTP_PAYLOAD_TYPE_H264);
    assert!(header.marker, "the AU closes with the marker");
    assert_eq!(
        header.video_extension.unwrap().media_frame_info,
        VIDEO_MEDIA_FRAME_INFO_IDR
    );
    let header_len = rtp_header_byte_length(last).unwrap();
    let expect = crypt_payload(&keys, header.ssrc, 1, 0, &[0x65, 0x01, 0x02, 0x03]);
    assert_eq!(&last[header_len..], expect.as_slice());
}

#[test]
fn upright_video_frame_info_is_constant_across_every_au_fragment() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let mut pipe = VideoPipeline::new(&video_params(
        &call_key,
        "111111111111111:0@lid",
        "222222222222222:0@lid",
    ))
    .unwrap();

    let idr = video_au(3_000);
    let idr_packets = pipe.protect_video(&idr);
    assert!(idr_packets.len() > 1);
    assert!(idr_packets.iter().all(|packet| {
        parse_rtp_header(packet)
            .and_then(|header| header.video_extension)
            .is_some_and(|extension| extension.media_frame_info == 0x08)
    }));

    let mut delta = vec![0, 0, 0, 1, 0x41];
    delta.extend((0..3_000).map(|i| (i % 251) as u8));
    let delta_packets = pipe.protect_video(&delta);
    assert!(delta_packets.len() > 1);
    assert!(delta_packets.iter().all(|packet| {
        parse_rtp_header(packet)
            .and_then(|header| header.video_extension)
            .is_some_and(|extension| extension.media_frame_info == 0x00)
    }));
}

#[test]
fn video_forged_tag_rejected_and_stream_survives() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let a = "111111111111111:0@lid";
    let b = "222222222222222:0@lid";
    let mut tx = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
    let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();

    let au = video_au(50);
    let packets = tx.protect_video(&au);
    let mut forged = packets[0].clone();
    let seq = u16::from_be_bytes([forged[2], forged[3]]);
    forged[2..4].copy_from_slice(&seq.wrapping_add(0x4000).to_be_bytes());
    assert!(
        rx.unprotect_video(&forged).is_none(),
        "tampered video packet must fail authentication"
    );
    assert_eq!(
        rx.unprotect_video(&packets[0]),
        Some(vec![au]),
        "legit packet still decrypts after the forgery"
    );
    // Garbage never panics.
    assert!(rx.unprotect_video(&[]).is_none());
    assert!(rx.unprotect_video(&[0xff; 9]).is_none());
}

#[test]
fn video_rekey_recv_switches_to_answering_device() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let caller = "111111111111111:0@lid";
    let callee_base = "222222222222222:0@lid";
    let callee_answering = "222222222222222:2@lid";

    let mut answerer_tx =
        VideoPipeline::new(&video_params(&call_key, callee_answering, caller)).unwrap();
    let mut caller_rx = VideoPipeline::new(&video_params(&call_key, caller, callee_base)).unwrap();

    let au = video_au(60);
    let f1 = answerer_tx.protect_video(&au);
    assert!(
        caller_rx.unprotect_video(&f1[0]).is_none(),
        "base-LID keys must reject the companion's video"
    );
    assert!(caller_rx.rekey_recv(&call_key, callee_answering));
    let f2 = answerer_tx.protect_video(&au);
    assert_eq!(caller_rx.unprotect_video(&f2[0]), Some(vec![au]));
    // Malformed key refuses without clobbering state.
    assert!(!caller_rx.rekey_recv(&CallKey::from_vec(vec![0u8; 4]), callee_answering));
}

#[test]
fn video_pipeline_rejects_bad_setup() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let lid = "222222222222222:0@lid";
    let mut p = video_params(&call_key, lid, lid);
    p.warp_mi_tag_len = 0;
    assert!(VideoPipeline::new(&p).is_none());
    p.warp_mi_tag_len = 21;
    assert!(VideoPipeline::new(&p).is_none());
    let mut zero_stride = video_params(&call_key, lid, lid);
    zero_stride.ts_stride = 0;
    assert!(
        VideoPipeline::new(&zero_stride).is_none(),
        "a zero timestamp stride must be rejected"
    );
    let short_key = CallKey::from_vec(vec![0u8; 8]);
    let mut short = video_params(&short_key, lid, lid);
    short.warp_mi_tag_len = WARP_MI_TAG_LEN;
    assert!(
        VideoPipeline::new(&short).is_none(),
        "short callKey must be rejected"
    );
    // Empty AU produces no packets rather than a marker-only ghost.
    let mut ok = VideoPipeline::new(&video_params(&call_key, lid, lid)).unwrap();
    assert!(ok.protect_video(&[]).is_empty());
}

#[test]
fn timed_video_input_preserves_a_capture_gap_in_rtp() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let lid = "222222222222222:0@lid";
    let stride = 6_000;
    let mut pipe = VideoPipeline::new(&VideoPipelineParams {
        key_material: (&call_key).into(),
        self_lid: lid,
        peer_lid: lid,
        ssrc: 0x1234_5678,
        ts_stride: stride,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    })
    .unwrap();
    let au = [0, 0, 0, 1, 0x65, 1, 2, 3];
    let first = parse_rtp_header(&pipe.protect_video(&au).pop().unwrap()).unwrap();
    assert_eq!(first.timestamp, 0);

    // The source captured one AU at the missing timestamp. Supplying the next capture clock
    // value keeps the RTP timeline at 3 * stride even though only two AUs reach this pipeline.
    pipe.set_video_timestamp(stride * 3);
    let after_gap = parse_rtp_header(&pipe.protect_video(&au).pop().unwrap()).unwrap();
    assert_eq!(after_gap.timestamp, stride * 3);
}

// The esp32 control/crypto plane. An embedded consumer with no UDP, no codec, and no audio
// drives exactly this much of the call stack over its main WebSocket connection: the signaling
// state machine plus E2E-SRTP key derivation. It never constructs the media engine and never
// runs MLow. This pins that surface as pure sync logic (no runtime, no FFI), which is all the
// esp32-S3 can do today; running the codec there is out of scope.
#[test]
fn esp32_control_plane_signaling_and_crypto_without_media() {
    // Signaling: drive an incoming call through its lifecycle.
    let peer = Jid::new("222222222222222", Server::Lid);
    let mut call = CallSession::new_incoming("CID", peer.clone(), peer);
    assert_eq!(call.phase(), CallPhase::Ringing);
    assert!(call.transition_to(CallPhase::Connecting));
    assert!(call.transition_to(CallPhase::Active));
    assert!(call.transition_to(CallPhase::Ended));

    // Crypto: derive the E2E-SRTP keys from the callKey. This is HKDF only (no codec, no FFI),
    // so it is viable on the esp32; building the pipeline does not encode or decode any audio.
    let call_key = CallKey::from_vec((0u8..32).collect());
    let pipeline = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: "111@lid",
        peer_lid: "222@lid",
        ssrc: 0x1234,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    });
    assert!(
        pipeline.is_some(),
        "key derivation must succeed on the control plane"
    );
}

fn protect_padded_srtp(
    send_keys: &E2eSrtpKeys,
    header: &RtpHeader,
    roc: u32,
    payload_with_padding: &[u8],
) -> Vec<u8> {
    let mut packet = Vec::new();
    encode_rtp_header_into(header, &mut packet);
    packet[0] |= 0x20;
    let payload_start = packet.len();
    packet.extend_from_slice(payload_with_padding);
    crypt_payload_in_place(
        send_keys,
        header.ssrc,
        header.sequence_number,
        roc,
        &mut packet[payload_start..],
    );
    append_warp_mi_tag_in_place(
        send_keys.auth_key.as_bytes(),
        &mut packet,
        roc,
        WARP_MI_TAG_LEN,
    );
    packet
}

#[test]
fn padded_audio_srtp_strips_rtp_padding_and_rejects_malformed_padding() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let lid = "222222222222222:0@lid";
    let params = MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: lid,
        peer_lid: lid,
        ssrc: 0x1234_5678,
        samples_per_packet: 960,
        warp_mi_tag_len: WARP_MI_TAG_LEN,
    };
    let tx = MediaPipeline::new(&params).unwrap();
    let mut rx = MediaPipeline::new(&params).unwrap();

    let media = [0x48u8, 0x11, 0x22, 0x33, 0x44];
    let mut padded = media.to_vec();
    padded.extend_from_slice(&[0x00, 0x00, 0x03]);
    let header = |seq: u16| RtpHeader {
        marker: false,
        payload_type: crate::voip_control::audio_format::RTP_PAYLOAD_TYPE_MLOW_SEPARATE,
        sequence_number: seq,
        timestamp: u32::from(seq) * 960,
        ssrc: 0x1234_5678,
        extension_word: None,
        video_extension: None,
    };

    let pkt = protect_padded_srtp(&tx.send_keys, &header(1), 0, &padded);
    let (_, payload) = rx.unprotect_audio(&pkt).unwrap();
    assert_eq!(payload, media);

    // Padding-only packet (count == payload length) yields an empty media payload.
    let keepalive = protect_padded_srtp(&tx.send_keys, &header(2), 0, &[0x00, 0x00, 0x03]);
    let (_, empty) = rx.unprotect_audio(&keepalive).unwrap();
    assert!(empty.is_empty());

    // RFC 3550 §5.1: padding count of 0 or larger than the decrypted payload is invalid.
    let zero_pad = protect_padded_srtp(&tx.send_keys, &header(3), 0, &[0x48, 0x11, 0x00]);
    assert_eq!(
        rx.unprotect_audio_checked(&zero_pad),
        Err(SrtpReceiveError::InvalidPadding)
    );

    let oversized_pad = protect_padded_srtp(&tx.send_keys, &header(4), 0, &[0x48, 0x11, 0x05]);
    assert_eq!(
        rx.unprotect_audio_checked(&oversized_pad),
        Err(SrtpReceiveError::InvalidPadding)
    );
}

#[test]
fn padded_non_piggybacked_video_strips_rtp_padding_in_both_direct_and_held_paths() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let me = "111111111111111:0@lid";
    let peer = "222222222222222:0@lid";
    let tx = VideoPipeline::new(&video_params(&call_key, me, peer)).unwrap();
    let mut direct_rx = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();
    let mut held_rx = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();

    let nal = [0x65u8, 0x88, 0x84, 0x21, 0xaa, 0xbb];
    let mut padded = nal.to_vec();
    padded.extend_from_slice(&[0x00, 0x00, 0x00, 0x04]);
    let header = RtpHeader {
        marker: true,
        payload_type: crate::voip::rtp::RTP_PAYLOAD_TYPE_H264,
        sequence_number: 1,
        timestamp: 90_000,
        ssrc: 0x5566_7788,
        extension_word: None,
        video_extension: None,
    };
    let pkt = protect_padded_srtp(&tx.send_keys, &header, 0, &padded);

    let mut expected_au = vec![0x00, 0x00, 0x00, 0x01];
    expected_au.extend_from_slice(&nal);

    let (_, direct_aus, audio, payload_len) = direct_rx.unprotect_video_packet_split(&pkt).unwrap();
    assert_eq!(audio, None);
    assert_eq!(payload_len, nal.len());
    assert_eq!(direct_aus, vec![(90_000, expected_au.clone(), None)]);

    let (_, held_aus, audio, payload_len) = held_rx.unprotect_video_packet_held(&pkt, 0).unwrap();
    assert_eq!(audio, None);
    assert_eq!(payload_len, nal.len());
    assert_eq!(held_aus, vec![(90_000, expected_au, None)]);
}

// Padded recovery at the post-validation seam the engine drives: plaintext packets
// (already-received payloads paired with synthetic headers, no protected packet
// built here) carry valid padding, one is lost, and the repair payload rebuilds
// it through `repair_video`. The recovered access unit must equal the known
// original bytes, and only appear once the repair lands.
#[test]
fn padded_plaintext_repair_rebuilds_the_lost_packet_byte_for_byte() {
    use crate::voip::fec::encode_fec_payload;

    let call_key = CallKey::from_vec((0u8..32).collect());
    let me = "111111111111111:0@lid";
    let peer = "222222222222222:0@lid";
    let mut rx = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();
    let ssrc = 0x5566_7788u32;
    rx.depacketizer_ssrc = Some(ssrc);

    let au = video_au(6000);
    let mut packetized = PacketizedAu::default();
    packetize_au(&au, &mut packetized);
    assert!(
        packetized.len() >= 5,
        "the AU must span at least five packets"
    );
    let plains: Vec<Vec<u8>> = packetized
        .iter()
        .enumerate()
        .map(|(index, payload)| {
            let mut plain = Vec::new();
            encode_rtp_header_into(
                &RtpHeader {
                    marker: index + 1 == packetized.len(),
                    payload_type: crate::voip::rtp::RTP_PAYLOAD_TYPE_H264,
                    sequence_number: 100 + index as u16,
                    timestamp: 90_000,
                    ssrc,
                    extension_word: None,
                    video_extension: None,
                },
                &mut plain,
            );
            plain.extend_from_slice(payload);
            plain[0] |= 0x20;
            plain.extend_from_slice(&[0x00, 0x00, 0x00, 0x04]);
            plain
        })
        .collect();

    let lost = 1usize;
    let repair = encode_fec_payload(&[&plains[lost], &plains[lost + 1], &plains[lost + 2]])
        .expect("repair over the padded plaintext packets");

    let mut completed = Vec::new();
    for (index, plain) in plains.iter().enumerate() {
        if index == lost {
            continue;
        }
        let released = rx.inbound_fec.arrive(0, 100 + index as u16, plain.clone());
        completed.extend(rx.reassemble(released));
    }
    assert!(
        completed.is_empty(),
        "the lost packet keeps the picture incomplete until the repair arrives"
    );

    let (repaired, accepted) = rx.repair_video(&repair, 1);
    assert!(accepted);
    completed.extend(repaired);
    assert_eq!(completed, vec![(90_000, au, None)]);
}

// The held path's guard, exercised directly on generic plaintext payloads
// in-process: a packet whose padding count is malformed is skipped before
// depacketization, so its marker does not complete the buffered access unit,
// and a later valid marker still completes it from the valid packets alone.
#[test]
fn reassemble_skips_invalid_padding_without_completing_the_access_unit() {
    let call_key = CallKey::from_vec((0u8..32).collect());
    let me = "111111111111111:0@lid";
    let peer = "222222222222222:0@lid";
    let mut rx = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();

    let nal1 = [0x65u8, 0x88, 0x11, 0x22];
    let nal2 = [0x65u8, 0x88, 0x33, 0x44];
    // The last byte doubles as the padding count: zero is malformed (RFC 3550 §5.1).
    let invalid_nal = [0x65u8, 0x88, 0x99, 0x00];
    let plain = |sequence_number: u16, marker: bool, payload: &[u8]| -> Vec<u8> {
        let mut packet = Vec::new();
        encode_rtp_header_into(
            &RtpHeader {
                marker,
                payload_type: crate::voip::rtp::RTP_PAYLOAD_TYPE_H264,
                sequence_number,
                timestamp: 90_000,
                ssrc: 0x5566_7788,
                extension_word: None,
                video_extension: None,
            },
            &mut packet,
        );
        packet[0] |= 0x20;
        packet.extend_from_slice(payload);
        packet
    };
    let padded = |nal: &[u8]| -> Vec<u8> {
        let mut payload = nal.to_vec();
        payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x04]);
        payload
    };
    let released = |packet: Vec<u8>| Released {
        packet,
        rebuilt: false,
    };

    let mut expected_au = vec![0x00, 0x00, 0x00, 0x01];
    expected_au.extend_from_slice(&nal1);
    expected_au.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    expected_au.extend_from_slice(&nal2);

    assert!(
        rx.reassemble(vec![released(plain(100, false, &padded(&nal1)))])
            .is_empty()
    );
    assert!(
        rx.reassemble(vec![released(plain(101, true, &invalid_nal))])
            .is_empty(),
        "the invalid packet's marker must not complete the access unit"
    );
    assert_eq!(
        rx.reassemble(vec![released(plain(102, true, &padded(&nal2)))]),
        vec![(90_000, expected_au, None)]
    );
}
