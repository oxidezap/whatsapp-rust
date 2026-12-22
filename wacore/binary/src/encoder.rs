use std::io::Write;

use crate::error::{BinaryError, Result};
use crate::jid::{self, Jid, JidRef};
use crate::node::{Node, NodeContent, NodeContentRef, NodeRef, NodeValue, ValueRef};
use crate::token;

/// Marks a byte no packed encoding accepts. `validate_hex`/`validate_nibble`
/// gate every caller, so a hit means the caller skipped that check.
const PACK_INVALID: u8 = 0xFF;

/// ASCII to nibble, the inverse of the decoder's `HEX_PAIRS`. Index 0 maps to
/// 15 because that is the pad an odd-length string writes as its second half.
static HEX_ENC: [u8; 256] = {
    let mut table = [PACK_INVALID; 256];
    let mut c = b'0';
    while c <= b'9' {
        table[c as usize] = c - b'0';
        c += 1;
    }
    let mut c = b'A';
    while c <= b'F' {
        table[c as usize] = 10 + (c - b'A');
        c += 1;
    }
    table[0] = 15;
    table
};

/// ASCII to nibble for `NIBBLE_8`: digits plus the two punctuation characters
/// a phone number can carry.
static NIBBLE_ENC: [u8; 256] = {
    let mut table = [PACK_INVALID; 256];
    let mut c = b'0';
    while c <= b'9' {
        table[c as usize] = c - b'0';
        c += 1;
    }
    table[b'-' as usize] = 10;
    table[b'.' as usize] = 11;
    table[0] = 15;
    table
};

pub trait ByteWriter {
    fn write_u8(&mut self, value: u8) -> Result<()>;
    fn write_bytes(&mut self, bytes: &[u8]) -> Result<()>;
}

pub(crate) struct IoByteWriter<W: Write> {
    writer: W,
}

impl<W: Write> IoByteWriter<W> {
    fn new(writer: W) -> Self {
        Self { writer }
    }
}

impl<W: Write> ByteWriter for IoByteWriter<W> {
    #[inline]
    fn write_u8(&mut self, value: u8) -> Result<()> {
        self.writer.write_all(&[value])?;
        Ok(())
    }

    #[inline]
    fn write_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        self.writer.write_all(bytes)?;
        Ok(())
    }
}

pub struct VecByteWriter<'a> {
    buffer: &'a mut Vec<u8>,
}

impl<'a> VecByteWriter<'a> {
    fn new(buffer: &'a mut Vec<u8>) -> Self {
        Self { buffer }
    }
}

impl ByteWriter for VecByteWriter<'_> {
    #[inline]
    fn write_u8(&mut self, value: u8) -> Result<()> {
        self.buffer.push(value);
        Ok(())
    }

    #[inline]
    fn write_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        self.buffer.extend_from_slice(bytes);
        Ok(())
    }
}

/// Trait for encoding node structures (both owned Node and borrowed NodeRef).
/// All encoding logic lives in the trait implementation, keeping
/// the Encoder simple and focused on low-level byte writing.
pub trait EncodeNode {
    fn tag(&self) -> &str;
    fn attrs_len(&self) -> usize;
    fn has_content(&self) -> bool;

    /// Encode all attributes to the encoder
    fn encode_attrs<'a, W: ByteWriter>(&self, encoder: &mut Encoder<'a, W>) -> Result<()>;

    /// Encode content (string, bytes, or child nodes) to the encoder
    fn encode_content<'a, W: ByteWriter>(&self, encoder: &mut Encoder<'a, W>) -> Result<()>;
}

impl EncodeNode for Node {
    fn tag(&self) -> &str {
        &self.tag
    }

    fn attrs_len(&self) -> usize {
        self.attrs.len()
    }

    fn has_content(&self) -> bool {
        self.content.is_some()
    }

    fn encode_attrs<'a, W: ByteWriter>(&self, encoder: &mut Encoder<'a, W>) -> Result<()> {
        for (k, v) in &self.attrs {
            encoder.write_string(k)?;
            match v {
                NodeValue::String(s) => encoder.write_string(s)?,
                NodeValue::Jid(jid) => encoder.write_jid_owned(jid)?,
            }
        }
        Ok(())
    }

    fn encode_content<'a, W: ByteWriter>(&self, encoder: &mut Encoder<'a, W>) -> Result<()> {
        if let Some(content) = &self.content {
            match content {
                NodeContent::String(s) => encoder.write_string(s)?,
                NodeContent::Bytes(b) => encoder.write_bytes_with_len(b)?,
                NodeContent::Nodes(nodes) => {
                    encoder.write_list_start(nodes.len())?;
                    for node in nodes {
                        encoder.write_node(node)?;
                    }
                }
            }
        }
        Ok(())
    }
}

impl EncodeNode for NodeRef<'_> {
    fn tag(&self) -> &str {
        &self.tag
    }

    fn attrs_len(&self) -> usize {
        self.attrs.len()
    }

    fn has_content(&self) -> bool {
        self.content.is_some()
    }

    fn encode_attrs<'a, W: ByteWriter>(&self, encoder: &mut Encoder<'a, W>) -> Result<()> {
        for (k, v) in self.attrs.iter() {
            encoder.write_string(k)?;
            match v {
                ValueRef::String(s) => encoder.write_string(s)?,
                ValueRef::Jid(jid) => encoder.write_jid_ref(jid)?,
            }
        }
        Ok(())
    }

    fn encode_content<'a, W: ByteWriter>(&self, encoder: &mut Encoder<'a, W>) -> Result<()> {
        if let Some(content) = self.content.as_ref() {
            match content {
                NodeContentRef::String(s) => encoder.write_string(s)?,
                NodeContentRef::Bytes(b) => encoder.write_bytes_with_len(b)?,
                NodeContentRef::Nodes(nodes) => {
                    encoder.write_list_start(nodes.len())?;
                    for node in nodes.iter() {
                        encoder.write_node(node)?;
                    }
                }
            }
        }
        Ok(())
    }
}

// u8 offsets keep StringHint small — the hint tape stores one per string —
// and always fit: classify_string_hint only treats strings <= 48 bytes as
// JID candidates. The tape is one hint per string of the whole node, so a
// byte added here is a byte times every string in the payload: keep the
// resolved server and derive everything derivable from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParsedJidMeta {
    user_end: u8,
    device: Option<u8>,
    /// The resolved WhatsApp server. Only known servers qualify for JID
    /// encoding: `JID_PAIR` writes `server.as_str()` so a string-valued
    /// attribute (`.attr("to", "…@c.us")`) is spelled on the wire exactly as
    /// the equivalent `Jid` would be, while any other `@`-bearing string
    /// (such as an email address or handle) falls back to plain bytes so it
    /// round-trips through `read_jid_pair` without failing on an unknown
    /// server or losing `:N`/`_N` suffixes.
    server: jid::Server,
}

