use super::*;
use smallvec::{SmallVec, smallvec};
use wacore::client::context::GroupRoutingInfo;
use wacore::types::message::AddressingMode;

/// Roster for a repair with no resend behind it. A host cache store can stall
/// this read, and the marks below work without it.
pub(super) async fn cached_roster(client: &Client, chat: &Jid) -> Option<Arc<GroupRoutingInfo>> {
    if !chat.is_group() {
        return None;
    }
    wacore::runtime::timeout(
        &*client.runtime,
        crate::send::OWNED_MARKING_WAIT,
        client.groups().retry_roster(chat),
    )
    .await
    .ok()
    .flatten()
    .map(|snapshot| snapshot.info)
}

// Signal repair always cools its resolved device. A phone-addressed group
// can also have an outstanding mark under the original wire address.
pub(super) async fn targets(
    client: &Client,
    chat: &Jid,
    wire: &Jid,
    resolved: &Jid,
    roster: Option<&GroupRoutingInfo>,
) -> SmallVec<[Jid; 2]> {
    let mut devices = smallvec![resolved.clone()];
    if chat.is_group()
        && resolved.server.is_lid_family()
        && roster.is_none_or(|info| info.addressing_mode == AddressingMode::Pn)
    {
        // Neither the wire address nor the roster pair is proof of the current
        // phone: both can predate a number change. An extra cold mark costs one
        // redistribution; a missed one leaves the member without the key.
        let sent_from = wire.server.is_pn_family().then_some(wire);
        let listed = roster.and_then(|info| info.phone_jid_for_lid_user(&resolved.user));
        // The lookup shares a lock with mapping writes. Stalled storage must not
        // hold back the marks already known.
        let current = wacore::runtime::timeout(
            &*client.runtime,
            crate::send::OWNED_MARKING_WAIT,
            client.known_history_recipient_alias(resolved),
        )
        .await
        .ok()
        .flatten();
        for phone in sent_from.into_iter().chain(listed).chain(current.as_ref()) {
            let phone = phone.with_device_hosting(resolved.device, resolved.is_hosted());
            if !devices.contains(&phone) {
                devices.push(phone);
            }
        }
    }
    devices
}
