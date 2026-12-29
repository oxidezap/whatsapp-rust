use super::*;
use crate::voip::direct::announcements::PendingLobby;

pub(in crate::voip) async fn call_voice_chat_direct(
    host: Arc<dyn DirectCallHost>,
    group_jid: &Jid,
    targets: Option<&[Jid]>,
    audio: crate::voip::direct::DirectAudio,
) -> Result<CallHandle, CallError> {
    let epoch = host.call_state().epoch();
    let group = group_jid.to_non_ad();
    let hash = if targets.is_none() {
        Some(compute_voice_chat_phash(
            &voice_chat_members(&*host, &group).await?,
        ))
    } else {
        None
    };
    host.call_state().ensure_epoch(epoch)?;
    let mode = hash
        .as_deref()
        .map_or(VoiceChatOffer::Targets, VoiceChatOffer::Group);
    start_group_call(
        host,
        targets.unwrap_or_default(),
        Some(group),
        false,
        Some(mode),
        audio.into(),
        None,
    )
    .await
}

// WAWebVoipVoiceChatUtils includes self and refuses to hash a partial roster.
async fn voice_chat_members(host: &dyn DirectCallHost, group: &Jid) -> Result<Vec<Jid>, CallError> {
    if group.server != Server::Group || group.user.is_empty() {
        return Err(CallError::Setup("invalid voice chat group".into()));
    }
    let own = host
        .own_lid()
        .ok_or(CallError::Media("no own LID"))?
        .to_non_ad();
    let members = host
        .as_group_host()
        .ok_or(CallError::Media("group host required"))?
        .voice_chat_participants(group)
        .await?;
    if members.is_empty() || own.server != Server::Lid || own.user.is_empty() {
        return Err(CallError::NoDevices);
    }
    let own_pn = host.own_pn().map(|jid| jid.to_non_ad());
    let mut lids = vec![own];
    for member in members {
        let bare = member.to_non_ad();
        let lid = match bare.server {
            Server::Lid => bare,
            Server::Pn if Some(&bare) == own_pn.as_ref() => {
                continue;
            }
            Server::Pn => host.resolve_peer(&bare).await?.to_non_ad(),
            _ => return Err(CallError::NoDevices),
        };
        if lid.server != Server::Lid || lid.user.is_empty() {
            return Err(CallError::NoDevices);
        }
        lids.push(lid);
    }
    if lids.iter().all(|lid| *lid == lids[0]) {
        return Err(CallError::NoDevices);
    }
    Ok(lids)
}

// Only whole-group offers need every LID. Check known addresses first, then try
// PN-only roster entries if the target was supplied as a LID.
async fn wave_target_in_group(
    host: &dyn DirectCallHost,
    members: &[Jid],
    requested: &Jid,
    target: &Jid,
) -> bool {
    if members.iter().any(|member| {
        let bare = member.to_non_ad();
        bare == *target || bare == *requested
    }) {
        return true;
    }
    if requested.server == Server::Lid {
        for member in members.iter().filter(|member| member.server == Server::Pn) {
            if let Ok(lid) = host.resolve_peer(&member.to_non_ad()).await
                && lid.to_non_ad() == *target
            {
                return true;
            }
        }
    }
    false
}

pub(in crate::voip) async fn send_lobby_request(
    host: &dyn DirectCallHost,
    call_id: &str,
    call_creator: &Jid,
    pending: Option<&mut PendingLobby>,
) -> Result<Option<GroupCallUpdate>, CallError> {
    if !is_group_call_user(call_creator) || call_id.contains(['@', ':']) {
        return Err(CallError::Setup("invalid lobby identity".into()));
    }
    let epoch = host.call_state().epoch();
    let request_id = host.generate_request_id();
    let request = build_lobby(call_id, call_creator, pending.is_none(), &request_id)
        .map_err(|error| CallError::Response(error.to_string()))?;
    let response = host.watch_ack(&request_id)?;
    host.call_state().ensure_epoch(epoch)?;
    if let Some(attempt) = pending {
        attempt.sent = true;
    }
    host.send_node(request).await?;
    let response = response.await?;
    host.call_state().ensure_epoch(epoch)?;
    parse_lobby_ack(&response.as_node_ref(), &request_id, call_id, call_creator)
        .map_err(|error| CallError::Response(error.to_string()))
}

