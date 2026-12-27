use base64::Engine as _;
use compact_str::CompactString;
use sha2::{Digest, Sha256};
use waproto::protobuf::MessageView;
// Encode/decode of proto trees is routed through `waproto::codec` so the tree is
// instantiated once in waproto; tests still call the trait methods directly.
#[cfg(test)]
use waproto::protobuf::Message as _;
use waproto::whatsapp as wa;

pub struct MessageUtils;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PaddingError {
    #[error("plaintext is empty, cannot unpad")]
    Empty,
    #[error("invalid padding length: {0}")]
    InvalidLength(usize),
    #[error("invalid padding bytes")]
    InvalidBytes,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PlaintextDecodeError {
    #[error("{0}")]
    Padding(#[from] PaddingError),
    #[error("{0}")]
    Wire(#[from] waproto::protobuf::DecodeError),
    #[error("Failed to decode decrypted plaintext: {0}")]
    Decode(#[source] waproto::protobuf::DecodeError),
    #[error("inline history-sync payload had no decoded notification")]
    MissingHistoryNotification,
}

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum ParticipantHashError {
    #[error("participant list is too large to hash: {0} bytes of rendered JIDs")]
    InputTooLarge(usize),
    #[error("failed to encode phash: {0:?}")]
    Encoding(base64::EncodeSliceError),
    #[error("phash is not valid utf-8: {0:?}")]
    Utf8(#[source] std::str::Utf8Error),
}

debug_as_display!(ParticipantHashError);

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum MessageInfoError {
    #[error("{0}")]
    Attribute(#[from] wacore_binary::BinaryError),
    #[error("message stanza has an empty required 'id' attribute")]
    EmptyId,
}

/// Names a JID-valued protobuf string field without requiring it to exist as a
/// `String`: the DSM destination, and the group id on the sender-key
/// distribution wrapper.
///
/// Such a field needs the JID's length before its bytes, so the caller used to
/// render one into a `String` just to measure it and copy it. A `Jid` can do
/// both without the intermediate: this is what lets `&Jid` and `&str` share the
/// same body instead of the format existing in two shapes.
///
/// Implemented for `str`, the standard string wrappers, and `Jid`, and carried
/// through references of any depth. A type outside that set (a string newtype,
/// say) has two ways in: pass `&*wrapper` to go through the `str`
/// implementation, or implement this trait for it, which is why the trait is
/// public. What is deliberately *not* offered is a blanket implementation over
/// `Deref<Target = str>`: it collides with `Jid` and with the reference
/// implementations at once, since `&str` derefs to `str` as well.
pub trait DsmDestination {
    /// Exactly the number of bytes [`Self::write_into`] appends.
    ///
    /// The DSM field writes this as a length prefix before the bytes, so an
    /// implementation that disagrees with itself puts a prefix on the wire that
    /// points past its own payload, and the peer reads the next protobuf field
    /// from the wrong offset.
    fn encoded_len(&self) -> usize;

    /// Appends the destination's wire form, whose length must equal
    /// [`Self::encoded_len`].
    fn write_into(&self, out: &mut Vec<u8>);
}

/// A generic parameter does not deref-coerce the way the old `&str` argument
/// did, so every shape a caller could previously pass has to be reachable by
/// an implementation instead.
///
/// The trait is therefore implemented on the *owned* types, and the two blanket
/// implementations below carry it through references. That covers a reference
/// of any depth and mutability (`&String`, `&mut String`, `&&str`) without
/// naming each one, which a finite list cannot do.
///
/// Recorded so it is not attempted again: a blanket
/// `impl<T: Deref<Target = str>>` over the *reference* types instead would
/// collide with the `Jid` implementation, because coherence cannot rule out
/// `Jid` gaining that `Deref`.
macro_rules! dsm_destination_via_str {
    ($($ty:ty),+ $(,)?) => {$(
        impl DsmDestination for $ty {
            #[inline]
            fn encoded_len(&self) -> usize {
                str::len(self)
            }

            #[inline]
            fn write_into(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(str::as_bytes(self));
            }
        }
    )+};
}

dsm_destination_via_str!(
    str,
    String,
    Box<str>,
    std::rc::Rc<str>,
    std::sync::Arc<str>,
    std::borrow::Cow<'_, str>,
);

impl<T: DsmDestination + ?Sized> DsmDestination for &T {
    #[inline]
    fn encoded_len(&self) -> usize {
        (**self).encoded_len()
    }

    #[inline]
    fn write_into(&self, out: &mut Vec<u8>) {
        (**self).write_into(out);
    }
}

impl<T: DsmDestination + ?Sized> DsmDestination for &mut T {
    #[inline]
    fn encoded_len(&self) -> usize {
        (**self).encoded_len()
    }

    #[inline]
    fn write_into(&self, out: &mut Vec<u8>) {
        (**self).write_into(out);
    }
}

impl DsmDestination for wacore_binary::jid::Jid {
    #[inline]
    fn encoded_len(&self) -> usize {
        let mut counter = DisplayLen(0);
        // Infallible: the counter never errors, so the render always completes.
        let _ = self.write_display_to(&mut counter);
        counter.0
    }

    #[inline]
    fn write_into(&self, out: &mut Vec<u8>) {
        let _ = self.write_display_to(&mut Utf8Sink(out));
    }
}

/// Counts what a render would write, so the length is known before the bytes.
struct DisplayLen(usize);

impl core::fmt::Write for DisplayLen {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.0 += s.len();
        Ok(())
    }
}

/// Appends a render straight into the wire buffer.
struct Utf8Sink<'a>(&'a mut Vec<u8>);

impl core::fmt::Write for Utf8Sink<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

impl MessageUtils {
    fn random_pad_len() -> u8 {
        use rand::RngExt;
        // The thread-local generator directly: seeding a fresh StdRng per
        // plaintext ran a full ChaCha key schedule to produce one byte.
        let mut rng = rand::rng();
        // Uniform 1..=16, matching WA Web / whatsmeow (rand%16 + 1). The prior
        // `& 0x0F` with a 0->15 remap skewed toward 15 and never produced 16.
        (rng.random::<u8>() & 0x0F) + 1
    }

    pub fn pad_message_v2(mut plaintext: Vec<u8>) -> Vec<u8> {
        let pad = Self::random_pad_len();
        plaintext.resize(plaintext.len() + pad as usize, pad);
        plaintext
    }

    /// Encode + pad in a single pre-sized allocation.
    ///
    /// Runs ONE `compute_size` pass over the message tree and reuses its
    /// `SizeCache` for the write. The previous `encoded_len()` + `encode()`
    /// ran `compute_size` twice (once to size the buffer, once inside `encode`)
    /// over the whole tree on this per-recipient send hot path.
    pub fn encode_and_pad(msg: &wa::Message) -> Vec<u8> {
        let pad = Self::random_pad_len();
        let mut cache = waproto::protobuf::SizeCache::new();
        let size = waproto::codec::message_compute_size(msg, &mut cache);
        let mut buf = Vec::with_capacity(size + pad as usize);
        waproto::codec::message_write_to(msg, &mut cache, &mut buf);
        buf.resize(buf.len() + pad as usize, pad);
        buf
    }

    /// Encode + pad the sender-key distribution wrapper a group send fans out to
    /// every recipient device: `Message { sender_key_distribution_message {
    /// group_id, axolotl_sender_key_distribution_message } }`.
    ///
    /// Two scalar fields around an already-serialized SKDM, so building a
    /// `wa::Message` for it walked the whole `Message` schema twice (size then
    /// write) to place three tags, and rendering the group JID into a `String`
    /// allocated a name the wire form copies and drops immediately. Both nested
    /// lengths are known before a byte is written, so the wrapper is framed
    /// directly into one exactly-sized allocation. Byte-identical to
    /// `encode_and_pad` over that message for any given pad, which
    /// `skdm_wrapper_framing_matches_message_encode` locks.
    pub fn encode_and_pad_skdm_wrapper(
        group_id: impl DsmDestination,
        axolotl_skdm: &[u8],
    ) -> Vec<u8> {
        let pad = Self::random_pad_len();
        let group_len = group_id.encoded_len();
        let inner_len = len_delimited_len(TAG_SKDM_GROUP_ID, group_len)
            + len_delimited_len(TAG_SKDM_AXOLOTL, axolotl_skdm.len());
        let mut buf = Vec::with_capacity(
            len_delimited_len(TAG_SENDER_KEY_DISTRIBUTION_MESSAGE, inner_len) + pad as usize,
        );
        push_wire_tag(
            TAG_SENDER_KEY_DISTRIBUTION_MESSAGE,
            waproto::protobuf::encoding::WireType::LengthDelimited,
            &mut buf,
        );
        push_varint(inner_len as u64, &mut buf);
        push_wire_tag(
            TAG_SKDM_GROUP_ID,
            waproto::protobuf::encoding::WireType::LengthDelimited,
            &mut buf,
        );
        push_varint(group_len as u64, &mut buf);
        group_id.write_into(&mut buf);
        push_len_delimited(TAG_SKDM_AXOLOTL, axolotl_skdm, &mut buf);
        buf.resize(buf.len() + pad as usize, pad);
        buf
    }

    /// Encode + pad with an extra `message_context_info` spliced on, in a single
    /// pre-sized allocation. `extra_context` carries the reporting-token fields
    /// (message_secret + reporting_token_version) the send path used to inject by
    /// deep-cloning the whole message via `prepare_message_with_context`.
    ///
    /// The extra context is appended as a second `message_context_info` field after the
    /// message's own fields. When the message already carries one, the wire decoder
    /// merges the two occurrences (later set fields win), reproducing
    /// `prepare_message_with_context` (existing fields preserved, message_secret +
    /// reporting_token_version overwritten) without the clone. `extra_context = None`
    /// is exactly `encode_and_pad`. Locked by `group_encode_with_context_*` tests.
    pub fn encode_and_pad_with_context(
        msg: &wa::Message,
        extra_context: Option<&wa::MessageContextInfo>,
    ) -> Vec<u8> {
        let pad = Self::random_pad_len();
        // Size the extra mci once; the same cache feeds the write below.
        let mut c_cache = waproto::protobuf::SizeCache::new();
        let extra_inner = extra_context
            .map(|c| waproto::codec::message_context_info_compute_size(c, &mut c_cache));
        let extra_len = extra_inner.map_or(0, |sz| len_delimited_len(TAG_MESSAGE_CONTEXT_INFO, sz));
        let mut msg_cache = waproto::protobuf::SizeCache::new();
        let msg_size = waproto::codec::message_compute_size(msg, &mut msg_cache);
        let mut buf = Vec::with_capacity(msg_size + extra_len + pad as usize);
        waproto::codec::message_write_to(msg, &mut msg_cache, &mut buf);
        if let (Some(c), Some(sz)) = (extra_context, extra_inner) {
            push_message_field_sized(TAG_MESSAGE_CONTEXT_INFO, c, sz, &mut c_cache, &mut buf);
        }
        buf.resize(buf.len() + pad as usize, pad);
        buf
    }

    /// Same wire output as [`encode_and_pad_with_context`](Self::encode_and_pad_with_context)
    /// but the message is already encoded into `content`. The DM send path shares one
    /// encode between the reporting token (field extraction) and the wire plaintext, so
    /// the shared bytes are spliced + padded here instead of re-encoding the message.
    /// `content` must be the message's encoding with no reporting context spliced on (the
    /// caller only takes this path when the message has no top-level message_context_info).
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.send.dm_plaintext", level = "debug", skip_all)
    )]
    pub fn pad_with_context_from_encoded(
        content: &[u8],
        extra_context: Option<&wa::MessageContextInfo>,
    ) -> Vec<u8> {
        let pad = Self::random_pad_len();
        let mut c_cache = waproto::protobuf::SizeCache::new();
        let extra_inner = extra_context
            .map(|c| waproto::codec::message_context_info_compute_size(c, &mut c_cache));
        let extra_len = extra_inner.map_or(0, |sz| len_delimited_len(TAG_MESSAGE_CONTEXT_INFO, sz));
        let mut buf = Vec::with_capacity(content.len() + extra_len + pad as usize);
        buf.extend_from_slice(content);
        if let (Some(c), Some(sz)) = (extra_context, extra_inner) {
            push_message_field_sized(TAG_MESSAGE_CONTEXT_INFO, c, sz, &mut c_cache, &mut buf);
        }
        buf.resize(buf.len() + pad as usize, pad);
        buf
    }

    #[inline]
    fn compute_mci_field_len(extra_context: Option<&wa::MessageContextInfo>) -> usize {
        extra_context.map_or(0, |m| {
            let mut c = waproto::protobuf::SizeCache::new();
            len_delimited_len(
                TAG_MESSAGE_CONTEXT_INFO,
                waproto::codec::message_context_info_compute_size(m, &mut c),
            )
        })
    }

    /// Build both DM plaintexts (recipient and own-device DeviceSentMessage) from a
    /// single encode of the shared message content, splicing in the reporting-token
    /// `extra_context` (message_secret + reporting_token_version) without cloning the
    /// message.
    ///
    /// The recipient plaintext and the DSM inner carry the same message, so the previous
    /// path encoded it twice (once for the recipient, once inside `wrap_device_sent` +
    /// `encode_and_pad`) and boxed a whole `Message` per send, on top of the deep clone
    /// `prepare_message_with_context` made to attach the reporting secret. Here the
    /// content is encoded once from `&message` and spliced into both: the recipient
    /// appends `extra_context` out of tag order (protobuf decoders accept any field
    /// order), and the DSM frames the content as `device_sent_message.message` with the
    /// `extra_context` hoisted onto the outer message. Equivalent, after decode, to
    /// `prepare_message_with_context(message, secret)` then `encode_and_pad(..)` /
    /// `encode_and_pad(wrap_device_sent(..))` (locked by the `splice_*` differential
    /// tests).
    ///
    /// The hot send path has no top-level `message_context_info` on `message`, so the
    /// common branch below borrows it and never clones. The rare case (the message
    /// already carries one, e.g. a forwarded message or a poll with a caller-set secret)
    /// hoisting onto the DSM wrapper needs an owned message, so it clones once and folds
    /// `extra_context` in before splicing.
    pub fn encode_dm_plaintexts(
        message: &wa::Message,
        extra_context: Option<&wa::MessageContextInfo>,
        destination_jid: impl DsmDestination,
    ) -> DmPlaintexts {
        if message.message_context_info.is_set() {
            let mut owned = message.clone();
            if let Some(extra) = extra_context {
                // Fold the reporting context into the existing mci via the same merge the
                // wire decoder performs (later set fields win), matching
                // prepare_message_with_context without enumerating its fields here.
                let ctx = owned
                    .message_context_info
                    .as_option_mut()
                    .expect("mci is set");
                waproto::codec::message_context_info_merge(
                    ctx,
                    &waproto::codec::message_context_info_to_vec(extra),
                )
                .expect("merge MessageContextInfo");
            }
            return Self::encode_dm_plaintexts_owned(owned, destination_jid);
        }

        // Common path: `message` has no top-level message_context_info, so its encoding
        // is the shared content and `extra_context` is the only mci to splice on.
        // Padding is uniform 1..=16, so reserving 16 lets both buffers hold their
        // worst-case pad without reallocating.
        const MAX_PAD: usize = 16;

        let mci_field_len = Self::compute_mci_field_len(extra_context);
        let mut msg_cache = waproto::protobuf::SizeCache::new();
        let content_len = waproto::codec::message_compute_size(message, &mut msg_cache);

        // recipient = content (encoded once) + the extra message_context_info field.
        // Pre-size for content + the appended mci field + padding so it never
        // reallocates; the content bytes are then spliced into the own-device buffer.
        let mut recipient = Vec::with_capacity(content_len + mci_field_len + MAX_PAD);
        waproto::codec::message_write_to(message, &mut msg_cache, &mut recipient);

        let own_devices = Self::encode_own_device_plaintext_with_mci_len(
            &recipient[..content_len],
            extra_context,
            mci_field_len,
            destination_jid,
        );

        // Finish the recipient now that its content has been spliced into own_devices.
        if let Some(extra) = extra_context {
            push_message_field(TAG_MESSAGE_CONTEXT_INFO, extra, &mut recipient);
        }

        DmPlaintexts {
            recipient: crate::types::byte_roles::RecipientPlaintext::from_vec(
                Self::pad_message_v2(recipient),
            ),
            own_devices: crate::types::byte_roles::OwnDevicesPlaintext::from_vec(own_devices),
        }
    }

    /// Same wire output as [`encode_dm_plaintexts`](Self::encode_dm_plaintexts)'s common
    /// (no top-level message_context_info) path, but the shared content is already encoded
    /// into `content`. The DM send path reuses the single message encode it also feeds to
    /// the reporting token, so the message is no longer encoded twice per send. `content`
    /// must be the message's encoding with no reporting context spliced on.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.send.dm_plaintexts", level = "debug", skip_all)
    )]
    pub fn dm_plaintexts_from_encoded(
        content: &[u8],
        extra_context: Option<&wa::MessageContextInfo>,
        destination_jid: impl DsmDestination,
    ) -> DmPlaintexts {
        const MAX_PAD: usize = 16;

        let mci_field_len = Self::compute_mci_field_len(extra_context);
        let content_len = content.len();

        let mut recipient = Vec::with_capacity(content_len + mci_field_len + MAX_PAD);
        recipient.extend_from_slice(content);
        if let Some(extra) = extra_context {
            push_message_field(TAG_MESSAGE_CONTEXT_INFO, extra, &mut recipient);
        }

        DmPlaintexts {
            recipient: crate::types::byte_roles::RecipientPlaintext::from_vec(
                Self::pad_message_v2(recipient),
            ),
            own_devices: crate::types::byte_roles::OwnDevicesPlaintext::from_vec(
                Self::encode_own_device_plaintext_with_mci_len(
                    content,
                    extra_context,
                    mci_field_len,
                    destination_jid,
                ),
            ),
        }
    }

    /// Owned-message DM splice for the rare case where `message` already carries a
    /// top-level `message_context_info` that must be hoisted onto the DSM wrapper
    /// (`wrap_device_sent` semantics). Hoisting requires ownership; the common path in
    /// [`encode_dm_plaintexts`] borrows instead and never reaches this.
    fn encode_dm_plaintexts_owned(
        mut message: wa::Message,
        destination_jid: impl DsmDestination,
    ) -> DmPlaintexts {
        const MAX_PAD: usize = 16;

        // Hoist message_context_info onto the wrapper (as wrap_device_sent does) so the
        // remaining content is identical for both plaintexts and encoded once. Keep the
        // mci struct (not a temp Vec): it is small and encoded straight into each buffer.
        let mci = message.message_context_info.take();
        let mci_field_len = Self::compute_mci_field_len(mci.as_ref());
        let mut msg_cache = waproto::protobuf::SizeCache::new();
        let content_len = waproto::codec::message_compute_size(&message, &mut msg_cache);

        let mut recipient = Vec::with_capacity(content_len + mci_field_len + MAX_PAD);
        waproto::codec::message_write_to(&message, &mut msg_cache, &mut recipient);

        let own_devices = Self::encode_own_device_plaintext_with_mci_len(
            &recipient[..content_len],
            mci.as_ref(),
            mci_field_len,
            destination_jid,
        );

        if let Some(mci) = &mci {
            push_message_field(TAG_MESSAGE_CONTEXT_INFO, mci, &mut recipient);
        }

        DmPlaintexts {
            recipient: crate::types::byte_roles::RecipientPlaintext::from_vec(
                Self::pad_message_v2(recipient),
            ),
            own_devices: crate::types::byte_roles::OwnDevicesPlaintext::from_vec(own_devices),
        }
    }

