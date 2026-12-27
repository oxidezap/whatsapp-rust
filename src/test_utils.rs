use std::sync::Arc;

use crate::Client;
use wacore_binary::{Jid, Node, OwnedNodeRef};

pub(crate) mod crypto {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use wacore::libsignal::crypto::{
        CryptoProviderError, RustCryptoProvider, SymmetricCryptoProvider,
    };

    #[derive(Default)]
    pub(crate) struct CountingCrypto {
        pub encrypts: AtomicUsize,
        pub decrypts: AtomicUsize,
        pub macs: AtomicUsize,
        pub fail_encrypt: AtomicBool,
        pub fail_decrypt: AtomicBool,
        pub fail_mac: AtomicBool,
    }
    impl SymmetricCryptoProvider for CountingCrypto {
        fn aes_256_cbc_encrypt(
            &self,
            key: &[u8; 32],
            iv: &[u8; 16],
            plaintext: &[u8],
            out: &mut Vec<u8>,
        ) -> Result<(), CryptoProviderError> {
            self.encrypts.fetch_add(1, Ordering::Relaxed);
            if self.fail_encrypt.load(Ordering::Relaxed) {
                return Err(CryptoProviderError::BackendFailed);
            }
            RustCryptoProvider.aes_256_cbc_encrypt(key, iv, plaintext, out)
        }
        fn aes_256_cbc_decrypt(
            &self,
            key: &[u8; 32],
            iv: &[u8; 16],
            ciphertext: &[u8],
            out: &mut Vec<u8>,
        ) -> Result<(), CryptoProviderError> {
            self.decrypts.fetch_add(1, Ordering::Relaxed);
            if self.fail_decrypt.load(Ordering::Relaxed) {
                return Err(CryptoProviderError::BackendFailed);
            }
            RustCryptoProvider.aes_256_cbc_decrypt(key, iv, ciphertext, out)
        }
        fn aes_256_cbc_decrypt_in_place(
            &self,
            key: &[u8; 32],
            iv: &[u8; 16],
            buffer: &mut Vec<u8>,
        ) -> Result<(), CryptoProviderError> {
            self.decrypts.fetch_add(1, Ordering::Relaxed);
            if self.fail_decrypt.load(Ordering::Relaxed) {
                return Err(CryptoProviderError::BackendFailed);
            }
            RustCryptoProvider.aes_256_cbc_decrypt_in_place(key, iv, buffer)
        }
        fn hmac_sha256(
            &self,
            key: &[u8],
            parts: &[&[u8]],
        ) -> Result<[u8; 32], CryptoProviderError> {
            self.macs.fetch_add(1, Ordering::Relaxed);
            if self.fail_mac.load(Ordering::Relaxed) {
                return Err(CryptoProviderError::BackendFailed);
            }
            RustCryptoProvider.hmac_sha256(key, parts)
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn default_backend_authenticates_borrowed_chunks_without_payload_copies() {
        struct AesBackend;
        impl SymmetricCryptoProvider for AesBackend {}
        let first = vec![3; 8192];
        let second = vec![4; 65536];
        let expected = wacore::libsignal::crypto::hmac_sha256_two_part(b"key", &first, &second);
        let provider: &dyn SymmetricCryptoProvider = &AesBackend;
        let (heap, actual) = crate::test_alloc::heap_sample(|| {
            provider.hmac_sha256(b"key", &[&first, &[], &second])
        });
        assert_eq!(actual.unwrap(), expected);
        assert_eq!(
            heap.allocations, 0,
            "multipart authentication must not concatenate the payload"
        );
    }
}

#[cfg(test)]
pub(crate) fn adv_test_account() -> &'static wacore::libsignal::protocol::KeyPair {
    static KEY: std::sync::OnceLock<wacore::libsignal::protocol::KeyPair> =
        std::sync::OnceLock::new();
    KEY.get_or_init(|| {
        wacore::libsignal::protocol::KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>())
    })
}

/// Seed the shared test account key at the canonical ADV anchor, including for hosted device JIDs.
#[cfg(test)]
pub(crate) async fn seed_adv_primary(client: &Client, user: &Jid) {
    use wacore::types::jid::JidExt;
    client
        .signal_cache
        .put_identity(
            &wacore::types::jid::adv_account_jid(user).to_protocol_address(),
            adv_test_account().public_key.public_key_bytes(),
        )
        .await;
}

#[cfg(test)]
pub(crate) fn sign_adv_key_index(
    details: Vec<u8>,
) -> wacore::types::byte_roles::SignedKeyIndexBytes {
    let mut signed = waproto::whatsapp::ADVSignedKeyIndexList::default();
    signed.account_signature = Some(
        adv_test_account()
            .private_key
            .calculate_signature(
                &[&[6, 2], details.as_slice()].concat(),
                &mut rand::make_rng::<rand::rngs::StdRng>(),
            )
            .unwrap()
            .to_vec(),
    );
    signed.details = Some(details);
    wacore::types::byte_roles::SignedKeyIndexBytes::from_vec(
        waproto::codec::adv_signed_key_index_list_to_vec(&signed),
    )
}

#[cfg(test)]
pub(crate) async fn signed_device_add(
    client: &Client,
    user: &str,
    device: &wacore::stanza::devices::DeviceElement,
) {
    let (mut device, signed) = signed_device_add_parts(client, user, device).await;
    let signed = match signed {
        Some(signed) => Some(signed),
        None => {
            // Cache-only fixtures seed no durable row for the parts
            // helper to sign against. Persist the cached roster
            // first so the patch applies to the fixture the caller
            // set up instead of acking against an absent record.
            // The second pass also fills the device key index the
            // patch admission check reads.
            if let Some(record) = client.load_device_record(user).await {
                client
                    .persistence_manager
                    .backend()
                    .update_device_list(record)
                    .await
                    .unwrap();
                let (filled, signed) = signed_device_add_parts(client, user, &device).await;
                device = filled;
                signed
            } else {
                None
            }
        }
    };
    client
        .patch_device_add(user, &device, signed.as_ref())
        .await;
}

/// Sign a device-add fixture without publishing it, so a test can
/// assert the registry cache state the patch itself starts from.
/// The durable row is read and rewritten through the backend only:
/// loading or publishing through the client would warm the cache
/// and let the patch pass without its durable fallback.
#[cfg(test)]
pub(crate) async fn signed_device_add_parts(
    client: &Client,
    user: &str,
    device: &wacore::stanza::devices::DeviceElement,
) -> (
    wacore::stanza::devices::DeviceElement,
    Option<wacore::stanza::devices::KeyIndexInfo>,
) {
    seed_adv_primary(client, &device.jid).await;
    let backend = client.persistence_manager.backend();
    let canonical = client.canonical_device_record_key(user).await;
    let keys: Vec<&str> = if canonical.as_str() == user {
        vec![user]
    } else {
        vec![canonical.as_str(), user]
    };
    let rows = backend.get_devices_batch(&keys).await.unwrap();
    let Some(mut record) = rows
        .iter()
        .find(|row| row.user.as_ref() == canonical.as_str())
        .or_else(|| rows.first())
        .cloned()
    else {
        return (device.clone(), None);
    };
    record.edit_devices(|devices| {
        for old in devices {
            if old.device_id() != 0 && old.key_index().is_none() {
                *old = wacore::store::traits::DeviceInfo::new(
                    old.device_id(),
                    Some(u32::from(old.device_id())),
                )
                .with_hosting(old.is_hosted());
            }
        }
    });
    backend.update_device_list(record.clone()).await.unwrap();
    let mut device = device.clone();
    let index = *device.key_index.get_or_insert(u32::from(device.jid.device));
    let mut details = waproto::whatsapp::ADVKeyIndexList::default();
    details.raw_id = record.raw_id.or(Some(1));
    details.timestamp = u64::try_from(record.timestamp).ok();
    details.valid_indexes = record
        .devices
        .iter()
        .filter_map(|old| old.key_index())
        .chain([index])
        .collect();
    details.current_index = details.valid_indexes.iter().copied().max();
    let signed = wacore::stanza::devices::KeyIndexInfo {
        timestamp: record.timestamp,
        signed_bytes: Some(
            sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(&details)).into_vec(),
        ),
    };
    (device, Some(signed))
}

