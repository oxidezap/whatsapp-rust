//! WhatsApp VoIP media-plane crypto: SRTP (E2E 1:1 + HBH), SFrame, WAHKDF, SSRC.
//!
//! Pure, no-Tokio, wasm-safe. Every primitive is pinned byte-for-byte against captured
//! vectors (testdata/kats.json) because the recv path has no authentication: round-trip
//! tests pass even when both directions are wrong identically, so known-answer vectors are
//! the only real guard.

// RTC app-data envelope encoding moved to the neutral contract so the registry validates a
// reaction without the engine. Re-exported for the historical path.
pub use crate::voip_control::app_data;
#[cfg(feature = "voip-neteq")]
mod adaptive;
pub mod audio;
// The content corroborator is an internal decision, not API: exposing it would invite a consumer to
// make codec choices from payload bytes, which is the reflex this whole module exists to avoid. Not
// gated on the MLOW codec: the stream it rescues is one that NEGOTIATED MLOW, and an encoded call
// does that without needing the decoder -- it hands the bytes to the application. A build with only
// `voip` reaches the branch that consults it.
pub(crate) mod codec_probe;
pub mod demux;
pub mod driver;
pub mod e2e_srtp;
pub mod engine;
pub mod fec;
pub mod fec_receive;
pub mod group_audio;
pub mod group_media;
// The group-call membership/control state moved to the neutral contract so the registry names it
// without the engine. Re-exported for `crate::voip::group`.
pub use crate::voip_control::group;
pub mod h264;
pub mod hbh_srtp;
// The resident media session moved to the neutral contract (`crate::voip_control::resident_session`):
// it holds only the neutral command mailboxes, so the registry can store it without the engine.
// Re-exported for the historical `crate::voip::media_session` path.
pub use crate::voip_control::resident_session as media_session;
// The per-call counters and the audio-health watchdog now live in the neutral contract
// (`crate::voip_control::media_stats`): `CallMediaStats` is the seam's `MediaStats`, so the engine
// and a foreign backend count the same fields. Re-exported so the historical `crate::voip::*` paths
// and the watchdog's module path keep resolving.
pub use crate::voip_control::media_stats;
pub(crate) mod event_delivery;
#[cfg(feature = "voip-mlow")]
pub mod mlow;
pub mod opus_packet;
// The call registry moved to the neutral contract (`crate::voip_control::registry`): it stores
// `Arc<dyn VoipMediaSession>` and names no engine type. Re-exported for `crate::voip::registry`.
pub use crate::voip_control::registry;
// Relay `<relay>` parsing belongs to the control plane, not the engine: a call's signaling reads it
// to decide where media will go, and the registry needs `RelayData` without the engine. Moved to
// `crate::voip_control::relay_parse`; re-exported so the historical `crate::voip::relay_parse` path
// resolves.
pub use crate::voip_control::relay_parse;
pub mod rtcp;
pub mod rtp;
pub mod session;
pub mod sframe;
// SSRC derivation and participant-LID formatting moved to the neutral contract so the registry can
// compute a participant SSRC without the engine. Re-exported for `crate::voip::ssrc`.
pub use crate::voip_control::ssrc;
pub mod stun;
// Packet-capture facility: decorate a `RelayTransportFactory` with `TappedFactory` and every relay
// datagram in both directions reaches your `PacketTap`. Public so that seam exists at all -- it was
// `pub(crate)` with no consumer, which is why the last media incident was an investigation instead
// of a dump. Note that the runtime does not yet expose a factory injection point for a live call,
// so today this is reachable from a shell that builds its own transport, not from `CallHandle`.
pub mod tap;
// The relay-transport seam now lives in the neutral contract (`crate::voip_control::transport`),
// because a foreign backend supplies its own transport and must be able to name these traits with
// the engine off. Re-exported here so the historical `wacore::voip::*` paths keep resolving.
pub use crate::voip_control::transport;
pub mod warp;

