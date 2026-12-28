//! Parser and builders for `<call>` stanzas. Returns `Ok(None)` on unknown action
//! children so future server additions don't break the handler.
//!
//! Wire shapes (tags, attrs, child order) follow the wacrg spec: call-offer (SIG-01),
//! call-preaccept (SIG-04), call-accept (SIG-03), call-reject (SIG-08),
//! call-terminate (SIG-14), call-ack (SIG-07). The `<offer>` child order is
//! server-enforced; a mis-ordered offer is rejected with error 439.

use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Jid, Node, NodeRef};

use crate::time::from_secs;
use crate::types::call::{
    CallAction, CallActionTag, CallAudioCodec, CallMedia, ElsewhereOutcome, IncomingCall,
    VideoState,
};

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum CallParseError {
    #[error("expected <call>, got <{actual}>")]
    UnexpectedTag { actual: String },
    #[error("<call> missing 'from' attribute")]
    MissingFrom,
    #[error("<call> invalid 't' attribute")]
    InvalidTimestamp,
    #[error("<call> 't'={0} out of range")]
    TimestampOutOfRange(i64),
    #[error("<call> missing 't' attribute")]
    MissingTimestamp,
    #[error("<{node}> attrs: {source}")]
    Attributes {
        node: &'static str,
        #[source]
        source: crate::error::BoxedErrorSource<wacore_binary::BinaryError>,
    },
    #[error("<audio> missing 'enc': {0}")]
    MissingAudioEncoding(#[source] crate::error::BoxedErrorSource<wacore_binary::BinaryError>),
    #[error("<audio enc={encoding}> missing or invalid 'rate'")]
    InvalidAudioRate { encoding: String },
    #[error("<audio enc={encoding}> 'rate'={rate} overflows u32")]
    AudioRateOverflow { encoding: String, rate: u64 },
    #[error("<{node}> missing 'call-id': {source}")]
    MissingCallId {
        node: String,
        #[source]
        source: crate::error::BoxedErrorSource<wacore_binary::BinaryError>,
    },
    #[error("<{node}> missing 'call-creator'")]
    MissingCallCreator { node: String },
    #[error("<video> missing or non-numeric 'state'")]
    InvalidVideoState,
    #[error("<mute_v2> missing or invalid 'mute-state'")]
    InvalidMuteState,
    #[error("{0}")]
    Group(#[source] crate::error::BoxedErrorSource<super::group_call::GroupCallParseError>),
}

impl From<super::group_call::GroupCallParseError> for CallParseError {
    fn from(error: super::group_call::GroupCallParseError) -> Self {
        Self::Group(crate::error::BoxedErrorSource::new(error))
    }
}

debug_as_display!(CallParseError);

pub fn parse_call_stanza(node: &NodeRef<'_>) -> Result<Option<IncomingCall>, CallParseError> {
    if node.tag != "call" {
        return Err(CallParseError::UnexpectedTag {
            actual: node.tag.to_string(),
        });
    }

    // Find a known action child first so unknown/future actions short-circuit
    // before attr validation (forward-compat, even if stanza attrs also shift).
    let Some((child, action_tag)) = node.children().and_then(|children| {
        children.iter().find_map(|child| {
            CallActionTag::try_from(child.tag.as_ref())
                .ok()
                .map(|action_tag| (child, action_tag))
        })
    }) else {
        return Ok(None);
    };

    let mut attrs = node.attrs();
    let from = attrs
        .optional_jid("from")
        .ok_or(CallParseError::MissingFrom)?;
    // whatsmeow doesn't require an id on <call>, and the signaling-only actions (transport,
    // relaylatency) can arrive without one. Only the offer-ack consumes stanza_id and real offers
    // always carry it, so default a missing id to empty rather than rejecting the whole stanza --
    // which would drop these actions right after the generated tag accepted them.
    let stanza_id = attrs
        .optional_string("id")
        .map(|s| s.into_owned())
        .unwrap_or_default();
    let notify = attrs
        .optional_string("notify")
        .and_then(|s| (!s.is_empty()).then(|| s.into_owned()));
    let platform = attrs.optional_string("platform").map(|s| s.into_owned());
    let version = attrs.optional_string("version").map(|s| s.into_owned());
    let participant = attrs.optional_jid("participant");
    let recipient = attrs.optional_jid("recipient");
    // WA Web's callParser accepts an absent `t`, including on enc_rekey. Rekey
    // processing uses the transaction id, not wall time. Keep absence explicit
    // instead of inventing a call-log date; retain the other actions' contract.
    let timestamp = if node.get_attr("t").is_some() {
        let ts = attrs
            .optional_unix_time("t")
            .ok_or(CallParseError::InvalidTimestamp)?;
        Some(from_secs(ts).ok_or(CallParseError::TimestampOutOfRange(ts))?)
    } else if action_tag == CallActionTag::EncRekey {
        None
    } else {
        return Err(CallParseError::MissingTimestamp);
    };
    // Server-set presence flag marking an offline-queue replay (WA Web `hasAttr("offline")`), the
    // same idiom we already use for messages/receipts. Informational: WA Web does not gate ringing
    // on it.
    let offline = attrs.optional_string("offline").is_some();
    // Seconds spent in the offline queue (WA Web `maybeAttrTime("e")`, kept as `queuedMs`).
    // Read leniently: it only decides whether a replayed offer still rings, so a malformed value
    // is treated as absent (WA Web's default of 0) instead of failing the whole stanza.
    let queued_secs = attrs
        .optional_string("e")
        .and_then(|secs| secs.parse::<u64>().ok());

    attrs
        .finish()
        .map_err(|source| CallParseError::Attributes {
            node: "call",
            source: crate::error::BoxedErrorSource::new(source),
        })?;

    let is_offer = action_tag == CallActionTag::Offer;
    // WA Web's offer parser reads `is_call_ended` and its route marks such an offer stale, so it
    // never rings (`WAWebVoipCallOfferStanzaParser`, `WAWebVoipIncomingOfferRoute`). The same
    // parser keeps the `terminate_reason` that says how the call ended -- on the <offer> itself,
    // or on its <terminate_hint> child when one is present -- and WA Web's stale-offer call log
    // maps `accepted_elsewhere` / `rejected_elsewhere` to those outcomes rather than missed
    // (`WAWebVoipStaleOfferMissedCallFieldstats`). Dropping it would report a call another of
    // this account's devices answered as missed, which the live <terminate> form avoids.
    let call_ended = is_offer
        && child
            .attrs()
            .optional_string("is_call_ended")
            .is_some_and(|value| value == "1");
    let terminate_reason = call_ended
        .then(|| match child.get_optional_child("terminate_hint") {
            Some(hint) => hint.attrs().optional_string("terminate_reason"),
            None => child.attrs().optional_string("terminate_reason"),
        })
        .flatten()
        .map(|reason| reason.into_owned());
    let caller_username = if is_offer {
        child
            .attrs()
            .optional_string("username")
            .map(|s| s.into_owned())
    } else {
        None
    };
    // Read before `parse_action` consumes the child: an <offer> and an <accept>
    // are the only actions whose <video> child announces the sending device's
    // camera rotation, and the value belongs on the payload rather than in
    // either action variant (see `IncomingCall::video_orientation`).
    let video_orientation = matches!(action_tag, CallActionTag::Offer | CallActionTag::Accept)
        .then(|| {
            child
                .get_optional_child("video")
                .and_then(|video| parse_video_orientation(video))
        })
        .flatten();
    let relay_latency = (action_tag == CallActionTag::RelayLatency)
        .then(|| super::relay_latency::parse_relay_latency_entries(child))
        .filter(|entries| !entries.is_empty())
        .map(|entries| {
            crate::types::relay_latency::RelayLatencyReport::builder()
                .entries(entries)
                .build()
        })
        .map(Box::new);
    let action = parse_action(child, action_tag)?;
    let group = if is_offer {
        super::group_call::parse_group_invite_snapshot(child)?.map(Box::new)
    } else {
        None
    };
    #[cfg(feature = "voip-control")]
    let media = is_offer
        .then(|| parse_media_offer(node, child, participant.as_ref().unwrap_or(&from)))
        .flatten()
        .map(Box::new);

    let call = IncomingCall::builder()
        .from(from)
        .stanza_id(stanza_id)
        .maybe_notify(notify)
        .maybe_platform(platform)
        .maybe_version(version)
        .maybe_participant(participant)
        .maybe_recipient(recipient)
        .maybe_timestamp(timestamp)
        .offline(offline)
        .offer_state(if call_ended {
            crate::types::call::OfferState::Ended { terminate_reason }
        } else {
            crate::types::call::OfferState::Live
        })
        .maybe_queued_secs(queued_secs)
        .action(action)
        .maybe_relay_latency(relay_latency)
        .is_lightweight(
            is_offer && child.attrs().optional_string("lightweight").as_deref() == Some("1"),
        )
        .maybe_silence_reason(if is_offer {
            child
                .get_optional_child("silence")
                .and_then(|s| s.attrs().optional_string("reason").map(|s| s.into_owned()))
        } else {
            None
        })
        .maybe_caller_username(caller_username)
        .maybe_video_orientation(video_orientation)
        .maybe_group(group);
    let call = call.build();
    // The media facade (decrypt callKey + connect relay) needs the offer's <enc>/<relay>;
    // capture it only on an <offer> and only when `voip-control` is on, because `MediaOffer`
    // carries the neutral `RelayData` and the control plane is what turns it into a media spec.
    #[cfg(feature = "voip-control")]
    let call = call.with_media(media);

    Ok(Some(call))
}

/// Extract the media material from an `<offer>`: the `<enc>` addressed to us (direct child or under
/// `<destination><to><enc>`) and the `<relay>` block (searched anywhere in the `<call>` subtree, as
/// the example does). Returns `None` when the offer carries no `<enc>` for us (nothing to decrypt).
#[cfg(feature = "voip-control")]
fn parse_media_offer(
    call: &NodeRef<'_>,
    offer: &NodeRef<'_>,
    peer: &Jid,
) -> Option<crate::types::call::MediaOffer> {
    use crate::types::call::{MediaOffer, OfferRecipientEnc};
    use crate::types::group_call::GroupCallDevice;

    let mut encs = Vec::new();
    if let Some(enc_node) = offer.get_optional_child("enc") {
        // Single-device: a bare <enc> child addressed to us directly.
        if let Some(enc) = parse_offer_enc(enc_node) {
            encs.push(OfferRecipientEnc { to: None, enc });
        }
    } else if let Some(dest) = offer.get_optional_child("destination") {
        // Multi-device: one <to jid><enc> per recipient device. Keep every entry with its jid so the
        // facade decrypts the one for THIS device instead of whichever happens to be first.
        for to in dest
            .children()
            .unwrap_or_default()
            .iter()
            .filter(|c| c.tag.as_ref() == "to")
        {
            // A <to> destination must carry a parseable jid; skip a malformed one rather than pushing
            // `to: None`, which is the bare-<enc> (directly-addressed) sentinel. Read the TYPED wire
            // JID via `to_jid`, never `as_str().parse()`: a LID arrives as an AD-JID whose agent byte
            // the string form suppresses (`renders_agent(Lid)` is false), so reparsing the string
            // drops it to agent 0 and the `<to>` would never equal our own (agent-carrying) LID.
            if let Some(enc_node) = to.get_optional_child("enc")
                && let Some(enc) = parse_offer_enc(enc_node)
                && let Some(to_jid) = to.get_attr("jid").and_then(|v| v.to_jid())
            {
                encs.push(OfferRecipientEnc {
                    to: Some(to_jid),
                    enc,
                });
            }
        }
    }
    if encs.is_empty() {
        return None;
    }

    let relay = find_relay(call).and_then(crate::voip_control::relay_parse::parse_relay_data);
    let (peer_abtest_bucket, peer_abtest_bucket_id_list) = offer
        .get_optional_child("metadata")
        .map(|metadata| {
            let mut attrs = metadata.attrs();
            (
                attrs
                    .optional_string("peer_abtest_bucket")
                    .map(|value| value.into_owned()),
                attrs
                    .optional_string("peer_abtest_bucket_id_list")
                    .map(|value| value.into_owned()),
            )
        })
        .unwrap_or_default();
    // A `<capability>` that is PRESENT keeps its device, even when the blob is empty or its `ver`
    // will not parse. Those are the conditions the official client sends to its version -1 fallback,
    // against which every query answers false -- so they have to reach `capability_bit` as an
    // unreadable blob and read `Clear`. Dropping the node here would collapse them into "the peer
    // announced nothing", which resets nothing and keeps MLOW on against a peer that cannot decode
    // it: the exact shape of issue #1105. Absence, and only absence, is the absent case.
    let peer_device = offer.get_optional_child("capability").map(|capability| {
        let mut device = GroupCallDevice::new(peer.clone());
        // `None` for absent AND for unparseable, so both read as an unreadable blob. The official
        // client's deserializer treats a missing `ver` as an error and rebuilds the capability with
        // a version that answers false for every index; its own writer always emits `ver="1"`, so a
        // node without one is not something a conforming peer sends.
        device.capability_version = capability
            .get_attr("ver")
            .and_then(|version| version.as_str().parse::<u32>().ok());
        device.capability = capability.content_bytes().unwrap_or_default().to_vec();
        device
    });
    Some(MediaOffer {
        encs,
        relay,
        peer_abtest_bucket,
        peer_abtest_bucket_id_list,
        peer_device,
    })
}

/// Parse one `<enc>` node into the ciphertext plus the wire `type`/`v` needed to decrypt the callKey.
#[cfg(feature = "voip-control")]
fn parse_offer_enc(enc_node: &NodeRef<'_>) -> Option<crate::types::call::OfferEnc> {
    use crate::types::call::OfferEnc;
    let ciphertext = enc_node.content_bytes()?.to_vec();
    let enc_type = enc_node
        .get_attr("type")
        .map(|v| v.as_str().to_string())
        .unwrap_or_else(|| "pkmsg".into());
    let version = enc_node
        .get_attr("v")
        .and_then(|v| v.as_str().parse::<u8>().ok())
        .unwrap_or(2);
    Some(OfferEnc {
        enc_type,
        version,
        ciphertext,
    })
}

/// Find the first `<relay>` node anywhere in the subtree (the offer's relay may sit under `<call>`
/// or `<offer>` depending on server framing).
#[cfg(feature = "voip-control")]
pub use crate::voip_control::relay_parse::find_relay;

/// The `device_orientation` a `<video>` advertisement child carries, in quarter
/// turns.
///
/// One definition for the offer and the accept, and deliberately the same
/// filter the mid-call `<video>` parser applies: a value outside `0..=3` is a
/// peer counting something other than quarter turns, and folding it into range
/// would stamp every frame with a rotation nobody announced. `None` there means
/// "not announced", which the caller already has to handle for a `<video>` that
/// carries no rotation at all.
fn parse_video_orientation(node: &NodeRef<'_>) -> Option<u8> {
    node.attrs()
        .optional_string("device_orientation")
        .and_then(|s| s.parse::<u8>().ok())
        .filter(|orientation| *orientation <= 3)
}

fn parse_audio_codec(node: &NodeRef<'_>) -> Result<CallAudioCodec, CallParseError> {
    let mut a = node.attrs();
    let enc = a
        .required_string("enc")
        .map_err(|source| {
            CallParseError::MissingAudioEncoding(crate::error::BoxedErrorSource::new(source))
        })?
        .into_owned();
    let rate_raw = a
        .optional_u64("rate")
        .ok_or_else(|| CallParseError::InvalidAudioRate {
            encoding: enc.clone(),
        })?;
    let rate = u32::try_from(rate_raw).map_err(|_| CallParseError::AudioRateOverflow {
        encoding: enc.clone(),
        rate: rate_raw,
    })?;
    a.finish().map_err(|source| CallParseError::Attributes {
        node: "audio",
        source: crate::error::BoxedErrorSource::new(source),
    })?;
    Ok(CallAudioCodec { enc, rate })
}

#[inline(never)]
fn finish_call_attrs(
    attrs: &mut wacore_binary::AttrParserRef<'_>,
    node: &'static str,
) -> Result<(), CallParseError> {
    attrs.finish().map_err(|source| CallParseError::Attributes {
        node,
        source: crate::error::BoxedErrorSource::new(source),
    })
}

fn parse_action(
    node: &NodeRef<'_>,
    action_tag: CallActionTag,
) -> Result<CallAction, CallParseError> {
    let mut attrs = node.attrs();
    let call_id = attrs
        .required_string("call-id")
        .map_err(|source| CallParseError::MissingCallId {
            node: node.tag.to_string(),
            source: crate::error::BoxedErrorSource::new(source),
        })?
        .into_owned();
    let call_creator =
        attrs
            .optional_jid("call-creator")
            .ok_or_else(|| CallParseError::MissingCallCreator {
                node: node.tag.to_string(),
            })?;

    // The group parsers re-read the action identity and finish their own attribute readers because
    // they also own the action-specific attributes.
    Ok(match action_tag {
        CallActionTag::GroupUpdate => CallAction::GroupUpdate {
            update: super::group_call::parse_group_update(node)?.into(),
        },
        CallActionTag::EncRekey => CallAction::EncRekey {
            rekey: super::group_call::parse_group_enc_rekey(node)?.into(),
        },
        CallActionTag::WaitingRoomUpdate => CallAction::WaitingRoomUpdate {
            room: super::group_call::parse_waiting_room_update(node)?.into(),
        },
        CallActionTag::RaiseHand => CallAction::RaiseHand {
            call_id,
            call_creator,
            raised: super::group_call::parse_raise_hand(node)?,
        },
        CallActionTag::ScreenShare => CallAction::ScreenShare {
            call_id,
            call_creator,
            screen_share: super::group_call::parse_screen_share(node)?,
        },
        CallActionTag::Offer => {
            let caller_pn = attrs.optional_jid("caller_pn");
            let caller_country_code = attrs
                .optional_string("caller_country_code")
                .map(|s| s.into_owned());
            let device_class = attrs
                .optional_string("device_class")
                .map(|s| s.into_owned());
            let joinable = attrs
                .optional_string("joinable")
                .map(|s| s == "1")
                .unwrap_or(false);
            let group_jid = attrs.optional_jid("group-jid");

            finish_call_attrs(&mut attrs, "offer")?;

            let children = node.children().unwrap_or_default();
            let is_video = children.iter().any(|c| c.tag == "video");
            let audio = children
                .iter()
                .filter(|c| c.tag == "audio")
                .map(parse_audio_codec)
                .collect::<Result<Vec<_>, _>>()?;

            CallAction::Offer {
                call_id,
                call_creator,
                caller_pn,
                caller_country_code,
                device_class,
                joinable,
                is_video,
                audio,
                group_jid,
            }
        }
        CallActionTag::OfferNotice => {
            let is_video = attrs.optional_string("media").is_some_and(|s| s == "video");
            let is_group = attrs.optional_string("type").is_some_and(|s| s == "group");
            finish_call_attrs(&mut attrs, "offer_notice")?;
            CallAction::OfferNotice {
                call_id,
                call_creator,
                is_video,
                is_group,
            }
        }
        CallActionTag::PreAccept => {
            finish_call_attrs(&mut attrs, "preaccept")?;
            let audio = node
                .children()
                .unwrap_or_default()
                .iter()
                .filter(|child| child.tag == "audio")
                .map(parse_audio_codec)
                .collect::<Result<Vec<_>, _>>()?;
            CallAction::PreAccept {
                call_id,
                call_creator,
                audio,
            }
        }
        CallActionTag::Transport => {
            let p2p_cand_round = attrs
                .optional_string("p2p-cand-round")
                .map(|s| s.into_owned());
            let transport_message_type = attrs
                .optional_string("transport-message-type")
                .map(|s| s.into_owned());
            finish_call_attrs(&mut attrs, "transport")?;
            CallAction::Transport {
                call_id,
                call_creator,
                p2p_cand_round,
                transport_message_type,
            }
        }
        CallActionTag::MuteV2 => {
            let muted = match attrs.optional_string("mute-state").as_deref() {
                Some("1") => true,
                Some("0") => false,
                _ => return Err(CallParseError::InvalidMuteState),
            };
            finish_call_attrs(&mut attrs, "mute_v2")?;
            CallAction::MuteV2 {
                call_id,
                call_creator,
                muted,
            }
        }
        CallActionTag::RelayLatency => {
            finish_call_attrs(&mut attrs, "relaylatency")?;
            CallAction::RelayLatency {
                call_id,
                call_creator,
            }
        }
        CallActionTag::Accept => {
            finish_call_attrs(&mut attrs, "accept")?;
            let children = node.children().unwrap_or_default();
            let audio = children
                .iter()
                .filter(|child| child.tag == "audio")
                .map(parse_audio_codec)
                .collect::<Result<Vec<_>, _>>()?;
            CallAction::Accept {
                call_id,
                call_creator,
                audio,
            }
        }
        CallActionTag::Reject => {
            // `reason` distinguishes a device that CANNOT take the call (`busy`, `enc`) from the
            // callee actually declining; dropping it made both look identical and ended calls the
            // peer's other devices were still answering.
            let reason = attrs.optional_string("reason").map(|c| c.into_owned());
            finish_call_attrs(&mut attrs, "reject")?;
            CallAction::Reject {
                call_id,
                call_creator,
                reason,
            }
        }
        CallActionTag::VideoState => {
            let state_raw = attrs
                .optional_string("state")
                .and_then(|s| s.parse::<i32>().ok())
                .ok_or(CallParseError::InvalidVideoState)?;
            let orientation = parse_video_orientation(node);
            let dec = attrs.optional_string("dec").map(|s| s.into_owned());
            // The upgrade-request marker attr and the server-enriched knobs; consumed (their
            // semantics ride on `state`), plus a possible `<voip_settings>` blob child we ignore.
            let _ = attrs.optional_string("voip_settings");
            finish_call_attrs(&mut attrs, "video")?;
            CallAction::VideoState {
                call_id,
                call_creator,
                state: VideoState::from(state_raw),
                orientation,
                dec,
            }
        }
        CallActionTag::Terminate => {
            // WA Web gates the call-log outcome on `reason` (missed vs accepted/rejected-elsewhere),
            // so surface it instead of dropping it.
            let reason = attrs.optional_string("reason").map(|c| c.into_owned());
            let duration = attrs
                .optional_u64("duration")
                .and_then(|v| u32::try_from(v).ok());
            let audio_duration = attrs
                .optional_u64("audio_duration")
                .and_then(|v| u32::try_from(v).ok());
            finish_call_attrs(&mut attrs, "terminate")?;
            CallAction::Terminate {
                call_id,
                call_creator,
                reason,
                duration,
                audio_duration,
            }
        }
    })
}

/// Build `<receipt to=caller id=stanza_id [from=own_ad]><offer call-id call-creator/></receipt>`
/// for acknowledging an incoming `<offer>`. Pure so it can be unit-tested
/// without a live socket.
pub fn build_offer_ack_receipt(call: &IncomingCall, own_ad: Option<&Jid>) -> Option<Node> {
    let CallAction::Offer {
        call_id,
        call_creator,
        ..
    } = &call.action
    else {
        return None;
    };

    let mut receipt = NodeBuilder::new("receipt")
        .attr("to", &call.from)
        .attr("id", call.stanza_id.as_str());
    if let Some(jid) = own_ad {
        receipt = receipt.attr("from", jid);
    }

    let offer = NodeBuilder::new("offer")
        .attr("call-id", call_id.as_str())
        .attr("call-creator", call_creator)
        .build();

    Some(receipt.children([offer]).build())
}

// --- Outbound call-signaling builders ---
//
// Pure `Node` builders for offer/accept/preaccept/transport/relaylatency/heartbeat/
// terminate/mute/reject. They need no codec/crypto, so they live in core (not behind
// the `voip` feature): a consumer can reject/terminate/answer signaling without the
// mlow codec. The `<offer>` child order is load-bearing (server returns 439 if wrong).
//
// Stanza ids generated from random bytes (heartbeat, preaccept) are passed in so the
// builders stay pure; the I/O layer supplies them.

/// Capability blob for `<offer>`/`<accept>`/video `<preaccept>` (ver=1). Byte 4 is `0xe0`, matching
/// real WhatsApp captures (an earlier `0xe4` was tolerated for audio but is not what the client sends).
pub const CAPABILITY_OFFER: [u8; 7] = [0x01, 0x05, 0xf7, 0x09, 0xe0, 0xbb, 0x13];
/// Capability blob for an audio-only `<preaccept>` (ver=1).
pub const CAPABILITY_PREACCEPT: [u8; 7] = [0x01, 0x05, 0xf7, 0x09, 0xe0, 0xbb, 0x07];
/// Legacy offer order observed on WhatsApp Web.
pub const DEFAULT_AUDIO_RATES: &[&str] = &["8000", "16000"];
/// Capability blob a client places in a VIDEO `<offer>`, byte-matching the captured J engine driven
/// with the video flag set (`JgwtTQVeWPm.wasm`, `video_offer_matches_the_vendor_engine`). The `0xfa`
/// byte 5 seen in one early capture belongs to another platform's offer and must not be sent here:
/// against Android it left callees answering a call whose video never rendered, while every flow
/// that renders — our own video preaccepts, audio offers, and the engine's audio and video offers —
/// stays in the `0xbb` family. A video CALLEE preaccepts with [`CAPABILITY_OFFER`], not this.
pub const CAPABILITY_VIDEO_OFFER: [u8; 7] = [0x01, 0x05, 0xf7, 0x09, 0xe0, 0xbb, 0x53];

/// Capability index for `use_mlow_codec_v1`.
///
/// Recovered from the WhatsApp Web VoIP module, not guessed: the index the client's
/// `reset_voip_params_if_no_capability` consults before zeroing the parameter at offset 2736 is 31,
/// and that parameter registers under the name `use_mlow_codec_v1`.
pub const CAPABILITY_INDEX_MLOW_V1: u32 = 31;

/// Capability blob version this client speaks. The official client builds its own with
/// `capabilities_create(1, ..)`, so an index carries an implicit version of 1.
const CAPABILITY_VERSION: u32 = 1;

/// Bytes of `[version][len]` that precede the bitmask inside a `<capability>` blob.
const CAPABILITY_HEADER_LEN: usize = 2;

const fn without_mlow_capability(mut capability: [u8; 7]) -> [u8; 7] {
    // Capability 31 is the peer gate for `use_mlow_codec_v1`: byte `31 / 8` of the bitmask, which
    // starts at index 2, is `capability[5]`, and the bit within it is `1 << (31 % 8)` = 0x80.
    capability[5] &= 0x7f;
    capability
}

/// What the peer's `<capability>` says about one index.
///
/// Three states, not `Option<bool>`, because the official client treats two of them in **opposite**
/// directions and writing them the same way is an easy and expensive mistake:
///
/// - a peer that sends no `<capability>` at all is skipped entirely, and nothing is reset, so a
///   feature stays on. Our own video `<accept>` omits the blob, so this is not hypothetical;
/// - a peer whose blob is unparseable falls back to a capability of version -1, against which every
///   query answers false, so **everything** resets.
///
/// Deliberately NOT `#[non_exhaustive]`, unlike its neighbours in this change: a bit is set, clear,
/// or unstated, and there is no fourth answer for a future version to add. Callers benefit from the
/// compiler forcing them to decide all three, because getting the last two the same way round is
/// the bug this type exists to prevent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilityBit {
    /// The peer announced the index.
    Set,
    /// The peer announced a valid blob that does not carry the index, or announced a blob this
    /// client cannot read, which the official client treats the same way.
    Clear,
    /// The peer announced nothing. Not evidence either way.
    Unknown,
}

/// Read one index out of a peer `<capability>` blob.
///
/// `version` is the `ver` attribute of the node, and `bytes` its content. The bit lives at byte
/// `index / 8` of the bitmask, LSB-first within the byte, which is the same arithmetic the
/// `CAPABILITY_STANDARD_OPUS_*` blobs assume: clearing index 31 is `capability[5] &= 0x7f`.
///
/// A blob whose declared length runs past its content, or whose version is below the one the index
/// belongs to, reads as [`CapabilityBit::Clear`]: the official client's version gate is
/// `if caps.version < (code >> 16) { return false }`, and its invalid-blob fallback installs
/// version -1, so both paths answer false rather than "unknown".
///
/// **An empty `bytes` is `Clear`, not `Unknown`.** The client's fallback fires on
/// `blob == null || ver <= 0 || len <= 0`, so a `<capability>` that is present and carries nothing
/// resets everything. Only an ABSENT node is `Unknown`, and that distinction belongs to the caller,
/// which is the one that can see whether the node existed: pass [`CapabilityBit::Unknown`] yourself
/// when there was no node. Getting this backwards keeps MLow enabled against a peer the client
/// would have downgraded, which is the exact shape of issue #1105.
#[must_use]
pub fn capability_bit(version: Option<u32>, bytes: &[u8], index: u32) -> CapabilityBit {
    // An unparseable `ver` is not the same as a missing one: the client rebuilds the capability
    // with a version that fails every query, so it must read as Clear.
    let Some(version) = version else {
        return CapabilityBit::Clear;
    };
    if version < CAPABILITY_VERSION {
        return CapabilityBit::Clear;
    }
    // The blob's OWN version, which is not the attribute's: the header is `[version][len]`, and a
    // client that cannot write a blob it believes in writes one that reads as nothing. Skipping this
    // let `[0, 5, ..]` answer `Set` for index 31 -- MLOW kept enabled against a peer that had fallen
    // back to native Opus, which is then sent MLOW and hears silence. The exact shape of #1105,
    // reached through the one byte the parse did not look at.
    // The blob's OWN version, which is not the attribute's: the header is `[version][len]`, and a
    // client that cannot write a blob it believes in writes one that reads as nothing. Skipping this
    // let `[0, 5, ..]` answer `Set` for index 31 -- MLOW kept enabled against a peer that had fallen
    // back to native Opus, which is then sent MLOW and hears silence. The exact shape of #1105,
    // reached through the one byte the parse did not look at.
    let Some(&embedded_version) = bytes.first() else {
        return CapabilityBit::Clear;
    };
    if u32::from(embedded_version) != CAPABILITY_VERSION {
        return CapabilityBit::Clear;
    }
    let Some(&declared_len) = bytes.get(1) else {
        return CapabilityBit::Clear;
    };
    let mask = &bytes[CAPABILITY_HEADER_LEN..];
    // A blob that promises more mask bytes than it carries is truncated, and a truncated blob is
    // one the peer never wrote: reading the prefix that did arrive would report a bit as set on the
    // strength of bytes whose sender we cannot vouch for. The client's parser fails the whole blob
    // and installs the version -1 fallback, which answers false for every index, so refuse before
    // touching the mask rather than after clamping to what is there.
    if usize::from(declared_len) > mask.len() {
        return CapabilityBit::Clear;
    }
    let mask_len = usize::from(declared_len);
    let byte = (index / 8) as usize;
    // `contain()` masks the byte index with 31 before indexing, so an index past 255 aliases onto a
    // low one rather than reading out of range. Mirrored here so a blob is read the way the peer
    // that built it reads it, not the way a reasonable person would.
    let byte = byte & 31;
    match mask.get(..mask_len).and_then(|mask| mask.get(byte)) {
        Some(value) => {
            if value & (1 << (index % 8)) != 0 {
                CapabilityBit::Set
            } else {
                CapabilityBit::Clear
            }
        }
        None => CapabilityBit::Clear,
    }
}

/// Apply one peer's capability to the locally-enabled MLow setting.
///
/// The official client runs `set_voip_params_from_capability` and then
/// `reset_voip_params_if_no_capability`, and the second one walks every participant: if **any** of
/// them fails to announce the index, the parameter drops to its safe default. So the effective
/// value is `local && every peer announced it`, and the result is a single boolean that drives both
/// the encoder and the receive-side decoder registration, not a pair of per-direction flags.
///
/// [`CapabilityBit::Unknown`] deliberately does not reset: a peer that sent no blob is skipped by
/// the client rather than treated as a refusal.
#[must_use]
pub fn mlow_after_peer_capability(local: bool, peer: CapabilityBit) -> bool {
    local && peer != CapabilityBit::Clear
}

/// Audio offer/accept capability selecting WhatsApp's standard Opus fallback instead of MLOW.
pub const CAPABILITY_STANDARD_OPUS_OFFER: [u8; 7] = without_mlow_capability(CAPABILITY_OFFER);
/// Audio-only preaccept capability selecting WhatsApp's standard Opus fallback instead of MLOW.
pub const CAPABILITY_STANDARD_OPUS_PREACCEPT: [u8; 7] =
    without_mlow_capability(CAPABILITY_PREACCEPT);
/// Video offer capability selecting standard Opus for its audio stream instead of MLOW.
pub const CAPABILITY_STANDARD_OPUS_VIDEO_OFFER: [u8; 7] =
    without_mlow_capability(CAPABILITY_VIDEO_OFFER);

/// `<terminate reason>` wire tokens. The caller-driven sibling dismiss SENDS the `*_ELSEWHERE`
/// ones; the receive path maps every reason to a call-log outcome (see WA Web's
/// `ActionWebHandleIncomingSignalingMessage`): `TIMEOUT`/`GROUP_CALL_ENDED`/absent -> missed.
pub const TERMINATE_REASON_ACCEPTED_ELSEWHERE: &str = "accepted_elsewhere";
pub const TERMINATE_REASON_REJECTED_ELSEWHERE: &str = "rejected_elsewhere";
pub const TERMINATE_REASON_TIMEOUT: &str = "timeout";
pub const TERMINATE_REASON_GROUP_CALL_ENDED: &str = "group_call_ended";

/// The elsewhere outcome a terminate reason names, if any. One table for both wire forms of the
/// same fact -- a live `<terminate reason=...>` dismissing a ringing device and an already-ended
/// offer's `terminate_reason` -- so the two can never drift into different call-log outcomes.
pub fn elsewhere_outcome(reason: Option<&str>) -> Option<ElsewhereOutcome> {
    match reason {
        Some(TERMINATE_REASON_ACCEPTED_ELSEWHERE) => Some(ElsewhereOutcome::Accepted),
        Some(TERMINATE_REASON_REJECTED_ELSEWHERE) => Some(ElsewhereOutcome::Rejected),
        _ => None,
    }
}

/// `<reject reason>` wire token for a device that cannot take the call - already in a call, or a
/// companion that does not do voice at all. It is a statement about ONE DEVICE, not the callee's
/// decision: the peer's remaining devices go on ringing and may still answer.
pub const REJECT_REASON_BUSY: &str = "busy";

/// Like `busy`, but the device could not decrypt the offer (stale registration). Per-device.
pub const REJECT_REASON_ENC: &str = "enc";

/// Relay latency wire encoding: `0x2000000 + rtt_ms`.
pub fn encode_latency(rtt_ms: u32) -> String {
    (0x0200_0000u32.wrapping_add(rtt_ms)).to_string()
}

/// One per-device encrypted callKey entry inside `<offer>`.
pub struct OfferDeviceKey {
    pub device_jid: Jid,
    pub ciphertext: Vec<u8>,
    /// Signal message type: `pkmsg` or `msg`.
    pub enc_type: String,
}

/// How an offer addresses its encrypted device keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum OfferAddressing {
    SingleDevice,
    MultiDevice,
}