pub(in crate::voip) async fn join_voice_chat_direct(
    host: Arc<dyn DirectCallHost>,
    call_id: &str,
    call_creator: &Jid,
    group: Option<&Jid>,
    audio: crate::voip::direct::DirectAudio,
) -> Result<CallHandle, CallError> {
    let state = host.call_state();
    let epoch = state.epoch();
    // The same deadline covers a previous leave, transport backpressure and the ACK.
    let exchange = async {
        let lane = host.lock_answer_transition(call_id).await;
        state.ensure_epoch(epoch)?;
        let announcement = state
            .voice_chats
            .get(call_id, call_creator, epoch)
            .ok_or(CallError::NotAnOffer)?;
        if group.is_some_and(|expected| *expected != announcement.group) {
            return Err(CallError::Response("voice chat group mismatch".into()));
        }
        if host.as_group_host().is_none() {
            return Err(CallError::Media("group host required"));
        }
        let registry = host.call_registry();
        if registry.generation_of(call_id).is_some() || registry.group_leave_pending(call_id) {
            return Err(CallError::CallEndedDuringSetup);
        }
        let mut pending = announcement.reserve(&host)?;
        drop(lane);
        let snapshot = send_lobby_request(&*host, call_id, call_creator, Some(&mut pending))
            .await?
            .ok_or_else(|| CallError::Response("lobby ack has no group snapshot".to_string()))?;
        Ok::<_, CallError>((announcement, pending, snapshot))
    };
    let (announcement, pending, snapshot) =
        wacore::runtime::timeout(&*host.runtime(), OFFER_ACK_RELAY_TIMEOUT, exchange)
            .await
            .map_err(|_| CallError::ResponseTimeout)??;
    if snapshot.media != "audio"
        || snapshot.group_jid.as_ref() != Some(&announcement.group)
        || snapshot.participants.is_empty()
    {
        return Err(CallError::Response("expected a group audio lobby".into()));
    }
    let call_target = Jid::new(call_id, Server::Call);
    let mut session = wacore::voip_control::CallSession::new_incoming(
        call_id,
        call_target.clone(),
        call_creator.clone(),
    );
    session.group = Some(snapshot.clone());
    let admission = host
        .call_registry()
        .admit_lobby_join(session)
        .map_err(|_| CallError::CallEndedDuringSetup)?
        .ok_or(CallError::CallEndedDuringSetup)?;
    let mut incoming = IncomingCall::builder()
        .from(call_target)
        .stanza_id(host.generate_request_id())
        .offline(false)
        .is_lightweight(true)
        .action(CallAction::Offer {
            call_id: call_id.to_string(),
            call_creator: call_creator.clone(),
            caller_pn: None,
            caller_country_code: None,
            device_class: None,
            joinable: true,
            is_video: false,
            audio: Vec::new(),
            group_jid: snapshot.group_jid.clone(),
        })
        .group(Box::new(snapshot))
        .build();
    incoming.set_ringing_generation(admission.generation);
    // Balance admission even when negotiation fails or the join future is cancelled.
    let mut attempt = crate::voip::call_ingress::GroupOfferAttempt::new(
        &host,
        &incoming,
        admission.generation,
        epoch,
    );
    attempt.lobby = Some(pending);
    // A terminate before admission cannot remove the generation. Recheck the original
    // announcement after registration so the two routes overlap.
    state.ensure_epoch(epoch)?;
    if !state
        .voice_chats
        .get(call_id, call_creator, epoch)
        .is_some_and(|current| Arc::ptr_eq(&current, &announcement))
    {
        return Err(CallError::CallEndedDuringSetup);
    }
    // The relay and newer roster can arrive before the lobby ack, just as for an invite.
    attempt.replay_pending(&host, &mut Vec::new()).await;
    start_group_accept(
        host,
        &incoming,
        audio.into(),
        None,
        false,
        #[cfg(test)]
        None,
    )
    .await
}

impl CallHandle {
    /// Invite a user who does not yet belong to the current authoritative roster.
    pub async fn invite_participant(&self, target: &Jid) -> Result<(), CallError> {
        self.send_participant_invite(target, ParticipantAction::Invite)
            .await
    }

    /// Ring a disconnected user already present in the current authoritative roster.
    pub async fn ring_participant(&self, target: &Jid) -> Result<(), CallError> {
        self.send_participant_invite(target, ParticipantAction::Ring)
            .await
    }

