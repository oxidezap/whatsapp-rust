//! Group-call, call-link, waiting-room, and participant-control stanzas.
//!
//! The shapes here come from WhatsApp Web call signaling. Media state is
//! transaction ordered: callers must reject snapshots older than the last
//! accepted `transaction-id`.

use core::mem::size_of;

use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Jid, Node, NodeRef, Server};

use crate::types::call::{CallActionTag, CallMedia};
use crate::types::group_call::{
    CallLink, CallLinkJoin, CallLinkMedia, CallLinkPreview, GROUP_CALL_MAX_PARTICIPANTS,
    GroupCallDevice, GroupCallEncRekey, GroupCallParticipant, GroupCallRelay,
    GroupCallRelayEndpoint, GroupCallUpdate, ScreenShare, ScreenShareState, WaitingRoom,
    WaitingRoomUser, group_call_min_remote_participants,
};

use super::call::{
    AcceptParams, CAPABILITY_OFFER, CAPABILITY_STANDARD_OPUS_OFFER,
    CAPABILITY_STANDARD_OPUS_VIDEO_OFFER, CAPABILITY_VIDEO_OFFER, OfferDeviceKey, build_accept,
    build_preaccept, build_typed_call_ack,
};

const MAX_RELAY_TOKENS: usize = 64;
// Call links may queue more users for approval than the 32 endpoints that can be connected at once.
const MAX_WAITING_ROOM_USERS: usize = 128;
const MAX_WAITING_ROOM_RETAINED_BYTES: usize = 1024 * 1024;

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum GroupCallBuildError {
    #[error("call id is required")]
    MissingCallId,
    #[error("call stanza id is required")]
    MissingStanzaId,
    #[error("call creator is required")]
    MissingCreator,
    #[error("group-bound offer requires self and at least one remote participant")]
    GroupOfferNeedsRemote,
    #[error("group offer requires self and at least two remote participants")]
    OfferNeedsTwoRemotes,
    #[error("group offer has {actual} participants, maximum is {max}", max = GROUP_CALL_MAX_PARTICIPANTS)]
    TooManyParticipants { actual: usize },
    #[error("group offer audio rate must be non-zero")]
    InvalidAudioRate,
    #[error("group offer group_jid must use @g.us")]
    InvalidGroupJid,
    #[error("lightweight voice chat calls are audio-only")]
    LightweightVideoNotSupported,
    #[error("lightweight voice chat requires a group_jid")]
    LightweightRequiresGroup,
    #[error("phash-based lightweight voice chat requires at least self participant")]
    LightweightPhashNeedsSelf,
    #[error("group invite target is required")]
    MissingInviteTarget,
    #[error("group invite requires at least one target device")]
    MissingInviteDevices,
    #[error("group invite requires an active roster")]
    MissingInviteRoster,
    #[error("group invite device orientation must be quarter turns in 0..=3")]
    InvalidOrientation,
    #[error("participant {participant} has no jid")]
    MissingParticipantJid { participant: usize },
    #[error("participant {participant} has no devices")]
    MissingParticipantDevices { participant: usize },
    #[error("participant {participant} device {device} has no jid")]
    MissingParticipantDeviceJid { participant: usize, device: usize },
    #[error("{0}")]
    DeviceIdentity(#[from] crate::send::DeviceIdentityError),
    #[error("group epoch transaction id must be non-zero")]
    MissingTransactionId,
    #[error("group epoch ciphertext target does not match stanza target")]
    EpochTargetMismatch,
    #[error("group epoch ciphertext is empty")]
    EmptyEpochCiphertext,
    #[error("unsupported group epoch encryption type")]
    UnsupportedEpochEncryption,
    #[error("pre-key group epoch requires device identity")]
    MissingDeviceIdentity,
    #[error("call-link token is required")]
    MissingLinkToken,
    #[error("call-link capability is required")]
    MissingLinkCapability,
    #[error("call request id is required")]
    MissingRequestId,
    #[error("waiting-room user is required")]
    MissingWaitingRoomUser,
    #[error("raise-hand target is required")]
    MissingRaiseHandTarget,
    #[error("screen-share target is required")]
    MissingScreenShareTarget,
}

debug_as_display!(GroupCallBuildError);

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum GroupCallParseError {
    #[error("group_update is missing group_info")]
    MissingGroupInfo,
    #[error("unexpected group snapshot envelope")]
    InvalidSnapshotEnvelope,
    #[error("group offer rejected with error {0}")]
    OfferRejected(String),
    #[error("group_info group-jid does not match offer")]
    GroupJidMismatch,
    #[error("group_info call-id does not match offer")]
    CallIdMismatch,
    #[error("group_info call-creator does not match offer")]
    CreatorMismatch,
    #[error("expected an enc_rekey stanza")]
    ExpectedEncRekey,
    #[error("enc_rekey is missing encopt")]
    MissingEncopt,
    #[error("enc_rekey is missing enc")]
    MissingEnc,
    #[error("unsupported group epoch encryption")]
    UnsupportedEpochEncryption,
    #[error("enc_rekey has no ciphertext")]
    MissingCiphertext,
    #[error("requested call-link token is empty")]
    EmptyRequestedToken,
    #[error("<link_join> ack has neither waiting_room nor group_info")]
    MissingJoinResult,
    #[error("waiting-room token differs from the requested call link")]
    WaitingRoomTokenMismatch,
    #[error("<link_join> waiting-room-only ack is not enabled")]
    WaitingRoomNotEnabled,
    #[error("waiting-room and admitted group identities differ")]
    WaitingRoomIdentityMismatch,
    #[error("waiting-room and admitted group media modes differ")]
    WaitingRoomMediaMismatch,
    #[error("expected a waiting_room_update stanza")]
    ExpectedWaitingRoomUpdate,
    #[error("waiting_room_update is missing waiting_room")]
    MissingWaitingRoom,
    #[error("waiting-room update identity mismatch")]
    WaitingRoomUpdateMismatch,
    #[error("expected a waiting_room stanza")]
    ExpectedWaitingRoom,
    #[error("waiting-room snapshot exceeds the user limit")]
    WaitingRoomUserLimit,
    #[error("waiting-room snapshot exceeds the retained-byte limit")]
    WaitingRoomByteLimit,
    #[error("expected a user_action stanza")]
    ExpectedUserAction,
    #[error("unsupported group user action")]
    UnsupportedUserAction,
    #[error("user_action is missing raise_hand")]
    MissingRaiseHand,
    #[error("invalid raise-hand-state")]
    InvalidRaiseHandState,
    #[error("expected a screen_share stanza")]
    ExpectedScreenShare,
    #[error("unsupported screen-share state")]
    UnsupportedScreenShareState,
    #[error("unexpected {expected} ack envelope")]
    InvalidAckEnvelope { expected: String },
    #[error("{expected} rejected with error {error}")]
    AckRejected { expected: String, error: String },
    #[error("<ack type={expected}> missing payload")]
    MissingAckPayload { expected: String },
    #[error("unsupported call-link media")]
    UnsupportedLinkMedia,
    #[error("unexpected group-call attributes")]
    UnexpectedAttributes,
    #[error("missing group-call string attribute")]
    MissingStringAttribute,
    #[error("missing or invalid group-call jid")]
    MissingJidAttribute,
    #[error("missing group-call integer attribute")]
    MissingIntegerAttribute,
    #[error("invalid group-call integer attribute")]
    InvalidIntegerAttribute,
}

debug_as_display!(GroupCallParseError);

// Group signaling is control-plane traffic. Marking its entry points cold keeps fat LTO from
// expanding parser and builder error paths into the default call handler.

/// Compute WhatsApp's `phashV1` (`"1:" + base64(sha1(sorted_user_lids)[..6])`) for voice chat
/// group offers (`WAWebPhashUtils.phashV1`). Deduplicates and normalizes JIDs to bare user JIDs.
pub fn compute_voice_chat_phash(member_lids: &[Jid]) -> String {
    use base64::Engine as _;
    use sha1::{Digest, Sha1};

    let mut entries: Vec<String> = member_lids
        .iter()
        .map(|jid| jid.to_non_ad().to_string())
        .collect();
    entries.sort();
    entries.dedup();
    let mut hasher = Sha1::new();
    for entry in &entries {
        hasher.update(entry.as_bytes());
    }
    let digest = hasher.finalize();
    format!(
        "1:{}",
        base64::engine::general_purpose::STANDARD.encode(&digest[..6])
    )
}

/// Delivery mode for an audio-only group offer.
pub enum VoiceChatOffer<'a> {
    Targets,
    Group(&'a str),
    WaveAll(&'a str),
}

/// Initial ad-hoc or group-bound call offer.
pub struct InitialGroupOfferParams<'a> {
    pub call_id: &'a str,
    pub id: &'a str,
    pub call_creator: &'a Jid,
    pub group_jid: Option<&'a Jid>,
    pub participants: &'a [GroupCallParticipant],
    pub audio_rate: u32,
    pub video: bool,
}

/// Active-call invitation of one new or disconnected participant.
pub struct GroupInviteOfferParams<'a> {
    pub call_id: &'a str,
    pub id: &'a str,
    pub to: &'a Jid,
    pub call_creator: &'a Jid,
    pub target_devices: &'a [Jid],
    pub participants: &'a [GroupCallParticipant],
    pub video: bool,
    /// The rotation this side announces, in `0..=3`. Out of range is an error.
    pub device_orientation: u8,
}

/// Direct delivery of one shared keygen-v2 epoch.
pub struct GroupEncRekeyParams<'a> {
    pub call_id: &'a str,
    pub id: &'a str,
    pub to: &'a Jid,
    pub call_creator: &'a Jid,
    pub transaction_id: u32,
    pub device_key: &'a OfferDeviceKey,
    pub device_identity: Option<&'a crate::types::byte_roles::DeviceIdentityBytes>,
}

/// Build the eager preparation response for an invitation into an active group call.
#[cold]
pub fn build_active_group_preaccept(
    call_id: &str,
    call_creator: &Jid,
    request_id: &str,
    media: CallMedia,
) -> Result<Node, GroupCallBuildError> {
    validate_call_identity(call_id, request_id, call_creator)?;
    Ok(build_preaccept(
        call_id,
        &Jid::new(call_id, Server::Call),
        call_creator,
        request_id,
        &["16000"],
        media,
    ))
}

/// Build the immediate acceptance of an invitation into an active group call.
#[cold]
pub fn build_active_group_accept(
    call_id: &str,
    call_creator: &Jid,
    request_id: &str,
    media: CallMedia,
) -> Result<Node, GroupCallBuildError> {
    validate_call_identity(call_id, request_id, call_creator)?;
    Ok(build_accept(&AcceptParams {
        call_id,
        to: &Jid::new(call_id, Server::Call),
        id: request_id,
        call_creator,
        audio_rates: &["16000"],
        relay_te: None,
        rte: None,
        voip_settings: None,
        capability: None,
        media,
        peer_abtest_bucket: None,
        peer_abtest_bucket_id_list: None,
    }))
}

/// Build an initial group offer in the server-enforced child order.
#[cold]
pub fn build_initial_group_offer(
    params: &InitialGroupOfferParams<'_>,
) -> Result<Node, GroupCallBuildError> {
    initial_offer(params, None)
}

pub fn build_voice_chat_offer(
    params: &InitialGroupOfferParams<'_>,
    mode: VoiceChatOffer<'_>,
) -> Result<Node, GroupCallBuildError> {
    initial_offer(params, Some(mode))
}

#[cold]
fn initial_offer(
    params: &InitialGroupOfferParams<'_>,
    mode: Option<VoiceChatOffer<'_>>,
) -> Result<Node, GroupCallBuildError> {
    validate_call_identity(params.call_id, params.id, params.call_creator)?;
    let phash = match mode {
        Some(VoiceChatOffer::Group(hash) | VoiceChatOffer::WaveAll(hash)) => Some(hash),
        _ => None,
    };
    if mode.is_some() {
        if params.video {
            return Err(GroupCallBuildError::LightweightVideoNotSupported);
        }
        if params.group_jid.is_none() {
            return Err(GroupCallBuildError::LightweightRequiresGroup);
        }
    }
    if phash.is_some() {
        if params.participants.is_empty() {
            return Err(GroupCallBuildError::LightweightPhashNeedsSelf);
        }
    } else {
        let min_remote = group_call_min_remote_participants(params.group_jid.is_some());
        if params.participants.len() < 1 + min_remote {
            if params.group_jid.is_some() {
                return Err(GroupCallBuildError::GroupOfferNeedsRemote);
            }
            return Err(GroupCallBuildError::OfferNeedsTwoRemotes);
        }
    }
    if params.participants.len() > GROUP_CALL_MAX_PARTICIPANTS {
        return Err(GroupCallBuildError::TooManyParticipants {
            actual: params.participants.len(),
        });
    }
    if params.audio_rate == 0 {
        return Err(GroupCallBuildError::InvalidAudioRate);
    }

    let users = build_group_users(params.participants, Some(params.call_creator), params.video)?;
    let audio_rate = params.audio_rate.to_string();
    let mut children = vec![audio_opus(&audio_rate)];
    if params.video {
        // No handle exists for a call still being offered, so no rotation can
        // have been set for it yet.
        children.push(video_offer_node(0));
    }
    children.push(NodeBuilder::new("net").attr("medium", "3").build());
    let mut group_info = NodeBuilder::new("group_info");
    if let Some(phash) = phash {
        group_info = group_info.attr("phash", phash);
    }
    children.push(group_info.children(users).build());
    if matches!(mode, Some(VoiceChatOffer::WaveAll(_))) {
        children.push(
            NodeBuilder::new("silence")
                .attr("reason", "vc_wave_all")
                .build(),
        );
    }

    let mut action = call_action("offer", params.call_id, params.call_creator, children);
    if let Some(group_jid) = params.group_jid {
        if group_jid.server != Server::Group {
            return Err(GroupCallBuildError::InvalidGroupJid);
        }
        action.attrs.insert("group-jid", group_jid);
    }
    if mode.is_some() {
        action.attrs.insert("lightweight", "1");
    }
    Ok(call_wrap(
        &Jid::new(params.call_id, Server::Call),
        params.id,
        action,
    ))
}

/// Build a singular offer for a participant joining an already-active call.
#[cold]
pub fn build_group_invite_offer(
    params: &GroupInviteOfferParams<'_>,
) -> Result<Node, GroupCallBuildError> {
    invite_offer(params, false)
}

pub fn build_voice_chat_wave(
    params: &GroupInviteOfferParams<'_>,
) -> Result<Node, GroupCallBuildError> {
    invite_offer(params, true)
}