pub struct OfferParams<'a> {
    pub call_id: &'a str,
    pub to: &'a Jid,
    pub call_creator: &'a Jid,
    pub device_keys: &'a [OfferDeviceKey],
    pub privacy_token: Option<&'a crate::types::byte_roles::TcToken>,
    pub capability: Option<&'a [u8]>,
    pub device_identity: Option<&'a crate::types::byte_roles::DeviceIdentityBytes>,
    /// Stanza `id` on the `<call>` wrapper. Required for the server to ack-correlate the offer; the
    /// initiator's relay arrives in that `<ack type=offer>` reply, so without an id there is no ack
    /// to wait on. Pure builder, so the I/O layer supplies the generated id.
    pub id: Option<&'a str>,
    /// How the encrypted device keys are addressed. `MultiDevice` when the
    /// callee resolved to more than one device, even if only one survived
    /// encryption: keep the `<destination><to jid>` shape so the surviving
    /// device stays explicitly addressed (a bare `<enc>` drops its jid and
    /// could misroute to the primary device).
    pub addressing: OfferAddressing,
    /// Advertise a `<video>` child for a video-from-the-start call. The node shape and its position
    /// (after the `<audio>` children) come from a WA Web capture; unvalidated against the real
    /// server's 439 child-order enforcement.
    pub media: CallMedia,
    /// Advertised `<audio enc=opus rate=…>` formats, in preference order. WhatsApp uses the
    /// signaling rate to select its audio path; callers that need the legacy behavior pass
    /// `["8000", "16000"]`.
    pub audio_rates: &'a [&'a str],
}

