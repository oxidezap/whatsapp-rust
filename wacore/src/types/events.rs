use crate::stanza::BusinessSubscription;
use crate::time::Timestamp;
use crate::types::call::{CallEndedElsewhere, IncomingCall, MissedCall};
use crate::types::chat_theme::ChatTheme;
use crate::types::message::{MessageEditOrigin, MessageInfo};
use crate::types::presence::{ChatActivity, PresenceStatus, ReceiptType};
use bytes::Bytes;
use portable_atomic::{AtomicU64, Ordering};
use serde::Serialize;
use std::borrow::Cow;
use std::fmt;
use std::mem::size_of;
use std::sync::{Arc, OnceLock, RwLock};
use wacore_binary::Node;
use wacore_binary::OwnedNodeRef;
use wacore_binary::{Jid, MessageId};
use waproto::whatsapp as wa;

/// Whether an app-state mutation arrived as part of a full sync (snapshot
/// replay) or as a live incremental patch.
///
/// Serializes as the historical `from_full_sync` boolean so the JSON event
/// shape does not change; the typed form is what Rust consumers match on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum AppStateSyncOrigin {
    /// A live incremental patch.
    #[default]
    Incremental,
    /// A full-sync snapshot replay.
    FullSync,
}

impl AppStateSyncOrigin {
    #[inline]
    pub fn is_full_sync(self) -> bool {
        matches!(self, Self::FullSync)
    }

    #[inline]
    pub fn from_full_sync(full_sync: bool) -> Self {
        if full_sync {
            Self::FullSync
        } else {
            Self::Incremental
        }
    }
}

/// Event provenance and logging mode for one app-state dispatch batch.
///
/// They agree on every path except the 409 conflict absorb, which replays a
/// snapshot at full-sync log volume without claiming the events came from a
/// full sync. Keeping both origins in one value makes that split explicit
/// instead of two booleans a caller can transpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AppStateDispatchProvenance {
    /// Origin stamped on every emitted event.
    pub event: AppStateSyncOrigin,
    /// Origin selecting the per-mutation log level.
    pub log: AppStateSyncOrigin,
}

impl AppStateDispatchProvenance {
    #[inline]
    pub fn uniform(origin: AppStateSyncOrigin) -> Self {
        Self {
            event: origin,
            log: origin,
        }
    }
}

impl Serialize for AppStateSyncOrigin {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bool(self.is_full_sync())
    }
}

/// `GroupUpdate`'s addressing mode in its historical serialized form: the
/// `is_lid_addressing_mode` boolean. The typed field is what Rust consumers
/// match on; the event payload shape does not change.
fn serialize_is_lid_addressing_mode<S: serde::Serializer>(
    mode: &crate::types::message::AddressingMode,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_bool(*mode == crate::types::message::AddressingMode::Lid)
}

/// A lazily-parsed history sync blob.
///
/// Carries the original **compressed** payload (one immutable `Bytes`,
/// typically ~10x smaller than the inflated form), so holding or queueing the
/// event costs O(compressed) memory. Cheap metadata (`sync_type`,
/// `chunk_order`, `progress`) is available without touching the payload, and
/// with `Arc<Event>` dispatch all handlers share the same instance.
///
/// Three ways at the payload, by increasing cost:
/// - [`stream()`](Self::stream) — conversations one at a time with bounded
///   memory (peak ≈ the largest single conversation), plus a decoded
///   remainder for everything else.
/// - [`decompress()`](Self::decompress) — the raw decompressed protobuf
///   bytes, inflated per call, for custom partial decoding.
/// - [`get()`](Self::get) — full decode, cached; later calls are free.
///
/// A multi-MB chunk takes tens of milliseconds to inflate (plus decode for
/// `get()`). Inside an async handler, prefer doing that work in
/// `spawn_blocking` — clone [`compressed_bytes()`](Self::compressed_bytes)
/// into the closure — when [`decompressed_size()`](Self::decompressed_size)
/// is large.
pub struct LazyHistorySync {
    /// Original zlib-compressed payload. Immutable for the event's lifetime:
    /// clones are refcount bumps, and every accessor keeps working after
    /// [`get()`](Self::get) (no take-dance).
    compressed: Bytes,
    /// Exact inflated size, counted by the producer's extraction pass; doubles
    /// as the inflate cap (a tighter anti-bomb bound than the global ceiling).
    decompressed_size: usize,
    sync_type: i32,
    chunk_order: Option<u32>,
    progress: Option<u32>,
    /// Set on ON_DEMAND syncs so consumers can correlate the answer with their
    /// outstanding `fetchMessageHistory` / `requestPlaceholderResend` request.
    peer_data_request_session_id: Option<String>,
    parsed: OnceLock<Option<Box<wa::HistorySync>>>,
}

impl Clone for LazyHistorySync {
    fn clone(&self) -> Self {
        // The decode cache is intentionally not carried over: it would deep-copy
        // a multi-MB proto. A clone re-inflates on demand from the shared
        // compressed bytes.
        Self {
            compressed: self.compressed.clone(),
            decompressed_size: self.decompressed_size,
            sync_type: self.sync_type,
            chunk_order: self.chunk_order,
            progress: self.progress,
            peer_data_request_session_id: self.peer_data_request_session_id.clone(),
            parsed: OnceLock::new(),
        }
    }
}

impl LazyHistorySync {
    pub fn new(
        compressed: Bytes,
        decompressed_size: usize,
        sync_type: i32,
        chunk_order: Option<u32>,
        progress: Option<u32>,
    ) -> Self {
        Self {
            compressed,
            decompressed_size,
            sync_type,
            chunk_order,
            progress,
            peer_data_request_session_id: None,
            parsed: OnceLock::new(),
        }
    }

    pub fn with_peer_data_request_session_id(mut self, id: Option<String>) -> Self {
        self.peer_data_request_session_id = id;
        self
    }

    /// History sync type (e.g. InitialBootstrap, Recent, PushName).
    /// Available without decoding the proto.
    pub fn sync_type(&self) -> i32 {
        self.sync_type
    }

    /// Chunk ordering for multi-chunk transfers.
    pub fn chunk_order(&self) -> Option<u32> {
        self.chunk_order
    }

    /// Sync progress (0-100).
    pub fn progress(&self) -> Option<u32> {
        self.progress
    }

    /// `None` for server-pushed syncs (e.g. `InitialBootstrap`).
    pub fn peer_data_request_session_id(&self) -> Option<&str> {
        self.peer_data_request_session_id.as_deref()
    }

    /// The original zlib-compressed payload. Zero-cost access; `Bytes` clones
    /// share the buffer (hand one to `spawn_blocking` for off-runtime
    /// consumption).
    pub fn compressed_bytes(&self) -> &Bytes {
        &self.compressed
    }

    /// Exact size of the decompressed blob in bytes, known without inflating.
    pub fn decompressed_size(&self) -> usize {
        self.decompressed_size
    }

    /// Inflate the payload, returning the raw decompressed protobuf bytes for
    /// custom partial decoding. Inflates on EVERY call (no caching) — hold on
    /// to the result if it is needed more than once. The exact
    /// [`decompressed_size`](Self::decompressed_size) caps the inflate, so a
    /// tampered blob fails instead of over-allocating.
    pub fn decompress(&self) -> std::io::Result<Bytes> {
        wacore_binary::zlib_pool::decompress_zlib_pooled(
            &self.compressed,
            self.decompressed_size as u64,
        )
        .map(Bytes::from)
    }

    /// Incremental reader over the payload: conversations one at a time, then
    /// everything else as a decoded remainder, without materializing the whole
    /// decompressed blob. See [`HistorySyncStream`].
    ///
    /// [`HistorySyncStream`]: crate::history_sync::HistorySyncStream
    pub fn stream(&self) -> crate::history_sync::HistorySyncStream<'_> {
        crate::history_sync::HistorySyncStream::new(&self.compressed, self.decompressed_size as u64)
    }

    /// Full decode of the history sync proto, cached via OnceLock: the first
    /// call inflates + decodes, later calls are free. Returns `None` if
    /// inflating or decoding fails. The compressed payload is kept, so
    /// [`decompress()`](Self::decompress) and [`stream()`](Self::stream) keep
    /// working afterwards.
    pub fn get(&self) -> Option<&wa::HistorySync> {
        self.parsed
            .get_or_init(|| {
                let raw = self.decompress().ok()?;
                waproto::codec::history_sync_decode(&raw[..])
                    .ok()
                    .map(Box::new)
            })
            .as_deref()
    }
}

impl fmt::Debug for LazyHistorySync {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LazyHistorySync")
            .field("sync_type", &self.sync_type)
            .field("chunk_order", &self.chunk_order)
            .field("progress", &self.progress)
            .field(
                "peer_data_request_session_id",
                &self.peer_data_request_session_id,
            )
            .field("compressed_size", &self.compressed.len())
            .field("decompressed_size", &self.decompressed_size)
            .field(
                "parsed",
                &self.parsed.get().and_then(|o| o.as_ref()).is_some(),
            )
            .finish()
    }
}

impl Serialize for LazyHistorySync {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut s = serializer.serialize_struct("LazyHistorySync", 4)?;
        s.serialize_field("sync_type", &self.sync_type)?;
        s.serialize_field("chunk_order", &self.chunk_order)?;
        s.serialize_field("progress", &self.progress)?;
        s.serialize_field(
            "peer_data_request_session_id",
            &self.peer_data_request_session_id,
        )?;
        s.end()
    }
}