    fn split_mci_and_encode(
        message: &wa::Message,
        extra_context: Option<&wa::MessageContextInfo>,
    ) -> (Vec<u8>, Option<wa::MessageContextInfo>) {
        let mut owned = message.clone();
        let mut mci = owned.message_context_info.take();
        if let Some(extra) = extra_context {
            match &mut mci {
                Some(ctx) => {
                    waproto::codec::message_context_info_merge(
                        ctx,
                        &waproto::codec::message_context_info_to_vec(extra),
                    )
                    .expect("merge MessageContextInfo");
                }
                None => mci = Some(extra.clone()),
            }
        }
        let content = waproto::codec::message_to_vec(&owned);
        (content, mci)
    }

    /// Encode + pad ONLY the own-device `DeviceSentMessage` plaintext, without
    /// allocating or encoding a separate recipient plaintext.
    pub fn encode_own_device_plaintext(
        message: &wa::Message,
        extra_context: Option<&wa::MessageContextInfo>,
        destination_jid: impl DsmDestination,
    ) -> Vec<u8> {
        if message.message_context_info.is_set() {
            let (content, mci) = Self::split_mci_and_encode(message, extra_context);
            return Self::own_device_plaintext_from_encoded(
                &content,
                mci.as_ref(),
                destination_jid,
            );
        }
        let content = waproto::codec::message_to_vec(message);
        Self::own_device_plaintext_from_encoded(&content, extra_context, destination_jid)
    }

    /// Encode + pad ONLY the own-device `DeviceSentMessage` plaintext from
    /// pre-encoded inner `content` bytes (without building a recipient buffer).
    pub fn own_device_plaintext_from_encoded(
        content: &[u8],
        extra_context: Option<&wa::MessageContextInfo>,
        destination_jid: impl DsmDestination,
    ) -> Vec<u8> {
        let mci_field_len = Self::compute_mci_field_len(extra_context);
        Self::encode_own_device_plaintext_with_mci_len(
            content,
            extra_context,
            mci_field_len,
            destination_jid,
        )
    }

    /// Encode unpadded `DeviceSentMessage` wire bytes for an own-device DM
    /// delivery, hoisting any top-level `message_context_info` onto the outer
    /// message (matching [`wrap_device_sent`] and WA Web).
    ///
    /// Expects an unwrapped inner `message` (not already wrapped in
    /// `device_sent_message`; callers must check
    /// `message.device_sent_message.is_unset()` first). Reuses `pre_encoded`
    /// inner bytes only when `message_context_info` is unset; when
    /// `message_context_info` is set, `pre_encoded` is ignored so `message` can
    /// be re-encoded without `message_context_info`.
    pub fn encode_own_device_wire_bytes(
        message: &wa::Message,
        pre_encoded: Option<&[u8]>,
        destination_jid: impl DsmDestination,
    ) -> Vec<u8> {
        if message.message_context_info.is_set() {
            let (content, mci) = Self::split_mci_and_encode(message, None);
            let mci_field_len = Self::compute_mci_field_len(mci.as_ref());
            return Self::encode_own_device_unpadded_with_mci_len(
                &content,
                mci.as_ref(),
                mci_field_len,
                destination_jid,
                0,
            );
        }
        match pre_encoded {
            Some(content) => {
                Self::encode_own_device_unpadded_with_mci_len(content, None, 0, destination_jid, 0)
            }
            None => {
                let content = waproto::codec::message_to_vec(message);
                Self::encode_own_device_unpadded_with_mci_len(&content, None, 0, destination_jid, 0)
            }
        }
    }

    /// Shared DSM sizing + encoder reused by every DM plaintext path so
    /// `extra_context` size is computed at most once per send.
    fn encode_own_device_plaintext_with_mci_len(
        content: &[u8],
        extra_context: Option<&wa::MessageContextInfo>,
        mci_field_len: usize,
        destination_jid: impl DsmDestination,
    ) -> Vec<u8> {
        const MAX_PAD: usize = 16;

        let own_devices = Self::encode_own_device_unpadded_with_mci_len(
            content,
            extra_context,
            mci_field_len,
            destination_jid,
            MAX_PAD,
        );
        Self::pad_message_v2(own_devices)
    }

    fn encode_own_device_unpadded_with_mci_len(
        content: &[u8],
        extra_context: Option<&wa::MessageContextInfo>,
        mci_field_len: usize,
        destination_jid: impl DsmDestination,
        pad_headroom: usize,
    ) -> Vec<u8> {
        let content_len = content.len();
        let dest_len = destination_jid.encoded_len();
        let dsm_len = len_delimited_len(TAG_DSM_DESTINATION_JID, dest_len)
            + len_delimited_len(TAG_DSM_MESSAGE, content_len);
        let own_cap =
            len_delimited_len(TAG_DEVICE_SENT_MESSAGE, dsm_len) + mci_field_len + pad_headroom;
        let mut own_devices = Vec::with_capacity(own_cap);
        push_wire_tag(
            TAG_DEVICE_SENT_MESSAGE,
            waproto::protobuf::encoding::WireType::LengthDelimited,
            &mut own_devices,
        );
        push_varint(dsm_len as u64, &mut own_devices);
        push_wire_tag(
            TAG_DSM_DESTINATION_JID,
            waproto::protobuf::encoding::WireType::LengthDelimited,
            &mut own_devices,
        );
        push_varint(dest_len as u64, &mut own_devices);
        destination_jid.write_into(&mut own_devices);
        push_len_delimited(TAG_DSM_MESSAGE, content, &mut own_devices);
        if let Some(extra) = extra_context {
            push_message_field(TAG_MESSAGE_CONTEXT_INFO, extra, &mut own_devices);
        }
        own_devices
    }

    /// The participant hash: `2:` plus the eight base64 characters of six hash
    /// bytes, so ten bytes in total, which is why it is a `CompactString` and
    /// not a `String` -- that width lives inline, and every holder of a phash
    /// (the group and DM memos, the stanza attribute, the group query) carries
    /// it as one, so the value never needs the heap on its way to the wire.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.send.participant_hash", level = "debug", skip_all)
    )]
    pub fn participant_list_hash<'a>(
        devices: impl IntoIterator<Item = &'a wacore_binary::Jid>,
    ) -> Result<CompactString, ParticipantHashError> {
        // Format every device into one shared arena and sort range views over
        // it instead of a heap String per device (this runs over the full
        // device set of a send). Sorting the slices is the same lexicographic
        // order as sorting the individual ad_strings, so the hashed
        // concatenation is byte-identical.
        //
        // The ranges are `u32` pairs, so the sort moves half the bytes per
        // element that `usize` pairs would. They stay a plain `Vec`: an inline
        // `SmallVec` would spare the small shape its one allocation, but this
        // hash is memoised per resolved device set rather than run per message,
        // and instantiating `SmallVec` for a new element type stamps its whole
        // used surface into the binary -- measured at ~11 KiB of `.text` for no
        // measurable time, on a crate that also builds for ESP32.
        let devices = devices.into_iter();
        let hint = devices.size_hint().0;
        let mut ranges: Vec<(u32, u32)> = Vec::with_capacity(hint);
        let mut arena = String::with_capacity(hint * 36);
        for jid in devices {
            let start = arena.len();
            jid.push_phash_form_to(&mut arena);
            ranges.push((start as u32, arena.len() as u32));
        }
        Self::hash_participant_ranges(&arena, &mut ranges)
    }

    // Keep the sort and hash shared across the public iterator API's
    // monomorphizations; only rendering the input depends on the iterator.
    #[inline(never)]
    fn hash_participant_ranges(
        arena: &str,
        ranges: &mut [(u32, u32)],
    ) -> Result<CompactString, ParticipantHashError> {
        // The rendered offsets only ever grow, so one check on the finished arena
        // covers every one of them: if the whole arena addresses in a `u32`,
        // then so did each `start` and `end` recorded from it. A device set
        // that large cannot come from a group -- it would need ~100M JIDs --
        // but this is a public entry point, and a silently truncated offset
        // would hash the wrong bytes or invert a range, so it is refused
        // rather than trusted. Checking here instead of per JID keeps it to a
        // single comparison, and the ranges are not read before this point.
        if u32::try_from(arena.len()).is_err() {
            return Err(ParticipantHashError::InputTooLarge(arena.len()));
        }
        // Compare and hash over the bytes, not the `String`: indexing a `str`
        // re-checks a UTF-8 boundary at both ends of every probe, and the sort
        // makes O(n log n) of them. The ranges are boundaries the arena was
        // written at, so the slices are the same either way.
        let arena = arena.as_bytes();
        ranges.sort_unstable_by(|a, b| {
            arena[a.0 as usize..a.1 as usize].cmp(&arena[b.0 as usize..b.1 as usize])
        });

        // `sha2::Sha256` directly rather than `CryptographicHash`: the algorithm
        // is fixed by the phash format, so going through the by-name constructor
        // only bought a string match and a per-`update` enum dispatch, plus two
        // fallible steps that could not fail once the name was a literal.
        let mut h = Sha256::new();
        if let Some((&(mut start, mut end), rest)) = ranges.split_first() {
            // Adjacent ranges already form one slice in the sorted byte stream.
            for &(next_start, next_end) in rest {
                if next_start != end {
                    h.update(&arena[start as usize..end as usize]);
                    start = next_start;
                }
                end = next_end;
            }
            h.update(&arena[start as usize..end as usize]);
        }

        let full_hash = h.finalize();

        // Standard base64 ('+'/'/'), matching whatsmeow (`base64.RawStdEncoding`)
        // and WA Web (`WABase64.encodeB64`). URL-safe ('-'/'_') diverges from the
        // server on ~22% of phashes (any output hitting base64 index 62/63).
        //
        // Six input bytes are exactly eight base64 characters, so the whole
        // `2:XXXXXXXX` result is ten bytes and lives inline in the returned
        // `CompactString`. Every caller memoises it as one, so a `String` here
        // would be a heap allocation made only to be copied into one.
        let mut out = [0u8; 10];
        out[..2].copy_from_slice(b"2:");
        let encoded = base64::prelude::BASE64_STANDARD_NO_PAD
            .encode_slice(&full_hash[..6], &mut out[2..])
            .map_err(ParticipantHashError::Encoding)?;
        let out = std::str::from_utf8(&out[..2 + encoded]).map_err(ParticipantHashError::Utf8)?;
        Ok(CompactString::from(out))
    }

    /// Validate a broadcast-contact-list hash from an incoming `deviceSentMessage`
    /// against the message's `<participants>` set. Mirrors WA Web `validateBclHash`:
    /// the sender (our own other device) hashes the broadcast recipients with
    /// phashV2; here we recompute via [`participant_list_hash`](Self::participant_list_hash)
    /// and return `true` only when the computed hash equals `expected` (including
    /// for an empty participant list, which hashes to its own deterministic value
    /// — not a trivial pass).
    pub fn validate_bcl_hash(participants: &[wacore_binary::Jid], expected: &str) -> bool {
        Self::participant_list_hash(participants).is_ok_and(|computed| computed == expected)
    }

    pub fn unpadded_message_len(plaintext: &[u8], version: u8) -> Result<usize, PaddingError> {
        if version == 3 {
            return Ok(plaintext.len());
        }
        if plaintext.is_empty() {
            return Err(PaddingError::Empty);
        }
        let pad_len = plaintext[plaintext.len() - 1] as usize;
        if pad_len == 0 || pad_len > plaintext.len() {
            return Err(PaddingError::InvalidLength(pad_len));
        }
        let (data, padding) = plaintext.split_at(plaintext.len() - pad_len);
        for &byte in padding {
            if byte != pad_len as u8 {
                return Err(PaddingError::InvalidBytes);
            }
        }
        Ok(data.len())
    }

    pub fn unpad_message_ref(plaintext: &[u8], version: u8) -> Result<&[u8], PaddingError> {
        let unpadded_len = Self::unpadded_message_len(plaintext, version)?;
        Ok(&plaintext[..unpadded_len])
    }
}

/// Decode padded ciphertext into a `wa::Message`.
///
/// Unpads the plaintext (using the given padding version) and decodes the
/// protobuf bytes into a WhatsApp Message. This is the pure,
/// runtime-independent portion of `handle_decrypted_plaintext`.
pub fn decode_plaintext(
    padded_plaintext: &[u8],
    padding_version: u8,
) -> Result<wa::Message, PlaintextDecodeError> {
    let plaintext_slice = MessageUtils::unpad_message_ref(padded_plaintext, padding_version)?;
    // Route through the pinned codec entry point so the Message decode tree
    // (BotMetadata/ProtocolMessage/ContextInfo merge_field, etc.) is
    // instantiated once in waproto instead of copied into every calling crate.
    waproto::codec::message_decode(plaintext_slice).map_err(PlaintextDecodeError::Decode)
}

/// History-sync metadata detached from a decoded plaintext while the large
/// inline blob keeps sharing the decrypt buffer. The generated owned protobuf
/// type remains the single source for protocol fields; only its byte payload is
/// represented separately so async processing does not need a megabyte copy.
#[derive(Debug)]
pub struct DetachedHistorySyncNotification {
    pub notification: wa::message::HistorySyncNotification,
    pub inline_payload: Option<bytes::Bytes>,
}

impl From<wa::message::HistorySyncNotification> for DetachedHistorySyncNotification {
    fn from(mut notification: wa::message::HistorySyncNotification) -> Self {
        let inline_payload = notification
            .initial_hist_bootstrap_inline_payload
            .take()
            .map(bytes::Bytes::from);
        Self {
            notification,
            inline_payload,
        }
    }
}

/// Unpad a decrypted payload and decode it, detaching any inline history-sync
/// payload.
///
/// The two halves are also available on their own — [`unpad_plaintext`] and
/// [`decode_unpadded_detached_history_sync`] — for a caller that wants the
/// plaintext bytes in between.
pub fn decode_plaintext_detached_history_sync(
    padded_plaintext: Vec<u8>,
    padding_version: u8,
) -> Result<(wa::Message, Option<DetachedHistorySyncNotification>), PlaintextDecodeError> {
    decode_unpadded_detached_history_sync(unpad_plaintext(padded_plaintext, padding_version)?)
}

/// Strip the padding a decrypted payload arrives with.
///
/// Separate from decoding because the two fail for unrelated reasons and the
/// bytes in between are worth having on their own: a payload that unpads
/// cleanly but does not decode is a protocol change, while one that fails here
/// is a corrupt frame. Returns `Bytes`, so passing it on costs a refcount bump.
pub fn unpad_plaintext(
    padded_plaintext: Vec<u8>,
    padding_version: u8,
) -> Result<bytes::Bytes, PaddingError> {
    let unpadded_len = MessageUtils::unpadded_message_len(&padded_plaintext, padding_version)?;
    Ok(bytes::Bytes::from(padded_plaintext).slice(0..unpadded_len))
}

/// Decode an unpadded plaintext while detaching an inline history-sync payload
/// as `Bytes`. The payload stays a zero-copy slice of the plaintext unless
/// sibling bytes dwarf it, where a copy keeps the queued notification from
/// retaining the whole buffer.
///
/// Only the generated schema tags needed to reach the inline byte field are
/// inspected. The field is removed from a lazily rewritten wire buffer before
/// the regular generated decoder runs, so the large payload is never copied
/// into the owned protobuf tree. Every other field is still decoded by the
/// generated implementation, keeping protobuf merge and unknown-field
/// semantics in one place.
///
/// Takes the plaintext already unpadded — see [`unpad_plaintext`], or
/// [`decode_plaintext_detached_history_sync`] to do both in one call.
pub fn decode_unpadded_detached_history_sync(
    source: bytes::Bytes,
) -> Result<(wa::Message, Option<DetachedHistorySyncNotification>), PlaintextDecodeError> {
    // Mirror `unwrap_device_sent`: once a DSM carries an inner message, only
    // that message is dispatched. Inspecting just this generated-tag path
    // avoids decoding/materializing the complete MessageView graph.
    let history_path = if contains_nested_message_field(&source, DEVICE_SENT_INNER_MESSAGE_PATH)? {
        DEVICE_SENT_HISTORY_PAYLOAD_PATH
    } else {
        DIRECT_HISTORY_PAYLOAD_PATH
    };

    #[cfg(feature = "tracing")]
    let decode_span = tracing::trace_span!(
        "wa.message.detach_history_sync_payload",
        plaintext_bytes = source.len() as u64
    );
    #[cfg(feature = "tracing")]
    let decode_guard = decode_span.enter();
    let redaction = redact_nested_bytes_field(&source, 0, history_path)?;
    #[cfg(feature = "tracing")]
    drop(decode_guard);

    #[cfg(feature = "tracing")]
    let materialize_span = tracing::trace_span!(
        "wa.message.decode_plaintext",
        plaintext_bytes = source.len() as u64,
        payload_detached = redaction.detached_value.is_some()
    );
    #[cfg(feature = "tracing")]
    let _materialize_guard = materialize_span.enter();
    let encoded = redaction.rewritten.as_deref().unwrap_or(&source);
    let mut message =
        waproto::codec::message_decode(encoded).map_err(PlaintextDecodeError::Decode)?;

    let mut history_sync =
        take_history_sync_notification(&mut message).map(DetachedHistorySyncNotification::from);
    if let Some(payload_range) = redaction.detached_value {
        let detached = history_sync
            .as_mut()
            .ok_or(PlaintextDecodeError::MissingHistoryNotification)?;
        detached.inline_payload = Some(detached_payload_bytes(&source, payload_range));
    }

    Ok((message, history_sync))
}

fn take_history_sync_notification(
    message: &mut wa::Message,
) -> Option<wa::message::HistorySyncNotification> {
    // Mirror `unwrap_device_sent`: when a valid DSM wrapper exists, only its
    // inner message is dispatched. Otherwise the top-level message is used.
    let message = match message.device_sent_message.as_option_mut() {
        Some(device_sent) if device_sent.message.is_set() => device_sent.message.as_option_mut()?,
        _ => message,
    };
    message
        .protocol_message
        .as_option_mut()?
        .history_sync_notification
        .take()
}

/// Copy a detached payload out only when it is tiny beside material slack:
/// at most 64 KiB of payload with at least 256 KiB of sibling slack. On
/// allocation failure the shared slice is kept, and siblings can still
/// retain the parent regardless.
const DETACHED_PAYLOAD_COPY_MIN_SLACK: usize = 256 * 1024;
const DETACHED_PAYLOAD_MAX_COPY: usize = 64 * 1024;

fn detached_payload_bytes(source: &bytes::Bytes, range: std::ops::Range<usize>) -> bytes::Bytes {
    let payload_len = range.len();
    let slack = source.len().saturating_sub(payload_len);
    if slack >= DETACHED_PAYLOAD_COPY_MIN_SLACK && payload_len <= DETACHED_PAYLOAD_MAX_COPY {
        let mut copy = Vec::new();
        if copy.try_reserve_exact(payload_len).is_ok() {
            copy.extend_from_slice(&source[range]);
            return bytes::Bytes::from(copy);
        }
    }
    source.slice(range)
}

#[derive(Default)]
struct WireRedaction {
    /// Present only when at least one target field was removed. Rewriting is
    /// lazy so plaintexts without inline history never clone their wire bytes.
    rewritten: Option<Vec<u8>>,
    /// Byte range in the original plaintext. For a repeated singular bytes
    /// field, protobuf merge semantics select the final occurrence.
    detached_value: Option<std::ops::Range<usize>>,
}

