use super::*;
use crate::download::DownloadUtils;
use std::io::Cursor;

#[test]
fn owned_media_matches_borrowed_and_reuses_sized_buffer() {
    let key = MediaKey::from_bytes([7; 32]);
    for len in [0, 1, 15, 16, 17, 127, 128, 129, 65_519, 65_520, 131_075] {
        let plaintext = payload(len, 3);
        for (media_type, sidecar) in [
            (MediaType::Video, None),
            (MediaType::Video, Some(false)),
            (MediaType::Image, None),
            (MediaType::Image, Some(true)),
        ] {
            let expected =
                encrypt_media_with_key_and_sidecar(&plaintext, media_type, Some(&key), sidecar)
                    .unwrap();
            let upload_len = encrypted_len(len);
            for capacity in [len, upload_len, upload_len + 4096] {
                let mut input = Vec::with_capacity(capacity);
                input.extend_from_slice(&plaintext);
                let fits_without_resize = input.capacity() == upload_len;
                let ptr = input.as_ptr();
                let actual = encrypt_media_owned(input, media_type, Some(&key), sidecar).unwrap();
                assert_eq!(actual.data_to_upload, expected.data_to_upload);
                assert_eq!(actual.media_key, expected.media_key);
                assert_eq!(actual.file_sha256, expected.file_sha256);
                assert_eq!(actual.file_enc_sha256, expected.file_enc_sha256);
                assert_eq!(actual.streaming_sidecar, expected.streaming_sidecar);
                if fits_without_resize {
                    assert_eq!(actual.data_to_upload.as_ptr(), ptr);
                }
            }
        }
    }
}

#[test]
fn encrypted_len_matches_encryptor_output() {
    // Tie the helper to the real encryptor across block boundaries (incl. the
    // aligned case, where PKCS#7 appends a full padding block) so a change to
    // the padding/MAC can't silently desync `encrypted_len` from reality.
    for &n in &[0usize, 1, 15, 16, 17, 31, 32, 100, 4096, 59383] {
        let enc = encrypt_media(&vec![0xABu8; n], MediaType::Image).unwrap();
        assert_eq!(
            enc.data_to_upload.len(),
            encrypted_len(n),
            "encrypted_len mismatch for plaintext_len={n}"
        );
    }
}

