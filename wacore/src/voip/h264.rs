//! H.264 Annex-B handling for the video media plane: NAL splitting, RFC 6184
//! packetization (single NAL / FU-A out, single NAL / STAP-A / FU-A in), and an
//! access-unit splitter for byte streams delimited by AUD NALs.
//!
//! The library never encodes or decodes pixels — callers hand us pre-encoded
//! Annex-B access units and receive reassembled ones. Pure, no-Tokio, wasm-safe.

/// Largest RTP payload we emit before fragmenting a NAL into FU-A units.
///
/// WhatsApp's iOS sender fills FU-A payloads up to 960 bytes in a live call. With the 28-byte
/// video RTP header and a WARP MI tag of at most 20 bytes, such a packet is at most 1008 bytes,
/// inside the 1163 bytes an SCTP DATA chunk can carry within the relay association's 1191-byte
/// MTU, so no fragment is split again below RTP.
pub const H264_SINGLE_NAL_MAX: usize = 960;
/// Largest FU-A fragment body: `H264_SINGLE_NAL_MAX` minus indicator + FU header.
const H264_FUA_FRAG_MAX: usize = H264_SINGLE_NAL_MAX - 2;
/// Reassembly cap: a "NAL" that grows past this is garbage or an attack, not video.
pub const H264_MAX_AU_BYTES: usize = 4 * 1024 * 1024;

const NAL_TYPE_IDR: u8 = 5;
const NAL_TYPE_SEI: u8 = 6;
const NAL_TYPE_SPS: u8 = 7;
const NAL_TYPE_PPS: u8 = 8;
const NAL_TYPE_AUD: u8 = 9;
const NAL_TYPE_STAP_A: u8 = 24;
const NAL_TYPE_FU_A: u8 = 28;

const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// One received access unit, reassembled back into Annex-B form.
/// One received access unit. The neutral [`VideoFrame`] is the one
/// definition, so the engine's reassembly and the public sink carry the same type.
pub use crate::voip_control::VideoFrame;

impl VideoFrame {
    pub fn new(data: Vec<u8>) -> Self {
        let keyframe = au_is_keyframe(&data);
        Self {
            data,
            keyframe,
            orientation: 0,
            sender: None,
            device: None,
            pid: None,
            timestamp: 0,
            generation: 0,
        }
    }
}

pub fn nal_unit_type(nal: &[u8]) -> u8 {
    nal.first().map(|b| b & 0x1f).unwrap_or(0)
}

/// RFC 6184 §5.4: single NAL unit types carried in RTP are 1..=23 (0 is unspecified and 24..=31
/// are RTP aggregation/fragmentation packetization types).
#[inline]
fn is_single_nal_type(unit_type: u8) -> bool {
    (1..=23).contains(&unit_type)
}

/// `first_mb_in_slice` of a VCL NAL: the first Exp-Golomb code of the slice
/// header, 0 on a picture's first slice and nonzero after it. Returns `None`
/// when the NAL is too short to read or carries no decodable code.
/// Emulation-prevention bytes are removed
/// before reading, so `00 00 03` never parses as leading zeros.
fn first_mb_in_slice(nal: &[u8]) -> Option<u32> {
    const MAX_BYTES: usize = 8;
    let mut raw = [0u8; MAX_BYTES];
    let mut len = 0;
    let mut zeros = 0u8;
    for &byte in nal.iter().skip(1) {
        if zeros >= 2 && byte == 0x03 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0x00 { zeros + 1 } else { 0 };
        if len == MAX_BYTES {
            break;
        }
        raw[len] = byte;
        len += 1;
    }
    let total_bits = len * 8;
    let mut consumed = 0usize;
    let bit_at = |pos: usize| -> u8 {
        let byte = raw[pos / 8];
        (byte >> (7 - pos % 8)) & 1
    };
    let mut leading = 0u32;
    loop {
        if consumed >= total_bits {
            return None;
        }
        if bit_at(consumed) != 0 {
            break;
        }
        consumed += 1;
        leading += 1;
        if leading > 31 {
            return None;
        }
    }
    consumed += 1;
    if consumed + leading as usize > total_bits {
        return None;
    }
    let mut value = 0u32;
    for _ in 0..leading {
        value = (value << 1) | u32::from(bit_at(consumed));
        consumed += 1;
    }
    Some((1u32 << leading).wrapping_sub(1).wrapping_add(value))
}

// Match the unpacker's retained prefix when a length or trailing byte is malformed.
fn stap_only_later_slices(payload: &[u8]) -> bool {
    let mut rest = &payload[1..];
    let mut found = false;
    while !rest.is_empty() {
        let Some(length) = rest.get(..2) else {
            break;
        };
        let len = u16::from_be_bytes([length[0], length[1]]) as usize;
        rest = &rest[2..];
        if len == 0 || len > rest.len() {
            break;
        }
        let nal = &rest[..len];
        if !matches!(nal_unit_type(nal), 1 | 2 | NAL_TYPE_IDR)
            || !first_mb_in_slice(nal).is_some_and(|mb| mb > 0)
        {
            return false;
        }
        found = true;
        rest = &rest[len..];
    }
    found
}

/// Iterate the NAL units of an Annex-B buffer (start codes stripped, empty NALs skipped).
pub fn split_annexb(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    SplitAnnexB { data, pos: 0 }
}

struct SplitAnnexB<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Iterator for SplitAnnexB<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        loop {
            let start = find_start_code(self.data, self.pos)?;
            let nal_begin = start.end;
            let nal_end = match find_start_code(self.data, nal_begin) {
                Some(next) => next.begin,
                None => self.data.len(),
            };
            self.pos = nal_end;
            let nal = &self.data[nal_begin..nal_end];
            if !nal.is_empty() {
                return Some(nal);
            }
        }
    }
}

struct StartCode {
    /// Index of the first byte of the start code (including a leading zero of
    /// the 4-byte form).
    begin: usize,
    /// Index of the first NAL byte after the start code.
    end: usize,
}

fn find_start_code(data: &[u8], from: usize) -> Option<StartCode> {
    let hay = data.get(from..)?;
    let mut i = 0;
    while i + 3 <= hay.len() {
        if hay[i] == 0 && hay[i + 1] == 0 {
            if hay[i + 2] == 1 {
                // Fold a preceding zero into the start code so AU slicing keeps
                // the conventional 4-byte form intact.
                let begin = if i > 0 && hay[i - 1] == 0 { i - 1 } else { i };
                return Some(StartCode {
                    begin: from + begin,
                    end: from + i + 3,
                });
            }
            if hay[i + 2] == 0 {
                i += 1;
                continue;
            }
        }
        i += 1;
    }
    None
}

/// True when the AU contains an IDR slice or parameter set — the points a
/// decoder can (re)sync from. Use [`au_has_idr`] instead to gate a *resume*
/// after loss: a parameter-set-only AU is a sync marker but not a decodable
/// restart on its own.
pub fn au_is_keyframe(au: &[u8]) -> bool {
    split_annexb(au).any(|nal| {
        matches!(
            nal_unit_type(nal),
            NAL_TYPE_IDR | NAL_TYPE_SPS | NAL_TYPE_PPS
        )
    })
}

/// True when the AU carries an IDR slice — a self-contained decodable restart
/// point. Resuming a dropped stream here (rather than on any parameter set)
/// avoids handing the decoder dependent frames it can't decode yet.
pub fn au_has_idr(au: &[u8]) -> bool {
    split_annexb(au).any(|nal| nal_unit_type(nal) == NAL_TYPE_IDR)
}

/// Capacity a [`PacketizedAu`] keeps between frames. A 1080p keyframe packs into tens of KB,
/// so this holds an ordinary stream's working set without ever reallocating; an access unit
/// may be up to [`H264_MAX_AU_BYTES`] (4 MiB), and since the send path keeps one buffer for
/// the whole call, a single outlier frame would otherwise pin that much per video pipeline
/// until the call ended. `Vec<Vec<u8>>` did not have this problem: clearing it dropped every
/// fragment's allocation outright.
const PACKETIZED_AU_RETAINED_BYTES: usize = 128 * 1024;

/// Payload-count sibling of [`PACKETIZED_AU_RETAINED_BYTES`]: no fragment exceeds
/// `H264_SINGLE_NAL_MAX`, so this many boundaries cover the retained byte budget.
const PACKETIZED_AU_RETAINED_PAYLOADS: usize =
    PACKETIZED_AU_RETAINED_BYTES / H264_SINGLE_NAL_MAX + 1;

/// One access unit's RTP payloads, packed back-to-back in a single buffer.
///
/// The send path holds one across the whole call and hands it to [`packetize_au`] per
/// frame: clearing keeps both allocations, so a steady stream packetizes with zero
/// allocations after the first access unit. A `Vec<Vec<u8>>` instead allocates and frees
/// one buffer per fragment -- roughly 40 per 1080p keyframe, ~1200/s at 30 fps.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct PacketizedAu {
    data: Vec<u8>,
    /// End offset of each payload within `data`; a payload starts where the previous one
    /// ended (0 for the first), so the boundaries need one `usize` per payload, not two.
    ends: Vec<usize>,
}

impl PacketizedAu {
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&[u8]> {
        let end = *self.ends.get(index)?;
        let start = if index == 0 { 0 } else { self.ends[index - 1] };
        self.data.get(start..end)
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = &[u8]> {
        (0..self.len()).map(|i| self.get(i).unwrap_or_default())
    }

    /// Drop the previous access unit's payloads, keeping both allocations.
    fn clear(&mut self) {
        self.data.clear();
        self.ends.clear();
    }

    /// Hand back the capacity an outlier frame grew, instead of pinning it for the rest of
    /// the call. Runs once the frame is packed, so it keys on what that frame actually
    /// needed: a stream that stays large never shrinks (and so never regrows), while one
    /// that spikes and returns to normal releases the excess on the very next frame.
    fn release_outlier_capacity(&mut self) {
        if self.data.len() <= PACKETIZED_AU_RETAINED_BYTES
            && self.data.capacity() > PACKETIZED_AU_RETAINED_BYTES
        {
            self.data.shrink_to(PACKETIZED_AU_RETAINED_BYTES);
        }
        if self.ends.len() <= PACKETIZED_AU_RETAINED_PAYLOADS
            && self.ends.capacity() > PACKETIZED_AU_RETAINED_PAYLOADS
        {
            self.ends.shrink_to(PACKETIZED_AU_RETAINED_PAYLOADS);
        }
    }

    /// Bytes currently reserved for payload storage. Test-only: the retention behaviour above
    /// is invisible through the payload accessors, so this is what pins it.
    #[cfg(test)]
    fn payload_capacity(&self) -> usize {
        self.data.capacity()
    }

    /// Close the payload whose bytes were just appended to `data`, recording its boundary.
    fn finish_payload(&mut self) {
        self.ends.push(self.data.len());
    }
}

impl core::ops::Index<usize> for PacketizedAu {
    type Output = [u8];

    fn index(&self, index: usize) -> &[u8] {
        self.get(index).expect("payload index out of range")
    }
}

/// Packetize one Annex-B access unit into WhatsApp RTP payloads (no RTP headers): each
/// media NAL goes out as a single-NAL payload when it fits, or a run of FU-A
/// fragments otherwise. Encoder-only AUDs are omitted, and SEI units are
/// omitted until the first VCL NAL: supplemental metadata no decoder needs
/// for rendering that would otherwise take NALU index 0 from SPS ahead of an
/// IDR. `out` is cleared and refilled so the send path can reuse one buffer
/// per AU.
pub fn packetize_au(au: &[u8], out: &mut PacketizedAu) {
    packetize_au_inner(au, out, false);
}

/// [`packetize_au`] preserving every SEI unit, for the explicit opt-in case of
/// a peer that needs the metadata. The default strips leading SEI; callers
/// keep it only deliberately, never by accident.
pub fn packetize_au_keep_sei(au: &[u8], out: &mut PacketizedAu) {
    packetize_au_inner(au, out, true);
}

fn packetize_au_inner(au: &[u8], out: &mut PacketizedAu, keep_sei: bool) {
    out.clear();
    let mut seen_vcl = false;
    // Open STAP-A aggregation, if any: byte offset of its indicator in
    // `out.data`, plus the F bit (OR) and NRI (max) accumulated over its
    // members. Small non-VCL NALs (parameter sets) pack into one payload; the
    // indicator is backpatched at flush once every member is known.
    let mut stap: Option<(usize, u8, u8)> = None;
    let flush_stap = |out: &mut PacketizedAu, stap: &mut Option<(usize, u8, u8)>| {
        if let Some((start, f, nri)) = stap.take() {
            out.data[start] = f | nri | NAL_TYPE_STAP_A;
            out.finish_payload();
        }
    };
    for nal in split_annexb(au) {
        let unit_type = nal_unit_type(nal);
        if unit_type == NAL_TYPE_AUD {
            continue;
        }
        if !keep_sei && !seen_vcl && unit_type == NAL_TYPE_SEI {
            continue;
        }
        if matches!(unit_type, 1..=5) {
            flush_stap(out, &mut stap);
            seen_vcl = true;
            if nal.len() <= H264_SINGLE_NAL_MAX {
                out.data.extend_from_slice(nal);
                out.finish_payload();
                continue;
            }
            fragment_nal(nal, out);
            continue;
        }
        // Non-VCL NAL: aggregate while the run fits, otherwise start a new
        // STAP-A. A lone oversized unit keeps the old single/FU-A fallback.
        let stap_cost = 2 + nal.len();
        let fits = match stap {
            Some((start, _, _)) => out.data.len() - start + stap_cost <= H264_SINGLE_NAL_MAX,
            None => stap_cost < H264_SINGLE_NAL_MAX,
        };
        if !fits {
            flush_stap(out, &mut stap);
            // Reconsider for a fresh aggregate: only a unit too big for even
            // an empty STAP-A keeps the standalone fallback.
            if stap_cost >= H264_SINGLE_NAL_MAX {
                if nal.len() <= H264_SINGLE_NAL_MAX {
                    out.data.extend_from_slice(nal);
                    out.finish_payload();
                } else {
                    fragment_nal(nal, out);
                }
                continue;
            }
        }
        match stap.as_mut() {
            Some((_, f, nri)) => {
                *f |= nal[0] & 0x80;
                *nri = (*nri).max(nal[0] & 0x60);
            }
            None => {
                let start = out.data.len();
                out.data.push(0);
                stap = Some((start, nal[0] & 0x80, nal[0] & 0x60));
            }
        }
        out.data
            .extend_from_slice(&(nal.len() as u16).to_be_bytes());
        out.data.extend_from_slice(nal);
    }
    flush_stap(out, &mut stap);
    out.release_outlier_capacity();
}

/// Fragment one oversized NAL into an FU-A run (RFC 6184 section 5.8).
///
/// The run uses as few fragments as [`H264_FUA_FRAG_MAX`] allows, and splits the body evenly
/// across them (sizes differ by at most one byte), as WhatsApp's own senders do. Filling every
/// fragment to the limit instead leaves a short tail packet that costs a packet's overhead and a
/// loss opportunity while carrying little of the NAL.
fn fragment_nal(nal: &[u8], out: &mut PacketizedAu) {
    let indicator = (nal[0] & 0xe0) | NAL_TYPE_FU_A;
    let orig_type = nal[0] & 0x1f;
    let mut body = &nal[1..];
    let n_frags = body.len().div_ceil(H264_FUA_FRAG_MAX);
    let (base, longer) = (body.len() / n_frags, body.len() % n_frags);
    for i in 0..n_frags {
        let (chunk, rest) = body.split_at(base + usize::from(i < longer));
        body = rest;
        let mut fu_header = orig_type;
        if i == 0 {
            fu_header |= 0x80; // S
        }
        if i == n_frags - 1 {
            fu_header |= 0x40; // E
        }
        out.data.push(indicator);
        out.data.push(fu_header);
        out.data.extend_from_slice(chunk);
        out.finish_payload();
    }
}

/// Access units completed but not yet returned can briefly exceed one when a
/// timestamp boundary and a marker land in the same packet; cap the backlog so
/// pathological loss can't grow it without bound.
const H264_MAX_READY_AUS: usize = 4;

/// What [`H264Depacketizer`] did with its input since the last
/// [`H264Depacketizer::take_stats`], one counter per way a picture can fail to
/// come out of it.
///
/// RTP loss is counted where sequence numbers are tracked; these are the
/// discards that happen to packets that DID arrive, which no loss counter sees.
/// Counts only: nothing here names a packet, a stream or its contents.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct H264DepacketizerStats {
    /// Access units handed out by [`H264Depacketizer::push`] or
    /// [`H264Depacketizer::pop_ready`].
    pub access_units_completed: u32,
    /// Access units closed by the next timestamp rather than by their marker
    /// packet. Still handed out, but likely missing their tail.
    pub access_units_without_marker: u32,
    /// Timestamps whose packets left no complete NAL by the time the next
    /// timestamp began: a picture that produced nothing at all.
    pub access_units_empty: u32,
    /// Completed access units dropped from the ready queue, which holds at most
    /// four.
    pub access_units_evicted: u32,
    /// Packets discarded because their timestamp is older than the access unit
    /// being assembled or the one last completed.
    pub packets_stale_timestamp: u32,
    /// Packets discarded because they belong to the access unit their marker
    /// already completed: its RTP timestamp, and its media time offset where
    /// the sender sends one.
    pub packets_completed_timestamp: u32,
    /// Access units that began on the RTP timestamp of the access unit before
    /// them and were told apart by a later media time offset or by a packet after
    /// the preceding marker (see [`H264Depacketizer::push_with_time_offset`]).
    pub access_units_shared_timestamp: u32,
    /// Partial FU-A NALs dropped because a fragment's sequence number skipped.
    pub fu_dropped_sequence_gap: u32,
    /// Partial FU-A NALs dropped because a new timestamp began before their end
    /// fragment.
    pub fu_dropped_timestamp_boundary: u32,
    /// Partial FU-A NALs dropped because another NAL, or the access unit's
    /// marker, arrived before their end fragment.
    pub fu_dropped_unterminated: u32,
    /// FU-A middle or end fragments ignored because no start fragment was on
    /// record: it was lost, or the partial was already dropped, including by
    /// the gap this very fragment revealed.
    pub fu_orphan_fragments: u32,
    /// NALs refused because they would grow a NAL or an access unit past
    /// [`H264_MAX_AU_BYTES`].
    pub nal_oversize_dropped: u32,
    /// Payloads with no usable NAL: empty, NAL type 0, a type this
    /// depacketizer does not support, or a truncated FU-A or STAP-A.
    pub payload_unusable: u32,
}