impl ParsedJidMeta {
    /// The AD_JID domain byte, from the resolved server rather than a second
    /// stored copy of the same fact — `device` is `Some` only for the servers
    /// [`server_supports_ad_jid`] accepts, which are exactly the ones
    /// [`server_to_domain_type`] maps.
    #[inline]
    fn domain_type(self) -> u8 {
        server_to_domain_type(self.server)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StringHint {
    Empty,
    SingleToken(u8),
    DoubleToken { dict: u8, token: u8 },
    PackedNibble,
    PackedHex,
    Jid(ParsedJidMeta),
    RawBytes,
}

/// Replay tape: sound only while plan and encode visit strings in the same
/// (`write_node`) order — `write_string` debug-asserts each replayed hint to
/// catch divergence. 32 inline keeps a typical stanza off the heap.
#[derive(Debug, Default)]
pub(crate) struct StringHintCache {
    hints: smallvec::SmallVec<[StringHint; 32]>,
    cursor: std::cell::Cell<usize>,
}

impl StringHintCache {
    /// Plan side: classify once and append to the tape.
    #[inline]
    fn record(&mut self, s: &str) -> StringHint {
        // Strings longer than PACKED_MAX (127) can't be protocol tokens
        // (max 48), packed nibble/hex, or JIDs — skip classification.
        let hint = if s.len() > token::PACKED_MAX as usize {
            StringHint::RawBytes
        } else {
            classify_string_hint(s)
        };
        self.hints.push(hint);
        hint
    }

    /// Encode side: consume the next recorded hint.
    #[inline]
    fn next(&self) -> Option<StringHint> {
        let i = self.cursor.get();
        let hint = self.hints.get(i).copied();
        if hint.is_some() {
            self.cursor.set(i + 1);
        }
        hint
    }

    /// The exact-marshal fns require this after encoding: a leftover hint
    /// means plan and encode diverged, and the output can't be trusted.
    /// (Reusing an exhausted tape for a second encode is merely slow, not
    /// wrong — `next` returns None and `write_string` classifies inline.)
    #[inline]
    pub(crate) fn fully_consumed(&self) -> bool {
        self.cursor.get() == self.hints.len()
    }
}

#[derive(Debug)]
pub(crate) struct MarshaledSizePlan {
    pub(crate) size: usize,
    pub(crate) hints: StringHintCache,
}

fn parse_jid_meta(input: &str) -> Option<ParsedJidMeta> {
    let sep_idx = input.find('@')?;
    let server = &input[sep_idx + 1..];
    // Only known WhatsApp JID servers encode as JID tokens. Any other
    // `@`-bearing string (email addresses, handles, unknown domains, or
    // strings with a second `@`) falls back to raw bytes so the decoder
    // accepts it and `:N`/`_N` substrings are not stripped.
    let server_kind = jid::Server::parse_known(server)?;
    let user_combined = &input[..sep_idx];

    let (user_agent, device) = if let Some(colon_idx) = user_combined.find(':')
        && let Ok(parsed_device) = user_combined[colon_idx + 1..].parse::<u8>()
    {
        (&user_combined[..colon_idx], Some(parsed_device))
    } else {
        (user_combined, None)
    };

    let mut user_end = if let Some(underscore_idx) = user_agent.find('_')
        && user_agent[underscore_idx + 1..].parse::<u8>().is_ok()
    {
        underscore_idx
    } else {
        user_agent.len()
    };

    // A dotted agent is inert on the phone and hosted namespaces, so a parsed
    // `Jid` drops it from the rendered form (`renders_agent`). Drop it here too,
    // or the two public attribute paths address different users: `read_jid_pair`
    // takes the user verbatim and never reads a `.2` back as an agent. `@lid`
    // is excluded because a dot there is part of the user, and the servers that
    // do render an agent keep it for the same reason -- it is theirs.
    if matches!(
        server_kind,
        jid::Server::Pn | jid::Server::Hosted | jid::Server::HostedLid
    ) && let Some(dot_idx) = user_agent[..user_end].rfind('.')
        && user_agent[dot_idx + 1..user_end].parse::<u8>().is_ok()
    {
        user_end = dot_idx;
    }

    // Single source of truth: only servers whose domain byte the decoder
    // round-trips back can use AD_JID. For everyone else drop the device
    // and fall through to JID_PAIR (which preserves the server name).
    let device = server_supports_ad_jid(server_kind)
        .then_some(device)
        .flatten();

    Some(ParsedJidMeta {
        server: server_kind,
        user_end: u8::try_from(user_end).ok()?,
        device,
    })
}

#[inline]
fn split_jid_from_meta(input: &str, meta: ParsedJidMeta) -> (&str, &'static str) {
    (&input[..meta.user_end as usize], meta.server.as_str())
}

/// Map a JID server string to the AD_JID domain_type byte.
///
/// The AD_JID binary encoding uses a single byte to identify the server:
///   0 = s.whatsapp.net (default)
///   1 = lid
///   128 = hosted
///   129 = hosted.lid
///
/// WARNING: This must stay in sync with the inverse mapping in
/// `decoder.rs read_ad_jid`. The string path no longer keeps its own copy of
/// this mapping — `ParsedJidMeta::domain_type` calls this. Writing `jid.agent`
/// unconditionally here (instead of only as a fallback) was the root cause of a
/// regression where LID group messages were silently rejected by the server
/// (error 421).
#[inline]
fn server_to_domain_type(server: jid::Server) -> u8 {
    match server {
        jid::Server::Pn => 0,
        jid::Server::Lid => 1,
        jid::Server::Hosted => 128,
        jid::Server::HostedLid => 129,
        _ => 0,
    }
}

/// Whether this JID needs the dedicated `INTEROP_JID` token to survive the
/// round-trip.
///
/// An interop JID carries an `integrator` that no other wire form has a field
/// for: `JID_PAIR` writes only user and server, so encoding one that way silently
/// drops it. WA Web has a matching branch (`WA/Wap.js`, the `JID_INTEROP` arm of
/// its JID writer) and its decoder reads the field back, as does ours.
///
/// Restricted to a non-zero integrator on purpose. An interop JID without one
/// loses nothing through `JID_PAIR`, and that is the form we have always sent —
/// this fixes the case that was lossy without changing the bytes for the case
/// that was not.
#[inline]
fn needs_interop_jid(server: jid::Server, integrator: u16) -> bool {
    server == jid::Server::Interop && integrator != 0
}

/// AD_JID round-trips back to a server via `domain_type` only for the four
/// servers the decoder explicitly maps. For everything else (bot, group,
/// broadcast, newsletter, call, interop, msgr, legacy) no valid AD_JID domain
/// type exists. Writers must check this and emit JID_PAIR for non-AD-capable
/// servers even when `device > 0`.
/// Matches whatsmeow `writeJID` and WA Web `WAWap.De`.
#[inline]
fn server_supports_ad_jid(server: jid::Server) -> bool {
    matches!(
        server,
        jid::Server::Pn | jid::Server::Lid | jid::Server::Hosted | jid::Server::HostedLid
    )
}

#[inline]
fn classify_string_hint(s: &str) -> StringHint {
    if s.is_empty() {
        return StringHint::Empty;
    }

    let is_likely_jid = s.len() <= 48;

    if let Some(kind) = token::index_of_token(s) {
        return match kind {
            token::TokenKind::Single(token) => StringHint::SingleToken(token),
            token::TokenKind::Double(dict, token) => StringHint::DoubleToken { dict, token },
        };
    }

    if validate_nibble(s) {
        StringHint::PackedNibble
    } else if validate_hex(s) {
        StringHint::PackedHex
    } else if is_likely_jid {
        parse_jid_meta(s).map_or(StringHint::RawBytes, StringHint::Jid)
    } else {
        StringHint::RawBytes
    }
}

pub(crate) fn build_marshaled_node_plan(node: &Node) -> MarshaledSizePlan {
    let mut hints = StringHintCache::default();
    let size = 1 + node_encoded_size_with_cache(node, &mut hints);
    MarshaledSizePlan { size, hints }
}

pub(crate) fn build_marshaled_node_ref_plan(node: &NodeRef<'_>) -> MarshaledSizePlan {
    let mut hints = StringHintCache::default();
    let size = 1 + node_ref_encoded_size_with_cache(node, &mut hints);
    MarshaledSizePlan { size, hints }
}

#[inline]
fn list_start_encoded_size(len: usize) -> usize {
    if len == 0 {
        1
    } else if len < 256 {
        2
    } else {
        3
    }
}

#[inline]
fn binary_len_prefix_size(len: usize) -> usize {
    if len < 256 {
        2
    } else if len < (1 << 20) {
        4
    } else {
        5
    }
}

#[inline]
fn bytes_with_len_encoded_size(len: usize) -> usize {
    binary_len_prefix_size(len) + len
}

#[inline]
fn packed_encoded_size(value_len: usize) -> usize {
    2 + value_len.div_ceil(2)
}

// Statement order below matters: hints are recorded for replay, so strings
// must be visited exactly as write_node emits them — tag, then each attr's
// key then value, then content.
fn node_encoded_size_with_cache(node: &Node, hints: &mut StringHintCache) -> usize {
    let content_len = usize::from(node.content.is_some());
    let list_len = 1 + (node.attrs.len() * 2) + content_len;

    let mut size =
        list_start_encoded_size(list_len) + string_encoded_size_with_cache(&node.tag, hints);

    for (k, v) in &node.attrs {
        size += string_encoded_size_with_cache(k, hints);
        size += match v {
            NodeValue::String(s) => string_encoded_size_with_cache(s, hints),
            NodeValue::Jid(jid) => owned_jid_encoded_size_with_cache(jid, hints),
        };
    }

    size += match &node.content {
        Some(NodeContent::String(s)) => string_encoded_size_with_cache(s, hints),
        Some(NodeContent::Bytes(b)) => bytes_with_len_encoded_size(b.len()),
        Some(NodeContent::Nodes(nodes)) => {
            list_start_encoded_size(nodes.len())
                + nodes
                    .iter()
                    .map(|child| node_encoded_size_with_cache(child, hints))
                    .sum::<usize>()
        }
        None => 0,
    };
    size
}

// Same statement-order constraint as node_encoded_size_with_cache.
fn node_ref_encoded_size_with_cache(node: &NodeRef<'_>, hints: &mut StringHintCache) -> usize {
    let content_len = usize::from(node.content.is_some());
    let list_len = 1 + (node.attrs.len() * 2) + content_len;

    let mut size = list_start_encoded_size(list_len)
        + string_encoded_size_with_cache(node.tag.as_ref(), hints);

    for (k, v) in node.attrs.iter() {
        size += string_encoded_size_with_cache(k, hints);
        size += match v {
            ValueRef::String(s) => string_encoded_size_with_cache(s, hints),
            ValueRef::Jid(jid) => jid_ref_encoded_size_with_cache(jid, hints),
        };
    }

    size += match node.content.as_ref() {
        Some(NodeContentRef::String(s)) => string_encoded_size_with_cache(s, hints),
        Some(NodeContentRef::Bytes(b)) => bytes_with_len_encoded_size(b.len()),
        Some(NodeContentRef::Nodes(nodes)) => {
            list_start_encoded_size(nodes.len())
                + nodes
                    .iter()
                    .map(|child| node_ref_encoded_size_with_cache(child, hints))
                    .sum::<usize>()
        }
        None => 0,
    };
    size
}

#[inline]
fn string_encoded_size_with_cache(s: &str, hints: &mut StringHintCache) -> usize {
    let hint = hints.record(s);
    string_encoded_size_from_hint_with_cache(s, hint, hints)
}

#[inline]
fn string_encoded_size_from_hint_with_cache(
    s: &str,
    hint: StringHint,
    hints: &mut StringHintCache,
) -> usize {
    match hint {
        StringHint::Empty => 2,
        StringHint::SingleToken(_) => 1,
        StringHint::DoubleToken { .. } => 2,
        StringHint::PackedNibble | StringHint::PackedHex => packed_encoded_size(s.len()),
        StringHint::RawBytes => bytes_with_len_encoded_size(s.len()),
        StringHint::Jid(meta) => parsed_jid_encoded_size_with_cache(s, meta, hints),
    }
}

/// Size a JID user the way the writer emits it. A user containing `@` goes
/// out as plain bytes (see `write_jid_user`), so record its tape slot here
/// and charge the bytes-with-length size instead of the size `write_string`
/// would classify it as, which is a nested JID.
#[inline]
fn jid_user_encoded_size_with_cache(user: &str, hints: &mut StringHintCache) -> usize {
    if user.contains('@') {
        let _ = hints.record(user);
        bytes_with_len_encoded_size(user.len())
    } else {
        string_encoded_size_with_cache(user, hints)
    }
}

#[inline]
fn parsed_jid_encoded_size_with_cache(
    jid: &str,
    meta: ParsedJidMeta,
    hints: &mut StringHintCache,
) -> usize {
    let (user, server) = split_jid_from_meta(jid, meta);
    if meta.device.is_some() {
        3 + jid_user_encoded_size_with_cache(user, hints)
    } else {
        let user_size = if user.is_empty() {
            1
        } else {
            jid_user_encoded_size_with_cache(user, hints)
        };
        1 + user_size + string_encoded_size_with_cache(server, hints)
    }
}

/// Byte count for one encoded JID.
///
/// Must mirror `write_jid` branch for branch: the exact
/// marshal sizes its output slice from this and then writes into it, so a plan
/// that disagrees with the writer is not a bad estimate — it is an
/// `UnexpectedEof` on a send. Both JID flavours route through here so the two
/// cannot drift apart.
#[inline]
fn jid_encoded_size_with_cache(
    user: &str,
    server: jid::Server,
    device: u16,
    integrator: u16,
    hints: &mut StringHintCache,
) -> usize {
    if needs_interop_jid(server, integrator) {
        // token + user + u16 device + u16 integrator; no server, see
        // `write_interop_jid`.
        return 1 + jid_user_encoded_size_with_cache(user, hints) + 2 + 2;
    }
    if device > 0 && server_supports_ad_jid(server) {
        return 3 + jid_user_encoded_size_with_cache(user, hints);
    }
    let user_size = if user.is_empty() {
        1
    } else {
        jid_user_encoded_size_with_cache(user, hints)
    };
    1 + user_size + string_encoded_size_with_cache(server.as_str(), hints)
}

#[inline]
fn owned_jid_encoded_size_with_cache(jid: &Jid, hints: &mut StringHintCache) -> usize {
    jid_encoded_size_with_cache(&jid.user, jid.server, jid.device, jid.integrator, hints)
}

#[inline]
fn jid_ref_encoded_size_with_cache(jid: &JidRef<'_>, hints: &mut StringHintCache) -> usize {
    jid_encoded_size_with_cache(&jid.user, jid.server, jid.device, jid.integrator, hints)
}

#[inline]
fn validate_nibble(value: &str) -> bool {
    if value.len() > token::PACKED_MAX as usize {
        return false;
    }
    value
        .as_bytes()
        .iter()
        .all(|&b| b.is_ascii_digit() || b == b'-' || b == b'.')
}

#[inline]
fn validate_hex(value: &str) -> bool {
    if value.len() > token::PACKED_MAX as usize {
        return false;
    }
    value
        .as_bytes()
        .iter()
        .all(|&b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
}

pub struct Encoder<'a, W: ByteWriter> {
    writer: W,
    string_hints: Option<&'a StringHintCache>,
}

impl<W: Write> Encoder<'static, IoByteWriter<W>> {
    pub fn new(writer: W) -> Result<Self> {
        let mut enc = Self {
            writer: IoByteWriter::new(writer),
            string_hints: None,
        };
        enc.write_u8(crate::util::FORMAT_PLAIN)?;
        Ok(enc)
    }
}

impl<'v> Encoder<'static, VecByteWriter<'v>> {
    pub fn new_vec(buffer: &'v mut Vec<u8>) -> Result<Self> {
        Self::new_vec_with_hints(buffer, None)
    }
}

