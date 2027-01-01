use super::*;

fn neteq_packet(
    eng: &mut CallEngine,
    now: Millis,
    ssrc: u32,
    seq: u16,
    ts: u32,
    pt: u8,
    data: &[u8],
) {
    let header = crate::voip::rtp::RtpHeader {
        marker: false,
        payload_type: pt,
        sequence_number: seq,
        timestamp: ts,
        ssrc,
        extension_word: None,
        video_extension: None,
    };
    eng.on_audio_rtp(now, header, data.to_vec(), data.len());
}

#[test]
fn neteq_multiframe_and_following_packet_do_not_overlap() {
    let frames = mlow_tone_frames(3);
    for red in [false, true] {
        let mut eng = allocated_engine();
        eng.enable_neteq();
        let mut envelope = if red { vec![0xc0, 1, 0, 0x90] } else { vec![] };
        envelope.extend_from_slice(&[0x82 | (frames[0][0] & 0x39), 2, frames[0].len() as u8]);
        envelope.extend_from_slice(&frames[0]);
        envelope.extend_from_slice(&frames[1]);
        // Timestamp belongs to the second frame. The first starts before wrap.
        let pt = if red { RTP_PAYLOAD_TYPE_MLOW_RED } else { 120 };
        neteq_packet(&mut eng, 0, 1, 1, 480, pt, &envelope);
        neteq_packet(&mut eng, 1, 1, 2, 1440, 120, &frames[2]);
        eng.handle_input(60, Input::Timeout);
        let stats = eng.media_stats();
        assert_eq!(stats.audio_frames_decoded, 9);
        assert!(
            stats.neteq_buffer_ms >= 155,
            "red={red}: {}",
            stats.neteq_buffer_ms
        );
        assert_eq!(stats.neteq_discarded_packets, 0);
    }
}

#[test]
fn neteq_delayed_packet_from_retired_source_cannot_restart_playout() {
    let frames = mlow_tone_frames(4);
    // Handover normally, during a device stall, or just after a stalled
    // speaker has already discarded the previous source's buffer.
    for (switch, render_first) in [(20, false), (210, false), (210, true)] {
        let mut eng = allocated_engine();
        eng.enable_neteq();
        neteq_packet(&mut eng, 0, 1, 0, 0, 120, &frames[0]);
        if render_first {
            eng.handle_input(200, Input::Timeout);
        }
        neteq_packet(&mut eng, switch, 2, 0, 0, 120, &frames[1]);
        neteq_packet(&mut eng, switch + 20, 1, 1, 960, 120, &frames[2]);
        neteq_packet(&mut eng, switch + 40, 2, 1, 960, 120, &frames[3]);
        assert_eq!(
            eng.media_stats().neteq_resets,
            1,
            "switch at {switch}, render_first={render_first}"
        );
        assert_eq!(eng.media_stats().audio_frames_decoded, 9);
        eng.handle_input(switch + 60, Input::Timeout);
        assert_eq!(eng.media_stats().neteq_pulls, 2);
        neteq_packet(&mut eng, switch + 800, 1, 2, 1920, 120, &frames[0]);
        assert_eq!(eng.media_stats().audio_frames_decoded, 12);
    }
}

#[test]
fn neteq_handover_follows_the_latest_packet_duration() {
    let frames = mlow_tone_frames(3);
    let mut long = vec![0x82 | (frames[0][0] & 0x39), 2, frames[0].len() as u8];
    long.extend_from_slice(&frames[0]);
    long.extend_from_slice(&frames[1]);
    let mut eng = allocated_engine();
    eng.enable_neteq();
    neteq_packet(&mut eng, 0, 1, 0, 0, 120, &frames[0]);
    neteq_packet(&mut eng, 20, 2, 0, 960, 120, &long);
    neteq_packet(&mut eng, 100, 1, 1, 960, 120, &frames[1]);
    assert_eq!(eng.media_stats().neteq_resets, 1);
    assert_eq!(eng.media_stats().audio_frames_decoded, 9);
    neteq_packet(&mut eng, 140, 2, 1, 1920, 120, &frames[2]);
    assert_eq!(eng.media_stats().neteq_resets, 1);
    assert_eq!(eng.media_stats().audio_frames_decoded, 12);
    eng.handle_input(140, Input::Timeout);
    neteq_packet(&mut eng, 205, 1, 2, 1920, 120, &frames[2]);
    assert_eq!(eng.media_stats().neteq_resets, 1);
    neteq_packet(&mut eng, 265, 1, 3, 2880, 120, &frames[2]);
    assert_eq!(eng.media_stats().neteq_resets, 2);
    assert_eq!(eng.media_stats().audio_frames_decoded, 15);
}