/// Largest change in a sender's media time offset, in milliseconds, still read
/// as the same picture on one RTP timestamp. Packets of one picture were
/// observed to differ by at most 1 ms (the offset crossing a millisecond
/// boundary while the picture goes out), and a picture sent on its
/// predecessor's RTP timestamp by a whole frame interval (about 67 ms at
/// 15 fps). 8 ms sits below the 16.7 ms interval of 60 fps video, with room
/// above the observed 1 ms. The rest of a picture -- its next FU fragment, or a
/// consecutive later slice -- overrides this heuristic, and so does a packet sent after a
/// picture's marker.
const SAME_PICTURE_OFFSET_MS: i32 = 8;

/// H.264's RTP clock, in ticks per millisecond (RFC 6184 §5.1: 90 kHz).
const H264_TICKS_PER_MS: i32 = 90;

/// Which picture a packet belongs to: its RTP timestamp and, where the sender
/// sends one, its media time offset.
#[derive(Clone, Copy, Debug)]
struct PictureKey {
    timestamp: u32,
    /// The media time offset of the picture's first packet.
    offset: Option<i16>,
    /// The offset of the first picture on this RTP timestamp, which the
    /// output timestamp is measured from.
    base_offset: Option<i16>,
    /// The least the output timestamp is moved past the RTP timestamp: one
    /// tick past the picture before it on the same RTP timestamp, so pictures
    /// whose offsets say otherwise, or that carry none, still come out in order
    /// and on timestamps of their own.
    min_advance: i32,
    /// The sequence number of the picture's latest packet.
    last_seq: u16,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PictureOrder {
    Same,
    /// A later RTP timestamp.
    Later,
    /// The same RTP timestamp, but a later picture by its offset.
    LaterShared,
    Earlier,
}

impl PictureKey {
    fn start(timestamp: u32, offset: Option<i16>, seq: u16) -> Self {
        Self {
            timestamp,
            offset,
            base_offset: offset,
            min_advance: 0,
            last_seq: seq,
        }
    }

    /// The next picture on this one's RTP timestamp, beginning with packet `seq`.
    fn next_on_timestamp(&self, offset: Option<i16>, seq: u16) -> Self {
        Self {
            offset,
            min_advance: self.advance().saturating_add(1),
            last_seq: seq,
            ..*self
        }
    }

    /// How far, in RTP ticks, the output timestamp lies past the RTP timestamp.
    fn advance(&self) -> i32 {
        let by_offset = match (self.offset, self.base_offset) {
            (Some(offset), Some(base)) => (i32::from(offset) - i32::from(base)) * H264_TICKS_PER_MS,
            _ => 0,
        };
        by_offset.max(self.min_advance)
    }

    /// The access unit's timestamp: its RTP timestamp, moved by its offset
    /// past the first picture that shared it, so two pictures on one RTP
    /// timestamp still reach playout a frame interval apart.
    fn output_timestamp(&self) -> u32 {
        self.timestamp.wrapping_add(self.advance() as u32)
    }

    fn order(&self, timestamp: u32, offset: Option<i16>) -> PictureOrder {
        if timestamp != self.timestamp {
            // Signed wrap-aware compare (RFC 3550).
            return if (timestamp.wrapping_sub(self.timestamp) as i32) > 0 {
                PictureOrder::Later
            } else {
                PictureOrder::Earlier
            };
        }
        // Without an offset on both sides the RTP timestamp alone names the picture.
        let (Some(ours), Some(theirs)) = (self.offset, offset) else {
            return PictureOrder::Same;
        };
        match i32::from(theirs) - i32::from(ours) {
            delta if delta.abs() <= SAME_PICTURE_OFFSET_MS => PictureOrder::Same,
            delta if delta > 0 => PictureOrder::LaterShared,
            _ => PictureOrder::Earlier,
        }
    }
}

/// Why a partial FU-A NAL is being dropped; see [`H264DepacketizerStats`].
#[derive(Clone, Copy)]
enum FuDrop {
    SequenceGap,
    TimestampBoundary,
    Unterminated,
    Oversize,
}

/// Reassemble RTP payloads back into Annex-B access units. Feed each payload
/// with its RTP sequence number, timestamp, and marker bit; a completed AU is
/// returned when its marker arrives OR when a new RTP timestamp begins the next
/// AU (so a lost marker packet doesn't merge two frames). Malformed or
/// partially-lost input degrades to dropped NALs, never a panic.
#[derive(Default)]
pub struct H264Depacketizer {
    au_buf: Vec<u8>,
    fu_buf: Vec<u8>,
    fu_active: bool,
    /// The sequence number the NEXT fragment of the in-progress FU must carry.
    /// FU-A fragments of one NAL are consecutive packets (RFC 6184 §5.8), so a
    /// gap means a lost fragment: the partial NAL is dropped rather than
    /// emitted truncated (silent corruption until the next keyframe).
    fu_next_seq: u16,
    /// The picture currently in `au_buf`. All packets of one AU share its RTP
    /// timestamp (RFC 3550), so a change marks a new AU even if the previous
    /// marker was lost.
    au_picture: Option<PictureKey>,
    /// Keeps a marker-completed AU closed when one of its packets arrives late.
    last_completed: Option<PictureKey>,
    /// Output timestamp of the AU the last pushed packet joined; `None` when it
    /// was discarded.
    last_packet_picture: Option<u32>,
    /// AUs completed but not yet returned, paired with their output timestamps.
    ready: std::collections::VecDeque<(u32, Vec<u8>)>,
    /// Survives [`Self::reset`]: a reset discards reassembly state, not the
    /// account of what happened to earlier input.
    stats: H264DepacketizerStats,
}

impl H264Depacketizer {
    pub fn reset(&mut self) {
        self.au_buf.clear();
        self.fu_buf.clear();
        self.fu_active = false;
        self.au_picture = None;
        self.last_completed = None;
        self.last_packet_picture = None;
        self.ready.clear();
    }

    /// Whether a [`Self::reset`] now would discard input: a partial access
    /// unit, a partial NAL, or a completed access unit not yet taken.
    pub fn holds_partial(&self) -> bool {
        !self.au_buf.is_empty() || self.fu_active || !self.ready.is_empty()
    }

    /// Hand back the counters accumulated since the previous call and start
    /// them again from zero, so a caller can fold them into its own totals.
    pub fn take_stats(&mut self) -> H264DepacketizerStats {
        std::mem::take(&mut self.stats)
    }

    fn queue_ready(&mut self, timestamp: u32, au: Vec<u8>) {
        if self.ready.len() >= H264_MAX_READY_AUS {
            self.ready.pop_front();
            self.stats.access_units_evicted = self.stats.access_units_evicted.saturating_add(1);
        }
        self.ready.push_back((timestamp, au));
    }

    /// Output timestamp of the access unit the last pushed packet joined, the
    /// one it will be handed out with; `None` when the packet was discarded.
    pub fn last_packet_timestamp(&self) -> Option<u32> {
        self.last_packet_picture
    }

    /// Take another completed AU while preserving its output timestamp.
    pub fn pop_ready(&mut self) -> Option<(u32, Vec<u8>)> {
        let next = self.ready.pop_front();
        if next.is_some() {
            self.stats.access_units_completed = self.stats.access_units_completed.saturating_add(1);
        }
        next
    }

    /// Close the buffered access unit at a marker packet, if it holds a NAL.
    fn complete_at_marker(&mut self, timestamp: u32, offset_ms: Option<i16>, seq: u16) {
        if self.au_buf.is_empty() {
            return;
        }
        self.drop_partial_fu(FuDrop::Unterminated);
        let completed = self
            .au_picture
            .take()
            .unwrap_or_else(|| PictureKey::start(timestamp, offset_ms, seq));
        self.last_completed = Some(completed);
        let au = std::mem::take(&mut self.au_buf);
        self.queue_ready(completed.output_timestamp(), au);
    }

    /// A lost end-fragment leaves a stale partial NAL; drop it rather than
    /// splice its bytes into the next NAL.
    fn drop_partial_fu(&mut self, reason: FuDrop) {
        if self.fu_active {
            let counter = match reason {
                FuDrop::SequenceGap => &mut self.stats.fu_dropped_sequence_gap,
                FuDrop::TimestampBoundary => &mut self.stats.fu_dropped_timestamp_boundary,
                FuDrop::Unterminated => &mut self.stats.fu_dropped_unterminated,
                FuDrop::Oversize => &mut self.stats.nal_oversize_dropped,
            };
            *counter = counter.saturating_add(1);
        }
        self.fu_buf.clear();
        self.fu_active = false;
    }

    fn append_nal(&mut self, nal: &[u8]) {
        if nal.is_empty() {
            return;
        }
        if self.au_buf.len() + START_CODE.len() + nal.len() > H264_MAX_AU_BYTES {
            self.stats.nal_oversize_dropped = self.stats.nal_oversize_dropped.saturating_add(1);
            return;
        }
        self.au_buf.extend_from_slice(&START_CODE);
        self.au_buf.extend_from_slice(nal);
    }

    fn note_unusable_payload(&mut self) {
        self.stats.payload_unusable = self.stats.payload_unusable.saturating_add(1);
    }

    /// [`Self::push_with_time_offset`] for a packet without a media time offset.
    pub fn push(
        &mut self,
        seq: u16,
        timestamp: u32,
        payload: &[u8],
        marker: bool,
    ) -> Option<(u32, Vec<u8>)> {
        self.push_with_time_offset(seq, timestamp, None, payload, marker)
    }

