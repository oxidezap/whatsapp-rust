use super::*;
use smallvec::{SmallVec, smallvec};
use wacore::client::context::GroupRoutingInfo;
use wacore::types::message::AddressingMode;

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
        if wire.server.is_pn_family() {
            devices.push(wire.clone());
        } else {
            // The roster can predate a number change or carry no pair at all.
            // An extra cold mark costs one redistribution; a missed one leaves
            // the member without the key.
            let current = client.known_history_recipient_alias(resolved).await;
            let listed = roster.and_then(|info| info.phone_jid_for_lid_user(&resolved.user));
            for phone in listed.into_iter().chain(current.as_ref()) {
                let phone = phone.with_device_hosting(resolved.device, resolved.is_hosted());
                if !devices.contains(&phone) {
                    devices.push(phone);
                }
            }
        }
    }
    devices
}