/// Original notification fragments, including unknown fields. Concatenating
/// repeated singular submessages preserves protobuf merge semantics. Slices
/// share the carrier so even large inline payloads are not copied here.
pub fn history_sync_notification_wire(
    source: &bytes::Bytes,
) -> Result<Vec<bytes::Bytes>, waproto::protobuf::DecodeError> {
    let path = if contains_nested_message_field(source, DEVICE_SENT_INNER_MESSAGE_PATH)? {
        DEVICE_SENT_HISTORY_PAYLOAD_PATH
    } else {
        DIRECT_HISTORY_PAYLOAD_PATH
    };
    let mut fragments = Vec::new();
    collect_nested_wire(source, &path[..path.len() - 1], &mut fragments)?;
    Ok(fragments)
}

fn collect_nested_wire(
    source: &bytes::Bytes,
    path: &[u32],
    fragments: &mut Vec<bytes::Bytes>,
) -> Result<(), waproto::protobuf::DecodeError> {
    let Some((&field, rest)) = path.split_first() else {
        fragments.push(source.clone());
        return Ok(());
    };
    let mut remaining = source.as_ref();
    while !remaining.is_empty() {
        let mut after_tag = remaining;
        let tag = waproto::protobuf::encoding::Tag::decode(&mut after_tag)?;
        if tag.field_number() == field
            && tag.wire_type() == waproto::protobuf::encoding::WireType::LengthDelimited
        {
            let range = length_delimited_value_range(source.len(), after_tag)?;
            collect_nested_wire(&source.slice(range.clone()), rest, fragments)?;
            remaining = &source[range.end..];
        } else {
            waproto::protobuf::encoding::skip_field_depth(
                tag,
                &mut after_tag,
                waproto::protobuf::RECURSION_LIMIT,
            )?;
            remaining = after_tag;
        }
    }
    Ok(())
}

/// Whether a nested message field path is set on the wire.
///
/// This deliberately recognizes only length-delimited fields, the schema wire
/// type for every segment in the supplied generated-tag paths. A mismatched
/// known field is left for the regular decoder to reject with its canonical
/// error after routing has been selected.
fn contains_nested_message_field(
    message: &[u8],
    path: &[u32],
) -> Result<bool, waproto::protobuf::DecodeError> {
    let Some((&field_number, remaining_path)) = path.split_first() else {
        return Ok(false);
    };

    let mut remaining = message;
    while !remaining.is_empty() {
        let mut after_tag = remaining;
        let tag = waproto::protobuf::encoding::Tag::decode(&mut after_tag)?;
        if tag.field_number() == field_number
            && tag.wire_type() == waproto::protobuf::encoding::WireType::LengthDelimited
        {
            let value_range = length_delimited_value_range(message.len(), after_tag)?;
            if remaining_path.is_empty()
                || contains_nested_message_field(&message[value_range.clone()], remaining_path)?
            {
                return Ok(true);
            }
            remaining = &message[value_range.end..];
        } else {
            waproto::protobuf::encoding::skip_field_depth(
                tag,
                &mut after_tag,
                waproto::protobuf::RECURSION_LIMIT,
            )?;
            remaining = after_tag;
        }
    }
    Ok(false)
}

/// Remove every occurrence of the bytes field at `path`, rebuilding only the
/// containing length-delimited fields whose sizes changed. Unrelated wire
/// fields are copied byte-for-byte, while their eventual interpretation stays
/// with the generated decoder.
fn redact_nested_bytes_field(
    message: &[u8],
    absolute_offset: usize,
    path: &[u32],
) -> Result<WireRedaction, waproto::protobuf::DecodeError> {
    let Some((&field_number, remaining_path)) = path.split_first() else {
        return Ok(WireRedaction::default());
    };

    let mut result = WireRedaction::default();
    let mut copied_until = 0;
    let mut remaining = message;

    while !remaining.is_empty() {
        let field_start = message.len() - remaining.len();
        let mut after_tag = remaining;
        let tag = waproto::protobuf::encoding::Tag::decode(&mut after_tag)?;

        if tag.field_number() == field_number
            && tag.wire_type() == waproto::protobuf::encoding::WireType::LengthDelimited
        {
            let tag_end = message.len() - after_tag.len();
            let value_range = length_delimited_value_range(message.len(), after_tag)?;

            if remaining_path.is_empty() {
                let rewritten = result.rewritten.get_or_insert_with(Vec::new);
                rewritten.extend_from_slice(&message[copied_until..field_start]);
                copied_until = value_range.end;
                result.detached_value =
                    Some(absolute_offset + value_range.start..absolute_offset + value_range.end);
            } else {
                let child = redact_nested_bytes_field(
                    &message[value_range.clone()],
                    absolute_offset + value_range.start,
                    remaining_path,
                )?;
                if let Some(child_range) = child.detached_value {
                    result.detached_value = Some(child_range);
                }
                if let Some(child_bytes) = child.rewritten {
                    let rewritten = result.rewritten.get_or_insert_with(Vec::new);
                    rewritten.extend_from_slice(&message[copied_until..field_start]);
                    // Preserve the original tag bytes. Only the containing
                    // length changes, so that varint is intentionally rebuilt.
                    rewritten.extend_from_slice(&message[field_start..tag_end]);
                    push_varint(child_bytes.len() as u64, rewritten);
                    rewritten.extend_from_slice(&child_bytes);
                    copied_until = value_range.end;
                }
            }

            remaining = &message[value_range.end..];
        } else {
            waproto::protobuf::encoding::skip_field_depth(
                tag,
                &mut after_tag,
                waproto::protobuf::RECURSION_LIMIT,
            )?;
            remaining = after_tag;
        }
    }

    if let Some(rewritten) = result.rewritten.as_mut() {
        rewritten.extend_from_slice(&message[copied_until..]);
    }
    Ok(result)
}

fn length_delimited_value_range(
    message_len: usize,
    mut after_tag: &[u8],
) -> Result<std::ops::Range<usize>, waproto::protobuf::DecodeError> {
    let value_len = waproto::protobuf::encoding::decode_varint(&mut after_tag)?;
    let value_len =
        usize::try_from(value_len).map_err(|_| waproto::protobuf::DecodeError::MessageTooLarge)?;
    let value_start = message_len - after_tag.len();
    let value_end = value_start
        .checked_add(value_len)
        .ok_or(waproto::protobuf::DecodeError::MessageTooLarge)?;
    if value_end > message_len {
        return Err(waproto::protobuf::DecodeError::UnexpectedEof);
    }
    Ok(value_start..value_end)
}

// The client decodes owned messages. Keep all three view entry points inline
// in debug builds so only callers that use them compile the MessageView tree.
/// Use when borrowed fields are enough and a full owned message is avoidable.
#[cfg_attr(debug_assertions, inline)]
pub fn decode_plaintext_view(
    padded_plaintext: &[u8],
    padding_version: u8,
) -> Result<wa::MessageView<'_>, PlaintextDecodeError> {
    let plaintext_slice = MessageUtils::unpad_message_ref(padded_plaintext, padding_version)?;
    wa::MessageView::decode_view(plaintext_slice).map_err(PlaintextDecodeError::Decode)
}

/// Check a self-sent message for a WASA distribution without materializing its protobuf.
pub fn contains_wasa_root_distribution(message: &[u8]) -> bool {
    use waproto::tags::message::ROOT_SECRET_DISTRIBUTE_MESSAGE;
    contains_nested_message_field(message, &[ROOT_SECRET_DISTRIBUTE_MESSAGE]).unwrap_or(false)
        || contains_nested_message_field(
            message,
            &[
                TAG_DEVICE_SENT_MESSAGE,
                TAG_DSM_MESSAGE,
                ROOT_SECRET_DISTRIBUTE_MESSAGE,
            ],
        )
        .unwrap_or(false)
}

/// Decode a plaintext buffer into a self-contained protobuf view.
#[cfg_attr(debug_assertions, inline)]
pub fn decode_plaintext_owned_view(
    padded_plaintext: Vec<u8>,
    padding_version: u8,
) -> Result<wa::MessageOwnedView, PlaintextDecodeError> {
    let unpadded_len = MessageUtils::unpadded_message_len(&padded_plaintext, padding_version)?;
    let plaintext = bytes::Bytes::from(padded_plaintext).slice(0..unpadded_len);
    wa::MessageOwnedView::decode(plaintext).map_err(PlaintextDecodeError::Decode)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SenderKeyDistributionOnlyPlaintext<'a> {
    pub axolotl_sender_key_distribution_message: Option<&'a [u8]>,
}

/// Conservative fast path for SKDM-only plaintexts before owned dispatch decode.
#[cfg_attr(debug_assertions, inline)]
pub fn sender_key_distribution_only_plaintext(
    padded_plaintext: &[u8],
    padding_version: u8,
) -> Result<Option<SenderKeyDistributionOnlyPlaintext<'_>>, PlaintextDecodeError> {
    let plaintext_slice = MessageUtils::unpad_message_ref(padded_plaintext, padding_version)?;
    if !has_only_sender_key_distribution_top_level_fields(plaintext_slice)? {
        return Ok(None);
    }

    let view =
        wa::MessageView::decode_view(plaintext_slice).map_err(PlaintextDecodeError::Decode)?;
    let axolotl_sender_key_distribution_message = view
        .sender_key_distribution_message
        .as_option()
        .and_then(|skdm| skdm.axolotl_sender_key_distribution_message);

    Ok(Some(SenderKeyDistributionOnlyPlaintext {
        axolotl_sender_key_distribution_message,
    }))
}

pub fn has_only_sender_key_distribution_top_level_fields(
    encoded: &[u8],
) -> Result<bool, waproto::protobuf::DecodeError> {
    // Generated tag constants, so a proto renumber updates the classifier
    // instead of silently misrouting SKDM-only messages.
    use waproto::tags::message as m;
    let mut cur = encoded;
    let mut has_sender_key_distribution = false;
    while !cur.is_empty() {
        let tag = waproto::protobuf::encoding::Tag::decode(&mut cur)?;
        match tag.field_number() {
            m::SENDER_KEY_DISTRIBUTION_MESSAGE
            | m::FAST_RATCHET_KEY_SENDER_KEY_DISTRIBUTION_MESSAGE => {
                has_sender_key_distribution = true
            }
            m::MESSAGE_CONTEXT_INFO => {}
            _ => return Ok(false),
        }
        waproto::protobuf::encoding::skip_field_depth(
            tag,
            &mut cur,
            waproto::protobuf::RECURSION_LIMIT,
        )?;
    }
    Ok(has_sender_key_distribution)
}

/// The two padded plaintexts a DM send needs, built from a single encode of the
/// shared message content. See [`MessageUtils::encode_dm_plaintexts`].
pub struct DmPlaintexts {
    /// Plaintext encrypted to the recipient's devices (the message itself).
    pub recipient: crate::types::byte_roles::RecipientPlaintext,
    /// Plaintext encrypted to our own other devices (the message wrapped in a
    /// DeviceSentMessage), equivalent to `encode_and_pad(wrap_device_sent(..))`.
    pub own_devices: crate::types::byte_roles::OwnDevicesPlaintext,
}

// Protobuf field numbers spliced by `encode_dm_plaintexts`, sourced from the
// generated schema tags so a .proto renumber breaks here at compile time
// instead of silently changing the wire payload.
const TAG_DEVICE_SENT_MESSAGE: u32 = waproto::tags::message::DEVICE_SENT_MESSAGE;
const TAG_MESSAGE_CONTEXT_INFO: u32 = waproto::tags::message::MESSAGE_CONTEXT_INFO;
const TAG_DSM_DESTINATION_JID: u32 = waproto::tags::message::device_sent_message::DESTINATION_JID;
const TAG_DSM_MESSAGE: u32 = waproto::tags::message::device_sent_message::MESSAGE;
const TAG_SENDER_KEY_DISTRIBUTION_MESSAGE: u32 =
    waproto::tags::message::SENDER_KEY_DISTRIBUTION_MESSAGE;
const TAG_SKDM_GROUP_ID: u32 = waproto::tags::message::sender_key_distribution_message::GROUP_ID;
const TAG_SKDM_AXOLOTL: u32 =
    waproto::tags::message::sender_key_distribution_message::AXOLOTL_SENDER_KEY_DISTRIBUTION_MESSAGE;

const DEVICE_SENT_INNER_MESSAGE_PATH: &[u32] = &[TAG_DEVICE_SENT_MESSAGE, TAG_DSM_MESSAGE];
const DIRECT_HISTORY_PAYLOAD_PATH: &[u32] = &[
    waproto::tags::message::PROTOCOL_MESSAGE,
    waproto::tags::message::protocol_message::HISTORY_SYNC_NOTIFICATION,
    waproto::tags::message::history_sync_notification::INITIAL_HIST_BOOTSTRAP_INLINE_PAYLOAD,
];
const DEVICE_SENT_HISTORY_PAYLOAD_PATH: &[u32] = &[
    TAG_DEVICE_SENT_MESSAGE,
    TAG_DSM_MESSAGE,
    waproto::tags::message::PROTOCOL_MESSAGE,
    waproto::tags::message::protocol_message::HISTORY_SYNC_NOTIFICATION,
    waproto::tags::message::history_sync_notification::INITIAL_HIST_BOOTSTRAP_INLINE_PAYLOAD,
];

const PROTOBUF_WIRE_TYPE_BITS: u32 = 3;