    /// Feed one RTP payload. `offset_ms` is the sender's media time offset
    /// (WhatsApp's video RTP extension element 6), when the packet carries one.
    ///
    /// The RTP timestamp alone does not always name a picture: an iPhone sender
    /// was observed sending a new picture on the previous picture's RTP
    /// timestamp, its offset one frame interval later (+65 to +70 ms at 15 fps,
    /// about +130 ms for two), filling the gap in its frame sequence. Read by
    /// timestamp alone, that whole picture was a late straggler of the one
    /// before and was discarded, breaking the reference chain until the next
    /// IDR. A packet on the timestamp of the AU before it, with an offset more
    /// than `SAME_PICTURE_OFFSET_MS` (8 ms) later and a sequence number after
    /// that AU's packets, begins a new AU, handed out at its RTP timestamp plus
    /// the offset's advance over the first picture on that timestamp (90 kHz).
    /// Without an offset on both packets, the RTP timestamp alone decides, as
    /// [`Self::push`] does, with two exceptions that read the sequence number,
    /// the marker and the payload instead: the rest of a picture (the next FU
    /// fragment, or a later slice immediately after the picture's latest packet) stays
    /// in it whatever its offset, and a packet sent after a picture's marker that
    /// could begin a picture begins the next one.
    pub fn push_with_time_offset(
        &mut self,
        seq: u16,
        timestamp: u32,
        offset_ms: Option<i16>,
        payload: &[u8],
        marker: bool,
    ) -> Option<(u32, Vec<u8>)> {
        self.last_packet_picture = None;
        // FU-A validation sits before picture selection, but its effects follow the
        // admission the open picture already gives this packet. The completed and
        // earlier discards below stay read-only, a rejected packet opens no picture,
        // and only a packet admitted to the open picture may end its partial NAL or
        // close it at a marker. The packet joins no picture association either way,
        // so it publishes no packet timestamp.
        if nal_unit_type(payload) == NAL_TYPE_FU_A
            && let Some(fu_header) = payload.get(1)
        {
            let fu_type = fu_header & 0x1f;
            let start = fu_header & 0x80 != 0;
            let end = fu_header & 0x40 != 0;
            let rejected = (start && end) || !is_single_nal_type(fu_type);
            // A continuation at the expected sequence number that names a different
            // NAL type than the start fragment cannot continue the partial.
            let mismatched = !rejected
                && !start
                && self.fu_active
                && seq == self.fu_next_seq
                && self.fu_buf.first().is_none_or(|b| b & 0x1f != fu_type);
            if rejected || mismatched {
                // Admission to the open picture, computed without mutating it. The
                // expected fragment of the partial FU stays in the picture whatever
                // its offset, as the matching continuation does below.
                let (fire, close_at_marker) = match self.au_picture.as_ref() {
                    Some(cur) => {
                        let completed_guard = self.last_completed.is_some_and(|completed| {
                            completed.timestamp == cur.timestamp
                                && timestamp == cur.timestamp
                                && (seq.wrapping_sub(completed.last_seq) as i16) <= 0
                        });
                        let same_au_continuation = !start
                            && self.fu_active
                            && timestamp == cur.timestamp
                            && seq == self.fu_next_seq;
                        let order = cur.order(timestamp, offset_ms);
                        if completed_guard
                            || (order == PictureOrder::Earlier && !same_au_continuation)
                        {
                            (false, false)
                        } else if order == PictureOrder::Same || same_au_continuation {
                            (true, true)
                        } else {
                            // A later picture would open here. A rejected header
                            // opens none and leaves the open picture untouched, so
                            // the next admitted packet still finds the boundary.
                            (rejected, false)
                        }
                    }
                    // No picture is open. Counting the packet here is the whole
                    // effect, so it cannot open the successor picture either.
                    None => (rejected, false),
                };
                if fire {
                    if close_at_marker {
                        if let Some(cur) = self.au_picture.as_mut()
                            && (seq.wrapping_sub(cur.last_seq) as i16) > 0
                        {
                            cur.last_seq = seq;
                        }
                        self.drop_partial_fu(FuDrop::Unterminated);
                        if marker {
                            self.complete_at_marker(timestamp, offset_ms, seq);
                        }
                    }
                    if rejected {
                        self.note_unusable_payload();
                    } else {
                        self.stats.fu_orphan_fragments =
                            self.stats.fu_orphan_fragments.saturating_add(1);
                    }
                    return self.pop_ready();
                }
            }
        }
        // A FU-A fragment after the first, which only continues a NAL.
        let fu_fragment = nal_unit_type(payload) == NAL_TYPE_FU_A
            && payload
                .get(1)
                .is_some_and(|header| header & 0x80 == 0 && is_single_nal_type(header & 0x1f));
        // The next fragment of the NAL being rebuilt: a new picture cannot begin mid-NAL.
        let continues_fu = fu_fragment
            && self.fu_active
            && seq == self.fu_next_seq
            && self
                .fu_buf
                .first()
                .is_some_and(|b| b & 0x1f == payload[1] & 0x1f);
        // A slice after a picture's first. First slices and parameter sets are what a picture
        // begins with, so they still mark a boundary whose marker was lost.
        let later_slice = match nal_unit_type(payload) {
            1 | 2 | NAL_TYPE_IDR => first_mb_in_slice(payload).is_some_and(|mb| mb > 0),
            NAL_TYPE_STAP_A => stap_only_later_slices(payload),
            NAL_TYPE_FU_A if payload.get(1).is_some_and(|h| h & 0xc0 == 0x80) => {
                matches!(payload[1] & 0x1f, 1 | 2 | NAL_TYPE_IDR)
                    && first_mb_in_slice(&payload[1..]).is_some_and(|mb| mb > 0)
            }
            _ => false,
        };
        if let Some(cur) = self.au_picture.as_mut() {
            // The preceding picture's sequence boundary still applies while this one is open.
            if let Some(completed) = self.last_completed
                && completed.timestamp == cur.timestamp
                && timestamp == cur.timestamp
                && (seq.wrapping_sub(completed.last_seq) as i16) <= 0
            {
                self.stats.packets_completed_timestamp =
                    self.stats.packets_completed_timestamp.saturating_add(1);
                return self.pop_ready();
            }
            let mut order = cur.order(timestamp, offset_ms);
            // The rest of the picture on its timestamp: the next fragment of its NAL, or a slice
            // immediately after its latest packet. It is the same picture however far its offset
            // moved. A large picture is paced out over
            // more than `SAME_PICTURE_OFFSET_MS`, in FU fragments or in slices of their own, and
            // splitting it there handed the decoder two broken halves.
            if timestamp == cur.timestamp
                && (continues_fu || (later_slice && seq == cur.last_seq.wrapping_add(1)))
            {
                order = PictureOrder::Same;
            }
            match order {
                PictureOrder::Same => {
                    if (seq.wrapping_sub(cur.last_seq) as i16) > 0 {
                        cur.last_seq = seq;
                    }
                }
                // A FORWARD step begins a new AU, so flush the buffered one even if its marker was
                // lost (two pictures must not merge).
                order @ (PictureOrder::Later | PictureOrder::LaterShared)
                    if order == PictureOrder::Later
                        || (seq.wrapping_sub(cur.last_seq) as i16) > 0 =>
                {
                    let cur = *cur;
                    let next = if order == PictureOrder::Later {
                        PictureKey::start(timestamp, offset_ms, seq)
                    } else {
                        self.stats.access_units_shared_timestamp =
                            self.stats.access_units_shared_timestamp.saturating_add(1);
                        cur.next_on_timestamp(offset_ms, seq)
                    };
                    // A timestamp boundary invalidates any partial FU, even when
                    // no complete NAL has reached the access-unit buffer yet.
                    self.drop_partial_fu(FuDrop::TimestampBoundary);
                    if self.au_buf.is_empty() {
                        self.stats.access_units_empty =
                            self.stats.access_units_empty.saturating_add(1);
                    } else {
                        self.stats.access_units_without_marker =
                            self.stats.access_units_without_marker.saturating_add(1);
                        let au = std::mem::take(&mut self.au_buf);
                        self.queue_ready(cur.output_timestamp(), au);
                    }
                    self.last_completed = Some(cur);
                    self.au_picture = Some(next);
                }
                // A BACKWARD one is a reordered packet from an already-past AU: discard it rather
                // than flush the current partial as complete, which would corrupt video on normal
                // reordering.
                _ => {
                    self.stats.packets_stale_timestamp =
                        self.stats.packets_stale_timestamp.saturating_add(1);
                    return self.pop_ready();
                }
            }
        } else {
            let next = match self.last_completed {
                None => PictureKey::start(timestamp, offset_ms, seq),
                Some(completed) => match completed.order(timestamp, offset_ms) {
                    PictureOrder::Later => PictureKey::start(timestamp, offset_ms, seq),
                    // Its sequence number must follow the completed AU's packets: one before them
                    // is a straggler, whatever its offset says. One after them was sent after the
                    // picture's marker, so on the same RTP timestamp it is the next picture even
                    // when its offset is within `SAME_PICTURE_OFFSET_MS` of the last one's, or
                    // there is none -- unless it carries the inside of a picture, which no picture
                    // begins with. Read as a straggler, such a picture was discarded whole and the
                    // pictures that refer to it decoded into blocks until the next keyframe.
                    order
                        if (seq.wrapping_sub(completed.last_seq) as i16) > 0
                            && (order == PictureOrder::LaterShared
                                || (order == PictureOrder::Same
                                    && timestamp == completed.timestamp
                                    && !later_slice
                                    && !fu_fragment)) =>
                    {
                        self.stats.access_units_shared_timestamp =
                            self.stats.access_units_shared_timestamp.saturating_add(1);
                        completed.next_on_timestamp(offset_ms, seq)
                    }
                    order => {
                        let counter = if order == PictureOrder::Same {
                            &mut self.stats.packets_completed_timestamp
                        } else {
                            &mut self.stats.packets_stale_timestamp
                        };
                        *counter = counter.saturating_add(1);
                        return self.pop_ready();
                    }
                },
            };
            self.au_picture = Some(next);
        }
        self.last_packet_picture = self.au_picture.map(|picture| picture.output_timestamp());
        match nal_unit_type(payload) {
            NAL_TYPE_STAP_A => {
                self.drop_partial_fu(FuDrop::Unterminated);
                let mut rest = &payload[1..];
                let mut appended = false;
                let mut malformed = false;
                while rest.len() >= 2 {
                    let len = u16::from_be_bytes([rest[0], rest[1]]) as usize;
                    rest = &rest[2..];
                    if len == 0 || len > rest.len() {
                        malformed = true;
                        break;
                    }
                    let (nal, tail) = rest.split_at(len);
                    rest = tail;
                    // RFC 6184 §5.7.1: a STAP-A must carry only single NAL units (types 1..=23),
                    // never type 0 or nested aggregation/fragmentation units (24..=31).
                    if !is_single_nal_type(nal_unit_type(nal)) {
                        malformed = true;
                        continue;
                    }
                    self.append_nal(nal);
                    appended = true;
                }
                // A header alone, a zero or lying length, an invalid inner NAL type, or a stray
                // trailing byte: the packet carried something it could not deliver.
                if malformed || !appended || !rest.is_empty() {
                    self.note_unusable_payload();
                }
            }
            NAL_TYPE_FU_A if payload.len() >= 2 => {
                let fu_header = payload[1];
                let start = fu_header & 0x80 != 0;
                let end = fu_header & 0x40 != 0;
                let fu_type = fu_header & 0x1f;
                // RFC 6184 §5.8: S and E MUST NOT both be set in the same FU header, and the
                // fragmented NAL unit type must be a single NAL unit type (1..=23).
                if (start && end) || !is_single_nal_type(fu_type) {
                    self.drop_partial_fu(FuDrop::Unterminated);
                    self.note_unusable_payload();
                } else {
                    if start {
                        self.drop_partial_fu(FuDrop::Unterminated);
                        self.fu_active = true;
                        self.fu_buf.push((payload[0] & 0xe0) | fu_type);
                    } else if self.fu_active {
                        if seq != self.fu_next_seq {
                            // A lost (or reordered) fragment: the bytes on hand no longer
                            // form a prefix of the NAL, so emitting them would hand the
                            // decoder a truncated slice. Drop the partial instead.
                            self.drop_partial_fu(FuDrop::SequenceGap);
                        } else if self.fu_buf.first().is_none_or(|b| b & 0x1f != fu_type) {
                            // Continuation fragment disagrees with the start fragment's NAL type.
                            self.drop_partial_fu(FuDrop::Unterminated);
                        }
                    }
                    if self.fu_active {
                        self.fu_next_seq = seq.wrapping_add(1);
                        if self.fu_buf.len() + payload.len() - 2 > H264_MAX_AU_BYTES {
                            self.drop_partial_fu(FuDrop::Oversize);
                        } else {
                            self.fu_buf.extend_from_slice(&payload[2..]);
                            if end {
                                let nal = std::mem::take(&mut self.fu_buf);
                                self.fu_active = false;
                                self.append_nal(&nal);
                                self.fu_buf = nal; // reuse the allocation
                                self.fu_buf.clear();
                            }
                        }
                    } else {
                        // A middle fragment with no start on record means the start was
                        // lost: ignore it and wait for the next start bit.
                        self.stats.fu_orphan_fragments =
                            self.stats.fu_orphan_fragments.saturating_add(1);
                    }
                }
            }
            t if is_single_nal_type(t) => {
                self.drop_partial_fu(FuDrop::Unterminated);
                self.append_nal(payload);
            }
            // Type 0 (empty/garbage), a truncated FU-A and unsupported aggregation types are
            // ignored.
            _ => self.note_unusable_payload(),
        }
        if marker {
            self.complete_at_marker(timestamp, offset_ms, seq);
        }
        self.pop_ready()
    }
}

/// Split a raw Annex-B byte stream (e.g. an encoder's stdout) into access
/// units, cutting at AUD NALs (type 9) or, for AUD-less encoders, at picture
/// boundaries: SPS opens a group once a picture is buffered (leading
/// parameter sets stay with their slices), and any VCL slice starting a new
/// picture (`first_mb_in_slice` zero) with a VCL NAL already buffered closes
/// the previous group — IDR and delta slices alike, so multi-slice pictures
/// stay one AU. Feed arbitrary chunks; complete AUs come back as they close. PPS alone never
/// cuts — it belongs with the SPS that precedes it, not the slices that
/// follow. Once an AUD is observed, AUDs own the framing and nothing else
/// cuts, so AUD-bearing streams behave exactly as before.
#[derive(Default)]
pub struct AnnexBAuSplitter {
    buf: Vec<u8>,
    /// Scan resume point: everything before it was already searched for an AUD.
    scan_pos: usize,
    /// An AUD has been observed: SPS/VCL cutting stays off while the
    /// buffered content survives it. A runaway reset drops the content, so it
    /// drops this too and AUD-less framing can recover.
    seen_aud: bool,
    /// The buffered bytes already hold a VCL NAL.
    buf_has_vcl: bool,
    /// Start of a trailing all-SEI run after the last VCL NAL, if any: when
    /// a group opener or a new picture confirms the boundary, the run rides
    /// with it instead of the previous AU.
    pending_sei_start: Option<usize>,
}

impl AnnexBAuSplitter {
    /// Drop a runaway buffer: without AUDs the cap is the only bound, so
    /// every early exit enforces it, not just the loop end. The flags
    /// describe cleared content, so they reset with it — including `seen_aud`,
    /// or AUD-less input after the reset could never frame again.
    fn drop_runaway(&mut self) {
        self.buf.clear();
        self.scan_pos = 0;
        self.seen_aud = false;
        self.buf_has_vcl = false;
        self.pending_sei_start = None;
    }

    pub fn push(&mut self, data: &[u8], out: &mut Vec<Vec<u8>>) {
        self.buf.extend_from_slice(data);
        loop {
            let Some(sc) = find_start_code(&self.buf, self.scan_pos) else {
                // No start code found. A stream that never yields one (garbage, or a producer
                // emitting no AUDs) would otherwise grow `buf` unbounded across pushes, so cap it
                // here too — keep only the last few bytes so a start code split across chunks still
                // reassembles.
                if self.buf.len() > H264_MAX_AU_BYTES {
                    self.drop_runaway();
                }
                self.scan_pos = self.buf.len().saturating_sub(3);
                break;
            };
            let Some(&nal_byte) = self.buf.get(sc.end) else {
                // Start code at the buffer edge: wait for the NAL type byte.
                // This break skips the loop-end check, so enforce the cap here.
                self.scan_pos = sc.begin;
                if self.buf.len() > H264_MAX_AU_BYTES {
                    self.drop_runaway();
                }
                break;
            };
            let unit_type = nal_byte & 0x1f;
            if unit_type == NAL_TYPE_AUD {
                self.seen_aud = true;
            }
            let is_vcl = matches!(unit_type, 1..=5);
            // Only slice-carrying NALs (1, 2, 5) start with
            // `first_mb_in_slice`: data partitions (3, 4) start with
            // `slice_id`, where 0 would misread as a new picture and split
            // the partition away from its group.
            let nal_end = find_start_code(&self.buf, sc.end)
                .map(|next| next.begin)
                .unwrap_or(self.buf.len());
            let picture = if matches!(unit_type, 1 | 2 | 5) {
                first_mb_in_slice(&self.buf[sc.end..nal_end])
            } else {
                // Readable stand-in: non-slice NALs never picture-split and
                // skip the wait-for-header path below.
                Some(1)
            };
            if is_vcl && picture.is_none() && nal_end == self.buf.len() {
                // The header may simply not have arrived yet: rewind and wait
                // for more bytes rather than advancing past a boundary
                // forever. A corrupt header never becomes readable, so enforce
                // the cap here too — this break skips the loop-end check.
                self.scan_pos = sc.begin;
                if self.buf.len() > H264_MAX_AU_BYTES {
                    self.drop_runaway();
                }
                break;
            }
            let new_picture = picture.unwrap_or(1) == 0;
            // Every AUD-less cut below. An SEI run preceding a group opener
            // or a new picture describes what follows: cut before the run so
            // it rides with its picture, not the previous AU. Other non-VCL
            // runs (PPS) keep the existing boundary.
            let audless_cut = !self.seen_aud
                && ((unit_type == NAL_TYPE_SPS && self.buf_has_vcl)
                    || (is_vcl && self.buf_has_vcl && new_picture));
            let sei_handoff = self
                .pending_sei_start
                .filter(|&start| start > 0 && audless_cut);
            let cuts_here = sc.begin > 0 && (unit_type == NAL_TYPE_AUD || audless_cut);
            if cuts_here {
                let at = sei_handoff.unwrap_or(sc.begin);
                let rest = self.buf.split_off(at);
                let au = std::mem::replace(&mut self.buf, rest);
                out.push(au);
                self.buf_has_vcl = false;
                self.pending_sei_start = None;
                if sei_handoff.is_some() {
                    // The current NAL was fully evaluated above: resume past
                    // it, or it cuts itself away from its SEI run on rescan.
                    // `nal_end` is in old-buffer offsets; the new buffer
                    // starts at `at`. Keep the usual three-byte overlap so a
                    // start code split across pushes is still found.
                    self.scan_pos = (nal_end - at).saturating_sub(3);
                } else {
                    self.scan_pos = 0;
                }
            } else {
                self.scan_pos = sc.end;
            }
            // Record this NAL for the next boundary decision: the flag update
            // runs after the cut check above, so a group opener never closes
            // the group its own parameter sets belong to. A VCL NAL ends any
            // SEI run; other prefix NALs leave a pending run in place, since
            // they describe the same following picture.
            if is_vcl {
                self.buf_has_vcl = true;
                self.pending_sei_start = None;
            } else if unit_type == NAL_TYPE_SEI && self.pending_sei_start.is_none() {
                self.pending_sei_start = Some(sc.begin);
            }
            if self.buf.len() > H264_MAX_AU_BYTES {
                // Runaway buffer means the stream has no AUDs; dropping is
                // safer than emitting a cut mid-NAL.
                self.drop_runaway();
            }
        }
    }

    /// Flush the trailing AU on end-of-stream. The splitter is reusable: a
    /// finished stream leaves no framing facts behind, so the next push
    /// starts empty rather than inheriting e.g. a stale AUD mode.
    pub fn finish(&mut self) -> Option<Vec<u8>> {
        self.scan_pos = 0;
        self.seen_aud = false;
        self.buf_has_vcl = false;
        self.pending_sei_start = None;
        if self.buf.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.buf))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nal(t: u8, len: usize) -> Vec<u8> {
        let mut n = vec![0x60 | t];
        n.extend((0..len.saturating_sub(1)).map(|i| (i % 251) as u8));
        n
    }

    fn au_from_nals(nals: &[Vec<u8>]) -> Vec<u8> {
        let mut au = Vec::new();
        for n in nals {
            au.extend_from_slice(&START_CODE);
            au.extend_from_slice(n);
        }
        au
    }