// One declaration owns the enum and its authoritative public enumeration.
macro_rules! event_kinds {
    ($(#[$enum_attr:meta])* pub enum $name:ident {
        $($(#[$variant_attr:meta])* $variant:ident,)*
    }) => {
        $(#[$enum_attr])*
        pub enum $name {
            $($(#[$variant_attr])* $variant,)*
        }

        impl $name {
            /// All declared kinds in discriminant order, including retired slots.
            ///
            /// Hosts can walk this list to test their handling or registration
            /// coverage when upgrading. New kinds are appended; matches still
            /// require a wildcard because this enum is non-exhaustive.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)*];
        }
    };
}

event_kinds! {
/// Discriminant for each [`Event`] variant, used to express handler interest
/// without materializing the event. One per `Event` variant; the value doubles
/// as a bit index in [`EventInterest`], so there can be at most 128 kinds.
///
/// New kinds go at the **end**, whatever position their `Event` variant takes:
/// the discriminant is what a consumer persists or transmits, and inserting in
/// the middle renumbers every kind after it. `ServerAck` and
/// `PairingQrCodesExhausted` both sit here for that reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
#[non_exhaustive]
pub enum EventKind {
    Connected,
    Disconnected,
    PairSuccess,
    PairError,
    LoggedOut,
    PairingQrCode,
    PairingCode,
    PairingCodeRefresh,
    QrScannedWithoutMultidevice,
    ClientOutdated,
    Messages,
    Receipt,
    UndecryptableMessage,
    Notification,
    ChatPresence,
    Presence,
    PictureUpdate,
    UserAboutUpdate,
    ContactUpdated,
    ContactNumberChanged,
    ContactSyncRequested,
    GroupUpdate,
    ContactUpdate,
    IncomingCall,
    MissedCall,
    CallEndedElsewhere,
    /// Retired: the payload promised an old-name/new-name comparison this
    /// client has no contact store to make, and nothing ever dispatched it.
    /// The slot stays because the discriminant is an `EventInterest` bit index
    /// a consumer persists, so removing it would re-point every mask past it.
    RetiredPushNameUpdate,
    SelfPushNameUpdated,
    PinUpdate,
    MuteUpdate,
    ArchiveUpdate,
    StarUpdate,
    MarkChatAsReadUpdate,
    DeleteChatUpdate,
    ClearChatUpdate,
    UserStatusMuteUpdate,
    DeleteMessageForMeUpdate,
    LabelEditUpdate,
    LabelAssociationUpdate,
    HistorySync,
    OfflineSyncPreview,
    OfflineSyncCompleted,
    DirtyState,
    DeviceListUpdate,
    IdentityChange,
    BusinessStatusUpdate,
    StreamReplaced,
    TemporaryBan,
    ConnectFailure,
    StreamError,
    DisappearingModeChanged,
    NewsletterLiveUpdate,
    RawNode,
    MexNotification,
    PairPasskeyRequest,
    PairPasskeyConfirmation,
    PairPasskeyError,
    ServerAck,
    PairingQrCodesExhausted,
    PairingCodeError,
    AppStateSyncFailed,
    DecryptedPayload,
    SentFrame,
    MessageLabelAssociationUpdate,
    QuickReplyUpdate,
    DisableLinkPreviewsUpdate,
    ContactRemoved,
    EncDecryptFailed,
    CallLogSync,
    ClientExpirationChanged,
    OfflineSyncInterrupted,
    LockChatUpdate,
    FavoriteStickerUpdate,
    RemoveRecentStickerUpdate,
    FavoritesUpdate,
    StatusPrivacyUpdate,
    ReachoutTimelockUpdate,
    CallLogHistory,
    UnarchiveChatsSettingUpdate,
    LabelSublistUpdate,
    CompanionCodeRequest,
    FullHistorySyncOnDemandResponse,
    ScheduledMessageRevealed,
    ScheduledMessagePosted,
    ChatThemeUpdate,
    NoteEditUpdate,
    DeviceAgentUpdate,
    ChatAssignmentUpdate,
    UsernameSet,
    UsernameDelete,
    OwnUsernameUpdate,
    // Append new kinds here. The list and capacity guard are generated/derived.
}
}

impl EventKind {
    /// Superseded observations and diagnostic taps: a newer one replaces a
    /// dropped one, and nothing acknowledges them to the server, so a full
    /// mailbox drops them instead of backpressuring a guaranteed producer
    /// behind them. Every other kind — including kinds added later — is
    /// guaranteed inside a section.
    pub const fn is_lossy(self) -> bool {
        matches!(
            self,
            Self::Presence
                | Self::ChatPresence
                | Self::PairingQrCode
                | Self::OfflineSyncPreview
                | Self::RawNode
                | Self::DecryptedPayload
                | Self::SentFrame
        )
    }

    /// Lifecycle and pairing notices a closed callback adapter absorbs
    /// instead of refusing: refusing would retain the event in the
    /// guaranteed capture queue with no worker to accept it, stalling
    /// the producer's acknowledgement and every later drain behind it.
    /// Every other kind — including kinds added later — is refused, so
    /// a producer about to acknowledge an event nobody received keeps
    /// its recovery path.
    pub const fn absorbs_when_closed(self) -> bool {
        matches!(
            self,
            Self::Connected
                | Self::Disconnected
                | Self::PairSuccess
                | Self::PairError
                | Self::LoggedOut
                | Self::PairingQrCode
                | Self::PairingCode
                | Self::PairingCodeRefresh
                | Self::QrScannedWithoutMultidevice
                | Self::ClientOutdated
                | Self::StreamReplaced
                | Self::TemporaryBan
                | Self::ConnectFailure
                | Self::StreamError
                | Self::PairPasskeyRequest
                | Self::PairPasskeyConfirmation
                | Self::PairPasskeyError
                | Self::PairingQrCodesExhausted
                | Self::PairingCodeError
                | Self::ClientExpirationChanged
        )
    }

    /// Bit-index ceiling: [`EventInterest`] packs each kind's discriminant into a
    /// `u128`, so there can be at most 128 kinds.
    pub const CAPACITY: u8 = 128;
}

// Build-time tripwire: a new variant that would overflow EventInterest's bitmask
// fails compilation instead of silently corrupting the mask at runtime.
const _: () = {
    let kinds = EventKind::ALL;
    assert!(!kinds.is_empty());
    assert!(kinds.len() <= EventKind::CAPACITY as usize);
    let last = kinds[kinds.len() - 1] as usize;
    assert!(last < EventKind::CAPACITY as usize);
    assert!(last == kinds.len() - 1);
    let mut i = 0;
    while i < kinds.len() {
        assert!(kinds[i] as usize == i);
        i += 1;
    }
};

/// A set of [`EventKind`]s a handler wants delivered. Producers can query the
/// aggregate interest before building expensive payloads, and dispatch avoids
/// allocating an `Arc<Event>` when no handler wants the kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventInterest(u128);

impl EventInterest {
    /// Every kind. Default for handlers that don't narrow their interest.
    pub const ALL: EventInterest = EventInterest(u128::MAX);

    /// No kinds.
    pub const fn none() -> Self {
        EventInterest(0)
    }

    /// Interest in exactly the given kinds.
    pub fn of(kinds: &[EventKind]) -> Self {
        let mut bits = 0u128;
        let mut i = 0;
        while i < kinds.len() {
            bits |= 1u128 << (kinds[i] as u8);
            i += 1;
        }
        EventInterest(bits)
    }

    /// Add a kind to the set.
    pub const fn with(self, kind: EventKind) -> Self {
        EventInterest(self.0 | (1u128 << (kind as u8)))
    }

    /// Whether `kind` is in the set.
    #[inline]
    pub const fn wants(self, kind: EventKind) -> bool {
        self.0 & (1u128 << (kind as u8)) != 0
    }

    /// Set union, for aggregating the interests of several handlers behind one
    /// bus registration.
    pub const fn union(self, other: Self) -> Self {
        EventInterest(self.0 | other.0)
    }

    const fn words(self) -> (u64, u64) {
        (self.0 as u64, (self.0 >> 64) as u64)
    }
}

/// Host-implementable synchronous delivery on the core bus dispatch path.
///
/// The bus calls each interested registration inline, outside its table lock.
/// Implementations must return promptly: enqueue with a non-blocking operation
/// or schedule host-owned work rather than waiting for space, I/O or user code.
/// Async callback adapters are separate; this trait does not spawn or await work.
pub trait EventHandler: crate::sync_marker::MaybeSendSync {
    /// Observe one bus fact. Any queued/spawned work and its cancellation policy
    /// belong to the implementation, not to the bus or Subscription.
    fn handle_event(&self, event: Arc<Event>);

    /// Accept one bus fact, or refuse it because a bounded mailbox is full.
    ///
    /// Returning `false` must mean the event was not accepted and not counted
    /// as dropped: the bus either retains it for a guaranteed section (see
    /// [`CoreEventBus::begin_guaranteed_section`]) or reports the drop through
    /// [`Self::on_event_dropped`]. A handler whose consumer is gone returns
    /// `true` — there is nobody left to guarantee delivery to, and refusing
    /// would wedge every guaranteed producer behind a dead mailbox.
    ///
    /// The default accepts synchronously through [`Self::handle_event`], so
    /// raw handlers keep their existing contract and never refuse.
    fn try_handle_event(&self, event: Arc<Event>) -> bool {
        self.handle_event(event);
        true
    }

    /// The bus could not retain an event this handler refused, so the event
    /// is dropped for this handler. Bounded adapters count the drop here,
    /// exactly once, instead of at refusal time.
    fn on_event_dropped(&self) {}

    /// A listener woken when this handler may accept again after refusing.
    ///
    /// `None` means the bus cannot observe space freeing (a host-owned
    /// receiver); guaranteed producers then retry on a timer instead of
    /// waiting on this listener. Registering the listener must happen before
    /// the refusal it is meant to recover from is retried, so a wakeup that
    /// races the retry is not lost.
    fn space_listener(&self) -> Option<event_listener::EventListener> {
        None
    }

    /// Registration-time interest hint used by
    /// [`CoreEventBus::subscribe_handler`]. The bus captures it once; use
    /// [`Subscription::update_interest`] for later changes.
    fn interest(&self) -> EventInterest {
        EventInterest::ALL
    }
}

/// Event handler that forwards events to an async channel.
///
/// # Example
/// ```ignore
/// let (handler, rx) = ChannelEventHandler::new();
/// let _subscription = client.subscribe_handler(handler);
/// while let Ok(event) = rx.recv().await {
///     if matches!(&*event, Event::Connected(_)) { break; }
/// }
/// ```
pub struct ChannelEventHandler {
    tx: async_channel::Sender<Arc<Event>>,
    enqueued: AtomicU64,
    dropped_full: AtomicU64,
    closed: AtomicU64,
}

/// Delivery results observed by a [`ChannelEventHandler`].
///
/// This is an approximate concurrent snapshot of `try_send` outcomes. The
/// channel can make an enqueued event visible before its counter increment is
/// observed, and the fields are read independently. It does not confirm that
/// a receiver has processed any event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ChannelEventStats {
    /// Events accepted by the channel. This is enqueue acceptance, not
    /// confirmation that a receiver has processed the event.
    pub enqueued: u64,
    /// Events rejected because a bounded channel had no capacity.
    pub dropped_full: u64,
    /// Events rejected because the receiver was closed.
    pub closed: u64,
}

impl ChannelEventHandler {
    /// Bounded by default: 256 waiting events, dropping newest on overflow.
    /// This replaces the historical unlimited default; use [`Self::unbounded`]
    /// only when the host supplies its own memory/consumer lifetime bound.
    /// See [`Self::stats`] for enqueue, full and closed outcomes.
    pub fn new() -> (Arc<Self>, async_channel::Receiver<Arc<Event>>) {
        Self::with_capacity(256)
    }

    /// Explicitly unlimited mailbox. Slow or absent consumers can retain every
    /// event indefinitely; dispatch still never waits for the receiver.
    pub fn unbounded() -> (Arc<Self>, async_channel::Receiver<Arc<Event>>) {
        let (tx, rx) = async_channel::unbounded();
        (Arc::new(Self::from_sender(tx)), rx)
    }

    /// Create a channel-backed handler with a bounded mailbox. A zero capacity
    /// request is clamped to one because dispatch must retain one event without
    /// introducing a rendezvous that could wait. Dispatch stays synchronous
    /// and never waits; overload is reported by [`Self::stats`].
    pub fn with_capacity(capacity: usize) -> (Arc<Self>, async_channel::Receiver<Arc<Event>>) {
        let (tx, rx) = async_channel::bounded(capacity.max(1));
        (Arc::new(Self::from_sender(tx)), rx)
    }

    fn from_sender(tx: async_channel::Sender<Arc<Event>>) -> Self {
        Self {
            tx,
            enqueued: AtomicU64::new(0),
            dropped_full: AtomicU64::new(0),
            closed: AtomicU64::new(0),
        }
    }

    /// Snapshot delivery outcomes without touching the channel.
    pub fn stats(&self) -> ChannelEventStats {
        ChannelEventStats {
            enqueued: self.enqueued.load(Ordering::Relaxed),
            dropped_full: self.dropped_full.load(Ordering::Relaxed),
            closed: self.closed.load(Ordering::Relaxed),
        }
    }
}

impl EventHandler for ChannelEventHandler {
    fn handle_event(&self, event: Arc<Event>) {
        if !self.try_handle_event(event) {
            self.on_event_dropped();
        }
    }

    fn try_handle_event(&self, event: Arc<Event>) -> bool {
        match self.tx.try_send(event) {
            Ok(()) => {
                self.enqueued.fetch_add(1, Ordering::Relaxed);
                true
            }
            Err(async_channel::TrySendError::Full(_)) => false,
            Err(async_channel::TrySendError::Closed(_)) => {
                self.closed.fetch_add(1, Ordering::Relaxed);
                true
            }
        }
    }

    fn on_event_dropped(&self) {
        self.dropped_full.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Clone)]
struct HandlerEntry {
    id: u64,
    interest: EventInterest,
    handler: Arc<dyn EventHandler>,
}

/// Immutable snapshot of the registered handlers. `dispatch` clones only the
/// outer `Arc` (one refcount bump, no `Vec` allocation), then drops the lock and
/// iterates it. Interests change only through the subscription that owns an
/// entry, so one snapshot always contains a coherent handler/filter pair.
#[derive(Default)]
struct HandlerSnapshot {
    handlers: Vec<HandlerEntry>,
}

/// One event a bounded handler refused while a guaranteed section was open,
/// retained with exactly the handlers that have not accepted it yet. Retrying
/// only those handlers is what keeps a partial delivery from duplicating the
/// event for handlers that already took it.
struct CapturedEvent {
    seq: u64,
    event: Arc<Event>,
    pending: Vec<Arc<dyn EventHandler>>,
}

/// Retention bound for refused events. A guaranteed producer drains before it
/// acknowledges anything, so the queue only grows from producers that have
/// not reached their drain yet; the cap is what keeps a stuck consumer plus
/// a live flood from turning backpressure into unbounded retention. Past it,
/// refusals drop and are counted exactly as they were before sections
/// existed.
const MAX_CAPTURED_EVENTS: usize = 2048;

/// Single-drainer election state for the capture queue.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DrainerState {
    Idle,
    Draining,
}

/// Capture machinery behind a pointer that stays `None` until a guaranteed
/// section opens or a refusal is retained, and is taken back when the last
/// section finishes with an empty queue, so an idle bus allocates no capture
/// storage at all. The sequence counter itself lives on the inner bus: it
/// must stay monotonic across the box being freed and rebuilt, because
/// producers hold sequence targets outside any section's lifetime.
struct CaptureState {
    queue: std::collections::VecDeque<CapturedEvent>,
    drained_seq: Option<u64>,
    drainer: DrainerState,
    /// Sequence ranges a full capture queue dropped, coalesced. A section
    /// whose range overlaps one must not acknowledge: its drain reports
    /// [`SectionDrain::Dropped`] instead of pretending delivery completed.
    overflow: std::collections::VecDeque<(u64, u64)>,
    /// Start sequence of every open section, so overflow ranges no open or
    /// future section can overlap are pruned instead of retained forever.
    active_starts: Vec<u64>,
    /// Wakes drains waiting on progress (another drainer finishing, an
    /// unsubscribe releasing a handler). Behind an `Arc` so a waiter can
    /// clone the handle under the capture lock and register its listener
    /// after dropping it; the box owning it is freed with the rest of the
    /// capture state, listener inner included.
    progress: Arc<event_listener::Event>,
}

impl Default for CaptureState {
    fn default() -> Self {
        Self {
            queue: std::collections::VecDeque::new(),
            drained_seq: None,
            drainer: DrainerState::Idle,
            overflow: std::collections::VecDeque::new(),
            active_starts: Vec::new(),
            progress: Arc::new(event_listener::Event::new()),
        }
    }
}

impl CaptureState {
    /// Nothing retained, no section still owing an outcome, no overflow
    /// evidence left to report: the box can go back.
    fn is_idle(&self) -> bool {
        self.queue.is_empty()
            && self.active_starts.is_empty()
            && self.overflow.is_empty()
            && self.drainer == DrainerState::Idle
    }
}

impl CaptureState {
    fn record_overflow(&mut self, seq: u64) {
        if let Some((_, end)) = self.overflow.back_mut()
            && *end + 1 == seq
        {
            *end = seq;
        } else {
            self.overflow.push_back((seq, seq));
        }
        self.prune_overflow();
    }

    fn prune_overflow(&mut self) {
        let Some(&oldest) = self.active_starts.iter().min() else {
            return;
        };
        while self.overflow.front().is_some_and(|&(_, end)| end < oldest) {
            self.overflow.pop_front();
        }
    }

    fn overflowed(&self, start: u64, target: u64) -> bool {
        self.overflow
            .iter()
            .any(|&(from, to)| from <= target && to >= start)
    }
}

const CAPTURE_NONEMPTY: u64 = 1 << 63;
const CAPTURE_SEQ_MASK: u64 = !CAPTURE_NONEMPTY;

/// Subscription ids only have to differ within one bus, because that is
/// the snapshot they are compared against. One process-wide counter keeps
/// every bus free of a counter field while staying unique per subscribe.
static NEXT_HANDLER_ID: AtomicU64 = AtomicU64::new(1);

struct CoreEventBusInner {
    handlers: RwLock<Arc<HandlerSnapshot>>,
    interest_low: AtomicU64,
    interest_high: AtomicU64,
    capture: std::sync::Mutex<Option<Box<CaptureState>>>,
    /// Next capture sequence in the low bits; the top bit mirrors a
    /// nonempty capture queue so dispatch only takes the capture lock when
    /// a retained event could be overtaken. Advanced only under the
    /// capture lock, so a section's close target and the overflow record
    /// for that sequence cannot interleave; the mirror bit and the next
    /// sequence are also read lock-free.
    next_seq: AtomicU64,
}

impl Default for CoreEventBusInner {
    fn default() -> Self {
        Self {
            handlers: RwLock::new(Arc::new(HandlerSnapshot::default())),
            interest_low: AtomicU64::new(0),
            interest_high: AtomicU64::new(0),
            capture: std::sync::Mutex::new(None),
            next_seq: AtomicU64::new(0),
        }
    }
}

impl CoreEventBusInner {
    fn lock_capture(&self) -> std::sync::MutexGuard<'_, Option<Box<CaptureState>>> {
        self.capture
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn notify_capture_progress(&self) {
        let progress = self
            .lock_capture()
            .as_ref()
            .map(|capture| Arc::clone(&capture.progress));
        if let Some(progress) = progress {
            progress.notify(usize::MAX);
        }
    }

    /// Take the capture box back once nothing is retained and no section
    /// still owes an outcome. Callers hold the capture lock; the caller
    /// that finishes the last section is the one that frees it.
    fn release_capture_if_idle(capture: &mut Option<Box<CaptureState>>) {
        if capture.as_ref().is_some_and(|state| state.is_idle()) {
            *capture = None;
        }
    }

    fn capture_progress(&self) -> Option<Arc<event_listener::Event>> {
        self.lock_capture()
            .as_ref()
            .map(|capture| Arc::clone(&capture.progress))
    }

    /// The capture state, built on first use under the capture lock.
    fn capture_state(capture: &mut Option<Box<CaptureState>>) -> &mut CaptureState {
        capture.get_or_insert_with(Default::default)
    }

    fn snapshot(&self) -> Arc<HandlerSnapshot> {
        self.handlers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn publish_interest(&self, interest: EventInterest) {
        let (low, high) = interest.words();
        if low != 0 {
            self.interest_low.fetch_or(low, Ordering::Release);
        }
        if high != 0 {
            self.interest_high.fetch_or(high, Ordering::Release);
        }
    }

    fn store_aggregate(&self, snapshot: &HandlerSnapshot) {
        let aggregate = snapshot
            .handlers
            .iter()
            .fold(EventInterest::none(), |all, entry| {
                all.union(entry.interest)
            });
        let (low, high) = aggregate.words();
        self.interest_low.store(low, Ordering::Release);
        self.interest_high.store(high, Ordering::Release);
    }

    fn remove(&self, id: u64) -> bool {
        let mut guard = self
            .handlers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let current = &**guard;
        let Some(position) = current.handlers.iter().position(|entry| entry.id == id) else {
            return false;
        };
        let mut handlers = Vec::with_capacity(current.handlers.len() - 1);
        handlers.extend(current.handlers[..position].iter().cloned());
        handlers.extend(current.handlers[position + 1..].iter().cloned());
        let snapshot = Arc::new(HandlerSnapshot { handlers });
        // Retire the entry before clearing bits; an early read may only be a
        // harmless false positive.
        let retired = std::mem::replace(&mut *guard, Arc::clone(&snapshot));
        self.store_aggregate(&snapshot);
        drop(guard);
        drop(retired);
        // A drain may be parked on this handler's space signal; wake it so
        // it can observe the unsubscription instead of waiting forever.
        self.notify_capture_progress();
        true
    }

    fn update_interest(&self, id: u64, interest: EventInterest) -> bool {
        let mut guard = self
            .handlers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let current = &**guard;
        let Some(position) = current.handlers.iter().position(|entry| entry.id == id) else {
            return false;
        };
        if current.handlers[position].interest == interest {
            return true;
        }

        // Publish additions first so a completed snapshot update can never be
        // hidden by the lock-free producer filter.
        self.publish_interest(interest);
        let mut handlers = current.handlers.clone();
        handlers[position].interest = interest;
        let snapshot = Arc::new(HandlerSnapshot { handlers });
        *guard = Arc::clone(&snapshot);
        self.store_aggregate(&snapshot);
        true
    }

    fn has_handler_for(&self, kind: EventKind) -> bool {
        let bit = kind as u8;
        if bit < 64 {
            self.interest_low.load(Ordering::Acquire) & (1u64 << bit) != 0
        } else {
            self.interest_high.load(Ordering::Acquire) & (1u64 << (bit - 64)) != 0
        }
    }
}

/// Removal token for one event-handler registration.
///
/// Dropping it removes the handler. A dispatch that already cloned the old
/// snapshot may still complete once, while later dispatches cannot see it.
/// Removal does not retract channel-enqueued events or cancel work a handler
/// already spawned. Adapter-specific cancellation/lifetime policies still apply.
#[must_use = "dropping the subscription immediately unregisters the event handler"]
pub struct Subscription {
    bus: std::sync::Weak<CoreEventBusInner>,
    id: u64,
    active: bool,
}

impl Subscription {
    /// Replace this registration's filter without re-registering its handler.
    /// Returns `false` if the bus no longer exists or the entry was removed.
    pub fn update_interest(&self, interest: EventInterest) -> bool {
        self.active
            && self
                .bus
                .upgrade()
                .is_some_and(|bus| bus.update_interest(self.id, interest))
    }

    /// Remove the handler now instead of waiting for `Drop`.
    pub fn unsubscribe(mut self) -> bool {
        let removed = self.remove();
        self.active = false;
        removed
    }

    /// Keep this registration for the remaining lifetime of the event bus.
    pub fn detach(mut self) {
        self.active = false;
    }

    fn remove(&self) -> bool {
        self.bus.upgrade().is_some_and(|bus| bus.remove(self.id))
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if self.active {
            self.remove();
        }
    }
}

#[derive(Default, Clone)]
pub struct CoreEventBus {
    inner: Arc<CoreEventBusInner>,
}

impl CoreEventBus {
    pub fn new() -> Self {
        Self::default()
    }

    fn snapshot(&self) -> Arc<HandlerSnapshot> {
        self.inner.snapshot()
    }

    /// Register `handler` with an explicit, stable filter.
    pub fn subscribe(
        &self,
        interest: EventInterest,
        handler: Arc<dyn EventHandler>,
    ) -> Subscription {
        let mut guard = self
            .inner
            .handlers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let current = &**guard;
        let id = NEXT_HANDLER_ID.fetch_add(1, Ordering::Relaxed);
        let mut handlers = Vec::with_capacity(current.handlers.len() + 1);
        handlers.extend(current.handlers.iter().cloned());
        handlers.push(HandlerEntry {
            id,
            interest,
            handler,
        });
        // An early bit only takes the slow path against the previous snapshot.
        self.inner.publish_interest(interest);
        *guard = Arc::new(HandlerSnapshot { handlers });
        Subscription {
            bus: Arc::downgrade(&self.inner),
            id,
            active: true,
        }
    }

    /// Register using the handler's current [`EventHandler::interest`] hint.
    pub fn subscribe_handler(&self, handler: Arc<dyn EventHandler>) -> Subscription {
        let interest = handler.interest();
        self.subscribe(interest, handler)
    }

    /// Returns true if there are any event handlers registered.
    /// Useful for skipping expensive work when no one is listening.
    pub fn has_handlers(&self) -> bool {
        !self.snapshot().handlers.is_empty()
    }

    /// Retained handler-table slots. Closure captures and retired snapshots held by an in-flight
    /// dispatch are intentionally outside this estimate.
    pub fn memory_stats(&self) -> crate::stats::CollectionStats {
        let snapshot = self.snapshot();
        let capture = self.inner.lock_capture();
        // Retained events are accounted by queue slots, pending handler
        // lists, and one event allocation per entry; nested payload heap
        // rides the same exclusion as handler closure captures. The capture
        // box itself is charged while it exists; an idle bus has none.
        let (captured_len, captured_bytes) = capture.as_ref().map_or((0, 0), |capture| {
            (
                capture.queue.len(),
                size_of::<CaptureState>()
                    + capture.queue.capacity() * size_of::<CapturedEvent>()
                    + capture.queue.len() * size_of::<Event>()
                    + capture
                        .queue
                        .iter()
                        .map(|entry| entry.pending.capacity() * size_of::<Arc<dyn EventHandler>>())
                        .sum::<usize>()
                    + capture.overflow.capacity() * size_of::<(u64, u64)>()
                    + capture.active_starts.capacity() * size_of::<u64>()
                    + size_of::<event_listener::Event>(),
            )
        });
        crate::stats::CollectionStats::new(
            (snapshot.handlers.len() + captured_len) as u64,
            (snapshot.handlers.capacity() * size_of::<HandlerEntry>() + captured_bytes) as u64,
        )
    }

    /// Whether any registered handler is interested in `kind`. Lets callers
    /// skip producing an event nobody would receive (e.g. retaining a large
    /// `HistorySync` blob when only message-only handlers are registered).
    pub fn has_handler_for(&self, kind: EventKind) -> bool {
        self.inner.has_handler_for(kind)
    }

    pub fn dispatch(&self, event: Event) {
        let _ = self.dispatch_captured_seq(event);
    }

    /// Dispatch, returning the capture sequence when a guaranteed event
    /// was refused and retained (or overflow-dropped).
    pub fn dispatch_captured_seq(&self, event: Event) -> Option<u64> {
        let kind = event.kind();
        if !self.has_handler_for(kind) {
            return None;
        }
        let snapshot = self.snapshot();
        let event = Arc::new(event);
        let guaranteed = !kind.is_lossy();
        // A handler with a retained event pending must not receive a newer
        // guaranteed event first: within one producer the retained entry is
        // already queued when the next dispatch runs, so queue behind it
        // instead of trying the mailbox.
        let mut blocked: Vec<usize> = Vec::new();
        if guaranteed && self.inner.next_seq.load(Ordering::Acquire) & CAPTURE_NONEMPTY != 0 {
            let capture = self.inner.lock_capture();
            if let Some(capture) = capture.as_deref() {
                for entry in &capture.queue {
                    for handler in &entry.pending {
                        blocked.push(Arc::as_ptr(handler) as *const () as usize);
                    }
                }
            }
        }
        // Allocated only when a bounded handler actually refuses; the warm
        // path stays one refcount bump per interested handler.
        let mut refused: Option<Vec<Arc<dyn EventHandler>>> = None;
        for entry in &snapshot.handlers {
            if !entry.interest.wants(kind) {
                continue;
            }
            let queued_behind =
                blocked.contains(&(Arc::as_ptr(&entry.handler) as *const () as usize));
            if queued_behind || !entry.handler.try_handle_event(Arc::clone(&event)) {
                refused
                    .get_or_insert_with(Vec::new)
                    .push(Arc::clone(&entry.handler));
            }
        }
        let pending = refused?;
        // A guaranteed refusal inside a section — or behind an already
        // retained event, whose ordering this event now shares — is
        // retained for the drain instead of dropped. The section owner
        // opened the section before dispatching, so its own events always
        // observe its start under the capture lock; a concurrent
        // producer's guaranteed event may be retained too, which only
        // ever upgrades it to the same guarantee. Refusals are the cold
        // path, so this takes the lock instead of mirroring the section
        // count in an atomic the idle bus would retain.
        if guaranteed {
            let mut guard = self.inner.lock_capture();
            let in_section = guard.as_ref().is_some_and(|capture| {
                !capture.active_starts.is_empty() || !capture.queue.is_empty()
            });
            if in_section {
                let seq = self.inner.next_seq.load(Ordering::Acquire) & CAPTURE_SEQ_MASK;
                let capture = CoreEventBusInner::capture_state(&mut guard);
                if capture.queue.len() < MAX_CAPTURED_EVENTS {
                    capture.queue.push_back(CapturedEvent {
                        seq,
                        event,
                        pending,
                    });
                    self.inner
                        .next_seq
                        .store((seq + 1) | CAPTURE_NONEMPTY, Ordering::Release);
                    return Some(seq);
                }
                self.inner.next_seq.store(
                    (seq + 1) | (self.inner.next_seq.load(Ordering::Acquire) & CAPTURE_NONEMPTY),
                    Ordering::Release,
                );
                capture.record_overflow(seq);
                drop(guard);
                for handler in pending {
                    handler.on_event_dropped();
                }
                return Some(seq);
            }
        }
        for handler in pending {
            handler.on_event_dropped();
        }
        None
    }

    /// Whether the capture queue still holds `seq`.
    pub fn captured_contains(&self, seq: u64) -> bool {
        self.inner
            .lock_capture()
            .as_ref()
            .is_some_and(|capture| capture.queue.iter().any(|entry| entry.seq == seq))
    }

    /// Open a guaranteed section: events a bounded handler refuses while any
    /// section is open are retained (bounded by an internal cap) instead of
    /// dropped, and [`GuaranteedSection::drain`] waits until every event
    /// retained up to the section's close has been accepted by every handler
    /// that refused it.
    ///
    /// This is the backpressure path for events whose producer is about to
    /// make them unrecoverable — acknowledging a stanza to the server, or
    /// proceeding past an app-state cursor that has already advanced. The
    /// producer opens the section, dispatches, drains, and only then
    /// acknowledges. A slow consumer therefore stalls the producer instead
    /// of silently losing an acknowledged event, and retention stays bounded
    /// because the producer cannot run ahead of its own drain.
    ///
    /// The guarantee is acceptance by every interested handler's mailbox,
    /// not callback completion and not durability across a process crash.
    /// Concurrent producers share one retention queue, so a drain also waits
    /// for events retained by sections that overlapped it; ordering against
    /// concurrent producers is unchanged from ordinary dispatch. A consumer
    /// callback must not block waiting for the producer's own progress (the
    /// next event, a sync it is gating): the mailbox only frees when
    /// callbacks return, so that shape deadlocks until shutdown.
    pub fn begin_guaranteed_section(&self) -> GuaranteedSection {
        self.begin_section(SectionKind::Producer)
    }

    /// A section covering everything currently retained, for a producer
    /// that owes acceptance of an earlier abandoned drain (an empty
    /// app-state batch after a cancelled one) rather than its own events.
    pub fn begin_retained_drain_section(&self) -> GuaranteedSection {
        self.begin_section(SectionKind::RetainedDrain)
    }

    #[inline(never)]
    fn begin_section(&self, kind: SectionKind) -> GuaranteedSection {
        let start_seq = {
            let mut guard = self.inner.lock_capture();
            let next_seq = self.inner.next_seq.load(Ordering::Acquire) & CAPTURE_SEQ_MASK;
            let capture = CoreEventBusInner::capture_state(&mut guard);
            // A retained-drain section starts at the oldest retained
            // event: overflow before it was already reported to its
            // producer and must not block this drain. An ordinary
            // section starts at the next sequence, owing only its own.
            let start_seq = if kind == SectionKind::RetainedDrain {
                capture.queue.front().map_or(next_seq, |entry| entry.seq)
            } else {
                next_seq
            };
            capture.active_starts.push(start_seq);
            capture.prune_overflow();
            start_seq
        };
        GuaranteedSection {
            bus: self.clone(),
            start_seq,
            phase: SectionPhase::Open,
            kind,
        }
    }

    /// Sequence of the oldest retained event, if any.
    pub fn oldest_captured_seq(&self) -> Option<u64> {
        self.inner
            .lock_capture()
            .as_ref()
            .and_then(|capture| capture.queue.front().map(|entry| entry.seq))
    }

    /// Next capture sequence a refused guaranteed event will take.
    pub fn captured_next_seq(&self) -> u64 {
        self.inner.next_seq.load(Ordering::Acquire) & CAPTURE_SEQ_MASK
    }

    /// Events currently retained for guaranteed sections. Zero on the warm
    /// path; nonzero means a bounded consumer is behind and a producer is
    /// (or is about to be) backpressured at its drain.
    pub fn captured_pending(&self) -> usize {
        self.inner
            .lock_capture()
            .as_ref()
            .map_or(0, |capture| capture.queue.len())
    }

    /// Dispatch an event that is only built when somebody is listening for
    /// `kind`.
    ///
    /// [`Self::dispatch`] already costs nothing once it is called with no
    /// interested handler — but the payload has been built by then, and for a
    /// producer whose payload is a `Vec` (a group notification's participants,
    /// a device list) or a set of owned strings that construction *is* the
    /// whole cost of the notification for a consumer that does not want it.
    /// Callers whose payload is a couple of `Jid` clones should keep using
    /// `dispatch`: the closure buys nothing there and reads worse.
    ///
    /// `kind` must be the kind `build` returns; a mismatch would gate on one
    /// kind and deliver another, so it is checked in debug builds.
    pub fn dispatch_with(&self, kind: EventKind, build: impl FnOnce() -> Event) {
        if !self.has_handler_for(kind) {
            return;
        }
        let event = build();
        debug_assert_eq!(
            event.kind(),
            kind,
            "dispatch_with gated on a different kind than it built"
        );
        self.dispatch(event);
    }
}

/// Outcome of draining a [`GuaranteedSection`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum SectionDrain {
    /// Every event retained through the section's close was accepted by
    /// every handler that refused it. The producer may acknowledge.
    Accepted,
    /// The head retained event waits on a handler that cannot signal freed
    /// space (a host-owned receiver). Retry on a short timer.
    Waiting,
    /// Capture overflow dropped an event inside the section's range. The
    /// producer must not acknowledge on the strength of this section.
    Dropped,
}

/// One open guaranteed section; see [`CoreEventBus::begin_guaranteed_section`].
///
/// Dropping it without draining closes the section and leaves any retained
/// events queued for the next section's drain, so a cancelled producer does
/// not lose events it already dispatched — the next guaranteed producer
/// delivers them before it acknowledges its own.
#[must_use = "dropping the section without draining leaves retained events for the next drain"]
pub struct GuaranteedSection {
    bus: CoreEventBus,
    start_seq: u64,
    phase: SectionPhase,
    kind: SectionKind,
}

/// Lifecycle of a [`GuaranteedSection`]: the close target and the decided
/// outcome exist only in the phases that have earned them, so a finished
/// section cannot be observed without its outcome and an open one cannot
/// carry a stale target.
#[derive(Clone, Copy)]
enum SectionPhase {
    Open,
    /// Closed; `target` is the last sequence this section waits for, fixed
    /// at first close so later producers cannot extend its acknowledgement
    /// boundary.
    Closed {
        target: Option<u64>,
    },
    /// Outcome decided; only then may overflow records for this section's
    /// range be pruned. The target is retained because a cached `Dropped`
    /// still owes delivery of the retained queue through it.
    Finished {
        target: Option<u64>,
        outcome: SectionDrain,
    },
}

/// What a section owes. Retained-drain sections deliver the queue even when
/// overflow already decided the outcome; ordinary producers exit early.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SectionKind {
    Producer,
    RetainedDrain,
}

/// Releases the single-drainer election on drop, including cancellation, and
/// wakes producers waiting to take over or observe progress.
struct DrainerGuard {
    inner: Arc<CoreEventBusInner>,
}

impl Drop for DrainerGuard {
    fn drop(&mut self) {
        {
            let mut capture = self.inner.lock_capture();
            if let Some(state) = capture.as_deref_mut() {
                state.drainer = DrainerState::Idle;
            }
            CoreEventBusInner::release_capture_if_idle(&mut capture);
        }
        self.inner.notify_capture_progress();
    }
}

impl GuaranteedSection {
    fn final_outcome(&self) -> Option<SectionDrain> {
        match self.phase {
            SectionPhase::Finished { outcome, .. } => Some(outcome),
            SectionPhase::Open | SectionPhase::Closed { .. } => None,
        }
    }

    fn close(&mut self) -> Option<u64> {
        match self.phase {
            SectionPhase::Closed { target } | SectionPhase::Finished { target, .. } => target,
            SectionPhase::Open => {
                // Under the capture lock, which also serializes sequence
                // assignment: a refusal either records its overflow before
                // this target is fixed, or takes a sequence past it.
                let target = {
                    let _capture = self.bus.inner.lock_capture();
                    (self.bus.inner.next_seq.load(Ordering::Acquire) & CAPTURE_SEQ_MASK)
                        .checked_sub(1)
                };
                self.phase = SectionPhase::Closed { target };
                target
            }
        }
    }

    /// Last sequence this section waits for, fixing its close first.
    pub fn target_seq(&mut self) -> Option<u64> {
        self.close()
    }

    /// Record the decided outcome and release this section's overflow
    /// records for pruning. Until here the section's start stays in
    /// `active_starts`, even after close, so a newer section opening
    /// cannot prune the evidence this drain still has to report.
    fn finish(&mut self, outcome: SectionDrain) -> SectionDrain {
        if let Some(decided) = self.final_outcome() {
            return decided;
        }
        {
            let target = match self.phase {
                SectionPhase::Closed { target } => target,
                SectionPhase::Open | SectionPhase::Finished { .. } => None,
            };
            self.phase = SectionPhase::Finished { target, outcome };
            let mut guard = self.bus.inner.lock_capture();
            if let Some(capture) = guard.as_deref_mut()
                && let Some(position) = capture
                    .active_starts
                    .iter()
                    .position(|&start| start == self.start_seq)
            {
                capture.active_starts.swap_remove(position);
            }
            if let Some(capture) = guard.as_deref_mut() {
                capture.prune_overflow();
            }
            CoreEventBusInner::release_capture_if_idle(&mut guard);
        }
        outcome
    }

    fn outcome(&self, capture: Option<&CaptureState>, target: u64) -> SectionDrain {
        if let Some(outcome) = self.final_outcome() {
            return outcome;
        }
        // No capture state means the queue drained and every overflow
        // record was pruned before the box went back: nothing was lost
        // inside this section's range that is still owed a report.
        if capture.is_some_and(|capture| capture.overflowed(self.start_seq, target)) {
            SectionDrain::Dropped
        } else {
            SectionDrain::Accepted
        }
    }

    /// Close the section and report its outcome if it is already decided,
    /// without waiting. Producers racing the drain against shutdown check
    /// this first, so a section that completed before shutdown fired is
    /// not reported abandoned.
    #[inline(never)]
    pub fn completed_outcome(&mut self) -> Option<SectionDrain> {
        if let Some(outcome) = self.final_outcome() {
            return Some(outcome);
        }
        let Some(target) = self.close() else {
            return Some(self.finish(SectionDrain::Accepted));
        };
        // An empty section owes nothing: retained events from before it
        // opened belong to their own producers, and waiting on them
        // would stall an unrelated stanza behind a stuck consumer.
        if target < self.start_seq {
            return Some(self.finish(SectionDrain::Accepted));
        }
        let guard = self.bus.inner.lock_capture();
        let capture = guard.as_deref();
        // Overflow already decided this section: report Dropped without
        // waiting for the retained queue, so a flood of overflowed
        // producers exits instead of piling up behind a stuck consumer.
        // Retained events stay queued for the next drain.
        if capture.is_some_and(|capture| capture.overflowed(self.start_seq, target))
            && self.kind == SectionKind::Producer
        {
            drop(guard);
            return Some(self.finish(SectionDrain::Dropped));
        }
        let drained = capture.is_none_or(|capture| {
            capture.drained_seq.is_some_and(|seq| seq >= target)
                || capture.queue.front().is_none_or(|entry| entry.seq > target)
        });
        if !drained {
            return None;
        }
        let outcome = self.outcome(capture, target);
        drop(guard);
        Some(self.finish(outcome))
    }

    /// Wait until every event retained up to this section's close has been
    /// accepted by every handler that refused it.
    ///
    /// One producer drains the shared queue at a time; others wait for
    /// progress. Cancellation is safe: retained events stay queued and the
    /// next drain resumes them. A handler that never accepts again (a
    /// consumer that stopped reading without closing or unsubscribing)
    /// stalls the drain — that stall is the backpressure, and producers
    /// that must not stall past shutdown race this future against their
    /// shutdown signal. Unsubscribing releases the handler's retained
    /// events as dropped: there is nobody left to guarantee delivery to.
    #[inline(never)]
    pub async fn drain(&mut self) -> SectionDrain {
        // A cached Dropped outcome still owes delivery of the retained
        // queue through this section's target; only Accepted is final
        // without draining.
        if self.final_outcome() == Some(SectionDrain::Accepted) {
            return SectionDrain::Accepted;
        }
        let Some(target) = self.close() else {
            return self.finish(SectionDrain::Accepted);
        };
        if target < self.start_seq {
            return self.finish(SectionDrain::Accepted);
        }
        let inner = &self.bus.inner;
        loop {
            // No capture state: the queue drained and the box went back
            // before this drain ran, so the outcome is already decided.
            let Some(progress_event) = inner.capture_progress() else {
                let outcome = self.outcome(None, target);
                return self.finish(outcome);
            };
            // Register before checking progress so a drain that finishes
            // between the check and the wait still wakes this producer.
            let progress = progress_event.listen();
            let is_drainer = {
                let mut guard = inner.lock_capture();
                let Some(capture) = guard.as_deref_mut() else {
                    drop(guard);
                    let outcome = self.outcome(None, target);
                    return self.finish(outcome);
                };
                if capture.drained_seq.is_some_and(|seq| seq >= target)
                    || capture.queue.front().is_none_or(|entry| entry.seq > target)
                {
                    let outcome = self.outcome(Some(capture), target);
                    drop(guard);
                    return self.finish(outcome);
                }
                if capture.drainer == DrainerState::Draining {
                    false
                } else {
                    capture.drainer = DrainerState::Draining;
                    true
                }
            };
            if !is_drainer {
                progress.await;
                continue;
            }
            let _guard = DrainerGuard {
                inner: Arc::clone(inner),
            };
            let mut opportunistic_limit: Option<u64> = None;
            loop {
                // Events retained after this section closed (ordinary
                // producers queueing behind the capture) have no drainer
                // of their own; deliver them opportunistically while
                // space allows, without extending this section's
                // acknowledgement boundary or waiting on them.
                let (head, beyond_target) = {
                    let guard = inner.lock_capture();
                    let Some(capture) = guard.as_deref() else {
                        drop(guard);
                        let outcome = self.outcome(None, target);
                        return self.finish(outcome);
                    };
                    if capture.queue.is_empty() {
                        let outcome = self.outcome(Some(capture), target);
                        drop(guard);
                        return self.finish(outcome);
                    }
                    let beyond = capture
                        .queue
                        .front()
                        .is_some_and(|entry| entry.seq > target);
                    if beyond {
                        // Fixed tail snapshot: later arrivals belong to
                        // a separate drain, so this poll stays bounded.
                        let limit = *opportunistic_limit.get_or_insert_with(|| {
                            inner.next_seq.load(Ordering::Acquire) & CAPTURE_SEQ_MASK
                        });
                        if capture
                            .queue
                            .front()
                            .is_some_and(|entry| entry.seq >= limit)
                        {
                            let outcome = self.outcome(Some(capture), target);
                            drop(guard);
                            return self.finish(outcome);
                        }
                    }
                    (
                        capture.queue.front().map(|entry| {
                            (entry.seq, Arc::clone(&entry.event), entry.pending.clone())
                        }),
                        beyond,
                    )
                };
                let Some((seq, event, pending)) = head else {
                    let guard = inner.lock_capture();
                    let outcome = self.outcome(guard.as_deref(), target);
                    drop(guard);
                    return self.finish(outcome);
                };
                // Register the progress listener before checking
                // subscriptions: an unsubscribe after the snapshot notifies
                // capture progress, and this same listener is awaited
                // below, so the wakeup cannot be missed.
                let progress = inner.capture_progress().map(|event| event.listen());
                let subscribed: Vec<usize> = self
                    .bus
                    .snapshot()
                    .handlers
                    .iter()
                    .map(|entry| Arc::as_ptr(&entry.handler) as *const () as usize)
                    .collect();
                // Each listener stays paired with its handler.
                let listeners: Vec<(usize, Option<event_listener::EventListener>)> = pending
                    .iter()
                    .map(|handler| {
                        (
                            Arc::as_ptr(handler) as *const () as usize,
                            handler.space_listener(),
                        )
                    })
                    .collect();
                let mut remaining = Vec::new();
                for handler in pending {
                    if !subscribed.contains(&(Arc::as_ptr(&handler) as *const () as usize)) {
                        handler.on_event_dropped();
                    } else if !handler.try_handle_event(Arc::clone(&event)) {
                        remaining.push(handler);
                    }
                }
                if remaining.is_empty() {
                    // The popped entry can hold the last reference to a
                    // handler whose destructor unsubscribes from this bus,
                    // which retakes the capture lock to notify progress:
                    // it must drop after the guard, never under it. The
                    // replaced pending list below is the same shape.
                    let popped = {
                        let mut guard = inner.lock_capture();
                        let mut popped = None;
                        if let Some(capture) = guard.as_deref_mut() {
                            // Only this drainer pops the head, and producers only
                            // append, so the head is still the entry just accepted.
                            debug_assert_eq!(
                                capture.queue.front().map(|entry| entry.seq),
                                Some(seq)
                            );
                            popped = capture.queue.pop_front();
                            if capture.queue.is_empty() {
                                capture.queue.shrink_to_fit();
                                capture.overflow.shrink_to_fit();
                                capture.active_starts.shrink_to_fit();
                            }
                            capture.drained_seq = Some(seq);
                            if capture.queue.is_empty() {
                                inner.next_seq.store(
                                    inner.next_seq.load(Ordering::Acquire) & CAPTURE_SEQ_MASK,
                                    Ordering::Release,
                                );
                            }
                        }
                        popped
                    };
                    drop(popped);
                    inner.notify_capture_progress();
                    continue;
                }
                let remaining_ptrs: Vec<usize> = remaining
                    .iter()
                    .map(|handler| Arc::as_ptr(handler) as *const () as usize)
                    .collect();
                let mut waiters: Vec<event_listener::EventListener> = Vec::new();
                let mut unsignalled = false;
                for (ptr, listener) in listeners {
                    if !remaining_ptrs.contains(&ptr) {
                        continue;
                    }
                    match listener {
                        Some(listener) => waiters.push(listener),
                        None => unsignalled = true,
                    }
                }
                let mut remaining = Some(remaining);
                let replaced = {
                    let mut guard = inner.lock_capture();
                    if let Some(capture) = guard.as_deref_mut()
                        && let Some(entry) = capture.queue.front_mut()
                        && entry.seq == seq
                    {
                        Some(std::mem::replace(
                            &mut entry.pending,
                            remaining.take().expect("remaining not yet taken"),
                        ))
                    } else {
                        None
                    }
                };
                drop(replaced);
                drop(remaining);
                if beyond_target {
                    let guard = inner.lock_capture();
                    let outcome = self.outcome(guard.as_deref(), target);
                    drop(guard);
                    return self.finish(outcome);
                }
                if unsignalled {
                    // A still-refusing handler cannot signal freed space;
                    // hand back to the producer's timer retry instead of
                    // parking on a different handler's signal. The guard
                    // still notifies on drop: concurrent drains waiting on
                    // progress must wake to take their own Waiting outcome
                    // and timer-retry, not park behind this drainer.
                    return SectionDrain::Waiting;
                }
                // Also wake on capture progress: an unsubscribe notifies it,
                // and a parked drain must re-check subscription.
                if let Some(progress) = progress {
                    waiters.push(progress);
                }
                futures::future::select_all(waiters).await;
            }
        }
    }
}

impl Drop for GuaranteedSection {
    fn drop(&mut self) {
        if matches!(self.phase, SectionPhase::Open) {
            self.close();
        }
        if self.final_outcome().is_none() {
            let _ = self.finish(SectionDrain::Dropped);
        }
    }
}

/// Payload of the retired [`Event::RetiredPushNameUpdate`], kept only so that
/// variant can keep its position in an index-based `Serialize` format.
///
/// Deliberately empty: the fields it used to carry named a comparison this
/// repository cannot make, and leaving them would keep promising it. Nothing
/// constructs this and nothing dispatches the variant it fills.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct RetiredPushNameUpdate {}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct SelfPushNameUpdated {
    pub from_server: bool,
    pub old_name: String,
    pub new_name: String,
}

/// A batched app-state sync finished without leaving every collection synced.
///
/// Collections are named as they appear on the wire (`critical_block`,
/// `regular_high`, …) rather than as an enum, so the payload stays stable if the
/// set of collections changes.
///
/// `fatal` is the one a consumer usually has to act on: the server refused the
/// collection, and repeating the request gets the same answer. A snapshot
/// whose MAC did not validate locally also lands here, because the server did
/// answer and this side refused the snapshot. Repeating the request then
/// serves the same snapshot until the primary device supplies a recovery or
/// the server state moves. WhatsApp Web treats a refusal as grounds to
/// notify the primary device and log out; this library will not end a
/// session on its own, so it reports the refusal and keeps the connection.
/// When `connected` is true the client dispatched
/// [`Event::Connected`] anyway and is usable, minus whatever those collections
/// carry — for `critical_block` that includes the push name, so presence stays
/// unavailable until it syncs.
///
/// The initial sync that follows pairing normally connects, so its report
/// normally carries `connected: true`. A `false` means no [`Event::Connected`]
/// accompanied this report: a sync that ran before the connection was ready,
/// such as one a `syncd_app_state` dirty bit started while the offline backlog
/// was still being processed, or an initial sync whose connection was paused,
/// superseded or rejected by the server as it finished.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct AppStateSyncFailed {
    /// Refused outright by the server (400/404), or a snapshot this side
    /// refused because its MAC did not validate. Terminal for this
    /// connection and this round either way.
    pub fatal: Vec<String>,
    /// Did not sync, but a later attempt can.
    pub retryable: Vec<String>,
    /// Another writer held the collection, so this sync did nothing for it.
    pub skipped: Vec<String>,
    /// Whether the client went on to dispatch [`Event::Connected`].
    pub connected: bool,
}