/// Append a base-128 varint (protobuf wire format).
#[inline]
fn push_varint(mut v: u64, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

#[inline]
fn wire_tag_value(field: u32, wire_type: waproto::protobuf::encoding::WireType) -> u64 {
    (u64::from(field) << PROTOBUF_WIRE_TYPE_BITS) | wire_type as u64
}

#[inline]
fn push_wire_tag(field: u32, wire_type: waproto::protobuf::encoding::WireType, out: &mut Vec<u8>) {
    push_varint(wire_tag_value(field, wire_type), out);
}

/// Append a length-delimited protobuf field (wire type 2): a string field, or a
/// nested message field carrying already-encoded `bytes`. The latter is the splice
/// point that lets the shared content be reused without re-encoding it.
#[inline]
fn push_len_delimited(field: u32, bytes: &[u8], out: &mut Vec<u8>) {
    push_wire_tag(
        field,
        waproto::protobuf::encoding::WireType::LengthDelimited,
        out,
    );
    push_varint(bytes.len() as u64, out);
    out.extend_from_slice(bytes);
}

/// Bytes a base-128 varint occupies.
#[inline]
fn varint_len(mut v: u64) -> usize {
    let mut n = 1;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

/// Encoded size of the length-delimited field `field` carrying `payload_len`
/// bytes (key + length varint + payload). Mirrors what `push_len_delimited`
/// writes, so a nested field's length can be pre-computed without a temp buffer.
#[inline]
fn len_delimited_len(field: u32, payload_len: usize) -> usize {
    varint_len(wire_tag_value(
        field,
        waproto::protobuf::encoding::WireType::LengthDelimited,
    )) + varint_len(payload_len as u64)
        + payload_len
}

/// Append a message_context_info as a nested length-delimited field, encoding it
/// straight into `out` (no intermediate `Vec`). Used for the small
/// `message_context_info` field on both plaintexts.
#[inline]
fn push_message_field(field: u32, msg: &wa::MessageContextInfo, out: &mut Vec<u8>) {
    let mut cache = waproto::protobuf::SizeCache::new();
    let size = waproto::codec::message_context_info_compute_size(msg, &mut cache);
    push_message_field_sized(field, msg, size, &mut cache, out);
}

/// Same as [`push_message_field`] but reuses a `SizeCache` the caller already
/// filled by `message_context_info_compute_size` (e.g. for a buffer capacity
/// estimate). `cache` must hold exactly that message's sizes with the cursor at
/// 0; `write_to` consumes them, so this avoids measuring the sub-tree twice.
#[inline]
fn push_message_field_sized(
    field: u32,
    msg: &wa::MessageContextInfo,
    size: usize,
    cache: &mut waproto::protobuf::SizeCache,
    out: &mut Vec<u8>,
) {
    push_wire_tag(
        field,
        waproto::protobuf::encoding::WireType::LengthDelimited,
        out,
    );
    push_varint(size as u64, out);
    waproto::codec::message_context_info_write_to(msg, cache, out);
}

/// Wrap a message into a DeviceSentMessage for own-device sync, hoisting
/// `message_context_info` onto the outer message (matching WA Web). Inverse of
/// [`unwrap_device_sent`].
pub fn wrap_device_sent(mut message: wa::Message, destination_jid: String) -> wa::Message {
    let context = std::mem::take(&mut message.message_context_info);
    {
        let mut proto = wa::Message::default();
        proto.message_context_info = context;
        proto.device_sent_message = {
            let mut proto = wa::message::DeviceSentMessage::default();
            proto.destination_jid = Some(destination_jid);
            proto.message = message.into();
            proto
        }
        .into();
        proto
    }
}

/// Unwrap a DeviceSentMessage wrapper, returning the inner message.
///
/// When a message is sent from our own device, the actual content is nested
/// inside `device_sent_message.message`.  This function extracts that inner
/// message (preserving `message_context_info`), or returns the original
/// message unchanged when there is no wrapper or the wrapper has no inner
/// message.
pub fn unwrap_device_sent(mut msg: wa::Message) -> wa::Message {
    if let Some(mut dsm) = msg.device_sent_message.take() {
        if let Some(mut inner) = dsm.message.take() {
            inner.message_context_info = crate::proto_helpers::merge_dsm_context(
                inner.message_context_info.take(),
                msg.message_context_info.as_option(),
            )
            .map(waproto::protobuf::MessageField::some)
            .unwrap_or_default();
            return inner;
        }
        msg.device_sent_message = waproto::protobuf::MessageField::some(dsm);
    }
    msg
}

/// Returns `true` if the message contains only a SenderKey distribution
/// (internal key-exchange for group encryption) and no user-visible content.
///
/// When sending a group message, WhatsApp includes the SKDM in a separate
/// `pkmsg` enc node.  We must process it (store the sender key) but should
/// not surface it as a user event.
pub fn is_sender_key_distribution_only(msg: &mut wa::Message) -> bool {
    if msg.sender_key_distribution_message.is_unset()
        && msg
            .fast_ratchet_key_sender_key_distribution_message
            .is_unset()
    {
        return false;
    }

    // Fast path: most common user-visible fields (avoids the slow path for the typical case).
    if msg.conversation.is_some()
        || msg.extended_text_message.is_set()
        || msg.image_message.is_set()
        || msg.video_message.is_set()
        || msg.audio_message.is_set()
        || msg.document_message.is_set()
        || msg.reaction_message.is_set()
        || msg.protocol_message.is_set()
        || msg.sticker_message.is_set()
        || msg.contact_message.is_set()
        || msg.location_message.is_set()
        || msg.live_location_message.is_set()
    {
        return false;
    }

    // Slow path: temporarily take out the carrier fields and compare the rest to
    // default to catch all current and future fields, then restore them. This
    // avoids deep-cloning the whole Message just to clear three fields.
    let skdm = msg.sender_key_distribution_message.take();
    let fast = msg.fast_ratchet_key_sender_key_distribution_message.take();
    let ctx = msg.message_context_info.take();

    // proto fields only encode when non-default, so encoded length 0 means all
    // remaining fields are at default — i.e. the message has no user content.
    let mut cache = waproto::protobuf::SizeCache::new();
    let only = waproto::codec::message_compute_size(msg, &mut cache) == 0;

    msg.sender_key_distribution_message = skdm
        .map(waproto::protobuf::MessageField::some)
        .unwrap_or_default();
    msg.fast_ratchet_key_sender_key_distribution_message = fast
        .map(waproto::protobuf::MessageField::some)
        .unwrap_or_default();
    msg.message_context_info = ctx
        .map(waproto::protobuf::MessageField::some)
        .unwrap_or_default();

    only
}

// Declares the enum from a single list so the slot count follows the variant
// count; the wire key itself lives once per variant, in `#[wire = ...]`, and
// `WireEnum` derives `TryFrom<&str>` and `as_str()` from it.
macro_rules! message_attrs {
    ($($variant:ident => $key:literal),+ $(,)?) => {
        #[derive(Clone, Copy, crate::WireEnum)]
        enum MessageAttr {
            $(
                #[wire = $key]
                $variant,
            )+
        }

        impl MessageAttr {
            const COUNT: usize = [$(stringify!($variant)),+].len();
        }
    };
}

message_attrs! {
    Id => "id",
    From => "from",
    AddressingMode => "addressing_mode",
    Participant => "participant",
    ParticipantPn => "participant_pn",
    ParticipantLid => "participant_lid",
    Recipient => "recipient",
    SenderPn => "sender_pn",
    SenderLid => "sender_lid",
    Category => "category",
    Type => "type",
    ServerId => "server_id",
    Offline => "offline",
    Sts => "sts",
    VerifiedLevel => "verified_level",
    VerifiedName => "verified_name",
    PeerRecipientPn => "peer_recipient_pn",
    Username => "username",
    ParticipantUsername => "participant_username",
    PeerRecipientUsername => "peer_recipient_username",
    Notify => "notify",
    Timestamp => "t",
    Edit => "edit",
}

/// The attributes [`parse_message_info`] reads off a `<message>` stanza,
/// resolved in a single pass.
///
/// `AttrParserRef` answers a key by scanning the attribute slice, and that
/// parser asks twenty questions, so a stanza's attributes were walked twenty
/// times over to answer what one walk answers. Naming the set up front turns
/// every read into an array index; the accessors below then apply exactly the
/// rules `AttrParserRef` applies — same coercions, same error text, same order
/// of errors, and a repeated key still resolving to its first occurrence — so
/// only the lookup changed.
struct MessageAttrs<'a> {
    slots: [Option<&'a wacore_binary::node::ValueRef<'a>>; MessageAttr::COUNT],
    errors: Vec<wacore_binary::BinaryError>,
}

impl<'a> MessageAttrs<'a> {
    fn resolve(node: &'a wacore_binary::NodeRef<'a>) -> Self {
        let mut slots = [None; MessageAttr::COUNT];
        for (key, value) in node.attrs.as_slice() {
            // First occurrence wins, as a scan for the key would have found it.
            if let Ok(attr) = MessageAttr::try_from(&**key)
                && slots[attr as usize].is_none()
            {
                slots[attr as usize] = Some(value);
            }
        }
        Self {
            slots,
            errors: Vec::new(),
        }
    }

    #[inline]
    fn get(&self, attr: MessageAttr) -> Option<&'a wacore_binary::node::ValueRef<'a>> {
        self.slots[attr as usize]
    }

    fn missing(&mut self, attr: MessageAttr) {
        let key = attr.as_str();
        self.errors
            .push(wacore_binary::BinaryError::AttrParse(format!(
                "Required attribute '{key}' not found"
            )));
    }

    fn optional_string(&self, attr: MessageAttr) -> Option<std::borrow::Cow<'a, str>> {
        self.get(attr).map(|value| value.as_str())
    }

    /// An empty value names nothing, so it reads as absent.
    fn optional_compact(&self, attr: MessageAttr) -> Option<CompactString> {
        self.optional_string(attr)
            .filter(|value| !value.is_empty())
            .map(|value| CompactString::from(value.as_ref()))
    }

    fn required_string(
        &self,
        attr: MessageAttr,
    ) -> wacore_binary::Result<std::borrow::Cow<'a, str>> {
        self.optional_string(attr)
            .ok_or_else(|| wacore_binary::BinaryError::MissingAttr(attr.as_str().to_string()))
    }

    fn optional_jid(&mut self, attr: MessageAttr) -> Option<wacore_binary::Jid> {
        let value = self.get(attr)?;
        match value.to_jid() {
            Some(jid) => Some(jid),
            None => {
                // to_jid() only returns None if it's a String that failed to parse
                if let wacore_binary::node::ValueRef::String(s) = value {
                    self.errors
                        .push(wacore_binary::BinaryError::AttrParse(format!(
                            "Invalid JID: {s}"
                        )));
                }
                None
            }
        }
    }

    fn optional_jid_result(
        &self,
        attr: MessageAttr,
    ) -> wacore_binary::Result<Option<wacore_binary::Jid>> {
        match self.get(attr) {
            None => Ok(None),
            Some(wacore_binary::node::ValueRef::Jid(jid)) => Ok(Some(jid.to_owned())),
            Some(wacore_binary::node::ValueRef::String(value)) => {
                use std::str::FromStr as _;
                wacore_binary::Jid::from_str(value)
                    .map(Some)
                    .map_err(wacore_binary::BinaryError::from)
            }
        }
    }

    fn required_jid(&self, attr: MessageAttr) -> wacore_binary::Result<wacore_binary::Jid> {
        self.optional_jid_result(attr)?
            .ok_or_else(|| wacore_binary::BinaryError::MissingAttr(attr.as_str().to_string()))
    }

    fn optional_u64(&mut self, attr: MessageAttr) -> Option<u64> {
        let text = self.optional_string(attr)?;
        match text.parse::<u64>() {
            Ok(value) => Some(value),
            Err(e) => {
                let key = attr.as_str();
                self.errors
                    .push(wacore_binary::BinaryError::AttrParse(format!(
                        "Failed to parse u64 from '{text}' for key '{key}': {e}"
                    )));
                None
            }
        }
    }

    fn unix_time(&mut self, attr: MessageAttr) -> i64 {
        let Some(text) = self.optional_string(attr) else {
            self.missing(attr);
            return 0;
        };
        match text.parse::<i64>() {
            Ok(value) => value,
            Err(e) => {
                let key = attr.as_str();
                self.errors
                    .push(wacore_binary::BinaryError::AttrParse(format!(
                        "Failed to parse i64 from '{text}' for key '{key}': {e}"
                    )));
                0
            }
        }
    }

    fn into_errors(self) -> Vec<wacore_binary::BinaryError> {
        self.errors
    }
}

/// Parse a message stanza into a `MessageInfo` struct.
///
/// This is a pure function that extracts message metadata from a node's
/// attributes. It requires the own JID and optional LID to determine
/// `is_from_me`.
#[inline(never)]
pub fn parse_message_info(
    node: &wacore_binary::NodeRef<'_>,
    own_jid: &wacore_binary::Jid,
    own_lid: Option<&wacore_binary::Jid>,
) -> Result<crate::types::message::MessageInfo, MessageInfoError> {
    use crate::types::message::{
        AddressingMode, EditAttribute, MessageCategory, MessageInfo, MessageSource,
        MessageUsernames, PollType, ReportingBytes, StanzaMessageType,
    };
    use wacore_binary::{JidExt as _, STATUS_BROADCAST_USER, Server};

    let mut attrs = MessageAttrs::resolve(node);
    let id = attrs.required_string(MessageAttr::Id)?;
    if id.is_empty() {
        return Err(MessageInfoError::EmptyId);
    }
    let id = CompactString::from(id.as_ref());
    let from = attrs.required_jid(MessageAttr::From)?;
    let addressing_mode = attrs
        .optional_string(MessageAttr::AddressingMode)
        .and_then(|s| AddressingMode::try_from(s.as_ref()).ok());
    let peer_recipient_pn = attrs.optional_jid(MessageAttr::PeerRecipientPn);

    let mut source = if from.server == Server::Broadcast {
        let participant = attrs.required_jid(MessageAttr::Participant)?;
        let is_from_me = participant.matches_user_or_lid(own_jid, own_lid);

        // Match WAWebMsgParser: read participant_lid/_pn unconditionally so
        // the LID-PN cache can re-warm from the stanza.
        let sender_alt = if participant.server.is_pn_family() {
            attrs.optional_jid(MessageAttr::ParticipantLid)
        } else if participant.server.is_lid_family() {
            attrs.optional_jid(MessageAttr::ParticipantPn)
        } else {
            None
        };

        MessageSource {
            chat: from.clone(),
            sender: participant.clone(),
            is_from_me,
            is_group: true,
            broadcast_list_owner: if from.user != STATUS_BROADCAST_USER {
                Some(participant.clone())
            } else {
                None
            },
            sender_alt,
            ..Default::default()
        }
    } else if from.is_group() {
        let sender = attrs.required_jid(MessageAttr::Participant)?;
        let sender_alt = match addressing_mode {
            Some(AddressingMode::Lid) => attrs.optional_jid(MessageAttr::ParticipantPn),
            Some(AddressingMode::Pn) => attrs.optional_jid(MessageAttr::ParticipantLid),
            None => None,
        };

        let is_from_me = sender.matches_user_or_lid(own_jid, own_lid);

        MessageSource {
            chat: from.clone(),
            sender: sender.clone(),
            is_from_me,
            is_group: true,
            sender_alt,
            ..Default::default()
        }
    } else if from.matches_user_or_lid(own_jid, own_lid) {
        let recipient = attrs.optional_jid_result(MessageAttr::Recipient)?;
        // The peer PN names the explicit LID recipient, never the own sender
        // or a recipient-less self-note. Keep the wire chat for routing; an
        // absent PN remains absent even when a username or cached pair exists.
        let recipient_alt = recipient
            .as_ref()
            .filter(|jid| jid.server.is_lid_family() && !jid.user.is_empty())
            .and(peer_recipient_pn.as_ref())
            .filter(|jid| jid.server.is_pn_family() && !jid.user.is_empty())
            .cloned();
        let chat = recipient
            .as_ref()
            .map(|r| r.to_non_ad())
            .unwrap_or_else(|| from.to_non_ad());
        // Populate sender_alt so LID-PN cache warms from self-messages
        let sender_alt = if from.server == Server::Lid {
            Some(own_jid.clone())
        } else if from.server == Server::Pn && own_lid.is_some() {
            own_lid.cloned()
        } else {
            None
        };
        MessageSource {
            chat,
            sender: from.clone(),
            is_from_me: true,
            recipient,
            recipient_alt,
            sender_alt,
            ..Default::default()
        }
    } else {
        // By family, not `Server::Lid`: a hosted (Cloud API) device sends from
        // `@hosted.lid` and names its phone number in `sender_pn`.
        let sender_alt = if from.server.is_lid_family() {
            attrs.optional_jid(MessageAttr::SenderPn)
        } else {
            attrs.optional_jid(MessageAttr::SenderLid)
        };

        MessageSource {
            chat: from.to_non_ad(),
            sender: from.clone(),
            is_from_me: false,
            sender_alt,
            ..Default::default()
        }
    };

    // `sender_alt` claims the sender's identity in the other namespace.
    // Drop the claim when the alt attr is spelled in the sender's own
    // namespace, in a non-user namespace, or with an empty user. The
    // primary sender stays: it is the identity decryption opened for.
    let sender_alt_is_opposite = source.sender_alt.as_ref().is_some_and(|alt| {
        !source.sender.user.is_empty()
            && !alt.user.is_empty()
            && ((source.sender.server.is_pn_family() && alt.server.is_lid_family())
                || (source.sender.server.is_lid_family() && alt.server.is_pn_family()))
    });
    if source.sender_alt.is_some() && !sender_alt_is_opposite {
        source.sender_alt = None;
    }

    source.addressing_mode = addressing_mode;

    // The attribute naming the sender's username depends on the message type,
    // as in WAWebLearnUsernamesFromIncomingMsg: `participant_username` for a
    // group or a broadcast list, `username` for a DM or Status. WA Web also
    // parses `recipient_username`, but only `peer_recipient_username` names
    // the peer of our own synced DM in its username store.
    let sender_username_attr = if from.is_group()
        || (from.server == Server::Broadcast && from.user != STATUS_BROADCAST_USER)
    {
        MessageAttr::ParticipantUsername
    } else {
        MessageAttr::Username
    };
    let usernames = MessageUsernames::boxed(
        attrs.optional_compact(sender_username_attr),
        source
            .recipient
            .is_some()
            .then(|| attrs.optional_compact(MessageAttr::PeerRecipientUsername))
            .flatten(),
    );

    // Broadcast/status only: collect <participants><to jid> so the receive path
    // can validate a deviceSentMessage.phash (WA Web validateBclHash). Group
    // <participants> carry the device fanout, not a bcl, so they're skipped.
    let bcl_participants: Vec<wacore_binary::Jid> = if from.server == Server::Broadcast {
        node.get_optional_child("participants")
            .map(|p| {
                p.get_children_by_tag("to")
                    .filter_map(|to| to.attrs().optional_jid("jid"))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let category = attrs
        .optional_string(MessageAttr::Category)
        .map(|s| MessageCategory::from(s.as_ref()))
        .unwrap_or_default();

    // WA Web's parser requires this attribute and rejects the stanza without
    // it. Rejecting here would drop a message this client currently delivers,
    // for an attribute nothing downstream needs, so absence is recorded as
    // `None` and an unrecognized value keeps its wire bytes.
    let stanza_type = attrs
        .optional_string(MessageAttr::Type)
        .map(|s| StanzaMessageType::from(s.as_ref()));

    let parsed_server_id = attrs.optional_u64(MessageAttr::ServerId);
    let newsletter_server_id = source
        .chat
        .is_newsletter()
        .then_some(parsed_server_id)
        .flatten();
    let server_id = parsed_server_id
        .filter(|&v| (99..=2_147_476_647).contains(&v))
        .unwrap_or(0) as i32;

    if source.chat.is_newsletter() {
        source.chat.device = 0;
        source.chat.agent = 0;
    }

    let is_offline = attrs.get(MessageAttr::Offline).is_some();

    // Envelope enrichment (mirrors WAWebHandleMsgParser y() function).
    let server_timestamp_us = attrs
        .optional_u64(MessageAttr::Sts)
        .and_then(|v| i64::try_from(v).ok());
    let verified_level = attrs
        .optional_string(MessageAttr::VerifiedLevel)
        .map(|s| s.into_owned());
    let verified_name_serial = attrs
        .optional_u64(MessageAttr::VerifiedName)
        .and_then(|v| i64::try_from(v).ok());
    // The display name only exists inside the <verified_name> child's cert protobuf.
    let verified_name = node
        .get_optional_child("verified_name")
        .map(crate::stanza::business::VerifiedName::from_node)
        .map(Box::new);

    // <meta> child attrs (WAWebHandleMsgParser b()) and <reporting> children
    // (I() function). Both are optional; absence is the common case.
    // Built only when one of the children is present, so the common message
    // carries no `MsgMetaInfo` at all.
    let mut meta_info: Option<Box<crate::types::message::MsgMetaInfo>> = None;
    let is_status_stanza = matches!(
        crate::stanza::wire_tags::StanzaTag::try_from(node.tag.as_ref()),
        Ok(crate::stanza::wire_tags::StanzaTag::Status)
    ) && !from.is_newsletter();
    if is_status_stanza && from.is_group() {
        meta_info
            .get_or_insert_with(Default::default)
            .is_group_status = true;
    }
    if let Some(meta) = node.get_optional_child("meta") {
        let meta_info = meta_info.get_or_insert_with(Default::default);
        let mut ma = meta.attrs();
        if crate::scheduled::is_scheduled_meta(meta) {
            meta_info.scheduled =
                crate::scheduled::ScheduledMessageMetadata::from_meta(meta, source.is_from_me)
                    .map(Box::new);
        }
        meta_info.is_group_status |=
            ma.optional_string("is_group_status").as_deref() == Some("true");
        meta_info.session_scope = ma
            .optional_string("session_scope")
            .filter(|scope| matches!(scope.as_ref(), "default" | "status" | "pq"))
            .map(CompactString::from);
        meta_info.content_type = ma.optional_string("content_type").map(CompactString::from);
        meta_info.appdata = ma.optional_string("appdata").map(CompactString::from);
        // msmsg addon path needs the trio (target_id, target_sender_jid,
        // target_chat_jid) to look up the parent messageSecret.
        meta_info.target_id = ma.optional_string("target_id").map(CompactString::from);
        meta_info.target_sender = ma.optional_jid("target_sender_jid");
        meta_info.target_chat = ma.optional_jid("target_chat_jid");
        meta_info.thread_message_id = ma.optional_string("thread_msg_id").map(CompactString::from);
        meta_info.thread_message_sender_jid = ma.optional_jid("thread_msg_sender_jid");
        // WA Web scopes `polltype` to poll envelopes, so a value on any other
        // type is not the poll stage and is not recorded as one. Unknown
        // values parse to None (the attribute is enum-or-null upstream).
        if stanza_type == Some(StanzaMessageType::Poll) {
            meta_info.poll_type = ma
                .optional_string("polltype")
                .and_then(|s| PollType::try_from(s.as_ref()).ok());
        }
    }
    if let Some(reporting) = node.get_optional_child("reporting")
        && let Some(tag) = reporting.get_optional_child("reporting_tag")
    {
        let meta_info = meta_info.get_or_insert_with(Default::default);
        meta_info.reporting_tag = tag.content_bytes().map(ReportingBytes::from_slice);
    }
    if let Some(reporting) = node.get_optional_child("reporting")
        && let Some(token) = reporting.get_optional_child("reporting_token")
    {
        let meta_info = meta_info.get_or_insert_with(Default::default);
        meta_info.reporting_token = token.content_bytes().map(ReportingBytes::from_slice);
        // WA Web `I()`: `c.maybeAttrInt("v")!=null?_:1`. Missing `v` is
        // not a parse failure — token format version defaults to 1.
        meta_info.reporting_token_version = Some(
            token
                .attrs()
                .optional_u64("v")
                .and_then(|v| i64::try_from(v).ok())
                .unwrap_or(1),
        );
    }

    // <bot edit="..."> child. Mirror WA Web `f()`: read `edit_target_id`
    // unconditionally so the msmsg regular-bot fallback path can consume it
    // regardless of edit_type. fbid (`h()`) only uses it for INNER/LAST,
    // but parsing it always is a strict superset.
    let bot_info = node.get_optional_child("bot").map(|bot_node| {
        let mut ba = bot_node.attrs();
        Box::new(crate::types::message::MsgBotInfo {
            edit_type: ba
                .optional_string("edit")
                .and_then(|s| crate::types::message::BotEditType::from_wire(s.as_ref())),
            edit_target_id: ba
                .optional_string("edit_target_id")
                .map(|s| CompactString::from(s.as_ref())),
            edit_sender_timestamp_ms: ba
                .optional_u64("sender_timestamp_ms")
                .and_then(|ms| i64::try_from(ms).ok())
                .and_then(crate::time::from_millis),
        })
    });

    let push_name = attrs
        .optional_string(MessageAttr::Notify)
        .map(|s| CompactString::from(s.as_ref()))
        .unwrap_or_default();
    let timestamp = crate::time::from_secs_or_now(attrs.unix_time(MessageAttr::Timestamp));
    // Parse from the borrowed attribute: `From<String>` immediately re-borrows
    // it, so materializing a String first only buys a discarded allocation for
    // every known variant.
    let edit = attrs
        .optional_string(MessageAttr::Edit)
        .map(|s| EditAttribute::from(s.as_ref()))
        .unwrap_or_default();

    // The attribute parser accumulates non-fatal failures — an optional JID
    // that would not parse, a `t` that is not a number — into a list this
    // function has never inspected: the value degrades to absent or zero and
    // the message is delivered anyway. The list is still built, in the same
    // order and with the same text, so the day a caller wants it the behaviour
    // it describes is the one that ran.
    drop(attrs.into_errors());

    Ok(MessageInfo {
        is_status_stanza,
        source,
        id,
        server_id,
        newsletter_server_id,
        r#type: stanza_type,
        push_name,
        timestamp,
        category,
        edit,
        is_offline,
        server_timestamp_us,
        verified_level,
        verified_name,
        verified_name_serial,
        peer_recipient_pn,
        meta_info,
        bot_info,
        bcl_participants,
        usernames,
        ..Default::default()
    })
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod plaintext_view_tests {
    use super::*;

    #[test]
    fn padding_errors_distinguish_invalid_frames() {
        assert_eq!(
            MessageUtils::unpadded_message_len(&[], 2),
            Err(PaddingError::Empty)
        );
        assert_eq!(
            MessageUtils::unpadded_message_len(&[0], 2),
            Err(PaddingError::InvalidLength(0))
        );
        assert_eq!(
            MessageUtils::unpadded_message_len(&[1, 2], 2),
            Err(PaddingError::InvalidBytes)
        );
        assert_eq!(MessageUtils::unpadded_message_len(&[], 3), Ok(0));
    }

    #[test]
    fn plaintext_decode_retains_protobuf_error() {
        use std::error::Error;
        let error = decode_plaintext(&[0x80], 3).unwrap_err();
        assert!(matches!(error, PlaintextDecodeError::Decode(_)));
        assert!(
            error
                .source()
                .is_some_and(|source| source.is::<waproto::protobuf::DecodeError>())
        );
    }

    fn padded(msg: &wa::Message) -> Vec<u8> {
        MessageUtils::pad_message_v2(msg.encode_to_vec())
    }

    fn skdm(bytes: &[u8]) -> wa::message::SenderKeyDistributionMessage {
        {
            let mut proto = wa::message::SenderKeyDistributionMessage::default();
            proto.group_id = Some("120000000000000000@g.us".to_string());
            proto.axolotl_sender_key_distribution_message = Some(bytes.to_vec());
            proto
        }
    }

    fn history_notification(payload: Vec<u8>) -> wa::message::HistorySyncNotification {
        {
            let mut proto = wa::message::HistorySyncNotification::default();
            proto.file_length = Some(payload.len() as u64);
            proto.sync_type = Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP);
            proto.initial_hist_bootstrap_inline_payload = Some(payload);
            proto.progress = Some(73);
            proto
        }
    }

    fn message_with_history(payload: Vec<u8>, text: &str) -> wa::Message {
        {
            let mut proto_ = wa::Message::default();
            proto_.conversation = Some(text.to_owned());
            proto_.protocol_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ProtocolMessage::default();
                proto.history_sync_notification =
                    waproto::protobuf::MessageField::some(history_notification(payload));
                proto
            });
            proto_
        }
    }

    #[test]
    fn decode_plaintext_view_borrows_message_fields() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hello".to_string());
            proto
        };
        let padded = padded(&msg);

        let view = decode_plaintext_view(&padded, 2).expect("view decode should succeed");

        assert_eq!(view.conversation, Some("hello"));
    }

    #[test]
    fn decode_plaintext_owned_view_keeps_unpadded_bytes() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hello".to_string());
            proto
        };
        let padded = padded(&msg);
        let padded_len = padded.len();

        let view =
            decode_plaintext_owned_view(padded, 2).expect("owned view decode should succeed");

        assert_eq!(view.conversation(), Some("hello"));
        assert!(view.bytes().len() < padded_len);
    }

    #[test]
    fn detached_history_payload_shares_plaintext_and_preserves_message() {
        let inline_payload = vec![0xA5; 1024];
        let padded = padded(&message_with_history(inline_payload.clone(), "preserved"));
        let plaintext_start = padded.as_ptr() as usize;
        let plaintext_end = plaintext_start + padded.len();

        let (decoded, detached) = decode_plaintext_detached_history_sync(padded, 2)
            .expect("owned view decode should succeed");
        let detached = detached.expect("history notification should be detached");
        let payload = detached
            .inline_payload
            .expect("inline history payload should be detached");

        assert_eq!(decoded.conversation.as_deref(), Some("preserved"));
        assert!(
            decoded
                .protocol_message
                .as_option()
                .is_some_and(|protocol| !protocol.history_sync_notification.is_set()),
            "only the detached history field should be cleared"
        );
        assert_eq!(detached.notification.file_length, Some(1024));
        assert_eq!(detached.notification.progress, Some(73));
        assert_eq!(payload.as_ref(), inline_payload);
        assert!(
            (plaintext_start..plaintext_end).contains(&(payload.as_ptr() as usize)),
            "the detached payload must remain a slice of the original decrypt buffer"
        );
    }

    #[test]
    fn detached_payload_above_the_copy_cap_stays_a_slice() {
        let inline_payload = vec![0xA5; 64 * 1024 + 1];
        let padded = padded(&message_with_history(
            inline_payload.clone(),
            &"x".repeat(320 * 1024),
        ));
        let plaintext_start = padded.as_ptr() as usize;
        let plaintext_end = plaintext_start + padded.len();

        let (_, detached) = decode_plaintext_detached_history_sync(padded, 2)
            .expect("owned view decode should succeed");
        let payload = detached
            .expect("history notification should be detached")
            .inline_payload
            .expect("inline history payload should be detached");

        assert_eq!(payload.as_ref(), inline_payload);
        assert!(
            (plaintext_start..plaintext_end).contains(&(payload.as_ptr() as usize)),
            "a payload above the copy cap must remain a slice of the original decrypt buffer"
        );
    }

    #[test]
    fn detached_history_follows_device_sent_unwrap_semantics() {
        let inner_payload = vec![0x11; 64];
        let inner = message_with_history(inner_payload.clone(), "inner");
        let mut wrapped = wrap_device_sent(inner, "1@s.whatsapp.net".into());
        wrapped.protocol_message = waproto::protobuf::MessageField::some({
            let mut proto = wa::message::ProtocolMessage::default();
            proto.history_sync_notification =
                waproto::protobuf::MessageField::some(history_notification(vec![0x22; 32]));
            proto
        });

        let (decoded, detached) = decode_plaintext_detached_history_sync(padded(&wrapped), 2)
            .expect("device-sent message should decode");
        let decoded = unwrap_device_sent(decoded);
        let detached = detached.expect("inner history notification should be detached");

        assert_eq!(decoded.conversation.as_deref(), Some("inner"));
        assert!(
            decoded
                .protocol_message
                .as_option()
                .is_some_and(|protocol| !protocol.history_sync_notification.is_set())
        );
        assert_eq!(detached.inline_payload.as_deref(), Some(&inner_payload[..]));
    }

    #[test]
    fn sender_key_distribution_only_plaintext_returns_borrowed_axolotl() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.sender_key_distribution_message =
                waproto::protobuf::MessageField::some(skdm(&[1, 2, 3]));
            proto
        };
        let padded = padded(&msg);

        let found = sender_key_distribution_only_plaintext(&padded, 2)
            .expect("view decode should succeed")
            .expect("SKDM-only plaintext should be detected");

        assert_eq!(
            found.axolotl_sender_key_distribution_message,
            Some(&[1, 2, 3][..])
        );
    }

    #[test]
    fn sender_key_distribution_only_plaintext_rejects_user_content() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hello".to_string());
            proto.sender_key_distribution_message =
                waproto::protobuf::MessageField::some(skdm(&[1, 2, 3]));
            proto
        };
        let padded = padded(&msg);

        let found =
            sender_key_distribution_only_plaintext(&padded, 2).expect("view scan should succeed");

        assert!(found.is_none());
    }

    #[test]
    fn sender_key_distribution_only_plaintext_allows_fast_ratchet_only() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.fast_ratchet_key_sender_key_distribution_message =
                waproto::protobuf::MessageField::some(skdm(&[4, 5, 6]));
            proto
        };
        let padded = padded(&msg);

        let found = sender_key_distribution_only_plaintext(&padded, 2)
            .expect("view decode should succeed")
            .expect("fast-ratchet SKDM-only plaintext should be detected");

        assert_eq!(found.axolotl_sender_key_distribution_message, None);
    }
}