    /// Drive the depacketizer with consecutive sequence numbers (the on-wire
    /// order the sender emits), returning the last AU produced.
    fn depacketize_all<'a>(payloads: impl ExactSizeIterator<Item = &'a [u8]>) -> Option<Vec<u8>> {
        let mut d = H264Depacketizer::default();
        let last = payloads.len() - 1;
        let mut au = None;
        // All packets of one AU share a timestamp.
        for (i, p) in payloads.enumerate() {
            if let Some((_, got)) = d.push(i as u16, 9000, p, i == last) {
                au = Some(got);
            }
        }
        au
    }

    #[test]
    fn split_annexb_handles_3_and_4_byte_start_codes() {
        let mut data = vec![0, 0, 1];
        data.extend_from_slice(&nal(1, 4));
        data.extend_from_slice(&START_CODE);
        data.extend_from_slice(&nal(5, 6));
        let nals: Vec<_> = split_annexb(&data).collect();
        assert_eq!(nals.len(), 2);
        assert_eq!(nal_unit_type(nals[0]), 1);
        assert_eq!(nal_unit_type(nals[1]), 5);
    }

    #[test]
    fn split_annexb_skips_empty_nals_and_garbage_prefix() {
        // Garbage before the first start code, and back-to-back start codes.
        let mut data = vec![0xaa, 0xbb];
        data.extend_from_slice(&START_CODE);
        data.extend_from_slice(&START_CODE);
        data.extend_from_slice(&nal(1, 3));
        let nals: Vec<_> = split_annexb(&data).collect();
        assert_eq!(nals.len(), 1);
        assert!(split_annexb(&[]).next().is_none());
        assert!(split_annexb(&[0, 0]).next().is_none());
    }

    #[test]
    fn keyframe_detection() {
        assert!(au_is_keyframe(&au_from_nals(&[
            nal(7, 4),
            nal(8, 4),
            nal(5, 100)
        ])));
        assert!(au_is_keyframe(&au_from_nals(&[nal(9, 2), nal(5, 10)])));
        assert!(!au_is_keyframe(&au_from_nals(&[nal(9, 2), nal(1, 100)])));
        assert!(!au_is_keyframe(&[]));
    }

    /// A spike frame must not pin its buffer for the rest of the call. `Vec<Vec<u8>>` dropped
    /// every fragment allocation on each clear; the packed buffer has to release an outlier
    /// deliberately, or one 4 MiB access unit costs that much per video pipeline until hangup.
    #[test]
    fn an_outlier_access_unit_does_not_pin_its_buffer_for_the_call() {
        let mut payloads = PacketizedAu::default();
        let big = au_from_nals(&[nal(5, 512 * 1024)]);
        packetize_au(&big, &mut payloads);
        assert!(
            payloads.payload_capacity() > PACKETIZED_AU_RETAINED_BYTES,
            "the large AU should have grown the buffer past the retained cap"
        );

        // Back to ordinary frames: the spike's capacity is handed back.
        let small = au_from_nals(&[nal(1, 50)]);
        packetize_au(&small, &mut payloads);
        assert!(
            payloads.payload_capacity() <= PACKETIZED_AU_RETAINED_BYTES,
            "an outlier's capacity must not survive the next frame"
        );
        assert_eq!(depacketize_all(payloads.iter()), Some(small));

        // And the steady state still reuses one buffer: no growth across ordinary frames.
        let steady = payloads.payload_capacity();
        for _ in 0..4 {
            packetize_au(&au_from_nals(&[nal(1, 400)]), &mut payloads);
            assert_eq!(
                payloads.payload_capacity(),
                steady,
                "an ordinary frame must not reallocate"
            );
        }

        // A run of large frames keeps its buffer rather than shrinking and regrowing each time.
        packetize_au(&big, &mut payloads);
        let large = payloads.payload_capacity();
        packetize_au(&big, &mut payloads);
        assert_eq!(
            payloads.payload_capacity(),
            large,
            "consecutive large frames must not thrash the allocator"
        );
    }

    #[test]
    fn single_nal_round_trips() {
        let au = au_from_nals(&[nal(1, 100)]);
        let mut payloads = PacketizedAu::default();
        packetize_au(&au, &mut payloads);
        assert_eq!(payloads.len(), 1);
        assert!(payloads.iter().all(|p| p.len() <= H264_SINGLE_NAL_MAX));
        assert_eq!(depacketize_all(payloads.iter()), Some(au));
    }

    #[test]
    fn whatsapp_packetization_omits_aud_before_parameter_sets() {
        let sps = nal(7, 20);
        let pps = nal(8, 8);
        let idr = nal(5, 100);
        let au = au_from_nals(&[nal(9, 2), sps.clone(), pps.clone(), idr.clone()]);
        let mut payloads = PacketizedAu::default();

        packetize_au(&au, &mut payloads);

        // Parameter sets ride aggregated (see
        // `parameter_sets_aggregate_into_stap_a`); the reassembled AU is
        // unchanged: AUD dropped, SPS opens, SEI absent.
        assert_eq!(
            payloads.iter().map(nal_unit_type).collect::<Vec<_>>(),
            [NAL_TYPE_STAP_A, NAL_TYPE_IDR]
        );
        assert_eq!(
            depacketize_all(payloads.iter()),
            Some(au_from_nals(&[sps, pps, idr]))
        );
    }

    /// Parameter sets travel aggregated: consecutive small non-VCL NALs
    /// (SPS/PPS) pack into one STAP-A payload instead of riding as separate
    /// single-NAL packets. The captured vendor receiver parses an aggregated
    /// SPS/PPS reliably while a lone single-NAL parameter set takes a fragile
    /// path, and the Android decoder keeps an STAP-A SPS rewriting path for
    /// exactly this shape. VCL slices are never aggregated.
    #[test]
    fn parameter_sets_aggregate_into_stap_a() {
        let sps = nal(7, 20);
        let pps = nal(8, 8);
        let idr = nal(5, 100);
        let au = au_from_nals(&[nal(9, 2), sps.clone(), pps.clone(), idr.clone()]);
        let mut payloads = PacketizedAu::default();

        packetize_au(&au, &mut payloads);

        assert_eq!(payloads.len(), 2, "STAP-A(SPS,PPS) plus the IDR slice");
        let stap = &payloads[0];
        assert_eq!(nal_unit_type(stap), NAL_TYPE_STAP_A);
        let mut rest = &stap[1..];
        for want in [&sps, &pps] {
            let len = u16::from_be_bytes([rest[0], rest[1]]) as usize;
            assert_eq!(&rest[2..2 + len], want.as_slice());
            rest = &rest[2 + len..];
        }
        assert!(rest.is_empty(), "STAP-A holds exactly SPS then PPS");
        assert_eq!(nal_unit_type(&payloads[1]), NAL_TYPE_IDR);
        assert_eq!(
            depacketize_all(payloads.iter()),
            Some(au_from_nals(&[sps, pps, idr]))
        );
    }

    /// Overflow starts a new aggregate instead of stranding the triggering
    /// NAL: a run whose members cannot share one STAP-A still aggregates in
    /// pairs, so parameter sets stay packed even after a large prefix unit.
    #[test]
    fn stap_a_overflow_opens_a_new_aggregate() {
        let sps = nal(7, 600);
        let pps = nal(8, 600);
        let au = au_from_nals(&[sps.clone(), pps.clone(), nal(5, 60)]);
        let mut payloads = PacketizedAu::default();
        packetize_au(&au, &mut payloads);
        let types: Vec<u8> = payloads.iter().map(nal_unit_type).collect();
        assert_eq!(
            types,
            [NAL_TYPE_STAP_A, NAL_TYPE_STAP_A, NAL_TYPE_IDR],
            "each parameter set aggregates, got {types:?}"
        );
        let got = depacketize_all(payloads.iter()).expect("reassembled AU");
        assert_eq!(
            split_annexb(&got).map(nal_unit_type).collect::<Vec<_>>(),
            [7, 8, 5]
        );
    }

    /// Slices are never aggregated, however small: STAP-A carries parameter
    /// sets and small metadata only, so two small slices stay two packets.
    #[test]
    fn small_slices_are_never_aggregated() {
        let au = au_from_nals(&[nal(1, 40), nal(1, 50)]);
        let mut payloads = PacketizedAu::default();
        packetize_au(&au, &mut payloads);
        assert_eq!(
            payloads.iter().map(nal_unit_type).collect::<Vec<_>>(),
            [1, 1]
        );
        assert_eq!(depacketize_all(payloads.iter()), Some(au));
    }

    /// Production WebCodecs IDR shape (local debug log: avc1.42c01f, NALs
    /// [7, 8, 5, 5, 5, 5]): parameter sets aggregate once, every slice keeps
    /// its own packet, NAL order survives the round trip.
    #[test]
    fn production_multislice_idr_keeps_slice_packets() {
        let sps = nal(7, 18);
        let pps = nal(8, 4);
        let slices = [nal(5, 900), nal(5, 1200), nal(5, 800), nal(5, 950)];
        let mut nals = vec![sps.clone(), pps.clone()];
        nals.extend(slices.clone());
        let au = au_from_nals(&nals);
        let mut payloads = PacketizedAu::default();
        packetize_au(&au, &mut payloads);
        let types: Vec<u8> = payloads.iter().map(nal_unit_type).collect();
        assert_eq!(types[0], NAL_TYPE_STAP_A, "params aggregate, got {types:?}");
        assert!(
            types[1..]
                .iter()
                .all(|t| *t == NAL_TYPE_FU_A || *t == NAL_TYPE_IDR),
            "slices never join the STAP-A, got {types:?}"
        );
        let got = depacketize_all(payloads.iter()).expect("reassembled AU");
        assert_eq!(
            split_annexb(&got).map(nal_unit_type).collect::<Vec<_>>(),
            [7, 8, 5, 5, 5, 5]
        );
    }

    /// Production parameter-set bytes from the failing call's local IDR
    /// (SPS 18, PPS 4): aggregation carries them byte-identical and the
    /// reassembled AU opens with the same SPS.
    #[test]
    fn production_parameter_sets_round_trip_byte_identical() {
        let sps = hex::decode("6742c01f8c6805005ba6a0202020f08846a0").unwrap();
        let pps = hex::decode("68ce3c80").unwrap();
        assert_eq!(nal_unit_type(&sps), NAL_TYPE_SPS);
        assert_eq!(nal_unit_type(&pps), NAL_TYPE_PPS);
        let au = au_from_nals(&[sps.clone(), pps.clone(), nal(5, 60)]);
        let mut payloads = PacketizedAu::default();
        packetize_au(&au, &mut payloads);
        assert_eq!(nal_unit_type(&payloads[0]), NAL_TYPE_STAP_A);
        let got = depacketize_all(payloads.iter()).expect("reassembled AU");
        let nals: Vec<_> = split_annexb(&got).collect();
        assert_eq!(nals[0], sps.as_slice(), "SPS bytes intact");
        assert_eq!(nals[1], pps.as_slice(), "PPS bytes intact");
    }

    /// Peer's small keyframe shape (remote debug log: NALs [7, 8, 5], a few
    /// hundred bytes): one STAP-A plus the slice, decoded back intact.
    #[test]
    fn small_peer_keyframe_round_trips() {
        let au = au_from_nals(&[nal(7, 14), nal(8, 4), nal(5, 200)]);
        let mut payloads = PacketizedAu::default();
        packetize_au(&au, &mut payloads);
        assert_eq!(
            payloads.iter().map(nal_unit_type).collect::<Vec<_>>(),
            [NAL_TYPE_STAP_A, NAL_TYPE_IDR]
        );
        assert_eq!(depacketize_all(payloads.iter()), Some(au));
    }

    #[test]
    fn aud_only_access_unit_produces_no_rtp_payload() {
        let mut payloads = PacketizedAu::default();
        packetize_au(&au_from_nals(&[nal(1, 40)]), &mut payloads);
        packetize_au(&au_from_nals(&[nal(9, 2)]), &mut payloads);
        assert!(payloads.is_empty());
    }

    #[test]
    fn boundary_960_stays_single_and_961_fragments() {
        let au = au_from_nals(&[nal(1, H264_SINGLE_NAL_MAX)]);
        let mut payloads = PacketizedAu::default();
        packetize_au(&au, &mut payloads);
        assert_eq!(payloads.len(), 1, "960-byte NAL must not fragment");

        let au = au_from_nals(&[nal(1, H264_SINGLE_NAL_MAX + 1)]);
        packetize_au(&au, &mut payloads);
        assert_eq!(payloads.len(), 2, "961-byte NAL must fragment");
        assert_eq!(
            payloads.iter().map(<[u8]>::len).collect::<Vec<_>>(),
            [482, 482],
            "the two fragments share the body evenly"
        );
        assert_eq!(nal_unit_type(&payloads[0]), NAL_TYPE_FU_A);
        assert_eq!(payloads[0][1] & 0x80, 0x80, "first fragment sets S");
        assert_eq!(payloads[1][1] & 0x40, 0x40, "last fragment sets E");
        assert_eq!(depacketize_all(payloads.iter()), Some(au));
    }

    /// The FU-A run takes as few fragments as the payload limit allows and splits the NAL body
    /// evenly across them, rather than filling each to the limit and leaving a short tail.
    #[test]
    fn fua_fragments_split_the_nal_evenly() {
        let mut payloads = PacketizedAu::default();
        for (nal_len, sizes) in [
            // 3000-byte body: four fragments of 750, not three of 958 and a 126-byte tail.
            (3001, vec![752; 4]),
            // A body of exactly two full fragments.
            (1917, vec![960; 2]),
            // One byte more needs a third fragment, and all three shrink to share it.
            (1918, vec![641; 3]),
            // 1001-byte body over two fragments: the odd byte goes to the first.
            (1002, vec![503, 502]),
        ] {
            let au = au_from_nals(&[nal(5, nal_len)]);
            packetize_au(&au, &mut payloads);
            assert_eq!(
                payloads.iter().map(<[u8]>::len).collect::<Vec<_>>(),
                sizes,
                "{nal_len}-byte NAL"
            );
            assert_eq!(depacketize_all(payloads.iter()), Some(au));
        }
    }

    #[test]
    fn fua_fragment_counts_and_sizes_hold_across_nal_lengths() {
        let mut payloads = PacketizedAu::default();
        for nal_len in (H264_SINGLE_NAL_MAX + 1..40_000).step_by(37) {
            let au = au_from_nals(&[nal(1, nal_len)]);
            packetize_au(&au, &mut payloads);
            let sizes: Vec<usize> = payloads.iter().map(<[u8]>::len).collect();
            assert_eq!(sizes.len(), (nal_len - 1).div_ceil(H264_FUA_FRAG_MAX));
            let (min, max) = (sizes.iter().min().unwrap(), sizes.iter().max().unwrap());
            assert!(*max <= H264_SINGLE_NAL_MAX, "{nal_len}: {sizes:?}");
            assert!(max - min <= 1, "{nal_len}: uneven split {sizes:?}");
            assert!(
                sizes.windows(2).all(|w| w[0] >= w[1]),
                "{nal_len}: longer fragments lead {sizes:?}"
            );
            assert_eq!(depacketize_all(payloads.iter()), Some(au), "{nal_len}");
        }
    }

    #[test]
    fn large_idr_round_trips_via_fua() {
        let au = au_from_nals(&[nal(7, 20), nal(8, 8), nal(5, 3000)]);
        let mut payloads = PacketizedAu::default();
        packetize_au(&au, &mut payloads);
        assert!(payloads.len() >= 5);
        let got = depacketize_all(payloads.iter()).expect("AU must reassemble");
        assert_eq!(got, au);
        assert!(au_is_keyframe(&got));
    }

    #[test]
    fn stap_a_unpacks_both_nals() {
        let a = nal(7, 5);
        let b = nal(8, 3);
        let mut stap = vec![0x60 | NAL_TYPE_STAP_A];
        for n in [&a, &b] {
            stap.extend_from_slice(&(n.len() as u16).to_be_bytes());
            stap.extend_from_slice(n);
        }
        let got = depacketize_all([stap.as_slice()].into_iter()).expect("STAP-A must unpack");
        assert_eq!(got, au_from_nals(&[a, b]));
    }

    // A lost middle fragment leaves the sequence gapped, so the truncated NAL
    // must be DROPPED (not emitted truncated, which would corrupt the decode
    // until the next keyframe), and a following AU with contiguous seqs decodes.
    #[test]
    fn lost_middle_fragment_drops_the_truncated_nal() {
        let au = au_from_nals(&[nal(5, 3000)]);
        let mut payloads = PacketizedAu::default();
        packetize_au(&au, &mut payloads);
        assert!(payloads.len() >= 3);
        let mut d = H264Depacketizer::default();
        // seq 0 = start; seq 1 is LOST; seq 2.. arrive, so the E fragment lands
        // on a gapped sequence and the partial NAL is discarded.
        let mut seq = 0u16;
        for (i, p) in payloads.iter().enumerate() {
            if i == 1 {
                seq = seq.wrapping_add(1); // the lost fragment still consumed a seq
                continue;
            }
            let marker = i == payloads.len() - 1;
            let out = d.push(seq, 7000, p, marker);
            if marker {
                assert_eq!(
                    out, None,
                    "a NAL with a lost interior fragment must be dropped, not emitted truncated"
                );
            }
            seq = seq.wrapping_add(1);
        }
        // A subsequent complete AU (contiguous seqs) still reassembles.
        let au2 = au_from_nals(&[nal(1, 50)]);
        let mut p2 = PacketizedAu::default();
        packetize_au(&au2, &mut p2);
        assert_eq!(depacketize_all(p2.iter()), Some(au2));
    }

    // A reordered fragment (seq jumps) is treated the same as loss: the partial
    // NAL is dropped rather than spliced out of order.
    #[test]
    fn reordered_fu_fragment_drops_the_partial() {
        let au = au_from_nals(&[nal(5, 2500)]);
        let mut payloads = PacketizedAu::default();
        packetize_au(&au, &mut payloads);
        let mut d = H264Depacketizer::default();
        // Feed start at seq 0, then jump the next fragment's seq forward.
        assert_eq!(d.push(0, 7000, &payloads[0], false), None);
        let out = d.push(5, 7000, &payloads[1], false); // gap: 1..5 missing
        assert_eq!(
            out, None,
            "a gapped fragment must not extend the partial NAL"
        );
    }

    #[test]
    fn timestamp_change_clears_incomplete_fu_before_middle_fragment() {
        let au = au_from_nals(&[nal(5, 2500)]);
        let mut payloads = PacketizedAu::default();
        packetize_au(&au, &mut payloads);
        assert!(payloads.len() >= 3);

        let mut d = H264Depacketizer::default();
        assert_eq!(d.push(0, 1000, &payloads[0], false), None);
        // A middle fragment from a new AU must not inherit the old FU.
        assert_eq!(d.push(1, 2000, &payloads[1], false), None);
        assert_eq!(d.push(2, 2000, &payloads[2], true), None);

        let next = nal(1, 40);
        assert_eq!(
            d.push(3, 3000, &next, true),
            Some((3000, au_from_nals(&[next])))
        );
    }

    #[test]
    fn lost_end_fragment_discards_partial_and_keeps_next_nal() {
        let au = au_from_nals(&[nal(5, 2000)]);
        let mut payloads = PacketizedAu::default();
        packetize_au(&au, &mut payloads);
        let mut d = H264Depacketizer::default();
        // The E fragment is "lost": everything but the last payload arrives.
        for (i, p) in payloads.iter().take(payloads.len() - 1).enumerate() {
            assert_eq!(d.push(i as u16, 7000, p, false), None);
        }
        // Next single NAL arrives with the marker: partial FU is dropped, the
        // fresh NAL survives alone.
        let tail = nal(1, 40);
        let got = d
            .push(100, 13000, &tail, true)
            .expect("fresh NAL must flush");
        assert_eq!(got, (13000, au_from_nals(&[tail])));
    }

    #[test]
    fn depacketizer_survives_garbage() {
        let bufs: Vec<Vec<u8>> = vec![
            vec![],
            vec![0x7c],                   // FU-A indicator with no header
            vec![0x7c, 0x00],             // FU-A middle with no start seen
            vec![0x7c, 0xc0],             // FU-A with S and E, empty body
            vec![0x78, 0x00, 0xff, 0xaa], // STAP-A with lying length
            vec![0x78],                   // STAP-A with no body
            vec![0x1f; 3],                // reserved type 31
            vec![0x00; 8],                // type 0
            vec![0xff; 900],
        ];
        let mut d = H264Depacketizer::default();
        for (i, b) in bufs.iter().enumerate() {
            let _ = d.push(i as u16, i as u32, b, false);
            let _ = d.push(i as u16, i as u32, b, true);
        }
        // Still functional afterwards.
        let au = au_from_nals(&[nal(1, 10)]);
        let mut p = PacketizedAu::default();
        packetize_au(&au, &mut p);
        assert_eq!(depacketize_all(p.iter()), Some(au));
    }

    // A lost marker packet must not merge two AUs: the next AU's new RTP timestamp flushes the
    // buffered one, so each frame comes back separately (the first missing only its lost NAL).
    #[test]
    fn lost_marker_does_not_merge_frames_across_a_timestamp_change() {
        let mut d = H264Depacketizer::default();
        // AU1 @ ts 1000: two single-NAL packets, but the SECOND (its marker) is "lost".
        let a1 = nal(1, 40);
        assert_eq!(d.push(0, 1000, &a1, false), None);
        // (the marker packet of AU1 never arrives)

        // AU2 @ ts 2000 begins: its first packet's new timestamp flushes AU1.
        let b1 = nal(1, 50);
        let flushed = d
            .push(2, 2000, &b1, false)
            .expect("a new timestamp must flush the previous AU whose marker was lost");
        assert_eq!(flushed, (1000, au_from_nals(&[a1])));
        // AU2 completes normally on its marker.
        let b2 = nal(5, 30);
        let au2 = d
            .push(3, 2000, &b2, true)
            .expect("AU2 completes on its marker");
        assert_eq!(au2, (2000, au_from_nals(&[b1, b2])));
    }

    // A reordered packet from an OLDER timestamp must not flush the current AU as complete: it is
    // discarded, and the in-progress AU keeps accumulating and completes normally.
    #[test]
    fn reordered_older_timestamp_packet_is_discarded_not_flushed() {
        let mut d = H264Depacketizer::default();
        // AU1 @ ts 1000 completes cleanly.
        let a1 = nal(1, 20);
        let want_a1 = au_from_nals(std::slice::from_ref(&a1));
        assert_eq!(d.push(0, 1000, &a1, true), Some((1000, want_a1)));
        // AU2 @ ts 2000 starts (first of two packets, no marker yet).
        let b1 = nal(1, 30);
        assert_eq!(d.push(1, 2000, &b1, false), None);
        // A LATE reordered packet from ts 1000 arrives — it must be discarded, NOT flush the partial
        // AU2 as if complete.
        let stale = nal(1, 10);
        assert_eq!(
            d.push(2, 1000, &stale, false),
            None,
            "a stale reordered packet must not flush the in-progress AU"
        );
        // AU2 completes normally on its marker, intact.
        let b2 = nal(5, 25);
        assert_eq!(
            d.push(3, 2000, &b2, true),
            Some((2000, au_from_nals(&[b1, b2]))),
            "the in-progress AU survives the reordered packet and completes on its marker"
        );
    }

    #[test]
    fn late_packet_after_marker_cannot_seed_a_stale_au() {
        let mut d = H264Depacketizer::default();
        let completed = nal(5, 20);
        assert_eq!(
            d.push(10, 1000, &completed, true),
            Some((1000, au_from_nals(std::slice::from_ref(&completed))))
        );

        let late = nal(1, 15);
        assert_eq!(d.push(9, 1000, &late, false), None);
        let next = nal(1, 25);
        assert_eq!(
            d.push(11, 2000, &next, true),
            Some((2000, au_from_nals(std::slice::from_ref(&next)))),
            "a late packet from the completed timestamp must not leak into the next AU"
        );
    }

    /// One-millisecond offset in RTP ticks.
    const MS: u32 = 90;

    // A shared screen's pictures are large and paced out: the offset on one picture's fragments
    // grew past `SAME_PICTURE_OFFSET_MS`, and each such fragment cut the NAL off.
    #[test]
    fn a_paced_out_picture_stays_one_access_unit() {
        let mut d = H264Depacketizer::default();
        let body = |byte: u8| vec![byte; 50];
        let start = [&[0x7c, 0x85][..], &body(1)].concat();
        let middle = [&[0x7c, 0x05][..], &body(2)].concat();
        let end = [&[0x7c, 0x45][..], &body(3)].concat();
        assert_eq!(
            d.push_with_time_offset(1, 9000, Some(0), &start, false),
            None
        );
        assert_eq!(
            d.push_with_time_offset(2, 9000, Some(10), &middle, false),
            None
        );
        let mut nal = vec![0x65];
        nal.extend(body(1));
        nal.extend(body(2));
        nal.extend(body(3));
        assert_eq!(
            d.push_with_time_offset(3, 9000, Some(20), &end, true),
            Some((9000, au_from_nals(&[nal])))
        );
        let stats = d.take_stats();
        assert_eq!(stats.fu_orphan_fragments, 0);
        assert_eq!(stats.access_units_shared_timestamp, 0);
    }

    #[test]
    fn paced_multislice_picture_waits_for_marker() {
        let nals = [
            vec![0x67, 1],
            vec![0x68, 1],
            [vec![0x65, 0x80], vec![1; 2000]].concat(),
            vec![0x65, 0x40, 2],
            [vec![0x65, 0x60], vec![3; 2000]].concat(),
        ];
        let au = au_from_nals(&nals);
        let mut packets = PacketizedAu::default();
        packetize_au(&au, &mut packets);
        let mut d = H264Depacketizer::default();
        for (i, packet) in packets.iter().enumerate() {
            let last = i + 1 == packets.len();
            assert_eq!(
                d.push_with_time_offset(
                    i as u16,
                    9000,
                    Some(i.saturating_sub(1) as i16 * 10),
                    packet,
                    last
                ),
                last.then(|| (9000, au.clone())),
                "packet {i} must stay in the marked picture"
            );
        }
        assert_eq!(d.take_stats().access_units_shared_timestamp, 0);
    }

    #[test]
    fn paced_fu_accepts_decreasing_offsets() {
        let mut d = H264Depacketizer::default();
        assert_eq!(
            d.push_with_time_offset(1, 9000, Some(20), &[0x7c, 0x85, 0x80], false),
            None
        );
        assert_eq!(
            d.push_with_time_offset(2, 9000, Some(0), &[0x7c, 0x05, 2], false),
            None
        );
        assert_eq!(
            d.push_with_time_offset(3, 9000, Some(-20), &[0x7c, 0x45, 3], true),
            Some((9000, au_from_nals(&[vec![0x65, 0x80, 2, 3]])))
        );
        assert_eq!(d.take_stats().packets_stale_timestamp, 0);
    }

    #[test]
    fn paced_picture_keeps_real_boundaries_after_a_lost_marker() {
        for next in [
            vec![0x41, 0x80, 4],
            vec![0x7c, 0x81, 0x80, 4],
            vec![0x67, 4],
        ] {
            let mut d = H264Depacketizer::default();
            assert_eq!(
                d.push_with_time_offset(1, 9000, Some(0), &[0x7c, 0x85, 0x80], false),
                None
            );
            assert_eq!(
                d.push_with_time_offset(2, 9000, Some(20), &[0x7c, 0x45, 3], false),
                None
            );
            assert_eq!(
                d.push_with_time_offset(3, 9000, Some(67), &next, false),
                Some((9000, au_from_nals(&[vec![0x65, 0x80, 3]])))
            );
            assert_eq!(d.last_packet_timestamp(), Some(9000 + 67 * MS));
            let stats = d.take_stats();
            assert_eq!(stats.access_units_without_marker, 1);
            assert_eq!(stats.access_units_shared_timestamp, 1);
        }
    }

    #[test]
    fn paced_fu_still_drops_timestamp_boundaries_and_sequence_gaps() {
        for (seq, timestamp) in [(3, 10_000), (4, 9000)] {
            let mut d = H264Depacketizer::default();
            d.push_with_time_offset(1, 9000, Some(20), &[0x7c, 0x85, 0x80], false);
            d.push_with_time_offset(2, 9000, Some(0), &[0x7c, 0x05, 2], false);
            assert_eq!(
                d.push_with_time_offset(seq, timestamp, Some(20), &[0x7c, 0x45, 3], true),
                None
            );
            let stats = d.take_stats();
            assert_eq!(
                stats.fu_dropped_timestamp_boundary,
                u32::from(timestamp != 9000)
            );
            assert_eq!(stats.fu_dropped_sequence_gap, u32::from(seq != 3));
            assert_eq!(stats.fu_orphan_fragments, 1);
        }
    }

    // No FU proved this picture paced before its second slice went out 20 ms after its first: a
    // slice after the first still never begins a picture, so it stays in this one.
    #[test]
    fn a_later_slice_stays_in_its_picture_after_a_marker_and_a_reset() {
        for reset in [false, true] {
            let mut d = H264Depacketizer::default();
            d.push_with_time_offset(1, 9000, Some(0), &[0x7c, 0x85, 0x80], false);
            assert!(
                d.push_with_time_offset(2, 9000, Some(20), &[0x7c, 0x45, 3], true)
                    .is_some()
            );
            if reset {
                d.reset();
            }
            let first_offset = if reset { 0 } else { 67 };
            assert_eq!(
                d.push_with_time_offset(3, 9000, Some(first_offset), &[0x41, 0x80], false),
                None
            );
            let output = 9000 + first_offset as u32 * MS;
            assert_eq!(
                d.push_with_time_offset(4, 9000, Some(first_offset + 20), &[0x41, 0x40], true),
                Some((output, au_from_nals(&[vec![0x41, 0x80], vec![0x41, 0x40]])))
            );
            assert_eq!(d.take_stats().access_units_without_marker, 0);
        }
    }

    /// A slice of a P picture: `first_mb_in_slice` is `mb` (0, 1 or 2), then a body.
    fn slice(mb: u8, body: u8) -> Vec<u8> {
        let code = match mb {
            0 => 0x80,
            1 => 0x40,
            2 => 0x60,
            _ => unreachable!(),
        };
        vec![0x41, code, body, body]
    }

    // A picture of three slices, each a packet of its own, paced out 10 ms apart: the slices
    // after the first were split off into pictures of their own, both halves broken.
    #[test]
    fn a_paced_multislice_picture_of_single_nal_slices_stays_one_access_unit() {
        let slices = [slice(0, 1), slice(1, 2), slice(2, 3)];
        let mut d = H264Depacketizer::default();
        let mut got = Vec::new();
        for (i, s) in slices.iter().enumerate() {
            got.extend(d.push_with_time_offset(
                i as u16,
                9000,
                Some(12 + 10 * i as i16),
                s,
                i == 2,
            ));
        }
        assert_eq!(got, [(9000, au_from_nals(&slices))]);
        let stats = d.take_stats();
        assert_eq!(stats.access_units_shared_timestamp, 0);
        assert_eq!(stats.access_units_without_marker, 0);
    }

    #[test]
    fn loss_of_marker_and_first_slice_does_not_merge_pictures() {
        let mut d = H264Depacketizer::default();
        let a = slice(1, 1);
        let b = slice(2, 2);
        assert_eq!(d.push_with_time_offset(10, 9000, Some(12), &a, false), None);
        assert_eq!(
            d.push_with_time_offset(13, 9000, Some(79), &b, true),
            Some((9000, au_from_nals(&[a])))
        );
        assert_eq!(d.pop_ready(), Some((9000 + 67 * MS, au_from_nals(&[b]))));
    }

    #[test]
    fn gap_in_paced_picture_respects_offset_boundary() {
        let mut d = H264Depacketizer::default();
        let first = slice(0, 1);
        let last = slice(2, 3);
        assert_eq!(
            d.push_with_time_offset(0, 9000, Some(12), &first, false),
            None
        );
        assert_eq!(
            d.push_with_time_offset(2, 9000, Some(32), &last, true),
            Some((9000, au_from_nals(&[first])))
        );
        assert_eq!(d.pop_ready(), Some((9000 + 20 * MS, au_from_nals(&[last]))));
    }

    #[test]
    fn predecessor_packets_do_not_join_open_successor() {
        for marker_seq in [10u16, u16::MAX] {
            let mut d = H264Depacketizer::default();
            let a = slice(0, 1);
            let b = slice(0, 2);
            let later = slice(1, 3);
            let end = slice(2, 4);
            assert!(
                d.push_with_time_offset(marker_seq, 9000, Some(12), &a, true)
                    .is_some()
            );
            assert_eq!(
                d.push_with_time_offset(marker_seq.wrapping_add(2), 9000, Some(12), &b, false),
                None
            );
            assert_eq!(
                d.push_with_time_offset(
                    marker_seq.wrapping_sub(1),
                    9000,
                    Some(12),
                    &slice(1, 9),
                    false
                ),
                None
            );
            assert_eq!(
                d.push_with_time_offset(marker_seq.wrapping_add(1), 9000, Some(12), &later, false),
                None
            );
            assert_eq!(
                d.push_with_time_offset(marker_seq.wrapping_add(3), 9000, Some(12), &end, true),
                Some((9001, au_from_nals(&[b, later, end])))
            );
        }
    }

    #[test]
    fn malformed_stap_later_slice_prefix_cannot_start_picture() {
        for suffix in [&[0xff][..], &[0, 0], &[0, 5, 1]] {
            let mut d = H264Depacketizer::default();
            assert!(
                d.push_with_time_offset(10, 9000, Some(12), &slice(0, 1), true)
                    .is_some()
            );
            let later = slice(1, 2);
            let mut stap = vec![0x78];
            stap.extend_from_slice(&(later.len() as u16).to_be_bytes());
            stap.extend_from_slice(&later);
            stap.extend_from_slice(suffix);
            assert_eq!(
                d.push_with_time_offset(11, 9000, Some(12), &stap, true),
                None,
                "suffix={suffix:?}"
            );
            let mut d = H264Depacketizer::default();
            assert!(
                d.push_with_time_offset(10, 9000, Some(12), &slice(0, 1), true)
                    .is_some()
            );
            let nals = [vec![0x67, 0x10], slice(0, 3)];
            let mut stap = vec![0x78];
            for nal in &nals {
                stap.extend_from_slice(&(nal.len() as u16).to_be_bytes());
                stap.extend_from_slice(nal);
            }
            stap.extend_from_slice(suffix);
            assert_eq!(
                d.push_with_time_offset(11, 9000, Some(12), &stap, true),
                Some((9001, au_from_nals(&nals))),
                "suffix={suffix:?}"
            );
            assert_eq!(d.take_stats().payload_unusable, 1);
        }
    }

    #[test]
    fn later_slice_only_stap_cannot_start_shared_timestamp_picture() {
        let mut d = H264Depacketizer::default();
        assert!(
            d.push_with_time_offset(10, 9000, Some(12), &slice(0, 1), true)
                .is_some()
        );
        let later = slice(1, 2);
        let mut stap = vec![0x78];
        stap.extend_from_slice(&(later.len() as u16).to_be_bytes());
        stap.extend_from_slice(&later);
        assert_eq!(
            d.push_with_time_offset(12, 9000, Some(12), &stap, true),
            None
        );
        let mut starts = vec![0x78];
        for nal in [&[0x67, 0x10][..], &slice(0, 3)] {
            starts.extend_from_slice(&(nal.len() as u16).to_be_bytes());
            starts.extend_from_slice(nal);
        }
        assert!(
            d.push_with_time_offset(13, 9000, Some(12), &starts, true)
                .is_some()
        );
    }

    #[test]
    fn post_marker_packet_with_older_offset_is_discarded() {
        let mut d = H264Depacketizer::default();
        assert!(
            d.push_with_time_offset(10, 9000, Some(12), &slice(0, 1), true)
                .is_some()
        );
        assert_eq!(
            d.push_with_time_offset(11, 9000, Some(-50), &slice(0, 2), true),
            None
        );
        assert_eq!(d.take_stats().packets_stale_timestamp, 1);
    }

    // A picture sent after its predecessor's marker on the predecessor's RTP timestamp, with an
    // offset within `SAME_PICTURE_OFFSET_MS` of it, or with none at all. It was read as a late
    // packet of the completed picture and discarded whole, and every picture after it referred to
    // a picture the decoder never had.
    #[test]
    fn a_picture_after_the_marker_on_its_timestamp_is_kept() {
        for (offsets, advance) in [
            ((Some(12), Some(15)), 3 * MS),
            ((Some(12), Some(12)), 1),
            ((Some(12), Some(5)), 1),
            ((None, None), 1),
        ] {
            let mut d = H264Depacketizer::default();
            let a = slice(0, 1);
            assert_eq!(
                d.push_with_time_offset(10, 9000, offsets.0, &a, true),
                Some((9000, au_from_nals(std::slice::from_ref(&a))))
            );
            let b = [slice(0, 2), slice(1, 3)];
            assert_eq!(
                d.push_with_time_offset(11, 9000, offsets.1, &b[0], false),
                None
            );
            assert_eq!(
                d.push_with_time_offset(12, 9000, offsets.1, &b[1], true),
                Some((9000 + advance, au_from_nals(&b))),
                "{offsets:?}"
            );
            // And the picture after it on the same timestamp is placed after it in turn.
            let c = slice(0, 4);
            assert_eq!(
                d.push_with_time_offset(13, 9000, offsets.1, &c, true),
                Some((9000 + advance + 1, au_from_nals(std::slice::from_ref(&c))))
            );
            let stats = d.take_stats();
            assert_eq!(stats.packets_completed_timestamp, 0, "{offsets:?}");
            assert_eq!(stats.packets_stale_timestamp, 0, "{offsets:?}");
            assert_eq!(stats.access_units_shared_timestamp, 2, "{offsets:?}");
        }
    }

    // Only a packet that could begin a picture begins one after the marker: the inside of a
    // picture, and anything sent before the marker, are still the completed picture's.
    #[test]
    fn after_the_marker_the_inside_of_a_picture_and_stragglers_are_still_discarded() {
        let mut d = H264Depacketizer::default();
        assert!(
            d.push_with_time_offset(10, 9000, Some(12), &slice(0, 1), true)
                .is_some()
        );
        assert_eq!(
            d.push_with_time_offset(11, 9000, Some(12), &slice(1, 2), true),
            None
        );
        assert_eq!(
            d.push_with_time_offset(12, 9000, Some(12), &[0x7c, 0x41, 3], true),
            None
        );
        assert_eq!(
            d.push_with_time_offset(9, 9000, Some(12), &slice(0, 3), false),
            None
        );
        let stats = d.take_stats();
        assert_eq!(stats.packets_completed_timestamp, 3);
        assert_eq!(stats.access_units_shared_timestamp, 0);
    }

    // The pattern an iPhone sender produced: a new picture on the previous picture's RTP
    // timestamp, its media time offset one frame interval later, its sequence numbers following.
    #[test]
    fn picture_on_a_shared_timestamp_becomes_its_own_access_unit() {
        let mut d = H264Depacketizer::default();
        let (a1, a2) = (nal(1, 30), nal(1, 20));
        assert_eq!(
            d.push_with_time_offset(10, 9000, Some(12), &a1, false),
            None
        );
        assert_eq!(
            d.push_with_time_offset(11, 9000, Some(12), &a2, true),
            Some((9000, au_from_nals(&[a1, a2])))
        );
        let (b1, b2) = (nal(1, 25), nal(1, 15));
        assert_eq!(
            d.push_with_time_offset(12, 9000, Some(79), &b1, false),
            None
        );
        assert_eq!(d.last_packet_timestamp(), Some(9000 + 67 * MS));
        assert_eq!(
            d.push_with_time_offset(13, 9000, Some(79), &b2, true),
            Some((9000 + 67 * MS, au_from_nals(&[b1, b2]))),
            "the second picture is handed out a frame interval later, not discarded"
        );
        let c = nal(1, 20);
        assert_eq!(
            d.push_with_time_offset(14, 21_000, Some(12), &c, true),
            Some((21_000, au_from_nals(std::slice::from_ref(&c))))
        );
        let stats = d.take_stats();
        assert_eq!(stats.access_units_completed, 3);
        assert_eq!(stats.access_units_shared_timestamp, 1);
        assert_eq!(stats.packets_completed_timestamp, 0);
        assert_eq!(stats.packets_stale_timestamp, 0);
    }

    // Two intervals later, a third picture on the same RTP timestamp: each is placed by its offset
    // from the first picture on that timestamp, not from the one before it.
    #[test]
    fn several_pictures_on_one_timestamp_are_placed_from_the_first() {
        let mut d = H264Depacketizer::default();
        let pictures = [(12, 9000), (79, 9000 + 67 * MS), (145, 9000 + 133 * MS)];
        for (seq, (offset, want)) in (0u16..).zip(pictures) {
            let n = nal(1, 20);
            assert_eq!(
                d.push_with_time_offset(seq, 9000, Some(offset), &n, true),
                Some((want, au_from_nals(std::slice::from_ref(&n))))
            );
        }
        assert_eq!(d.take_stats().access_units_shared_timestamp, 2);
    }

    #[test]
    fn straggler_of_a_completed_picture_is_still_discarded() {
        let mut d = H264Depacketizer::default();
        let a = nal(1, 20);
        assert_eq!(d.push_with_time_offset(10, 9000, Some(12), &a, false), None);
        assert!(
            d.push_with_time_offset(12, 9000, Some(13), &a, true)
                .is_some()
        );
        // Its own late packet, at either of the picture's offsets.
        assert_eq!(d.push_with_time_offset(11, 9000, Some(12), &a, false), None);
        assert_eq!(d.push_with_time_offset(11, 9000, Some(13), &a, false), None);
        assert_eq!(d.last_packet_timestamp(), None);
        // A later offset does not make a packet from before the completed picture a new one.
        assert_eq!(d.push_with_time_offset(9, 9000, Some(79), &a, true), None);
        // An earlier offset on the same timestamp is older still.
        assert_eq!(d.push_with_time_offset(13, 9000, Some(-50), &a, true), None);
        let stats = d.take_stats();
        assert_eq!(stats.packets_completed_timestamp, 2);
        assert_eq!(stats.packets_stale_timestamp, 2);
        assert_eq!(stats.access_units_shared_timestamp, 0);
        // The next picture still follows.
        let b = nal(1, 25);
        assert_eq!(
            d.push_with_time_offset(13, 9000, Some(79), &b, true),
            Some((9000 + 67 * MS, au_from_nals(std::slice::from_ref(&b))))
        );
    }

    #[test]
    fn a_millisecond_step_inside_a_picture_does_not_split_it() {
        let payloads = fragments_of(3_000);
        let mut d = H264Depacketizer::default();
        let last = payloads.len() - 1;
        let mut got = None;
        for (i, p) in payloads.iter().enumerate() {
            // The offset crosses a millisecond boundary partway through, and wobbles back.
            let offset = [12, 12, 13, 12][i.min(3)];
            if let Some(au) = d.push_with_time_offset(i as u16, 9000, Some(offset), p, i == last) {
                got = Some(au);
            }
        }
        assert_eq!(got, Some((9000, au_from_nals(&[nal(5, 3_000)]))));
        let stats = d.take_stats();
        assert_eq!(stats.access_units_completed, 1);
        assert_eq!(stats.access_units_shared_timestamp, 0);
        assert_eq!(stats.fu_dropped_timestamp_boundary, 0);
    }

    #[test]
    fn lost_marker_before_a_shared_timestamp_picture_flushes_the_first() {
        let mut d = H264Depacketizer::default();
        let a = nal(1, 30);
        assert_eq!(d.push_with_time_offset(10, 9000, Some(12), &a, false), None);
        // The marker packet of the first picture is lost. The next picture begins with its first
        // slice: a later one would be the rest of this picture.
        let b = slice(0, 2);
        assert_eq!(
            d.push_with_time_offset(12, 9000, Some(79), &b, true),
            Some((9000, au_from_nals(std::slice::from_ref(&a))))
        );
        assert_eq!(
            d.pop_ready(),
            Some((9000 + 67 * MS, au_from_nals(std::slice::from_ref(&b))))
        );
        // A reordered packet with an earlier sequence number does not flush a picture either.
        assert_eq!(
            d.push_with_time_offset(14, 9000, Some(145), &a, false),
            None
        );
        assert_eq!(
            d.push_with_time_offset(13, 9000, Some(200), &a, false),
            None
        );
        let stats = d.take_stats();
        assert_eq!(stats.access_units_without_marker, 1);
        assert_eq!(stats.access_units_shared_timestamp, 2);
        assert_eq!(stats.packets_stale_timestamp, 1);
    }

    // Without the offset on both packets, the RTP timestamp alone names the picture, as before.
    #[test]
    fn without_an_offset_a_shared_timestamp_is_the_completed_picture() {
        for (first, second) in [(None, None), (Some(12), None), (None, Some(79))] {
            let mut d = H264Depacketizer::default();
            let a = nal(1, 20);
            assert!(d.push_with_time_offset(10, 9000, first, &a, true).is_some());
            assert_eq!(d.push_with_time_offset(11, 9000, second, &a, true), None);
            let stats = d.take_stats();
            assert_eq!(stats.packets_completed_timestamp, 1, "{first:?} {second:?}");
            assert_eq!(stats.access_units_shared_timestamp, 0);
        }
    }

    #[test]
    fn shared_timestamp_pictures_wrap_timestamp_sequence_and_offset_sign() {
        let mut d = H264Depacketizer::default();
        let start = u32::MAX - 100;
        let a = nal(1, 20);
        assert!(
            d.push_with_time_offset(u16::MAX, start, Some(-30), &a, true)
                .is_some()
        );
        let b = nal(1, 25);
        assert_eq!(
            d.push_with_time_offset(0, start, Some(37), &b, true),
            Some((
                start.wrapping_add(67 * MS),
                au_from_nals(std::slice::from_ref(&b))
            ))
        );
        let c = nal(1, 30);
        let next = start.wrapping_add(12_000);
        assert_eq!(
            d.push_with_time_offset(1, next, Some(-30), &c, true),
            Some((next, au_from_nals(std::slice::from_ref(&c))))
        );
        assert_eq!(d.take_stats().access_units_shared_timestamp, 1);
    }

    // The rare case where a timestamp boundary AND a marker fire for the same push: both AUs must
    // surface immediately, even if no later packet arrives.
    #[test]
    fn boundary_and_marker_in_one_push_surface_both_aus() {
        let mut d = H264Depacketizer::default();
        // AU1 @ ts 1000 buffered, marker lost.
        let a1 = nal(1, 20);
        assert_eq!(d.push(0, 1000, &a1, false), None);
        // AU2 @ ts 2000 is a single-packet AU WITH a marker: boundary flushes AU1, marker completes AU2.
        let b1 = nal(5, 25);
        let first = d
            .push(1, 2000, &b1, true)
            .expect("boundary flush returns AU1");
        assert_eq!(first, (1000, au_from_nals(&[a1])));
        let second = d
            .pop_ready()
            .expect("the second completed AU is ready without another packet");
        assert_eq!(second, (2000, au_from_nals(&[b1])));
        assert_eq!(d.pop_ready(), None);
    }

    #[test]
    fn empty_au_yields_no_payloads_and_marker_alone_yields_none() {
        let mut payloads = PacketizedAu::default();
        packetize_au(&au_from_nals(&[nal(1, 40)]), &mut payloads);
        packetize_au(&[], &mut payloads);
        assert!(payloads.is_empty(), "packetize_au must clear stale output");
        let mut d = H264Depacketizer::default();
        assert_eq!(d.push(0, 0, &[], true), None);
    }

    fn fragments_of(nal_len: usize) -> PacketizedAu {
        let mut payloads = PacketizedAu::default();
        packetize_au(&au_from_nals(&[nal(5, nal_len)]), &mut payloads);
        assert!(payloads.len() >= 3, "the NAL must span FU-A fragments");
        payloads
    }

    #[test]
    fn stats_count_completed_and_markerless_access_units() {
        let mut d = H264Depacketizer::default();
        assert!(d.push(0, 1000, &nal(1, 20), true).is_some());
        // The marker of ts 2000 is lost; ts 3000 closes it.
        assert_eq!(d.push(1, 2000, &nal(1, 20), false), None);
        assert!(d.push(3, 3000, &nal(1, 20), true).is_some());
        assert!(d.pop_ready().is_some());
        let stats = d.take_stats();
        assert_eq!(stats.access_units_completed, 3);
        assert_eq!(stats.access_units_without_marker, 1);
        assert_eq!(stats.access_units_empty, 0);
        assert_eq!(d.take_stats(), H264DepacketizerStats::default());
    }

    #[test]
    fn stats_survive_a_reset() {
        let mut d = H264Depacketizer::default();
        assert!(d.push(0, 1000, &nal(1, 20), true).is_some());
        assert_eq!(d.push(1, 2000, &nal(1, 20), false), None);
        assert!(d.holds_partial());
        d.reset();
        assert!(!d.holds_partial());
        assert_eq!(d.take_stats().access_units_completed, 1);
    }

    #[test]
    fn stats_count_a_timestamp_that_produced_nothing() {
        let payloads = fragments_of(2_000);
        let mut d = H264Depacketizer::default();
        // Only the start fragment of ts 1000 arrives.
        assert_eq!(d.push(0, 1000, &payloads[0], false), None);
        assert!(d.push(5, 2000, &nal(1, 20), true).is_some());
        let stats = d.take_stats();
        assert_eq!(stats.access_units_empty, 1);
        assert_eq!(stats.fu_dropped_timestamp_boundary, 1);
        assert_eq!(stats.access_units_without_marker, 0);
        assert_eq!(stats.access_units_completed, 1);
    }

    #[test]
    fn stats_count_stale_and_completed_timestamp_packets() {
        let mut d = H264Depacketizer::default();
        assert!(d.push(10, 2000, &nal(1, 20), true).is_some());
        // Older than the completed AU, and equal to it, with no AU in progress.
        assert_eq!(d.push(5, 1000, &nal(1, 20), false), None);
        assert_eq!(d.push(9, 2000, &nal(1, 20), false), None);
        // Older than the AU in progress.
        assert_eq!(d.push(11, 3000, &nal(1, 20), false), None);
        assert_eq!(d.push(8, 2000, &nal(1, 20), false), None);
        let stats = d.take_stats();
        assert_eq!(stats.packets_stale_timestamp, 2);
        assert_eq!(stats.packets_completed_timestamp, 1);
    }

    #[test]
    fn stats_count_each_way_a_partial_fu_is_dropped() {
        let payloads = fragments_of(3_000);
        let mut d = H264Depacketizer::default();

        // Sequence gap: start at 0, next fragment at 2. The gapped fragment is then an orphan, and
        // so is every later fragment of that NAL.
        assert_eq!(d.push(0, 1000, &payloads[0], false), None);
        assert_eq!(d.push(2, 1000, &payloads[1], false), None);
        assert_eq!(d.push(3, 1000, &payloads[2], false), None);
        let stats = d.take_stats();
        assert_eq!(stats.fu_dropped_sequence_gap, 1);
        assert_eq!(stats.fu_orphan_fragments, 2);

        // Unterminated: a new start, then a single NAL with the marker, each cut a partial short.
        assert_eq!(d.push(10, 1000, &payloads[0], false), None);
        assert_eq!(d.push(11, 1000, &payloads[0], false), None);
        assert!(d.push(12, 1000, &nal(1, 20), true).is_some());
        let stats = d.take_stats();
        assert_eq!(stats.fu_dropped_unterminated, 2);
        assert_eq!(stats.fu_dropped_sequence_gap, 0);

        // Timestamp boundary.
        assert_eq!(d.push(20, 2000, &payloads[0], false), None);
        assert_eq!(d.push(21, 3000, &nal(1, 20), false), None);
        assert_eq!(d.take_stats().fu_dropped_timestamp_boundary, 1);

        // A complete NAL drops nothing.
        for (i, p) in payloads.iter().enumerate() {
            let _ = d.push(30 + i as u16, 4000, p, i == payloads.len() - 1);
        }
        let stats = d.take_stats();
        assert_eq!(
            (
                stats.fu_dropped_sequence_gap,
                stats.fu_dropped_unterminated,
                stats.fu_dropped_timestamp_boundary,
                stats.fu_orphan_fragments,
            ),
            (0, 0, 0, 0)
        );
        assert_eq!(stats.access_units_completed, 2);
    }

    #[test]
    fn stats_count_oversize_nals() {
        let mut d = H264Depacketizer::default();
        let big = nal(1, H264_MAX_AU_BYTES - 64);
        assert_eq!(d.push(0, 1000, &big, false), None);
        // The second NAL would push the AU past the cap.
        assert_eq!(d.push(1, 1000, &nal(1, 128), false), None);
        assert_eq!(d.take_stats().nal_oversize_dropped, 1);

        // A fragmented NAL that grows past the cap on its own.
        let mut d = H264Depacketizer::default();
        let start = [0x7c, 0x85];
        let middle = [&[0x7c, 0x05][..], &vec![0u8; 1 << 20]].concat();
        assert_eq!(d.push(0, 1000, &start, false), None);
        for seq in 1..=4u16 {
            assert_eq!(d.push(seq, 1000, &middle, false), None);
        }
        let stats = d.take_stats();
        assert_eq!(stats.nal_oversize_dropped, 1);
        assert_eq!(stats.fu_dropped_sequence_gap, 0);
    }

    #[test]
    fn stats_count_unusable_payloads() {
        let mut d = H264Depacketizer::default();
        let unusable: [&[u8]; 8] = [
            &[],
            &[0x00, 0x01],
            &[0x7c],                   // FU-A with no header
            &[0x7d, 0x80, 0x01],       // FU-B
            &[0x78, 0x00, 0xff, 0xaa], // STAP-A with a lying length
            &[0x78],                   // STAP-A header alone
            &[0x78, 0x00, 0x05],       // STAP-A length with no bytes after it
            &[0x78, 0x00, 0x00],       // STAP-A with a zero length
        ];
        for (seq, payload) in unusable.iter().enumerate() {
            let _ = d.push(seq as u16, 1000, payload, false);
        }
        assert_eq!(d.take_stats().payload_unusable, 8);
        // A well-formed STAP-A is not.
        let mut stap = vec![0x78];
        for n in [nal(7, 6), nal(8, 4)] {
            stap.extend_from_slice(&(n.len() as u16).to_be_bytes());
            stap.extend_from_slice(&n);
        }
        let _ = d.push(10, 1000, &stap, false);
        assert_eq!(d.take_stats().payload_unusable, 0);
    }

    #[test]
    fn fua_rejects_simultaneous_start_and_end_bits() {
        let mut d = H264Depacketizer::default();
        // RFC 6184 §5.8: S and E MUST NOT both be set in the same FU header.
        let both_se = [0x60 | NAL_TYPE_FU_A, 0x80 | 0x40 | NAL_TYPE_IDR, 0xaa, 0xbb];
        assert_eq!(d.push(0, 1000, &both_se, true), None);
        assert_eq!(d.take_stats().payload_unusable, 1);

        // A valid subsequent single NAL still flushes cleanly.
        let valid = nal(1, 20);
        assert_eq!(
            d.push(1, 2000, &valid, true),
            Some((2000, au_from_nals(&[valid])))
        );
    }

    #[test]
    fn fua_rejects_invalid_inner_nal_types() {
        for bad_type in [0u8, NAL_TYPE_STAP_A, NAL_TYPE_FU_A, 31] {
            let mut d = H264Depacketizer::default();
            let start = [0x60 | NAL_TYPE_FU_A, 0x80 | bad_type, 0xaa, 0xbb];
            let end = [0x60 | NAL_TYPE_FU_A, 0x40 | bad_type, 0xcc, 0xdd];
            assert_eq!(d.push(0, 1000, &start, false), None, "type {bad_type}");
            assert_eq!(d.push(1, 1000, &end, true), None, "type {bad_type}");
            assert_eq!(
                d.take_stats().payload_unusable,
                2,
                "both malformed FU-A fragments with type {bad_type} must be counted unusable"
            );
        }
    }

    #[test]
    fn fua_drops_partial_when_continuation_type_changes() {
        let mut d = H264Depacketizer::default();
        let start = [0x60 | NAL_TYPE_FU_A, 0x80 | NAL_TYPE_IDR, 0xaa, 0xbb];
        let mismatched_end = [0x60 | NAL_TYPE_FU_A, 0x40 | 1, 0xcc, 0xdd];
        assert_eq!(d.push(0, 1000, &start, false), None);
        assert_eq!(d.push(1, 1000, &mismatched_end, true), None);
        let stats = d.take_stats();
        assert_eq!(stats.fu_dropped_unterminated, 1);
        assert_eq!(stats.fu_orphan_fragments, 1);
    }

    // A rejected FU-A header after a completed picture must not open the next
    // picture on that timestamp. Otherwise the valid picture after it reads as
    // stale against the rejected packet's offset and is dropped whole.
    #[test]
    fn rejected_fua_header_does_not_open_the_next_picture() {
        for rejected in [&[0x7c, 0x40, 0xaa][..], &[0x7c, 0xc5, 0x40][..]] {
            let mut d = H264Depacketizer::default();
            let first = slice(0, 1);
            assert_eq!(
                d.push_with_time_offset(10, 9000, Some(0), &first, true),
                Some((9000, au_from_nals(std::slice::from_ref(&first))))
            );
            assert_eq!(
                d.push_with_time_offset(11, 9000, Some(8), rejected, false),
                None
            );
            assert_eq!(d.last_packet_timestamp(), None);
            let next = slice(0, 2);
            assert_eq!(
                d.push_with_time_offset(12, 9000, Some(-1), &next, true),
                Some((9001, au_from_nals(std::slice::from_ref(&next))))
            );
            let stats = d.take_stats();
            assert_eq!(stats.payload_unusable, 1);
            assert_eq!(stats.packets_stale_timestamp, 0);
            assert_eq!(stats.packets_completed_timestamp, 0);
        }
    }

    // A continuation whose NAL type disagrees with the start fragment ends the
    // partial in place. Past picture selection, its paced offset jump read as a
    // new picture and flushed the buffered access unit without its marker.
    #[test]
    fn mismatched_fua_continuation_does_not_split_the_buffered_picture() {
        let mut d = H264Depacketizer::default();
        let buffered = slice(0, 1);
        assert_eq!(
            d.push_with_time_offset(10, 9000, Some(0), &buffered, false),
            None
        );
        assert_eq!(
            d.push_with_time_offset(11, 9000, Some(0), &[0x7c, 0x85, 0xaa], false),
            None
        );
        assert_eq!(
            d.push_with_time_offset(12, 9000, Some(20), &[0x7c, 0x41, 0xbb], false),
            None
        );
        assert_eq!(d.last_packet_timestamp(), None);
        let stats = d.take_stats();
        assert_eq!(stats.fu_dropped_unterminated, 1);
        assert_eq!(stats.fu_dropped_timestamp_boundary, 0);
        assert_eq!(stats.fu_orphan_fragments, 1);
        assert_eq!(stats.access_units_without_marker, 0);
        assert_eq!(stats.access_units_shared_timestamp, 0);

        // The buffered access unit survives intact and closes at the next picture.
        let next = slice(0, 3);
        assert_eq!(
            d.push_with_time_offset(13, 9000, Some(20), &next, true),
            Some((9000, au_from_nals(std::slice::from_ref(&buffered))))
        );
    }

    // A rejected FU-A header that the open picture orders earlier is a stale
    // discard. It must not end the partial FU, count as unusable, or close the
    // buffered access unit at its marker. The expected fragment after it still
    // completes the NAL.
    #[test]
    fn stale_rejected_fua_leaves_the_open_picture_and_partial_untouched() {
        let mut d = H264Depacketizer::default();
        let buffered = slice(0, 1);
        assert_eq!(
            d.push_with_time_offset(10, 9000, Some(20), &buffered, false),
            None
        );
        assert_eq!(
            d.push_with_time_offset(11, 9000, Some(20), &[0x7c, 0x85, 0xaa], false),
            None
        );
        assert_eq!(
            d.push_with_time_offset(13, 9000, Some(0), &[0x7c, 0x40, 0xbb], true),
            None
        );
        assert_eq!(d.last_packet_timestamp(), None);
        let rebuilt = vec![0x65, 0xaa, 0xcc];
        assert_eq!(
            d.push_with_time_offset(12, 9000, Some(20), &[0x7c, 0x45, 0xcc], true),
            Some((9000, au_from_nals(&[buffered, rebuilt])))
        );
        let stats = d.take_stats();
        assert_eq!(stats.packets_stale_timestamp, 1);
        assert_eq!(stats.payload_unusable, 0);
        assert_eq!(stats.fu_dropped_unterminated, 0);
        assert_eq!(stats.access_units_without_marker, 0);
    }

    // The same read-only rule holds for the completed-timestamp guard while a
    // successor picture is open. The guarded packet changes no FU or AU state,
    // and the successor still completes through its expected fragment.
    #[test]
    fn completed_timestamp_rejected_fua_leaves_the_open_successor_untouched() {
        let mut d = H264Depacketizer::default();
        let first = slice(0, 1);
        assert_eq!(
            d.push_with_time_offset(10, 9000, Some(0), &first, true),
            Some((9000, au_from_nals(std::slice::from_ref(&first))))
        );
        let buffered = slice(0, 2);
        assert_eq!(
            d.push_with_time_offset(11, 9000, Some(20), &buffered, false),
            None
        );
        assert_eq!(
            d.push_with_time_offset(12, 9000, Some(20), &[0x7c, 0x85, 0xaa], false),
            None
        );
        assert_eq!(
            d.push_with_time_offset(10, 9000, Some(20), &[0x7c, 0x40, 0xbb], true),
            None
        );
        let rebuilt = vec![0x65, 0xaa, 0xcc];
        assert_eq!(
            d.push_with_time_offset(13, 9000, Some(20), &[0x7c, 0x45, 0xcc], true),
            Some((10800, au_from_nals(&[buffered, rebuilt])))
        );
        let stats = d.take_stats();
        assert_eq!(stats.packets_completed_timestamp, 1);
        assert_eq!(stats.payload_unusable, 0);
        assert_eq!(stats.fu_dropped_unterminated, 0);
    }

    // A rejected header on a later timestamp opens no picture and leaves the
    // open one in place. The next admitted packet still finds the boundary and
    // flushes the buffered access unit there.
    #[test]
    fn later_rejected_fua_opens_no_picture_and_leaves_the_open_one_untouched() {
        let mut d = H264Depacketizer::default();
        let buffered = slice(0, 1);
        assert_eq!(
            d.push_with_time_offset(10, 9000, Some(0), &buffered, false),
            None
        );
        assert_eq!(
            d.push_with_time_offset(11, 21_000, Some(0), &[0x7c, 0xc5, 0xaa], false),
            None
        );
        assert_eq!(d.last_packet_timestamp(), None);
        let next = slice(0, 2);
        assert_eq!(
            d.push_with_time_offset(12, 21_000, Some(0), &next, true),
            Some((9000, au_from_nals(std::slice::from_ref(&buffered))))
        );
        let stats = d.take_stats();
        assert_eq!(stats.payload_unusable, 1);
        assert_eq!(stats.access_units_without_marker, 1);
        assert_eq!(stats.access_units_shared_timestamp, 0);
        assert_eq!(stats.packets_stale_timestamp, 0);
    }

    #[test]
    fn stapa_rejects_invalid_inner_nal_types() {
        // STAP-A carrying only invalid inner NAL types (0, nested STAP-A, nested FU-A)
        // must emit nothing and count as unusable.
        for bad_nal in [
            &[0x00, 0x11][..],
            &[0x60 | NAL_TYPE_STAP_A, 0x22],
            &[0x60 | NAL_TYPE_FU_A, 0x85, 0x33],
        ] {
            let mut d = H264Depacketizer::default();
            let mut stap = vec![0x60 | NAL_TYPE_STAP_A];
            stap.extend_from_slice(&(bad_nal.len() as u16).to_be_bytes());
            stap.extend_from_slice(bad_nal);
            assert_eq!(d.push(0, 1000, &stap, true), None);
            assert_eq!(d.take_stats().payload_unusable, 1);
        }

        // Mixed STAP-A with the invalid member between two valid ones: both valid
        // members survive, and the packet counts once as unusable.
        let sps = nal(7, 6);
        let nested_fua = [0x60 | NAL_TYPE_FU_A, 0x85, 0x33];
        let pps = nal(8, 4);
        let mut stap = vec![0x60 | NAL_TYPE_STAP_A];
        for member in [&sps[..], &nested_fua[..], &pps[..]] {
            stap.extend_from_slice(&(member.len() as u16).to_be_bytes());
            stap.extend_from_slice(member);
        }

        let mut d = H264Depacketizer::default();
        assert_eq!(
            d.push(0, 1000, &stap, true),
            Some((1000, au_from_nals(&[sps, pps])))
        );
        assert_eq!(d.take_stats().payload_unusable, 1);
    }

    #[test]
    fn stats_count_ready_queue_evictions() {
        let mut d = H264Depacketizer::default();
        for ts in 0..(H264_MAX_READY_AUS as u32 + 2) {
            d.queue_ready(ts, vec![0]);
        }
        assert_eq!(d.take_stats().access_units_evicted, 2);
        let mut handed_out = 0;
        while d.pop_ready().is_some() {
            handed_out += 1;
        }
        assert_eq!(handed_out, H264_MAX_READY_AUS);
        assert_eq!(
            d.take_stats().access_units_completed,
            H264_MAX_READY_AUS as u32
        );
    }

    /// An AUD-less encoder still frames: every IDR group opens with SPS (the
    /// decoder keyframe gate requires it), so SPS starts a new access unit
    /// when bytes precede it. Without this, an AUD-less stream accumulates to
    /// the 4 MiB cap and is cleared — the call sends nothing, the peer PLIs
    /// forever, and forced IDRs die in the same buffer.
    #[test]
    fn au_splitter_cuts_on_sps_without_aud() {
        let group = |id: u8| {
            let mut au = au_from_nals(&[nal(7, 4), nal(8, 4), nal(5, 60)]);
            au[6] = id;
            au
        };
        let delta = au_from_nals(&[nal(1, 40)]);
        let mut stream = group(1);
        stream.extend_from_slice(&delta);
        stream.extend_from_slice(&group(2));
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        s.push(&stream, &mut out);
        // Like the AUD cut, the boundary lands when the NEXT group's opener
        // arrives: the delta rides with the group it follows, exactly as with
        // a trailing AUD.
        let mut first = group(1);
        first.extend_from_slice(&delta);
        assert_eq!(out, vec![first]);
        assert_eq!(s.finish(), Some(group(2)));
    }

    /// A new IDR picture still closes the previous group instead of batching
    /// a GOP under one timestamp: delta frames ride with the group they
    /// follow, and the trailing IDR starts the next.
    #[test]
    fn au_splitter_cuts_on_idr_after_a_complete_group() {
        // IDR slices opening a picture carry first_mb 0; later slices nonzero.
        let idr = |len: usize| {
            let mut n = vec![0x65, 0x80];
            n.extend((0..len.saturating_sub(2)).map(|i| (i % 251) as u8));
            n
        };
        let group = au_from_nals(&[nal(7, 4), nal(8, 4), idr(60)]);
        let delta = au_from_nals(&[nal(1, 40)]);
        let lone_idr = au_from_nals(&[idr(60)]);
        let mut stream = group.clone();
        stream.extend_from_slice(&delta);
        stream.extend_from_slice(&lone_idr);
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        s.push(&stream, &mut out);
        let mut first = group;
        first.extend_from_slice(&delta);
        assert_eq!(out, vec![first]);
        assert_eq!(s.finish(), Some(lone_idr));
    }

    #[test]
    fn au_splitter_cuts_on_aud() {
        let au1 = au_from_nals(&[nal(9, 2), nal(7, 4), nal(5, 60)]);
        let au2 = au_from_nals(&[nal(9, 2), nal(1, 40)]);
        let mut stream = au1.clone();
        stream.extend_from_slice(&au2);
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        s.push(&stream, &mut out);
        assert_eq!(out, vec![au1]);
        assert_eq!(s.finish(), Some(au2));
        assert_eq!(s.finish(), None);
    }

    #[test]
    fn au_splitter_handles_start_code_split_across_chunks() {
        let au1 = au_from_nals(&[nal(9, 2), nal(1, 30)]);
        let au2 = au_from_nals(&[nal(9, 2), nal(1, 20)]);
        let mut stream = au1.clone();
        stream.extend_from_slice(&au2);
        // Feed byte by byte: start codes and the AUD type byte land on every
        // possible chunk boundary.
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        for b in &stream {
            s.push(std::slice::from_ref(b), &mut out);
        }
        assert_eq!(out, vec![au1]);
        assert_eq!(s.finish(), Some(au2));
    }

    #[test]
    fn au_splitter_without_aud_does_not_grow_unbounded() {
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        let chunk = au_from_nals(&[nal(1, 64 * 1024)]);
        for _ in 0..80 {
            s.push(&chunk, &mut out);
        }
        assert!(out.is_empty());
        // Internal buffer was capped, not grown to ~5 MiB.
        assert!(s.buf.len() <= H264_MAX_AU_BYTES);
    }

    #[test]
    fn au_splitter_pure_garbage_no_start_code_is_capped() {
        // A stream that never yields a start code must not grow the buffer without bound.
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        let chunk = vec![0xabu8; 64 * 1024];
        for _ in 0..80 {
            s.push(&chunk, &mut out);
        }
        assert!(out.is_empty());
        assert!(
            s.buf.len() <= H264_MAX_AU_BYTES,
            "no-start-code stream must be capped, got {}",
            s.buf.len()
        );
    }

    #[test]
    fn video_frame_new_detects_keyframe() {
        let f = VideoFrame::new(au_from_nals(&[nal(5, 30)]));
        assert!(f.keyframe);
        assert_eq!(f.orientation, 0);
        let f = VideoFrame::new(au_from_nals(&[nal(1, 30)]));
        assert!(!f.keyframe);
    }

    /// Decoder keyframe gate (WhatsApp decoder): every IDR group must open
    /// with SPS at NALU index 0 plus PPS, SPS bytes constant all call, no
    /// SEI/AUD at index 0. Round-trips three IDR groups with one constant SPS
    /// through the real send path (`packetize_au`, including an FU-A-split
    /// IDR) into the depacketizer and pins the emitted order.
    #[test]
    fn outbound_idr_groups_open_sps_pps_idr_with_constant_sps() {
        let sps = nal(7, 24);
        let pps = nal(8, 8);
        // Two IDR groups sharing one SPS, with a delta frame between: the
        // stream shape a live call repeats.
        let groups = [
            au_from_nals(&[sps.clone(), pps.clone(), nal(5, 2000)]),
            au_from_nals(&[nal(1, 60)]),
            au_from_nals(&[sps.clone(), pps.clone(), nal(5, 900)]),
        ];
        for au in &groups {
            let mut payloads = PacketizedAu::default();
            packetize_au(au, &mut payloads);
            let got = depacketize_all(payloads.iter()).expect("reassembled AU");
            let nals: Vec<_> = split_annexb(&got).collect();
            let types: Vec<u8> = nals.iter().map(|n| nal_unit_type(n)).collect();
            if au_has_idr(au) {
                assert!(
                    types.len() >= 3,
                    "an IDR group must keep SPS, PPS and IDR, got {types:?}"
                );
                assert_eq!(
                    types[0], 7,
                    "SPS must open the IDR group at NALU index 0, got {types:?}"
                );
                assert_eq!(types[1], 8, "PPS must follow SPS at index 1, got {types:?}");
                assert!(
                    types.contains(&5),
                    "the IDR slice must survive, got {types:?}"
                );
                assert!(
                    !types.contains(&9),
                    "no AUD may reach the wire, got {types:?}"
                );
                assert_eq!(
                    nals[0],
                    sps.as_slice(),
                    "SPS bytes must stay constant across the call"
                );
            } else {
                assert_eq!(types, [1], "delta frames pass through untouched");
            }
        }
    }

    /// Encoder-only AUDs never reach the wire: the packetizer drops them so a
    /// supplier-side AUD cannot take NALU index 0 from SPS.
    #[test]
    fn outbound_aud_first_input_still_opens_sps() {
        let sps = nal(7, 24);
        let au = au_from_nals(&[nal(9, 2), sps.clone(), nal(8, 8), nal(5, 100)]);
        let mut payloads = PacketizedAu::default();
        packetize_au(&au, &mut payloads);
        let got = depacketize_all(payloads.iter()).expect("reassembled AU");
        let types: Vec<u8> = split_annexb(&got).map(nal_unit_type).collect();
        assert_eq!(types[0], 7, "AUD dropped, SPS opens, got {types:?}");
    }

    /// SEI NALs are supplemental metadata no decoder needs for rendering, and
    /// a leading SEI breaks the decoder keyframe gate (SPS must open at index
    /// 0). The packetizer strips them exactly like encoder-only AUDs; a peer
    /// that needs SEI passthrough uses `packetize_au_keep_sei` explicitly.
    #[test]
    fn outbound_sei_first_input_goes_out_sps_first() {
        let sps = nal(7, 24);
        let au = au_from_nals(&[nal(6, 12), sps.clone(), nal(8, 8), nal(5, 100)]);
        let mut payloads = PacketizedAu::default();
        packetize_au(&au, &mut payloads);
        let got = depacketize_all(payloads.iter()).expect("reassembled AU");
        let nals: Vec<_> = split_annexb(&got).collect();
        let types: Vec<u8> = nals.iter().map(|n| nal_unit_type(n)).collect();
        assert_eq!(types[0], 7, "SEI stripped, SPS opens, got {types:?}");
        assert_eq!(nals[0], sps.as_slice(), "SPS bytes intact");
        assert!(
            !types.contains(&6),
            "no SEI may reach the wire, got {types:?}"
        );
    }

    /// Explicit opt-in for the strip default above: keeps SEI for a peer that
    /// needs the metadata, verified byte-identical apart from the kept unit.
    #[test]
    fn keep_sei_variant_preserves_sei() {
        let au = au_from_nals(&[nal(6, 12), nal(7, 24), nal(8, 8), nal(5, 100)]);
        let mut payloads = PacketizedAu::default();
        packetize_au_keep_sei(&au, &mut payloads);
        let got = depacketize_all(payloads.iter()).expect("reassembled AU");
        let types: Vec<u8> = split_annexb(&got).map(nal_unit_type).collect();
        assert_eq!(types[0], 6, "keep variant preserves SEI, got {types:?}");
    }

    /// SEI after the first VCL NAL is metadata, not a gate violation: only
    /// leading SEI is stripped.
    #[test]
    fn outbound_trailing_sei_is_preserved() {
        let au = au_from_nals(&[nal(7, 24), nal(8, 8), nal(5, 100), nal(6, 12)]);
        let mut payloads = PacketizedAu::default();
        packetize_au(&au, &mut payloads);
        let got = depacketize_all(payloads.iter()).expect("reassembled AU");
        let types: Vec<u8> = split_annexb(&got).map(nal_unit_type).collect();
        assert_eq!(types, [7, 8, 5, 6], "trailing SEI kept, got {types:?}");
    }

    /// `first_mb_in_slice` reads the first Exp-Golomb code: `1` is macroblock
    /// 0, longer codes count up, emulation prevention is skipped, and short
    /// input refuses instead of guessing.
    #[test]
    fn first_mb_in_slice_reads_exp_golomb() {
        // `1` → 0; `010` → 1.
        assert_eq!(first_mb_in_slice(&[0x41, 0x80]), Some(0));
        assert_eq!(first_mb_in_slice(&[0x41, 0x40]), Some(1));
        // `00 00 03 80` parses exactly like `00 00 80`: the prevention byte
        // is skipped, not read as leading zeros.
        assert_eq!(
            first_mb_in_slice(&[0x41, 0x00, 0x00, 0x80]),
            first_mb_in_slice(&[0x41, 0x00, 0x00, 0x03, 0x80])
        );
        assert_eq!(first_mb_in_slice(&[0x41]), None);
        assert_eq!(first_mb_in_slice(&[]), None);
    }

    /// Non-IDR pictures split on VCL picture starts, not just on SPS: without
    /// this, every delta between keyframes batches into the previous group
    /// under one RTP timestamp and marker.
    #[test]
    fn au_splitter_cuts_on_vcl_picture_start() {
        // Slice headers with first_mb 0, then 16: two pictures of one stream.
        let pic = |first_mb: &[u8], len: usize| {
            let mut n = vec![0x41];
            n.extend_from_slice(first_mb);
            n.extend((0..len.saturating_sub(1 + first_mb.len())).map(|i| (i % 251) as u8));
            n
        };
        let au1 = au_from_nals(&[pic(&[0x80], 30)]);
        let au2 = au_from_nals(&[pic(&[0x80], 30)]);
        let mut stream = au1.clone();
        stream.extend_from_slice(&au2);
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        s.push(&stream, &mut out);
        assert_eq!(out, vec![au1]);
        assert_eq!(s.finish(), Some(au2));

        // A second slice of the SAME picture (first_mb nonzero) never cuts.
        let multi = au_from_nals(&[vec![0x41, 0x80, 0x01], vec![0x41, 0x08, 0x80, 0x02]]);
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        s.push(&multi, &mut out);
        assert!(out.is_empty(), "one picture stays one AU");
        assert_eq!(s.finish(), Some(multi));
    }

    /// A VCL NAL split across read chunks still frames: when the slice header
    /// has not fully arrived the splitter rewinds and rechecks on the next
    /// push instead of advancing past the boundary forever.
    #[test]
    fn au_splitter_rechecks_partial_slice_header() {
        let pic = |first_mb: &[u8], len: usize| {
            let mut n = vec![0x41];
            n.extend_from_slice(first_mb);
            n.extend((0..len.saturating_sub(1 + first_mb.len())).map(|i| (i % 251) as u8));
            n
        };
        let au1 = au_from_nals(&[pic(&[0x80], 30)]);
        let au2 = au_from_nals(&[pic(&[0x80], 30)]);
        let mut stream = au1.clone();
        stream.extend_from_slice(&au2);
        // Split mid-slice-header of the second picture: the type byte (0x41)
        // arrives alone, the header bit with the next chunk.
        let cut = au1.len() + 3 + 1;
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        s.push(&stream[..cut], &mut out);
        assert!(out.is_empty(), "nothing decidable yet");
        s.push(&stream[cut..], &mut out);
        assert_eq!(out, vec![au1]);
        assert_eq!(s.finish(), Some(au2));
    }

    /// A VCL NAL whose slice header never becomes readable must not grow the
    /// buffer without bound: the wait path enforces the cap like the loop
    /// end, and framing recovers on later well-formed input.
    #[test]
    fn au_splitter_corrupt_slice_header_is_capped() {
        // 32 leading zero bits: no decodable Exp-Golomb code, permanently None.
        let corrupt = vec![0x41, 0x00, 0x00, 0x00, 0x00, 0x40];
        assert_eq!(first_mb_in_slice(&corrupt), None);
        let mut first = START_CODE.to_vec();
        first.extend_from_slice(&corrupt);
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        s.push(&first, &mut out);
        assert!(out.is_empty());
        let chunk = vec![0xabu8; 64 * 1024];
        for _ in 0..80 {
            s.push(&chunk, &mut out);
        }
        assert!(out.is_empty());
        assert!(
            s.buf.len() <= H264_MAX_AU_BYTES,
            "corrupt-header stream must be capped, got {}",
            s.buf.len()
        );
        // Framing recovers: the next group's SPS still cuts an AU boundary.
        let group = au_from_nals(&[nal(7, 4), nal(8, 4), nal(5, 60)]);
        s.push(&group, &mut out);
        s.push(&group, &mut out);
        assert_eq!(out.len(), 1, "emissions must resume after the cap drop");
        assert!(
            out[0].ends_with(&group),
            "the cut lands on the second group's SPS"
        );
    }

    /// Repeated SPS before the first slice stay with their group: SPS only
    /// opens a group once a picture is buffered, so a parameter-set-only AU
    /// is never emitted to be dropped downstream.
    #[test]
    fn au_splitter_leading_sps_without_vcl_stays_together() {
        let mut first = au_from_nals(&[nal(7, 4)]);
        first.extend_from_slice(&au_from_nals(&[nal(7, 4), nal(8, 4), nal(5, 60)]));
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        s.push(&first, &mut out);
        assert!(
            out.is_empty(),
            "leading SPS must not split before any picture"
        );
        let group = au_from_nals(&[nal(7, 4), nal(8, 4), nal(5, 60)]);
        s.push(&group, &mut out);
        assert_eq!(out, vec![first]);
        assert_eq!(s.finish(), Some(group));
    }

    /// Data partitions (types 3/4) carry slice_id, not first_mb_in_slice: a
    /// partition with id 0 must not split away from its partition A.
    #[test]
    fn au_splitter_data_partitions_stay_with_partition_a() {
        // 0x80 is ue(0): first_mb 0 on partition A, slice_id 0 on partition B.
        let mut part_a = vec![0x42, 0x80];
        part_a.extend((0..28).map(|i| (i % 251) as u8));
        let mut part_b = vec![0x43, 0x80];
        part_b.extend((0..28).map(|i| (i % 251) as u8));
        let stream = au_from_nals(&[part_a, part_b]);
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        s.push(&stream, &mut out);
        assert!(out.is_empty(), "partitions B/C ride with their partition A");
        assert_eq!(s.finish(), Some(stream));
    }

    /// Production local-encoder shape: a multi-slice IDR group (SPS, PPS,
    /// four IDR slices) frames as one AU and survives packetize/depacketize
    /// intact, still reading as a keyframe.
    #[test]
    fn production_multislice_idr_group_round_trips() {
        let slice = |first: &[u8]| {
            let mut n = vec![0x65];
            n.extend_from_slice(first);
            n.extend((0..60).map(|i| (i % 251) as u8));
            n
        };
        let stream = au_from_nals(&[
            nal(7, 4),
            nal(8, 4),
            slice(&[0x80]),
            slice(&[0x08, 0x80]),
            slice(&[0x08, 0x80]),
            slice(&[0x08, 0x80]),
        ]);
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        s.push(&stream, &mut out);
        assert!(out.is_empty(), "multi-slice IDR stays one AU");
        let au = s.finish().expect("trailing AU");
        assert_eq!(au, stream);
        let mut payloads = PacketizedAu::default();
        packetize_au(&au, &mut payloads);
        let got = depacketize_all(payloads.iter()).expect("AU must reassemble");
        assert_eq!(got, au);
        assert!(au_is_keyframe(&got));
    }

    /// Prefix NALs between an SEI run and its picture do not break the run:
    /// VCL, SEI, PPS, VCL frames as [VCL] + [SEI, PPS, VCL].
    #[test]
    fn au_splitter_sei_run_survives_prefix_nals() {
        let vcl = |first: &[u8]| {
            let mut n = vec![0x41];
            n.extend_from_slice(first);
            n.extend((0..30).map(|i| (i % 251) as u8));
            n
        };
        let (first, second) = (vcl(&[0x80]), vcl(&[0x80]));
        let (sei, pps) = (vec![0x06, 0x05, 0x11, 0x22], nal(8, 4));
        let stream = au_from_nals(&[first.clone(), sei.clone(), pps.clone(), second.clone()]);
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        s.push(&stream, &mut out);
        assert_eq!(out, vec![au_from_nals(&[first])]);
        assert_eq!(s.finish(), Some(au_from_nals(&[sei, pps, second])));
    }

    /// An SEI preceding a group opener rides with the group: VCL, SEI, SPS,
    /// PPS, IDR frames as [VCL] + [SEI, SPS, PPS, IDR], so the metadata keeps
    /// the timestamp of the picture it describes.
    #[test]
    fn au_splitter_sei_rides_with_group_opener() {
        let vcl = |first: &[u8]| {
            let mut n = vec![0x41];
            n.extend_from_slice(first);
            n.extend((0..30).map(|i| (i % 251) as u8));
            n
        };
        let idr = vec![0x65, 0x80, 0x01, 0x02];
        let (first, sei, sps, pps) = (
            vcl(&[0x80]),
            vec![0x06, 0x05, 0x11, 0x22],
            nal(7, 4),
            nal(8, 4),
        );
        let stream = au_from_nals(&[
            first.clone(),
            sei.clone(),
            sps.clone(),
            pps.clone(),
            idr.clone(),
        ]);
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        s.push(&stream, &mut out);
        assert_eq!(out, vec![au_from_nals(&[first])]);
        let rest = s.finish().expect("trailing AU");
        assert_eq!(
            rest,
            au_from_nals(&[sei, sps.clone(), pps.clone(), idr.clone()])
        );
        let mut payloads = PacketizedAu::default();
        packetize_au(&rest, &mut payloads);
        assert_eq!(
            depacketize_all(payloads.iter()),
            Some(au_from_nals(&[sps, pps, idr.clone()]))
        );
        assert!(au_is_keyframe(&rest));
    }

    /// An SEI preceding a new picture rides with it: VCL, SEI, VCL frames as
    /// [VCL] + [SEI, VCL], so the metadata keeps its picture's timestamp.
    /// Pre-VCL now, the default packetizer drops the SEI instead of sending
    /// it on the previous picture's timestamp.
    #[test]
    fn au_splitter_sei_rides_with_following_picture() {
        let vcl = |first: &[u8]| {
            let mut n = vec![0x41];
            n.extend_from_slice(first);
            n.extend((0..30).map(|i| (i % 251) as u8));
            n
        };
        let (first, second) = (vcl(&[0x80]), vcl(&[0x80]));
        let sei = vec![0x06, 0x05, 0x11, 0x22];
        let stream = au_from_nals(&[first.clone(), sei.clone(), second.clone()]);
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        s.push(&stream, &mut out);
        assert_eq!(out, vec![au_from_nals(&[first])]);
        let rest = s.finish().expect("trailing AU");
        assert_eq!(rest, au_from_nals(&[sei, second.clone()]));
        let mut payloads = PacketizedAu::default();
        packetize_au(&rest, &mut payloads);
        assert_eq!(
            depacketize_all(payloads.iter()),
            Some(au_from_nals(&[second]))
        );
    }

    /// Every push ends exactly on a start code here, so only the
    /// wait-for-type-byte exit runs: it must enforce the cap like every
    /// other exit, or the buffer grows without bound and `finish` returns it.
    #[test]
    fn au_splitter_trailing_start_code_is_capped() {
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        let mut chunk = vec![0xabu8; 64 * 1024];
        chunk.extend_from_slice(&START_CODE);
        for _ in 0..80 {
            s.push(&chunk, &mut out);
        }
        assert!(out.is_empty());
        assert!(
            s.buf.len() <= H264_MAX_AU_BYTES,
            "trailing-start-code stream must be capped, got {}",
            s.buf.len()
        );
    }

    /// A start code split across pushes after a handoff is still found: the
    /// resume keeps the usual three-byte overlap instead of skipping to the
    /// end and merging the next picture into the current AU.
    #[test]
    fn au_splitter_handoff_keeps_start_code_overlap() {
        let vcl = |first: &[u8]| {
            let mut n = vec![0x41];
            n.extend_from_slice(first);
            n.extend((0..30).map(|i| (i % 251) as u8));
            n
        };
        let (a, b, c) = (vcl(&[0x80]), vcl(&[0x80]), vcl(&[0x80]));
        let sei = vec![0x06, 0x05, 0x11, 0x22];
        let mut part1 = au_from_nals(&[a.clone(), sei.clone()]);
        part1.extend_from_slice(&START_CODE);
        part1.extend_from_slice(&b);
        // Trailing start-code prefix; part2 completes it into c's start code.
        part1.extend_from_slice(&[0x00, 0x00]);
        let mut part2 = vec![0x00, 0x01];
        part2.extend_from_slice(&c);
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        s.push(&part1, &mut out);
        let first_au = au_from_nals(&[a]);
        let second_au = au_from_nals(&[sei, b]);
        assert_eq!(out, vec![first_au.clone()]);
        s.push(&part2, &mut out);
        assert_eq!(out, vec![first_au, second_au]);
        assert_eq!(s.finish(), Some(au_from_nals(&[c])));
    }

    /// A picture following a handed-off SEI still closes its own AU: the
    /// handoff retains the buffered VCL state, so VCL3 splits away from
    /// [SEI, VCL2] instead of merging two pictures under one timestamp.
    #[test]
    fn au_splitter_picture_after_sei_handoff_still_cuts() {
        let vcl = |first: &[u8]| {
            let mut n = vec![0x41];
            n.extend_from_slice(first);
            n.extend((0..30).map(|i| (i % 251) as u8));
            n
        };
        let (a, b, c) = (vcl(&[0x80]), vcl(&[0x80]), vcl(&[0x80]));
        let sei = vec![0x06, 0x05, 0x11, 0x22];
        let stream = au_from_nals(&[a.clone(), sei.clone(), b.clone(), c.clone()]);
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        s.push(&stream, &mut out);
        assert_eq!(out, vec![au_from_nals(&[a]), au_from_nals(&[sei, b])]);
        assert_eq!(s.finish(), Some(au_from_nals(&[c])));
    }

    /// `finish` leaves no framing facts behind: a splitter reused for a new
    /// stream neither keeps a stale AUD mode nor splits the new stream's
    /// leading parameter sets.
    #[test]
    fn au_splitter_finish_resets_framing_state() {
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        s.push(&au_from_nals(&[nal(9, 2), nal(7, 4), nal(5, 60)]), &mut out);
        assert!(s.seen_aud && s.buf_has_vcl);
        s.finish();
        assert!(!s.seen_aud && !s.buf_has_vcl);
        // AUD-less groups frame on the reused splitter.
        let group = au_from_nals(&[nal(7, 4), nal(8, 4), nal(5, 60)]);
        s.push(&group, &mut out);
        s.push(&group, &mut out);
        assert_eq!(out, vec![group.clone()]);
        assert_eq!(s.finish(), Some(group));
    }

    /// A runaway reset restores AUD-less framing: after the cap drops a
    /// stream that once carried AUDs, SPS groups frame again instead of
    /// accumulating to the cap forever.
    #[test]
    fn au_splitter_runaway_reset_restores_audless_framing() {
        let aud_au = au_from_nals(&[nal(9, 2), nal(7, 4), nal(5, 60)]);
        let mut s = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        s.push(&aud_au, &mut out);
        assert!(s.seen_aud);
        let chunk = au_from_nals(&[nal(1, 64 * 1024)]);
        for _ in 0..80 {
            s.push(&chunk, &mut out);
        }
        let group = au_from_nals(&[nal(7, 4), nal(8, 4), nal(5, 60)]);
        s.push(&group, &mut out);
        s.push(&group, &mut out);
        // The chunk residue cut at the first post-reset SPS is itself an AU;
        // the point is the second group boundary lands again.
        assert_eq!(out.len(), 2, "AUD-less groups must frame after the reset");
        assert_eq!(out[1], group, "the cut lands on the second group's SPS");
        assert_eq!(s.finish(), Some(group));
    }
}