#[test]
fn bytes_upload_source_reads_from_offset() {
    let data = bytes::Bytes::from(vec![1u8, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(UploadSource::len(&data), 8);
    assert!(!UploadSource::is_empty(&data));

    let mut reader = data.reader_from(3).unwrap();
    let mut out = Vec::new();
    reader.read_to_end(&mut out).unwrap();
    assert_eq!(out, vec![4, 5, 6, 7, 8]);

    // Offset at/past the end yields an empty read (mirrors the Arc impl).
    let mut past = data.reader_from(100).unwrap();
    let mut empty = Vec::new();
    past.read_to_end(&mut empty).unwrap();
    assert!(empty.is_empty());
}

#[test]
fn bytes_upload_source_matches_arc_slice() {
    // The two in-memory UploadSource impls must stream identical bytes.
    let raw = vec![7u8; 1000];
    let as_bytes = bytes::Bytes::from(raw.clone());
    let as_arc: std::sync::Arc<[u8]> = std::sync::Arc::from(raw.into_boxed_slice());
    assert_eq!(UploadSource::len(&as_bytes), UploadSource::len(&as_arc));
    let mut a = Vec::new();
    let mut b = Vec::new();
    as_bytes
        .reader_from(0)
        .unwrap()
        .read_to_end(&mut a)
        .unwrap();
    as_arc.reader_from(0).unwrap().read_to_end(&mut b).unwrap();
    assert_eq!(a, b);
}

#[test]
fn roundtrip_decrypt_stream() {
    let msg = b"Roundtrip encryption test payload.";
    let enc = encrypt_media(msg, MediaType::Image).expect("encrypt");
    let plain = DownloadUtils::decrypt_stream(
        Cursor::new(enc.data_to_upload),
        enc.media_key.as_bytes(),
        MediaType::Image,
    )
    .expect("decrypt");
    assert_eq!(plain, msg);
}

#[test]
fn streaming_roundtrip() {
    let msg = b"Streaming encryption roundtrip test with enough data to span multiple blocks.";
    let mut encrypted = Vec::new();
    let info = encrypt_media_streaming(
        Cursor::new(msg.as_slice()),
        &mut encrypted,
        MediaType::Image,
    )
    .expect("encrypt");

    assert_eq!(info.file_length, msg.len() as u64);

    let decrypted = DownloadUtils::decrypt_stream(
        Cursor::new(encrypted),
        info.media_key.as_bytes(),
        MediaType::Image,
    )
    .expect("decrypt");
    assert_eq!(decrypted, msg);
}

#[test]
fn streaming_matches_buffered() {
    let msg = vec![0xABu8; 8192 * 3 + 7];
    let mut encrypted = Vec::new();
    let info = encrypt_media_streaming(
        Cursor::new(msg.as_slice()),
        &mut encrypted,
        MediaType::Video,
    )
    .expect("encrypt");

    let expected_sha256 = {
        let mut h = CryptographicHash::new("SHA-256").unwrap();
        h.update(&msg);
        h.finalize_sha256_array().unwrap()
    };
    assert_eq!(info.file_sha256, FileSha256::from_bytes(expected_sha256));

    let actual_enc_sha256 = {
        let mut h = CryptographicHash::new("SHA-256").unwrap();
        h.update(&encrypted);
        h.finalize_sha256_array().unwrap()
    };
    assert_eq!(
        info.file_enc_sha256,
        FileEncSha256::from_bytes(actual_enc_sha256)
    );

    let decrypted = DownloadUtils::decrypt_stream(
        Cursor::new(encrypted),
        info.media_key.as_bytes(),
        MediaType::Video,
    )
    .expect("decrypt");
    assert_eq!(decrypted, msg);
}

#[test]
fn streaming_empty_input() {
    let mut encrypted = Vec::new();
    let info = encrypt_media_streaming(
        Cursor::new(Vec::<u8>::new()),
        &mut encrypted,
        MediaType::Document,
    )
    .expect("encrypt");

    assert_eq!(info.file_length, 0);
    assert_eq!(encrypted.len(), 16 + 10);

    let decrypted = DownloadUtils::decrypt_stream(
        Cursor::new(encrypted),
        info.media_key.as_bytes(),
        MediaType::Document,
    )
    .expect("decrypt");
    assert!(decrypted.is_empty());
}

#[test]
fn streaming_exact_block_boundary() {
    let msg = vec![0x42u8; 16];
    let mut encrypted = Vec::new();
    let info = encrypt_media_streaming(
        Cursor::new(msg.as_slice()),
        &mut encrypted,
        MediaType::Audio,
    )
    .expect("encrypt");

    assert_eq!(encrypted.len(), 32 + 10);

    let decrypted = DownloadUtils::decrypt_stream(
        Cursor::new(encrypted),
        info.media_key.as_bytes(),
        MediaType::Audio,
    )
    .expect("decrypt");
    assert_eq!(decrypted, msg);
}

#[test]
fn media_encryptor_chunk_api() {
    let msg = b"Test the chunk-based MediaEncryptor API directly.";
    let mut enc = MediaEncryptor::new(MediaType::Image).unwrap();

    let mut all_encrypted = Vec::new();
    for chunk in msg.chunks(7) {
        enc.update(chunk, &mut all_encrypted);
    }
    let info = enc.finalize(&mut all_encrypted).unwrap();

    assert_eq!(info.file_length, msg.len() as u64);

    let decrypted = DownloadUtils::decrypt_stream(
        Cursor::new(all_encrypted),
        info.media_key.as_bytes(),
        MediaType::Image,
    )
    .expect("decrypt");
    assert_eq!(decrypted, msg.as_slice());
}

#[test]
fn media_encryptor_single_byte_chunks() {
    let msg = b"One byte at a time to stress the remainder logic.";
    let mut enc = MediaEncryptor::new(MediaType::Document).unwrap();

    let mut all_encrypted = Vec::new();
    for &byte in msg.iter() {
        enc.update(&[byte], &mut all_encrypted);
    }
    let info = enc.finalize(&mut all_encrypted).unwrap();

    assert_eq!(info.file_length, msg.len() as u64);

    let decrypted = DownloadUtils::decrypt_stream(
        Cursor::new(all_encrypted),
        info.media_key.as_bytes(),
        MediaType::Document,
    )
    .expect("decrypt");
    assert_eq!(decrypted, msg.as_slice());
}

#[test]
fn media_encryptor_large_single_chunk() {
    let msg = vec![0xCDu8; 1024 * 1024]; // 1MB in one call
    let mut enc = MediaEncryptor::new(MediaType::Video).unwrap();

    let mut all_encrypted = Vec::new();
    enc.update(&msg, &mut all_encrypted);
    let info = enc.finalize(&mut all_encrypted).unwrap();

    assert_eq!(info.file_length, msg.len() as u64);

    let decrypted = DownloadUtils::decrypt_stream(
        Cursor::new(all_encrypted),
        info.media_key.as_bytes(),
        MediaType::Video,
    )
    .expect("decrypt");
    assert_eq!(decrypted, msg);
}

// ---- streaming/buffer parity & sidecar ----

/// Deterministic pseudo-random payload (no `rand` needed; reproducible).
fn payload(len: usize, seed: u8) -> Vec<u8> {
    let mut v = Vec::with_capacity(len);
    let mut x = seed;
    for i in 0..len {
        x = x.wrapping_mul(31).wrapping_add(i as u8).wrapping_add(7);
        v.push(x);
    }
    v
}

/// One-shot truncated HMAC, used by the reference implementations below.
/// The accumulator itself keeps a single running HMAC instead.
fn hmac_sha256_trunc10(
    mac_key: &[u8],
    data: &[u8],
) -> Result<[u8; SIDECAR_MAC_LEN], MediaEncryptionError> {
    let mut hmac = CryptographicMac::new("HmacSha256", mac_key)?;
    hmac.update(data);
    let full = hmac.finalize_sha256_array()?;
    let mut out = [0u8; SIDECAR_MAC_LEN];
    out.copy_from_slice(&full[..SIDECAR_MAC_LEN]);
    Ok(out)
}

/// Independent ("naive") reimplementation of the sidecar straight from the
/// full encrypted blob, used to pin the incremental accumulator's behaviour:
/// window `k` is the 16 bytes before `k * 64 KiB` (the IV for the first)
/// followed by up to 64 KiB of the blob.
fn naive_sidecar(enc_full: &[u8], keys: &(MediaIv, MediaMacKey)) -> Vec<u8> {
    let (iv, mac_key) = keys;
    let stream = [&iv.as_bytes()[..], enc_full].concat();
    let mut out = Vec::new();
    for start in (0..enc_full.len()).step_by(SIDECAR_CHUNK) {
        let end = (start + SIDECAR_OVERLAP + SIDECAR_CHUNK).min(stream.len());
        out.extend_from_slice(
            &hmac_sha256_trunc10(mac_key.as_bytes(), &stream[start..end]).unwrap(),
        );
    }
    out
}

fn sidecar_keys(media_key: &[u8; 32], media_type: MediaType) -> (MediaIv, MediaMacKey) {
    let keys = DownloadUtils::get_media_keys(media_key, media_type).unwrap();
    (keys.iv, keys.mac_key)
}

/// A `Write` that records how many calls it received.
#[derive(Default)]
struct CountingWriter {
    writes: usize,
    bytes: Vec<u8>,
}

impl Write for CountingWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.writes += 1;
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn streaming_encrypt_writes_whole_runs_not_single_blocks() {
    // Pins the write batching: an unbuffered writer (a `File`) pays one
    // syscall per write, so a 16-byte-per-block loop would be ~64k writes
    // here — and `ENCRYPT_BATCH` is deliberately far smaller than a flush,
    // so a run must cover many crypto batches.
    let data = payload(1024 * 1024, 0x2D);
    let mut writer = CountingWriter::default();
    let info = encrypt_media_streaming_with_key(
        Cursor::new(data.as_slice()),
        &mut writer,
        MediaType::Image,
        Some(&MediaKey::from_bytes([0x6Bu8; 32])),
        None,
    )
    .unwrap();

    assert_eq!(writer.bytes.len(), encrypted_len(data.len()));
    assert_eq!(info.file_length, data.len() as u64);
    // One flush per `WRITE_FLUSH`, plus the final tail and the MAC.
    let max_writes = writer.bytes.len().div_ceil(WRITE_FLUSH) + 2;
    assert!(
        writer.writes <= max_writes,
        "expected at most {max_writes} batched writes, got {}",
        writer.writes
    );
}

#[test]
fn interleaved_output_modes_concatenate_in_call_order() {
    // Every call must deliver all of its own ciphertext before returning. A
    // call that staged a sub-run tail for later would strand those bytes
    // behind whatever the *next* destination receives, and no concatenation
    // of the destinations could reproduce the stream. The cuts straddle a
    // flush so each writer call ends mid-run, where a tail would be held.
    let key = MediaKey::from_bytes([0x5Du8; 32]);
    let data = payload(3 * WRITE_FLUSH + 777, 0x3E);
    let cuts = [WRITE_FLUSH + 300, 2 * WRITE_FLUSH + 91, 3 * WRITE_FLUSH + 5];

    let mut enc = MediaEncryptor::with_key(key, MediaType::Document).unwrap();
    // Vec -> writer -> Vec -> writer, each call with its own destination.
    let mut first = Vec::new();
    enc.update(&data[..cuts[0]], &mut first);
    let mut second = Vec::new();
    enc.update_to_writer(&data[cuts[0]..cuts[1]], &mut second)
        .unwrap();
    let mut third = Vec::new();
    enc.update(&data[cuts[1]..cuts[2]], &mut third);
    let mut fourth = Vec::new();
    enc.update_to_writer(&data[cuts[2]..], &mut fourth).unwrap();
    let mut last = Vec::new();
    enc.finalize(&mut last).unwrap();

    let blob: Vec<u8> = [first, second, third, fourth, last].concat();

    let expected = encrypt_media_with_key(&data, MediaType::Document, Some(&key)).unwrap();
    assert_eq!(
        blob, expected.data_to_upload,
        "ciphertext must be identical"
    );

    let plain =
        DownloadUtils::decrypt_stream(Cursor::new(&blob), key.as_bytes(), MediaType::Document)
            .unwrap();
    assert_eq!(plain, data, "the blob must still decrypt");
}

#[test]
fn streaming_and_buffered_are_byte_identical() {
    // Same key + same media type must produce identical ciphertext, hashes,
    // and sidecar across the buffered and streaming paths.
    let key = MediaKey::from_bytes([7u8; 32]);
    for &len in &[0usize, 1, 15, 16, 17, 8192 * 3 + 5, 200_000] {
        let data = payload(len, len as u8);
        let buffered =
            encrypt_media_with_key_and_sidecar(&data, MediaType::Video, Some(&key), None).unwrap();

        let mut streamed_blob = Vec::new();
        let info = encrypt_media_streaming_with_key(
            Cursor::new(data.as_slice()),
            &mut streamed_blob,
            MediaType::Video,
            Some(&key),
            None,
        )
        .unwrap();

        assert_eq!(
            buffered.data_to_upload, streamed_blob,
            "ciphertext (len {len})"
        );
        assert_eq!(
            buffered.file_sha256, info.file_sha256,
            "file_sha256 (len {len})"
        );
        assert_eq!(
            buffered.file_enc_sha256, info.file_enc_sha256,
            "file_enc_sha256 (len {len})"
        );
        assert_eq!(
            buffered.streaming_sidecar, info.streaming_sidecar,
            "sidecar (len {len})"
        );
        assert!(buffered.streaming_sidecar.is_some(), "video has a sidecar");
    }
}

#[test]
fn sidecar_matches_naive_reference() {
    // Cross every 64 KiB boundary: just below, exactly at, and just above
    // one and two windows of *ciphertext*.
    let key = MediaKey::from_bytes([0x33u8; 32]);
    let keys = sidecar_keys(key.as_bytes(), MediaType::Audio);
    for &len in &[
        0usize,
        10,
        SIDECAR_CHUNK - 32,
        SIDECAR_CHUNK - BLOCK - 1,
        SIDECAR_CHUNK - BLOCK,
        SIDECAR_CHUNK,
        SIDECAR_CHUNK + 16,
        SIDECAR_CHUNK + 64,
        2 * SIDECAR_CHUNK,
        2 * SIDECAR_CHUNK + 100,
        3 * SIDECAR_CHUNK + 7,
    ] {
        let data = payload(len, 0x5A);
        let enc =
            encrypt_media_with_key_and_sidecar(&data, MediaType::Audio, Some(&key), None).unwrap();
        let sidecar = enc.streaming_sidecar.expect("audio sidecar");
        let expected = naive_sidecar(&enc.data_to_upload, &keys);
        assert_eq!(
            sidecar,
            StreamingSidecar::from_vec(expected),
            "sidecar mismatch for plaintext len {len}"
        );
        assert_eq!(
            sidecar.len() % SIDECAR_MAC_LEN,
            0,
            "sidecar must be a whole number of 10-byte entries"
        );
    }
}

#[test]
fn sidecar_first_entry_is_hmac_of_first_window() {
    // Direct, hand-rolled check: the IV, then the first 64 KiB of ciphertext.
    let key = MediaKey::from_bytes([0x91u8; 32]);
    let (iv, mac_key) = sidecar_keys(key.as_bytes(), MediaType::Video);
    let data = payload(3 * SIDECAR_CHUNK, 0x11);
    let enc =
        encrypt_media_with_key_and_sidecar(&data, MediaType::Video, Some(&key), None).unwrap();
    let sidecar = enc.streaming_sidecar.unwrap();

    let first = hmac_sha256_trunc10(
        mac_key.as_bytes(),
        &[&iv.as_bytes()[..], &enc.data_to_upload[..SIDECAR_CHUNK]].concat(),
    )
    .unwrap();
    assert_eq!(&sidecar.as_slice()[..SIDECAR_MAC_LEN], &first[..]);
}

/// A video sent by the WhatsApp Android app (a generated test pattern, two
/// sidecar windows), with the media key, sidecar and encrypted-file hash its
/// message carried. Encrypting it again under that key must reproduce the
/// app's upload and its sidecar byte for byte.
#[test]
fn sidecar_matches_whatsapp_android_upload() {
    let plaintext = include_bytes!("../testdata/sidecar_video.mp4");
    let key = MediaKey::from_bytes(
        hex::decode("d1d39eebc97518074a7264e257ddc35198566974a46bc44005ed969cf521ad02")
            .unwrap()
            .try_into()
            .unwrap(),
    );
    let enc =
        encrypt_media_with_key_and_sidecar(plaintext, MediaType::Video, Some(&key), None).unwrap();
    assert_eq!(
        hex::encode(enc.file_enc_sha256.as_bytes()),
        "1c14854d0ba34453698e36b4bab4a640c48946eca9227f4cdbadfbbef76a8d9f"
    );
    assert_eq!(
        enc.streaming_sidecar.map(hex::encode).as_deref(),
        Some("5800fb974aeaaaac7e839f24450998506f05cfe0")
    );
}

#[test]
fn sidecar_independent_of_input_chunking() {
    // Feeding the encryptor in odd-sized pieces must not change the sidecar.
    let key = MediaKey::from_bytes([0x44u8; 32]);
    let data = payload(2 * SIDECAR_CHUNK + 123, 0x77);

    let oneshot =
        encrypt_media_with_key_and_sidecar(&data, MediaType::Video, Some(&key), None).unwrap();

    let mut enc = MediaEncryptor::with_key_and_sidecar(
        MediaKey::from_bytes([0x44u8; 32]),
        MediaType::Video,
        true,
    )
    .unwrap();
    let mut blob = Vec::new();
    for chunk in data.chunks(7) {
        enc.update(chunk, &mut blob);
    }
    let info = enc.finalize(&mut blob).unwrap();

    assert_eq!(oneshot.data_to_upload, blob);
    assert_eq!(oneshot.streaming_sidecar, info.streaming_sidecar);
}

#[test]
fn sidecar_only_for_audio_and_video_by_default() {
    let key = MediaKey::from_bytes([1u8; 32]);
    for mt in [
        MediaType::Audio,
        MediaType::Ptt,
        MediaType::Video,
        MediaType::Gif,
    ] {
        let enc = encrypt_media_with_key(&payload(1000, 1), mt, Some(&key)).unwrap();
        assert!(
            enc.streaming_sidecar.is_some(),
            "{mt:?} should have a sidecar"
        );
    }
    for mt in [MediaType::Image, MediaType::Document, MediaType::Sticker] {
        let enc = encrypt_media_with_key(&payload(1000, 1), mt, Some(&key)).unwrap();
        assert!(
            enc.streaming_sidecar.is_none(),
            "{mt:?} should have no sidecar"
        );
    }
}

#[test]
fn sidecar_override_forces_and_inhibits() {
    let key = MediaKey::from_bytes([2u8; 32]);
    // Force a sidecar on an image.
    let forced = encrypt_media_with_key_and_sidecar(
        &payload(1000, 2),
        MediaType::Image,
        Some(&key),
        Some(true),
    )
    .unwrap();
    assert!(forced.streaming_sidecar.is_some());
    // Inhibit a sidecar on a video.
    let inhibited = encrypt_media_with_key_and_sidecar(
        &payload(1000, 2),
        MediaType::Video,
        Some(&key),
        Some(false),
    )
    .unwrap();
    assert!(inhibited.streaming_sidecar.is_none());
}

#[test]
fn discarding_sidecar_mid_stream_keeps_ciphertext() {
    let key = MediaKey::from_bytes([9u8; 32]);
    let plaintext = payload(70_000, 5);

    let mut enc = MediaEncryptor::with_key_and_sidecar(key, MediaType::Video, true).unwrap();
    let mut out = Vec::new();
    enc.update(&plaintext[..1000], &mut out);
    enc.discard_sidecar();
    enc.update(&plaintext[1000..], &mut out);
    let info = enc.finalize(&mut out).unwrap();
    assert!(info.streaming_sidecar.is_none());

    let expected =
        encrypt_media_with_key_and_sidecar(&plaintext, MediaType::Video, Some(&key), Some(false))
            .unwrap();
    assert_eq!(out, expected.data_to_upload);
}
