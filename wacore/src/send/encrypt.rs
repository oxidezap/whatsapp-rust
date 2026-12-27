//! Per-device Signal encryption fanout and the bounded spawn helper.

use super::*;
use crate::stats::UnkeyableDevice;
use smallvec::SmallVec;
use std::borrow::Cow;
use wacore_binary::node::{Attrs, AttrsVec, NodeContent};

/// Caller must hold `SenderKeyStore::sender_key_lock` for `sender_key_name`
/// across the surrounding SKDM creation + this encrypt, so a concurrent send
/// can't split the key between the SKDM and the skmsg.
pub async fn encrypt_group_message<S, R>(
    sender_key_store: &mut S,
    sender_key_name: &SenderKeyName,
    plaintext: &[u8],
    csprng: &mut R,
) -> Result<SerializedCiphertext, crate::libsignal::protocol::SignalProtocolError>
where
    S: SenderKeyStore + ?Sized,
    R: Rng + CryptoRng,
{
    encrypt_group_message_expected(sender_key_store, sender_key_name, plaintext, csprng, None).await
}

/// [`encrypt_group_message`] with a warm send's chain-identity expectation,
/// validated against the record the encrypt already loads.
#[cfg_attr(
    feature = "tracing",
    tracing::instrument(name = "wa.send.encrypt_group", level = "debug", skip_all, err(Debug))
)]
pub(super) async fn encrypt_group_message_expected<S, R>(
    sender_key_store: &mut S,
    sender_key_name: &SenderKeyName,
    plaintext: &[u8],
    csprng: &mut R,
    expected: Option<SenderChainIdentity>,
) -> Result<SerializedCiphertext, crate::libsignal::protocol::SignalProtocolError>
where
    S: SenderKeyStore + ?Sized,
    R: Rng + CryptoRng,
{
    crate::libsignal::protocol::group_encrypt_serialized_with_provider_expected(
        &crate::libsignal::crypto::RustCryptoProvider,
        sender_key_store,
        sender_key_name,
        plaintext,
        csprng,
        expected,
    )
    .await
}

/// Object-safe `SessionStore` that can clone itself into an owned box. The
/// encrypt fan-out hands each spawned task its own owned store handle; erasing
/// the concrete type here (instead of a generic `S: Clone`) keeps the whole
/// encrypt tree as a single instantiation instead of one ~60 KiB copy per
/// concrete adapter set. Blanket-impl'd for every `Clone` store, so concrete
/// adapters need no changes.
pub trait CloneableSessionStore: crate::libsignal::protocol::SessionStore {
    fn clone_box(&self) -> Box<dyn CloneableSessionStore + Send + Sync>;
}

impl<T> CloneableSessionStore for T
where
    T: crate::libsignal::protocol::SessionStore + Clone + Send + Sync + 'static,
{
    fn clone_box(&self) -> Box<dyn CloneableSessionStore + Send + Sync> {
        Box::new(self.clone())
    }
}

/// See [`CloneableSessionStore`].
pub trait CloneableIdentityStore: crate::libsignal::protocol::IdentityKeyStore {
    fn clone_box(&self) -> Box<dyn CloneableIdentityStore + Send + Sync>;
}

impl<T> CloneableIdentityStore for T
where
    T: crate::libsignal::protocol::IdentityKeyStore + Clone + Send + Sync + 'static,
{
    fn clone_box(&self) -> Box<dyn CloneableIdentityStore + Send + Sync> {
        Box::new(self.clone())
    }
}

/// Borrowed handles to the Signal stores for one send. The stores are
/// type-erased (`dyn`) so the encrypt/session functions compile to a single
/// instantiation rather than one per concrete adapter set.
pub struct SignalStores<'a> {
    pub sender_key_store: &'a mut (dyn SenderKeyStore + Send + Sync),
    pub session_store: &'a mut (dyn CloneableSessionStore + Send + Sync),
    pub identity_store: &'a mut (dyn CloneableIdentityStore + Send + Sync),
    pub prekey_store: &'a mut (dyn crate::libsignal::protocol::PreKeyStore + Send + Sync),
    pub signed_prekey_store: &'a (dyn crate::libsignal::protocol::SignedPreKeyStore + Send + Sync),
}

