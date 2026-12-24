//! RTCP: standard sender/source reports and WhatsApp compact reports (PT 208/209).
//! The SR's NTP timestamp is taken as a `now_ms` argument so this stays
//! pure/no-clock (caller passes `wacore::time`).

/// The bucket estimator keeps this many buckets, each a tenth of the window wide.
const RATE_BUCKET_COUNT: usize = 10;
/// The bucket estimator reports nothing until the retained buckets span this many buckets. Web
/// initialises the threshold to one less than the bucket count.
const RATE_BUCKET_FULL_THRESHOLD: u8 = (RATE_BUCKET_COUNT - 1) as u8;

/// Parameters of one reception-statistics stream, fixed when the stream's statistics are built.
///
/// The defaults are the Web initial values before per-account overrides, which no settings source
/// in this crate carries yet. Production builders pass [`ReceptionConfig::default`] explicitly, so
/// a future settings source has one place to enter and no setter has to exist for tests to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReceptionConfig {
    /// Smallest disorder window, in packets, the loss accounting adapts within.
    pub reorder_window_min: u32,
    /// Largest disorder window, in packets.
    pub reorder_window_max: u32,
    /// Send the loss fraction through transport feedback instead of the report block.
    pub loss_via_transport_feedback: bool,
    /// Bitrate estimator window in milliseconds. Not the report interval.
    pub bitrate_window_ms: u64,
    /// Use the bucket estimator over the sample estimator.
    pub use_bucket_bitrate: bool,
}

impl Default for ReceptionConfig {
    fn default() -> Self {
        Self {
            reorder_window_min: 0,
            reorder_window_max: 20,
            loss_via_transport_feedback: false,
            bitrate_window_ms: 1000,
            use_bucket_bitrate: false,
        }
    }
}
/// How many recent sequence numbers are remembered to ignore repeats in reception statistics.
const SEEN_SEQUENCE_BITS: usize = 2048;
const SEEN_SEQUENCE_WORDS: usize = SEEN_SEQUENCE_BITS / 64;

pub const RTCP_PT_SR: u8 = 200;
pub const RTCP_PT_RR: u8 = 201;
pub const RTCP_PT_SDES: u8 = 202;
pub const RTCP_PT_RTPFB: u8 = 205;
pub const RTCP_PT_PSFB: u8 = 206;
pub const RTCP_PT_WA_COMPACT: u8 = 208;
pub const RTCP_PT_WA_COMPACT2: u8 = 209;
pub const RTCP_HEADER_LEN: usize = 8;
pub const SRTCP_TRAILER_LEN: usize = 14;
pub const WHATSAPP_RTCP_CNAME_LEN: usize = 18;

/// NTP epoch offset (seconds between 1900-01-01 and 1970-01-01).
const NTP_UNIX_OFFSET_SECS: u64 = 2_208_988_800;

pub fn is_rtcp_packet(data: &[u8]) -> bool {
    data.len() >= RTCP_HEADER_LEN && (data[0] >> 6) & 0x03 == 2 && (192..=223).contains(&data[1])
}

pub fn rtcp_payload_type(data: &[u8]) -> Option<u8> {
    is_rtcp_packet(data).then(|| data[1])
}

pub fn parse_rtcp_sender_ssrc(data: &[u8]) -> Option<u32> {
    if !is_rtcp_packet(data) {
        return None;
    }
    Some(u32::from_be_bytes([data[4], data[5], data[6], data[7]]))
}

/// Fields useful for proving whether the peer reports or requests one of our streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtcpSummary {
    pub packet_types: Vec<u8>,
    pub sender_ssrc: u32,
    pub referenced_ssrcs: Vec<u32>,
    pub report_blocks: Vec<RtcpReportBlock>,
    pub feedback: Vec<RtcpFeedback>,
    pub sdes_cname_lengths: Vec<usize>,
    /// The native video profile sets bit 4 separately from the four-bit report count.
    pub uses_whatsapp_profile_extension: bool,
}

/// The neutral RTCP payload types are the one definition: the parser fills them and the public
/// `CallEvent::RtcpReceived` carries them across the seam.
pub use crate::voip_control::MediaRtcpFeedback as RtcpFeedback;
pub use crate::voip_control::MediaRtcpReportBlock as RtcpReportBlock;

fn check_sdes_cname_lengths(
    packet: &[u8],
    raw_count: usize,
    mut cname_lengths: Option<&mut Vec<usize>>,
) -> Option<bool> {
    if walk_sdes_cname_lengths(packet, raw_count, &mut cname_lengths).is_some() {
        return Some(false);
    }
    if raw_count & 0x10 == 0 {
        return None;
    }
    // The full-count walk can leave partial lengths behind, so reset before the profile retry.
    if let Some(lengths) = cname_lengths.as_mut() {
        lengths.clear();
    }
    walk_sdes_cname_lengths(packet, raw_count & 0x0f, &mut cname_lengths)?;
    Some(true)
}

fn walk_sdes_cname_lengths(
    packet: &[u8],
    source_count: usize,
    cname_lengths: &mut Option<&mut Vec<usize>>,
) -> Option<()> {
    let mut cursor = 4usize;
    for _ in 0..source_count {
        cursor = cursor.checked_add(4)?;
        packet.get(cursor - 4..cursor)?;
        loop {
            let item_type = *packet.get(cursor)?;
            cursor += 1;
            if item_type == 0 {
                while cursor & 3 != 0 {
                    if *packet.get(cursor)? != 0 {
                        return None;
                    }
                    cursor += 1;
                }
                break;
            }
            let item_len = *packet.get(cursor)? as usize;
            cursor += 1;
            packet.get(cursor..cursor.checked_add(item_len)?)?;
            if item_type == 1
                && let Some(lengths) = cname_lengths.as_mut()
            {
                lengths.push(item_len);
            }
            cursor += item_len;
        }
    }
    (cursor == packet.len()).then_some(())
}

/// Block strides the formats on this transport produce. Twenty-four is the RFC block, thirty-two
/// is the multi-session block, and forty-eight is the single-session block with its extension.
const KNOWN_REPORT_STRIDES: [usize; 3] = [24, 32, 48];

/// Choose the block count, stride, and profile reading for one SR or RR packet.
///
/// The first byte packs the profile bit beside only the low nibble of the count in the WhatsApp
/// multi-session form, so counts from sixteen upward wrap the nibble and the bit reads as part of
/// a plain count. The packet length separates the readings. A thirty-two-byte stride can only be
/// the multi form, whose encoder sets that bit only for the profile, so its wrapped count wins
/// over a plain count at the same length. A plain count at a twenty-four-byte stride stays plain,
/// because the multi form never emits that stride.
fn report_block_layout(raw_count: usize, available: usize) -> Option<(usize, usize, bool)> {
    if available == 0 {
        return match raw_count {
            0 => Some((0, 24, false)),
            0x10 => Some((0, 24, true)),
            _ => None,
        };
    }
    let low_nibble = raw_count & 0x0f;
    let profile_bit = raw_count & 0x10 != 0;
    let wrapped = 16 + low_nibble;
    if available == wrapped.checked_mul(32)? {
        return Some((wrapped, 32, profile_bit));
    }
    if profile_bit && low_nibble > 0 {
        for stride in [32, 48] {
            if available == low_nibble.checked_mul(stride)? {
                return Some((low_nibble, stride, true));
            }
        }
    }
    if raw_count > 0 {
        for stride in KNOWN_REPORT_STRIDES {
            if available == raw_count.checked_mul(stride)? {
                return Some((raw_count, stride, false));
            }
        }
    }
    // No known stride fits. Keep the loose reading for a stride this crate has not seen, with
    // the profile bit stripped only when the plain count cannot fit the bytes present.
    if profile_bit && low_nibble > 0 && available < raw_count.checked_mul(24)? {
        if available < low_nibble.checked_mul(24)? {
            return None;
        }
        let stride = if available.is_multiple_of(low_nibble) {
            available / low_nibble
        } else {
            24
        };
        return (stride >= 24).then_some((low_nibble, stride, true));
    }
    if raw_count == 0 || available < raw_count.checked_mul(24)? {
        return None;
    }
    let stride = if available.is_multiple_of(raw_count) {
        available / raw_count
    } else {
        24
    };
    (stride >= 24).then_some((raw_count, stride, false))
}

fn parse_report_blocks(
    packet: &[u8],
    start: usize,
    raw_count: usize,
) -> Option<(Vec<RtcpReportBlock>, bool)> {
    let available = packet.len().checked_sub(start)?;
    let (report_count, stride, uses_whatsapp_profile_extension) =
        report_block_layout(raw_count, available)?;
    if report_count == 0 {
        return Some((Vec::new(), uses_whatsapp_profile_extension));
    }

    let mut reports = Vec::with_capacity(report_count);
    for index in 0..report_count {
        let at = start.checked_add(index.checked_mul(stride)?)?;
        let block = packet.get(at..at.checked_add(stride)?)?;
        let cumulative_raw = u32::from_be_bytes([0, block[5], block[6], block[7]]) as i32;
        let cumulative_lost = if cumulative_raw & 0x80_0000 != 0 {
            cumulative_raw | !0x00ff_ffff
        } else {
            cumulative_raw
        };
        reports.push(RtcpReportBlock {
            ssrc: u32::from_be_bytes(block[0..4].try_into().ok()?),
            fraction_lost: block[4],
            cumulative_lost,
            extended_highest_sequence: u32::from_be_bytes(block[8..12].try_into().ok()?),
            jitter: u32::from_be_bytes(block[12..16].try_into().ok()?),
            last_sender_report: u32::from_be_bytes(block[16..20].try_into().ok()?),
            delay_since_last_sender_report: u32::from_be_bytes(block[20..24].try_into().ok()?),
            profile_extension: block[24..].to_vec(),
        });
    }
    Some((reports, uses_whatsapp_profile_extension))
}

fn next_rtcp_member(data: &[u8], offset: usize) -> Option<(&[u8], usize)> {
    let header = data.get(offset..offset.checked_add(4)?)?;
    if (header[0] >> 6) & 0x03 != 2 || !(192..=223).contains(&header[1]) {
        return None;
    }
    let words = u16::from_be_bytes([header[2], header[3]]) as usize + 1;
    let packet_len = words.checked_mul(4)?;
    let next_offset = offset.checked_add(packet_len)?;
    let packet = data.get(offset..next_offset)?;
    if packet.len() < RTCP_HEADER_LEN {
        return None;
    }

    // RTCP padding belongs only to the final compound member and is not FCI.
    let packet = if packet[0] & 0x20 != 0 {
        let padding = usize::from(*packet.last()?);
        if next_offset != data.len()
            || padding == 0
            || padding % 4 != 0
            || padding > packet.len() - RTCP_HEADER_LEN
        {
            return None;
        }
        &packet[..packet.len() - padding]
    } else {
        packet
    };

    Some((packet, next_offset))
}

/// Parse a decrypted RTCP compound packet. Referenced SSRCs include SR/RR report blocks and the
/// media targets of transport/payload feedback (NACK, PLI, FIR).
pub fn summarize_rtcp(data: &[u8]) -> Option<RtcpSummary> {
    let mut offset = 0usize;
    let mut packet_types = Vec::new();
    let mut referenced_ssrcs = Vec::new();
    let mut report_blocks = Vec::new();
    let mut feedback = Vec::new();
    let mut sdes_cname_lengths = Vec::new();
    let mut sender_ssrc = None;
    let mut uses_whatsapp_profile_extension = false;

    while offset < data.len() {
        let (packet, next_offset) = next_rtcp_member(data, offset)?;

        let packet_type = packet[1];
        let raw_count = (packet[0] & 0x1f) as usize;
        let this_sender = u32::from_be_bytes(packet[4..8].try_into().ok()?);
        sender_ssrc.get_or_insert(this_sender);
        packet_types.push(packet_type);

        let report_start = match packet_type {
            RTCP_PT_SR => Some(28),
            RTCP_PT_RR => Some(8),
            _ => None,
        };
        if let Some(start) = report_start {
            let (mut parsed, uses_profile) = parse_report_blocks(packet, start, raw_count)?;
            uses_whatsapp_profile_extension |= uses_profile;
            referenced_ssrcs.extend(parsed.iter().map(|report| report.ssrc));
            report_blocks.append(&mut parsed);
        }

        if matches!(packet_type, RTCP_PT_RTPFB | RTCP_PT_PSFB) {
            if packet.len() < 12 {
                return None;
            }
            let fmt = if raw_count & 0x10 != 0 {
                uses_whatsapp_profile_extension = true;
                raw_count & 0x0f
            } else {
                raw_count
            };
            let media_ssrc = u32::from_be_bytes(packet[8..12].try_into().ok()?);
            feedback.push(RtcpFeedback {
                packet_type,
                fmt: fmt as u8,
                sender_ssrc: this_sender,
                media_ssrc,
                fci: packet[12..].to_vec(),
            });
            if media_ssrc != 0 {
                referenced_ssrcs.push(media_ssrc);
            }
            // FIR commonly leaves the media-source field zero and names targets in 8-byte FCI rows.
            if packet_type == RTCP_PT_PSFB && fmt == 4 {
                let (chunks, remainder) = packet[12..].as_chunks::<8>();
                if !remainder.is_empty() {
                    return None;
                }
                for fci in chunks {
                    referenced_ssrcs.push(u32::from_be_bytes(fci[..4].try_into().ok()?));
                }
            }
        } else if packet_type == RTCP_PT_WA_COMPACT && packet.len() >= 12 {
            referenced_ssrcs.push(u32::from_be_bytes(packet[8..12].try_into().ok()?));
        } else if packet_type == RTCP_PT_SDES {
            let mut parsed = Vec::new();
            let uses_profile = check_sdes_cname_lengths(packet, raw_count, Some(&mut parsed))?;
            uses_whatsapp_profile_extension |= uses_profile;
            sdes_cname_lengths.extend(parsed);
        }

        offset = next_offset;
    }

    referenced_ssrcs.sort_unstable();
    referenced_ssrcs.dedup();
    Some(RtcpSummary {
        packet_types,
        sender_ssrc: sender_ssrc?,
        referenced_ssrcs,
        report_blocks,
        feedback,
        sdes_cname_lengths,
        uses_whatsapp_profile_extension,
    })
}