/// Marshal a `Node` into an `Arc<OwnedNodeRef>` for use in tests, through the
/// same unpack step the receive path takes.
pub fn node_to_owned_ref(node: &Node) -> Arc<OwnedNodeRef> {
    let packed = wacore_binary::marshal::marshal(node).expect("marshal should succeed");
    let node_bytes = wacore_binary::util::unpack(&packed).expect("packed payload");
    Arc::new(OwnedNodeRef::new(node_bytes.into_owned()).expect("OwnedNodeRef::new should succeed"))
}

/// Records every [`Event::SentFrame`]
/// it is dispatched, keeping the `Bytes` it arrived with so a test can check the
/// pointer as well as the contents.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct SentFrameRecorder {
    frames: Mutex<Vec<bytes::Bytes>>,
}

#[cfg(test)]
impl SentFrameRecorder {
    pub(crate) fn frames(&self) -> Vec<bytes::Bytes> {
        self.frames.lock().expect("recorded frames mutex").clone()
    }
}

#[cfg(test)]
impl EventHandler for SentFrameRecorder {
    fn handle_event(&self, event: Arc<Event>) {
        if let Event::SentFrame(sent) = &*event {
            self.frames
                .lock()
                .expect("recorded frames mutex")
                .push(sent.plaintext.clone());
        }
    }

    fn interest(&self) -> EventInterest {
        EventInterest::of(&[EventKind::SentFrame])
    }
}

/// Decrypts captured noise frames under the counter each one's position implies,
/// yielding the plaintexts in wire order.
///
/// Takes what [`CapturingMockTransport::sent`] yields: one framed frame per
/// entry, prefix intact, already split out of whatever writes carried them. The
/// length is checked rather than reparsed, so a caller passing raw writes (where
/// one entry can hold several frames) fails here instead of decrypting garbage.
///
/// The counter is the AES-GCM nonce, so this doubles as an order check: a frame
/// read out of position cannot authenticate.
///
/// [`CapturingMockTransport::sent`]: crate::transport::mock::CapturingMockTransport::sent
#[cfg(test)]
pub(crate) fn decrypt_wire_frames(frames: &[bytes::Bytes], key: &[u8; 32]) -> Vec<Vec<u8>> {
    use wacore::framing::FRAME_LENGTH_SIZE;
    use wacore::noise::NoiseCipher;

    let cipher = NoiseCipher::new(key).expect("32-byte key");
    let mut plaintexts = Vec::with_capacity(frames.len());
    for (counter, frame) in frames.iter().enumerate() {
        let mut declared = 0usize;
        for byte in &frame[..FRAME_LENGTH_SIZE] {
            declared = (declared << 8) | *byte as usize;
        }
        assert_eq!(
            declared,
            frame.len() - FRAME_LENGTH_SIZE,
            "expected one frame per entry, as `sent()` yields them"
        );
        let mut body = bytes::BytesMut::from(&frame[FRAME_LENGTH_SIZE..]);
        cipher
            .decrypt_in_place_with_counter(counter as u32, &mut body)
            .expect("each captured frame must decrypt under its own counter");
        plaintexts.push(body.to_vec());
    }
    plaintexts
}

/// The [`crate::request::IqError::ServerError`] an `<iq type="error">` carrying these
/// attributes produces, built by the same parse the receive path runs so a test never
/// states the variant's shape by hand.
pub fn server_error_iq(
    code: u16,
    text: &str,
    error_type: Option<&str>,
    backoff: Option<u32>,
) -> crate::request::IqError {
    use wacore_binary::builder::NodeBuilder;

    let mut error = NodeBuilder::new("error")
        .attr("code", code.to_string())
        .attr("text", text);
    if let Some(error_type) = error_type {
        error = error.attr("type", error_type);
    }
    if let Some(backoff) = backoff {
        error = error.attr("backoff", backoff.to_string());
    }
    let response = node_to_owned_ref(
        &NodeBuilder::new("iq")
            .attr("type", "error")
            .children([error.build()])
            .build(),
    );
    let err = wacore::request::RequestUtils::new("test".to_string())
        .parse_iq_response(response.get())
        .expect_err("an error stanza must not classify as a result");
    crate::request::IqError::from_response(err, &response)
}

pub async fn wait_for_lock_waiter(lock: &Arc<async_lock::Mutex<()>>, baseline: usize) {
    poll_until("a task to reach the contested lock", || {
        Arc::strong_count(lock) > baseline
    })
    .await;
}

/// Polls `cond` until it holds, panicking once a bounded deadline passes.
///
/// A fixed sleep can only be wrong: long enough to be reliable makes the suite
/// slow, short enough to be fast makes it flaky on a loaded CI runner. Polling
/// the real condition is both fast on the happy path and stable under load.
pub async fn poll_until(what: &str, mut cond: impl FnMut() -> bool) {
    const DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);
    const STEP: std::time::Duration = std::time::Duration::from_millis(2);
    // Most waits here are satisfied by letting a sibling task run once, so yield
    // first and only fall back to a timed step for waits that need real elapsed
    // time (and would otherwise burn a core for the whole deadline).
    const YIELDS: u32 = 64;

    // Tokio's clock, not the wall clock: the timed step below is a tokio sleep, so
    // measuring the deadline on the same clock keeps the two in agreement even
    // under `tokio::time::pause()`.
    let started = tokio::time::Instant::now();
    let mut spins = 0u32;
    loop {
        if cond() {
            return;
        }
        assert!(
            started.elapsed() < DEADLINE,
            "timed out after {DEADLINE:?} waiting for {what}",
        );
        if spins < YIELDS {
            spins += 1;
            tokio::task::yield_now().await;
        } else {
            tokio::time::sleep(STEP).await;
        }
    }
}

/// Waits until every task tracked by the client's outbound flush scope has run.
///
/// Retry receipts, PDO fallbacks and transport acks are all spawned there, and
/// the guard is taken synchronously by the spawn, so a drained scope proves the
/// spawned side effect completed — including the cases where it must
/// deliberately do nothing.
pub async fn wait_for_outbound_tasks(client: &Arc<Client>) {
    poll_until("the outbound flush scope to drain", || {
        client.outbound_flush.pending() == 0
    })
    .await;
}

/// Waits until at least `count` tasks are parked on `notifier`.
///
/// Every waiter in this codebase registers its listener before re-checking the
/// condition it waits on, so a registered listener is proof the task reached its
/// await point — the observable a "still waiting" assertion needs instead of a
/// sleep long enough to hope the scheduler got there.
pub async fn wait_for_notifier_listeners(notifier: &event_listener::Event, count: usize) {
    poll_until(&format!("{count} task(s) parked on the notifier"), || {
        notifier.total_listeners() >= count
    })
    .await;
}