impl<'a, 'v> Encoder<'a, VecByteWriter<'v>> {
    /// Append into `buffer`, replaying a plan's string hints.
    ///
    /// The exact-size marshallers reach for this rather than writing into a
    /// pre-sized `&mut [u8]` so their output buffer can be reserved instead of
    /// zero-filled: a `Vec` only ever grown by writes needs no initial value
    /// for the bytes the encoder is about to overwrite, while a slice has to
    /// be fully initialized before the encoder can borrow it. The exact-size
    /// invariant is enforced the same way either side, by comparing the
    /// written length against the plan.
    pub(crate) fn new_vec_with_hints(
        buffer: &'v mut Vec<u8>,
        string_hints: Option<&'a StringHintCache>,
    ) -> Result<Self> {
        buffer.clear();
        let mut enc = Self {
            writer: VecByteWriter::new(buffer),
            string_hints,
        };
        enc.write_u8(crate::util::FORMAT_PLAIN)?;
        Ok(enc)
    }
}

impl<'a, W: ByteWriter> Encoder<'a, W> {
    #[inline(always)]
    fn write_u8(&mut self, val: u8) -> Result<()> {
        self.writer.write_u8(val)
    }

    #[inline(always)]
    fn write_u16_be(&mut self, val: u16) -> Result<()> {
        self.writer.write_bytes(&val.to_be_bytes())
    }

    #[inline(always)]
    fn write_u32_be(&mut self, val: u32) -> Result<()> {
        self.writer.write_bytes(&val.to_be_bytes())
    }

    #[inline(always)]
    fn write_u20_be(&mut self, value: u32) -> Result<()> {
        let bytes = [
            ((value >> 16) & 0x0F) as u8,
            ((value >> 8) & 0xFF) as u8,
            (value & 0xFF) as u8,
        ];
        self.writer.write_bytes(&bytes)
    }

