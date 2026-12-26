//! Message classification: stanza/media type, ciphertext extraction, decrypt-fail gating.

use super::*;
use crate::proto_helpers::for_each_classified_fp_wrapper;

/// Extract (enc_type, is_prekey, serialized) from a CiphertextMessage.
pub fn extract_ciphertext(msg: CiphertextMessage) -> Option<(&'static str, bool, Box<[u8]>)> {
    match msg {
        CiphertextMessage::SignalMessage(m) => {
            Some((stanza::ENC_TYPE_MSG, false, m.into_serialized()))
        }
        CiphertextMessage::PreKeySignalMessage(m) => {
            Some((stanza::ENC_TYPE_PKMSG, true, m.into_serialized()))
        }
        _ => None,
    }
}

/// Extract (enc_type, is_prekey, serialized_vec) from a SerializedCiphertext without intermediate allocations.
pub fn extract_serialized_ciphertext(
    msg: SerializedCiphertext,
) -> Option<(&'static str, bool, Vec<u8>)> {
    match msg.message_type() {
        crate::libsignal::protocol::CiphertextMessageType::Whisper => {
            Some((stanza::ENC_TYPE_MSG, false, msg.into_serialized()))
        }
        crate::libsignal::protocol::CiphertextMessageType::PreKey => {
            Some((stanza::ENC_TYPE_PKMSG, true, msg.into_serialized()))
        }
        _ => None,
    }
}

/// Every `FutureProofMessage` wrapper the current schema can nest a message
/// in: the shared classification subset plus the wrappers WA Web
/// deliberately does not unwrap (`edited_message` is itself a signal
/// callers may need). History detection traverses the full set: for the
/// audience gate the safe direction is the superset. Adding a wrapper to
/// the schema means adding its field to one of these two lists.
macro_rules! for_each_fp_wrapper {
    ($callback:ident) => {
        for_each_classified_fp_wrapper!($callback);
        $callback!(edited_message);
        $callback!(bot_task_message);
        $callback!(newsletter_admin_profile_status_message);
        $callback!(bot_platform_registration_success_message);
    };
}

/// Reject history media keys hidden in any recognized message wrapper, not
/// only the first wrapper the stanza classifier happens to unwrap.
///
/// Unlike `unwrap_message`, which follows WA Web's
/// `getUnwrappedProtobufMessage` subset for classification, this traverses
/// every wrapper above plus `device_sent_message` and `comment_message`:
/// for the audience gate the safe direction is the superset, so a bundle
/// nested anywhere a `Message` can hide never reaches the sender-key
/// broadcast path. `template_message` needs no traversal: its subtree
/// carries only highly-structured template content, never a full nested
/// `Message`. `message_add_ons` needs none either: addons live on
/// `WebMessageInfo`, while this gate inspects the `Message` payload the
/// send funnel carries, and history selection projects shared records
/// without addons.
pub fn contains_group_history_payload(msg: &wa::Message) -> bool {
    if msg.message_history_bundle.is_set() || msg.message_history_notice.is_set() {
        return true;
    }
    macro_rules! check_fp_wrapper {
        ($field:ident) => {
            if msg.$field.as_option().is_some_and(|wrapper| {
                wrapper
                    .message
                    .as_option()
                    .is_some_and(contains_group_history_payload)
            }) {
                return true;
            }
        };
    }
    for_each_fp_wrapper!(check_fp_wrapper);
    if msg.device_sent_message.as_option().is_some_and(|wrapper| {
        wrapper
            .message
            .as_option()
            .is_some_and(contains_group_history_payload)
    }) || msg.comment_message.as_option().is_some_and(|wrapper| {
        wrapper
            .message
            .as_option()
            .is_some_and(contains_group_history_payload)
    }) {
        return true;
    }
    false
}

/// Follows classification wrappers before device-sent, preserving the edit
/// envelope for callers that classify the edit itself. Walk iteratively so
/// in-memory messages can reach the same leaf regardless of nesting depth.
pub(crate) fn unwrap_message(mut msg: &wa::Message) -> &wa::Message {
    loop {
        macro_rules! try_unwrap_one {
            ($field:ident) => {
                if let Some(wrapper) = msg.$field.as_option()
                    && let Some(inner) = wrapper.message.as_option()
                {
                    msg = inner;
                    continue;
                }
            };
        }
        // WA Web's typeAttributeFromProtobuf re-checks bot_forwarded_message
        // rather than classifying it, so the inner message decides the type — a
        // botForwardedMessage carrying an imageMessage is type="media", not
        // "text". Unwrapping here also reaches `mediaTypeFromProtobuf`, whose
        // own list omits the wrapper: the same deliberate divergence #692 made
        // for group_status_message_v2, and the one that delivers, because
        // `media` with a mediatype renders and `media` without one does not.
        for_each_classified_fp_wrapper!(try_unwrap_one);
        try_unwrap_one!(device_sent_message);
        return msg;
    }
}