/// Type of device list update notification.
/// Matches WhatsApp Web's device notification types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, crate::WireEnum)]
pub enum DeviceListUpdateType {
    /// A device was added to the user's account
    #[wire = "add"]
    Add,
    /// A device was removed from the user's account
    #[wire = "remove"]
    Remove,
    /// Device information was updated
    #[wire = "update"]
    Update,
}

impl From<crate::stanza::devices::DeviceNotificationType> for DeviceListUpdateType {
    fn from(t: crate::stanza::devices::DeviceNotificationType) -> Self {
        match t {
            crate::stanza::devices::DeviceNotificationType::Add => Self::Add,
            crate::stanza::devices::DeviceNotificationType::Remove => Self::Remove,
            crate::stanza::devices::DeviceNotificationType::Update => Self::Update,
        }
    }
}

/// Device information from notification.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct DeviceNotificationInfo {
    /// Device ID (extracted from JID)
    pub device_id: u32,
    /// Optional key index
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_index: Option<u32>,
}

/// Device list update notification.
/// Emitted when a user's device list changes (device added/removed/updated).
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct DeviceListUpdate {
    /// The user whose device list changed (from attribute)
    pub user: Jid,
    /// Optional LID user (for LID-PN mapping)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lid_user: Option<Jid>,
    /// Type of update (add/remove/update)
    pub update_type: DeviceListUpdateType,
    /// Affected devices with detailed info
    pub devices: Vec<DeviceNotificationInfo>,
    /// Key index info (for add/remove)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_index: Option<crate::stanza::devices::KeyIndexInfo>,
    /// Contact hash (for update - used for contact lookup)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contact_hash: Option<String>,
}

/// Identity key changed for a user (e.g., user reinstalled WhatsApp).
/// Emitted after device record cleanup so sessions and sender keys are cleared.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct IdentityChange {
    /// The user whose identity changed
    pub user: Jid,
    /// Optional LID for the user
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lid_user: Option<Jid>,
    /// `true` when detected locally while saving a peer's new identity during
    /// decrypt (mirrors WA Web `saveIdentity` -> `handleNewIdentity`), `false`
    /// when triggered by the server's `<identity/>` notification.
    pub implicit: bool,
    /// Previous raw Curve25519 public identity key, without the Signal type byte.
    /// Absent when a custom store reports a change without retaining the keys,
    /// or a storage error prevented reading the prior key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_identity_key: Option<crate::types::byte_roles::IdentityKeyBytes>,
    /// Replacement raw public key. Server identity notifications contain no new
    /// key, so this is absent until a subsequent key fetch or local replacement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_identity_key: Option<crate::types::byte_roles::IdentityKeyBytes>,
}

/// Type of business status update.
#[derive(Debug, Clone, Copy, PartialEq, Eq, crate::WireEnum)]
pub enum BusinessUpdateType {
    #[wire = "removed_as_business"]
    RemovedAsBusiness,
    #[wire = "verified_name_changed"]
    VerifiedNameChanged,
    #[wire = "profile_updated"]
    ProfileUpdated,
    #[wire = "products_updated"]
    ProductsUpdated,
    #[wire = "collections_updated"]
    CollectionsUpdated,
    #[wire = "subscriptions_updated"]
    SubscriptionsUpdated,
    #[wire_default]
    #[wire = "unknown"]
    Unknown,
}

impl From<crate::stanza::business::BusinessNotificationType> for BusinessUpdateType {
    fn from(t: crate::stanza::business::BusinessNotificationType) -> Self {
        match t {
            crate::stanza::business::BusinessNotificationType::RemoveJid
            | crate::stanza::business::BusinessNotificationType::RemoveHash => {
                Self::RemovedAsBusiness
            }
            crate::stanza::business::BusinessNotificationType::VerifiedNameJid
            | crate::stanza::business::BusinessNotificationType::VerifiedNameHash => {
                Self::VerifiedNameChanged
            }
            crate::stanza::business::BusinessNotificationType::Profile
            | crate::stanza::business::BusinessNotificationType::ProfileHash => {
                Self::ProfileUpdated
            }
            crate::stanza::business::BusinessNotificationType::Product => Self::ProductsUpdated,
            crate::stanza::business::BusinessNotificationType::Collection => {
                Self::CollectionsUpdated
            }
            crate::stanza::business::BusinessNotificationType::Subscriptions => {
                Self::SubscriptionsUpdated
            }
            crate::stanza::business::BusinessNotificationType::Unknown => Self::Unknown,
        }
    }
}

/// Business status update notification.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct BusinessStatusUpdate {
    /// The business account whose status changed.
    pub jid: Jid,
    pub update_type: BusinessUpdateType,
    #[serde(with = "crate::time::serde_seconds")]
    pub timestamp: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_jid: Option<Jid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_name: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub product_ids: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub collection_ids: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subscriptions: Vec<BusinessSubscription>,
}

/// A contact's default disappearing messages setting changed.
///
/// Sent by the server as `<notification type="disappearing_mode">`.
/// WA Web: `WAWebHandleDisappearingModeNotification` →
/// `WAWebUpdateDisappearingModeForContact`.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct DisappearingModeChanged {
    /// The contact whose setting changed.
    pub from: Jid,
    /// New duration in seconds (0 = disabled, 86400 = 24h, etc.).
    pub duration: u32,
    /// When the setting was changed.
    /// Consumers should only apply this if it's newer than their stored value.
    #[serde(with = "crate::time::serde_seconds")]
    pub setting_timestamp: Timestamp,
}

/// An event dispatched by the client to registered handlers.
///
/// # Stability
///
/// The enum is `#[non_exhaustive]`, so match arms must keep a `_` catch-all.
/// Every payload struct is sealed the same way — `#[non_exhaustive]` plus a
/// `bon` builder for construction — so a payload can gain fields without
/// breaking consumers. Read the fields you need (`ack.class`) or keep a `..`
/// rest when destructuring, rather than binding every field. Construct payloads
/// via their generated builder (`ServerAck::builder()…build()`), not a struct
/// literal; a maybe-absent field is always modeled as `Option<T>` (with a
/// `maybe_*` setter), never an empty-string / zero sentinel. Even the
/// unit-marker events are empty sealed structs built as
/// `Connected::builder().build()`, so a new payload must follow the pattern.
///
/// `Debug` output is intentionally variant-name-only (`{:?}` prints e.g.
/// `Messages`): a derived impl would drag the entire generated proto `Debug`
/// graph into the binary. `Serialize` the event when full contents are needed.
#[derive(Clone, Serialize)]
#[non_exhaustive]
pub enum Event {
    Connected(Connected),
    Disconnected(Disconnected),
    PairSuccess(PairSuccess),
    PairError(PairError),
    /// The device was logged out: unlinked, locked, or refused at connect.
    /// Terminal for the session, so it fires at most once per connection.
    ///
    /// Boxed for the same reason as [`Event::IncomingCall`]: at 328 bytes it
    /// was the variant setting the size of every `Event`, and every
    /// dispatched event is one `Arc` allocation of that size whatever its
    /// payload. A `<presence>` is not obliged to pay for a logout stanza.
    LoggedOut(Box<LoggedOut>),
    PairingQrCode(PairingQrCode),
    PairingCode(PairingCode),
    PairingCodeRefresh(PairingCodeRefresh),
    PairingCodeError(PairingCodeError),
    PairingQrCodesExhausted(PairingQrCodesExhausted),
    QrScannedWithoutMultidevice(QrScannedWithoutMultidevice),
    ClientOutdated(ClientOutdated),

    /// One or more decrypted inbound messages, in arrival order. Live traffic arrives as single-message
    /// batches; an offline drain delivers one batch per durable commit, so a
    /// consumer never sees a message that a registered durability hook has
    /// not committed. The `Arc` slice is shared with the hook call — same
    /// items, same order, no copies.
    ///
    /// With a hook registered this event is at-least-once, like the hook: a
    /// redelivery whose buffered copy survived (e.g. the post-commit cleanup
    /// failed and the ack was lost) replays through the same commit and
    /// dispatches again. Exceptions that bypass the hook: newsletter
    /// messages (plaintext, acked on their own path, never redelivered) and
    /// PDO placeholder recoveries (identified by
    /// `info.unavailable_request_id`) dispatch event-only.
    ///
    /// A sender retrying its own outbox resends one message re-encrypted, which
    /// no ratchet can see as a duplicate. Such a resend collapses to a single
    /// dispatch, keyed by chat, id and sender, for as long as the
    /// `dispatched_messages` window holds;
    /// `stats().messages_suppressed_duplicate` counts them. The collapse covers
    /// what arrives as a decrypted payload for this device, so a message
    /// delivered in several `msmsg` parts under one stanza id is out of scope:
    /// suppressing there could drop a part, and a lost part is worse than a
    /// duplicate event.
    Messages(MessageBatch),
    Receipt(Receipt),
    /// The server `<ack>`-ed (or nack-ed) an outgoing stanza.
    ///
    /// Observe-only: dispatched for every server `<ack>` that carries an id,
    /// before and independently of the internal ack-waiter resolution, so it
    /// never interacts with the send/phash flow. Lets consumers measure
    /// send → server-accept latency and surface nack codes programmatically
    /// (today nacks are only visible as `warn!` logs).
    ServerAck(ServerAck),
    UndecryptableMessage(UndecryptableMessage),
    #[serde(skip)]
    Notification(Arc<OwnedNodeRef>),

    ChatPresence(ChatPresenceUpdate),
    Presence(PresenceUpdate),
    PictureUpdate(PictureUpdate),
    UserAboutUpdate(UserAboutUpdate),
    ContactUpdated(ContactUpdated),
    ContactNumberChanged(ContactNumberChanged),
    ContactSyncRequested(ContactSyncRequested),

    /// Group metadata/settings/participant change from w:gp2 notification.
    GroupUpdate(GroupUpdate),
    ContactUpdate(ContactUpdate),

    /// Incoming `<call>` stanza from the server (offer, preaccept, accept,
    /// reject, terminate). Mirror of WA Web's inbound call signaling.
    ///
    /// Boxed for the same reason as [`Event::HistorySync`]: at 432 bytes it was
    /// one of the two variants setting the size of every `Event`, and every
    /// dispatched event is one `Arc` allocation of that size whatever its
    /// payload. A `<presence>` is not obliged to pay for a call offer.
    IncomingCall(Box<IncomingCall>),

    /// A call that must not ring (e.g. an offer replayed from the offline queue on reconnect).
    /// Surfaced separately from [`IncomingCall`] so a consumer cannot accidentally auto-accept a
    /// dead call. Mirror of WA Web's `cancel_call` + `missed_call`.
    ///
    /// For a stale offer carrying a nonempty direct encrypted payload, a
    /// redelivery of the same payload surfaces this once at ingress, and
    /// only while its fingerprint remains in the bounded in-memory dedup
    /// set. A different caller, call ID, or outcome, and eviction from that
    /// set, can each produce another notice. Each bounded observer may drop
    /// the event independently, and such a drop does not request replay, so
    /// ingress dedup is not a guarantee that any observer received it.
    MissedCall(MissedCall),

    /// An incoming call we were ringing for was answered/declined on another of our devices, so the
    /// caller dismissed this one. Distinct from [`MissedCall`] -- mirrors WA Web's AcceptedElsewhere /
    /// Rejected call-log outcomes (`<terminate reason="accepted_elsewhere"|"rejected_elsewhere">`).
    ///
    /// Like [`MissedCall`], a redelivery of the same encrypted stale offer
    /// payload surfaces this once at ingress while its fingerprint remains
    /// in the bounded in-memory dedup set. Each bounded observer may drop
    /// it independently, and such a drop does not request replay.
    CallEndedElsewhere(CallEndedElsewhere),

    /// Retired: nothing dispatches this, and nothing can. The payload promised
    /// an old-name/new-name comparison, and this repository holds no contact
    /// store to source the previous name from. Read the current name from
    /// [`crate::types::message::MessageInfo::push_name`] instead.
    ///
    /// The variant stays because its *position* is load-bearing, for the same
    /// reason new variants are appended rather than inserted: an index-based
    /// `Serialize` format keys variants by position, so dropping one renumbers
    /// every variant after it and changes how already-stored events decode.
    RetiredPushNameUpdate(RetiredPushNameUpdate),

    SelfPushNameUpdated(SelfPushNameUpdated),
    PinUpdate(PinUpdate),
    MuteUpdate(MuteUpdate),
    ArchiveUpdate(ArchiveUpdate),
    StarUpdate(StarUpdate),
    MarkChatAsReadUpdate(MarkChatAsReadUpdate),
    DeleteChatUpdate(DeleteChatUpdate),
    ClearChatUpdate(ClearChatUpdate),
    UserStatusMuteUpdate(UserStatusMuteUpdate),
    DeleteMessageForMeUpdate(DeleteMessageForMeUpdate),
    LabelEditUpdate(LabelEditUpdate),
    LabelAssociationUpdate(LabelAssociationUpdate),

    HistorySync(Box<LazyHistorySync>),
    OfflineSyncPreview(OfflineSyncPreview),
    OfflineSyncCompleted(OfflineSyncCompleted),
    /// The server marked one of its cached protocol domains dirty.
    DirtyState(DirtyState),

    /// Device list changed for a user (device added/removed/updated)
    DeviceListUpdate(DeviceListUpdate),

    /// Identity key changed (user reinstalled WhatsApp)
    IdentityChange(IdentityChange),

    /// Business account status changed (verified name, profile, conversion to personal)
    BusinessStatusUpdate(BusinessStatusUpdate),

    StreamReplaced(StreamReplaced),
    /// The server temporarily banned the account. Like [`Event::LoggedOut`]
    /// it fires at most once per connection, and carries the whole
    /// `<failure>` stanza, so it is boxed for the same reason.
    TemporaryBan(Box<TemporaryBan>),
    ConnectFailure(ConnectFailure),
    StreamError(StreamError),

    /// A contact changed their default disappearing messages setting.
    DisappearingModeChanged(DisappearingModeChanged),

    /// Newsletter live update (reaction counts changed, message updates, etc.).
    NewsletterLiveUpdate(NewsletterLiveUpdate),

    /// Raw decoded stanza, emitted before router dispatch.
    /// Library extension — no WA Web equivalent (WA Web has no raw stanza observer).
    /// Gated by `Client::acquire_raw_node_forwarding()` to avoid overhead when unused.
    #[serde(skip)]
    RawNode(Arc<OwnedNodeRef>),

    /// Server-pushed MEX (GraphQL) update. Routed by the textual `op_name`,
    /// which is stable across WA Web bundle releases.
    MexNotification(MexNotification),

    /// SHORTCAKE_PASSKEY: the server asked for a WebAuthn assertion to gate this
    /// companion link. Carries the verbatim `PublicKeyCredentialRequestOptions`
    /// JSON; the host obtains an assertion (via [`crate::sync_marker`]-agnostic
    /// authenticator) and the client sends it back. If a passkey authenticator is
    /// registered the client drives this automatically; this event is for hosts
    /// that drive the assertion manually.
    PairPasskeyRequest(PairPasskeyRequest),

    /// SHORTCAKE_PASSKEY: the link reached the verification stage. `code` is the
    /// 8-char (dashed) pairing code; when `skip_handoff_ux` is set, continuity was
    /// proven via the handoff proof and the code need not be shown to the user.
    PairPasskeyConfirmation(PairPasskeyConfirmation),

    /// SHORTCAKE_PASSKEY: the passkey link failed. `continuation` distinguishes a
    /// failure during the continuation/verification stage from the initial request.
    PairPasskeyError(PairPasskeyError),

    /// A batched app-state sync left one or more collections unsynced. See
    /// [`AppStateSyncFailed`] for what each bucket means and when the client
    /// connected anyway.
    ///
    /// Appended, not inserted: `Event` derives `Serialize`, and an index-based
    /// format (bincode, postcard) keys variants by position, so slotting one in
    /// beside its relatives would renumber every variant after it and change how
    /// already-stored events decode.
    AppStateSyncFailed(AppStateSyncFailed),

    /// One decrypted `<enc>` payload, emitted before it is decoded.
    ///
    /// Library extension — no WA Web equivalent. Gated by
    /// `Client::acquire_decrypted_payload_forwarding()` so nothing is cloned
    /// while unused.
    ///
    /// Last, like every new variant: a binary `Serialize` format writes the
    /// variant index, so inserting in the middle renumbers everything after it.
    DecryptedPayload(DecryptedPayload),

    /// One marshaled stanza that reached the transport, emitted after the write.
    ///
    /// The outbound counterpart of [`Event::RawNode`]. Library extension — no WA
    /// Web equivalent. Gated by `Client::acquire_sent_frame_forwarding()` so
    /// nothing is cloned while unused.
    SentFrame(SentFrame),

    /// A label was associated with or removed from a single *message* on a
    /// linked device (`label_message`), as opposed to a whole chat
    /// ([`LabelAssociationUpdate`]).
    MessageLabelAssociationUpdate(MessageLabelAssociationUpdate),

    /// A quick reply was created, edited, or deleted on a linked device.
    QuickReplyUpdate(QuickReplyUpdate),

    /// The account-wide "disable link previews" privacy setting changed on a
    /// linked device.
    DisableLinkPreviewsUpdate(DisableLinkPreviewsUpdate),

    /// A saved contact was deleted on a linked device. Distinct from
    /// [`ContactUpdate`]: the mutation arrives as a syncd `Remove`, carries no
    /// meaningful action payload, and means the contact left the address book.
    ContactRemoved(ContactRemoved),

    /// One `<enc>` that produced no plaintext, and why.
    ///
    /// The per-`<enc>` counterpart of [`Event::DecryptedPayload`]. Library
    /// extension — no WA Web equivalent. Gated by
    /// `Client::acquire_enc_decrypt_failed_forwarding()` so nothing is built
    /// while unused.
    ///
    /// Last, like every new variant: a binary `Serialize` format writes the
    /// variant index, so inserting in the middle renumbers everything after it.
    EncDecryptFailed(EncDecryptFailed),

    /// A call-history record synced from the primary device.
    CallLogSync(CallLogSync),

    /// The server pushed (or withdrew) a retirement deadline for this build.
    ClientExpirationChanged(ClientExpirationChanged),

    /// An offline backlog drain ended without its `<ib><offline>` end marker.
    ///
    /// Last, next to its sibling rather than next to
    /// [`Event::OfflineSyncCompleted`], for the index reason above.
    OfflineSyncInterrupted(OfflineSyncInterrupted),

    /// A chat was locked or unlocked on a linked device (`lock` syncd
    /// mutation, `LockChatAction.locked`).
    LockChatUpdate(LockChatUpdate),

    /// A sticker was added to or removed from favorites on a linked device
    /// (`favoriteSticker` syncd mutation, `StickerAction.isFavorite`).
    FavoriteStickerUpdate(FavoriteStickerUpdate),

    /// A sticker was removed from the recent-stickers list on a linked device
    /// (`removeRecentSticker` syncd mutation).
    RemoveRecentStickerUpdate(RemoveRecentStickerUpdate),

    /// The favorite chats list changed on a linked device (`favorites` syncd
    /// mutation, `FavoritesAction.favorites`).
    ///
    /// Last, like every new variant: a binary `Serialize` format writes the
    /// variant index, so inserting in the middle renumbers everything after it.
    FavoritesUpdate(FavoritesUpdate),
    StatusPrivacyUpdate(StatusPrivacyUpdate),

    /// The server pushed account reachout restriction state. The raw
    /// [`Event::MexNotification`] is also delivered to interested consumers.
    ReachoutTimelockUpdate(ReachoutTimelockUpdate),

    /// One call record from a successfully processed pairing-history chunk.
    /// Distinct from the app-state mutation envelope in [`Event::CallLogSync`].
    CallLogHistory(CallLogHistory),

    /// The account's "Keep chats archived" setting changed on a linked device
    /// (`setting_unarchiveChats` syncd mutation,
    /// `UnarchiveChatsSetting.unarchiveChats`).
    UnarchiveChatsSettingUpdate(UnarchiveChatsSettingUpdate),

    /// A chat's sublist entry was upserted or removed (`label_sublist`).
    LabelSublistUpdate(LabelSublistUpdate),
    CompanionCodeRequest(CompanionCodeRequest),

    /// The primary phone answered a full history sync request
    /// (`FULL_HISTORY_SYNC_ON_DEMAND` peer data operation).
    FullHistorySyncOnDemandResponse(FullHistorySyncOnDemandResponse),
    /// The server released the key for an incoming scheduled message.
    ///
    /// Duplicates are possible. The SDK does not deduplicate this event,
    /// because it cannot tell whether handling of a first copy finished
    /// and committed. Deduplicate on `reveal_key_id` after the revealed
    /// message is durably stored, and drop the retained envelope only then.
    ScheduledMessageRevealed(Box<ScheduledMessageRevealed>),
    /// The server reported the outcome of publishing an outgoing scheduled message.
    ///
    /// Duplicates are possible, and a later event for the same reveal key
    /// id can carry a different `status`. Treat a changed status as new
    /// information, not a duplicate. Deduplicate on `reveal_key_id` plus
    /// status after the outcome is durably recorded.
    ScheduledMessagePosted(ScheduledMessagePosted),