/// A runtime whose next sleep waits on a semaphore permit the test releases.
///
/// Arming is one-shot by design. Other work on the same runtime sleeps too,
/// most importantly the IQ deadline that races every request, and those calls
/// must keep the real clock. A test arms the gate at the point where the next
/// sleep is the scheduler sleep under test, then reads the recorded duration
/// instead of waiting it out. From the first arm on, short sleeps are also
/// recorded without gating: a merged floor wait re-reads a real monotonic
/// deadline, so it cannot be frozen on this runtime and instead runs for
/// real, and its recorded duration is the observable that it started. The
/// ten-second bound keeps the 30s and 75s IQ deadlines out of the record.
#[cfg(test)]
pub(crate) struct GatedSleepRuntime {
    inner: TokioRuntime,
    armed: AtomicBool,
    recording: AtomicBool,
    recorded: Arc<Mutex<Vec<std::time::Duration>>>,
    permits: Arc<tokio::sync::Semaphore>,
}

#[cfg(test)]
impl GatedSleepRuntime {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: TokioRuntime,
            armed: AtomicBool::new(false),
            recording: AtomicBool::new(false),
            recorded: Arc::new(Mutex::new(Vec::new())),
            permits: Arc::new(tokio::sync::Semaphore::new(0)),
        })
    }

    pub(crate) fn arm_next_sleep(&self) {
        self.armed.store(true, std::sync::atomic::Ordering::SeqCst);
        self.recording
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub(crate) fn recorded(&self) -> Vec<std::time::Duration> {
        self.recorded.lock().expect("recorded sleeps mutex").clone()
    }

    pub(crate) fn recorded_len(&self) -> usize {
        self.recorded.lock().expect("recorded sleeps mutex").len()
    }

    pub(crate) fn has_recorded(&self, duration: std::time::Duration) -> bool {
        self.recorded
            .lock()
            .expect("recorded sleeps mutex")
            .contains(&duration)
    }

    pub(crate) fn release(&self, count: usize) {
        self.permits.add_permits(count);
    }
}

#[cfg(test)]
impl wacore::runtime::Runtime for GatedSleepRuntime {
    #[cfg(not(target_arch = "wasm32"))]
    fn try_spawn_detached(&self, future: wacore::runtime::BoxFuture<'static, ()>) -> bool {
        self.spawn_detached(future);
        true
    }
    fn spawn(
        &self,
        future: std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
    ) -> wacore::runtime::AbortHandle {
        self.inner.spawn(future)
    }

    fn sleep(
        &self,
        duration: std::time::Duration,
    ) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
        if self.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.recorded
                .lock()
                .expect("recorded sleeps mutex")
                .push(duration);
            let permits = Arc::clone(&self.permits);
            return Box::pin(async move {
                // Forget the permit: dropping it would return it to the
                // semaphore and let the next gated sleep straight through.
                permits
                    .acquire_owned()
                    .await
                    .expect("sleep gate semaphore is never closed")
                    .forget();
            });
        }
        if self.recording.load(std::sync::atomic::Ordering::SeqCst)
            && duration <= std::time::Duration::from_secs(10)
        {
            self.recorded
                .lock()
                .expect("recorded sleeps mutex")
                .push(duration);
        }
        self.inner.sleep(duration)
    }

    fn spawn_blocking(
        &self,
        f: Box<dyn FnOnce() + Send + 'static>,
    ) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
        self.inner.spawn_blocking(f)
    }

    fn yield_now(&self) -> Option<std::pin::Pin<Box<dyn Future<Output = ()> + Send>>> {
        self.inner.yield_now()
    }
}

/// One `AppStateSyncFailed` dispatch, captured whole for assertions.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AppStateFailureRecord {
    pub(crate) fatal: Vec<String>,
    pub(crate) retryable: Vec<String>,
    pub(crate) skipped: Vec<String>,
    pub(crate) connected: bool,
}

/// Records every `AppStateSyncFailed` event on a client.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct AppStateFailureRecorder {
    records: Arc<Mutex<Vec<AppStateFailureRecord>>>,
}

#[cfg(test)]
impl AppStateFailureRecorder {
    pub(crate) fn records(&self) -> Vec<AppStateFailureRecord> {
        self.records.lock().expect("failure recorder mutex").clone()
    }

    pub(crate) fn subscribe(&self, client: &Client) -> crate::types::events::Subscription {
        struct Handler(Arc<Mutex<Vec<AppStateFailureRecord>>>);
        impl EventHandler for Handler {
            fn handle_event(&self, event: Arc<Event>) {
                if let Event::AppStateSyncFailed(failed) = &*event {
                    self.0
                        .lock()
                        .expect("failure recorder mutex")
                        .push(AppStateFailureRecord {
                            fatal: failed.fatal.clone(),
                            retryable: failed.retryable.clone(),
                            skipped: failed.skipped.clone(),
                            connected: failed.connected,
                        });
                }
            }
        }
        client.subscribe(
            EventInterest::of(&[EventKind::AppStateSyncFailed]),
            Arc::new(Handler(Arc::clone(&self.records))),
        )
    }
}

/// One scripted answer for [`spawn_scripted_iq_server`].
#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum ScriptStep {
    /// A global `<iq type="error">` with this code and optional backoff hint.
    Error(&'static str, Option<&'static str>),
    /// A clean result naming every collection the request asked about.
    Clean,
}

/// Answers captured IQ frames from `script`, one step per frame and clean
/// once the script runs out. Answers from `hold_from` onwards wait for a
/// permit on `answer_gate` before they are sent, which lets a test hold an
/// attempt in flight while it changes generation or re-arms a sleep gate.
/// Held permits are consumed, never returned.
#[cfg(test)]
pub(crate) fn spawn_scripted_iq_server(
    client: &Arc<Client>,
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    script: Vec<ScriptStep>,
    hold_from: usize,
    answer_gate: Arc<tokio::sync::Semaphore>,
) -> tokio::task::JoinHandle<()> {
    use wacore_binary::builder::NodeBuilder;
    let client = Arc::clone(client);
    let transport = Arc::clone(transport);
    tokio::spawn(async move {
        let mut frame = 0usize;
        loop {
            let node = decode_sent_iq(&transport, frame).await;
            let node = node.get().to_owned();
            let id = node
                .attrs()
                .optional_string("id")
                .expect("every IQ carries an id")
                .into_owned();
            if frame >= hold_from {
                answer_gate
                    .clone()
                    .acquire_owned()
                    .await
                    .expect("answer gate semaphore is never closed")
                    .forget();
            }
            let response = match script.get(frame) {
                Some(ScriptStep::Error(code, backoff)) => {
                    let mut error = NodeBuilder::new("error")
                        .attr("code", *code)
                        .attr("text", "global");
                    if let Some(backoff) = backoff {
                        error = error.attr("backoff", *backoff);
                    }
                    NodeBuilder::new("iq")
                        .attr("type", "error")
                        .attr("id", &id)
                        .attr("from", "s.whatsapp.net")
                        .children([error.build()])
                        .build()
                }
                _ => {
                    let collections: Vec<_> = node
                        .get_optional_child("sync")
                        .expect("sync child")
                        .get_children_by_tag("collection")
                        .map(|collection| {
                            NodeBuilder::new("collection")
                                .attr(
                                    "name",
                                    collection
                                        .attrs()
                                        .optional_string("name")
                                        .expect("every collection is named")
                                        .into_owned(),
                                )
                                .build()
                        })
                        .collect();
                    NodeBuilder::new("iq")
                        .attr("type", "result")
                        .attr("id", &id)
                        .attr("from", "s.whatsapp.net")
                        .children([NodeBuilder::new("sync").children(collections).build()])
                        .build()
                }
            };
            answer_iq_if_waiting(&client, &id, &response).await;
            frame += 1;
        }
    })
}

/// The collection names a captured sync IQ asked about, in wire order.
#[cfg(test)]
pub(crate) async fn asked_collections(
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    frame: usize,
) -> Vec<String> {
    let node = decode_sent_iq(transport, frame).await;
    node.get()
        .get_optional_child("sync")
        .expect("sync child")
        .get_children_by_tag("collection")
        .map(|collection| {
            collection
                .attrs()
                .optional_string("name")
                .expect("every collection is named")
                .into_owned()
        })
        .collect()
}

