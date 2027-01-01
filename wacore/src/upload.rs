use crate::download::{
    DownloadUtils, FileEncSha256, FileSha256, MediaIv, MediaKey, MediaMacKey, MediaType,
};
use crate::libsignal::crypto::{CryptographicHash, CryptographicMac};
use crate::types::byte_roles::StreamingSidecar;
use aes::Aes256;
use aes::cipher::{Block, BlockModeEncrypt, KeyIvInit};
use rand::RngExt;
use rand::rng;
use std::borrow::Cow;
use std::io::{Read, Write};

mod mp4_layout;

/// Errors that can occur during media encryption.
#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum MediaEncryptionError {
    #[error("cryptographic MAC/hash error: {0}")]
    Crypto(#[from] crate::libsignal::crypto::Error),
    #[error("media key derivation error: {0}")]
    KeyDerivation(#[from] crate::download::MediaDecryptionError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl std::fmt::Debug for MediaEncryptionError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

const BLOCK: usize = 16;
/// Length of the truncated HMAC-SHA256 appended to the ciphertext.
const MEDIA_MAC_LEN: usize = 10;

/// How many bytes of ciphertext are produced before the MAC, the ciphertext
/// hash and the sidecar are each touched once.
///
/// Driving them one 16-byte AES block at a time cost ~6.25M calls per 100 MiB,
/// each one entering a block-buffer state machine for a fraction of its 64-byte
/// compression block. Batching amortises that away — but only up to a point:
/// the batch is written by AES-CBC and then read back twice (HMAC, SHA-256), so
/// a batch that outgrows L1 turns those re-reads into cache misses. Measured on
/// `media_benchmark`, throughput peaks between 32 and 128 bytes and falls off
/// steadily above ~256; 128 is inside the plateau and is exactly two SHA-256
/// compression blocks, so no consumer has to buffer a partial one.
///
/// Delivery to a `Write` destination wants the opposite (one syscall per many
/// KiB) and is batched separately, at [`WRITE_FLUSH`].
const ENCRYPT_BATCH: usize = 128;

/// How much ciphertext accumulates before it is handed to a `Write` destination.
///
/// A `write_all` on an unbuffered `File` is a syscall, so the writer wants far
/// larger runs than [`ENCRYPT_BATCH`] does. Matches the read chunk of
/// [`encrypt_media_streaming`], so a streaming encrypt trades one read syscall
/// for one write syscall.
const WRITE_FLUSH: usize = 8 * 1024;

/// Streaming sidecar chunk size: one HMAC per 64 KiB of ciphertext.
const SIDECAR_CHUNK: usize = 64 * 1024;
/// Each sidecar entry is a 10-byte truncated HMAC-SHA256.
const SIDECAR_MAC_LEN: usize = 10;
/// Each sidecar window opens with the 16 bytes (one AES block) before it, the
/// IV for the first, so a window carries the CBC chaining block it decrypts from.
const SIDECAR_OVERLAP: usize = 16;

pub struct EncryptedMedia {
    pub data_to_upload: Vec<u8>,
    pub media_key: MediaKey,
    pub file_sha256: FileSha256,
    pub file_enc_sha256: FileEncSha256,
    /// Per-64-KiB HMAC table for progressive playback/seek (audio/video only).
    pub streaming_sidecar: Option<StreamingSidecar>,
}

pub struct EncryptedMediaInfo {
    pub media_key: MediaKey,
    pub file_sha256: FileSha256,
    pub file_enc_sha256: FileEncSha256,
    pub file_length: u64,
    /// Per-64-KiB HMAC table for progressive playback/seek (audio/video only).
    pub streaming_sidecar: Option<StreamingSidecar>,
}

// The typed trio is layout-identical to the three `[u8; 32]` fields it
// replaced, on every target: compare against the raw-array layout instead
// of hard-coding sizes that depend on pointer width and `u64` alignment.
const _: () = {
    #[allow(dead_code)]
    struct RawEncryptedMedia {
        _data_to_upload: Vec<u8>,
        _media_key: [u8; 32],
        _file_sha256: [u8; 32],
        _file_enc_sha256: [u8; 32],
        _streaming_sidecar: Option<Vec<u8>>,
    }
    #[allow(dead_code)]
    struct RawEncryptedMediaInfo {
        _media_key: [u8; 32],
        _file_sha256: [u8; 32],
        _file_enc_sha256: [u8; 32],
        _file_length: u64,
        _streaming_sidecar: Option<Vec<u8>>,
    }
    assert!(size_of::<EncryptedMedia>() == size_of::<RawEncryptedMedia>());
    assert!(align_of::<EncryptedMedia>() == align_of::<RawEncryptedMedia>());
    assert!(size_of::<EncryptedMediaInfo>() == size_of::<RawEncryptedMediaInfo>());
    assert!(align_of::<EncryptedMediaInfo>() == align_of::<RawEncryptedMediaInfo>());
};

/// Chunk-based AES-256-CBC media encryptor.
///
/// Processes plaintext incrementally without requiring sync `Read`, enabling
/// use with async streams, network sources, or any chunk-at-a-time producer.
///
/// Two output modes (zero duplicated crypto logic):
/// - `update()` / `finalize()` — append to a `Vec<u8>`, encrypted in place in
///   its tail so the ciphertext is written exactly once
/// - `update_to_writer()` / `finalize_to_writer()` — write out in whole
///   flush-sized runs, holding at most one run at a time
///
/// Every call delivers all of its own ciphertext to the destination it was
/// given before returning, so the modes may be interleaved: concatenating the
/// destinations in call order reproduces the stream. Handing two calls the
/// *same* `Vec` with a writer call between them does not — the writer's bytes
/// belong between them, and no concatenation of the two destinations can put
/// them there. Give each call its own destination if you interleave.
#[must_use = "call finalize() or finalize_to_writer() to complete encryption"]
pub struct MediaEncryptor {
    /// Owns both the AES key schedule and the CBC chaining block, so a batch
    /// runs through the mode's own loop with the chaining state in a register
    /// instead of being re-read from `self` once per 16 bytes.
    cbc: cbc::Encryptor<Aes256>,
    hmac: CryptographicMac,
    sha256_plain: CryptographicHash,
    sha256_enc: CryptographicHash,
    /// Partial plaintext that didn't fill a complete AES block (≤15 bytes).
    remainder: Vec<u8>,
    /// Staging buffer for the writer output mode, which has no destination
    /// buffer of its own. Holds ciphertext awaiting a flush (<[`WRITE_FLUSH`]
    /// plus one batch) and is empty between calls; it lives on the encryptor
    /// only so a streaming encrypt allocates it once for the whole file rather
    /// than once per chunk.
    scratch: Vec<u8>,
    media_key: MediaKey,
    file_length: u64,
    /// Present when a streaming sidecar is being accumulated over the ciphertext.
    sidecar: Option<SidecarAccumulator>,
}

impl MediaEncryptor {
    /// Initialize with a random media key (no streaming sidecar).
    pub fn new(media_type: MediaType) -> Result<Self, MediaEncryptionError> {
        Self::new_with_sidecar(media_type, false)
    }

    /// Initialize with a random media key, optionally accumulating a streaming sidecar.
    pub fn new_with_sidecar(
        media_type: MediaType,
        sidecar: bool,
    ) -> Result<Self, MediaEncryptionError> {
        let mut media_key = [0u8; 32];
        rng().fill(&mut media_key);
        Self::with_key_and_sidecar(MediaKey::from_bytes(media_key), media_type, sidecar)
    }

    /// Initialize with a caller-supplied key (no streaming sidecar). The key must
    /// be 32 cryptographically random bytes; reusing keys breaks confidentiality.
    pub fn with_key(
        media_key: MediaKey,
        media_type: MediaType,
    ) -> Result<Self, MediaEncryptionError> {
        Self::with_key_and_sidecar(media_key, media_type, false)
    }

    /// Initialize with a caller-supplied key, optionally accumulating a streaming
    /// sidecar (one truncated HMAC per 64 KiB of ciphertext, for audio/video).
    pub fn with_key_and_sidecar(
        media_key: MediaKey,
        media_type: MediaType,
        sidecar: bool,
    ) -> Result<Self, MediaEncryptionError> {
        let keys = DownloadUtils::get_media_keys(media_key.as_bytes(), media_type)?;
        let mut hmac = CryptographicMac::new("HmacSha256", keys.mac_key.as_bytes())?;
        hmac.update(keys.iv.as_bytes());

        Ok(Self {
            cbc: cbc::Encryptor::<Aes256>::new(
                &keys.cipher_key.into_bytes().into(),
                &keys.iv.into_bytes().into(),
            ),
            hmac,
            sha256_plain: CryptographicHash::new("SHA-256")?,
            sha256_enc: CryptographicHash::new("SHA-256")?,
            remainder: Vec::with_capacity(BLOCK),
            scratch: Vec::new(),
            media_key,
            file_length: 0,
            sidecar: sidecar.then(|| SidecarAccumulator::new(keys.mac_key, keys.iv)),
        })
    }

    /// Stop accumulating the streaming sidecar; the ciphertext, hashes and
    /// MAC are unaffected.
    fn discard_sidecar(&mut self) {
        self.sidecar = None;
    }

    /// Feed plaintext, append encrypted blocks to `out`.
    pub fn update(&mut self, plaintext: &[u8], out: &mut Vec<u8>) {
        self.feed(plaintext, out, &mut keep_in_place)
            .expect("a Vec destination performs no I/O");
    }

    /// Feed plaintext, writing its ciphertext to `writer` in whole flush-sized
    /// runs. Everything this call produces reaches `writer` before it returns.
    ///
    /// On error the encryptor state is unspecified — discard it.
    pub fn update_to_writer<W: Write>(
        &mut self,
        plaintext: &[u8],
        writer: &mut W,
    ) -> std::io::Result<()> {
        let mut scratch = std::mem::take(&mut self.scratch);
        let result = self
            .feed(plaintext, &mut scratch, &mut |staging, _start| {
                flush_full(staging, writer)
            })
            .and_then(|()| flush_rest(&mut scratch, writer));
        self.scratch = scratch;
        result
    }

    /// PKCS7 pad + 10-byte MAC. Appends final bytes to `out`.
    pub fn finalize(self, out: &mut Vec<u8>) -> Result<EncryptedMediaInfo, MediaEncryptionError> {
        self.finalize_buffer(out, false)
    }

    fn finalize_buffer(
        mut self,
        out: &mut Vec<u8>,
        single_window_sidecar: bool,
    ) -> Result<EncryptedMediaInfo, MediaEncryptionError> {
        self.pad_and_encrypt(out, &mut keep_in_place)
            .expect("a Vec destination performs no I/O");
        self.append_mac(out, single_window_sidecar)
    }

    fn append_mac(
        mut self,
        out: &mut Vec<u8>,
        single_window_sidecar: bool,
    ) -> Result<EncryptedMediaInfo, MediaEncryptionError> {
        // For one window, the file MAC and sidecar share IV + ciphertext.
        // The sidecar alone also hashes the appended file MAC.
        let sidecar = single_window_sidecar.then(|| self.hmac.clone());
        let mac = self.compute_mac()?;
        out.extend_from_slice(&mac);
        let mut info = self.finish_hashes(&mac)?;
        if let Some(mut sidecar) = sidecar {
            sidecar.update(&mac);
            info.streaming_sidecar = Some(StreamingSidecar::from_vec(
                sidecar.finalize_sha256_array()?[..SIDECAR_MAC_LEN].to_vec(),
            ));
        }
        Ok(info)
    }

    /// PKCS7 pad + 10-byte MAC. Writes the last of the ciphertext to `writer`.
    pub fn finalize_to_writer<W: Write>(
        mut self,
        writer: &mut W,
    ) -> Result<EncryptedMediaInfo, MediaEncryptionError> {
        let mut scratch = std::mem::take(&mut self.scratch);
        self.pad_and_encrypt(&mut scratch, &mut |staging, _start| {
            flush_full(staging, writer)
        })?;
        flush_rest(&mut scratch, writer)?;

        let mac = self.compute_mac()?;
        writer.write_all(&mac)?;
        self.finish_hashes(&mac)
    }

    /// Hash plaintext, then encrypt complete blocks directly from the input
    /// without copying everything into `remainder` first. Only the trailing
    /// partial block (≤15 bytes) is buffered.
    fn feed(
        &mut self,
        plaintext: &[u8],
        staging: &mut Vec<u8>,
        deliver: &mut Deliver<'_>,
    ) -> std::io::Result<()> {
        self.sha256_plain.update(plaintext);
        self.file_length += plaintext.len() as u64;

        // If there's leftover from the previous call, try to complete a block.
        let input = if !self.remainder.is_empty() {
            let need = BLOCK - self.remainder.len();
            if plaintext.len() < need {
                // Not enough to complete a block — just buffer.
                self.remainder.extend_from_slice(plaintext);
                return Ok(());
            }
            // Complete the partial block from remainder + head of plaintext.
            self.remainder.extend_from_slice(&plaintext[..need]);
            let completed = std::mem::take(&mut self.remainder);
            self.encrypt_batches(&completed, staging, deliver)?;
            &plaintext[need..]
        } else {
            plaintext
        };

        // Process full blocks directly from input (no copy).
        let full = (input.len() / BLOCK) * BLOCK;
        if full > 0 {
            self.encrypt_batches(&input[..full], staging, deliver)?;
        }

        // Buffer the leftover tail.
        let tail = &input[full..];
        if !tail.is_empty() {
            self.remainder.extend_from_slice(tail);
        }
        Ok(())
    }

    /// Encrypt one or more complete blocks from `data` in [`ENCRYPT_BATCH`]-sized
    /// runs, staging each run at the end of `staging` and handing it to `deliver`.
    ///
    /// The MAC, ciphertext hash, sidecar and destination each see one contiguous
    /// slice per batch instead of one 16-byte array per block.
    fn encrypt_batches(
        &mut self,
        data: &[u8],
        staging: &mut Vec<u8>,
        deliver: &mut Deliver<'_>,
    ) -> std::io::Result<()> {
        debug_assert!(data.len().is_multiple_of(BLOCK));
        // `ENCRYPT_BATCH` is a multiple of BLOCK, so every batch stays aligned.
        for batch in data.chunks(ENCRYPT_BATCH) {
            let start = staging.len();
            staging.extend_from_slice(batch);
            self.encrypt_batch_in_place(&mut staging[start..]);
            deliver(staging, start)?;
        }
        Ok(())
    }

    fn encrypt_batch_in_place(&mut self, batch: &mut [u8]) {
        cbc_encrypt_blocks(&mut self.cbc, batch);
        self.hmac.update(batch);
        self.sha256_enc.update(batch);
        if let Some(sidecar) = &mut self.sidecar {
            sidecar.push(batch);
        }
    }

    fn pad_and_encrypt(
        &mut self,
        staging: &mut Vec<u8>,
        deliver: &mut Deliver<'_>,
    ) -> std::io::Result<()> {
        let pad_len = BLOCK - (self.remainder.len() % BLOCK);
        self.remainder
            .extend(std::iter::repeat_n(pad_len as u8, pad_len));
        let rem = std::mem::take(&mut self.remainder);
        self.encrypt_batches(&rem, staging, deliver)
    }

    fn compute_mac(&mut self) -> Result<[u8; 10], MediaEncryptionError> {
        let mac_full = self.hmac.finalize_sha256_array()?;
        let mut mac = [0u8; 10];
        mac.copy_from_slice(&mac_full[..10]);
        Ok(mac)
    }

    fn finish_hashes(mut self, mac: &[u8; 10]) -> Result<EncryptedMediaInfo, MediaEncryptionError> {
        self.sha256_enc.update(mac);
        // The sidecar covers the whole uploaded blob (ciphertext + trailing MAC),
        // so feed the MAC before sealing it.
        let streaming_sidecar = match self.sidecar.take() {
            Some(mut sc) => {
                sc.push(mac);
                Some(StreamingSidecar::from_vec(sc.finish()?))
            }
            None => None,
        };
        Ok(EncryptedMediaInfo {
            media_key: self.media_key,
            file_sha256: FileSha256::from_bytes(self.sha256_plain.finalize_sha256_array()?),
            file_enc_sha256: FileEncSha256::from_bytes(self.sha256_enc.finalize_sha256_array()?),
            file_length: self.file_length,
            streaming_sidecar,
        })
    }
}

/// Hands one encrypted batch, `staging[start..]`, to its destination.
///
/// Both output modes stage a batch at the end of a `Vec` and encrypt it there,
/// so the ciphertext is written exactly once. `update`/`finalize` pass the
/// caller's destination `Vec` and [`keep_in_place`], leaving the batch where it
/// already belongs; `update_to_writer`/`finalize_to_writer` pass the encryptor's
/// scratch buffer and [`flush_full`], which drains it a [`WRITE_FLUSH`] run at
/// a time; the call then flushes whatever tail is left before returning.
type Deliver<'a> = dyn FnMut(&mut Vec<u8>, usize) -> std::io::Result<()> + 'a;

/// The [`Deliver`] of a `Vec` destination: the batch is already in it.
fn keep_in_place(_staging: &mut Vec<u8>, _start: usize) -> std::io::Result<()> {
    Ok(())
}

/// The [`Deliver`] of a writer destination: hand the writer one whole
/// [`WRITE_FLUSH`]-sized run at a time, so a single large `update_to_writer`
/// still writes in bounded runs and never stages the whole input.
fn flush_full<W: Write>(staging: &mut Vec<u8>, writer: &mut W) -> std::io::Result<()> {
    if staging.len() >= WRITE_FLUSH {
        writer.write_all(staging)?;
        staging.clear();
    }
    Ok(())
}

/// Write the sub-run tail a call ends on, so nothing is staged across calls.
fn flush_rest<W: Write>(staging: &mut Vec<u8>, writer: &mut W) -> std::io::Result<()> {
    if !staging.is_empty() {
        writer.write_all(staging)?;
        staging.clear();
    }
    Ok(())
}

/// Encrypt `buf` — a whole number of AES blocks — in place, advancing the CBC
/// chaining state held by `cbc`. Kept out of `MediaEncryptor` so the batch loop
/// can hold the scratch buffer and the cipher borrowed at once.
fn cbc_encrypt_blocks(cbc: &mut cbc::Encryptor<Aes256>, buf: &mut [u8]) {
    let (blocks, rest) = Block::<Aes256>::slice_as_chunks_mut(buf);
    debug_assert!(rest.is_empty(), "batches are whole AES blocks");
    cbc.encrypt_blocks(blocks);
}

/// Accumulates a WhatsApp streaming sidecar: one 10-byte truncated HMAC-SHA256
/// per 64 KiB of the uploaded blob (ciphertext + trailing MAC). Each window is
/// prefixed with the 16 bytes that precede it, the IV for the first, so a reader
/// that seeks to a window has the CBC chaining block it needs to decrypt it.
/// Fed incrementally with the encrypted blocks (and the trailing MAC) so it never
/// holds the whole file.
///
/// Ciphertext is hashed straight into a running HMAC rather than staged in a
/// 64 KiB window buffer: the only state a window boundary needs from its
/// predecessor is its last 16 bytes, which are cheap to carry on their own. The
/// HMAC is `finalize_reset`-ed per window, so the key schedule is derived once
/// for the whole file instead of once per 64 KiB.
struct SidecarAccumulator {
    /// Running HMAC over the window currently being consumed.
    mac: CryptographicMac,
    /// The last [`SIDECAR_OVERLAP`] bytes pushed: what the next window opens with.
    overlap: [u8; SIDECAR_OVERLAP],
    /// Concatenated 10-byte HMACs produced so far.
    result: Vec<u8>,
    /// Blob bytes hashed into the current window, excluding its 16-byte prefix.
    in_window: usize,
    /// First HMAC finalization error, surfaced by `finish`.
    err: Option<MediaEncryptionError>,
}

impl SidecarAccumulator {
    fn new(mac_key: MediaMacKey, iv: MediaIv) -> Self {
        // `CryptographicMac::new` only fails on an unknown algorithm name.
        let mut mac = CryptographicMac::new("HmacSha256", mac_key.as_bytes())
            .expect("HmacSha256 is a known MAC algorithm");
        mac.update(iv.as_bytes());
        Self {
            mac,
            overlap: iv.into_bytes(),
            result: Vec::new(),
            in_window: 0,
            err: None,
        }
    }

    fn push(&mut self, data: &[u8]) {
        let mut src = 0;
        while src < data.len() {
            let take = (SIDECAR_CHUNK - self.in_window).min(data.len() - src);
            let slice = &data[src..src + take];
            self.mac.update(slice);
            self.remember_overlap(slice);
            self.in_window += take;
            src += take;
            if self.in_window == SIDECAR_CHUNK {
                self.flush();
            }
        }
    }

    /// Keep the trailing [`SIDECAR_OVERLAP`] bytes of the stream in a rolling
    /// buffer, shifting in at most 16 bytes per call.
    fn remember_overlap(&mut self, slice: &[u8]) {
        let take = slice.len().min(SIDECAR_OVERLAP);
        self.overlap.copy_within(take.., 0);
        self.overlap[SIDECAR_OVERLAP - take..].copy_from_slice(&slice[slice.len() - take..]);
    }

    /// Emit the HMAC of the current window, then seed the (reset) HMAC with the
    /// window's last 16 bytes, which open the next one.
    fn flush(&mut self) {
        // A blob that ends on a window boundary has no partial window to seal.
        if self.in_window == 0 {
            return;
        }
        match self.mac.finalize_sha256_array() {
            Ok(full) => self.result.extend_from_slice(&full[..SIDECAR_MAC_LEN]),
            Err(e) => {
                self.err.get_or_insert(MediaEncryptionError::Crypto(e));
            }
        }
        self.in_window = 0;
        self.mac.update(&self.overlap);
    }

    fn finish(mut self) -> Result<Vec<u8>, MediaEncryptionError> {
        self.flush();
        match self.err {
            Some(e) => Err(e),
            None => Ok(self.result),
        }
    }
}

/// Audio and video are the only media types that benefit from a streaming
/// sidecar (progressive playback/seek); images/documents are fetched whole.
fn media_type_uses_sidecar(media_type: MediaType) -> bool {
    matches!(
        media_type,
        MediaType::Audio | MediaType::Ptt | MediaType::Video | MediaType::Gif
    )
}

/// A re-readable source of already-encrypted upload bytes.
///
/// The upload path may read the body more than once (host failover, auth
/// refresh) and from an arbitrary offset (server-driven resume), so a single
/// consumable `Read` is not enough. Implementors decide where the ciphertext
/// lives — this crate never creates temporary files.
///
/// An in-memory implementation is provided for `Arc<[u8]>`. For a disk-staged
/// body, implement this over your own handle, e.g.:
///
/// ```ignore
/// struct FileSource { path: PathBuf, len: u64 }
/// impl UploadSource for FileSource {
///     fn len(&self) -> u64 { self.len }
///     fn reader_from(&self, offset: u64) -> std::io::Result<Box<dyn Read + Send>> {
///         let mut f = std::fs::File::open(&self.path)?;
///         f.seek(std::io::SeekFrom::Start(offset))?;
///         Ok(Box::new(f))
///     }
/// }
/// ```
pub trait UploadSource: Send + Sync {
    /// Total length of the encrypted blob in bytes.
    fn len(&self) -> u64;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A reader positioned at `offset`. Called once per upload attempt.
    fn reader_from(&self, offset: u64) -> std::io::Result<Box<dyn Read + Send>>;
}

impl UploadSource for std::sync::Arc<[u8]> {
    fn len(&self) -> u64 {
        (**self).len() as u64
    }

    fn reader_from(&self, offset: u64) -> std::io::Result<Box<dyn Read + Send>> {
        let mut cursor = std::io::Cursor::new(std::sync::Arc::clone(self));
        cursor.set_position(offset.min(self.len()));
        Ok(Box::new(cursor))
    }
}

/// O(1) to construct from an owned `Vec<u8>` (`Bytes::from(vec)` adopts the
/// buffer), unlike `Arc::<[u8]>::from(vec.into_boxed_slice())` which copies the
/// whole ciphertext into a fresh refcounted allocation. Prefer this when the
/// encrypted blob was produced into a `Vec` (e.g. by [`encrypt_media_streaming`]).
impl UploadSource for bytes::Bytes {
    fn len(&self) -> u64 {
        (**self).len() as u64
    }

    fn reader_from(&self, offset: u64) -> std::io::Result<Box<dyn Read + Send>> {
        let mut cursor = std::io::Cursor::new(self.clone());
        cursor.set_position(offset.min((**self).len() as u64));
        Ok(Box::new(cursor))
    }
}

/// The exact size, in bytes, of the encrypted blob that [`encrypt_media`] /
/// [`encrypt_media_streaming`] produce for a `plaintext_len`-byte input.
///
/// WhatsApp media encryption is AES-256-CBC with PKCS#7 padding followed by a
/// 10-byte truncated HMAC-SHA256. PKCS#7 always appends between 1 and 16 bytes —
/// a *full* block when the input is already 16-byte aligned — so the ciphertext
/// is `plaintext_len` rounded **up** to the next 16-byte boundary, plus 10.
///
/// Use it to size the destination buffer exactly so a `Vec` neither grows during
/// [`encrypt_media_streaming`]'s per-block writes nor shrink-reallocates when
/// wrapped as an [`UploadSource`] — the encrypted blob is the single biggest
/// allocation in the upload path:
///
/// ```
/// use wacore::upload::{encrypt_media_streaming, encrypted_len};
/// use wacore::download::MediaType;
/// let plaintext = vec![0u8; 1000];
/// let mut ciphertext = Vec::with_capacity(encrypted_len(plaintext.len()));
/// encrypt_media_streaming(&plaintext[..], &mut ciphertext, MediaType::Image).unwrap();
/// assert_eq!(ciphertext.len(), encrypted_len(plaintext.len()));
/// ```
pub const fn encrypted_len(plaintext_len: usize) -> usize {
    (plaintext_len / BLOCK + 1) * BLOCK + MEDIA_MAC_LEN
}

/// Encrypt media streaming with constant memory. A streaming sidecar is
/// generated automatically for audio/video.
pub fn encrypt_media_streaming<R: Read, W: Write>(
    reader: R,
    writer: W,
    media_type: MediaType,
) -> Result<EncryptedMediaInfo, MediaEncryptionError> {
    encrypt_media_streaming_with_key(reader, writer, media_type, None, None)
}

/// Like [`encrypt_media_streaming`] but accepts an optional pre-existing key and
/// an explicit sidecar override (`None` = automatic, by media type).
pub fn encrypt_media_streaming_with_key<R: Read, W: Write>(
    mut reader: R,
    mut writer: W,
    media_type: MediaType,
    media_key: Option<&MediaKey>,
    sidecar: Option<bool>,
) -> Result<EncryptedMediaInfo, MediaEncryptionError> {
    let want_sidecar = sidecar.unwrap_or_else(|| media_type_uses_sidecar(media_type));
    let mut layout = (sidecar.is_none() && want_sidecar).then(mp4_layout::Mp4Layout::new);
    let mut enc = match media_key {
        Some(key) => MediaEncryptor::with_key_and_sidecar(*key, media_type, want_sidecar)?,
        None => MediaEncryptor::new_with_sidecar(media_type, want_sidecar)?,
    };
    let mut buf = [0u8; 8 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let mut decision = None;
        if let Some(layout) = &mut layout {
            layout.feed(&buf[..n]);
            if layout.decided() {
                decision = Some(layout.automatic_sidecar());
            }
        }
        if let Some(automatic_sidecar) = decision {
            layout = None;
            if !automatic_sidecar {
                enc.discard_sidecar();
            }
        }
        enc.update_to_writer(&buf[..n], &mut writer)?;
    }
    let info = enc.finalize_to_writer(&mut writer)?;
    writer.flush()?;
    Ok(info)
}

/// Encrypt media in memory. A streaming sidecar is generated automatically for
/// audio/video.
pub fn encrypt_media(
    plaintext: &[u8],
    media_type: MediaType,
) -> Result<EncryptedMedia, MediaEncryptionError> {
    encrypt_media_with_key(plaintext, media_type, None)
}

/// Like `encrypt_media` but accepts an optional pre-existing key.
pub fn encrypt_media_with_key(
    plaintext: &[u8],
    media_type: MediaType,
    media_key: Option<&MediaKey>,
) -> Result<EncryptedMedia, MediaEncryptionError> {
    encrypt_media_with_key_and_sidecar(plaintext, media_type, media_key, None)
}

/// Like [`encrypt_media_with_key`] but with an explicit sidecar override
/// (`None` = automatic, by media type).
pub fn encrypt_media_with_key_and_sidecar(
    plaintext: &[u8],
    media_type: MediaType,
    media_key: Option<&MediaKey>,
    sidecar: Option<bool>,
) -> Result<EncryptedMedia, MediaEncryptionError> {
    encrypt_buffered(Cow::Borrowed(plaintext), media_type, media_key, sidecar)
}

/// Encrypt an owned media buffer, using its allocation for the upload body.
/// The buffer is resized as needed for PKCS#7 padding and the trailing MAC.
/// The sidecar override follows [`encrypt_media_with_key_and_sidecar`].
pub fn encrypt_media_owned(
    plaintext: Vec<u8>,
    media_type: MediaType,
    media_key: Option<&MediaKey>,
    sidecar: Option<bool>,
) -> Result<EncryptedMedia, MediaEncryptionError> {
    encrypt_buffered(Cow::Owned(plaintext), media_type, media_key, sidecar)
}

fn encrypt_buffered(
    plaintext: Cow<'_, [u8]>,
    media_type: MediaType,
    media_key: Option<&MediaKey>,
    sidecar: Option<bool>,
) -> Result<EncryptedMedia, MediaEncryptionError> {
    let mut want_sidecar = sidecar.unwrap_or_else(|| media_type_uses_sidecar(media_type));
    if sidecar.is_none() && want_sidecar {
        let mut layout = mp4_layout::Mp4Layout::new();
        layout.feed(&plaintext);
        want_sidecar = layout.automatic_sidecar();
    }
    let upload_len = encrypted_len(plaintext.len());
    let single_window_sidecar = want_sidecar && upload_len <= SIDECAR_CHUNK;
    let streaming_sidecar = want_sidecar && !single_window_sidecar;
    let mut enc = match media_key {
        Some(key) => MediaEncryptor::with_key_and_sidecar(*key, media_type, streaming_sidecar)?,
        None => MediaEncryptor::new_with_sidecar(media_type, streaming_sidecar)?,
    };
    let (data_to_upload, info) = match plaintext {
        Cow::Borrowed(plaintext) => {
            let mut out = Vec::with_capacity(upload_len);
            enc.update(plaintext, &mut out);
            let info = enc.finalize_buffer(&mut out, single_window_sidecar)?;
            (out, info)
        }
        Cow::Owned(mut buffer) => {
            let len = buffer.len();
            if buffer.capacity() > upload_len {
                // The HTTP body may outlive encryption across retries.
                buffer.shrink_to(upload_len);
            } else {
                buffer.reserve_exact(upload_len - len);
            }
            enc.sha256_plain.update(&buffer);
            enc.file_length = len as u64;

            let padded_len = upload_len - MEDIA_MAC_LEN;
            buffer.resize(padded_len, (padded_len - len) as u8);
            for batch in buffer.chunks_mut(ENCRYPT_BATCH) {
                enc.encrypt_batch_in_place(batch);
            }
            let info = enc.append_mac(&mut buffer, single_window_sidecar)?;
            (buffer, info)
        }
    };
    Ok(EncryptedMedia {
        data_to_upload,
        media_key: info.media_key,
        file_sha256: info.file_sha256,
        file_enc_sha256: info.file_enc_sha256,
        streaming_sidecar: info.streaming_sidecar,
    })
}

#[cfg(test)]
mod tests;
