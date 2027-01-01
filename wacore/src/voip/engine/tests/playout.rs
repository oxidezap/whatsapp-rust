mod priming;
mod timing;
use super::*;
use crate::voip::rtp::RTP_PAYLOAD_TYPE_MLOW_SEPARATE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Schedule {
    Regular,
    Reordered,
    Burst,
    Loss,
    LateWake,
}

fn replay(schedule: Schedule) {
    let frames = mlow_tone_frames(120);
    let mut eng = allocated_engine();
    let mut peer = direct_peer_audio(&config(true).call_key);
    let mut arrivals = Vec::new();
    for (i, frame) in frames.iter().enumerate() {
        let packet = peer.protect_audio(frame);
        let delay = match schedule {
            Schedule::Loss if i % 12 == 6 => continue,
            Schedule::Burst if i >= 6 => 3 * (3 - i % 4),
            Schedule::Reordered if i % 12 == 6 => 4,
            _ => 0,
        };
        arrivals.push((i * 3 + delay, packet));
    }
    arrivals.sort_by_key(|(tick, _)| *tick);
    let mut arrivals = arrivals.into_iter().peekable();
    let mut silent = 0;
    let mut peak = 0;
    let mut played = Vec::new();
    let (speaker, _receiver) = async_channel::bounded(2);
    for tick in 0..360 {
        let now = tick as Millis * PLAYOUT_MS;
        while let Some((_, packet)) = arrivals.next_if(|(due, _)| *due == tick) {
            eng.handle_input(now, Input::RelayPacket(&packet));
            let _ = drain(&mut eng);
            peak = peak.max(eng.jitter_len());
        }
        if tick == 0 || (schedule == Schedule::LateWake && tick % 15 == 5) {
            continue;
        }
        crate::voip::driver::drive_timeout(&mut eng, now, &speaker);
        for output in drain(&mut eng).0 {
            if let Output::Playout(samples) = output {
                assert_eq!(samples.len(), PLAYOUT_DRAIN);
                if tick >= 15 && samples.iter().all(|s| *s == 0) {
                    silent += 1;
                }
                played.extend(samples);
            }
        }
    }
    let stats = eng.media_stats();
    assert_eq!(played.len(), 359 * PLAYOUT_DRAIN);
    assert_eq!(stats.audio_frames_concealed, 0);
    assert_eq!(stats.audio_reorder_dropped, 0);
    assert_eq!(
        stats.playout_concealed_samples / PLAYOUT_DRAIN as u32,
        match schedule {
            Schedule::Regular | Schedule::LateWake => 0,
            Schedule::Reordered => 1,
            Schedule::Burst => 6,
            Schedule::Loss => 29,
        }
    );
    assert_eq!(
        stats.audio_frames_decoded,
        if schedule == Schedule::Loss { 330 } else { 360 }
    );
    assert!(peak <= PLAYOUT_CAP);
    assert_eq!(stats.playout_trimmed_samples, 0);
    assert_eq!(silent, 0);
    if matches!(schedule, Schedule::Regular | Schedule::LateWake) {
        let mut decoder = mlow::MlowDecoder::new();
        let expected: Vec<i16> = frames
            .iter()
            .flat_map(|frame| decoder.decode(frame))
            .map(|s| (s * 32767.0).clamp(-32768.0, 32767.0) as i16)
            .collect();
        assert!(played[2 * PLAYOUT_DRAIN..] == expected[..played.len() - 2 * PLAYOUT_DRAIN]);
    }
}

#[test]
fn regular() {
    replay(Schedule::Regular);
}
#[test]
fn reordered() {
    replay(Schedule::Reordered);
}
#[test]
fn burst() {
    replay(Schedule::Burst);
}
#[test]
fn loss() {
    replay(Schedule::Loss);
}
#[test]
fn late_wake() {
    replay(Schedule::LateWake);
}

