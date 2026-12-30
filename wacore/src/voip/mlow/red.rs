//! MLow RED ("SplitRed") depacketization: the OUTERMOST wire layer of a WhatsApp MLow RTP audio
//! payload.
//!
//! **The payload type selects this, not the redundancy level.** The shipped client applies the
//! wrapper to everything it sends on the `mlow-red-1` payload type, and a redundancy level of zero
//! still gets one: a single `0x00` marker byte and then the frame. Only a payload arriving on the
//! bare MLow payload type is unwrapped, and applying this to one would misread its TOC (whose high
//! bit is set) as a redundant block header.
//!
//! The engine keys off the payload type for exactly that reason; the level is a bitrate decision,
//! not a framing one, and treating it as framing means a zero-redundancy stream on the RED payload
//! type loses its first byte to the TOC.
//!
//! On-wire (N = redundancy): `[ red_hdr[0..N] (2B each) ][ main_marker (1B) ][ red_payloads ][ main_payload ]`.
//! `red_hdr[i]`: byte0 = `0x80 | (time_code & 0x7f)`, byte1 = payload size. `main_marker`: high bit
//! clear, low 7 bits = main time offset. It is not RFC 2198: no block carries a payload type, and
//! every block is decoded by the codec the payload type already selected.

#[derive(Debug, PartialEq, Eq)]
pub(super) struct MainFrame<'a> {
    pub data: &'a [u8],
    pub time_code: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RedError {
    PktSizeZero,
    RedundantTooShort,
    MainTooShort,
}

/// Both receive paths consume only the main frame. Track the bytes claimed
/// by redundant headers without allocating a list of unused blocks.
pub(super) fn depack_split_red(mut packet: &[u8]) -> Result<MainFrame<'_>, RedError> {
    let mut skip = 0;
    loop {
        let (&marker, rest) = packet.split_first().ok_or(RedError::PktSizeZero)?;
        if marker < 0x80 {
            let data = rest
                .get(skip..)
                .filter(|s| !s.is_empty())
                .ok_or(RedError::MainTooShort)?;
            return Ok(MainFrame {
                data,
                time_code: marker,
            });
        }
        let (&size, rest) = rest.split_first().ok_or(RedError::RedundantTooShort)?;
        if usize::from(size) >= rest.len().saturating_sub(skip) {
            return Err(RedError::RedundantTooShort);
        }
        skip += usize::from(size);
        packet = rest;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_follows_all_redundant_blocks() {
        for headers in [
            &[][..],
            &[0x85, 3],
            &[0x85, 1, 0x80, 2],
            &[0x80, 0, 0x80, 3],
        ] {
            let mut packet = headers.to_vec();
            packet.push(7);
            if !headers.is_empty() {
                packet.extend([0xaa, 0xbb, 0xcc]);
            }
            assert_eq!(depack_split_red(&packet), Err(RedError::MainTooShort));
            packet.extend([0x50, 0x11, 0x22]);
            let main = depack_split_red(&packet).unwrap();
            assert_eq!(main.time_code, 7);
            assert_eq!(main.data, &[0x50, 0x11, 0x22]);
        }
    }

    #[test]
    fn malformed_headers_cannot_claim_the_main_frame() {
        assert_eq!(depack_split_red(&[]), Err(RedError::PktSizeZero));
        for payload in [&[0x80][..], &[0x90, 1, 2], &[0x80, 2, 0x80, 2, 0, 1, 2]] {
            assert_eq!(depack_split_red(payload), Err(RedError::RedundantTooShort));
        }
    }
}