    /// Experimental wave to one member without ringing.
    pub async fn wave_participant(&self, target: &Jid) -> Result<(), CallError> {
        if self.voice_chat.is_none() {
            return Err(CallError::Media("wave requires a voice chat"));
        }
        self.send_participant_invite(target, ParticipantAction::Wave)
            .await
    }

    /// Experimental wave to the whole group using the current membership.
    pub async fn wave_all(&self) -> Result<(), CallError> {
        if self.voice_chat.is_none() {
            return Err(CallError::Media("wave requires a voice chat"));
        }
        self.ensure_current()?;
        let client = self.upgrade_host()?;
        let group = self
            .voice_chat
            .as_ref()
            .ok_or(CallError::Media("no voice chat group"))?;
        let phash = compute_voice_chat_phash(&voice_chat_members(&*client, group).await?);
        let own = client.own_lid().ok_or(CallError::Media("no own LID"))?;
        let participant =
            GroupCallParticipant::new(own.to_non_ad(), vec![GroupCallDevice::new(own)]);
        let node = build_voice_chat_offer(
            &InitialGroupOfferParams {
                call_id: &self.call_id,
                id: &client.generate_request_id(),
                call_creator: &self.call_creator,
                group_jid: Some(group),
                participants: &[participant],
                audio_rate: 16_000,
                video: false,
            },
            VoiceChatOffer::WaveAll(&phash),
        )
        .map_err(|e| CallError::Response(e.to_string()))?;
        self.ensure_current()?;
        client.send_node(node).await
    }

    async fn send_participant_invite(
        &self,
        target: &Jid,
        action: ParticipantAction,
    ) -> Result<(), CallError> {
        self.ensure_current()?;
        let client = self.upgrade_host()?;
        let group = client.as_group_host().ok_or(CallError::Media(
            "inviting needs a host implementing GroupCallHost",
        ))?;
        let requested_target = target.to_non_ad();
        if !is_group_call_user(&requested_target) {
            return Err(CallError::NoDevices);
        }
        // An explicit LID is the member's address already, as in group startup; only a PN needs
        // resolving, and the resolver must never swap one LID for another.
        let target = if requested_target.server == Server::Lid {
            requested_target.clone()
        } else {
            client
                .resolve_peer(&requested_target)
                .await
                .map_err(|_| CallError::NoDevices)?
                .to_non_ad()
        };
        if action == ParticipantAction::Wave {
            let bound = self.voice_chat.as_ref().ok_or(CallError::NotAnOffer)?;
            let own = client.own_lid().ok_or(CallError::Media("no own LID"))?;
            if target.server != Server::Lid || target.user.is_empty() || target == own.to_non_ad() {
                return Err(CallError::NoDevices);
            }
            let members = group.voice_chat_participants(bound).await?;
            if !wave_target_in_group(&*client, &members, &requested_target, &target).await {
                return Err(CallError::NoDevices);
            }
        }
        let (initial_participants, _) = current_group_invite_offer_context(
            &self.client_registry,
            &self.call_id,
            self.generation,
            &target,
            &requested_target,
            action,
        )?;
        if initial_participants.is_empty() {
            return Err(CallError::Media("call has no connected invite roster"));
        }
        let devices = group.user_devices(std::slice::from_ref(&target)).await?;
        if devices.is_empty() {
            return Err(CallError::NoDevices);
        }
        let transition_lock = self
            .client_registry
            .group_transition_lock(&self.call_id, self.generation)
            .ok_or(CallError::Media("call is no longer active"))?;
        let _transition_guard = transition_lock.lock().await;
        self.ensure_current()?;
        let (participants, video) = current_group_invite_offer_context(
            &self.client_registry,
            &self.call_id,
            self.generation,
            &target,
            &requested_target,
            action,
        )?;
        if participants.is_empty() {
            return Err(CallError::Media("call has no connected invite roster"));
        }
        let request_id = client.generate_request_id();
        let params = GroupInviteOfferParams {
            call_id: &self.call_id,
            id: &request_id,
            to: &target,
            call_creator: &self.call_creator,
            target_devices: &devices,
            participants: &participants,
            video,
            device_orientation: self.local_video_orientation(),
        };
        let node = if action == ParticipantAction::Wave {
            build_voice_chat_wave(&params)
        } else {
            build_group_invite_offer(&params)
        }
        .map_err(|error| CallError::Response(error.to_string()))?;
        self.ensure_current()?;
        client.send_node(node).await?;
        Ok(())
    }
}