#[derive(Clone, Copy, Debug)]
pub struct RtcpSenderStats {
    pub packets_sent: u32,
    pub octets_sent: u32,
    pub rtp_timestamp: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RtcpReceptionReport {
    pub ssrc: u32,
    pub fraction_lost: u8,
    pub cumulative_lost: i32,
    pub extended_highest_sequence: u32,
    pub jitter: u32,
    pub last_sender_report: u32,
    pub delay_since_last_sender_report: u32,
    /// Payload bytes received on the stream so far, modulo 2^32: the first word of the native
    /// report's extension.
    pub bytes_received: u32,
    /// The stream's current receive rate in bit/s, from the estimator selecting between the
    /// sample and window calculations: the extension's sixth word.
    pub receive_rate_bps: u32,
    /// The session bandwidth-estimate word a multi-session report writes at block offset 28.
    /// No estimator in this crate supplies one yet, so production reports carry zero here
    /// rather than borrowing the receive rate above, which is a different measurement.
    pub session_bwe: u32,
}

#[derive(Debug)]
enum BitrateState {
    Samples(SampleState),
    Buckets(BucketState),
}

#[derive(Debug, Default)]
struct SampleState {
    time_ms: Option<u64>,
    bytes: u64,
    prev_time_ms: Option<u64>,
    prev_bytes: u64,
}

#[derive(Debug)]
struct BucketState {
    bits: [u32; RATE_BUCKET_COUNT],
    start_ms: Option<u64>,
    retained_bits: u32,
    current: u8,
    oldest: u8,
}

impl Default for BucketState {
    fn default() -> Self {
        Self {
            bits: [0; RATE_BUCKET_COUNT],
            start_ms: None,
            retained_bits: 0,
            current: 0,
            oldest: 0,
        }
    }
}

#[derive(Debug)]
pub(crate) struct RtpReceptionStats {
    ssrc: Option<u32>,
    max_sequence: u16,
    sequence_cycles: u32,
    /// Packets the loss accounting has settled as received and expected. A sequence settles when
    /// the accounting cursor passes it, which trails the newest sequence by the disorder window.
    accounted_received: u32,
    accounted_expected: u32,
    accounted_received_prior: u32,
    accounted_expected_prior: u32,
    /// Extended sequence of the next packet not yet settled.
    cursor: u64,
    /// Current disorder window in packets, adapted on out-of-order arrivals between the
    /// configured minimum and maximum.
    reorder_window: u32,
    transit: Option<u32>,
    /// The last RTP timestamp seen, so consecutive packets can be differenced.
    ///
    /// The difference is the peer's own statement of how much audio each packet carries, in the
    /// negotiated clock, and it is the only such statement that does not pass through a codec.
    /// [`Self::frame_span`] is what turns two colliding payload grammars into one decidable
    /// question; see `crate::voip::opus_packet`.
    last_rtp_timestamp: Option<u32>,
    /// Difference between the last two RTP timestamps of the CURRENT stream.
    frame_span: Option<u32>,
    jitter_q4: u64,
    last_sender_report: u32,
    last_sender_report_at_ms: Option<u64>,
    /// Payload bytes of the stream counted by [`Self::count_payload`]. Every authenticated wire
    /// arrival of the stream adds here, duplicates included. Packets rebuilt from FEC never reach
    /// this total; they are recovery, not reception.
    payload_bytes: u64,
    /// Bit `i` marks `max_sequence - i` as arrived, so settling can tell a present packet from a
    /// gap. A repeat settles nothing twice. Its bytes still count above.
    seen_sequences: [u64; SEEN_SEQUENCE_WORDS],
    config: ReceptionConfig,
    bitrate: BitrateState,
}

impl Default for RtpReceptionStats {
    fn default() -> Self {
        Self::new(ReceptionConfig::default())
    }
}

impl SampleState {
    fn update(&mut self, window_ms: u64, payload_bytes: u64, now_ms: u64) {
        if let Some(sampled_at) = self.time_ms
            && now_ms.saturating_sub(sampled_at) <= window_ms
        {
            return;
        }
        self.prev_time_ms = self.time_ms;
        self.prev_bytes = self.bytes;
        self.bytes = payload_bytes;
        self.time_ms = Some(now_ms);
    }

    fn rate_bps(&self, window_ms: u64, payload_bytes: u64, now_ms: u64) -> u32 {
        let Some(sampled_at) = self.time_ms else {
            return 0;
        };
        let (mut at, mut bytes) = (sampled_at, self.bytes);
        if now_ms.saturating_sub(sampled_at) < window_ms
            && let Some(prev_at) = self.prev_time_ms
        {
            at = prev_at;
            bytes = self.prev_bytes;
        }
        if payload_bytes <= bytes {
            return 0;
        }
        let elapsed = now_ms.saturating_sub(at);
        if elapsed <= window_ms / 2 {
            return 0;
        }
        ((u128::from(payload_bytes - bytes) * 8000) / u128::from(elapsed)).min(u128::from(u32::MAX))
            as u32
    }
}

impl BucketState {
    fn reset(&mut self, now_ms: u64, bucket_ms: u64) {
        self.bits = [0; RATE_BUCKET_COUNT];
        self.current = 0;
        self.oldest = 0;
        self.retained_bits = 0;
        self.start_ms = Some(now_ms.saturating_add(bucket_ms));
    }

    fn update(&mut self, window_ms: u64, bits: u32, now_ms: u64) {
        let bucket_ms = window_ms / RATE_BUCKET_COUNT as u64;
        if bucket_ms == 0 {
            self.reset(now_ms, 0);
            self.bits[0] = bits;
            self.retained_bits = bits;
            return;
        }
        let Some(mut start) = self.start_ms else {
            self.reset(now_ms, bucket_ms);
            self.bits[0] = bits;
            self.retained_bits = bits;
            return;
        };
        if start <= now_ms && now_ms - start >= bucket_ms * RATE_BUCKET_COUNT as u64 {
            self.reset(now_ms, bucket_ms);
            self.bits[0] = bits;
            self.retained_bits = bits;
            return;
        }
        while start < now_ms {
            self.current = (self.current + 1) % RATE_BUCKET_COUNT as u8;
            if self.current == self.oldest {
                let oldest = self.oldest as usize;
                self.retained_bits = self.retained_bits.saturating_sub(self.bits[oldest]);
                self.bits[oldest] = 0;
                self.oldest = (self.oldest + 1) % RATE_BUCKET_COUNT as u8;
            }
            start = start.saturating_add(bucket_ms);
        }
        self.start_ms = Some(start);
        let current = self.current as usize;
        self.bits[current] = self.bits[current].saturating_add(bits);
        self.retained_bits = self.retained_bits.saturating_add(bits);
    }

    fn rate_bps(&mut self, window_ms: u64, now_ms: u64) -> u32 {
        self.update(window_ms, 0, now_ms);
        let bucket_ms = window_ms / RATE_BUCKET_COUNT as u64;
        if bucket_ms == 0 {
            return 0;
        }
        let span =
            (self.current + RATE_BUCKET_COUNT as u8 - self.oldest) % RATE_BUCKET_COUNT as u8 + 1;
        if span < RATE_BUCKET_FULL_THRESHOLD {
            return 0;
        }
        let start = self.start_ms.unwrap_or(now_ms);
        let in_current = start.saturating_sub(now_ms);
        let effective = u64::from(span) * bucket_ms;
        let Some(duration) = effective.checked_sub(in_current) else {
            return 0;
        };
        if duration == 0 {
            return 0;
        }
        ((u128::from(self.retained_bits) * 1000) / u128::from(duration)).min(u128::from(u32::MAX))
            as u32
    }
}

impl RtpReceptionStats {
    pub(crate) fn new(config: ReceptionConfig) -> Self {
        Self {
            ssrc: None,
            max_sequence: 0,
            sequence_cycles: 0,
            accounted_received: 0,
            accounted_expected: 0,
            accounted_received_prior: 0,
            accounted_expected_prior: 0,
            cursor: 0,
            reorder_window: 0,
            transit: None,
            last_rtp_timestamp: None,
            frame_span: None,
            jitter_q4: 0,
            last_sender_report: 0,
            last_sender_report_at_ms: None,
            payload_bytes: 0,
            seen_sequences: [0; SEEN_SEQUENCE_WORDS],
            bitrate: if config.use_bucket_bitrate {
                BitrateState::Buckets(BucketState::default())
            } else {
                BitrateState::Samples(SampleState::default())
            },
            config,
        }
    }

    /// Counts the payload bytes of one authenticated wire arrival of the current stream and feeds
    /// the configured bitrate estimator at the arrival instant. Duplicates count here even though
    /// [`Self::observe`] rejects them for the settled interval, matching the Web counter, which
    /// adds bytes before its duplicate check.
    pub(crate) fn count_payload(&mut self, ssrc: u32, bytes: usize, arrival_ms: u64) {
        if self.ssrc != Some(ssrc) {
            return;
        }
        self.payload_bytes = self.payload_bytes.saturating_add(bytes as u64);
        let window_ms = self.config.bitrate_window_ms;
        match &mut self.bitrate {
            BitrateState::Samples(state) => state.update(window_ms, self.payload_bytes, arrival_ms),
            BitrateState::Buckets(state) => {
                state.update(window_ms, (bytes as u32).wrapping_mul(8), arrival_ms)
            }
        }
    }

    fn bitrate_bps(&mut self, now_ms: u64) -> u32 {
        let window_ms = self.config.bitrate_window_ms;
        match &mut self.bitrate {
            BitrateState::Samples(state) => state.rate_bps(window_ms, self.payload_bytes, now_ms),
            BitrateState::Buckets(state) => state.rate_bps(window_ms, now_ms),
        }
    }

    fn extended_max(&self) -> u64 {
        u64::from(self.sequence_cycles) | u64::from(self.max_sequence)
    }

    fn present_at(&self, extended: u64) -> bool {
        let behind = self.extended_max().saturating_sub(extended);
        behind < SEEN_SEQUENCE_BITS as u64 && self.is_seen(behind as usize)
    }

    fn settle(&mut self) {
        let max_ext = self.extended_max();
        let distance = max_ext.saturating_sub(self.cursor);
        if distance > u64::from(self.reorder_window) {
            let target = max_ext - u64::from(self.reorder_window);
            while self.cursor < target {
                self.accounted_expected = self.accounted_expected.wrapping_add(1);
                if self.present_at(self.cursor) {
                    self.accounted_received = self.accounted_received.wrapping_add(1);
                }
                self.cursor += 1;
            }
        } else if distance > u64::from(self.config.reorder_window_min) {
            let target = max_ext - u64::from(self.config.reorder_window_min);
            while self.cursor < target {
                if !self.present_at(self.cursor) {
                    break;
                }
                self.accounted_expected = self.accounted_expected.wrapping_add(1);
                self.accounted_received = self.accounted_received.wrapping_add(1);
                self.cursor += 1;
            }
        }
    }

    fn adapt_window(&mut self, disorder: u32) {
        // The window only grows. A smaller later disorder, a duplicate at zero disorder, and a
        // settled late original all reach this adaption, and none of them may shrink the lag
        // that an earlier, larger disorder proved the stream needs.
        self.reorder_window = disorder
            .max(self.reorder_window)
            .max(self.config.reorder_window_min)
            .min(self.config.reorder_window_max);
    }

    fn mark_seen(&mut self, offset: usize) {
        if offset < SEEN_SEQUENCE_BITS {
            self.seen_sequences[offset / 64] |= 1u64 << (offset % 64);
        }
    }

    fn is_seen(&self, offset: usize) -> bool {
        offset < SEEN_SEQUENCE_BITS
            && (self.seen_sequences[offset / 64] & (1u64 << (offset % 64))) != 0
    }

    fn advance_seen(&mut self, advance: usize) {
        if advance >= SEEN_SEQUENCE_BITS {
            self.seen_sequences = [0; SEEN_SEQUENCE_WORDS];
            return;
        }
        let words = advance / 64;
        let bits = advance % 64;
        if words > 0 {
            self.seen_sequences
                .copy_within(0..SEEN_SEQUENCE_WORDS - words, words);
            self.seen_sequences[..words].fill(0);
        }
        if bits > 0 {
            let mut carry = 0u64;
            for word in &mut self.seen_sequences {
                let next_carry = *word >> (64 - bits);
                *word = (*word << bits) | carry;
                carry = next_carry;
            }
        }
    }