/// The `<error code>` the server attaches to a device it no longer knows.
pub(crate) const UNREGISTERED_DEVICE_CODE: u16 = 406;

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum SessionSetupError {
    #[error("{0}")]
    Signal(#[from] crate::libsignal::protocol::SignalProtocolError),
    #[error("{0}")]
    Resolver(#[from] crate::client::context::SendContextError),
}

impl SessionSetupError {
    pub fn server_error(&self) -> Option<&crate::request::ServerErrorCode> {
        match self {
            Self::Resolver(error) => error.server_error(),
            Self::Signal(_) => None,
        }
    }
}

pub struct EncryptResult {
    pub participant_nodes: Vec<Node>,
    pub includes_prekey_message: bool,
    pub encrypted_devices: Vec<Jid>,
    /// True if any device returned 406 (unregistered) during prekey fetch.
    pub had_unregistered_device: bool,
    /// The devices the server rejected by name, when it named them. Empty for a
    /// batch-wide failure, which names nobody.
    pub rejected_devices: Vec<Jid>,
}

pub(crate) struct EncryptAttempt {
    pub result: EncryptResult,
    pub first_error: Option<Box<DeviceEncryptionError>>,
    /// Whether `first_error` was recorded against a primary device, or
    /// against a batch or chunk holding one.
    pub first_error_is_primary: bool,
    /// The first failure recorded against a primary, when it is not
    /// `first_error` itself. The group primary gate attaches this error
    /// to a primary shortfall, because the first failure in fan-out order
    /// can belong to a companion that was simply encrypted first.
    pub primary_first_error: Option<Box<DeviceEncryptionError>>,
    /// Devices the encrypt fan-out itself dropped, excluding the ones already
    /// accounted for during session setup. See [`unkeyed_at_encrypt`].
    pub unkeyed_at_encrypt: u64,
}

/// One device's encrypted ciphertext, node-agnostic. The DM/peer paths map this
/// into a `<to><enc>` node; the voip offer maps it into an `<enc>` per device.
pub struct EncryptedDevice {
    pub device_jid: Jid,
    /// `pkmsg` or `msg`.
    pub enc_type: &'static str,
    pub is_prekey: bool,
    /// The session scope selected for this device was its PQ session; the
    /// `<enc>` carries `session_type="pq"` only then.
    pub pq_session: bool,
    pub ciphertext: Vec<u8>,
}

/// Node-agnostic encrypt fan-out result: the per-device ciphertexts plus the
/// two batch flags the message path threads into its stanza.
pub struct EncryptForDevicesRaw {
    pub devices: Vec<EncryptedDevice>,
    pub includes_prekey_message: bool,
    /// True if any device returned 406 (unregistered) during prekey fetch.
    pub had_unregistered_device: bool,
    /// See [`EncryptResult::rejected_devices`].
    pub rejected_devices: Vec<Jid>,
    /// Devices this fan-out dropped that session setup had not already given up
    /// on — a stored session that exists and cannot be used, or a whole chunk
    /// whose task died. A device that reached here with no session at all is
    /// excluded: setup counted it. Report it through
    /// [`SendContextResolver::on_unkeyable_devices`] with
    /// [`UnkeyableDevice::Encrypt`], or it goes unobserved.
    pub unkeyed_at_encrypt: u64,
}

struct RawEncryptAttempt {
    result: EncryptForDevicesRaw,
    first_error: Option<Box<DeviceEncryptionError>>,
    /// See [`EncryptAttempt::first_error_is_primary`].
    first_error_is_primary: bool,
    /// See [`EncryptAttempt::primary_first_error`].
    primary_first_error: Option<Box<DeviceEncryptionError>>,
}

/// The failures a fan-out recorded, in encounter order, split by audience.
/// `first` is the first failure overall and keeps feeding the paths that
/// asked for it before the primary split existed. `primary` holds the
/// first failure recorded against a primary when that failure is not
/// `first` itself. A named primary rejection can fill `primary` before
/// `first` exists, and then it stays the primary failure even if `first`
/// later turns out to belong to a primary. Holding both costs at most
/// one extra boxed error, and only on a send that already failed a device.
#[derive(Default)]
struct RecordedErrors {
    first: Option<Box<DeviceEncryptionError>>,
    first_is_primary: bool,
    primary: Option<Box<DeviceEncryptionError>>,
}

impl RecordedErrors {
    fn record(&mut self, error: Box<DeviceEncryptionError>, is_primary: bool) {
        if self.first.is_none() {
            self.first_is_primary = is_primary;
            self.first = Some(error);
        } else if is_primary && !self.first_is_primary && self.primary.is_none() {
            self.primary = Some(error);
        }
    }

    /// Fill the primary slot without touching the shared first error. Used
    /// for a named primary rejection recorded before any secondary error
    /// exists. Later primary recording keeps the value already here.
    fn record_primary(&mut self, error: Box<DeviceEncryptionError>) {
        if self.primary.is_none() {
            self.primary = Some(error);
        }
    }
}

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum DeviceEncryptionError {
    #[error("failed to encrypt for {address}: {}", crate::diagnostics::ErrorSummary(.source))]
    Encrypt {
        address: String,
        #[source]
        source: crate::libsignal::protocol::SignalProtocolError,
    },
    #[error("failed to process pre-key bundle for {address}: {}", crate::diagnostics::ErrorSummary(.source))]
    SessionSetup {
        address: String,
        #[source]
        source: crate::libsignal::protocol::SignalProtocolError,
    },
    #[error("{0}")]
    Resolver(#[from] crate::client::context::SendContextError),
    #[error("spawned task did not produce a result (panic or runtime shutdown)")]
    TaskCanceled,
    #[error("no recipient device produced a ciphertext")]
    NoCiphertext,
}

/// Explicit primary wire profiles from the pinned reference clients. Neither profile
/// synthesizes an ADV identity: Zapo omits it for device 0; whalibmob attaches
/// a stored identity only when one is available. These are reference-derived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrimaryDeviceIdentityPolicy {
    #[default]
    Omit,
    AttachWhenAvailable,
}

/// Sending role is supplied by the host after validating persisted role/key binding.
/// An unknown role is never interpreted as a primary permission to omit ADV.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SenderIdentityRole {
    #[default]
    Companion,
    MobilePrimary(PrimaryDeviceIdentityPolicy),
    Unknown,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DeviceIdentityError {
    #[error("unknown sending identity role")]
    UnknownRole,
    #[error("pkmsg requires <device-identity> but no ADV account is present")]
    MissingAccount,
}

impl SenderIdentityRole {
    pub fn validate(self) -> Result<(), DeviceIdentityError> {
        if self == Self::Unknown {
            return Err(DeviceIdentityError::UnknownRole);
        }
        Ok(())
    }
    pub(crate) fn requires_account(self) -> bool {
        self == Self::Companion
    }
}

pub fn needs_device_identity_for_role(
    includes_prekey: bool,
    account: Option<&wa::ADVSignedDeviceIdentity>,
    role: SenderIdentityRole,
) -> Result<Option<crate::types::byte_roles::DeviceIdentityBytes>, DeviceIdentityError> {
    role.validate()?;
    if !includes_prekey {
        return Ok(None);
    }
    match role {
        SenderIdentityRole::MobilePrimary(PrimaryDeviceIdentityPolicy::Omit) => Ok(None),
        SenderIdentityRole::MobilePrimary(PrimaryDeviceIdentityPolicy::AttachWhenAvailable) => {
            Ok(account.map(|account| {
                crate::types::byte_roles::DeviceIdentityBytes::from_vec(
                    waproto::codec::adv_signed_device_identity_to_vec(account),
                )
            }))
        }
        SenderIdentityRole::Companion => {
            let acc = account.ok_or(DeviceIdentityError::MissingAccount)?;
            Ok(Some(
                crate::types::byte_roles::DeviceIdentityBytes::from_vec(
                    waproto::codec::adv_signed_device_identity_to_vec(acc),
                ),
            ))
        }
        SenderIdentityRole::Unknown => unreachable!("validated above"),
    }
}

/// Resolve the `<device-identity>` blob a stanza must carry. A pkmsg recipient
/// validates our identity from it; without it a pkmsg advances the sender chain
/// while the peer can't consume the pre-key message (the linked-device deadlock).
///
/// - `includes_prekey && account.is_some()` -> `Ok(Some(encoded))`
/// - `includes_prekey && account.is_none()` -> `Err` (refuse before send)
/// - `!includes_prekey` -> `Ok(None)`
pub fn needs_device_identity(
    includes_prekey: bool,
    account: Option<&wa::ADVSignedDeviceIdentity>,
) -> Result<Option<crate::types::byte_roles::DeviceIdentityBytes>, DeviceIdentityError> {
    needs_device_identity_for_role(includes_prekey, account, SenderIdentityRole::Companion)
}

/// Maximum number of concurrent per-device crypto tasks during group send
/// fan-out. Picked from the `perf-audit` benchmark: speedup plateaus around
/// 16 on Oracle ARM64; 32 gives only ~10% more for double the task overhead.
const ENCRYPT_FANOUT_CONCURRENCY: usize = 16;

/// Recipient-device count up to which a send encrypts inline instead of
/// fanning out. Five is a 1:1 recipient's ceiling (primary plus four
/// companions), and at that size the fan-out is a net loss: an `Arc<[u8]>`
/// copy of the plaintext, a task + oneshot per chunk, and two store clones per
/// chunk against ~2 µs of pairwise crypto per device. `bench_dm_send_5_way_fanout`
/// measured 77 µs spawned vs. 69 µs inline; the plateau above (8 devices inline)
/// was within noise of 5, so the DM ceiling is the threshold rather than a tuned
/// number.
const INLINE_ENCRYPT_DEVICES: usize = 5;

/// What one session-establishment task did with its device, shipped back to the
/// orchestrator because a spawned task holds no borrow of the resolver.
enum SessionOutcome {
    /// Session ready; `Some` when establishing it replaced a stored identity.
    Established(Option<(Jid, IdentityChange)>),
    /// Dropped here, so the encrypt fan-out must not count it a second time.
    /// `reason` is `None` when the prekey fetch already counted the drop, which
    /// is the case for a device the server named.
    Dropped {
        jid: Jid,
        reason: Option<UnkeyableDevice>,
        error: Option<Box<DeviceEncryptionError>>,
    },
}

/// Per-task encrypt result, shipped from a spawned task back to the orchestrator.
struct EncryptOneResult {
    enc_type: &'static str,
    is_prekey: bool,
    pq_session: bool,
    ciphertext: Vec<u8>,
}

/// Surfaces a spawned task that didn't deliver its result — either the task
/// itself panicked or the runtime tore it down (e.g., during shutdown).
/// Surfacing this as an Err lets the encrypt fan-out fall through to its
/// existing log+skip path instead of propagating a panic.
#[derive(Debug, thiserror::Error)]
#[error("spawned task did not produce a result (panic or runtime shutdown)")]
struct SpawnCanceled;

/// Future returned by [`spawn_oneshot`]. Holds the spawned task's
/// [`AbortHandle`] until the result is received, so dropping the future mid-
/// flight (e.g., the outer send was cancelled by a timeout) cancels the
/// in-flight crypto work instead of orphaning it.
struct Spawned<T> {
    rx: futures::channel::oneshot::Receiver<T>,
    abort: Option<AbortHandle>,
}

impl<T> Future for Spawned<T> {
    type Output = Result<T, SpawnCanceled>;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        match std::pin::Pin::new(&mut self.rx).poll(cx) {
            std::task::Poll::Ready(Ok(value)) => {
                // Result delivered: disarm so Drop doesn't try to abort an
                // already-completed task.
                if let Some(handle) = self.abort.take() {
                    handle.detach();
                }
                std::task::Poll::Ready(Ok(value))
            }
            std::task::Poll::Ready(Err(_)) => {
                if let Some(handle) = self.abort.take() {
                    handle.detach();
                }
                std::task::Poll::Ready(Err(SpawnCanceled))
            }
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

impl<T> Drop for Spawned<T> {
    fn drop(&mut self) {
        // If the future was dropped before completion, abort the spawned
        // task to stop the wasted CPU work. AbortHandle::abort is a no-op
        // after the task has already finished, so this is always safe.
        if let Some(handle) = self.abort.take() {
            handle.abort();
        }
    }
}

/// Spawn `fut` on the runtime and return a future that resolves to its
/// output. Cancellation propagates: dropping the returned future aborts
/// the spawned task. A spawned-task panic surfaces as `Err(SpawnCanceled)`
/// rather than a panic on `rx.await`.
#[cfg(not(target_arch = "wasm32"))]
fn spawn_oneshot<F, T>(
    rt: &dyn Runtime,
    fut: F,
) -> impl Future<Output = Result<T, SpawnCanceled>> + Send + 'static
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = futures::channel::oneshot::channel();
    let abort = rt.spawn(Box::pin(async move {
        let _ = tx.send(fut.await);
    }));
    Spawned {
        rx,
        abort: Some(abort),
    }
}

#[cfg(target_arch = "wasm32")]
fn spawn_oneshot<F, T>(
    rt: &dyn Runtime,
    fut: F,
) -> impl Future<Output = Result<T, SpawnCanceled>> + 'static
where
    F: Future<Output = T> + 'static,
    T: 'static,
{
    let (tx, rx) = futures::channel::oneshot::channel();
    let abort = rt.spawn(Box::pin(async move {
        let _ = tx.send(fut.await);
    }));
    Spawned {
        rx,
        abort: Some(abort),
    }
}

async fn encrypt_one_device(
    plaintext: &[u8],
    addr: &ProtocolAddress,
    session_store: &mut dyn crate::libsignal::protocol::SessionStore,
    identity_store: &mut dyn crate::libsignal::protocol::IdentityKeyStore,
    crypto_provider: Option<std::sync::Arc<dyn crate::libsignal::crypto::SymmetricCryptoProvider>>,
) -> Result<Option<EncryptOneResult>, Box<DeviceEncryptionError>> {
    let encrypted = if let Some(provider) = crypto_provider {
        crate::libsignal::protocol::message_encrypt_serialized_with_provider(
            &*provider,
            plaintext,
            addr,
            session_store,
            identity_store,
        )
        .await
    } else {
        crate::libsignal::protocol::message_encrypt_serialized(
            plaintext,
            addr,
            session_store,
            identity_store,
        )
        .await
    }
    .map_err(|source| {
        Box::new(DeviceEncryptionError::Encrypt {
            address: addr.to_string(),
            source,
        })
    })?;
    let (enc_type, is_prekey) = match encrypted.message_type() {
        crate::libsignal::protocol::CiphertextMessageType::Whisper => (stanza::ENC_TYPE_MSG, false),
        crate::libsignal::protocol::CiphertextMessageType::PreKey => (stanza::ENC_TYPE_PKMSG, true),
        _ => return Ok(None),
    };
    Ok(Some(EncryptOneResult {
        enc_type,
        is_prekey,
        pq_session: crate::types::jid::is_pq_session_address(addr),
        ciphertext: encrypted.into_serialized(),
    }))
}

/// Append one encrypt result to the raw fan-out output: an [`EncryptedDevice`]
/// on success, a logged skip on failure. Node-agnostic so both the message
/// `<to>` map and the voip offer share it.
fn push_raw_result(
    device_jid: &Jid,
    res: Result<Option<EncryptOneResult>, Box<DeviceEncryptionError>>,
    devices: &mut Vec<EncryptedDevice>,
    includes_prekey_message: &mut bool,
    recorded: &mut RecordedErrors,
    already_counted: &[Jid],
    unkeyed_at_encrypt: &mut u64,
) {
    match res {
        Ok(Some(one)) => {
            *includes_prekey_message |= one.is_prekey;
            devices.push(EncryptedDevice {
                device_jid: device_jid.clone(),
                enc_type: one.enc_type,
                is_prekey: one.is_prekey,
                pq_session: one.pq_session,
                ciphertext: one.ciphertext,
            });
        }
        Ok(None) => {}
        Err(error) => {
            log::warn!("Failed to encrypt for device: {error:#}. Skipping.");
            // A device session setup already gave up on was counted there;
            // counting it again here would report one drop as two. The list is
            // empty on every send that keyed everyone, so this is a no-op scan.
            if !already_counted.contains(device_jid) {
                *unkeyed_at_encrypt += 1;
            }
            recorded.record(error, device_jid.device == 0);
        }
    }
}

/// Map one [`EncryptedDevice`] to the message path's `<to><enc>` participant
/// node, applying the batch-level `mediatype` and `decrypt-fail` attrs. This is
/// exactly the wire shape the DM/peer fan-out produced before the raw split.
fn encrypted_device_to_participant_node(
    one: EncryptedDevice,
    mediatype: Option<&str>,
    decrypt_fail: DecryptFailVisibility,
) -> Node {
    // Built without `NodeBuilder` because the keys here are four distinct
    // literals fixed at compile time, and `attr` cannot know that: every
    // insert string-compares each key already present to reject a duplicate,
    // which for `<enc>` is six comparisons per device. `<enc>` also carries one
    // attr more than `AttrsVec` holds inline whenever a media send hides
    // decrypt failures, so the builder's empty default spilled to the heap
    // mid-insert; the count is known here, so the one allocation that case
    // still needs is made once, at the right size.
    let pq = one.pq_session;
    let mut enc_attrs = AttrsVec::with_capacity(
        2 + usize::from(mediatype.is_some())
            + usize::from(decrypt_fail.is_hidden())
            + usize::from(pq),
    );
    enc_attrs.push((Cow::Borrowed("v"), stanza::ENC_VERSION.into()));
    enc_attrs.push((Cow::Borrowed("type"), one.enc_type.into()));
    // `mediatype` is batch-level (same for every device) and originates as
    // a `&'static str`, so it's threaded here instead of cloned per result.
    if let Some(mt) = mediatype {
        enc_attrs.push((Cow::Borrowed("mediatype"), mt.into()));
    }
    if decrypt_fail.is_hidden() {
        enc_attrs.push((Cow::Borrowed("decrypt-fail"), "hide".into()));
    }
    if pq {
        enc_attrs.push((
            Cow::Borrowed("session_type"),
            stanza::PQ_SESSION_TYPE.into(),
        ));
    }
    let enc_node = Node {
        tag: Cow::Borrowed("enc"),
        attrs: Attrs(enc_attrs),
        content: Some(NodeContent::Bytes(one.ciphertext)),
    };

    let mut to_attrs = AttrsVec::with_capacity(1);
    to_attrs.push((Cow::Borrowed("jid"), one.device_jid.into()));
    Node {
        tag: Cow::Borrowed("to"),
        attrs: Attrs(to_attrs),
        content: Some(NodeContent::Nodes(vec![enc_node])),
    }
}

/// Per-device Signal sessions are independent (different ratchet state per
/// recipient), so this fans the encrypt loop out across tokio tasks bounded
/// by `ENCRYPT_FANOUT_CONCURRENCY`. Each task clones the store handles
/// (Arc bumps under the hood); the shared cache provides interior mutability.
///
/// Composition of [`ensure_sessions_for_devices`] (network: prekey fetch +
/// X3DH for missing sessions) and [`encrypt_for_devices_with_sessions`]
/// (CPU: the pairwise encrypt fan-out). Callers that must not hold a lock
/// across network I/O (the group sender-key chain lock) call the two phases
/// directly with the lock taken only around the second.
///
/// Callers must hold per-device session locks before calling this function —
/// concurrent ratchet mutations will corrupt Signal session state.
pub async fn encrypt_for_devices(
    runtime: &dyn Runtime,
    stores: &mut SignalStores<'_>,
    resolver: &dyn SendContextResolver,
    devices: &[Jid],
    plaintext_to_encrypt: &[u8],
    decrypt_fail: DecryptFailVisibility,
    mediatype: Option<&str>,
) -> Result<EncryptResult, SessionSetupError> {
    encrypt_for_devices_guarded(
        runtime,
        stores,
        resolver,
        devices,
        plaintext_to_encrypt,
        decrypt_fail,
        mediatype,
        crate::client::context::SessionLockGuard::none(),
    )
    .await
}

/// [`encrypt_for_devices`] bound to the caller's session locks: a cold
/// companion's bundle is validated against the alias those locks fence,
/// not whichever alias is current when the fetch returns.
#[allow(clippy::too_many_arguments)]
pub async fn encrypt_for_devices_guarded(
    runtime: &dyn Runtime,
    stores: &mut SignalStores<'_>,
    resolver: &dyn SendContextResolver,
    devices: &[Jid],
    plaintext_to_encrypt: &[u8],
    decrypt_fail: DecryptFailVisibility,
    mediatype: Option<&str>,
    session_guard: crate::client::context::SessionLockGuard,
) -> Result<EncryptResult, SessionSetupError> {
    let plan = ensure_sessions_for_devices_guarded(
        runtime,
        stores,
        resolver,
        devices,
        SessionSignalAddressing::Lookup,
        session_guard,
    )
    .await?;
    let attempt = encrypt_for_devices_with_sessions_detailed(
        runtime,
        stores,
        devices,
        plaintext_to_encrypt,
        decrypt_fail,
        mediatype,
        plan,
    )
    .await;
    report_encrypt_drops(resolver, attempt.unkeyed_at_encrypt);
    Ok(attempt.result)
}

/// Report the devices an encrypt fan-out dropped on its own, for callers that
/// hold a resolver. Session-setup drops are reported where they happen, so this
/// covers only the ones the fan-out is the first to see.
///
/// The "nothing to report" case lives here rather than at each call site, so a
/// resolver only ever sees a call that means something.
pub(crate) fn report_encrypt_drops(resolver: &dyn SendContextResolver, unkeyed_at_encrypt: u64) {
    if unkeyed_at_encrypt > 0 {
        resolver.on_unkeyable_devices(UnkeyableDevice::Encrypt, unkeyed_at_encrypt);
    }
}

/// What a fan-out reports back when its `<to><enc>` nodes went straight into
/// the caller's stanza buffer instead of a per-fan-out [`EncryptResult`].
///
/// Sealed for the same reason as [`super::PreparedDmStanza`]: nothing outside
/// the fan-out builds one, and the set of facts worth reporting still grows.
#[non_exhaustive]
pub struct EncryptFanoutSummary {
    pub includes_prekey_message: bool,
    /// True if any device returned 406 (unregistered) during prekey fetch.
    pub had_unregistered_device: bool,
    /// How many of the fan-out's devices produced a `<to><enc>` node. Compared
    /// against the device count the caller passed in, this is the only thing
    /// that separates a complete fan-out from one that dropped devices and
    /// still built a stanza.
    pub encrypted_devices: usize,
    /// A device 0 was addressed and produced nothing. For a DM this is the
    /// recipient's own phone, so the stanza reaches the server, gets acked, and
    /// arrives nowhere the recipient can read it.
    pub skipped_primary: bool,
    /// The devices that were addressed and produced no node, by name. Empty
    /// whenever the fan-out was complete, which is every send until one is
    /// not, so the common path allocates nothing. Named rather than counted
    /// because a repair has to tell a device that holds the message from one
    /// that was only addressed.
    pub dropped_devices: Vec<Jid>,
    /// First failure of the fan-out (session, prekey fetch or spawn), or `None`
    /// when every device produced a node. Already collected for the group
    /// path's detailed attempt, so a caller that turns "nothing encrypted"
    /// into an error can name the cause instead of reporting a bare count.
    pub first_error: Option<Box<DeviceEncryptionError>>,
}

/// [`encrypt_for_devices`] for a caller that already owns the buffer the nodes
/// belong in.
///
/// [`EncryptResult`] is shaped for the group path, which needs the encrypted
/// device list by name to pick the users whose device list to refresh. A DM
/// only needs to know how many of its devices made it and whether the primary
/// was one of them, which [`EncryptFanoutSummary`] answers without a list, so
/// it sizes one vector and lets each fan-out append into it: the per-fan-out
/// node vector and the device list it would otherwise carry are both work done
/// only to be moved and dropped.
#[allow(clippy::too_many_arguments)]
pub async fn encrypt_for_devices_into(
    runtime: &dyn Runtime,
    stores: &mut SignalStores<'_>,
    resolver: &dyn SendContextResolver,
    devices: &[Jid],
    plaintext_to_encrypt: &[u8],
    decrypt_fail: DecryptFailVisibility,
    mediatype: Option<&str>,
    participant_nodes: &mut Vec<Node>,
    signal_addresses: Option<&[Jid]>,
    pq_fanout: PqFanout,
    session_guard: crate::client::context::SessionLockGuard,
) -> Result<EncryptFanoutSummary, SessionSetupError> {
    let plan = ensure_sessions_for_devices_scoped(
        runtime,
        stores,
        resolver,
        devices,
        match signal_addresses {
            Some(addresses) => SessionSignalAddressing::Parallel(addresses),
            None => SessionSignalAddressing::Lookup,
        },
        session_guard,
        pq_fanout,
    )
    .await?;
    let RawEncryptAttempt {
        result: raw,
        first_error,
        ..
    } = encrypt_for_devices_with_sessions_raw_detailed(
        runtime,
        stores,
        devices,
        plaintext_to_encrypt,
        plan,
    )
    .await;
    report_encrypt_drops(resolver, raw.unkeyed_at_encrypt);

    let encrypted_devices = raw.devices.len();
    // Gated on the counts disagreeing so the send that keyed everyone -- every
    // send, until one does not -- pays a single comparison, no scan and no
    // allocation.
    let mut dropped_devices = Vec::new();
    if encrypted_devices < devices.len() {
        dropped_devices = devices
            .iter()
            .filter(|jid| !raw.devices.iter().any(|one| one.device_jid == **jid))
            .cloned()
            .collect();
    }
    let skipped_primary = dropped_devices.iter().any(|jid| jid.device == 0);

    participant_nodes.reserve(raw.devices.len());
    for one in raw.devices {
        participant_nodes.push(encrypted_device_to_participant_node(
            one,
            mediatype,
            decrypt_fail,
        ));
    }

    Ok(EncryptFanoutSummary {
        includes_prekey_message: raw.includes_prekey_message,
        had_unregistered_device: raw.had_unregistered_device,
        encrypted_devices,
        skipped_primary,
        dropped_devices,
        first_error,
    })
}

/// Session material prepared for one encrypt fan-out: per-index LID
/// encryption overrides (mirroring the `devices` slice it was built from)
/// plus whether any device 406'd during prekey fetch. Produced only by
/// [`ensure_sessions_for_devices`]; consumed by
/// [`encrypt_for_devices_with_sessions`] over the same `devices` slice.
pub struct SessionPlan {
    /// Keep group session locks alive in spawned tasks after caller cancellation.
    session_guard: crate::client::context::SessionLockGuard,
    /// Device count the plan was built for. Kept alongside the (possibly empty)
    /// override map so the "same slice" invariant is still checkable now that an
    /// override-free plan carries no vector at all.
    device_count: usize,
    /// Empty means "no device is overridden"; otherwise one slot per device.
    /// See [`record_encryption_override`].
    encryption_overrides: Vec<Option<Jid>>,
    /// Effective encryption address per device, parallel to the `devices` slice
    /// the plan was built from: rendered once by
    /// [`ensure_sessions_for_devices`] so the encrypt fan-out reuses it instead
    /// of formatting every device a second time. Empty for plans that predate
    /// the memo ([`SessionPlan::assume_ready`]); consumers fall back to
    /// rendering per device when the lengths disagree.
    effective_addresses: SmallVec<[ProtocolAddress; 1]>,
    /// Fingerprint of the exact device identities the memo was rendered from.
    /// Length alone cannot prove the memo belongs to this list — same length,
    /// different devices would silently encrypt to stale sessions — so the
    /// consume points verify it. Zero for [`SessionPlan::assume_ready`], whose
    /// memo is always empty and never consulted.
    device_fingerprint: u64,
    pub had_unregistered_device: bool,
    /// Devices the server rejected *by name*. Empty when the whole batch
    /// failed, since a batch-wide answer names nobody.
    ///
    /// Kept apart from the flag because they call for different recoveries: a
    /// named set says exactly which device lists are stale, while a batch-wide
    /// failure leaves the caller to infer it from what went unencrypted -- and
    /// inferring it when the server did name the devices would sweep in every
    /// device that merely lacked a bundle or failed session setup, refreshing
    /// unrelated users for no reason.
    pub rejected_devices: Vec<Jid>,
    /// Failures recorded during session setup, split by audience. See
    /// [`RecordedErrors`].
    recorded: RecordedErrors,
    /// Devices this plan already gave up on, and already counted. The encrypt
    /// fan-out skips them when tallying its own drops, so one dropped device is
    /// never reported as both a session-setup drop and an encrypt drop.
    ///
    /// Named devices rather than a flag, because "no session at encrypt" is not
    /// a usable proxy: libsignal reports a *degenerate stored* session as
    /// `SessionNotFound` too, and that one is the unusable-session case this
    /// batch exists to surface. Empty on the warm path and on
    /// [`SessionPlan::assume_ready`], so it costs no allocation there.
    unkeyed_devices: Vec<Jid>,
}

impl SessionPlan {
    /// A plan that performs no LID override and no prekey fetch: each device is
    /// encrypted against its own address as-is. For callers that already ensured
    /// sessions out-of-band (the voip offer asserts sessions before encrypting)
    /// and must not touch the network during the encrypt fan-out.
    pub fn assume_ready(device_count: usize) -> Self {
        Self {
            session_guard: crate::client::context::SessionLockGuard::none(),
            device_count,
            encryption_overrides: Vec::new(),
            effective_addresses: SmallVec::new(),
            device_fingerprint: 0,
            had_unregistered_device: false,
            rejected_devices: Vec::new(),
            recorded: RecordedErrors::default(),
            unkeyed_devices: Vec::new(),
        }
    }
}

/// `has_session`, counting the whole fan-out as unkeyable if the store cannot
/// answer.
///
/// A store failure abandons the plan before any device is keyed, and a
/// best-effort group send then carries on distributing to nobody, so without
/// this the loudest local fault a send can hit would move no counter at all.
/// Every device is affected, not just the one being probed: the error takes the
/// plan with it.
async fn has_session_or_report(
    session_store: &(dyn CloneableSessionStore + Send + Sync),
    addr: &ProtocolAddress,
    resolver: &dyn SendContextResolver,
    devices: &[Jid],
) -> Result<bool, crate::libsignal::protocol::SignalProtocolError> {
    match wacore_libsignal::protocol::has_session(session_store, addr).await {
        Ok(present) => Ok(present),
        Err(error) => {
            resolver.on_unkeyable_devices(UnkeyableDevice::SessionLookup, devices.len() as u64);
            Err(error)
        }
    }
}

/// The LID address recorded for `index`, or `None` when that device encrypts
/// against its own JID. Indexing tolerates the empty (no-override) map, which
/// is what a warm send carries.
fn encryption_override_at(overrides: &[Option<Jid>], index: usize) -> Option<&Jid> {
    overrides.get(index).and_then(Option::as_ref)
}

/// Identity fingerprint of the device list a [`SessionPlan`] memo was rendered
/// from: FNV-1a over each device's user, server and device id. Compared at the
/// consume points so a plan can never serve a same-length, different-identity
/// list its renders do not belong to. No dependency and no allocation; the
/// release build never calls it (see the `debug_assert` at the consume site).
fn device_list_fingerprint(devices: &[Jid]) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    let mut hash = FNV_OFFSET;
    for device in devices {
        for byte in device.user.as_str().as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        hash ^= device.server as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
        hash ^= u64::from(device.device);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Effective encryption address for `devices[index]`: the render
/// [`ensure_sessions_for_devices`] memoized in the plan, cloned out (an inline
/// value, so the clone is a memcpy, not an allocation). A plan without a memo
/// for this device — [`SessionPlan::assume_ready`], or a length mismatch that
/// means the plan was built for a different slice — renders on the spot, which
/// is what every path did before the memo existed.
fn encrypt_address_at(
    effective_addresses: &[ProtocolAddress],
    overrides: &[Option<Jid>],
    devices: &[Jid],
    index: usize,
) -> ProtocolAddress {
    if let Some(addr) = effective_addresses.get(index) {
        return addr.clone();
    }
    encryption_override_at(overrides, index)
        .unwrap_or(&devices[index])
        .to_protocol_address()
}

/// Record a per-index LID override, materializing the map on its first entry.
///
/// A steady-state send overrides nothing, so the all-`None` vector it would
/// otherwise allocate (once per encrypt fan-out, twice per DM that also has
/// companion devices) never exists.
fn record_encryption_override(
    overrides: &mut Vec<Option<Jid>>,
    device_count: usize,
    index: usize,
    jid: Jid,
) {
    if overrides.is_empty() {
        overrides.resize(device_count, None);
    }
    overrides[index] = Some(jid);
}

/// Resolve LID overrides and establish missing Signal sessions (prekey
/// fetch + X3DH) for `devices`. This is the network half of the encrypt
/// fan-out and touches only session/identity state — never a sender-key
/// chain — so group sends run it before taking the chain lock.
#[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.send.ensure_sessions", level = "debug", skip_all, fields(count = devices.len()), err(Debug)))]
pub async fn ensure_sessions_for_devices(
    runtime: &dyn Runtime,
    stores: &mut SignalStores<'_>,
    resolver: &dyn SendContextResolver,
    devices: &[Jid],
) -> Result<SessionPlan, SessionSetupError> {
    ensure_sessions_for_devices_resolved(runtime, stores, resolver, devices, None).await
}

/// How session planning obtains each device's Signal address.
///
/// - `Lookup`: resolve per device, as before.
/// - `Parallel`: the caller resolved every device (`slice[i]` is what
///   `devices[i]` encrypts under, itself when no upgrade applies), so no
///   mapping is looked up. A slice not parallel to `devices` degrades to
///   `Lookup` inside planning, where resolving per device is always correct.
/// - `Frozen`: sparse `(wire device, frozen Signal address)` overrides,
///   sorted by the canonical device key of the wire device. A listed device
///   is bound to its frozen address end to end — session probe, cold bundle
///   fetch, account check and installation all name the frozen address, and
///   a session stored under the wire device is never substituted, because
///   the wire identity may have been remapped to another account since the
///   pair was verified. Every other device resolves per device exactly as
///   `Lookup` does, so one device without a frozen entry never discards
///   another device's.
pub(crate) enum SessionSignalAddressing<'a> {
    Lookup,
    Parallel(&'a [Jid]),
    Frozen(&'a [(Jid, Jid)]),
}

/// [`ensure_sessions_for_devices`] for a caller that already resolved each
/// device's Signal address: `signal_addresses[i]` is what `devices[i]`
/// encrypts under (the device itself when no LID upgrade applies), so no
/// mapping is looked up here. `None` resolves per device as before.
pub async fn ensure_sessions_for_devices_resolved(
    runtime: &dyn Runtime,
    stores: &mut SignalStores<'_>,
    resolver: &dyn SendContextResolver,
    devices: &[Jid],
    signal_addresses: Option<&[Jid]>,
) -> Result<SessionPlan, SessionSetupError> {
    ensure_sessions_for_devices_guarded(
        runtime,
        stores,
        resolver,
        devices,
        match signal_addresses {
            Some(addresses) => SessionSignalAddressing::Parallel(addresses),
            None => SessionSignalAddressing::Lookup,
        },
        crate::client::context::SessionLockGuard::none(),
    )
    .await
}

/// Share the caller's session locks with every spawned installer and encryptor.
pub(crate) async fn ensure_sessions_for_devices_guarded(
    runtime: &dyn Runtime,
    stores: &mut SignalStores<'_>,
    resolver: &dyn SendContextResolver,
    devices: &[Jid],
    signal_addressing: SessionSignalAddressing<'_>,
    session_guard: crate::client::context::SessionLockGuard,
) -> Result<SessionPlan, SessionSetupError> {
    ensure_sessions_for_devices_scoped(
        runtime,
        stores,
        resolver,
        devices,
        signal_addressing,
        session_guard,
        PqFanout::ClassicOnly,
    )
    .await
}

/// [`ensure_sessions_for_devices_guarded`] for a 1:1 fan-out that may use
/// PQ sessions. With [`PqFanout::AllowPq`], a device's existing PQ session wins over
/// its classic one (`WAWebPQSessionScope.resolvePqSendScope`). Sessions this
/// fan-out creates itself stay classic: the host builds PQ sessions before
/// the fan-out, from bundles fetched with `pqsupport`.
async fn ensure_sessions_for_devices_scoped(
    runtime: &dyn Runtime,
    stores: &mut SignalStores<'_>,
    resolver: &dyn SendContextResolver,
    devices: &[Jid],
    signal_addressing: SessionSignalAddressing<'_>,
    session_guard: crate::client::context::SessionLockGuard,
    pq_fanout: PqFanout,
) -> Result<SessionPlan, SessionSetupError> {
    // A parallel list that is not parallel to `devices` cannot be indexed by
    // device; resolving per device is always correct, so that is the fallback
    // in every build rather than a debug-only assertion that would make a
    // malformed caller panic in tests and silently degrade in release.
    let signal_addressing = match signal_addressing {
        SessionSignalAddressing::Parallel(addresses) if addresses.len() == devices.len() => {
            SessionSignalAddressing::Parallel(addresses)
        }
        SessionSignalAddressing::Frozen(pairs) => SessionSignalAddressing::Frozen(pairs),
        _ => SessionSignalAddressing::Lookup,
    };
    // The frozen address for a wire device, when this fan-out froze one.
    // A binary search over the sparse slice, paid only in `Frozen` mode.
    let frozen_for = |device: &Jid| match signal_addressing {
        SessionSignalAddressing::Frozen(pairs) => {
            resolved_devices::frozen_signal_for_pairs(pairs, device)
        }
        _ => None,
    };
    // Per-device LID upgrade map: encryption_overrides[i] mirrors devices[i].
    // None = use devices[i] as-is; Some(jid) = use this LID-upgraded version.
    // The Vec replaces a HashMap<&Jid, Jid> that paid hash + alloc per insert
    // and per get (~666 of each on a large group). Plain Vec<Option<Jid>> is
    // direct indexing and contiguous memory. Both vectors stay unallocated
    // until something is actually recorded in them, which on a warm send is
    // never.
    let mut encryption_overrides: Vec<Option<Jid>> = Vec::new();
    // Indices into `devices` for those needing prekey fetch.
    let mut indices_needing_prekeys: Vec<usize> = Vec::new();
    let mut had_406 = false;
    let mut rejected_devices: Vec<Jid> = Vec::new();
    // Stays unallocated unless a device is actually dropped.
    let mut unkeyed_devices: Vec<Jid> = Vec::new();
    let mut recorded = RecordedErrors::default();

    // Resolve every device's LID upgrade up front: the prefetch below and the
    // probe loop both index by device, and resolving twice would pay the
    // mapping lookup (a boxed `async_trait` call into an async-locked cache) N
    // extra times. A caller-resolved address that equals the device is "no
    // upgrade", the same answer the lookup gives.
    let mut lid_upgrades = SmallVec::<[Option<Cow<'_, Jid>>; 1]>::with_capacity(devices.len());
    for (idx, device_jid) in devices.iter().enumerate() {
        // A frozen entry wins with no lookup. Every other device, frozen
        // slice or not, keeps the per-device lookup: in `Parallel` mode the
        // caller already resolved it (itself means no upgrade), and in
        // `Lookup` and uncovered `Frozen` cases a PN device upgrades through
        // the current mapping.
        let frozen = frozen_for(device_jid);
        lid_upgrades.push(if let Some(addr) = frozen {
            Some(Cow::Borrowed(addr))
        } else {
            match signal_addressing {
                SessionSignalAddressing::Parallel(addrs) => {
                    let addr = &addrs[idx];
                    (addr != device_jid).then_some(Cow::Borrowed(addr))
                }
                _ if device_jid.is_pn() => resolver
                    .get_lid_for_phone(&device_jid.user)
                    .await
                    .map(|lid_user| Cow::Owned(Jid::lid_device(lid_user, device_jid.device))),
                _ => None,
            }
        });
    }

    // Render every candidate address once: `candidates[i]` is what `devices[i]`
    // probes under, with the LID upgrades appended after (their positions in
    // `lid_addr_of`). The probe loop and the encrypt fan-out both consume these
    // renders, so no device formats its address twice per send anymore.
    let mut candidates = SmallVec::<[ProtocolAddress; 2]>::with_capacity(
        devices.len()
            + lid_upgrades
                .iter()
                .filter(|upgrade| upgrade.is_some())
                .count(),
    );
    for device_jid in devices.iter() {
        candidates.push(device_jid.to_protocol_address());
    }
    let mut lid_addr_of = SmallVec::<[Option<usize>; 1]>::with_capacity(devices.len());
    for upgrade in &lid_upgrades {
        match upgrade {
            Some(lid_jid) => {
                lid_addr_of.push(Some(candidates.len()));
                candidates.push(lid_jid.to_protocol_address());
            }
            None => lid_addr_of.push(None),
        }
    }

    // One backend round-trip for the whole fan-out instead of one per cold
    // device: the probes below (and the encrypt checkouts after them) then hit
    // cache. Best-effort — a failure falls through to the per-device paths,
    // which report it with its address attached.
    if let Err(error) = stores.session_store.prefetch_sessions(&candidates).await {
        log::debug!("session prefetch failed, falling back to per-device loads: {error}");
    }

    // The effective encryption address per device, parallel to `devices`: the
    // single render the encrypt fan-out reuses.
    let mut effective_addresses = SmallVec::with_capacity(devices.len());

    for (idx, device_jid) in devices.iter().enumerate() {
        if pq_fanout.allows_pq() {
            let encryption_jid = lid_upgrades[idx].as_deref().unwrap_or(device_jid);
            if let Some(pq_address) = crate::types::jid::pq_send_address(encryption_jid)
                && has_session_or_report(stores.session_store, &pq_address, resolver, devices)
                    .await?
            {
                if let Some(lid_jid) = lid_upgrades[idx].as_deref() {
                    record_encryption_override(
                        &mut encryption_overrides,
                        devices.len(),
                        idx,
                        lid_jid.clone(),
                    );
                }
                effective_addresses.push(pq_address);
                continue;
            }
        }

        // WhatsApp Web's SignalAddress.toString() normalizes PN → LID before
        // creating signal addresses. We do the same: check LID session FIRST.
        // This prevents using stale PN sessions when a newer LID session exists.
        if let (Some(lid_jid), Some(lid_addr_idx)) =
            (lid_upgrades[idx].as_deref(), lid_addr_of[idx])
            && has_session_or_report(
                stores.session_store,
                &candidates[lid_addr_idx],
                resolver,
                devices,
            )
            .await?
        {
            log::debug!(
                "Using LID session {} for PN {} (LID-first lookup)",
                lid_jid.observe(),
                device_jid.observe()
            );
            record_encryption_override(
                &mut encryption_overrides,
                devices.len(),
                idx,
                lid_jid.clone(),
            );
            effective_addresses.push(candidates[lid_addr_idx].clone());
            continue;
        }

        // A frozen device never falls back to a session stored under its
        // wire address: that session may belong to the account the wire
        // identity was remapped to after verification.
        if frozen_for(device_jid).is_none()
            && has_session_or_report(stores.session_store, &candidates[idx], resolver, devices)
                .await?
        {
            effective_addresses.push(candidates[idx].clone());
            continue;
        }

        // No session found - need to fetch prekeys and create session, naming
        // the planned Signal address below (see `jids_for_fetch`).
        if let (Some(lid_jid), Some(lid_addr_idx)) = (
            lid_upgrades[idx].clone().map(Cow::into_owned),
            lid_addr_of[idx],
        ) {
            log::debug!(
                "Will create LID session {} for PN {} (no existing session)",
                lid_jid.observe(),
                device_jid.observe()
            );
            effective_addresses.push(candidates[lid_addr_idx].clone());
            record_encryption_override(&mut encryption_overrides, devices.len(), idx, lid_jid);
        } else {
            effective_addresses.push(candidates[idx].clone());
        }
        indices_needing_prekeys.push(idx);
    }

    if !indices_needing_prekeys.is_empty() {
        log::debug!(
            "Fetching prekeys for {} devices without sessions",
            indices_needing_prekeys.len()
        );
        // Materialize the Jid slice for the resolver call. fetch_prekeys
        // wants &[Jid]; same per-device clone count as the previous Vec
        // model, just sourced from the indices.
        // Fetch identities, parallel to `indices_needing_prekeys`: the planned
        // Signal address (frozen or LID-upgraded where planning chose one, the
        // wire device otherwise). Naming the wire PN would let a remap learned
        // after planning hand back another account's bundle, certified against
        // that account's key, to install under the planned LID. The wire device
        // stays the reported identity for drops/rejections.
        let jids_for_fetch: Vec<Jid> = indices_needing_prekeys
            .iter()
            .map(|&i| lid_upgrades[i].as_deref().unwrap_or(&devices[i]).clone())
            .collect();
        // Devices whose drop the fetch already counted, so the per-device
        // branch below does not report one drop twice: a rejection *is* the
        // reason that device's bundle is missing.
        let mut server_named: Vec<crate::prekeys::RejectedDevice> = Vec::new();
        let mut batch_refused = false;
        // A batch-wide 406 is all-or-nothing — per-device retries just wasted
        // N·RTT with the same failure. Mark `had_406` so the caller invalidates
        // the users and the next send re-fetches. Matches WA Web's
        // `GroupSkmsgJob`: log, continue without those devices.
        //
        // A per-device rejection is the better-informed case: the server names
        // the device in its own `<user>`, so it sets the same flag without
        // condemning the rest of the batch.
        let mut prekey_bundles =
            match resolver
                .fetch_prekeys_for_identity_check_guarded(&jids_for_fetch, &session_guard)
                .await
            {
                Ok(outcome) => {
                    for device in &outcome.rejected {
                        resolver.on_unkeyable_devices(UnkeyableDevice::Rejected(device.code), 1);
                    }
                    // A named 406 for a requested primary with no bundle is
                    // that primary's concrete failure, ahead of the secondary
                    // session-not-found its encrypt produces. It fills only
                    // the primary slot, so the shared first error keeps its
                    // published meaning for DM and the other policies.
                    if outcome.rejected.iter().any(|device| {
                        device.code == UNREGISTERED_DEVICE_CODE && device.jid.device == 0
                    }) {
                        let rejected: HashSet<&Jid> = outcome
                            .rejected
                            .iter()
                            .filter(|device| device.code == UNREGISTERED_DEVICE_CODE)
                            .map(|device| &device.jid)
                            .collect();
                        for jid in &jids_for_fetch {
                            if jid.device == 0
                                && rejected.contains(jid)
                                && !outcome.bundles.contains_key(jid)
                            {
                                recorded.record_primary(Box::new(DeviceEncryptionError::Resolver(
                                    crate::client::context::SendContextError::Server(
                                        crate::request::ServerErrorCode {
                                            code: UNREGISTERED_DEVICE_CODE,
                                            text: String::new(),
                                            error_type: None,
                                            backoff: None,
                                        },
                                    ),
                                )));
                                break;
                            }
                        }
                    }
                    // Rejections name fetch identities; report the wire
                    // device, which is what device-list invalidation keys on.
                    rejected_devices.extend(
                        outcome
                            .rejected
                            .iter()
                            .filter(|device| device.code == UNREGISTERED_DEVICE_CODE)
                            .map(|device| {
                                jids_for_fetch
                                    .iter()
                                    .position(|fetch| fetch == &device.jid)
                                    .map_or_else(
                                        || device.jid.clone(),
                                        |pos| devices[indices_needing_prekeys[pos]].clone(),
                                    )
                            }),
                    );
                    if !rejected_devices.is_empty() {
                        log::debug!(
                            "prekey fetch rejected {} of {} device(s) by name",
                            rejected_devices.len(),
                            jids_for_fetch.len()
                        );
                        had_406 = true;
                    }
                    server_named = outcome.rejected;
                    outcome.bundles
                }
                Err(e)
                    if e.server_error()
                        .is_some_and(|server| server.code == UNREGISTERED_DEVICE_CODE) =>
                {
                    // No server prekeys for these devices this round; the next send
                    // re-fetches. Debug, not warn — a batch 406 would otherwise flood the log.
                    log::debug!(
                        "Prekey fetch returned 406 for {} device(s); skipping them this round",
                        jids_for_fetch.len()
                    );
                    had_406 = true;
                    // The refusal answers for the whole batch, so every device in it
                    // is unkeyable for that reason rather than for an absent bundle.
                    // Its own reason, not `Rejected`: the batch names nobody, so
                    // this is an attribution and must not read as a per-device fact.
                    batch_refused = true;
                    resolver.on_unkeyable_devices(
                        UnkeyableDevice::BatchRefused,
                        jids_for_fetch.len() as u64,
                    );
                    // Best-effort callers still skip these devices, while a required
                    // distribution can surface the typed server failure without
                    // reconstructing it or reducing the source chain to a string.
                    recorded.record(
                        Box::new(DeviceEncryptionError::Resolver(e)),
                        jids_for_fetch.iter().any(|jid| jid.device == 0),
                    );
                    std::collections::HashMap::new()
                }
                Err(e) => {
                    // A timeout, a transport failure or a 429/5xx leaves the same
                    // devices unkeyed as a refusal does, and a best-effort group
                    // send swallows this error and distributes to nobody. Counting
                    // only the refusal would make the signal go quiet during the
                    // outage that needs it loudest.
                    resolver.on_unkeyable_devices(
                        UnkeyableDevice::FetchFailed,
                        jids_for_fetch.len() as u64,
                    );
                    return Err(e.into());
                }
            };

        // Account locks owned by the host cover this recheck and every spawned
        // installation. A bundle authenticated before a rotation is discarded.
        // `jid` is the fetch identity, so a planned LID's bundle is checked
        // against that account, never the wire identity's current mapping.
        for jid in &jids_for_fetch {
            if let Some(bundle) = prekey_bundles.get(jid)
                && let Err(error) = resolver
                    .validate_prekey_account_identity(jid, bundle, &session_guard)
                    .await
            {
                log::warn!(
                    "Discarding stale prekey bundle for {}: {error}",
                    jid.observe()
                );
                prekey_bundles.remove(jid);
            }
        }

        // Parallel session establishment via process_prekey_bundle. Each
        // recipient device has an independent Signal session and an
        // independent prekey bundle, so the X3DH derivations run on
        // ENCRYPT_FANOUT_CONCURRENCY tasks. One task per chunk, not per
        // device, as in the encrypt fan-out below: spawning per device cost a
        // task, a oneshot channel, a boxed future and two boxed store clones
        // for every device of a cold cohort, which is exactly when the cohort
        // is largest. `process_prekey_bundle` writes through the Arc-backed
        // cache, so one store clone serving a whole chunk persists every
        // session it establishes.
        let prekey_bundles = std::sync::Arc::new(prekey_bundles);
        let total = indices_needing_prekeys.len();
        let num_chunks = ENCRYPT_FANOUT_CONCURRENCY.min(total);

        let mut in_flight: FuturesUnordered<_> = FuturesUnordered::new();
        for chunk_idx in 0..num_chunks {
            let chunk_start = chunk_idx * total / num_chunks;
            let chunk_end = (chunk_idx + 1) * total / num_chunks;
            // The 'static task can't borrow devices/encryption_overrides.
            // `encryption_jid` is `None` when the device keys under its own
            // address. A job carries both identities when they differ: the
            // fetch identity keys the bundle map, the wire device is what a
            // drop reports; when they are the same JID only one clone rides.
            let jobs: Vec<(Jid, Option<Jid>, Option<Jid>, bool)> = (chunk_start..chunk_end)
                .map(|spawn_idx| {
                    let idx = indices_needing_prekeys[spawn_idx];
                    let lookup_jid = jids_for_fetch[spawn_idx].clone();
                    let wire_jid = (devices[idx] != lookup_jid).then(|| devices[idx].clone());
                    let encryption_jid =
                        encryption_override_at(&encryption_overrides, idx).cloned();
                    let counted_at_fetch =
                        batch_refused || server_named.iter().any(|device| device.jid == lookup_jid);
                    (lookup_jid, wire_jid, encryption_jid, counted_at_fetch)
                })
                .collect();
            let bundles = prekey_bundles.clone();
            let mut session_store = stores.session_store.clone_box();
            let mut identity_store = stores.identity_store.clone_box();

            let task_guard = session_guard.clone();
            let task = spawn_oneshot(runtime, async move {
                let _session_guard = task_guard;
                let mut addr = crate::types::jid::make_reusable_protocol_address();
                let mut rng = rand::make_rng::<rand::rngs::StdRng>();
                let mut out = Vec::with_capacity(jobs.len());
                for (lookup_jid, wire_jid, encryption_jid, counted_at_fetch) in jobs {
                    encryption_jid
                        .as_ref()
                        .unwrap_or(&lookup_jid)
                        .reset_protocol_address(&mut addr);

                    let Some(bundle) = bundles.get(&lookup_jid) else {
                        // No key material this round (usually the 406 cascade); the next
                        // send re-fetches. Debug avoids one warn per skipped device.
                        log::debug!(
                            "No pre-key bundle returned for device {}. This device will be skipped for encryption.",
                            addr
                        );
                        out.push(SessionOutcome::Dropped {
                            jid: wire_jid.unwrap_or(lookup_jid),
                            reason: (!counted_at_fetch).then_some(UnkeyableDevice::NoBundle),
                            error: None,
                        });
                        continue;
                    };

                    // These sessions are classic; a Kyber key the server sent
                    // anyway must not turn one into a PQXDH session.
                    let classic;
                    let bundle = if bundle.has_kyber_pre_key() {
                        classic = bundle.clone().without_kyber_pre_key();
                        &classic
                    } else {
                        bundle
                    };

                    // No UntrustedIdentity recovery: WA Web's isTrustedIdentity is
                    // unconditional Ok(true) (TOFU), and save_identity inside
                    // process_prekey_bundle persists rotations transparently.
                    out.push(
                        match process_prekey_bundle(
                            &addr,
                            &mut *session_store,
                            &mut *identity_store,
                            bundle,
                            &mut rng,
                            UsePQRatchet::No,
                        )
                        .await
                        {
                            // Surface a replaced identity so the caller can react
                            // (resolver has no 'static handle into this spawned task).
                            Ok(change) => SessionOutcome::Established(
                                change
                                    .is_changed()
                                    .then(|| (encryption_jid.unwrap_or(lookup_jid), change)),
                            ),
                            Err(error) => SessionOutcome::Dropped {
                                jid: wire_jid.unwrap_or(lookup_jid),
                                reason: Some(UnkeyableDevice::SessionSetup),
                                error: Some(Box::new(DeviceEncryptionError::SessionSetup {
                                    address: addr.to_string(),
                                    source: error,
                                })),
                            },
                        },
                    );
                }
                out
            });
            in_flight.push(async move { (chunk_start, chunk_end, task.await) });
        }
        while let Some((chunk_start, chunk_end, spawn_result)) = in_flight.next().await {
            let outcomes = match spawn_result {
                Ok(outcomes) => outcomes,
                Err(_) => {
                    // The task took the devices' identities with it, so these
                    // drops cannot join `unkeyed_devices` — and must not be
                    // counted here either, or the encrypt fan-out (which will
                    // fail for the same devices) would count them a second time.
                    let chunk_len = chunk_end - chunk_start;
                    log::warn!(
                        "Session-establishment task did not deliver a result; skipping {chunk_len} device(s)."
                    );
                    let chunk_has_primary = indices_needing_prekeys[chunk_start..chunk_end]
                        .iter()
                        .any(|&idx| devices[idx].device == 0);
                    recorded.record(
                        Box::new(DeviceEncryptionError::TaskCanceled),
                        chunk_has_primary,
                    );
                    continue;
                }
            };
            for outcome in outcomes {
                match outcome {
                    // Some(jid) => establishing this session replaced a stored
                    // identity; notify the client so it can react off-path.
                    SessionOutcome::Established(Some((changed_jid, change))) => {
                        resolver.on_local_identity_change_with_keys(&changed_jid, change)
                    }
                    SessionOutcome::Established(None) => {}
                    // Isolate the failure to this device so one participant can't abort
                    // the cohort's SKDM (matching WA Web GroupKeyDistributionMsg's
                    // per-device try/catch). The sessionless device is dropped by the
                    // fan-out below, which skips it when tallying its own drops.
                    SessionOutcome::Dropped { jid, reason, error } => {
                        if let Some(reason) = reason {
                            resolver.on_unkeyable_devices(reason, 1);
                        }
                        let dropped_is_primary = jid.device == 0;
                        unkeyed_devices.push(jid);
                        if let Some(error) = error {
                            log::warn!(
                                "Group session setup failed for a device, skipping it: {error}"
                            );
                            recorded.record(error, dropped_is_primary);
                        }
                    }
                }
            }
        }
    }

    Ok(SessionPlan {
        session_guard,
        device_count: devices.len(),
        encryption_overrides,
        effective_addresses,
        device_fingerprint: device_list_fingerprint(devices),
        had_unregistered_device: had_406,
        rejected_devices,
        recorded,
        unkeyed_devices,
    })
}

/// CPU half of the encrypt fan-out: pairwise-encrypt `plaintext_to_encrypt`
/// for each device using sessions prepared by [`ensure_sessions_for_devices`]
/// over the same `devices` slice. No resolver, no network — safe to run
/// under locks that must not span I/O. A device whose session is still
/// missing (e.g. its bundle was absent) fails its encrypt and is skipped,
/// matching the combined path's behavior.
///
/// Holding no resolver, this cannot report the devices it skipped. Every
/// in-tree path goes through [`encrypt_for_devices`], [`encrypt_for_devices_into`]
/// or the raw variant instead; a caller that wants the tally wants
/// [`encrypt_for_devices_with_sessions_raw`], whose result carries it.
pub async fn encrypt_for_devices_with_sessions(
    runtime: &dyn Runtime,
    stores: &mut SignalStores<'_>,
    devices: &[Jid],
    plaintext_to_encrypt: &[u8],
    decrypt_fail: DecryptFailVisibility,
    mediatype: Option<&str>,
    plan: SessionPlan,
) -> EncryptResult {
    encrypt_for_devices_with_sessions_detailed(
        runtime,
        stores,
        devices,
        plaintext_to_encrypt,
        decrypt_fail,
        mediatype,
        plan,
    )
    .await
    .result
}

#[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.send.encrypt_fanout", level = "debug", skip_all, fields(count = devices.len())))]
pub(crate) async fn encrypt_for_devices_with_sessions_detailed(
    runtime: &dyn Runtime,
    stores: &mut SignalStores<'_>,
    devices: &[Jid],
    plaintext_to_encrypt: &[u8],
    decrypt_fail: DecryptFailVisibility,
    mediatype: Option<&str>,
    plan: SessionPlan,
) -> EncryptAttempt {
    let RawEncryptAttempt {
        result: raw,
        first_error,
        first_error_is_primary,
        primary_first_error,
    } = encrypt_for_devices_with_sessions_raw_detailed(
        runtime,
        stores,
        devices,
        plaintext_to_encrypt,
        plan,
    )
    .await;
    let unkeyed_at_encrypt = raw.unkeyed_at_encrypt;

    // Map each ciphertext to the message path's `<to><enc>` node, preserving the
    // raw fan-out order so the wire output is identical to the pre-split path.
    // `encrypted_devices` mirrors `participant_nodes` index-for-index, as before.
    let mut participant_nodes = Vec::with_capacity(raw.devices.len());
    let mut encrypted_devices = Vec::with_capacity(raw.devices.len());
    for one in raw.devices {
        // Both lists need the JID by value (`NodeValue::Jid` owns one), so one
        // copy is the floor. It is a `CompactString` that holds every phone and
        // LID user inline, so the copy is a move of the struct, not a heap
        // round trip.
        encrypted_devices.push(one.device_jid.clone());
        participant_nodes.push(encrypted_device_to_participant_node(
            one,
            mediatype,
            decrypt_fail,
        ));
    }

    EncryptAttempt {
        result: EncryptResult {
            participant_nodes,
            includes_prekey_message: raw.includes_prekey_message,
            encrypted_devices,
            had_unregistered_device: raw.had_unregistered_device,
            // The raw result is consumed here, so its rejection list can be
            // handed over rather than duplicated.
            rejected_devices: raw.rejected_devices,
        },
        first_error,
        first_error_is_primary,
        primary_first_error,
        unkeyed_at_encrypt,
    }
}

/// Node-agnostic core of the encrypt fan-out: pairwise-encrypt
/// `plaintext_to_encrypt` for each device using sessions prepared by
/// [`ensure_sessions_for_devices`] over the same `devices` slice, returning the
/// per-device ciphertexts. No resolver, no network, no node-building — safe to
/// run under locks that must not span I/O. A device whose session is still
/// missing (e.g. its bundle was absent) fails its encrypt and is skipped.
/// Same parallel fan-out + skip-on-fail contract as the message path.
pub async fn encrypt_for_devices_with_sessions_raw(
    runtime: &dyn Runtime,
    stores: &mut SignalStores<'_>,
    devices: &[Jid],
    plaintext_to_encrypt: &[u8],
    plan: SessionPlan,
) -> EncryptForDevicesRaw {
    encrypt_for_devices_with_sessions_raw_detailed(
        runtime,
        stores,
        devices,
        plaintext_to_encrypt,
        plan,
    )
    .await
    .result
}

#[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.send.encrypt_fanout_raw", level = "debug", skip_all, fields(count = devices.len())))]
async fn encrypt_for_devices_with_sessions_raw_detailed(
    runtime: &dyn Runtime,
    stores: &mut SignalStores<'_>,
    devices: &[Jid],
    plaintext_to_encrypt: &[u8],
    plan: SessionPlan,
) -> RawEncryptAttempt {
    debug_assert_eq!(
        plan.device_count,
        devices.len(),
        "SessionPlan built for a different device list"
    );
    // Same length is not same list: the memo is parallel to the exact
    // identities it was rendered from, and serving it to different devices
    // would encrypt to stale sessions. Unreachable by construction — the memo
    // field is private, `assume_ready` (the only cross-crate constructor)
    // leaves it empty, and every in-tree flow consumes the plan over the slice
    // it was built from — so this stays a debug check and release pays nothing.
    // An empty memo (`assume_ready`) always falls back to per-device rendering.
    debug_assert!(
        plan.effective_addresses.is_empty()
            || plan.device_fingerprint == device_list_fingerprint(devices),
        "SessionPlan consumed with different device identities than built from"
    );
    let SessionPlan {
        session_guard,
        device_count: _,
        encryption_overrides,
        effective_addresses,
        device_fingerprint: _,
        had_unregistered_device,
        rejected_devices,
        mut recorded,
        unkeyed_devices,
    } = plan;

    let mut encrypted = Vec::with_capacity(devices.len());
    let mut includes_prekey_message = false;
    let mut unkeyed_at_encrypt = 0u64;

    // The wire-order of `<to>` participants does not need to match the input
    // device order: WA Web's `phash` (computed both client and server side)
    // sorts before hashing, as does our `participant_list_hash`.
    if devices.len() <= INLINE_ENCRYPT_DEVICES {
        for (idx, device) in devices.iter().enumerate() {
            let addr =
                encrypt_address_at(&effective_addresses, &encryption_overrides, devices, idx);
            let res = encrypt_one_device(
                plaintext_to_encrypt,
                &addr,
                &mut *stores.session_store,
                &mut *stores.identity_store,
                runtime.crypto_provider(),
            )
            .await;
            push_raw_result(
                device,
                res,
                &mut encrypted,
                &mut includes_prekey_message,
                &mut recorded,
                &unkeyed_devices,
                &mut unkeyed_at_encrypt,
            );
        }
    } else {
        let total = devices.len();
        let num_chunks = ENCRYPT_FANOUT_CONCURRENCY.min(total);
        // Only Signal addresses cross the task boundary. The wire JIDs can differ
        // after a LID upgrade and stay with the caller until each chunk returns.
        struct EncryptBatch {
            plaintext: Vec<u8>,
            addresses: Vec<ProtocolAddress>,
        }
        let addresses = if effective_addresses.len() == total {
            effective_addresses.into_vec()
        } else {
            (0..total)
                .map(|idx| {
                    encrypt_address_at(&effective_addresses, &encryption_overrides, devices, idx)
                })
                .collect()
        };
        let batch = std::sync::Arc::new(EncryptBatch {
            plaintext: plaintext_to_encrypt.to_vec(),
            addresses,
        });

        let mut in_flight: FuturesUnordered<_> = FuturesUnordered::new();
        // Index partitioning gives exactly num_chunks slices (keeps the configured
        // parallelism) and no-ops on an empty device set instead of dividing by zero.
        for chunk_idx in 0..num_chunks {
            let chunk_start = chunk_idx * total / num_chunks;
            let chunk_end = (chunk_idx + 1) * total / num_chunks;
            let chunk_devices = &devices[chunk_start..chunk_end];
            let batch = batch.clone();
            // clone_box shares the Arc-backed backend, so the sequential ratchet
            // advances persist despite one clone serving the whole chunk.
            let mut session_store = stores.session_store.clone_box();
            let crypto_provider = runtime.crypto_provider();
            let mut identity_store = stores.identity_store.clone_box();

            let task_guard = session_guard.clone();
            let task = spawn_oneshot(runtime, async move {
                let _session_guard = task_guard;
                let addresses = &batch.addresses[chunk_start..chunk_end];
                let mut out = Vec::with_capacity(addresses.len());
                for addr in addresses {
                    out.push(
                        encrypt_one_device(
                            &batch.plaintext,
                            addr,
                            &mut *session_store,
                            &mut *identity_store,
                            crypto_provider.clone(),
                        )
                        .await,
                    );
                }
                out
            });
            in_flight.push(async move { (chunk_devices, task.await) });
        }
        while let Some((chunk_devices, spawn_result)) = in_flight.next().await {
            match spawn_result {
                Ok(results) => {
                    // A failure occupies its slot so later ciphertexts keep their JIDs.
                    assert_eq!(chunk_devices.len(), results.len());
                    for (device, res) in chunk_devices.iter().zip(results) {
                        push_raw_result(
                            device,
                            res,
                            &mut encrypted,
                            &mut includes_prekey_message,
                            &mut recorded,
                            &unkeyed_devices,
                            &mut unkeyed_at_encrypt,
                        );
                    }
                }
                Err(_) => {
                    let chunk_countable = chunk_devices
                        .iter()
                        .filter(|device| !unkeyed_devices.contains(device))
                        .count() as u64;
                    log::warn!(
                        "Encrypt chunk did not deliver a result; {chunk_countable} further device(s) skipped this send."
                    );
                    unkeyed_at_encrypt += chunk_countable;
                    recorded.record(
                        Box::new(DeviceEncryptionError::TaskCanceled),
                        chunk_devices.iter().any(|device| device.device == 0),
                    );
                }
            }
        }
    }

    RawEncryptAttempt {
        result: EncryptForDevicesRaw {
            devices: encrypted,
            includes_prekey_message,
            had_unregistered_device,
            rejected_devices,
            unkeyed_at_encrypt,
        },
        first_error: recorded.first,
        first_error_is_primary: recorded.first_is_primary,
        primary_first_error: recorded.primary,
    }
}

#[cfg(test)]
mod participant_node_tests {
    use super::{DecryptFailVisibility, EncryptedDevice, encrypted_device_to_participant_node};
    use wacore_binary::Jid;
    use wacore_binary::node::NodeContent;

    /// The marker follows the session scope selected for the send: a
    /// version-4 ciphertext from a classic session at the ordinary address
    /// carries none, and a PQ-scoped send carries it.
    #[test]
    fn pq_scope_marks_the_enc_node_not_the_version_byte() {
        let session_type = |pq_session: bool, ciphertext: Vec<u8>| {
            let one = EncryptedDevice {
                device_jid: Jid::lid_device("100000000000001".to_owned(), 3),
                enc_type: "pkmsg",
                is_prekey: true,
                pq_session,
                ciphertext,
            };
            let to_node = encrypted_device_to_participant_node(
                one,
                Some("image"),
                DecryptFailVisibility::Hidden,
            );
            let Some(NodeContent::Nodes(children)) = to_node.content else {
                panic!("a `<to>` node carries its `<enc>` child");
            };
            children[0]
                .as_node_ref()
                .attrs()
                .optional_string("session_type")
                .map(|value| value.into_owned())
        };
        assert_eq!(session_type(true, vec![0x44, 1, 2]).as_deref(), Some("pq"));
        assert_eq!(session_type(false, vec![0x44, 1, 2]), None);
        assert_eq!(session_type(false, vec![0x33, 1, 2]), None);
        assert_eq!(session_type(false, vec![]), None);
    }

    /// The per-device ciphertext is the largest buffer the fan-out touches, and
    /// it is handed straight to the `<enc>` node. `NodeBuilder::bytes` takes an
    /// `impl Into<Vec<u8>>`, which is a no-op for the `Vec<u8>` it is given.
    /// Pass a slice instead and every device silently pays a full copy, so
    /// pointer identity is the only thing that catches the regression.
    #[test]
    fn the_ciphertext_reaches_the_enc_node_without_being_copied() {
        let ciphertext = vec![0xAB; 4096];
        let expected_ptr = ciphertext.as_ptr();
        let one = EncryptedDevice {
            device_jid: Jid::lid_device("100000000000001".to_owned(), 3),
            enc_type: "msg",
            is_prekey: false,
            pq_session: false,
            ciphertext,
        };

        let to_node =
            encrypted_device_to_participant_node(one, None, DecryptFailVisibility::Visible);
        let Some(NodeContent::Nodes(children)) = to_node.content else {
            panic!("a `<to>` node carries its `<enc>` child");
        };
        let Some(NodeContent::Bytes(bytes)) = &children[0].content else {
            panic!("an `<enc>` node carries the ciphertext as bytes");
        };
        assert_eq!(bytes.as_ptr(), expected_ptr, "the ciphertext was copied");
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod cancellation_lock_tests {
    use super::*;
    use crate::client::context::SessionLockGuard;
    use std::{pin::Pin, sync::Arc, time::Duration};

    struct TokioRuntime;
    impl Runtime for TokioRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: crate::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) -> AbortHandle {
            let task = tokio::spawn(future);
            AbortHandle::new(move || task.abort())
        }
        fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(tokio::time::sleep(duration))
        }
        fn spawn_blocking(
            &self,
            f: Box<dyn FnOnce() + Send + 'static>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async move {
                tokio::task::spawn_blocking(f).await.unwrap();
            })
        }
        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            Some(Box::pin(tokio::task::yield_now()))
        }
    }

    /// Abort cannot preempt a poll. The running chunk must retain its locks
    /// until it actually stops touching Signal state, even after the send drops.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_chunk_retains_session_lock_until_its_current_poll_stops() {
        let mutex = Arc::new(async_lock::Mutex::new(()));
        let owner = SessionLockGuard::hold(Box::new(mutex.lock_arc().await));
        let task_guard = owner.clone();
        let (entered, running) = futures::channel::oneshot::channel();
        let (release, resume) = std::sync::mpsc::channel();
        let task_mutex = mutex.clone();
        let task = spawn_oneshot(&TokioRuntime, async move {
            let _session_guard = task_guard;
            entered.send(()).unwrap();
            // Deliberately remain inside one poll while cancellation occurs.
            resume.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(task_mutex.try_lock().is_none());
        });
        running.await.unwrap();
        drop(task);
        drop(owner);
        // This is the recovery lock: it must remain unavailable until the
        // cancelled chunk has returned from its in-progress poll.
        assert!(mutex.try_lock().is_none());
        release.send(()).unwrap();
        let _recovery = tokio::time::timeout(Duration::from_secs(5), mutex.lock_arc())
            .await
            .unwrap();
    }
}

#[cfg(test)]
mod encryption_override_tests {
    use super::{
        SessionPlan, device_list_fingerprint, encrypt_address_at, encryption_override_at,
        record_encryption_override,
    };
    use crate::types::jid::JidExt;
    use wacore_binary::Jid;

    fn lid(user: &str, device: u16) -> Jid {
        Jid::lid_device(user.to_owned(), device)
    }

    /// The steady state: nothing is overridden, so the per-device map is never
    /// allocated and every lookup still answers "use the device's own JID".
    #[test]
    fn an_empty_map_answers_every_index_without_allocating() {
        let overrides: Vec<Option<Jid>> = Vec::new();
        assert_eq!(overrides.capacity(), 0, "no override must mean no buffer");
        for index in [0, 1, 7, usize::MAX] {
            assert!(encryption_override_at(&overrides, index).is_none());
        }

        let plan = SessionPlan::assume_ready(4);
        assert!(
            plan.encryption_overrides.is_empty(),
            "a plan that overrides nothing must carry no override buffer"
        );
        assert_eq!(plan.device_count, 4, "the slice length is still recorded");
    }

    /// The first recorded override materializes the full map, so later indices
    /// stay addressable and earlier ones stay `None`.
    #[test]
    fn recording_materializes_the_whole_map_once() {
        let mut overrides: Vec<Option<Jid>> = Vec::new();
        record_encryption_override(&mut overrides, 3, 2, lid("100000000000001", 5));
        assert_eq!(overrides.len(), 3);
        assert!(encryption_override_at(&overrides, 0).is_none());
        assert!(encryption_override_at(&overrides, 1).is_none());
        assert_eq!(
            encryption_override_at(&overrides, 2),
            Some(&lid("100000000000001", 5))
        );

        // A second record must not resize again, nor clear the first.
        record_encryption_override(&mut overrides, 3, 0, lid("100000000000002", 0));
        assert_eq!(overrides.len(), 3);
        assert_eq!(
            encryption_override_at(&overrides, 0),
            Some(&lid("100000000000002", 0))
        );
        assert_eq!(
            encryption_override_at(&overrides, 2),
            Some(&lid("100000000000001", 5))
        );

        // Overwriting an index replaces it rather than appending.
        record_encryption_override(&mut overrides, 3, 2, lid("100000000000003", 1));
        assert_eq!(overrides.len(), 3);
        assert_eq!(
            encryption_override_at(&overrides, 2),
            Some(&lid("100000000000003", 1))
        );
    }

    /// A single-device fan-out is the DM hot path, and it reads index 0 off a
    /// map that may not exist.
    #[test]
    fn a_single_device_plan_records_and_reads_index_zero() {
        let mut overrides: Vec<Option<Jid>> = Vec::new();
        assert!(encryption_override_at(&overrides, 0).is_none());
        record_encryption_override(&mut overrides, 1, 0, lid("100000000000009", 33));
        assert_eq!(
            encryption_override_at(&overrides, 0),
            Some(&lid("100000000000009", 33))
        );
        assert!(encryption_override_at(&overrides, 1).is_none());
    }

    /// The memo hit serves the exact render `ensure` stored, so the fan-out
    /// formats nothing; without a memo entry the address renders on the spot,
    /// byte-identical to the pre-memo path.
    #[test]
    fn encrypt_address_prefers_the_memoized_render() {
        let device = lid("100000000000001", 5);
        let upgraded = lid("100000000000002", 5);
        let devices = vec![device.clone()];
        let memo = vec![upgraded.to_protocol_address()];
        let overrides = vec![Some(upgraded.clone())];

        let addr = encrypt_address_at(&memo, &overrides, &devices, 0);
        assert_eq!(addr.as_str(), upgraded.to_protocol_address().as_str());
        assert_ne!(addr.as_str(), device.to_protocol_address().as_str());

        // No memo (e.g. `assume_ready`): the override still decides the render.
        let empty: Vec<crate::libsignal::protocol::ProtocolAddress> = Vec::new();
        let addr = encrypt_address_at(&empty, &overrides, &devices, 0);
        assert_eq!(addr.as_str(), upgraded.to_protocol_address().as_str());

        // Neither memo nor override: the device's own address.
        let no_overrides: Vec<Option<Jid>> = Vec::new();
        let addr = encrypt_address_at(&empty, &no_overrides, &devices, 0);
        assert_eq!(addr.as_str(), device.to_protocol_address().as_str());
    }

    /// The fingerprint behind the consume-site guard: stable for the same
    /// list, different for a same-length list with different identities, so a
    /// memo can never serve devices it was not rendered from.
    #[test]
    fn device_list_fingerprint_separates_same_length_lists() {
        let list = vec![lid("100000000000001", 5), lid("100000000000002", 0)];
        assert_eq!(
            device_list_fingerprint(&list),
            device_list_fingerprint(&list.clone())
        );
        assert_ne!(
            device_list_fingerprint(&list),
            device_list_fingerprint(&[lid("100000000000001", 5), lid("100000000000003", 0)])
        );
        assert_ne!(
            device_list_fingerprint(&list),
            device_list_fingerprint(&[lid("100000000000001", 5)])
        );
    }
}

#[cfg(test)]
mod sender_identity_role_tests {
    use super::*;
    #[test]
    fn explicit_primary_profiles_and_unknown_role_do_not_weaken_companions() {
        let account = wa::ADVSignedDeviceIdentity::default();
        for prekey in [false, true] {
            assert!(matches!(
                needs_device_identity_for_role(prekey, None, SenderIdentityRole::Unknown),
                Err(DeviceIdentityError::UnknownRole)
            ));
            assert!(
                needs_device_identity_for_role(prekey, Some(&account), SenderIdentityRole::Unknown)
                    .is_err()
            );
        }
        assert!(matches!(
            needs_device_identity(true, None),
            Err(DeviceIdentityError::MissingAccount)
        ));
        for policy in [
            PrimaryDeviceIdentityPolicy::Omit,
            PrimaryDeviceIdentityPolicy::AttachWhenAvailable,
        ] {
            assert!(
                needs_device_identity_for_role(
                    true,
                    None,
                    SenderIdentityRole::MobilePrimary(policy)
                )
                .unwrap()
                .is_none()
            );
        }
        assert!(
            needs_device_identity_for_role(
                true,
                Some(&account),
                SenderIdentityRole::MobilePrimary(PrimaryDeviceIdentityPolicy::Omit)
            )
            .unwrap()
            .is_none()
        );
        assert!(
            needs_device_identity_for_role(
                true,
                Some(&account),
                SenderIdentityRole::MobilePrimary(PrimaryDeviceIdentityPolicy::AttachWhenAvailable)
            )
            .unwrap()
            .is_some()
        );
        assert!(
            needs_device_identity(true, Some(&account))
                .unwrap()
                .is_some()
        );
    }
}