use crate::http::{HttpClient, HttpRequest, HttpResponse};
use crate::runtime_impl::TokioRuntime;
use crate::store::SqliteStore;
use crate::store::persistence_manager::PersistenceManager;
use crate::store::traits::Backend;
use crate::transport::mock::MockTransportFactory;

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;

/// In-memory cache store with switchable read/write/delete failures, for
/// publish and invalidation failure tests.
#[derive(Debug, Default)]
pub struct FailingCacheStore {
    pub fail_get: AtomicBool,
    pub fail_set: Arc<AtomicBool>,
    pub fail_set_on_call: Option<usize>,
    pub fail_set_for_keys: Arc<Mutex<Vec<String>>>,
    pub(crate) set_calls: std::sync::atomic::AtomicUsize,
    pub fail_delete: Arc<AtomicBool>,
    pub(crate) map: Mutex<HashMap<(String, String), Vec<u8>>>,
}

#[async_trait::async_trait]
impl crate::cache_store::CacheStore for FailingCacheStore {
    async fn get(
        &self,
        namespace: &str,
        key: &str,
    ) -> crate::cache_store::CacheResult<Option<Vec<u8>>> {
        if self.fail_get.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(crate::cache_store::CacheError::new(std::io::Error::other(
                "synthetic cache read failure",
            )));
        }
        Ok(self
            .map
            .lock()
            .unwrap()
            .get(&(namespace.to_owned(), key.to_owned()))
            .cloned())
    }

    async fn set(
        &self,
        namespace: &str,
        key: &str,
        value: &[u8],
        _ttl: Option<std::time::Duration>,
    ) -> crate::cache_store::CacheResult<()> {
        let call = self
            .set_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        if self.fail_set.load(std::sync::atomic::Ordering::SeqCst)
            || self.fail_set_on_call == Some(call)
            || self
                .fail_set_for_keys
                .lock()
                .unwrap()
                .iter()
                .any(|failed| failed == key)
        {
            return Err(crate::cache_store::CacheError::new(std::io::Error::other(
                "synthetic cache set failure",
            )));
        }
        self.map
            .lock()
            .unwrap()
            .insert((namespace.to_owned(), key.to_owned()), value.to_vec());
        Ok(())
    }

    async fn delete(&self, namespace: &str, key: &str) -> crate::cache_store::CacheResult<()> {
        if self.fail_delete.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(crate::cache_store::CacheError::new(std::io::Error::other(
                "synthetic cache delete failure",
            )));
        }
        self.map
            .lock()
            .unwrap()
            .remove(&(namespace.to_owned(), key.to_owned()));
        Ok(())
    }

    async fn clear(&self, namespace: &str) -> crate::cache_store::CacheResult<()> {
        self.map
            .lock()
            .unwrap()
            .retain(|(ns, _), _| ns != namespace);
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub struct MockHttpClient;

#[async_trait::async_trait]
impl HttpClient for MockHttpClient {
    async fn execute(&self, _request: HttpRequest) -> Result<HttpResponse, crate::http::HttpError> {
        Ok(HttpResponse::new(200, Vec::new()))
    }
}

#[derive(Debug, Clone, Default)]
pub struct FailingMockHttpClient;

#[async_trait::async_trait]
impl HttpClient for FailingMockHttpClient {
    async fn execute(&self, _request: HttpRequest) -> Result<HttpResponse, crate::http::HttpError> {
        Err(crate::http::HttpError::adapter(std::io::Error::other(
            "Not implemented",
        )))
    }
}

pub async fn create_test_client() -> Arc<Client> {
    create_test_client_with_name("default").await
}

#[cfg(test)]
pub(crate) async fn create_test_client_with_ab_props_fetch(enabled: bool) -> Arc<Client> {
    let pm = Arc::new(
        PersistenceManager::new(create_test_backend().await)
            .await
            .expect("persistence manager should initialize"),
    );
    let build = Client::builder()
        .with_runtime(TokioRuntime)
        .with_persistence_manager(pm)
        .with_transport_factory(MockTransportFactory::new())
        .with_http_client(MockHttpClient)
        .with_ab_props_fetch(enabled)
        .build()
        .await
        .expect("client builder should initialize");
    let (client, _) = build.into_parts();
    client.enter_live_mode_for_tests();
    client
}

#[cfg(test)]
pub(crate) async fn create_test_client_with_sync_receiver_and_admission(
    admission: Arc<dyn crate::HistorySyncAdmission>,
) -> (
    Arc<Client>,
    async_channel::Receiver<crate::sync_task::MajorSyncTask>,
) {
    let pm = Arc::new(
        PersistenceManager::new(create_test_backend().await)
            .await
            .expect("persistence manager should initialize"),
    );
    let build = Client::builder()
        .with_runtime(TokioRuntime)
        .with_persistence_manager(pm)
        .with_transport_factory(MockTransportFactory::new())
        .with_http_client(MockHttpClient)
        .with_history_sync_admission_arc(admission)
        .build()
        .await
        .expect("client builder should initialize");
    let (client, receiver) = build.into_parts();
    client.enter_live_mode_for_tests();
    (client, receiver)
}

pub async fn create_test_client_with_name(name: &str) -> Arc<Client> {
    create_test_client_with_http(name, Arc::new(MockHttpClient)).await
}

/// Build an in-memory test client with an explicit VoIP media backend, so a test can substitute a
/// fake for the default resident engine.
#[cfg(feature = "voip-control")]
pub async fn create_test_client_with_voip_backend(
    backend: Arc<dyn wacore::voip_control::VoipMediaBackend>,
) -> Arc<Client> {
    let pm = Arc::new(
        PersistenceManager::new(create_test_backend().await)
            .await
            .expect("persistence manager should initialize"),
    );
    let build = Client::builder()
        .with_runtime(TokioRuntime)
        .with_persistence_manager(pm)
        .with_transport_factory(MockTransportFactory::new())
        .with_http_client(MockHttpClient)
        .with_voip_media_backend_arc(backend)
        .build()
        .await
        .expect("client builder should initialize");
    let (client, _rx) = build.into_parts();
    client.enter_live_mode_for_tests();
    client
}

pub async fn create_test_client_with_failing_http(name: &str) -> Arc<Client> {
    create_test_client_with_http(name, Arc::new(FailingMockHttpClient)).await
}

/// Build an isolated in-memory test client backed by the given HTTP client.
pub async fn create_test_client_with_http(
    name: &str,
    http_client: Arc<dyn HttpClient>,
) -> Arc<Client> {
    create_test_client_with_config(
        name,
        http_client,
        crate::cache_config::CacheConfig::default(),
    )
    .await
}

/// Build an isolated in-memory test client with an explicit [`CacheConfig`],
/// e.g. to exercise a non-default [`crate::cache_config::MsgSecretPolicy`].
pub async fn create_test_client_with_config(
    name: &str,
    http_client: Arc<dyn HttpClient>,
    cache_config: crate::cache_config::CacheConfig,
) -> Arc<Client> {
    create_test_client_with_config_and_runtime(
        name,
        http_client,
        cache_config,
        Arc::new(TokioRuntime),
    )
    .await
}

#[cfg(test)]
pub(crate) async fn create_test_client_with_runtime(
    name: &str,
    runtime: Arc<dyn wacore::runtime::Runtime>,
) -> Arc<Client> {
    create_test_client_with_config_and_runtime(
        name,
        Arc::new(MockHttpClient),
        crate::cache_config::CacheConfig::default(),
        runtime,
    )
    .await
}

pub(crate) async fn create_test_client_with_config_and_runtime(
    name: &str,
    http_client: Arc<dyn HttpClient>,
    cache_config: crate::cache_config::CacheConfig,
    runtime: Arc<dyn wacore::runtime::Runtime>,
) -> Arc<Client> {
    use portable_atomic::AtomicU64;
    use std::sync::atomic::Ordering;
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let unique_id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let db_name = format!(
        "file:memdb_{}_{}_{}?mode=memory&cache=shared",
        name,
        unique_id,
        std::process::id()
    );

    let backend = Arc::new(
        SqliteStore::open(&db_name)
            .await
            .expect("test backend should initialize"),
    ) as Arc<dyn Backend>;

    create_test_client_from_backend(backend, http_client, cache_config, runtime).await
}

pub async fn create_test_client_with_backend(backend: Arc<dyn Backend>) -> Arc<Client> {
    create_test_client_from_backend(
        backend,
        Arc::new(MockHttpClient),
        crate::cache_config::CacheConfig::default(),
        Arc::new(TokioRuntime),
    )
    .await
}

async fn create_test_client_from_backend(
    backend: Arc<dyn Backend>,
    http_client: Arc<dyn HttpClient>,
    cache_config: crate::cache_config::CacheConfig,
    runtime: Arc<dyn wacore::runtime::Runtime>,
) -> Arc<Client> {
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );

    let (client, _rx) = Client::builder()
        .with_runtime_arc(runtime)
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(MockTransportFactory::new()))
        .with_http_client_arc(http_client)
        .with_cache_config(cache_config)
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    // Tests exercise live-path semantics by default (a fresh client starts in
    // drain mode: 1-permit semaphore, inbound commits batch instead of
    // dispatching immediately). Drain-specific tests re-enter drain state
    // themselves.
    client.enter_live_mode_for_tests();

    client
}