    /// A participant set or cleared the chat's shared theme
    /// (`CHAT_THEME_SETTING` protocol message). Boxed: the payload carries
    /// two JIDs plus the theme (whose custom-wallpaper form holds key
    /// material), which would otherwise set the size of every `Event`.
    /// Delivered in addition to the [`Event::Messages`] carrying the
    /// protocol message itself, never instead of it.
    ChatThemeUpdate(Box<ChatThemeUpdate>),

    /// A WhatsApp Business contact note was created, edited, or deleted on a
    /// linked device (`note_edit` syncd mutation).
    NoteEditUpdate(NoteEditUpdate),
    DeviceAgentUpdate(DeviceAgentUpdate),
    ChatAssignmentUpdate(ChatAssignmentUpdate),

    /// Another account set or changed its username (`UsernameSetNotification`).
    /// The raw [`Event::MexNotification`] is also delivered.
    UsernameSet(UsernameSet),

    /// Another account removed its username (`UsernameDeleteNotification`).
    /// The raw [`Event::MexNotification`] is also delivered.
    UsernameDelete(UsernameDelete),

    /// This account's own username, key or state changed, for example from
    /// another device (`AccountSyncUsernameNotification`). The raw
    /// [`Event::MexNotification`] is also delivered.
    OwnUsernameUpdate(OwnUsernameUpdate),
}

/// A linked WhatsApp Business agent.
#[derive(Debug, Clone, Serialize, bon::Builder, PartialEq, Eq)]
#[non_exhaustive]
pub struct BusinessAgent {
    pub id: String,
    pub name: String,
    /// None when the agent record has no device ID. Zero is the primary device.
    pub device_id: Option<i32>,
    pub deleted: bool,
    pub is_me: bool,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct DeviceAgentUpdate {
    pub agent_id: String,
    /// None on hard removal. Soft deletes retain the agent.
    pub agent: Option<BusinessAgent>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct ChatAssignmentUpdate {
    pub chat_jid: Jid,
    /// None on unassignment.
    pub agent_id: Option<String>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

/// Match this notification to a retained envelope by reveal key ID and chat.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct ScheduledMessageRevealed {
    pub reveal_key_id: wacore_binary::CompactString,
    #[serde(skip)]
    pub reveal_key: crate::scheduled::ScheduledRevealKey,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat: Option<Jid>,
    /// Unix seconds when the notification includes the scheduled time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct ScheduledMessagePosted {
    pub reveal_key_id: wacore_binary::CompactString,
    /// Server status. Unknown values are retained verbatim.
    pub status: wacore_binary::CompactString,
}

impl ScheduledMessagePosted {
    pub fn was_posted(&self) -> bool {
        self.status == "SUCCESS"
    }
}

/// Payload for [`Event::ChatThemeUpdate`]: a shared-theme change in a DM
/// or group, as set by `sender` for everyone in `chat`.
///
/// This is the whole inbound surface of the feature: official clients
/// render the "X changed the theme" system message locally from the
/// setting, so a consumer that wants that line synthesizes it from this
/// event. The client keeps no theme state of its own; applying, ordering
/// (by `setting_timestamp_ms`) and persisting the theme is the consumer's
/// job, as is deciding what a partial theme (only one half present)
/// preserves.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct ChatThemeUpdate {
    /// The DM or group whose shared theme changed.
    pub chat: Jid,
    /// Who set it: the peer in a DM, the participant in a group, or this
    /// account (see `is_from_me`) when another of its devices did.
    pub sender: Jid,
    /// ID of the protocol message that carried the setting.
    pub message_id: MessageId,
    /// When the stanza was sent, per its envelope.
    #[serde(with = "crate::time::serde_seconds")]
    pub timestamp: Timestamp,
    /// `settingTimestampMs` exactly as carried; `None` when the sender
    /// omitted it. This is the ordering key between competing changes,
    /// not a receipt time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setting_timestamp_ms: Option<i64>,
    /// The sender cleared the shared theme. `theme` is `None` in that
    /// case even if the setting also carried theme halves.
    pub clear_theme: bool,
    /// The new theme; `None` on a clear, and also when the setting
    /// carried no usable color scheme or wallpaper.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<ChatTheme>,
    /// Whether this account sent the change (from any of its devices).
    pub is_from_me: bool,
}

/// Payload for [`Event::PairPasskeyRequest`].
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct PairPasskeyRequest {
    /// Verbatim `PublicKeyCredentialRequestOptions` JSON from the server. Pass it
    /// straight to a WebAuthn `get` (e.g. Android Credential Manager), or parse it
    /// with `whatsapp_rust::passkey::parse_request_options`.
    pub request_options_json: String,
}

/// Payload for [`Event::PairPasskeyConfirmation`].
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct PairPasskeyConfirmation {
    pub code: String,
    pub skip_handoff_ux: bool,
}

/// Payload for [`Event::PairPasskeyError`].
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct PairPasskeyError {
    pub error: String,
    pub continuation: bool,
}

/// `payload` shape depends on `op_name`. `offline` mirrors the raw string
/// the server sets when replaying backlog (often a timestamp); presence
/// alone signals backlog vs live.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct MexNotification {
    pub op_name: String,
    pub from: Option<Jid>,
    pub stanza_id: Option<String>,
    pub offline: Option<String>,
    pub payload: serde_json::Value,
}

/// The same concrete state returned by the typed account reachout query.
/// Optional fields and unknown enforcement strings are preserved without
/// normalizing the server's deadline or inventing defaults.
pub use crate::iq::mex_operations::fetch_reachout_timelock::Xwa2FetchAccountReachoutTimelock as ReachoutTimelock;

/// Payload for [`Event::UsernameSet`].
///
/// From `data.xwa2_notify_username_on_change`, as
/// `WAWebMexUsernameUpdateNotificationHandler.mexHandleUsernameChange` reads it.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct UsernameSet {
    /// The account whose username changed.
    pub lid: Jid,
    /// The new username, without the display-only `@`.
    pub username: String,
    /// Source of the notification, if present.
    pub from: Option<Jid>,
    /// Transport stanza ID, if present.
    pub stanza_id: Option<String>,
    /// Verbatim backlog marker, if present.
    pub offline: Option<String>,
}

/// Payload for [`Event::UsernameDelete`].
///
/// From `data.xwa2_notify_username_delete`, as
/// `WAWebMexUsernameUpdateNotificationHandler.mexHandleUsernameDelete` reads it.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct UsernameDelete {
    /// The account that removed its username.
    pub lid: Jid,
    /// The name WhatsApp shows for the account now that it has no username,
    /// when the server sent one.
    pub display_name: Option<String>,
    /// Source of the notification, if present.
    pub from: Option<Jid>,
    /// Transport stanza ID, if present.
    pub stanza_id: Option<String>,
    /// Verbatim backlog marker, if present.
    pub offline: Option<String>,
}

/// This account's username settings, as an account-sync notification
/// carries them. A `None` username or key means it was removed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, serde::Deserialize, bon::Builder)]
#[non_exhaustive]
pub struct OwnUsernameInfo {
    /// The handle, without the display-only `@`.
    pub username: Option<String>,
    /// `ACTIVE` or `RESERVED`.
    pub state: Option<String>,
    /// The username key that guards lookups of this account by handle.
    #[serde(rename = "pin")]
    pub key: Option<String>,
    /// Why the settings changed. WhatsApp Web treats `REVOKED` as the server
    /// taking the username away.
    pub context: Option<String>,
}

/// Payload for [`Event::OwnUsernameUpdate`].
///
/// From `data.xwa2_notify_wa_user`. Emitted only when its `lid_jid` is this
/// account's own LID, the check
/// `WAWebMexUsernameAccountSyncNotificationHandler` makes before applying it.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct OwnUsernameUpdate {
    /// This account's LID, as the notification named it.
    pub lid: Jid,
    /// The new settings. `None` when the server left them out: WhatsApp Web
    /// then fetches them, which `client.mex().get_username()` does here.
    pub info: Option<OwnUsernameInfo>,
    /// Source of the notification, if present.
    pub from: Option<Jid>,
    /// Transport stanza ID, if present.
    pub stanza_id: Option<String>,
    /// Verbatim backlog marker, if present.
    pub offline: Option<String>,
}

/// Payload for [`Event::ReachoutTimelockUpdate`].
///
/// Emitted for `NotificationUserReachoutTimelockUpdate`, before its raw MEX
/// twin. This reports state, not an automatic outgoing-message enforcement
/// policy. In particular, `state.is_active == Some(false)` reports a lifted
/// restriction; `None` makes no assertion about whether it is active.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct ReachoutTimelockUpdate {
    /// Decoded using the pull query's state type and deserializer.
    pub state: ReachoutTimelock,
    /// Source of the notification, if present.
    pub from: Option<Jid>,
    /// Transport stanza ID, if present.
    pub stanza_id: Option<String>,
    /// Verbatim backlog marker, if present; not coerced to a boolean.
    pub offline: Option<String>,
}

impl Event {
    /// The [`EventKind`] discriminant for this event, used by the bus to test
    /// handler interest before materializing the event.
    pub fn kind(&self) -> EventKind {
        match self {
            Event::Connected(_) => EventKind::Connected,
            Event::Disconnected(_) => EventKind::Disconnected,
            Event::PairSuccess(_) => EventKind::PairSuccess,
            Event::PairError(_) => EventKind::PairError,
            Event::LoggedOut(_) => EventKind::LoggedOut,
            Event::PairingQrCode(_) => EventKind::PairingQrCode,
            Event::PairingCode(_) => EventKind::PairingCode,
            Event::PairingCodeRefresh(_) => EventKind::PairingCodeRefresh,
            Event::PairingCodeError(_) => EventKind::PairingCodeError,
            Event::PairingQrCodesExhausted(_) => EventKind::PairingQrCodesExhausted,
            Event::CompanionCodeRequest(_) => EventKind::CompanionCodeRequest,
            Event::FullHistorySyncOnDemandResponse(_) => EventKind::FullHistorySyncOnDemandResponse,
            Event::QrScannedWithoutMultidevice(_) => EventKind::QrScannedWithoutMultidevice,
            Event::ClientOutdated(_) => EventKind::ClientOutdated,
            Event::Messages(_) => EventKind::Messages,
            Event::Receipt(_) => EventKind::Receipt,
            Event::UndecryptableMessage(_) => EventKind::UndecryptableMessage,
            Event::Notification(_) => EventKind::Notification,
            Event::ChatPresence(_) => EventKind::ChatPresence,
            Event::Presence(_) => EventKind::Presence,
            Event::PictureUpdate(_) => EventKind::PictureUpdate,
            Event::UserAboutUpdate(_) => EventKind::UserAboutUpdate,
            Event::ContactUpdated(_) => EventKind::ContactUpdated,
            Event::ContactNumberChanged(_) => EventKind::ContactNumberChanged,
            Event::ContactSyncRequested(_) => EventKind::ContactSyncRequested,
            Event::GroupUpdate(_) => EventKind::GroupUpdate,
            Event::ContactUpdate(_) => EventKind::ContactUpdate,
            Event::IncomingCall(_) => EventKind::IncomingCall,
            Event::MissedCall(_) => EventKind::MissedCall,
            Event::CallEndedElsewhere(_) => EventKind::CallEndedElsewhere,
            Event::RetiredPushNameUpdate(_) => EventKind::RetiredPushNameUpdate,
            Event::SelfPushNameUpdated(_) => EventKind::SelfPushNameUpdated,
            Event::AppStateSyncFailed(_) => EventKind::AppStateSyncFailed,
            Event::PinUpdate(_) => EventKind::PinUpdate,
            Event::MuteUpdate(_) => EventKind::MuteUpdate,
            Event::ArchiveUpdate(_) => EventKind::ArchiveUpdate,
            Event::StarUpdate(_) => EventKind::StarUpdate,
            Event::MarkChatAsReadUpdate(_) => EventKind::MarkChatAsReadUpdate,
            Event::DeleteChatUpdate(_) => EventKind::DeleteChatUpdate,
            Event::ClearChatUpdate(_) => EventKind::ClearChatUpdate,
            Event::UserStatusMuteUpdate(_) => EventKind::UserStatusMuteUpdate,
            Event::DeleteMessageForMeUpdate(_) => EventKind::DeleteMessageForMeUpdate,
            Event::LabelEditUpdate(_) => EventKind::LabelEditUpdate,
            Event::LabelAssociationUpdate(_) => EventKind::LabelAssociationUpdate,
            Event::MessageLabelAssociationUpdate(_) => EventKind::MessageLabelAssociationUpdate,
            Event::QuickReplyUpdate(_) => EventKind::QuickReplyUpdate,
            Event::DisableLinkPreviewsUpdate(_) => EventKind::DisableLinkPreviewsUpdate,
            Event::ContactRemoved(_) => EventKind::ContactRemoved,
            Event::EncDecryptFailed(_) => EventKind::EncDecryptFailed,
            Event::CallLogSync(_) => EventKind::CallLogSync,
            Event::CallLogHistory(_) => EventKind::CallLogHistory,
            Event::UnarchiveChatsSettingUpdate(_) => EventKind::UnarchiveChatsSettingUpdate,
            Event::LabelSublistUpdate(_) => EventKind::LabelSublistUpdate,
            Event::ClientExpirationChanged(_) => EventKind::ClientExpirationChanged,
            Event::OfflineSyncInterrupted(_) => EventKind::OfflineSyncInterrupted,
            Event::LockChatUpdate(_) => EventKind::LockChatUpdate,
            Event::FavoriteStickerUpdate(_) => EventKind::FavoriteStickerUpdate,
            Event::RemoveRecentStickerUpdate(_) => EventKind::RemoveRecentStickerUpdate,
            Event::FavoritesUpdate(_) => EventKind::FavoritesUpdate,
            Event::StatusPrivacyUpdate(_) => EventKind::StatusPrivacyUpdate,
            Event::ReachoutTimelockUpdate(_) => EventKind::ReachoutTimelockUpdate,
            Event::HistorySync(_) => EventKind::HistorySync,
            Event::OfflineSyncPreview(_) => EventKind::OfflineSyncPreview,
            Event::OfflineSyncCompleted(_) => EventKind::OfflineSyncCompleted,
            Event::DirtyState(_) => EventKind::DirtyState,
            Event::DeviceListUpdate(_) => EventKind::DeviceListUpdate,
            Event::IdentityChange(_) => EventKind::IdentityChange,
            Event::BusinessStatusUpdate(_) => EventKind::BusinessStatusUpdate,
            Event::StreamReplaced(_) => EventKind::StreamReplaced,
            Event::TemporaryBan(_) => EventKind::TemporaryBan,
            Event::ConnectFailure(_) => EventKind::ConnectFailure,
            Event::StreamError(_) => EventKind::StreamError,
            Event::DisappearingModeChanged(_) => EventKind::DisappearingModeChanged,
            Event::NewsletterLiveUpdate(_) => EventKind::NewsletterLiveUpdate,
            Event::RawNode(_) => EventKind::RawNode,
            Event::DecryptedPayload(_) => EventKind::DecryptedPayload,
            Event::SentFrame(_) => EventKind::SentFrame,
            Event::MexNotification(_) => EventKind::MexNotification,
            Event::PairPasskeyRequest(_) => EventKind::PairPasskeyRequest,
            Event::PairPasskeyConfirmation(_) => EventKind::PairPasskeyConfirmation,
            Event::PairPasskeyError(_) => EventKind::PairPasskeyError,
            Event::ServerAck(_) => EventKind::ServerAck,
            Event::ScheduledMessageRevealed(_) => EventKind::ScheduledMessageRevealed,
            Event::ScheduledMessagePosted(_) => EventKind::ScheduledMessagePosted,
            Event::ChatThemeUpdate(_) => EventKind::ChatThemeUpdate,
            Event::NoteEditUpdate(_) => EventKind::NoteEditUpdate,
            Event::DeviceAgentUpdate(_) => EventKind::DeviceAgentUpdate,
            Event::ChatAssignmentUpdate(_) => EventKind::ChatAssignmentUpdate,
            Event::UsernameSet(_) => EventKind::UsernameSet,
            Event::UsernameDelete(_) => EventKind::UsernameDelete,
            Event::OwnUsernameUpdate(_) => EventKind::OwnUsernameUpdate,
        }
    }

    /// This event as its [`MessageBatch`], or `None` for any other event kind.
    /// Use this when you need the batch's [`origin`](MessageBatch::origin) or
    /// want to treat the messages as a whole; to just iterate the messages,
    /// prefer [`messages`](Self::messages).
    pub fn as_messages(&self) -> Option<&MessageBatch> {
        match self {
            Event::Messages(batch) => Some(batch),
            _ => None,
        }
    }

    /// The inbound messages carried by this event, in arrival order; an empty
    /// iterator for every other event kind (so it drops cleanly into a
    /// `for msg in event.messages()` scan over a mixed event stream).
    pub fn messages(&self) -> impl Iterator<Item = &InboundMessage> {
        self.as_messages().into_iter().flatten()
    }
}

// Variant name only, on purpose: Messages/HistorySync transitively contain
// `wa::Message`, so a derived impl would keep the entire generated proto Debug
// graph (hundreds of KiB) in the binary. Serialize the event for full contents.
impl fmt::Debug for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.kind(), f)
    }
}

/// One decrypted inbound message. The same items (and order) back both
/// consumer surfaces: the durability hook's batch and [`Event::Messages`].
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct InboundMessage {
    pub message: Arc<wa::Message>,
    pub info: Arc<MessageInfo>,
    /// Ephemeral duration in seconds, from the decrypted message's
    /// `contextInfo.expiration`. Lives here rather than on `info` because it
    /// is only known after decryption, and `info` is shared with every
    /// `<enc>` of the stanza by then: writing it there cost a deep copy of
    /// the whole `MessageInfo` on every disappearing-chat message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ephemeral_expiration: Option<u32>,
    /// Parent post key when `message` is a decrypted CAG channel comment
    /// (`enc_comment_message`). The inner `Message` proto has no slot for the
    /// threading link, so it surfaces here. Boxed: rare.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment_target: Option<Box<wa::MessageKey>>,
    /// Set when `message` is a message edit: whether it was authenticated
    /// by the parent's message secret or arrived as a legacy protocol edit
    /// authorized from the envelope. `None` for non-edits, and for an edit
    /// replayed from a journal row written before this marker existed:
    /// that origin is unknown, not legacy-authorized, so the consumer
    /// must not apply it on this marker's say-so.
    ///
    /// Legacy edits/revokes are dropped before dispatch when the envelope
    /// proves them unauthorized (wrong author, admin action outside
    /// group/newsletter, forwarded, outside the window when the parent
    /// time is retained). What only a message store can prove remains the
    /// consumer's obligation before applying one: that the parent exists
    /// with that author, type and forwarded flag, its exact event time for
    /// the window when it was not retained here, and the sender's current
    /// admin standing for an admin edit/revoke.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit_origin: Option<MessageEditOrigin>,
}

impl InboundMessage {
    /// A retained ciphertext can be opened with the corresponding reveal notification.
    pub fn scheduled_message(&self) -> Option<crate::scheduled::ScheduledMessage<'_>> {
        crate::scheduled::ScheduledMessage::from_message(&self.message)
    }

    /// The inline schedule, when its reveal key ID matches the decrypted envelope.
    pub fn scheduled_metadata(&self) -> Option<&crate::scheduled::ScheduledMessageMetadata> {
        let metadata = self.info.meta_info.as_ref()?.scheduled.as_deref()?;
        (metadata.reveal_key_id == self.scheduled_message()?.reveal_key_id()).then_some(metadata)
    }

    /// Borrow addressing and origin metadata, without cloning either protobuf.
    pub fn message_ref(
        &self,
    ) -> Result<super::message_ref::MessageRef<'_>, super::message_ref::MessageRefError> {
        self.try_into()
    }

    /// Newsletter envelopes retain independent optional client/server ids.
    /// Generic live envelopes do not establish author ownership, so `from_me`
    /// remains unknown rather than promoting the parser's default `false`.
    pub fn newsletter_ref(
        &self,
    ) -> Result<super::message_ref::NewsletterMessageRef<'_>, super::message_ref::MessageRefError>
    {
        use super::message_ref::{MessageId, NewsletterMessageRef, ServerMessageId};
        NewsletterMessageRef::new(
            &self.info.source.chat,
            (!self.info.id.is_empty())
                .then(|| MessageId::new(self.info.id.as_str()))
                .transpose()?,
            self.info.newsletter_server_id.map(ServerMessageId::new),
        )
    }
}

/// How a [`MessageBatch`] was delivered. This describes the delivery shape,
/// not a message's provenance: whether a stanza came from the offline queue
/// is `info.is_offline` on each [`InboundMessage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum BatchOrigin {
    /// Delivered immediately as a batch of one: live traffic, and redelivery
    /// replays that commit outside an accumulated batch.
    Live,
    /// An accumulated batch from the offline drain, one per durable commit
    /// (WA Web's MessageProcessorCache snapshot granularity).
    OfflineDrain,
}

/// Payload of [`Event::Messages`]: the decrypted messages of one durable
/// commit, in arrival order. Behaves as a collection of its messages —
/// `for msg in &batch`, `batch.iter()`, `batch.len()` — with `origin`
/// carrying the delivery shape alongside.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct MessageBatch {
    pub messages: Arc<[InboundMessage]>,
    pub origin: BatchOrigin,
    /// Whether an inbound durability hook already committed these messages
    /// before this event was dispatched.
    ///
    /// Orthogonal to [`origin`](Self::origin), which describes delivery shape:
    /// a hook commits live batches and drain batches alike. What this answers
    /// is whether the consumer's own durable copy already exists, so a
    /// materializer that the hook feeds can skip the batch instead of
    /// rewriting every row (and re-firing every invalidation) a second time.
    ///
    /// `false` for the producers that dispatch `Event::Messages` while
    /// deliberately bypassing the commit pipeline — newsletters and
    /// PDO-recovered messages — because for those the materialization on this
    /// event is the only one there is.
    #[builder(default)]
    pub hook_committed: bool,
}

impl MessageBatch {
    pub fn iter(&self) -> std::slice::Iter<'_, InboundMessage> {
        self.messages.iter()
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    pub fn first(&self) -> Option<&InboundMessage> {
        self.messages.first()
    }
}

impl<'a> IntoIterator for &'a MessageBatch {
    type Item = &'a InboundMessage;
    type IntoIter = std::slice::Iter<'a, InboundMessage>;

    fn into_iter(self) -> Self::IntoIter {
        self.messages.iter()
    }
}

/// A newsletter live update notification: the current counters (reactions,
/// forwards, poll tallies) of one or more messages.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct NewsletterLiveUpdate {
    /// The newsletter channel this update belongs to.
    pub newsletter_jid: Jid,
    pub messages: Vec<NewsletterLiveUpdateMessage>,
}

/// A single message entry in a newsletter live update.
///
/// Carries the children a captured `<live_updates>` notification showed on a
/// `<message>`: `<forwards_count>` and `<reactions>` on every one, `<votes>`
/// on polls only, and never `<meta>` or `<plaintext>`. The other history
/// counters (views, responses) were not seen live and are not modelled here.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct NewsletterLiveUpdateMessage {
    pub server_id: u64,
    pub reactions: Vec<NewsletterLiveUpdateReaction>,
    /// Per-option poll tallies. Empty on a message that is not a poll.
    #[builder(default)]
    pub votes: Vec<NewsletterLiveUpdatePollVote>,
    /// How many times the message was forwarded. `None` when the node is
    /// absent, which is not the same as a count of zero.
    pub forwards_count: Option<u64>,
}

impl NewsletterLiveUpdateMessage {
    /// Counter updates identify content by server id only, not client id.
    pub fn message_ref<'a>(
        &self,
        chat: &'a Jid,
    ) -> Result<super::message_ref::NewsletterMessageRef<'a>, super::message_ref::MessageRefError>
    {
        super::message_ref::NewsletterMessageRef::new(chat, None, Some(self.server_id.into()))
    }
}

/// A reaction count in a newsletter live update.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct NewsletterLiveUpdateReaction {
    pub code: String,
    pub count: u64,
}

/// A poll option's tally in a newsletter live update, keyed the same way as
/// the history tallies: by the SHA-256 of the option name
/// ([`crate::poll::compute_option_hash`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct NewsletterLiveUpdatePollVote {
    pub option_hash: crate::types::byte_roles::PollOptionHash,
    pub count: u64,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct PairSuccess {
    pub id: Jid,
    pub lid: Jid,
    pub business_name: String,
    pub platform: String,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct PairError {
    pub id: Jid,
    pub lid: Jid,
    pub business_name: String,
    pub platform: String,
    pub error: String,
}

/// A QR code the consumer renders during multi-device pairing.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct PairingQrCode {
    /// The QR payload to render.
    pub code: String,
    /// How long this code stays valid before the next one rotates in.
    pub timeout: std::time::Duration,
}

/// Generated pair code for phone number linking.
/// User should enter this code on their phone in WhatsApp > Linked Devices.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct PairingCode {
    /// The 8-character pairing code to display.
    pub code: String,
    /// Approximate validity duration (~180 seconds).
    pub timeout: std::time::Duration,
}

/// An identifier for a primary-side request in this process. It is not a
/// pairing reference or authorization token and cannot survive a reconnect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct CompanionCodeRequestId(crate::pair_code::PairCodeClaim);

impl CompanionCodeRequestId {
    pub fn fresh() -> Self {
        Self(crate::pair_code::PairCodeClaim::next())
    }
}

/// A companion asked this primary to approve a code. The host obtains the code
/// from the user and submits this ID to its primary link API. No reference,
/// Noise key, wrapped key or code is exposed in the event.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct CompanionCodeRequest {
    pub request_id: CompanionCodeRequestId,
    pub platform: Option<crate::companion_reg::CompanionQrPlatform>,
    pub display: Option<String>,
    /// Remaining local admission window, not a service expiry guarantee.
    pub timeout: std::time::Duration,
}

/// The in-progress phone-number pairing code should be replaced.
///
/// Emitted for the two cases WA Web regenerates on
/// (`Alt/DeviceLinkingApi.js` + `Link/DevicePhoneNumberCodeScreen.react.js`):
/// the server asking for it (`refreshAltLinkingCode` / `forceManualRefresh`,
/// ref-gated against the outstanding flow), and a `companion_finish` that went
/// unanswered for a minute — a primary that could not open the key bundle just
/// goes quiet, so silence is the only signal there is.
///
/// The outstanding flow is cleared before this fires, so the consumer can call
/// `pair_with_code` straight away. The previous code is no longer valid.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct PairingCodeRefresh {
    /// `true` when the server set `force_manual_refresh` — the code must be
    /// re-requested explicitly rather than auto-rotated.
    pub force_manual: bool,
}

