/// Detects ISO BMFF media whose media data precedes its index.
/// Such files cannot play progressively; the recipient must download them whole.
pub(super) struct Mp4Layout {
    header: [u8; 16],
    filled: usize,
    skip: u64,
    first: bool,
    done: bool,
    data_before_index: bool,
}

impl Mp4Layout {
    pub(super) fn new() -> Self {
        Self {
            header: [0; 16],
            filled: 0,
            skip: 0,
            first: true,
            done: false,
            data_before_index: false,
        }
    }

    pub(super) fn automatic_sidecar(&self) -> bool {
        !self.data_before_index
    }

    pub(super) fn feed(&mut self, mut data: &[u8]) {
        while !self.done && !data.is_empty() {
            if self.skip > 0 {
                let n = usize::try_from(self.skip)
                    .unwrap_or(usize::MAX)
                    .min(data.len());
                self.skip -= n as u64;
                data = &data[n..];
                continue;
            }
            let size32 = u32::from_be_bytes([
                self.header[0],
                self.header[1],
                self.header[2],
                self.header[3],
            ]);
            let needed = if self.filled >= 8 && size32 == 1 {
                16
            } else {
                8
            };
            let n = (needed - self.filled).min(data.len());
            self.header[self.filled..self.filled + n].copy_from_slice(&data[..n]);
            self.filled += n;
            data = &data[n..];
            if self.filled < needed {
                break;
            }
            let kind = [
                self.header[4],
                self.header[5],
                self.header[6],
                self.header[7],
            ];
            if (self.first && &kind != b"ftyp") || &kind == b"moov" {
                self.done = true;
                break;
            }
            let size32 = u32::from_be_bytes([
                self.header[0],
                self.header[1],
                self.header[2],
                self.header[3],
            ]);
            if size32 == 1 && self.filled < 16 {
                continue;
            }
            if &kind == b"mdat" {
                self.data_before_index = true;
                self.done = true;
                break;
            }
            let size = if size32 == 1 {
                let mut large = [0; 8];
                large.copy_from_slice(&self.header[8..16]);
                u64::from_be_bytes(large)
            } else {
                u64::from(size32)
            };
            if size < self.filled as u64 {
                // Zero extends to the end of the file; other short sizes are malformed.
                self.done = true;
                break;
            }
            self.skip = size - self.filled as u64;
            self.filled = 0;
            self.first = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::{MediaKey, MediaType};
    use crate::upload::*;
    use std::io::Cursor;

    fn atom(kind: &[u8; 4], len: usize) -> Vec<u8> {
        let mut out = ((len + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.resize(len + 8, 0);
        out
    }

    #[test]
    fn omits_automatic_sidecar_when_mp4_index_follows_media() {
        let key = MediaKey::from_bytes([4; 32]);
        let mut extended_free = 1u32.to_be_bytes().to_vec();
        extended_free.extend_from_slice(b"free");
        extended_free.extend_from_slice(&20u64.to_be_bytes());
        extended_free.extend_from_slice(&[0; 4]);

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
            [mdat.clone(), atom(b"moov", 8)].concat(),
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
}