    #[inline(always)]
    fn write_raw_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        self.writer.write_bytes(bytes)
    }

    #[inline(always)]
    pub fn write_bytes_with_len(&mut self, bytes: &[u8]) -> Result<()> {
        let len = bytes.len();
        if len < 256 {
            self.write_u8(token::BINARY_8)?;
            self.write_u8(len as u8)?;
        } else if len < (1 << 20) {
            self.write_u8(token::BINARY_20)?;
            self.write_u20_be(len as u32)?;
        } else {
            self.write_u8(token::BINARY_32)?;
            self.write_u32_be(len as u32)?;
        }
        self.write_raw_bytes(bytes)
    }

    #[inline(always)]
    pub fn write_string(&mut self, s: &str) -> Result<()> {
        if let Some(string_hints) = self.string_hints
            && let Some(hint) = string_hints.next()
        {
            debug_assert_eq!(
                hint,
                if s.len() > token::PACKED_MAX as usize {
                    StringHint::RawBytes
                } else {
                    classify_string_hint(s)
                },
                "hint tape misaligned at {s:?}: plan and encode no longer \
                 traverse strings in the same order"
            );
            return self.write_string_with_hint(s, hint);
        }
        self.write_string_uncached(s)
    }

    #[inline(always)]
    fn write_string_uncached(&mut self, s: &str) -> Result<()> {
        // Strings longer than PACKED_MAX (127) can't be protocol tokens (max 48),
        // packed nibble/hex, or JIDs — emit as raw bytes without classification.
        if s.len() > token::PACKED_MAX as usize {
            return self.write_bytes_with_len(s.as_bytes());
        }
        self.write_string_with_hint(s, classify_string_hint(s))
    }

    #[inline(always)]
    fn write_string_with_hint(&mut self, s: &str, hint: StringHint) -> Result<()> {
        match hint {
            StringHint::Empty => {
                self.write_u8(token::BINARY_8)?;
                self.write_u8(0)?;
            }
            StringHint::SingleToken(token) => self.write_u8(token)?,
            StringHint::DoubleToken { dict, token } => {
                self.write_u8(token::DICTIONARY_0 + dict)?;
                self.write_u8(token)?;
            }
            StringHint::PackedNibble => self.write_packed_bytes(s, token::NIBBLE_8)?,
            StringHint::PackedHex => self.write_packed_bytes(s, token::HEX_8)?,
            StringHint::Jid(meta) => self.write_jid_from_meta(s, meta)?,
            StringHint::RawBytes => self.write_bytes_with_len(s.as_bytes())?,
        }
        Ok(())
    }

    /// Write a JID user inside a JID token. `write_string` would classify a
    /// user containing `@` as another JID and nest its token, which the
    /// decoder rejects inside a JID, so those users go out as plain bytes.
    /// Consume the recorded hint for the bypassed string so the tape stays
    /// aligned with the sizing pass.
    #[inline(always)]
    fn write_jid_user(&mut self, user: &str) -> Result<()> {
        if user.contains('@') {
            if let Some(string_hints) = self.string_hints {
                let _ = string_hints.next();
            }
            self.write_bytes_with_len(user.as_bytes())
        } else {
            self.write_string(user)
        }
    }

    #[inline(always)]
    fn write_jid_from_meta(&mut self, jid: &str, meta: ParsedJidMeta) -> Result<()> {
        let (user, server) = split_jid_from_meta(jid, meta);
        if let Some(device) = meta.device {
            self.write_u8(token::AD_JID)?;
            self.write_u8(meta.domain_type())?;
            self.write_u8(device)?;
            self.write_jid_user(user)?;
        } else {
            self.write_u8(token::JID_PAIR)?;
            if user.is_empty() {
                self.write_u8(token::LIST_EMPTY)?;
            } else {
                self.write_jid_user(user)?;
            }
            self.write_string(server)?;
        }
        Ok(())
    }

    /// Write a JidRef directly without converting to string first.
    /// This avoids the allocation that would occur with `jid.to_string()`.
    /// `INTEROP_JID`: token, user, `u16` device, `u16` integrator — and no server.
    ///
    /// Mirrors WA Web's outbound writer (`WA/Wap.js`, the `JID_INTEROP` arm):
    /// `writeUint8(S), te(user), writeUint16(device), writeUint16(integrator)`.
    ///
    /// Its inbound decoder reads a fourth value after those — the server — and so
    /// does ours. That asymmetry is deliberate here rather than a bug being
    /// copied: the fourth read describes what the *server sends us*, not what it
    /// accepts from us, and the writer above is what actually runs against the
    /// real server. Emitting a server the server does not expect would not merely
    /// mis-parse the JID: the extra token would be read as the next value in the
    /// stanza, desynchronising everything after it.
    ///
    /// The consequence is that this output does not round-trip through our own
    /// `read_interop_jid`. That is a property of the protocol's two directions,
    /// not a defect to fix by making both ends agree locally.
    fn write_interop_jid(&mut self, user: &str, device: u16, integrator: u16) -> Result<()> {
        self.write_u8(token::INTEROP_JID)?;
        self.write_jid_user(user)?;
        self.write_u16_be(device)?;
        self.write_u16_be(integrator)
    }

    pub fn write_jid_ref(&mut self, jid: &JidRef<'_>) -> Result<()> {
        self.write_jid(&jid.user, jid.server, jid.device, jid.integrator)
    }

    /// Write an owned Jid directly without converting to string first.
    pub fn write_jid_owned(&mut self, jid: &Jid) -> Result<()> {
        self.write_jid(&jid.user, jid.server, jid.device, jid.integrator)
    }

    #[inline(always)]
    fn write_jid(
        &mut self,
        user: &str,
        server: jid::Server,
        device: u16,
        integrator: u16,
    ) -> Result<()> {
        if needs_interop_jid(server, integrator) {
            return self.write_interop_jid(user, device, integrator);
        }
        if device > 0 && server_supports_ad_jid(server) {
            let wire_device = u8::try_from(device).map_err(|_| {
                BinaryError::AttrParse(format!("AD_JID device id out of range: {device}"))
            })?;
            self.write_u8(token::AD_JID)?;
            self.write_u8(server_to_domain_type(server))?;
            self.write_u8(wire_device)?;
            self.write_jid_user(user)?;
        } else {
            self.write_u8(token::JID_PAIR)?;
            if user.is_empty() {
                self.write_u8(token::LIST_EMPTY)?;
            } else {
                self.write_jid_user(user)?;
            }
            self.write_string(server.as_str())?;
        }
        Ok(())
    }

    fn write_packed_bytes(&mut self, value: &str, data_type: u8) -> Result<()> {
        if value.len() > token::PACKED_MAX as usize {
            panic!("String too long to be packed: {}", value.len());
        }

        self.write_u8(data_type)?;

        let mut rounded_len = value.len().div_ceil(2) as u8;
        if !value.len().is_multiple_of(2) {
            rounded_len |= 0x80;
        }
        self.write_u8(rounded_len)?;

        let input_bytes = value.as_bytes();
        let table = if data_type == token::NIBBLE_8 {
            &NIBBLE_ENC
        } else {
            &HEX_ENC
        };

        // Whole pairs first, so the common even-length case carries no
        // per-iteration "is there a second half" branch. `PACKED_MAX` is 127,
        // so the buffer covers any string that reaches here.
        let mut packed = [0u8; 64];
        let (pairs, tail) = input_bytes.as_chunks::<2>();

        // The validity test is an OR accumulator checked once below, not a
        // branch per pair. Legal table entries are 0..=15 and `PACK_INVALID`
        // is 0xFF, so a set high nibble in `seen` means some character was
        // rejected. Keeping the branch out is what lets LLVM unroll this.
        let mut seen = 0u8;
        for (slot, pair) in packed.iter_mut().zip(pairs) {
            let hi = table[pair[0] as usize];
            let lo = table[pair[1] as usize];
            seen |= hi | lo;
            *slot = (hi << 4) | lo;
        }

        // Odd length: the low nibble is the 0 pad, which both tables map to 15.
        let odd = if let [last] = tail {
            let hi = table[*last as usize];
            let lo = table[0];
            seen |= hi | lo;
            Some((hi << 4) | lo)
        } else {
            None
        };

        // Checked before anything reaches the writer. `validate_hex` and
        // `validate_nibble` gate every caller, so this is the same unreachable
        // case the `match` ladders this replaced used to panic on.
        assert!(seen & 0xF0 == 0, "invalid char for packing");

        self.write_raw_bytes(&packed[..pairs.len()])?;
        if let Some(byte) = odd {
            self.write_u8(byte)?;
        }
        Ok(())
    }

    pub fn write_list_start(&mut self, len: usize) -> Result<()> {
        if len == 0 {
            self.write_u8(token::LIST_EMPTY)?;
        } else if len < 256 {
            self.write_u8(248)?;
            self.write_u8(len as u8)?;
        } else if len <= u16::MAX as usize {
            self.write_u8(249)?;
            self.write_u16_be(len as u16)?;
        } else {
            return Err(BinaryError::InvalidNode);
        }
        Ok(())
    }

    /// Write any node type (owned or borrowed) using the EncodeNode trait.
    pub fn write_node<N: EncodeNode>(&mut self, node: &N) -> Result<()> {
        let content_len = if node.has_content() { 1 } else { 0 };
        let list_len = 1 + (node.attrs_len() * 2) + content_len;

        self.write_list_start(list_len)?;
        self.write_string(node.tag())?;
        node.encode_attrs(self)?;
        node.encode_content(self)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::NodeBuilder;
    use crate::node::Attrs;
    use std::io::Cursor;

    type TestResult = Result<()>;

    /// The `match` ladders `HEX_ENC`/`NIBBLE_ENC` replaced, kept here as the
    /// specification they are checked against. `None` is the case the old code
    /// panicked on and the tables mark with `PACK_INVALID`.
    fn reference_hex(value: u8) -> Option<u8> {
        match value {
            c if c.is_ascii_digit() => Some(c - b'0'),
            c if (b'A'..=b'F').contains(&c) => Some(10 + (c - b'A')),
            0 => Some(15),
            _ => None,
        }
    }

    fn reference_nibble(value: u8) -> Option<u8> {
        match value {
            b'-' => Some(10),
            b'.' => Some(11),
            0 => Some(15),
            c if c.is_ascii_digit() => Some(c - b'0'),
            _ => None,
        }
    }

    /// Exhaustive over the byte domain, so the tables cannot drift from the
    /// ladders they were derived from: same accepted set, same nibble for
    /// every accepted byte, same rejected set.
    #[test]
    fn encode_tables_match_the_ladders_they_replaced() {
        for byte in 0u8..=255 {
            let i = byte as usize;
            assert_eq!(
                reference_hex(byte),
                (HEX_ENC[i] != PACK_INVALID).then_some(HEX_ENC[i]),
                "hex table disagrees at {byte:#04x}"
            );
            assert_eq!(
                reference_nibble(byte),
                (NIBBLE_ENC[i] != PACK_INVALID).then_some(NIBBLE_ENC[i]),
                "nibble table disagrees at {byte:#04x}"
            );
        }
    }

    /// The hint tape holds one `StringHint` per string in the payload, so its
    /// width is multiplied by every tag, attribute key, attribute value and
    /// string content of the node: a 2048-child stanza records ~12k hints, and
    /// one byte added here is 16 KiB of peak allocation once the `SmallVec`
    /// rounds up. Adding a field that duplicates something already derivable
    /// (the AD_JID domain byte, from the resolved server) cost exactly that
    /// before it was derived instead. Pinned so the next field has to justify
    /// itself. Budget: at most five bytes per string on the tape, so a
    /// repack that shrinks an entry is fine and only growth fails.
    /// Rebaseline per
    /// [layout asserts](../../../agent_docs/testing.md).
    #[test]
    fn the_hint_tape_stays_five_bytes_wide() {
        assert!(
            size_of::<StringHint>() <= 5,
            "StringHint got wider than 5 B (now {} B); the tape is one per string, so this is \
             peak memory times every string in the payload",
            size_of::<StringHint>()
        );
        assert!(
            size_of::<ParsedJidMeta>() <= 5,
            "ParsedJidMeta got wider than 5 B (now {} B)",
            size_of::<ParsedJidMeta>()
        );
    }

    /// The legacy spelling must not reach the wire by any encoding path, not
    /// just the message send. `write_jid_owned`/`write_jid_ref` write
    /// `server.as_str()` for a JID_PAIR with no guard, and `c.us` is not in the
    /// token dictionary (`s.whatsapp.net` is), so emitting it would put a raw
    /// string on the wire where WA Web sends a token -- and a server spelling
    /// WA Web never sends at all, since its whole JID layer (`WAJids`) knows
    /// only `s.whatsapp.net`. There is no guard because there is nothing left
    /// to guard against: no `Server` renders it. This holds the bytes to that.
    #[test]
    fn the_legacy_spelling_never_reaches_the_wire() -> TestResult {
        use crate::jid::{Jid, parse_jid_ref};

        fn encode(jid: &Jid) -> Result<Vec<u8>> {
            let mut buffer = Vec::new();
            let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
            encoder.write_jid_owned(jid)?;
            Ok(buffer)
        }

        for (raw, modern) in [
            ("5511999998888@c.us", "5511999998888@s.whatsapp.net"),
            // AD_JID form: same domain byte, so the bytes match there too.
            ("5511999998888:3@c.us", "5511999998888:3@s.whatsapp.net"),
            // A dotted agent is inert on a phone user and encodes nothing.
            ("5511999998888.2@c.us", "5511999998888@s.whatsapp.net"),
        ] {
            let legacy: Jid = raw.parse().unwrap();
            let modern: Jid = modern.parse().unwrap();
            let bytes = encode(&legacy)?;
            assert_eq!(bytes, encode(&modern)?, "{raw} must encode as {modern}");
            assert!(
                !bytes.windows(4).any(|w| w == b"c.us"),
                "{raw} put the legacy spelling on the wire: {bytes:?}"
            );

            // The string path: a caller that hands a JID as a node attribute
            // (`.attr("to", "…@c.us")`) never builds a `Jid`, and the JID_PAIR
            // branch there writes the server substring straight out of the
            // input.
            let mut buffer = Vec::new();
            let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
            encoder.write_string(raw)?;
            assert!(
                !buffer.windows(4).any(|w| w == b"c.us"),
                "the string path leaked the legacy spelling of {raw}: {buffer:?}"
            );

            // A dotted agent in a string attribute must drop out the same way
            // it does for a parsed `Jid`, or the two public paths address
            // different users: `read_jid_pair` reads the user verbatim and
            // never parses a `.2` back into an agent.
            let dotted = format!("{}.2@c.us", legacy.user);
            let mut buffer = Vec::new();
            let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
            encoder.write_string(&dotted)?;
            assert_eq!(
                buffer,
                encode(&modern.to_non_ad())?,
                "{dotted} must encode as the bare user, like the parsed Jid does"
            );

            // Plan and write must agree on the canonical spelling too: the
            // exact marshal sizes its buffer from the estimator and then writes
            // into it, so a mismatch is an `UnexpectedEof`, not a loose bound.
            let node = NodeBuilder::new("message").attr("to", raw).build();
            let exact = crate::marshal::marshal_exact(&node)?;
            assert_eq!(
                exact,
                crate::marshal::marshal(&node)?,
                "plan and writer disagree for {raw}"
            );
            assert!(
                !exact.windows(4).any(|w| w == b"c.us"),
                "a string-valued attribute leaked the legacy spelling of {raw}"
            );

            // The borrowed writer is a separate copy of the same branch.
            let rendered = legacy.to_string();
            let borrowed = parse_jid_ref(&rendered).unwrap();
            let mut buffer = Vec::new();
            let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
            encoder.write_jid_ref(&borrowed)?;
            assert_eq!(buffer, bytes);
        }
        Ok(())
    }

    #[test]
    fn test_encode_node() -> TestResult {
        let node = Node::new(
            "message",
            Attrs::new(),
            Some(NodeContent::String("receipt".into())),
        );

        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
        encoder.write_node(&node)?;

        let expected = vec![0, 248, 2, 19, 7];
        assert_eq!(buffer, expected);
        assert_eq!(buffer.len(), 5);
        Ok(())
    }

    #[test]
    fn test_nibble_packing() -> TestResult {
        // Test string with nibble characters: '-', '.', '0'-'9'
        let test_str = "-.0123456789";
        let node = Node::new(
            "test",
            Attrs::new(),
            Some(NodeContent::String(test_str.into())),
        );

        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
        encoder.write_node(&node)?;

        let expected = vec![
            0, 248, 2, 252, 4, 116, 101, 115, 116, 255, 6, 171, 1, 35, 69, 103, 137,
        ];
        assert_eq!(buffer, expected);
        assert_eq!(buffer.len(), 17);
        Ok(())
    }

    /// Test LIST_8 boundary (length 255)
    #[test]
    fn test_list_size_list8_boundary() -> TestResult {
        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;

        // LIST_8 should be used for lengths 1-255
        encoder.write_list_start(255)?;

        // Expected: LIST_8 (248), then length 255
        assert_eq!(buffer[1], token::LIST_8);
        assert_eq!(buffer[2], 255);
        Ok(())
    }

    /// Test LIST_16 boundary (length 256)
    #[test]
    fn test_list_size_list16_boundary() -> TestResult {
        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;

        // LIST_16 should be used for lengths 256+
        encoder.write_list_start(256)?;

        // Expected: LIST_16 (249), then length as u16 big-endian
        assert_eq!(buffer[1], token::LIST_16);
        assert_eq!(buffer[2], 0x01); // 256 >> 8
        assert_eq!(buffer[3], 0x00); // 256 & 0xFF
        Ok(())
    }

    /// Test empty list encoding
    #[test]
    fn test_list_size_empty() -> TestResult {
        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;

        encoder.write_list_start(0)?;

        // Empty list uses LIST_EMPTY token
        assert_eq!(buffer[1], token::LIST_EMPTY);
        Ok(())
    }

    /// Test hex packing validation
    #[test]
    fn test_hex_validation() {
        // Valid hex strings (uppercase A-F, digits 0-9)
        assert!(validate_hex("0123456789ABCDEF"));
        assert!(validate_hex("DEADBEEF"));
        assert!(validate_hex("1234"));

        // Invalid: lowercase letters
        assert!(!validate_hex("abcdef"));
        assert!(!validate_hex("DeadBeef"));

        // Invalid: special characters
        assert!(!validate_hex("-"));
        assert!(!validate_hex("."));
        assert!(!validate_hex(" "));

        // Empty string is valid (but will be encoded as regular string)
        assert!(validate_hex(""));
    }

    /// Test nibble packing validation
    #[test]
    fn test_nibble_validation() {
        // Valid nibble strings: digits, dash, dot
        assert!(validate_nibble("0123456789"));
        assert!(validate_nibble("-"));
        assert!(validate_nibble("."));
        assert!(validate_nibble("123-456.789"));

        // Invalid: letters
        assert!(!validate_nibble("abc"));
        assert!(!validate_nibble("123abc"));

        // Invalid: uppercase letters
        assert!(!validate_nibble("ABC"));

        // Invalid: special characters other than - and .
        assert!(!validate_nibble("123!456"));
        assert!(!validate_nibble("@"));
    }

    /// Test BINARY_8, BINARY_20, BINARY_32 boundary transitions
    #[test]
    fn test_binary_length_boundaries() -> TestResult {
        // BINARY_8: length < 256
        let short_data = vec![0x42; 255];
        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
        encoder.write_bytes_with_len(&short_data)?;
        assert_eq!(buffer[1], token::BINARY_8);
        assert_eq!(buffer[2], 255);

        // BINARY_20: 256 <= length < 2^20
        let medium_data = vec![0x42; 256];
        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
        encoder.write_bytes_with_len(&medium_data)?;
        assert_eq!(buffer[1], token::BINARY_20);
        // 256 in u20 big-endian: 0x00, 0x01, 0x00
        assert_eq!(buffer[2], 0x00);
        assert_eq!(buffer[3], 0x01);
        assert_eq!(buffer[4], 0x00);

        Ok(())
    }

    /// Test node with many children uses correct list encoding
    #[test]
    fn test_node_with_255_children() -> TestResult {
        let children: Vec<Node> = (0..255)
            .map(|_| Node::new("child", Attrs::new(), None))
            .collect();

        let parent = Node::new("parent", Attrs::new(), Some(NodeContent::Nodes(children)));

        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
        encoder.write_node(&parent)?;

        // Should encode successfully with LIST_8 for children
        assert!(!buffer.is_empty());
        Ok(())
    }

    /// Test node with 256 children uses LIST_16
    #[test]
    fn test_node_with_256_children() -> TestResult {
        let children: Vec<Node> = (0..256)
            .map(|_| Node::new("x", Attrs::new(), None))
            .collect();

        let parent = Node::new("parent", Attrs::new(), Some(NodeContent::Nodes(children)));

        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
        encoder.write_node(&parent)?;

        // Should encode successfully with LIST_16 for children
        assert!(!buffer.is_empty());
        Ok(())
    }

    /// Test string at PACKED_MAX boundary (127 chars)
    #[test]
    fn test_packed_max_boundary() {
        // Exactly PACKED_MAX characters should be valid for packing
        let max_nibble = "0".repeat(token::PACKED_MAX as usize);
        assert!(validate_nibble(&max_nibble));

        // One more than PACKED_MAX should NOT be packed
        let over_max = "0".repeat(token::PACKED_MAX as usize + 1);
        assert!(!validate_nibble(&over_max));
    }

    /// Test empty string encoding - should be BINARY_8 + 0, not just 0
    #[test]
    fn test_empty_string_encoding() -> TestResult {
        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
        encoder.write_string("")?;

        // According to WhatsApp web protocol:
        // Empty string should be encoded as BINARY_8 (252) + 0
        // NOT as token 0 (LIST_EMPTY)
        println!("Empty string encoding: {:?}", &buffer[1..]);
        assert_eq!(
            buffer.len(),
            3,
            "Empty string should encode to 2 bytes (plus leading 0)"
        );
        assert_eq!(
            buffer[1],
            token::BINARY_8,
            "First byte should be BINARY_8 (252)"
        );
        assert_eq!(buffer[2], 0, "Second byte should be 0 (length)");
        Ok(())
    }

    /// Test encode/decode round-trip for empty string in node attributes
    #[test]
    fn test_empty_string_roundtrip() -> TestResult {
        use crate::decoder::Decoder;

        let mut attrs = Attrs::new();
        attrs.insert("key", ""); // Empty value
        attrs.insert("", "value"); // Empty key

        let node = Node::new("test", attrs, Some(NodeContent::String("".into())));

        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
        encoder.write_node(&node)?;

        let mut decoder = Decoder::new(&buffer[1..]);
        let decoded = decoder.read_node_ref()?.to_owned();

        assert_eq!(decoded.tag, "test");
        assert_eq!(
            decoded.attrs.get("key"),
            Some(&NodeValue::String("".into()))
        );
        assert_eq!(
            decoded.attrs.get(""),
            Some(&NodeValue::String("value".into()))
        );

        // Empty strings are encoded as BINARY_8 + 0, which decodes as empty bytes
        match &decoded.content {
            Some(NodeContent::Bytes(b)) => assert!(b.is_empty(), "Content should be empty bytes"),
            other => panic!("Expected empty bytes, got {:?}", other),
        }
        Ok(())
    }

    /// Test the JID parsing optimization: short JIDs should still be parsed,
    /// while long strings should be encoded as raw bytes.
    #[test]
    fn test_jid_length_heuristic() -> TestResult {
        use crate::decoder::Decoder;
        use crate::token;

        // Short JID: should be encoded as a JID token (48 bytes or less)
        let short_jid = "user@s.whatsapp.net";
        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
        encoder.write_string(short_jid)?;

        // JID_PAIR token indicates JID encoding was used
        assert_eq!(
            buffer[1],
            token::JID_PAIR,
            "Short JID should be encoded as JID_PAIR token"
        );

        // Long string (> 48 chars): should be encoded as raw bytes, not as JID
        let long_text = "x".repeat(300) + "@s.whatsapp.net";
        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
        encoder.write_string(&long_text)?;

        // BINARY_20 token indicates raw bytes encoding (length > 255)
        assert_eq!(
            buffer[1],
            token::BINARY_20,
            "Long string should be encoded as BINARY_20, not as JID"
        );

        // Verify round-trip for long string
        let node = Node::new(
            "msg",
            Attrs::new(),
            Some(NodeContent::String(long_text.as_str().into())),
        );
        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
        encoder.write_node(&node)?;

        let mut decoder = Decoder::new(&buffer[1..]);
        let decoded = decoder.read_node_ref()?.to_owned();
        match &decoded.content {
            Some(NodeContent::Bytes(b)) => {
                assert_eq!(
                    String::from_utf8_lossy(b),
                    long_text,
                    "Long string should round-trip correctly"
                );
            }
            other => panic!("Expected bytes content, got {:?}", other),
        }

        Ok(())
    }

    #[test]
    fn test_jid_parser_preserves_non_numeric_device_suffix() -> TestResult {
        use crate::decoder::Decoder;

        let value = "foo:bar@s.whatsapp.net";
        let node = Node::new("msg", Attrs::new(), Some(NodeContent::String(value.into())));

        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
        encoder.write_node(&node)?;

        let mut decoder = Decoder::new(&buffer[1..]);
        let decoded = decoder.read_node_ref()?.to_owned();
        match decoded.content {
            Some(NodeContent::String(s)) => assert_eq!(s, value),
            other => panic!("Expected string content, got {:?}", other),
        }
        Ok(())
    }

    #[test]
    fn test_jid_parser_preserves_non_numeric_agent_suffix() -> TestResult {
        use crate::decoder::Decoder;

        let value = "hello_world@s.whatsapp.net";
        let node = Node::new("msg", Attrs::new(), Some(NodeContent::String(value.into())));

        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
        encoder.write_node(&node)?;

        let mut decoder = Decoder::new(&buffer[1..]);
        let decoded = decoder.read_node_ref()?.to_owned();
        match decoded.content {
            Some(NodeContent::String(s)) => assert_eq!(s, value),
            other => panic!("Expected string content, got {:?}", other),
        }
        Ok(())
    }

    /// Regression test: AD_JID domain_type must be derived from the server field,
    /// not from jid.agent.
    ///
    /// The binary AD_JID format is: [0xF7] [domain_type] [device] [user_string]
    /// where domain_type encodes the server: 0=s.whatsapp.net, 1=lid, 128=hosted.
    ///
    /// A previous bug wrote `jid.agent` (always 0) instead of the domain_type,
    /// causing LID JIDs to be encoded as s.whatsapp.net JIDs. The real WhatsApp
    /// server rejected these with error 421, while our mock server accepted them
    /// because it doesn't validate domain_type — hence e2e tests didn't catch it.
    #[test]
    fn test_ad_jid_domain_type_lid() -> TestResult {
        // Encode a LID device JID as a node attribute
        let lid_jid = Jid::lid_device("236395184570386", 39);
        let node = NodeBuilder::new("to").attr("jid", lid_jid).build();

        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
        encoder.write_node(&node)?;

        // Find the AD_JID marker (0xF7 = 247) in the encoded bytes
        let ad_jid_pos = buffer
            .iter()
            .position(|&b| b == token::AD_JID)
            .expect("AD_JID token (0xF7) must be present for device JID");

        // Byte after AD_JID is domain_type: must be 1 for "lid"
        let domain_type = buffer[ad_jid_pos + 1];
        assert_eq!(
            domain_type, 1,
            "LID JID must encode domain_type=1 (lid), got {domain_type} (0=whatsapp, 128=hosted)"
        );

        // Byte after domain_type is device
        let device = buffer[ad_jid_pos + 2];
        assert_eq!(device, 39, "Device byte must be 39");

        Ok(())
    }

    #[test]
    fn test_ad_jid_domain_type_whatsapp() -> TestResult {
        let pn_jid = Jid::pn_device("551199887766", 33);
        let node = NodeBuilder::new("to").attr("jid", pn_jid).build();

        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
        encoder.write_node(&node)?;

        let ad_jid_pos = buffer
            .iter()
            .position(|&b| b == token::AD_JID)
            .expect("AD_JID token must be present for device JID");

        let domain_type = buffer[ad_jid_pos + 1];
        assert_eq!(
            domain_type, 0,
            "s.whatsapp.net JID must encode domain_type=0, got {domain_type}"
        );

        Ok(())
    }

    #[test]
    fn test_ad_jid_domain_type_whatsapp_ignores_hidden_agent() -> TestResult {
        use crate::decoder::Decoder;

        let mut pn_jid = Jid::pn_device("551199887766", 33);
        pn_jid.agent = 2;
        let node = NodeBuilder::new("to").attr("jid", pn_jid.clone()).build();

        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
        encoder.write_node(&node)?;

        let ad_jid_pos = buffer
            .iter()
            .position(|&b| b == token::AD_JID)
            .expect("AD_JID token must be present for device JID");

        assert_eq!(
            buffer[ad_jid_pos + 1],
            0,
            "PN JID must encode the WA Web domain_type=0 even if a hidden agent is present"
        );

        let decoded = Decoder::new(&buffer[1..]).read_node_ref()?.to_owned();
        let decoded_jid = decoded
            .attrs()
            .optional_jid("jid")
            .expect("jid attr must decode");
        assert!(pn_jid.is_same_chat_as(&decoded_jid));
        assert_eq!(decoded_jid.agent, 0);

        Ok(())
    }

    /// Verify that string-encoded JIDs and direct Jid-encoded JIDs produce
    /// identical bytes AND decode back to the same JID. This catches any
    /// divergence between the two encoding paths (root cause of the domain_type
    /// bug) and ensures encode→decode round-trip fidelity for all server types.
    #[test]
    fn test_jid_string_vs_direct_encoding_matches() -> TestResult {
        use crate::decoder::Decoder;

        let test_cases: Vec<Jid> = vec![
            Jid::lid_device("236395184570386", 39),     // LID with device
            Jid::pn_device("551199887766", 33),         // PN with device
            Jid::lid("236395184570386"),                // LID primary (device 0)
            Jid::pn("551199887766"),                    // PN primary (device 0)
            "5511999887766:99@hosted".parse().unwrap(), // HOSTED device
            "100000012345678:99@hosted.lid".parse().unwrap(), // HOSTED_LID device
        ];

        for jid in test_cases {
            // Path 1: string encoding (known correct — uses parse_jid_meta)
            let node_str = NodeBuilder::new("to").attr("jid", jid.to_string()).build();

            // Path 2: direct Jid encoding (uses write_jid_owned)
            let node_jid = NodeBuilder::new("to").attr("jid", jid.clone()).build();

            let mut buf_str = Vec::new();
            Encoder::new(Cursor::new(&mut buf_str))?.write_node(&node_str)?;

            let mut buf_jid = Vec::new();
            Encoder::new(Cursor::new(&mut buf_jid))?.write_node(&node_jid)?;

            assert_eq!(
                buf_str, buf_jid,
                "String vs direct Jid encoding must produce identical bytes for {jid}"
            );

            // Round-trip: decode the encoded bytes and verify the JID is preserved.
            // Skip version byte (first byte) then decode.
            let mut decoder = Decoder::new(&buf_jid[1..]);
            let decoded_node = decoder.read_node_ref()?.to_owned();
            let decoded_jid: Jid = decoded_node
                .attrs()
                .optional_jid("jid")
                .expect("jid attr must round-trip as JID");

            assert_eq!(
                jid.user, decoded_jid.user,
                "Round-trip user mismatch for {jid}"
            );
            assert_eq!(
                jid.device, decoded_jid.device,
                "Round-trip device mismatch for {jid}"
            );
            assert_eq!(
                jid.server, decoded_jid.server,
                "Round-trip server mismatch for {jid}"
            );
        }

        Ok(())
    }

    /// Pin domain_type for direct-constructed Hosted/HostedLid JIDs (default
    /// `agent=0`); pre-#391 these encoded as `0` instead of `128`/`129`.
    #[test]
    fn test_direct_constructed_hosted_encodes_correct_domain_type() -> TestResult {
        let mut hosted = Jid::new("100000000000001", jid::Server::Hosted);
        hosted.device = 99;
        assert_eq!(
            hosted.agent, 0,
            "default agent for direct construction is 0"
        );

        let mut hosted_lid = Jid::new("100000000000002", jid::Server::HostedLid);
        hosted_lid.device = 99;
        assert_eq!(hosted_lid.agent, 0);

        for (jid, expected) in [(&hosted, 128u8), (&hosted_lid, 129u8)] {
            let node = NodeBuilder::new("to").attr("jid", jid.clone()).build();
            let mut buf = Vec::new();
            Encoder::new(Cursor::new(&mut buf))?.write_node(&node)?;

            let pos = buf
                .iter()
                .position(|&b| b == token::AD_JID)
                .expect("AD_JID marker present");
            assert_eq!(
                buf[pos + 1],
                expected,
                "direct-constructed {jid} must emit domain_type {expected} \
                 (pre-#391 would have emitted agent=0)"
            );
        }
        Ok(())
    }

    /// Regression test: strings at the PACKED_MAX boundary must be classified
    /// normally, while strings above it must be emitted as raw bytes (skipping
    /// SipHash/PHF classification entirely).
    #[test]
    fn test_long_string_skips_classification() -> TestResult {
        use crate::decoder::Decoder;
        use crate::marshal::marshal;

        let at_boundary = "0".repeat(token::PACKED_MAX as usize); // 127 nibble chars
        let over_boundary = "0".repeat(token::PACKED_MAX as usize + 1); // 128 chars

        // 127-char all-digit string is nibble-packable
        let node_at = Node::new(
            "test",
            Attrs::new(),
            Some(NodeContent::String(at_boundary.as_str().into())),
        );
        let encoded_at = marshal(&node_at)?;

        // 128-char string must be emitted as raw bytes (BINARY_8 + length)
        let node_over = Node::new(
            "test",
            Attrs::new(),
            Some(NodeContent::String(over_boundary.as_str().into())),
        );
        let encoded_over = marshal(&node_over)?;

        // The 127-char string should be packed (shorter encoding than raw)
        assert!(
            encoded_at.len() < encoded_over.len(),
            "127-char nibble string should pack smaller than 128-char raw: {} vs {}",
            encoded_at.len(),
            encoded_over.len(),
        );

        // The 128-char content must be encoded as BINARY_8 + 128 (raw bytes).
        // Find the [BINARY_8, 128] pair — the first BINARY_8 is for the tag "test".
        let has_raw_128 = encoded_over
            .windows(2)
            .any(|w| w[0] == token::BINARY_8 && w[1] == 128);
        assert!(
            has_raw_128,
            "128-char string must contain BINARY_8 + length=128 sequence"
        );

        // Both must round-trip correctly (skip version byte at [0])
        let decoded_at = Decoder::new(&encoded_at[1..]).read_node_ref()?.to_owned();
        let decoded_over = Decoder::new(&encoded_over[1..]).read_node_ref()?.to_owned();

        match &decoded_at.content {
            Some(NodeContent::String(s)) => assert_eq!(s.as_str(), at_boundary),
            Some(NodeContent::Bytes(b)) => {
                assert_eq!(std::str::from_utf8(b).unwrap(), at_boundary)
            }
            other => panic!("Expected string/bytes content, got {:?}", other),
        }
        match &decoded_over.content {
            Some(NodeContent::Bytes(b)) => {
                assert_eq!(std::str::from_utf8(b).unwrap(), over_boundary)
            }
            other => panic!(
                "Expected bytes content for 128-char string, got {:?}",
                other
            ),
        }

        Ok(())
    }

    /// Regression: AD_JID only round-trips for the 4 servers whose domain_type
    /// the decoder maps back (Pn/Lid/Hosted/HostedLid). Anything else
    /// (bot/group/broadcast/newsletter/...) must go through JID_PAIR so the
    /// server string survives. Matches whatsmeow `writeJID` and WA Web
    /// `WAWap.De` (`WapJid.create` for non-AD-capable servers).
    #[test]
    fn test_bot_jid_with_device_round_trips_via_jid_pair() -> TestResult {
        use crate::decoder::Decoder;

        for value in [
            "867051314767696@bot",
            "867051314767696:0@bot",
            "120363021033254949@g.us",
            "12345@broadcast",
            "12345@newsletter",
        ] {
            let node = NodeBuilder::new("msg").attr("from", value).build();

            let mut buffer = Vec::new();
            let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
            encoder.write_node(&node)?;

            // AD_JID (0xF7) must NOT appear for any of these — they use JID_PAIR
            // (0xF8) or raw bytes.
            assert!(
                !buffer.contains(&token::AD_JID),
                "AD_JID must not be emitted for {value} (would lose the server)"
            );

            let decoded = Decoder::new(&buffer[1..]).read_node_ref()?.to_owned();
            let from_attr = decoded
                .attrs
                .get("from")
                .expect("from attr must survive the round-trip");
            let got = from_attr.to_string();
            // device :0 is equivalent to no device for these servers; either
            // form is acceptable as long as the server is preserved.
            let expected_user_server = value.split(':').next().unwrap_or(value);
            let expected_server = value.split('@').nth(1).unwrap();
            assert!(
                got.ends_with(&format!("@{expected_server}")),
                "round-trip lost the server for {value}: got {got}",
            );
            assert!(
                got.starts_with(expected_user_server.split('@').next().unwrap())
                    || got.starts_with(value.split('@').next().unwrap()),
                "round-trip lost the user for {value}: got {got}",
            );
        }
        Ok(())
    }

    /// `@call` must round-trip via JID_PAIR instead of failing the whole node decode.
    #[test]
    fn test_call_jid_round_trips_via_jid_pair() -> TestResult {
        use crate::decoder::Decoder;

        let node = NodeBuilder::new("call").attr("from", "12345@call").build();
        let mut buffer = Vec::new();
        let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
        encoder.write_node(&node)?;
        assert!(
            !buffer.contains(&token::AD_JID),
            "AD_JID must not be emitted for @call (would lose the server)"
        );

        let decoded = Decoder::new(&buffer[1..]).read_node_ref()?.to_owned();
        let from = decoded
            .attrs
            .get("from")
            .expect("from attr must survive the round-trip");
        assert_eq!(from.to_string(), "12345@call");
        Ok(())
    }

    /// The AD form spends a single byte on the device, so a PN/LID device past
    /// 255 has nowhere to go and the encoder says so instead of truncating it
    /// into a different device. Interop carries its own `u16` device field and
    /// is unaffected, which is why the limit cannot live on `Jid` itself.
    #[test]
    fn ad_jid_device_is_one_byte_wide_unlike_interop() -> TestResult {
        let encode = |jid: Jid| -> Result<()> {
            let node = NodeBuilder::new("msg").attr("from", jid).build();
            let mut buffer = Vec::new();
            let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
            encoder.write_node(&node)
        };

        encode(Jid::pn_device("5511987650001", 255)).expect("255 is the widest AD device");
        let err = encode(Jid::pn_device("5511987650001", 256))
            .expect_err("256 does not fit the AD device byte");
        assert!(
            err.to_string().contains("out of range"),
            "the error must name the device, got {err}"
        );

        let interop = Jid {
            user: "5511987650001".into(),
            server: jid::Server::Interop,
            agent: 0,
            device: 65535,
            integrator: 7,
        };
        encode(interop).expect("interop spends a full u16 on the device");
        Ok(())
    }

    /// Same invariant as above but exercised through the typed
    /// `NodeValue::Jid` path (write_jid_owned + size estimators), which
    /// previously ignored the server check and emitted AD_JID for any
    /// device > 0 — silently mapping the server back to Pn on decode.
    #[test]
    fn test_typed_non_ad_jid_with_device_round_trips_via_jid_pair() -> TestResult {
        use crate::decoder::Decoder;
        use std::str::FromStr;

        for value in [
            // Bot devices, broadcast/newsletter with explicit device — all
            // non-AD-capable servers. The decoder cannot recover the server
            // from the AD_JID domain_type, so the encoder must avoid AD_JID.
            "867051314767696:0@bot",
            "12345:5@broadcast",
            "67890:9@newsletter",
        ] {
            let jid = Jid::from_str(value)?;
            let node = NodeBuilder::new("msg").attr("from", jid.clone()).build();

            let mut buffer = Vec::new();
            let mut encoder = Encoder::new(Cursor::new(&mut buffer))?;
            encoder.write_node(&node)?;

            assert!(
                !buffer.contains(&token::AD_JID),
                "typed JID {value} must NOT emit AD_JID (decoder would drop the server)"
            );

            let decoded = Decoder::new(&buffer[1..]).read_node_ref()?.to_owned();
            let from = decoded
                .attrs
                .get("from")
                .expect("from attr must survive round-trip")
                .to_jid()
                .expect("from attr decodes back to a Jid");
            assert_eq!(
                from.server, jid.server,
                "round-trip lost the server for typed {value}"
            );
            assert_eq!(
                from.user, jid.user,
                "round-trip lost the user for typed {value}"
            );
        }
        Ok(())
    }

    /// A `Jid` user may itself contain `@`. Passing it through `write_string`
    /// would classify it as another JID and emit a nested JID token after the
    /// outer JID token, which the decoder now rejects inside a JID. These
    /// users must go out as plain bytes in both the JID_PAIR and AD_JID forms
    /// and round-trip back to the same user and server.
    #[test]
    fn jid_user_containing_at_sign_round_trips() -> TestResult {
        use crate::decoder::Decoder;
        use crate::marshal::{marshal, marshal_exact, marshal_ref_exact};

        const AT_USER: &str = "a@s.whatsapp.net";

        let cases = [
            Jid::new(AT_USER, jid::Server::Pn),
            Jid::pn_device(AT_USER, 3),
        ];
        for jid in cases {
            let node = NodeBuilder::new("msg")
                .attr("jid", jid.clone())
                .attr("after", "12345")
                .build();
            let bytes = marshal(&node)?;
            assert_eq!(
                marshal_exact(&node)?,
                bytes,
                "exact marshal must agree with marshal for {jid}"
            );
            let node_ref = node.as_node_ref();
            assert_eq!(
                marshal_ref_exact(&node_ref)?,
                bytes,
                "exact ref marshal must agree with marshal for {jid}"
            );

            let mut plain_user = vec![token::BINARY_8, AT_USER.len() as u8];
            plain_user.extend_from_slice(AT_USER.as_bytes());
            assert!(
                bytes
                    .windows(plain_user.len())
                    .any(|w| w == plain_user.as_slice()),
                "user with @ must be written as plain bytes for {jid}: {bytes:?}"
            );

            let decoded = Decoder::new(&bytes[1..]).read_node_ref()?.to_owned();
            let decoded_jid = decoded
                .attrs()
                .optional_jid("jid")
                .expect("jid attr must decode");
            assert_eq!(decoded_jid.user, jid.user, "round-trip user for {jid}");
            assert_eq!(
                decoded_jid.server, jid.server,
                "round-trip server for {jid}"
            );
            assert_eq!(
                decoded_jid.device, jid.device,
                "round-trip device for {jid}"
            );
            assert_eq!(
                decoded
                    .attrs
                    .get("after")
                    .map(ToString::to_string)
                    .as_deref(),
                Some("12345"),
                "attr after an @ user must stay aligned for {jid}"
            );
        }
        Ok(())
    }

    /// A string with a second `@` is not a JID: its server part would be
    /// classified and nested inside the JID token, which the decoder rejects.
    /// The whole string must go out as plain bytes and read back unchanged.
    #[test]
    fn multi_at_sign_string_is_written_as_plain_bytes() -> TestResult {
        use crate::decoder::Decoder;
        use crate::marshal::{marshal, marshal_exact, marshal_ref_exact};

        const MULTI_AT: &str = "a@b@s.whatsapp.net";

        let node = NodeBuilder::new("msg")
            .attr("jid", MULTI_AT)
            .attr("after", "12345")
            .build();
        let bytes = marshal(&node)?;
        assert_eq!(marshal_exact(&node)?, bytes, "exact marshal must agree");
        let node_ref = node.as_node_ref();
        assert_eq!(
            marshal_ref_exact(&node_ref)?,
            bytes,
            "exact ref marshal must agree"
        );

        let mut plain = vec![token::BINARY_8, MULTI_AT.len() as u8];
        plain.extend_from_slice(MULTI_AT.as_bytes());
        assert!(
            bytes.windows(plain.len()).any(|w| w == plain.as_slice()),
            "multi-@ string must be written as plain bytes: {bytes:?}"
        );

        let decoded = Decoder::new(&bytes[1..]).read_node_ref()?.to_owned();
        assert_eq!(
            decoded.attrs.get("jid").map(ToString::to_string).as_deref(),
            Some(MULTI_AT),
            "multi-@ string must read back unchanged"
        );
        assert_eq!(
            decoded
                .attrs
                .get("after")
                .map(ToString::to_string)
                .as_deref(),
            Some("12345"),
            "attr after a multi-@ string must stay aligned"
        );
        Ok(())
    }

    /// INTEROP_JID has the same nested-token hazard for its user. The
    /// outbound form carries no trailing server (see `write_interop_jid`), so
    /// this is asserted on the bytes and on exact-marshal agreement rather
    /// than by a local decode round-trip, mirroring
    /// `interop_jid_carries_its_integrator_onto_the_wire`.
    #[test]
    fn interop_jid_user_containing_at_sign_is_written_as_plain_bytes() -> TestResult {
        use crate::marshal::{marshal, marshal_exact, marshal_ref_exact};

        const AT_USER: &str = "a@s.whatsapp.net";
        let jid = Jid {
            user: AT_USER.into(),
            server: jid::Server::Interop,
            agent: 0,
            device: 7,
            integrator: 300,
        };
        let node = NodeBuilder::new("msg")
            .attr("jid", jid)
            .attr("after", "12345")
            .build();
        let bytes = marshal(&node)?;
        assert_eq!(marshal_exact(&node)?, bytes);
        let node_ref = node.as_node_ref();
        assert_eq!(marshal_ref_exact(&node_ref)?, bytes);

        let pos = bytes
            .iter()
            .position(|&b| b == token::INTEROP_JID)
            .expect("INTEROP_JID token must be present");
        let mut expected = vec![token::BINARY_8, AT_USER.len() as u8];
        expected.extend_from_slice(AT_USER.as_bytes());
        expected.extend_from_slice(&7u16.to_be_bytes());
        expected.extend_from_slice(&300u16.to_be_bytes());
        assert_eq!(
            &bytes[pos + 1..pos + 1 + expected.len()],
            expected.as_slice(),
            "interop user with @ must be plain bytes followed by device and integrator"
        );
        Ok(())
    }

    /// Control for the @-user path. An ordinary numeric user keeps its
    /// existing compact packed encoding in every JID form instead of
    /// switching to plain bytes.
    #[test]
    fn ordinary_jid_user_keeps_compact_encoding() -> TestResult {
        use crate::decoder::Decoder;
        use crate::marshal::{marshal, marshal_exact};

        let interop = Jid {
            user: "12345".into(),
            server: jid::Server::Interop,
            agent: 0,
            device: 7,
            integrator: 300,
        };
        for (jid, tag, extra) in [
            (Jid::pn("12345"), token::JID_PAIR, 0),
            (Jid::pn_device("12345", 3), token::AD_JID, 2),
            (interop, token::INTEROP_JID, 0),
        ] {
            let node = NodeBuilder::new("msg").attr("jid", jid.clone()).build();
            let bytes = marshal(&node)?;
            assert_eq!(marshal_exact(&node)?, bytes, "exact marshal for {jid}");

            let pos = bytes
                .iter()
                .position(|&b| b == tag)
                .expect("JID token must be present");
            assert_eq!(
                bytes[pos + 1 + extra],
                token::NIBBLE_8,
                "ordinary user must stay nibble-packed for {jid}"
            );

            if tag != token::INTEROP_JID {
                let decoded = Decoder::new(&bytes[1..]).read_node_ref()?.to_owned();
                let decoded_jid = decoded
                    .attrs()
                    .optional_jid("jid")
                    .expect("jid attr must decode");
                assert_eq!(decoded_jid.user, jid.user, "round-trip user for {jid}");
                assert_eq!(
                    decoded_jid.server, jid.server,
                    "round-trip server for {jid}"
                );
                assert_eq!(
                    decoded_jid.device, jid.device,
                    "round-trip device for {jid}"
                );
            }
        }
        Ok(())
    }

    /// Non-JID strings containing `@` whose suffix is not a known WhatsApp JID
    /// server (emails, handles, theme ids, etc.) must be written as plain bytes
    /// rather than `JID_PAIR`. Emitting `JID_PAIR` causes `read_jid_pair` to
    /// reject the stanza with an unknown-server error and strips `:N`/`_N`
    /// suffixes before `@`.
    #[test]
    fn unknown_server_at_strings_are_written_as_plain_bytes_and_round_trip() -> TestResult {
        use crate::marshal::{
            marshal, marshal_exact, marshal_ref_exact, marshal_shallow, unmarshal_packed_ref,
        };

        let cases = [
            "alice@example.com",
            "@alice",
            "foo@",
            "Royal-Blue@Tonal",
            "user:2@example.com",
            "item_1@shop.co",
            "host.3@example.com",
        ];

        for value in cases {
            let node = NodeBuilder::new("msg")
                .attr("email", value)
                .attr("after", "12345")
                .build();
            let bytes = marshal(&node)?;
            assert_eq!(marshal_exact(&node)?, bytes, "exact marshal for {value:?}");
            let node_ref = node.as_node_ref();
            assert_eq!(
                marshal_ref_exact(&node_ref)?,
                bytes,
                "exact ref marshal for {value:?}"
            );
            assert_eq!(
                marshal_shallow(&node)?,
                bytes,
                "shallow marshal for {value:?}"
            );

            assert!(
                !bytes.contains(&token::JID_PAIR) && !bytes.contains(&token::AD_JID),
                "non-JID string {value:?} must not emit JID tokens: {bytes:?}"
            );
            let mut plain = vec![token::BINARY_8, value.len() as u8];
            plain.extend_from_slice(value.as_bytes());
            assert!(
                bytes.windows(plain.len()).any(|w| w == plain.as_slice()),
                "non-JID string {value:?} must be written as plain BINARY_8 bytes: {bytes:?}"
            );

            let decoded = unmarshal_packed_ref(&bytes)?.to_owned();
            assert_eq!(
                decoded.attrs.get("email"),
                Some(&NodeValue::String(value.into())),
                "non-JID string {value:?} must round-trip unchanged as a string"
            );
            assert_eq!(
                decoded.attrs.get("after"),
                Some(&NodeValue::String("12345".into())),
                "following attribute must remain aligned for {value:?}"
            );
        }
        Ok(())
    }
}