/// A phone-number pair-code flow failed, so no linking will come of it.
///
/// The counterpart to [`PairingCode`] on the failure path, and the only surface
/// that reports it when pairing is driven by `BotBuilder::with_pair_code` —
/// that request runs in a detached task, so nothing returns its error to the
/// caller. `Client::pair_with_code` dispatches this in addition to returning
/// `Err`, matching how the success path both returns the code and emits
/// [`PairingCode`].
///
/// Both of the flow's server round trips report here, and the consumer's move
/// is the same either way — this code is finished, request another or fall back
/// to the QR. The later one arrives after a code was already displayed and
/// entered: the phone answered, but the server refused the key bundle that
/// answer produced. Silence at that stage is not this event, because nothing
/// was refused; it surfaces as [`PairingCodeRefresh`] once the timer runs out.
///
/// Fires for every failure, including local validation (a phone number that is
/// too short never reaches the server): a consumer waiting on a code needs to
/// learn that it is not coming, whatever the reason. [`rejection`](Self::rejection)
/// is what distinguishes the two — `None` means the request never got an answer
/// from the server.
///
/// A claim the failed request itself took is released before this fires, so
/// nothing is left holding the flow and `pair_with_code` can be called again.
///
/// Two failures do **not** arrive here, because for them a code may still be on
/// its way and this event would say the opposite — a consumer acting on it
/// would tear down a code that is about to arrive:
///
/// - `CodeAlreadyOutstanding` — refused precisely because an earlier code is
///   still live, and the consumer already has it from the [`PairingCode`] that
///   minted it. Retrying is futile until `cancel_pair_code` runs or the window
///   closes.
/// - `Cancelled` — the caller withdrew this request, and a replacement may
///   already own the slot. A superseded request can return this *after* its
///   replacement started, so the event would be uncorrelated with the flow that
///   is actually running.
///
/// Both follow from something the caller did, so neither is news, and a direct
/// caller still gets the `Err`.
///
/// Whether to retry at all is the point of the fields: back off on
/// [`PairCodeRejection::is_throttled`](crate::pair_code::PairCodeRejection::is_throttled),
/// stop on
/// [`PairCodeRejection::FeatureNotAvailable`](crate::pair_code::PairCodeRejection::FeatureNotAvailable).
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct PairingCodeError {
    /// The server's refusal, when it answered with one. `None` when the failure
    /// was local (validation, no connection) or the request went unanswered
    /// (timeout) — nothing was refused, so there is no status to report.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rejection: Option<crate::pair_code::PairCodeRejection>,
    /// How long the server asked the client to wait, from the `backoff`
    /// attribute. Usually absent — WA Web does not read it on this path — but
    /// when present it is the server naming its own retry delay, which beats
    /// any interval the consumer would pick.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backoff: Option<std::time::Duration>,
    /// The failure rendered for logs. Do not branch on it; use
    /// [`rejection`](Self::rejection).
    pub error: String,
}

/// The server's `<pair-device>` refs are used up: there is no QR left to
/// render until the connection is re-established.
///
/// WA Web's rotation timer (`Handle/PairDevice.js`) reports `UNPAIRED_IDLE`
/// here and stops — it does not close the socket, because an alt-linking
/// (phone-number) flow may still be riding the same connection.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct PairingQrCodesExhausted {
    /// `true` when the client closed the connection itself, which it only does
    /// with no pair-code flow outstanding. `false` means the socket was left
    /// up and reconnecting is the consumer's call.
    pub disconnected: bool,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct QrScannedWithoutMultidevice {}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct ClientOutdated {
    /// The whole `<failure>` stanza, so no attribute is lost to a log line.
    pub raw: Option<Node>,
}

/// The session is authenticated and has asked the server to leave passive mode.
///
/// That request is best effort: a failure to go active is logged and the
/// connection is announced anyway, on the same reasoning as below, so treat this
/// as "the client believes stanzas should be flowing" rather than a guarantee
/// that the server agrees.
///
/// After a fresh pairing the client waits for the critical app-state
/// collections before publishing this, so the push name and blocklist are
/// normally in place by now. It waits, but it does not withhold: a critical
/// collection the server refused or could not deliver is reported as
/// [`AppStateSyncFailed`] and the connection is announced regardless, because a
/// session already delivering messages is not one a consumer should be left
/// believing never opened.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct Connected {
    /// Present when version resolution could not reach its source and the
    /// session connected on the version the device already held. Absent on
    /// every normal connect, so `Some` is the whole signal: a consumer that
    /// cares can warn, refuse, or pin a version of its own.
    pub app_version_fallback: Option<AppVersionFallback>,
}

/// Why, and with what, a session connected without a freshly resolved version.
///
/// Only the browser version source falls back this way; see the source
/// constants in the client crate's `version` module for the reason.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct AppVersionFallback {
    /// The version the session actually connected with.
    pub version: (u32, u32, u32),
    /// True when that version is the one compiled into this library, so its
    /// staleness is the release's age. False when the device already carried a
    /// different one, whose provenance this does not claim to know: it may have
    /// been resolved earlier or supplied by the caller.
    pub compiled_default: bool,
    /// What stopped the resolution. Worth distinguishing, because one is
    /// routine and the other is news.
    pub reason: AppVersionFallbackReason,
}

/// Why a version could not be resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub enum AppVersionFallbackReason {
    /// The source could not be reached, or answered with an error status. The
    /// routine case: the browser source is on the common tracker blocklists, so
    /// this is what a content blocker or a DNS sinkhole looks like, and it says
    /// nothing about the source itself.
    SourceUnreachable,
    /// The source answered, but the version was not where it should be. This is
    /// the source having changed shape, which is worth acting on rather than
    /// waiting out: it will not fix itself on the next connect.
    SourceUnparsable,
}

/// Localized text the server wants shown when it forces a logout, from
/// `logout_message_header` / `logout_message_subtext` on `<failure>`.
///
/// `locale` is what makes the text safe to render: WA Web
/// (`WAWebHandleFailure`) shows the header/subtext only when the locale equals
/// the client's current one, and otherwise falls back to its own generic copy.
/// It travels with the text so a consumer can apply the same rule.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct LogoutMessage {
    pub header: Option<String>,
    pub subtext: Option<String>,
    /// e.g. `"pt_BR"`. Compare against the consumer's locale before rendering.
    pub locale: Option<String>,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct LoggedOut {
    pub on_connect: bool,
    pub reason: ConnectFailureReason,
    /// Server-supplied logout copy, when it sent any. Present in practice on
    /// [`ConnectFailureReason::AccountLocked`].
    pub logout_message: Option<LogoutMessage>,
    /// The whole stanza that caused the logout, when one did.
    ///
    /// Two shapes reach here, so dispatch on `raw.tag` rather than assuming
    /// one: `<failure>` for a server-side refusal (`on_connect` is then true),
    /// and `<stream:error>` for a `<conflict>`, a 516 device removal or a 401.
    /// `None` when nothing was received at all — a locally initiated logout has
    /// no stanza to report.
    ///
    /// A forced logout is where the server puts data it will never repeat: an
    /// account lock carries a one-time `appeal_token` plus `violation_reason`
    /// and `vt`, which WA Web ignores (its own appeal flow is native) but which
    /// an embedder cannot recover once the stanza is gone. Parsing policy stays
    /// with the consumer — `violation_reason` is not a closed set — but the
    /// bytes have to survive the dispatch.
    pub raw: Option<Node>,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct StreamReplaced {}

#[derive(Debug, Clone, PartialEq, Eq, crate::WireEnum)]
#[wire(kind = "int")]
pub enum TempBanReason {
    #[wire = 101]
    SentToTooManyPeople,
    #[wire = 102]
    BlockedByUsers,
    #[wire = 103]
    CreatedTooManyGroups,
    #[wire = 104]
    SentTooManySameMessage,
    #[wire = 106]
    BroadcastList,
    #[wire_fallback]
    Unknown(i32),
}

impl fmt::Display for TempBanReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::SentToTooManyPeople => {
                "you sent too many messages to people who don't have you in their address books"
            }
            Self::BlockedByUsers => "too many people blocked you",
            Self::CreatedTooManyGroups => {
                "you created too many groups with people who don't have you in their address books"
            }
            Self::SentTooManySameMessage => "you sent the same message to too many people",
            Self::BroadcastList => "you sent too many messages to a broadcast list",
            Self::Unknown(_) => "you may have violated the terms of service (unknown error)",
        };
        write!(f, "{}: {}", self.code(), msg)
    }
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct TemporaryBan {
    pub code: TempBanReason,
    /// How long the ban lasts — the wire's `expire` is a duration in seconds,
    /// not a deadline (WA Web renders it as "You'll be able to use WhatsApp
    /// again in {duration}").
    ///
    /// Dispatched only when the server sent an `expire` that fits a `Duration`;
    /// a ban stanza missing `code`/`expire`, or carrying one that does not,
    /// surfaces as [`Event::ConnectFailure`] instead, the way WA Web rejects it
    /// rather than inventing a zero.
    #[serde(serialize_with = "crate::time::serialize_duration")]
    pub expire: std::time::Duration,
    /// The server's `message` attribute, when present.
    pub message: Option<String>,
    /// Support/appeal link the official UI opens for the ban.
    pub url: Option<String>,
    /// The whole `<failure>` stanza.
    pub raw: Option<Node>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, crate::WireEnum)]
#[wire(kind = "int")]
pub enum ConnectFailureReason {
    #[wire = 400]
    Generic,
    #[wire = 401]
    LoggedOut,
    #[wire = 402]
    TempBanned,
    /// WA Web 403 = REASON_LOCKED: account/device locked server-side; the client
    /// logs out as LogoutReason.AccountLocked. (A manual unlink instead arrives
    /// as `<conflict type="device_removed">`.)
    #[wire = 403]
    AccountLocked,
    #[wire = 406]
    UnknownLogout,
    #[wire = 405]
    ClientOutdated,
    #[wire = 409]
    BadUserAgent,
    #[wire = 413]
    CatExpired,
    #[wire = 414]
    CatInvalid,
    #[wire = 415]
    NotFound,
    #[wire = 418]
    ClientUnknown,
    #[wire = 500]
    InternalServerError,
    #[wire = 501]
    Experimental,
    #[wire = 503]
    ServiceUnavailable,
    #[wire_fallback]
    Unknown(i32),
}

impl ConnectFailureReason {
    pub fn is_logged_out(&self) -> bool {
        matches!(
            self,
            Self::LoggedOut | Self::AccountLocked | Self::UnknownLogout
        )
    }

    pub fn should_reconnect(&self) -> bool {
        matches!(self, Self::ServiceUnavailable | Self::InternalServerError)
    }
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct ConnectFailure {
    pub reason: ConnectFailureReason,
    /// The server's `message` attribute on the `<failure>` stanza, when present.
    pub message: Option<String>,
    pub raw: Option<Node>,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct StreamError {
    pub code: String,
    pub raw: Option<Node>,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct Disconnected {
    /// Why the transport ended — lets consumers tell a routine server stream
    /// recycle (`reason.is_clean_shutdown()`) from a genuine transport failure
    /// without parsing logs.
    pub reason: crate::net::DisconnectReason,
}

/// `total` is authoritative; the per-kind counts need not sum to it.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct OfflineSyncPreview {
    pub total: i32,
    pub app_data_changes: i32,
    pub messages: i32,
    pub notifications: i32,
    pub receipts: i32,
    pub calls: i32,
    pub statuses: i32,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct OfflineSyncCompleted {
    pub count: i32,
}

/// An offline backlog drain ended without its `<ib><offline>` end marker,
/// because the connection went away first.
///
/// This is the counterpart of [`OfflineSyncCompleted`], not a variant of it:
/// the drain did not finish, the client is not caught up, and the remainder of
/// the backlog is still queued server-side. Nothing was lost — an offline
/// message is only acked through the aggregate receipt flush that a *completed*
/// drain performs, so everything undelivered (and the last open batch) is
/// redelivered on the next connection, where a fresh
/// [`OfflineSyncPreview`] announces it.
///
/// A consumer that gates "caught up" UI or startup work on
/// [`OfflineSyncCompleted`] should treat this as "not caught up, wait for the
/// next preview" rather than as completion.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct OfflineSyncInterrupted {
    /// What the preview announced for this drain.
    pub total: i32,
    /// Offline stanzas processed before the connection ended. Never larger
    /// than `total` in practice, but the server owns both numbers, so treat
    /// the pair as a progress report rather than an invariant.
    pub delivered: i32,
}

/// A valid `<ib><dirty>` marker received from the server.
///
/// The client still performs its built-in clean/resync work; this event lets
/// consumers refresh domain-specific derived state without observing every raw
/// stanza.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct DirtyState {
    pub dirty_type: crate::iq::dirty::DirtyType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<u64>,
}

/// The server pushed a retirement deadline for the running client build, via
/// `<ib><client_expiration>`.
///
/// Dispatched only when the deadline actually changed, so a repeated stanza is
/// silent. `expires_at` is the deadline as recorded, which is never sooner than
/// three days out even when the server's own answer is; `withdrawn` marks the
/// stanza that carries no deadline at all, retracting whatever was held.
///
/// Consumers own the response. This client keeps connecting until the server
/// refuses it -- the deadline is notice, not an instruction to stop -- so a
/// consumer that cares about uptime should treat this as the cue to move to a
/// newer build before the date arrives.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct ClientExpirationChanged {
    /// Unix seconds after which the server expects to stop accepting this
    /// build. `None` when the deadline was withdrawn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// The build the deadline was issued against.
    pub version: (u32, u32, u32),
    /// `true` when the server retracted a deadline it had previously set.
    pub withdrawn: bool,
}

pub use crate::types::wire_enums::DecryptFailMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, crate::WireEnum)]
pub enum UnavailableType {
    #[wire_default]
    #[wire = "unknown"]
    Unknown,
    #[wire = "view_once"]
    ViewOnce,
    #[wire = "hosted"]
    Hosted,
    #[wire = "bot"]
    Bot,
}

impl UnavailableType {
    /// Classify an `<unavailable>` fanout the way WA Web picks its
    /// placeholderType, honouring the same precedence (bot > hosted >
    /// view_once). Anything else is a plain fanout (`Unknown`).
    pub fn from_fanout_flags(is_bot: bool, is_hosted: bool, is_view_once: bool) -> Self {
        if is_bot {
            Self::Bot
        } else if is_hosted {
            Self::Hosted
        } else if is_view_once {
            Self::ViewOnce
        } else {
            Self::Unknown
        }
    }

    /// Bot, hosted and view-once fanouts are subtypes
    /// `WAWebNonMessageDataRequestPlaceholderMessageResendUtils` excludes from
    /// placeholder-resend: the phone won't share that content with a companion,
    /// so a resend to our own device only returns empty. A plain fanout
    /// (`Unknown`) stays recoverable through this classifier. The ACP
    /// `sender_drop` fanout has no arm here and also reports as `Unknown`, so
    /// callers must not treat `Unknown` alone as proof of recoverability.
    pub fn is_unrecoverable_fanout(&self) -> bool {
        matches!(self, Self::ViewOnce | Self::Hosted | Self::Bot)
    }
}

/// Payload of [`Event::DecryptedPayload`]: what Signal produced for one
/// `<enc>`, before this build tried to make sense of it.
///
/// The client decodes a plaintext into [`wa::Message`] and dispatches that. A
/// payload it cannot decode — a field this build predates, a message type it
/// does not model — is logged and dropped, and with it goes something that cost
/// a real decryption and advanced the ratchet. Nothing can ask for it back:
/// the ratchet has moved on, so the same ciphertext will never decrypt again.
///
/// This event is that payload, handed over before decoding is attempted. It
/// arrives whether or not the decode goes on to succeed.
///
/// Reasons to want it: recording traffic for faithful replay (re-encoding a
/// decoded `Message` does not reproduce the original bytes), decoding with a
/// newer protobuf than this build carries, and looking at a payload that failed
/// to decode instead of only reading that it did.
///
/// Gated by `Client::acquire_decrypted_payload_forwarding()`: nothing is
/// emitted, and nothing is cloned, while no consumer holds a lease.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct DecryptedPayload {
    /// Which message this came from.
    pub info: Arc<MessageInfo>,
    /// Which `<enc>` of the stanza produced these bytes, counting from zero in
    /// the order the client enumerates them.
    ///
    /// That order is the stanza's direct `<enc>` children first, then the ones
    /// under `<participants><to>` addressed to this device — the fan-out shape,
    /// where a single stanza carries a copy per device and only ours is ours to
    /// decrypt. It is *not* a child index: a consumer resolving this back to a
    /// node has to walk the same two groups in the same order.
    pub enc_index: usize,
    /// The `type` attribute the `<enc>` carried: `msg`, `pkmsg`, `skmsg`, …
    pub enc_type: &'static str,
    /// The `state` attribute the `<enc>` carried, verbatim, or `None` when it
    /// carried none.
    ///
    /// The server's own annotation of the session this copy was encrypted
    /// under. This build does not model the values and does not act on them;
    /// they are handed over as text so a consumer can.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// The `session_type` attribute the `<enc>` carried, verbatim, or `None`
    /// when it carried none. Unmodelled and unacted-on, like
    /// [`state`](Self::state).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_type: Option<String>,
    /// The plaintext, unpadded, exactly as decoding will receive it.
    ///
    /// A `Bytes`, so forwarding it costs a refcount bump rather than a copy.
    ///
    /// **Not serialized.** `Serialize` on an event is for diagnostics, and no
    /// text format carries raw bytes without an encoding choice this type has
    /// no business making. A consumer recording payloads has the `Bytes` in
    /// hand and can frame them however its sink expects.
    #[serde(skip)]
    pub payload: Bytes,
}

/// Why one `<enc>` produced no plaintext.
///
/// Every variant names a branch the receive path actually takes; there is no
/// catch-all "other" standing in for code nobody wrote. New branches append new
/// variants, so this is `#[non_exhaustive]` and a match on it needs a `_` arm.
///
/// This is the client's own classification of where *it* stopped, not something
/// the server sends and not a statement about the sender's copy. Two builds can
/// classify the same ciphertext differently as branches are refined; the pairing
/// of a reason with a specific `<enc>` is the stable part, the exact variant is
/// not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub enum EncDecryptFailureReason {
    /// The node is unusable as a node: no `type` attribute, or no content to
    /// decrypt. Nothing about it named a decryption to attempt.
    MalformedNode,
    /// The `type` is one this build does not implement. Recognized as an
    /// `<enc>`, but no path here could ever decrypt it.
    UnsupportedEncType,
    /// A type this build handles, whose body is not a well-formed envelope for
    /// it — so it never reached a cipher. Distinct from
    /// [`InvalidMessage`](Self::InvalidMessage), which is the cryptographic
    /// layer rejecting an envelope it did parse.
    MalformedCiphertext,
    /// No Signal session for the sender's address. Usually recoverable: the
    /// client asks the sender to re-establish one.
    NoSession,
    /// No sender-key state for this `(group, sender)` chain — typically an
    /// `skmsg` whose distribution message was never received or was lost.
    NoSenderKey,
    /// The sender encrypted to a one-time or signed pre-key of ours that this
    /// device no longer holds.
    UnknownPreKey,
    /// The sender's identity key is not the one this device trusts for them.
    ///
    /// Usually reported after the client cleared the stored identity and
    /// retried, and the retry still did not produce plaintext — so the identity
    /// change is what is left explaining it. Also reported where libsignal
    /// raises the untrusted identity directly and no retry ran, such as the
    /// decrypt that follows a PN→LID session migration.
    UntrustedIdentity,
    /// Authentication failed: the ciphertext did not verify under the key the
    /// client derived for it. Covers both the Signal MAC and the AES-GCM tag of
    /// a bot (`msmsg`) payload.
    BadMac,
    /// The envelope parsed and the cryptographic layer rejected its contents —
    /// a version that does not match the state it was decrypted against, a
    /// signature that did not verify, or a body the cipher would not accept
    /// under keys that were themselves sound.
    ///
    /// Not the same as state that was never sound: a sender-key or session
    /// record that will not yield usable keys is
    /// [`StorageFailure`](Self::StorageFailure), because nothing about the
    /// message was judged.
    InvalidMessage,
    /// A bot (`msmsg`) payload whose `messageSecret` this device does not hold,
    /// or whose `<meta>` does not say which secret to look up. Expected on a
    /// companion for a group bot invocation the primary device sent.
    NoMessageSecret,
    /// The local cryptographic provider failed a key agreement. Ours, like
    /// [`StorageFailure`](Self::StorageFailure): the peer's ciphertext was never
    /// judged, so a per-peer health signal should exclude this too.
    LocalCryptoFailure,
    /// The cryptographic layer failed for a reason this build does not classify
    /// further. A reason that shows up in volume here deserves a variant.
    SignalError,
    /// Local state was the problem, not the ciphertext: a store that would not
    /// answer, a row that came back and would not yield what it should hold, or
    /// state that could not be made durable.
    ///
    /// Not confined to Signal state, though that is where most of it comes
    /// from — a corrupt pre-key, identity, session or sender-key record, or a
    /// durability failure, in which case the decrypt was abandoned rather than
    /// advancing a ratchet no crash could recover. A bot (`msmsg`) payload
    /// reaches it too: a message-secret lookup that *errored* rather than came
    /// back empty, or a stored `messageSecret` that will not derive a key.
    /// A secret this device genuinely does not hold is
    /// [`NoMessageSecret`](Self::NoMessageSecret) instead — that is the
    /// companion's state, this is ours.
    ///
    /// Says nothing about the peer. A per-peer health signal built on this
    /// event should exclude it.
    ///
    /// Says nothing about recovery either. What the client does next is the
    /// branch's decision, not the reason's: some leave the stanza queued for
    /// redelivery, others nack it. Like every reason here, this one names where
    /// the client stopped — see the "not a loss report" note on
    /// [`EncDecryptFailed`].
    StorageFailure,
    /// The `<enc>` decrypted, and the bytes could not be turned into a message:
    /// padding this build could not strip, or a payload it could not decode.
    ///
    /// The one reason that can accompany a [`DecryptedPayload`] for the same
    /// `<enc>` — when the bytes existed but were unusable, both are emitted.
    PlaintextUnusable,
    /// Never attempted. The client recognized the node and did not try it: an
    /// `skmsg` whose stanza's session `<enc>` failed first (the sender key it
    /// needed came in that one), a session `<enc>` on a stanza addressed from a
    /// group, which has no 1:1 session to use, or a stanza abandoned when the
    /// connection was torn down before its turn to decrypt came.
    ///
    /// Says nothing about the ciphertext, which was never read. The last case
    /// is not even about this stanza — it is about when it arrived.
    NotAttempted,
}

impl EncDecryptFailureReason {
    /// Whether the client entered its decryption path for this `<enc>` at all.
    ///
    /// This is the line between *tried and failed* and *recognized and not
    /// handled*. `false` means the node was set aside before any decryption was
    /// attempted, so nothing here says whether its ciphertext was good. `true`
    /// spans everything from an envelope that would not parse to a MAC that
    /// would not verify — the attempt happened and did not produce plaintext.
    pub fn decryption_was_attempted(self) -> bool {
        !matches!(
            self,
            Self::MalformedNode | Self::UnsupportedEncType | Self::NotAttempted
        )
    }
}

/// Payload of [`Event::EncDecryptFailed`]: one `<enc>` of a stanza that
/// produced no plaintext, and why.
///
/// The failing half of what [`DecryptedPayload`] reports for the succeeding
/// half, at the same granularity and under the same numbering. A stanza can
/// carry one `<enc>` per device; without a per-node signal a consumer watching
/// decryption can say *this `<enc>` produced these bytes* but not *this `<enc>`
/// failed for this reason*, and on a fan-out not even which one failed.
///
/// Reasons to want it: attributing a failure inside a fan-out, driving a retry
/// or resync policy off the reason, and measuring session health per peer
/// rather than per message.
///
/// # What it does not say
///
/// - **It is not a display signal.** Whether to show the user a placeholder is
///   [`Event::UndecryptableMessage`], which is per *message*, deduplicated by
///   `(chat, id)`, and carries the server's `decrypt-fail` hint. This event is
///   per `<enc>`, is not deduplicated, and answers a different question.
/// - **It is not a loss report.** Most reasons are recoverable — the client may
///   already have asked the sender to resend — and this event says nothing
///   about whether a retry went out or whether one succeeded later.
/// - **It repeats.** A redelivered stanza that fails again emits it again, once
///   per `<enc>` per delivery. Correlate on `info.id` if you want at-most-once.
/// - **A duplicate is not a failure.** An `<enc>` the server redelivered that
///   this device already processed emits neither this nor [`DecryptedPayload`]:
///   its plaintext was reported the first time round, and calling that a
///   failure would put two meanings in one event. The silence covers the
///   duplicate `<enc>` itself and nothing more: a stanza whose session `<enc>`
///   were duplicates and nothing else has its `skmsg` decrypted normally, and
///   one where a duplicate arrives beside an `<enc>` that genuinely failed
///   skips that `skmsg` on every delivery — so the skip is reported as
///   [`NotAttempted`](EncDecryptFailureReason::NotAttempted), because no
///   delivery ever produced its plaintext.
/// - **Order is `enc_index`, not arrival.** The client decrypts a stanza's
///   `<enc>` nodes in per-kind passes (session, then group, then bot), so
///   neither these events nor [`DecryptedPayload`]s arrive in stanza order, and
///   a failure for a later `<enc>` can precede a success for an earlier one.
///   Within one stanza both kinds come from the same receive task, so they are
///   totally ordered relative to each other — just not by position.
///
/// Gated by `Client::acquire_enc_decrypt_failed_forwarding()`: nothing is
/// emitted, and nothing is built, while no consumer holds a lease.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct EncDecryptFailed {
    /// Which message this `<enc>` belongs to.
    pub info: Arc<MessageInfo>,
    /// Which `<enc>` of the stanza this was, counting from zero in the order
    /// the client enumerates them — the same numbering as
    /// [`DecryptedPayload::enc_index`], produced by the same enumeration, so
    /// the two events index one stanza and not two.
    ///
    /// That order is the stanza's direct `<enc>` children first, then the ones
    /// under `<participants><to>` addressed to this device. It is *not* a child
    /// index.
    pub enc_index: usize,
    /// The `type` attribute the `<enc>` carried: `msg`, `pkmsg`, `skmsg`, …
    ///
    /// `None` only when the node carried no `type` at all, which is also the
    /// one thing [`MalformedNode`](EncDecryptFailureReason::MalformedNode) can
    /// mean here that a present type does not. Borrowed for the types this
    /// build knows, owned for a `type` it does not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enc_type: Option<Cow<'static, str>>,
    /// Where the client stopped.
    pub reason: EncDecryptFailureReason,
}