#[test]
fn reordered_speech_matches_in_order_pcm_and_history() {
    let frames = mlow_tone_frames(5);
    let mut eng = allocated_engine();
    let mut peer = direct_peer_audio(&config(true).call_key);
    let packets: Vec<_> = frames
        .iter()
        .map(|frame| peer.protect_audio(frame))
        .collect();
    for (now, i) in [(0, 0), (60, 2), (80, 1), (120, 3)] {
        eng.handle_input(now, Input::RelayPacket(&packets[i]));
    }
    let mut decoder = mlow::MlowDecoder::new();
    let expected: VecDeque<i16> = frames[..4]
        .iter()
        .flat_map(|frame| decoder.decode(frame))
        .map(|s| (s * 32767.0).clamp(-32768.0, 32767.0) as i16)
        .collect();
    let pcm = eng.media.as_mut().unwrap().pcm.as_mut().unwrap();
    assert!(pcm.jitter == expected);
    assert!(pcm.decoder.decode(&frames[4]) == decoder.decode(&frames[4]));
}

#[test]
fn a_repair_can_fill_a_gap_until_the_decoder_passes_it() {
    let frames = mlow_tone_frames(4);
    let packet = |i: usize| {
        plain_peer_audio(
            RTP_PAYLOAD_TYPE_MLOW_SEPARATE,
            (u16::MAX - 1).wrapping_add(i as u16),
            &frames[i],
        )
    };
    for repair in [false, true] {
        let mut eng = allocated_engine();
        eng.on_piggybacked_audio(0, &packet(0));
        eng.on_piggybacked_audio(10, &packet(2));
        assert_eq!(eng.media_stats().audio_frames_decoded, 3);
        if repair {
            eng.on_recovered_audio(25, &packet(1));
            assert_eq!(eng.media_stats().audio_frames_decoded, 9);
        }
        eng.handle_input(60, Input::Timeout);
        eng.on_recovered_audio(61, &packet(1));
        eng.on_piggybacked_audio(62, &packet(3));
        let mut control = mlow::MlowDecoder::new();
        let mut expected = VecDeque::new();
        for (idx, frame) in frames.iter().enumerate() {
            if !repair && idx == 1 {
                continue;
            }
            expected.extend(
                control
                    .decode(frame)
                    .into_iter()
                    .map(|s| (s * 32767.0).clamp(-32768.0, 32767.0) as i16),
            );
        }
        expected.drain(..PLAYOUT_DRAIN);
        assert!(eng.media.as_ref().unwrap().pcm.as_ref().unwrap().jitter == expected);
        assert_eq!(
            eng.media_stats().audio_frames_decoded,
            if repair { 12 } else { 9 }
        );
    }
}

#[test]
fn overdue_tick_checks_speaker_room_and_keeps_one_packet() {
    for (capacity, queued, now, blocks) in
        [(2, 0, 60, 2), (2, 1, 60, 1), (1, 0, 60, 1), (2, 0, 500, 1)]
    {
        let mut eng = allocated_engine();
        let mut peer = direct_peer_audio(&config(true).call_key);
        for frame in mlow_tone_frames(3) {
            eng.handle_input(0, Input::RelayPacket(&peer.protect_audio(&frame)));
        }
        eng.handle_input(20, Input::Timeout);
        let _ = drain(&mut eng);
        let (speaker, _rx) = async_channel::bounded(capacity);
        for _ in 0..queued {
            speaker.try_send(vec![0; 320]).unwrap();
        }
        crate::voip::driver::drive_timeout(&mut eng, now, &speaker);
        let frames = drain(&mut eng)
            .0
            .into_iter()
            .filter(|o| matches!(o, Output::Playout(_)))
            .count();
        assert_eq!(frames, blocks);
        assert!(eng.jitter_len() >= 960);
    }
}

#[test]
fn a_new_receive_epoch_cannot_release_an_old_packet() {
    let frames = mlow_tone_frames(3);
    enum Transition {
        Rekey,
        Switch,
        Promote,
    }
    use Transition::*;
    for reset in [Rekey, Switch, Promote] {
        let mut cfg = config(true);
        let participant = ssrc::format_e2e_srtp_participant_id(&cfg.self_lid);
        cfg.ssrc = ssrc::derive_wasm_participant_ssrc(&cfg.call_id, &participant, 0);
        let mut peer = direct_peer_audio(&cfg.call_key);
        let mut eng = CallEngine::new(cfg, TxIdSource::sequential()).unwrap();
        eng.start(0, 0);
        let _ = drain(&mut eng);
        let success = allocate_success(&eng);
        eng.handle_input(0, Input::RelayPacket(&success));
        let _ = drain(&mut eng);
        let packets: Vec<_> = frames
            .iter()
            .map(|frame| peer.protect_audio(frame))
            .collect();
        eng.handle_input(0, Input::RelayPacket(&packets[0]));
        eng.handle_input(2, Input::RelayPacket(&packets[2]));
        assert_eq!(eng.media_stats().audio_frames_decoded, 3);
        match reset {
            Rekey => assert!(eng.rekey_recv(PEER_LID)),
            Switch => eng
                .switch_audio_codec(AudioCodec::Opus, CodecDecisionSource::Negotiated)
                .unwrap(),
            Promote => {
                eng.apply_group_update(5, &group_update("audio")).unwrap();
            }
        }
        eng.handle_input(100, Input::Timeout);
        assert_eq!(eng.media_stats().audio_frames_decoded, 3);
        assert_eq!(eng.media_stats().audio_reorder_dropped, 1);
    }
}

