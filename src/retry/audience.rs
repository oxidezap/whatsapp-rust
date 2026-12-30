use super::*;

#[derive(Debug)]
pub(super) enum RetryDenial {
    Unauthorized,
    MissingRoster,
}

impl Client {
    pub(super) async fn repair_cold_group_session(
        &self,
        info: &RetryChatInfo,
        resolved: &Jid,
        node: &NodeRef<'_>,
        generation: u64,
    ) -> bool {
        let requesters = [info.requester.clone(), resolved.clone()];
        let Some(forms) = verified_history_retry_addresses(self, &requesters).await else {
            return false;
        };
        if !self
            .groups()
            .can_repair_cold_retry(&info.chat, &forms)
            .await
            || self
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire)
                != generation
        {
            return false;
        }
        if node.get_optional_child("keys").is_some() {
            return self
                .install_retry_key_bundle(info, resolved, node, false)
                .await
                .is_some();
        }
        if node.get_optional_child("registration").is_some() {
            self.reconcile_retry_session(resolved, None, node, RetrySessionPolicy::Classic)
                .await;
        }
        true
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn envelope_authorizes(
    client: &Client,
    bytes: &[u8],
    wire_requester: &Jid,
    encryption_jid: &Jid,
    own_pn: Option<&Jid>,
    own_lid: Option<&Jid>,
    roster: Option<&wacore::client::context::GroupRoutingInfo>,
    check_stored: Option<&Jid>,
    scheduled_tuple: Option<(u8, i64)>,
    message: &wa::Message,
    pre_encoded: Option<&[u8]>,
) -> Result<RetryAudience, RetryDenial> {
    let requesters = [wire_requester.clone(), encryption_jid.clone()];
    if own_device_verified(&requesters, own_pn, own_lid) {
        return Ok(RetryAudience::Own);
    }
    let Some((true, payload)) = group_audience_hit(bytes, &[wire_requester, encryption_jid]) else {
        return Err(RetryDenial::Unauthorized);
    };
    let matches_record = || {
        let (scheduled, payload) = crate::features::scheduled::ScheduledRetry::split(payload);
        scheduled.map(|retry| (retry.kind as u8, retry.scheduled_at)) == scheduled_tuple
            && match pre_encoded {
                Some(encoded) => payload == encoded,
                None => payload == waproto::codec::message_to_vec(message).as_slice(),
            }
    };
    let Some(roster) = roster else {
        // The original audience permits repairing a listed device, but only
        // a current roster can authorize sending it the message again.
        if check_stored.is_some()
            && !requesters.iter().any(|jid| jid.is_hosted())
            && !history_requester_is_sending_device(&requesters, own_pn, own_lid)
            && matches_record()
        {
            return Err(RetryDenial::MissingRoster);
        }
        return Err(RetryDenial::Unauthorized);
    };
    let Some(forms) = verified_history_retry_addresses(client, &requesters).await else {
        return Err(RetryDenial::Unauthorized);
    };
    let participants = &roster.participants;
    let direct = participants
        .iter()
        .position(|p| same_participant_jid(p, wire_requester));
    let index = direct
        .or_else(|| {
            participants
                .iter()
                .position(|p| same_participant_jid(p, &forms[1]))
        })
        .ok_or(RetryDenial::Unauthorized)?;
    let member = &participants[index];
    if !group_retry_authorized(
        &forms,
        own_pn,
        own_lid,
        Some(std::slice::from_ref(member)),
        true,
        matches_record(),
    ) {
        return Err(RetryDenial::Unauthorized);
    }
    let alias = if direct.is_some() && same_exact_jid(wire_requester, encryption_jid) {
        None
    } else {
        let [wire, other] = forms;
        let (pn, lid) = if wire.is_pn() {
            (wire, other)
        } else {
            (other, wire)
        };
        let pair = RetryAlias {
            pn: pn.user,
            lid: lid.user,
        };
        if !pair.agrees_with(roster) {
            return Err(RetryDenial::Unauthorized);
        }
        Some(pair)
    };
    if let Some(chat) = check_stored
        && !client
            .groups()
            .retry_recipient_agrees(chat, roster, member, alias.as_ref())
            .await
    {
        return Err(RetryDenial::Unauthorized);
    }
    Ok(RetryAudience::Member { index, alias })
}
