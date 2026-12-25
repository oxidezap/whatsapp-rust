use super::basic::{FailureHandler, StreamErrorHandler, SuccessHandler};
use super::call::CallHandler;
use super::chatstate::ChatstateHandler;
use super::ib::IbHandler;
use super::traits::StanzaHandler;
use wacore::stanza::wire_tags::StanzaTag;

pub(crate) fn fallback_handler(tag: Option<StanzaTag>) -> Option<&'static dyn StanzaHandler> {
    Some(match tag? {
        StanzaTag::Call => &CallHandler,
        StanzaTag::ChatState => &ChatstateHandler,
        StanzaTag::Failure => &FailureHandler,
        StanzaTag::InfoBanner => &IbHandler,
        StanzaTag::StreamError => &StreamErrorHandler,
        StanzaTag::Success => &SuccessHandler,
        _ => return None,
    })
}

// An interceptor that claims an unmodeled stanza may owe an ACK instead of a NACK.
pub(crate) fn models(tag: Option<StanzaTag>) -> bool {
    matches!(
        tag,
        Some(
            StanzaTag::Ack
                | StanzaTag::Iq
                | StanzaTag::Message
                | StanzaTag::Notification
                | StanzaTag::Presence
                | StanzaTag::Receipt
        )
    ) || fallback_handler(tag).is_some()
}