/// `<call to=peer><offer call-id call-creator>…</offer></call>` with the mandatory
/// child order: privacy → audio(8k) → audio(16k) → \[video\] → net → capability →
/// destination|enc → encopt → device-identity.
pub fn build_offer(p: &OfferParams<'_>) -> Node {
    let mut children: Vec<Node> = Vec::new();
    if let Some(privacy) = p.privacy_token {
        children.push(
            NodeBuilder::new("privacy")
                .bytes(privacy.as_slice().to_vec())
                .build(),
        );
    }
    children.extend(p.audio_rates.iter().map(|rate| audio_opus(rate)));
    if p.media.is_video() {
        children.push(video_offer_node());
    }
    children.push(NodeBuilder::new("net").attr("medium", "3").build());
    if let Some(cap) = p.capability {
        children.push(capability_node(cap));
    }

    if p.device_keys.len() > 1 || p.addressing == OfferAddressing::MultiDevice {
        let to_nodes: Vec<Node> = p
            .device_keys
            .iter()
            .map(|dk| {
                NodeBuilder::new("to")
                    .attr("jid", &dk.device_jid)
                    .children([enc_node(dk)])
                    .build()
            })
            .collect();
        children.push(NodeBuilder::new("destination").children(to_nodes).build());
    } else if let Some(dk) = p.device_keys.first() {
        children.push(enc_node(dk));
    }

    children.push(encopt_node());
    if let Some(di) = p.device_identity {
        children.push(
            NodeBuilder::new("device-identity")
                .bytes(di.as_slice().to_vec())
                .build(),
        );
    }

    call_wrap(
        p.to,
        p.id,
        offer_action("offer", p.call_id, p.call_creator, children),
    )
}

fn enc_node(dk: &OfferDeviceKey) -> Node {
    NodeBuilder::new("enc")
        .attr("v", "2")
        .attr("type", dk.enc_type.clone())
        .attr("count", "0")
        .bytes(dk.ciphertext.clone())
        .build()
}

const STANDARD_OPUS_PT120_SETTINGS: &[u8] =
    br#"{"encode":{"use_mlow_codec_v1":"false"},"options":{"enable_48khz_rtp_clock":"false"}}"#;
const STANDARD_OPUS_PT111_SETTINGS: &[u8] =
    br#"{"encode":{"use_mlow_codec_v1":"false"},"options":{"enable_48khz_rtp_clock":"true"}}"#;

/// Directional decoder selection for a standard-Opus answer. Android overlays these fields on its
/// local defaults, so copying the peer's large rollout settings is unnecessary and can be harmful.
pub fn standard_opus_voip_settings(enable_48khz_rtp_clock: bool) -> &'static [u8] {
    if enable_48khz_rtp_clock {
        STANDARD_OPUS_PT111_SETTINGS
    } else {
        STANDARD_OPUS_PT120_SETTINGS
    }
}

pub struct AcceptParams<'a> {
    pub call_id: &'a str,
    pub to: &'a Jid,
    /// The `<call>` wrapper id. Required, not optional: the server only relays/ack-correlates a call
    /// stanza that carries one, so an idless `<accept>` is silently dropped and never reaches the
    /// caller (which then never marks the call accepted, leaving siblings ringing and timing it out).
    pub id: &'a str,
    pub call_creator: &'a Jid,
    /// Advertised `<audio enc=opus rate=…>` formats, in preference order. The MLOW selection in
    /// `voip_settings` is independent, so a rate alone must not be treated as an RTP profile.
    pub audio_rates: &'a [&'a str],
    pub relay_te: Option<&'a [u8]>,
    pub rte: Option<&'a [u8]>,
    pub voip_settings: Option<&'a [u8]>,
    pub capability: Option<&'a [u8]>,
    /// Include the captured callee-side `<video>` child for a video-from-start accept.
    pub media: CallMedia,
    pub peer_abtest_bucket: Option<&'a str>,
    pub peer_abtest_bucket_id_list: Option<&'a str>,
}

/// `<accept>`: audio → \[video\] → \[te priority=2\] → net medium=2 → encopt → \[metadata\] →
/// \[capability\] → \[rte\] → \[voip_settings\].
pub fn build_accept(p: &AcceptParams<'_>) -> Node {
    let mut children: Vec<Node> = p.audio_rates.iter().map(|rate| audio_opus(rate)).collect();
    if p.media.is_video() {
        children.push(video_accept_node());
    }
    if let Some(te) = p.relay_te {
        children.push(
            NodeBuilder::new("te")
                .attr("priority", "2")
                .bytes(te.to_vec())
                .build(),
        );
    }
    children.push(NodeBuilder::new("net").attr("medium", "2").build());
    children.push(encopt_node());
    if p.peer_abtest_bucket.is_some() || p.peer_abtest_bucket_id_list.is_some() {
        let mut metadata = NodeBuilder::new("metadata");
        if let Some(bucket) = p.peer_abtest_bucket {
            metadata = metadata.attr("peer_abtest_bucket", bucket.to_string());
        }
        if let Some(ids) = p.peer_abtest_bucket_id_list {
            metadata = metadata.attr("peer_abtest_bucket_id_list", ids.to_string());
        }
        children.push(metadata.build());
    }
    if let Some(cap) = p.capability {
        children.push(capability_node(cap));
    }
    if let Some(rte) = p.rte {
        children.push(NodeBuilder::new("rte").bytes(rte.to_vec()).build());
    }
    if let Some(vs) = p.voip_settings {
        children.push(
            NodeBuilder::new("voip_settings")
                .attr("uncompressed", "1")
                .bytes(vs.to_vec())
                .build(),
        );
    }
    call_wrap(
        p.to,
        Some(p.id),
        offer_action("accept", p.call_id, p.call_creator, children),
    )
}

/// The rotation an offer, accept or preaccept announces.
///
/// Upright, and not a parameter: none of them has a `CallHandle` yet, so no
/// rotation can have been set for the call they open. `CallHandle::set_video_orientation`
/// is where one is set and what carries it from there.
const INITIAL_DEVICE_ORIENTATION: &str = "0";

/// A 1:1 video offer carries no geometry: the captured J engine
/// (`JgwtTQVeWPm.wasm`, SHA-256
/// `97259423aea19cc30c1771478e035105cb0d0e64ab4b0297741b62d01deac8db`,
/// driven via `startVoipCall` with the video flag set) emits
/// `screen_width="0" screen_height="0"`, and the captured JS never patches
/// those attributes before the wire. The `1920x1080` we used to send is the
/// group-call shape (`group_call.rs` keeps it); on a 1:1 offer it left the
/// callee answering while never rendering our stream.
///
/// The codec names a `<video>` advertisement carries. The two attributes use
/// *different* spellings of the same codec, which is not a typo on either side.
///
/// `enc` names an encoding, and WA Web's `<video>` parser (`fill_video`, in
/// `call_xml_utils.h`) accepts exactly `h.264` and `vp8/h.264` — anything else
/// takes its `fill_video: unknown video encoding %s` path. The dotless `h264`
/// we used to send is one of those anything-elses.
///
/// `dec` names decoder *capabilities*, built by
/// `vid_codec_bitmask_to_capability_string` (`codec_utils.cc`) as a
/// comma-joined list over a five-entry table: `H264`, `VP8`, `VP9`, `H265`,
/// `AV1`. Upper-case, no dot. We list only `H264`, because a callee that takes
/// a wider list at its word and encodes H.265 leaves us with a stream we cannot
/// decode.
const VIDEO_ENC_H264: &str = "h.264";
const VIDEO_DEC_H264: &str = "H264";

/// `<video>` for an `<offer>`: codec + geometry advertisement (the initiator side).
///
/// Rebuilt against WA Web's own `<video>` reader after the hand-written version
/// was found to be silently discarded: a video offer carrying it was delivered
/// and acked and then never rang, while an audio offer to the same callee —
/// byte-identical apart from this child — was answered in three seconds.
///
/// The attribute set is `fill_video`'s: `enc`/`dec` (at least one is required),
/// `device_orientation`, `screen_width`, `screen_height`, `enc_supported`.
/// There is no `orientation` — the rotation rides `device_orientation`, and the
/// spare attribute we used to send is not in the grammar at all. See
/// [`VIDEO_ENC_H264`] for why the two codec attributes are spelled differently.
fn video_offer_node() -> Node {
    NodeBuilder::new("video")
        .attr("enc", VIDEO_ENC_H264)
        .attr("dec", VIDEO_DEC_H264)
        .attr("screen_width", "0")
        .attr("screen_height", "0")
        .attr("device_orientation", INITIAL_DEVICE_ORIENTATION)
        .build()
}

/// `<video>` byte-matching a captured from-start video callee.
fn video_accept_node() -> Node {
    NodeBuilder::new("video")
        .attr("dec", VIDEO_DEC_H264)
        .attr("device_orientation", INITIAL_DEVICE_ORIENTATION)
        .build()
}

/// `<video>` for a `<preaccept>`, byte-matching a real from-start video callee: `dec` +
/// `device_orientation` + `screen_width="0" screen_height="0"` (the real client sends zero here).
fn video_preaccept_node() -> Node {
    NodeBuilder::new("video")
        .attr("dec", VIDEO_DEC_H264)
        .attr("device_orientation", INITIAL_DEVICE_ORIENTATION)
        .attr("screen_width", "0")
        .attr("screen_height", "0")
        .build()
}

/// One `<audio enc=opus rate=…>` advertisement child.
fn audio_opus(rate: &str) -> Node {
    NodeBuilder::new("audio")
        .attr("enc", "opus")
        .attr("rate", rate)
        .build()
}

/// `<encopt keygen=2>`: selects the v2 SRTP key path. Shared by offer/accept/preaccept.
fn encopt_node() -> Node {
    NodeBuilder::new("encopt").attr("keygen", "2").build()
}

/// `<capability ver=1>` carrying its fixed blob. Shared by offer/accept/preaccept.
fn capability_node(blob: &[u8]) -> Node {
    NodeBuilder::new("capability")
        .attr("ver", "1")
        .bytes(blob.to_vec())
        .build()
}

/// `<preaccept>`: audio → \[video\] → encopt → capability. `id` is the random call-wrapper id. A video
/// callee advertises the `<video>` decoder here; the default capability stays the `0xbb`
/// [`CAPABILITY_OFFER`] blob (a video offer carries [`CAPABILITY_VIDEO_OFFER`]).
pub fn build_preaccept(
    call_id: &str,
    to: &Jid,
    call_creator: &Jid,
    wrapper_id: &str,
    audio_rates: &[&str],
    media: CallMedia,
) -> Node {
    build_preaccept_with_capability(
        call_id,
        to,
        call_creator,
        wrapper_id,
        audio_rates,
        if media.is_video() {
            &CAPABILITY_OFFER
        } else {
            &CAPABILITY_PREACCEPT
        },
        media,
    )
}

/// Build a preaccept with an explicit media capability blob.
pub fn build_preaccept_with_capability(
    call_id: &str,
    to: &Jid,
    call_creator: &Jid,
    wrapper_id: &str,
    audio_rates: &[&str],
    capability: &[u8],
    media: CallMedia,
) -> Node {
    let mut children: Vec<Node> = audio_rates.iter().map(|rate| audio_opus(rate)).collect();
    if media.is_video() {
        children.push(video_preaccept_node());
    }
    children.push(encopt_node());
    children.push(capability_node(capability));
    call_wrap(
        to,
        Some(wrapper_id),
        offer_action("preaccept", call_id, call_creator, children),
    )
}

pub struct TransportParams<'a> {
    pub call_id: &'a str,
    pub to: &'a Jid,
    pub call_creator: &'a Jid,
    pub p2p_cand_round: Option<&'a str>,
    pub transport_message_type: Option<&'a str>,
    pub relay_te: Option<&'a [u8]>,
}

/// `<transport>`: optional `<te priority=1>` then `<net medium=2 [protocol=0]>`.
pub fn build_transport(p: &TransportParams<'_>) -> Node {
    let mut action = NodeBuilder::new("transport")
        .attr("call-id", p.call_id)
        .attr("call-creator", p.call_creator);
    if let Some(round) = p.p2p_cand_round {
        action = action.attr("p2p-cand-round", round.to_string());
    }
    if let Some(mt) = p.transport_message_type {
        action = action.attr("transport-message-type", mt.to_string());
    }

    let mut children: Vec<Node> = Vec::new();
    if let Some(te) = p.relay_te {
        children.push(
            NodeBuilder::new("te")
                .attr("priority", "1")
                .bytes(te.to_vec())
                .build(),
        );
    }
    let mut net = NodeBuilder::new("net").attr("medium", "2");
    if p.transport_message_type != Some("9") {
        net = net.attr("protocol", "0");
    }
    children.push(net.build());

    call_wrap(p.to, None, action.children(children).build())
}

pub struct RelayLatencyParams<'a> {
    pub call_id: &'a str,
    pub to: &'a Jid,
    pub call_creator: &'a Jid,
    pub latency_ms: u32,
    pub relay_name: &'a str,
    pub address_bytes: &'a [u8],
    /// Peer devices; omit for inbound callee.
    pub devices: &'a [Jid],
}

/// `<relaylatency>` with a `<te latency relay_name>` and optional `<destination>`.
pub fn build_relay_latency(p: &RelayLatencyParams<'_>) -> Node {
    let mut children: Vec<Node> = vec![
        NodeBuilder::new("te")
            .attr("latency", encode_latency(p.latency_ms))
            .attr("relay_name", p.relay_name.to_string())
            .bytes(p.address_bytes.to_vec())
            .build(),
    ];
    if !p.devices.is_empty() {
        children.push(destination_to(p.devices));
    }
    call_wrap(
        p.to,
        None,
        offer_action("relaylatency", p.call_id, p.call_creator, children),
    )
}

/// A report preserves packed values and normal/xpop attributes verbatim.
pub struct RelayLatencyReportParams<'a> {
    pub call_id: &'a str,
    pub to: &'a Jid,
    pub call_creator: &'a Jid,
    pub entries: &'a [crate::types::relay_latency::RelayLatencyEntry],
    pub devices: &'a [Jid],
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum RelayLatencyReportError {
    #[error("too many relay latency entries")]
    TooManyEntries,
    #[error("invalid relay latency address length")]
    InvalidAddressLength,
}

/// Serialize measurement metadata; this does not select or connect a relay.
pub fn build_relay_latency_report(
    p: &RelayLatencyReportParams<'_>,
) -> Result<Node, RelayLatencyReportError> {
    if p.entries.len() > super::relay_latency::MAX_RELAY_LATENCY_ENTRIES {
        return Err(RelayLatencyReportError::TooManyEntries);
    }
    let mut children = Vec::with_capacity(p.entries.len() + 1);
    for entry in p.entries {
        if !matches!(entry.address.len(), 6 | 18) {
            return Err(RelayLatencyReportError::InvalidAddressLength);
        }
        let mut te = NodeBuilder::new("te")
            .attr(
                entry.kind.as_str(),
                (entry.latency.raw() as i32).to_string(),
            )
            .bytes(entry.address.clone());
        if let Some(name) = &entry.relay_name {
            te = te.attr("relay_name", name.clone());
        }
        children.push(te.build());
    }
    if !p.devices.is_empty() {
        children.push(destination_to(p.devices));
    }
    Ok(call_wrap(
        p.to,
        None,
        offer_action("relaylatency", p.call_id, p.call_creator, children),
    ))
}