#[cold]
fn invite_offer(
    params: &GroupInviteOfferParams<'_>,
    wave: bool,
) -> Result<Node, GroupCallBuildError> {
    if wave && params.video {
        return Err(GroupCallBuildError::LightweightVideoNotSupported);
    }
    validate_call_identity(params.call_id, params.id, params.call_creator)?;
    if params.to.user.is_empty() {
        return Err(GroupCallBuildError::MissingInviteTarget);
    }
    if params.target_devices.is_empty() {
        return Err(GroupCallBuildError::MissingInviteDevices);
    }
    if params.participants.is_empty() {
        return Err(GroupCallBuildError::MissingInviteRoster);
    }

    if params.device_orientation > 3 {
        return Err(GroupCallBuildError::InvalidOrientation);
    }

    let mut children = vec![audio_opus("16000")];
    if params.video {
        children.push(video_offer_node(params.device_orientation));
    }
    children.push(NodeBuilder::new("net").attr("medium", "2").build());
    children.push(destination_to(params.target_devices));
    children.push(
        NodeBuilder::new("group_info")
            // Preserve the server-authoritative roster verbatim: a video invitation advertises
            // video separately and must not upgrade capability blobs owned by other participants.
            .children(build_group_users(params.participants, None, false)?)
            .build(),
    );
    if wave {
        children.push(
            NodeBuilder::new("silence")
                .attr("reason", "vc_wave")
                .build(),
        );
    }
    let mut action = call_action("offer", params.call_id, params.call_creator, children);
    if wave {
        action.attrs.insert("lightweight", "1");
    }
    Ok(call_wrap(params.to, params.id, action))
}

