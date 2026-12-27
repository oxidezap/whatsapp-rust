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
    let want_sidecar = sidecar.unwrap_or_else(|| media_type_uses_sidecar(media_type));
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
mod tests {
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
                    let actual =
                        encrypt_media_owned(input, media_type, Some(&key), sidecar).unwrap();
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
                encrypt_media_with_key_and_sidecar(&data, MediaType::Video, Some(&key), None)
                    .unwrap();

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
            let enc = encrypt_media_with_key_and_sidecar(&data, MediaType::Audio, Some(&key), None)
                .unwrap();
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
        let plaintext = include_bytes!("testdata/sidecar_video.mp4");
        let key = MediaKey::from_bytes(
            hex::decode("d1d39eebc97518074a7264e257ddc35198566974a46bc44005ed969cf521ad02")
                .unwrap()
                .try_into()
                .unwrap(),
        );
        let enc = encrypt_media_with_key_and_sidecar(plaintext, MediaType::Video, Some(&key), None)
            .unwrap();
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
}