#[cfg(test)]
mod parse_message_info_tests {
    use super::*;
    use std::str::FromStr;
    use wacore_binary::Jid;
    use wacore_binary::builder::NodeBuilder;

    #[test]
    fn status_context_preserves_envelope_and_group_identity() {
        let own = Jid::pn("15550000001");
        for (tag, from, group_status) in [
            ("status", "120363000000000001@g.us", true),
            ("message", "120363000000000001@g.us", false),
            ("status", "15550000002@s.whatsapp.net", false),
        ] {
            let node = NodeBuilder::new(tag)
                .attr("id", "STATUS-CONTEXT")
                .attr("from", from)
                .attr("participant", "100000000000002@lid")
                .attr("type", "media")
                .attr("t", "1700000000")
                .build();
            let info = parse_message_info(&node.as_node_ref(), &own, None).unwrap();
            assert_eq!(info.is_status_stanza, tag == "status");
            assert_eq!(info.source.chat.to_string(), from);
            assert_eq!(
                info.meta_info
                    .as_ref()
                    .is_some_and(|meta| meta.is_group_status),
                group_status
            );
        }
    }

    #[test]
    fn status_meta_scope_rejects_unknown_values() {
        let own = Jid::pn("15550000001");
        for (scope, expected) in [
            ("status", Some("status")),
            ("default", Some("default")),
            ("pq", Some("pq")),
            ("STATUS", None),
            ("unknown", None),
        ] {
            let node = NodeBuilder::new("message")
                .attr("id", "STATUS-META")
                .attr("from", "120363000000000001@g.us")
                .attr("participant", "100000000000002@lid")
                .attr("type", "reaction")
                .attr("t", "1700000000")
                .children([NodeBuilder::new("meta")
                    .attr("is_group_status", "true")
                    .attr("session_scope", scope)
                    .build()])
                .build();
            let info = parse_message_info(&node.as_node_ref(), &own, None).unwrap();
            assert!(!info.is_status_stanza);
            let meta = info.meta_info.unwrap();
            assert!(meta.is_group_status);
            assert_eq!(meta.session_scope.as_deref(), expected);
        }
    }

    #[test]
    fn self_sync_recipient_alias_is_explicit_and_scoped_to_lid_dm() {
        let own_pn = Jid::pn("15550000001");
        let own_lid = Jid::lid("100000000000001");
        for (from, recipient, alternate, expected) in [
            (
                "100000000000001:2@lid",
                Some("100000000000002@lid"),
                Some("15550000002@s.whatsapp.net"),
                true,
            ),
            (
                "15550000001:2@s.whatsapp.net",
                Some("100000000000002@hosted.lid"),
                Some("15550000002@hosted"),
                true,
            ),
            (
                "100000000000001:2@lid",
                Some("100000000000002@lid"),
                None,
                false,
            ),
            (
                "100000000000001:2@lid",
                Some("100000000000002@lid"),
                Some("invalid"),
                false,
            ),
            (
                "100000000000001:2@lid",
                Some("100000000000002@lid"),
                Some("100000000000003@lid"),
                false,
            ),
            (
                "100000000000001:2@lid",
                Some("100000000000002@lid"),
                Some("@s.whatsapp.net"),
                false,
            ),
            (
                "100000000000001:2@lid",
                Some("15550000002@s.whatsapp.net"),
                Some("15550000003@s.whatsapp.net"),
                false,
            ),
            (
                "100000000000001:2@lid",
                None,
                Some("15550000002@s.whatsapp.net"),
                false,
            ),
            (
                "100000000000001:2@lid",
                Some("status@broadcast"),
                Some("15550000002@s.whatsapp.net"),
                false,
            ),
            (
                "120363000000001@g.us",
                None,
                Some("15550000002@s.whatsapp.net"),
                false,
            ),
            (
                "status@broadcast",
                None,
                Some("15550000002@s.whatsapp.net"),
                false,
            ),
            (
                "100000000000002@lid",
                None,
                Some("15550000002@s.whatsapp.net"),
                false,
            ),
        ] {
            let mut node = NodeBuilder::new("message")
                .attr("id", "SELF-SYNC-ALIAS")
                .attr("from", from)
                .attr("participant", &own_lid)
                .attr("peer_recipient_username", "synthetic_user")
                .attr("t", "1700000000");
            if let Some(recipient) = recipient {
                node = node.attr("recipient", recipient);
            }
            if let Some(alternate) = alternate {
                node = node.attr("peer_recipient_pn", alternate);
            }
            let node = node.build();
            let info = parse_message_info(&node.as_node_ref(), &own_pn, Some(&own_lid)).unwrap();
            assert_eq!(
                info.source.recipient_alt,
                expected.then(|| alternate.unwrap().parse().unwrap()),
                "{from} {recipient:?} {alternate:?}"
            );
            if expected {
                assert_eq!(
                    info.source.chat,
                    recipient.unwrap().parse::<Jid>().unwrap().to_non_ad()
                );
                assert_eq!(info.source.sender, from.parse::<Jid>().unwrap());
                assert_eq!(info.source.recipient_alt, info.peer_recipient_pn);
            }
        }
    }

    #[test]
    fn peer_dm_sender_alias_follows_the_sender_addressing_family() {
        let own_pn = Jid::pn("15550000001");
        let own_lid = Jid::lid("100000000000001");
        let pn = "15550000002@s.whatsapp.net";
        let lid = "100000000000002@lid";
        for (from, sender_pn, sender_lid, expected) in [
            ("100000000000002:3@lid", Some(pn), None, Some(pn)),
            ("15550000002:3@s.whatsapp.net", None, Some(lid), Some(lid)),
            // A hosted (Cloud API) device addresses its account in the same
            // family as `lid`/`s.whatsapp.net`, so its alias comes from the
            // other family's attribute.
            ("100000000000002:99@hosted.lid", Some(pn), None, Some(pn)),
            (
                "100000000000002:99@hosted.lid",
                Some(pn),
                Some(lid),
                Some(pn),
            ),
            ("100000000000002:99@hosted.lid", None, Some(lid), None),
            ("15550000002:99@hosted", None, Some(lid), Some(lid)),
            ("15550000002:99@hosted", Some(pn), Some(lid), Some(lid)),
            ("15550000002:99@hosted", Some(pn), None, None),
        ] {
            let mut node = NodeBuilder::new("message")
                .attr("id", "PEER-SENDER-ALIAS")
                .attr("from", from)
                .attr("type", "text")
                .attr("t", "1700000000");
            if let Some(sender_pn) = sender_pn {
                node = node.attr("sender_pn", sender_pn);
            }
            if let Some(sender_lid) = sender_lid {
                node = node.attr("sender_lid", sender_lid);
            }
            let node = node.build();
            let info = parse_message_info(&node.as_node_ref(), &own_pn, Some(&own_lid)).unwrap();
            let from: Jid = from.parse().unwrap();
            assert_eq!(
                info.source.sender_alt,
                expected.map(|alt| alt.parse().unwrap()),
                "{from} {sender_pn:?} {sender_lid:?}"
            );
            assert!(!info.source.is_from_me);
            assert_eq!(info.source.chat, from.to_non_ad());
            assert_eq!(info.source.sender, from);
        }
    }

    /// A `sender_alt` spelled in the sender's own namespace, in a non-user
    /// namespace, or with an empty user names no alternate identity. The
    /// claim is dropped while the proven primary sender stays untouched.
    #[test]
    fn sender_alt_outside_the_sender_namespace_is_dropped() {
        let own_pn = Jid::pn("15550000001");
        let own_lid = Jid::lid("100000000000001");
        let pn = "15550000002@s.whatsapp.net";
        let other_pn = "15550000003@s.whatsapp.net";
        let lid = "100000000000002@lid";
        let other_lid = "100000000000003@lid";
        let group = "120363000000000001@g.us";
        // (from, participant, addressing_mode, alt attr, alt value, expected)
        let cases = [
            // DM: the alt attr spelled in the sender's own namespace.
            (
                "15550000002:3@s.whatsapp.net",
                None,
                None,
                "sender_lid",
                other_pn,
                None,
            ),
            (
                "100000000000002:3@lid",
                None,
                None,
                "sender_pn",
                other_lid,
                None,
            ),
            // DM: the alt attr with an empty user.
            (
                "15550000002:3@s.whatsapp.net",
                None,
                None,
                "sender_lid",
                "@lid",
                None,
            ),
            (
                "100000000000002:3@lid",
                None,
                None,
                "sender_pn",
                "@s.whatsapp.net",
                None,
            ),
            // DM: a non-user sender has no PN/LID alternate identity.
            (
                "100000000000003@newsletter",
                None,
                None,
                "sender_lid",
                lid,
                None,
            ),
            // Group: the alt attr spelled in the participant's own namespace.
            (
                group,
                Some("15550000002:3@s.whatsapp.net"),
                Some("lid"),
                "participant_pn",
                other_pn,
                None,
            ),
            (
                group,
                Some("100000000000002:3@lid"),
                Some("pn"),
                "participant_lid",
                other_lid,
                None,
            ),
            // Broadcast: the alt attr spelled in the participant's own namespace.
            (
                "status@broadcast",
                Some(pn),
                None,
                "participant_lid",
                other_pn,
                None,
            ),
            (
                "status@broadcast",
                Some(lid),
                None,
                "participant_pn",
                other_lid,
                None,
            ),
            // Controls: a valid opposite-namespace alt survives on each shape.
            (
                "15550000002:3@s.whatsapp.net",
                None,
                None,
                "sender_lid",
                lid,
                Some(lid),
            ),
            (
                "100000000000002:3@lid",
                None,
                None,
                "sender_pn",
                pn,
                Some(pn),
            ),
            (
                group,
                Some("15550000002:3@s.whatsapp.net"),
                Some("pn"),
                "participant_lid",
                lid,
                Some(lid),
            ),
            (
                group,
                Some("100000000000002:3@lid"),
                Some("lid"),
                "participant_pn",
                pn,
                Some(pn),
            ),
            (
                "status@broadcast",
                Some(lid),
                None,
                "participant_pn",
                pn,
                Some(pn),
            ),
        ];
        for (from, participant, addressing_mode, alt_attr, alt_value, expected) in cases {
            let mut node = NodeBuilder::new("message")
                .attr("id", "SENDER-ALT-NAMESPACE")
                .attr("from", from)
                .attr("type", "text")
                .attr("t", "1700000000")
                .attr(alt_attr, alt_value);
            if let Some(participant) = participant {
                node = node.attr("participant", participant);
            }
            if let Some(addressing_mode) = addressing_mode {
                node = node.attr("addressing_mode", addressing_mode);
            }
            let node = node.build();
            let info = parse_message_info(&node.as_node_ref(), &own_pn, Some(&own_lid)).unwrap();
            let expected_sender: Jid = participant.unwrap_or(from).parse().unwrap();
            assert_eq!(
                info.source.sender_alt,
                expected.map(|alt| alt.parse().unwrap()),
                "{from} {participant:?} {alt_attr}={alt_value}"
            );
            assert_eq!(
                info.source.sender, expected_sender,
                "{from} {participant:?}"
            );
        }
    }

