/// Detects ISO BMFF media whose media data precedes its index.
/// Such files cannot play progressively; the recipient must download them whole.
pub(super) struct Mp4Layout {
    header: [u8; 16],
    filled: usize,
    skip: u64,
    phase: Phase,
    data_before_index: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    /// Only padding may precede the box that identifies the file as BMFF;
    /// anything else is another format and keeps its sidecar.
    Prefix,
    Scanning,
    Done,
}

impl Mp4Layout {
    pub(super) fn new() -> Self {
        Self {
            header: [0; 16],
            filled: 0,
            skip: 0,
            phase: Phase::Prefix,
            data_before_index: false,
        }
    }

    pub(super) fn automatic_sidecar(&self) -> bool {
        !self.data_before_index
    }

    pub(super) fn decided(&self) -> bool {
        self.phase == Phase::Done
    }

    pub(super) fn feed(&mut self, mut data: &[u8]) {
        while self.phase != Phase::Done && !data.is_empty() {
            if self.skip > 0 {
                let n = usize::try_from(self.skip)
                    .unwrap_or(usize::MAX)
                    .min(data.len());
                self.skip -= n as u64;
                data = &data[n..];
                continue;
            }
            // `filled` past 8 means an extended-size header is in flight;
            // the size is only read once this box's bytes are buffered.
            let needed = if self.filled < 8 { 8 } else { 16 };
            let n = (needed - self.filled).min(data.len());
            self.header[self.filled..self.filled + n].copy_from_slice(&data[..n]);
            self.filled += n;
            data = &data[n..];
            if self.filled < needed {
                break;
            }
            let size32 = u32::from_be_bytes(self.header[..4].try_into().unwrap_or([0; 4]));
            if size32 == 1 && self.filled < 16 {
                continue;
            }
            self.on_box(size32);
        }
    }