// Curated facade: the headline entry points a consumer reaches for, hoisted to `voip::`.
// The sub-modules stay `pub` for fine-grained wire helpers (parsers, attr builders), but
// these are the ones worth surfacing by name.
pub use app_data::{AppDataError, CallReaction};
pub use audio::{
    AudioCodec, AudioConfig, AudioFormat, AudioIo, AudioRtpProfile, EncodedAudioFrame,
    ForeignAudioCodec, ForeignAudioCodecFactory, ForeignCodecError, OpusMlowPacketError,
    depacketize_opus_from_mlow, packetize_opus_for_mlow,
};
pub use demux::{
    GroupForwardingError, RelayPacket, RelayPacketKind, classify_relay_packet,
    unwrap_group_forwarding_packet,
};
pub use driver::{
    CallChannels, GroupControl, GroupRawEpoch, VideoControl, VideoControlReceiver,
    VideoControlSender, VideoInput, run_call, video_control_channel,
};
pub use engine::{
    CallConfig, CallEngine, CallEvent, CodecDecisionSource, CodecSwitchError, DirectPeer,
    EngineError, GroupControlKind, GroupEngineConfig, Input, KeyframeUrgency, Millis, NEVER,
    Output, SetupError, TxIdSource,
};
pub use group::{GroupCallState, GroupStateApply};
pub use group_audio::{
    GROUP_MIX_CHUNK_SAMPLES, GROUP_MIX_OUTPUT_SAMPLES, GROUP_MIX_PREFILL_SAMPLES,
    GROUP_MIX_QUEUE_CAPACITY, ParticipantAudioFramer, ParticipantAudioMixer,
};
pub use group_media::{
    GroupEpochApply, GroupMediaError, GroupMediaRegistry, GroupRosterApply, ParticipantMedia,
    ParticipantVideo,
};
pub use h264::{AnnexBAuSplitter, VideoFrame};
pub use media_stats::{AudioSilenceReason, CallMediaStats, MediaStatsCell};
#[cfg(feature = "voip-mlow")]
pub use mlow::{MlowDecoder, MlowEncoder};
pub use opus_packet::{OpusBandwidth, OpusMode, OpusPacketShape, opus_packet_shape};
pub use registry::{AppliedVideoTransition, CallRegistry, PeerVideoTransition, VideoUpgradeToken};
pub use session::{
    CallDirection, CallPhase, CallSession, MediaPipeline, MediaPipelineParams, VideoPipeline,
    VideoPipelineParams, VideoReassemblyStats,
};
pub use tap::{InMemoryTap, PacketDir, PacketTap, TappedFactory, TappedTransport};
pub use transport::{
    RelayDisconnectReason, RelayEndpointParams, RelayResult, RelayTransport, RelayTransportError,
    RelayTransportErrorKind, RelayTransportEvent, RelayTransportFactory, RelayTransportProvider,
};

// Internal crypto/framing primitives (`crypt_payload`, `derive_e2e_keys`, `SframeSession`)
// are intentionally NOT re-exported here: a consumer composing its own SRTP
// from these would silently produce a broken (or insecure) stack. They stay reachable only as
// `#[doc(hidden)]` in their source modules so the in-tree benchmark crate can drive them.

// The pure KDF and JID helpers moved to the neutral contract (`crate::voip_control::kdf`) so the
// registry can name them without the engine. Re-exported for the historical paths.
pub(crate) use crate::voip_control::kdf::{encode_varint, format_participant_id, hkdf_sha256};

#[cfg(test)]
pub(crate) mod testkat {
    use serde_json::Value;

    /// Parsed known-answer-test vectors captured from a reference VoIP crypto stack.
    pub fn kats() -> Value {
        serde_json::from_str(include_str!("testdata/kats.json")).expect("kats.json must parse")
    }

    /// Hex-decode a string field reached by `keys`, e.g. `hexd(&k, &["sframe", "peerKey32"])`.
    pub fn hexd(v: &Value, keys: &[&str]) -> Vec<u8> {
        let mut cur = v;
        for k in keys {
            cur = &cur[*k];
        }
        let s = cur
            .as_str()
            .unwrap_or_else(|| panic!("kats path {keys:?} is not a string"));
        hex::decode(s).expect("kat field must be valid hex")
    }
}

#[cfg(test)]
mod fuzz_tests {
    use crate::voip::{relay_parse, rtcp, rtp, stun};
    use std::panic::catch_unwind;
    use wacore_binary::builder::NodeBuilder;

    /// Every byte-level parser must reject garbage by returning (never panicking): truncations,
    /// all-0xFF, and length-field lies that an off-by-one bounds check would index past. Guards the
    /// whole bounds-check class touched by the relay token-id bound and the STUN/RTP/RTCP parsers.
    fn garbage_buffers() -> Vec<Vec<u8>> {
        let seed: Vec<u8> = vec![
            0x80, 0xc8, 0x00, 0x06, 0xde, 0xad, 0xbe, 0xef, 0x21, 0x12, 0xa4, 0x42, 0x01, 0x02,
            0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x00, 0x09, 0x00, 0x08, 0x00, 0x00, 0x04, 0x01,
        ];
        let mut bufs: Vec<Vec<u8>> = Vec::new();
        // Every prefix truncation of the seed (0..=len bytes).
        for i in 0..=seed.len() {
            bufs.push(seed[..i].to_vec());
        }
        // All-0xFF buffers of assorted lengths (max-out every length field).
        for len in [0usize, 1, 2, 3, 7, 8, 11, 12, 19, 20, 21, 64, 255] {
            bufs.push(vec![0xFF; len]);
        }
        // Length-field lies: a valid-looking STUN/RTP header whose declared body/attr length runs
        // past the real buffer end.
        bufs.push(vec![
            0x00, 0x01, 0xff, 0xff, 0x21, 0x12, 0xa4, 0x42, 1, 2, 3, 4, 5, 6, 7, 8,
        ]); // STUN msg_len lie
        bufs.push(vec![
            0x00, 0x01, 0x00, 0x10, 0x21, 0x12, 0xa4, 0x42, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12,
            0x40, 0x00, 0xff, 0xff, 0xaa, // attr len 0xffff but no body
        ]);
        bufs.push(vec![
            0x90, 0x78, 0x12, 0x34, 0, 0, 0, 0, 0, 0, 0, 0, 0xde, 0xbe, 0xff, 0xff,
        ]); // RTP ext_words lie
        bufs.push(vec![0x90, 0x78, 0x12, 0x34, 0, 0, 0, 0, 0, 0, 0, 0, 0x10]); // X=1, CSRC overrun
        bufs
    }