#[test]
fn neteq_resumes_an_advancing_source_across_sequence_wrap() {
    let frame = &mlow_tone_frames(1)[0];
    let mut eng = allocated_engine();
    eng.enable_neteq();
    for (i, (ssrc, seq)) in [(1, u16::MAX - 1), (2, 8), (1, 0), (2, 10), (1, 2)]
        .into_iter()
        .enumerate()
    {
        let now = i as Millis * 140;
        if i >= 2 {
            neteq_packet(
                &mut eng,
                now - 60,
                ssrc,
                seq.wrapping_sub(1),
                i as u32 * 960 - 960,
                120,
                frame,
            );
            assert_eq!(eng.media_stats().neteq_resets, i as u32 - 1);
        }
        neteq_packet(&mut eng, now, ssrc, seq, i as u32 * 960, 120, frame);
        eng.handle_input(now + 60, Input::Timeout);
        let stats = eng.media_stats();
        assert_eq!(stats.neteq_resets, i as u32);
        assert_eq!(stats.neteq_pulls, (i as u32 + 1) * 2);
        if i > 0 {
            neteq_packet(
                &mut eng,
                now + 65,
                3 - ssrc,
                if ssrc == 2 { u16::MAX - 1 } else { 8 },
                0,
                120,
                frame,
            );
            assert_eq!(
                eng.media_stats().neteq_discarded_packets,
                stats.neteq_discarded_packets + 1
            );
        }
    }
}

#[test]
fn neteq_rejected_sframe_cannot_switch_the_playout_source() {
    let mut cfg = config(true);
    cfg.enable_sframe = true;
    let mut peer = SframeSession::new(&cfg.call_key, PEER_LID, SELF_LID).unwrap();
    let mut eng = CallEngine::new(cfg, TxIdSource::sequential()).unwrap();
    eng.enable_neteq();
    let frames = mlow_tone_frames(2);
    for (i, frame) in frames.iter().enumerate() {
        let wrapped = peer.encrypt(frame);
        neteq_packet(
            &mut eng,
            i as Millis * 60,
            1,
            i as u16,
            i as u32 * 960,
            120,
            &wrapped,
        );
        let mut corrupt = wrapped;
        corrupt[0] ^= 1;
        neteq_packet(
            &mut eng,
            i as Millis * 60 + 1,
            2,
            i as u16,
            0,
            120,
            &corrupt,
        );
    }
    let stats = eng.media_stats();
    assert_eq!(stats.sframe_decrypt_failed, 2);
    assert_eq!(stats.neteq_resets, 0);
    assert_eq!(stats.audio_frames_decoded, 6);
    assert!(stats.neteq_buffer_ms >= 120);
}

#[test]
fn neteq_group_promotion_clears_only_live_gauges() {
    let mut eng = engine(true);
    eng.enable_neteq();
    let frame = &mlow_tone_frames(1)[0];
    neteq_packet(&mut eng, 0, 1, 0, 0, 120, frame);
    let pcm = eng.media.as_mut().unwrap().pcm.as_mut().unwrap();
    pcm.adaptive
        .as_mut()
        .unwrap()
        .render(60, &mut eng.media_stats);
    assert!(eng.media_stats().neteq_buffer_ms > 0);
    eng.apply_group_update(80, &group_update("audio")).unwrap();
    assert!(eng.is_group());
    let stats = eng.media_stats();
    assert_eq!(stats.neteq_pulls, 2);
    assert_eq!((stats.neteq_buffer_ms, stats.neteq_target_ms), (0, 0));
}

