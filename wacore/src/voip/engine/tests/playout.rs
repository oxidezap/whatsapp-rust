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
        eng.on_audio_rtp(0, h, bytes.to_vec(), bytes.len());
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