/// Build an isolated in-memory test client over a caller-supplied transport
/// factory, for tests that need to decide when — or whether — a connection
/// attempt gets as far as a socket.
#[cfg(test)]
pub(crate) async fn create_test_client_with_transport_factory(
    transport_factory: Arc<dyn crate::transport::TransportFactory>,
) -> Arc<Client> {
    let pm = Arc::new(
        PersistenceManager::new(create_test_backend().await)
            .await
            .expect("persistence manager should initialize"),
    );

    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(transport_factory)
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    client.enter_live_mode_for_tests();

    client
}

#[cfg(not(target_arch = "wasm32"))]
pub async fn seed_peer_session(client: &Arc<Client>, peer: &Jid) {
    crate::test_support::seed_peer_session(client, peer)
        .await
        .expect("peer session");
}

use std::sync::Mutex;
use wacore::types::events::{Event, EventHandler, EventInterest, EventKind};

#[derive(Default)]
pub struct TestEventCollector {
    events: Mutex<Vec<Arc<Event>>>,
}

impl EventHandler for TestEventCollector {
    fn handle_event(&self, event: Arc<Event>) {
        self.events
            .lock()
            .expect("collector mutex should not be poisoned")
            .push(event);
    }
}

impl TestEventCollector {
    pub fn events(&self) -> Vec<Arc<Event>> {
        self.events
            .lock()
            .expect("collector mutex should not be poisoned")
            .clone()
    }
}

pub async fn create_test_backend() -> Arc<dyn Backend> {
    use portable_atomic::AtomicU64;
    use std::sync::atomic::Ordering;
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let unique_id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let db_name = format!(
        "file:memdb_backend_{}_{}?mode=memory&cache=shared",
        unique_id,
        std::process::id()
    );

    Arc::new(
        SqliteStore::open(&db_name)
            .await
            .expect("test backend should initialize"),
    ) as Arc<dyn Backend>
}

/// A test client that can complete a full IQ round trip: outgoing frames are
/// captured (and decodable with [`decode_sent_iq`]) and responses are injected
/// with [`answer_iq`], with no server or socket involved.
#[cfg(test)]
pub(crate) async fn create_iq_test_client() -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
) {
    let fixture = create_iq_test_client_with_backend(create_test_backend().await).await;
    wait_for_lid_pn_startup(&fixture.0).await;
    fixture
}

/// Wait until the startup LID mapping warmup has published into the cache.
///
/// Default fixtures model a settled client: a delayed SQLite warmup can
/// otherwise publish a topology change after a test captures its generation.
/// Custom backend/runtime fixtures remain available for startup races/gates,
/// and their callers use this wait explicitly once the gate opens.
#[cfg(test)]
pub(crate) async fn wait_for_lid_pn_startup(client: &Client) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !client.lid_pn_cache.startup_finished_for_tests() {
            tokio::task::yield_now().await;
        }
        // Provenance freezes under mutation before publishing loaded rows.
        // Join that scope as well, rather than mistaking its flag for an ACK.
        drop(client.lid_pn_cache.lock_mutation().await);
    })
    .await
    .expect("default fixture mapping warmup must finish");
}

/// The same connected, Noise-framed fixture with a caller-owned backend for
/// persistence/reload and fault-injection tests.
#[cfg(test)]
pub(crate) async fn create_iq_test_client_with_backend(
    backend: Arc<dyn Backend>,
) -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
) {
    create_iq_test_client_with_runtime(backend, Arc::new(TokioRuntime)).await
}

#[cfg(test)]
pub(crate) async fn create_iq_test_client_with_runtime(
    backend: Arc<dyn Backend>,
    runtime: Arc<dyn wacore::runtime::Runtime>,
) -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
) {
    create_iq_test_client_with_runtime_and_config(
        backend,
        runtime,
        crate::cache_config::CacheConfig::default(),
    )
    .await
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct MappingReadFault(Mutex<Option<(&'static str, Option<String>)>>);

#[cfg(test)]
impl MappingReadFault {
    pub(crate) fn fail_reads(&self, namespace: &'static str, key: Option<&str>) {
        *self.0.lock().unwrap() = Some((namespace, key.map(str::to_owned)));
    }

    pub(crate) fn resume_reads(&self) {
        *self.0.lock().unwrap() = None;
    }
}

#[cfg(test)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
impl crate::cache_store::CacheStore for MappingReadFault {
    async fn get(
        &self,
        namespace: &str,
        key: &str,
    ) -> crate::cache_store::CacheResult<Option<Vec<u8>>> {
        if self
            .0
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|(blocked, wanted)| {
                *blocked == namespace && wanted.as_deref().is_none_or(|wanted| wanted == key)
            })
        {
            return Err(std::io::Error::other("synthetic cache read failed").into());
        }
        Ok(None)
    }

    async fn set(
        &self,
        _namespace: &str,
        _key: &str,
        _value: &[u8],
        _ttl: Option<std::time::Duration>,
    ) -> crate::cache_store::CacheResult<()> {
        Ok(())
    }

    async fn delete(&self, _namespace: &str, _key: &str) -> crate::cache_store::CacheResult<()> {
        Ok(())
    }

    async fn clear(&self, _namespace: &str) -> crate::cache_store::CacheResult<()> {
        Ok(())
    }
}

#[cfg(test)]
pub(crate) async fn create_iq_test_client_with_runtime_and_config(
    backend: Arc<dyn Backend>,
    runtime: Arc<dyn wacore::runtime::Runtime>,
    config: crate::cache_config::CacheConfig,
) -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
) {
    create_iq_test_client_with_http(backend, runtime, config, Arc::new(MockHttpClient)).await
}

#[cfg(test)]
pub(crate) async fn create_iq_test_client_with_http(
    backend: Arc<dyn Backend>,
    runtime: Arc<dyn wacore::runtime::Runtime>,
    config: crate::cache_config::CacheConfig,
    http: Arc<dyn HttpClient>,
) -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
) {
    use crate::transport::mock::CapturingMockTransportFactory;

    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let factory = CapturingMockTransportFactory::new();
    let transport = factory.transport();
    let (client, _sync_rx) = Client::builder()
        .with_runtime_arc(runtime)
        .with_cache_config(config)
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(factory))
        .with_http_client_arc(http)
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    install_iq_test_socket(&client, transport.clone());
    (client, transport)
}