    /// Records one packet of the stream. Returns `false` for a sequence the accounting has
    /// already settled, whether as received or as lost, so a repeat or a late original after its
    /// sequence settled changes no settled total. Its bytes still count through
    /// [`Self::count_payload`], which the caller invokes for every wire arrival.
    pub(crate) fn observe(
        &mut self,
        ssrc: u32,
        sequence: u16,
        rtp_timestamp: u32,
        arrival_ms: u64,
        clock_rate: u32,
    ) -> bool {
        // Whether this packet is the newest of the stream, which decides below whether it may move
        // the timestamp baseline. A fresh stream's first packet is newest by definition.
        let is_newest;
        let mut already_settled = false;
        if self.ssrc != Some(ssrc) {
            // A new stream restarts every counter and estimator, but the configuration is not
            // stream state, so it survives the renumbering.
            let config = self.config;
            *self = Self::new(config);
            self.ssrc = Some(ssrc);
            self.max_sequence = sequence;
            self.cursor = u64::from(sequence);
            self.mark_seen(0);
            is_newest = true;
        } else {
            let ahead = sequence.wrapping_sub(self.max_sequence);
            if ahead == 0 {
                self.adapt_window(0);
                self.settle();
                self.frame_span = None;
                return false;
            }
            if ahead < 0x8000 {
                if u32::from(ahead) > 99 {
                    // A jump past the reorder ring starts the accounting over at the new
                    // sequence without settling the skipped range as lost.
                    if sequence < self.max_sequence {
                        self.sequence_cycles = self.sequence_cycles.wrapping_add(1 << 16);
                    }
                    self.max_sequence = sequence;
                    self.seen_sequences = [0; SEEN_SEQUENCE_WORDS];
                    self.mark_seen(0);
                    self.cursor = self.extended_max();
                } else {
                    self.advance_seen(usize::from(ahead));
                    if sequence < self.max_sequence {
                        self.sequence_cycles = self.sequence_cycles.wrapping_add(1 << 16);
                    }
                    self.max_sequence = sequence;
                    self.mark_seen(0);
                    self.settle();
                }
                is_newest = true;
            } else {
                let behind = usize::from(self.max_sequence.wrapping_sub(sequence));
                let extended = self.extended_max().checked_sub(u64::from(behind as u32));
                if extended.is_none_or(|extended| extended < self.cursor) {
                    already_settled = true;
                } else if behind < SEEN_SEQUENCE_BITS && self.is_seen(behind) {
                    self.adapt_window(behind as u32);
                    self.settle();
                    self.frame_span = None;
                    return false;
                }
                if behind < SEEN_SEQUENCE_BITS {
                    self.mark_seen(behind);
                }
                self.adapt_window(behind as u32);
                self.settle();
                is_newest = false;
            }
        }

        let arrival_rtp = ((arrival_ms as u128 * clock_rate as u128) / 1000) as u32;
        let transit = arrival_rtp.wrapping_sub(rtp_timestamp);
        if let Some(previous) = self.transit {
            let delta = transit.wrapping_sub(previous) as i32;
            let distance = (delta as i64).unsigned_abs();
            let decay = (self.jitter_q4 + 8) >> 4;
            self.jitter_q4 = self
                .jitter_q4
                .saturating_add(distance)
                .saturating_sub(decay);
        }
        self.transit = Some(transit);

        // The baseline tracks the NEWEST packet, not the last one to arrive. Advancing it on a
        // reordered packet would poison the following measurement as well as its own: given
        // 1/1000, 3/2920, 2/1960, 4/3880, leaving the baseline at 1960 makes packet 4 read a step of
        // 1920 rather than the 960 the peer is actually pacing at, and the codec probe would go on
        // refusing a stream that agrees with itself.
        //
        // Only forward steps within a second of audio count: a retransmission or a wrap would
        // otherwise produce an absurd difference, and one bad sample must not move a codec decision.
        //
        // A step that does not qualify CLEARS the span rather than leaving the last good one in
        // place. The codec probe reads this as the current packet's own statement about its pacing,
        // so a stale value would let packets that say nothing about their cadence -- a repeated or
        // backward timestamp on a newer sequence number -- borrow the agreement of packets that
        // did, and three of those are enough to switch the call's codec for good.
        if is_newest {
            if let Some(previous) = self.last_rtp_timestamp {
                let delta = rtp_timestamp.wrapping_sub(previous);
                self.frame_span = (delta > 0 && delta <= clock_rate).then_some(delta);
            }
            self.last_rtp_timestamp = Some(rtp_timestamp);
        } else {
            // The same rule as above, for the same reason: this packet arrived out of order, so the
            // difference between it and the newest one is not a statement about the peer's pacing.
            // Left set, the previous packet's span would be lent to it, and a reordered packet that
            // happens to parse as Opus could supply the third agreement the probe requires -- a
            // permanent codec switch on two packets that stated the cadence and one that did not.
            // The baseline is deliberately NOT touched: it still tracks the newest packet.
            self.frame_span = None;
        }
        !already_settled
    }

    /// The SSRC of the stream currently being tracked, if any.
    pub(crate) fn ssrc(&self) -> Option<u32> {
        self.ssrc
    }

    /// Whether recovered audio is too old for the sequential decode path. Compare only within
    /// the same stream and use RTP's wrapping timestamp order.
    pub(crate) fn is_at_or_before_latest_timestamp(&self, ssrc: u32, timestamp: u32) -> bool {
        self.ssrc == Some(ssrc)
            && self
                .last_rtp_timestamp
                .is_some_and(|latest| timestamp.wrapping_sub(latest) as i32 <= 0)
    }

    /// Samples between the last two packets of this stream, per the peer's own RTP timestamps.
    ///
    /// `None` until two consecutive in-order packets have been seen, cleared again by a newest
    /// packet whose step is unusable (zero, backward, or over a second), and reset with the stream
    /// when the SSRC changes, because a renumbered stream is a new statement and not a
    /// continuation.
    pub(crate) fn frame_span(&self) -> Option<u32> {
        self.frame_span
    }

    pub(crate) fn observe_sender_report(
        &mut self,
        sender_ssrc: u32,
        ntp_seconds: u32,
        ntp_fraction: u32,
        arrival_ms: u64,
    ) {
        if self.ssrc != Some(sender_ssrc) {
            return;
        }
        self.last_sender_report = (ntp_seconds << 16) | (ntp_fraction >> 16);
        self.last_sender_report_at_ms = Some(arrival_ms);
    }

    pub(crate) fn report(&mut self, now_ms: u64) -> Option<RtcpReceptionReport> {
        let ssrc = self.ssrc?;
        let expected_interval = self
            .accounted_expected
            .wrapping_sub(self.accounted_expected_prior);
        let received_interval = self
            .accounted_received
            .wrapping_sub(self.accounted_received_prior);
        let lost_interval = expected_interval as i64 - received_interval as i64;
        let fraction_lost = if self.config.loss_via_transport_feedback
            || expected_interval == 0
            || lost_interval <= 0
        {
            0
        } else {
            ((lost_interval * 256) / expected_interval as i64).min(255) as u8
        };
        self.accounted_expected_prior = self.accounted_expected;
        self.accounted_received_prior = self.accounted_received;
        let receive_rate_bps = self.bitrate_bps(now_ms);

        let cumulative_lost = (i64::from(self.accounted_expected)
            - i64::from(self.accounted_received))
        .clamp(0, 0x7f_ffff) as i32;
        let delay_since_last_sender_report = self
            .last_sender_report_at_ms
            .map(|at| {
                let elapsed = now_ms.saturating_sub(at);
                ((elapsed as u128 * 65_536) / 1000).min(u32::MAX as u128) as u32
            })
            .unwrap_or(0);

        Some(RtcpReceptionReport {
            ssrc,
            fraction_lost,
            cumulative_lost,
            extended_highest_sequence: self.sequence_cycles | self.max_sequence as u32,
            jitter: (self.jitter_q4 >> 4).min(u32::MAX as u64) as u32,
            last_sender_report: self.last_sender_report,
            delay_since_last_sender_report,
            bytes_received: self.payload_bytes as u32,
            receive_rate_bps,
            session_bwe: 0,
        })
    }
}

/// Reads the first SR timing from a compound packet.
///
/// The engine runs `summarize_rtcp` first and that summary stays the authority for RR and
/// feedback bodies. This helper also validates framing, SR layout and SDES bodies while walking.
pub(crate) fn parse_sender_report_timing(data: &[u8]) -> Option<(u32, u32, u32)> {
    let mut offset = 0usize;
    let mut timing = None;
    while offset < data.len() {
        let (packet, next_offset) = next_rtcp_member(data, offset)?;
        if packet[1] == RTCP_PT_SR {
            // Ask the same layout question `parse_report_blocks` asks in
            // `summarize_rtcp`, without building blocks timing does not need.
            report_block_layout(usize::from(packet[0] & 0x1f), packet.len().checked_sub(28)?)?;
            if timing.is_none() {
                timing = Some((
                    u32::from_be_bytes(packet[4..8].try_into().ok()?),
                    u32::from_be_bytes(packet[8..12].try_into().ok()?),
                    u32::from_be_bytes(packet[12..16].try_into().ok()?),
                ));
            }
        } else if packet[1] == RTCP_PT_SDES {
            check_sdes_cname_lengths(packet, usize::from(packet[0] & 0x1f), None)?;
        }
        offset = next_offset;
    }
    timing
}

/// Native WhatsApp streams use eleven random lowercase hex nibbles around a fixed `@pj...org`
/// suffix. Production entropy comes from the engine's injected random source.
pub fn build_whatsapp_rtcp_cname(entropy: &[u8; 12]) -> [u8; WHATSAPP_RTCP_CNAME_LEN] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut random_hex = [0u8; 11];
    for (nibble, out) in random_hex.iter_mut().enumerate() {
        let byte = entropy[6 + nibble / 2];
        let value = if nibble & 1 == 0 {
            byte >> 4
        } else {
            byte & 0x0f
        };
        *out = HEX[value as usize];
    }
    let mut cname = [0u8; WHATSAPP_RTCP_CNAME_LEN];
    cname[..5].copy_from_slice(&random_hex[..5]);
    cname[5..8].copy_from_slice(b"@pj");
    cname[8..14].copy_from_slice(&random_hex[5..]);
    cname[14..].copy_from_slice(b".org");
    cname
}

/// 12-byte compact RTCP (PT 208, RC=1); 26 bytes on the wire with the SRTCP trailer.
pub fn build_compact_rtcp_208(local_ssrc: u32, remote_ssrc: u32) -> [u8; 12] {
    let mut buf = [0u8; 12];
    buf[0] = 0x81; // V=2, P=0, RC=1
    buf[1] = RTCP_PT_WA_COMPACT;
    buf[2] = 0;
    buf[3] = 2; // (2+1)*4 = 12 bytes
    buf[4..8].copy_from_slice(&local_ssrc.to_be_bytes());
    buf[8..12].copy_from_slice(&remote_ssrc.to_be_bytes());
    buf
}

/// 8-byte compact RTCP (PT 209, RC=1): pre-speech ladder.
pub fn build_compact_rtcp_209(local_ssrc: u32) -> [u8; 8] {
    let mut buf = [0u8; 8];
    buf[0] = 0x81;
    buf[1] = RTCP_PT_WA_COMPACT2;
    buf[2] = 0;
    buf[3] = 1; // (1+1)*4 = 8 bytes
    buf[4..8].copy_from_slice(&local_ssrc.to_be_bytes());
    buf
}

/// 12-byte Picture Loss Indication (PT 206, FMT=1), RFC 4585 s6.3.1.
///
/// WhatsApp ships two PLI builders and picks between them on a per-stream
/// feature bit: this one, and a 16-byte form carrying a monotonic sequence
/// number so the receiver can coalesce repeats. **We deliberately send the
/// short one, and the reason is in the peer's deduplicator rather than in the
/// RFC.**
///
/// That deduplicator accepts a sequence only when `stored < seq`, or when
/// `seq < 400` and `stored` is near the wrap; a rejected one does not advance
/// `stored`. Its initial value is the same sentinel it substitutes for a PLI
/// that carries no sequence at all. So a sender whose counter has passed 400
/// and then meets a receiver whose state is fresh -- a peer that rebuilt its
/// video stream, or an answering device after a rekey -- has every request
/// dropped, silently, for the rest of the call, with no path back. The
/// sentinel is special-cased to "not a duplicate" instead, so a PLI with no
/// sequence is honoured unconditionally and forever.
///
/// What the short form costs is the peer's own coalescing, which our throttle
/// already provides on this side, and a log line about the mismatch. What it
/// buys is that the request cannot stop working.
pub(crate) fn build_picture_loss_indication(sender_ssrc: u32, media_ssrc: u32) -> [u8; 12] {
    let mut buf = [0u8; 12];
    buf[0] = 0x81; // V=2, P=0, FMT=1 (PLI)
    buf[1] = RTCP_PT_PSFB;
    buf[2] = 0;
    buf[3] = 2; // (2+1)*4 = 12 bytes
    buf[4..8].copy_from_slice(&sender_ssrc.to_be_bytes());
    buf[8..12].copy_from_slice(&media_ssrc.to_be_bytes());
    buf
}

/// A PLI on the native video profile, which sets bit 4 beside the FMT.
///
/// Not an extension invented here to match a capture: the peer's transport
/// recognises a video PLI by `packet_type == 206 && byte0 & 0x1F == 0x11`, so
/// the bit is required rather than tolerated, and the same bit is already on
/// this pipeline's SDES and sender report. It costs nothing to read, because
/// the FMT is masked with `& 0x0F` on both sides -- `summarize_rtcp` included.
///
/// A receiver following RFC 4585 to the letter reads FMT 17 and must discard
/// the packet. That is the correct trade only because this transport carries
/// WhatsApp peers and nothing else.
pub(crate) fn build_whatsapp_picture_loss_indication(
    sender_ssrc: u32,
    media_ssrc: u32,
    profile_extension: bool,
) -> [u8; 12] {
    let mut packet = build_picture_loss_indication(sender_ssrc, media_ssrc);
    if profile_extension {
        packet[0] |= 0x10;
    }
    packet
}

/// 28-byte Sender Report (PT 200, RC=0). `now_ms` is the wall clock in milliseconds.
pub fn build_sender_report(local_ssrc: u32, stats: &RtcpSenderStats, now_ms: u64) -> [u8; 28] {
    let mut buf = [0u8; 28];
    buf[0] = 0x80; // V=2, RC=0
    buf[1] = RTCP_PT_SR;
    buf[2] = 0;
    buf[3] = 6; // (6+1)*4 = 28 bytes
    buf[4..8].copy_from_slice(&local_ssrc.to_be_bytes());
    // NTP timestamp: seconds (upper 32) since 1900, fraction (lower 32). Both fields
    // truncate to u32 (wrapping), matching the reference encoder.
    let ntp_sec = (now_ms / 1000).wrapping_add(NTP_UNIX_OFFSET_SECS) as u32;
    let ntp_frac = ((now_ms % 1000) as f64 / 1000.0 * 4_294_967_296.0) as u32;
    buf[8..12].copy_from_slice(&ntp_sec.to_be_bytes());
    buf[12..16].copy_from_slice(&ntp_frac.to_be_bytes());
    buf[16..20].copy_from_slice(&stats.rtp_timestamp.to_be_bytes());
    buf[20..24].copy_from_slice(&stats.packets_sent.to_be_bytes());
    buf[24..28].copy_from_slice(&stats.octets_sent.to_be_bytes());
    buf
}