#[test]
fn neteq_negotiated_opus_before_media_uses_fifo() {
    let mut cfg = config(true);
    cfg.direction = CallDirection::Outgoing;
    let mut eng = CallEngine::new(cfg, TxIdSource::sequential())
        .unwrap()
        .with_foreign_audio_codec(Box::new(StubForeignCodec { samples: 960 }));
    eng.enable_neteq();
    eng.switch_audio_codec(AudioCodec::Opus, CodecDecisionSource::Negotiated)
        .unwrap();
    neteq_packet(&mut eng, 0, 1, 0, 0, 120, &[0x58, 0x11, 0x22]);
    assert_eq!(eng.jitter_len(), 960);
}

#[test]
fn neteq_direct_mlow_playout_on_a_controlled_timeline() {
    let frames = mlow_tone_frames(120);
    for scenario in ["clean", "loss", "burst", "reorder", "late_wake"] {
        for adaptive in [false, true] {
            let mut eng = allocated_engine();
            if adaptive {
                eng.enable_neteq();
            }
            let mut peer = direct_peer_audio(&config(true).call_key);
            let mut arrivals = Vec::new();
            for (i, frame) in frames.iter().enumerate() {
                let pkt = peer.protect_audio(frame);
                if scenario == "loss" && i % 12 == 6 {
                    continue;
                }
                let delay = match scenario {
                    "burst" if i >= 6 => 3 * (3 - i % 4),
                    "reorder" if i % 12 == 6 => 4,
                    _ => 0,
                };
                arrivals.push((i * 3 + delay, pkt));
            }
            arrivals.sort_by_key(|(tick, _)| *tick);
            let mut arrivals = arrivals.into_iter().peekable();
            let mut silent = 0;
            let mut count = 0;
            let mut max_ms = 0;
            for tick in 0..360 {
                let now = tick as Millis * PLAYOUT_MS;
                while arrivals.peek().is_some_and(|(due, _)| *due == tick) {
                    let (_, packet) = arrivals.next().unwrap();
                    eng.handle_input(now, Input::RelayPacket(&packet));
                    let _ = drain(&mut eng);
                }
                if tick == 0 || (scenario == "late_wake" && tick % 15 == 5) {
                    continue;
                }
                eng.handle_input(now, Input::Timeout);
                let (outputs, _) = drain(&mut eng);
                for o in outputs {
                    if let Output::Playout(samples) = o {
                        assert_eq!(samples.len(), PLAYOUT_DRAIN);
                        count += 1;
                        if tick >= 15 && samples.iter().all(|s| *s == 0) {
                            silent += 1;
                        }
                    }
                }
                max_ms = max_ms.max(if adaptive {
                    eng.media_stats().neteq_buffer_ms
                } else {
                    eng.jitter_len() as u32 / 16
                });
            }
            let s = eng.media_stats();
            eprintln!(
                "{scenario} adaptive={adaptive} silent_ms={} peak_ms={max_ms} trimmed={} pulls={} errors={} plc={} accel={} expand={} discarded={} target={} decoded={}",
                silent * 20,
                s.playout_trimmed_samples,
                s.neteq_pulls,
                s.neteq_errors,
                s.neteq_concealed_samples,
                s.neteq_accelerated_samples,
                s.neteq_expanded_samples,
                s.neteq_discarded_packets,
                s.neteq_target_ms,
                s.audio_frames_decoded
            );
            assert_eq!(count, if scenario == "late_wake" { 335 } else { 359 });
            assert_eq!(s.neteq_errors, 0);
            if adaptive {
                assert!(s.neteq_pulls > 600);
                assert_eq!(eng.jitter_len(), 0);
                assert_eq!(s.playout_trimmed_samples, 0);
                assert!(max_ms <= 400);
                if scenario == "loss" {
                    assert!(s.neteq_concealed_samples > 0);
                    assert_eq!(silent, 0);
                }
                if scenario == "burst" {
                    assert!(s.neteq_target_ms > 60);
                    assert_eq!(silent, 0);
                }
                if scenario == "late_wake" {
                    assert!(s.neteq_accelerated_samples > 0);
                }
                if scenario == "clean" {
                    assert_eq!(silent, 0);
                }
            }
        }
    }
}