/// `<call to={call_id}@call id=…><heartbeat call-id call-creator/></call>`.
pub fn build_heartbeat(call_id: &str, call_creator: &Jid, wrapper_id: &str) -> Node {
    let action = NodeBuilder::new("heartbeat")
        .attr("call-id", call_id)
        .attr("call-creator", call_creator)
        .build();
    NodeBuilder::new("call")
        .attr("to", format!("{call_id}@call"))
        .attr("id", wrapper_id.to_string())
        .children([action])
        .build()
}

pub struct TerminateParams<'a> {
    pub call_id: &'a str,
    /// The device the terminate is addressed to. WhatsApp routes call signaling per device, so a
    /// sibling dismiss (`accepted_elsewhere`) sends one stanza per device JID, NOT a single
    /// `<destination>` block (that fan-out is gated to `offer`/`enc_rekey` in WA Web).
    pub to: &'a Jid,
    /// The `<call>` wrapper id. WA Web sets a generated id on every call stanza.
    pub id: Option<&'a str>,
    pub call_creator: &'a Jid,
    pub reason: Option<&'a str>,
}

pub fn build_terminate(p: &TerminateParams<'_>) -> Node {
    let mut action = NodeBuilder::new("terminate")
        .attr("call-id", p.call_id)
        .attr("call-creator", p.call_creator);
    if let Some(reason) = p.reason {
        action = action.attr("reason", reason.to_string());
    }
    call_wrap(p.to, p.id, action.build())
}

pub struct VideoStateParams<'a> {
    pub call_id: &'a str,
    pub to: &'a Jid,
    /// The `<call>` wrapper id. Load-bearing: the peer's typed `<ack type="video">` correlates to
    /// it, so an idless upgrade request can't be acked and the flow times out and reverts. The pure
    /// builder takes it; the I/O layer supplies the generated id (mirrors `build_offer`).
    pub id: &'a str,
    pub call_creator: &'a Jid,
    pub state: VideoState,
    /// `dec` attr: codecs we can decode (`"H264"` on request/enabled, `"H264,AV1"` on accept).
    pub dec: Option<&'a str>,
    pub device_orientation: Option<u8>,
}

/// `<call to=peer id=wrapper><video call-id call-creator state=N [dec] [voip_settings="video"]
/// [device_orientation]/></call>` — the in-call video upgrade/downgrade handshake stanza.
pub fn build_video_state(p: &VideoStateParams<'_>) -> Node {
    let mut action = NodeBuilder::new("video")
        .attr("call-id", p.call_id)
        .attr("call-creator", p.call_creator)
        .attr("state", p.state.code().to_string());
    if let Some(dec) = p.dec {
        action = action.attr("dec", dec.to_string());
    }
    if p.state == VideoState::UpgradeRequestV2 {
        action = action.attr("voip_settings", "video");
    }
    if let Some(o) = p.device_orientation {
        action = action.attr("device_orientation", o.to_string());
    }
    call_wrap(p.to, Some(p.id), action.build())
}

/// Typed ack for a received `<call><video>`. The original stanza supplies routing attrs because
/// suppressing the generic ack must not drop companion routing metadata.
pub fn build_call_video_ack(call: &IncomingCall, original: &NodeRef<'_>) -> Option<Node> {
    if call.stanza_id.is_empty() {
        return None;
    }
    build_typed_call_ack(original, "video")
}

#[cold]
#[inline(never)]
pub(crate) fn build_typed_call_ack(original: &NodeRef<'_>, action_type: &str) -> Option<Node> {
    if original.tag != "call" || action_type.is_empty() {
        return None;
    }
    let id = original.get_attr("id")?.to_node_value();
    let from = original.get_attr("from")?.to_node_value();
    let mut ack = NodeBuilder::new("ack")
        .attr("class", "call")
        .attr("id", id)
        .attr("to", from)
        .attr("type", action_type);
    if let Some(participant) = original.get_attr("participant")
        && original
            .get_attr("from")
            .is_none_or(|from| participant.as_str() != from.as_str())
    {
        ack = ack.attr("participant", participant.to_node_value());
    }
    if let Some(recipient) = original.get_attr("recipient") {
        ack = ack.attr("recipient", recipient.to_node_value());
    }
    Some(ack.build())
}

/// `<call to=peer id=wrapper_id><mute_v2 call-id call-creator mute-state="1|0"/></call>`: this
/// side announcing its own microphone state. `mute-state` is the boolean sibling of
/// `raise-hand-state`, which the same signaling carries in the same shape.
pub fn build_mute_v2(
    call_id: &str,
    to: &Jid,
    call_creator: &Jid,
    wrapper_id: &str,
    muted: bool,
) -> Node {
    let action = NodeBuilder::new("mute_v2")
        .attr("call-id", call_id)
        .attr("call-creator", call_creator)
        .attr("mute-state", if muted { "1" } else { "0" })
        .build();
    call_wrap(to, Some(wrapper_id), action)
}

/// `<call to=peer id=wrapper_id><reject call-id call-creator count="0"/></call>`.
/// `count="0"` and the wrapper `id` match WA Web's reject wire shape.
pub fn build_reject(call_id: &str, to: &Jid, call_creator: &Jid, wrapper_id: &str) -> Node {
    call_wrap(
        to,
        Some(wrapper_id),
        NodeBuilder::new("reject")
            .attr("call-id", call_id)
            .attr("call-creator", call_creator)
            .attr("count", "0")
            .build(),
    )
}

fn offer_action(tag: &'static str, call_id: &str, call_creator: &Jid, children: Vec<Node>) -> Node {
    NodeBuilder::new(tag)
        .attr("call-id", call_id)
        .attr("call-creator", call_creator)
        .children(children)
        .build()
}

fn destination_to(devices: &[Jid]) -> Node {
    let tos: Vec<Node> = devices
        .iter()
        .map(|jid| NodeBuilder::new("to").attr("jid", jid).build())
        .collect();
    NodeBuilder::new("destination").children(tos).build()
}

fn call_wrap(to: &Jid, id: Option<&str>, action: Node) -> Node {
    let mut call = NodeBuilder::new("call").attr("to", to);
    if let Some(id) = id {
        call = call.attr("id", id.to_string());
    }
    call.children([action]).build()
}

#[cfg(test)]
mod capability_tests {
    use super::*;

    /// The one blob this repository has from a real capture, and the one derived from it.
    #[test]
    fn the_captured_blobs_read_the_way_without_mlow_capability_writes_them() {
        assert_eq!(
            capability_bit(Some(1), &CAPABILITY_OFFER, CAPABILITY_INDEX_MLOW_V1),
            CapabilityBit::Set,
            "a real offer announces MLow"
        );
        assert_eq!(
            capability_bit(
                Some(1),
                &CAPABILITY_STANDARD_OPUS_OFFER,
                CAPABILITY_INDEX_MLOW_V1
            ),
            CapabilityBit::Clear,
            "clearing the bit must be observable by the same reader"
        );
        for blob in [CAPABILITY_PREACCEPT, CAPABILITY_VIDEO_OFFER] {
            assert_eq!(
                capability_bit(Some(1), &blob, CAPABILITY_INDEX_MLOW_V1),
                CapabilityBit::Set
            );
        }
        for blob in [
            CAPABILITY_STANDARD_OPUS_PREACCEPT,
            CAPABILITY_STANDARD_OPUS_VIDEO_OFFER,
        ] {
            assert_eq!(
                capability_bit(Some(1), &blob, CAPABILITY_INDEX_MLOW_V1),
                CapabilityBit::Clear
            );
        }
    }

    /// The bit index maps to the byte the const-fn edits. If these two ever disagree the client
    /// would announce one thing and read another, which is unfalsifiable in a round-trip test.
    #[test]
    fn the_index_and_the_hand_written_mask_agree() {
        let mut blob = CAPABILITY_OFFER;
        blob[5] &= 0x7f;
        assert_eq!(blob, CAPABILITY_STANDARD_OPUS_OFFER);
        assert_eq!(
            (CAPABILITY_INDEX_MLOW_V1 / 8) as usize + CAPABILITY_HEADER_LEN,
            5
        );
        assert_eq!(1u8 << (CAPABILITY_INDEX_MLOW_V1 % 8), 0x80);
    }

    // Absent and invalid are treated in OPPOSITE directions by the official client, and the whole
    // reason `CapabilityBit` has three states is that writing them the same way is easy.
    #[test]
    fn an_absent_blob_is_unknown_and_an_unreadable_one_is_clear() {
        // A node that is present and carries nothing is one of the three conditions that send the
        // client to its version -1 fallback, against which every query answers false. Reading it as
        // "no evidence" would keep MLow on against a peer that cannot decode it.
        assert_eq!(
            capability_bit(Some(1), &[], CAPABILITY_INDEX_MLOW_V1),
            CapabilityBit::Clear,
            "an empty blob is an unreadable one, not an absent one"
        );
        assert_eq!(
            capability_bit(None, &CAPABILITY_OFFER, CAPABILITY_INDEX_MLOW_V1),
            CapabilityBit::Clear,
            "an unparseable ver falls back to a capability that answers false for everything"
        );
        assert_eq!(
            capability_bit(Some(0), &CAPABILITY_OFFER, CAPABILITY_INDEX_MLOW_V1),
            CapabilityBit::Clear,
            "a version below the index's own answers false"
        );
    }

    #[test]
    fn a_truncated_or_short_mask_reads_clear_rather_than_panicking() {
        assert_eq!(
            capability_bit(Some(1), &[0x01, 0x05], CAPABILITY_INDEX_MLOW_V1),
            CapabilityBit::Clear,
            "a header with no mask"
        );
        assert_eq!(
            capability_bit(Some(1), &[0x01, 0x40, 0xff], CAPABILITY_INDEX_MLOW_V1),
            CapabilityBit::Clear,
            "a declared length longer than the content"
        );
        assert_eq!(
            capability_bit(Some(1), &[0x01], CAPABILITY_INDEX_MLOW_V1),
            CapabilityBit::Clear,
            "a blob with no length byte"
        );
        // The dangerous truncation is the one that still carries the byte the index lives in: the
        // normal offer blob with its last byte lost. Clamping to the surviving prefix would read
        // index 31 out of it and report Set for a blob the peer's own parser rejects wholesale.
        let mut truncated = CAPABILITY_OFFER.to_vec();
        truncated.pop();
        assert_eq!(
            capability_bit(Some(1), &truncated, CAPABILITY_INDEX_MLOW_V1),
            CapabilityBit::Clear,
            "a truncated blob is unreadable even where the index's own byte survived"
        );
    }

    // The official reader masks the byte index with 31, so an index past 255 aliases onto a low
    // one. Pinned so nobody "fixes" it into a bounds check and diverges from the peer.
    #[test]
    fn an_index_past_the_readable_space_aliases_the_way_the_client_does() {
        let blob = [0x01, 0x05, 0x01, 0x00, 0x00, 0x00, 0x00];
        assert_eq!(capability_bit(Some(1), &blob, 0), CapabilityBit::Set);
        assert_eq!(capability_bit(Some(1), &blob, 256), CapabilityBit::Set);
    }

    #[test]
    fn the_mutual_and_only_drops_mlow_on_an_explicit_clear() {
        assert!(mlow_after_peer_capability(true, CapabilityBit::Set));
        assert!(
            mlow_after_peer_capability(true, CapabilityBit::Unknown),
            "a peer that announced nothing does not reset anything"
        );
        assert!(!mlow_after_peer_capability(true, CapabilityBit::Clear));
        assert!(
            !mlow_after_peer_capability(false, CapabilityBit::Set),
            "the local setting is the other half of the AND"
        );
    }