fn encode_reception_report(report: &RtcpReceptionReport, out: &mut Vec<u8>) {
    out.extend_from_slice(&report.ssrc.to_be_bytes());
    out.push(report.fraction_lost);
    let lost = report.cumulative_lost as u32;
    out.extend_from_slice(&lost.to_be_bytes()[1..]);
    out.extend_from_slice(&report.extended_highest_sequence.to_be_bytes());
    out.extend_from_slice(&report.jitter.to_be_bytes());
    out.extend_from_slice(&report.last_sender_report.to_be_bytes());
    out.extend_from_slice(&report.delay_since_last_sender_report.to_be_bytes());
}

const WHATSAPP_RECEPTION_REPORT_EXTENSION_LEN: usize = 24;

fn encode_whatsapp_reception_report(report: &RtcpReceptionReport, out: &mut Vec<u8>) {
    encode_reception_report(report, out);
    // Optional transport/BWE statistics in the native 1:1 report; zero is the native unavailable
    // value, and the RFC fields above remain authoritative. A native client's own reports fill the
    // first word with the payload bytes it has received on the stream and the sixth with its
    // receive rate in bit/s (each tracks the sender's own count and rate). Those two are filled
    // here; the words whose meaning is not known stay zero. Left all zero, a native sender had no
    // statement of what reached us, and lowered its video to 600 kbit/s a couple of minutes into a
    // call.
    let mut extension = [0u8; WHATSAPP_RECEPTION_REPORT_EXTENSION_LEN];
    extension[0..4].copy_from_slice(&report.bytes_received.to_be_bytes());
    extension[20..24].copy_from_slice(&report.receive_rate_bps.to_be_bytes());
    out.extend_from_slice(&extension);
}

fn build_sender_report_with_reports(
    local_ssrc: u32,
    stats: &RtcpSenderStats,
    now_ms: u64,
    reports: &[RtcpReceptionReport],
) -> Vec<u8> {
    let reports = &reports[..reports.len().min(31)];
    let mut packet = build_sender_report(local_ssrc, stats, now_ms).to_vec();
    packet[0] |= reports.len() as u8;
    for report in reports {
        encode_reception_report(report, &mut packet);
    }
    let words = packet.len() / 4 - 1;
    packet[2..4].copy_from_slice(&(words as u16).to_be_bytes());
    packet
}

/// Native WhatsApp's 32-byte SDES packet: one chunk, its 18-byte CNAME, END, and padding.
pub fn build_source_description(
    local_ssrc: u32,
    cname: &[u8; WHATSAPP_RTCP_CNAME_LEN],
) -> [u8; 32] {
    let mut packet = [0u8; 32];
    packet[0] = 0x81;
    packet[1] = RTCP_PT_SDES;
    packet[2..4].copy_from_slice(&7u16.to_be_bytes());
    packet[4..8].copy_from_slice(&local_ssrc.to_be_bytes());
    packet[8] = 1;
    packet[9] = WHATSAPP_RTCP_CNAME_LEN as u8;
    packet[10..28].copy_from_slice(cname);
    packet
}

pub(crate) fn build_whatsapp_source_description(
    local_ssrc: u32,
    cname: &[u8; WHATSAPP_RTCP_CNAME_LEN],
    profile_extension: bool,
) -> [u8; 32] {
    let mut packet = build_source_description(local_ssrc, cname);
    if profile_extension {
        packet[0] |= 0x10;
    }
    packet
}

/// Native RTCP sessions without a CNAME still send an empty 12-byte SDES chunk.
pub fn build_empty_source_description(local_ssrc: u32) -> [u8; 12] {
    let mut packet = [0u8; 12];
    packet[0] = 0x81;
    packet[1] = RTCP_PT_SDES;
    packet[2..4].copy_from_slice(&2u16.to_be_bytes());
    packet[4..8].copy_from_slice(&local_ssrc.to_be_bytes());
    packet
}

/// WhatsApp's periodic sender report is a compound `SR + SDES` datagram.
pub fn build_sender_report_with_sdes(
    local_ssrc: u32,
    stats: &RtcpSenderStats,
    now_ms: u64,
    cname: &[u8; WHATSAPP_RTCP_CNAME_LEN],
) -> Vec<u8> {
    build_sender_report_with_sdes_and_reports(local_ssrc, stats, now_ms, cname, &[])
}

pub(crate) fn build_sender_report_with_sdes_and_reports(
    local_ssrc: u32,
    stats: &RtcpSenderStats,
    now_ms: u64,
    cname: &[u8; WHATSAPP_RTCP_CNAME_LEN],
    reports: &[RtcpReceptionReport],
) -> Vec<u8> {
    let sdes = build_source_description(local_ssrc, cname);
    let sender_report = build_sender_report_with_reports(local_ssrc, stats, now_ms, reports);
    let mut compound = Vec::with_capacity(sender_report.len() + sdes.len());
    compound.extend_from_slice(&sender_report);
    compound.extend_from_slice(&sdes);
    compound
}

/// The native 1:1 path associates one receive stream with each RTCP sender. Its report block is
/// the RFC 3550 block followed by 24 bytes of WhatsApp transport/BWE statistics.
pub(crate) fn build_whatsapp_sender_report_with_sdes(
    local_ssrc: u32,
    stats: &RtcpSenderStats,
    now_ms: u64,
    cname: &[u8; WHATSAPP_RTCP_CNAME_LEN],
    report: Option<&RtcpReceptionReport>,
    profile_extension: bool,
) -> Vec<u8> {
    let mut sender_report = build_sender_report(local_ssrc, stats, now_ms).to_vec();
    if profile_extension {
        sender_report[0] |= 0x10;
    }
    if let Some(report) = report {
        sender_report[0] |= 1;
        encode_whatsapp_reception_report(report, &mut sender_report);
        let words = sender_report.len() / 4 - 1;
        sender_report[2..4].copy_from_slice(&(words as u16).to_be_bytes());
    }
    let sdes = build_whatsapp_source_description(local_ssrc, cname, profile_extension);
    sender_report.extend_from_slice(&sdes);
    sender_report
}

/// The Receiver Report form of the native 1:1 report, for an interval in which this sender
/// transmitted no RTP. It carries no sender info, and its report block keeps the same 24-byte
/// extension at the same offsets as the Sender Report form: bytes received at block offset 24
/// and receive rate at block offset 44.
pub(crate) fn build_whatsapp_receiver_report_with_sdes(
    local_ssrc: u32,
    cname: &[u8; WHATSAPP_RTCP_CNAME_LEN],
    report: Option<&RtcpReceptionReport>,
    profile_extension: bool,
) -> Vec<u8> {
    let mut receiver_report = vec![0x80, RTCP_PT_RR, 0, 1];
    if profile_extension {
        receiver_report[0] |= 0x10;
    }
    receiver_report.extend_from_slice(&local_ssrc.to_be_bytes());
    if let Some(report) = report {
        receiver_report[0] |= 1;
        encode_whatsapp_reception_report(report, &mut receiver_report);
        let words = receiver_report.len() / 4 - 1;
        receiver_report[2..4].copy_from_slice(&(words as u16).to_be_bytes());
    }
    let sdes = build_whatsapp_source_description(local_ssrc, cname, profile_extension);
    receiver_report.extend_from_slice(&sdes);
    receiver_report
}

/// Most multi-session report blocks one packet can carry. The header packs the count's low
/// nibble beside a separate profile bit, and the reference builder stops at thirty-one blocks.
pub(crate) const WHATSAPP_MULTI_REPORTS_PER_PACKET: usize = 31;

fn encode_multi_reception_report(report: &RtcpReceptionReport, out: &mut Vec<u8>) {
    encode_reception_report(report, out);
    out.extend_from_slice(&report.bytes_received.to_be_bytes());
    out.extend_from_slice(&report.session_bwe.to_be_bytes());
}

fn whatsapp_multi_header_byte(count: usize, profile_extension: bool) -> u8 {
    0x80 | u8::from(profile_extension) << 4 | (count & 0x0f) as u8
}

fn finish_multi_packet(
    mut packet: Vec<u8>,
    local_ssrc: u32,
    cname: &[u8; WHATSAPP_RTCP_CNAME_LEN],
    reports: &[RtcpReceptionReport],
    profile_extension: bool,
) -> Vec<u8> {
    assert!(
        reports.len() <= WHATSAPP_MULTI_REPORTS_PER_PACKET,
        "partition {} reports into packets of at most {} before building this packet",
        reports.len(),
        WHATSAPP_MULTI_REPORTS_PER_PACKET
    );
    for report in reports {
        encode_multi_reception_report(report, &mut packet);
    }
    let words = packet.len() / 4 - 1;
    packet[2..4].copy_from_slice(&(words as u16).to_be_bytes());
    let sdes = build_whatsapp_source_description(local_ssrc, cname, profile_extension);
    packet.extend_from_slice(&sdes);
    packet
}

/// The multi-session Sender Report form, with one thirty-two-byte block per reception session.
pub(crate) fn build_whatsapp_multi_sender_report_with_sdes(
    local_ssrc: u32,
    stats: &RtcpSenderStats,
    now_ms: u64,
    cname: &[u8; WHATSAPP_RTCP_CNAME_LEN],
    reports: &[RtcpReceptionReport],
    profile_extension: bool,
) -> Vec<u8> {
    let mut packet = build_sender_report(local_ssrc, stats, now_ms).to_vec();
    packet[0] = whatsapp_multi_header_byte(reports.len(), profile_extension);
    finish_multi_packet(packet, local_ssrc, cname, reports, profile_extension)
}

/// The multi-session Receiver Report form, for an interval in which this sender transmitted no
/// RTP. Its blocks have the same layout as the Sender Report form.
pub(crate) fn build_whatsapp_multi_receiver_report_with_sdes(
    local_ssrc: u32,
    cname: &[u8; WHATSAPP_RTCP_CNAME_LEN],
    reports: &[RtcpReceptionReport],
    profile_extension: bool,
) -> Vec<u8> {
    let mut packet = vec![
        whatsapp_multi_header_byte(reports.len(), profile_extension),
        RTCP_PT_RR,
        0,
        1,
    ];
    packet.extend_from_slice(&local_ssrc.to_be_bytes());
    finish_multi_packet(packet, local_ssrc, cname, reports, profile_extension)
}

#[cfg(test)]
mod frame_span_tests {
    use super::*;

    const CLOCK: u32 = 16_000;
    const SSRC: u32 = 0x5741_0001;

    fn observe(stats: &mut RtpReceptionStats, seq: u16, timestamp: u32, ssrc: u32) {
        stats.observe(ssrc, seq, timestamp, u64::from(seq) * 60, CLOCK);
    }

    #[test]
    fn recovered_audio_cannot_go_back_before_the_latest_timestamp() {
        let mut stats = RtpReceptionStats::default();
        assert!(!stats.is_at_or_before_latest_timestamp(SSRC, 0));
        observe(&mut stats, 65535, u32::MAX - 959, SSRC);
        assert!(!stats.is_at_or_before_latest_timestamp(SSRC, 0));
        observe(&mut stats, 0, 0, SSRC);
        assert!(stats.is_at_or_before_latest_timestamp(SSRC, u32::MAX - 1919));
        assert!(stats.is_at_or_before_latest_timestamp(SSRC, 0));
        assert!(!stats.is_at_or_before_latest_timestamp(SSRC, 960));
        assert!(!stats.is_at_or_before_latest_timestamp(SSRC + 1, u32::MAX - 1919));
        // A reordered original must not move the timestamp watermark backwards.
        observe(&mut stats, 65534, u32::MAX - 1919, SSRC);
        assert!(stats.is_at_or_before_latest_timestamp(SSRC, u32::MAX - 959));
        observe(&mut stats, 1, 100, SSRC + 1);
        assert!(stats.is_at_or_before_latest_timestamp(SSRC + 1, 99));
    }

    // The number the whole codec decision rests on. `codec_probe` compares the duration a packet's
    // Opus header declares against this, and the arithmetic that makes a false promotion impossible
    // assumes it is the negotiated 960. Nothing exercised the producer.
    #[test]
    fn two_consecutive_packets_yield_the_step_between_them() {
        let mut stats = RtpReceptionStats::default();
        observe(&mut stats, 1, 1_000, SSRC);
        assert_eq!(
            stats.frame_span(),
            None,
            "one packet is not a difference yet"
        );
        observe(&mut stats, 2, 1_960, SSRC);
        assert_eq!(stats.frame_span(), Some(960));
        observe(&mut stats, 3, 2_920, SSRC);
        assert_eq!(stats.frame_span(), Some(960));
    }

    // A newest packet whose timestamp goes backwards states nothing about its own cadence, so the
    // span reports nothing rather than the previous packet's. The consumer is the codec probe,
    // which reads the span as THIS packet's statement and abstains without penalty when there is
    // none: holding the old value instead would let packets that say nothing about their pacing
    // borrow the agreement of packets that did, and three borrowed agreements switch the call's
    // codec permanently.
    #[test]
    fn a_backwards_timestamp_leaves_no_cadence_to_borrow() {
        let mut stats = RtpReceptionStats::default();
        observe(&mut stats, 1, 1_000, SSRC);
        observe(&mut stats, 2, 1_960, SSRC);
        assert_eq!(stats.frame_span(), Some(960));
        observe(&mut stats, 3, 1_000, SSRC);
        assert_eq!(
            stats.frame_span(),
            None,
            "a backwards timestamp is not a cadence, and not the last one either"
        );
        // And the stream recovering re-states it.
        observe(&mut stats, 4, 1_960, SSRC);
        assert_eq!(stats.frame_span(), Some(960));
    }