#[test]
fn gaps_expire_on_ticks_and_never_rewind_the_predictor() {
    let frames = mlow_tone_frames(5);
    let mut eng = allocated_engine();
    let mut peer = direct_peer_audio(&config(true).call_key);
    let packets: Vec<_> = frames.iter().map(|f| peer.protect_audio(f)).collect();
    eng.handle_input(0, Input::RelayPacket(&packets[0]));
    eng.handle_input(60, Input::RelayPacket(&packets[2]));
    eng.handle_input(80, Input::Timeout);
    assert_eq!(eng.media_stats().audio_frames_decoded, 3);
    eng.handle_input(100, Input::Timeout);
    assert_eq!(eng.media_stats().audio_frames_decoded, 6);
    eng.handle_input(101, Input::RelayPacket(&packets[1]));
    assert_eq!(eng.media_stats().audio_reorder_dropped, 1);
    eng.handle_input(120, Input::RelayPacket(&packets[4]));
    eng.handle_input(1000, Input::Timeout);
    assert_eq!(eng.media_stats().audio_reorder_dropped, 2);
    assert_eq!(eng.media_stats().audio_frames_decoded, 6);
}

#[test]
fn held_packets_are_bounded_and_do_not_cross_sources() {
    let mut eng = allocated_engine();
    let frame = &mlow_tone_frames(1)[0];
    let mut send = |seq: u16, ssrc: u32, bytes: &[u8]| {
        let h = crate::voip::rtp::RtpHeader {
            ssrc,
            sequence_number: seq,
            timestamp: u32::from(seq) * 960,
            payload_type: 120,
            marker: false,
            extension_word: None,
            video_extension: None,
        };
        eng.on_audio_rtp(0, h, bytes.to_vec());
        eng.media_stats()
    };
    send(0, 1, frame);
    assert_eq!(send(2, 1, &[0; 4097]).audio_reorder_dropped, 1);
    for i in 3..6 {
        assert_eq!(send(i, 1, frame).audio_frames_decoded, 3);
    }
    assert_eq!(send(6, 1, frame).audio_frames_decoded, 15);
    send(8, 1, frame);
    let stats = send(0, 2, frame);
    assert_eq!(stats.audio_reorder_dropped, 2);
    assert_eq!(stats.audio_frames_decoded, 18);
}

fn receive(eng: &mut CallEngine, now: Millis, ssrc: u32, seq: u16, data: &[u8]) {
    let header = crate::voip::rtp::RtpHeader {
        ssrc,
        sequence_number: seq,
        timestamp: u32::from(seq).wrapping_mul(SAMPLES),
        marker: false,
        payload_type: 120,
        extension_word: None,
        video_extension: None,
    };
    eng.on_audio_rtp(now, header, data.to_vec());
}

#[test]
fn padding_closes_only_its_own_gap() {
    let frames = mlow_tone_frames(3);
    for seq in [10u16, u16::MAX] {
        for late in [false, true] {
            let mut eng = allocated_engine();
            receive(&mut eng, 0, 1, seq, &frames[0]);
            let order = if late { [2, 1] } else { [1, 2] };
            for (i, step) in order.into_iter().enumerate() {
                receive(
                    &mut eng,
                    1 + i as u64,
                    1,
                    seq.wrapping_add(step),
                    if step == 1 { &[] } else { &frames[1] },
                );
            }
            assert_eq!(eng.media_stats().audio_frames_decoded, 6);
            assert_eq!(eng.jitter_len(), 1920);
            assert_eq!(eng.media_stats().audio_reorder_dropped, 0);
        }
    }
}

