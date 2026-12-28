use super::*;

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

/// Experimental lobby encoding. WAWebVoipJoinVoiceChat and WAWebVoipWorkerHandler
/// expose joinAndAccept and groupPhash but leave the wire format to the native stack.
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