    // The reordered packet must not poison the NEXT one either. Leaving the baseline on an old
    // packet makes the packet after it measure a step that spans the gap, so the span reads 1920 on
    // a stream pacing at 960 and the codec probe refuses a stream that agrees with itself.
    #[test]
    fn the_packet_after_a_reordered_one_still_measures_the_real_cadence() {
        let mut stats = RtpReceptionStats::default();
        observe(&mut stats, 1, 1_000, SSRC);
        observe(&mut stats, 3, 2_920, SSRC);
        observe(&mut stats, 2, 1_960, SSRC); // late
        observe(&mut stats, 4, 3_880, SSRC);
        assert_eq!(
            stats.frame_span(),
            Some(960),
            "the baseline must follow the newest packet, not the last to arrive"
        );
    }

    // A difference larger than a second of audio is not a frame duration, whatever caused it -- and
    // like a backwards step, it leaves no cadence rather than the previous packet's.
    #[test]
    fn an_absurd_forward_jump_states_no_cadence() {
        let mut stats = RtpReceptionStats::default();
        observe(&mut stats, 1, 1_000, SSRC);
        observe(&mut stats, 2, 1_960, SSRC);
        observe(&mut stats, 3, 1_960 + CLOCK + 1, SSRC);
        assert_eq!(stats.frame_span(), None);
    }

    // A renumbered stream restarts the timestamp sequence, so differences across the change are not
    // comparable and the span must not carry over.
    #[test]
    fn a_new_ssrc_resets_the_span() {
        let mut stats = RtpReceptionStats::default();
        observe(&mut stats, 1, 1_000, SSRC);
        observe(&mut stats, 2, 1_960, SSRC);
        assert_eq!(stats.frame_span(), Some(960));
        observe(&mut stats, 3, 5_000, 0xDEAD_BEEF);
        assert_eq!(
            stats.frame_span(),
            None,
            "a new stream has no difference yet"
        );
    }

    // The 16-bit RTP timestamp space wraps; the difference across a wrap is still the step.
    #[test]
    fn the_span_survives_a_timestamp_wrap() {
        let mut stats = RtpReceptionStats::default();
        observe(&mut stats, 1, u32::MAX - 400, SSRC);
        observe(&mut stats, 2, 559, SSRC);
        assert_eq!(stats.frame_span(), Some(960));
    }

    // A peer repeating a timestamp is not advancing, and a zero step would make the probe compare
    // against nothing.
    #[test]
    fn a_repeated_timestamp_does_not_produce_a_zero_span() {
        let mut stats = RtpReceptionStats::default();
        observe(&mut stats, 1, 1_000, SSRC);
        observe(&mut stats, 2, 1_000, SSRC);
        assert_eq!(stats.frame_span(), None);
    }

    #[test]
    fn duplicate_of_max_sequence_clears_frame_span() {
        let mut stats = RtpReceptionStats::default();
        observe(&mut stats, 1, 1_000, SSRC);
        observe(&mut stats, 2, 1_960, SSRC);
        assert_eq!(stats.frame_span(), Some(960));

        assert!(!stats.observe(SSRC, 2, 1_960, 180, CLOCK));
        assert_eq!(
            stats.frame_span(),
            None,
            "a duplicate of the newest packet must not borrow the previous packet's span"
        );

        // The timestamp baseline stays on packet 2 so the next in-order packet still measures 960.
        observe(&mut stats, 3, 2_920, SSRC);
        assert_eq!(stats.frame_span(), Some(960));
    }

