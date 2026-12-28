use super::*;
use smallvec::{SmallVec, smallvec};
use wacore::types::message::AddressingMode;

pub(super) async fn targets(
    client: &Client,
    chat: &Jid,
    resolved: &Jid,
    mode: Option<AddressingMode>,
) -> SmallVec<[Jid; 2]> {
    let mut devices = smallvec![resolved.clone()];
    if !chat.is_group() || !resolved.server.is_lid_family() {
        return devices;
    }

    // The roster determines the delivery namespace. Only a current reciprocal
    // mapping can identify the phone after the participant changes numbers.
    let mode = match mode {
        Some(mode) => Some(mode),
        None => client
            .groups()
            .retry_roster(chat)
            .await
            .map(|snapshot| snapshot.addressing_mode),
    };
    if mode == Some(AddressingMode::Pn)
        && let Some(phone) = client.known_history_recipient_alias(resolved).await
    {
        devices.push(phone);
    }
    devices
}