/// The phone sends a shared chat theme as `type="media"` with
/// `mediatype="chat_theme"`; any other envelope is accepted by the server and
/// never applied by the members.
fn is_chat_theme_setting(msg: &wa::Message) -> bool {
    msg.protocol_message
        .as_option()
        .is_some_and(|p| p.r#type == Some(wa::message::protocol_message::Type::ChatThemeSetting))
}

/// Matches WAWebE2EProtoUtils.typeAttributeFromProtobuf.
pub fn stanza_type_from_message(msg: &wa::Message) -> &'static str {
    let msg = unwrap_message(msg);

    if msg.reaction_message.is_set() || msg.enc_reaction_message.is_set() {
        return stanza::MSG_TYPE_REACTION;
    }
    if msg.event_message.is_set() || msg.enc_event_response_message.is_set() {
        return stanza::MSG_TYPE_EVENT;
    }
    if let Some(sec) = msg.secret_encrypted_message.as_option() {
        use wa::message::secret_encrypted_message::SecretEncType;
        match sec.secret_enc_type {
            Some(SecretEncType::EventEdit) => return stanza::MSG_TYPE_EVENT,
            Some(SecretEncType::MessageEdit) => return stanza::MSG_TYPE_TEXT,
            Some(SecretEncType::PollEdit | SecretEncType::PollAddOption) => {
                return stanza::MSG_TYPE_POLL;
            }
            _ => {}
        }
    }
    if msg.poll_creation_message.is_set()
        || msg.poll_creation_message_v2.is_set()
        || msg.poll_creation_message_v3.is_set()
        || msg.poll_creation_message_v5.is_set()
        || msg.poll_update_message.is_set()
    {
        return stanza::MSG_TYPE_POLL;
    }
    if is_chat_theme_setting(msg) {
        return stanza::MSG_TYPE_MEDIA;
    }
    if msg.conversation.is_some()
        || msg.protocol_message.is_set()
        || msg.keep_in_chat_message.is_set()
        || msg.edited_message.is_set()
        || msg.pin_in_chat_message.is_set()
        || msg.interactive_message.is_set()
        || msg.template_button_reply_message.is_set()
        || msg.request_phone_number_message.is_set()
        || msg.enc_comment_message.is_set()
        || msg.newsletter_admin_invite_message.is_set()
        || msg.newsletter_follower_invite_message_v2.is_set()
        || msg.message_history_notice.is_set()
        || msg.album_message.is_set()
        || msg.rich_response_message.is_set()
        // Reaching here with the wrapper still set means `unwrap_message` found
        // no inner to descend into — the one branch where WA Web answers text
        // (`return h ? f(h, n+1) : text`). With an inner present this is the
        // unwrapped message instead, and the inner decides.
        || msg.bot_forwarded_message.is_set()
        // Payment family. WA Web's typeAttributeFromProtobuf leaves these at the media
        // default, but media-without-mediatype is dropped by the server (so is a bare
        // "pay" stanza); text is what delivers and renders on Android.
        || msg.request_payment_message.is_set()
        || msg.send_payment_message.is_set()
        || msg.payment_invite_message.is_set()
        || msg.decline_payment_request_message.is_set()
        || msg.cancel_payment_request_message.is_set()
    {
        return stanza::MSG_TYPE_TEXT;
    }
    // pollResultSnapshotMessage maps to "text" by default in WA Web
    // (gated behind isPollResultSnapshotPollTypeEnvelopeEnabled for "poll")
    if msg.poll_result_snapshot_message.is_set() || msg.poll_result_snapshot_message_v3.is_set() {
        return stanza::MSG_TYPE_TEXT;
    }
    if let Some(ext) = msg.extended_text_message.as_option() {
        if ext
            .matched_text
            .as_ref()
            .is_some_and(|t| !t.trim().is_empty())
        {
            return stanza::MSG_TYPE_MEDIA;
        }
        return stanza::MSG_TYPE_TEXT;
    }
    stanza::MSG_TYPE_MEDIA
}