#[test]
fn neteq_silent_sid_then_opus_on_the_same_timeline() {
    let mut eng =
        allocated_engine().with_foreign_audio_codec(Box::new(StubForeignCodec { samples: 960 }));
    eng.enable_neteq();
    let mut peer = peer_pipeline();
    let mut heard = false;
    for tick in 0..60 {
        let now = tick * PLAYOUT_MS;
        if tick == 30 {
            eng.switch_audio_codec(AudioCodec::Opus, CodecDecisionSource::Negotiated)
                .unwrap();
        }
        if tick % 3 == 0 {
            let packet = if tick < 30 {
                peer.protect_audio(&[0x90, 0xaa, 0xbb, 0xcc])
            } else {
                peer.protect_audio(&[0x58, 0x11, 0x22])
            };
            eng.handle_input(now, Input::RelayPacket(&packet));
            let _ = drain(&mut eng);
        }
        if tick > 0 {
            eng.handle_input(now, Input::Timeout);
            let (outputs, _) = drain(&mut eng);
            for o in outputs {
                if let Output::Playout(samples) = o {
                    if tick < 30 {
                        assert!(samples.iter().all(|&s| s == 0));
                    } else {
                        heard |= samples.contains(&1234);
                    }
                }
            }
        }
    }
    let stats = eng.media_stats();
    assert!(stats.mlow_inactive_or_sid > 0);
    assert!(stats.foreign_frames_decoded > 0 && heard);
    assert_eq!(eng.jitter_len(), 0);
    assert_eq!(stats.neteq_errors, 0);
    assert!(stats.neteq_pulls > 100);
}

#[test]
fn neteq_full_buffer_rejects_late_speech_before_decode() {
    let frames = mlow_tone_frames(8);
    let mut eng = allocated_engine();
    eng.enable_neteq();
    let mut control = mlow::MlowDecoder::new();
    for (i, frame) in frames[..6].iter().enumerate() {
        neteq_packet(
            &mut eng,
            0,
            1,
            i as u16 + 1,
            (i as u32 + 1) * 960,
            120,
            frame,
        );
        control.decode(frame);
    }
    neteq_packet(&mut eng, 1, 1, 0, 0, 120, &frames[6]);
    assert_eq!(eng.media_stats().neteq_discarded_packets, 1);
    let pcm = eng.media.as_mut().unwrap().pcm.as_mut().unwrap();
    assert!(pcm.decoder.decode(&frames[7]) == control.decode(&frames[7]));
    assert_eq!(eng.media_stats().audio_frames_decoded, 18);
}

#[test]
fn neteq_unused_foreign_audio_preserves_the_mlow_predictor() {
    let frames = mlow_tone_frames(2);
    for samples in [None, Some(0), Some(1921)] {
        let mut eng = allocated_engine();
        if let Some(samples) = samples {
            eng = eng.with_foreign_audio_codec(Box::new(StubForeignCodec { samples }));
        }
        eng.enable_neteq();
        let mut control = mlow::MlowDecoder::new();
        control.decode(&frames[0]);
        neteq_packet(&mut eng, 0, 1, 0, 0, 120, &frames[0]);
        for data in [&[0xc1][..], &[0xcc, 1, 2], &[0x82, 2, 2, 0x50]] {
            neteq_packet(&mut eng, 1, 2, 0, 0, 120, data);
        }
        let pcm = eng.media.as_mut().unwrap().pcm.as_mut().unwrap();
        assert!(pcm.last_packet_decoded);
        assert!(pcm.decoder.decode(&frames[1]) == control.decode(&frames[1]));
        assert_eq!(eng.media_stats().neteq_resets, 0);
    }
}

