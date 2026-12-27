use std::str::FromStr;
use wacore_binary::{Jid, JidExt};
use waproto::whatsapp as wa;

// Ordered FutureProofMessage fields shared with the send classifier. Each walk
// handles device-sent, edits, and empty wrappers according to its own contract.
macro_rules! for_each_classified_fp_wrapper {
    ($callback:ident) => {
        $callback!(ephemeral_message);
        $callback!(view_once_message);
        $callback!(view_once_message_v2);
        $callback!(view_once_message_v2_extension);
        $callback!(document_with_caption_message);
        $callback!(group_mentioned_message);
        $callback!(bot_invoke_message);
        $callback!(associated_child_message);
        $callback!(poll_creation_option_image_message);
        $callback!(event_cover_image);
        $callback!(group_status_message);
        $callback!(group_status_message_v2);
        $callback!(group_status_mention_message);
        $callback!(status_add_yours);
        $callback!(status_mention_message);
        $callback!(question_message);
        $callback!(question_reply_message);
        $callback!(spoiler_message);
        $callback!(lottie_sticker_message);
        $callback!(audio_sticker_message);
        $callback!(limit_sharing_message);
        $callback!(newsletter_admin_profile_message);
        $callback!(newsletter_admin_profile_message_v2);
        $callback!(poll_creation_message_v4);
        $callback!(bot_forwarded_message);
    };
}
pub(crate) use for_each_classified_fp_wrapper;

macro_rules! for_each_base_wrapper {
    ($callback:ident) => {
        $callback!(device_sent_message);
        for_each_classified_fp_wrapper!($callback);
        $callback!(edited_message);
    };
}

/// Direct `Message` fields whose payload declares `ContextInfo` in the schema.
/// The order preserves the helpers' first-carrier precedence; new carriers are
/// appended. All direct carriers are included, even non-renderable bodies:
/// these helpers expose schema fields, not a promise that a body can be sent.
/// `MessageContextInfo`, wrapper contents, and contexts nested inside payloads
/// are distinct and are not direct carriers. Wire metadata lets history sync
/// share this list without changing its any-forwarded-carrier policy.
macro_rules! with_context_info_fields {
    ($callback:ident!($($prefix:tt)*)) => {
        $callback! { $($prefix)*
            extended_text_message => EXTENDED_TEXT_MESSAGE / message::extended_text_message,
            image_message => IMAGE_MESSAGE / message::image_message,
            video_message => VIDEO_MESSAGE / message::video_message,
            ptv_message => PTV_MESSAGE / message::video_message,
            audio_message => AUDIO_MESSAGE / message::audio_message,
            document_message => DOCUMENT_MESSAGE / message::document_message,
            sticker_message => STICKER_MESSAGE / message::sticker_message,
            location_message => LOCATION_MESSAGE / message::location_message,
            live_location_message => LIVE_LOCATION_MESSAGE / message::live_location_message,
            contact_message => CONTACT_MESSAGE / message::contact_message,
            contacts_array_message => CONTACTS_ARRAY_MESSAGE / message::contacts_array_message,
            buttons_message => BUTTONS_MESSAGE / message::buttons_message,
            buttons_response_message => BUTTONS_RESPONSE_MESSAGE / message::buttons_response_message,
            list_message => LIST_MESSAGE / message::list_message,
            list_response_message => LIST_RESPONSE_MESSAGE / message::list_response_message,
            template_message => TEMPLATE_MESSAGE / message::template_message,
            template_button_reply_message => TEMPLATE_BUTTON_REPLY_MESSAGE / message::template_button_reply_message,
            interactive_message => INTERACTIVE_MESSAGE / message::interactive_message,
            interactive_response_message => INTERACTIVE_RESPONSE_MESSAGE / message::interactive_response_message,
            poll_creation_message => POLL_CREATION_MESSAGE / message::poll_creation_message,
            poll_creation_message_v2 => POLL_CREATION_MESSAGE_V2 / message::poll_creation_message,
            poll_creation_message_v3 => POLL_CREATION_MESSAGE_V3 / message::poll_creation_message,
            product_message => PRODUCT_MESSAGE / message::product_message,
            order_message => ORDER_MESSAGE / message::order_message,
            group_invite_message => GROUP_INVITE_MESSAGE / message::group_invite_message,
            event_message => EVENT_MESSAGE / message::event_message,
            sticker_pack_message => STICKER_PACK_MESSAGE / message::sticker_pack_message,
            newsletter_admin_invite_message => NEWSLETTER_ADMIN_INVITE_MESSAGE / message::newsletter_admin_invite_message,
            poll_creation_message_v5 => POLL_CREATION_MESSAGE_V5 / message::poll_creation_message,
            poll_creation_message_v6 => POLL_CREATION_MESSAGE_V6 / message::poll_creation_message,
            call => CALL / message::call,
            request_phone_number_message => REQUEST_PHONE_NUMBER_MESSAGE / message::request_phone_number_message,
            message_history_bundle => MESSAGE_HISTORY_BUNDLE / message::message_history_bundle,
            album_message => ALBUM_MESSAGE / message::album_message,
            poll_result_snapshot_message => POLL_RESULT_SNAPSHOT_MESSAGE / message::poll_result_snapshot_message,
            rich_response_message => RICH_RESPONSE_MESSAGE / ai_rich_response_message,
            message_history_notice => MESSAGE_HISTORY_NOTICE / message::message_history_notice,
            newsletter_follower_invite_message_v2 => NEWSLETTER_FOLLOWER_INVITE_MESSAGE_V2 / message::newsletter_follower_invite_message,
            poll_result_snapshot_message_v3 => POLL_RESULT_SNAPSHOT_MESSAGE_V3 / message::poll_result_snapshot_message,
            event_invite_message => EVENT_INVITE_MESSAGE / message::event_invite_message,
            split_payment_message => SPLIT_PAYMENT_MESSAGE / message::split_payment_message,
            music_message => MUSIC_MESSAGE / message::music_message,
            instant_image_message => INSTANT_IMAGE_MESSAGE / message::image_message,
            request_location_message => REQUEST_LOCATION_MESSAGE / message::request_location_message,
            instant_video_message => INSTANT_VIDEO_MESSAGE / message::video_message,
            payment_details_message => PAYMENT_DETAILS_MESSAGE / message::payment_details_message,
        }
    };
}

pub(crate) use with_context_info_fields;

/// Applies an operation to all message types that have a `context_info` field.
///
/// Usage:
/// ```ignore
/// for_each_context_info_message!(msg, ctx, {
///     ctx.mentioned_jid.clear();
/// });
/// ```
macro_rules! for_each_context_info_message {
    ($msg:expr, $ctx:ident, $body:block) => {
        with_context_info_fields!(for_each_context_info_impl!($msg, $ctx, $body,))
    };
}

macro_rules! for_each_context_info_impl {
    ($msg:expr, $ctx:ident, $body:block, $($field:ident => $tag:ident / $($module:ident)::+),+ $(,)?) => {
        $(
            if let Some(m) = $msg.$field.as_option_mut()
                && let Some($ctx) = m.context_info.as_option_mut()
            {
                $body
            }
        )+
    };
}

/// Returns `Some(ctx)` for the first message variant with a present `ContextInfo`.
/// Read-only variant of
/// [`for_each_context_info_message!`].
macro_rules! find_context_info_ref {
    ($msg:expr) => {{ with_context_info_fields!(find_context_info_impl!($msg,)) }};
}

macro_rules! find_context_info_impl {
    ($msg:expr, $($field:ident => $tag:ident / $($module:ident)::+),+ $(,)?) => {{
        let mut found: Option<&wa::ContextInfo> = None;
        $(
            if found.is_none()
                && let Some(m) = $msg.$field.as_option()
                && let Some(ctx) = m.context_info.as_option()
            {
                found = Some(ctx);
            }
        )+
        found
    }};
}

/// Constructors for common outbound message bodies, so simple sends don't
/// hand-assemble protobuf structs. Import the trait and call the associated
/// functions on [`wa::Message`] (`wa::Message::text("hi")`).
pub trait MessageBuilderExt {
    /// Plain text body. WA Web sends bare text as `conversation`.
    fn text(text: impl Into<String>) -> wa::Message;

    /// Text carrying a [`wa::ContextInfo`] (quote, mentions). WA Web switches
    /// from `conversation` to `extendedTextMessage` once context is attached.
    fn text_with_context(text: impl Into<String>, context: wa::ContextInfo) -> wa::Message;

    /// Text carrying a link preview. With no preview this is plain
    /// [`Self::text`]. An HQ thumbnail that arrived incomplete is left off
    /// the message and the small inline thumbnail stands alone. The
    /// default impl attaches nothing, for types that do not support
    /// previews.
    fn text_with_link_preview(
        text: impl Into<String>,
        _preview: Option<crate::types::link_preview::LinkPreview>,
    ) -> wa::Message {
        Self::text(text)
    }
}

impl MessageBuilderExt for wa::Message {
    fn text(text: impl Into<String>) -> wa::Message {
        {
            let mut proto = wa::Message::default();
            proto.conversation = Some(text.into());
            proto
        }
    }

    fn text_with_context(text: impl Into<String>, context: wa::ContextInfo) -> wa::Message {
        {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some(text.into());
                proto.context_info = waproto::protobuf::MessageField::some(context);
                proto
            });
            proto
        }
    }

    fn text_with_link_preview(
        text: impl Into<String>,
        preview: Option<crate::types::link_preview::LinkPreview>,
    ) -> wa::Message {
        let Some(preview) = preview else {
            return Self::text(text);
        };
        let mut proto = wa::Message::default();
        proto.extended_text_message = waproto::protobuf::MessageField::some({
            let mut ext = wa::message::ExtendedTextMessage::default();
            ext.text = Some(text.into());
            ext.matched_text = Some(preview.matched_text.unwrap_or(preview.url));
            ext.title = preview.title;
            ext.description = preview.description;
            ext.jpeg_thumbnail = preview.jpeg_thumbnail.map(|thumb| thumb.into_vec());
            ext.preview_type = Some(preview.preview_type.to_proto());
            ext.do_not_play_inline = Some(true);
            if let Some(hq) = preview.hq_thumbnail.filter(|hq| hq.is_complete()) {
                ext.thumbnail_direct_path = hq.direct_path;
                ext.thumbnail_sha256 = hq.thumb_hash.map(|hash| hash.as_bytes().to_vec());
                ext.thumbnail_enc_sha256 = hq.enc_thumb_hash.map(|hash| hash.as_bytes().to_vec());
                ext.media_key = hq.media_key.map(|key| key.as_bytes().to_vec());
                ext.media_key_timestamp = hq.media_key_timestamp_ms;
                ext.thumbnail_width = hq.width;
                ext.thumbnail_height = hq.height;
            }
            ext
        });
        proto
    }
}

/// Extension trait for wa::Message
pub trait MessageExt {
    /// Follows the first wrapper with an inner message at each level: device-sent,
    /// the send classifier's ordered wrappers, then edited. Returns the current
    /// message when no wrapper has a body or the protobuf recursion limit is reached.
    fn get_base_message(&self) -> &wa::Message;
    /// Consuming version of [`get_base_message`](Self::get_base_message). Moves the innermost message out of
    /// wrapper types (device_sent, ephemeral, view_once, etc.) without cloning.
    fn into_base_message(self) -> wa::Message;
    fn is_ephemeral(&self) -> bool;
    /// Covers the legacy `view_once_message{_v2,_v2_extension}` wrappers (in any
    /// nesting order under `device_sent`/`ephemeral`) and the inline `view_once`
    /// flag on modern image/video/audio/extended-text payloads.
    fn is_view_once(&self) -> bool;
    /// Gets the caption for media messages (Image, Video, Document).
    fn get_caption(&self) -> Option<&str>;
    /// Gets the primary text content of a message (from conversation or extendedTextMessage).
    fn text_content(&self) -> Option<&str>;

    /// Prepares a message to be quoted by stripping nested mentions and quote-chain fields.
    ///
    /// WhatsApp Web builds a fresh `ContextInfo` and does not carry over nested mentions.
    ///
    /// # Example
    ///
    /// ```ignore
    /// use wacore::proto_helpers::MessageExt;
    ///
    /// let mut context_info = wa::ContextInfo::default();
    /// context_info.stanza_id = Some(message_id.clone());
    /// context_info.participant = Some(sender_jid.to_string());
    /// context_info.quoted_message = waproto::protobuf::MessageField::from_box(original_message.prepare_for_quote());
    /// ```
    fn prepare_for_quote(&self) -> Box<wa::Message>;