/// Content-derived `<meta>` shared by normal sends and pairwise retries.
///
/// This is only the protobuf-reconstructible subset of
/// `WAWebSendMsgMetaNode.genMetaNode`, not record-dependent origin, reporting,
/// status privacy or business nodes. Normal builders accept it in `extra_nodes`;
/// the pairwise retry builder inserts it itself. No empty node is emitted.
/// Captured-client vectors and their derivation live in
/// `wacore/tests/fixtures/retry_metadata.json` and the Rust `web-oracle retry` driver.
/// Unlike `MessageExt::is_view_once`, this requires a media leaf: the mere
/// presence of a future-proof wrapper does not create a media record.
pub fn message_meta_from_message(msg: &wa::Message) -> Option<Node> {
    let (msg, media, wrapped_view_once) = metadata_content(msg)?;
    let mut tag_reason = None;
    let primary = if msg.poll_creation_message.is_set()
        || msg.poll_creation_message_v2.is_set()
        || msg.poll_creation_message_v3.is_set()
    {
        Some(("polltype", "creation"))
    } else if let Some(poll_update) = msg.poll_update_message.as_option()
        && poll_update.vote.is_set()
    {
        Some(("polltype", "vote"))
        // Result snapshots require an envelope gate, not just a protobuf field.
    } else if msg.event_message.is_set() {
        Some(("event_type", "creation"))
    } else if msg.enc_event_response_message.is_set() {
        Some(("event_type", "response"))
    } else if let Some(sec) = msg.secret_encrypted_message.as_option()
        && sec.secret_enc_type
            == Some(wa::message::secret_encrypted_message::SecretEncType::EventEdit)
    {
        Some(("event_type", "edit"))
    } else if let Some(label) = msg
        .protocol_message
        .as_option()
        .and_then(|pm| pm.member_label.as_option())
    {
        tag_reason = Some(if label.label.as_deref().unwrap_or("").is_empty() {
            "user_delete"
        } else {
            "user_update"
        });
        Some(("appdata", "member_tag"))
    } else {
        None
    };

    // WA Web 2.3000.1047483476: genMetaNode reads mediaData.isViewOnce.
    // Image/video/audio/PTV parsers populate that record from the inline flag;
    // E2EProtoGenerator also preserves the semantic marker in view-once wrappers.
    // Extended text and interactive headers are not media records.
    let inline_view_once = if let Some(image) = media.image_message.as_option() {
        image.view_once
    } else if let Some(video) = media.video_message.as_option() {
        video.view_once
    } else if let Some(audio) = media.audio_message.as_option() {
        audio.view_once
    } else if let Some(ptv) = media.ptv_message.as_option() {
        ptv.view_once
    } else {
        None
    };
    let has_media = media.image_message.is_set()
        || media.video_message.is_set()
        || media.audio_message.is_set()
        || media.ptv_message.is_set();
    let view_once = has_media && (wrapped_view_once || inline_view_once == Some(true));
    if primary.is_none() && !view_once {
        return None;
    }
    let mut meta = NodeBuilder::new("meta");
    if let Some((key, value)) = primary {
        meta = meta.attr(key, value);
    }
    if let Some(reason) = tag_reason {
        meta = meta.attr("tag_reason", reason);
    }
    if view_once {
        meta = meta.attr("view_once", "true");
    }
    Some(meta.build())
}

/// Follow the same classification wrappers without losing the view-once marker.
/// Only the current message is traversed, never quoted/context/reference content.
/// Bound borrowed traversal by the protobuf decoder's existing recursion budget;
/// an empty wrapper or an over-budget chain cannot yield derived metadata.
fn metadata_content(mut msg: &wa::Message) -> Option<(&wa::Message, &wa::Message, bool)> {
    // getUnwrappedProtobufMessage returns the first wrapped Message, not the
    // deepest leaf. genMetaNode's poll/event branches use that object; its
    // view-once branch instead uses the independently reconstructed media record.
    let mut first_unwrapped = None;
    let mut view_once = false;
    'peel: for _ in 0..waproto::protobuf::RECURSION_LIMIT {
        view_once |= msg.view_once_message.is_set()
            || msg.view_once_message_v2.is_set()
            || msg.view_once_message_v2_extension.is_set();
        if let Some(dsm) = msg.device_sent_message.as_option() {
            msg = dsm.message.as_option()?;
            first_unwrapped.get_or_insert(msg);
            continue;
        }
        macro_rules! peel_one {
            ($field:ident) => {
                if let Some(wrapper) = msg.$field.as_option() {
                    msg = wrapper.message.as_option()?;
                    first_unwrapped.get_or_insert(msg);
                    continue 'peel;
                }
            };
        }
        for_each_classified_fp_wrapper!(peel_one);
        return Some((first_unwrapped.unwrap_or(msg), msg, view_once));
    }
    None
}