#[test]
fn neteq_short_celt_escape_occupies_exactly_forty_ticks() {
    for red in [false, true] {
        let mut decoder = mlow::MlowDecoder::new();
        decoder.set_redundancy(i32::from(red));
        let mut data = if red { vec![0] } else { vec![] };
        data.extend([0x82, 2, 2, 0xc0, 7, 0x90]);
        let packet = decoder.prepare(&data);
        assert_eq!(packet.backshift, 40);
        let pcm = decoder.decode_prepared(packet);
        assert_eq!(pcm.len(), 1000);

        let mut packed = if red { vec![0] } else { vec![] };
        packed.extend([0x82, 2, 4, 0xc1, 2, 7, 8, 0x90]);
        let packet = decoder.prepare(&packed);
        assert_eq!(packet.backshift, 80);
        assert_eq!(decoder.decode_prepared(packet).len(), 1040);
        for count in [0, 49] {
            packed[usize::from(red) + 4] = count;
            let packet = decoder.prepare(&packed);
            assert_eq!(packet.backshift, 40);
            assert_eq!(decoder.decode_prepared(packet).len(), 1000);
            let report = decoder.take_frame_report();
            assert_eq!((report.concealed, report.inactive_or_sid), (1, 1));
            let mut single = if red { vec![0] } else { vec![] };
            single.extend([0xc1, count]);
            assert!(decoder.prepare(&single).malformed());
        }
    }
}

#[test]
fn neteq_one_delayed_packet_cannot_take_back_playout() {
    let frame = &mlow_tone_frames(1)[0];
    for marker in [false, true] {
        let mut eng = allocated_engine();
        eng.enable_neteq();
        neteq_packet(&mut eng, 0, 1, 0, 0, 120, frame);
        neteq_packet(&mut eng, 20, 2, 0, 0, 120, frame);
        let late = crate::voip::rtp::RtpHeader {
            marker,
            payload_type: 120,
            sequence_number: 1,
            timestamp: 960,
            ssrc: 1,
            extension_word: None,
            video_extension: None,
        };
        eng.on_audio_rtp(100, late, frame.clone(), frame.len());
        neteq_packet(&mut eng, 101, 2, 1, 960, 120, frame);
        assert_eq!(eng.media_stats().neteq_resets, 1);
        assert_eq!(eng.media_stats().audio_frames_decoded, 9);
    }
}

#[test]
fn neteq_new_source_can_confirm_native_celt_after_mlow() {
    let mut eng =
        allocated_engine().with_foreign_audio_codec(Box::new(StubForeignCodec { samples: 960 }));
    eng.enable_neteq();
    neteq_packet(&mut eng, 0, 1, 0, 0, 120, &mlow_tone_frames(1)[0]);
    let celt = [0x9b, 3, 0xfe, 1, 2, 3, 4, 5];
    assert_eq!(
        crate::voip::opus_packet_shape(&celt)
            .unwrap()
            .total_samples(16_000),
        Some(960)
    );
    for seq in 0..4u16 {
        assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Mlow));
        neteq_packet(
            &mut eng,
            10 + u64::from(seq) * 60,
            2,
            seq,
            u32::from(seq) * 960,
            120,
            &celt,
        );
        assert_eq!(eng.media_stats().neteq_resets, 0);
    }
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
    for seq in 4..7u16 {
        neteq_packet(
            &mut eng,
            10 + u64::from(seq) * 60,
            2,
            seq,
            u32::from(seq) * 960,
            120,
            &celt,
        );
    }
    assert_eq!(eng.media_stats().foreign_frames_decoded, 3);
    assert_eq!(eng.media_stats().codec_switches, 1);
    assert_eq!(eng.media_stats().neteq_resets, 1);
}