    /// Prepares a copy of this message to be forwarded.
    ///
    /// Mirrors WA Web `WAWebChatForwardMessage` + `getMsgForwardingScoreWhenForwarded`:
    /// strips the reply/quote chain and mentions, sets `context_info.is_forwarded`,
    /// bumps `forwarding_score` (source score plus 1 if the source was already shown
    /// as forwarded, jumping to the `127` frequently-forwarded sentinel at `>= 5`),
    /// and drops `message_context_info` so the send path mints a fresh
    /// `message_secret` instead of reusing the source's.
    ///
    /// Forwards the message body as-is, so existing media is relayed from the same
    /// CDN blob (mediaKey/url are carried over) rather than re-uploaded.
    ///
    /// Returned by value, unlike [`prepare_for_quote`](Self::prepare_for_quote),
    /// so the send path can place the copy straight into the allocation it
    /// hands back as `SendResult::message` instead of re-homing a `Box`.
    fn prepare_for_forward(&self) -> wa::Message;

    /// Build an image or video message with a new caption while reusing its CDN reference.
    ///
    /// Returns `None` for other message types. This does not upload media.
    fn media_with_caption(&self, caption: &str) -> Option<wa::Message> {
        let base = self.get_base_message();
        let mut message = wa::Message::default();
        if let Some(image) = base.image_message.as_option() {
            let mut image = image.clone();
            image.caption = Some(caption.to_owned());
            message.image_message = waproto::protobuf::MessageField::some(image);
        } else {
            let mut video = base.video_message.as_option()?.clone();
            video.caption = Some(caption.to_owned());
            message.video_message = waproto::protobuf::MessageField::some(video);
        }
        Some(message)
    }

    /// Sets context_info on the first supported message field.
    ///
    /// Returns `true` if context was set, otherwise `false`.
    ///
    /// # Example
    ///
    /// ```ignore
    /// use wacore::proto_helpers::MessageExt;
    ///
    /// let mut image = wa::message::ImageMessage::default();
    /// // Set image fields here.
    /// let mut reply = wa::Message::default();
    /// reply.image_message = waproto::protobuf::MessageField::some(image);
    ///
    /// let mut context = wa::ContextInfo::default()
    ///     .with_stanza_id("original-msg-id")
    ///     .with_participant("sender@s.whatsapp.net");
    /// context.quoted_message = waproto::protobuf::MessageField::from_box(original_msg.prepare_for_quote());
    ///
    /// reply.set_context_info(context);
    /// ```
    fn set_context_info(&mut self, context: wa::ContextInfo) -> bool;

    /// Borrows the first present [`wa::ContextInfo`] on
    /// [`get_base_message`](Self::get_base_message), without cloning or allocating.
    ///
    /// Uses the same wrapper order and carrier precedence as
    /// [`is_forwarded`](Self::is_forwarded). A carrier without context is skipped;
    /// an empty but present context is returned. `MessageContextInfo` is a
    /// separate top-level metadata type and is not returned by this accessor.
    ///
    /// Provided by default so existing implementations need no new method.
    ///
    /// ```
    /// use wacore::proto_helpers::{MessageBuilderExt, MessageExt};
    /// use waproto::whatsapp as wa;
    ///
    /// let context = wa::ContextInfo::default().with_stanza_id("original-message");
    /// let message = wa::Message::text_with_context("reply", context);
    /// assert_eq!(message.context_info().unwrap().stanza_id.as_deref(), Some("original-message"));
    /// ```
    fn context_info(&self) -> Option<&wa::ContextInfo> {
        let base = self.get_base_message();
        find_context_info_ref!(base)
    }

    /// Reads the first positive `context_info.expiration` on this message.
    /// Unlike [`context_info`](Self::context_info), does not unwrap the message
    /// and skips contexts whose expiration is missing or zero.
    fn get_ephemeral_expiration(&self) -> Option<u32>;

    /// Sets `context_info.expiration` on the first message type found, creating
    /// a default `context_info` if needed. A bare `conversation` body is
    /// promoted to `extended_text_message { text, context_info { expiration } }`
    /// (mirrors `WAWebMessageSendUtils`). Returns `true` on success or
    /// promotion, `false` only when no body can carry the timer.
    fn set_ephemeral_expiration(&mut self, expiration: u32) -> bool;

    /// `context_info.is_forwarded == Some(true)` on the first base message
    /// that carries a context_info. Mirrors WA Web's `x.isForwarded`
    /// guard in `processRenderableMessages` (which skips caching
    /// `messageSecret` for forwarded payloads).
    fn is_forwarded(&self) -> bool;

    /// `true` if the first present base-message context's `mentioned_jid` contains
    /// a JID whose user-form ends with `@bot`. Mirrors WA Web's
    /// `mentionedJidList.find(jid.isBot())` lookup used to derive
    /// `invokedBotWid` when `messageSecret` is present.
    fn mentions_any_bot(&self) -> bool;
}

impl MessageExt for wa::Message {
    fn get_base_message(&self) -> &wa::Message {
        let mut current = self;
        for _ in 0..waproto::protobuf::RECURSION_LIMIT {
            macro_rules! peel {
                ($field:ident) => {
                    if let Some(inner) = current
                        .$field
                        .as_option()
                        .and_then(|w| w.message.as_option())
                    {
                        current = inner;
                        continue;
                    }
                };
            }
            for_each_base_wrapper!(peel);
            break;
        }
        current
    }

    fn into_base_message(mut self) -> wa::Message {
        for _ in 0..waproto::protobuf::RECURSION_LIMIT {
            macro_rules! peel {
                ($field:ident) => {
                    if let Some(inner) = self.$field.as_option_mut().and_then(|w| w.message.take())
                    {
                        self = inner;
                        continue;
                    }
                };
            }
            for_each_base_wrapper!(peel);
            break;
        }
        self
    }

    fn is_ephemeral(&self) -> bool {
        self.ephemeral_message.is_set()
    }

    fn is_view_once(&self) -> bool {
        let mut current = self;
        loop {
            if current.view_once_message.is_set()
                || current.view_once_message_v2.is_set()
                || current.view_once_message_v2_extension.is_set()
            {
                return true;
            }
            if let Some(inner) = current
                .device_sent_message
                .as_option()
                .and_then(|m| m.message.as_option())
            {
                current = inner;
                continue;
            }
            if let Some(inner) = current
                .ephemeral_message
                .as_option()
                .and_then(|m| m.message.as_option())
            {
                current = inner;
                continue;
            }
            break;
        }

        let base = self.get_base_message();
        matches!(
            base.image_message.as_option().and_then(|m| m.view_once),
            Some(true)
        ) || matches!(
            base.video_message.as_option().and_then(|m| m.view_once),
            Some(true)
        ) || matches!(
            base.audio_message.as_option().and_then(|m| m.view_once),
            Some(true)
        ) || matches!(
            base.extended_text_message
                .as_option()
                .and_then(|m| m.view_once),
            Some(true)
        )
    }

    fn get_caption(&self) -> Option<&str> {
        let base = self.get_base_message();
        if let Some(msg) = base.image_message.as_option() {
            return msg.caption.as_deref();
        }
        if let Some(msg) = base.video_message.as_option() {
            return msg.caption.as_deref();
        }
        if let Some(msg) = base.document_message.as_option() {
            return msg.caption.as_deref();
        }
        None
    }

    fn text_content(&self) -> Option<&str> {
        let base = self.get_base_message();
        if let Some(text) = &base.conversation
            && !text.is_empty()
        {
            return Some(text);
        }
        if let Some(ext_text) = base.extended_text_message.as_option()
            && let Some(text) = &ext_text.text
        {
            return Some(text);
        }
        None
    }

    fn prepare_for_quote(&self) -> Box<wa::Message> {
        // Fast-path: bare text messages (`conversation`) are by far the most
        // common quoted messages in chat (and the fixture in warm_dm_reply_quoting).
        // A bare text message has no wrappers, no ContextInfo fields, and no nested
        // quote chains. Constructing a direct boxed message avoids cloning ~3.5 KB
        // of empty protobuf fields onto the stack, running 46 carrier checks +
        // 7 wrapper checks in `strip_nested_context_info`, and copying 3.5 KB to heap.
        if let Some(text) = &self.conversation {
            let mut has_other = false;
            macro_rules! check_carrier {
                ($($field:ident => $tag:ident / $($module:ident)::+),+ $(,)?) => {
                    $(
                        if self.$field.is_set() {
                            has_other = true;
                        }
                    )+
                };
            }
            with_context_info_fields!(check_carrier!());
            if !has_other {
                macro_rules! check_wrapper {
                    ($wrapper:ident) => {
                        if self.$wrapper.is_set() {
                            has_other = true;
                        }
                    };
                }
                for_each_base_wrapper!(check_wrapper);
            }
            if !has_other {
                let mut quoted = wa::Message::default();
                quoted.conversation = Some(text.clone());
                if self.message_context_info.is_set() {
                    quoted.message_context_info = self.message_context_info.clone();
                }
                return Box::new(quoted);
            }
        }

        let mut msg = Box::new(self.clone());
        strip_nested_context_info(&mut msg, false);
        msg
    }

    fn prepare_for_forward(&self) -> wa::Message {
        // WA Web's `FREQUENTLY_FORWARDED_SENTINEL` (Constants/Deprecated): the
        // score saturates by jumping here at the >= 5 threshold, not at 5.
        const FREQUENTLY_FORWARDED_SENTINEL: u32 = 127;

        // Fast-path: bare text messages (`conversation`) are promoted directly
        // to extended_text_message without cloning the 3.5KB struct first.
        if let Some(text) = &self.conversation {
            let mut has_other = false;
            macro_rules! check_carrier {
                ($($field:ident => $tag:ident / $($module:ident)::+),+ $(,)?) => {
                    $(
                        if self.$field.is_set() {
                            has_other = true;
                        }
                    )+
                };
            }
            with_context_info_fields!(check_carrier!());
            if !has_other {
                macro_rules! check_wrapper {
                    ($wrapper:ident) => {
                        if self.$wrapper.is_set() {
                            has_other = true;
                        }
                    };
                }
                for_each_base_wrapper!(check_wrapper);
            }
            if !has_other {
                let mut msg = wa::Message::default();
                msg.extended_text_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::ExtendedTextMessage::default();
                    proto.text = Some(text.clone());
                    proto.context_info = waproto::protobuf::MessageField::some({
                        let mut proto = wa::ContextInfo::default();
                        proto.is_forwarded = Some(true);
                        proto.forwarding_score = Some(0);
                        proto
                    });
                    proto
                });
                return msg;
            }
        }

        let mut msg = self.clone();
        // Reuse the quote/mention stripping; forwarding always breaks the chain,
        // including for bot participants (no quote-preserve exception).
        strip_nested_context_info(&mut msg, true);
        // WA Web forward omits messageSecret; the send path generates a fresh one.
        msg.message_context_info = waproto::protobuf::MessageField::none();

        macro_rules! set_forward {
            ($($field:ident => $tag:ident / $($module:ident)::+),+ $(,)?) => {
                $(
                    if let Some(m) = msg.$field.as_option_mut() {
                        let ctx = m.context_info.get_or_insert_default();
                        let n = ctx
                            .forwarding_score
                            .unwrap_or(0)
                            .saturating_add(u32::from(ctx.is_forwarded.unwrap_or(false)));
                        ctx.forwarding_score = Some(if n >= 5 {
                            FREQUENTLY_FORWARDED_SENTINEL
                        } else {
                            n
                        });
                        ctx.is_forwarded = Some(true);
                        return msg;
                    }
                )+
            };
        }
        with_context_info_fields!(set_forward!());

        // Bare conversation carries no context_info; promote it like the other
        // setters do so the forward marker can attach.
        if let Some(text) = msg.conversation.take() {
            msg.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some(text);
                proto.context_info = waproto::protobuf::MessageField::some({
                    let mut proto = wa::ContextInfo::default();
                    proto.is_forwarded = Some(true);
                    proto.forwarding_score = Some(0);
                    proto
                });
                proto
            });
        }
        msg
    }

    fn set_context_info(&mut self, context: wa::ContextInfo) -> bool {
        macro_rules! try_attach {
            ($($field:ident => $tag:ident / $($module:ident)::+),+ $(,)?) => {
                $(
                    if let Some(m) = self.$field.as_option_mut() {
                        m.context_info = waproto::protobuf::MessageField::some(context);
                        return true;
                    }
                )+
            };
        }
        with_context_info_fields!(try_attach!());

        // Promote bare conversation to extended_text_message so the context
        // can attach; matches WAWebMessageSendUtils.
        if let Some(text) = self.conversation.take() {
            self.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some(text);
                proto.context_info = waproto::protobuf::MessageField::some(context);
                proto
            });
            return true;
        }
        false
    }

    fn get_ephemeral_expiration(&self) -> Option<u32> {
        macro_rules! check {
            ($($field:ident => $tag:ident / $($module:ident)::+),+ $(,)?) => {
                $(
                    if let Some(m) = self.$field.as_option()
                        && let Some(ctx) = m.context_info.as_option()
                        && let Some(exp) = ctx.expiration
                        && exp > 0
                    {
                        return Some(exp);
                    }
                )+
            };
        }
        with_context_info_fields!(check!());
        None
    }

    fn set_ephemeral_expiration(&mut self, expiration: u32) -> bool {
        if expiration == 0 {
            return false;
        }
        macro_rules! try_set {
            ($($field:ident => $tag:ident / $($module:ident)::+),+ $(,)?) => {
                $(
                    if let Some(m) = self.$field.as_option_mut() {
                        let ctx = m.context_info.get_or_insert_default();
                        ctx.expiration = Some(expiration);
                        return true;
                    }
                )+
            };
        }
        with_context_info_fields!(try_set!());

        // Promote bare conversation so the timer can attach; matches
        // WAWebMessageSendUtils.
        if let Some(text) = self.conversation.take() {
            self.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some(text);
                proto.context_info = waproto::protobuf::MessageField::some({
                    let mut proto = wa::ContextInfo::default();
                    proto.expiration = Some(expiration);
                    proto
                });
                proto
            });
            return true;
        }

        false
    }

    fn is_forwarded(&self) -> bool {
        self.context_info()
            .and_then(|ctx| ctx.is_forwarded)
            .unwrap_or(false)
    }

    fn mentions_any_bot(&self) -> bool {
        let Some(ctx) = self.context_info() else {
            return false;
        };
        // Use the canonical `Jid::is_bot()` contract — it covers both the
        // `@bot` server and the legacy PN-form Meta bot (e.g. `1313555…`),
        // matching WA Web's `jid.isBot()`. The list is short and this only
        // runs on the group-mention path (chat isn't already a bot).
        ctx.mentioned_jid
            .iter()
            .filter_map(|s| Jid::from_str(s).ok())
            .any(|jid| jid.is_bot())
    }
}