    #[test]
    fn parsers_dont_panic_on_garbage() {
        for buf in garbage_buffers() {
            let b = buf.clone();
            let res = catch_unwind(move || {
                // STUN
                let _ = stun::is_stun_packet(&b);
                let _ = stun::stun_message_type(&b);
                let _ = stun::stun_transaction_id(&b);
                let _ = stun::parse_stun_attributes(&b);
                let _ = stun::parse_stun_error_code(&b);
                let _ = stun::is_binding_request(&b);
                let _ = stun::is_allocate_or_binding_success(&b);
                let _ = stun::is_allocate_error(&b);
                let _ = stun::is_whatsapp_pong(&b, None);
                // RTP
                let _ = rtp::is_rtp_version2(&b);
                let _ = rtp::rtp_header_byte_length(&b);
                let _ = rtp::parse_rtp_header(&b);
                let _ = rtp::parse_whatsapp_media_frame_info(&b);
                let _ = rtp::parse_whatsapp_media_time_offset(&b);
                // RTCP
                let _ = rtcp::is_rtcp_packet(&b);
                let _ = rtcp::rtcp_payload_type(&b);
                let _ = rtcp::parse_rtcp_sender_ssrc(&b);
            });
            assert!(res.is_ok(), "parser panicked on garbage {:02x?}", buf);
        }
    }

    #[test]
    fn relay_parse_does_not_panic_on_garbage() {
        // Garbage `<relay>` nodes exercise parse_indexed_tokens (huge / non-numeric ids), the te2
        // address parse (wrong byte lengths), and non-UTF-8 key content; none may panic.
        let nodes = [
            // Out-of-range and non-numeric token ids + non-UTF-8 content.
            NodeBuilder::new("relay")
                .children([
                    NodeBuilder::new("token")
                        .attr("id", "999999999999999999")
                        .bytes(vec![0xff, 0xfe])
                        .build(),
                    NodeBuilder::new("token")
                        .attr("id", "not-a-number")
                        .bytes(vec![0x80, 0x81])
                        .build(),
                    NodeBuilder::new("auth_token")
                        .attr("id", "-1")
                        .bytes(vec![0xc0])
                        .build(),
                    NodeBuilder::new("key")
                        .bytes(vec![0xff, 0xff, 0xff])
                        .build(),
                    NodeBuilder::new("hbh_key").bytes(vec![0x00; 5]).build(),
                    NodeBuilder::new("warp_mi_tag_len")
                        .bytes(vec![0xff, 0x01])
                        .build(),
                    // te2 with a malformed (non 6/18) address length and garbage attrs.
                    NodeBuilder::new("te2")
                        .attr("relay_id", "abc")
                        .attr("protocol", "999")
                        .bytes(vec![0x01, 0x02, 0x03])
                        .build(),
                ])
                .build(),
            // Empty relay node.
            NodeBuilder::new("relay").build(),
        ];
        for node in &nodes {
            let nr = node.as_node_ref();
            let res = catch_unwind(|| {
                let _ = relay_parse::parse_relay_data(&nr);
                let _ = relay_parse::decode_hbh_key(&[0xff; 8]);
                let _ = relay_parse::decode_relay_key_content(&[0xff; 8]);
                let _ = relay_parse::decode_raw_e2e_content(&[0xff; 8]);
            });
            assert!(res.is_ok(), "relay parser panicked on garbage node");
        }
    }
}

#[cfg(test)]
mod tx_id_source_tests {
    use super::engine::TxIdSource;

    #[test]
    fn sequential_ids_keep_the_counter_format() {
        let mut source = TxIdSource::sequential();
        assert_eq!(source.next_tx_id(), [0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
        assert_eq!(source.next_tx_id(), [0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0]);
    }

    #[test]
    fn random_ids_come_from_the_host_function() {
        let mut source = TxIdSource::random(|| [7; 12]);
        assert_eq!(source.next_tx_id(), [7; 12]);
    }
}