/// Payload of [`Event::SentFrame`]: one marshaled stanza, exactly as it was
/// handed to the noise frame encryption.
///
/// The send side had no observer at all. [`Event::RawNode`] hands over every
/// decoded stanza that arrives, but the only thing watching what leaves was a
/// filtered one-shot waiter for a single expected stanza, and the paths that
/// never build a `Node` at all (acks, delivery receipts, direct-encoded IQs)
/// were invisible even to that. So a test could not assert what went to the wire
/// without wrapping the transport, and a malformed stanza in production could not
/// be read back without a rebuild.
///
/// Reasons to want it: recording a session for replay, asserting the wire form in
/// an integration test, and diagnosing a stanza the server rejected.
///
/// Emitted from the noise sender once the transport accepted the write, which is
/// the single point every send crosses. A frame that failed to encrypt or to
/// write never appears here, and neither do the pre-noise handshake frames. It is
/// dispatched before the send it belongs to resolves, so a caller that awaited a
/// send can already see its frame.
///
/// Gated by `Client::acquire_sent_frame_forwarding()`: nothing is emitted, and
/// nothing is cloned, while no consumer holds a lease.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct SentFrame {
    /// The marshaled stanza, keeping the leading format byte the binary
    /// protocol writes, so decoding it is
    /// `wacore_binary::marshal::unmarshal_packed_ref(&plaintext)`, which checks
    /// that byte rather than assuming it.
    ///
    /// Plaintext, as the name says, not a transport frame: the length prefix and
    /// the AEAD tag are added after this, and only
    /// [`Client::stats`](crate::stats::SessionStats) accounts for those. Replay
    /// it as a stanza, not as bytes to put on a socket.
    ///
    /// A `Bytes`, so forwarding it costs a refcount bump rather than a copy.
    ///
    /// **Not serialized**, for the same reason as
    /// [`DecryptedPayload::payload`]: no text format carries raw bytes without
    /// an encoding choice this type has no business making.
    #[serde(skip)]
    pub plaintext: Bytes,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct UndecryptableMessage {
    pub info: Arc<MessageInfo>,
    pub is_unavailable: bool,
    pub unavailable_type: UnavailableType,
    pub decrypt_fail_mode: DecryptFailMode,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct Receipt {
    /// `sender` identifies the receipt actor, not the author of the referenced
    /// message. For Status, `chat` stays `status@broadcast`, `sender` comes from
    /// `participant`, and an explicit `recipient` names the post author.
    /// `is_from_me` on Status describes our receipt, not our post; own reads and
    /// plays use the corresponding self receipt type. An absent/invalid Status
    /// participant retains the broadcast sender fallback without a sender alias.
    /// Missing aliases and post authors are not filled from cached identities.
    pub source: crate::types::message::MessageSource,
    pub message_ids: Vec<MessageId>,
    pub timestamp: Timestamp,
    pub r#type: ReceiptType,
    /// True when the receipt carried the `offline` attribute, i.e. it was drained
    /// from the server's offline queue on reconnect rather than delivered live.
    /// Mirrors WA Web `incomingMsgReceiptParser` (`offline: maybeAttrString`).
    pub offline: bool,
}

/// Payload of [`Event::ServerAck`]: the server acknowledged (or nacked) an
/// outgoing stanza. Server acks cover every outgoing stanza class — message,
/// receipt, notification, call — so consumers should filter on [`class`](Self::class)
/// before correlating ids.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct ServerAck {
    /// Id of the acked stanza (for a sent message, its message id).
    pub id: String,
    /// Stanza class the ack refers to (`"message"`, `"receipt"`,
    /// `"notification"`, `"call"`, …). `None` when the server omits it.
    pub class: Option<String>,
    /// Chat/entity the ack refers to, when present and parseable.
    pub from: Option<Jid>,
    /// Server timestamp from the ack's `t` attribute, when present. For a
    /// message ack this is the authoritative send timestamp (whatsmeow reads
    /// the same attribute into `SendResponse.Timestamp`).
    pub timestamp: Option<Timestamp>,
    /// Nack code (e.g. `"479"`) when the server rejected the stanza; `None`
    /// for a plain ack.
    pub error: Option<String>,
}