#[test]
fn failed_sframe_closes_the_slot_without_feeding_ciphertext_to_the_decoder() {
    let mut cfg = config(true);
    cfg.enable_sframe = true;
    let mut peer = SframeSession::new(&cfg.call_key, PEER_LID, SELF_LID).unwrap();
    let mut eng = CallEngine::new(cfg, TxIdSource::sequential()).unwrap();
    let frames = mlow_tone_frames(3);
    receive(&mut eng, 0, 1, 10, &peer.encrypt(&frames[0]));
    let mut bad = peer.encrypt(&frames[1]);
    bad[0] ^= 1;
    receive(&mut eng, 1, 1, 11, &bad);
    receive(&mut eng, 2, 1, 12, &peer.encrypt(&frames[2]));
    assert_eq!(eng.media_stats().sframe_decrypt_failed, 1);
    assert_eq!(eng.media_stats().audio_frames_decoded, 6);
    assert_eq!(eng.jitter_len(), 1920);
}

#[test]
fn repair_behind_padding_still_reaches_the_decoder() {
    let frames = mlow_tone_frames(3);
    let mut eng = allocated_engine();
    receive(&mut eng, 0, peer_audio_ssrc(), 10, &frames[0]);
    receive(&mut eng, 1, peer_audio_ssrc(), 12, &[]);
    eng.on_recovered_audio(
        2,
        &plain_peer_audio(RTP_PAYLOAD_TYPE_MLOW_SEPARATE, 11, &frames[1]),
    );
    assert_eq!(eng.media_stats().audio_frames_decoded, 6);
    receive(&mut eng, 3, peer_audio_ssrc(), 13, &frames[2]);
    assert_eq!(eng.media_stats().audio_frames_decoded, 9);
}

#[test]
fn expired_payload_does_not_commit_a_future_sequence() {
    let frames = mlow_tone_frames(4);
    let mut eng = allocated_engine();
    receive(&mut eng, 0, 1, 10, &frames[0]);
    receive(&mut eng, 10, 1, 13, &frames[3]);
    eng.handle_input(500, Input::Timeout);
    receive(&mut eng, 510, 1, 11, &frames[1]);
    receive(&mut eng, 520, 1, 12, &frames[2]);
    assert_eq!(eng.media_stats().audio_frames_decoded, 9);
    assert_eq!(eng.media_stats().audio_reorder_dropped, 1);
}

#[test]
fn content_switch_decodes_held_speech_using_the_corrected_codec() {
    let mut eng =
        allocated_engine().with_foreign_audio_codec(Box::new(StubForeignCodec { samples: 960 }));
    let mut peer = direct_peer_audio(&config(true).call_key);
    let packets: Vec<_> = (0..7).map(|_| peer.protect_audio(&[0x58, 1, 2])).collect();
    for (i, idx) in [0, 1, 2, 4, 5, 3, 6].into_iter().enumerate() {
        eng.handle_input(i as u64, Input::RelayPacket(&packets[idx]));
    }
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
    assert_eq!(eng.media_stats().foreign_frames_decoded, 3);
    assert_eq!(eng.media_stats().audio_reorder_dropped, 0);
    assert_eq!(eng.jitter_len(), 3 * 960);
}

#[test]
fn a_late_source_cannot_clear_the_active_gap() {
    let frames = mlow_tone_frames(3);
    let mut eng = allocated_engine();
    receive(&mut eng, 0, 1, 10, &frames[0]);
    receive(&mut eng, 10, 2, 20, &frames[0]);
    receive(&mut eng, 20, 2, 22, &frames[2]);
    receive(&mut eng, 25, 1, 11, &frames[1]);
    assert_eq!(eng.media.as_ref().unwrap().audio_reception.ssrc(), Some(2));
    receive(&mut eng, 30, 2, 21, &frames[1]);
    assert_eq!(eng.media_stats().audio_frames_decoded, 12);
    assert_eq!(eng.media_stats().audio_reorder_dropped, 1);
}

