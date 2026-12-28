use super::*;

/// The action the parser dispatches: the first child with a recognized action tag, skipping
/// unknown children before it.
fn dispatched_action<'a>(nr: &'a NodeRef<'_>) -> Option<(&'a str, CallActionTag)> {
    nr.children()?.iter().find_map(|child| {
        CallActionTag::try_from(child.tag.as_ref())
            .ok()
            .map(|tag| (child.tag.as_ref(), tag))
    })
}

/// The action child whose ack must be typed, if the dispatched action is one. A typed child
/// trailing some other action is never applied, so it must not decide the ack either.
pub(super) fn typed_control_type<'a>(nr: &'a NodeRef<'_>) -> Option<&'a str> {
    dispatched_action(nr)
        .filter(|(_, tag)| {
            matches!(
                tag,
                CallActionTag::WaitingRoomUpdate
                    | CallActionTag::RaiseHand
                    | CallActionTag::ScreenShare
                    | CallActionTag::GroupUpdate
            )
        })
        .map(|(name, _)| name)
}

/// Whether the stanza is an `<enc_rekey>`. It is receipt-bearing: WA Web never acks it, and
/// answers with a receipt (or an `enc_rekey_retry` receipt) once it has tried to decrypt the
/// epoch (`WAWebHandleVoipCall` ENC_REKEY branch returns NO_ACK). One that fails to parse gets
/// nothing at all, as its `parseCallNode` failure also returns NO_ACK.
pub(super) fn is_enc_rekey(nr: &NodeRef<'_>) -> bool {
    dispatched_action(nr).is_some_and(|(_, tag)| tag == CallActionTag::EncRekey)
}

/// Whether the engine, not the host, acknowledges this stanza whatever it turns out to contain.
pub(crate) fn engine_owns_ack(nr: &NodeRef<'_>) -> bool {
    typed_control_type(nr).is_some()
        || is_enc_rekey(nr)
        || dispatched_action(nr).is_some_and(|(_, tag)| tag == CallActionTag::VideoState)
}