    fn on_box(&mut self, size32: u32) {
        let kind = &self.header[4..8];
        // `None` extends to the end of the file, so no later box can follow.
        let size = match size32 {
            0 => None,
            1 => Some(u64::from_be_bytes(
                self.header[8..16].try_into().unwrap_or([0; 8]),
            )),
            _ => Some(u64::from(size32)),
        };
        let header_len = self.filled as u64;
        self.filled = 0;
        if size.is_some_and(|size| size < header_len) {
            self.phase = Phase::Done;
            return;
        }
        let empty = size == Some(header_len);
        match kind {
            // A header-only index or media box carries nothing, so the
            // first non-empty one of the pair decides the layout.
            b"moov" if !empty => self.phase = Phase::Done,
            b"mdat" if !empty => {
                self.data_before_index = true;
                self.phase = Phase::Done;
            }
            b"ftyp" | b"styp" => self.phase = Phase::Scanning,
            b"free" | b"skip" | b"wide" | b"pnot" | b"moov" | b"mdat" => {}
            _ if self.phase == Phase::Scanning => {}
            _ => {
                self.phase = Phase::Done;
                return;
            }
        }
        match size {
            Some(size) => self.skip = size - header_len,
            None => self.phase = Phase::Done,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::{MediaKey, MediaType};
    use crate::upload::*;
    use std::io::Cursor;

    fn extended_atom(kind: &[u8; 4], len: usize) -> Vec<u8> {
        let mut out = 1u32.to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(&((len + 16) as u64).to_be_bytes());
        out.resize(len + 16, 0);
        out
    }

    fn atom(kind: &[u8; 4], len: usize) -> Vec<u8> {
        let mut out = ((len + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.resize(len + 8, 0);
        out
    }

    #[test]
    fn omits_automatic_sidecar_when_mp4_index_follows_media() {
        let key = MediaKey::from_bytes([4; 32]);
        let extended_free = extended_atom(b"free", 4);

        for len in [8, 70_000] {
            let tail_index = [
                atom(b"ftyp", 8),
                extended_free.clone(),
                atom(b"mdat", len),
                atom(b"moov", 8),
            ]
            .concat();
            let head_index = [atom(b"ftyp", 8), atom(b"moov", 8), atom(b"mdat", len)].concat();
            for media in [MediaType::Video, MediaType::Gif, MediaType::Audio] {
                let buffered =
                    encrypt_media_with_key_and_sidecar(&tail_index, media, Some(&key), None)
                        .unwrap();
                let forced =
                    encrypt_media_with_key_and_sidecar(&tail_index, media, Some(&key), Some(true))
                        .unwrap();
                assert!(buffered.streaming_sidecar.is_none());
                assert!(forced.streaming_sidecar.is_some());
                assert_eq!(buffered.data_to_upload, forced.data_to_upload);

                let owned =
                    encrypt_media_owned(tail_index.clone(), media, Some(&key), None).unwrap();
                assert!(owned.streaming_sidecar.is_none());
                assert_eq!(owned.data_to_upload, buffered.data_to_upload);

                let mut encrypted = Vec::new();
                let streamed = encrypt_media_streaming_with_key(
                    Cursor::new(&tail_index),
                    &mut encrypted,
                    media,
                    Some(&key),
                    None,
                )
                .unwrap();
                assert!(streamed.streaming_sidecar.is_none());
                assert_eq!(encrypted, buffered.data_to_upload);

                for (data, choice) in [(&tail_index, Some(true)), (&head_index, None)] {
                    let enc = encrypt_media_with_key_and_sidecar(data, media, Some(&key), choice)
                        .unwrap();
                    assert!(enc.streaming_sidecar.is_some());
                    let streamed = encrypt_media_streaming_with_key(
                        Cursor::new(data),
                        Vec::new(),
                        media,
                        Some(&key),
                        choice,
                    )
                    .unwrap();
                    assert_eq!(streamed.streaming_sidecar, enc.streaming_sidecar);
                }
            }
            for chunk in [1, 3, 7, 8, 15, 16, 31] {
                let mut layout = Mp4Layout::new();
                for part in tail_index.chunks(chunk) {
                    layout.feed(part);
                }
                assert!(!layout.automatic_sidecar(), "chunk size {chunk}");
            }
        }
    }

    #[test]
    fn retains_automatic_sidecar_for_other_or_incomplete_media() {
        let ftyp = atom(b"ftyp", 8);
        let mdat = atom(b"mdat", 8);
        let mut zero = vec![0, 0, 0, 0];
        zero.extend_from_slice(b"free");
        let mut short = 4u32.to_be_bytes().to_vec();
        short.extend_from_slice(b"free");
        let cases = [
            Vec::new(),
            b"OggS.....".to_vec(),
            [
                ftyp.clone(),
                atom(b"mdat", 0),
                atom(b"moov", 8),
                mdat.clone(),
            ]
            .concat(),
            [
                ftyp.clone(),
                extended_atom(b"mdat", 0),
                atom(b"moov", 8),
                mdat.clone(),
            ]
            .concat(),
            [ftyp.clone(), atom(b"moov", 8), mdat.clone()].concat(),
            [ftyp.clone(), zero, mdat.clone()].concat(),
            [ftyp.clone(), short, mdat].concat(),
            [ftyp.clone(), vec![0, 0, 0, 1, b'f', b'r', b'e', b'e']].concat(),
            [ftyp, vec![0, 0, 0]].concat(),
        ];
        for data in cases {
            let mut layout = Mp4Layout::new();
            layout.feed(&data);
            assert!(layout.automatic_sidecar(), "{data:?}");
            let enc = encrypt_media(&data, MediaType::Video).unwrap();
            assert!(enc.streaming_sidecar.is_some());
        }
    }

    #[test]
    fn padding_and_legacy_prefixes_do_not_hide_a_late_index() {
        let ftyp = atom(b"ftyp", 8);
        let moov = atom(b"moov", 8);
        let mdat = atom(b"mdat", 8);
        let omit = [
            [atom(b"free", 4), ftyp.clone(), mdat.clone(), moov.clone()].concat(),
            [atom(b"wide", 0), mdat.clone(), moov.clone()].concat(),
            [
                atom(b"skip", 4),
                atom(b"pnot", 4),
                mdat.clone(),
                moov.clone(),
            ]
            .concat(),
            // Legacy files may carry no `ftyp` at all.
            [mdat.clone(), moov.clone()].concat(),
            [ftyp.clone(), atom(b"moov", 0), mdat.clone(), moov.clone()].concat(),
            [ftyp.clone(), atom(b"mdat", 0), mdat.clone(), moov.clone()].concat(),
        ];
        for data in omit {
            for chunk in [1, 3, 8, 16, usize::MAX] {
                let mut layout = Mp4Layout::new();
                for part in data.chunks(chunk.min(data.len())) {
                    layout.feed(part);
                }
                assert!(!layout.automatic_sidecar(), "chunk {chunk}: {data:?}");
            }
        }
        let retain = [
            [atom(b"free", 4), b"OggS....".to_vec()].concat(),
            [moov, mdat].concat(),
        ];
        for data in retain {
            let mut layout = Mp4Layout::new();
            layout.feed(&data);
            assert!(layout.automatic_sidecar(), "{data:?}");
        }
    }
}
