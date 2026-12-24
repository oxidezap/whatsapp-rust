//! WebP format utilities.

/// Detects animated WebP by parsing RIFF/VP8X headers.
pub fn is_animated(data: &[u8]) -> bool {
    // Minimum: RIFF(4) + size(4) + WEBP(4) + chunk header(8) = 20
    if data.len() < 20 {
        return false;
    }
    if &data[0..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return false;
    }

    let riff_size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    // RIFF payload starts at offset 8 and must cover at least "WEBP" (4) + one chunk header (8).
    if riff_size < 12 {
        return false;
    }
    let Some(riff_end) = 8usize.checked_add(riff_size) else {
        return false;
    };
    if riff_end > data.len() {
        return false;
    }

    let mut offset = 12usize;
    while riff_end.saturating_sub(offset) >= 8 {
        let fourcc = &data[offset..offset + 4];
        let chunk_size = u32::from_le_bytes([
            data[offset + 4],
            data[offset + 5],
            data[offset + 6],
            data[offset + 7],
        ]) as usize;

        let payload_start = offset + 8;
        let Some(payload_end) = payload_start.checked_add(chunk_size) else {
            return false;
        };
        if payload_end > riff_end {
            return false;
        }

        if fourcc == b"VP8X" {
            if chunk_size != 10 {
                return false;
            }
            if data[payload_start] & 0x02 != 0 {
                return true;
            }
        } else if (fourcc == b"ANIM" && chunk_size == 6) || (fourcc == b"ANMF" && chunk_size >= 16)
        {
            return true;
        }

        // Odd-sized RIFF chunks are followed by a single padding byte.
        offset = match payload_end.checked_add(chunk_size & 1) {
            Some(next) => next,
            None => break,
        };
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_webp_vp8x(flags: u8) -> Vec<u8> {
        let mut buf = Vec::new();
        // RIFF header
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&0u32.to_le_bytes()); // placeholder file size
        buf.extend_from_slice(b"WEBP");
        // VP8X chunk
        buf.extend_from_slice(b"VP8X");
        buf.extend_from_slice(&10u32.to_le_bytes()); // chunk size
        buf.push(flags);
        buf.extend_from_slice(&[0u8; 9]); // rest of VP8X payload
        // Fix RIFF size
        let riff_size = (buf.len() - 8) as u32;
        buf[4..8].copy_from_slice(&riff_size.to_le_bytes());
        buf
    }

    #[test]
    fn static_webp() {
        let data = make_webp_vp8x(0x00);
        assert!(!is_animated(&data));
    }

    #[test]
    fn animated_webp_via_flag() {
        let data = make_webp_vp8x(0x02);
        assert!(is_animated(&data));
    }

    #[test]
    fn animated_webp_via_anim_chunk() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(b"WEBP");
        // VP8X without animation flag
        buf.extend_from_slice(b"VP8X");
        buf.extend_from_slice(&10u32.to_le_bytes());
        buf.extend_from_slice(&[0u8; 10]);
        // ANIM chunk
        buf.extend_from_slice(b"ANIM");
        buf.extend_from_slice(&6u32.to_le_bytes());
        buf.extend_from_slice(&[0u8; 6]);
        let riff_size = (buf.len() - 8) as u32;
        buf[4..8].copy_from_slice(&riff_size.to_le_bytes());

        assert!(is_animated(&buf));
    }

    #[test]
    fn too_short() {
        assert!(!is_animated(&[0; 10]));
    }

    #[test]
    fn not_webp() {
        assert!(!is_animated(b"NOT A WEBP FILE AT ALL!!"));
    }

    #[test]
    fn rejects_truncated_riff_container() {
        let mut data = make_webp_vp8x(0x02);
        // Claim RIFF payload is larger than the buffer.
        let oversized = (data.len() as u32) + 10;
        data[4..8].copy_from_slice(&oversized.to_le_bytes());
        assert!(!is_animated(&data));
    }

    #[test]
    fn ignores_trailing_chunks_past_riff_size() {
        // Valid static WebP followed by trailing bytes containing an ANIM chunk
        // outside the RIFF container length.
        let mut data = make_webp_vp8x(0x00);
        data.extend_from_slice(b"ANIM");
        data.extend_from_slice(&6u32.to_le_bytes());
        data.extend_from_slice(&[0u8; 6]);
        assert!(!is_animated(&data));
    }

    #[test]
    fn rejects_truncated_and_oversized_vp8x_chunk() {
        // VP8X claiming 10 bytes when only 1 payload byte is present.
        let mut truncated = Vec::new();
        truncated.extend_from_slice(b"RIFF");
        truncated.extend_from_slice(&13u32.to_le_bytes());
        truncated.extend_from_slice(b"WEBP");
        truncated.extend_from_slice(b"VP8X");
        truncated.extend_from_slice(&10u32.to_le_bytes());
        truncated.push(0x02);
        assert!(!is_animated(&truncated));

        // VP8X with non-spec payload size (!= 10).
        let mut oversized = Vec::new();
        oversized.extend_from_slice(b"RIFF");
        oversized.extend_from_slice(&24u32.to_le_bytes());
        oversized.extend_from_slice(b"WEBP");
        oversized.extend_from_slice(b"VP8X");
        oversized.extend_from_slice(&12u32.to_le_bytes());
        oversized.push(0x02);
        oversized.extend_from_slice(&[0u8; 11]);
        assert!(!is_animated(&oversized));
    }

    #[test]
    fn rejects_truncated_or_malformed_anim_and_anmf_chunks() {
        // ANIM with chunk_size = 0 (spec requires 6 bytes).
        let mut empty_anim = Vec::new();
        empty_anim.extend_from_slice(b"RIFF");
        empty_anim.extend_from_slice(&12u32.to_le_bytes());
        empty_anim.extend_from_slice(b"WEBP");
        empty_anim.extend_from_slice(b"ANIM");
        empty_anim.extend_from_slice(&0u32.to_le_bytes());
        assert!(!is_animated(&empty_anim));

        // ANIM whose declared payload extends past riff_end.
        let mut truncated_anim = Vec::new();
        truncated_anim.extend_from_slice(b"RIFF");
        truncated_anim.extend_from_slice(&14u32.to_le_bytes());
        truncated_anim.extend_from_slice(b"WEBP");
        truncated_anim.extend_from_slice(b"ANIM");
        truncated_anim.extend_from_slice(&6u32.to_le_bytes());
        truncated_anim.extend_from_slice(&[0u8; 2]);
        assert!(!is_animated(&truncated_anim));

        // ANMF with payload shorter than the 16-byte ANMF header.
        let mut short_anmf = Vec::new();
        short_anmf.extend_from_slice(b"RIFF");
        short_anmf.extend_from_slice(&20u32.to_le_bytes());
        short_anmf.extend_from_slice(b"WEBP");
        short_anmf.extend_from_slice(b"ANMF");
        short_anmf.extend_from_slice(&8u32.to_le_bytes());
        short_anmf.extend_from_slice(&[0u8; 8]);
        assert!(!is_animated(&short_anmf));

        // Valid ANMF chunk (>= 16 bytes) inside RIFF bounds is recognized.
        let mut valid_anmf = Vec::new();
        valid_anmf.extend_from_slice(b"RIFF");
        valid_anmf.extend_from_slice(&28u32.to_le_bytes());
        valid_anmf.extend_from_slice(b"WEBP");
        valid_anmf.extend_from_slice(b"ANMF");
        valid_anmf.extend_from_slice(&16u32.to_le_bytes());
        valid_anmf.extend_from_slice(&[0u8; 16]);
        assert!(is_animated(&valid_anmf));
    }

    #[test]
    fn handles_odd_sized_chunk_padding_before_anim() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(b"WEBP");
        // Odd-sized metadata chunk (5 bytes + 1 pad byte).
        buf.extend_from_slice(b"ICCP");
        buf.extend_from_slice(&5u32.to_le_bytes());
        buf.extend_from_slice(&[1, 2, 3, 4, 5, 0]);
        // Valid ANIM chunk following the padded chunk.
        buf.extend_from_slice(b"ANIM");
        buf.extend_from_slice(&6u32.to_le_bytes());
        buf.extend_from_slice(&[0u8; 6]);
        let riff_size = (buf.len() - 8) as u32;
        buf[4..8].copy_from_slice(&riff_size.to_le_bytes());
        assert!(is_animated(&buf));
    }

    #[test]
    fn rejects_invalid_riff_size_and_overflowing_chunk_size() {
        let mut tiny_riff = make_webp_vp8x(0x02);
        tiny_riff[4..8].copy_from_slice(&4u32.to_le_bytes());
        assert!(!is_animated(&tiny_riff));

        let mut max_riff = make_webp_vp8x(0x02);
        max_riff[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(!is_animated(&max_riff));

        let mut max_chunk = make_webp_vp8x(0x02);
        max_chunk[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(!is_animated(&max_chunk));
    }
}