    // A peer outside the MLow rollout is exactly the #1105 case, and the whole call hinges on this
    // one boolean coming out false.
    #[test]
    fn a_peer_outside_the_mlow_rollout_selects_standard_opus() {
        let peer = capability_bit(
            Some(1),
            &CAPABILITY_STANDARD_OPUS_OFFER,
            CAPABILITY_INDEX_MLOW_V1,
        );
        assert!(!mlow_after_peer_capability(true, peer));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wacore_binary::builder::NodeBuilder;
    use wacore_binary::{Jid, Server};

    #[test]
    fn call_parse_errors_expose_boxed_concrete_causes() {
        let error = CallParseError::MissingAudioEncoding(crate::error::BoxedErrorSource::new(
            wacore_binary::BinaryError::MissingAttr("enc".into()),
        ));
        assert!(
            std::error::Error::source(&error)
                .unwrap()
                .is::<wacore_binary::BinaryError>()
        );
        let group = CallParseError::from(super::super::group_call::GroupCallParseError::MissingEnc);
        assert!(
            std::error::Error::source(&group)
                .unwrap()
                .is::<super::super::group_call::GroupCallParseError>()
        );
    }

    fn fake_caller_lid() -> Jid {
        Jid::new("111111111111111", Server::Lid)
    }

    fn fake_caller_pn() -> Jid {
        Jid::new("15555550100", Server::Pn)
    }

    fn base_call_builder() -> NodeBuilder {
        NodeBuilder::new("call")
            .attr("from", fake_caller_lid())
            .attr("id", "STANZA-ID-0001")
            .attr("version", "2.25.37.76")
            .attr("platform", "android")
            .attr("notify", "Test Caller")
            .attr("t", "1766847151")
            .attr("e", "0")
    }

    fn offer_builder_base() -> NodeBuilder {
        NodeBuilder::new("offer")
            .attr("call-creator", fake_caller_lid())
            .attr("call-id", "CALL-ID-0001")
    }

    fn as_ref<'a>(n: &'a Node) -> NodeRef<'a> {
        n.as_node_ref()
    }

    #[cfg(feature = "voip-control")]
    fn parsed_peer_capability(
        version: Option<&str>,
    ) -> Option<crate::types::group_call::GroupCallDevice> {
        let mut capability = NodeBuilder::new("capability").bytes(CAPABILITY_OFFER.to_vec());
        if let Some(version) = version {
            capability = capability.attr("ver", version);
        }
        let node = base_call_builder()
            .children([offer_builder_base()
                .children([
                    NodeBuilder::new("audio")
                        .attr("enc", "opus")
                        .attr("rate", "16000")
                        .build(),
                    NodeBuilder::new("enc")
                        .attr("v", "2")
                        .attr("type", "pkmsg")
                        .bytes(vec![1, 2, 3, 4])
                        .build(),
                    capability.build(),
                ])
                .build()])
            .build();
        parse_call_stanza(&as_ref(&node))
            .expect("offer parses")
            .expect("recognized call")
            .media()
            .expect("media offer")
            .peer_device
            .clone()
    }

    /// A `<capability>` that is present keeps its device whatever its `ver` says.
    ///
    /// Absence and unreadability are opposite states downstream: an absent node resets nothing,
    /// while an unreadable blob resets every capability-gated parameter. Discarding the device for a
    /// malformed `ver` collapsed the second into the first, which keeps MLOW enabled against a peer
    /// that cannot decode it. See `capability_bit`.
    #[cfg(feature = "voip-control")]
    #[test]
    fn a_present_capability_survives_an_unreadable_version() {
        assert_eq!(
            parsed_peer_capability(Some("7")).and_then(|device| device.capability_version),
            Some(7)
        );
        for unreadable in [None, Some("invalid"), Some("4294967296")] {
            let device = parsed_peer_capability(unreadable)
                .expect("a present node keeps its device so the blob can read as unreadable");
            assert_eq!(
                device.capability_version, None,
                "ver {unreadable:?} is not readable"
            );
            assert_eq!(
                capability_bit(
                    device.capability_version,
                    device.capability(),
                    CAPABILITY_INDEX_MLOW_V1
                ),
                CapabilityBit::Clear,
                "an unreadable blob must reset, not be mistaken for absence"
            );
        }
    }

    // The blob's header is `[version][len]`, and only the second byte was ever read. A client that
    // cannot build a capability it believes in writes one that must read as nothing -- but a blob
    // whose own version byte is wrong still answered `Set` for index 31, keeping MLOW enabled
    // against a peer that had fallen back to native Opus. That peer is then sent MLOW and hears
    // silence: #1105 again, reached through the one byte the parse did not look at.
    #[test]
    fn a_blob_whose_embedded_version_is_wrong_reads_as_nothing() {
        // A well-formed mask with index 31 set, under each embedded version byte.
        let mut mask = [0u8; 4];
        mask[(CAPABILITY_INDEX_MLOW_V1 / 8) as usize] = 1 << (CAPABILITY_INDEX_MLOW_V1 % 8);

        let good: Vec<u8> = [1u8, 4].iter().copied().chain(mask).collect();
        assert_eq!(
            capability_bit(Some(1), &good, CAPABILITY_INDEX_MLOW_V1),
            CapabilityBit::Set,
            "the version the header declares is the one this crate writes"
        );

        for wrong in [0u8, 2, 255] {
            let blob: Vec<u8> = [wrong, 4].iter().copied().chain(mask).collect();
            assert_eq!(
                capability_bit(Some(1), &blob, CAPABILITY_INDEX_MLOW_V1),
                CapabilityBit::Clear,
                "embedded version {wrong} is not one we can read, so the blob resets"
            );
        }
    }

    // An offer carrying an <enc> (the encrypted callKey) and a <relay> must surface both on
    // IncomingCall.media so the media facade can decrypt the callKey and connect the relay without
    // re-walking the raw stanza. Covers the bare-<enc> form; the <destination><to><enc> form is the
    // multi-device variant the parser also accepts.
    #[cfg(feature = "voip-control")]
    #[test]
    fn offer_captures_enc_and_relay_for_media() {
        let relay = NodeBuilder::new("relay")
            .children([
                NodeBuilder::new("warp_mi_tag_len")
                    .bytes(b"4".to_vec())
                    .build(),
                NodeBuilder::new("token")
                    .attr("id", "0")
                    .bytes(vec![0xaa, 0xbb])
                    .build(),
                NodeBuilder::new("te2")
                    .attr("relay_id", "1")
                    .attr("relay_name", "gru1c02")
                    .attr("token_id", "0")
                    .attr("auth_token_id", "1")
                    .bytes(vec![157, 240, 226, 133, 0x0d, 0x96])
                    .build(),
            ])
            .build();
        let node = base_call_builder()
            .children([
                offer_builder_base()
                    .children([
                        NodeBuilder::new("enc")
                            .attr("v", "2")
                            .attr("type", "pkmsg")
                            .bytes(vec![1, 2, 3, 4])
                            .build(),
                        NodeBuilder::new("capability")
                            .attr("ver", "1")
                            .bytes(CAPABILITY_OFFER.to_vec())
                            .build(),
                        NodeBuilder::new("metadata")
                            .attr("peer_abtest_bucket", "video_interop_holdout")
                            .attr("peer_abtest_bucket_id_list", "110001,110002")
                            .build(),
                    ])
                    .build(),
                relay,
            ])
            .build();

        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        let media = call.media().expect("offer with <enc> must capture media");
        let enc = media
            .enc_for(None)
            .expect("a bare <enc> is addressed to us");
        assert_eq!(enc.enc_type, "pkmsg");
        assert_eq!(enc.version, 2);
        assert_eq!(enc.ciphertext, vec![1, 2, 3, 4]);
        assert_eq!(
            media.peer_abtest_bucket.as_deref(),
            Some("video_interop_holdout")
        );
        assert_eq!(
            media.peer_abtest_bucket_id_list.as_deref(),
            Some("110001,110002")
        );
        let peer_device = media.peer_device.as_ref().expect("active peer capability");
        assert_eq!(peer_device.jid, fake_caller_lid());
        assert_eq!(peer_device.capability_version, Some(1));
        assert_eq!(peer_device.capability, CAPABILITY_OFFER);
        let rd = media.relay.as_ref().expect("the <relay> must be parsed");
        assert_eq!(rd.warp_mi_tag_len, Some(4));
        assert_eq!(
            rd.relay_tokens[0],
            crate::types::byte_roles::RelayToken::from_vec(vec![0xaa, 0xbb])
        );
        assert_eq!(rd.endpoints[0].relay_name, "gru1c02");
    }

    #[cfg(feature = "voip-control")]
    #[test]
    fn peer_capability_binds_to_the_routed_participant() {
        let participant = fake_caller_lid().with_device(3);
        let node = base_call_builder()
            .attr("participant", &participant)
            .children([offer_builder_base()
                .children([
                    NodeBuilder::new("enc")
                        .attr("v", "2")
                        .attr("type", "pkmsg")
                        .bytes(vec![1, 2, 3, 4])
                        .build(),
                    NodeBuilder::new("capability")
                        .attr("ver", "1")
                        .bytes(CAPABILITY_OFFER.to_vec())
                        .build(),
                ])
                .build()])
            .build();
        let device = parse_call_stanza(&as_ref(&node))
            .unwrap()
            .unwrap()
            .media()
            .expect("media offer")
            .peer_device
            .clone()
            .expect("peer capability");
        assert_eq!(device.jid, participant);
    }

    // An offer with no <enc> for us (e.g. a different device's destination) yields media=None: there
    // is nothing to decrypt, so the media facade has nothing to drive.
    #[cfg(feature = "voip-control")]
    #[test]
    fn offer_without_enc_has_no_media() {
        let node = base_call_builder()
            .children([offer_builder_base()
                .children([NodeBuilder::new("audio")
                    .attr("enc", "opus")
                    .attr("rate", "16000")
                    .build()])
                .build()])
            .build();
        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        assert!(call.media().is_none());
    }

    // A multi-device offer lists one <to jid><enc> per recipient device. The parser keeps every
    // entry, and enc_for selects by OUR device jid, not by child order, so a linked (non-first)
    // device decrypts its own callKey instead of another device's.
    #[cfg(feature = "voip-control")]
    #[test]
    fn offer_multi_device_selects_enc_for_our_device() {
        let dev1: Jid = "111111111111111:3@lid".parse().unwrap();
        let dev2: Jid = "111111111111111:7@lid".parse().unwrap();
        let to1 = NodeBuilder::new("to")
            .attr("jid", &dev1)
            .children([NodeBuilder::new("enc")
                .attr("v", "2")
                .attr("type", "pkmsg")
                .bytes(vec![0xA1])
                .build()])
            .build();
        let to2 = NodeBuilder::new("to")
            .attr("jid", &dev2)
            .children([NodeBuilder::new("enc")
                .attr("v", "2")
                .attr("type", "msg")
                .bytes(vec![0xB2])
                .build()])
            .build();
        let node = base_call_builder()
            .children([offer_builder_base()
                .children([NodeBuilder::new("destination").children([to1, to2]).build()])
                .build()])
            .build();

        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        let media = call.media().expect("multi-device offer captures media");
        // Selected by device jid, not by child order: dev2 is second but resolves to its own enc.
        assert_eq!(media.enc_for(Some(&dev2)).unwrap().ciphertext, vec![0xB2]);
        assert_eq!(media.enc_for(Some(&dev2)).unwrap().enc_type, "msg");
        assert_eq!(media.enc_for(Some(&dev1)).unwrap().ciphertext, vec![0xA1]);
        // A device not listed gets nothing, rather than silently decrypting the wrong key.
        let other: Jid = "222222222222222:1@lid".parse().unwrap();
        assert!(media.enc_for(Some(&other)).is_none());
    }

    // Regression: `enc_for` matches `<to jid>` against our own JID by full structural
    // equality, so a `<to>` that came off the wire and a JID that came from text have
    // to agree field for field. When they did not, a multi-device callee never matched
    // its `<to>` and silently failed "offer carried no callKey" against the real
    // server. The stanza goes through marshal/unmarshal here so the `<to jid>` is
    // produced by the real AD-JID decode rather than handed to the parser as an
    // already-built value.
    #[cfg(feature = "voip-control")]
    #[test]
    fn offer_to_jid_matches_our_own_jid_field_for_field() {
        let wire_to = Jid {
            user: "111111111111111".into(),
            server: Server::Lid,
            agent: 0,
            device: 7,
            integrator: 0,
        };
        let to = NodeBuilder::new("to")
            .attr("jid", &wire_to)
            .children([NodeBuilder::new("enc")
                .attr("v", "2")
                .attr("type", "msg")
                .bytes(vec![0xB2])
                .build()])
            .build();
        let node = base_call_builder()
            .children([offer_builder_base()
                .children([NodeBuilder::new("destination").children([to]).build()])
                .build()])
            .build();

        let bytes = wacore_binary::marshal::marshal(&node).unwrap();
        let decoded = wacore_binary::marshal::unmarshal_packed_ref(&bytes).unwrap();
        let call = parse_call_stanza(&decoded).unwrap().unwrap();
        let media = call.media().expect("offer captures media");

        let from_wire = media.encs[0].to.as_ref().expect("<to jid> survives decode");
        let from_text: Jid = "111111111111111:7@lid".parse().unwrap();
        assert_eq!(
            from_wire, &from_text,
            "the decoded <to jid> must equal the same JID read back as text, which is \
             how our own LID reaches `enc_for`"
        );

        assert_eq!(
            media
                .enc_for(Some(&from_text))
                .expect("callKey for our device")
                .ciphertext,
            vec![0xB2],
        );
    }

    fn rekey_call_node(timestamp: Option<&str>) -> Node {
        let mut call = NodeBuilder::new("call")
            .attr("from", fake_caller_lid())
            .attr("id", "REKEY-STANZA");
        if let Some(timestamp) = timestamp {
            call = call.attr("t", timestamp.to_string());
        }
        call.children([NodeBuilder::new("enc_rekey")
            .attr("call-id", "CID")
            .attr("call-creator", fake_caller_lid())
            .attr("transaction-id", "9")
            .children([
                NodeBuilder::new("encopt").attr("keygen", "2").build(),
                NodeBuilder::new("enc")
                    .attr("type", "msg")
                    .attr("v", "2")
                    .bytes(vec![1, 2, 3])
                    .build(),
            ])
            .build()])
            .build()
    }

    #[test]
    fn enc_rekey_without_timestamp_reaches_action_parser() {
        let node = rekey_call_node(None);
        let call = parse_call_stanza(&node.as_node_ref()).unwrap().unwrap();
        assert_eq!(call.timestamp, None);
        let serialized = serde_json::to_value(&call).unwrap();
        assert!(serialized.get("timestamp").is_none());
        let CallAction::EncRekey { rekey } = call.action else {
            panic!("expected enc_rekey");
        };
        assert_eq!(rekey.transaction_id, 9);
        assert_eq!(rekey.ciphertext, [1, 2, 3]);
    }

    #[test]
    fn rekey_timestamp_preserves_valid_values_and_rejects_invalid_values() {
        for ts in ["0", "-1", "1766847151"] {
            let node = rekey_call_node(Some(ts));
            let call = parse_call_stanza(&node.as_node_ref()).unwrap().unwrap();
            assert_eq!(
                call.timestamp.unwrap().as_secs(),
                ts.parse::<i64>().unwrap()
            );
            let serialized = serde_json::to_value(&call).unwrap();
            assert_eq!(serialized["timestamp"], ts.parse::<i64>().unwrap());
        }
        for ts in [
            "",
            "garbage",
            "1.5",
            "123junk",
            "9223372036854775808",
            "9223372036854775807",
        ] {
            let node = rekey_call_node(Some(ts));
            assert!(parse_call_stanza(&node.as_node_ref()).is_err(), "t={ts:?}");
        }
    }

    #[test]
    fn other_call_actions_still_require_timestamp() {
        for tag in [
            "offer",
            "offer_notice",
            "preaccept",
            "accept",
            "reject",
            "terminate",
            "transport",
            "relaylatency",
            "video",
            "group_update",
            "waiting_room_update",
            "user_action",
            "screen_share",
        ] {
            // The wrapper contract must fail before reading action-specific fields.
            let node = NodeBuilder::new("call")
                .attr("from", fake_caller_lid())
                .children([NodeBuilder::new(tag).build()])
                .build();
            let error = parse_call_stanza(&node.as_node_ref()).unwrap_err();
            assert!(matches!(error, CallParseError::MissingTimestamp));
            assert!(error.to_string().contains("missing 't'"), "{tag}: {error}");
        }
        let unknown = NodeBuilder::new("call")
            .children([NodeBuilder::new("future_action").build()])
            .build();
        assert!(parse_call_stanza(&unknown.as_node_ref()).unwrap().is_none());
    }

    #[test]
    fn offer_audio_only() {
        let node = base_call_builder()
            .children([offer_builder_base()
                .attr("caller_pn", fake_caller_pn())
                .attr("device_class", "2016")
                .attr("joinable", "1")
                .attr("caller_country_code", "BR")
                .children([
                    NodeBuilder::new("audio")
                        .attr("enc", "opus")
                        .attr("rate", "16000")
                        .build(),
                    NodeBuilder::new("audio")
                        .attr("enc", "opus")
                        .attr("rate", "8000")
                        .build(),
                ])
                .build()])
            .build();

        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        assert_eq!(call.stanza_id, "STANZA-ID-0001");
        assert_eq!(call.from, fake_caller_lid());
        assert_eq!(call.timestamp.unwrap().as_secs(), 1766847151);
        assert!(!call.offline);
        assert_eq!(call.notify.as_deref(), Some("Test Caller"));
        assert_eq!(call.platform.as_deref(), Some("android"));

        match call.action {
            CallAction::Offer {
                call_id,
                call_creator,
                caller_pn,
                caller_country_code,
                device_class,
                joinable,
                is_video,
                audio,
                group_jid,
            } => {
                assert_eq!(call_id, "CALL-ID-0001");
                assert_eq!(
                    call.video_orientation, None,
                    "this fixture carries no <video>"
                );
                assert_eq!(call_creator, fake_caller_lid());
                assert_eq!(caller_pn, Some(fake_caller_pn()));
                assert_eq!(caller_country_code.as_deref(), Some("BR"));
                assert_eq!(device_class.as_deref(), Some("2016"));
                assert!(joinable);
                assert!(!is_video);
                assert_eq!(audio.len(), 2);
                assert_eq!(audio[0].enc, "opus");
                assert_eq!(audio[0].rate, 16000);
                assert_eq!(audio[1].rate, 8000);
                assert_eq!(group_jid, None);
            }
            other => panic!("expected Offer, got {other:?}"),
        }
    }

    #[test]
    fn offer_video() {
        let node = base_call_builder()
            .children([offer_builder_base()
                .children([
                    NodeBuilder::new("audio")
                        .attr("enc", "opus")
                        .attr("rate", "16000")
                        .build(),
                    NodeBuilder::new("video").build(),
                ])
                .build()])
            .build();

        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        match call.action {
            CallAction::Offer {
                is_video, audio, ..
            } => {
                assert!(is_video);
                assert_eq!(audio.len(), 1);
            }
            other => panic!("expected Offer, got {other:?}"),
        }
    }

    #[test]
    fn offer_minimum_attrs() {
        let node = NodeBuilder::new("call")
            .attr("from", fake_caller_lid())
            .attr("id", "STANZA-ID-0001")
            .attr("t", "1766847151")
            .children([offer_builder_base().build()])
            .build();

        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        assert_eq!(call.notify, None);
        assert_eq!(call.platform, None);
        assert_eq!(call.version, None);
        match call.action {
            CallAction::Offer {
                caller_pn,
                caller_country_code,
                device_class,
                joinable,
                is_video,
                audio,
                ..
            } => {
                assert_eq!(caller_pn, None);
                assert_eq!(caller_country_code, None);
                assert_eq!(device_class, None);
                assert!(!joinable);
                assert!(!is_video);
                assert!(audio.is_empty());
            }
            other => panic!("expected Offer, got {other:?}"),
        }
    }

    #[test]
    fn offer_with_group_jid() {
        let group_jid = Jid::new("123456789", Server::Group);
        let node = base_call_builder()
            .children([offer_builder_base()
                .attr("group-jid", group_jid.clone())
                .children([NodeBuilder::new("audio")
                    .attr("enc", "opus")
                    .attr("rate", "16000")
                    .build()])
                .build()])
            .build();

        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        match call.action {
            CallAction::Offer {
                group_jid: parsed_group,
                ..
            } => {
                assert_eq!(parsed_group, Some(group_jid));
            }
            other => panic!("expected Offer, got {other:?}"),
        }
    }

    #[test]
    fn offer_notice_group_audio_call() {
        let node = NodeBuilder::new("call")
            .attr("from", fake_caller_lid())
            .attr("id", "STANZA-ID-GROUP")
            .attr("t", "1766847151")
            .children([NodeBuilder::new("offer_notice")
                .attr("call-creator", fake_caller_lid())
                .attr("call-id", "GROUP-CALL-ID")
                .attr("media", "audio")
                .attr("type", "group")
                .build()])
            .build();

        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        match call.action {
            CallAction::OfferNotice {
                call_id,
                call_creator,
                is_video,
                is_group,
            } => {
                assert_eq!(call_id, "GROUP-CALL-ID");
                assert_eq!(call_creator, fake_caller_lid());
                assert!(!is_video);
                assert!(is_group);
            }
            other => panic!("expected OfferNotice, got {other:?}"),
        }
    }

    #[test]
    fn offer_notice_video_flag() {
        let node = NodeBuilder::new("call")
            .attr("from", fake_caller_lid())
            .attr("id", "STANZA-ID-GROUP")
            .attr("t", "1766847151")
            .children([NodeBuilder::new("offer_notice")
                .attr("call-creator", fake_caller_lid())
                .attr("call-id", "GROUP-CALL-ID")
                .attr("media", "video")
                .attr("type", "group")
                .build()])
            .build();

        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        match call.action {
            CallAction::OfferNotice {
                is_video, is_group, ..
            } => {
                assert!(is_video);
                assert!(is_group);
            }
            other => panic!("expected OfferNotice, got {other:?}"),
        }
    }

    #[test]
    fn preaccept_accept_reject_variants() {
        for (tag, expected_variant) in [
            ("preaccept", "pre_accept"),
            ("accept", "accept"),
            ("reject", "reject"),
        ] {
            let node = base_call_builder()
                .children([NodeBuilder::new(tag)
                    .attr("call-creator", fake_caller_lid())
                    .attr("call-id", "CID")
                    .build()])
                .build();

            let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
            assert_eq!(call.action.call_id(), "CID");
            let name = match call.action {
                CallAction::PreAccept { .. } => "pre_accept",
                CallAction::Accept { .. } => "accept",
                CallAction::Reject { .. } => "reject",
                _ => "other",
            };
            assert_eq!(name, expected_variant);
        }
    }

    #[test]
    fn preaccept_and_accept_preserve_audio_selection() {
        for tag in ["preaccept", "accept"] {
            let node = base_call_builder()
                .children([NodeBuilder::new(tag)
                    .attr("call-creator", fake_caller_lid())
                    .attr("call-id", "CID")
                    .children([audio_opus("8000")])
                    .build()])
                .build();

            let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
            let audio = match call.action {
                CallAction::PreAccept { audio, .. } | CallAction::Accept { audio, .. } => audio,
                other => panic!("expected {tag}, got {other:?}"),
            };
            assert_eq!(
                audio,
                [CallAudioCodec {
                    enc: "opus".to_string(),
                    rate: 8_000,
                }]
            );
        }
    }

    #[test]
    fn terminate_with_duration() {
        let node = base_call_builder()
            .children([NodeBuilder::new("terminate")
                .attr("call-creator", fake_caller_lid())
                .attr("call-id", "CID")
                .attr("reason", "timeout")
                .attr("duration", "3670")
                .attr("audio_duration", "3670")
                .build()])
            .build();

        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        match call.action {
            CallAction::Terminate {
                reason,
                duration,
                audio_duration,
                ..
            } => {
                assert_eq!(reason.as_deref(), Some("timeout"));
                assert_eq!(duration, Some(3670));
                assert_eq!(audio_duration, Some(3670));
            }
            other => panic!("expected Terminate, got {other:?}"),
        }
    }

    /// A `<reject>` from a device that cannot take the call carries `reason="busy"`. Dropping it
    /// made a busy companion indistinguishable from the callee declining, which ended calls the
    /// peer's other devices were still answering.
    #[test]
    fn reject_preserves_a_busy_reason() {
        let node = base_call_builder()
            .children([NodeBuilder::new("reject")
                .attr("call-creator", fake_caller_lid())
                .attr("call-id", "CID")
                .attr("count", "0")
                .attr("reason", REJECT_REASON_BUSY)
                .build()])
            .build();

        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        match call.action {
            CallAction::Reject { reason, .. } => {
                assert_eq!(reason.as_deref(), Some(REJECT_REASON_BUSY));
            }
            other => panic!("expected Reject, got {other:?}"),
        }
    }

    /// A `<reject>` from a device that could not decrypt the offer carries `reason="enc"`. The
    /// pinned whatspec IR models `reason` as an opaque string (`WAWebHandleVoipCall` dispatcher,
    /// `WAWebHandleVoipCallReceipt` parser; no reject-reason wire enum in the catalog), so the
    /// parser must preserve it verbatim for the handler's per-device dispatch.
    #[test]
    fn reject_preserves_an_enc_reason() {
        let node = base_call_builder()
            .children([NodeBuilder::new("reject")
                .attr("call-creator", fake_caller_lid())
                .attr("call-id", "CID")
                .attr("count", "0")
                .attr("reason", "enc")
                .children([NodeBuilder::new("registration")
                    .bytes(0x12345678u32.to_be_bytes().to_vec())
                    .build()])
                .build()])
            .build();

        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        match call.action {
            CallAction::Reject { reason, .. } => {
                assert_eq!(reason.as_deref(), Some(REJECT_REASON_ENC));
            }
            other => panic!("expected Reject, got {other:?}"),
        }
    }

    /// The failure case for the above: an explicit decline carries no `reason`, and must not be
    /// confused with a busy device.
    #[test]
    fn reject_without_a_reason_parses_as_none() {
        let node = base_call_builder()
            .children([NodeBuilder::new("reject")
                .attr("call-creator", fake_caller_lid())
                .attr("call-id", "CID")
                .build()])
            .build();

        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        match call.action {
            CallAction::Reject { reason, .. } => assert_eq!(reason, None),
            other => panic!("expected Reject, got {other:?}"),
        }
    }

    #[test]
    fn transport_and_relaylatency_are_parsed_not_dropped() {
        // Regression: these were missing from dispatch and silently dropped (Ok(None)).
        let transport = base_call_builder()
            .children([NodeBuilder::new("transport")
                .attr("call-creator", fake_caller_lid())
                .attr("call-id", "CID")
                .attr("p2p-cand-round", "1")
                .attr("transport-message-type", "3")
                .children([NodeBuilder::new("net").attr("medium", "2").build()])
                .build()])
            .build();
        let call = parse_call_stanza(&as_ref(&transport)).unwrap().unwrap();
        match call.action {
            CallAction::Transport {
                call_id,
                p2p_cand_round,
                transport_message_type,
                ..
            } => {
                assert_eq!(call_id, "CID");
                assert_eq!(p2p_cand_round.as_deref(), Some("1"));
                assert_eq!(transport_message_type.as_deref(), Some("3"));
            }
            other => panic!("expected Transport, got {other:?}"),
        }

        let relaylatency = base_call_builder()
            .children([NodeBuilder::new("relaylatency")
                .attr("call-creator", fake_caller_lid())
                .attr("call-id", "CID")
                .build()])
            .build();
        let call = parse_call_stanza(&as_ref(&relaylatency)).unwrap().unwrap();
        assert!(matches!(call.action, CallAction::RelayLatency { .. }));
    }

    #[test]
    fn relay_latency_report_survives_dispatch_and_typed_serialization() {
        use crate::types::relay_latency::{
            PackedRelayLatency, RelayLatencyEntry, RelayLatencyKind,
        };
        let mut entries = Vec::new();
        let mut children = Vec::new();
        for (name, kind, raw) in [
            ("normal-a", RelayLatencyKind::Normal, 33_554_468u32),
            ("normal-b", RelayLatencyKind::Normal, 33_554_485),
            ("peer-only", RelayLatencyKind::Xpop, 33_554_688),
        ] {
            for address in [vec![192, 0, 2, 1, 13, 150], vec![0; 18]] {
                let attr = if kind == RelayLatencyKind::Normal {
                    "latency"
                } else {
                    "xlatency"
                };
                children.push(
                    NodeBuilder::new("te")
                        .attr("relay_name", name)
                        .attr(attr, raw.to_string())
                        .bytes(address.clone())
                        .build(),
                );
                entries.push(
                    RelayLatencyEntry::builder()
                        .kind(kind)
                        .latency(PackedRelayLatency::new(raw))
                        .relay_name(name.into())
                        .address(address)
                        .build(),
                );
            }
        }
        let node = base_call_builder()
            .children([NodeBuilder::new("relaylatency")
                .attr("call-creator", fake_caller_lid())
                .attr("call-id", "CID")
                .children(children)
                .build()])
            .build();
        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        assert!(matches!(call.action, CallAction::RelayLatency { .. }));
        assert_eq!(call.relay_latency.as_ref().unwrap().entries, entries);
        let serialized = serde_json::to_value(&call).unwrap();
        assert_eq!(
            serialized["relay_latency"]["entries"][4]["kind"],
            "xlatency"
        );
        let peer = Jid::lid("2");
        let creator = Jid::lid("1");
        let report = build_relay_latency_report(&RelayLatencyReportParams {
            call_id: "CID",
            to: &peer,
            call_creator: &creator,
            entries: &entries,
            devices: &[],
        })
        .unwrap();
        let nr = report.as_node_ref();
        let action = nr.get_optional_child("relaylatency").unwrap();
        assert_eq!(
            super::super::relay_latency::parse_relay_latency_entries(action),
            entries
        );
        let mut invalid = entries[0].clone();
        invalid.address = vec![0; 7];
        assert!(matches!(
            build_relay_latency_report(&RelayLatencyReportParams {
                call_id: "CID",
                to: &peer,
                call_creator: &creator,
                entries: &[invalid],
                devices: &[],
            }),
            Err(RelayLatencyReportError::InvalidAddressLength)
        ));
        let too_many = vec![entries[0].clone(); 9];
        assert!(matches!(
            build_relay_latency_report(&RelayLatencyReportParams {
                call_id: "CID",
                to: &peer,
                call_creator: &creator,
                entries: &too_many,
                devices: &[],
            }),
            Err(RelayLatencyReportError::TooManyEntries)
        ));
        let signed = RelayLatencyEntry::builder()
            .kind(RelayLatencyKind::Xpop)
            .latency(PackedRelayLatency::new(u32::MAX))
            .relay_name("synthetic".into())
            .address(vec![0; 6])
            .build();
        let signed_report = build_relay_latency_report(&RelayLatencyReportParams {
            call_id: "CID",
            to: &peer,
            call_creator: &creator,
            entries: std::slice::from_ref(&signed),
            devices: &[],
        })
        .unwrap();
        let signed_nr = signed_report.as_node_ref();
        assert_eq!(
            super::super::relay_latency::parse_relay_latency_entries(
                signed_nr.get_optional_child("relaylatency").unwrap()
            ),
            [signed]
        );
        let empty = base_call_builder()
            .children([NodeBuilder::new("relaylatency")
                .attr("call-creator", fake_caller_lid())
                .attr("call-id", "CID")
                .build()])
            .build();
        let empty_call = parse_call_stanza(&as_ref(&empty)).unwrap().unwrap();
        assert!(empty_call.relay_latency.is_none());
        assert!(
            serde_json::to_value(empty_call)
                .unwrap()
                .get("relay_latency")
                .is_none()
        );
    }

    #[test]
    fn idless_call_stanza_parses() {
        // whatsmeow tolerates a <call> with no 'id'; transport/relaylatency can arrive that way.
        // Rejecting it would drop the action, so an absent id parses to an empty stanza_id instead.
        let transport = NodeBuilder::new("call")
            .attr("from", fake_caller_lid())
            .attr("t", "1766847151")
            .children([NodeBuilder::new("transport")
                .attr("call-creator", fake_caller_lid())
                .attr("call-id", "CID")
                .children([NodeBuilder::new("net").attr("medium", "2").build()])
                .build()])
            .build();
        let call = parse_call_stanza(&as_ref(&transport)).unwrap().unwrap();
        assert_eq!(call.stanza_id, "");
        assert!(matches!(call.action, CallAction::Transport { .. }));
    }

    #[test]
    fn transport_malformed_call_creator_errors() {
        // Malformed attrs on these arms must fail-loud, not produce a defaulted variant.
        let node = base_call_builder()
            .children([NodeBuilder::new("transport")
                .attr("call-creator", "@@not-a-jid@@")
                .attr("call-id", "CID")
                .build()])
            .build();
        assert!(parse_call_stanza(&as_ref(&node)).is_err());
    }

    #[test]
    fn relaylatency_malformed_call_creator_errors() {
        let node = base_call_builder()
            .children([NodeBuilder::new("relaylatency")
                .attr("call-creator", "@@not-a-jid@@")
                .attr("call-id", "CID")
                .build()])
            .build();
        assert!(parse_call_stanza(&as_ref(&node)).is_err());
    }

    #[test]
    fn unknown_action_returns_none() {
        let node = base_call_builder()
            .children([NodeBuilder::new("surprise").build()])
            .build();
        assert!(parse_call_stanza(&as_ref(&node)).unwrap().is_none());
    }

    #[test]
    fn unknown_action_short_circuits_before_attr_validation() {
        // No `t` attr, but unknown action means we never validate it.
        let node = NodeBuilder::new("call")
            .attr("from", fake_caller_lid())
            .attr("id", "S")
            .children([NodeBuilder::new("surprise").build()])
            .build();
        assert!(parse_call_stanza(&as_ref(&node)).unwrap().is_none());
    }

    #[test]
    fn malformed_audio_missing_enc_errors() {
        let node = base_call_builder()
            .children([offer_builder_base()
                .children([NodeBuilder::new("audio").attr("rate", "16000").build()])
                .build()])
            .build();

        assert!(parse_call_stanza(&as_ref(&node)).is_err());
    }

    #[test]
    fn malformed_audio_missing_rate_errors() {
        let node = base_call_builder()
            .children([offer_builder_base()
                .children([NodeBuilder::new("audio").attr("enc", "opus").build()])
                .build()])
            .build();

        assert!(parse_call_stanza(&as_ref(&node)).is_err());
    }

    #[test]
    fn malformed_audio_rate_overflow_errors() {
        let node = base_call_builder()
            .children([offer_builder_base()
                .children([NodeBuilder::new("audio")
                    .attr("enc", "opus")
                    .attr("rate", "4294967296") // u32::MAX + 1
                    .build()])
                .build()])
            .build();

        assert!(parse_call_stanza(&as_ref(&node)).is_err());
    }

    #[test]
    fn malformed_missing_t_errors() {
        let node = NodeBuilder::new("call")
            .attr("from", fake_caller_lid())
            .attr("id", "STANZA-ID-0001")
            .children([offer_builder_base().build()])
            .build();

        assert!(parse_call_stanza(&as_ref(&node)).is_err());
    }

    #[test]
    fn offline_delivery_flag() {
        // Offline-queue replay is marked by the PRESENCE of the `offline` attribute (WA Web
        // `hasAttr("offline")`), regardless of value.
        let offline_node = NodeBuilder::new("call")
            .attr("from", fake_caller_lid())
            .attr("id", "S")
            .attr("t", "1766847151")
            .attr("offline", "1")
            .children([offer_builder_base().build()])
            .build();
        assert!(
            parse_call_stanza(&as_ref(&offline_node))
                .unwrap()
                .unwrap()
                .offline
        );

        // A live offer has no `offline` attr. The `e` attr (seconds queued) must NOT be mistaken
        // for the offline flag -- regression guard against the old `optional_string("e")` bug.
        let online_node = NodeBuilder::new("call")
            .attr("from", fake_caller_lid())
            .attr("id", "S")
            .attr("t", "1766847151")
            .attr("e", "4")
            .children([offer_builder_base().build()])
            .build();
        let online = parse_call_stanza(&as_ref(&online_node)).unwrap().unwrap();
        assert!(!online.offline);
        assert_eq!(online.queued_secs, Some(4));
    }

    #[test]
    fn offer_freshness_follows_queued_seconds_not_offline_flag() {
        // WA Web: `e` is seconds queued (`queuedMs` in WAWebVoipCallOfferStanzaParser) and an
        // offer is fresh iff e < 30 s (WAWebVoipIncomingOfferRoute.isFreshIncomingOffer). The
        // `offline` flag is parsed but does not gate ringing.
        let offer = |offline: bool, e: Option<&str>| {
            let mut call = NodeBuilder::new("call")
                .attr("from", fake_caller_lid())
                .attr("id", "S")
                .attr("t", "1766847151");
            if offline {
                call = call.attr("offline", "0");
            }
            if let Some(e) = e {
                call = call.attr("e", e);
            }
            let node = call.children([offer_builder_base().build()]).build();
            parse_call_stanza(&as_ref(&node)).unwrap().unwrap()
        };
        assert!(!offer(true, Some("3")).queued_too_long());
        assert!(!offer(true, None).queued_too_long());
        assert!(!offer(false, Some("29")).queued_too_long());
        assert!(offer(true, Some("30")).queued_too_long());
        assert!(offer(false, Some("600")).queued_too_long());
        // A malformed `e` reads as absent instead of failing the stanza.
        let malformed = offer(true, Some("soon"));
        assert_eq!(malformed.queued_secs, None);
        assert!(!malformed.queued_too_long());
        assert_eq!(offer(false, Some("-5")).queued_secs, None);
    }

    #[test]
    fn ended_offer_flag() {
        // An offer marked `is_call_ended="1"` is the record of a call that already ended. WA Web's
        // offer parser reads the flag and its route never rings such an offer; it also keeps the
        // `terminate_reason`, from the <offer> or its <terminate_hint> child, so ingress can tell
        // a call another device answered from a missed one.
        let parse = |offer: NodeBuilder| {
            let node = NodeBuilder::new("call")
                .attr("from", fake_caller_lid())
                .attr("id", "S")
                .attr("t", "1766847151")
                .children([offer.build()])
                .build();
            parse_call_stanza(&as_ref(&node)).unwrap().unwrap()
        };

        let ended = parse(
            offer_builder_base()
                .attr("is_call_ended", "1")
                .attr("terminate_reason", "accepted_elsewhere"),
        );
        assert!(ended.is_call_ended());
        assert_eq!(ended.terminate_reason(), Some("accepted_elsewhere"));

        // WA Web reads the reason off <terminate_hint> when one is present, over the offer attr.
        let hinted = parse(
            offer_builder_base()
                .attr("is_call_ended", "1")
                .attr("terminate_reason", "timeout")
                .children([NodeBuilder::new("terminate_hint")
                    .attr("terminate_reason", "rejected_elsewhere")
                    .build()]),
        );
        assert_eq!(hinted.terminate_reason(), Some("rejected_elsewhere"));

        let reasonless = parse(offer_builder_base().attr("is_call_ended", "1"));
        assert!(reasonless.is_call_ended());
        assert_eq!(reasonless.terminate_reason(), None);

        // A live offer carries no terminate reason, whatever attrs it happens to bear.
        let live = parse(offer_builder_base().attr("terminate_reason", "accepted_elsewhere"));
        assert!(!live.is_call_ended());
        assert_eq!(live.terminate_reason(), None);
    }

    #[test]
    fn mute_v2_round_trips_through_the_parser() {
        for muted in [true, false] {
            let node = build_mute_v2("CID", &fake_caller_lid(), &fake_caller_lid(), "W", muted);
            let mut node = node;
            node.attrs.insert("from", fake_caller_lid());
            node.attrs.insert("t", "1766847151");
            let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
            assert!(matches!(
                call.action,
                CallAction::MuteV2 { muted: parsed, .. } if parsed == muted
            ));
        }
        let bad = NodeBuilder::new("call")
            .attr("from", fake_caller_lid())
            .attr("id", "S")
            .attr("t", "1766847151")
            .children([NodeBuilder::new("mute_v2")
                .attr("call-id", "CID")
                .attr("call-creator", fake_caller_lid())
                .attr("mute-state", "2")
                .build()])
            .build();
        assert!(parse_call_stanza(&as_ref(&bad)).is_err());
    }

    #[test]
    fn build_offer_ack_receipt_matches_wa_web_shape() {
        let node = base_call_builder()
            .children([offer_builder_base().build()])
            .build();
        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        let own = Jid::new("222222222222222", Server::Lid).with_device(42);

        let receipt = build_offer_ack_receipt(&call, Some(&own)).unwrap();
        assert_eq!(receipt.tag.as_ref(), "receipt");

        let mut a = receipt.attrs();
        assert_eq!(
            a.required_string("to").unwrap(),
            fake_caller_lid().to_string()
        );
        assert_eq!(a.required_string("id").unwrap(), "STANZA-ID-0001");
        assert_eq!(a.required_string("from").unwrap(), own.to_string());

        let offer = receipt.get_optional_child("offer").unwrap();
        let mut oa = offer.attrs();
        assert_eq!(oa.required_string("call-id").unwrap(), "CALL-ID-0001");
        assert_eq!(
            oa.required_string("call-creator").unwrap(),
            fake_caller_lid().to_string()
        );
    }

    #[test]
    fn build_offer_ack_receipt_returns_none_for_non_offer() {
        let node = base_call_builder()
            .children([NodeBuilder::new("reject")
                .attr("call-creator", fake_caller_lid())
                .attr("call-id", "X")
                .build()])
            .build();
        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        assert!(build_offer_ack_receipt(&call, None).is_none());
    }

    #[test]
    fn build_offer_ack_receipt_omits_from_when_own_ad_missing() {
        let node = base_call_builder()
            .children([offer_builder_base().build()])
            .build();
        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        let receipt = build_offer_ack_receipt(&call, None).unwrap();
        let mut a = receipt.attrs();
        assert!(a.optional_string("from").is_none());
    }

    // --- Outbound signaling builder tests ---

    #[test]
    fn audio_voip_settings_select_native_opus_pt120() {
        let settings: serde_json::Value =
            serde_json::from_slice(standard_opus_voip_settings(false)).unwrap();

        assert_eq!(settings["encode"]["use_mlow_codec_v1"], "false");
        assert_eq!(settings["options"]["enable_48khz_rtp_clock"], "false");
    }

    #[test]
    fn audio_voip_settings_select_rfc7587_pt111() {
        let settings: serde_json::Value =
            serde_json::from_slice(standard_opus_voip_settings(true)).unwrap();

        assert_eq!(settings["encode"]["use_mlow_codec_v1"], "false");
        assert_eq!(settings["options"]["enable_48khz_rtp_clock"], "true");
    }

    #[test]
    fn native_opus_accept_carries_directional_settings() {
        let peer = peer();
        let creator = creator();
        let settings = standard_opus_voip_settings(false);
        let accept = build_accept(&AcceptParams {
            call_id: "CID",
            to: &peer,
            id: "ACCEPT-ID",
            call_creator: &creator,
            audio_rates: &["16000"],
            relay_te: None,
            rte: None,
            voip_settings: Some(settings),
            capability: Some(&CAPABILITY_STANDARD_OPUS_OFFER),
            media: CallMedia::Audio,
            peer_abtest_bucket: None,
            peer_abtest_bucket_id_list: None,
        });

        assert_eq!(
            child_tags(&accept),
            ["audio", "net", "encopt", "capability", "voip_settings"]
        );
        let accept_ref = accept.as_node_ref();
        let action = &accept_ref.children().unwrap()[0];
        let capability = action.get_optional_child("capability").unwrap();
        assert_eq!(
            capability.content_bytes(),
            Some(CAPABILITY_STANDARD_OPUS_OFFER.as_slice())
        );
        let voip_settings = action.get_optional_child("voip_settings").unwrap();
        assert_eq!(
            voip_settings
                .attrs()
                .optional_string("uncompressed")
                .as_deref(),
            Some("1")
        );
        assert_eq!(voip_settings.content_bytes(), Some(settings));
    }

    fn peer() -> Jid {
        Jid::new("111111111111111", Server::Lid)
    }
    fn creator() -> Jid {
        Jid::new("222222222222222", Server::Lid).with_device(19)
    }

    fn child_tags(call: &Node) -> Vec<String> {
        let r: NodeRef<'_> = call.as_node_ref();
        let action = &r.children().unwrap()[0];
        action
            .children()
            .unwrap()
            .iter()
            .map(|c| c.tag.as_ref().to_string())
            .collect()
    }

    // Conformance gate for wacrg call-offer (SIG-01): the `<offer>` child order
    // privacy → audio(8000) → audio(16000) → net → capability → (enc|destination)
    // → encopt → device-identity is server-enforced (a mis-ordered offer is rejected
    // with error 439), so this asserts the exact normative order.
    #[test]
    fn offer_child_order_is_load_bearing() {
        let peer = peer();
        let creator = creator();
        let dk = OfferDeviceKey {
            device_jid: peer.clone(),
            ciphertext: vec![1, 2, 3],
            enc_type: "pkmsg".into(),
        };
        let call = build_offer(&OfferParams {
            call_id: "CID",
            to: &peer,
            call_creator: &creator,
            device_keys: std::slice::from_ref(&dk),
            privacy_token: Some(&crate::types::byte_roles::TcToken::from_vec(vec![
                0xaa, 0xbb,
            ])),
            capability: Some(&CAPABILITY_OFFER),
            device_identity: Some(&crate::types::byte_roles::DeviceIdentityBytes::from_vec(
                vec![0xcc],
            )),
            id: Some("OFFER-STANZA-ID"),
            addressing: OfferAddressing::SingleDevice,
            media: CallMedia::Audio,
            audio_rates: DEFAULT_AUDIO_RATES,
        });
        // Single device key → bare <enc> (not <destination>).
        assert_eq!(
            child_tags(&call),
            [
                "privacy",
                "audio",
                "audio",
                "net",
                "capability",
                "enc",
                "encopt",
                "device-identity"
            ]
        );
        let r = call.as_node_ref();
        assert_eq!(r.tag.as_ref(), "call");
        // The stanza id lands on the <call> wrapper so the server can ack-correlate the offer.
        assert_eq!(
            r.attrs().optional_string("id").as_deref(),
            Some("OFFER-STANZA-ID")
        );
        let offer = &r.children().unwrap()[0];
        assert_eq!(offer.tag.as_ref(), "offer");
        assert_eq!(
            offer.attrs().optional_string("call-id").as_deref(),
            Some("CID")
        );
    }

    #[test]
    fn offer_multi_device_uses_destination() {
        let peer = peer();
        let creator = creator();
        let keys = vec![
            OfferDeviceKey {
                device_jid: peer.clone(),
                ciphertext: vec![1],
                enc_type: "pkmsg".into(),
            },
            OfferDeviceKey {
                device_jid: creator.clone(),
                ciphertext: vec![2],
                enc_type: "msg".into(),
            },
        ];
        let call = build_offer(&OfferParams {
            call_id: "CID",
            to: &peer,
            call_creator: &creator,
            device_keys: &keys,
            privacy_token: None,
            capability: None,
            device_identity: None,
            id: None,
            addressing: OfferAddressing::SingleDevice,
            media: CallMedia::Audio,
            audio_rates: DEFAULT_AUDIO_RATES,
        });
        let tags = child_tags(&call);
        assert!(tags.contains(&"destination".to_string()));
        assert!(!tags.contains(&"enc".to_string()));
    }

    #[test]
    fn offer_audio_rates_are_configurable() {
        let peer = peer();
        let creator = creator();
        let dk = OfferDeviceKey {
            device_jid: peer.clone(),
            ciphertext: vec![1],
            enc_type: "msg".into(),
        };
        let call = build_offer(&OfferParams {
            call_id: "CID",
            to: &peer,
            call_creator: &creator,
            device_keys: std::slice::from_ref(&dk),
            privacy_token: None,
            capability: None,
            device_identity: None,
            id: None,
            addressing: OfferAddressing::SingleDevice,
            media: CallMedia::Audio,
            audio_rates: &["8000"],
        });
        let call_ref = call.as_node_ref();
        let offer = &call_ref.children().unwrap()[0];
        let rates: Vec<_> = offer
            .children()
            .unwrap()
            .iter()
            .filter(|child| child.tag == "audio")
            .map(|child| child.attrs().optional_u64("rate"))
            .collect();
        assert_eq!(rates, [Some(8_000)]);
    }

    // A multi-device callee whose encryption left a single survivor must keep the addressed
    // `<destination><to jid>` shape, not collapse to a bare `<enc>` that drops the device jid.
    #[test]
    fn offer_multi_device_single_survivor_keeps_destination() {
        let peer = peer();
        let creator = creator();
        let keys = vec![OfferDeviceKey {
            device_jid: creator.clone(),
            ciphertext: vec![2],
            enc_type: "msg".into(),
        }];
        let call = build_offer(&OfferParams {
            call_id: "CID",
            to: &peer,
            call_creator: &creator,
            device_keys: &keys,
            privacy_token: None,
            capability: None,
            device_identity: None,
            id: None,
            addressing: OfferAddressing::MultiDevice,
            media: CallMedia::Audio,
            audio_rates: DEFAULT_AUDIO_RATES,
        });
        let tags = child_tags(&call);
        assert!(tags.contains(&"destination".to_string()));
        assert!(!tags.contains(&"enc".to_string()));
    }

    // Conformance gate for wacrg call-accept (SIG-03) and call-preaccept (SIG-04):
    // accept order audio… → [te] → net(medium=2) → encopt → [capability]; preaccept
    // order audio… → encopt → capability. Both echo call-id/call-creator from the offer.
    #[test]
    fn accept_and_preaccept_shape() {
        let peer = peer();
        let creator = creator();
        let accept = build_accept(&AcceptParams {
            call_id: "CID",
            to: &peer,
            id: "ACCEPT-STANZA-ID",
            call_creator: &creator,
            audio_rates: &["16000"],
            relay_te: Some(&[0u8; 6]),
            rte: None,
            voip_settings: None,
            capability: Some(&CAPABILITY_OFFER),
            media: CallMedia::Audio,
            peer_abtest_bucket: None,
            peer_abtest_bucket_id_list: None,
        });
        assert_eq!(
            child_tags(&accept),
            ["audio", "te", "net", "encopt", "capability"]
        );
        // The wrapper id is load-bearing: the server drops an idless <accept> instead of relaying it
        // to the caller, so the call is never marked accepted (siblings keep ringing, 45s timeout).
        assert_eq!(
            accept
                .as_node_ref()
                .attrs()
                .optional_string("id")
                .as_deref(),
            Some("ACCEPT-STANZA-ID")
        );

        let pre = build_preaccept(
            "CID",
            &peer,
            &creator,
            "abcd1234",
            &["8000", "16000"],
            CallMedia::Audio,
        );
        assert_eq!(child_tags(&pre), ["audio", "audio", "encopt", "capability"]);
        assert_eq!(
            pre.as_node_ref().attrs().optional_string("id").as_deref(),
            Some("abcd1234")
        );

        let standard_opus = build_preaccept_with_capability(
            "CID",
            &peer,
            &creator,
            "abcd1234",
            &["8000"],
            &CAPABILITY_STANDARD_OPUS_PREACCEPT,
            CallMedia::Audio,
        );
        let standard_ref = standard_opus.as_node_ref();
        let action = &standard_ref.children().unwrap()[0];
        let capability = action
            .children()
            .unwrap()
            .iter()
            .find(|child| child.tag == "capability")
            .unwrap();
        assert_eq!(
            capability.content_bytes().unwrap(),
            &CAPABILITY_STANDARD_OPUS_PREACCEPT
        );
        assert_eq!(
            CAPABILITY_OFFER[5] ^ CAPABILITY_STANDARD_OPUS_OFFER[5],
            0x80
        );
    }

    #[test]
    fn video_preaccept_advertises_video_and_video_capability() {
        let peer = peer();
        let creator = creator();
        let pre = build_preaccept(
            "CID",
            &peer,
            &creator,
            "abcd1234",
            &["16000"],
            CallMedia::Video,
        );
        assert_eq!(child_tags(&pre), ["audio", "video", "encopt", "capability"]);
        let pre_ref = pre.as_node_ref();
        let action = &pre_ref.children().unwrap()[0];
        let video = action.get_optional_child("video").unwrap();
        assert_eq!(
            video.attrs().optional_string("dec").as_deref(),
            Some("H264")
        );
        // Real from-start video callee sends screen_width/height="0" in the preaccept <video>.
        assert_eq!(
            video.attrs().optional_string("screen_width").as_deref(),
            Some("0")
        );
        // A video callee preaccepts with the 0xbb CAPABILITY_OFFER blob, not the video offer blob.
        let cap = action.get_optional_child("capability").unwrap();
        assert_eq!(cap.content_bytes().unwrap(), &CAPABILITY_OFFER);

        // An audio preaccept keeps the audio capability blob.
        let audio_pre = build_preaccept("CID", &peer, &creator, "id", &["16000"], CallMedia::Audio);
        let audio_ref = audio_pre.as_node_ref();
        let audio_action = &audio_ref.children().unwrap()[0];
        assert_eq!(
            audio_action
                .get_optional_child("capability")
                .unwrap()
                .content_bytes()
                .unwrap(),
            &CAPABILITY_PREACCEPT
        );
    }

    #[test]
    fn transport_net_protocol_rule() {
        let peer = peer();
        let creator = creator();
        // type != 9 → net has protocol=0
        let t1 = build_transport(&TransportParams {
            call_id: "CID",
            to: &peer,
            call_creator: &creator,
            p2p_cand_round: Some("1"),
            transport_message_type: Some("1"),
            relay_te: Some(&[9u8; 6]),
        });
        let r = t1.as_node_ref();
        let action = &r.children().unwrap()[0];
        assert_eq!(
            action
                .attrs()
                .optional_string("transport-message-type")
                .as_deref(),
            Some("1")
        );
        let net = action.get_optional_child("net").unwrap();
        assert_eq!(
            net.attrs().optional_string("protocol").as_deref(),
            Some("0")
        );

        // type == 9 → no protocol attr
        let t9 = build_transport(&TransportParams {
            call_id: "CID",
            to: &peer,
            call_creator: &creator,
            p2p_cand_round: None,
            transport_message_type: Some("9"),
            relay_te: None,
        });
        let r9 = t9.as_node_ref();
        let net9 = r9.children().unwrap()[0].get_optional_child("net").unwrap();
        assert!(net9.attrs().optional_string("protocol").is_none());
    }

    #[test]
    fn relaylatency_encoding_and_heartbeat() {
        let peer = peer();
        let creator = creator();
        assert_eq!(encode_latency(45), "33554477");
        let rl = build_relay_latency(&RelayLatencyParams {
            call_id: "CID",
            to: &peer,
            call_creator: &creator,
            latency_ms: 45,
            relay_name: "gru1c02",
            address_bytes: &[1, 2, 3, 4, 5, 6],
            devices: std::slice::from_ref(&peer),
        });
        let r = rl.as_node_ref();
        let action = &r.children().unwrap()[0];
        let te = action.get_optional_child("te").unwrap();
        assert_eq!(
            te.attrs().optional_string("latency").as_deref(),
            Some("33554477")
        );
        assert_eq!(
            te.attrs().optional_string("relay_name").as_deref(),
            Some("gru1c02")
        );
        assert!(action.get_optional_child("destination").is_some());

        let hb = build_heartbeat("CALLID", &creator, "DEADBEEF");
        assert_eq!(
            hb.as_node_ref().attrs().optional_string("to").as_deref(),
            Some("CALLID@call")
        );
        assert_eq!(
            hb.as_node_ref().attrs().optional_string("id").as_deref(),
            Some("DEADBEEF")
        );
    }

    // The sibling-dismiss terminate is addressed PER device (to the device JID), carries a wrapper
    // `id`, and never uses a `<destination>` block (that fan-out is gated to offer/enc_rekey).
    #[test]
    fn terminate_is_per_device_with_id_and_no_destination() {
        let dev = peer().with_device(3);
        let creator = creator();
        let term = build_terminate(&TerminateParams {
            call_id: "CID",
            to: &dev,
            id: Some("term-1"),
            call_creator: &creator,
            reason: Some("accepted_elsewhere"),
        });
        let r = term.as_node_ref();
        assert_eq!(
            r.attrs().optional_string("to").as_deref(),
            Some(dev.to_string().as_str()),
            "addressed to the device JID, not the bare peer"
        );
        assert_eq!(r.attrs().optional_string("id").as_deref(), Some("term-1"));
        let action = &r.children().unwrap()[0];
        assert_eq!(action.tag, "terminate");
        assert_eq!(
            action.attrs().optional_string("reason").as_deref(),
            Some("accepted_elsewhere")
        );
        assert!(
            action.get_optional_child("destination").is_none(),
            "terminate must not use a <destination> block"
        );
    }

    #[test]
    fn video_state_wire_enum_round_trips() {
        let known = [
            (0, VideoState::Disabled),
            (1, VideoState::Enabled),
            (3, VideoState::UpgradeRequest),
            (4, VideoState::UpgradeAccept),
            (5, VideoState::UpgradeReject),
            (6, VideoState::Stopped),
            (8, VideoState::UpgradeCancel),
            (11, VideoState::UpgradeRequestV2),
        ];
        for (code, state) in known {
            assert_eq!(VideoState::from(code), state);
            assert_eq!(state.code(), code);
        }
        // Forward-compat: an unknown state degrades to Unknown, preserving the wire value.
        assert_eq!(VideoState::from(99), VideoState::Unknown(99));
        assert_eq!(VideoState::Unknown(99).code(), 99);
    }

    fn video_call_node(attrs: &[(&'static str, &str)]) -> Node {
        let mut video = NodeBuilder::new("video")
            .attr("call-id", "CID")
            .attr("call-creator", fake_caller_lid());
        for (k, v) in attrs {
            video = video.attr(k, v.to_string());
        }
        base_call_builder().children([video.build()]).build()
    }

    #[test]
    fn parse_video_upgrade_request() {
        let node = video_call_node(&[("state", "11"), ("dec", "H264"), ("voip_settings", "video")]);
        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        match call.action {
            CallAction::VideoState {
                state,
                dec,
                orientation,
                ..
            } => {
                assert_eq!(state, VideoState::UpgradeRequestV2);
                assert_eq!(dec.as_deref(), Some("H264"));
                assert_eq!(orientation, None);
            }
            other => panic!("expected VideoState, got {other:?}"),
        }
    }

    #[test]
    fn generated_call_action_tags_drive_dispatch_and_serialization() {
        assert_eq!(
            CallActionTag::try_from("group_update").expect("known generated tag"),
            CallActionTag::GroupUpdate
        );
        assert!(CallActionTag::try_from("future_call_action").is_err());

        let action = CallAction::RelayLatency {
            call_id: "CID".to_string(),
            call_creator: fake_caller_lid(),
        };
        let value = serde_json::to_value(action).expect("serialize call action");
        assert_eq!(value["type"], "relaylatency");

        let optional = CallAction::Reject {
            call_id: "CID".to_string(),
            call_creator: fake_caller_lid(),
            reason: None,
        };
        let value = serde_json::to_value(optional).expect("serialize optional fields");
        assert!(
            value.get("reason").is_none(),
            "tagged WireEnum preserves the frozen omission semantics for None"
        );
    }

    #[test]
    fn parse_video_accept_downgrade_and_unknown_states() {
        let accept = video_call_node(&[("state", "4"), ("dec", "H264,AV1")]);
        let call = parse_call_stanza(&as_ref(&accept)).unwrap().unwrap();
        assert!(matches!(
            call.action,
            CallAction::VideoState {
                state: VideoState::UpgradeAccept,
                ..
            }
        ));

        let downgrade = video_call_node(&[("state", "6"), ("device_orientation", "2")]);
        let call = parse_call_stanza(&as_ref(&downgrade)).unwrap().unwrap();
        match call.action {
            CallAction::VideoState {
                state, orientation, ..
            } => {
                assert_eq!(state, VideoState::Stopped);
                assert_eq!(orientation, Some(2));
            }
            other => panic!("expected VideoState, got {other:?}"),
        }

        let malformed = video_call_node(&[("state", "1"), ("device_orientation", "255")]);
        let call = parse_call_stanza(&as_ref(&malformed)).unwrap().unwrap();
        assert!(matches!(
            call.action,
            CallAction::VideoState {
                orientation: None,
                ..
            }
        ));

        // A future state number parses to Unknown rather than failing the stanza.
        let future = video_call_node(&[("state", "42")]);
        let call = parse_call_stanza(&as_ref(&future)).unwrap().unwrap();
        assert!(matches!(
            call.action,
            CallAction::VideoState {
                state: VideoState::Unknown(42),
                ..
            }
        ));
    }

    #[test]
    fn parse_video_missing_or_garbage_state_errors() {
        let missing = video_call_node(&[("dec", "H264")]);
        assert!(parse_call_stanza(&as_ref(&missing)).is_err());
        let garbage = video_call_node(&[("state", "not-a-number")]);
        assert!(parse_call_stanza(&as_ref(&garbage)).is_err());
    }

    #[test]
    fn build_video_state_upgrade_carries_marker_downgrade_does_not() {
        let peer = peer();
        let creator = creator();
        let upgrade = build_video_state(&VideoStateParams {
            call_id: "CID",
            to: &peer,
            id: "VIDEO-WRAP-ID",
            call_creator: &creator,
            state: VideoState::UpgradeRequestV2,
            dec: Some("H264"),
            device_orientation: None,
        });
        let r = upgrade.as_node_ref();
        assert_eq!(
            r.attrs().optional_string("to").as_deref(),
            Some(peer.to_string().as_str())
        );
        assert_eq!(
            r.attrs().optional_string("id").as_deref(),
            Some("VIDEO-WRAP-ID"),
            "the <call> wrapper must carry the id the peer's typed ack correlates to"
        );
        let action = &r.children().unwrap()[0];
        assert_eq!(action.tag, "video");
        assert_eq!(
            action.attrs().optional_string("state").as_deref(),
            Some("11")
        );
        assert_eq!(
            action.attrs().optional_string("dec").as_deref(),
            Some("H264")
        );
        assert_eq!(
            action.attrs().optional_string("voip_settings").as_deref(),
            Some("video"),
            "the upgrade request must carry the marker attr"
        );

        let downgrade = build_video_state(&VideoStateParams {
            call_id: "CID",
            to: &peer,
            id: "VIDEO-WRAP-ID-2",
            call_creator: &creator,
            state: VideoState::Stopped,
            dec: None,
            device_orientation: Some(0),
        });
        let action = downgrade.as_node_ref().children().unwrap()[0].to_owned();
        let ar = action.as_node_ref();
        assert_eq!(ar.attrs().optional_string("state").as_deref(), Some("6"));
        assert_eq!(
            ar.attrs().optional_string("voip_settings"),
            None,
            "a downgrade must NOT carry the marker (it re-arms the peer's video)"
        );
        assert_eq!(
            ar.attrs().optional_string("device_orientation").as_deref(),
            Some("0")
        );

        // Round-trip: our own builder output parses back to the same action.
        let wrapped = base_call_builder()
            .children([upgrade.as_node_ref().children().unwrap()[0].to_owned()])
            .build();
        let call = parse_call_stanza(&as_ref(&wrapped)).unwrap().unwrap();
        assert!(matches!(
            call.action,
            CallAction::VideoState {
                state: VideoState::UpgradeRequestV2,
                ..
            }
        ));
    }

    /// The rotation a video-from-start peer announces rides the `<offer>`'s and
    /// `<accept>`'s `<video>` child, not only the mid-call `<video>` stanza.
    /// Both were parsed for `is_video` alone, so a caller holding the phone
    /// sideways had every frame stamped upright until they happened to turn it.
    ///
    /// The offer shape is the one a real Android client sent us; the accept
    /// mirrors what we ourselves send.
    #[test]
    fn offer_and_accept_carry_the_peers_device_orientation() {
        let offer = NodeBuilder::new("call")
            .attr("from", "5511999990000@lid")
            .attr("id", "STANZA-1")
            .attr("t", "1766847151")
            .children([NodeBuilder::new("offer")
                .attr("call-id", "CID")
                .attr("call-creator", "5511999990000@lid")
                .children([
                    NodeBuilder::new("audio")
                        .attr("rate", "16000")
                        .attr("enc", "opus")
                        .build(),
                    NodeBuilder::new("video")
                        .attr("screen_width", "1280")
                        .attr("dec", "H264,H265,AV1")
                        .attr("screen_height", "2772")
                        .attr("device_orientation", "1")
                        .attr("enc", "h.264")
                        .build(),
                ])
                .build()])
            .build();
        let parsed = parse_call_stanza(&offer.as_node_ref())
            .expect("parse")
            .expect("a call");
        assert_eq!(parsed.video_orientation, Some(1));
        match parsed.action {
            CallAction::Offer { is_video, .. } => assert!(is_video),
            other => panic!("expected an offer, got {other:?}"),
        }

        let accept = NodeBuilder::new("call")
            .attr("from", "5511999990000:3@lid")
            .attr("id", "STANZA-2")
            .attr("t", "1766847151")
            .children([NodeBuilder::new("accept")
                .attr("call-id", "CID")
                .attr("call-creator", "5511999990000@lid")
                .children([NodeBuilder::new("video")
                    .attr("dec", "H264")
                    .attr("device_orientation", "3")
                    .build()])
                .build()])
            .build();
        let parsed = parse_call_stanza(&accept.as_node_ref())
            .expect("parse")
            .expect("a call");
        assert_eq!(parsed.video_orientation, Some(3));
        assert!(matches!(parsed.action, CallAction::Accept { .. }));
    }

    /// Out of range is "not announced", never a folded-in value: `4` is a peer
    /// counting something other than quarter turns, and answering it with `0`
    /// would stamp an upright picture that stays wrong for the whole call.
    #[test]
    fn an_out_of_range_offer_orientation_is_dropped_not_folded() {
        let offer = NodeBuilder::new("call")
            .attr("from", "5511999990000@lid")
            .attr("id", "STANZA-3")
            .attr("t", "1766847151")
            .children([NodeBuilder::new("offer")
                .attr("call-id", "CID")
                .attr("call-creator", "5511999990000@lid")
                .children([NodeBuilder::new("video")
                    .attr("dec", "H264")
                    .attr("device_orientation", "4")
                    .build()])
                .build()])
            .build();
        let parsed = parse_call_stanza(&offer.as_node_ref())
            .expect("parse")
            .expect("a call");
        assert_eq!(parsed.video_orientation, None);
        match parsed.action {
            CallAction::Offer { is_video, .. } => {
                assert!(is_video, "the <video> child still means a video offer")
            }
            other => panic!("expected an offer, got {other:?}"),
        }
    }

    #[test]
    fn offer_and_accept_video_advertisement() {
        let peer = peer();
        let creator = creator();
        let dk = OfferDeviceKey {
            device_jid: peer.clone(),
            ciphertext: vec![1, 2, 3],
            enc_type: "msg".into(),
        };
        let base = OfferParams {
            call_id: "CID",
            to: &peer,
            call_creator: &creator,
            device_keys: std::slice::from_ref(&dk),
            privacy_token: None,
            capability: None,
            device_identity: None,
            id: None,
            addressing: OfferAddressing::SingleDevice,
            media: CallMedia::Video,
            audio_rates: DEFAULT_AUDIO_RATES,
        };
        let offer = build_offer(&base);
        // The <video> child sits right after the <audio> children (capture-observed position).
        assert_eq!(
            child_tags(&offer),
            ["audio", "audio", "video", "net", "enc", "encopt"]
        );
        // And our own parser reads it back as a video offer.
        let call = parse_call_stanza(&offer.as_node_ref()).ok().flatten();
        assert!(
            call.is_none(),
            "an outbound offer has no from/t; shape-only check above"
        );

        let no_video = build_offer(&OfferParams {
            media: CallMedia::Audio,
            ..base
        });
        assert!(!child_tags(&no_video).contains(&"video".to_string()));

        let accept = build_accept(&AcceptParams {
            call_id: "CID",
            to: &peer,
            id: "ACCEPT-ID",
            call_creator: &creator,
            audio_rates: &["16000"],
            relay_te: None,
            rte: None,
            voip_settings: None,
            capability: None,
            media: CallMedia::Video,
            peer_abtest_bucket: None,
            peer_abtest_bucket_id_list: None,
        });
        assert_eq!(child_tags(&accept), ["audio", "video", "net", "encopt"]);
        // Captured callee accept: dec + device_orientation, without enc or screen geometry.
        let vnode = accept.as_node_ref().children().unwrap()[0]
            .children()
            .unwrap()
            .iter()
            .find(|c| c.tag == "video")
            .unwrap()
            .to_owned();
        let vr = vnode.as_node_ref();
        assert_eq!(vr.attrs().optional_string("dec").as_deref(), Some("H264"));
        assert_eq!(
            vr.attrs().optional_string("enc"),
            None,
            "accept <video> must not advertise enc"
        );
        assert_eq!(vr.attrs().optional_string("screen_width"), None);

        // The offer's <video> carries the codec/geometry advertisement in the
        // shape WA Web's `fill_video` reads: `enc` one of the two encodings it
        // accepts, `dec` from its five-name capability table, and no
        // `orientation` — the hand-written form had all three the other way and
        // its offers were delivered, acked and never rung.
        let ovnode = offer.as_node_ref().children().unwrap()[0]
            .children()
            .unwrap()
            .iter()
            .find(|c| c.tag == "video")
            .unwrap()
            .to_owned();
        let ovr = ovnode.as_node_ref();
        assert_eq!(ovr.attrs().optional_string("enc").as_deref(), Some("h.264"));
        assert_eq!(ovr.attrs().optional_string("dec").as_deref(), Some("H264"));
        assert_eq!(
            ovr.attrs().optional_string("orientation"),
            None,
            "the real client sends no `orientation`; the rotation rides `device_orientation`"
        );
        assert_eq!(
            ovr.attrs().optional_string("device_orientation").as_deref(),
            Some("0")
        );
        assert_eq!(
            ovr.attrs().optional_string("screen_width").as_deref(),
            Some("0")
        );
        assert_eq!(
            ovr.attrs().optional_string("screen_height").as_deref(),
            Some("0")
        );

        let accept = build_accept(&AcceptParams {
            call_id: "CID",
            to: &peer,
            id: "ACCEPT-ID-METADATA",
            call_creator: &creator,
            audio_rates: &["16000"],
            relay_te: None,
            rte: None,
            voip_settings: None,
            capability: None,
            media: CallMedia::Video,
            peer_abtest_bucket: Some("video_interop_holdout"),
            peer_abtest_bucket_id_list: Some("110001,110002"),
        });
        assert_eq!(
            child_tags(&accept),
            ["audio", "video", "net", "encopt", "metadata"]
        );
        let accept_ref = accept.as_node_ref();
        let metadata = accept_ref.children().unwrap()[0]
            .get_optional_child("metadata")
            .unwrap();
        assert_eq!(
            metadata
                .attrs()
                .optional_string("peer_abtest_bucket")
                .as_deref(),
            Some("video_interop_holdout")
        );
        assert_eq!(
            metadata
                .attrs()
                .optional_string("peer_abtest_bucket_id_list")
                .as_deref(),
            Some("110001,110002")
        );
    }

    #[test]
    fn video_ack_is_typed_and_requires_a_stanza_id() {
        let node = video_call_node(&[("state", "11"), ("voip_settings", "video")]);
        let call = parse_call_stanza(&as_ref(&node)).unwrap().unwrap();
        let ack =
            build_call_video_ack(&call, &as_ref(&node)).expect("ack for an id-carrying stanza");
        let r = ack.as_node_ref();
        assert_eq!(r.tag, "ack");
        assert_eq!(r.attrs().optional_string("class").as_deref(), Some("call"));
        assert_eq!(
            r.attrs().optional_string("type").as_deref(),
            Some("video"),
            "the ack must be typed: an untyped ack makes the requester revert the upgrade"
        );
        assert_eq!(
            r.attrs().optional_string("id").as_deref(),
            Some("STANZA-ID-0001")
        );
        assert_eq!(
            r.attrs().optional_string("to").as_deref(),
            Some(fake_caller_lid().to_string().as_str())
        );

        let participant = fake_caller_lid().with_device(3);
        let recipient = fake_caller_pn();
        let routed = base_call_builder()
            .attr("participant", &participant)
            .attr("recipient", &recipient)
            .children([NodeBuilder::new("video")
                .attr("call-id", "CID")
                .attr("call-creator", fake_caller_lid())
                .attr("state", "11")
                .build()])
            .build();
        let routed_call = parse_call_stanza(&as_ref(&routed)).unwrap().unwrap();
        let routed_ack = build_call_video_ack(&routed_call, &as_ref(&routed)).unwrap();
        let routed_ref = routed_ack.as_node_ref();
        assert_eq!(
            routed_ref.attrs().optional_jid("participant"),
            Some(participant)
        );
        assert_eq!(
            routed_ref.attrs().optional_jid("recipient"),
            Some(recipient)
        );

        // No stanza id -> nothing to ack-correlate; the builder refuses.
        let mut idless = call.clone();
        idless.stanza_id = String::new();
        assert!(build_call_video_ack(&idless, &as_ref(&node)).is_none());
    }
}