#[test]
fn simultaneous_audio_and_video_deadlines_play_the_repair_first() {
    use crate::voip::e2e_srtp::{crypt_payload_in_place, derive_e2e_keys};
    use crate::voip::fec::{RTP_PAYLOAD_TYPE_VIDEO_FEC, encode_fec_payload};
    use crate::voip::rtp::RTP_PAYLOAD_TYPE_H264;
    let frames = mlow_tone_frames(3);
    let carrier = |seq, audio: &[u8]| {
        peer_packet_carrying_audio(
            RTP_PAYLOAD_TYPE_H264,
            peer_video_ssrc(),
            seq,
            &[0x65, 1, 2, 3],
            audio,
        )
    };
    let audio =
        |n: usize| plain_peer_audio(RTP_PAYLOAD_TYPE_MLOW_SEPARATE, 10 + n as u16, &frames[n]);
    let first = carrier(100, &audio(0));
    let missing = carrier(102, &audio(1));
    let later = carrier(103, &[]);
    let keys = derive_e2e_keys(
        &config(true).call_key,
        &ssrc::format_e2e_srtp_participant_id(PEER_LID),
    )
    .unwrap();
    let plain = |packet: &[u8]| {
        let header = parse_rtp_header(packet).unwrap();
        let start = crate::voip::rtp::rtp_header_byte_length(packet).unwrap();
        let mut bytes = packet[..packet.len() - WARP_MI_TAG_LEN].to_vec();
        crypt_payload_in_place(
            &keys,
            header.ssrc,
            header.sequence_number,
            0,
            &mut bytes[start..],
        );
        bytes
    };
    let repair = encode_fec_payload(&[&plain(&missing), &plain(&later)]).unwrap();
    let fec = peer_packet_carrying_audio(RTP_PAYLOAD_TYPE_VIDEO_FEC, 0x0bad_f00d, 1, &repair, &[]);
    let mut eng = allocated_video_engine(CallDirection::Incoming);
    eng.handle_input(2, Input::RelayPacket(&first));
    eng.handle_input(10, Input::RelayPacket(&later));
    eng.handle_input(11, Input::RelayPacket(&fec));
    assert_eq!(eng.media_stats().video_fec_recovered, 1);
    eng.on_piggybacked_audio(70, &audio(2));
    assert_eq!(eng.media_stats().audio_frames_decoded, 3);
    eng.handle_input(10 + crate::voip::fec_receive::HOLD_MS, Input::Timeout);
    assert_eq!(eng.media_stats().audio_frames_decoded, 9);
    assert_eq!(eng.jitter_len(), 3 * 960 - PLAYOUT_DRAIN);
}

#[test]
fn multiple_repairs_can_fill_the_same_expiring_gap() {
    let frames = mlow_tone_frames(4);
    let mut eng = allocated_engine();
    receive(&mut eng, 0, peer_audio_ssrc(), 10, &frames[0]);
    receive(&mut eng, 5, peer_audio_ssrc(), 13, &frames[3]);
    for seq in [11u16, 12] {
        let packet = plain_peer_audio(
            RTP_PAYLOAD_TYPE_MLOW_SEPARATE,
            seq,
            &frames[usize::from(seq - 10)],
        );
        eng.on_recovered_audio(50, &packet);
    }
    eng.handle_input(50, Input::Timeout);
    assert_eq!(eng.media_stats().audio_frames_decoded, 12);
    assert_eq!(eng.media_stats().audio_reorder_dropped, 0);
}

#[test]
fn a_returning_source_needs_progress_after_the_last_active_packet() {
    let frame = &mlow_tone_frames(1)[0];
    let mut eng = allocated_engine();
    for (now, ssrc, seq) in [
        (0, 1, 10),
        (10, 2, 20),
        (20, 3, 30),
        (30, 1, 13),
        (50, 3, 31),
        (120, 1, 11),
        (130, 1, 12),
        (140, 1, 14),
    ] {
        receive(&mut eng, now, ssrc, seq, frame);
    }
    assert_eq!(eng.media.as_ref().unwrap().audio_reception.ssrc(), Some(3));
    assert_eq!(eng.media_stats().audio_frames_decoded, 12);
    receive(&mut eng, 150, 1, 15, frame);
    assert_eq!(eng.media.as_ref().unwrap().audio_reception.ssrc(), Some(1));
    assert_eq!(eng.media_stats().audio_frames_decoded, 15);
    receive(&mut eng, 160, 2, 21, frame);
    assert_eq!(eng.media_stats().audio_frames_decoded, 15);
    receive(&mut eng, 500, 2, 22, frame);
    assert_eq!(eng.media_stats().audio_frames_decoded, 18);
}