pub fn peer_message_options_from_message(msg: &wa::Message) -> PeerMessageOptions {
    use wa::message::PeerDataOperationRequestType as PdoType;

    // WAWebSendNonMessageDataRequest's A/F helpers gate rollout flags we do
    // not model; use the default-on wire shape for supported peer PDO flows.
    let request_type = unwrap_message(msg)
        .protocol_message
        .as_option()
        .and_then(|pm| pm.peer_data_operation_request_message.as_option())
        .and_then(|pdo| pdo.peer_data_operation_request_type);

    match request_type {
        Some(PdoType::HistorySyncOnDemand) => PeerMessageOptions::high_force_on_demand(),
        Some(
            PdoType::GenerateLinkPreview
            | PdoType::PlaceholderMessageResend
            | PdoType::CompanionCanonicalUserNonceFetch,
        ) => PeerMessageOptions::high_force(),
        _ => PeerMessageOptions::default(),
    }
}

/// Matches WAWebBackendJobsCommon.mediaTypeFromProtobuf + encodeMaybeMediaType.
/// Returns `None` when the attribute should be omitted.
pub fn media_type_from_message(msg: &wa::Message) -> Option<&'static str> {
    // WA Web's mediaTypeFromProtobuf treats a top-level lottieStickerMessage as a
    // terminal "sticker" and does NOT recurse into it (unlike typeAttributeFromProtobuf,
    // which unwraps it via getUnwrappedProtobufMessage). Check before the shared unwrap.
    // A lottie behind `bot_forwarded_message` counts too: that wrapper is absent
    // from mediaTypeFromProtobuf's own list but present in the shared unwrap, so
    // without this the check above misses it, the unwrap descends past it, and
    // the stanza goes out `media` with no mediatype — the shape the recipient
    // drops.
    if msg.lottie_sticker_message.is_set()
        || msg
            .bot_forwarded_message
            .as_option()
            .and_then(|w| w.message.as_option())
            .is_some_and(|inner| inner.lottie_sticker_message.is_set())
    {
        return Some("sticker");
    }

    let msg = unwrap_message(msg);

    if is_chat_theme_setting(msg) {
        return Some("chat_theme");
    }
    if msg.image_message.is_set() {
        return Some("image");
    }
    if let Some(vid) = msg.video_message.as_option() {
        return if vid.gif_playback == Some(true) {
            Some("gif")
        } else {
            Some("video")
        };
    }
    if msg.ptv_message.is_set() {
        return Some("ptv");
    }
    if let Some(audio) = msg.audio_message.as_option() {
        return if audio.ptt == Some(true) {
            Some("ptt")
        } else {
            Some("audio")
        };
    }
    if msg.document_message.is_set() {
        return Some("document");
    }
    if msg.sticker_message.is_set() {
        return Some("sticker");
    }
    if msg.sticker_pack_message.is_set() {
        return Some("sticker_pack");
    }
    if let Some(loc) = msg.location_message.as_option() {
        return if loc.is_live == Some(true) {
            Some("livelocation")
        } else {
            Some("location")
        };
    }
    if msg.live_location_message.is_set() {
        return Some("livelocation");
    }
    if msg.contact_message.is_set() {
        return Some("vcard");
    }
    if msg.contacts_array_message.is_set() {
        return Some("contact_array");
    }
    if let Some(ext) = msg.extended_text_message.as_option()
        && ext
            .matched_text
            .as_ref()
            .is_some_and(|t| !t.trim().is_empty())
    {
        return Some("url");
    }
    if msg.group_invite_message.is_set() {
        return Some("url");
    }
    // Interactive / business message families. WA Web's mediaTypeFromProtobuf maps
    // each to a concrete mediatype; without it the server drops the type="media"
    // stanza. buttonsMessage is intentionally absent: WA Web maps it to
    // EncMediaType.Button, which its string mapper drops (no attribute).
    if msg.list_message.is_set() {
        return Some("list");
    }
    if msg.list_response_message.is_set() {
        return Some("list_response");
    }
    if msg.buttons_response_message.is_set() {
        return Some("buttons_response");
    }
    if msg.order_message.is_set() {
        return Some("order");
    }
    if msg.product_message.is_set() {
        return Some("product");
    }
    if msg.interactive_response_message.is_set() {
        return Some("native_flow_response");
    }
    if msg.message_history_bundle.is_set() {
        return Some("group_history");
    }
    None
}