#[cfg(test)]
pub(crate) fn install_iq_test_socket(
    client: &Arc<Client>,
    transport: Arc<crate::transport::mock::CapturingMockTransport>,
) {
    use wacore::handshake::NoiseCipher;
    // Wired to the client's own observers like the real socket is, so per-frame
    // bookkeeping and sent-frame forwarding are part of what tests observe.
    let noise_socket = crate::socket::NoiseSocket::with_observers(
        client.runtime.clone(),
        transport.clone() as Arc<dyn crate::transport::Transport>,
        NoiseCipher::new(&[0u8; 32]).expect("32-byte key"),
        NoiseCipher::new(&[0u8; 32]).expect("32-byte key"),
        crate::socket::noise_socket::SendObservers::with_stats(client.stats.clone())
            .with_sent_frames(client.sent_frame_tap.clone()),
    );
    *client.noise_socket.lock().unwrap() = Some(Arc::new(noise_socket));
    client.set_connected_for_test(true);
    client.set_driver_running_for_test(true, std::sync::atomic::Ordering::Release);
    client.enter_live_mode_for_tests();
}

#[cfg(test)]
pub(crate) fn authenticate_iq_test_client(client: &Client) {
    use std::sync::atomic::Ordering;

    client.set_logged_in_for_test(true, Ordering::Relaxed);
    client.authenticated_generation.store(
        client.connection_generation.load(Ordering::SeqCst),
        Ordering::SeqCst,
    );
    assert!(client.can_reach_server());
}

/// Buffers what the client announced, so a test can assert that a branch's log
/// describes what the branch actually did.
///
/// One capture for the whole process, because `log`'s global logger is
/// install-once and every asserting test would otherwise race for the slot.
/// Which targets it buffers is one decision, made in `CAPTURED_TARGETS`:
/// filtering at `enabled()` keeps an installed capture from holding the entire
/// suite's logging for the lifetime of the process.
pub mod log_capture {
    use std::sync::{LazyLock, Mutex, OnceLock};

    /// The targets tests assert on. A target absent from here is not buffered,
    /// so [`Session::records_for`] would report it as silent — add it before
    /// asserting on it.
    const CAPTURED_TARGETS: &[&str] = &[
        "MessageQueue",
        "Client/PairCode",
        "Client/Send",
        "Client/Recv",
        "whatsapp_rust::logging",
        "whatsapp_rust::handlers::iq",
        "whatsapp_rust::client::node_io",
        "whatsapp_rust::client::lid_pn",
        "whatsapp_rust::client::device_registry",
        "Client/Keepalive",
        "whatsapp_rust::client::lifecycle",
        "whatsapp_rust::history_sync",
        "whatsapp_rust::message::receive",
        "whatsapp_rust::send",
        "whatsapp_rust::retry",
        "whatsapp_rust::handlers::notification::device",
        "whatsapp_rust::handlers::ib",
    ];

    #[derive(Default)]
    struct Capture {
        records: Mutex<Vec<(&'static str, log::Level, String)>>,
    }

    impl log::Log for Capture {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            CAPTURED_TARGETS.contains(&metadata.target())
        }

        fn log(&self, record: &log::Record<'_>) {
            // Keyed by the `&'static str` from the list rather than the
            // record's borrow, so a buffered entry owns nothing but its message.
            let Some(target) = CAPTURED_TARGETS
                .iter()
                .find(|target| **target == record.target())
            else {
                return;
            };
            self.records
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((target, record.level(), record.args().to_string()));
        }

        fn flush(&self) {}
    }

    static CAPTURE: LazyLock<Capture> = LazyLock::new(Capture::default);

    /// `true` once this process's logger is the capture above. Idempotent: the
    /// install is attempted once per process and the verdict cached.
    fn installed() -> bool {
        static INSTALLED: OnceLock<bool> = OnceLock::new();
        *INSTALLED.get_or_init(|| {
            let installed = log::set_logger(&*CAPTURE).is_ok();
            if installed {
                log::set_max_level(log::LevelFilter::Trace);
            }
            installed
        })
    }

    const CHILD_MARKER: &str = "WA_RUST_OWNS_LOG_CAPTURE";

    /// Whether this process is running exactly one test, which is what makes an
    /// assertion about the buffer an assertion about the test that filled it.
    ///
    /// The sink is process-wide and its targets are generic — half the suite
    /// builds a client and disconnects it — so a sibling test running
    /// concurrently contributes records indistinguishable from the caller's.
    /// Serialising the *asserting* tests is not enough, because the siblings
    /// that pollute never ask for the lock. Isolation is the only guarantee
    /// that holds, so it is required rather than hoped for.
    ///
    /// `cargo nextest`, which is what CI runs, gives every test its own process
    /// and says so in the environment. Everything else — a threaded
    /// `cargo test --lib` above all — earns isolation by re-running in a child.
    fn runs_this_test_alone() -> bool {
        std::env::var_os(CHILD_MARKER).is_some() || std::env::var_os("NEXTEST").is_some()
    }

    /// Hands a test's log assertions to a fresh process unless this one is
    /// already running that test alone and owns the `log` slot.
    ///
    /// Two things can be missing: isolation (see
    /// [`runs_this_test_alone`]) and the logger itself, which is install-once
    /// and may have been claimed by a sibling test's `env_logger`. A child
    /// process supplies both. Skipping the assertions instead would let a
    /// regression in the very behaviour under test go unseen.
    ///
    /// `true` means the caller should return immediately: the child already ran
    /// the real assertions and its failure, if any, has been propagated.
    pub fn delegated_to_child(test_name: &str) -> bool {
        // The order of this `&&` is load-bearing, not incidental: `installed()`
        // is what replaces the process's logger, and this capture forwards
        // nothing it does not buffer. Installed in a process running the whole
        // suite, it would swallow every other test's logging for the rest of
        // the run. Only a process running this one test may reach it.
        if runs_this_test_alone() && installed() {
            return false;
        }
        assert!(
            std::env::var_os(CHILD_MARKER).is_none(),
            "{test_name}: a single-test child must own the log capture, and did not",
        );
        let output =
            std::process::Command::new(std::env::current_exe().expect("running test binary path"))
                .args([test_name, "--exact", "--test-threads=1"])
                .env(CHILD_MARKER, "1")
                .output()
                .expect("re-running the test in its own process");
        // libtest exits 0 for a filter that matched nothing, so accepting the
        // exit code alone would let a stale `test_name` (after a rename, say)
        // restore the very skip this helper exists to remove. Demand the child's
        // own result line for the test we asked it to run.
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains(&format!("test {test_name} ... ok")),
            "{test_name} did not run and pass in its own process:\n{stdout}{}",
            String::from_utf8_lossy(&output.stderr),
        );
        true
    }

    /// Exclusive use of the capture, and an empty buffer to start from.
    ///
    /// What makes "nothing announced a reconnect" a statement about the test's
    /// own client is [`delegated_to_child`]: the assertions only ever run in a
    /// process running this one test, so nothing else can be logging. The lock
    /// here covers the remaining case within such a process — a test that
    /// itself asserts twice — and the empty buffer keeps a record from before
    /// the client existed out of the answer. Records are readable only through
    /// this, so there is no way to assert without both.
    pub struct Session(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

    impl Session {
        /// Every record captured on `target` since this session began, oldest
        /// first.
        pub fn records_for(&self, target: &str) -> Vec<(log::Level, String)> {
            CAPTURE
                .records
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .iter()
                .filter(|(captured, _, _)| *captured == target)
                .map(|(_, level, message)| (*level, message.clone()))
                .collect()
        }
    }

    /// Claim the capture for one test. Call [`delegated_to_child`] first and
    /// return when it says so: this panics rather than let a test assert on a
    /// buffer it does not own, where an uninstalled capture reads as silence
    /// and a sibling test's records read as the caller's.
    pub fn session() -> Session {
        static LOCK: Mutex<()> = Mutex::new(());

        assert!(
            runs_this_test_alone() && installed(),
            "a test may only assert on the log capture in a process running it alone, \
             with the capture installed; call `delegated_to_child` first",
        );
        let guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        CAPTURE
            .records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        Session(guard)
    }
}