#[test]
fn skipping_a_full_window_does_not_alias_the_next_sequence() {
    let frames = mlow_tone_frames(2);
    let mut eng = allocated_engine();
    receive(&mut eng, 0, 1, 1, &frames[0]);
    for seq in (2..=65).rev() {
        receive(&mut eng, 1, 1, seq, &[]);
    }
    receive(&mut eng, 2, 1, 66, &frames[1]);
    assert_eq!(eng.media_stats().audio_frames_decoded, 6);
    assert_eq!(eng.media_stats().audio_reorder_dropped, 0);
}

#[test]
fn native_opus_stops_waiting_for_gaps_after_correction() {
    let mut eng =
        allocated_engine().with_foreign_audio_codec(Box::new(StubForeignCodec { samples: 960 }));
    let opus = &[0x58, 1, 2];
    for seq in [1, 2, 3, 5, 7, 4] {
        receive(&mut eng, 0, 1, seq, opus);
    }
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
    assert_eq!(eng.media_stats().foreign_frames_decoded, 2);
    receive(&mut eng, 60, 1, 9, opus);
    assert_eq!(eng.media_stats().foreign_frames_decoded, 3);
    assert_eq!(eng.jitter_len(), 3 * 960);
}

#[test]
fn a_held_packet_counts_as_progress_against_returning_sources() {
    let mut eng = allocated_engine();
    let frames = mlow_tone_frames(3);
    receive(&mut eng, 0, 1, 10, &frames[0]);
    receive(&mut eng, 60, 2, 20, &frames[0]);
    receive(&mut eng, 180, 2, 22, &frames[2]);
    receive(&mut eng, 181, 1, 11, &frames[1]);
    receive(&mut eng, 182, 1, 12, &frames[2]);
    assert_eq!(eng.media.as_ref().unwrap().audio_reception.ssrc(), Some(2));
    receive(&mut eng, 183, 2, 21, &frames[1]);
    assert_eq!(eng.media_stats().audio_frames_decoded, 12);
    assert_eq!(eng.media_stats().audio_reorder_dropped, 2);
}

#[test]
fn padding_tracks_the_new_rtcp_source_without_taking_playout() {
    let mut eng = allocated_engine();
    let frames = mlow_tone_frames(3);
    receive(&mut eng, 0, 1, 10, &frames[0]);
    receive(&mut eng, 10, 1, 12, &frames[2]);
    for seq in [20, 21, 22] {
        receive(&mut eng, u64::from(seq), 2, seq, &[]);
    }
    let report = eng
        .media
        .as_mut()
        .unwrap()
        .audio_reception
        .report(23)
        .unwrap();
    assert_eq!(
        (
            report.ssrc,
            report.extended_highest_sequence,
            report.bytes_received
        ),
        (2, 22, 0)
    );
    receive(&mut eng, 30, 1, 11, &frames[1]);
    assert_eq!(eng.media_stats().audio_frames_decoded, 9);
    assert_eq!(eng.media_stats().audio_reorder_dropped, 0);
}

#[test]
fn negotiated_codec_switch_keeps_the_committed_repair_boundary() {
    let mut eng =
        allocated_engine().with_foreign_audio_codec(Box::new(StubForeignCodec { samples: 960 }));
    eng.switch_audio_codec(AudioCodec::Opus, CodecDecisionSource::Negotiated)
        .unwrap();
    receive(&mut eng, 0, peer_audio_ssrc(), 12, &[0x58, 1, 2]);
    assert_eq!(eng.jitter_len(), 960);
    eng.switch_audio_codec(AudioCodec::Mlow, CodecDecisionSource::Negotiated)
        .unwrap();
    let frames = mlow_tone_frames(2);
    eng.on_recovered_audio(20, &plain_peer_audio(120, 11, &frames[0]));
    assert_eq!(eng.jitter_len(), 960);
    assert_eq!(eng.media_stats().audio_frames_decoded, 0);
    eng.on_recovered_audio(30, &plain_peer_audio(120, 13, &frames[1]));
    assert_eq!(eng.media_stats().audio_frames_decoded, 3);
}