/// Whether an outgoing `<enc>` node carries `decrypt-fail="hide"`, which
/// suppresses the recipient's "waiting for this message" placeholder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DecryptFailVisibility {
    Visible,
    Hidden,
}

impl DecryptFailVisibility {
    pub fn is_hidden(self) -> bool {
        self == Self::Hidden
    }
}

/// Whether a 1:1 fan-out may encrypt in a device's existing PQ session.
/// Classic sessions are always the fallback; PQ sessions are built by the
/// host before the fan-out, never by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum PqFanout {
    #[default]
    ClassicOnly,
    AllowPq,
}

impl PqFanout {
    pub fn allows_pq(self) -> bool {
        self == Self::AllowPq
    }

    /// Boundary for gate predicates that still compute a plain bool.
    pub fn from_allowed(allowed: bool) -> Self {
        if allowed {
            Self::AllowPq
        } else {
            Self::ClassicOnly
        }
    }
}

/// Canonical rule for `decrypt-fail="hide"` on outgoing `<enc>` nodes.
/// Shared by DM fanout, group SKDM and group SKMSG so the three paths can't drift.
/// Both revoke kinds are excluded: WA Web never hides REVOKE, and the server
/// drops revoke stanzas carrying the hide attribute.
pub fn decrypt_fail_visibility_for_send(
    edit: Option<&crate::types::message::EditAttribute>,
    msg: &wa::Message,
) -> DecryptFailVisibility {
    use crate::types::message::EditAttribute;
    let hide = edit.is_some_and(|e| {
        *e != EditAttribute::Empty
            && *e != EditAttribute::AdminRevoke
            && *e != EditAttribute::SenderRevoke
    }) || decrypt_fail_visibility(msg).is_hidden();
    if hide {
        DecryptFailVisibility::Hidden
    } else {
        DecryptFailVisibility::Visible
    }
}