    /// Each envelope names the sender's username in the attribute
    /// `WAWebLearnUsernamesFromIncomingMsg` reads for its message type; the
    /// other attribute on the same stanza is not the sender's.
    #[test]
    fn usernames_come_from_the_attribute_of_each_message_type() {
        let own_pn = Jid::pn("15550000001");
        let own_lid = Jid::lid("100000000000001");
        let both = [
            ("username", "synthetic.user"),
            ("participant_username", "synthetic.participant"),
            ("peer_recipient_username", "synthetic.peer"),
            ("recipient_username", "synthetic.recipient"),
        ];
        for (from, participant, recipient, sender_username, recipient_username) in [
            // Incoming DM.
            (
                "100000000000002:3@lid",
                None,
                None,
                Some("synthetic.user"),
                None,
            ),
            // Group.
            (
                "120363000000000001@g.us",
                Some("100000000000002:3@lid"),
                None,
                Some("synthetic.participant"),
                None,
            ),
            // Status is read like a DM.
            (
                "status@broadcast",
                Some("100000000000002:3@lid"),
                None,
                Some("synthetic.user"),
                None,
            ),
            // Someone else's broadcast list.
            (
                "1700000000@broadcast",
                Some("100000000000002:3@lid"),
                None,
                Some("synthetic.participant"),
                None,
            ),
            // Our own DM synced from another device names the peer.
            (
                "100000000000001:2@lid",
                None,
                Some("100000000000002@lid"),
                Some("synthetic.user"),
                Some("synthetic.peer"),
            ),
        ] {
            let mut node = NodeBuilder::new("message")
                .attr("id", "USERNAMES")
                .attr("from", from)
                .attr("type", "text")
                .attr("t", "1700000000");
            if let Some(participant) = participant {
                node = node.attr("participant", participant);
            }
            if let Some(recipient) = recipient {
                node = node.attr("recipient", recipient);
            }
            for (key, value) in both {
                node = node.attr(key, value);
            }
            let node = node.build();
            let info = parse_message_info(&node.as_node_ref(), &own_pn, Some(&own_lid)).unwrap();
            assert_eq!(info.sender_username(), sender_username, "{from}");
            assert_eq!(info.recipient_username(), recipient_username, "{from}");
        }

        let node = NodeBuilder::new("message")
            .attr("id", "EMPTY-USERNAME")
            .attr("from", "100000000000002:3@lid")
            .attr("username", "")
            .attr("t", "1700000000")
            .build();
        let info = parse_message_info(&node.as_node_ref(), &own_pn, Some(&own_lid)).unwrap();
        assert_eq!(info.usernames, None);
    }

    #[test]
    fn invalid_routing_and_identity_attributes_are_rejected() {
        let own_pn = Jid::from_str("559900000000@s.whatsapp.net").unwrap();
        let cases = [
            NodeBuilder::new("message")
                .attr("from", "559980000001@s.whatsapp.net")
                .attr("id", "")
                .build(),
            NodeBuilder::new("message")
                .attr("from", "not-a-jid")
                .attr("id", "INVALID-FROM")
                .build(),
            NodeBuilder::new("message")
                .attr("from", "120363021033254949@g.us")
                .attr("id", "MISSING-PARTICIPANT")
                .build(),
            NodeBuilder::new("message")
                .attr("from", "120363021033254949@g.us")
                .attr("participant", "not-a-jid")
                .attr("id", "INVALID-PARTICIPANT")
                .build(),
            NodeBuilder::new("message")
                .attr("from", "559900000000:4@s.whatsapp.net")
                .attr("recipient", "not-a-jid")
                .attr("id", "INVALID-SELF-RECIPIENT")
                .build(),
        ];

        for node in &cases {
            assert!(
                parse_message_info(&node.as_node_ref(), &own_pn, None).is_err(),
                "invalid identity or routing attributes must be rejected: {node:?}"
            );
        }
        assert!(matches!(
            parse_message_info(&cases[0].as_node_ref(), &own_pn, None),
            Err(MessageInfoError::EmptyId)
        ));
        assert!(matches!(
            parse_message_info(&cases[1].as_node_ref(), &own_pn, None),
            Err(MessageInfoError::Attribute(_))
        ));
    }

    #[test]
    fn status_broadcast_with_participant_lid_populates_sender_alt() {
        let own_pn = Jid::from_str("559900000000@s.whatsapp.net").unwrap();
        let own_lid = Jid::from_str("100000000000000@lid").unwrap();
        let pn_user = "559980000001";
        let lid_user = "100000012345678";
        let node = NodeBuilder::new("message")
            .attr("from", "status@broadcast")
            .attr("type", "media")
            .attr("id", "TEST_MSG_ID")
            .attr("t", "1777415965")
            .attr("participant", format!("{pn_user}@s.whatsapp.net").as_str())
            .attr("participant_lid", format!("{lid_user}@lid").as_str())
            .build();

        let info = parse_message_info(&node.as_node_ref(), &own_pn, Some(&own_lid))
            .expect("parse_message_info should succeed for status broadcast");

        assert_eq!(info.source.sender.user, pn_user);
        assert_eq!(info.source.sender.server, wacore_binary::Server::Pn);
        let alt = info
            .source
            .sender_alt
            .as_ref()
            .expect("status broadcast must expose participant_lid as sender_alt");
        assert_eq!(alt.user, lid_user);
        assert_eq!(alt.server, wacore_binary::Server::Lid);
    }

    /// Envelope-enrichment attributes (`sts`, `verified_level`,
    /// `verified_name`, `peer_recipient_pn`) flow into `MessageInfo` fields.
    /// Mirrors `WAWebHandleMsgParser` y() function which threads
    /// `serverStoreTimeMicros`/`verifiedLevel`/`verifiedNameSerial`/
    /// `peerRecipientPn` into the msgInfo result.
    #[test]
    fn envelope_enrichment_fields_are_captured() {
        let own_pn = Jid::from_str("559900000000@s.whatsapp.net").unwrap();
        let node = NodeBuilder::new("message")
            .attr("from", "99000000000001@s.whatsapp.net")
            .attr("type", "text")
            .attr("id", "MSG-ENV-1")
            .attr("t", "1777415965")
            .attr("sts", "1777415965123456")
            .attr("verified_level", "unknown")
            .attr("verified_name", "12345")
            .attr("peer_recipient_pn", "559980000099@s.whatsapp.net")
            .build();
        let info = parse_message_info(&node.as_node_ref(), &own_pn, None).unwrap();

        assert_eq!(info.server_timestamp_us, Some(1777415965123456));
        assert_eq!(info.verified_level.as_deref(), Some("unknown"));
        assert_eq!(info.verified_name_serial, Some(12345));
        assert_eq!(
            info.peer_recipient_pn.as_ref().map(|j| j.user.as_str()),
            Some("559980000099")
        );
    }

    /// The `<verified_name>` child cert decodes into the business display
    /// name (WAWebHandleMsgParser reads the same child into
    /// `verifiedNameCert`; the name lives in the cert's details protobuf).
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn envelope_verified_name_cert_is_decoded() {
        use waproto::protobuf::Message;
        let details = {
            let mut proto = wa::verified_name_certificate::Details::default();
            proto.verified_name = Some("Fictitious Biz Ltd".into());
            proto.issuer = Some("smb:wa".into());
            proto.serial = Some(12345);
            proto
        };
        let cert = {
            let mut proto = wa::VerifiedNameCertificate::default();
            proto.details = Some(details.encode_to_vec());
            proto
        };
        let own_pn = Jid::from_str("559900000000@s.whatsapp.net").unwrap();
        let node = NodeBuilder::new("message")
            .attr("from", "99000000000001@s.whatsapp.net")
            .attr("type", "text")
            .attr("id", "MSG-VN-1")
            .attr("t", "1777415965")
            .attr("verified_name", "12345")
            .children([NodeBuilder::new("verified_name")
                .attr("v", "2")
                .bytes(cert.encode_to_vec())
                .build()])
            .build();

        let info = parse_message_info(&node.as_node_ref(), &own_pn, None).unwrap();

        let vn = info.verified_name.expect("cert must reach MessageInfo");
        assert_eq!(vn.name.as_deref(), Some("Fictitious Biz Ltd"));
        assert_eq!(vn.serial.as_deref(), Some("12345"));
        assert_eq!(vn.issuer.as_deref(), Some("smb:wa"));
        assert_eq!(info.verified_name_serial, Some(12345));
    }

    /// Undecodable cert bytes must not fail message parsing; the node is
    /// still surfaced, just without a decoded name.
    #[test]
    fn envelope_verified_name_bad_cert_does_not_fail_parse() {
        let own_pn = Jid::from_str("559900000000@s.whatsapp.net").unwrap();
        let node = NodeBuilder::new("message")
            .attr("from", "99000000000001@s.whatsapp.net")
            .attr("type", "text")
            .attr("id", "MSG-VN-2")
            .attr("t", "1777415965")
            .children([NodeBuilder::new("verified_name")
                .bytes(vec![0xff, 0x00, 0x13, 0x37])
                .build()])
            .build();

        let info = parse_message_info(&node.as_node_ref(), &own_pn, None).unwrap();

        let vn = info.verified_name.expect("node presence is surfaced");
        assert!(vn.name.is_none());
    }

    /// Envelope without any of the optional enrichment attrs leaves all
    /// four fields as `None`. Regression guard against accidentally
    /// defaulting them.
    #[test]
    fn envelope_enrichment_is_optional() {
        let own_pn = Jid::from_str("559900000000@s.whatsapp.net").unwrap();
        let node = NodeBuilder::new("message")
            .attr("from", "99000000000001@s.whatsapp.net")
            .attr("type", "text")
            .attr("id", "MSG-ENV-NONE")
            .attr("t", "1777415965")
            .build();
        let info = parse_message_info(&node.as_node_ref(), &own_pn, None).unwrap();

        assert!(info.server_timestamp_us.is_none());
        assert!(info.verified_level.is_none());
        assert!(info.verified_name.is_none());
        assert!(info.verified_name_serial.is_none());
        assert!(info.peer_recipient_pn.is_none());
    }

    /// `<meta content_type="add_on"/>` (reactions/edits) and
    /// `<meta appdata="default"/>` are captured on `MsgMetaInfo`.
    /// Real shape observed in production for reactions.
    #[test]
    fn meta_child_attrs_are_captured() {
        let own_pn = Jid::from_str("559900000000@s.whatsapp.net").unwrap();
        let node = NodeBuilder::new("message")
            .attr("from", "99000000000001@s.whatsapp.net")
            .attr("type", "reaction")
            .attr("id", "MSG-REACT-1")
            .attr("t", "1777415965")
            .children([NodeBuilder::new("meta")
                .attr("content_type", "add_on")
                .build()])
            .build();
        let info = parse_message_info(&node.as_node_ref(), &own_pn, None).unwrap();
        assert_eq!(info.meta().content_type.as_deref(), Some("add_on"));
        assert!(info.meta().appdata.is_none());
    }

    /// `<reporting><reporting_tag>{bytes}</reporting_tag>
    /// <reporting_token v="2">{bytes}</reporting_token></reporting>` shape
    /// from production. Tag may be 16 or 20 bytes; token usually 16.
    #[test]
    fn reporting_token_and_tag_are_captured() {
        let own_pn = Jid::from_str("559900000000@s.whatsapp.net").unwrap();
        let tag_bytes: Vec<u8> = (0..16).collect();
        let token_bytes: Vec<u8> = (16..32).collect();
        let node = NodeBuilder::new("message")
            .attr("from", "99000000000001@s.whatsapp.net")
            .attr("type", "text")
            .attr("id", "MSG-REP-1")
            .attr("t", "1777415965")
            .children([NodeBuilder::new("reporting")
                .children([
                    NodeBuilder::new("reporting_tag")
                        .bytes(tag_bytes.clone())
                        .build(),
                    NodeBuilder::new("reporting_token")
                        .attr("v", "2")
                        .bytes(token_bytes.clone())
                        .build(),
                ])
                .build()])
            .build();
        let info = parse_message_info(&node.as_node_ref(), &own_pn, None).unwrap();
        assert_eq!(
            info.meta().reporting_tag.as_deref(),
            Some(tag_bytes.as_slice())
        );
        assert_eq!(
            info.meta().reporting_token.as_deref(),
            Some(token_bytes.as_slice())
        );
        assert_eq!(info.meta().reporting_token_version, Some(2));
    }

    /// Missing `v` attr on `<reporting_token>` defaults the version to 1
    /// (matches WA Web `I()`: `c.maybeAttrInt("v") != null ? _ : 1`).
    #[test]
    fn reporting_token_missing_version_defaults_to_one() {
        let own_pn = Jid::from_str("559900000000@s.whatsapp.net").unwrap();
        let node = NodeBuilder::new("message")
            .attr("from", "99000000000001@s.whatsapp.net")
            .attr("type", "text")
            .attr("id", "MSG-REP-V")
            .attr("t", "1777415965")
            .children([NodeBuilder::new("reporting")
                .children([NodeBuilder::new("reporting_token")
                    .bytes(vec![0xAA; 16])
                    .build()])
                .build()])
            .build();
        let info = parse_message_info(&node.as_node_ref(), &own_pn, None).unwrap();
        assert_eq!(info.meta().reporting_token_version, Some(1));
    }

    /// `<reporting>` with ONLY `<reporting_tag>` (no token) is also valid
    /// in production; token fields stay `None`.
    #[test]
    fn reporting_tag_only_leaves_token_none() {
        let own_pn = Jid::from_str("559900000000@s.whatsapp.net").unwrap();
        let node = NodeBuilder::new("message")
            .attr("from", "99000000000001@s.whatsapp.net")
            .attr("type", "text")
            .attr("id", "MSG-REP-2")
            .attr("t", "1777415965")
            .children([NodeBuilder::new("reporting")
                .children([NodeBuilder::new("reporting_tag")
                    .bytes(vec![1u8; 16])
                    .build()])
                .build()])
            .build();
        let info = parse_message_info(&node.as_node_ref(), &own_pn, None).unwrap();
        assert!(info.meta().reporting_tag.is_some());
        assert!(info.meta().reporting_token.is_none());
        assert!(info.meta().reporting_token_version.is_none());
    }

    /// Message with no `<meta>` and no `<reporting>` leaves all the new
    /// `MsgMetaInfo` fields `None`.
    #[test]
    fn meta_and_reporting_absent_leaves_all_none() {
        let own_pn = Jid::from_str("559900000000@s.whatsapp.net").unwrap();
        let node = NodeBuilder::new("message")
            .attr("from", "99000000000001@s.whatsapp.net")
            .attr("type", "text")
            .attr("id", "MSG-PLAIN")
            .attr("t", "1777415965")
            .build();
        let info = parse_message_info(&node.as_node_ref(), &own_pn, None).unwrap();
        assert!(info.meta().content_type.is_none());
        assert!(info.meta().appdata.is_none());
        assert!(info.meta().reporting_tag.is_none());
        assert!(info.meta().reporting_token.is_none());
    }

    /// Symmetric branch: when `participant` is a LID, `sender_alt` must come
    /// from `participant_pn`. Pins the `Server::Lid`/`is_lid_family()` arm.
    #[test]
    fn status_broadcast_with_participant_pn_populates_sender_alt() {
        let own_pn = Jid::from_str("559900000000@s.whatsapp.net").unwrap();
        let own_lid = Jid::from_str("100000000000000@lid").unwrap();
        let pn_user = "559980000001";
        let lid_user = "100000012345678";
        let node = NodeBuilder::new("message")
            .attr("from", "status@broadcast")
            .attr("type", "media")
            .attr("id", "TEST_LID_FIRST_MSG_ID")
            .attr("t", "1777415965")
            .attr("participant", format!("{lid_user}@lid").as_str())
            .attr(
                "participant_pn",
                format!("{pn_user}@s.whatsapp.net").as_str(),
            )
            .build();

        let info = parse_message_info(&node.as_node_ref(), &own_pn, Some(&own_lid))
            .expect("parse_message_info should succeed for LID-addressed status");

        assert_eq!(info.source.sender.user, lid_user);
        assert_eq!(info.source.sender.server, wacore_binary::Server::Lid);
        let alt = info
            .source
            .sender_alt
            .as_ref()
            .expect("LID-addressed status broadcast must expose participant_pn as sender_alt");
        assert_eq!(alt.user, pn_user);
        assert_eq!(alt.server, wacore_binary::Server::Pn);
    }

    #[test]
    fn random_pad_len_is_uniform_1_to_16() {
        // WA Web / whatsmeow pad with rand%16 + 1; the value must always land
        // in 1..=16 (never 0, never >16). The old `& 0x0F` 0->15 remap could
        // never produce 16; assert 16 is reachable over many samples.
        let mut saw_16 = false;
        for _ in 0..5_000 {
            let p = MessageUtils::random_pad_len();
            assert!((1..=16).contains(&p), "pad len {p} out of 1..=16");
            saw_16 |= p == 16;
        }
        assert!(
            saw_16,
            "pad len 16 must be reachable (was unreachable before)"
        );
    }

    // Cross-impl phash parity vs whatsmeow (`base64.RawStdEncoding`) and WA Web
    // (`WABase64.encodeB64` = standard '+'/'/'). Inputs engineered so
    // sha256(adstrings)[..6] hits base64 index 62/63 — these are exactly the
    // bytes that URL-safe ('-'/'_') would have encoded differently from the
    // server. Pins our output to the standard alphabet the server expects.
    #[test]
    fn phash_crosscheck_vectors() {
        fn dev(user: &str, device: u16, server: wacore_binary::Server) -> Jid {
            Jid {
                user: user.into(),
                server,
                agent: 0,
                device,
                integrator: 0,
            }
        }

        let single = vec![dev("5511999999999", 3, wacore_binary::Server::Pn)];
        assert_eq!(
            single[0].to_phash_form_string(),
            "5511999999999.0:3@s.whatsapp.net"
        );
        let h_single = MessageUtils::participant_list_hash(&single).unwrap();

        let control = vec![dev("5511999999999", 0, wacore_binary::Server::Pn)];
        let h_control = MessageUtils::participant_list_hash(&control).unwrap();

        let multi = vec![
            dev("5511988887777", 14, wacore_binary::Server::Pn),
            dev("7469250125917", 21, wacore_binary::Server::Pn),
        ];
        let h_multi = MessageUtils::participant_list_hash(&multi).unwrap();

        eprintln!("RUST_PHASH single   = {h_single}");
        eprintln!("RUST_PHASH control  = {h_control}");
        eprintln!("RUST_PHASH multi    = {h_multi}");

        // Standard-base64 outputs (match whatsmeow + WA Web = the server).
        // `single` and `multi` carry a 62/63 byte, so they differ from the
        // old URL-safe output (`2:5s-YxCff` / `2:AAv_hwhn`); `control` has
        // neither, so it is unchanged across alphabets.
        assert_eq!(h_single, "2:5s+YxCff");
        assert_eq!(h_control, "2:RJWVxcMQ");
        assert_eq!(h_multi, "2:AAv/hwhn");
    }