/// Wait for the client to write the `index`-th frame and decode it.
///
/// Frames are encrypted with the counter-based noise cipher, so the index is
/// part of the key material and frames must be read in order. This assumes the
/// client under test writes nothing the test did not ask for: a stray frame
/// (a keepalive, a background query) shifts every later index and the decrypt
/// fails. The harness sends no keepalives, so a test that only drives explicit
/// calls holds that assumption.
#[cfg(test)]
pub(crate) async fn decode_sent_iq(
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    index: usize,
) -> Arc<OwnedNodeRef> {
    use wacore::handshake::NoiseCipher;

    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let frames = transport.sent();
            if let Some(frame) = frames.get(index) {
                return frame.clone();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("frame {index} should reach the transport"));

    let cipher = NoiseCipher::new(&[0u8; 32]).expect("32-byte key");
    let mut buf = frame[3..].to_vec();
    cipher
        .decrypt_in_place_with_counter(index as u32, &mut buf)
        .expect("captured frame should decrypt");
    // The decrypted payload is a packed payload, exactly as the read loop sees it.
    let node_bytes = wacore_binary::util::unpack(&buf).expect("captured frame should unpack");
    Arc::new(OwnedNodeRef::new(node_bytes.into_owned()).expect("captured frame should decode"))
}

#[cfg(test)]
pub(crate) async fn pending_group_query(
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    index: usize,
) -> String {
    let node = decode_sent_iq(transport, index).await;
    let node_ref = node.get();
    assert!(
        node_ref.tag == "iq"
            && node_ref.attrs().optional_string("xmlns").as_deref() == Some("w:g2"),
        "frame {index} should be a group query"
    );
    node_ref
        .attrs()
        .optional_string("id")
        .expect("an IQ carries an id")
        .to_string()
}

#[cfg(test)]
pub(crate) fn routing_full_result(request_id: &str, group: &Jid, participants: &[Jid]) -> Node {
    use wacore_binary::builder::NodeBuilder;

    NodeBuilder::new("iq")
        .attr("type", "result")
        .attr("id", request_id)
        .attr("from", group)
        .children([NodeBuilder::new("group")
            .attr("id", group.to_string())
            .attr("subject", "Test Group")
            .attr("addressing_mode", "pn")
            .children(
                participants
                    .iter()
                    .map(|jid| NodeBuilder::new("participant").attr("jid", jid).build()),
            )
            .build()])
        .build()
}

/// Deliver `response` to the pending IQ waiter registered under `request_id`, handing back
/// the very allocation the waiter received so a caller can prove what it got is that one.
#[cfg(test)]
pub(crate) async fn answer_iq(
    client: &Arc<Client>,
    request_id: &str,
    response: &Node,
) -> Arc<OwnedNodeRef> {
    let sender = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(sender) = client.response_waiters_guard().remove(request_id) {
                return sender;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("an IQ waiter should be registered for {request_id}"));

    deliver_waiter(client, sender, request_id, response)
}

#[cfg(test)]
fn deliver_waiter(
    _client: &Arc<Client>,
    sender: crate::client::ResponseWaiter,
    request_id: &str,
    response: &Node,
) -> Arc<OwnedNodeRef> {
    use crate::client::{ResponseWaiter, StreamedResponse};

    #[cfg(feature = "voip-control")]
    _client.bind_pending_call_link_join_ack(&response.as_node_ref());
    let delivered = node_to_owned_ref(response);
    match sender {
        ResponseWaiter::Iq(sender) => {
            let _ = sender.send(delivered.clone());
        }
        // This fixture already holds a tree, so use the same replay delivery
        // as the receive path does for streaming IQs with a raw observer.
        ResponseWaiter::Stream(sink) => sink(StreamedResponse::Node(&delivered)),
        ResponseWaiter::Phash(_)
        | ResponseWaiter::PhonePhash(_)
        | ResponseWaiter::GroupPhash(_, _)
        | ResponseWaiter::TimedAck(_)
        | ResponseWaiter::StatusSkdm(_) => {
            panic!("answer_iq received a message acknowledgement waiter for {request_id}");
        }
    }
    delivered
}

/// Answer a scripted frame only if its waiter is still registered. The
/// waiter is removed atomically in this one lock acquisition, so a
/// bound send cancelled by a fired connection signal at any moment
/// before it either wins the removal cleanly or reports `false` —
/// there is no check-then-answer window for the waiter to vanish in.
/// Scripted servers use this where retirement is expected, skipping
/// answers nobody is waiting for instead of panicking the server task
/// and starving every later frame it owes.
#[cfg(test)]
pub(crate) async fn answer_iq_if_waiting(
    client: &Arc<Client>,
    request_id: &str,
    response: &Node,
) -> bool {
    let Some(sender) = client.response_waiters_guard().remove(request_id) else {
        return false;
    };
    deliver_waiter(client, sender, request_id, response);
    true
}

#[cfg(all(test, feature = "mobile-core"))]
async fn primary_client_with_factory(
    backend: Arc<dyn Backend>,
    factory: Arc<dyn crate::transport::TransportFactory>,
) -> Arc<Client> {
    primary_client_with_factory_and_app_state_policy(backend, factory, None).await
}

#[cfg(all(test, feature = "mobile-core"))]
async fn primary_client_with_factory_and_app_state_policy(
    backend: Arc<dyn Backend>,
    factory: Arc<dyn crate::transport::TransportFactory>,
    app_state_policy: Option<crate::MobileAppStatePolicy>,
) -> Arc<Client> {
    primary_client_with_factory_and_identity_policy(
        backend,
        factory,
        app_state_policy,
        wacore::send::PrimaryDeviceIdentityPolicy::Omit,
        None,
    )
    .await
}