/// Builds a `keepInChatMessage` body that keeps (or un-keeps) a message in a
/// disappearing chat for everyone.
///
/// Mirrors WA Web `WAWebGenerateKeepInChatMessageProto`: the body carries the
/// kept message's `key`, the keep type (`keep = true` -> `KEEP_FOR_ALL`,
/// `false` -> `UNDO_KEEP_FOR_ALL`), and `timestamp_ms` = the *send* time (not
/// the kept message's). The keep message itself is sent with a fresh
/// `MessageKey` by the send path, so only the target key goes in the body.
pub fn build_keep_in_chat_message(
    key: wa::MessageKey,
    keep: bool,
    timestamp_ms: i64,
) -> wa::Message {
    let keep_type = if keep {
        wa::KeepType::KeepForAll
    } else {
        wa::KeepType::UndoKeepForAll
    };
    {
        let mut proto = wa::Message::default();
        proto.keep_in_chat_message = waproto::protobuf::MessageField::some({
            let mut proto = wa::message::KeepInChatMessage::default();
            proto.key = waproto::protobuf::MessageField::some(key);
            proto.keep_type = Some(keep_type);
            proto.timestamp_ms = Some(timestamp_ms);
            proto
        });
        proto
    }
}

/// Strips nested context_info fields to match WhatsApp Web.
///
/// Clears quote-chain fields plus `mentioned_jid`/`group_mentions` to avoid
/// nested quote chains and accidental mentions. Used by
/// `MessageExt::prepare_for_quote()` and `prepare_for_forward()`.
///
/// `always_clear_quote`: quote sanitizing preserves the quote chain for bot
/// participants (WA Web keeps bot reply context on quotes); forwarding has no
/// such exception and must always break the chain, so it passes `true`.
pub(crate) fn strip_nested_context_info(msg: &mut wa::Message, always_clear_quote: bool) {
    fn clear_nested_context(ctx: &mut wa::ContextInfo, always_clear_quote: bool) {
        // Always clear mentions to avoid accidental tagging.
        ctx.mentioned_jid.clear();
        ctx.group_mentions.clear();

        // WhatsApp Web preserves quote chains for bot participants when quoting;
        // forwarding has no such exception. Fast-path check prefix/suffix before Jid::from_str.
        let is_bot = !always_clear_quote
            && ctx
                .participant
                .as_ref()
                .filter(|p| {
                    p.ends_with("@bot") || p.starts_with("1313555") || p.starts_with("131655500")
                })
                .and_then(|p| Jid::from_str(p).ok())
                .is_some_and(|jid| jid.is_bot());

        if !is_bot {
            // Break the nested quote chain.
            ctx.quoted_message = Default::default();
            ctx.stanza_id = None;
            ctx.remote_jid = None;
            ctx.participant = None;
        }
    }

    for_each_context_info_message!(msg, ctx, {
        clear_nested_context(ctx, always_clear_quote);
    });

    // Recurse into wrapper messages only if any wrapper is set.
    if msg.ephemeral_message.is_set()
        || msg.view_once_message.is_set()
        || msg.view_once_message_v2.is_set()
        || msg.view_once_message_v2_extension.is_set()
        || msg.document_with_caption_message.is_set()
        || msg.edited_message.is_set()
        || msg.device_sent_message.is_set()
    {
        macro_rules! recurse_into_wrapper {
            ($($wrapper:ident),+ $(,)?) => {
                $(
                    if let Some(wrapper) = msg.$wrapper.as_option_mut()
                        && let Some(inner) = wrapper.message.as_option_mut()
                    {
                        strip_nested_context_info(inner, always_clear_quote);
                    }
                )+
            };
        }
        recurse_into_wrapper!(
            ephemeral_message,
            view_once_message,
            view_once_message_v2,
            view_once_message_v2_extension,
            document_with_caption_message,
            edited_message,
        );

        // device_sent_message also contains a nested message.
        if let Some(wrapper) = msg.device_sent_message.as_option_mut()
            && let Some(inner) = wrapper.message.as_option_mut()
        {
            strip_nested_context_info(inner, always_clear_quote);
        }
    }
}

/// Merges `MessageContextInfo` from the outer and inner messages of a
/// `DeviceSentMessage` wrapper, matching WhatsApp Web's
/// `WAWebDeviceSentMessageProtoUtils.unwrapDeviceSentMessage` logic.
///
/// Merge strategy:
/// - **Base**: all fields from `inner`
/// - **`message_secret`**: inner, falling back to outer
/// - **`message_association`**: inner, falling back to outer
/// - **`limit_sharing_v2`**: always from outer (unconditional override)
/// - **`thread_id`**: inner if non-empty, otherwise outer
/// - **`bot_metadata`**: inner, falling back to outer
pub fn merge_dsm_context(
    inner: Option<wa::MessageContextInfo>,
    outer: Option<&wa::MessageContextInfo>,
) -> Option<wa::MessageContextInfo> {
    match (inner, outer) {
        (None, None) => None,
        (Some(mut inner), None) => {
            // limit_sharing_v2 always comes from outer; clear it when outer is absent
            inner.limit_sharing_v2 = Default::default();
            Some(inner)
        }
        // Inner was cleared by a WA-Web-style hoist; restore the full context the
        // sender moved to the outer message, not just the merge subset.
        (None, Some(outer)) => Some(outer.clone()),
        (Some(mut inner), Some(outer)) => {
            if inner.message_secret.is_none() {
                inner.message_secret = outer.message_secret.clone();
            }
            if inner.message_association.is_unset() {
                inner.message_association = outer.message_association.clone();
            }
            // limit_sharing_v2: always from outer (WA Web unconditionally overrides)
            inner.limit_sharing_v2 = outer.limit_sharing_v2.clone();
            if inner.thread_id.is_empty() {
                inner.thread_id = outer.thread_id.clone();
            }
            if inner.bot_metadata.is_unset() {
                inner.bot_metadata = outer.bot_metadata.clone();
            }
            Some(inner)
        }
    }
}

/// Builds a quote context for replying to a message.
///
/// This is a standalone function that can be used without `MessageContext`,
/// useful for users who don't use the Bot API.
///
/// # Arguments
/// * `message_id` - The ID of the message being quoted
/// * `sender_jid` - The JID of the sender of the message being quoted
/// * `quoted_message` - The message being quoted
///
/// # Example
///
/// ```ignore
/// use wacore::proto_helpers::{build_quote_context, MessageExt};
///
/// let context = build_quote_context(
///     "3EB0123456789",
///     "1234567890@s.whatsapp.net",
///     &original_message,
/// );
///
/// let mut text = wa::message::ExtendedTextMessage::default().with_text("My reply");
/// text.context_info = waproto::protobuf::MessageField::some(context);
/// let mut reply = wa::Message::default();
/// reply.extended_text_message = waproto::protobuf::MessageField::some(text);
/// ```
pub fn build_quote_context(
    message_id: impl Into<String>,
    sender_jid: impl Into<String>,
    quoted_message: &wa::Message,
) -> wa::ContextInfo {
    {
        let mut proto = wa::ContextInfo::default();
        proto.stanza_id = Some(message_id.into());
        proto.participant = Some(sender_jid.into());
        proto.quoted_message =
            waproto::protobuf::MessageField::from_box(quoted_message.prepare_for_quote());
        proto
    }
}

/// Builds a quote ContextInfo matching WA Web's `msgContextInfo` + `getQuotedParticipantForContextInfo`.
///
/// `remote_jid` is emitted only for a cross-chat quote (the quoted message's
/// chat differs from `target_chat_jid`), mirroring WA Web's quote-context getter
/// (`remoteJid` set only when `quotedMsg.remote != targetChat`); a same-chat
/// reply omits it. The defense against re-notifying mentions inside the quoted
/// copy is `prepare_for_quote`, not `remote_jid`.
/// `participant`: newsletter uses the channel JID, otherwise the sender.
pub fn build_quote_context_with_info(
    message_id: impl Into<String>,
    sender_jid: &Jid,
    quoted_chat_jid: &Jid,
    target_chat_jid: &Jid,
    quoted_message: &wa::Message,
) -> wa::ContextInfo {
    // remote_jid only for a cross-chat quote, in device-less chat form: a chat
    // reference carries no device, and the compare above is device-insensitive.
    // with_device(0) keeps the agent that @bot/@interop chat JIDs render (to_non_ad
    // would wrongly drop it).
    let remote_jid = (!quoted_chat_jid.is_same_chat_as(target_chat_jid))
        .then(|| quoted_chat_jid.with_device(0).to_string());

    // Newsletter quotes use the channel JID as participant; others use the sender.
    let participant = if quoted_chat_jid.is_newsletter() {
        quoted_chat_jid.to_string()
    } else {
        sender_jid.to_string()
    };

    {
        let mut proto = wa::ContextInfo::default();
        proto.stanza_id = Some(message_id.into());
        proto.participant = Some(participant);
        proto.remote_jid = remote_jid;
        proto.quoted_message =
            waproto::protobuf::MessageField::from_box(quoted_message.prepare_for_quote());
        proto
    }
}

/// Builds a `reactionMessage` matching WA Web's `WAWebReactionsGenerateReactionMessageProto`
/// (`{ key, text, senderTimestampMs }`).
///
/// `key` references the message being reacted to. An empty `emoji` is the
/// remove-reaction form: the wire stays a `reactionMessage` with empty `text`,
/// which the edit-attr classifier treats as a sender-revoke of the prior reaction.
pub fn build_reaction_message(
    key: wa::MessageKey,
    emoji: impl Into<String>,
    sender_timestamp_ms: i64,
) -> wa::Message {
    {
        let mut proto = wa::Message::default();
        proto.reaction_message = waproto::protobuf::MessageField::some({
            let mut proto = wa::message::ReactionMessage::default();
            proto.key = waproto::protobuf::MessageField::some(key);
            proto.text = Some(emoji.into());
            proto.sender_timestamp_ms = Some(sender_timestamp_ms);
            proto
        });
        proto
    }
}

/// Wraps a media message as an album child (WA Web `EProtoGenerator` parity).
/// Lifts `message_context_info` to the outer message and adds the album association.
pub fn wrap_as_album_child(
    mut inner_message: wa::Message,
    parent_key: wa::MessageKey,
) -> wa::Message {
    let existing_context = inner_message.message_context_info.take();

    // WA Web's outgoing association (ProtoUtils.js function m) only sets
    // associationType + parentMessageKey, not messageIndex.
    let association = {
        let mut proto = wa::MessageAssociation::default();
        proto.association_type = Some(wa::message_association::AssociationType::MEDIA_ALBUM);
        proto.parent_message_key = waproto::protobuf::MessageField::some(parent_key);
        proto
    };

    let mut outer_context = existing_context.unwrap_or_default();
    outer_context.message_association = waproto::protobuf::MessageField::some(association);

    {
        let mut proto = wa::Message::default();
        proto.associated_child_message = waproto::protobuf::MessageField::some({
            let mut proto = wa::message::FutureProofMessage::default();
            proto.message = waproto::protobuf::MessageField::some(inner_message);
            proto
        });
        proto.message_context_info = waproto::protobuf::MessageField::some(outer_context);
        proto
    }
}