    /// Locks the arena-sorted phash against the straightforward reference
    /// (one String per device, sorted, concatenated) over a mixed device set:
    /// unsorted input, duplicate JIDs, agents, multiple servers, and the
    /// prefix-ordering edge ("111" vs "1110" users) where a slice comparator
    /// bug would diverge from String ordering.
    #[test]
    fn phash_arena_matches_per_string_reference() {
        use sha2::{Digest, Sha256};

        fn dev(user: &str, agent: u8, device: u16, server: wacore_binary::Server) -> Jid {
            Jid {
                user: user.into(),
                server,
                agent,
                device,
                integrator: 0,
            }
        }

        let mut devices = vec![
            dev("5511999990000", 0, 14, wacore_binary::Server::Pn),
            dev("111", 0, 0, wacore_binary::Server::Pn),
            dev("1110", 0, 0, wacore_binary::Server::Pn),
            dev("100000000000001", 2, 3, wacore_binary::Server::Lid),
            dev("5511999990000", 0, 14, wacore_binary::Server::Pn),
            dev("5511888880000", 1, 0, wacore_binary::Server::Hosted),
            dev("999", 0, 65535, wacore_binary::Server::Bot),
        ];

        let mut reference: Vec<String> = devices.iter().map(|j| j.to_phash_form_string()).collect();
        reference.sort_unstable();
        let mut hasher = Sha256::new();
        for jid in &reference {
            hasher.update(jid.as_bytes());
        }
        let digest = hasher.finalize();
        let mut expected = String::with_capacity(10);
        expected.push_str("2:");
        use base64::Engine as _;
        base64::prelude::BASE64_STANDARD_NO_PAD.encode_string(&digest[..6], &mut expected);

        assert_eq!(
            MessageUtils::participant_list_hash(&devices).unwrap(),
            expected
        );
        assert_eq!(
            MessageUtils::participant_list_hash(devices.as_slice()).unwrap(),
            expected
        );
        assert_eq!(
            MessageUtils::participant_list_hash(devices.iter().rev()).unwrap(),
            expected
        );
        devices.sort_by_cached_key(Jid::to_phash_form_string);
        assert_eq!(
            MessageUtils::participant_list_hash(&devices).unwrap(),
            expected
        );
        devices.rotate_left(2);
        assert_eq!(
            MessageUtils::participant_list_hash(&devices).unwrap(),
            expected
        );
        assert_eq!(
            MessageUtils::participant_list_hash(std::iter::empty()).unwrap(),
            "2:47DEQpj8"
        );
    }

    // #6 — validate_bcl_hash accepts the matching phashV2 and rejects a tampered
    // one (the WA Web validateBclHash check on device-sent broadcasts).
    #[test]
    fn validate_bcl_hash_matches_and_rejects() {
        let participants = vec![
            Jid::from_str("100000000000001@lid").unwrap(),
            Jid::from_str("100000000000002@lid").unwrap(),
        ];
        let good = MessageUtils::participant_list_hash(&participants).unwrap();
        assert!(MessageUtils::validate_bcl_hash(&participants, &good));
        assert!(!MessageUtils::validate_bcl_hash(&participants, "2:wrongxx"));
    }

    // #6 — broadcast/status stanzas expose <participants><to jid> as
    // `bcl_participants` (for the device-sent phash check).
    #[test]
    fn broadcast_populates_bcl_participants() {
        let own_pn = Jid::from_str("559900000000@s.whatsapp.net").unwrap();
        let node = NodeBuilder::new("message")
            .attr("from", "status@broadcast")
            .attr("type", "media")
            .attr("id", "BCL-1")
            .attr("t", "1777415965")
            .attr("participant", "559980000001@s.whatsapp.net")
            .children([NodeBuilder::new("participants")
                .children([
                    NodeBuilder::new("to")
                        .attr("jid", "100000000000001@lid")
                        .build(),
                    NodeBuilder::new("to")
                        .attr("jid", "100000000000002@lid")
                        .build(),
                ])
                .build()])
            .build();
        let info = parse_message_info(&node.as_node_ref(), &own_pn, None).unwrap();
        assert_eq!(info.bcl_participants.len(), 2);
    }

    // #6 — a group's <participants> is the device fanout, NOT a bcl, so it must
    // not feed the bcl hash check.
    #[test]
    fn group_participants_do_not_populate_bcl() {
        let own_pn = Jid::from_str("559900000000@s.whatsapp.net").unwrap();
        let node = NodeBuilder::new("message")
            .attr("from", "120363000000000001@g.us")
            .attr("participant", "559980000001@s.whatsapp.net")
            .attr("type", "text")
            .attr("id", "G-1")
            .attr("t", "1777415965")
            .children([NodeBuilder::new("participants")
                .children([NodeBuilder::new("to")
                    .attr("jid", "559980000002:3@s.whatsapp.net")
                    .build()])
                .build()])
            .build();
        let info = parse_message_info(&node.as_node_ref(), &own_pn, None).unwrap();
        assert!(
            info.bcl_participants.is_empty(),
            "group fanout participants are not a bcl"
        );
    }

    fn envelope(stanza_type: Option<&str>) -> wacore_binary::Node {
        let mut builder = NodeBuilder::new("message")
            .attr("from", "559980000001@s.whatsapp.net")
            .attr("id", "MSG-TYPE-1")
            .attr("t", "1777415965");
        if let Some(stanza_type) = stanza_type {
            builder = builder.attr("type", stanza_type);
        }
        builder.build()
    }

    fn parse(node: &wacore_binary::Node) -> crate::types::message::MessageInfo {
        let own_pn = Jid::from_str("559900000000@s.whatsapp.net").unwrap();
        parse_message_info(&node.as_node_ref(), &own_pn, None).expect("envelope should parse")
    }

    /// Every variant of the envelope type has to survive a wire round trip.
    /// Written as an exhaustive match so a variant added without a `#[wire]`
    /// mapping fails to compile rather than silently parsing as `Unknown`.
    #[test]
    fn every_envelope_type_round_trips_through_the_wire() {
        use crate::types::message::StanzaMessageType as T;
        let all = [
            T::Text,
            T::Media,
            T::MediaNotify,
            T::Pay,
            T::Poll,
            T::Reaction,
            T::Event,
            T::Unknown("sticker_pack_share".to_owned()),
        ];
        for variant in &all {
            // Exhaustive on purpose: a new variant lands here first.
            let expected_wire = match variant {
                T::Text => "text",
                T::Media => "media",
                T::MediaNotify => "medianotify",
                T::Pay => "pay",
                T::Poll => "poll",
                T::Reaction => "reaction",
                T::Event => "event",
                T::Unknown(raw) => raw.as_str(),
            };
            assert_eq!(variant.as_str(), expected_wire);
            assert_eq!(
                parse(&envelope(Some(expected_wire))).r#type.as_ref(),
                Some(variant),
                "envelope type {expected_wire} did not round trip"
            );
        }
    }

    /// The official parser rejects both of these; this one keeps the stanza and
    /// distinguishes them, so neither collapses into the other or into `text`.
    #[test]
    fn absent_and_unknown_envelope_types_stay_distinguishable() {
        use crate::types::message::StanzaMessageType as T;
        assert_eq!(parse(&envelope(None)).r#type, None);
        assert_eq!(
            parse(&envelope(Some("newsletter_admin_invite"))).r#type,
            Some(T::Unknown("newsletter_admin_invite".to_owned()))
        );
    }

    #[test]
    fn polltype_is_read_only_on_a_poll_envelope() {
        use crate::types::message::{PollType, StanzaMessageType as T};
        let with_meta = |stanza_type: &str| {
            let node = NodeBuilder::new("message")
                .attr("from", "559980000001@s.whatsapp.net")
                .attr("id", "MSG-POLL-1")
                .attr("t", "1777415965")
                .attr("type", stanza_type)
                .children([NodeBuilder::new("meta").attr("polltype", "vote").build()])
                .build();
            parse(&node)
        };

        let poll = with_meta("poll");
        assert_eq!(poll.r#type, Some(T::Poll));
        assert_eq!(poll.meta().poll_type, Some(PollType::Vote));

        let text = with_meta("text");
        assert_eq!(text.r#type, Some(T::Text));
        assert_eq!(
            text.meta().poll_type,
            None,
            "polltype belongs to poll envelopes only"
        );
    }

    /// `attrEnumOrNullIfUnknown` upstream: a poll stage this build does not
    /// model is dropped, not preserved as raw text.
    #[test]
    fn unknown_polltype_parses_as_absent() {
        let node = NodeBuilder::new("message")
            .attr("from", "559980000001@s.whatsapp.net")
            .attr("id", "MSG-POLL-2")
            .attr("t", "1777415965")
            .attr("type", "poll")
            .children([NodeBuilder::new("meta")
                .attr("polltype", "retraction")
                .build()])
            .build();
        assert_eq!(parse(&node).meta().poll_type, None);
    }

    #[test]
    fn meta_thread_attributes_reach_message_info() {
        let node = NodeBuilder::new("message")
            .attr("from", "120363000000000001@g.us")
            .attr("participant", "559980000001@s.whatsapp.net")
            .attr("id", "MSG-THREAD-1")
            .attr("t", "1777415965")
            .attr("type", "text")
            .children([NodeBuilder::new("meta")
                .attr("thread_msg_id", "PARENT-1")
                .attr("thread_msg_sender_jid", "559980000002@s.whatsapp.net")
                .build()])
            .build();
        let info = parse(&node);
        assert_eq!(info.meta().thread_message_id.as_deref(), Some("PARENT-1"));
        assert_eq!(
            info.meta()
                .thread_message_sender_jid
                .as_ref()
                .map(|jid| jid.user.as_str()),
            Some("559980000002")
        );
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod device_sent_tests {

    /// The DSM field writes its length before its bytes, so a `Jid` that
    /// measures itself differently than it renders would emit a length prefix
    /// that disagrees with the payload: the peer would then read the next field
    /// from the wrong offset and the whole message would be garbage.
    #[test]
    fn a_jid_measures_itself_exactly_as_it_renders() {
        use wacore_binary::jid::Jid;

        let cases = [
            "5511987650001@s.whatsapp.net",
            "5511987650001:5@s.whatsapp.net",
            "5511987650001.2:5@s.whatsapp.net",
            "120363021033254949@g.us",
            "100000012345678:25@lid",
            "867051314767696:0@bot",
            "status@broadcast",
            "ẞünïcodé-ñ@s.whatsapp.net",
        ];

        for case in cases {
            let jid: Jid = case.parse().unwrap_or_else(|e| panic!("parse {case}: {e}"));
            let mut written = Vec::new();
            jid.write_into(&mut written);

            assert_eq!(
                jid.encoded_len(),
                written.len(),
                "{case}: the counted length must equal the bytes written"
            );
            assert_eq!(
                written,
                jid.to_string().into_bytes(),
                "{case}: writing directly must match rendering through a String"
            );
        }
    }

    /// The two spellings of the same destination must produce identical wire
    /// bytes, since one of them is what actually goes out now.
    #[test]
    fn naming_the_destination_by_jid_matches_naming_it_by_string() {
        use wacore_binary::jid::Jid;

        let jid: Jid = "5511987650001:5@s.whatsapp.net".parse().expect("parse");
        let message = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("destination check".to_string());
            proto
        };
        let content = waproto::codec::message_to_vec(&message);

        let by_string =
            MessageUtils::dm_plaintexts_from_encoded(&content, None, jid.to_string().as_str());
        let by_jid = MessageUtils::dm_plaintexts_from_encoded(&content, None, &jid);

        // Padding is random, so compare the unpadded prefix: everything the DSM
        // field contributes lands before it.
        let prefix = by_jid.own_devices.len().min(by_string.own_devices.len()) - 16;
        assert_eq!(
            by_jid.own_devices.as_slice()[..prefix],
            by_string.own_devices.as_slice()[..prefix],
            "the DSM bytes must not depend on how the destination was named"
        );
    }

    /// The generic parameter does not deref-coerce, so every wrapper a caller
    /// may hold its destination in has to be named by an implementation. This
    /// is a compile-time check as much as a runtime one: a wrapper missing from
    /// the list fails to build here rather than in a downstream crate.
    #[test]
    fn every_string_wrapper_names_the_same_destination() {
        use std::borrow::Cow;
        use std::rc::Rc;
        use std::sync::Arc;

        let message = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("wrapper check".to_string());
            proto
        };
        let content = waproto::codec::message_to_vec(&message);
        let dest = "5511987650001:5@s.whatsapp.net";

        let mut owned = dest.to_string();
        let boxed: Box<str> = dest.into();
        let rc: Rc<str> = dest.into();
        let arc: Arc<str> = dest.into();
        let cow: Cow<'_, str> = Cow::Borrowed(dest);
        let mut owned_mut = dest.to_string();

        let reference = MessageUtils::dm_plaintexts_from_encoded(&content, None, dest);
        let prefix = reference.own_devices.len() - 16;

        // A mutable destination coerced to `&str` before this trait existed, so
        // both forms have to keep working; `&mut str` is reached through the
        // owned string it borrows from.
        let by_mut_string =
            MessageUtils::dm_plaintexts_from_encoded(&content, None, &mut owned_mut);
        let by_mut_str =
            MessageUtils::dm_plaintexts_from_encoded(&content, None, &mut *owned.as_mut_str());

        // Through `encode_dm_plaintexts` specifically: it is the entry point
        // that carried a `Copy` bound, which no `&mut` destination satisfies.
        let by_mut_through_encode =
            MessageUtils::encode_dm_plaintexts(&message, None, &mut owned_mut);

        // Nested references coerced too, and a finite list of implementations
        // could never cover every depth. These pin that the blanket ones do, so
        // the extra borrows clippy offers to remove are the whole point here.
        #[allow(
            clippy::needless_borrows_for_generic_args,
            reason = "the nested reference is what this asserts is accepted"
        )]
        let (by_double, by_triple, by_ref_to_owned) = (
            MessageUtils::dm_plaintexts_from_encoded(&content, None, &dest),
            MessageUtils::dm_plaintexts_from_encoded(&content, None, &&dest),
            MessageUtils::dm_plaintexts_from_encoded(&content, None, &&owned),
        );

        for (name, produced) in [
            ("&&str", by_double),
            ("&&&str", by_triple),
            ("&&String", by_ref_to_owned),
            ("&mut String", by_mut_string),
            ("&mut str", by_mut_str),
            (
                "&mut String via encode_dm_plaintexts",
                by_mut_through_encode,
            ),
            (
                "String",
                MessageUtils::dm_plaintexts_from_encoded(&content, None, &owned),
            ),
            (
                "Box<str>",
                MessageUtils::dm_plaintexts_from_encoded(&content, None, &boxed),
            ),
            (
                "Rc<str>",
                MessageUtils::dm_plaintexts_from_encoded(&content, None, &rc),
            ),
            (
                "Arc<str>",
                MessageUtils::dm_plaintexts_from_encoded(&content, None, &arc),
            ),
            (
                "Cow<str>",
                MessageUtils::dm_plaintexts_from_encoded(&content, None, &cow),
            ),
        ] {
            assert_eq!(
                produced.own_devices.as_slice()[..prefix],
                reference.own_devices.as_slice()[..prefix],
                "a destination held in {name} must name itself exactly as &str does"
            );
        }
    }
    use super::*;

    fn msg_with_secret(secret: &crate::types::message_secret::MessageSecret) -> wa::Message {
        {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto.message_context_info = {
                let mut proto = wa::MessageContextInfo::default();
                proto.message_secret = Some(secret.as_bytes().to_vec());
                proto
            }
            .into();
            proto
        }
    }

    #[test]
    fn wrap_hoists_context_to_outer_on_wire() {
        let secret = crate::types::message_secret::MessageSecret::from_bytes([7u8; 32]);
        let wrapped = wrap_device_sent(msg_with_secret(&secret), "1@s.whatsapp.net".into());

        let bytes = wrapped.encode_to_vec();
        let decoded = wa::Message::decode_from_slice(bytes.as_slice()).unwrap();

        assert_eq!(
            decoded
                .message_context_info
                .as_option()
                .and_then(|c| c.message_secret.as_deref()),
            Some(secret.as_bytes().as_slice())
        );
        let inner = decoded
            .device_sent_message
            .as_option()
            .unwrap()
            .message
            .as_option()
            .unwrap();
        assert!(inner.message_context_info.is_unset());
        assert_eq!(inner.conversation.as_deref(), Some("hi"));
    }

    #[test]
    fn wrap_without_context_leaves_outer_empty() {
        let inner = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };
        let wrapped = wrap_device_sent(inner, "1@s.whatsapp.net".into());

        assert!(wrapped.message_context_info.is_unset());
        let dsm = wrapped.device_sent_message.as_option().unwrap();
        assert_eq!(dsm.destination_jid.as_deref(), Some("1@s.whatsapp.net"));
        assert!(
            dsm.message
                .as_option()
                .unwrap()
                .message_context_info
                .is_unset()
        );
    }

    #[test]
    fn wrap_then_unwrap_preserves_non_secret_context_fields() {
        let inner = {
            let mut proto = wa::Message::default();
            proto.message_context_info = {
                let mut proto = wa::MessageContextInfo::default();
                proto.message_add_on_duration_in_secs = Some(604800);
                proto
            }
            .into();
            proto
        };
        let unwrapped = unwrap_device_sent(wrap_device_sent(inner, "1@s.whatsapp.net".into()));
        assert_eq!(
            unwrapped
                .message_context_info
                .as_option()
                .and_then(|c| c.message_add_on_duration_in_secs),
            Some(604800)
        );
    }

    #[test]
    fn wrap_then_unwrap_round_trips_secret() {
        let secret = crate::types::message_secret::MessageSecret::from_bytes([9u8; 32]);
        let wrapped = wrap_device_sent(msg_with_secret(&secret), "1@s.whatsapp.net".into());
        let unwrapped = unwrap_device_sent(wrapped);

        assert_eq!(unwrapped.conversation.as_deref(), Some("hi"));
        assert_eq!(
            unwrapped
                .message_context_info
                .as_option()
                .and_then(|c| c.message_secret.as_deref()),
            Some(secret.as_bytes().as_slice())
        );
    }

    // Unpad (v2) and decode a padded plaintext.
    fn decode_padded(b: &[u8]) -> wa::Message {
        wa::Message::decode_from_slice(MessageUtils::unpad_message_ref(b, 2).unwrap()).unwrap()
    }

    /// The spliced plaintexts must decode to exactly what the prost-based path
    /// produces: recipient == encode(message), own_devices == encode(wrap_device_sent).
    /// `extra` is `None` here (no reporting context); the with-context cases are
    /// covered by `splice_with_reporting_context_matches_prepare`.
    fn assert_splice_matches(message: wa::Message, dest: &str) {
        let recipient_old = decode_padded(&MessageUtils::encode_and_pad(&message));
        let dsm_old = decode_padded(&MessageUtils::encode_and_pad(&wrap_device_sent(
            message.clone(),
            dest.to_string(),
        )));

        let DmPlaintexts {
            recipient,
            own_devices,
        } = MessageUtils::encode_dm_plaintexts(&message, None, dest);

        assert_eq!(
            decode_padded(recipient.as_slice()),
            recipient_old,
            "recipient mismatch"
        );
        assert_eq!(
            decode_padded(own_devices.as_slice()),
            dsm_old,
            "own-device DSM mismatch"
        );
    }