#[cfg(all(test, feature = "mobile-core"))]
async fn primary_client_with_factory_and_identity_policy(
    backend: Arc<dyn Backend>,
    factory: Arc<dyn crate::transport::TransportFactory>,
    app_state_policy: Option<crate::MobileAppStatePolicy>,
    identity_policy: wacore::send::PrimaryDeviceIdentityPolicy,
    approval: Option<(
        Arc<dyn crate::mobile_primary::CompanionApprovalHandler>,
        std::time::Duration,
    )>,
) -> Arc<Client> {
    use crate::{ClockedRuntime, RegisteredMobileSession};
    use wacore::mobile::{
        MobileAppVersion, MobileDevice, MobileEnvironment, MobileLoginOptions, MobileLoginProfile,
        MobileNoisePrologue, MobilePlatform, MobileSessionError, MobileTrust, RegistrationEndpoint,
        RegistrationIdentity, TcpEndpoint,
    };
    use wacore::store::{DeviceCommand, MobileSessionBinding, StoredMobilePlatform};
    use wacore::types::byte_roles::{
        IdentityKeyBytes, MobileNoiseRoot, MobileRegistrationKey, MobileStaticKey,
    };

    struct NoHandshakeKeys;
    impl crate::MobileEphemeralKeyProvider for NoHandshakeKeys {
        fn generate(&self) -> Result<wacore::libsignal::protocol::KeyPair, MobileSessionError> {
            panic!("startup fixture must never run a real handshake")
        }
    }
    let clock = backend
        .clock()
        .cloned()
        .expect("primary fixtures require an explicit backend clock");
    let runtime: Arc<dyn wacore::runtime::Runtime> =
        Arc::new(ClockedRuntime::new_erased(Arc::new(TokioRuntime), clock));
    let persistence = Arc::new(PersistenceManager::new(backend).await.unwrap());
    let environment = MobileEnvironment::new(
        "synthetic-startup",
        RegistrationEndpoint::for_test_http("http://mock.invalid/registration").unwrap(),
        TcpEndpoint::new("mock.invalid", 5222).unwrap(),
        MobileTrust::new(
            MobileRegistrationKey::from_bytes([1; 32]),
            MobileNoiseRoot::from_bytes([2; 32]),
        )
        .unwrap(),
    )
    .unwrap();
    let device = persistence.get_device_snapshot();
    let binding = MobileSessionBinding::new(
        environment.binding().hash(),
        device.mobile_identity_hash(),
        StoredMobilePlatform::Android,
        wacore::types::byte_roles::MobileRegistrationContext::default(),
        None,
    )
    .unwrap();
    let identity = RegistrationIdentity::from_public_keys(
        &IdentityKeyBytes::from_bytes(*device.identity_key.public_key.public_key_bytes()),
        &MobileStaticKey::from_bytes(*device.noise_key.public_key.public_key_bytes()),
    );
    if device.mobile_session.is_none() {
        persistence
            .process_command(DeviceCommand::SetMobileSessionBinding(binding))
            .await;
    }
    persistence
        .process_command(DeviceCommand::SetId(Some(
            "15550000001@s.whatsapp.net".parse().unwrap(),
        )))
        .await;
    let profile = MobileLoginProfile::new(
        MobilePlatform::Android,
        MobileAppVersion::parse("2.26.1").unwrap(),
        MobileDevice::builder()
            .manufacturer("Acme".into())
            .device("Model".into())
            .os_version("1".into())
            .os_build_number("B1".into())
            .phone_id("synthetic".into())
            .locale_language("en".into())
            .locale_country("GB".into())
            .build(),
    )
    .unwrap();
    let session = RegisteredMobileSession::new(
        environment,
        profile,
        MobileLoginOptions::default(),
        15550000001,
        identity,
        MobileNoisePrologue::new(3),
        Arc::new(NoHandshakeKeys),
    )
    .unwrap()
    .with_primary_identity_policy(identity_policy);
    let session = match app_state_policy {
        Some(policy) => session.with_app_state_policy(policy),
        None => session,
    };
    let session = match approval {
        Some((handler, timeout)) => session.with_approval_challenges(handler, timeout).unwrap(),
        None => session,
    };
    persistence.flush().await.unwrap();
    Client::builder()
        .with_runtime_arc(runtime)
        .with_persistence_manager(persistence)
        .with_transport_factory_arc(factory)
        .with_http_client(MockHttpClient)
        .with_mobile_session(Arc::new(session))
        .build()
        .await
        .unwrap()
        .into_client()
}

#[cfg(all(test, feature = "mobile-core"))]
pub(crate) fn primary_test_backend() -> Arc<wacore::store::InMemoryBackend> {
    let clock = Arc::new(crate::VirtualClock::new(1000, wacore::time::Instant::ZERO).unwrap());
    Arc::new(wacore::store::InMemoryBackend::new().with_clock(clock))
}

#[cfg(all(test, feature = "mobile-core"))]
pub(crate) async fn primary_startup_client_with_identity_policy(
    policy: wacore::send::PrimaryDeviceIdentityPolicy,
) -> Arc<Client> {
    primary_client_with_factory_and_identity_policy(
        primary_test_backend(),
        Arc::new(MockTransportFactory::new()),
        None,
        policy,
        None,
    )
    .await
}

#[cfg(all(test, feature = "mobile-core"))]
pub(crate) async fn primary_startup_client() -> Arc<Client> {
    let clock = Arc::new(crate::VirtualClock::new(1000, wacore::time::Instant::ZERO).unwrap());
    primary_client_with_factory(
        Arc::new(wacore::store::InMemoryBackend::new().with_clock(clock)),
        Arc::new(MockTransportFactory::new()),
    )
    .await
}
#[cfg(all(test, feature = "mobile-core"))]
pub(crate) async fn create_primary_iq_test_client_with_backend(
    backend: Arc<dyn Backend>,
) -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
) {
    create_primary_iq_test_client_with_app_state_policy(backend, None).await
}

#[cfg(all(test, feature = "mobile-core"))]
pub(crate) async fn create_primary_iq_test_client_with_approval(
    backend: Arc<dyn Backend>,
    handler: Arc<dyn crate::mobile_primary::CompanionApprovalHandler>,
    timeout: std::time::Duration,
) -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
) {
    let factory = crate::transport::mock::CapturingMockTransportFactory::new();
    let transport = factory.transport();
    let client = primary_client_with_factory_and_identity_policy(
        backend,
        Arc::new(factory),
        None,
        wacore::send::PrimaryDeviceIdentityPolicy::Omit,
        Some((handler, timeout)),
    )
    .await;
    install_iq_test_socket(&client, transport.clone());
    (client, transport)
}

#[cfg(all(test, feature = "mobile-core"))]
pub(crate) async fn create_primary_iq_test_client_with_app_state_policy(
    backend: Arc<dyn Backend>,
    policy: Option<crate::MobileAppStatePolicy>,
) -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
) {
    use crate::transport::mock::CapturingMockTransportFactory;
    use wacore::handshake::NoiseCipher;
    let factory = CapturingMockTransportFactory::new();
    let transport = factory.transport();
    let client =
        primary_client_with_factory_and_app_state_policy(backend, Arc::new(factory), policy).await;
    let socket = crate::socket::NoiseSocket::with_observers(
        client.runtime.clone(),
        transport.clone() as Arc<dyn crate::transport::Transport>,
        NoiseCipher::new(&[0; 32]).unwrap(),
        NoiseCipher::new(&[0; 32]).unwrap(),
        crate::socket::noise_socket::SendObservers::with_stats(client.stats.clone())
            .with_sent_frames(client.sent_frame_tap.clone()),
    );
    *client.noise_socket.lock().unwrap() = Some(Arc::new(socket));
    client.set_connected_for_test(true);
    client.set_driver_running_for_test(true, std::sync::atomic::Ordering::Release);
    client.enter_live_mode_for_tests();
    (client, transport)
}

/// A structurally valid session for tests of registration and address metadata.
#[cfg(test)]
#[allow(clippy::disallowed_methods)]
pub(crate) fn synthetic_serialized_session(
    remote_registration: u32,
    base: Option<&[u8]>,
) -> Vec<u8> {
    use waproto::protobuf::Message as _;
    let mut session = waproto::whatsapp::SessionStructure::default();
    session.session_version = Some(3);
    let mut local = vec![5];
    local.extend_from_slice(&[0x11; 32]);
    let mut remote = vec![5];
    remote.extend_from_slice(&[0x22; 32]);
    session.local_identity_public = Some(local);
    session.remote_identity_public = Some(remote);
    session.root_key = Some(vec![0x33; 32]);
    session.previous_counter = Some(0);
    session.local_registration_id = Some(0);
    session.remote_registration_id = Some(remote_registration);
    session.alice_base_key = base.map(<[u8]>::to_vec);
    let mut record = waproto::whatsapp::RecordStructure::default();
    record.current_session = waproto::protobuf::MessageField::some(session);
    record.encode_to_vec()
}