#[test]
fn neteq_keepalive_cannot_prime_a_retired_source() {
    let frame = &mlow_tone_frames(1)[0];
    let mut eng = allocated_engine();
    eng.enable_neteq();
    neteq_packet(&mut eng, 0, 1, 0, 0, 120, frame);
    neteq_packet(&mut eng, 20, 2, 0, 0, 120, frame);
    for round in 0..2u16 {
        let start = 20 + u64::from(round) * 100;
        neteq_packet(&mut eng, start + 10, 1, round * 2 + 1, 0, 120, &[]);
        neteq_packet(&mut eng, start + 80, 1, round * 2 + 2, 960, 120, frame);
        assert_eq!(eng.media_stats().neteq_resets, 1);
        neteq_packet(
            &mut eng,
            start + 100,
            2,
            round + 1,
            u32::from(round + 1) * 960,
            120,
            frame,
        );
        eng.handle_input(start + 100, Input::Timeout);
    }
    assert_eq!(eng.media_stats().audio_frames_decoded, 12);
}

#[test]
fn neteq_failed_sframe_cannot_prime_a_retired_source() {
    let mut cfg = config(true);
    cfg.enable_sframe = true;
    let mut peer = SframeSession::new(&cfg.call_key, PEER_LID, SELF_LID).unwrap();
    let mut eng = CallEngine::new(cfg, TxIdSource::sequential()).unwrap();
    eng.enable_neteq();
    let frame = &mlow_tone_frames(1)[0];
    neteq_packet(&mut eng, 0, 1, 0, 0, 120, &peer.encrypt(frame));
    neteq_packet(&mut eng, 20, 2, 0, 0, 120, &peer.encrypt(frame));
    let mut corrupt = peer.encrypt(frame);
    corrupt[0] ^= 1;
    neteq_packet(&mut eng, 50, 1, 1, 960, 120, &corrupt);
    neteq_packet(&mut eng, 100, 1, 2, 1920, 120, &peer.encrypt(frame));
    assert_eq!(eng.media_stats().neteq_resets, 1);
    assert_eq!(eng.media_stats().sframe_decrypt_failed, 1);
    assert_eq!(eng.media_stats().audio_frames_decoded, 6);
}

#[test]
fn neteq_invalid_foreign_output_cannot_swallow_a_confirmed_switch() {
    let mut eng =
        allocated_engine().with_foreign_audio_codec(Box::new(StubForeignCodec { samples: 0 }));
    eng.enable_neteq();
    let celt = [0xdb, 3, 1, 2, 3];
    for seq in 0..4u16 {
        assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Mlow));
        neteq_packet(
            &mut eng,
            u64::from(seq) * 60,
            1,
            seq,
            u32::from(seq) * 960,
            120,
            &celt,
        );
    }
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
    assert_eq!(eng.media_stats().foreign_frames_decoded, 0);
    assert_eq!(eng.media_stats().neteq_errors, 4);
}

#[test]
fn neteq_invalid_envelope_cannot_prime_a_retired_source() {
    let frame = &mlow_tone_frames(1)[0];
    let mut eng = allocated_engine();
    eng.enable_neteq();
    neteq_packet(&mut eng, 0, 1, 0, 0, 120, frame);
    neteq_packet(&mut eng, 20, 2, 0, 0, 120, frame);
    neteq_packet(&mut eng, 30, 1, 1, 960, 120, &[0x82, 2, 20]);
    neteq_packet(&mut eng, 100, 1, 2, 1920, 120, frame);
    assert_eq!(eng.media_stats().neteq_resets, 1);
    assert_eq!(eng.media_stats().audio_frames_decoded, 6);
}

#[test]
fn neteq_rapid_handovers_keep_each_retired_source_separate() {
    let frame = &mlow_tone_frames(1)[0];
    let mut eng = allocated_engine();
    eng.enable_neteq();
    for ssrc in 1..=3 {
        neteq_packet(&mut eng, u64::from(ssrc - 1) * 20, ssrc, 0, 0, 120, frame);
    }
    neteq_packet(&mut eng, 60, 1, 1, 960, 120, frame);
    neteq_packet(&mut eng, 100, 3, 1, 960, 120, frame);
    assert_eq!(eng.media_stats().neteq_resets, 2);
    assert_eq!(eng.media_stats().audio_frames_decoded, 12);
    neteq_packet(&mut eng, 165, 1, 2, 1920, 120, frame);
    neteq_packet(&mut eng, 175, 2, 3, 2880, 120, frame);
    assert_eq!(eng.media_stats().neteq_resets, 2);
    neteq_packet(&mut eng, 195, 2, 4, 3840, 120, frame);
    assert_eq!(eng.media_stats().neteq_resets, 3);
    neteq_packet(&mut eng, 210, 1, 3, 2880, 120, frame);
    assert_eq!(eng.media_stats().neteq_resets, 3);
    neteq_packet(&mut eng, 621, 1, 4, 3840, 120, frame);
    assert_eq!(eng.media_stats().neteq_resets, 4);
}