    #[test]
    fn splice_matches_prost_across_message_shapes() {
        let dest = "5511999998888:3@s.whatsapp.net";

        // plain conversation text
        assert_splice_matches(
            {
                let mut proto = wa::Message::default();
                proto.conversation = Some("ping".into());
                proto
            },
            dest,
        );
        // unicode + long text (multi-byte content, larger than one varint length)
        assert_splice_matches(
            {
                let mut proto = wa::Message::default();
                proto.conversation = Some("héllo 🚀 ".repeat(500));
                proto
            },
            dest,
        );
        // with message_context_info (reporting-token path: secret hoisted to wrapper)
        assert_splice_matches(
            msg_with_secret(&crate::types::message_secret::MessageSecret::from_bytes(
                [42u8; 32],
            )),
            dest,
        );
        // extended text + nested context_info (forwarded) AND top-level mci
        assert_splice_matches(
            {
                let mut proto = wa::Message::default();
                proto.extended_text_message = {
                    let mut proto = wa::message::ExtendedTextMessage::default();
                    proto.text = Some("quoted".into());
                    proto.context_info = {
                        let mut proto = wa::ContextInfo::default();
                        proto.is_forwarded = Some(true);
                        proto
                    }
                    .into();
                    proto
                }
                .into();
                proto.message_context_info = {
                    let mut proto = wa::MessageContextInfo::default();
                    proto.message_secret = Some(vec![1, 2, 3, 4]);
                    proto
                }
                .into();
                proto
            },
            dest,
        );
        // media message (refs/keys), no mci
        assert_splice_matches(
            {
                let mut proto = wa::Message::default();
                proto.image_message = {
                    let mut proto = wa::message::ImageMessage::default();
                    proto.url = Some("https://mmg.example/abc".into());
                    proto.media_key = Some(vec![9u8; 32]);
                    proto.file_sha256 = Some(vec![8u8; 32]);
                    proto.mimetype = Some("image/jpeg".into());
                    proto
                }
                .into();
                proto
            },
            dest,
        );
        // empty message (no content, no mci)
        assert_splice_matches(wa::Message::default(), dest);
        // mci-only (no content body)
        assert_splice_matches(
            {
                let mut proto = wa::Message::default();
                proto.message_context_info = {
                    let mut proto = wa::MessageContextInfo::default();
                    proto.message_secret = Some(vec![7u8; 32]);
                    proto
                }
                .into();
                proto
            },
            dest,
        );
        // empty destination_jid (degenerate but must still match)
        assert_splice_matches(
            {
                let mut proto = wa::Message::default();
                proto.conversation = Some("x".into());
                proto
            },
            "",
        );
    }

    /// Pin the spliced field numbers to the generated schema: encode a probe
    /// with only the relevant field set and read the first protobuf key. If the
    /// .proto ever renumbers one of these fields, the generated tags change and this fails
    /// with a precise message, so the hand-written framing cannot silently drift.
    #[test]
    fn splice_tags_match_generated_schema() {
        fn first_field_number(mut bytes: &[u8]) -> u32 {
            waproto::protobuf::encoding::Tag::decode(&mut bytes)
                .expect("probe should start with a valid protobuf tag")
                .field_number()
        }

        let outer_dsm = {
            let mut proto = wa::Message::default();
            proto.device_sent_message = wa::message::DeviceSentMessage::default().into();
            proto
        };
        assert_eq!(
            first_field_number(&outer_dsm.encode_to_vec()),
            TAG_DEVICE_SENT_MESSAGE,
            "Message.device_sent_message tag drifted from the .proto"
        );

        let outer_mci = {
            let mut proto = wa::Message::default();
            proto.message_context_info = wa::MessageContextInfo::default().into();
            proto
        };
        assert_eq!(
            first_field_number(&outer_mci.encode_to_vec()),
            TAG_MESSAGE_CONTEXT_INFO,
            "Message.message_context_info tag drifted from the .proto"
        );

        let dsm_dest = {
            let mut proto = wa::message::DeviceSentMessage::default();
            proto.destination_jid = Some("x".into());
            proto
        };
        assert_eq!(
            first_field_number(&dsm_dest.encode_to_vec()),
            TAG_DSM_DESTINATION_JID,
            "DeviceSentMessage.destination_jid tag drifted from the .proto"
        );

        let dsm_msg = {
            let mut proto = wa::message::DeviceSentMessage::default();
            proto.message = wa::Message::default().into();
            proto
        };
        assert_eq!(
            first_field_number(&dsm_msg.encode_to_vec()),
            TAG_DSM_MESSAGE,
            "DeviceSentMessage.message tag drifted from the .proto"
        );
    }

    /// The hand-framed SKDM wrapper must be byte-identical to encoding the
    /// equivalent `wa::Message` — same tags, same nested lengths, same order —
    /// once the pads are stripped. `to_jid` is a `Jid` here, so the
    /// `DsmDestination` render is compared against `Jid::to_string` too.
    #[test]
    fn skdm_wrapper_framing_matches_message_encode() {
        use std::str::FromStr as _;

        let axolotl = vec![0x33u8; 197];
        for group in [
            "120363000000000001@g.us",
            "120363000000000001@lid",
            "5511999998888-1600000000@g.us",
        ] {
            let jid = wacore_binary::jid::Jid::from_str(group).expect("valid group jid");

            let reference = {
                let mut proto = wa::Message::default();
                proto.sender_key_distribution_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::SenderKeyDistributionMessage::default();
                    proto.group_id = Some(jid.to_string());
                    proto.axolotl_sender_key_distribution_message = Some(axolotl.clone());
                    proto
                });
                proto
            };

            let framed = MessageUtils::encode_and_pad_skdm_wrapper(&jid, &axolotl);
            assert_eq!(
                MessageUtils::unpad_message_ref(&framed, 2).unwrap(),
                reference.encode_to_vec(),
                "hand-framed SKDM wrapper drifted from the schema encode for {group}"
            );

            // And it still decodes back into the same message.
            let decoded = decode_padded(&framed);
            let skdm = decoded
                .sender_key_distribution_message
                .as_option()
                .expect("wrapper carries the SKDM field");
            assert_eq!(skdm.group_id.as_deref(), Some(group));
            assert_eq!(
                skdm.axolotl_sender_key_distribution_message.as_deref(),
                Some(axolotl.as_slice())
            );
        }
    }

    /// Same drift guard as `splice_tags_match_generated_schema`, for the three
    /// field numbers the SKDM wrapper frames by hand.
    #[test]
    fn skdm_wrapper_tags_match_generated_schema() {
        fn first_field_number(mut bytes: &[u8]) -> u32 {
            waproto::protobuf::encoding::Tag::decode(&mut bytes)
                .expect("probe should start with a valid protobuf tag")
                .field_number()
        }

        let outer = {
            let mut proto = wa::Message::default();
            proto.sender_key_distribution_message =
                wa::message::SenderKeyDistributionMessage::default().into();
            proto
        };
        assert_eq!(
            first_field_number(&outer.encode_to_vec()),
            TAG_SENDER_KEY_DISTRIBUTION_MESSAGE,
            "Message.sender_key_distribution_message tag drifted from the .proto"
        );

        let group = {
            let mut proto = wa::message::SenderKeyDistributionMessage::default();
            proto.group_id = Some("x".into());
            proto
        };
        assert_eq!(
            first_field_number(&group.encode_to_vec()),
            TAG_SKDM_GROUP_ID,
            "SenderKeyDistributionMessage.group_id tag drifted from the .proto"
        );

        let axolotl = {
            let mut proto = wa::message::SenderKeyDistributionMessage::default();
            proto.axolotl_sender_key_distribution_message = Some(vec![1]);
            proto
        };
        assert_eq!(
            first_field_number(&axolotl.encode_to_vec()),
            TAG_SKDM_AXOLOTL,
            "SenderKeyDistributionMessage.axolotl_... tag drifted from the .proto"
        );
    }

    /// Message shapes exercising both encode-with-context paths: no embedded mci
    /// (common, no clone) and an embedded mci carrying a non-reporting field that
    /// must survive the merge while message_secret is overwritten (rare, clone).
    fn context_test_shapes() -> Vec<wa::Message> {
        vec![
            {
                let mut proto = wa::Message::default();
                proto.conversation = Some("ping".into());
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.conversation = Some("poll".into());
                proto.message_context_info = {
                    let mut proto = wa::MessageContextInfo::default(); // preserved by the merge

                    proto.message_add_on_duration_in_secs = Some(604800); // overwritten by the reporting context

                    proto.message_secret = Some(vec![1u8; 32]);
                    proto
                }
                .into();
                proto
            },
        ]
    }

    /// The reporting context the send path injects (message_secret +
    /// reporting_token_version), matching `prepare_message_with_context`.
    fn reporting_context(
        secret: &crate::types::message_secret::MessageSecret,
    ) -> wa::MessageContextInfo {
        {
            let mut proto = wa::MessageContextInfo::default();
            proto.message_secret = Some(secret.as_bytes().to_vec());
            proto.reporting_token_version = Some(crate::reporting_token::REPORTING_TOKEN_VERSION);
            proto
        }
    }

    /// `encode_dm_plaintexts(&msg, Some(reporting_ctx), dest)` must decode to exactly
    /// what the old clone-based path produced: `prepare_message_with_context(msg, secret)`
    /// then prost `encode_and_pad` (recipient) / `encode_and_pad(wrap_device_sent(..))`
    /// (own devices). The real `prepare_message_with_context` is the oracle, so the merge
    /// semantics (existing fields kept, message_secret + version overwritten) are pinned.
    #[test]
    fn splice_with_reporting_context_matches_prepare() {
        let dest = "5511999998888:3@s.whatsapp.net";
        let secret = crate::types::message_secret::MessageSecret::from_bytes([0x5Au8; 32]);
        let extra = reporting_context(&secret);

        for message in context_test_shapes() {
            let reference = crate::reporting_token::prepare_message_with_context(&message, &secret);
            let recipient_ref = decode_padded(&MessageUtils::encode_and_pad(&reference));
            let dsm_ref = decode_padded(&MessageUtils::encode_and_pad(&wrap_device_sent(
                reference.clone(),
                dest.to_string(),
            )));

            let DmPlaintexts {
                recipient,
                own_devices,
            } = MessageUtils::encode_dm_plaintexts(&message, Some(&extra), dest);

            assert_eq!(
                decode_padded(recipient.as_slice()),
                recipient_ref,
                "recipient mismatch for {message:?}"
            );
            assert_eq!(
                decode_padded(own_devices.as_slice()),
                dsm_ref,
                "own-device DSM mismatch for {message:?}"
            );
        }
    }

    /// `prepare_dm_stanza` skips the DeviceSentMessage buffer (and its destination-jid
    /// stringify) when there are no own companion devices, encoding the recipient via
    /// `encode_and_pad_with_context` instead of `encode_dm_plaintexts`. That swap is only
    /// sound while both agree on the recipient bytes for messages without a top-level
    /// `message_context_info` — exactly the gate `prepare_dm_stanza` uses. Pin that
    /// agreement (with and without a reporting context) so a change to either encoder
    /// can't silently corrupt the no-own-device send path.
    #[test]
    fn recipient_only_encode_matches_dm_recipient_without_top_level_mci() {
        let dest = "5511999998888:3@s.whatsapp.net";
        let reporting_ctx = reporting_context(
            &crate::types::message_secret::MessageSecret::from_bytes([0x5Au8; 32]),
        );

        let shapes = [
            {
                let mut proto = wa::Message::default();
                proto.conversation = Some("ping".into());
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.image_message = {
                    let mut proto = wa::message::ImageMessage::default();
                    proto.url = Some("https://mmg.example/abc".into());
                    proto.media_key = Some(vec![9u8; 32]);
                    proto
                }
                .into();
                proto
            },
        ];

        for message in shapes {
            assert!(
                message.message_context_info.is_unset(),
                "fast path only applies to messages without a top-level mci"
            );
            for extra in [None, Some(&reporting_ctx)] {
                let recipient_only = MessageUtils::encode_and_pad_with_context(&message, extra);
                let dm_recipient =
                    MessageUtils::encode_dm_plaintexts(&message, extra, dest).recipient;
                assert_eq!(
                    decode_padded(&recipient_only),
                    decode_padded(dm_recipient.as_slice()),
                    "recipient-only encode diverged from encode_dm_plaintexts ({message:?}, extra={extra:?})"
                );
            }
        }
    }

    /// The `_from_encoded` encoders let the DM send path reuse the single message encode
    /// it also feeds to the reporting token. They must produce byte-identical wire output
    /// (modulo random padding) to re-encoding the message via `encode_and_pad_with_context`
    /// / `encode_dm_plaintexts`, or the shared-encode send path would corrupt the payload.
    /// Their precondition is a message with no top-level mci, so only those shapes apply.
    #[test]
    fn from_encoded_encoders_match_reencoding_without_top_level_mci() {
        let dest = "5511999998888:3@s.whatsapp.net";
        let reporting_ctx = reporting_context(
            &crate::types::message_secret::MessageSecret::from_bytes([0x5Au8; 32]),
        );

        let unpad = |b: &[u8]| MessageUtils::unpad_message_ref(b, 2).unwrap().to_vec();

        let shapes = [
            {
                let mut proto = wa::Message::default();
                proto.conversation = Some("ping".into());
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.conversation = Some("héllo 🚀 ".repeat(500));
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.image_message = {
                    let mut proto = wa::message::ImageMessage::default();
                    proto.url = Some("https://mmg.example/abc".into());
                    proto.media_key = Some(vec![9u8; 32]);
                    proto
                }
                .into();
                proto
            },
        ];

        for message in shapes {
            assert!(
                message.message_context_info.is_unset(),
                "the _from_encoded path only applies to messages without a top-level mci"
            );
            let content = message.encode_to_vec();
            for extra in [None, Some(&reporting_ctx)] {
                assert_eq!(
                    unpad(&MessageUtils::pad_with_context_from_encoded(
                        &content, extra
                    )),
                    unpad(&MessageUtils::encode_and_pad_with_context(&message, extra)),
                    "pad_with_context_from_encoded diverged ({message:?}, extra={extra:?})"
                );

                let from_encoded = MessageUtils::dm_plaintexts_from_encoded(&content, extra, dest);
                let reencoded = MessageUtils::encode_dm_plaintexts(&message, extra, dest);
                assert_eq!(
                    unpad(from_encoded.recipient.as_slice()),
                    unpad(reencoded.recipient.as_slice()),
                    "dm_plaintexts_from_encoded recipient diverged ({message:?}, extra={extra:?})"
                );
                assert_eq!(
                    unpad(from_encoded.own_devices.as_slice()),
                    unpad(reencoded.own_devices.as_slice()),
                    "dm_plaintexts_from_encoded own_devices diverged ({message:?}, extra={extra:?})"
                );
            }
        }
    }

    /// `encode_and_pad_with_context` (the group path) with a reporting context must
    /// decode to `prepare_message_with_context(msg, secret)` encoded by prost; with
    /// `None` it must equal plain `encode_and_pad`.
    #[test]
    fn group_encode_with_context_matches_prepare() {
        let secret = crate::types::message_secret::MessageSecret::from_bytes([0x33u8; 32]);
        let extra = reporting_context(&secret);

        for message in context_test_shapes() {
            let reference = crate::reporting_token::prepare_message_with_context(&message, &secret);
            let ref_decoded = decode_padded(&MessageUtils::encode_and_pad(&reference));
            let got = decode_padded(&MessageUtils::encode_and_pad_with_context(
                &message,
                Some(&extra),
            ));
            assert_eq!(got, ref_decoded, "group encode-with-context mismatch");
        }

        let plain = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("x".into());
            proto
        };
        assert_eq!(
            decode_padded(&MessageUtils::encode_and_pad_with_context(&plain, None)),
            decode_padded(&MessageUtils::encode_and_pad(&plain)),
            "encode_and_pad_with_context(None) must equal encode_and_pad"
        );
    }

    #[test]
    fn encode_own_device_wire_bytes_matches_wrap_device_sent_and_reuses_pre_encoded() {
        let dest_jid: wacore_binary::jid::Jid = "15550000020@s.whatsapp.net".parse().unwrap();

        let plain = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("retry wire bytes".into());
            proto
        };
        let encoded_plain = waproto::codec::message_to_vec(&plain);
        let wire_fresh = MessageUtils::encode_own_device_wire_bytes(&plain, None, &dest_jid);
        let wire_reused =
            MessageUtils::encode_own_device_wire_bytes(&plain, Some(&encoded_plain), &dest_jid);
        assert_eq!(wire_fresh, wire_reused);

        let decoded_plain = waproto::codec::message_decode(&wire_fresh).unwrap();
        let dsm = decoded_plain
            .device_sent_message
            .as_option()
            .expect("plain retry wire bytes must wrap in DeviceSentMessage");
        assert_eq!(
            dsm.destination_jid.as_deref(),
            Some("15550000020@s.whatsapp.net")
        );
        assert_eq!(
            dsm.message
                .as_option()
                .and_then(|m| m.conversation.as_deref()),
            Some("retry wire bytes")
        );

        let mut with_mci = plain.clone();
        with_mci.message_context_info = {
            let mut ctx = wa::MessageContextInfo::default();
            ctx.message_secret = Some(vec![0x11; 32]);
            waproto::protobuf::MessageField::some(ctx)
        };
        let stale_pre_encoded = waproto::codec::message_to_vec(&with_mci);
        let wire_mci = MessageUtils::encode_own_device_wire_bytes(
            &with_mci,
            Some(&stale_pre_encoded),
            &dest_jid,
        );
        let decoded_mci = waproto::codec::message_decode(&wire_mci).unwrap();
        assert_eq!(
            decoded_mci
                .message_context_info
                .as_option()
                .and_then(|c| c.message_secret.as_deref()),
            Some([0x11u8; 32].as_slice()),
            "message_context_info must be hoisted onto the outer message"
        );
        let inner_mci = decoded_mci
            .device_sent_message
            .as_option()
            .expect("wrapped message")
            .message
            .as_option()
            .expect("inner message");
        assert!(
            inner_mci.message_context_info.is_unset(),
            "message_context_info must be stripped from the inner DSM message"
        );
        assert_eq!(inner_mci.conversation.as_deref(), Some("retry wire bytes"));
    }
}

#[cfg(test)]
mod retained_history_wire_tests {
    use super::*;

    #[test]
    fn notification_wire_preserves_unknown_fields_and_repeated_message_fragments() {
        let first = [0xc0, 0x3e, 0x7b];
        let second = [0xc8, 0x3e, 0x01];
        let mut protocol = Vec::new();
        for fragment in [&first, &second] {
            push_len_delimited(
                waproto::tags::message::protocol_message::HISTORY_SYNC_NOTIFICATION,
                fragment,
                &mut protocol,
            );
        }
        let mut message = Vec::new();
        push_len_delimited(
            waproto::tags::message::PROTOCOL_MESSAGE,
            &protocol,
            &mut message,
        );
        for wrapped in [false, true] {
            let source = if wrapped {
                let mut dsm = Vec::new();
                push_len_delimited(TAG_DSM_MESSAGE, &message, &mut dsm);
                let mut outer = Vec::new();
                push_len_delimited(TAG_DEVICE_SENT_MESSAGE, &dsm, &mut outer);
                bytes::Bytes::from(outer)
            } else {
                bytes::Bytes::copy_from_slice(&message)
            };
            let fragments = history_sync_notification_wire(&source).unwrap();
            assert_eq!(
                fragments,
                vec![
                    bytes::Bytes::copy_from_slice(&first),
                    bytes::Bytes::copy_from_slice(&second)
                ]
            );
        }
    }
}