    #[test]
    fn duplicate_of_earlier_seen_sequence_clears_frame_span() {
        let mut stats = RtpReceptionStats::default();
        // A reordered arrival grows the reorder window to 2, and missing packet 5 keeps the
        // settle cursor at 5 while packets 6 and 7 are tracked as seen inside the window.
        observe(&mut stats, 1, 1_000, SSRC);
        observe(&mut stats, 4, 3_880, SSRC);
        observe(&mut stats, 2, 1_960, SSRC);
        observe(&mut stats, 6, 5_800, SSRC);
        observe(&mut stats, 7, 6_760, SSRC);
        assert_eq!(stats.frame_span(), Some(960));

        assert!(!stats.observe(SSRC, 6, 5_800, 180, CLOCK));
        assert_eq!(
            stats.frame_span(),
            None,
            "a duplicate of an earlier seen packet must not borrow the previous packet's span"
        );

        // The timestamp baseline stays on packet 7 so the next in-order packet still measures 960.
        observe(&mut stats, 8, 7_720, SSRC);
        assert_eq!(stats.frame_span(), Some(960));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voip::testkat::kats;

    #[test]
    fn feedback_padding_is_not_control_information() {
        let mut nack = vec![0xa1, RTCP_PT_RTPFB, 0, 4];
        nack.extend_from_slice(&1u32.to_be_bytes());
        nack.extend_from_slice(&2u32.to_be_bytes());
        nack.extend_from_slice(&[0, 10, 0, 0]);
        nack.extend_from_slice(&[0, 0, 0, 4]);
        let summary = summarize_rtcp(&nack).unwrap();
        assert_eq!(summary.feedback[0].fci, [0, 10, 0, 0]);
        let mut unpadded = nack[..16].to_vec();
        unpadded[0] &= !0x20;
        unpadded[3] = 3;
        assert_eq!(
            summarize_rtcp(&unpadded).unwrap().feedback,
            summary.feedback
        );
        for count in [0, 1, 16, 255] {
            *nack.last_mut().unwrap() = count;
            assert!(
                summarize_rtcp(&nack).is_none(),
                "invalid padding count {count}"
            );
        }
        *nack.last_mut().unwrap() = 4;
        nack.extend_from_slice(&unpadded);
        assert!(
            summarize_rtcp(&nack).is_none(),
            "only the final compound member may be padded"
        );
    }

    #[test]
    fn compact_reports_match_kat() {
        let k = kats();
        let ssrc = k["inputs"]["ssrc"].as_u64().unwrap() as u32;
        let remote = k["rtcp"]["remoteSsrc"].as_u64().unwrap() as u32;
        assert_eq!(
            hex::encode(build_compact_rtcp_208(ssrc, remote)),
            k["rtcp"]["compact208"].as_str().unwrap()
        );
        assert_eq!(
            hex::encode(build_compact_rtcp_209(ssrc)),
            k["rtcp"]["compact209"].as_str().unwrap()
        );
    }

    #[test]
    fn sender_report_matches_kat() {
        let k = kats();
        let ssrc = k["inputs"]["ssrc"].as_u64().unwrap() as u32;
        let now_ms = k["rtcp"]["nowMs"].as_u64().unwrap();
        let stats = RtcpSenderStats {
            packets_sent: k["rtcp"]["stats"]["packetsSent"].as_u64().unwrap() as u32,
            octets_sent: k["rtcp"]["stats"]["octetsSent"].as_u64().unwrap() as u32,
            rtp_timestamp: k["rtcp"]["stats"]["rtpTimestamp"].as_u64().unwrap() as u32,
        };
        assert_eq!(
            hex::encode(build_sender_report(ssrc, &stats, now_ms)),
            k["rtcp"]["senderReport"].as_str().unwrap()
        );
    }

    #[test]
    fn native_cname_and_sdes_match_wire_layout() {
        let entropy = [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb,
        ];
        let cname = build_whatsapp_rtcp_cname(&entropy);
        assert_eq!(&cname, b"66778@pj899aab.org");

        let sdes = build_source_description(0x1234_5678, &cname);
        assert_eq!(
            hex::encode(sdes),
            "81ca0007123456780112363637373840706a3839396161622e6f726700000000"
        );
        let summary = summarize_rtcp(&sdes).unwrap();
        assert_eq!(summary.packet_types, [RTCP_PT_SDES]);
        assert_eq!(summary.sdes_cname_lengths, [WHATSAPP_RTCP_CNAME_LEN]);
    }

    #[test]
    fn empty_sdes_is_one_padded_chunk() {
        let sdes = build_empty_source_description(0x1234_5678);
        assert_eq!(hex::encode(sdes), "81ca00021234567800000000");
        let summary = summarize_rtcp(&sdes).unwrap();
        assert!(summary.sdes_cname_lengths.is_empty());
    }

    #[test]
    fn sender_report_compound_includes_sdes() {
        let stats = RtcpSenderStats {
            packets_sent: 5,
            octets_sent: 600,
            rtp_timestamp: 1600,
        };
        let cname = *b"66778@pj899aab.org";
        let compound =
            build_sender_report_with_sdes(0x1234_5678, &stats, 1_718_000_000_000, &cname);
        let summary = summarize_rtcp(&compound).unwrap();
        assert_eq!(summary.packet_types, [RTCP_PT_SR, RTCP_PT_SDES]);
        assert_eq!(summary.sdes_cname_lengths, [WHATSAPP_RTCP_CNAME_LEN]);
    }

    #[test]
    fn standard_sender_report_encodes_two_report_blocks() {
        let stats = RtcpSenderStats {
            packets_sent: 9,
            octets_sent: 4_096,
            rtp_timestamp: 90_000,
        };
        let reports = [
            RtcpReceptionReport {
                ssrc: 0x1111_2222,
                fraction_lost: 0x40,
                cumulative_lost: 2,
                extended_highest_sequence: 0x0001_0002,
                jitter: 123,
                last_sender_report: 0x3344_5566,
                delay_since_last_sender_report: 0x7788_99aa,
                bytes_received: 0,
                receive_rate_bps: 0,
                session_bwe: 0,
            },
            RtcpReceptionReport {
                ssrc: 0x3333_4444,
                fraction_lost: 0,
                cumulative_lost: -1,
                extended_highest_sequence: 7,
                jitter: 8,
                last_sender_report: 0,
                delay_since_last_sender_report: 0,
                bytes_received: 0,
                receive_rate_bps: 0,
                session_bwe: 0,
            },
        ];
        let compound = build_sender_report_with_sdes_and_reports(
            0x5555_6666,
            &stats,
            1_700_000_000_000,
            b"00000@pj000000.org",
            &reports,
        );

        assert_eq!(compound.len(), 76 + 32);
        assert_eq!(&compound[..4], &[0x82, RTCP_PT_SR, 0, 18]);
        assert_eq!(&compound[28..32], &reports[0].ssrc.to_be_bytes());
        assert_eq!(&compound[32..36], &[0x40, 0, 0, 2]);
        assert_eq!(&compound[52..56], &reports[1].ssrc.to_be_bytes());
        assert_eq!(&compound[56..60], &[0, 0xff, 0xff, 0xff]);
        assert_eq!(&compound[76..80], &[0x81, RTCP_PT_SDES, 0, 7]);

        let summary = summarize_rtcp(&compound).expect("valid SR+SDES compound");
        assert_eq!(summary.packet_types, [RTCP_PT_SR, RTCP_PT_SDES]);
        assert_eq!(summary.referenced_ssrcs, [reports[0].ssrc, reports[1].ssrc]);
    }

    #[test]
    fn parses_native_video_profile_report_and_sdes_layouts() {
        let sender = 0x1111_2222u32;
        let target = 0x3333_4444u32;
        let mut sender_report = vec![0x91, RTCP_PT_SR, 0, 18];
        sender_report.extend_from_slice(&sender.to_be_bytes());
        sender_report.extend_from_slice(&[0; 20]);
        sender_report.extend_from_slice(&target.to_be_bytes());
        sender_report.extend_from_slice(&[0x20, 0xff, 0xff, 0xfe]);
        sender_report.extend_from_slice(&0x0001_2345u32.to_be_bytes());
        sender_report.extend_from_slice(&77u32.to_be_bytes());
        sender_report.extend_from_slice(&0x5566_7788u32.to_be_bytes());
        sender_report.extend_from_slice(&0x0000_8000u32.to_be_bytes());
        let extension: Vec<u8> = (0..WHATSAPP_RECEPTION_REPORT_EXTENSION_LEN as u8).collect();
        sender_report.extend_from_slice(&extension);
        assert_eq!(sender_report.len(), 76);

        let mut full_sdes = build_source_description(sender, b"00000@pj000000.org");
        full_sdes[0] = 0x91;
        let mut full_compound = sender_report.clone();
        full_compound.extend_from_slice(&full_sdes);
        assert_eq!(full_compound.len(), 108);

        let summary = summarize_rtcp(&full_compound).expect("native full-SDES compound");
        assert_eq!(summary.packet_types, [RTCP_PT_SR, RTCP_PT_SDES]);
        assert_eq!(summary.referenced_ssrcs, [target]);
        assert!(summary.uses_whatsapp_profile_extension);
        assert_eq!(summary.sdes_cname_lengths, [WHATSAPP_RTCP_CNAME_LEN]);
        assert_eq!(
            summary.report_blocks,
            [RtcpReportBlock {
                ssrc: target,
                fraction_lost: 0x20,
                cumulative_lost: -2,
                extended_highest_sequence: 0x0001_2345,
                jitter: 77,
                last_sender_report: 0x5566_7788,
                delay_since_last_sender_report: 0x0000_8000,
                profile_extension: extension,
            }]
        );

        let mut empty_sdes = build_empty_source_description(sender);
        empty_sdes[0] = 0x91;
        let mut empty_compound = sender_report;
        empty_compound.extend_from_slice(&empty_sdes);
        assert_eq!(empty_compound.len(), 88);
        let summary = summarize_rtcp(&empty_compound).expect("native empty-SDES compound");
        assert_eq!(summary.packet_types, [RTCP_PT_SR, RTCP_PT_SDES]);
        assert!(summary.sdes_cname_lengths.is_empty());
        assert!(summary.uses_whatsapp_profile_extension);
    }

    #[test]
    fn native_receiver_report_carries_the_extended_block_and_parses() {
        let report = RtcpReceptionReport {
            ssrc: 0x3333_4444,
            fraction_lost: 85,
            cumulative_lost: 1,
            extended_highest_sequence: 23,
            jitter: 7,
            last_sender_report: 8,
            delay_since_last_sender_report: 9,
            bytes_received: 2_337,
            receive_rate_bps: 10_589,
            session_bwe: 0,
        };
        let compound = build_whatsapp_receiver_report_with_sdes(
            0x1111_2222,
            b"00000@pj000000.org",
            Some(&report),
            true,
        );
        assert_eq!(compound[0], 0x91, "V=2, profile bit, RC=1");
        assert_eq!(compound[1], RTCP_PT_RR);
        assert_eq!(compound.len(), 56 + 32, "RR with block, plus SDES");
        assert_eq!(&compound[32..36], &2_337u32.to_be_bytes());
        assert_eq!(&compound[52..56], &10_589u32.to_be_bytes());

        let summary = summarize_rtcp(&compound).expect("extended RR compound");
        assert_eq!(summary.packet_types, [RTCP_PT_RR, RTCP_PT_SDES]);
        assert_eq!(summary.referenced_ssrcs, [report.ssrc]);
        assert!(summary.uses_whatsapp_profile_extension);
        assert_eq!(summary.sdes_cname_lengths, [WHATSAPP_RTCP_CNAME_LEN]);
        assert_eq!(summary.report_blocks.len(), 1);
        assert_eq!(summary.report_blocks[0].fraction_lost, 85);
        assert_eq!(summary.report_blocks[0].cumulative_lost, 1);
        assert_eq!(summary.report_blocks[0].profile_extension.len(), 24);
        assert_eq!(
            &summary.report_blocks[0].profile_extension[0..4],
            &2_337u32.to_be_bytes()
        );
        assert_eq!(
            &summary.report_blocks[0].profile_extension[20..24],
            &10_589u32.to_be_bytes()
        );
    }

    #[test]
    fn native_video_sender_report_matches_profile_structure() {
        let report = RtcpReceptionReport {
            ssrc: 0x3333_4444,
            fraction_lost: 5,
            cumulative_lost: 2,
            extended_highest_sequence: 91,
            jitter: 7,
            last_sender_report: 8,
            delay_since_last_sender_report: 9,
            bytes_received: 0x0008_1549,
            receive_rate_bps: 758_055,
            session_bwe: 0,
        };
        let compound = build_whatsapp_sender_report_with_sdes(
            0x1111_2222,
            &RtcpSenderStats {
                packets_sent: 3,
                octets_sent: 400,
                rtp_timestamp: 90_000,
            },
            1_700_000_000_000,
            b"00000@pj000000.org",
            Some(&report),
            true,
        );

        assert_eq!(compound.len(), 108);
        assert_eq!(&compound[..4], &[0x91, RTCP_PT_SR, 0, 18]);
        assert_eq!(&compound[28..32], &report.ssrc.to_be_bytes());
        // The bytes received and the receive rate, where a native client's report carries them;
        // the rest of the extension zero.
        let mut extension = [0u8; 24];
        extension[0..4].copy_from_slice(&0x0008_1549u32.to_be_bytes());
        extension[20..24].copy_from_slice(&758_055u32.to_be_bytes());
        assert_eq!(&compound[52..76], &extension);
        assert_eq!(&compound[76..80], &[0x91, RTCP_PT_SDES, 0, 7]);
        let summary = summarize_rtcp(&compound).expect("native video compound");
        assert_eq!(summary.referenced_ssrcs, [report.ssrc]);
        assert_eq!(summary.report_blocks[0].profile_extension, extension);
        assert!(summary.uses_whatsapp_profile_extension);
    }

    #[test]
    fn multi_session_reports_use_thirty_two_byte_blocks_at_the_wrapped_counts() {
        let cname = *b"00000@pj000000.org";
        let stats = RtcpSenderStats {
            packets_sent: 9,
            octets_sent: 90,
            rtp_timestamp: 90_000,
        };
        let reports_for = |count: usize| {
            (0..count)
                .map(|index| RtcpReceptionReport {
                    ssrc: 0x1000 + index as u32,
                    fraction_lost: index as u8,
                    cumulative_lost: index as i32,
                    extended_highest_sequence: 100 + index as u32,
                    jitter: index as u32,
                    last_sender_report: 0,
                    delay_since_last_sender_report: 0,
                    bytes_received: 101 + index as u32,
                    receive_rate_bps: 9_000 + index as u32,
                    session_bwe: 6_789 + index as u32,
                })
                .collect::<Vec<_>>()
        };

        for profile_extension in [true, false] {
            for sender_report in [true, false] {
                for count in [1usize, 2, 3, 15, 16, 17, 31] {
                    let reports = reports_for(count);
                    let packet = if sender_report {
                        build_whatsapp_multi_sender_report_with_sdes(
                            0x5555_6666,
                            &stats,
                            1_700_000_000_000,
                            &cname,
                            &reports,
                            profile_extension,
                        )
                    } else {
                        build_whatsapp_multi_receiver_report_with_sdes(
                            0x5555_6666,
                            &cname,
                            &reports,
                            profile_extension,
                        )
                    };
                    let packet_type = if sender_report {
                        RTCP_PT_SR
                    } else {
                        RTCP_PT_RR
                    };
                    let blocks_start = if sender_report { 28 } else { 8 };
                    assert_eq!(
                        packet[0],
                        0x80 | u8::from(profile_extension) << 4 | (count & 0x0f) as u8,
                        "profile {profile_extension} sender {sender_report} count {count}"
                    );
                    assert_eq!(packet[1], packet_type);
                    assert_eq!(packet.len(), blocks_start + count * 32 + 32);
                    assert_eq!(
                        u16::from_be_bytes([packet[2], packet[3]]) as usize,
                        (blocks_start + count * 32) / 4 - 1
                    );
                    assert_eq!(
                        &packet[blocks_start + 24..blocks_start + 28],
                        &101u32.to_be_bytes(),
                        "bytes received at block offset 24"
                    );
                    assert_eq!(
                        &packet[blocks_start + 28..blocks_start + 32],
                        &6_789u32.to_be_bytes(),
                        "the session BWE word at block offset 28, not the receive rate"
                    );

                    let summary = summarize_rtcp(&packet).expect("multi packet parses");
                    assert_eq!(summary.packet_types, [packet_type, RTCP_PT_SDES]);
                    assert_eq!(
                        summary.report_blocks.len(),
                        count,
                        "profile {profile_extension} sender {sender_report} count {count}"
                    );
                    assert_eq!(summary.uses_whatsapp_profile_extension, profile_extension);
                    for (index, block) in summary.report_blocks.iter().enumerate() {
                        assert_eq!(block.ssrc, 0x1000 + index as u32);
                        assert_eq!(block.profile_extension.len(), 8);
                        assert_eq!(
                            &block.profile_extension[0..4],
                            &(101 + index as u32).to_be_bytes()
                        );
                        assert_eq!(
                            &block.profile_extension[4..8],
                            &(6_789 + index as u32).to_be_bytes()
                        );
                    }
                }
            }
        }

        // Seventeen plain twenty-four-byte blocks keep the plain reading. The profile bit
        // there is the count's own high bit, and the wrapped multi reading needs the longer packet.
        let plain_reports = reports_for(17);
        let plain = build_sender_report_with_sdes_and_reports(
            0x5555_6666,
            &stats,
            1_700_000_000_000,
            &cname,
            &plain_reports,
        );
        let summary = summarize_rtcp(&plain).expect("plain seventeen-block SR parses");
        assert_eq!(summary.report_blocks.len(), 17);
        assert!(!summary.uses_whatsapp_profile_extension);
        assert!(
            summary
                .report_blocks
                .iter()
                .all(|block| block.profile_extension.is_empty())
        );
    }

    #[test]
    #[should_panic(expected = "partition")]
    fn multi_session_builder_refuses_to_truncate_past_one_packet() {
        let reports = (0..32)
            .map(|index| RtcpReceptionReport {
                ssrc: 0x2000 + index,
                fraction_lost: 0,
                cumulative_lost: 0,
                extended_highest_sequence: index,
                jitter: 0,
                last_sender_report: 0,
                delay_since_last_sender_report: 0,
                bytes_received: 0,
                receive_rate_bps: 0,
                session_bwe: 0,
            })
            .collect::<Vec<_>>();
        let _ = build_whatsapp_multi_receiver_report_with_sdes(
            0x5555_6666,
            b"00000@pj000000.org",
            &reports,
            true,
        );
    }

    #[test]
    fn reception_stats_report_the_bytes_received_and_the_rate_since_the_last_report() {
        let mut reception = RtpReceptionStats::default();
        reception.observe(0x1111, 1, 0, 1_000, 90_000);
        reception.count_payload(0x1111, 800, 1_000);
        let first = reception.report(1_000).expect("a stream");
        assert_eq!(first.bytes_received, 800);
        assert_eq!(
            first.receive_rate_bps, 0,
            "no interval before the first report"
        );
        for sequence in 2..=101u16 {
            reception.observe(0x1111, sequence, 0, 1_000, 90_000);
            reception.count_payload(0x1111, 1_000, 1_000);
        }
        // Another stream's packets are not this one's.
        reception.count_payload(0x2222, 50_000, 1_000);
        let second = reception.report(2_000).expect("a stream");
        assert_eq!(second.bytes_received, 100_800);
        assert_eq!(second.receive_rate_bps, 800_000, "100 kB in a second");
    }

    #[test]
    fn reception_stats_sample_mode_matches_the_pause_vector() {
        let mut reception = RtpReceptionStats::new(ReceptionConfig {
            bitrate_window_ms: 1_500,
            ..Default::default()
        });
        reception.observe(0x1111, 1, 0, 1_000, 90_000);
        reception.count_payload(0x1111, 1_000, 1_000);
        let first = reception.report(1_000).expect("a stream");
        assert_eq!(first.receive_rate_bps, 0);

        reception.observe(0x1111, 2, 0, 2_000, 90_000);
        reception.count_payload(0x1111, 1_000, 2_000);
        let second = reception.report(2_000).expect("a stream");
        assert_eq!(second.receive_rate_bps, 8_000, "1000 bytes in one second");

        // The sample before the pause is the fallback while the newest sample is younger than
        // the window, so the rate spans the pause instead of zeroing.
        reception.observe(0x1111, 3, 0, 20_000, 90_000);
        reception.count_payload(0x1111, 12_000, 20_000);
        let third = reception.report(20_000).expect("a stream");
        assert_eq!(
            third.receive_rate_bps, 5_473,
            "13000 bytes over the 19000 ms since the pre-pause sample"
        );

        reception.observe(0x1111, 4, 0, 21_500, 90_000);
        reception.count_payload(0x1111, 20_000, 21_500);
        let fourth = reception.report(21_500).expect("a stream");
        assert_eq!(
            fourth.receive_rate_bps, 106_666,
            "the fresh interval reports only its own 20000 bytes"
        );
    }

    #[test]
    fn reception_stats_window_mode_matches_the_pause_vector_for_both_windows() {
        // The same pause series through the window estimator. The retained-span threshold makes
        // the two window sizes disagree, which is the point: neither window approximates the
        // other, so both stay explicit parameters.
        for (window_ms, expected) in [(1_500, [0, 0, 0, 170_666]), (1_000, [0, 16_000, 0, 0])] {
            let mut reception = RtpReceptionStats::new(ReceptionConfig {
                bitrate_window_ms: window_ms,
                use_bucket_bitrate: true,
                ..Default::default()
            });
            let mut rates = Vec::new();
            for (sequence, at, bytes) in [
                (1u16, 1_000u64, 1_000usize),
                (2, 2_000, 1_000),
                (3, 20_000, 12_000),
                (4, 21_500, 20_000),
            ] {
                reception.observe(0x1111, sequence, 0, at, 90_000);
                reception.count_payload(0x1111, bytes, at);
                rates.push(reception.report(at).expect("a stream").receive_rate_bps);
            }
            assert_eq!(rates, expected, "window {window_ms} ms");
        }
    }

    // The audit traffic series against the sample estimator. Sequences 1 to 20 arrive before the
    // first report; the second report then separates a wire gap, a repair payload arriving alone,
    // a rebuild, a late original and a duplicate. A rebuild never reaches these counters here.
    #[test]
    fn reception_stats_separate_wire_arrivals_from_recovery() {
        // Each case runs the same arrival series with one element changed.
        let series = |case: &str| -> RtcpReceptionReport {
            let mut reception = RtpReceptionStats::new(ReceptionConfig {
                bitrate_window_ms: 1_500,
                ..Default::default()
            });
            for sequence in 1..=20u16 {
                let at = 800 + u64::from(sequence) * 10;
                reception.observe(0x1111, sequence, 0, at, 90_000);
                reception.count_payload(0x1111, 100, at);
            }
            let _ = reception.report(1_000).expect("a stream");
            reception.observe(0x1111, 21, 0, 1_100, 90_000);
            reception.count_payload(0x1111, 100, 1_100);
            if case == "full" {
                reception.observe(0x1111, 22, 0, 1_200, 90_000);
                reception.count_payload(0x1111, 100, 1_200);
            }
            reception.observe(0x1111, 23, 0, 1_300, 90_000);
            reception.count_payload(0x1111, 100, 1_300);
            if case.starts_with("parity") {
                // The repair packet authenticates under the media stream: its bytes count.
                reception.count_payload(0x1111, 137, 1_350);
            }
            if case.contains("fec") {
                // The rebuild itself is recovery only. Nothing is counted for it here.
            }
            if case.contains("late") {
                reception.observe(0x1111, 22, 0, 1_450, 90_000);
                reception.count_payload(0x1111, 100, 1_450);
            }
            if case == "duplicate" {
                assert!(!reception.observe(0x1111, 23, 0, 1_450, 90_000));
                reception.count_payload(0x1111, 100, 1_450);
            }
            reception.report(2_500).expect("a stream")
        };

        let gap = series("gap");
        assert_eq!(
            (gap.bytes_received, gap.cumulative_lost, gap.fraction_lost),
            (2_200, 1, 85)
        );
        assert_eq!(gap.receive_rate_bps, 9_940);

        let parity = series("parity");
        assert_eq!(
            (
                parity.bytes_received,
                parity.cumulative_lost,
                parity.fraction_lost
            ),
            (2_337, 1, 85),
            "the repair payload counts, the gap stays lost"
        );
        assert_eq!(parity.receive_rate_bps, 10_589);

        let parity_fec = series("parity+fec");
        assert_eq!(
            (parity_fec.bytes_received, parity_fec.cumulative_lost),
            (parity.bytes_received, parity.cumulative_lost),
            "the rebuild adds neither bytes nor a received packet"
        );

        let late = series("parity+fec+late");
        assert_eq!(
            late.bytes_received, 2_437,
            "the late original adds its 100 bytes"
        );
        assert_eq!(
            late.cumulative_lost, 1,
            "sequence 22 settled as lost when 23 arrived, so the late original cannot reopen it"
        );
        assert_eq!(late.fraction_lost, 85);
        assert_eq!(late.receive_rate_bps, 11_062);

        let duplicate = series("duplicate");
        assert_eq!(
            (
                duplicate.bytes_received,
                duplicate.cumulative_lost,
                duplicate.fraction_lost
            ),
            (2_300, 1, 85),
            "a duplicate's bytes count, its sequence does not"
        );
        assert_eq!(duplicate.receive_rate_bps, 10_414);
    }

    #[test]
    fn settled_loss_stays_lost_for_every_reorder_window_configuration() {
        for (min, max) in [(0, 20), (1, 20), (0, 0), (1, 0)] {
            let mut reception = RtpReceptionStats::new(ReceptionConfig {
                reorder_window_min: min,
                reorder_window_max: max,
                bitrate_window_ms: 1_500,
                ..Default::default()
            });
            fn arrive(reception: &mut RtpReceptionStats, sequence: u16, at: u64) {
                reception.observe(0x1111, sequence, 0, at, 90_000);
                reception.count_payload(0x1111, 100, at);
            }
            for sequence in 1..=20u16 {
                arrive(&mut reception, sequence, 800 + u64::from(sequence) * 10);
            }
            let _ = reception.report(1_000).expect("a stream");
            arrive(&mut reception, 21, 1_100);
            arrive(&mut reception, 23, 1_300);
            let gap = reception.report(1_400).expect("a stream");
            assert_eq!(
                (gap.fraction_lost, gap.cumulative_lost),
                (85, 1),
                "min {min} max {max}: 23 settles 22 as lost"
            );
            arrive(&mut reception, 22, 1_450);
            let late = reception.report(2_500).expect("a stream");
            assert_eq!(
                (
                    late.fraction_lost,
                    late.cumulative_lost,
                    late.bytes_received
                ),
                (0, 1, 2_300),
                "min {min} max {max}: the late original counts bytes only"
            );
            arrive(&mut reception, 24, 2_600);
            arrive(&mut reception, 25, 2_700);
            let next = reception.report(3_800).expect("a stream");
            assert_eq!(
                (next.fraction_lost, next.cumulative_lost),
                (0, 1),
                "min {min} max {max}: settled loss never goes backwards"
            );
        }
    }

    #[test]
    fn reorder_window_minimum_delays_settling() {
        // With a minimum of one, settling trails the newest sequence by one more packet, so the
        // interval ending at 23 has settled one packet less than with a minimum of zero.
        for (min, fraction) in [(0, 85), (1, 128)] {
            let mut reception = RtpReceptionStats::new(ReceptionConfig {
                reorder_window_min: min,
                bitrate_window_ms: 1_500,
                ..Default::default()
            });
            for sequence in 1..=20u16 {
                reception.observe(0x1111, sequence, 0, 800 + u64::from(sequence) * 10, 90_000);
                reception.count_payload(0x1111, 100, 800 + u64::from(sequence) * 10);
            }
            let _ = reception.report(1_000).expect("a stream");
            for (sequence, at) in [(22u16, 1_100u64), (21, 1_200), (23, 1_300)] {
                reception.observe(0x1111, sequence, 0, at, 90_000);
                reception.count_payload(0x1111, 100, at);
            }
            let report = reception.report(2_500).expect("a stream");
            assert_eq!(
                (report.fraction_lost, report.cumulative_lost),
                (fraction, 1),
                "minimum {min}"
            );
        }
    }

    #[test]
    fn successive_smaller_disorder_does_not_shrink_the_reorder_window() {
        let mut reception = RtpReceptionStats::default();
        for sequence in 1..=20u16 {
            reception.observe(0x1111, sequence, 0, 800 + u64::from(sequence) * 10, 90_000);
        }
        let _ = reception.report(1_000).expect("a stream");
        for (sequence, at) in [(21u16, 1_100u64), (29, 1_140), (22, 1_180), (28, 1_220)] {
            reception.observe(0x1111, sequence, 0, at, 90_000);
        }
        let first = reception.report(1_220).expect("a stream");
        assert_eq!(
            (first.fraction_lost, first.cumulative_lost),
            (199, 7),
            "the first interval settles the same gaps either way"
        );
        assert_eq!(
            reception.reorder_window, 7,
            "22 arrived seven behind 29, and 28 arriving one behind it does not shrink that"
        );
        for (sequence, at) in [(30u16, 1_260u64), (32, 1_300), (33, 1_340), (34, 1_380)] {
            reception.observe(0x1111, sequence, 0, at, 90_000);
        }
        let second = reception.report(1_380).expect("a stream");
        assert_eq!(
            (second.fraction_lost, second.cumulative_lost),
            (0, 7),
            "the preserved window holds 31 open instead of settling it as lost behind the smaller disorders"
        );
        assert_eq!(reception.reorder_window, 7);
    }

    #[test]
    fn largest_reorder_window_survives_a_wrap_and_a_duplicate() {
        let mut reception = RtpReceptionStats::default();
        let mut at = 1_000u64;
        let mut arrive = |reception: &mut RtpReceptionStats, sequence: u16| {
            at += 10;
            reception.observe(0x1111, sequence, 0, at, 90_000)
        };
        for sequence in [65_532u16, 65_533, 65_534, 65_535] {
            assert!(arrive(&mut reception, sequence));
        }
        assert!(
            !arrive(&mut reception, 65_531),
            "65531 arrives four behind the maximum after its sequence already settled"
        );
        assert_eq!(reception.reorder_window, 4);
        assert!(arrive(&mut reception, 0), "sequence zero crosses the wrap");
        assert!(
            !arrive(&mut reception, 0),
            "a duplicate of the wrapped maximum settles nothing again"
        );
        assert_eq!(
            reception.reorder_window, 4,
            "zero disorder from a duplicate does not shrink the window"
        );
        assert!(arrive(&mut reception, 2));
        assert!(
            arrive(&mut reception, 1),
            "1 arrives while the preserved window still holds it open"
        );
        let report = reception.report(at + 10).expect("a stream");
        assert_eq!(
            (
                report.fraction_lost,
                report.cumulative_lost,
                report.extended_highest_sequence
            ),
            (0, 0, 65_538),
            "65532..=2 all arrived once across the wrap"
        );
    }

    #[test]
    fn reorder_window_clamps_resets_on_ssrc_change_and_survives_a_jump() {
        let mut reception = RtpReceptionStats::new(ReceptionConfig {
            reorder_window_min: 5,
            reorder_window_max: 10,
            ..Default::default()
        });
        assert!(reception.observe(0x1111, 10, 0, 1_000, 90_000));
        assert!(!reception.observe(0x1111, 10, 0, 1_010, 90_000));
        assert_eq!(
            reception.reorder_window, 5,
            "a duplicate lifts a fresh window to the configured minimum"
        );
        assert!(reception.observe(0x1111, 11, 0, 1_020, 90_000));
        assert!(!reception.observe(0x1111, 10, 0, 1_030, 90_000));
        assert_eq!(
            reception.reorder_window, 5,
            "one behind stays at the minimum"
        );
        assert!(reception.observe(0x1111, 25, 0, 1_040, 90_000));
        assert!(
            !reception.observe(0x1111, 13, 0, 1_050, 90_000),
            "13 settled as part of the skipped range when 25 arrived, but its distance still widens the window"
        );
        assert_eq!(
            reception.reorder_window, 10,
            "twelve behind clamps to the configured maximum"
        );
        assert!(reception.observe(0x1111, 24, 0, 1_060, 90_000));
        assert_eq!(
            reception.reorder_window, 10,
            "one behind does not shrink the clamped maximum"
        );
        let settled_before_jump = (reception.accounted_expected, reception.accounted_received);
        assert!(reception.observe(0x1111, 200, 0, 1_070, 90_000));
        assert_eq!(
            (reception.accounted_expected, reception.accounted_received),
            settled_before_jump,
            "a jump past the reorder ring settles none of the skipped range"
        );
        assert_eq!(
            reception.reorder_window, 10,
            "the jump restarts settling at the new sequence and keeps the window"
        );
        assert!(reception.observe(0x2222, 7, 0, 1_080, 90_000));
        assert_eq!(
            (reception.ssrc, reception.reorder_window, reception.cursor),
            (Some(0x2222), 0, 7),
            "a new SSRC is a new stream with a fresh window"
        );
        let report = reception.report(1_090).expect("the new stream");
        assert_eq!(
            (
                report.ssrc,
                report.cumulative_lost,
                report.extended_highest_sequence
            ),
            (0x2222, 0, 7)
        );
        assert!(!reception.observe(0x2222, 7, 0, 1_100, 90_000));
        assert_eq!(
            reception.reorder_window, 5,
            "the configured minimum survives the SSRC change"
        );
    }

    #[test]
    fn sequence_jump_past_the_reorder_ring_restarts_settling_without_loss() {
        let mut reception = RtpReceptionStats::default();
        for sequence in 1..=10u16 {
            reception.observe(0x1111, sequence, 0, 800 + u64::from(sequence) * 10, 90_000);
        }
        let _ = reception.report(1_000).expect("a stream");
        reception.observe(0x1111, 200, 0, 1_100, 90_000);
        let jumped = reception.report(2_500).expect("a stream");
        assert_eq!(
            (
                jumped.fraction_lost,
                jumped.cumulative_lost,
                jumped.extended_highest_sequence
            ),
            (0, 0, 200),
            "the skipped range is not settled as lost"
        );
        reception.observe(0x1111, 201, 0, 2_600, 90_000);
        let next = reception.report(3_500).expect("a stream");
        assert_eq!(
            (next.cumulative_lost, next.extended_highest_sequence),
            (0, 201)
        );
    }

    #[test]
    fn wrap_gap_settles_and_a_late_original_does_not_reopen_it() {
        let mut reception = RtpReceptionStats::default();
        for (n, sequence) in [65_534u16, 65_535, 0, 1, 3].iter().enumerate() {
            reception.observe(0x1111, *sequence, 0, 800 + n as u64 * 10, 90_000);
            reception.count_payload(0x1111, 100, 800 + n as u64 * 10);
        }
        let gap = reception.report(2_500).expect("a stream");
        assert_eq!(
            (
                gap.fraction_lost,
                gap.cumulative_lost,
                gap.extended_highest_sequence
            ),
            (51, 1, 65_539)
        );
        reception.observe(0x1111, 2, 0, 2_600, 90_000);
        reception.count_payload(0x1111, 100, 2_600);
        let late = reception.report(3_500).expect("a stream");
        assert_eq!(
            (
                late.fraction_lost,
                late.cumulative_lost,
                late.bytes_received
            ),
            (0, 1, 600)
        );
    }

    #[test]
    fn packet_from_before_the_stream_start_settles_nothing() {
        let mut reception = RtpReceptionStats::default();
        assert!(reception.observe(0x1111, 10, 0, 1_000, 90_000));
        assert!(!reception.observe(0x1111, 65_535, 0, 1_010, 90_000));
        let report = reception.report(2_000).expect("a stream");
        assert_eq!(
            (
                report.fraction_lost,
                report.cumulative_lost,
                report.extended_highest_sequence
            ),
            (0, 0, 10)
        );
    }

    #[test]
    fn loss_fraction_stays_zero_when_it_goes_through_transport_feedback() {
        let mut reception = RtpReceptionStats::new(ReceptionConfig {
            loss_via_transport_feedback: true,
            bitrate_window_ms: 1_500,
            ..Default::default()
        });
        for sequence in 1..=20u16 {
            reception.observe(0x1111, sequence, 0, 800 + u64::from(sequence) * 10, 90_000);
            reception.count_payload(0x1111, 100, 800 + u64::from(sequence) * 10);
        }
        let _ = reception.report(1_000).expect("a stream");
        reception.observe(0x1111, 21, 0, 1_100, 90_000);
        reception.observe(0x1111, 23, 0, 1_300, 90_000);
        let report = reception.report(2_500).expect("a stream");
        assert_eq!((report.fraction_lost, report.cumulative_lost), (0, 1));
    }

    #[test]
    fn ssrc_change_keeps_the_reception_configuration_and_restarts_the_counters() {
        let mut reception = RtpReceptionStats::new(ReceptionConfig {
            reorder_window_min: 1,
            bitrate_window_ms: 1_500,
            ..Default::default()
        });
        let swap_series = |reception: &mut RtpReceptionStats, ssrc: u32| {
            for sequence in 1..=20u16 {
                reception.observe(ssrc, sequence, 0, 800 + u64::from(sequence) * 10, 90_000);
                reception.count_payload(ssrc, 100, 800 + u64::from(sequence) * 10);
            }
            let _ = reception.report(1_000).expect("a stream");
            for (sequence, at) in [(22u16, 1_100u64), (21, 1_200), (23, 1_300)] {
                reception.observe(ssrc, sequence, 0, at, 90_000);
                reception.count_payload(ssrc, 100, at);
            }
            reception.report(2_500).expect("a stream")
        };
        let first = swap_series(&mut reception, 0x1111);
        assert_eq!(
            (first.ssrc, first.fraction_lost, first.cumulative_lost),
            (0x1111, 128, 1)
        );
        let second = swap_series(&mut reception, 0x2222);
        assert_eq!(
            (second.ssrc, second.fraction_lost, second.cumulative_lost),
            (0x2222, 128, 1),
            "the minimum survives the renumbering and the settled totals restart"
        );
    }

    #[test]
    fn duplicate_sequences_are_not_counted_again() {
        let mut reception = RtpReceptionStats::default();
        assert!(reception.observe(0x1111, 10, 0, 1_000, 90_000));
        assert!(reception.observe(0x1111, 11, 0, 1_010, 90_000));
        assert!(!reception.observe(0x1111, 11, 0, 1_020, 90_000));
        assert!(!reception.observe(0x1111, 10, 0, 1_030, 90_000));
        assert!(reception.observe(0x1111, 13, 0, 1_040, 90_000));
        assert!(
            reception.observe(0x1111, 12, 0, 1_050, 90_000),
            "12 arrived while the widened window still held it open"
        );
        assert!(!reception.observe(0x1111, 12, 0, 1_060, 90_000));
        let report = reception.report(2_000).expect("a stream");
        assert_eq!(report.fraction_lost, 0, "10..=13 all arrived once");
        assert_eq!(report.cumulative_lost, 0);
    }

    #[test]
    fn reception_stats_track_loss_wrap_lsr_and_dlsr() {
        let mut reception = RtpReceptionStats::default();
        reception.observe(0x1234_5678, 65_534, 90_000, 1_000, 90_000);
        reception.observe(0x1234_5678, 65_535, 95_400, 1_060, 90_000);
        // Sequence zero is deliberately lost; sequence one proves the rollover.
        reception.observe(0x1234_5678, 1, 106_200, 1_180, 90_000);
        reception.observe_sender_report(0x1234_5678, 0x0102_0304, 0x5060_7080, 1_180);

        let report = reception.report(1_680).expect("observed RTP source");
        assert_eq!(report.ssrc, 0x1234_5678);
        assert_eq!(
            report.fraction_lost, 85,
            "the settled interval is sequences 65534, 65535 and lost 0"
        );
        assert_eq!(report.cumulative_lost, 1);
        assert_eq!(report.extended_highest_sequence, 0x0001_0001);
        assert_eq!(report.jitter, 0);
        assert_eq!(report.last_sender_report, 0x0304_5060);
        assert_eq!(report.delay_since_last_sender_report, 32_768);

        let next = reception.report(1_680).expect("source remains active");
        assert_eq!(next.fraction_lost, 0);
        assert_eq!(next.cumulative_lost, 1);
    }

    #[test]
    fn parses_sender_report_ntp_timing_from_compound() {
        let report = build_sender_report(
            0x1234_5678,
            &RtcpSenderStats {
                packets_sent: 0,
                octets_sent: 0,
                rtp_timestamp: 0,
            },
            1_700_000_000_250,
        );
        assert_eq!(
            parse_sender_report_timing(&report),
            Some((
                0x1234_5678,
                (NTP_UNIX_OFFSET_SECS + 1_700_000_000) as u32,
                1 << 30,
            ))
        );
    }

    #[test]
    fn parse_sender_report_timing_keeps_first_valid_sender_report() {
        let stats = RtcpSenderStats {
            packets_sent: 0,
            octets_sent: 0,
            rtp_timestamp: 0,
        };
        let first = build_sender_report(0x1234_5678, &stats, 1_700_000_000_250);
        let second = build_sender_report(0x8765_4321, &stats, 1_700_000_001_000);
        let expected = (
            0x1234_5678,
            (NTP_UNIX_OFFSET_SECS + 1_700_000_000) as u32,
            1 << 30,
        );

        let mut two_reports = first.to_vec();
        two_reports.extend_from_slice(&second);
        assert_eq!(parse_sender_report_timing(&two_reports), Some(expected));

        let with_sdes = build_sender_report_with_sdes(
            0x1234_5678,
            &stats,
            1_700_000_000_250,
            b"00000@pj000000.org",
        );
        assert_eq!(parse_sender_report_timing(&with_sdes), Some(expected));

        let profile_sdes =
            build_whatsapp_source_description(0x1234_5678, b"00000@pj000000.org", true);
        let mut with_profile_sdes = first.to_vec();
        with_profile_sdes.extend_from_slice(&profile_sdes);
        assert_eq!(
            parse_sender_report_timing(&with_profile_sdes),
            Some(expected)
        );
        let summary = summarize_rtcp(&with_profile_sdes).expect("native profile compound parses");
        assert!(summary.uses_whatsapp_profile_extension);
    }

    #[test]
    fn parse_sender_report_timing_rejects_malformed_version_padding_and_compound() {
        let mut valid_sr = build_sender_report(
            0x1234_5678,
            &RtcpSenderStats {
                packets_sent: 0,
                octets_sent: 0,
                rtp_timestamp: 0,
            },
            1_700_000_000_250,
        )
        .to_vec();

        // Wrong RTCP version (version 0 instead of 2).
        let mut bad_version = valid_sr.clone();
        bad_version[0] &= 0x3f;
        assert_eq!(parse_sender_report_timing(&bad_version), None);

        // Padded SR whose unpadded body is shorter than 28 bytes (NTP fields are padding).
        let mut padded_short = valid_sr.clone();
        padded_short[0] |= 0x20;
        *padded_short.last_mut().unwrap() = 20;
        assert_eq!(parse_sender_report_timing(&padded_short), None);

        // Padded SR with invalid zero padding length.
        let mut zero_padding = valid_sr.clone();
        zero_padding[0] |= 0x20;
        *zero_padding.last_mut().unwrap() = 0;
        assert_eq!(parse_sender_report_timing(&zero_padding), None);

        // Padded SR with non-4-byte-aligned padding length.
        let mut unaligned_padding = valid_sr.clone();
        unaligned_padding[0] |= 0x20;
        *unaligned_padding.last_mut().unwrap() = 2;
        assert_eq!(parse_sender_report_timing(&unaligned_padding), None);

        // Validly padded SR as the final packet still parses after stripping padding.
        let mut valid_padded = valid_sr.clone();
        valid_padded[0] |= 0x20;
        valid_padded[2..4].copy_from_slice(&7u16.to_be_bytes()); // 32 bytes total
        valid_padded.extend_from_slice(&[0, 0, 0, 4]);
        assert_eq!(
            parse_sender_report_timing(&valid_padded),
            Some((
                0x1234_5678,
                (NTP_UNIX_OFFSET_SECS + 1_700_000_000) as u32,
                1 << 30,
            ))
        );

        // Padded SR followed by another compound member violates RFC 3550 §6.1.
        let mut padded_non_final = valid_padded.clone();
        padded_non_final.extend_from_slice(&build_empty_source_description(0x1234_5678));
        assert_eq!(parse_sender_report_timing(&padded_non_final), None);

        // Valid SR followed by a malformed trailing compound member is rejected.
        valid_sr.extend_from_slice(&[0x00, 202, 0x00, 0x01, 0, 0, 0, 0]);
        assert_eq!(parse_sender_report_timing(&valid_sr), None);
    }

    #[test]
    fn rtcp_classification() {
        let k = kats();
        let sr = hex::decode(k["rtcp"]["senderReport"].as_str().unwrap()).unwrap();
        assert!(is_rtcp_packet(&sr));
        assert_eq!(rtcp_payload_type(&sr), Some(200));
        // RTP uses a 7-bit PT. Marker+H264 is 0xe1, outside RTCP's mux range.
        let video = [0x80, 0xe1, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1];
        assert!(!is_rtcp_packet(&video));
        let rtp = hex::decode(k["rtp"]["speechHeader16"].as_str().unwrap()).unwrap();
        assert!(!is_rtcp_packet(&rtp));
    }

    #[test]
    fn summarizes_rr_and_feedback_targets() {
        let sender = 0x1111_2222u32;
        let audio = 0x3333_4444u32;
        let video = 0x5555_6666u32;

        // RR with one 24-byte report block.
        let mut compound = vec![0x81, RTCP_PT_RR, 0, 7];
        compound.extend_from_slice(&sender.to_be_bytes());
        compound.extend_from_slice(&audio.to_be_bytes());
        compound.extend_from_slice(&[0; 20]);
        // PLI for the video SSRC.
        compound.extend_from_slice(&[0x81, RTCP_PT_PSFB, 0, 2]);
        compound.extend_from_slice(&sender.to_be_bytes());
        compound.extend_from_slice(&video.to_be_bytes());

        let summary = summarize_rtcp(&compound).expect("valid compound RTCP");
        assert_eq!(summary.packet_types, [RTCP_PT_RR, RTCP_PT_PSFB]);
        assert_eq!(summary.sender_ssrc, sender);
        assert_eq!(summary.referenced_ssrcs, [audio, video]);
        assert_eq!(
            summary.feedback,
            [RtcpFeedback {
                packet_type: RTCP_PT_PSFB,
                fmt: 1,
                sender_ssrc: sender,
                media_ssrc: video,
                fci: Vec::new(),
            }]
        );
        assert!(summary.sdes_cname_lengths.is_empty());
    }

    #[test]
    fn whatsapp_feedback_profile_bit_is_not_part_of_fmt() {
        let sender = 0x1111_2222u32;
        let video = 0x5555_6666u32;
        let mut pli = vec![0x91, RTCP_PT_PSFB, 0, 2];
        pli.extend_from_slice(&sender.to_be_bytes());
        pli.extend_from_slice(&video.to_be_bytes());

        let summary = summarize_rtcp(&pli).expect("WhatsApp-profile PLI");
        assert!(summary.uses_whatsapp_profile_extension);
        assert_eq!(summary.feedback[0].fmt, 1);
        assert_eq!(summary.referenced_ssrcs, [video]);
    }

    /// Both builders, byte for byte, and back through the parser that reads a
    /// peer's. They differ in one bit, which the profile flag decides.
    #[test]
    fn picture_loss_indications_match_the_wire_layout() {
        let sender = 0x1111_2222u32;
        let video = 0x5555_6666u32;

        let plain = build_picture_loss_indication(sender, video);
        assert_eq!(&plain[..4], &[0x81, RTCP_PT_PSFB, 0, 2]);
        assert_eq!(&plain[4..8], &sender.to_be_bytes());
        assert_eq!(&plain[8..12], &video.to_be_bytes());
        // No FCI: a sequence number is what the 16-byte form adds, and the
        // builder's doc says why we do not send it.
        assert_eq!(plain.len(), 12);

        assert_eq!(
            build_whatsapp_picture_loss_indication(sender, video, false),
            plain,
            "off the profile, the WhatsApp spelling is the RFC one"
        );
        let profile = build_whatsapp_picture_loss_indication(sender, video, true);
        assert_eq!(profile[0], 0x91);
        assert_eq!(&profile[1..], &plain[1..]);

        for packet in [plain, profile] {
            let summary = summarize_rtcp(&packet).expect("a PLI parses as one");
            assert_eq!(summary.feedback[0].fmt, 1);
            assert_eq!(summary.feedback[0].media_ssrc, video);
            assert!(summary.feedback[0].fci.is_empty());
            assert_eq!(summary.referenced_ssrcs, [video]);
        }
        // The bit is the only difference the parser sees, in both directions.
        assert!(
            summarize_rtcp(&profile)
                .expect("a PLI parses as one")
                .uses_whatsapp_profile_extension
        );
        assert!(
            !summarize_rtcp(&plain)
                .expect("a PLI parses as one")
                .uses_whatsapp_profile_extension
        );
    }

    #[test]
    fn summarizes_fir_target_from_feedback_control_information() {
        let sender = 0x1111_2222u32;
        let video = 0x5555_6666u32;
        let mut fir = vec![0x84, RTCP_PT_PSFB, 0, 4];
        fir.extend_from_slice(&sender.to_be_bytes());
        fir.extend_from_slice(&0u32.to_be_bytes());
        fir.extend_from_slice(&video.to_be_bytes());
        fir.extend_from_slice(&[7, 0, 0, 0]);

        let summary = summarize_rtcp(&fir).expect("valid FIR");

        assert_eq!(summary.referenced_ssrcs, [video]);
        assert_eq!(
            summary.feedback,
            [RtcpFeedback {
                packet_type: RTCP_PT_PSFB,
                fmt: 4,
                sender_ssrc: sender,
                media_ssrc: 0,
                fci: [video.to_be_bytes().as_slice(), &[7, 0, 0, 0]].concat(),
            }]
        );
    }

    #[test]
    fn malformed_compound_rtcp_is_rejected() {
        // Claims 32 bytes but only carries the common header.
        assert!(summarize_rtcp(&[0x80, RTCP_PT_RR, 0, 7, 0, 0, 0, 1]).is_none());
    }

    #[test]
    fn malformed_sdes_is_rejected() {
        let mut sdes = build_source_description(1, b"00000@pj000000.org");
        *sdes.last_mut().unwrap() = 1;
        assert!(summarize_rtcp(&sdes).is_none());
    }

    #[test]
    fn truncated_feedback_packets_are_rejected() {
        // RFC 4585 §6.1: RTPFB and PSFB require a 12-byte common header (including media SSRC).
        assert!(summarize_rtcp(&[0x81, RTCP_PT_RTPFB, 0, 1, 0, 0, 0, 1]).is_none());
        assert!(summarize_rtcp(&[0x81, RTCP_PT_PSFB, 0, 1, 0, 0, 0, 1]).is_none());

        // Padding that eats into the 4-byte media SSRC leaves only 8 bytes and must be rejected.
        let mut padded_short = vec![0xa1, RTCP_PT_RTPFB, 0, 4];
        padded_short.extend_from_slice(&1u32.to_be_bytes());
        padded_short.extend_from_slice(&2u32.to_be_bytes());
        padded_short.extend_from_slice(&[0, 10, 0, 0]);
        padded_short.extend_from_slice(&[0, 0, 0, 12]);
        assert!(summarize_rtcp(&padded_short).is_none());

        // RFC 5104 §4.3.1.1: FIR FCI entries are 8 bytes each; a 4-byte trailing entry is invalid.
        let mut truncated_fir = vec![0x84, RTCP_PT_PSFB, 0, 3];
        truncated_fir.extend_from_slice(&0x1111_2222u32.to_be_bytes());
        truncated_fir.extend_from_slice(&0u32.to_be_bytes());
        truncated_fir.extend_from_slice(&0x5555_6666u32.to_be_bytes());
        assert!(summarize_rtcp(&truncated_fir).is_none());
    }
}