#[test]
fn neteq_stall_cannot_restart_with_pre_flush_speech() {
    let frame = &mlow_tone_frames(1)[0];
    for render_first in [true, false] {
        let mut eng = allocated_engine();
        eng.enable_neteq();
        for (i, seq) in [u16::MAX - 1, 0].into_iter().enumerate() {
            neteq_packet(
                &mut eng,
                i as u64 * 60,
                1,
                seq,
                (i as u32) * 1920,
                120,
                frame,
            );
        }
        eng.handle_input(60, Input::Timeout);
        if render_first {
            eng.handle_input(260, Input::Timeout);
        }
        let discarded = eng.media_stats().neteq_discarded_packets;
        neteq_packet(&mut eng, 270, 1, u16::MAX, 960, 120, frame);
        assert_eq!(eng.media_stats().audio_frames_decoded, 6);
        assert_eq!(eng.media_stats().neteq_discarded_packets, discarded + 1);
        neteq_packet(&mut eng, 280, 1, 1, 2880, 120, frame);
        assert_eq!(eng.media_stats().neteq_resets, 1);
        assert_eq!(eng.media_stats().audio_frames_decoded, 9);
        neteq_packet(&mut eng, 300, 1, u16::MAX - 2, u32::MAX - 959, 120, frame);
        assert_eq!(eng.media_stats().audio_frames_decoded, 9);
        neteq_packet(&mut eng, 1000, 1, 0, 0, 120, frame);
        assert_eq!(eng.media_stats().audio_frames_decoded, 12);
    }
}

#[test]
fn neteq_other_source_padding_is_still_a_keepalive() {
    let mut eng = allocated_engine();
    eng.enable_neteq();
    neteq_packet(&mut eng, 0, 1, 0, 0, 120, &mlow_tone_frames(1)[0]);
    for i in 1..100u16 {
        let now = u64::from(i) * 60;
        eng.health.on_rtp(now);
        neteq_packet(&mut eng, now, 2, i, u32::from(i) * 960, 120, &[]);
        eng.handle_input(now, Input::Timeout);
        assert!(
            !drain(&mut eng)
                .0
                .iter()
                .any(|o| matches!(o, Output::Event(CallEvent::AudioSilent { .. })))
        );
    }
    assert_eq!(eng.media.as_ref().unwrap().audio_reception.ssrc(), Some(1));
}

#[test]
fn neteq_rejected_handover_preserves_reception_history() {
    let mut eng = allocated_engine();
    eng.enable_neteq();
    let frame = &mlow_tone_frames(1)[0];
    neteq_packet(&mut eng, 0, 1, 0, 0, 120, frame);
    neteq_packet(&mut eng, 10, 2, 0, 0, 120, &[0x82, 2, 20]);
    neteq_packet(&mut eng, 60, 1, 1, 960, 120, frame);
    let reception = &mut eng.media.as_mut().unwrap().audio_reception;
    assert_eq!(reception.frame_span(), Some(960));
    assert_eq!(
        reception.report(61).unwrap().bytes_received as usize,
        2 * frame.len()
    );
}