#[test]
fn queued_opus_cannot_seed_mlow_concealment() {
    use crate::voip::audio::ForeignCodecError;
    struct Tone;
    impl ForeignAudioCodec for Tone {
        fn decode(&mut self, _: &[u8], out: &mut Vec<i16>) -> Result<(), ForeignCodecError> {
            out.extend((0..960).map(|i| (12000.0 * (i as f32 * 0.07).sin()) as i16));
            Ok(())
        }
        fn conceal(&mut self, _: usize, _: &mut Vec<i16>) {
            unreachable!()
        }
        fn encode(&mut self, _: &[i16], _: &mut Vec<u8>) -> Result<(), ForeignCodecError> {
            unreachable!()
        }
    }
    let mut eng = allocated_engine().with_foreign_audio_codec(Box::new(Tone));
    eng.switch_audio_codec(AudioCodec::Opus, CodecDecisionSource::Negotiated)
        .unwrap();
    for seq in [10, 11] {
        receive(&mut eng, 0, 1, seq, &[0x58, 1, 2]);
    }
    eng.switch_audio_codec(AudioCodec::Mlow, CodecDecisionSource::Negotiated)
        .unwrap();
    for tick in 1..=7 {
        eng.handle_input(tick * PLAYOUT_MS, Input::Timeout);
        let frame = drain(&mut eng)
            .0
            .into_iter()
            .find_map(|o| {
                if let Output::Playout(pcm) = o {
                    Some(pcm)
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(frame.iter().any(|&s| s != 0), tick <= 6);
    }
    assert_eq!(eng.media_stats().playout_concealed_samples, 0);
}

#[test]
fn native_padding_survives_the_negotiated_switch_without_becoming_a_gap() {
    let mut eng =
        allocated_engine().with_foreign_audio_codec(Box::new(StubForeignCodec { samples: 960 }));
    let frames = mlow_tone_frames(2);
    for (i, frame) in frames.iter().enumerate() {
        eng.switch_audio_codec(AudioCodec::Opus, CodecDecisionSource::Negotiated)
            .unwrap();
        let base = 10 + 4 * i as u16;
        let now = i as u64 * 100;
        receive(&mut eng, now + 10, 1, base, &[0x58, 1, 2]);
        receive(&mut eng, now + 20, 1, base + 2, &[]);
        receive(&mut eng, now + 30, 1, base + 1, &[0x58, 1, 2]);
        eng.switch_audio_codec(AudioCodec::Mlow, CodecDecisionSource::Negotiated)
            .unwrap();
        receive(&mut eng, now + 40, 1, base + 3, frame);
        assert_eq!(eng.media_stats().audio_frames_decoded, 3 * (i as u32 + 1));
    }
}

#[test]
fn codec_probe_uses_adjacent_slot_timing_across_padding() {
    let mut eng =
        allocated_engine().with_foreign_audio_codec(Box::new(StubForeignCodec { samples: 960 }));
    for seq in 10..=16 {
        assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Mlow));
        let payload: &[u8] = if seq % 2 == 0 { &[0x58, 1, 2] } else { &[] };
        receive(&mut eng, u64::from(seq) * 60, 1, seq, payload);
    }
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
    assert_eq!(eng.media_stats().codec_switches, 1);
}

#[test]
fn active_padding_prevents_a_retired_stream_from_displacing_held_audio() {
    let frames = mlow_tone_frames(3);
    let mut eng = allocated_engine();
    receive(&mut eng, 0, 1, 10, &frames[0]);
    receive(&mut eng, 10, 2, 20, &frames[0]);
    receive(&mut eng, 100, 2, 22, &frames[2]);
    receive(&mut eng, 155, 2, 23, &[]);
    receive(&mut eng, 161, 1, 11, &frames[1]);
    receive(&mut eng, 162, 1, 12, &frames[2]);
    assert_eq!(eng.media.as_ref().unwrap().audio_reception.ssrc(), Some(2));
    receive(&mut eng, 163, 2, 21, &frames[1]);
    assert_eq!(eng.media_stats().audio_frames_decoded, 12);
}

#[test]
fn early_padding_supplies_timing_only_after_the_missing_packet_arrives() {
    let mut eng =
        allocated_engine().with_foreign_audio_codec(Box::new(StubForeignCodec { samples: 960 }));
    for (now, seq) in [10, 12, 11, 14, 13, 15].into_iter().enumerate() {
        let payload: &[u8] = if matches!(seq, 12 | 14) {
            &[]
        } else {
            &[0x58, 1, 2]
        };
        receive(&mut eng, now as Millis, 1, seq, payload);
    }
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
    assert_eq!(eng.media_stats().audio_reorder_dropped, 0);
}

fn opus_engine() -> CallEngine {
    allocated_engine().with_foreign_audio_codec(Box::new(StubForeignCodec { samples: 960 }))
}

#[test]
fn late_native_speech_never_rewinds_the_decoder_after_correction() {
    let mut eng = opus_engine();
    for seq in [1, 2, 3, 4, 6, 7, 5, 9, 8] {
        receive(&mut eng, 0, 1, seq, &[0x58, 1, 2]);
    }
    assert_eq!(eng.media_stats().foreign_frames_decoded, 3);
    assert_eq!(eng.media_stats().audio_reorder_dropped, 2);
}

#[test]
fn opus_correction_leaves_room_for_the_rest_of_the_repair_batch() {
    let mut eng = opus_engine();
    let opus = &[0x58, 1, 2];
    for seq in [1, 2, 3, 5, 7] {
        receive(&mut eng, 0, peer_audio_ssrc(), seq, opus);
    }
    for seq in [4, 6] {
        eng.on_recovered_audio(1, &plain_peer_audio(120, seq, opus));
    }
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
    assert_eq!(eng.media_stats().foreign_frames_decoded, 3);
}

#[test]
fn rtcp_padding_from_another_source_cannot_restart_the_speech_probe() {
    let mut eng = opus_engine();
    for seq in 1..=4 {
        receive(&mut eng, 0, 1, seq, &[0x58, 1, 2]);
        receive(&mut eng, 0, 2, seq, &[]);
    }
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
}

#[test]
fn negotiated_switch_marks_discarded_slots_without_skipping_the_gap() {
    let frames = mlow_tone_frames(4);
    let mut eng = opus_engine();
    for base in [10, 14] {
        receive(&mut eng, 0, 1, base, &frames[0]);
        receive(&mut eng, 0, 1, base + 2, &frames[2]);
        for codec in [AudioCodec::Opus, AudioCodec::Mlow] {
            eng.switch_audio_codec(codec, CodecDecisionSource::Negotiated)
                .unwrap();
        }
        receive(&mut eng, 0, 1, base + 1, &frames[1]);
        receive(&mut eng, 0, 1, base + 3, &frames[3]);
    }
    assert_eq!(eng.media_stats().audio_frames_decoded, 18);
    assert_eq!(eng.media_stats().audio_reorder_dropped, 2);
}

#[test]
fn native_repair_can_fill_a_gap_behind_padding() {
    let mut eng = opus_engine();
    eng.switch_audio_codec(AudioCodec::Opus, CodecDecisionSource::Negotiated)
        .unwrap();
    receive(&mut eng, 0, peer_audio_ssrc(), 10, &[0x58, 1, 2]);
    receive(&mut eng, 1, peer_audio_ssrc(), 12, &[]);
    eng.on_recovered_audio(2, &plain_peer_audio(120, 11, &[0x58, 1, 2]));
    assert_eq!(eng.media_stats().foreign_frames_decoded, 2);
}

#[test]
fn an_accepted_but_unusable_packet_does_not_reopen_a_gap() {
    let frames = mlow_tone_frames(3);
    for oversized in [false, true] {
        let mut eng = allocated_engine();
        receive(&mut eng, 0, 1, 10, &frames[0]);
        let payload: &[u8] = if oversized { &[0; 4097] } else { &frames[1] };
        receive(&mut eng, 1, 1, 12, payload);
        eng.handle_input(500, Input::Timeout);
        receive(&mut eng, 501, 1, 11, &frames[1]);
        receive(&mut eng, 502, 1, 13, &frames[2]);
        assert_eq!(eng.media_stats().audio_frames_decoded, 9);
        assert_eq!(eng.media_stats().audio_reorder_dropped, 1);
    }
}