/// Whether `msg` is a `RequestWelcomeMessage` (either directly or wrapped in
/// `bot_invoke_message`, matching WA Web `MsgSubtype.BotRequestWelcome`).
pub fn is_bot_request_welcome_message(msg: &wa::Message) -> bool {
    let msg = unwrap_message(msg);
    use wa::message::protocol_message::Type as ProtocolType;
    msg.bot_invoke_message
        .as_option()
        .and_then(|b| b.message.as_option())
        .and_then(|m| m.protocol_message.as_option())
        .is_some_and(|p| p.r#type == Some(ProtocolType::RequestWelcomeMessage))
        || msg
            .protocol_message
            .as_option()
            .is_some_and(|p| p.r#type == Some(ProtocolType::RequestWelcomeMessage))
}

/// Infrastructure messages get decrypt-fail="hide" so recipients don't see
/// "waiting for this message" placeholders for things like reactions or pin changes.
pub fn decrypt_fail_visibility(msg: &wa::Message) -> DecryptFailVisibility {
    if hides_decrypt_fail(msg) {
        DecryptFailVisibility::Hidden
    } else {
        DecryptFailVisibility::Visible
    }
}

fn hides_decrypt_fail(msg: &wa::Message) -> bool {
    let msg = unwrap_message(msg);

    use wa::message::protocol_message::Type as ProtocolType;
    use wa::message::secret_encrypted_message::SecretEncType;

    msg.reaction_message.is_set()
        || msg.enc_reaction_message.is_set()
        || msg.pin_in_chat_message.is_set()
        || msg.edited_message.is_set()
        || msg.keep_in_chat_message.is_set()
        || msg.enc_event_response_message.is_set()
        || msg
            .poll_update_message
            .as_option()
            .is_some_and(|p| p.vote.is_set())
        || msg.message_history_notice.is_set()
        || msg.conditional_reveal_message.is_set()
        || msg.secret_encrypted_message.as_option().is_some_and(|s| {
            matches!(
                s.secret_enc_type,
                Some(
                    SecretEncType::EventEdit
                        | SecretEncType::PollEdit
                        | SecretEncType::PollAddOption
                )
            )
        })
        || is_bot_request_welcome_message(msg)
        || msg.protocol_message.as_option().is_some_and(|p| {
            matches!(
                p.r#type,
                Some(t) if t == ProtocolType::EphemeralSyncResponse
                    || t == ProtocolType::GroupMemberLabelChange
                    || t == ProtocolType::ChatThemeSetting
                    || t == ProtocolType::MessageUnschedule
            ) || p.edited_message.is_set()
        })
}

#[cfg(test)]
mod history_wrapper_tests {
    use super::*;

    fn fp_wrapped(
        inner: wa::Message,
        wrap: fn(wa::message::FutureProofMessage) -> wa::Message,
    ) -> wa::Message {
        wrap({
            let mut proto = wa::message::FutureProofMessage::default();
            proto.message = waproto::protobuf::MessageField::some(inner);
            proto
        })
    }

    fn history_bundle() -> wa::Message {
        {
            let mut proto = wa::Message::default();
            proto.message_history_bundle =
                waproto::protobuf::MessageField::some(Default::default());
            proto
        }
    }

    fn history_notice() -> wa::Message {
        {
            let mut proto = wa::Message::default();
            proto.message_history_notice =
                waproto::protobuf::MessageField::some(Default::default());
            proto
        }
    }

    /// Every wrapper in [`for_each_fp_wrapper`] plus the non-`FutureProof`
    /// carriers must trip history detection, singly and doubly nested.
    /// The table mirrors the production traversal one entry per wrapper:
    /// adding a wrapper to the macro without a row here leaves the new
    /// traversal unproven, removing a row breaks the assertion below.
    /// One table row per traversed wrapper: name plus a constructor that
    /// nests a payload one level deep in that wrapper.
    type WrapperCase = (&'static str, fn(wa::Message) -> wa::Message);

    #[test]
    fn every_wrapper_routes_history_detection() {
        let wrappers: &[WrapperCase] = &[
            ("ephemeral_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.ephemeral_message = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("view_once_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.view_once_message = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("view_once_message_v2", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.view_once_message_v2 = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("view_once_message_v2_extension", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.view_once_message_v2_extension = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("document_with_caption_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.document_with_caption_message = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("group_mentioned_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.group_mentioned_message = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("bot_invoke_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.bot_invoke_message = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("associated_child_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.associated_child_message = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("poll_creation_option_image_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.poll_creation_option_image_message =
                        waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("event_cover_image", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.event_cover_image = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("group_status_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.group_status_message = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("group_status_message_v2", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.group_status_message_v2 = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("group_status_mention_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.group_status_mention_message = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("status_add_yours", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.status_add_yours = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("status_mention_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.status_mention_message = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("question_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.question_message = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("question_reply_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.question_reply_message = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("spoiler_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.spoiler_message = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("lottie_sticker_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.lottie_sticker_message = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("audio_sticker_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.audio_sticker_message = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("limit_sharing_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.limit_sharing_message = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("newsletter_admin_profile_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.newsletter_admin_profile_message =
                        waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("newsletter_admin_profile_message_v2", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.newsletter_admin_profile_message_v2 =
                        waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("poll_creation_message_v4", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.poll_creation_message_v4 = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("bot_forwarded_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.bot_forwarded_message = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("edited_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.edited_message = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("bot_task_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.bot_task_message = waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("newsletter_admin_profile_status_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.newsletter_admin_profile_status_message =
                        waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("bot_platform_registration_success_message", |m| {
                fp_wrapped(m, |w| {
                    let mut proto = wa::Message::default();
                    proto.bot_platform_registration_success_message =
                        waproto::protobuf::MessageField::some(w);
                    proto
                })
            }),
            ("device_sent_message", |m| {
                let mut proto = wa::Message::default();
                proto.device_sent_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::DeviceSentMessage::default();
                    proto.message = waproto::protobuf::MessageField::some(m);
                    proto
                });
                proto
            }),
            ("comment_message", |m| {
                let mut proto = wa::Message::default();
                proto.comment_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::CommentMessage::default();
                    proto.message = waproto::protobuf::MessageField::some(m);
                    proto
                });
                proto
            }),
        ];
        assert_eq!(wrappers.len(), 31, "one row per traversed wrapper");
        for (name, wrap) in wrappers {
            for payload in [history_bundle(), history_notice()] {
                assert!(
                    contains_group_history_payload(&wrap(payload.clone())),
                    "{name} must trip history detection"
                );
                assert!(
                    contains_group_history_payload(&wrap(wrap(payload))),
                    "{name} doubly nested must trip history detection"
                );
            }
        }
        assert!(!contains_group_history_payload(&{
            let mut proto = wa::Message::default();
            proto.conversation = Some("plain".into());
            proto
        }));
    }
}