#[test]
fn neteq_retired_stream_cannot_confirm_below_its_highest_sequence() {
    let frame = &mlow_tone_frames(1)[0];
    for base in [10u16, u16::MAX - 2] {
        let mut eng = allocated_engine();
        eng.enable_neteq();
        neteq_packet(&mut eng, 0, 1, base, 0, 120, frame);
        neteq_packet(&mut eng, 20, 2, 0, 0, 120, frame);
        for (now, step) in [(30, 3u16), (50, 1), (90, 2)] {
            neteq_packet(
                &mut eng,
                now,
                1,
                base.wrapping_add(step),
                u32::from(step) * 960,
                120,
                frame,
            );
        }
        assert_eq!(eng.media_stats().neteq_resets, 1);
        assert_eq!(eng.media_stats().audio_frames_decoded, 6);
        neteq_packet(&mut eng, 100, 1, base.wrapping_add(4), 3840, 120, frame);
        assert_eq!(eng.media_stats().neteq_resets, 2);
        assert_eq!(eng.media_stats().audio_frames_decoded, 9);
    }
}

#[test]
fn neteq_failed_takeover_does_not_commit_a_retired_sequence() {
    let frame = &mlow_tone_frames(1)[0];
    for samples in [None, Some(0), Some(1921)] {
        for base in [10u16, u16::MAX - 1] {
            let mut eng = allocated_engine();
            if let Some(samples) = samples {
                eng = eng.with_foreign_audio_codec(Box::new(StubForeignCodec { samples }));
            }
            eng.enable_neteq();
            neteq_packet(&mut eng, 0, 1, base, 0, 120, frame);
            neteq_packet(&mut eng, 20, 2, 0, 0, 120, frame);
            neteq_packet(&mut eng, 30, 1, base.wrapping_add(1), 960, 120, frame);
            for step in [4, 5] {
                neteq_packet(
                    &mut eng,
                    80 + u64::from(step),
                    1,
                    base.wrapping_add(step),
                    u32::from(step) * 960,
                    120,
                    &[0xcc, 1, 2],
                );
            }
            assert_eq!(eng.media_stats().neteq_resets, 1);
            assert_eq!(eng.media_stats().audio_frames_decoded, 6);
            if samples.is_none() {
                assert_eq!(eng.media_stats().audio_frames_without_decoder, 2);
            } else {
                assert_eq!(eng.media_stats().neteq_errors, 2);
            }
            for step in [2, 3] {
                neteq_packet(
                    &mut eng,
                    100 + u64::from(step),
                    1,
                    base.wrapping_add(step),
                    u32::from(step) * 960,
                    120,
                    frame,
                );
            }
            assert_eq!(eng.media_stats().neteq_resets, 2);
            assert_eq!(eng.media_stats().audio_frames_decoded, 12);
        }
    }
}

#[test]
fn neteq_progress_from_active_source_ends_the_failed_takeover_retry() {
    let frame = &mlow_tone_frames(1)[0];
    for base in [10u16, u16::MAX - 1] {
        let mut eng = allocated_engine();
        eng.enable_neteq();
        neteq_packet(&mut eng, 0, 1, base, 0, 120, frame);
        neteq_packet(&mut eng, 20, 2, 0, 0, 120, frame);
        neteq_packet(&mut eng, 30, 1, base.wrapping_add(1), 960, 120, frame);
        neteq_packet(
            &mut eng,
            85,
            1,
            base.wrapping_add(4),
            3840,
            120,
            &[0xcc, 1, 2],
        );
        assert_eq!(eng.media_stats().audio_frames_without_decoder, 1);
        neteq_packet(&mut eng, 90, 2, 1, 960, 120, frame);
        for (now, step) in [(100, 2u16), (155, 3), (160, 5)] {
            neteq_packet(
                &mut eng,
                now,
                1,
                base.wrapping_add(step),
                u32::from(step) * 960,
                120,
                frame,
            );
            assert_eq!(eng.media_stats().neteq_resets, 1);
            assert_eq!(eng.media_stats().audio_frames_decoded, 9);
        }
        neteq_packet(&mut eng, 170, 1, base.wrapping_add(6), 5760, 120, frame);
        assert_eq!(eng.media_stats().neteq_resets, 2);
        assert_eq!(eng.media_stats().audio_frames_decoded, 12);
    }
}