#[cold]
#[inline(never)]
fn validate_call_identity(
    call_id: &str,
    id: &str,
    creator: &Jid,
) -> Result<(), GroupCallBuildError> {
    if call_id.is_empty() {
        return Err(GroupCallBuildError::MissingCallId);
    }
    if id.is_empty() {
        return Err(GroupCallBuildError::MissingStanzaId);
    }
    if creator.user.is_empty() {
        return Err(GroupCallBuildError::MissingCreator);
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn build_group_users(
    participants: &[GroupCallParticipant],
    video_creator: Option<&Jid>,
    video: bool,
) -> Result<Vec<Node>, GroupCallBuildError> {
    let mut users = Vec::with_capacity(participants.len());
    for (participant_index, participant) in participants.iter().enumerate() {
        if participant.jid.user.is_empty() {
            return Err(GroupCallBuildError::MissingParticipantJid {
                participant: participant_index,
            });
        }
        if participant.devices.is_empty() {
            return Err(GroupCallBuildError::MissingParticipantDevices {
                participant: participant_index,
            });
        }
        let mut devices = Vec::with_capacity(participant.devices.len());
        for (device_index, device) in participant.devices.iter().enumerate() {
            if device.jid.user.is_empty() {
                return Err(GroupCallBuildError::MissingParticipantDeviceJid {
                    participant: participant_index,
                    device: device_index,
                });
            }
            let mut builder = NodeBuilder::new("device").attr("jid", &device.jid);
            if !device.capability.is_empty() {
                let capability = if video
                    && video_creator
                        .is_some_and(|creator| creator.to_non_ad() == device.jid.to_non_ad())
                {
                    if device.capability == CAPABILITY_OFFER {
                        CAPABILITY_VIDEO_OFFER.to_vec()
                    } else if device.capability == CAPABILITY_STANDARD_OPUS_OFFER {
                        CAPABILITY_STANDARD_OPUS_VIDEO_OFFER.to_vec()
                    } else {
                        device.capability.clone()
                    }
                } else {
                    device.capability.clone()
                };
                let mut cap = NodeBuilder::new("capability");
                if let Some(version) = device.capability_version {
                    cap = cap.attr("ver", version.to_string());
                }
                builder = builder.children([cap.bytes(capability).build()]);
            }
            devices.push(builder.build());
        }
        let mut builder = NodeBuilder::new("user").attr("jid", &participant.jid);
        if let Some(state) = participant.state.as_deref() {
            builder = builder.attr("state", state);
        }
        users.push(builder.children(devices).build());
    }
    Ok(users)
}

/// Parse the group snapshot embedded in an active-call invitation.
#[cold]
pub fn parse_group_invite_snapshot(
    offer: &NodeRef<'_>,
) -> Result<Option<GroupCallUpdate>, GroupCallParseError> {
    parse_group_snapshot(offer, GroupSnapshotEnvelope::Offer)
}

/// Parse an authoritative `<group_update>` action.
#[cold]
pub fn parse_group_update(node: &NodeRef<'_>) -> Result<GroupCallUpdate, GroupCallParseError> {
    parse_group_snapshot(node, GroupSnapshotEnvelope::Update)?
        .ok_or(GroupCallParseError::MissingGroupInfo)
}

/// Parse the group snapshot returned by an initial offer or link join.
#[cold]
pub fn parse_initial_group_call_ack(
    node: &NodeRef<'_>,
) -> Result<Option<GroupCallUpdate>, GroupCallParseError> {
    parse_group_snapshot(node, GroupSnapshotEnvelope::Ack)
}

/// Build `<call to="{callId}@call" id="{requestId}"><lobby call-id call-creator [query="1"]/></call>`.
///
/// With `query = false`, enters the lobby of an ongoing group call / voice chat; with `query = true`,
/// queries the current participants without joining.
#[cold]
pub fn build_lobby(
    call_id: &str,
    creator: &Jid,
    query: bool,
    request_id: &str,
) -> Result<Node, GroupCallBuildError> {
    validate_call_identity(call_id, request_id, creator)?;
    let mut lobby = NodeBuilder::new("lobby")
        .attr("call-id", call_id)
        .attr("call-creator", creator);
    if query {
        lobby = lobby.attr("query", "1");
    }
    Ok(call_wrap(
        &Jid::new(call_id, Server::Call),
        request_id,
        lobby.build(),
    ))
}

/// Only a reply for this lobby request can supply its roster.
pub fn parse_lobby_ack(
    node: &NodeRef<'_>,
    request_id: &str,
    call_id: &str,
    creator: &Jid,
) -> Result<Option<GroupCallUpdate>, GroupCallParseError> {
    let mut attrs = node.attrs();
    if attrs.optional_string("class").as_deref() != Some("call")
        || attrs.optional_string("type").as_deref() != Some("lobby")
        || attrs.optional_string("id").as_deref() != Some(request_id)
        || node
            .get_attr("from")
            .is_some_and(|v| v.to_jid() != Some(Jid::new(call_id, Server::Call)))
    {
        return Err(GroupCallParseError::InvalidAckEnvelope {
            expected: "lobby".into(),
        });
    }
    let snapshot = parse_group_snapshot(node, GroupSnapshotEnvelope::Ack)?;
    if let Some(update) = &snapshot {
        if update.call_id != call_id {
            return Err(GroupCallParseError::CallIdMismatch);
        }
        if update.call_creator != *creator {
            return Err(GroupCallParseError::CreatorMismatch);
        }
        if update
            .group_jid
            .as_ref()
            .is_some_and(|jid| jid.server != Server::Group || jid.user.is_empty())
        {
            return Err(GroupCallParseError::GroupJidMismatch);
        }
    }
    Ok(snapshot)
}

#[derive(Clone, Copy)]
enum GroupSnapshotEnvelope {
    Offer,
    Update,
    Ack,
}

/// How the call service answered an initial group offer.
///
/// The initial offer ack is the only snapshot whose parser does not run through
/// `validate_call_ack`, so its `error` attribute is classified here instead of being read as a
/// whole-call refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
enum OfferAckStatus {
    /// No `error` attribute, an empty one, or `0`: the action was served.
    Success,
    /// `207`, multi-status: the ack itself was served while individual participants failed, so
    /// the snapshot beside it still describes the call and carries their per-entry errors.
    MultiStatus,
    /// Any other code the service named: the action was refused.
    Refused(String),
}

/// Classify a group-call ack's top-level `error` as a status. An absent attribute is `0`, which
/// is the value WA Web dispatches (`maybeAttrString("error") ?? "0"` in
/// `WAWebVoipSendSignalingXmpp`), and the service's own offer-ack deserializer continues for `0`
/// and `207` only — every other code stops the action there. This is the ack's status alone:
/// a failing participant reports its own code on its roster entry, and the two never substitute
/// for one another.
fn offer_ack_status(node: &NodeRef<'_>) -> OfferAckStatus {
    let Some(status) = node
        .get_attr("error")
        .map(|value| value.as_str().into_owned())
        .filter(|status| !status.is_empty())
    else {
        return OfferAckStatus::Success;
    };
    match status.as_str() {
        "0" => OfferAckStatus::Success,
        "207" => OfferAckStatus::MultiStatus,
        _ => OfferAckStatus::Refused(status),
    }
}

#[cold]
#[inline(never)]
fn parse_group_snapshot(
    node: &NodeRef<'_>,
    envelope: GroupSnapshotEnvelope,
) -> Result<Option<GroupCallUpdate>, GroupCallParseError> {
    let expected_tag = match envelope {
        GroupSnapshotEnvelope::Offer => CallActionTag::Offer.as_str(),
        GroupSnapshotEnvelope::Update => CallActionTag::GroupUpdate.as_str(),
        GroupSnapshotEnvelope::Ack => "ack",
    };
    if node.tag != expected_tag {
        return Err(GroupCallParseError::InvalidSnapshotEnvelope);
    }
    // The ack's `error` is a status, not by itself a refusal of the whole call: `0` serves the
    // action and `207` serves it while individual participants fail, and both still deliver the
    // snapshot — and each entry's own error — below. Only another code stops the action, and it
    // surfaces here with its code so a real refusal such as `427` stays visible; without this a
    // successful ack would be read as a refusal and a `207` would discard the roster it carries.
    if matches!(envelope, GroupSnapshotEnvelope::Ack) {
        match offer_ack_status(node) {
            OfferAckStatus::Success | OfferAckStatus::MultiStatus => {}
            OfferAckStatus::Refused(code) => {
                return Err(GroupCallParseError::OfferRejected(code));
            }
        }
    }

    let group_info = node.get_optional_child("group_info");
    let Some(group_info) = group_info else {
        return match envelope {
            GroupSnapshotEnvelope::Update => Err(GroupCallParseError::MissingGroupInfo),
            GroupSnapshotEnvelope::Offer | GroupSnapshotEnvelope::Ack => Ok(None),
        };
    };

    let identity_node = match envelope {
        GroupSnapshotEnvelope::Offer | GroupSnapshotEnvelope::Update => node,
        GroupSnapshotEnvelope::Ack => group_info,
    };
    let mut attrs = identity_node.attrs();
    let call_id = required_string(&mut attrs, "call-id")?;
    let call_creator = required_jid(&mut attrs, "call-creator")?;
    if matches!(envelope, GroupSnapshotEnvelope::Update) {
        finish_attrs(&attrs)?;
    }

    let mut update = parse_group_info(group_info, envelope, call_id, call_creator)?;
    match envelope {
        GroupSnapshotEnvelope::Offer => {
            if let Some(group_jid) = attrs.optional_jid("group-jid") {
                if update
                    .group_jid
                    .as_ref()
                    .is_some_and(|nested| nested != &group_jid)
                {
                    return Err(GroupCallParseError::GroupJidMismatch);
                }
                update.group_jid = Some(group_jid);
            }
            let mut group_attrs = group_info.attrs();
            if let Some(group_call_id) = group_attrs.optional_string("call-id")
                && group_call_id != update.call_id
            {
                return Err(GroupCallParseError::CallIdMismatch);
            }
            if let Some(group_creator) = group_attrs.optional_jid("call-creator")
                && group_creator != update.call_creator
            {
                return Err(GroupCallParseError::CreatorMismatch);
            }
            if let Some(joinable) = attrs.optional_string("joinable") {
                update.joinable = joinable.as_ref() == "1";
            }
        }
        GroupSnapshotEnvelope::Update => {
            update.av_upgradable = node.get_optional_child("av_upgrade").is_some_and(|child| {
                child.attrs().optional_string("av-upgradable").as_deref() == Some("1")
            });
            update.relay = node
                .get_optional_child("relay")
                .map(parse_group_relay)
                .transpose()?;
        }
        GroupSnapshotEnvelope::Ack => {
            update.relay = node
                .get_optional_child("relay")
                .map(parse_group_relay)
                .transpose()?;
        }
    }
    Ok(Some(update))
}

// These parsers run only on group-control stanzas. Keeping their validation
// paths out of callers avoids duplicating them under fat LTO.
#[cold]
#[inline(never)]
fn parse_group_info(
    node: &NodeRef<'_>,
    envelope: GroupSnapshotEnvelope,
    call_id: String,
    call_creator: Jid,
) -> Result<GroupCallUpdate, GroupCallParseError> {
    let mut attrs = node.attrs();
    let group_jid = attrs.optional_jid("group-jid");
    let media = required_string(&mut attrs, "media")?;
    // The initial offer's ack carries the authoritative roster as a partial snapshot: identity,
    // media and participants. The ordering `transaction-id` and the `connected-limit` are
    // update-plane state and arrive on the first `group_update`, so an ack that omits them is not
    // malformed and must not be refused. Zero is exactly the state a freshly acked offer is in:
    // no ordering transaction has been applied yet, and zero already means "no connected limit".
    // The signed `offer`/`group_update` envelopes still require both.
    let (transaction_id, connected_limit) = match envelope {
        GroupSnapshotEnvelope::Ack => (
            optional_u32(&mut attrs, "transaction-id")?.unwrap_or(0),
            optional_u32(&mut attrs, "connected-limit")?.unwrap_or(0),
        ),
        GroupSnapshotEnvelope::Offer | GroupSnapshotEnvelope::Update => (
            required_u32(&mut attrs, "transaction-id")?,
            required_u32(&mut attrs, "connected-limit")?,
        ),
    };
    let joinable = attrs.optional_string("joinable").as_deref() == Some("1");
    let rekey_requested = attrs.optional_string("rekey").as_deref() == Some("1");
    let mut participants = Vec::new();
    for child in node.children().unwrap_or_default() {
        if child.tag == "user" {
            participants.push(parse_group_participant(child)?);
        }
    }
    Ok(GroupCallUpdate::builder()
        .call_id(call_id)
        .call_creator(call_creator)
        .maybe_group_jid(group_jid)
        .transaction_id(transaction_id)
        .media(media)
        .connected_limit(connected_limit)
        .joinable(joinable)
        .av_upgradable(false)
        .rekey_requested(rekey_requested)
        .participants(participants)
        .build())
}

#[cold]
#[inline(never)]
fn parse_group_participant(
    node: &NodeRef<'_>,
) -> Result<GroupCallParticipant, GroupCallParseError> {
    let mut attrs = node.attrs();
    let jid = required_jid(&mut attrs, "jid")?;
    let pn = attrs.optional_jid("user_pn");
    let state = attrs
        .optional_string("state")
        .filter(|value| !value.is_empty())
        .map(|value| value.into_owned());
    let participant_type = attrs
        .optional_string("type")
        .map(|value| value.into_owned());
    // The service's NACK code for this entry (`<user error="...">`). It rides on the roster entry
    // itself, never on the ack, which is what keeps a `207` ack's success and this participant's
    // failure as two separate, separately preserved facts.
    let error = optional_u32(&mut attrs, "error")?;
    let mut devices = Vec::new();
    for child in node.children().unwrap_or_default() {
        if child.tag == "device" {
            devices.push(parse_group_device(child)?);
        }
    }
    Ok(GroupCallParticipant::builder()
        .jid(jid)
        .maybe_pn(pn)
        .maybe_state(state)
        .maybe_participant_type(participant_type)
        .maybe_error(error)
        .devices(devices)
        .build())
}

#[cold]
#[inline(never)]
fn parse_group_device(node: &NodeRef<'_>) -> Result<GroupCallDevice, GroupCallParseError> {
    let mut attrs = node.attrs();
    let jid = required_jid(&mut attrs, "jid")?;
    let platform = attrs
        .optional_string("platform")
        .map(|value| value.into_owned());
    let pid = optional_u32(&mut attrs, "pid")?;
    let (capability_version, capability) = match node.get_optional_child("capability") {
        Some(capability) => {
            let mut cap_attrs = capability.attrs();
            (
                optional_u32(&mut cap_attrs, "ver")?,
                capability.content_bytes().unwrap_or_default().to_vec(),
            )
        }
        None => (None, Vec::new()),
    };
    Ok(GroupCallDevice::builder()
        .jid(jid)
        .maybe_platform(platform)
        .maybe_pid(pid)
        .maybe_capability_version(capability_version)
        .capability(capability)
        .build())
}

#[cold]
#[inline(never)]
fn parse_group_relay(node: &NodeRef<'_>) -> Result<GroupCallRelay, GroupCallParseError> {
    let mut attrs = node.attrs();
    let transaction_id = optional_u32(&mut attrs, "transaction-id")?;
    let self_pid = optional_u32(&mut attrs, "self_pid")?;
    let uuid = required_string(&mut attrs, "uuid")?;
    let participant_uuid = required_string(&mut attrs, "participant_uuid")?;
    let attribute_padding = attrs.optional_string("attribute_padding").as_deref() == Some("1");
    let warp_mi_tag_len = optional_u32(&mut attrs, "warp_mi_tag_len")?;
    let children = node.children().unwrap_or_default();
    let content = |tag: &str| {
        children
            .iter()
            .find(|child| child.tag.as_ref() == tag)
            .and_then(NodeRef::content_bytes)
            .unwrap_or_default()
            .to_vec()
    };
    let mut endpoints = Vec::new();
    for child in children {
        if child.tag == "te2" {
            endpoints.push(parse_group_relay_endpoint(child)?);
        }
    }
    Ok(GroupCallRelay::builder()
        .maybe_transaction_id(transaction_id)
        .maybe_self_pid(self_pid)
        .uuid(uuid)
        .participant_uuid(participant_uuid)
        .attribute_padding(attribute_padding)
        .maybe_warp_mi_tag_len(warp_mi_tag_len)
        .key(content("key"))
        .hbh_key(content("hbh_key"))
        .tokens(parse_indexed_tokens(children, "token"))
        .auth_tokens(parse_indexed_tokens(children, "auth_token"))
        .endpoints(endpoints)
        .build())
}

#[cold]
#[inline(never)]
fn parse_group_relay_endpoint(
    node: &NodeRef<'_>,
) -> Result<GroupCallRelayEndpoint, GroupCallParseError> {
    let mut attrs = node.attrs();
    let relay_id = required_u32(&mut attrs, "relay_id")?;
    // A cross-region relay names its token with `xtoken_id` instead; rejecting it would drop
    // the whole update, relay included. Falls back like the direct path (#1912); a malformed
    // token_id is still rejected, as every integer here is.
    let token_id = match optional_u32(&mut attrs, "token_id")? {
        Some(token_id) => token_id,
        None => required_u32(&mut attrs, "xtoken_id")?,
    };
    // A relay granted without auth tokens omits it, and the ICE ufrag then comes from `token_id`.
    // Defaults like the direct path; a malformed one is still rejected.
    let auth_token_id = optional_u32(&mut attrs, "auth_token_id")?.unwrap_or_default();
    let relay_name = required_string(&mut attrs, "relay_name")?;
    let domain_name = attrs
        .optional_string("domain_name")
        .map(|value| value.into_owned());
    let rtt_ms = optional_u32(&mut attrs, "c2r_rtt")?;
    let is_fna = attrs.optional_string("is_fna").as_deref() == Some("1");
    let address = node.content_bytes().unwrap_or_default().to_vec();
    let (ipv4, port) = if let [a, b, c, d, high, low] = address.as_slice() {
        (
            Some(format!("{a}.{b}.{c}.{d}")),
            Some(u16::from_be_bytes([*high, *low])),
        )
    } else {
        (None, None)
    };
    Ok(GroupCallRelayEndpoint::builder()
        .relay_id(relay_id)
        .token_id(token_id)
        .auth_token_id(auth_token_id)
        .relay_name(relay_name)
        .maybe_domain_name(domain_name)
        .maybe_rtt_ms(rtt_ms)
        .is_fna(is_fna)
        .address(address)
        .maybe_ipv4(ipv4)
        .maybe_port(port)
        .build())
}

#[cold]
#[inline(never)]
fn parse_indexed_tokens(children: &[NodeRef<'_>], tag: &str) -> Vec<Vec<u8>> {
    let mut values = Vec::new();
    for child in children.iter().filter(|child| child.tag.as_ref() == tag) {
        let Some(value) = child.content_bytes() else {
            continue;
        };
        let index = child
            .attrs()
            .optional_string("id")
            .and_then(|raw| raw.parse::<usize>().ok())
            .unwrap_or(values.len());
        if index >= MAX_RELAY_TOKENS {
            continue;
        }
        if values.len() <= index {
            values.resize_with(index + 1, Vec::new);
        }
        values[index] = value.to_vec();
    }
    values
}

/// Build one keygen-v2 group epoch delivery.
#[cold]
pub fn build_group_enc_rekey(
    params: &GroupEncRekeyParams<'_>,
) -> Result<Node, GroupCallBuildError> {
    build_group_enc_rekey_for_role(params, crate::send::SenderIdentityRole::Companion)
}

/// Build with an explicitly validated sender role. Primary ADV omission follows
/// the same source-qualified policy as message and direct-call encryption.
pub fn build_group_enc_rekey_for_role(
    params: &GroupEncRekeyParams<'_>,
    sender_role: crate::send::SenderIdentityRole,
) -> Result<Node, GroupCallBuildError> {
    use crate::send::{PrimaryDeviceIdentityPolicy, SenderIdentityRole};
    sender_role.validate()?;
    let device_identity = match sender_role {
        SenderIdentityRole::MobilePrimary(PrimaryDeviceIdentityPolicy::Omit) => None,
        _ => params.device_identity,
    };
    validate_call_identity(params.call_id, params.id, params.call_creator)?;
    if params.transaction_id == 0 {
        return Err(GroupCallBuildError::MissingTransactionId);
    }
    if params.device_key.device_jid != *params.to {
        return Err(GroupCallBuildError::EpochTargetMismatch);
    }
    if params.device_key.ciphertext.is_empty() {
        return Err(GroupCallBuildError::EmptyEpochCiphertext);
    }
    if !matches!(params.device_key.enc_type.as_str(), "msg" | "pkmsg") {
        return Err(GroupCallBuildError::UnsupportedEpochEncryption);
    }
    if params.device_key.enc_type == "pkmsg"
        && device_identity.is_none()
        && sender_role == SenderIdentityRole::Companion
    {
        return Err(GroupCallBuildError::MissingDeviceIdentity);
    }
    let mut children = vec![
        NodeBuilder::new("encopt").attr("keygen", "2").build(),
        NodeBuilder::new("enc")
            .attr("v", "2")
            .attr("type", &params.device_key.enc_type)
            .attr("count", "0")
            .bytes(params.device_key.ciphertext.clone())
            .build(),
    ];
    if let Some(identity) = device_identity {
        children.push(
            NodeBuilder::new("device-identity")
                .bytes(identity.as_slice().to_vec())
                .build(),
        );
    }
    let action = NodeBuilder::new(CallActionTag::EncRekey.as_str())
        .attr("call-id", params.call_id)
        .attr("call-creator", params.call_creator)
        .attr("transaction-id", params.transaction_id.to_string())
        .children(children)
        .build();
    Ok(call_wrap(params.to, params.id, action))
}

/// Parse one keygen-v2 group epoch delivery.
#[cold]
pub fn parse_group_enc_rekey(node: &NodeRef<'_>) -> Result<GroupCallEncRekey, GroupCallParseError> {
    if node.tag.as_ref() != CallActionTag::EncRekey.as_str() {
        return Err(GroupCallParseError::ExpectedEncRekey);
    }
    let mut attrs = node.attrs();
    let call_id = required_string(&mut attrs, "call-id")?;
    let call_creator = required_jid(&mut attrs, "call-creator")?;
    let transaction_id = required_u32(&mut attrs, "transaction-id")?;
    finish_attrs(&attrs)?;
    let encopt = node
        .get_optional_child("encopt")
        .ok_or(GroupCallParseError::MissingEncopt)?;
    let enc = node
        .get_optional_child("enc")
        .ok_or(GroupCallParseError::MissingEnc)?;
    let mut encopt_attrs = encopt.attrs();
    let key_generation = required_u32(&mut encopt_attrs, "keygen")?;
    let mut enc_attrs = enc.attrs();
    let encryption_type = required_string(&mut enc_attrs, "type")?;
    let encryption_version = required_u32(&mut enc_attrs, "v")?;
    // WA Web reads `count` leniently: absent or unparsable is zero
    // (WAWebVoipValidateAndDecryptEnc).
    let retry_count = optional_u32(&mut enc_attrs, "count")
        .ok()
        .flatten()
        .unwrap_or(0);
    if key_generation != 2
        || encryption_version != 2
        || !matches!(encryption_type.as_str(), "msg" | "pkmsg")
    {
        return Err(GroupCallParseError::UnsupportedEpochEncryption);
    }
    let ciphertext = enc
        .content_bytes()
        .filter(|value| !value.is_empty())
        .ok_or(GroupCallParseError::MissingCiphertext)?
        .to_vec();
    Ok(GroupCallEncRekey::builder()
        .call_id(call_id)
        .call_creator(call_creator)
        .transaction_id(transaction_id)
        .key_generation(key_generation)
        .encryption_type(encryption_type)
        .encryption_version(encryption_version)
        .ciphertext(ciphertext)
        .retry_count(retry_count)
        .build())
}

/// The receipt that confirms an `<enc_rekey>` was decrypted. WA Web answers
/// this action with a receipt, never an `<ack>`:
/// `<receipt to id><enc_rekey call-id call-creator/></receipt>`
/// (`WAWebHandleVoipCall`, receipt builder for `TYPE.ENC_REKEY`).
pub fn build_enc_rekey_receipt(to: &Jid, stanza_id: &str, rekey: &GroupCallEncRekey) -> Node {
    NodeBuilder::new("receipt")
        .attr("to", to.clone())
        .attr("id", stanza_id)
        .children([NodeBuilder::new(CallActionTag::EncRekey.as_str())
            .attr("call-id", rekey.call_id.as_str())
            .attr("call-creator", rekey.call_creator.clone())
            .build()])
        .build()
}

/// The receipt that asks the sender to re-encrypt an `<enc_rekey>` this
/// device could not decrypt (`WAWebVoipSendGroupCallRekeyRetryReceiptJob`):
/// `type="enc_rekey_retry"`, an `<enc_rekey>` with `count` one past the one
/// received, and our Signal registration id.
pub fn build_enc_rekey_retry_receipt(
    to: &Jid,
    stanza_id: &str,
    rekey: &GroupCallEncRekey,
    registration_id: u32,
) -> Node {
    NodeBuilder::new("receipt")
        .attr("to", to.clone())
        .attr("id", stanza_id)
        .attr(
            "type",
            crate::types::presence::ReceiptType::EncRekeyRetry.as_wire_str(),
        )
        .children([
            NodeBuilder::new(CallActionTag::EncRekey.as_str())
                .attr("call-creator", rekey.call_creator.clone())
                .attr("call-id", rekey.call_id.as_str())
                .attr("count", (u64::from(rekey.retry_count) + 1).to_string())
                .build(),
            NodeBuilder::new("registration")
                .bytes(registration_id.to_be_bytes().to_vec())
                .build(),
        ])
        .build()
}

/// Build a call-link creation request.
#[cold]
pub fn build_call_link_create(
    media: CallLinkMedia,
    request_id: &str,
) -> Result<Node, GroupCallBuildError> {
    build_call_service_request(
        request_id,
        NodeBuilder::new("link_create")
            .attr("media", media.as_str())
            .build(),
    )
}

/// Build a call-link preview request.
#[cold]
pub fn build_call_link_query(
    token: &str,
    media: CallLinkMedia,
    request_id: &str,
) -> Result<Node, GroupCallBuildError> {
    if token.trim().is_empty() {
        return Err(GroupCallBuildError::MissingLinkToken);
    }
    build_call_service_request(
        request_id,
        NodeBuilder::new("link_query")
            .attr("token", token)
            .attr("media", media.as_str())
            .build(),
    )
}

/// Build a call-link join request with the media capabilities of this client.
#[cold]
pub fn build_call_link_join(
    token: &str,
    media: CallLinkMedia,
    request_id: &str,
) -> Result<Node, GroupCallBuildError> {
    let capability = if media == CallLinkMedia::Video {
        &CAPABILITY_VIDEO_OFFER
    } else {
        &CAPABILITY_OFFER
    };
    build_call_link_join_with_capability(token, media, request_id, capability)
}

/// Build a call-link join request with an explicit version-1 audio capability.
#[cold]
pub fn build_call_link_join_with_capability(
    token: &str,
    media: CallLinkMedia,
    request_id: &str,
    capability: &[u8],
) -> Result<Node, GroupCallBuildError> {
    if token.trim().is_empty() {
        return Err(GroupCallBuildError::MissingLinkToken);
    }
    if capability.is_empty() {
        return Err(GroupCallBuildError::MissingLinkCapability);
    }
    let mut children = vec![audio_opus("16000")];
    if media == CallLinkMedia::Video {
        children.push(
            NodeBuilder::new("video")
                .attr("dec", "H264")
                // No handle exists yet for the call being joined.
                .attr("device_orientation", "0")
                .build(),
        );
    }
    children.extend([
        NodeBuilder::new("net").attr("medium", "2").build(),
        NodeBuilder::new("capability")
            .attr("ver", "1")
            .bytes(capability.to_vec())
            .build(),
    ]);
    build_call_service_request(
        request_id,
        NodeBuilder::new("link_join")
            .attr("token", token)
            .attr("media", media.as_str())
            .children(children)
            .build(),
    )
}

#[cold]
#[inline(never)]
fn build_call_service_request(request_id: &str, action: Node) -> Result<Node, GroupCallBuildError> {
    if request_id.is_empty() {
        return Err(GroupCallBuildError::MissingRequestId);
    }
    Ok(call_wrap(&Jid::new("", Server::Call), request_id, action))
}

/// Parse a link-creation response.
#[cold]
pub fn parse_call_link_create_ack(node: &NodeRef<'_>) -> Result<CallLink, GroupCallParseError> {
    let child = validated_call_ack_child(node, "link_create")?;
    let mut attrs = child.attrs();
    let token = required_string(&mut attrs, "token")?;
    let media = parse_call_link_media(required_string(&mut attrs, "media")?)?;
    Ok(CallLink { token, media })
}

/// Parse a link-preview response.
#[cold]
pub fn parse_call_link_query_ack(
    node: &NodeRef<'_>,
) -> Result<CallLinkPreview, GroupCallParseError> {
    let child = validated_call_ack_child(node, "link_query")?;
    let mut attrs = child.attrs();
    let token = required_string(&mut attrs, "token")?;
    let media = parse_call_link_media(required_string(&mut attrs, "media")?)?;
    let creator = required_jid(&mut attrs, "link_creator")?;
    let creator_pn = attrs.optional_jid("link_creator_pn");
    let waiting = child.get_optional_child("waiting_room");
    let (waiting_room_enabled, is_admin) = waiting.map_or((false, false), |waiting| {
        let mut attrs = waiting.attrs();
        (
            bool_attr(&mut attrs, "enabled"),
            bool_attr(&mut attrs, "is_admin"),
        )
    });
    Ok(CallLinkPreview {
        token,
        media,
        creator,
        creator_pn,
        waiting_room_enabled,
        is_admin,
    })
}

/// Parse a link join that either admitted this endpoint or placed it in a waiting room.
#[cold]
pub fn parse_call_link_join_ack(
    node: &NodeRef<'_>,
    requested_token: &str,
) -> Result<CallLinkJoin, GroupCallParseError> {
    if requested_token.is_empty() {
        return Err(GroupCallParseError::EmptyRequestedToken);
    }
    validate_call_ack(node, "link_join")?;
    let waiting = node
        .get_optional_child("waiting_room")
        .map(parse_waiting_room)
        .transpose()?;
    let group = parse_initial_group_call_ack(node)?;
    let (media, call_id, call_creator, waiting_room_enabled, is_admin) = match (&waiting, &group) {
        (Some(waiting), _) => (
            waiting.media,
            waiting.call_id.clone(),
            waiting.call_creator.clone(),
            waiting.enabled,
            waiting.is_admin,
        ),
        (None, Some(group)) => (
            parse_call_link_media(group.media.clone())?,
            group.call_id.clone(),
            group.call_creator.clone(),
            false,
            false,
        ),
        (None, None) => return Err(GroupCallParseError::MissingJoinResult),
    };
    if waiting
        .as_ref()
        .is_some_and(|waiting| waiting.link_token != requested_token)
    {
        return Err(GroupCallParseError::WaitingRoomTokenMismatch);
    }
    if group.is_none() && !waiting_room_enabled {
        return Err(GroupCallParseError::WaitingRoomNotEnabled);
    }
    if let Some(group) = &group
        && (group.call_id != call_id || group.call_creator != call_creator)
    {
        return Err(GroupCallParseError::WaitingRoomIdentityMismatch);
    }
    if let Some(group) = &group
        && group.media != media.as_str()
    {
        return Err(GroupCallParseError::WaitingRoomMediaMismatch);
    }
    Ok(CallLinkJoin {
        token: requested_token.to_string(),
        media,
        call_id,
        call_creator,
        waiting_room_enabled,
        in_waiting_room: waiting.is_some() && waiting_room_enabled && group.is_none(),
        is_admin,
        waiting_room: waiting,
        group,
    })
}

/// Read the call id from a valid link-join ACK before waking its requester.
///
/// The read loop uses this to bind pre-registration controls to the exact call while the request
/// task is still asleep. Full token, media, roster, and creator validation remains in
/// [`parse_call_link_join_ack`].
pub fn parse_call_link_join_call_id(node: &NodeRef<'_>) -> Result<String, GroupCallParseError> {
    validate_call_ack(node, "link_join")?;
    let waiting_call_id = node
        .get_optional_child("waiting_room")
        .map(|waiting| required_string(&mut waiting.attrs(), "call-id"))
        .transpose()?;
    let group_call_id = node
        .get_optional_child("group_info")
        .map(|group| required_string(&mut group.attrs(), "call-id"))
        .transpose()?;
    match (waiting_call_id, group_call_id) {
        (Some(waiting), Some(group)) if waiting == group => Ok(waiting),
        (Some(_), Some(_)) => Err(GroupCallParseError::WaitingRoomIdentityMismatch),
        (Some(call_id), None) | (None, Some(call_id)) => Ok(call_id),
        (None, None) => Err(GroupCallParseError::MissingJoinResult),
    }
}

/// Parse one authoritative waiting-room update action.
#[cold]
pub fn parse_waiting_room_update(node: &NodeRef<'_>) -> Result<WaitingRoom, GroupCallParseError> {
    if node.tag.as_ref() != CallActionTag::WaitingRoomUpdate.as_str() {
        return Err(GroupCallParseError::ExpectedWaitingRoomUpdate);
    }
    let mut attrs = node.attrs();
    let call_id = required_string(&mut attrs, "call-id")?;
    let creator = required_jid(&mut attrs, "call-creator")?;
    finish_attrs(&attrs)?;
    let waiting = node
        .get_optional_child("waiting_room")
        .ok_or(GroupCallParseError::MissingWaitingRoom)?;
    let room = parse_waiting_room(waiting)?;
    if room.call_id != call_id || room.call_creator != creator {
        return Err(GroupCallParseError::WaitingRoomUpdateMismatch);
    }
    Ok(room)
}

#[cold]
#[inline(never)]
fn parse_waiting_room(node: &NodeRef<'_>) -> Result<WaitingRoom, GroupCallParseError> {
    if node.tag != "waiting_room" {
        return Err(GroupCallParseError::ExpectedWaitingRoom);
    }
    let mut attrs = node.attrs();
    let call_id = required_string(&mut attrs, "call-id")?;
    let call_creator = required_jid(&mut attrs, "call-creator")?;
    let link_token = required_string(&mut attrs, "link-token")?;
    let media = parse_call_link_media(required_string(&mut attrs, "media")?)?;
    let enabled = bool_attr(&mut attrs, "enabled");
    let is_admin = bool_attr(&mut attrs, "is_admin");
    let transaction_id = optional_u32(&mut attrs, "transaction-id")?;
    let mut users = Vec::new();
    let mut retained_bytes = 0usize;
    for child in node.children().unwrap_or_default() {
        if child.tag != "user" {
            continue;
        }
        if users.len() >= MAX_WAITING_ROOM_USERS {
            return Err(GroupCallParseError::WaitingRoomUserLimit);
        }
        let mut attrs = child.attrs();
        let user = WaitingRoomUser::builder()
            .jid(required_jid(&mut attrs, "jid")?)
            .maybe_pn(attrs.optional_jid("user_pn"))
            .state(required_string(&mut attrs, "state")?)
            .build();
        use crate::stats::HeapSize;
        retained_bytes = retained_bytes
            .saturating_add(size_of::<WaitingRoomUser>())
            .saturating_add(user.heap_bytes());
        if retained_bytes > MAX_WAITING_ROOM_RETAINED_BYTES {
            return Err(GroupCallParseError::WaitingRoomByteLimit);
        }
        users.push(user);
    }
    Ok(WaitingRoom::builder()
        .call_id(call_id)
        .call_creator(call_creator)
        .link_token(link_token)
        .media(media)
        .enabled(enabled)
        .is_admin(is_admin)
        .maybe_transaction_id(transaction_id)
        .users(users)
        .build())
}

/// Toggle approval requirements for a live link call.
#[cold]
pub fn build_waiting_room_toggle(
    call_id: &str,
    creator: &Jid,
    enabled: bool,
    request_id: &str,
) -> Result<Node, GroupCallBuildError> {
    validate_call_identity(call_id, request_id, creator)?;
    Ok(build_waiting_room_request(
        "waiting_room_toggle",
        call_id,
        creator,
        request_id,
        &[("enabled", if enabled { "1" } else { "0" })],
        Vec::new(),
    ))
}

/// Keep a pending call-link join alive.
#[cold]
pub fn build_waiting_room_heartbeat(
    call_id: &str,
    creator: &Jid,
    request_id: &str,
) -> Result<Node, GroupCallBuildError> {
    validate_call_identity(call_id, request_id, creator)?;
    Ok(build_waiting_room_request(
        "heartbeat",
        call_id,
        creator,
        request_id,
        &[("type", "waiting_room")],
        Vec::new(),
    ))
}

/// Admit one pending waiting-room user.
#[cold]
pub fn build_waiting_room_admit(
    call_id: &str,
    creator: &Jid,
    user: &Jid,
    request_id: &str,
) -> Result<Node, GroupCallBuildError> {
    validate_call_identity(call_id, request_id, creator)?;
    build_waiting_room_user_action("waiting_room_admit", call_id, creator, user, request_id)
}

/// Deny one pending waiting-room user.
#[cold]
pub fn build_waiting_room_deny(
    call_id: &str,
    creator: &Jid,
    user: &Jid,
    request_id: &str,
) -> Result<Node, GroupCallBuildError> {
    validate_call_identity(call_id, request_id, creator)?;
    build_waiting_room_user_action("waiting_room_deny", call_id, creator, user, request_id)
}

/// Validate the service acknowledgement for a waiting-room approval toggle.
pub fn parse_waiting_room_toggle_ack(node: &NodeRef<'_>) -> Result<(), GroupCallParseError> {
    validate_call_ack(node, "waiting_room_toggle")
}

/// Validate the service acknowledgement for admitting one waiting user.
pub fn parse_waiting_room_admit_ack(node: &NodeRef<'_>) -> Result<(), GroupCallParseError> {
    validate_call_ack(node, "waiting_room_admit")
}

/// Validate the service acknowledgement for denying one waiting user.
pub fn parse_waiting_room_deny_ack(node: &NodeRef<'_>) -> Result<(), GroupCallParseError> {
    validate_call_ack(node, "waiting_room_deny")
}

#[cold]
#[inline(never)]
fn build_waiting_room_user_action(
    tag: &'static str,
    call_id: &str,
    creator: &Jid,
    user: &Jid,
    request_id: &str,
) -> Result<Node, GroupCallBuildError> {
    if user.user.is_empty() {
        return Err(GroupCallBuildError::MissingWaitingRoomUser);
    }
    Ok(build_waiting_room_request(
        tag,
        call_id,
        creator,
        request_id,
        &[],
        vec![NodeBuilder::new("user").attr("jid", user).build()],
    ))
}

#[cold]
#[inline(never)]
fn build_waiting_room_request(
    tag: &'static str,
    call_id: &str,
    creator: &Jid,
    request_id: &str,
    extra_attrs: &[(&'static str, &'static str)],
    children: Vec<Node>,
) -> Node {
    let mut action = NodeBuilder::new(tag)
        .attr("call-id", call_id)
        .attr("call-creator", creator);
    for &(name, value) in extra_attrs {
        action = action.attr(name, value);
    }
    if !children.is_empty() {
        action = action.children(children);
    }
    call_wrap(&Jid::new(call_id, Server::Call), request_id, action.build())
}

/// Build a persistent raise/lower-hand transition.
#[cold]
pub fn build_raise_hand(
    call_id: &str,
    to: &Jid,
    creator: &Jid,
    request_id: &str,
    raised: bool,
) -> Result<Node, GroupCallBuildError> {
    validate_call_identity(call_id, request_id, creator)?;
    if to.user.is_empty() {
        return Err(GroupCallBuildError::MissingRaiseHandTarget);
    }
    Ok(call_wrap(
        to,
        request_id,
        NodeBuilder::new(CallActionTag::RaiseHand.as_str())
            .attr("call-id", call_id)
            .attr("call-creator", creator)
            .attr("action", "raise_hand")
            .children([NodeBuilder::new("raise_hand")
                .attr("raise-hand-state", if raised { "1" } else { "0" })
                .build()])
            .build(),
    ))
}

/// Parse a persistent raise/lower-hand transition.
#[cold]
pub fn parse_raise_hand(node: &NodeRef<'_>) -> Result<bool, GroupCallParseError> {
    if node.tag.as_ref() != CallActionTag::RaiseHand.as_str() {
        return Err(GroupCallParseError::ExpectedUserAction);
    }
    let mut attrs = node.attrs();
    let action = required_string(&mut attrs, "action")?;
    let _ = required_string(&mut attrs, "call-id")?;
    let _ = required_jid(&mut attrs, "call-creator")?;
    finish_attrs(&attrs)?;
    if action != "raise_hand" {
        return Err(GroupCallParseError::UnsupportedUserAction);
    }
    let state = node
        .get_optional_child("raise_hand")
        .ok_or(GroupCallParseError::MissingRaiseHand)?
        .attrs()
        .optional_string("raise-hand-state");
    match state.as_deref() {
        Some("1") => Ok(true),
        Some("0") => Ok(false),
        _ => Err(GroupCallParseError::InvalidRaiseHandState),
    }
}

/// Build one version-2 screen-share transition.
#[cold]
pub fn build_screen_share(
    call_id: &str,
    to: &Jid,
    creator: &Jid,
    request_id: &str,
    state: ScreenShareState,
    screen_share_id: Option<u32>,
) -> Result<Node, GroupCallBuildError> {
    validate_call_identity(call_id, request_id, creator)?;
    if to.user.is_empty() {
        return Err(GroupCallBuildError::MissingScreenShareTarget);
    }
    let mut action = NodeBuilder::new(CallActionTag::ScreenShare.as_str())
        .attr("call-id", call_id)
        .attr("call-creator", creator)
        .attr("screenshare_state", state.code().to_string())
        .attr("version", "2");
    if let Some(id) = screen_share_id {
        action = action.attr("screen_share_id", id.to_string());
    }
    Ok(call_wrap(to, request_id, action.build()))
}

/// Parse one versioned screen-share transition.
#[cold]
pub fn parse_screen_share(node: &NodeRef<'_>) -> Result<ScreenShare, GroupCallParseError> {
    if node.tag.as_ref() != CallActionTag::ScreenShare.as_str() {
        return Err(GroupCallParseError::ExpectedScreenShare);
    }
    let mut attrs = node.attrs();
    let _ = required_string(&mut attrs, "call-id")?;
    let _ = required_jid(&mut attrs, "call-creator")?;
    let state_value = required_u32(&mut attrs, "screenshare_state")?;
    let state_code =
        i32::try_from(state_value).map_err(|_| GroupCallParseError::UnsupportedScreenShareState)?;
    let state = ScreenShareState::try_from(state_code)
        .map_err(|_| GroupCallParseError::UnsupportedScreenShareState)?;
    let version = required_u32(&mut attrs, "version")?;
    let screen_share_id = optional_u32(&mut attrs, "screen_share_id")?;
    finish_attrs(&attrs)?;
    Ok(ScreenShare::builder()
        .state(state)
        .version(version)
        .maybe_screen_share_id(screen_share_id)
        .build())
}

/// Typed ACK for a received group-call control action.
#[cold]
pub fn build_call_control_ack(original: &NodeRef<'_>, action_type: &str) -> Option<Node> {
    build_typed_call_ack(original, action_type)
}

#[cold]
#[inline(never)]
fn validate_call_ack(node: &NodeRef<'_>, expected_type: &str) -> Result<(), GroupCallParseError> {
    let class = node.get_attr("class").map(|value| value.as_str());
    let response_type = node.get_attr("type").map(|value| value.as_str());
    if node.tag != "ack"
        || class.as_deref() != Some("call")
        || response_type.as_deref() != Some(expected_type)
    {
        return Err(GroupCallParseError::InvalidAckEnvelope {
            expected: expected_type.to_owned(),
        });
    }
    if let Some(error) = node
        .get_attr("error")
        .map(|value| value.as_str())
        .filter(|error| !error.is_empty())
    {
        return Err(GroupCallParseError::AckRejected {
            expected: expected_type.to_owned(),
            error: error.to_string(),
        });
    }
    Ok(())
}

#[inline(never)]
fn validated_call_ack_child<'a, 'b>(
    node: &'b NodeRef<'a>,
    expected_type: &str,
) -> Result<&'b NodeRef<'a>, GroupCallParseError> {
    validate_call_ack(node, expected_type)?;
    node.get_optional_child(expected_type)
        .ok_or_else(|| GroupCallParseError::MissingAckPayload {
            expected: expected_type.to_owned(),
        })
}

#[inline(never)]
fn parse_call_link_media(value: String) -> Result<CallLinkMedia, GroupCallParseError> {
    CallLinkMedia::try_from(value.as_str()).map_err(|_| GroupCallParseError::UnsupportedLinkMedia)
}

#[inline(never)]
fn bool_attr(attrs: &mut wacore_binary::AttrParserRef<'_>, name: &str) -> bool {
    attrs.optional_string(name).as_deref() == Some("1")
}

#[inline(never)]
fn finish_attrs(attrs: &wacore_binary::AttrParserRef<'_>) -> Result<(), GroupCallParseError> {
    attrs
        .finish()
        .map_err(|_| GroupCallParseError::UnexpectedAttributes)
}

fn required_string(
    attrs: &mut wacore_binary::AttrParserRef<'_>,
    name: &str,
) -> Result<String, GroupCallParseError> {
    attrs
        .optional_string(name)
        .filter(|value| !value.is_empty())
        .map(|value| value.into_owned())
        .ok_or(GroupCallParseError::MissingStringAttribute)
}

#[inline(never)]
fn required_jid(
    attrs: &mut wacore_binary::AttrParserRef<'_>,
    name: &str,
) -> Result<Jid, GroupCallParseError> {
    attrs
        .optional_jid(name)
        .ok_or(GroupCallParseError::MissingJidAttribute)
}

#[inline(never)]
fn required_u32(
    attrs: &mut wacore_binary::AttrParserRef<'_>,
    name: &str,
) -> Result<u32, GroupCallParseError> {
    optional_u32(attrs, name)?.ok_or(GroupCallParseError::MissingIntegerAttribute)
}

fn optional_u32(
    attrs: &mut wacore_binary::AttrParserRef<'_>,
    name: &str,
) -> Result<Option<u32>, GroupCallParseError> {
    let Some(raw) = attrs.optional_string(name) else {
        return Ok(None);
    };
    raw.parse::<u32>()
        .map(Some)
        .map_err(|_| GroupCallParseError::InvalidIntegerAttribute)
}

#[cold]
#[inline(never)]
fn audio_opus(rate: &str) -> Node {
    NodeBuilder::new("audio")
        .attr("enc", "opus")
        .attr("rate", rate)
        .build()
}

#[cold]
#[inline(never)]
/// Use the same codec names as the direct-call advertisement. The native
/// `fill_video` reader compares `enc` with `h.264`, while `dec` is a capability
/// string using `H264`. See `stanza::call` for the codec contract.
fn video_offer_node(device_orientation: u8) -> Node {
    NodeBuilder::new("video")
        .attr("enc", "h.264")
        .attr("dec", "H264")
        .attr("screen_width", "1920")
        .attr("screen_height", "1080")
        .attr("device_orientation", device_orientation.to_string())
        .build()
}

#[cold]
#[inline(never)]
fn destination_to(devices: &[Jid]) -> Node {
    NodeBuilder::new("destination")
        .children(
            devices
                .iter()
                .map(|jid| NodeBuilder::new("to").attr("jid", jid).build()),
        )
        .build()
}

#[cold]
#[inline(never)]
fn call_action(tag: &'static str, call_id: &str, creator: &Jid, children: Vec<Node>) -> Node {
    NodeBuilder::new(tag)
        .attr("call-id", call_id)
        .attr("call-creator", creator)
        .children(children)
        .build()
}

#[cold]
#[inline(never)]
fn call_wrap(to: &Jid, id: &str, action: Node) -> Node {
    NodeBuilder::new("call")
        .attr("to", to)
        .attr("id", id)
        .children([action])
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jid(user: &str, device: u8) -> Jid {
        Jid::new(user, Server::Lid).with_device(device as u16)
    }

    fn participant(user: &str, device: u8, capability: &[u8]) -> GroupCallParticipant {
        GroupCallParticipant {
            jid: Jid::new(user, Server::Lid),
            pn: None,
            state: None,
            participant_type: None,
            error: None,
            devices: vec![GroupCallDevice {
                jid: jid(user, device),
                platform: None,
                pid: None,
                capability_version: Some(1),
                capability: capability.to_vec(),
            }],
        }
    }

    fn child_tags(node: &Node) -> Vec<String> {
        let node_ref = node.as_node_ref();
        node_ref
            .children()
            .expect("children")
            .iter()
            .map(|child| child.tag.to_string())
            .collect()
    }

    fn action(node: &Node) -> &Node {
        match node.content.as_ref() {
            Some(wacore_binary::NodeContent::Nodes(children)) => {
                children.first().expect("one call action")
            }
            _ => panic!("one call action"),
        }
    }

    #[test]
    fn initial_group_offer_has_exact_route_order_and_video_capability() {
        let creator = jid("100001", 1);
        let participants = [
            participant("100001", 1, &CAPABILITY_OFFER),
            participant("200002", 2, &CAPABILITY_OFFER),
            participant("300003", 3, &CAPABILITY_OFFER),
        ];
        let group = Jid::new("1234567890-1111111111", Server::Group);
        let node = build_initial_group_offer(&InitialGroupOfferParams {
            call_id: "00aabbccddeeff001122334455667788",
            id: "REQ-1",
            call_creator: &creator,
            group_jid: Some(&group),
            participants: &participants,
            audio_rate: 16_000,
            video: true,
        })
        .expect("valid offer");

        assert_eq!(
            node.attrs.get("to").and_then(|value| value.to_jid()),
            Some(Jid::new("00aabbccddeeff001122334455667788", Server::Call))
        );
        assert_eq!(
            child_tags(action(&node)),
            ["audio", "video", "net", "group_info"]
        );
        let action = action(&node);
        let action_ref = action.as_node_ref();
        let action_children = action_ref.children().expect("group offer children");
        let audio = &action_children[0];
        assert_eq!(audio.attrs().optional_u64("rate"), Some(16_000));
        let mut video = action_children[1].attrs();
        assert_eq!(video.optional_string("enc").as_deref(), Some("h.264"));
        assert_eq!(video.optional_string("dec").as_deref(), Some("H264"));
        assert!(video.optional_string("orientation").is_none());
        assert_eq!(
            action
                .attrs
                .get("group-jid")
                .and_then(|value| value.to_jid()),
            Some(group.clone())
        );
        let mut parseable_action = action.clone();
        let wacore_binary::NodeContent::Nodes(parseable_children) =
            parseable_action.content.as_mut().expect("offer children")
        else {
            panic!("offer content must contain nodes");
        };
        let parseable_group_info = parseable_children
            .iter_mut()
            .find(|child| child.tag == "group_info")
            .expect("group_info");
        parseable_group_info.attrs.insert("transaction-id", "1");
        parseable_group_info.attrs.insert("connected-limit", "32");
        parseable_group_info.attrs.insert("media", "video");
        assert_eq!(
            parse_group_invite_snapshot(&parseable_action.as_node_ref())
                .expect("offer parses")
                .expect("group snapshot")
                .group_jid,
            Some(group),
            "the parser must preserve the group identity emitted on the offer envelope"
        );
        let action_ref = action.as_node_ref();
        let group_info = action_ref
            .get_optional_child("group_info")
            .expect("group_info");
        let group_users = group_info.children().expect("group users");
        assert!(
            group_users[0].attrs().optional_string("state").is_none(),
            "outbound offer participants must omit absent state instead of using a sentinel"
        );
        let creator_capability = group_users[0].children().unwrap()[0]
            .get_optional_child("capability")
            .expect("creator capability");
        assert_eq!(
            creator_capability.content_bytes(),
            Some(CAPABILITY_VIDEO_OFFER.as_slice())
        );
    }

    #[test]
    fn initial_group_offer_rejects_mismatched_group_jid() {
        let creator = jid("100001", 1);
        let participants = [
            participant("100001", 1, &CAPABILITY_OFFER),
            participant("200002", 2, &CAPABILITY_OFFER),
            participant("300003", 3, &CAPABILITY_OFFER),
        ];
        let group = Jid::new("1234567890-1111111111", Server::Group);
        let node = build_initial_group_offer(&InitialGroupOfferParams {
            call_id: "00aabbccddeeff001122334455667788",
            id: "REQ-1",
            call_creator: &creator,
            group_jid: Some(&group),
            participants: &participants,
            audio_rate: 16_000,
            video: false,
        })
        .expect("valid offer");

        let mut parseable_action = action(&node).clone();
        let wacore_binary::NodeContent::Nodes(children) =
            parseable_action.content.as_mut().expect("offer children")
        else {
            panic!("offer content must contain nodes");
        };
        let group_info = children
            .iter_mut()
            .find(|child| child.tag == "group_info")
            .expect("group_info");
        group_info.attrs.insert("transaction-id", "1");
        group_info.attrs.insert("connected-limit", "32");
        group_info.attrs.insert("media", "audio");
        group_info.attrs.insert(
            "group-jid",
            Jid::new("9876543210-2222222222", Server::Group),
        );

        let error = parse_group_invite_snapshot(&parseable_action.as_node_ref())
            .expect_err("mismatched group identities must be rejected");
        assert!(
            error
                .to_string()
                .contains("group_info group-jid does not match offer"),
            "unexpected parse error: {error:#}"
        );
    }

    #[test]
    fn initial_group_video_offer_preserves_standard_opus_capability_family() {
        let creator = jid("100001", 0);
        let participants = [
            participant("100001", 1, &CAPABILITY_STANDARD_OPUS_OFFER),
            participant("200002", 2, &CAPABILITY_OFFER),
            participant("300003", 3, &CAPABILITY_OFFER),
        ];
        let node = build_initial_group_offer(&InitialGroupOfferParams {
            call_id: "00aabbccddeeff001122334455667788",
            id: "REQ-1",
            call_creator: &creator,
            group_jid: None,
            participants: &participants,
            audio_rate: 16_000,
            video: true,
        })
        .expect("valid offer");
        let action_ref = action(&node).as_node_ref();
        let capability = action_ref
            .get_optional_child("group_info")
            .expect("group_info")
            .children()
            .expect("users")[0]
            .children()
            .expect("devices")[0]
            .get_optional_child("capability")
            .expect("creator capability");
        assert_eq!(
            capability.content_bytes(),
            Some(CAPABILITY_STANDARD_OPUS_VIDEO_OFFER.as_slice())
        );
    }

    #[test]
    fn initial_group_offer_validates_membership_and_group_jid() {
        let creator = jid("100001", 1);
        let too_small = [
            participant("100001", 1, &CAPABILITY_OFFER),
            participant("200002", 2, &CAPABILITY_OFFER),
        ];
        assert!(
            build_initial_group_offer(&InitialGroupOfferParams {
                call_id: "CID",
                id: "REQ",
                call_creator: &creator,
                group_jid: None,
                participants: &too_small,
                audio_rate: 16_000,
                video: false,
            })
            .is_err()
        );
        let enough = [
            participant("100001", 1, &CAPABILITY_OFFER),
            participant("200002", 2, &CAPABILITY_OFFER),
            participant("300003", 3, &CAPABILITY_OFFER),
        ];
        assert!(
            build_initial_group_offer(&InitialGroupOfferParams {
                call_id: "CID",
                id: "REQ",
                call_creator: &creator,
                group_jid: Some(&Jid::new("not-a-group", Server::Lid)),
                participants: &enough,
                audio_rate: 16_000,
                video: false,
            })
            .is_err()
        );
    }

    #[test]
    fn a_group_bound_offer_may_ring_one_other_member() {
        let creator = jid("100001", 1);
        let pair = [
            participant("100001", 1, &CAPABILITY_OFFER),
            participant("200002", 2, &CAPABILITY_OFFER),
        ];
        let group = Jid::new("1234567890-1111111111", Server::Group);
        let params = |group_jid, participants| InitialGroupOfferParams {
            call_id: "00aabbccddeeff001122334455667788",
            id: "REQ-1",
            call_creator: &creator,
            group_jid,
            participants,
            audio_rate: 16_000,
            video: false,
        };

        let node = build_initial_group_offer(&params(Some(&group), &pair))
            .expect("a two-person group's call is a group offer");
        let offer = action(&node);
        assert_eq!(
            offer
                .attrs
                .get("group-jid")
                .and_then(|value| value.to_jid()),
            Some(group.clone())
        );
        let node_ref = node.as_node_ref();
        let users = node_ref.children().expect("call action")[0]
            .get_optional_child("group_info")
            .expect("group info")
            .children()
            .expect("group users")
            .len();
        assert_eq!(users, 2, "self and the one other member");

        let err = build_initial_group_offer(&params(None, &pair))
            .expect_err("an ad-hoc call to one person is a 1:1 call");
        assert!(matches!(err, GroupCallBuildError::OfferNeedsTwoRemotes));
        assert_eq!(
            err.to_string(),
            "group offer requires self and at least two remote participants"
        );
        let err = build_initial_group_offer(&params(Some(&group), &pair[..1]))
            .expect_err("a group-bound call still rings someone");
        assert!(matches!(err, GroupCallBuildError::GroupOfferNeedsRemote));
        assert_eq!(
            err.to_string(),
            "group-bound offer requires self and at least one remote participant"
        );
    }

    #[test]
    fn participant_invite_keeps_destination_before_roster() {
        let creator = jid("100001", 1);
        let target = Jid::new("400004", Server::Lid);
        let target_devices = [jid("400004", 4), jid("400004", 5)];
        let roster = [
            participant("100001", 1, &CAPABILITY_OFFER),
            participant("200002", 2, &CAPABILITY_OFFER),
        ];
        let node = build_group_invite_offer(&GroupInviteOfferParams {
            call_id: "CID",
            id: "REQ",
            to: &target,
            call_creator: &creator,
            target_devices: &target_devices,
            participants: &roster,
            video: true,
            device_orientation: 2,
        })
        .expect("valid invite");
        assert_eq!(
            child_tags(action(&node)),
            ["audio", "video", "net", "destination", "group_info"]
        );
        assert_eq!(
            action(&node)
                .children()
                .into_iter()
                .flatten()
                .find(|child| child.tag == "video")
                .and_then(|video| video.attrs().optional_string("device_orientation"))
                .as_deref(),
            Some("2"),
            "an invitation sent from a rotated camera has to describe that camera"
        );
        let action_node = action(&node);
        let action_ref = action_node.as_node_ref();
        let destination = action_ref.get_optional_child("destination").unwrap();
        let addressed = destination
            .children()
            .unwrap()
            .iter()
            .filter_map(|child| child.get_attr("jid").and_then(|value| value.to_jid()))
            .collect::<Vec<_>>();
        assert_eq!(addressed, target_devices);
    }

    #[test]
    fn active_group_preaccept_and_accept_use_call_scoped_routing() {
        let creator = jid("111111111111111", 0);
        let preaccept =
            build_active_group_preaccept("ACTIVE-CALL", &creator, "PRE-ID", CallMedia::Video)
                .unwrap();
        assert_eq!(
            preaccept.as_node_ref().attrs().optional_jid("to").unwrap(),
            Jid::new("ACTIVE-CALL", Server::Call)
        );
        assert_eq!(
            child_tags(action(&preaccept)),
            ["audio", "video", "encopt", "capability"]
        );

        let accept =
            build_active_group_accept("ACTIVE-CALL", &creator, "ACCEPT-ID", CallMedia::Video)
                .unwrap();
        assert_eq!(
            accept.as_node_ref().attrs().optional_jid("to").unwrap(),
            Jid::new("ACTIVE-CALL", Server::Call)
        );
        assert_eq!(
            child_tags(action(&accept)),
            ["audio", "video", "net", "encopt"]
        );
        assert!(
            action(&accept)
                .as_node_ref()
                .get_optional_child("metadata")
                .is_none()
        );
    }

    #[test]
    fn group_update_preserves_transaction_roster_relay_and_rekey() {
        let creator = jid("100001", 1);
        let device = jid("200002", 2);
        let node = NodeBuilder::new(CallActionTag::GroupUpdate.as_str())
            .attr("call-id", "CID")
            .attr("call-creator", &creator)
            .children([
                NodeBuilder::new("group_info")
                    .attr("transaction-id", "7")
                    .attr("media", "video")
                    .attr("connected-limit", "8")
                    .attr("joinable", "1")
                    .attr("rekey", "1")
                    .children([NodeBuilder::new("user")
                        .attr("jid", Jid::new("200002", Server::Lid))
                        .attr("state", "connected")
                        .children([NodeBuilder::new("device")
                            .attr("jid", &device)
                            .attr("pid", "22")
                            .attr("platform", "web")
                            .build()])
                        .build()])
                    .build(),
                NodeBuilder::new("av_upgrade")
                    .attr("av-upgradable", "1")
                    .build(),
                NodeBuilder::new("relay")
                    .attr("transaction-id", "7")
                    .attr("self_pid", "11")
                    .attr("uuid", "relay-uuid")
                    .attr("participant_uuid", "participant-uuid")
                    .attr("warp_mi_tag_len", "8")
                    .children([
                        NodeBuilder::new("key").bytes(b"relay-key".to_vec()).build(),
                        NodeBuilder::new("hbh_key")
                            .bytes(b"hbh-key".to_vec())
                            .build(),
                        NodeBuilder::new("token")
                            .attr("id", "0")
                            .bytes(b"token".to_vec())
                            .build(),
                        NodeBuilder::new("auth_token")
                            .attr("id", "0")
                            .bytes(b"auth".to_vec())
                            .build(),
                        NodeBuilder::new("te2")
                            .attr("relay_id", "3")
                            .attr("token_id", "0")
                            .attr("auth_token_id", "0")
                            .attr("relay_name", "zrh1c01")
                            .attr("c2r_rtt", "24")
                            .attr("is_fna", "0")
                            .bytes(vec![1, 2, 3, 4, 0x1f, 0x90])
                            .build(),
                    ])
                    .build(),
            ])
            .build();

        let update = parse_group_update(&node.as_node_ref()).expect("valid update");
        assert_eq!(update.transaction_id, 7);
        assert_eq!(update.media, "video");
        assert!(update.joinable);
        assert!(update.av_upgradable);
        assert!(update.rekey_requested);
        assert_eq!(update.participants[0].devices[0].pid, Some(22));
        let relay = update.relay.expect("relay");
        assert_eq!(relay.self_pid, Some(11));
        assert_eq!(relay.key.as_slice(), b"relay-key");
        assert_eq!(
            relay.tokens,
            [crate::types::byte_roles::RelayToken::from_vec(
                b"token".to_vec()
            )]
        );
        assert_eq!(relay.endpoints[0].ipv4.as_deref(), Some("1.2.3.4"));
        assert_eq!(relay.endpoints[0].port, Some(8080));
    }

    #[test]
    fn group_offer_preserves_nested_joinable_when_wrapper_is_silent() {
        let creator = jid("100001", 1);
        let offer = NodeBuilder::new(CallActionTag::Offer.as_str())
            .attr("call-id", "CID")
            .attr("call-creator", &creator)
            .children([NodeBuilder::new("group_info")
                .attr("transaction-id", "7")
                .attr("media", "audio")
                .attr("connected-limit", "8")
                .attr("joinable", "1")
                .build()])
            .build();

        let update = parse_group_invite_snapshot(&offer.as_node_ref())
            .expect("valid offer")
            .expect("group snapshot");
        assert!(update.joinable);
    }

    /// The live call service answers an initial group offer with an ack whose `group_info` is a
    /// partial snapshot: identity, media and roster, but none of the update-plane integers. Those
    /// arrive on the first `group_update`, so such an ack must parse rather than be refused as a
    /// missing integer, with the ordering transaction at zero and no connected limit.
    #[test]
    fn group_offer_ack_without_update_plane_integers_parses() {
        let creator = jid("100001", 1);
        let ack = NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "offer")
            .attr("id", "REQ-1")
            .children([NodeBuilder::new("group_info")
                .attr("call-id", "CID")
                .attr("call-creator", &creator)
                .attr("media", "audio")
                .children([NodeBuilder::new("user")
                    .attr("jid", &creator)
                    .children([NodeBuilder::new("device")
                        .attr("jid", jid("100001", 1))
                        .build()])
                    .build()])
                .build()])
            .build();

        let update = parse_initial_group_call_ack(&ack.as_node_ref())
            .expect("a partial ack snapshot parses")
            .expect("group snapshot");
        assert_eq!(update.call_id, "CID");
        assert_eq!(update.call_creator, creator);
        assert_eq!(update.media, "audio");
        assert_eq!(update.transaction_id, 0);
        assert_eq!(update.connected_limit, 0);
        assert_eq!(update.participants.len(), 1);
    }

    /// An ack that does carry the update-plane integers keeps them: the ack envelope tolerates
    /// their absence, it does not discard what the service actually sent.
    #[test]
    fn group_offer_ack_keeps_update_plane_integers_when_present() {
        let creator = jid("100001", 1);
        let ack = NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "offer")
            .children([NodeBuilder::new("group_info")
                .attr("call-id", "CID")
                .attr("call-creator", &creator)
                .attr("media", "audio")
                .attr("transaction-id", "13")
                .attr("connected-limit", "32")
                .build()])
            .build();

        let update = parse_initial_group_call_ack(&ack.as_node_ref())
            .expect("an ack carrying the update-plane integers parses")
            .expect("group snapshot");
        assert_eq!(update.transaction_id, 13);
        assert_eq!(update.connected_limit, 32);
    }

    /// The service refuses a group offer it will not serve by naming an error code on the ack
    /// instead of returning a snapshot; 427 is the code it returns where group calling from a
    /// linked device is not enabled for the account. The refusal must be reported as one, not read
    /// as a malformed snapshot or a missing integer.
    #[test]
    fn group_offer_ack_naming_error_427_is_a_refusal() {
        let creator = jid("100001", 1);
        let ack = NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "offer")
            .attr("error", "427")
            .children([NodeBuilder::new("group_info")
                .attr("call-id", "CID")
                .attr("call-creator", &creator)
                .attr("media", "audio")
                .build()])
            .build();
        let error = parse_initial_group_call_ack(&ack.as_node_ref())
            .expect_err("a refusal is not a snapshot");
        assert!(matches!(&error, GroupCallParseError::OfferRejected(code) if code == "427"));
        assert!(
            error.to_string().contains("rejected with error 427"),
            "unexpected parse error: {error:#}"
        );
    }

    /// Only the ack relaxes the two update-plane integers. An empty `error` attribute is not a
    /// refusal either, so a partial ack that the service left an empty code on still parses.
    #[test]
    fn group_offer_ack_treats_an_empty_error_as_no_refusal() {
        let creator = jid("100001", 1);
        let ack = NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "offer")
            .attr("error", "")
            .children([NodeBuilder::new("group_info")
                .attr("call-id", "CID")
                .attr("call-creator", &creator)
                .attr("media", "audio")
                .build()])
            .build();
        let update = parse_initial_group_call_ack(&ack.as_node_ref())
            .expect("an empty error code is not a refusal")
            .expect("group snapshot");
        assert_eq!(update.transaction_id, 0);
    }

    /// The synthetic ack the status cases share: a complete `group_info` beside whatever
    /// top-level `error` and per-entry `error` the case under test needs.
    fn synthetic_status_ack(status: Option<&str>, participant_error: Option<&str>) -> Node {
        let creator = jid("100001", 1);
        let mut user = NodeBuilder::new("user")
            .attr("jid", &creator)
            .children([NodeBuilder::new("device")
                .attr("jid", jid("100001", 1))
                .build()]);
        if let Some(code) = participant_error {
            user = user.attr("error", code);
        }
        let mut ack = NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "offer")
            .attr("id", "REQ-1")
            .children([NodeBuilder::new("group_info")
                .attr("call-id", "SYNTHETIC")
                .attr("call-creator", &creator)
                .attr("media", "audio")
                .attr("transaction-id", "1")
                .attr("connected-limit", "32")
                .children([user.build()])
                .build()]);
        if let Some(code) = status {
            ack = ack.attr("error", code);
        }
        ack.build()
    }

    /// No `error` attribute is status `0` — the default WA Web dispatches — so the ack's
    /// snapshot is processed instead of being read as a refusal.
    #[test]
    fn an_offer_ack_without_a_status_is_a_success() {
        let update = parse_initial_group_call_ack(&synthetic_status_ack(None, None).as_node_ref())
            .expect("a status-less ack parses")
            .expect("group snapshot");
        assert_eq!(update.call_id, "SYNTHETIC");
        assert_eq!(update.transaction_id, 1);
        assert_eq!(update.connected_limit, 32);
        assert_eq!(update.participants.len(), 1);
    }

    /// `error="0"` is an explicit success: the complete snapshot beside it is processed.
    #[test]
    fn an_offer_ack_with_status_zero_is_a_success() {
        let ack = synthetic_status_ack(Some("0"), None);
        let update = parse_initial_group_call_ack(&ack.as_node_ref())
            .expect("status 0 is a success")
            .expect("group snapshot");
        assert_eq!(update.call_id, "SYNTHETIC");
        assert_eq!(update.transaction_id, 1);
        assert_eq!(update.connected_limit, 32);
    }

    /// `error="207"` is multi-status: the ack was served while individual participants failed,
    /// so the snapshot beside it is still processed rather than refused as a whole-call error.
    #[test]
    fn an_offer_ack_with_status_207_keeps_its_snapshot() {
        let ack = synthetic_status_ack(Some("207"), None);
        let update = parse_initial_group_call_ack(&ack.as_node_ref())
            .expect("multi-status is not a refusal")
            .expect("group snapshot");
        assert_eq!(update.call_id, "SYNTHETIC");
        assert_eq!(update.media, "audio");
        assert_eq!(update.participants.len(), 1);
    }

    /// On a `207` ack the two errors stay apart: the ack's status says the call was served, and
    /// the failing participant's code rides on that participant's own entry.
    #[test]
    fn a_207_ack_keeps_its_status_and_its_participant_errors_separate() {
        let ack = synthetic_status_ack(Some("207"), Some("487"));
        let update = parse_initial_group_call_ack(&ack.as_node_ref())
            .expect("multi-status still delivers the call's snapshot")
            .expect("group snapshot");
        assert_eq!(update.call_id, "SYNTHETIC", "the ack itself was served");
        assert_eq!(update.participants.len(), 1);
        assert_eq!(
            update.participants[0].error,
            Some(487),
            "the participant's own failure is preserved on its entry, not folded into the ack"
        );
    }

    /// An unknown status is never silently a success: the code the service named comes back as a
    /// refusal with that code intact, exactly like a known one.
    #[test]
    fn an_offer_ack_with_an_unknown_status_is_not_a_success() {
        let ack = synthetic_status_ack(Some("500"), None);
        let error = parse_initial_group_call_ack(&ack.as_node_ref())
            .expect_err("an unknown status must not be read as success");
        assert!(
            error.to_string().contains("rejected with error 500"),
            "unexpected parse error: {error:#}"
        );
    }

    /// A served status says nothing about the snapshot's integrity: `group_info` that is broken
    /// or absent is still refused under `0` and `207` alike, and no snapshot is fabricated.
    #[test]
    fn a_success_status_does_not_warrant_a_broken_snapshot() {
        let creator = jid("100001", 1);
        for status in ["0", "207"] {
            let no_identity = NodeBuilder::new("ack")
                .attr("class", "call")
                .attr("type", "offer")
                .attr("error", status)
                .children([NodeBuilder::new("group_info")
                    .attr("call-creator", &creator)
                    .attr("media", "audio")
                    .build()])
                .build();
            assert!(
                parse_initial_group_call_ack(&no_identity.as_node_ref()).is_err(),
                "status {status} must not warrant a snapshot without its identity"
            );

            let no_media = NodeBuilder::new("ack")
                .attr("class", "call")
                .attr("type", "offer")
                .attr("error", status)
                .children([NodeBuilder::new("group_info")
                    .attr("call-id", "SYNTHETIC")
                    .attr("call-creator", &creator)
                    .build()])
                .build();
            assert!(
                parse_initial_group_call_ack(&no_media.as_node_ref()).is_err(),
                "status {status} must not warrant a snapshot without its media"
            );

            let bare = NodeBuilder::new("ack")
                .attr("class", "call")
                .attr("type", "offer")
                .attr("error", status)
                .build();
            assert_eq!(
                parse_initial_group_call_ack(&bare.as_node_ref()).expect("a bare ack parses"),
                None,
                "status {status} must not fabricate the group snapshot it does not carry"
            );
        }
    }

    /// The signed `offer` snapshot and the `group_update` envelope still require both update-plane
    /// integers: the relaxation is scoped to the ack, not applied to the protocol at large.
    #[test]
    fn only_the_ack_relaxes_the_update_plane_integers() {
        let creator = jid("100001", 1);
        let offer = NodeBuilder::new(CallActionTag::Offer.as_str())
            .attr("call-id", "CID")
            .attr("call-creator", &creator)
            .children([NodeBuilder::new("group_info")
                .attr("media", "audio")
                .build()])
            .build();
        assert!(
            parse_group_invite_snapshot(&offer.as_node_ref()).is_err(),
            "an offer snapshot without the update-plane integers is still malformed"
        );
    }

    /// An ack whose present integer is not a number, and an ack-shaped node sent to the strict
    /// `group_update` parser, are both refused rather than parsed into a snapshot.
    #[test]
    fn group_offer_ack_rejects_malformed_integers_and_a_wrong_envelope() {
        let creator = jid("100001", 1);
        let malformed = NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "offer")
            .children([NodeBuilder::new("group_info")
                .attr("call-id", "CID")
                .attr("call-creator", &creator)
                .attr("media", "audio")
                .attr("transaction-id", "not-a-number")
                .build()])
            .build();
        assert!(parse_initial_group_call_ack(&malformed.as_node_ref()).is_err());

        let no_media = NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "offer")
            .children([NodeBuilder::new("group_info")
                .attr("call-id", "CID")
                .attr("call-creator", &creator)
                .build()])
            .build();
        assert!(parse_initial_group_call_ack(&no_media.as_node_ref()).is_err());

        let update = NodeBuilder::new(CallActionTag::GroupUpdate.as_str())
            .attr("call-id", "CID")
            .attr("call-creator", &creator)
            .children([NodeBuilder::new("group_info")
                .attr("call-id", "CID")
                .attr("call-creator", &creator)
                .attr("media", "audio")
                .build()])
            .build();
        assert!(
            parse_initial_group_call_ack(&update.as_node_ref()).is_err(),
            "a group_update is not an ack envelope"
        );
        assert!(parse_group_update(&update.as_node_ref()).is_err());
    }

    #[test]
    fn group_participant_state_is_optional_and_empty_is_absent() {
        let creator = jid("100001", 1);
        for state in [None, Some("")] {
            let mut user = NodeBuilder::new("user")
                .attr("jid", Jid::new("200002", Server::Lid))
                .children([NodeBuilder::new("device")
                    .attr("jid", jid("200002", 2))
                    .build()]);
            if let Some(state) = state {
                user = user.attr("state", state);
            }
            let node = NodeBuilder::new("group_update")
                .attr("call-id", "CID")
                .attr("call-creator", &creator)
                .children([NodeBuilder::new("group_info")
                    .attr("transaction-id", "7")
                    .attr("media", "audio")
                    .attr("connected-limit", "8")
                    .children([user.build()])
                    .build()])
                .build();

            let update = parse_group_update(&node.as_node_ref()).expect("optional state parses");
            assert_eq!(update.participants[0].state, None);
        }
    }

    #[test]
    fn group_update_rejects_missing_and_invalid_transaction_fields() {
        let creator = jid("100001", 1);
        for transaction in [None, Some("not-a-number")] {
            let mut info = NodeBuilder::new("group_info")
                .attr("media", "audio")
                .attr("connected-limit", "8");
            if let Some(transaction) = transaction {
                info = info.attr("transaction-id", transaction);
            }
            let node = NodeBuilder::new("group_update")
                .attr("call-id", "CID")
                .attr("call-creator", &creator)
                .children([info.build()])
                .build();
            assert!(parse_group_update(&node.as_node_ref()).is_err());
        }
    }

    #[test]
    fn group_epoch_round_trips_and_rejects_wrong_target() {
        let creator = jid("100001", 1);
        let target = jid("200002", 2);
        let key = OfferDeviceKey {
            device_jid: target.clone(),
            ciphertext: vec![1, 2, 3],
            enc_type: "msg".to_string(),
        };
        let node = build_group_enc_rekey(&GroupEncRekeyParams {
            call_id: "CID",
            id: "REQ",
            to: &target,
            call_creator: &creator,
            transaction_id: 9,
            device_key: &key,
            device_identity: None,
        })
        .expect("valid group rekey");
        let parsed = parse_group_enc_rekey(&action(&node).as_node_ref()).expect("parse rekey");
        assert_eq!(parsed.transaction_id, 9);
        assert_eq!(parsed.key_generation, 2);
        assert_eq!(parsed.encryption_type, "msg");
        assert_eq!(parsed.ciphertext, [1, 2, 3]);

        let wrong = jid("300003", 3);
        assert!(
            build_group_enc_rekey(&GroupEncRekeyParams {
                call_id: "CID",
                id: "REQ",
                to: &wrong,
                call_creator: &creator,
                transaction_id: 9,
                device_key: &key,
                device_identity: None,
            })
            .is_err()
        );
    }

    #[test]
    fn enc_rekey_receipts_match_wa_web_shape() {
        // WAWebHandleVoipCall receipt builder (TYPE.ENC_REKEY) and
        // WAWebVoipSendGroupCallRekeyRetryReceiptJob.
        let creator = jid("100001", 1);
        let sender = jid("200002", 2);
        let rekey = GroupCallEncRekey::builder()
            .call_id("CID".to_string())
            .call_creator(creator.clone())
            .transaction_id(3)
            .key_generation(2)
            .encryption_type("msg".to_string())
            .encryption_version(2)
            .ciphertext(vec![1])
            .retry_count(1)
            .build();

        let ok = build_enc_rekey_receipt(&sender, "STANZA", &rekey);
        let ok = ok.as_node_ref();
        assert_eq!(ok.tag.as_ref(), "receipt");
        assert_eq!(
            ok.get_attr("to").map(|v| v.as_str().into_owned()),
            Some(sender.to_string())
        );
        assert_eq!(
            ok.get_attr("id").map(|v| v.as_str().into_owned()),
            Some("STANZA".into())
        );
        assert!(ok.get_attr("type").is_none());
        let child = ok.get_optional_child("enc_rekey").expect("enc_rekey child");
        assert_eq!(
            child.get_attr("call-id").map(|v| v.as_str().into_owned()),
            Some("CID".into())
        );
        assert_eq!(
            child
                .get_attr("call-creator")
                .map(|v| v.as_str().into_owned()),
            Some(creator.to_string())
        );
        assert!(child.get_attr("count").is_none());

        let retry = build_enc_rekey_retry_receipt(&sender, "STANZA", &rekey, 0x0102_0304);
        let retry = retry.as_node_ref();
        assert_eq!(
            retry.get_attr("type").map(|v| v.as_str().into_owned()),
            Some("enc_rekey_retry".into())
        );
        let child = retry
            .get_optional_child("enc_rekey")
            .expect("enc_rekey child");
        assert_eq!(
            child.get_attr("count").map(|v| v.as_str().into_owned()),
            Some("2".into())
        );
        let registration = retry
            .get_optional_child("registration")
            .expect("registration");
        assert_eq!(registration.content_bytes(), Some(&[1u8, 2, 3, 4][..]));

        // The count is one past the received one even at the u32 limit.
        let max = GroupCallEncRekey::builder()
            .call_id("CID".to_string())
            .call_creator(creator.clone())
            .transaction_id(3)
            .key_generation(2)
            .encryption_type("msg".to_string())
            .encryption_version(2)
            .ciphertext(vec![1])
            .retry_count(u32::MAX)
            .build();
        let retry = build_enc_rekey_retry_receipt(&sender, "STANZA", &max, 1);
        let count = retry
            .as_node_ref()
            .get_optional_child("enc_rekey")
            .and_then(|child| child.get_attr("count").map(|v| v.as_str().into_owned()));
        assert_eq!(count.as_deref(), Some("4294967296"));
    }

    #[test]
    fn enc_rekey_reads_the_retry_count() {
        let creator = jid("100001", 1);
        let node = NodeBuilder::new("enc_rekey")
            .attr("call-id", "CID")
            .attr("call-creator", creator)
            .attr("transaction-id", "4")
            .children([
                NodeBuilder::new("encopt").attr("keygen", "2").build(),
                NodeBuilder::new("enc")
                    .attr("type", "msg")
                    .attr("v", "2")
                    .attr("count", "2")
                    .bytes(vec![9])
                    .build(),
            ])
            .build();
        assert_eq!(
            parse_group_enc_rekey(&node.as_node_ref())
                .unwrap()
                .retry_count,
            2
        );
    }

    #[test]
    fn primary_group_epoch_identity_profiles_are_explicit_and_unknown_fails_closed() {
        use crate::send::{
            PrimaryDeviceIdentityPolicy::{AttachWhenAvailable, Omit},
            SenderIdentityRole,
        };
        let creator = jid("100001", 0);
        let target = jid("200002", 2);
        let identity = crate::types::byte_roles::DeviceIdentityBytes::from_vec(vec![7, 8, 9]);
        for enc_type in ["pkmsg", "msg"] {
            let key = OfferDeviceKey {
                device_jid: target.clone(),
                ciphertext: vec![4, 5, 6],
                enc_type: enc_type.into(),
            };
            for supplied in [None, Some(&identity)] {
                let params = GroupEncRekeyParams {
                    call_id: "CID",
                    id: "REQ",
                    to: &target,
                    call_creator: &creator,
                    transaction_id: 10,
                    device_key: &key,
                    device_identity: supplied,
                };
                assert!(
                    build_group_enc_rekey_for_role(&params, SenderIdentityRole::Unknown).is_err()
                );
                for policy in [Omit, AttachWhenAvailable] {
                    let node = build_group_enc_rekey_for_role(
                        &params,
                        SenderIdentityRole::MobilePrimary(policy),
                    )
                    .expect("explicit primary profile");
                    let rekey = action(&node).as_node_ref();
                    assert_eq!(
                        rekey
                            .get_optional_child("enc")
                            .unwrap()
                            .attrs()
                            .optional_string("type")
                            .as_deref(),
                        Some(enc_type)
                    );
                    let encoded_identity = rekey
                        .get_optional_child("device-identity")
                        .and_then(|node| node.content_bytes());
                    assert_eq!(
                        encoded_identity,
                        if policy == Omit {
                            None
                        } else {
                            supplied.map(|identity| identity.as_slice())
                        }
                    );
                }
            }
        }
    }

    #[test]
    fn prekey_group_epoch_includes_device_identity() {
        let creator = jid("100001", 1);
        let target = jid("200002", 2);
        let key = OfferDeviceKey {
            device_jid: target.clone(),
            ciphertext: vec![4, 5, 6],
            enc_type: "pkmsg".to_string(),
        };
        assert!(
            build_group_enc_rekey(&GroupEncRekeyParams {
                call_id: "CID",
                id: "REQ",
                to: &target,
                call_creator: &creator,
                transaction_id: 10,
                device_key: &key,
                device_identity: None,
            })
            .is_err(),
            "a pre-key envelope is unusable without the sender's ADV identity"
        );

        let identity = crate::types::byte_roles::DeviceIdentityBytes::from_vec(vec![7, 8, 9]);
        let node = build_group_enc_rekey(&GroupEncRekeyParams {
            call_id: "CID",
            id: "REQ",
            to: &target,
            call_creator: &creator,
            transaction_id: 10,
            device_key: &key,
            device_identity: Some(&identity),
        })
        .expect("pre-key rekey with identity");
        let rekey = action(&node);
        assert_eq!(child_tags(rekey), ["encopt", "enc", "device-identity"]);
        assert_eq!(
            rekey
                .as_node_ref()
                .get_optional_child("device-identity")
                .and_then(|child| child.content_bytes()),
            Some(identity.as_slice())
        );
    }

    #[test]
    fn call_link_builders_match_service_and_call_scoped_routes() {
        let create = build_call_link_create(CallLinkMedia::Video, "REQ-1").unwrap();
        assert_eq!(
            create.attrs.get("to").and_then(|value| value.to_jid()),
            Some(Jid::new("", Server::Call))
        );
        assert_eq!(
            action(&create)
                .attrs
                .get("media")
                .map(|value| value.as_str().into_owned())
                .as_deref(),
            Some("video")
        );

        let join = build_call_link_join("TOKEN", CallLinkMedia::Video, "REQ-2").unwrap();
        assert_eq!(
            child_tags(action(&join)),
            ["audio", "video", "net", "capability"]
        );
        assert_eq!(
            action(&join)
                .as_node_ref()
                .get_optional_child("capability")
                .expect("video capability")
                .content_bytes(),
            Some(CAPABILITY_VIDEO_OFFER.as_slice())
        );
        let query = build_call_link_query("TOKEN", CallLinkMedia::Audio, "REQ-QUERY").unwrap();
        assert_eq!(
            action(&query)
                .attrs
                .get("token")
                .map(|value| value.as_str().into_owned())
                .as_deref(),
            Some("TOKEN")
        );
        let standard_join = build_call_link_join_with_capability(
            "TOKEN",
            CallLinkMedia::Audio,
            "REQ-2B",
            &CAPABILITY_STANDARD_OPUS_OFFER,
        )
        .unwrap();
        assert_eq!(
            action(&standard_join)
                .as_node_ref()
                .get_optional_child("capability")
                .expect("capability")
                .content_bytes(),
            Some(CAPABILITY_STANDARD_OPUS_OFFER.as_slice())
        );

        let creator = jid("100001", 1);
        let user = Jid::new("200002", Server::Lid);
        for node in [
            build_waiting_room_toggle("CID", &creator, true, "REQ-3"),
            build_waiting_room_admit("CID", &creator, &user, "REQ-4"),
            build_waiting_room_deny("CID", &creator, &user, "REQ-5"),
        ] {
            let node = node.expect("valid waiting-room request");
            assert_eq!(
                node.attrs.get("to").and_then(|value| value.to_jid()),
                Some(Jid::new("CID", Server::Call))
            );
        }
        assert!(build_waiting_room_heartbeat("", &creator, "REQ-6").is_err());
        assert!(
            build_raise_hand("CID", &Jid::new("", Server::Call), &creator, "REQ-7", true,).is_err()
        );
        assert!(
            build_screen_share(
                "CID",
                &Jid::new("CID", Server::Call),
                &creator,
                "",
                ScreenShareState::Started,
                None,
            )
            .is_err()
        );
    }

    #[test]
    fn call_link_query_ack_allows_missing_waiting_room() {
        let creator = jid("100001", 1);
        let ack = NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "link_query")
            .children([NodeBuilder::new("link_query")
                .attr("token", "TOKEN")
                .attr("media", "audio")
                .attr("link_creator", &creator)
                .build()])
            .build();
        let preview = parse_call_link_query_ack(&ack.as_node_ref()).expect("valid query ack");
        assert!(!preview.waiting_room_enabled);
        assert!(!preview.is_admin);
    }

    #[test]
    fn relay_tokens_preserve_out_of_order_entries() {
        let children = [
            NodeBuilder::new("token")
                .attr("id", "2")
                .bytes(b"two".to_vec())
                .build(),
            NodeBuilder::new("token")
                .attr("id", "0")
                .bytes(b"zero".to_vec())
                .build(),
        ];
        let refs = children.iter().map(Node::as_node_ref).collect::<Vec<_>>();
        assert_eq!(
            parse_indexed_tokens(&refs, "token"),
            [b"zero".to_vec(), Vec::new(), b"two".to_vec()]
        );
    }

    #[test]
    fn cross_region_relay_endpoint_takes_its_xtoken_id() {
        // As a `group_update` delivered it: one `<te2>` names its token with `xtoken_id` and
        // carries no `token_id`.
        let endpoint = NodeBuilder::new("te2")
            .attr("relay_id", "0")
            .attr("relay_name", "bsb1c01")
            .attr("auth_token_id", "0")
            .attr("c2r_rtt", "7")
            .attr("xtoken_id", "2")
            .bytes(vec![1, 2, 3, 4, 0x1f, 0x90])
            .build();
        let parsed = parse_group_relay_endpoint(&endpoint.as_node_ref()).expect("endpoint");
        assert_eq!((parsed.token_id, parsed.auth_token_id), (2, 0));
    }

    #[test]
    fn relay_endpoint_without_auth_tokens_omits_its_id() {
        let endpoint = || {
            NodeBuilder::new("te2")
                .attr("relay_id", "0")
                .attr("relay_name", "gru1c02")
                .attr("token_id", "1")
                .bytes(vec![1, 2, 3, 4, 0x1f, 0x90])
        };
        let parsed =
            parse_group_relay_endpoint(&endpoint().build().as_node_ref()).expect("endpoint");
        assert_eq!((parsed.token_id, parsed.auth_token_id), (1, 0));

        let malformed = endpoint().attr("auth_token_id", "x").build();
        assert!(parse_group_relay_endpoint(&malformed.as_node_ref()).is_err());
    }

    #[test]
    fn relay_endpoint_rejects_missing_credential_bindings() {
        for missing in ["relay_id", "token_id"] {
            let mut endpoint = NodeBuilder::new("te2").attr("relay_name", "gru1c02");
            for (name, value) in [("relay_id", "3"), ("token_id", "0"), ("auth_token_id", "0")] {
                if name != missing {
                    endpoint = endpoint.attr(name, value);
                }
            }
            let endpoint = endpoint.bytes(vec![1, 2, 3, 4, 0x1f, 0x90]).build();
            assert!(
                parse_group_relay_endpoint(&endpoint.as_node_ref()).is_err(),
                "a relay endpoint without {missing} must not acquire credential zero"
            );
        }
    }

    #[test]
    fn call_link_join_distinguishes_waiting_and_admitted() {
        let creator = jid("100001", 1);
        let waiting = NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "link_join")
            .children([NodeBuilder::new("waiting_room")
                .attr("call-id", "CID")
                .attr("call-creator", &creator)
                .attr("link-token", "TOKEN")
                .attr("media", "video")
                .attr("enabled", "1")
                .attr("is_admin", "0")
                .attr("transaction-id", "4")
                .build()])
            .build();
        let result = parse_call_link_join_ack(&waiting.as_node_ref(), "TOKEN").unwrap();
        assert!(result.in_waiting_room);
        assert!(result.group.is_none());
        assert_eq!(result.token, "TOKEN");

        let admitted = NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "link_join")
            .children([NodeBuilder::new("group_info")
                .attr("call-id", "CID")
                .attr("call-creator", &creator)
                .attr("transaction-id", "5")
                .attr("media", "video")
                .attr("connected-limit", "8")
                .build()])
            .build();
        let result = parse_call_link_join_ack(&admitted.as_node_ref(), "TOKEN").unwrap();
        assert!(!result.in_waiting_room);
        assert_eq!(result.token, "TOKEN");
        assert_eq!(result.group.unwrap().transaction_id, 5);

        let conflicting_media = NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "link_join")
            .children([
                NodeBuilder::new("waiting_room")
                    .attr("call-id", "CID")
                    .attr("call-creator", &creator)
                    .attr("link-token", "TOKEN")
                    .attr("media", "audio")
                    .attr("enabled", "1")
                    .attr("is_admin", "0")
                    .attr("transaction-id", "4")
                    .build(),
                NodeBuilder::new("group_info")
                    .attr("call-id", "CID")
                    .attr("call-creator", &creator)
                    .attr("transaction-id", "5")
                    .attr("media", "video")
                    .attr("connected-limit", "8")
                    .build(),
            ])
            .build();
        assert!(
            parse_call_link_join_ack(&conflicting_media.as_node_ref(), "TOKEN").is_err(),
            "one admitted ACK cannot describe two authoritative media modes"
        );

        let disabled_waiting_only = NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "link_join")
            .children([NodeBuilder::new("waiting_room")
                .attr("call-id", "CID")
                .attr("call-creator", &creator)
                .attr("link-token", "TOKEN")
                .attr("media", "video")
                .attr("enabled", "0")
                .attr("is_admin", "0")
                .build()])
            .build();
        assert!(parse_call_link_join_ack(&disabled_waiting_only.as_node_ref(), "TOKEN").is_err());
        assert!(
            parse_call_link_join_ack(&waiting.as_node_ref(), "DIFFERENT-TOKEN").is_err(),
            "the parsed admission state must remain bound to the requested call link"
        );
    }

    #[test]
    fn waiting_room_snapshots_are_bounded_before_retention() {
        let creator = jid("100001", 1);
        let user = |index: usize, state: String| {
            NodeBuilder::new("user")
                .attr("jid", Jid::new(format!("200{index:03}"), Server::Lid))
                .attr("state", state)
                .build()
        };
        let room = |users: Vec<Node>| {
            NodeBuilder::new(CallActionTag::WaitingRoomUpdate.as_str())
                .attr("call-id", "CID")
                .attr("call-creator", &creator)
                .children([NodeBuilder::new("waiting_room")
                    .attr("call-id", "CID")
                    .attr("call-creator", &creator)
                    .attr("link-token", "TOKEN")
                    .attr("media", "audio")
                    .children(users)
                    .build()])
                .build()
        };

        let too_many = room(
            (0..=MAX_WAITING_ROOM_USERS)
                .map(|index| user(index, "pending".to_string()))
                .collect(),
        );
        assert!(parse_waiting_room_update(&too_many.as_node_ref()).is_err());
        let at_limit = room(
            (0..MAX_WAITING_ROOM_USERS)
                .map(|index| user(index, "pending".to_string()))
                .collect(),
        );
        assert!(
            parse_waiting_room_update(&at_limit.as_node_ref()).is_ok(),
            "the waiting-room cap is larger than the connected-call roster cap"
        );

        let oversized = room(vec![user(
            1,
            "x".repeat(MAX_WAITING_ROOM_RETAINED_BYTES + 1),
        )]);
        assert!(parse_waiting_room_update(&oversized.as_node_ref()).is_err());
    }

    #[test]
    fn waiting_room_control_acks_reject_wrong_type_and_server_errors() {
        let ok = NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "waiting_room_toggle")
            .build();
        assert!(parse_waiting_room_toggle_ack(&ok.as_node_ref()).is_ok());
        assert!(parse_waiting_room_admit_ack(&ok.as_node_ref()).is_err());

        let rejected = NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "waiting_room_deny")
            .attr("error", "403")
            .build();
        assert!(parse_waiting_room_deny_ack(&rejected.as_node_ref()).is_err());
    }

    #[test]
    fn participant_controls_round_trip_and_ack_preserves_routing() {
        let creator = jid("100001", 1);
        let target = Jid::new("CID", Server::Call);
        let raised = build_raise_hand("CID", &target, &creator, "REQ-1", true).unwrap();
        assert!(parse_raise_hand(&action(&raised).as_node_ref()).unwrap());

        let share = build_screen_share(
            "CID",
            &target,
            &creator,
            "REQ-2",
            ScreenShareState::Started,
            Some(7),
        )
        .unwrap();
        let parsed = parse_screen_share(&action(&share).as_node_ref()).unwrap();
        assert_eq!(parsed.state, ScreenShareState::Started);
        assert_eq!(parsed.version, 2);
        assert_eq!(parsed.screen_share_id, Some(7));
        let overflow = NodeBuilder::new(CallActionTag::ScreenShare.as_str())
            .attr("call-id", "CID")
            .attr("call-creator", &creator)
            .attr("screenshare_state", u32::MAX.to_string())
            .attr("version", "2")
            .build();
        assert!(parse_screen_share(&overflow.as_node_ref()).is_err());

        let from = jid("100001", 1);
        let participant = jid("100001", 2);
        let recipient = jid("200002", 3);
        let original = NodeBuilder::new("call")
            .attr("id", "REQ")
            .attr("from", &from)
            .attr("participant", &participant)
            .attr("recipient", &recipient)
            .build();
        let ack =
            build_call_control_ack(&original.as_node_ref(), "screen_share").expect("typed ack");
        assert_eq!(
            ack.attrs.get("to").and_then(|value| value.to_jid()),
            Some(from)
        );
        assert_eq!(
            ack.attrs
                .get("participant")
                .and_then(|value| value.to_jid()),
            Some(participant)
        );
        assert_eq!(
            ack.attrs.get("recipient").and_then(|value| value.to_jid()),
            Some(recipient)
        );
    }
    #[test]
    fn lightweight_phash_offer_allows_self_only_and_rejects_video() {
        let creator = jid("100001", 1);
        let group = Jid::new("1234567890-1111111111", Server::Group);
        let self_only = [participant("100001", 1, &CAPABILITY_OFFER)];
        let lids: Vec<Jid> = (1..=50)
            .map(|i| Jid::new(format!("{i}00000"), Server::Lid))
            .collect();
        let phash = compute_voice_chat_phash(&lids);
        assert_eq!(phash, "1:V0c9Bf/r");
        assert_eq!(
            phash,
            compute_voice_chat_phash(&lids.iter().rev().cloned().collect::<Vec<_>>()),
            "phashV1 is order-independent"
        );

        let node = build_voice_chat_offer(
            &InitialGroupOfferParams {
                call_id: "CID",
                id: "REQ-LW",
                call_creator: &creator,
                group_jid: Some(&group),
                participants: &self_only,
                audio_rate: 16_000,
                video: false,
            },
            VoiceChatOffer::WaveAll(&phash),
        )
        .expect("lightweight phash offer for 50-member group");
        let offer = action(&node);
        assert_eq!(
            offer
                .attrs
                .get("lightweight")
                .map(|v| v.as_str())
                .as_deref(),
            Some("1")
        );
        assert_eq!(child_tags(offer), ["audio", "net", "group_info", "silence"]);
        let offer_ref = offer.as_node_ref();
        assert_eq!(
            offer_ref
                .get_optional_child("group_info")
                .and_then(|g| g.attrs().optional_string("phash"))
                .as_deref(),
            Some(phash.as_str())
        );
        assert_eq!(
            offer_ref
                .get_optional_child("silence")
                .and_then(|s| s.attrs().optional_string("reason"))
                .as_deref(),
            Some("vc_wave_all")
        );

        // Video must be rejected on lightweight voice chats
        let err = build_voice_chat_offer(
            &InitialGroupOfferParams {
                call_id: "CID",
                id: "REQ-LW-VID",
                call_creator: &creator,
                group_jid: Some(&group),
                participants: &self_only,
                audio_rate: 16_000,
                video: true,
            },
            VoiceChatOffer::Group(&phash),
        )
        .expect_err("lightweight voice chat is audio-only");
        assert!(matches!(
            err,
            GroupCallBuildError::LightweightVideoNotSupported
        ));
    }

    #[test]
    fn lobby_query_and_join_are_distinct() {
        let creator = jid("100001", 1);
        let lobby = build_lobby("CID", &creator, false, "REQ-LOBBY").expect("lobby");
        assert_eq!(action(&lobby).tag, "lobby");
        assert!(action(&lobby).attrs.get("query").is_none());

        let lobby_query = build_lobby("CID", &creator, true, "REQ-LOBBY-Q").expect("lobby query");
        assert_eq!(action(&lobby_query).tag, "lobby");
        assert_eq!(
            action(&lobby_query)
                .attrs
                .get("query")
                .map(|v| v.as_str())
                .as_deref(),
            Some("1")
        );
    }
}