impl ServerAck {
    /// The acknowledged operation's id, not its target content id. Check class,
    /// chat and `error` separately; an ACK does not prove recipient delivery.
    pub fn stanza_id(
        &self,
    ) -> Result<super::message_ref::StanzaId, super::message_ref::MessageRefError> {
        super::message_ref::StanzaId::new(&self.id)
    }
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct ChatPresenceUpdate {
    pub source: crate::types::message::MessageSource,
    pub state: ChatActivity,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct PresenceUpdate {
    /// The contact whose presence changed.
    pub from: Jid,
    /// Global availability, directly reusable with `client.presence().set` in the SDK.
    pub status: PresenceStatus,
    pub last_seen: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct PictureUpdate {
    /// The JID whose picture changed (user or group).
    pub jid: Jid,
    /// The user who made the change. Present for group picture changes
    /// (the admin who changed it). `None` for personal picture updates.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<Jid>,
    pub timestamp: Timestamp,
    /// Whether the picture was removed (true) or set/updated (false).
    pub removed: bool,
    /// The server-assigned picture ID (from `<set id="..."/>`). `None` for deletions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picture_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct UserAboutUpdate {
    /// The contact whose about text changed.
    pub jid: Jid,
    pub status: String,
    pub timestamp: Timestamp,
}

/// A contact's profile changed (server notification).
///
/// Emitted from `<notification type="contacts"><update jid="..."/>`.
/// WA Web resets cached presence and refreshes the profile picture on this
/// event — consumers should invalidate any cached presence/profile data.
///
/// Not to be confused with [`ContactUpdate`] which comes from app-state
/// sync mutations (different source, different payload).
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct ContactUpdated {
    /// The contact whose profile was updated.
    pub jid: Jid,
    pub timestamp: Timestamp,
}

/// A contact changed their phone number.
///
/// Emitted from `<notification type="contacts"><modify old="..." new="..."
/// old_lid="..." new_lid="..."/>`.
///
/// The library updates the global LID-PN cache when both `old_lid` and
/// `new_lid` are present, mirroring `WAWebDBCreateLidPnMappings`. No Signal
/// session is wiped (WA Web `WAWebHandleContactNotification` also leaves
/// sessions intact). Group participant updates arrive via separate
/// `w:gp2` notifications, so per-group caches are not touched here.
/// Consumers can subscribe and refresh their own caches if needed.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct ContactNumberChanged {
    /// Old phone number JID.
    pub old_jid: Jid,
    /// New phone number JID.
    pub new_jid: Jid,
    /// Old LID (if provided by server).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_lid: Option<Jid>,
    /// New LID (if provided by server).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_lid: Option<Jid>,
    pub timestamp: Timestamp,
}

/// Server requests a full contact re-sync.
///
/// Emitted from `<notification type="contacts"><sync after="..."/>`.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct ContactSyncRequested {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<Timestamp>,
    pub timestamp: Timestamp,
}

/// Group update notification.
///
/// Emitted for each action in a `<notification type="w:gp2">` stanza.
/// A single notification may produce multiple `GroupUpdate` events (one per action).
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct GroupUpdate {
    /// The group this update applies to
    pub group_jid: Jid,
    /// Identifier of the source notification stanza.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notification_id: Option<String>,
    /// Display name supplied with the source notification.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify: Option<String>,
    /// Raw offline-delivery marker supplied with the source notification.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offline: Option<String>,
    /// Zero-based emitted-action index within the source notification.
    #[builder(default)]
    pub action_index: u32,
    /// The admin/user who triggered the change (`participant` attribute)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub participant: Option<Jid>,
    /// Phone number JID of the participant (for LID-addressed groups)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub participant_pn: Option<Jid>,
    /// Username of the participant, when supplied by the group notification.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub participant_username: Option<String>,
    /// Country code supplied for the participant by the server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub participant_country_code: Option<String>,
    /// When the change occurred
    pub timestamp: Timestamp,
    /// The group's addressing mode. Serializes as the historical
    /// `is_lid_addressing_mode` boolean.
    #[serde(
        rename = "is_lid_addressing_mode",
        serialize_with = "serialize_is_lid_addressing_mode"
    )]
    pub addressing_mode: crate::types::message::AddressingMode,
    /// Whether participant identity information was incomplete in the source stanza.
    #[builder(default)]
    pub has_incomplete_participant_information: bool,
    /// The specific action.
    ///
    /// Boxed, like the `action` of every sync-action payload in this file
    /// (`ContactUpdate`, `PinUpdate`, `MuteUpdate`, …): at 288 bytes it made
    /// `GroupUpdate` the largest variant of `Event`, and `Event` is what sizes
    /// the single `Arc` allocation every dispatch makes, group update or not.
    pub action: Box<crate::stanza::groups::GroupNotificationAction>,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct ContactUpdate {
    /// The chat/contact this sync action applies to.
    pub jid: Jid,
    pub timestamp: Timestamp,
    /// The timestamp the mutation itself carried. `None` when it carried none,
    /// or one outside `Timestamp`'s range: `timestamp` then holds a fallback
    /// (the Unix epoch or the dispatch time), not an instant the server sent.
    pub action_timestamp: Option<Timestamp>,
    pub action: Box<wa::sync_action_value::ContactAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct PinUpdate {
    /// The chat being pinned or unpinned.
    pub jid: Jid,
    pub timestamp: Timestamp,
    /// The timestamp the mutation itself carried. `None` when it carried none,
    /// or one outside `Timestamp`'s range: `timestamp` then holds a fallback
    /// (the Unix epoch or the dispatch time), not an instant the server sent.
    pub action_timestamp: Option<Timestamp>,
    pub action: Box<wa::sync_action_value::PinAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct MuteUpdate {
    /// The chat being muted or unmuted.
    pub jid: Jid,
    pub timestamp: Timestamp,
    /// The timestamp the mutation itself carried. `None` when it carried none,
    /// or one outside `Timestamp`'s range: `timestamp` then holds a fallback
    /// (the Unix epoch or the dispatch time), not an instant the server sent.
    pub action_timestamp: Option<Timestamp>,
    pub action: Box<wa::sync_action_value::MuteAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct LockChatUpdate {
    /// The chat being locked or unlocked (chat lock, the hidden
    /// "locked chats" folder on the primary device).
    pub jid: Jid,
    pub timestamp: Timestamp,
    /// The timestamp the mutation itself carried. `None` when it carried none,
    /// or one outside `Timestamp`'s range: `timestamp` then holds a fallback
    /// (the Unix epoch or the dispatch time), not an instant the server sent.
    pub action_timestamp: Option<Timestamp>,
    pub action: Box<wa::sync_action_value::LockChatAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct ArchiveUpdate {
    /// The chat being archived or unarchived.
    pub jid: Jid,
    pub timestamp: Timestamp,
    /// The timestamp the mutation itself carried. `None` when it carried none,
    /// or one outside `Timestamp`'s range: `timestamp` then holds a fallback
    /// (the Unix epoch or the dispatch time), not an instant the server sent.
    pub action_timestamp: Option<Timestamp>,
    pub action: Box<wa::sync_action_value::ArchiveChatAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct StarUpdate {
    /// The chat containing the starred or unstarred message.
    pub chat_jid: Jid,
    /// The participant who sent the message. `Some` for group messages from
    /// others, `None` for self-authored or 1-on-1 messages (wire value `"0"`).
    pub participant_jid: Option<Jid>,
    pub message_id: String,
    pub from_me: bool,
    pub timestamp: Timestamp,
    /// The timestamp the mutation itself carried. `None` when it carried none,
    /// or one outside `Timestamp`'s range: `timestamp` then holds a fallback
    /// (the Unix epoch or the dispatch time), not an instant the server sent.
    pub action_timestamp: Option<Timestamp>,
    pub action: Box<wa::sync_action_value::StarAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct MarkChatAsReadUpdate {
    /// The chat being marked as read or unread.
    pub jid: Jid,
    pub timestamp: Timestamp,
    /// The timestamp the mutation itself carried. `None` when it carried none,
    /// or one outside `Timestamp`'s range: `timestamp` then holds a fallback
    /// (the Unix epoch or the dispatch time), not an instant the server sent.
    pub action_timestamp: Option<Timestamp>,
    pub action: Box<wa::sync_action_value::MarkChatAsReadAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct DeleteChatUpdate {
    /// The chat being deleted.
    pub jid: Jid,
    /// From the index, not the proto — DeleteChatAction only has messageRange.
    pub delete_media: bool,
    /// When the mutation was made, not which messages it covers: that bound is
    /// `action.message_range`, and WA Web's `WAWebDeleteChatSync` deletes by it
    /// without reading this timestamp.
    pub timestamp: Timestamp,
    /// The timestamp the mutation itself carried. `None` when it carried none,
    /// or one outside `Timestamp`'s range: `timestamp` then holds a fallback
    /// (the Unix epoch or the dispatch time), not an instant the server sent.
    pub action_timestamp: Option<Timestamp>,
    pub action: Box<wa::sync_action_value::DeleteChatAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

/// A chat's messages were cleared (kept) on a linked device.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct ClearChatUpdate {
    /// The chat being cleared.
    pub jid: Jid,
    /// From the index, not the proto — ClearChatAction only has messageRange.
    pub delete_starred: bool,
    /// From the index, not the proto.
    pub delete_media: bool,
    /// When the mutation was made, not which messages it covers: that bound is
    /// `action.message_range`. WA Web's `WAWebClearChatSync` reads the
    /// timestamp only to keep messages starred after it.
    pub timestamp: Timestamp,
    /// The timestamp the mutation itself carried. `None` when it carried none,
    /// or one outside `Timestamp`'s range: `timestamp` then holds a fallback
    /// (the Unix epoch or the dispatch time), not an instant the server sent.
    pub action_timestamp: Option<Timestamp>,
    pub action: Box<wa::sync_action_value::ClearChatAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

/// A contact/group/newsletter's status updates were muted/unmuted on a linked device.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct UserStatusMuteUpdate {
    /// The entity whose status was (un)muted.
    pub jid: Jid,
    /// `true` = status muted, `false` = unmuted.
    pub muted: bool,
    pub timestamp: Timestamp,
    /// The timestamp the mutation itself carried. `None` when it carried none,
    /// or one outside `Timestamp`'s range: `timestamp` then holds a fallback
    /// (the Unix epoch or the dispatch time), not an instant the server sent.
    pub action_timestamp: Option<Timestamp>,
    pub action: Box<wa::sync_action_value::UserStatusMuteAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct DeleteMessageForMeUpdate {
    /// The chat containing the deleted message.
    pub chat_jid: Jid,
    pub participant_jid: Option<Jid>,
    pub message_id: String,
    pub from_me: bool,
    pub timestamp: Timestamp,
    /// The timestamp the mutation itself carried. `None` when it carried none,
    /// or one outside `Timestamp`'s range: `timestamp` then holds a fallback
    /// (the Unix epoch or the dispatch time), not an instant the server sent.
    pub action_timestamp: Option<Timestamp>,
    pub action: Box<wa::sync_action_value::DeleteMessageForMeAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

/// A label was created, renamed/recolored, or deleted on a linked device.
/// `action.deleted == Some(true)` means the label was removed.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct LabelEditUpdate {
    /// The label identifier (the index key, not a JID).
    pub label_id: String,
    /// Legacy action time: the Unix epoch when absent, local dispatch time
    /// when the carried value is outside `Timestamp`'s range.
    pub timestamp: Timestamp,
    /// The mutation's timestamp in milliseconds, converted without a fallback.
    /// `None` when absent or outside `Timestamp`'s range; explicit zero is
    /// `Some` of the Unix epoch. This is not a server receipt time and does
    /// not classify a mutation as replayed or live. See `sync_origin` for
    /// whether the event was dispatched during a full sync.
    pub action_timestamp: Option<Timestamp>,
    pub action: Box<wa::sync_action_value::LabelEditAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

/// A label was associated with or removed from a chat on a linked device.
/// `action.labeled == Some(true)` means the label was added to the chat.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct LabelAssociationUpdate {
    /// The label identifier.
    pub label_id: String,
    /// The chat the label was associated with or removed from.
    pub chat_jid: Jid,
    /// Legacy action time: the Unix epoch when absent, local dispatch time
    /// when the carried value is outside `Timestamp`'s range.
    pub timestamp: Timestamp,
    /// The mutation's timestamp in milliseconds, converted without a fallback.
    /// `None` when absent or outside `Timestamp`'s range; explicit zero is
    /// `Some` of the Unix epoch. This is not a server receipt time and does
    /// not classify a mutation as replayed or live. See `sync_origin` for
    /// whether the event was dispatched during a full sync.
    pub action_timestamp: Option<Timestamp>,
    pub action: Box<wa::sync_action_value::LabelAssociationAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

/// A change to the entry keyed by `(predefined_id, chat_jid)` in a sublist.
/// This does not assign or remove the parent label and does not reorder lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub enum LabelSublistChange {
    /// Replace the entry's sublist ID, including when it already exists.
    /// Unknown numeric IDs are retained; zero is a value, not a removal.
    Upsert { sub_list_id: i32 },
    /// Delete the entry. The wire does not carry its previous sublist ID.
    Remove,
}

/// An inbound `label_sublist` mutation, distinct from [`LabelAssociationUpdate`].
///
/// Apply this as an upsert or removal keyed by `(predefined_id, chat_jid)` to
/// make repeated delivery idempotent. It describes the received mutation, not
/// a comparison against a stored previous value; delivery is not exactly once.
/// The SDK keeps no sublist membership store and does not synthesize removals
/// when a parent label is deleted or a snapshot omits an entry.
///
/// WhatsApp Web's AI handoff/responding filters use thread-control state;
/// this event alone does not describe membership of those computed lists.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct LabelSublistUpdate {
    /// Signed decimal ID from `index[1]`, in `LabelEditAction.predefined_id`'s
    /// numeric namespace. This is neither the label's ID nor its `ListType`.
    /// Unknown IDs are retained without filtering against known definitions.
    pub predefined_id: i32,
    /// JID from `index[2]`, preserving PN/LID identity without guessing a mapping.
    pub chat_jid: Jid,
    pub change: LabelSublistChange,
    /// Carried milliseconds converted without a fallback. `None` means absent
    /// or outside `Timestamp`'s range; explicit zero is `Some` of the Unix epoch.
    /// This is not a server receipt time or a replay/live classifier.
    pub action_timestamp: Option<Timestamp>,
    /// Whether dispatch came from a full sync. `false` can also describe
    /// recovery/replay and does not guarantee a live change.
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

/// The primary phone's answer to a `FULL_HISTORY_SYNC_ON_DEMAND` peer data
/// operation (`PeerDataOperationResult.fullHistorySyncOnDemandRequestResponse`).
/// The primary delivers any shared history separately as [`Event::HistorySync`].
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct FullHistorySyncOnDemandResponse {
    /// `requestMetadata.requestId` as echoed by the primary.
    pub request_id: Option<String>,
    /// Stanza ID of the peer message this answers.
    pub stanza_id: Option<String>,
    /// `None` when absent or a code this client does not know.
    pub response_code: Option<
        wa::message::peer_data_operation_request_response_message::peer_data_operation_result::FullHistorySyncOnDemandResponseCode,
    >,
}

/// A label was associated with or removed from a single message on a linked
/// device (`label_message`). `action.labeled == Some(true)` means the label was
/// added.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct MessageLabelAssociationUpdate {
    /// The label identifier.
    pub label_id: String,
    /// The chat holding the labelled message.
    pub chat_jid: Jid,
    /// The labelled message's id.
    pub message_id: String,
    /// Legacy action time: the Unix epoch when absent, local dispatch time
    /// when the carried value is outside `Timestamp`'s range.
    pub timestamp: Timestamp,
    /// The mutation's timestamp in milliseconds, converted without a fallback.
    /// `None` when absent or outside `Timestamp`'s range; explicit zero is
    /// `Some` of the Unix epoch. This is not a server receipt time and does
    /// not classify a mutation as replayed or live. See `sync_origin` for
    /// whether the event was dispatched during a full sync.
    pub action_timestamp: Option<Timestamp>,
    pub action: Box<wa::sync_action_value::LabelAssociationAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

/// A quick reply was created, edited, or deleted on a linked device.
///
/// Deletion is the same mutation with `action.deleted == Some(true)`, not a
/// syncd `Remove`, so a consumer must check that flag rather than assume the
/// event always describes a live quick reply.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct QuickReplyUpdate {
    /// The quick reply's identifier (the index key, not a JID).
    pub id: String,
    /// The mutation's action time when carried and representable, otherwise
    /// the local dispatch time. Absence never reads as the epoch here; use
    /// `action_timestamp` when the distinction matters.
    pub timestamp: Timestamp,
    /// The mutation's timestamp converted without a fallback. `None` when
    /// absent or outside `Timestamp`'s range; explicit zero is `Some` of the
    /// Unix epoch. This is not a server receipt time and does not classify a
    /// mutation as replayed or live. See `sync_origin` for whether the
    /// event was dispatched during a full sync.
    pub action_timestamp: Option<Timestamp>,
    pub action: Box<wa::sync_action_value::QuickReplyAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

/// A WhatsApp Business contact note was created, edited, or deleted on a
/// linked device (`note_edit`, `NoteEditAction`).
///
/// Deletion is the same mutation with `action.deleted == Some(true)`, not a
/// syncd `Remove`, so a consumer must check that flag rather than assume the
/// event always describes a live note. The chat the note belongs to is
/// `action.chat_jid`; `id` is the index key identifying the note itself.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct NoteEditUpdate {
    /// The note's identifier (the index key, not a JID).
    pub id: String,
    /// The mutation's action time when carried and representable, otherwise
    /// the local dispatch time. Absence never reads as the epoch here; use
    /// `action_timestamp` when the distinction matters.
    pub timestamp: Timestamp,
    /// The mutation's timestamp converted without a fallback. `None` when
    /// absent or outside `Timestamp`'s range; explicit zero is `Some` of the
    /// Unix epoch. This is not a server receipt time and does not classify a
    /// mutation as replayed or live. See `sync_origin` for whether the
    /// event was dispatched during a full sync.
    pub action_timestamp: Option<Timestamp>,
    pub action: Box<wa::sync_action_value::NoteEditAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

/// A sticker was favorited or unfavorited on a linked device
/// (`favoriteSticker`). Unfavoriting is the same `Set` with
/// `action.is_favorite == Some(false)`; the event is only emitted when the
/// flag is present.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct FavoriteStickerUpdate {
    /// WA Web's sticker `filehash` (the index key): the base64 SHA-256 of the
    /// decrypted sticker file.
    pub filehash: String,
    /// The mutation's action time when carried and representable, otherwise
    /// the local dispatch time. Absence never reads as the epoch here; use
    /// `action_timestamp` when the distinction matters.
    pub timestamp: Timestamp,
    /// The mutation's timestamp converted without a fallback. `None` when
    /// absent or outside `Timestamp`'s range; explicit zero is `Some` of the
    /// Unix epoch. This is not a server receipt time and does not classify a
    /// mutation as replayed or live. See `sync_origin` for whether the
    /// event was dispatched during a full sync.
    pub action_timestamp: Option<Timestamp>,
    /// `is_favorite` plus the media fields (`direct_path`, `media_key`,
    /// `file_enc_sha256`, `mimetype`, `width`, `height`) needed to download a
    /// newly favorited sticker.
    pub action: Box<wa::sync_action_value::StickerAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

/// A sticker was removed from the recent-stickers list on a linked device
/// (`removeRecentSticker`).
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct RemoveRecentStickerUpdate {
    /// WA Web's sticker `filehash` (the index key).
    pub filehash: String,
    /// The mutation's action time when carried and representable, otherwise
    /// the local dispatch time. Absence never reads as the epoch here; use
    /// `action_timestamp` when the distinction matters.
    pub timestamp: Timestamp,
    /// The mutation's timestamp converted without a fallback. `None` when
    /// absent or outside `Timestamp`'s range; explicit zero is `Some` of the
    /// Unix epoch. This is not a server receipt time and does not classify a
    /// mutation as replayed or live. See `sync_origin` for whether the
    /// event was dispatched during a full sync.
    pub action_timestamp: Option<Timestamp>,
    /// `last_sticker_sent_ts`: WA Web drops its recent entry only when that
    /// entry is not newer than this, and unconditionally when it is `None`.
    pub action: Box<wa::sync_action_value::RemoveRecentStickerAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

/// The favorite chats list changed on a linked device (`favorites`).
///
/// Each mutation carries the whole list, not a delta: it replaces whatever
/// the application held before, and an empty list means no favorites.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct FavoritesUpdate {
    pub timestamp: Timestamp,
    /// `favorites`, in the order the phone shows them; each entry's `id` is
    /// a chat JID string.
    pub action: Box<wa::sync_action_value::FavoritesAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

/// The account's status audience changed on a linked device (`status_privacy`).
/// Carries the full syncd action, including modes this client does not yet
/// interpret. A consumer must not treat an unknown mode as "all contacts".
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct StatusPrivacyUpdate {
    /// Dispatch time when the action carried no valid timestamp.
    pub timestamp: Timestamp,
    /// Timestamp on the mutation, if it was present and representable.
    pub action_timestamp: Option<Timestamp>,
    pub action: Box<wa::sync_action_value::StatusPrivacyAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

/// The account-wide "disable link previews" privacy setting changed on a linked
/// device (`setting_disableLinkPreviews`).
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct DisableLinkPreviewsUpdate {
    /// `true` when link previews are now disabled. Only emitted when the wire
    /// carried the flag; WA Web treats an absent one as a malformed mutation.
    pub previews_disabled: bool,
    pub timestamp: Timestamp,
    pub action: Box<wa::sync_action_value::PrivacySettingDisableLinkPreviewsAction>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

/// The account-wide "Keep chats archived" setting changed on a linked device
/// (`setting_unarchiveChats`).
///
/// The wire flag is the inverse of the phone's switch: `unarchive_chats` is
/// `true` when "Keep chats archived" is off, so a new message moves its chat
/// out of the archive.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct UnarchiveChatsSettingUpdate {
    /// `true` when a new message should unarchive its chat. Only emitted when
    /// the wire carried the flag.
    pub unarchive_chats: bool,
    pub timestamp: Timestamp,
    pub action: Box<wa::sync_action_value::UnarchiveChatsSetting>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

/// A saved contact was deleted on a linked device.
///
/// Carries no action payload: the mutation is a syncd `Remove`, and WA Web's
/// `WAWebContactSync` ignores the value on that branch and simply drops the
/// contact from the address book.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct ContactRemoved {
    /// The contact that is no longer saved.
    pub jid: Jid,
    pub timestamp: Timestamp,
    /// The timestamp the mutation itself carried. `None` when it carried none,
    /// or one outside `Timestamp`'s range: `timestamp` then holds a fallback
    /// (the Unix epoch or the dispatch time), not an instant the server sent.
    pub action_timestamp: Option<Timestamp>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

/// A call placed or received on the primary device, synced through app state.
///
/// Together with [`CallLogHistory`], carries calls the companion never saw
/// signalling for: a call placed on the phone puts nothing on this socket, so
/// [`Event::IncomingCall`] and friends cannot see it.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct CallLogSync {
    /// Who started the call, from the mutation's index.
    ///
    /// The index rather than the record: `record.call_creator_jid` is optional
    /// and WA Web leaves it unset for calls it received none for, while it fills
    /// the index in either way — falling back to this account for a call it
    /// placed, or to the peer for one it took.
    pub call_creator_jid: Jid,
    /// The call's identifier, from the mutation's index (the same value
    /// `record.call_id` carries when the record carries one).
    pub call_id: String,
    /// Whether *this account* placed the call, from
    /// [`call_creator_jid`](Self::call_creator_jid) compared against this
    /// account.
    ///
    /// Read this rather than `record.is_incoming`, which is not reliable in
    /// either direction: it means the opposite of its name in mutations WA Web
    /// wrote and exactly its name in ones the phone wrote, so a consumer taking
    /// it at its word files some calls backwards.
    pub from_me: bool,
    /// When the mutation was written, not when the call happened — the call's
    /// own time is `record.start_time`.
    ///
    /// This is the field WA Web measures against the pairing timestamp to decide
    /// whether a record predates the device, so it is worth having; it is not a
    /// time to file the call under. A mutation that arrives without one falls
    /// back to the moment it was received, as every other app-state event does.
    pub timestamp: Timestamp,
    pub record: Box<wa::CallLogRecord>,
    #[serde(rename = "from_full_sync")]
    pub sync_origin: AppStateSyncOrigin,
}

/// A call record from the phone's pairing-time compressed history (field 13).
///
/// The record is shared with [`CallLogSync`], but history has no mutation index,
/// mutation write time or app-state full-sync flag. This event is delivered in
/// record wire order after the chunk's internal harvest and legacy
/// [`Event::HistorySync`], so the new burst cannot displace that chunk in a
/// bounded mailbox. Local retention limits may suppress all typed calls for an
/// over-budget chunk; the raw lazy history remains available for recovery.
/// It promises neither cross-chunk ordering nor dedup:
/// replayed chunks can emit the same calls again. Consumers may upsert using
/// the record's optional call identifier and creator.
///
/// ```
/// use wacore::types::events::{CallLogHistory, Event, EventInterest, EventKind};
/// let interest = EventInterest::of(&[EventKind::CallLogHistory]);
/// assert!(interest.wants(EventKind::CallLogHistory));
/// fn placed(event: &Event) -> Option<bool> {
///     match event {
///         Event::CallLogHistory(call) => call.from_me,
///         _ => None,
///     }
/// }
/// let event = Event::CallLogHistory(CallLogHistory::builder().record(Box::default()).build());
/// assert_eq!(placed(&event), None);
/// ```
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct CallLogHistory {
    /// Who started the call, parsed only from `record.call_creator_jid`.
    /// Absent or unparseable creators stay unknown; raw text stays in `record`.
    pub call_creator_jid: Option<Jid>,
    /// Whether this account placed the call, comparing the creator against
    /// the chunk's fixed canonical PN/LID snapshot. `None` for an unknown
    /// creator or when neither account identity is available.
    /// `record.is_incoming` is never used to invent a direction.
    pub from_me: Option<bool>,
    /// The call's own `record.start_time` (Unix seconds), not a mutation's
    /// write time. `None` when absent or out of range, without a now fallback.
    pub timestamp: Option<Timestamp>,
    /// All observed optional fields, outcomes and participants, unmodified.
    pub record: Box<wa::CallLogRecord>,
    /// History notification's sync type, not app-state full-sync provenance.
    pub sync_type: Option<i32>,
    /// History notification's chunk order, if supplied by the phone.
    pub chunk_order: Option<u32>,
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use waproto::protobuf::Message;
    use waproto::whatsapp as wa;

    #[test]
    fn closed_adapter_absorbs_pairing_notices() {
        for kind in [
            EventKind::PairPasskeyRequest,
            EventKind::PairPasskeyConfirmation,
            EventKind::PairPasskeyError,
        ] {
            assert!(kind.absorbs_when_closed(), "{kind:?}");
        }
        assert!(!EventKind::Messages.absorbs_when_closed());
    }

    /// A new kind must go at the end. The discriminant doubles as an
    /// `EventInterest` bit index and is what a consumer persists or transmits,
    /// so inserting one in the middle silently re-points every stored mask
    /// after it at the wrong events.
    ///
    /// Pinned by value rather than by ordering: a spot check of the run's
    /// start, the pair-code block a new kind is most tempting to sit inside,
    /// and the two most-subscribed kinds past it.
    #[test]
    fn event_kind_discriminants_are_append_only() {
        assert_eq!(EventKind::Connected as u8, 0);
        assert_eq!(EventKind::PairingCode as u8, 6);
        assert_eq!(EventKind::PairingCodeRefresh as u8, 7);
        assert_eq!(EventKind::QrScannedWithoutMultidevice as u8, 8);
        assert_eq!(EventKind::Messages as u8, 10);
        assert_eq!(EventKind::Receipt as u8, 11);

        // The two already parked at the end for this same reason, and the
        // newest past both. Pinned absolutely rather than as an offset from its
        // neighbour: a relative check still passes when a kind is inserted
        // *before* the pair, which shifts all three together.
        assert_eq!(EventKind::ServerAck as u8, 57);
        assert_eq!(EventKind::PairingQrCodesExhausted as u8, 58);
        assert_eq!(EventKind::PairingCodeError as u8, 59);
        assert_eq!(EventKind::AppStateSyncFailed as u8, 60);
        assert_eq!(EventKind::EncDecryptFailed as u8, 67);
        assert_eq!(EventKind::CallLogSync as u8, 68);
        assert_eq!(EventKind::ClientExpirationChanged as u8, 69);
        assert_eq!(EventKind::OfflineSyncInterrupted as u8, 70);
        assert_eq!(EventKind::LockChatUpdate as u8, 71);
        assert_eq!(EventKind::FavoriteStickerUpdate as u8, 72);
        assert_eq!(EventKind::RemoveRecentStickerUpdate as u8, 73);
        assert_eq!(EventKind::FavoritesUpdate as u8, 74);
        assert_eq!(EventKind::StatusPrivacyUpdate as u8, 75);
        assert_eq!(EventKind::ReachoutTimelockUpdate as u8, 76);
        assert_eq!(EventKind::CallLogHistory as u8, 77);
        assert_eq!(EventKind::UnarchiveChatsSettingUpdate as u8, 78);
        assert_eq!(EventKind::LabelSublistUpdate as u8, 79);
        assert_eq!(EventKind::CompanionCodeRequest as u8, 80);
        assert_eq!(EventKind::FullHistorySyncOnDemandResponse as u8, 81);
        assert_eq!(EventKind::ScheduledMessageRevealed as u8, 82);
        assert_eq!(EventKind::ScheduledMessagePosted as u8, 83);
        assert_eq!(EventKind::ChatThemeUpdate as u8, 84);
        assert_eq!(EventKind::NoteEditUpdate as u8, 85);
        assert_eq!(EventKind::DeviceAgentUpdate as u8, 86);
        assert_eq!(EventKind::ChatAssignmentUpdate as u8, 87);
        assert_eq!(EventKind::UsernameSet as u8, 88);
        assert_eq!(EventKind::UsernameDelete as u8, 89);
        assert_eq!(EventKind::OwnUsernameUpdate as u8, 90);
    }

    #[test]
    fn event_kind_list_is_discriminant_ordered() {
        assert_eq!(EventKind::ALL.len(), 91);
        assert_eq!(EventKind::ALL.last(), Some(&EventKind::OwnUsernameUpdate));
        assert!(EventKind::ALL.len() <= EventKind::CAPACITY as usize);
        for (i, &kind) in EventKind::ALL.iter().enumerate() {
            assert_eq!(kind as u8 as usize, i);
            assert!(EventInterest::ALL.wants(kind));
            assert!(EventInterest::of(&[kind]).wants(kind));
        }
        // ALL deliberately includes unknown/future bits, not just known kinds.
        assert_eq!(EventInterest::ALL.0, u128::MAX);
        assert_ne!(EventInterest::of(EventKind::ALL), EventInterest::ALL);
    }

    /// Every rejection a consumer can be handed must survive being persisted
    /// and read back as itself.
    ///
    /// The wire form of `PairCodeRejection` is its `code()`, so an `Unknown`
    /// carrying a *named* code would serialize to that code and rehydrate as the
    /// named arm — silently upgrading a value we declined to classify. Nothing
    /// may construct such a value; `from_server` returns `None` instead, and
    /// this pins that the reachable ones round-trip.
    #[test]
    fn pair_code_rejections_do_not_alias_on_a_round_trip() {
        use crate::pair_code::PairCodeRejection as R;

        for original in [
            R::BadRequest,
            R::Forbidden,
            R::RateOverlimit,
            R::FeatureNotAvailable,
            R::InternalServerError,
            R::Unknown(418),
        ] {
            let json = serde_json::to_string(&original).expect("serializes");
            let back: R = serde_json::from_str(&json).expect("deserializes");
            assert_eq!(back, original, "{original:?} rehydrated as {back:?}");
        }

        // The aliasing that forced `from_server` to return `None`: kept as a
        // live demonstration so the reason cannot be lost to a refactor.
        assert_eq!(R::Unknown(429).code(), R::RateOverlimit.code());
        assert_eq!(R::from_server(429, "something-else"), None);
    }

    /// `size_of::<Event>()` sizes every dispatched event (see the boxed
    /// variants' docs for why). The ceiling is set by `ConnectFailure` (272);
    /// `LoggedOut` and `TemporaryBan` used to set it at 328 before their
    /// payloads were boxed.
    ///
    /// The number is not sacred; the order of magnitude is. Raising it means a
    /// new variant just made every event bigger, and the fix is almost always
    /// to box that variant's payload rather than to edit this line.
    /// Budget: rebaseline per [layout asserts](../../../agent_docs/testing.md).
    #[test]
    fn event_stays_under_its_size_ceiling() {
        const CEILING: usize = 272;
        let size = size_of::<Event>();
        assert!(
            size <= CEILING,
            "size_of::<Event>() is {size}, over the {CEILING}-byte ceiling: some \
             variant's payload grew and now every dispatched event pays for it"
        );
    }

    #[test]
    fn group_update_builder_defaults_additive_scalar_fields() {
        let update = GroupUpdate::builder()
            .group_jid("120363000000000001@g.us".parse().unwrap())
            .timestamp(Timestamp::UNIX_EPOCH)
            .addressing_mode(crate::types::message::AddressingMode::Pn)
            .action(Box::new(
                crate::stanza::groups::GroupNotificationAction::Unlocked,
            ))
            .build();

        assert_eq!(update.action_index, 0);
        assert!(!update.has_incomplete_participant_information);
        // The serialized payload keeps the historical boolean property.
        let json = serde_json::to_value(&update).unwrap();
        assert_eq!(json["is_lid_addressing_mode"], serde_json::json!(false));
        assert!(json.get("addressing_mode").is_none());
    }

    #[test]
    fn group_update_lid_addressing_serializes_as_historical_bool() {
        let update = GroupUpdate::builder()
            .group_jid("120363000000000001@g.us".parse().unwrap())
            .timestamp(Timestamp::UNIX_EPOCH)
            .addressing_mode(crate::types::message::AddressingMode::Lid)
            .action(Box::new(
                crate::stanza::groups::GroupNotificationAction::Unlocked,
            ))
            .build();
        let json = serde_json::to_value(&update).unwrap();
        assert_eq!(json["is_lid_addressing_mode"], serde_json::json!(true));
        assert!(json.get("addressing_mode").is_none());
    }

    /// Counts `serialize_some` calls: the presence markers a binary format
    /// (bincode, postcard) writes for present optional fields. JSON cannot
    /// distinguish `Some(value)` from `value`, so the frozen-shape tests
    /// above cannot pin this half of the payload contract.
    #[derive(Clone, Default)]
    struct SomeCounter(std::rc::Rc<std::cell::Cell<usize>>);

    impl serde::Serializer for SomeCounter {
        type Ok = ();
        type Error = serde_json::Error;
        type SerializeSeq = Self;
        type SerializeTuple = Self;
        type SerializeTupleStruct = Self;
        type SerializeTupleVariant = Self;
        type SerializeMap = Self;
        type SerializeStruct = Self;
        type SerializeStructVariant = Self;

        fn is_human_readable(&self) -> bool {
            false
        }
        fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<(), Self::Error> {
            self.0.set(self.0.get() + 1);
            value.serialize(self)
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _name: &'static str,
            value: &T,
        ) -> Result<(), Self::Error> {
            value.serialize(self)
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _name: &'static str,
            _idx: u32,
            _variant: &'static str,
            value: &T,
        ) -> Result<(), Self::Error> {
            value.serialize(self)
        }
        fn serialize_seq(self, _len: Option<usize>) -> Result<Self, Self::Error> {
            Ok(self)
        }
        fn serialize_tuple(self, _len: usize) -> Result<Self, Self::Error> {
            Ok(self)
        }
        fn serialize_tuple_struct(
            self,
            _name: &'static str,
            _len: usize,
        ) -> Result<Self, Self::Error> {
            Ok(self)
        }
        fn serialize_tuple_variant(
            self,
            _name: &'static str,
            _idx: u32,
            _variant: &'static str,
            _len: usize,
        ) -> Result<Self, Self::Error> {
            Ok(self)
        }
        fn serialize_map(self, _len: Option<usize>) -> Result<Self, Self::Error> {
            Ok(self)
        }
        fn serialize_struct(self, _name: &'static str, _len: usize) -> Result<Self, Self::Error> {
            Ok(self)
        }
        fn serialize_struct_variant(
            self,
            _name: &'static str,
            _idx: u32,
            _variant: &'static str,
            _len: usize,
        ) -> Result<Self, Self::Error> {
            Ok(self)
        }
        fn serialize_bool(self, _v: bool) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_i8(self, _v: i8) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_i16(self, _v: i16) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_i32(self, _v: i32) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_i64(self, _v: i64) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_i128(self, _v: i128) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_u8(self, _v: u8) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_u16(self, _v: u16) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_u32(self, _v: u32) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_u64(self, _v: u64) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_u128(self, _v: u128) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_f32(self, _v: f32) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_f64(self, _v: f64) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_char(self, _v: char) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_str(self, _v: &str) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_bytes(self, _v: &[u8]) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_none(self) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_unit(self) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_unit_struct(self, _name: &'static str) -> Result<(), Self::Error> {
            Ok(())
        }
        fn serialize_unit_variant(
            self,
            _name: &'static str,
            _idx: u32,
            _variant: &'static str,
        ) -> Result<(), Self::Error> {
            Ok(())
        }
    }

    macro_rules! counter_compound {
        ($trait:ident, $method:ident) => {
            impl serde::ser::$trait for SomeCounter {
                type Ok = ();
                type Error = serde_json::Error;
                fn $method<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Self::Error> {
                    value.serialize(self.clone())
                }
                fn end(self) -> Result<(), Self::Error> {
                    Ok(())
                }
            }
        };
    }
    counter_compound!(SerializeSeq, serialize_element);
    counter_compound!(SerializeTuple, serialize_element);
    counter_compound!(SerializeTupleStruct, serialize_field);
    counter_compound!(SerializeTupleVariant, serialize_field);

    macro_rules! counter_keyed {
        ($trait:ident) => {
            impl serde::ser::$trait for SomeCounter {
                type Ok = ();
                type Error = serde_json::Error;
                fn serialize_field<T: ?Sized + Serialize>(
                    &mut self,
                    _key: &'static str,
                    value: &T,
                ) -> Result<(), Self::Error> {
                    value.serialize(self.clone())
                }
                fn end(self) -> Result<(), Self::Error> {
                    Ok(())
                }
            }
        };
    }
    counter_keyed!(SerializeStruct);
    counter_keyed!(SerializeStructVariant);

    impl serde::ser::SerializeMap for SomeCounter {
        type Ok = ();
        type Error = serde_json::Error;
        fn serialize_key<T: ?Sized + Serialize>(&mut self, k: &T) -> Result<(), Self::Error> {
            k.serialize(self.clone())
        }
        fn serialize_value<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), Self::Error> {
            v.serialize(self.clone())
        }
        fn end(self) -> Result<(), Self::Error> {
            Ok(())
        }
    }

    /// Each present optional field of `IncomingCall` keeps its `Some`
    /// marker, as the pre-#2542 derive wrote it; absent fields are omitted
    /// entirely. One field at a time against the same base, so markers
    /// inside nested values (Jid, CallAction) cancel out.
    #[test]
    fn incoming_call_present_optionals_keep_some_markers() {
        use crate::types::call::{CallAction, OfferState};

        let base = IncomingCall::builder()
            .from("5511999999999@s.whatsapp.net".parse().unwrap())
            .stanza_id("STANZA".to_string())
            .offline(false)
            .action(CallAction::RelayLatency {
                call_id: "CALL".to_string(),
                call_creator: "5511999999999@s.whatsapp.net".parse().unwrap(),
            })
            .build();
        let count = |call: &IncomingCall| {
            let counter = SomeCounter::default();
            call.serialize(counter.clone()).unwrap();
            counter.0.get()
        };
        let base_count = count(&base);

        type Mutate = fn(&mut IncomingCall);
        let variants: [(&str, Mutate); 12] = [
            ("notify", |c| c.notify = Some("name".into())),
            ("platform", |c| c.platform = Some("android".into())),
            ("version", |c| c.version = Some("1".into())),
            ("timestamp", |c| c.timestamp = Some(Timestamp::UNIX_EPOCH)),
            ("terminate_reason", |c| {
                c.offer_state = OfferState::Ended {
                    terminate_reason: Some("timeout".into()),
                }
            }),
            ("queued_secs", |c| c.queued_secs = Some(3)),
            ("caller_username", |c| {
                c.caller_username = Some("user".into())
            }),
            ("video_orientation", |c| c.video_orientation = Some(2)),
            ("participant", |c| {
                c.participant = Some("5511888888888@s.whatsapp.net".parse().unwrap())
            }),
            ("recipient", |c| {
                c.recipient = Some("5511777777777@s.whatsapp.net".parse().unwrap())
            }),
            ("relay_latency", |c| {
                c.relay_latency = Some(Box::new(
                    crate::types::relay_latency::RelayLatencyReport::builder()
                        .entries(Vec::new())
                        .build(),
                ))
            }),
            ("group", |c| {
                c.group = Some(Box::new(
                    crate::types::group_call::GroupCallUpdate::builder()
                        .call_id("CALL".into())
                        .call_creator("5511999999999@s.whatsapp.net".parse().unwrap())
                        .transaction_id(1)
                        .media("audio".into())
                        .connected_limit(32)
                        .joinable(true)
                        .av_upgradable(false)
                        .rekey_requested(false)
                        .participants(Vec::new())
                        .build(),
                ))
            }),
        ];
        for (field, mutate) in variants {
            let mut call = base.clone();
            mutate(&mut call);
            assert_eq!(
                count(&call),
                base_count + 1,
                "present {field} lost its Some marker"
            );
        }
    }

    #[test]
    fn dirty_state_preserves_wire_type_and_optional_timestamp() {
        let dirty = DirtyState::builder()
            .dirty_type(crate::iq::dirty::DirtyType::Groups)
            .maybe_timestamp(Some(1_725_000_000))
            .build();

        assert_eq!(
            serde_json::to_value(&dirty).unwrap(),
            serde_json::json!({
                "dirty_type": "groups",
                "timestamp": 1_725_000_000_u64,
            })
        );
        assert_eq!(Event::DirtyState(dirty).kind(), EventKind::DirtyState);
    }

    #[test]
    fn unavailable_fanout_flags_follow_wa_web_precedence() {
        use UnavailableType::*;
        // bot wins over hosted and view_once
        assert_eq!(UnavailableType::from_fanout_flags(true, true, true), Bot);
        assert_eq!(UnavailableType::from_fanout_flags(true, false, false), Bot);
        // hosted wins over view_once
        assert_eq!(
            UnavailableType::from_fanout_flags(false, true, true),
            Hosted
        );
        assert_eq!(
            UnavailableType::from_fanout_flags(false, false, true),
            ViewOnce
        );
        // nothing set is a plain fanout
        assert_eq!(
            UnavailableType::from_fanout_flags(false, false, false),
            Unknown
        );
    }

    #[test]
    fn only_plain_fanout_is_recoverable() {
        use UnavailableType::*;
        assert!(Bot.is_unrecoverable_fanout());
        assert!(Hosted.is_unrecoverable_fanout());
        assert!(ViewOnce.is_unrecoverable_fanout());
        assert!(!Unknown.is_unrecoverable_fanout());
    }

    /// Build a HistorySync proto with conversations, returning its
    /// zlib-compressed wire form plus the exact decompressed size.
    fn make_compressed_history_sync(conversations: Vec<wa::Conversation>) -> (Bytes, usize) {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;
        let hs = {
            let mut proto = wa::HistorySync::default();
            proto.sync_type = wa::history_sync::HistorySyncType::InitialBootstrap;
            proto.conversations = conversations;
            proto
        };
        let raw = hs.encode_to_vec();
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&raw).unwrap();
        (Bytes::from(encoder.finish().unwrap()), raw.len())
    }

    fn lazy_from(conversations: Vec<wa::Conversation>) -> LazyHistorySync {
        let (compressed, raw_len) = make_compressed_history_sync(conversations);
        LazyHistorySync::new(compressed, raw_len, 0, None, None)
    }

    #[test]
    fn lazy_history_sync_get_decodes() {
        let lazy = lazy_from(vec![{
            let mut proto = wa::Conversation::default();
            proto.id = "chat@s.whatsapp.net".into();
            proto
        }]);

        let hs = lazy.get().expect("should decode");
        assert_eq!(hs.conversations.len(), 1);
        assert_eq!(hs.conversations[0].id, "chat@s.whatsapp.net");
    }

    #[test]
    fn lazy_history_sync_caches_decode() {
        let lazy = lazy_from(vec![{
            let mut proto = wa::Conversation::default();
            proto.id = "test@g.us".into();
            proto
        }]);

        let first = lazy.get().expect("first decode");
        let second = lazy.get().expect("second decode");
        // Same reference — OnceLock cached it
        assert!(std::ptr::eq(first, second));
    }

    #[test]
    fn lazy_history_sync_cheap_metadata() {
        let (compressed, raw_len) = make_compressed_history_sync(vec![]);
        let lazy = LazyHistorySync::new(compressed.clone(), raw_len, 3, Some(2), Some(50));

        assert_eq!(lazy.sync_type(), 3);
        assert_eq!(lazy.chunk_order(), Some(2));
        assert_eq!(lazy.progress(), Some(50));
        assert_eq!(lazy.decompressed_size(), raw_len);
        assert_eq!(lazy.compressed_bytes(), &compressed);
    }

    #[test]
    fn lazy_history_sync_peer_data_request_session_id() {
        let (compressed, raw_len) = make_compressed_history_sync(vec![]);

        let unset = LazyHistorySync::new(compressed.clone(), raw_len, 0, None, None);
        assert_eq!(unset.peer_data_request_session_id(), None);

        let set = LazyHistorySync::new(compressed, raw_len, 0, None, None)
            .with_peer_data_request_session_id(Some("session-123".to_string()));
        assert_eq!(set.peer_data_request_session_id(), Some("session-123"));

        // Round-trip through Clone
        let cloned = set.clone();
        assert_eq!(cloned.peer_data_request_session_id(), Some("session-123"));
    }

    #[test]
    fn lazy_history_sync_decompress_yields_raw_proto() {
        let lazy = lazy_from(vec![{
            let mut proto = wa::Conversation::default();
            proto.id = "raw@s.whatsapp.net".into();
            proto
        }]);

        // Consumer can partial-decode from the inflated bytes.
        let raw = lazy.decompress().expect("inflates");
        assert_eq!(raw.len(), lazy.decompressed_size());
        let decoded = wa::HistorySync::decode_from_slice(&raw[..]).expect("should decode");
        assert_eq!(decoded.conversations[0].id, "raw@s.whatsapp.net");

        // No caching: a second call inflates again and matches.
        assert_eq!(lazy.decompress().expect("inflates again"), raw);
    }

    #[test]
    fn lazy_history_sync_everything_keeps_working_after_get() {
        let lazy = lazy_from(vec![{
            let mut proto = wa::Conversation::default();
            proto.id = "kept@s.whatsapp.net".into();
            proto
        }]);

        assert_eq!(
            lazy.get().expect("decodes").conversations[0].id,
            "kept@s.whatsapp.net"
        );

        // The compressed payload is kept: decompress() and stream() still work
        // after a successful get() (the old take-dance surprise is gone).
        let raw = lazy.decompress().expect("decompress after get()");
        assert_eq!(raw.len(), lazy.decompressed_size());
        let mut stream = lazy.stream();
        let conversation = stream
            .next_conversation()
            .expect("stream after get()")
            .expect("one conversation");
        assert_eq!(conversation.id, "kept@s.whatsapp.net");
    }

    #[test]
    fn lazy_history_sync_stream_iterates_conversations() {
        let lazy = lazy_from(vec![
            {
                let mut proto = wa::Conversation::default();
                proto.id = "first@s.whatsapp.net".into();
                proto
            },
            {
                let mut proto = wa::Conversation::default();
                proto.id = "second@s.whatsapp.net".into();
                proto
            },
        ]);

        let mut stream = lazy.stream();
        assert_eq!(
            stream.next_conversation().unwrap().unwrap().id,
            "first@s.whatsapp.net"
        );
        assert_eq!(
            stream.next_conversation().unwrap().unwrap().id,
            "second@s.whatsapp.net"
        );
        assert!(stream.next_conversation().unwrap().is_none());
        let remainder = stream.remainder().expect("remainder decodes");
        assert!(remainder.conversations.is_empty());
        assert_eq!(
            remainder.sync_type,
            wa::history_sync::HistorySyncType::InitialBootstrap
        );
    }

    #[test]
    fn lazy_history_sync_clone_is_cheap_and_redecodes() {
        let lazy = lazy_from(vec![{
            let mut proto = wa::Conversation::default();
            proto.id = "cloned@s.whatsapp.net".into();
            proto
        }]);

        // Decode on the original; the clone shares the compressed buffer (no
        // deep copy) and re-decodes on demand (the cache isn't carried over).
        assert_eq!(
            lazy.get().expect("decodes").conversations[0].id,
            "cloned@s.whatsapp.net"
        );
        let cloned = lazy.clone();
        assert_eq!(
            cloned.compressed_bytes().as_ptr(),
            lazy.compressed_bytes().as_ptr(),
            "clone shares the compressed buffer"
        );
        assert_eq!(
            cloned.get().expect("clone still decodes").conversations[0].id,
            "cloned@s.whatsapp.net"
        );
    }

    #[test]
    fn lazy_history_sync_empty_proto_decodes_default() {
        // A zero-conversation HistorySync still inflates and decodes.
        let lazy = lazy_from(vec![]);
        let hs = lazy.get().expect("decodes");
        assert!(hs.conversations.is_empty());
    }

    #[test]
    fn lazy_history_sync_corrupt_bytes_returns_none() {
        // Not a zlib stream: inflating fails, get() yields None, and the
        // payload stays available for inspection.
        let lazy = LazyHistorySync::new(Bytes::from_static(&[0xFF, 0xFF, 0xFF]), 16, 0, None, None);
        assert!(lazy.get().is_none());
        assert!(lazy.decompress().is_err());
        assert_eq!(lazy.compressed_bytes().len(), 3);
    }

    #[test]
    fn lazy_history_sync_undersized_cap_fails_loud() {
        // A decompressed_size below the real inflated size trips the inflate
        // cap instead of silently over-allocating past the producer's count.
        let (compressed, raw_len) = make_compressed_history_sync(vec![{
            let mut proto = wa::Conversation::default();
            proto.id = "capped@s.whatsapp.net".into();
            proto
        }]);
        let lazy = LazyHistorySync::new(compressed, raw_len - 1, 0, None, None);
        assert!(lazy.decompress().is_err());
        assert!(lazy.get().is_none());
    }

    #[test]
    fn lazy_history_sync_preserves_messages() {
        let conv = {
            let mut proto = wa::Conversation::default();
            proto.id = "chat@s.whatsapp.net".into();
            proto.messages = vec![{
                let mut proto = wa::HistorySyncMsg::default();
                proto.message = {
                    let mut proto = wa::WebMessageInfo::default();
                    proto.key = {
                        let mut proto = wa::MessageKey::default();
                        proto.id = Some("msg-0".to_string());
                        proto
                    }
                    .into();
                    proto
                }
                .into();
                proto.msg_order_id = Some(0);
                proto
            }];
            proto
        };
        let lazy = lazy_from(vec![conv]);

        let hs = lazy.get().expect("should decode");
        assert_eq!(hs.conversations[0].messages.len(), 1);
        assert_eq!(
            hs.conversations[0].messages[0]
                .message
                .as_option()
                .unwrap()
                .key
                .id
                .as_deref(),
            Some("msg-0")
        );
    }

    #[test]
    fn connect_failure_reason_403_is_account_locked() {
        // WA Web maps reason 403 to REASON_LOCKED (account/device locked),
        // a logout that must not auto-reconnect.
        assert_eq!(
            ConnectFailureReason::from(403),
            ConnectFailureReason::AccountLocked
        );
        assert!(ConnectFailureReason::AccountLocked.is_logged_out());
        assert!(!ConnectFailureReason::AccountLocked.should_reconnect());

        assert!(ConnectFailureReason::LoggedOut.is_logged_out());
        assert!(ConnectFailureReason::UnknownLogout.is_logged_out());

        // Transient server errors reconnect instead of logging out.
        assert!(ConnectFailureReason::ServiceUnavailable.should_reconnect());
        assert!(ConnectFailureReason::InternalServerError.should_reconnect());
        assert!(!ConnectFailureReason::ServiceUnavailable.is_logged_out());

        // A temp ban is neither a logout nor a reconnect on this path.
        assert!(!ConnectFailureReason::TempBanned.is_logged_out());
        assert!(!ConnectFailureReason::TempBanned.should_reconnect());

        // Unrecognized codes fall through to the catch-all, never a logout.
        assert_eq!(
            ConnectFailureReason::from(499),
            ConnectFailureReason::Unknown(499)
        );
        assert!(!ConnectFailureReason::from(499).is_logged_out());
    }

    #[test]
    fn interest_filters_dispatch() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Recorder {
            kinds: Mutex<Vec<EventKind>>,
            interest: EventInterest,
        }
        impl EventHandler for Recorder {
            fn handle_event(&self, event: Arc<Event>) {
                self.kinds.lock().unwrap().push(event.kind());
            }
            fn interest(&self) -> EventInterest {
                self.interest
            }
        }

        let bus = CoreEventBus::new();
        let only_msg = Arc::new(Recorder {
            kinds: Mutex::new(Vec::new()),
            interest: EventInterest::of(&[EventKind::Messages]),
        });
        let all = Arc::new(Recorder {
            kinds: Mutex::new(Vec::new()),
            interest: EventInterest::ALL,
        });
        let _only_msg = bus.subscribe_handler(only_msg.clone());
        let _all = bus.subscribe_handler(all.clone());

        bus.dispatch(Event::Connected(Connected::builder().build()));

        // The narrow handler (Message-only) was skipped; the ALL handler got it.
        assert!(only_msg.kinds.lock().unwrap().is_empty());
        assert_eq!(*all.kinds.lock().unwrap(), vec![EventKind::Connected]);

        // A kind nobody wants is dropped before materialization: prove the bus
        // never invokes a handler for it.
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        struct Counter;
        impl EventHandler for Counter {
            fn handle_event(&self, _: Arc<Event>) {
                CALLS.fetch_add(1, Ordering::SeqCst);
            }
            fn interest(&self) -> EventInterest {
                EventInterest::of(&[EventKind::Messages])
            }
        }
        let bus2 = CoreEventBus::new();
        let _counter = bus2.subscribe_handler(Arc::new(Counter));
        bus2.dispatch(Event::Connected(Connected::builder().build()));
        assert_eq!(CALLS.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn subscription_updates_interest_explicitly() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Dynamic {
            hits: AtomicUsize,
        }
        impl EventHandler for Dynamic {
            fn handle_event(&self, _: Arc<Event>) {
                self.hits.fetch_add(1, Ordering::SeqCst);
            }
        }

        let bus = CoreEventBus::new();
        let h = Arc::new(Dynamic {
            hits: AtomicUsize::new(0),
        });
        let subscription = bus.subscribe(EventInterest::of(&[EventKind::Messages]), h.clone());

        // Not yet interested in Connected: dropped before materialization.
        bus.dispatch(Event::Connected(Connected::builder().build()));
        assert_eq!(h.hits.load(Ordering::SeqCst), 0);
        assert!(!bus.has_handler_for(EventKind::Connected));

        assert!(subscription.update_interest(EventInterest::ALL));
        assert!(bus.has_handler_for(EventKind::Connected));
        bus.dispatch(Event::Connected(Connected::builder().build()));
        assert_eq!(
            h.hits.load(Ordering::SeqCst),
            1,
            "the updated subscription must receive the newly-wanted kind"
        );

        assert!(subscription.update_interest(EventInterest::none()));
        assert!(!bus.has_handler_for(EventKind::Connected));
        bus.dispatch(Event::Connected(Connected::builder().build()));
        assert_eq!(h.hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn aggregate_interest_and_has_handler_for() {
        struct Narrow(EventInterest);
        impl EventHandler for Narrow {
            fn handle_event(&self, _: Arc<Event>) {}
            fn interest(&self) -> EventInterest {
                self.0
            }
        }

        let bus = CoreEventBus::new();
        // Empty bus: nothing is wanted and there are no handlers.
        assert!(!bus.has_handlers());
        assert!(!bus.has_handler_for(EventKind::Messages));
        assert!(!bus.has_handler_for(EventKind::Receipt));

        let _messages =
            bus.subscribe_handler(Arc::new(Narrow(EventInterest::of(&[EventKind::Messages]))));
        assert!(bus.has_handlers());
        assert!(bus.has_handler_for(EventKind::Messages));
        assert!(!bus.has_handler_for(EventKind::Receipt));

        // has_handler_for is true once any registered handler wants the kind.
        let _receipt =
            bus.subscribe_handler(Arc::new(Narrow(EventInterest::of(&[EventKind::Receipt]))));
        assert!(bus.has_handler_for(EventKind::Messages));
        assert!(bus.has_handler_for(EventKind::Receipt));
        assert!(!bus.has_handler_for(EventKind::Connected));
    }

    #[test]
    fn dispatch_preserves_handler_ordering() {
        use std::sync::Mutex;

        struct Tagged {
            id: u32,
            log: Arc<Mutex<Vec<u32>>>,
        }
        impl EventHandler for Tagged {
            fn handle_event(&self, _: Arc<Event>) {
                self.log.lock().unwrap().push(self.id);
            }
        }

        let bus = CoreEventBus::new();
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut subscriptions = Vec::new();
        for id in 0..5u32 {
            subscriptions.push(bus.subscribe_handler(Arc::new(Tagged {
                id,
                log: log.clone(),
            })));
        }
        bus.dispatch(Event::Connected(Connected::builder().build()));
        // Copy-on-write rebuilds must keep registration order intact.
        assert_eq!(*log.lock().unwrap(), vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn dispatch_is_reentrancy_safe_against_concurrent_add() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // A handler that registers another handler while it is being dispatched.
        // The snapshot taken by `dispatch` must outlive the swap, so the newly
        // added handler is NOT invoked for the in-flight event and the iteration
        // does not observe a mutated list.
        struct AddsDuringDispatch {
            bus: CoreEventBus,
            invocations: Arc<AtomicUsize>,
            added: Mutex<bool>,
        }
        impl EventHandler for AddsDuringDispatch {
            fn handle_event(&self, _: Arc<Event>) {
                self.invocations.fetch_add(1, Ordering::SeqCst);
                let mut added = self.added.lock().unwrap();
                if !*added {
                    *added = true;
                    struct Late(Arc<AtomicUsize>);
                    impl EventHandler for Late {
                        fn handle_event(&self, _: Arc<Event>) {
                            self.0.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    self.bus
                        .subscribe_handler(Arc::new(Late(self.invocations.clone())))
                        .detach();
                }
            }
        }

        let bus = CoreEventBus::new();
        let invocations = Arc::new(AtomicUsize::new(0));
        let _registration = bus.subscribe_handler(Arc::new(AddsDuringDispatch {
            bus: bus.clone(),
            invocations: invocations.clone(),
            added: Mutex::new(false),
        }));

        // First dispatch: only the original handler runs, even though it adds a
        // second handler mid-flight.
        bus.dispatch(Event::Connected(Connected::builder().build()));
        assert_eq!(invocations.load(Ordering::SeqCst), 1);
        assert_eq!(bus.snapshot().handlers.len(), 2);

        // Second dispatch sees both handlers (original adds nothing new now).
        bus.dispatch(Event::Connected(Connected::builder().build()));
        assert_eq!(invocations.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn dropping_subscription_unregisters_handler() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Counter(Arc<AtomicUsize>);
        impl EventHandler for Counter {
            fn handle_event(&self, _: Arc<Event>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let bus = CoreEventBus::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let subscription = bus.subscribe_handler(Arc::new(Counter(Arc::clone(&calls))));
        bus.dispatch(Event::Connected(Connected::builder().build()));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        drop(subscription);
        assert!(!bus.has_handlers());
        assert!(!bus.has_handler_for(EventKind::Connected));
        bus.dispatch(Event::Connected(Connected::builder().build()));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn handler_drop_can_unsubscribe_from_the_same_bus() {
        use std::sync::Mutex;
        use std::sync::mpsc;
        use std::time::Duration;

        struct OwnsSubscription(Mutex<Option<Subscription>>);
        impl EventHandler for OwnsSubscription {
            fn handle_event(&self, _: Arc<Event>) {}
        }
        impl Drop for OwnsSubscription {
            fn drop(&mut self) {
                self.0
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
            }
        }

        let bus = CoreEventBus::new();
        let owned = bus.subscribe_handler(ChannelEventHandler::new().0);
        let owner = Arc::new(OwnsSubscription(Mutex::new(Some(owned))));
        let outer = bus.subscribe_handler(owner.clone());
        drop(owner);

        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            drop(outer);
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("handler drop re-entered event-bus removal");
        assert!(!bus.has_handlers());
    }

    #[test]
    fn in_flight_dispatch_can_finish_after_unsubscribe() {
        use std::sync::Barrier;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Blocking {
            started: Arc<Barrier>,
            release: Arc<Barrier>,
            calls: Arc<AtomicUsize>,
        }
        impl EventHandler for Blocking {
            fn handle_event(&self, _: Arc<Event>) {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.started.wait();
                self.release.wait();
            }
        }

        let bus = CoreEventBus::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let subscription = bus.subscribe_handler(Arc::new(Blocking {
            started: Arc::clone(&started),
            release: Arc::clone(&release),
            calls: Arc::clone(&calls),
        }));
        let dispatch_bus = bus.clone();
        let dispatch = std::thread::spawn(move || {
            dispatch_bus.dispatch(Event::Connected(Connected::builder().build()));
        });

        started.wait();
        drop(subscription);
        release.wait();
        dispatch.join().expect("dispatch thread");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        bus.dispatch(Event::Connected(Connected::builder().build()));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn channel_handler_reports_delivery_and_closed_receiver_separately() {
        let (handler, receiver) = ChannelEventHandler::new();
        handler.handle_event(Arc::new(Event::Connected(Connected::builder().build())));
        assert_eq!(
            handler.stats(),
            ChannelEventStats {
                enqueued: 1,
                dropped_full: 0,
                closed: 0,
            }
        );
        drop(receiver);
        handler.handle_event(Arc::new(Event::Connected(Connected::builder().build())));
        assert_eq!(handler.stats().closed, 1);
        assert_eq!(handler.stats().dropped_full, 0);
    }

    #[test]
    fn bounded_channel_handler_reports_overload_without_waiting() {
        let (handler, receiver) = ChannelEventHandler::with_capacity(1);
        let event = |code: &str| {
            Arc::new(Event::PairingCode(
                PairingCode::builder()
                    .code(code.to_string())
                    .timeout(std::time::Duration::from_secs(1))
                    .build(),
            ))
        };
        handler.handle_event(event("first"));
        handler.handle_event(event("dropped"));
        assert_eq!(handler.stats().enqueued, 1);
        assert_eq!(handler.stats().dropped_full, 1);
        assert_eq!(handler.stats().closed, 0);
        assert!(matches!(
            &*receiver.try_recv().expect("first event remains queued"),
            Event::PairingCode(code) if code.code == "first"
        ));
        handler.handle_event(event("recovered"));
        assert!(matches!(
            &*receiver.try_recv().expect("queue accepts after drain"),
            Event::PairingCode(code) if code.code == "recovered"
        ));
    }

    #[test]
    fn a_full_channel_does_not_block_other_subscribers_or_future_dispatches() {
        use std::sync::atomic::AtomicUsize;

        let bus = CoreEventBus::new();
        let (channel, receiver) = ChannelEventHandler::with_capacity(1);
        let seen = Arc::new(AtomicUsize::new(0));
        struct Counter(Arc<AtomicUsize>);
        impl EventHandler for Counter {
            fn handle_event(&self, _: Arc<Event>) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        let channel_subscription = bus.subscribe_handler(channel.clone());
        let _counter_subscription = bus.subscribe_handler(Arc::new(Counter(Arc::clone(&seen))));
        let event = || {
            Event::PairingCode(
                PairingCode::builder()
                    .code("code".to_string())
                    .timeout(std::time::Duration::from_secs(1))
                    .build(),
            )
        };
        bus.dispatch(event());
        bus.dispatch(event());
        assert_eq!(seen.load(Ordering::Relaxed), 2);
        assert_eq!(channel.stats().dropped_full, 1);
        drop(channel_subscription);
        bus.dispatch(event());
        assert_eq!(seen.load(Ordering::Relaxed), 3);
        assert_eq!(
            receiver.len(),
            1,
            "the removed subscription receives no future event"
        );
    }

    #[test]
    fn channel_default_is_bounded_and_unlimited_is_explicit() {
        let (handler, receiver) = ChannelEventHandler::new();
        assert_eq!(receiver.capacity(), Some(256));
        for _ in 0..300 {
            handler.handle_event(Arc::new(Event::Connected(Connected::builder().build())));
        }
        assert_eq!(receiver.len(), 256);
        assert_eq!(handler.stats().enqueued, 256);
        assert_eq!(handler.stats().dropped_full, 44);
        let (unlimited, receiver) = ChannelEventHandler::unbounded();
        assert_eq!(receiver.capacity(), None);
        for _ in 0..300 {
            unlimited.handle_event(Arc::new(Event::Connected(Connected::builder().build())));
        }
        assert_eq!(receiver.len(), 300);
        assert_eq!(unlimited.stats().dropped_full, 0);
    }

    #[test]
    fn channel_zero_capacity_is_one_and_never_rendezvous() {
        let (handler, receiver) = ChannelEventHandler::with_capacity(0);
        assert_eq!(receiver.capacity(), Some(1));
        for _ in 0..2 {
            handler.handle_event(Arc::new(Event::Connected(Connected::builder().build())));
        }
        assert_eq!(receiver.len(), 1);
        assert_eq!(handler.stats().enqueued, 1);
        assert_eq!(handler.stats().dropped_full, 1);
    }

    #[test]
    fn guaranteed_section_backpressures_volume_without_drops() {
        use std::sync::atomic::AtomicUsize;

        // A bounded mailbox that signals freed space, like the callback
        // adapter: capacity 4 against 5,000 guaranteed events must deliver
        // every one, in order, with the producer stalling at each drain
        // instead of dropping what a later ack would make unrecoverable.
        struct Bounded {
            in_flight: AtomicUsize,
            received: AtomicUsize,
            dropped: AtomicUsize,
            space: Arc<event_listener::Event>,
        }
        impl EventHandler for Bounded {
            fn handle_event(&self, event: Arc<Event>) {
                if !self.try_handle_event(event) {
                    self.on_event_dropped();
                }
            }
            fn try_handle_event(&self, _: Arc<Event>) -> bool {
                loop {
                    let current = self.in_flight.load(Ordering::SeqCst);
                    if current >= 4 {
                        return false;
                    }
                    if self
                        .in_flight
                        .compare_exchange(current, current + 1, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        self.received.fetch_add(1, Ordering::SeqCst);
                        return true;
                    }
                }
            }
            fn on_event_dropped(&self) {
                self.dropped.fetch_add(1, Ordering::SeqCst);
            }
            fn space_listener(&self) -> Option<event_listener::EventListener> {
                Some(self.space.listen())
            }
        }

        const EVENTS: usize = 5_000;
        let bus = CoreEventBus::new();
        let handler = Arc::new(Bounded {
            in_flight: AtomicUsize::new(0),
            received: AtomicUsize::new(0),
            dropped: AtomicUsize::new(0),
            space: Arc::new(event_listener::Event::new()),
        });
        let _subscription = bus.subscribe_handler(handler.clone());
        let consumer = {
            let handler = handler.clone();
            std::thread::spawn(move || {
                let mut consumed = 0;
                while consumed < EVENTS {
                    if handler.in_flight.load(Ordering::SeqCst) > 0 {
                        handler.in_flight.fetch_sub(1, Ordering::SeqCst);
                        consumed += 1;
                        handler.space.notify(usize::MAX);
                    } else {
                        std::thread::yield_now();
                    }
                }
            })
        };
        for _ in 0..EVENTS {
            let mut section = bus.begin_guaranteed_section();
            bus.dispatch(Event::Connected(Connected::builder().build()));
            assert_eq!(
                futures::executor::block_on(section.drain()),
                SectionDrain::Accepted
            );
        }
        consumer.join().expect("consumer thread");
        assert_eq!(handler.received.load(Ordering::SeqCst), EVENTS);
        assert_eq!(handler.dropped.load(Ordering::SeqCst), 0);
        assert_eq!(bus.captured_pending(), 0);
    }

    #[test]
    fn guaranteed_section_retries_channel_handler_until_accepted() {
        // The channel receiver is host-owned and cannot signal freed space,
        // so the producer timer-retries the drain. Partial delivery must not
        // duplicate: the raw counter accepts immediately and sees each event
        // exactly once while the channel catches up.
        use std::sync::atomic::AtomicUsize;

        struct Counter(Arc<AtomicUsize>);
        impl EventHandler for Counter {
            fn handle_event(&self, _: Arc<Event>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        const EVENTS: usize = 500;
        let bus = CoreEventBus::new();
        let (channel, receiver) = ChannelEventHandler::with_capacity(2);
        let seen = Arc::new(AtomicUsize::new(0));
        let _channel_subscription = bus.subscribe_handler(channel.clone());
        let _counter_subscription = bus.subscribe_handler(Arc::new(Counter(Arc::clone(&seen))));
        let consumer = std::thread::spawn(move || {
            let mut received = 0;
            while received < EVENTS {
                if receiver.try_recv().is_ok() {
                    received += 1;
                } else {
                    std::thread::yield_now();
                }
            }
        });
        for _ in 0..EVENTS {
            let mut section = bus.begin_guaranteed_section();
            bus.dispatch(Event::Connected(Connected::builder().build()));
            while futures::executor::block_on(section.drain()) == SectionDrain::Waiting {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        consumer.join().expect("consumer thread");
        assert_eq!(seen.load(Ordering::SeqCst), EVENTS);
        assert_eq!(channel.stats().enqueued, EVENTS as u64);
        assert_eq!(channel.stats().dropped_full, 0);
        assert_eq!(bus.captured_pending(), 0);
    }

    #[test]
    fn capture_state_is_released_when_the_bus_goes_idle() {
        let bus = CoreEventBus::new();
        let (channel, receiver) = ChannelEventHandler::with_capacity(1);
        let _subscription = bus.subscribe_handler(channel);
        let idle = bus.memory_stats();

        let mut seqs = Vec::new();
        for _ in 0..2 {
            // Fill the mailbox so the section's event is refused and
            // retained, then free a slot and drain it.
            bus.dispatch(Event::Connected(Connected::builder().build()));
            let mut section = bus.begin_guaranteed_section();
            let seq = bus
                .dispatch_captured_seq(Event::Connected(Connected::builder().build()))
                .expect("refused event retained");
            seqs.push(seq);
            assert_eq!(bus.captured_pending(), 1);
            receiver.try_recv().expect("mailbox slot frees");
            while futures::executor::block_on(section.drain()) == SectionDrain::Waiting {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            drop(section);
            receiver.try_recv().expect("retained event delivered");
            assert_eq!(bus.captured_pending(), 0);
            assert_eq!(
                bus.memory_stats().bytes,
                idle.bytes,
                "idle bus retains no capture storage"
            );
        }
        assert!(seqs[1] > seqs[0], "sequence stays monotonic: {seqs:?}");
    }

    #[test]
    fn guaranteed_capture_is_bounded_and_overflow_still_counts_as_dropped() {
        let bus = CoreEventBus::new();
        let (channel, receiver) = ChannelEventHandler::with_capacity(1);
        let _subscription = bus.subscribe_handler(channel.clone());
        let section = bus.begin_guaranteed_section();
        for _ in 0..MAX_CAPTURED_EVENTS + 10 {
            bus.dispatch(Event::Connected(Connected::builder().build()));
        }
        assert_eq!(bus.captured_pending(), MAX_CAPTURED_EVENTS);
        // One accepted, MAX_CAPTURED_EVENTS retained, the rest dropped and
        // counted: retention is a bound, not a second unbounded mailbox.
        assert_eq!(channel.stats().enqueued, 1);
        assert_eq!(channel.stats().dropped_full, 9);
        // The overflow is recorded against the section: even after the
        // retained queue drains (receiver gone), the outcome is Dropped,
        // so the producer withholds its acknowledgement.
        drop(receiver);
        let mut section = section;
        assert_eq!(
            futures::executor::block_on(section.drain()),
            SectionDrain::Dropped
        );
    }

    #[test]
    fn overflow_outcome_survives_a_newer_section() {
        // Section A overflows; section B opens and closes before A drains.
        // B must not prune A's overflow evidence: A still reports Dropped.
        let bus = CoreEventBus::new();
        let (channel, receiver) = ChannelEventHandler::with_capacity(1);
        let _subscription = bus.subscribe_handler(channel.clone());
        let mut section_a = bus.begin_guaranteed_section();
        for _ in 0..MAX_CAPTURED_EVENTS + 2 {
            bus.dispatch(Event::Connected(Connected::builder().build()));
        }
        let mut section_b = bus.begin_guaranteed_section();
        assert_eq!(section_b.completed_outcome(), Some(SectionDrain::Accepted));
        drop(receiver);
        assert_eq!(
            futures::executor::block_on(section_a.drain()),
            SectionDrain::Dropped
        );
        assert_eq!(
            futures::executor::block_on(section_b.drain()),
            SectionDrain::Accepted
        );
    }

    #[test]
    fn guaranteed_events_do_not_overtake_a_retained_event() {
        // Capacity 1: the second event is retained, a slot then frees, and
        // the third must queue behind the retained one instead of entering
        // the mailbox first.
        let bus = CoreEventBus::new();
        let (channel, receiver) = ChannelEventHandler::with_capacity(1);
        let _subscription = bus.subscribe_handler(channel.clone());
        bus.dispatch(Event::Connected(Connected::builder().build()));
        let mut section = bus.begin_guaranteed_section();
        bus.dispatch(Event::Disconnected(
            Disconnected::builder()
                .reason(crate::net::DisconnectReason::StreamEnded)
                .build(),
        ));
        assert_eq!(bus.captured_pending(), 1);
        assert_eq!(receiver.try_recv().unwrap().kind(), EventKind::Connected);
        bus.dispatch(Event::Connected(Connected::builder().build()));
        assert_eq!(bus.captured_pending(), 2);
        assert!(
            receiver.try_recv().is_err(),
            "newer event must not overtake the retained one"
        );
        assert_eq!(
            futures::executor::block_on(section.drain()),
            SectionDrain::Waiting
        );
        assert_eq!(receiver.try_recv().unwrap().kind(), EventKind::Disconnected);
        assert_eq!(
            futures::executor::block_on(section.drain()),
            SectionDrain::Accepted
        );
        assert_eq!(receiver.try_recv().unwrap().kind(), EventKind::Connected);
        assert_eq!(channel.stats().dropped_full, 0);
    }

    #[test]
    fn unsubscribing_releases_retained_events() {
        let bus = CoreEventBus::new();
        let (channel, _receiver) = ChannelEventHandler::with_capacity(1);
        let subscription = bus.subscribe_handler(channel.clone());
        bus.dispatch(Event::Connected(Connected::builder().build()));
        let mut section = bus.begin_guaranteed_section();
        bus.dispatch(Event::Connected(Connected::builder().build()));
        assert_eq!(bus.captured_pending(), 1);
        drop(subscription);
        assert_eq!(
            futures::executor::block_on(section.drain()),
            SectionDrain::Accepted
        );
        assert_eq!(bus.captured_pending(), 0);
        assert_eq!(channel.stats().dropped_full, 1);
    }

    #[test]
    fn drain_drops_retained_handler_outside_the_capture_lock() {
        use std::sync::Mutex;
        use std::sync::mpsc;
        use std::time::Duration;

        // The retained entry holds the last reference to this handler.
        struct RefusingOwner(Mutex<Option<Subscription>>);
        impl EventHandler for RefusingOwner {
            fn handle_event(&self, _: Arc<Event>) {}
            fn try_handle_event(&self, _: Arc<Event>) -> bool {
                false
            }
        }
        impl Drop for RefusingOwner {
            fn drop(&mut self) {
                self.0
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
            }
        }

        let bus = CoreEventBus::new();
        let owned = bus.subscribe_handler(ChannelEventHandler::new().0);
        let owner = Arc::new(RefusingOwner(Mutex::new(Some(owned))));
        let outer = bus.subscribe_handler(owner.clone());
        let mut section = bus.begin_guaranteed_section();
        bus.dispatch(Event::Connected(Connected::builder().build()));
        assert_eq!(bus.captured_pending(), 1);
        drop(outer);
        drop(owner);

        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let outcome = futures::executor::block_on(section.drain());
            let _ = done_tx.send(outcome);
        });
        assert_eq!(
            done_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("drain deadlocked dropping the retained handler"),
            SectionDrain::Accepted
        );
        assert_eq!(bus.captured_pending(), 0);
        assert!(!bus.has_handlers());
    }

    #[test]
    fn lossy_kinds_drop_instead_of_retaining_inside_a_section() {
        let bus = CoreEventBus::new();
        let (channel, _receiver) = ChannelEventHandler::with_capacity(1);
        let _subscription = bus.subscribe_handler(channel.clone());
        bus.dispatch(Event::Connected(Connected::builder().build()));
        let mut section = bus.begin_guaranteed_section();
        bus.dispatch(Event::Presence(
            PresenceUpdate::builder()
                .from(Jid::pn("15550001000"))
                .status(PresenceStatus::Available)
                .build(),
        ));
        assert_eq!(bus.captured_pending(), 0);
        assert_eq!(channel.stats().dropped_full, 1);
        assert_eq!(
            futures::executor::block_on(section.drain()),
            SectionDrain::Accepted
        );
    }

    #[test]
    fn identity_change_serializes_existing_fields_before_keys() {
        let event = IdentityChange::builder()
            .user(Jid::pn("15550001000"))
            .lid_user(Jid::lid("100000000000001"))
            .implicit(true)
            .previous_identity_key(crate::types::byte_roles::IdentityKeyBytes::from_bytes([11; 32]))
            .current_identity_key(crate::types::byte_roles::IdentityKeyBytes::from_bytes([22; 32]))
            .build();
        let ciborium::Value::Map(fields) = ciborium::Value::serialized(&event).unwrap() else {
            panic!("event must serialize as a struct");
        };
        let names: Vec<_> = fields
            .iter()
            .map(|(name, _)| name.as_text().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "user",
                "lid_user",
                "implicit",
                "previous_identity_key",
                "current_identity_key"
            ]
        );
    }
}

#[doc(hidden)]
pub mod app_state;