/// Extension trait for wa::Conversation
pub trait ConversationExt {
    fn subject(&self) -> Option<&str>;
    fn participant_jids(&self) -> Vec<Jid>;
    fn admin_jids(&self) -> Vec<Jid>;
    fn is_locked(&self) -> bool;
    fn is_announce_only(&self) -> bool;
}

impl ConversationExt for wa::Conversation {
    fn subject(&self) -> Option<&str> {
        self.name.as_deref()
    }

    fn participant_jids(&self) -> Vec<Jid> {
        self.participant
            .iter()
            .filter_map(|p| Jid::from_str(&p.user_jid).ok())
            .collect()
    }

    fn admin_jids(&self) -> Vec<Jid> {
        use wa::group_participant::Rank;
        self.participant
            .iter()
            .filter(|p| matches!(p.rank, Some(Rank::ADMIN) | Some(Rank::SUPERADMIN)))
            .filter_map(|p| Jid::from_str(&p.user_jid).ok())
            .collect()
    }

    fn is_locked(&self) -> bool {
        self.locked.unwrap_or(false)
    }

    fn is_announce_only(&self) -> bool {
        // The Conversation proto does not carry an `announce` field.
        // Announce mode is only available from the group metadata IQ
        // response (restrict/announce attributes on the <group> node).
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Creates a message with mentions in context_info.
    fn create_message_with_mentions() -> wa::Message {
        {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some("Hello @user1 @user2".to_string());
                proto.context_info = waproto::protobuf::MessageField::some({
                    let mut proto = wa::ContextInfo::default();
                    proto.mentioned_jid = vec![
                        "111111@s.whatsapp.net".to_string(),
                        "222222@s.whatsapp.net".to_string(),
                    ];
                    proto.group_mentions = vec![{
                        let mut proto = wa::GroupMention::default();
                        proto.group_jid = Some("120363012345@g.us".to_string());
                        proto.group_subject = Some("Test Group".to_string());
                        proto
                    }];
                    proto
                });
                proto
            });
            proto
        }
    }

    /// Test: prepare_for_quote strips nested mentions and preserves content.
    #[test]
    fn media_caption_helper_keeps_the_cdn_reference() {
        let mut message = wa::Message::default();
        let mut image = wa::message::ImageMessage::default();
        image.direct_path = Some("/synthetic/image".into());
        image.media_key = Some(vec![7; 32]);
        image.caption = Some("original".into());
        message.image_message = waproto::protobuf::MessageField::some(image.clone());
        let updated = message.media_with_caption("replacement").unwrap();
        image.caption = Some("replacement".into());
        assert_eq!(updated.image_message.as_option(), Some(&image));
        assert_eq!(message.image_message.caption.as_deref(), Some("original"));

        let mut video = wa::message::VideoMessage::default();
        video.direct_path = Some("/synthetic/video".into());
        message.image_message = Default::default();
        message.video_message = waproto::protobuf::MessageField::some(video.clone());
        video.caption = Some("updated".into());
        assert_eq!(
            message
                .media_with_caption("updated")
                .unwrap()
                .video_message
                .as_option(),
            Some(&video)
        );
        assert!(
            wa::Message::text("plain")
                .media_with_caption("ignored")
                .is_none()
        );
    }

    #[test]
    fn text_with_link_preview_none_is_plain_conversation() {
        let msg = wa::Message::text_with_link_preview("hello", None);
        assert_eq!(msg.conversation.as_deref(), Some("hello"));
        assert!(msg.extended_text_message.is_unset());
    }

    #[test]
    fn text_with_link_preview_attaches_fields_and_defaults_matched_text_to_url() {
        use crate::types::link_preview::{LinkPreview, LinkPreviewType};

        let preview = LinkPreview::builder()
            .url("https://example.com/a")
            .title("Title")
            .jpeg_thumbnail(crate::types::byte_roles::JpegThumbnail::from_vec(vec![
                0xFF, 0xD8,
            ]))
            .preview_type(LinkPreviewType::Video)
            .build();
        let msg = wa::Message::text_with_link_preview("see https://example.com/a", Some(preview));
        let ext = msg
            .extended_text_message
            .as_option()
            .expect("extended text");
        assert_eq!(ext.text.as_deref(), Some("see https://example.com/a"));
        assert_eq!(ext.matched_text.as_deref(), Some("https://example.com/a"));
        assert_eq!(ext.title.as_deref(), Some("Title"));
        assert_eq!(ext.jpeg_thumbnail.as_deref(), Some([0xFF, 0xD8].as_slice()));
        assert_eq!(
            ext.preview_type,
            Some(wa::message::extended_text_message::PreviewType::VIDEO)
        );
        assert_eq!(ext.do_not_play_inline, Some(true));
    }

    #[test]
    fn text_with_link_preview_keeps_explicit_matched_text() {
        use crate::types::link_preview::LinkPreview;

        let preview = LinkPreview::builder()
            .url("https://example.com/final")
            .matched_text("example.com/a")
            .build();
        let msg = wa::Message::text_with_link_preview("go to example.com/a now", Some(preview));
        let ext = msg
            .extended_text_message
            .as_option()
            .expect("extended text");
        assert_eq!(ext.matched_text.as_deref(), Some("example.com/a"));
    }

    #[test]
    fn text_with_link_preview_attaches_complete_hq_and_drops_incomplete() {
        use crate::types::link_preview::{HqThumbnail, LinkPreview};

        let complete = HqThumbnail::builder()
            .direct_path("/v/t62.1")
            .thumb_hash(crate::download::FileSha256::from_bytes([1u8; 32]))
            .enc_thumb_hash(crate::download::FileEncSha256::from_bytes([2u8; 32]))
            .media_key(crate::download::MediaKey::from_bytes([3u8; 32]))
            .media_key_timestamp_ms(1_700_000_000_000i64)
            .width(800u32)
            .height(600u32)
            .build();
        let preview = LinkPreview::builder()
            .url("https://example.com/a")
            .jpeg_thumbnail(crate::types::byte_roles::JpegThumbnail::from_vec(vec![
                0xFF,
            ]))
            .hq_thumbnail(complete)
            .build();
        let msg = wa::Message::text_with_link_preview("x https://example.com/a", Some(preview));
        let ext = msg
            .extended_text_message
            .as_option()
            .expect("extended text");
        assert_eq!(ext.thumbnail_direct_path.as_deref(), Some("/v/t62.1"));
        assert_eq!(ext.thumbnail_sha256.as_deref(), Some([1u8; 32].as_slice()));
        assert_eq!(
            ext.thumbnail_enc_sha256.as_deref(),
            Some([2u8; 32].as_slice())
        );
        assert_eq!(ext.media_key.as_deref(), Some([3u8; 32].as_slice()));
        assert_eq!(ext.media_key_timestamp, Some(1_700_000_000_000));
        assert_eq!(ext.thumbnail_width, Some(800));

        let incomplete = HqThumbnail::builder()
            .direct_path("/v/t62.1")
            .thumb_hash(crate::download::FileSha256::from_bytes([1u8; 32]))
            .build();
        let preview = LinkPreview::builder()
            .url("https://example.com/a")
            .jpeg_thumbnail(crate::types::byte_roles::JpegThumbnail::from_vec(vec![
                0xFF,
            ]))
            .hq_thumbnail(incomplete)
            .hq_thumbnail_bytes(vec![9u8; 4])
            .build();
        let msg = wa::Message::text_with_link_preview("x https://example.com/a", Some(preview));
        let ext = msg
            .extended_text_message
            .as_option()
            .expect("extended text");
        assert_eq!(ext.jpeg_thumbnail.as_deref(), Some([0xFF].as_slice()));
        assert!(
            ext.thumbnail_direct_path.is_none(),
            "incomplete HQ is dropped whole"
        );
        assert!(ext.thumbnail_sha256.is_none());
        assert!(ext.media_key.is_none());
    }

    #[test]
    fn test_prepare_for_quote_strips_mentions_preserves_content() {
        use wa::message::extended_text_message::{FontType, PreviewType};

        let original = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some("Hello @user1 @user2".to_string());
                proto.matched_text = Some("https://example.com".to_string());
                proto.description = Some("Example description".to_string());
                proto.title = Some("Example Title".to_string());
                proto.text_argb = Some(0xFFFFFF);
                proto.background_argb = Some(0x000000);
                proto.font = Some(FontType::SYSTEM_BOLD);
                proto.preview_type = Some(PreviewType::VIDEO);
                proto.context_info = waproto::protobuf::MessageField::some({
                    let mut proto = wa::ContextInfo::default();
                    proto.mentioned_jid = vec![
                        "111111@s.whatsapp.net".to_string(),
                        "222222@s.whatsapp.net".to_string(),
                    ];
                    proto.group_mentions = vec![{
                        let mut proto = wa::GroupMention::default();
                        proto.group_jid = Some("120363012345@g.us".to_string());
                        proto.group_subject = Some("Test Group".to_string());
                        proto
                    }]; // Other context_info fields that should be preserved

                    proto.is_forwarded = Some(true);
                    proto.forwarding_score = Some(5);
                    proto
                });
                proto
            });
            proto
        };

        let ext = original.extended_text_message.as_option().unwrap();
        let ctx = ext.context_info.as_option().unwrap();
        assert_eq!(ctx.mentioned_jid.len(), 2);
        assert_eq!(ctx.group_mentions.len(), 1);

        let prepared = original.prepare_for_quote();

        let ext = prepared.extended_text_message.as_option().unwrap();
        let ctx = ext.context_info.as_option().unwrap();
        assert!(
            ctx.mentioned_jid.is_empty(),
            "mentioned_jid should be empty after prepare_for_quote"
        );
        assert!(
            ctx.group_mentions.is_empty(),
            "group_mentions should be empty after prepare_for_quote"
        );

        assert!(
            ctx.quoted_message.is_unset(),
            "quoted_message should be None after prepare_for_quote"
        );
        assert!(
            ctx.stanza_id.is_none(),
            "stanza_id should be None after prepare_for_quote"
        );
        assert!(
            ctx.participant.is_none(),
            "participant should be None after prepare_for_quote"
        );
        assert!(
            ctx.remote_jid.is_none(),
            "remote_jid should be None after prepare_for_quote"
        );

        assert_eq!(ext.text.as_deref(), Some("Hello @user1 @user2"));
        assert_eq!(ext.matched_text.as_deref(), Some("https://example.com"));
        assert_eq!(ext.description.as_deref(), Some("Example description"));
        assert_eq!(ext.title.as_deref(), Some("Example Title"));
        assert_eq!(ext.text_argb, Some(0xFFFFFF));
        assert_eq!(ext.background_argb, Some(0x000000));
        assert_eq!(ext.font, Some(FontType::SYSTEM_BOLD));
        assert_eq!(ext.preview_type, Some(PreviewType::VIDEO));

        assert_eq!(ctx.is_forwarded, Some(true));
        assert_eq!(ctx.forwarding_score, Some(5));
    }

    /// Test: prepare_for_quote preserves media message fields (caption, url, dimensions, etc.)
    #[test]
    fn test_prepare_for_quote_preserves_media_fields() {
        let original = {
            let mut proto = wa::Message::default();
            proto.image_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ImageMessage::default();
                proto.url = Some("https://mmg.whatsapp.net/...".to_string());
                proto.mimetype = Some("image/jpeg".to_string());
                proto.caption = Some("Check out this image!".to_string());
                proto.file_sha256 = Some(vec![1, 2, 3, 4]);
                proto.file_length = Some(12345);
                proto.height = Some(1080);
                proto.width = Some(1920);
                proto.media_key = Some(vec![5, 6, 7, 8]);
                proto.direct_path = Some("/v/t62.1234-5/...".to_string());
                proto.context_info = waproto::protobuf::MessageField::some({
                    let mut proto = wa::ContextInfo::default();
                    proto.mentioned_jid = vec!["someone@s.whatsapp.net".to_string()];
                    proto
                });
                proto
            });
            proto
        };

        let prepared = original.prepare_for_quote();

        let img = prepared.image_message.as_option().unwrap();
        let ctx = img.context_info.as_option().unwrap();

        assert!(ctx.mentioned_jid.is_empty());

        assert_eq!(img.url.as_deref(), Some("https://mmg.whatsapp.net/..."));
        assert_eq!(img.mimetype.as_deref(), Some("image/jpeg"));
        assert_eq!(img.caption.as_deref(), Some("Check out this image!"));
        assert_eq!(img.file_sha256, Some(vec![1, 2, 3, 4]));
        assert_eq!(img.file_length, Some(12345));
        assert_eq!(img.height, Some(1080));
        assert_eq!(img.width, Some(1920));
        assert_eq!(img.media_key, Some(vec![5, 6, 7, 8]));
        assert_eq!(img.direct_path.as_deref(), Some("/v/t62.1234-5/..."));
    }

    /// Test: prepare_for_quote breaks quote chains (Web: 3JJWKHeu5-P.js:48734-48742).
    #[test]
    fn test_prepare_for_quote_breaks_quote_chain() {
        let original = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some("This is a reply".to_string());
                proto.context_info = waproto::protobuf::MessageField::some({
                    let mut proto = wa::ContextInfo::default();
                    proto.stanza_id = Some("original-msg-id".to_string());
                    proto.participant = Some("original-sender@s.whatsapp.net".to_string());
                    proto.remote_jid = Some("chat@s.whatsapp.net".to_string());
                    proto.quoted_message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::Message::default();
                        proto.conversation = Some("The original message".to_string());
                        proto
                    });
                    proto.mentioned_jid = vec!["user@s.whatsapp.net".to_string()];
                    proto.is_forwarded = Some(true);
                    proto.forwarding_score = Some(3);
                    proto
                });
                proto
            });
            proto
        };

        let prepared = original.prepare_for_quote();

        let ext = prepared.extended_text_message.as_option().unwrap();
        let ctx = ext.context_info.as_option().unwrap();

        assert!(
            ctx.quoted_message.is_unset(),
            "quoted_message should be None (quote chain broken)"
        );
        assert!(
            ctx.stanza_id.is_none(),
            "stanza_id should be None (quote chain broken)"
        );
        assert!(
            ctx.participant.is_none(),
            "participant should be None (quote chain broken)"
        );
        assert!(
            ctx.remote_jid.is_none(),
            "remote_jid should be None (quote chain broken)"
        );
        assert!(
            ctx.mentioned_jid.is_empty(),
            "mentioned_jid should be empty"
        );

        assert_eq!(
            ctx.is_forwarded,
            Some(true),
            "is_forwarded should be preserved"
        );
        assert_eq!(
            ctx.forwarding_score,
            Some(3),
            "forwarding_score should be preserved"
        );

        assert_eq!(ext.text.as_deref(), Some("This is a reply"));
    }

    /// Test: set_context_info works for extended_text_message
    #[test]
    fn test_set_context_info_extended_text() {
        let mut msg = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some("Reply text".to_string());
                proto
            });
            proto
        };

        let context = {
            let mut proto = wa::ContextInfo::default();
            proto.stanza_id = Some("test-id".to_string());
            proto.participant = Some("sender@s.whatsapp.net".to_string());
            proto
        };

        assert!(msg.set_context_info(context));

        let ext = msg.extended_text_message.as_option().unwrap();
        let ctx = ext.context_info.as_option().unwrap();
        assert_eq!(ctx.stanza_id.as_deref(), Some("test-id"));
        assert_eq!(ctx.participant.as_deref(), Some("sender@s.whatsapp.net"));
    }

    /// Test: set_context_info works for image_message
    #[test]
    fn test_set_context_info_image() {
        let mut msg = {
            let mut proto = wa::Message::default();
            proto.image_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ImageMessage::default();
                proto.caption = Some("Image caption".to_string());
                proto
            });
            proto
        };

        let context = {
            let mut proto = wa::ContextInfo::default();
            proto.stanza_id = Some("img-id".to_string());
            proto
        };

        assert!(msg.set_context_info(context));

        let img = msg.image_message.as_option().unwrap();
        assert!(img.context_info.is_set());
        assert_eq!(
            img.context_info.as_option().unwrap().stanza_id.as_deref(),
            Some("img-id")
        );
    }

    /// Test: set_context_info works for location_message
    #[test]
    fn test_set_context_info_location() {
        let mut msg = {
            let mut proto = wa::Message::default();
            proto.location_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::LocationMessage::default();
                proto.degrees_latitude = Some(40.7128);
                proto.degrees_longitude = Some(-74.0060);
                proto.name = Some("New York".to_string());
                proto
            });
            proto
        };

        let context = {
            let mut proto = wa::ContextInfo::default();
            proto.stanza_id = Some("loc-id".to_string());
            proto
        };

        assert!(msg.set_context_info(context));

        let loc = msg.location_message.as_option().unwrap();
        assert!(loc.context_info.is_set());
    }

    #[test]
    fn test_set_context_info_promotes_bare_conversation() {
        let mut msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("Simple text".to_string());
            proto
        };

        let context = {
            let mut proto = wa::ContextInfo::default();
            proto.stanza_id = Some("test-id".to_string());
            proto
        };

        assert!(msg.set_context_info(context));
        assert!(msg.conversation.is_none(), "conversation must be moved out");
        let ext = msg
            .extended_text_message
            .as_option()
            .expect("promoted to extended_text_message");
        assert_eq!(ext.text.as_deref(), Some("Simple text"));
        assert_eq!(
            ext.context_info
                .as_option()
                .and_then(|c| c.stanza_id.as_deref()),
            Some("test-id")
        );
    }

    #[test]
    fn test_set_context_info_returns_false_on_empty_message() {
        let mut msg = wa::Message::default();
        let context = {
            let mut proto = wa::ContextInfo::default();
            proto.stanza_id = Some("test-id".to_string());
            proto
        };
        assert!(!msg.set_context_info(context));
        assert!(msg.conversation.is_none());
        assert!(msg.extended_text_message.is_unset());
    }

    /// Test: build_quote_context produces correct structure.
    #[test]
    fn test_build_quote_context() {
        let original = create_message_with_mentions();

        let context = build_quote_context("3EB0123456789", "1234567890@s.whatsapp.net", &original);

        assert_eq!(context.stanza_id.as_deref(), Some("3EB0123456789"));
        assert_eq!(
            context.participant.as_deref(),
            Some("1234567890@s.whatsapp.net")
        );

        let quoted = context.quoted_message.as_option().unwrap();
        let ext = quoted.extended_text_message.as_option().unwrap();
        let quoted_ctx = ext.context_info.as_option().unwrap();
        assert!(
            quoted_ctx.mentioned_jid.is_empty(),
            "Quoted message mentions should be stripped"
        );
    }

    /// Test: prepare_for_quote handles ephemeral wrapper
    #[test]
    fn test_prepare_for_quote_ephemeral() {
        let ephemeral_msg = {
            let mut proto = wa::Message::default();
            proto.ephemeral_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::FutureProofMessage::default();
                proto.message =
                    waproto::protobuf::MessageField::some(create_message_with_mentions());
                proto
            });
            proto
        };

        let prepared = ephemeral_msg.prepare_for_quote();

        let inner = prepared
            .ephemeral_message
            .as_option()
            .unwrap()
            .message
            .as_option()
            .unwrap();
        let ext = inner.extended_text_message.as_option().unwrap();
        let ctx = ext.context_info.as_option().unwrap();

        assert!(
            ctx.mentioned_jid.is_empty(),
            "Mentions inside ephemeral wrapper should be stripped"
        );
    }

    /// Test: prepare_for_quote handles view_once wrapper
    #[test]
    fn test_prepare_for_quote_view_once() {
        let view_once_msg = {
            let mut proto = wa::Message::default();
            proto.view_once_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::FutureProofMessage::default();
                proto.message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::Message::default();
                    proto.image_message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::message::ImageMessage::default();
                        proto.context_info = waproto::protobuf::MessageField::some({
                            let mut proto = wa::ContextInfo::default();
                            proto.mentioned_jid = vec!["someone@s.whatsapp.net".to_string()];
                            proto
                        });
                        proto
                    });
                    proto
                });
                proto
            });
            proto
        };

        let prepared = view_once_msg.prepare_for_quote();

        let inner = prepared
            .view_once_message
            .as_option()
            .unwrap()
            .message
            .as_option()
            .unwrap();
        let img = inner.image_message.as_option().unwrap();
        let ctx = img.context_info.as_option().unwrap();

        assert!(
            ctx.mentioned_jid.is_empty(),
            "Mentions inside view_once wrapper should be stripped"
        );
    }

    /// Test: prepare_for_quote handles device_sent_message wrapper (other device).
    #[test]
    fn test_prepare_for_quote_device_sent_message() {
        let device_sent_msg = {
            let mut proto = wa::Message::default();
            proto.device_sent_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::DeviceSentMessage::default();
                proto.destination_jid = Some("1234567890@s.whatsapp.net".to_string());
                proto.message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::Message::default();
                    proto.extended_text_message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::message::ExtendedTextMessage::default();
                        proto.text = Some("Message from other device".to_string());
                        proto.context_info = waproto::protobuf::MessageField::some({
                            let mut proto = wa::ContextInfo::default();
                            proto.mentioned_jid = vec![
                                "user1@s.whatsapp.net".to_string(),
                                "user2@s.whatsapp.net".to_string(),
                            ];
                            proto.group_mentions = vec![{
                                let mut proto = wa::GroupMention::default();
                                proto.group_jid = Some("group@g.us".to_string());
                                proto.group_subject = Some("Group Name".to_string());
                                proto
                            }];
                            proto
                        });
                        proto
                    });
                    proto
                });
                proto.phash = Some("somephash".to_string());
                proto
            });
            proto
        };

        let prepared = device_sent_msg.prepare_for_quote();

        let wrapper = prepared.device_sent_message.as_option().unwrap();
        let inner = wrapper.message.as_option().unwrap();
        let ext = inner.extended_text_message.as_option().unwrap();
        let ctx = ext.context_info.as_option().unwrap();

        assert!(
            ctx.mentioned_jid.is_empty(),
            "mentioned_jid inside device_sent_message should be stripped"
        );
        assert!(
            ctx.group_mentions.is_empty(),
            "group_mentions inside device_sent_message should be stripped"
        );

        assert_eq!(ext.text.as_deref(), Some("Message from other device"));
        assert_eq!(
            wrapper.destination_jid.as_deref(),
            Some("1234567890@s.whatsapp.net")
        );
        assert_eq!(wrapper.phash.as_deref(), Some("somephash"));
    }

    /// Test: prepare_for_quote handles edited_message wrapper.
    #[test]
    fn test_prepare_for_quote_edited_message() {
        let edited_msg = {
            let mut proto = wa::Message::default();
            proto.edited_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::FutureProofMessage::default();
                proto.message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::Message::default();
                    proto.extended_text_message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::message::ExtendedTextMessage::default();
                        proto.text = Some("Edited message text".to_string());
                        proto.context_info = waproto::protobuf::MessageField::some({
                            let mut proto = wa::ContextInfo::default();
                            proto.mentioned_jid = vec!["mentioned@s.whatsapp.net".to_string()];
                            proto.group_mentions = vec![{
                                let mut proto = wa::GroupMention::default();
                                proto.group_jid = Some("editedgroup@g.us".to_string());
                                proto.group_subject = Some("Edited Group".to_string());
                                proto
                            }];
                            proto
                        });
                        proto
                    });
                    proto
                });
                proto
            });
            proto
        };

        let prepared = edited_msg.prepare_for_quote();

        let inner = prepared
            .edited_message
            .as_option()
            .unwrap()
            .message
            .as_option()
            .unwrap();
        let ext = inner.extended_text_message.as_option().unwrap();
        let ctx = ext.context_info.as_option().unwrap();

        assert!(
            ctx.mentioned_jid.is_empty(),
            "mentioned_jid inside edited_message should be stripped"
        );
        assert!(
            ctx.group_mentions.is_empty(),
            "group_mentions inside edited_message should be stripped"
        );

        assert_eq!(ext.text.as_deref(), Some("Edited message text"));
    }

    /// Test: prepare_for_quote handles nested wrappers (device_sent -> ephemeral -> content).
    #[test]
    fn test_prepare_for_quote_nested_wrappers() {
        let nested_wrapper_msg = {
            let mut proto = wa::Message::default();
            proto.device_sent_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::DeviceSentMessage::default();
                proto.destination_jid = Some("dest@s.whatsapp.net".to_string());
                proto.message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::Message::default();
                    proto.ephemeral_message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::message::FutureProofMessage::default();
                        proto.message = waproto::protobuf::MessageField::some({
                            let mut proto = wa::Message::default();
                            proto.image_message = waproto::protobuf::MessageField::some({
                                let mut proto = wa::message::ImageMessage::default();
                                proto.caption = Some("Nested image".to_string());
                                proto.context_info = waproto::protobuf::MessageField::some({
                                    let mut proto = wa::ContextInfo::default();
                                    proto.mentioned_jid = vec!["deep@s.whatsapp.net".to_string()];
                                    proto
                                });
                                proto
                            });
                            proto
                        });
                        proto
                    });
                    proto
                });
                proto
            });
            proto
        };

        let prepared = nested_wrapper_msg.prepare_for_quote();

        let device_sent = prepared.device_sent_message.as_option().unwrap();
        let device_inner = device_sent.message.as_option().unwrap();
        let ephemeral = device_inner.ephemeral_message.as_option().unwrap();
        let ephemeral_inner = ephemeral.message.as_option().unwrap();
        let img = ephemeral_inner.image_message.as_option().unwrap();
        let ctx = img.context_info.as_option().unwrap();

        assert!(
            ctx.mentioned_jid.is_empty(),
            "Mentions in deeply nested wrappers should be stripped"
        );

        assert_eq!(img.caption.as_deref(), Some("Nested image"));
    }

    /// Test: Multiple message types with context_info can have it set.
    #[test]
    fn test_set_context_info_various_types() {
        let test_cases: Vec<wa::Message> = vec![
            {
                let mut proto = wa::Message::default();
                proto.video_message = waproto::protobuf::MessageField::some(Default::default());
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.audio_message = waproto::protobuf::MessageField::some(Default::default());
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.document_message = waproto::protobuf::MessageField::some(Default::default());
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.sticker_message = waproto::protobuf::MessageField::some(Default::default());
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.contact_message = waproto::protobuf::MessageField::some(Default::default());
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.poll_creation_message =
                    waproto::protobuf::MessageField::some(Default::default());
                proto
            },
        ];

        for mut msg in test_cases {
            let context = {
                let mut proto = wa::ContextInfo::default();
                proto.stanza_id = Some("test".to_string());
                proto
            };
            assert!(
                msg.set_context_info(context),
                "set_context_info should succeed for this message type"
            );
        }
    }

    /// Test: Bot quote chains are preserved (Web: 3JJWKHeu5-P.js:48737-48742).
    #[test]
    fn test_prepare_for_quote_preserves_bot_quote_chain() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some("Bot reply".to_string());
                proto.context_info = waproto::protobuf::MessageField::some({
                    let mut proto = wa::ContextInfo::default(); // Bot JID - starts with 1313555

                    proto.participant = Some("131355512345@s.whatsapp.net".to_string());
                    proto.stanza_id = Some("bot-msg-id".to_string());
                    proto.remote_jid = Some("chat@g.us".to_string());
                    proto.quoted_message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::Message::default();
                        proto.conversation = Some("Original user message".to_string());
                        proto
                    });
                    proto.mentioned_jid = vec!["user@s.whatsapp.net".to_string()];
                    proto
                });
                proto
            });
            proto
        };

        let prepared = msg.prepare_for_quote();
        let ctx = prepared
            .extended_text_message
            .as_option()
            .unwrap()
            .context_info
            .as_option()
            .unwrap();

        assert!(
            ctx.quoted_message.is_set(),
            "Bot quote chain should be preserved"
        );
        assert!(ctx.stanza_id.is_some(), "Bot stanza_id should be preserved");
        assert!(
            ctx.participant.is_some(),
            "Bot participant should be preserved"
        );
        assert!(
            ctx.remote_jid.is_some(),
            "Bot remote_jid should be preserved"
        );

        assert!(
            ctx.mentioned_jid.is_empty(),
            "Mentions should still be cleared even for bots"
        );
    }

    /// Test: Bot with @bot server also has quote chain preserved.
    #[test]
    fn test_prepare_for_quote_preserves_bot_server_quote_chain() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some("Bot reply".to_string());
                proto.context_info = waproto::protobuf::MessageField::some({
                    let mut proto = wa::ContextInfo::default(); // Bot JID with @bot server

                    proto.participant = Some("mybot@bot".to_string());
                    proto.stanza_id = Some("bot-msg-id".to_string());
                    proto.quoted_message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::Message::default();
                        proto.conversation = Some("Original".to_string());
                        proto
                    });
                    proto
                });
                proto
            });
            proto
        };

        let prepared = msg.prepare_for_quote();
        let ctx = prepared
            .extended_text_message
            .as_option()
            .unwrap()
            .context_info
            .as_option()
            .unwrap();

        assert!(
            ctx.quoted_message.is_set(),
            "Bot (@bot server) quote chain should be preserved"
        );
    }

    #[test]
    fn test_prepare_for_quote_preserves_message_context_info_on_text() {
        let mut msg = wa::Message::default();
        msg.conversation = Some("hello".to_string());
        msg.message_context_info = waproto::protobuf::MessageField::some({
            let mut ctx = wa::MessageContextInfo::default();
            ctx.message_secret = Some(vec![1, 2, 3]);
            ctx
        });
        let prepared = msg.prepare_for_quote();
        assert_eq!(prepared.conversation.as_deref(), Some("hello"));
        assert_eq!(
            prepared
                .message_context_info
                .as_option()
                .and_then(|c| c.message_secret.as_deref()),
            Some(&[1, 2, 3][..])
        );
    }

    /// Test: Newsletter participant resolution uses chat JID.
    #[test]
    fn test_build_quote_context_newsletter() {
        let sender: Jid = "123456@s.whatsapp.net".parse().unwrap();
        let chat: Jid = "1234567890@newsletter".parse().unwrap();
        let msg = wa::Message::default();

        let ctx = build_quote_context_with_info("msg-id", &sender, &chat, &chat, &msg);

        assert_eq!(
            ctx.participant.as_deref(),
            Some("1234567890@newsletter"),
            "Newsletter participant should be the newsletter JID"
        );
        assert_eq!(ctx.stanza_id.as_deref(), Some("msg-id"));
    }

    /// Test: Normal message participant resolution uses sender JID.
    #[test]
    fn test_build_quote_context_normal_message() {
        let sender: Jid = "123456@s.whatsapp.net".parse().unwrap();
        let chat: Jid = "group@g.us".parse().unwrap();
        let msg = wa::Message::default();

        let ctx = build_quote_context_with_info("msg-id", &sender, &chat, &chat, &msg);

        assert_eq!(
            ctx.participant.as_deref(),
            Some("123456@s.whatsapp.net"),
            "Normal message participant should be the sender JID"
        );
    }

    /// Test: Status broadcast participant resolution uses sender JID (fallback).
    #[test]
    fn test_build_quote_context_status_broadcast() {
        let sender: Jid = "123456@s.whatsapp.net".parse().unwrap();
        let chat: Jid = "status@broadcast".parse().unwrap();
        let msg = wa::Message::default();

        let ctx = build_quote_context_with_info("msg-id", &sender, &chat, &chat, &msg);

        assert_eq!(
            ctx.participant.as_deref(),
            Some("123456@s.whatsapp.net"),
            "Status broadcast participant should fall back to sender"
        );
    }

    // ── into_base_message tests ──────────────────────────────────────────

    /// Test: into_base_message unwraps DeviceSentMessage containing a reaction.
    #[test]
    fn test_into_base_message_unwraps_device_sent_reaction() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.device_sent_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::DeviceSentMessage::default();
                proto.destination_jid = Some("5511999999999@s.whatsapp.net".to_string());
                proto.message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::Message::default();
                    proto.reaction_message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::message::ReactionMessage::default();
                        proto.text = Some("\u{2764}".to_string());
                        proto
                    });
                    proto
                });
                proto
            });
            proto
        };

        let unwrapped = msg.into_base_message();
        assert!(
            unwrapped.device_sent_message.is_unset(),
            "device_sent_message wrapper should be removed"
        );
        assert!(
            unwrapped.reaction_message.is_set(),
            "reaction_message should be accessible after unwrapping"
        );
        assert_eq!(
            unwrapped
                .reaction_message
                .as_option()
                .unwrap()
                .text
                .as_deref(),
            Some("\u{2764}")
        );
    }

    /// Test: into_base_message unwraps nested DSM + ephemeral wrappers.
    #[test]
    fn test_into_base_message_unwraps_nested_dsm_ephemeral() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.device_sent_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::DeviceSentMessage::default();
                proto.destination_jid = Some("5511999999999@s.whatsapp.net".to_string());
                proto.message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::Message::default();
                    proto.ephemeral_message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::message::FutureProofMessage::default();
                        proto.message = waproto::protobuf::MessageField::some({
                            let mut proto = wa::Message::default();
                            proto.conversation = Some("secret".to_string());
                            proto
                        });
                        proto
                    });
                    proto
                });
                proto
            });
            proto
        };

        let unwrapped = msg.into_base_message();
        assert_eq!(
            unwrapped.conversation.as_deref(),
            Some("secret"),
            "should unwrap through DSM then ephemeral to reach conversation"
        );
    }

    /// Test: into_base_message passes through a plain message unchanged.
    #[test]
    fn test_into_base_message_passthrough_plain() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hello".to_string());
            proto
        };

        let unwrapped = msg.into_base_message();
        assert_eq!(unwrapped.conversation.as_deref(), Some("hello"));
    }

    /// Test: into_base_message handles DSM with no inner message.
    #[test]
    fn test_into_base_message_empty_dsm() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.device_sent_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::DeviceSentMessage::default();
                proto.destination_jid = Some("5511999999999@s.whatsapp.net".to_string());
                proto
            });
            proto
        };

        let unwrapped = msg.into_base_message();
        // With no inner message the wrapper is preserved
        assert!(
            unwrapped.device_sent_message.is_set(),
            "empty DSM wrapper should be preserved"
        );
        assert!(unwrapped.conversation.is_none());
    }

    // ── merge_dsm_context tests ──────────────────────────────────────────

    #[test]
    fn test_merge_dsm_context_both_none() {
        assert!(merge_dsm_context(None, None).is_none());
    }

    #[test]
    fn test_merge_dsm_context_inner_only() {
        let inner = {
            let mut proto = wa::MessageContextInfo::default();
            proto.message_secret = Some(vec![1, 2, 3]);
            proto
        };
        let result = merge_dsm_context(Some(inner.clone()), None).unwrap();
        assert_eq!(result.message_secret, Some(vec![1, 2, 3]));
    }

    #[test]
    fn test_merge_dsm_context_outer_only() {
        let outer = {
            let mut proto = wa::MessageContextInfo::default();
            proto.message_secret = Some(vec![4, 5, 6]); // Distinguishable payload: is_set() alone cannot tell outer's
            // value apart from a default the merge might set on its own.

            proto.limit_sharing_v2 = waproto::protobuf::MessageField::some({
                let mut proto = wa::LimitSharing::default();
                proto.sharing_limited = Some(true);
                proto.limit_sharing_setting_timestamp = Some(12345);
                proto
            });
            proto
        };
        let result = merge_dsm_context(None, Some(&outer)).unwrap();
        assert_eq!(
            result.message_secret,
            Some(vec![4, 5, 6]),
            "message_secret should come from outer when inner is None"
        );
        let ls = result
            .limit_sharing_v2
            .as_option()
            .expect("limit_sharing_v2 should come from outer");
        assert_eq!(ls.sharing_limited, Some(true));
        assert_eq!(ls.limit_sharing_setting_timestamp, Some(12345));
    }

    #[test]
    fn test_merge_dsm_context_outer_only_preserves_non_subset_fields() {
        let outer = {
            let mut proto = wa::MessageContextInfo::default();
            proto.message_add_on_duration_in_secs = Some(86400);
            proto
        };
        let result = merge_dsm_context(None, Some(&outer)).unwrap();
        assert_eq!(
            result.message_add_on_duration_in_secs,
            Some(86400),
            "hoisted fields outside the merge subset must survive unwrap"
        );
    }

    #[test]
    fn test_merge_dsm_context_inner_preferred_for_secret() {
        let inner = {
            let mut proto = wa::MessageContextInfo::default();
            proto.message_secret = Some(vec![1, 2, 3]);
            proto
        };
        let outer = {
            let mut proto = wa::MessageContextInfo::default();
            proto.message_secret = Some(vec![4, 5, 6]);
            proto
        };
        let result = merge_dsm_context(Some(inner), Some(&outer)).unwrap();
        assert_eq!(
            result.message_secret,
            Some(vec![1, 2, 3]),
            "inner message_secret should be preferred over outer"
        );
    }

    #[test]
    fn test_merge_dsm_context_secret_fallback_to_outer() {
        let inner = {
            let mut proto = wa::MessageContextInfo::default();
            proto.message_secret = None;
            proto
        };
        let outer = {
            let mut proto = wa::MessageContextInfo::default();
            proto.message_secret = Some(vec![4, 5, 6]);
            proto
        };
        let result = merge_dsm_context(Some(inner), Some(&outer)).unwrap();
        assert_eq!(
            result.message_secret,
            Some(vec![4, 5, 6]),
            "should fall back to outer message_secret when inner is None"
        );
    }

    #[test]
    fn test_merge_dsm_context_limit_sharing_v2_always_outer() {
        let inner_ls = wa::LimitSharing::default();
        let outer_ls = wa::LimitSharing::default();
        let inner = {
            let mut proto = wa::MessageContextInfo::default();
            proto.limit_sharing_v2 = waproto::protobuf::MessageField::some(inner_ls);
            proto
        };
        let outer = {
            let mut proto = wa::MessageContextInfo::default();
            proto.limit_sharing_v2 = waproto::protobuf::MessageField::some(outer_ls);
            proto
        };
        let result = merge_dsm_context(Some(inner), Some(&outer)).unwrap();
        assert!(
            result.limit_sharing_v2.is_set(),
            "limit_sharing_v2 should always come from outer"
        );

        // When outer is None, inner's limit_sharing_v2 should be cleared
        let inner_with_ls = {
            let mut proto = wa::MessageContextInfo::default();
            proto.limit_sharing_v2 =
                waproto::protobuf::MessageField::some(wa::LimitSharing::default());
            proto
        };
        let result = merge_dsm_context(Some(inner_with_ls), None).unwrap();
        assert!(
            result.limit_sharing_v2.is_unset(),
            "limit_sharing_v2 should be cleared when outer is None"
        );
    }

    #[test]
    fn test_merge_dsm_context_thread_id_fallback() {
        let outer = {
            let mut proto = wa::MessageContextInfo::default();
            proto.thread_id = vec![wa::ThreadID::default()];
            proto
        };
        // Inner has empty thread_id → should fall back to outer
        let inner_empty = wa::MessageContextInfo::default();
        let result = merge_dsm_context(Some(inner_empty), Some(&outer)).unwrap();
        assert_eq!(
            result.thread_id.len(),
            1,
            "should fall back to outer thread_id when inner is empty"
        );

        // Inner has non-empty thread_id → should keep inner
        let inner_filled = {
            let mut proto = wa::MessageContextInfo::default();
            proto.thread_id = vec![wa::ThreadID::default(), wa::ThreadID::default()];
            proto
        };
        let result = merge_dsm_context(Some(inner_filled), Some(&outer)).unwrap();
        assert_eq!(
            result.thread_id.len(),
            2,
            "should keep inner thread_id when non-empty"
        );
    }

    #[test]
    fn quote_context_omits_remote_jid_same_chat_group() {
        let sender: Jid = "551199887766@s.whatsapp.net".parse().unwrap();
        let group: Jid = "120363098765432100@g.us".parse().unwrap();
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hello".into());
            proto
        };

        // Same-chat reply (quoted chat == target): WA Web omits remote_jid.
        let ctx = build_quote_context_with_info("msg-id-123", &sender, &group, &group, &msg);

        assert_eq!(ctx.stanza_id.as_deref(), Some("msg-id-123"));
        assert_eq!(
            ctx.participant.as_deref(),
            Some("551199887766@s.whatsapp.net")
        );
        assert_eq!(ctx.remote_jid, None);
        assert!(ctx.quoted_message.is_set());
        assert!(ctx.mentioned_jid.is_empty());
    }

    #[test]
    fn quote_context_omits_remote_jid_same_chat_dm() {
        let sender: Jid = "551199887766@s.whatsapp.net".parse().unwrap();
        let chat: Jid = "551199887766@s.whatsapp.net".parse().unwrap();
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("ping".into());
            proto
        };

        let ctx = build_quote_context_with_info("msg-id-456", &sender, &chat, &chat, &msg);

        assert_eq!(ctx.remote_jid, None);
        assert_eq!(
            ctx.participant.as_deref(),
            Some("551199887766@s.whatsapp.net")
        );
    }

    #[test]
    fn quote_context_emits_remote_jid_cross_chat() {
        // Quoting a message from group A while sending into group B.
        let sender: Jid = "551199887766@s.whatsapp.net".parse().unwrap();
        let quoted_chat: Jid = "120363000000000001@g.us".parse().unwrap();
        let target_chat: Jid = "120363000000000002@g.us".parse().unwrap();
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("cross".into());
            proto
        };

        let ctx =
            build_quote_context_with_info("msg-id-x", &sender, &quoted_chat, &target_chat, &msg);

        assert_eq!(ctx.remote_jid.as_deref(), Some("120363000000000001@g.us"));
    }

    #[test]
    fn quote_context_status_reply_is_cross_chat() {
        // Replying in a DM to a status: status@broadcast != DM target.
        let sender: Jid = "551199887766@s.whatsapp.net".parse().unwrap();
        let status: Jid = "status@broadcast".parse().unwrap();
        let target: Jid = "551199887766@s.whatsapp.net".parse().unwrap();
        let msg = wa::Message::default();

        let ctx = build_quote_context_with_info("msg-id-s", &sender, &status, &target, &msg);

        assert_eq!(ctx.remote_jid.as_deref(), Some("status@broadcast"));
    }

    #[test]
    fn quote_context_device_suffix_treated_as_same_chat() {
        // is_same_chat_as ignores the device suffix, so this stays a same-chat reply.
        let sender: Jid = "551199887766@s.whatsapp.net".parse().unwrap();
        let quoted_chat: Jid = "551199887766@s.whatsapp.net".parse().unwrap();
        let target_chat = quoted_chat.with_device(5);
        let msg = wa::Message::default();

        let ctx =
            build_quote_context_with_info("msg-id-d", &sender, &quoted_chat, &target_chat, &msg);

        assert_eq!(ctx.remote_jid, None);
    }

    #[test]
    fn quote_context_cross_chat_remote_jid_drops_device_suffix() {
        // A device-scoped quoted chat must emit a device-less remote_jid: a chat
        // reference carries no device.
        let sender: Jid = "551199887766@s.whatsapp.net".parse().unwrap();
        let quoted_chat = sender.with_device(5);
        let target_chat: Jid = "5521988776655@s.whatsapp.net".parse().unwrap();
        let msg = wa::Message::default();

        let ctx =
            build_quote_context_with_info("msg-id-dev", &sender, &quoted_chat, &target_chat, &msg);

        assert_eq!(
            ctx.remote_jid.as_deref(),
            Some("551199887766@s.whatsapp.net")
        );
    }

    #[test]
    fn quote_context_newsletter_uses_channel_as_participant() {
        let sender: Jid = "551199887766@s.whatsapp.net".parse().unwrap();
        let newsletter: Jid = "120363099999999999@newsletter".parse().unwrap();
        let msg = wa::Message::default();

        // Same-chat newsletter reply: participant stays the channel; remote_jid omitted.
        let ctx =
            build_quote_context_with_info("msg-id-789", &sender, &newsletter, &newsletter, &msg);

        assert_eq!(
            ctx.participant.as_deref(),
            Some("120363099999999999@newsletter")
        );
        assert_eq!(ctx.remote_jid, None);
    }

    #[test]
    fn quote_context_newsletter_cross_chat_sets_both() {
        // Quoting a newsletter post while sending into a different newsletter:
        // participant stays the quoted channel AND remote_jid is emitted.
        let sender: Jid = "551199887766@s.whatsapp.net".parse().unwrap();
        let quoted: Jid = "120363099999999999@newsletter".parse().unwrap();
        let target: Jid = "120363011111111111@newsletter".parse().unwrap();
        let msg = wa::Message::default();

        let ctx = build_quote_context_with_info("msg-id-nx", &sender, &quoted, &target, &msg);

        assert_eq!(
            ctx.participant.as_deref(),
            Some("120363099999999999@newsletter")
        );
        assert_eq!(
            ctx.remote_jid.as_deref(),
            Some("120363099999999999@newsletter")
        );
    }

    #[test]
    fn quote_context_strips_mentions_from_quoted_message() {
        let sender: Jid = "551199887766@s.whatsapp.net".parse().unwrap();
        let group: Jid = "120363098765432100@g.us".parse().unwrap();
        let msg = create_message_with_mentions();

        let ctx = build_quote_context_with_info("msg-id", &sender, &group, &group, &msg);

        // The quoted message's nested context_info should have mentions stripped
        let quoted = ctx.quoted_message.into_option().unwrap();
        let inner_ctx = quoted
            .extended_text_message
            .into_option()
            .unwrap()
            .context_info
            .into_option()
            .unwrap();
        assert!(inner_ctx.mentioned_jid.is_empty());
        assert!(inner_ctx.group_mentions.is_empty());
        // The outer context should have no mentions
        assert!(ctx.mentioned_jid.is_empty());
    }

    fn sample_parent_key() -> wa::MessageKey {
        {
            let mut proto = wa::MessageKey::default();
            proto.remote_jid = Some("5511999999999@s.whatsapp.net".to_string());
            proto.from_me = Some(true);
            proto.id = Some("PARENT_MSG_ID".to_string());
            proto
        }
    }

    #[test]
    fn test_wrap_as_album_child_basic() {
        let inner = {
            let mut proto = wa::Message::default();
            proto.image_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ImageMessage::default();
                proto.url = Some("https://mmg.whatsapp.net/test".to_string());
                proto
            });
            proto
        };

        let wrapped = wrap_as_album_child(inner, sample_parent_key());

        let future_proof = wrapped.associated_child_message.as_option().unwrap();
        let inner_msg = future_proof.message.as_option().unwrap();
        assert!(inner_msg.image_message.is_set());
        assert!(inner_msg.message_context_info.is_unset());

        let ctx = wrapped.message_context_info.as_option().unwrap();
        let assoc = ctx.message_association.as_option().unwrap();
        assert_eq!(
            assoc.association_type,
            Some(wa::message_association::AssociationType::MEDIA_ALBUM)
        );
        assert_eq!(
            assoc.parent_message_key.as_option(),
            Some(&sample_parent_key())
        );
        assert_eq!(assoc.message_index, None);
    }

    #[test]
    fn test_wrap_as_album_child_lifts_existing_context() {
        let secret = vec![1u8; 32];
        let inner = {
            let mut proto = wa::Message::default();
            proto.video_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::VideoMessage::default();
                proto.url = Some("https://mmg.whatsapp.net/vid".to_string());
                proto
            });
            proto.message_context_info = waproto::protobuf::MessageField::some({
                let mut proto = wa::MessageContextInfo::default();
                proto.message_secret = Some(secret.clone());
                proto
            });
            proto
        };

        let wrapped = wrap_as_album_child(inner, sample_parent_key());

        let ctx = wrapped.message_context_info.as_option().unwrap();
        assert_eq!(ctx.message_secret.as_deref(), Some(secret.as_slice()));
        assert!(ctx.message_association.is_set());
    }

    #[test]
    fn is_view_once_detects_legacy_wrapper() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.view_once_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::FutureProofMessage::default();
                proto.message = waproto::protobuf::MessageField::some(wa::Message::default());
                proto
            });
            proto
        };
        assert!(msg.is_view_once());

        let msg_v2 = {
            let mut proto = wa::Message::default();
            proto.view_once_message_v2 = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::FutureProofMessage::default();
                proto.message = waproto::protobuf::MessageField::some(wa::Message::default());
                proto
            });
            proto
        };
        assert!(msg_v2.is_view_once());
    }

    #[test]
    fn is_view_once_detects_wrapper_nested_in_device_sent() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.device_sent_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::DeviceSentMessage::default();
                proto.message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::Message::default();
                    proto.view_once_message_v2 = waproto::protobuf::MessageField::some({
                        let mut proto = wa::message::FutureProofMessage::default();
                        proto.message =
                            waproto::protobuf::MessageField::some(wa::Message::default());
                        proto
                    });
                    proto
                });
                proto
            });
            proto
        };
        assert!(msg.is_view_once());
    }

    #[test]
    fn is_view_once_detects_inline_image_flag() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.image_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ImageMessage::default();
                proto.view_once = Some(true);
                proto
            });
            proto
        };
        assert!(msg.is_view_once());
    }

    #[test]
    fn is_view_once_detects_inline_video_flag() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.video_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::VideoMessage::default();
                proto.view_once = Some(true);
                proto
            });
            proto
        };
        assert!(msg.is_view_once());
    }

    #[test]
    fn is_view_once_detects_inline_audio_flag() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.audio_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::AudioMessage::default();
                proto.view_once = Some(true);
                proto
            });
            proto
        };
        assert!(msg.is_view_once());
    }

    #[test]
    fn is_view_once_detects_inline_extended_text_flag() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.view_once = Some(true);
                proto
            });
            proto
        };
        assert!(msg.is_view_once());
    }

    #[test]
    fn is_view_once_detects_inline_flag_through_device_sent() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.device_sent_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::DeviceSentMessage::default();
                proto.message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::Message::default();
                    proto.image_message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::message::ImageMessage::default();
                        proto.view_once = Some(true);
                        proto
                    });
                    proto
                });
                proto
            });
            proto
        };
        assert!(msg.is_view_once());
    }

    #[test]
    fn is_view_once_false_for_plain_image() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.image_message =
                waproto::protobuf::MessageField::some(wa::message::ImageMessage::default());
            proto
        };
        assert!(!msg.is_view_once());

        let msg_explicit_false = {
            let mut proto = wa::Message::default();
            proto.image_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ImageMessage::default();
                proto.view_once = Some(false);
                proto
            });
            proto
        };
        assert!(!msg_explicit_false.is_view_once());
    }

    #[test]
    fn is_view_once_false_for_empty_message() {
        assert!(!wa::Message::default().is_view_once());
    }

    #[test]
    fn is_view_once_detects_v2_extension_wrapper() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.view_once_message_v2_extension = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::FutureProofMessage::default();
                proto.message = waproto::protobuf::MessageField::some(wa::Message::default());
                proto
            });
            proto
        };
        assert!(msg.is_view_once());
    }

    #[test]
    fn set_ephemeral_expiration_promotes_bare_conversation_to_extended_text() {
        let mut msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hello".to_string());
            proto
        };
        assert!(msg.set_ephemeral_expiration(86400));
        assert!(msg.conversation.is_none());
        let ext = msg.extended_text_message.as_option().unwrap();
        assert_eq!(ext.text.as_deref(), Some("hello"));
        assert_eq!(
            ext.context_info.as_option().and_then(|c| c.expiration),
            Some(86400)
        );
    }

    #[test]
    fn set_ephemeral_expiration_returns_false_on_empty_message() {
        let mut msg = wa::Message::default();
        assert!(!msg.set_ephemeral_expiration(60));
        assert!(msg.conversation.is_none());
        assert!(msg.extended_text_message.is_unset());
    }

    #[test]
    fn is_view_once_detects_ephemeral_device_sent_view_once() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.ephemeral_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::FutureProofMessage::default();
                proto.message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::Message::default();
                    proto.device_sent_message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::message::DeviceSentMessage::default();
                        proto.message = waproto::protobuf::MessageField::some({
                            let mut proto = wa::Message::default();
                            proto.view_once_message_v2 = waproto::protobuf::MessageField::some({
                                let mut proto = wa::message::FutureProofMessage::default();
                                proto.message =
                                    waproto::protobuf::MessageField::some(wa::Message::default());
                                proto
                            });
                            proto
                        });
                        proto
                    });
                    proto
                });
                proto
            });
            proto
        };
        assert!(msg.is_view_once());
    }

    #[test]
    fn mentions_any_bot_true_for_bot_jid_in_extended_text() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some("@MetaAI hi".into());
                proto.context_info = waproto::protobuf::MessageField::some({
                    let mut proto = wa::ContextInfo::default();
                    proto.mentioned_jid = vec![
                        "5511999998888@s.whatsapp.net".into(),
                        "867051314767696@bot".into(),
                    ];
                    proto
                });
                proto
            });
            proto
        };
        assert!(msg.mentions_any_bot());
    }

    #[test]
    fn mentions_any_bot_true_for_legacy_pn_form_bot() {
        // `Jid::is_bot()` also matches the legacy PN-form Meta bot; the old
        // `@bot`-only string split would have missed this.
        let msg = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some("@MetaAI".into());
                proto.context_info = waproto::protobuf::MessageField::some({
                    let mut proto = wa::ContextInfo::default();
                    proto.mentioned_jid = vec!["13135550002@s.whatsapp.net".into()];
                    proto
                });
                proto
            });
            proto
        };
        assert!(msg.mentions_any_bot());
    }

    #[test]
    fn mentions_any_bot_false_without_bot_jid() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some("hi friends".into());
                proto.context_info = waproto::protobuf::MessageField::some({
                    let mut proto = wa::ContextInfo::default();
                    proto.mentioned_jid = vec![
                        "5511999998888@s.whatsapp.net".into(),
                        "120363021033254949@g.us".into(),
                    ];
                    proto
                });
                proto
            });
            proto
        };
        assert!(!msg.mentions_any_bot());
    }

    #[test]
    fn mentions_any_bot_false_for_no_context_info() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("plain".into());
            proto
        };
        assert!(!msg.mentions_any_bot());
    }

    #[test]
    fn mentions_any_bot_sees_through_device_sent_wrapper() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.device_sent_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::DeviceSentMessage::default();
                proto.destination_jid = Some("867051314767696@bot".into());
                proto.message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::Message::default();
                    proto.extended_text_message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::message::ExtendedTextMessage::default();
                        proto.text = Some("@MetaAI".into());
                        proto.context_info = waproto::protobuf::MessageField::some({
                            let mut proto = wa::ContextInfo::default();
                            proto.mentioned_jid = vec!["867051314767696@bot".into()];
                            proto
                        });
                        proto
                    });
                    proto
                });
                proto
            });
            proto
        };
        assert!(
            msg.mentions_any_bot(),
            "must unwrap DeviceSentMessage before reading context_info"
        );
    }

    #[test]
    fn is_forwarded_true_and_false() {
        let fwd = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some("fwd".into());
                proto.context_info = waproto::protobuf::MessageField::some({
                    let mut proto = wa::ContextInfo::default();
                    proto.is_forwarded = Some(true);
                    proto
                });
                proto
            });
            proto
        };
        assert!(fwd.is_forwarded());

        let plain = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("plain".into());
            proto
        };
        assert!(!plain.is_forwarded());

        let not_fwd = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some("hi".into());
                proto.context_info =
                    waproto::protobuf::MessageField::some(wa::ContextInfo::default());
                proto
            });
            proto
        };
        assert!(!not_fwd.is_forwarded());
    }

    #[test]
    fn prepare_for_forward_marks_fresh_conversation() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hello".into());
            proto
        };
        let fwd = msg.prepare_for_forward();
        // A bare conversation is promoted to extended_text_message so the marker
        // can attach.
        let etm = fwd
            .extended_text_message
            .as_option()
            .expect("conversation promoted to extended_text_message");
        assert_eq!(etm.text.as_deref(), Some("hello"));
        let ctx = etm.context_info.as_option().expect("context_info present");
        assert_eq!(ctx.is_forwarded, Some(true));
        assert_eq!(ctx.forwarding_score, Some(0));
    }

    #[test]
    fn prepare_for_forward_bumps_score_when_source_already_forwarded() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some("hi".into());
                proto.context_info = waproto::protobuf::MessageField::some({
                    let mut proto = wa::ContextInfo::default();
                    proto.is_forwarded = Some(true);
                    proto.forwarding_score = Some(0);
                    proto
                });
                proto
            });
            proto
        };
        let fwd = msg.prepare_for_forward();
        let ctx = fwd
            .extended_text_message
            .as_option()
            .unwrap()
            .context_info
            .as_option()
            .unwrap();
        assert_eq!(ctx.is_forwarded, Some(true));
        // n = score(0) + already_forwarded(1) = 1.
        assert_eq!(ctx.forwarding_score, Some(1));
    }

    #[test]
    fn prepare_for_forward_jumps_to_sentinel_at_threshold() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some("hi".into());
                proto.context_info = waproto::protobuf::MessageField::some({
                    let mut proto = wa::ContextInfo::default();
                    proto.is_forwarded = Some(true); // n = 4 + 1 = 5 -> frequently-forwarded sentinel, not 5.

                    proto.forwarding_score = Some(4);
                    proto
                });
                proto
            });
            proto
        };
        let fwd = msg.prepare_for_forward();
        let ctx = fwd
            .extended_text_message
            .as_option()
            .unwrap()
            .context_info
            .as_option()
            .unwrap();
        assert_eq!(ctx.forwarding_score, Some(127));
    }

    #[test]
    fn prepare_for_forward_strips_quote_chain() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some("reply".into());
                proto.context_info = waproto::protobuf::MessageField::some({
                    let mut proto = wa::ContextInfo::default();
                    proto.stanza_id = Some("QUOTED".into());
                    proto.participant = Some("123@s.whatsapp.net".into());
                    proto.quoted_message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::Message::default();
                        proto.conversation = Some("orig".into());
                        proto
                    });
                    proto.mentioned_jid = vec!["456@s.whatsapp.net".into()];
                    proto
                });
                proto
            });
            proto
        };
        let fwd = msg.prepare_for_forward();
        let ctx = fwd
            .extended_text_message
            .as_option()
            .unwrap()
            .context_info
            .as_option()
            .unwrap();
        assert!(ctx.stanza_id.is_none());
        assert!(ctx.quoted_message.is_unset());
        assert!(ctx.participant.is_none());
        assert!(ctx.mentioned_jid.is_empty());
        assert_eq!(ctx.is_forwarded, Some(true));
    }

    #[test]
    fn prepare_for_forward_clears_bot_quote_chain() {
        // Quote sanitizing keeps the chain for bot participants, but forwarding
        // must always break it.
        let msg = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some("reply to bot".into());
                proto.context_info = waproto::protobuf::MessageField::some({
                    let mut proto = wa::ContextInfo::default();
                    proto.stanza_id = Some("Q".into());
                    proto.participant = Some("mybot@bot".into());
                    proto.quoted_message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::Message::default();
                        proto.conversation = Some("bot msg".into());
                        proto
                    });
                    proto
                });
                proto
            });
            proto
        };
        let fwd = msg.prepare_for_forward();
        let ctx = fwd
            .extended_text_message
            .as_option()
            .unwrap()
            .context_info
            .as_option()
            .unwrap();
        assert!(ctx.quoted_message.is_unset());
        assert!(ctx.participant.is_none());
        assert!(ctx.stanza_id.is_none());
    }

    #[test]
    fn get_base_message_unwraps_view_once_v2_extension() {
        let inner = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("inner".into());
            proto
        };
        let wrapped = {
            let mut proto = wa::Message::default();
            proto.view_once_message_v2_extension = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::FutureProofMessage::default();
                proto.message = waproto::protobuf::MessageField::some(inner);
                proto
            });
            proto
        };
        assert_eq!(
            wrapped.get_base_message().conversation.as_deref(),
            Some("inner")
        );
    }

    #[test]
    fn build_keep_in_chat_message_keep_for_all() {
        let key = {
            let mut proto = wa::MessageKey::default();
            proto.id = Some("MID".into());
            proto.from_me = Some(false);
            proto
        };
        let msg = build_keep_in_chat_message(key, true, 12345);
        let k = msg
            .keep_in_chat_message
            .as_option()
            .expect("keep_in_chat_message set");
        assert_eq!(k.keep_type, Some(wa::KeepType::KeepForAll));
        assert_eq!(k.timestamp_ms, Some(12345));
        assert_eq!(
            k.key.as_option().and_then(|key| key.id.as_deref()),
            Some("MID")
        );
    }

    #[test]
    fn prepare_for_forward_marks_ptv_message() {
        // ptv (video note) is a send-supported context-info carrier; forwarding
        // it must still attach the forwarded marker.
        let msg = {
            let mut proto = wa::Message::default();
            proto.ptv_message =
                waproto::protobuf::MessageField::some(wa::message::VideoMessage::default());
            proto
        };
        let fwd = msg.prepare_for_forward();
        let ctx = fwd
            .ptv_message
            .as_option()
            .expect("ptv preserved")
            .context_info
            .as_option()
            .expect("context_info attached");
        assert_eq!(ctx.is_forwarded, Some(true));
        assert_eq!(ctx.forwarding_score, Some(0));
    }

    #[test]
    fn build_keep_in_chat_message_undo() {
        let msg = build_keep_in_chat_message(wa::MessageKey::default(), false, 1);
        assert_eq!(
            msg.keep_in_chat_message.unwrap().keep_type,
            Some(wa::KeepType::UndoKeepForAll)
        );
    }

    fn group_target_key() -> wa::MessageKey {
        {
            let mut proto = wa::MessageKey::default();
            proto.remote_jid = Some("120363012345@g.us".to_string());
            proto.from_me = Some(false);
            proto.id = Some("ABCD1234".to_string());
            proto.participant = Some("15551230000@s.whatsapp.net".to_string());
            proto
        }
    }

    #[test]
    fn build_reaction_populates_key_text_and_timestamp() {
        let key = group_target_key();
        let ts = 1_700_000_000_000;
        let msg = build_reaction_message(key.clone(), "👍", ts);

        let react = msg
            .reaction_message
            .as_option()
            .expect("reaction_message must be set");
        assert_eq!(react.key.as_option(), Some(&key));
        assert_eq!(react.text.as_deref(), Some("👍"));
        assert_eq!(react.sender_timestamp_ms, Some(ts));
        // Only the reaction field is populated.
        assert!(msg.conversation.is_none());
        assert!(react.grouping_key.is_none());
    }

    #[test]
    fn build_reaction_preserves_participant_for_group_target() {
        let key = group_target_key();
        let msg = build_reaction_message(key, "❤️", 1);
        let participant = msg
            .reaction_message
            .into_option()
            .and_then(|r| r.key.into_option())
            .and_then(|k| k.participant);
        assert_eq!(participant.as_deref(), Some("15551230000@s.whatsapp.net"));
    }

    #[test]
    fn build_reaction_empty_emoji_is_unreact_form() {
        // Empty text stays a reaction with present-but-empty text (not None),
        // which the edit-attr classifier maps to a sender-revoke.
        let msg = build_reaction_message(group_target_key(), "", 1);
        let text = msg
            .reaction_message
            .as_option()
            .and_then(|r| r.text.as_deref());
        assert_eq!(text, Some(""));
    }

    #[test]
    fn build_reaction_edit_attr_classification() {
        use crate::types::message::EditAttribute;

        // A non-empty reaction is a regular send, not an edit/revoke.
        let react = build_reaction_message(group_target_key(), "🔥", 1);
        assert_eq!(EditAttribute::infer_from_message(&react), None);

        // An empty reaction is the sender-revoke of a previous reaction.
        let unreact = build_reaction_message(group_target_key(), "", 1);
        assert_eq!(
            EditAttribute::infer_from_message(&unreact),
            Some(EditAttribute::SenderRevoke)
        );
    }
}
