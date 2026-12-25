//! Live writes own plaintext independently of the offline batch and reconnect reset.

use super::raw_pending::{MAX_PENDING_BYTES, PendingDelivery, RawPendingError, StanzaOrigin};
use crate::types::message::MessageInfo;
use std::sync::{Arc, Mutex};
use wacore::stats::HeapSize;

#[derive(thiserror::Error)]
pub(super) enum LiveRetentionError {
    #[error("{0}")]
    Pending(#[from] RawPendingError),
    #[error("invalid comment target key: {0}")]
    CommentTargetDecode(#[from] waproto::protobuf::DecodeError),
    #[error("pending receipt capacity exhausted")]
    ReceiptCapacityExhausted,
    #[error("live reservation overflow")]
    ReservationOverflow,
    #[error("live pending capacity exhausted")]
    PendingCapacityExhausted,
    #[error("live retention overflow")]
    RetentionOverflow,
    #[error("live delivery has a different reservation owner")]
    DifferentReservationOwner,
    #[error("live metadata overflow")]
    MetadataOverflow,
    #[error("live projection exceeds admission")]
    ProjectionExceedsAdmission,
}

impl std::fmt::Debug for LiveRetentionError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

// Vector growth and the fixed Arc allocation kept alive by a weak message
// reference are resident bookkeeping, even after its decoded fields drop.
const SLOT_BYTES: usize = 4
    * (size_of::<PendingDelivery>() + size_of::<RawRetained>() + size_of::<RetainedDelivery>())
    + size_of::<waproto::whatsapp::Message>()
    + size_of::<MessageInfo>()
    + size_of::<ReceiptScope>()
    + 2 * size_of::<usize>();
use wacore_binary::JidExt;

#[derive(Default)]
pub(super) struct LiveRetention {
    state: Arc<Mutex<State>>,
    budget: Arc<Mutex<Budget>>,
    #[cfg(test)]
    pub(super) pause_stage: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    pub(super) stage_ready: tokio::sync::Notify,
    #[cfg(test)]
    pub(super) forbid_access: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    stage_release: tokio::sync::Notify,
}
#[derive(Default)]
struct Budget {
    bytes: usize,
    admissions: usize,
}
pub(super) struct Charge {
    budget: Arc<Mutex<Budget>>,
    bytes: usize,
}
impl Drop for Charge {
    fn drop(&mut self) {
        let mut budget = lock(&self.budget);
        budget.bytes -= self.bytes;
        budget.admissions -= 1;
    }
}
#[derive(Default)]
struct State {
    reservations: Vec<Reservation>,
    receipts: Vec<RegisteredReceipt>,
}
struct RegisteredReceipt {
    arrival_addr: usize,
    scope: std::sync::Weak<ReceiptScope>,
}

struct Reservation {
    origin: StanzaOrigin,
    charge: Arc<Charge>,
    receiving: bool,
    single_slot: bool,
    entries: Vec<RetainedDelivery>,
    raw: Vec<RawRetained>,
}

struct RetainedDelivery {
    info: Arc<MessageInfo>,
    projection: bytes::Bytes,
    message: std::sync::Weak<waproto::whatsapp::Message>,
    ephemeral_expiration: Option<u32>,
    comment_target: Option<bytes::Bytes>,
    edit_origin: Option<wacore::types::message::MessageEditOrigin>,
    carrier: Option<(Option<u32>, bytes::Bytes)>,
    origin: Option<super::raw_pending::DeliveryOrigin>,
    retention: Arc<Charge>,
    receipt: Option<Arc<ReceiptScope>>,
    storage_sender: Option<Arc<str>>,
    consumer_claimed: bool,
    receipt_pending: bool,
}

impl Clone for RetainedDelivery {
    // Share the resident ownership copy across replay iterator transitions.
    #[inline(never)]
    fn clone(&self) -> Self {
        Self {
            info: Arc::clone(&self.info),
            projection: self.projection.clone(),
            message: self.message.clone(),
            ephemeral_expiration: self.ephemeral_expiration,
            comment_target: self.comment_target.clone(),
            edit_origin: self.edit_origin,
            carrier: self.carrier.clone(),
            origin: self.origin,
            retention: Arc::clone(&self.retention),
            receipt: self.receipt.clone(),
            storage_sender: self.storage_sender.clone(),
            consumer_claimed: self.consumer_claimed,
            receipt_pending: self.receipt_pending,
        }
    }
}

impl RetainedDelivery {
    #[inline(never)]
    fn new(
        item: &PendingDelivery,
        charge: &Arc<Charge>,
        message_size: usize,
        cache: &mut waproto::protobuf::SizeCache,
    ) -> Self {
        let mut encoded = Vec::with_capacity(message_size);
        waproto::codec::message_write_to(&item.message, cache, &mut encoded);
        debug_assert_eq!(encoded.len(), message_size);
        let projection = match &item.carrier {
            Some((_, original)) if original.as_ref() == encoded => original.clone(),
            _ => encoded.into(),
        };
        Self {
            info: Arc::clone(&item.info),
            projection,
            message: Arc::downgrade(&item.message),
            ephemeral_expiration: item.ephemeral_expiration,
            comment_target: item
                .comment_target
                .as_ref()
                .map(|key| waproto::codec::message_key_to_vec(key).into()),
            edit_origin: item.edit_origin,
            carrier: item.carrier.clone(),
            origin: item.origin,
            retention: Arc::clone(charge),
            receipt: item.receipt.clone(),
            storage_sender: item.storage_sender.clone(),
            consumer_claimed: item.consumer_claimed,
            receipt_pending: item.receipt_pending,
        }
    }

    #[inline(never)]
    fn materialize(&self) -> Result<PendingDelivery, LiveRetentionError> {
        let mut item = PendingDelivery::from_occurrence(
            super::raw_pending::Occurrence {
                producer: self.origin.map(|origin| origin.stanza),
                index: self.carrier.as_ref().and_then(|(index, _)| *index),
                edit_origin: self.edit_origin,
                original: self
                    .carrier
                    .as_ref()
                    .map_or_else(bytes::Bytes::new, |(_, bytes)| bytes.clone()),
                projection: self.projection.clone(),
            },
            self.origin.map_or(0, |origin| origin.position),
            &self.info,
            self.message.upgrade(),
            self.receipt.clone(),
        )?;
        item.item.ephemeral_expiration = self.ephemeral_expiration;
        item.item.comment_target = self
            .comment_target
            .as_ref()
            .map(|bytes| waproto::codec::message_key_decode(bytes))
            .transpose()?
            .map(Box::new);
        item.carrier = self.carrier.clone();
        item.origin = self.origin;
        item.retention = Some(Arc::clone(&self.retention));
        item.storage_sender = self.storage_sender.clone();
        item.consumer_claimed = self.consumer_claimed;
        item.receipt_pending = self.receipt_pending;
        Ok(item)
    }

    fn retained_wire_bytes(&self) -> usize {
        self.projection
            .len()
            .saturating_add(self.carrier.as_ref().map_or(0, |(_, bytes)| bytes.len()))
            .saturating_add(self.comment_target.as_ref().map_or(0, |bytes| bytes.len()))
    }
}
#[derive(Clone)]
pub(super) struct RawRetained {
    pub info: Arc<MessageInfo>,
    pub origin: super::raw_pending::DeliveryOrigin,
    pub plaintext: bytes::Bytes,
    pub enc_type: &'static str,
    pub padding_version: u8,
    pub charge: Arc<Charge>,
}
pub(super) struct Admission {
    state: Arc<Mutex<State>>,
    origin: StanzaOrigin,
}
#[inline(never)]
fn lock<T>(state: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    state.lock().unwrap_or_else(|poison| poison.into_inner())
}
fn remove(state: &mut State, index: usize) {
    state.reservations.remove(index);
}
impl Drop for Admission {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        if let Some(index) = state
            .reservations
            .iter()
            .position(|entry| entry.origin == self.origin)
        {
            state.reservations[index].receiving = false;
            if state.reservations[index].entries.is_empty()
                && state.reservations[index].raw.is_empty()
            {
                remove(&mut state, index);
            }
        }
    }
}
impl Admission {
    pub fn attach_receipts(&self, producer: &ReceiptProducer) {
        // A receiving reservation cannot retire before this guard drops.
        // It owns the charge; the guard needs no second strong reference.
        let charge = lock(&self.state)
            .reservations
            .iter()
            .find(|reservation| reservation.origin == self.origin)
            .map(|reservation| Arc::downgrade(&reservation.charge))
            .expect("active admission owns its reservation");
        lock(&producer.0.state).charge = charge;
    }
}

/// One stanza ack's lifecycle. `Sent` and `Failed` are terminal and
/// absorbing: a failure recorded after the ack was claimed cannot un-send
/// it, and a failed stanza never becomes ackable again, so neither state
/// needs to remember whether the producer had finished or a request had
/// been recorded. The remaining phases keep exactly the two facts the
/// claim gate reads, which makes a sent-but-open or sent-but-unrequested
/// ack unrepresentable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ReceiptPhase {
    /// Producer still running, no ack requested yet.
    #[default]
    Open,
    /// Producer still running, ack already requested.
    OpenRequested,
    /// Producer finished, no ack requested yet.
    Closed,
    /// Producer finished and ack requested; only an uncommitted sibling
    /// (`pending`) can still block the claim.
    ClosedRequested,
    /// Ack claimed by exactly one caller to send.
    Sent,
    /// Ack permanently withheld so the stanza is redelivered.
    Failed,
}
impl ReceiptPhase {
    fn request(self) -> Self {
        match self {
            Self::Open => Self::OpenRequested,
            Self::Closed => Self::ClosedRequested,
            other => other,
        }
    }
    fn close(self) -> Self {
        match self {
            Self::Open => Self::Closed,
            Self::OpenRequested => Self::ClosedRequested,
            other => other,
        }
    }
    /// A producer dropped before finishing fails the stanza; one dropped
    /// after finishing (or after a terminal outcome) changes nothing.
    fn abandon(self) -> Self {
        match self {
            Self::Open | Self::OpenRequested => Self::Failed,
            other => other,
        }
    }
    fn fail(self) -> Self {
        match self {
            Self::Sent => Self::Sent,
            _ => Self::Failed,
        }
    }
}

#[derive(Default)]
struct ReceiptState {
    phase: ReceiptPhase,
    // Consumer deliveries of this stanza whose commit has not landed. A
    // protocol-only sibling (rejected edit, SKDM) may request the stanza's
    // ack, but the ack covers the whole stanza: it stays blocked until
    // every counted delivery commits, or a crash between ack and commit
    // loses a valid sibling the server will never redeliver.
    pending: usize,
    // A queued replay may use an older producer origin with this arrival's
    // metadata. Capture its admission in the delivery before the producer
    // releases it; a receipt scope alone does not own resident payload data.
    charge: std::sync::Weak<Charge>,
}
pub(super) struct ReceiptScope {
    _arrival: std::sync::Weak<MessageInfo>,
    state: Mutex<ReceiptState>,
}
impl ReceiptScope {
    /// A partial stanza may publish its successful prefix, but that delivery
    /// must never authorize an ACK for payloads still awaiting redelivery.
    pub fn withheld(info: &Arc<MessageInfo>) -> Arc<Self> {
        Arc::new(Self {
            _arrival: Arc::downgrade(info),
            state: Mutex::new(ReceiptState {
                phase: ReceiptPhase::Failed,
                ..Default::default()
            }),
        })
    }

    pub fn admission(&self) -> Option<Arc<Charge>> {
        lock(&self.state).charge.upgrade()
    }
    /// Claim the stanza's ack for the caller to send now, if every gate
    /// has cleared: producer finished, a request recorded, no failed or
    /// still-uncommitted sibling, and not already sent.
    fn claim_send(state: &mut ReceiptState) -> bool {
        if state.phase != ReceiptPhase::ClosedRequested || state.pending > 0 {
            return false;
        }
        state.phase = ReceiptPhase::Sent;
        true
    }

    /// Record an ack request that carries no consumer delivery of its own.
    /// Returns whether the caller must still wait (producer open, sibling
    /// uncommitted, failed, or already sent); `false` means send now.
    pub fn defer(&self) -> bool {
        let mut state = lock(&self.state);
        state.phase = state.phase.request();
        !Self::claim_send(&mut state)
    }

    pub fn is_failed(&self) -> bool {
        lock(&self.state).phase == ReceiptPhase::Failed
    }

    pub fn delivery_started(&self) {
        lock(&self.state).pending += 1;
    }

    /// A counted delivery committed. `acknowledge` records its ack
    /// request; either way releasing the last pending count may unblock
    /// an earlier protocol-only request. Returns send-now.
    pub fn delivery_committed(&self, acknowledge: bool) -> bool {
        let mut state = lock(&self.state);
        state.pending = state.pending.saturating_sub(1);
        if acknowledge {
            state.phase = state.phase.request();
        }
        Self::claim_send(&mut state)
    }

    /// A counted delivery merged into an identical queued entry, which
    /// still holds its own count; only this duplicate's count releases.
    pub fn delivery_merged(&self) {
        let mut state = lock(&self.state);
        state.pending = state.pending.saturating_sub(1);
    }

    /// A counted delivery was dropped uncommitted (teardown); its stanza
    /// must stay unacked for redelivery.
    pub fn delivery_dropped(&self) {
        let mut state = lock(&self.state);
        state.pending = state.pending.saturating_sub(1);
        state.phase = state.phase.fail();
    }
}
// The active producer owns its receipt envelope. Detached/resident delivery
// scopes keep only a weak arrival identity, so they cannot retain an uncharged
// metadata graph after the last corresponding delivery is released.
pub(super) struct ReceiptProducer(Arc<ReceiptScope>, Arc<MessageInfo>);
impl ReceiptProducer {
    pub fn info(&self) -> &Arc<MessageInfo> {
        &self.1
    }
    pub fn finish(&self) -> bool {
        let mut state = lock(&self.0.state);
        state.phase = state.phase.close();
        ReceiptScope::claim_send(&mut state)
    }
}
impl Drop for ReceiptProducer {
    fn drop(&mut self) {
        let mut state = lock(&self.0.state);
        state.phase = state.phase.abandon();
    }
}
impl LiveRetention {
    pub fn reclaim_idle_capacity(&self) {
        // Keep amortized burst capacity on the receive path. Idle boundaries
        // may release empty storage, but never an active or replayable delivery.
        let mut state = lock(&self.state);
        if state.reservations.is_empty() {
            state.reservations = Vec::new();
        }
        state
            .receipts
            .retain(|entry| entry.scope.strong_count() != 0);
        if state.receipts.is_empty() {
            state.receipts = Vec::new();
        }
    }

    #[inline(never)]
    pub fn has_owned_for_message(&self, info: &MessageInfo) -> bool {
        let state = lock(&self.state);
        state.reservations.iter().any(|reservation| {
            reservation
                .raw
                .iter()
                .any(|entry| same_message(&entry.info, info))
                || reservation
                    .entries
                    .iter()
                    .any(|entry| same_message(&entry.info, info))
        })
    }

    #[inline(never)]
    pub fn encoded_projection(&self, item: &PendingDelivery) -> Option<bytes::Bytes> {
        let state = lock(&self.state);
        for reservation in &state.reservations {
            for entry in &reservation.entries {
                if entry.message.as_ptr() == Arc::as_ptr(&item.message) {
                    return Some(entry.projection.clone());
                }
            }
        }
        None
    }
    #[cfg(test)]
    fn assert_access_allowed(&self) {
        assert!(
            !self
                .forbid_access
                .load(std::sync::atomic::Ordering::Relaxed),
            "durability-disabled processing must not access live retention"
        );
    }
    pub fn begin_receipts(
        &self,
        info: &Arc<MessageInfo>,
    ) -> Result<ReceiptProducer, LiveRetentionError> {
        let mut state = lock(&self.state);
        state
            .receipts
            .retain(|entry| entry.scope.strong_count() != 0);
        if state.receipts.len() >= 400 {
            return Err(LiveRetentionError::ReceiptCapacityExhausted);
        }
        let original = state
            .reservations
            .iter()
            .flat_map(|entry| &entry.raw)
            .find(|raw| same_message(&raw.info, info))
            .map_or(info, |raw| &raw.info);
        let original = Arc::clone(original);
        let scope = Arc::new(ReceiptScope {
            _arrival: Arc::downgrade(info),
            state: Mutex::new(ReceiptState::default()),
        });
        state.receipts.push(RegisteredReceipt {
            arrival_addr: Arc::as_ptr(info).addr(),
            scope: Arc::downgrade(&scope),
        });
        Ok(ReceiptProducer(scope, original))
    }
    pub fn receipt_for(&self, info: &Arc<MessageInfo>) -> Option<Arc<ReceiptScope>> {
        #[cfg(test)]
        self.assert_access_allowed();
        let arrival_addr = Arc::as_ptr(info).addr();
        // A live scope holds a weak arrival reference, so the address
        // cannot be reused while that entry can still be upgraded.
        lock(&self.state)
            .receipts
            .iter()
            .filter(|entry| entry.arrival_addr == arrival_addr)
            .find_map(|entry| entry.scope.upgrade())
    }
    pub fn fail_receipt(&self, info: &Arc<MessageInfo>) {
        if let Some(scope) = self.receipt_for(info) {
            let mut state = lock(&scope.state);
            state.phase = state.phase.fail();
        }
    }
    pub fn defer_receipt(&self, info: &Arc<MessageInfo>) -> bool {
        self.receipt_for(info).is_some_and(|scope| scope.defer())
    }
    #[cfg(test)]
    pub fn reserve(
        &self,
        origin: StanzaOrigin,
        wire_bytes: usize,
        slots: usize,
    ) -> Result<Admission, LiveRetentionError> {
        self.reserve_sized(origin, wire_bytes, slots, 0)
    }

    #[inline(never)]
    pub fn reserve_with_info(
        &self,
        origin: StanzaOrigin,
        wire_bytes: usize,
        slots: usize,
        info: &MessageInfo,
    ) -> Result<Admission, LiveRetentionError> {
        self.reserve_sized(origin, wire_bytes, slots, info_bytes(info))
    }

    fn reserve_sized(
        &self,
        origin: StanzaOrigin,
        wire_bytes: usize,
        slots: usize,
        metadata: usize,
    ) -> Result<Admission, LiveRetentionError> {
        // Canonical encoding may expand packed scalar fields to unpacked tags.
        // Message's repeated scalar tags occupy at most two bytes, so a one-byte
        // value can expand to three bytes. Reserve carrier + that projection
        // before decrypt; this remains separate from transient decoded heap.
        let bytes = wire_bytes
            .checked_mul(4)
            .and_then(|bytes| {
                slots
                    .checked_mul(SLOT_BYTES)
                    .and_then(|metadata| bytes.checked_add(metadata))
            })
            .and_then(|bytes| bytes.checked_add(size_of::<Reservation>()))
            .and_then(|bytes| bytes.checked_add(metadata))
            .ok_or(LiveRetentionError::ReservationOverflow)?;
        let charge = self.charge(bytes)?;
        let mut state = lock(&self.state);
        state.reservations.push(Reservation {
            origin,
            charge,
            receiving: true,
            single_slot: slots == 1,
            entries: Vec::new(),
            raw: Vec::new(),
        });
        Ok(Admission {
            state: Arc::clone(&self.state),
            origin,
        })
    }
    fn charge(&self, bytes: usize) -> Result<Arc<Charge>, LiveRetentionError> {
        let mut budget = lock(&self.budget);
        if !budget
            .bytes
            .checked_add(bytes)
            .is_some_and(|total| total <= MAX_PENDING_BYTES)
            || budget.admissions >= 400
        {
            return Err(LiveRetentionError::PendingCapacityExhausted);
        }
        budget.bytes += bytes;
        budget.admissions += 1;
        Ok(Arc::new(Charge {
            budget: Arc::clone(&self.budget),
            bytes,
        }))
    }
    // Capture the producer reservation once, before receipt fallback can attach
    // the current arrival's charge to a replay from a different producer.
    #[inline(never)]
    pub fn prepare_delivery(
        &self,
        item: &mut PendingDelivery,
        draining: bool,
    ) -> Result<Option<usize>, LiveRetentionError> {
        if item.receipt.is_none() {
            item.receipt = self.receipt_for(&item.info);
        }
        let origin_charge = self.charge_for_origin(item.origin);
        let admitted_origin = origin_charge.is_some();
        if item.retention.is_none() {
            item.retention =
                origin_charge.or_else(|| item.receipt.as_ref().and_then(|scope| scope.admission()));
        }
        // Count before retaining so the retained copy carries the flag its
        // replay releases; a refused admission releases the count here.
        if !item.receipt_pending
            && let Some(scope) = &item.receipt
        {
            scope.delivery_started();
            item.receipt_pending = true;
        }
        if !draining || admitted_origin {
            return self.retain(item).map(Some).inspect_err(|_| {
                if item.receipt_pending
                    && let Some(scope) = &item.receipt
                {
                    scope.delivery_merged();
                    item.receipt_pending = false;
                }
            });
        }
        Ok(None)
    }

    pub fn retain(&self, item: &mut PendingDelivery) -> Result<usize, LiveRetentionError> {
        let mut cache = waproto::protobuf::SizeCache::new();
        let message_size = waproto::codec::message_compute_size(&item.message, &mut cache);
        waproto::protobuf::checked_encode_size(message_size as u32)
            .unwrap_or_else(|_| waproto::protobuf::encode_size_overflow());
        let wire_bytes = item.wire_bytes_with_message_size(message_size);
        let retained_bytes = wire_bytes
            .checked_add(
                item.comment_target
                    .as_ref()
                    .map_or(0, |key| waproto::codec::message_key_encoded_len(key)),
            )
            .ok_or(LiveRetentionError::RetentionOverflow)?;
        let mut state = lock(&self.state);
        // Legacy replay has no producer origin. Reuse its existing charge
        // instead of adding another reservation on each failed alias retry.
        if let Some(reservation) = state.reservations.iter().find(|reservation| {
            item.origin
                .is_none_or(|origin| reservation.origin == origin.stanza)
                && reservation
                    .entries
                    .iter()
                    .any(|entry| same_entry(entry, item))
        }) {
            if !item
                .retention
                .as_ref()
                .is_none_or(|charge| Arc::ptr_eq(charge, &reservation.charge))
            {
                return Err(LiveRetentionError::DifferentReservationOwner);
            }
            item.retention = Some(Arc::clone(&reservation.charge));
            return Ok(wire_bytes);
        }
        let index = item.origin.and_then(|origin| {
            state
                .reservations
                .iter()
                .position(|entry| entry.origin == origin.stanza)
        });
        let index = match index {
            Some(index) => index,
            None => {
                // Direct replay/test entry points have no classified admission.
                // Replays already have a durable row; first-receipt production
                // entries use the reservation made before Signal decryption.
                let bytes = retained_bytes
                    .checked_add(info_bytes(&item.info))
                    .and_then(|bytes| bytes.checked_add(SLOT_BYTES + size_of::<Reservation>()))
                    .ok_or(LiveRetentionError::RetentionOverflow)?;
                let charge = match item.retention.as_ref() {
                    Some(charge) => Arc::clone(charge),
                    None => self.charge(bytes)?,
                };
                state.reservations.push(Reservation {
                    origin: item
                        .origin
                        .map_or_else(StanzaOrigin::new, |origin| origin.stanza),
                    charge,
                    receiving: false,
                    single_slot: false,
                    entries: Vec::new(),
                    raw: Vec::new(),
                });
                state.reservations.len() - 1
            }
        };
        let reservation = &mut state.reservations[index];
        if let Some(charge) = &item.retention
            && !Arc::ptr_eq(charge, &reservation.charge)
        {
            return Err(LiveRetentionError::DifferentReservationOwner);
        }
        // Storage workers and replay clones keep the reservation charged until
        // their final owner drops, even after the in-memory entry is removed.
        item.retention = Some(Arc::clone(&reservation.charge));
        if reservation
            .entries
            .iter()
            .any(|entry| same_entry(entry, item))
        {
            return Ok(wire_bytes);
        }
        let used = reservation
            .entries
            .iter()
            .map(RetainedDelivery::retained_wire_bytes)
            .sum::<usize>();
        let remaining_raw = reservation
            .raw
            .iter()
            .filter(|raw| Some(raw.origin) != item.origin);
        let raw_bytes = remaining_raw
            .clone()
            .map(|raw| raw.plaintext.len())
            .sum::<usize>();
        let slots = reservation.entries.len() + remaining_raw.clone().count() + 1;
        let mut metadata = info_bytes(&item.info);
        let mut seen: Vec<&Arc<MessageInfo>> = Vec::new();
        for info in reservation
            .entries
            .iter()
            .map(|entry| &entry.info)
            .chain(remaining_raw.map(|raw| &raw.info))
        {
            if !Arc::ptr_eq(info, &item.info)
                && !seen.iter().any(|previous| Arc::ptr_eq(previous, info))
            {
                metadata = metadata
                    .checked_add(info_bytes(info))
                    .ok_or(LiveRetentionError::MetadataOverflow)?;
                seen.push(info);
            }
        }
        drop(seen);
        if !used
            .checked_add(retained_bytes)
            .and_then(|bytes| bytes.checked_add(raw_bytes))
            .and_then(|bytes| bytes.checked_add(metadata))
            .and_then(|bytes| {
                slots
                    .checked_mul(SLOT_BYTES)
                    .and_then(|slots| bytes.checked_add(slots))
            })
            .and_then(|bytes| bytes.checked_add(size_of::<Reservation>()))
            .is_some_and(|bytes| bytes <= reservation.charge.bytes)
        {
            return Err(LiveRetentionError::ProjectionExceedsAdmission);
        }
        reservation
            .raw
            .retain(|raw| Some(raw.origin) != item.origin);
        if reservation.single_slot && reservation.entries.capacity() == 0 {
            reservation.entries.reserve_exact(1);
        }
        reservation.entries.push(RetainedDelivery::new(
            item,
            &reservation.charge,
            message_size,
            &mut cache,
        ));
        Ok(wire_bytes)
    }
    #[cfg(test)]
    pub fn occupy_remaining_for_tests(&self) -> Arc<Charge> {
        let bytes = MAX_PENDING_BYTES - lock(&self.budget).bytes;
        self.charge(bytes).unwrap()
    }
    #[cfg(test)]
    pub async fn pause_after_stage(&self) {
        if self.pause_stage.load(std::sync::atomic::Ordering::Acquire) {
            self.stage_ready.notify_one();
            self.stage_release.notified().await;
        }
    }
    #[cfg(test)]
    pub fn release_stage_for_tests(&self) {
        self.pause_stage
            .store(false, std::sync::atomic::Ordering::Release);
        self.stage_release.notify_one();
    }
    #[cfg(test)]
    pub fn stage(
        &self,
        info: &Arc<MessageInfo>,
        producer: StanzaOrigin,
        slot: (usize, &'static str, u8),
        plaintext: &[u8],
    ) {
        self.stage_owned(
            info,
            producer,
            slot,
            bytes::Bytes::copy_from_slice(plaintext),
        );
    }

    pub fn stage_owned(
        &self,
        info: &Arc<MessageInfo>,
        producer: StanzaOrigin,
        slot: (usize, &'static str, u8),
        plaintext: bytes::Bytes,
    ) {
        #[cfg(test)]
        self.assert_access_allowed();
        let mut state = lock(&self.state);
        let Some(reservation) = state
            .reservations
            .iter_mut()
            .find(|entry| entry.origin == producer)
        else {
            // Direct test/bench decrypt entry points do not mutate a classified
            // live admission. Production has already reserved this plaintext.
            return;
        };
        let origin = super::raw_pending::DeliveryOrigin {
            stanza: producer,
            position: slot.0,
        };
        if reservation.raw.iter().any(|raw| raw.origin == origin) {
            return;
        }
        if reservation.single_slot && reservation.raw.capacity() == 0 {
            reservation.raw.reserve_exact(1);
        }
        reservation.raw.push(RawRetained {
            info: Arc::clone(info),
            origin,
            plaintext,
            enc_type: slot.1,
            padding_version: slot.2,
            charge: Arc::clone(&reservation.charge),
        });
    }
    pub fn finish_raw(&self, origin: super::raw_pending::DeliveryOrigin) {
        #[cfg(test)]
        self.assert_access_allowed();
        let mut state = lock(&self.state);
        for index in (0..state.reservations.len()).rev() {
            let reservation = &mut state.reservations[index];
            reservation.raw.retain(|raw| raw.origin != origin);
            if !reservation.receiving
                && reservation.raw.is_empty()
                && reservation.entries.is_empty()
            {
                remove(&mut state, index);
            }
        }
    }
    #[inline(never)]
    pub fn has_raw_for_message(&self, info: &MessageInfo) -> bool {
        lock(&self.state).reservations.iter().any(|reservation| {
            reservation
                .raw
                .iter()
                .any(|entry| same_message(&entry.info, info))
        })
    }
    #[inline(never)]
    pub fn has_raw_origin(&self, origin: super::raw_pending::DeliveryOrigin) -> bool {
        lock(&self.state)
            .reservations
            .iter()
            .any(|reservation| reservation.raw.iter().any(|entry| entry.origin == origin))
    }
    #[inline(never)]
    pub fn raw_for_message(&self, info: &MessageInfo) -> Vec<RawRetained> {
        lock(&self.state)
            .reservations
            .iter()
            .flat_map(|reservation| &reservation.raw)
            .filter(|entry| same_message(&entry.info, info))
            .cloned()
            .collect()
    }
    #[inline(never)]
    pub fn for_message(
        &self,
        info: &MessageInfo,
    ) -> Result<Vec<PendingDelivery>, LiveRetentionError> {
        #[cfg(test)]
        self.assert_access_allowed();
        let mut entries = Vec::new();
        {
            let state = lock(&self.state);
            for reservation in &state.reservations {
                for entry in &reservation.entries {
                    if same_message(&entry.info, info) {
                        entries.push(entry.clone());
                    }
                }
            }
        }
        let mut deliveries = Vec::with_capacity(entries.len());
        for entry in entries {
            deliveries.push(entry.materialize()?);
        }
        Ok(deliveries)
    }
    #[inline(never)]
    pub fn charge_for_origin(
        &self,
        origin: Option<super::raw_pending::DeliveryOrigin>,
    ) -> Option<Arc<Charge>> {
        let origin = origin?;
        lock(&self.state)
            .reservations
            .iter()
            .find(|reservation| reservation.origin == origin.stanza)
            .map(|reservation| Arc::clone(&reservation.charge))
    }

    pub fn published(&self, items: &[PendingDelivery]) {
        for reservation in &mut lock(&self.state).reservations {
            for entry in &mut reservation.entries {
                if items.iter().any(|item| same_entry(entry, item)) {
                    entry.consumer_claimed = true;
                }
            }
        }
    }

    pub fn stored(&self, items: &[PendingDelivery]) {
        lock(&self.state).reservations.retain_mut(|reservation| {
            reservation
                .entries
                .retain(|entry| !items.iter().any(|item| same_entry(entry, item)));
            // A replay queued during drain may still own its raw slot. Only
            // release that exact slot after storage succeeded; detached workers
            // retain the same charge through their delivery's storage lease.
            reservation
                .raw
                .retain(|raw| !items.iter().any(|item| item.origin == Some(raw.origin)));
            reservation.receiving || !reservation.entries.is_empty() || !reservation.raw.is_empty()
        });
    }
}
#[inline(never)]
fn info_bytes(info: &MessageInfo) -> usize {
    size_of::<MessageInfo>() + 2 * size_of::<usize>() + info.heap_bytes()
}
#[inline(never)]
fn same_message(first: &MessageInfo, second: &MessageInfo) -> bool {
    first.id == second.id
        && first.source.chat == second.source.chat
        && if first.source.chat.is_group() {
            first.source.sender.user == second.source.sender.user
                && first.source.sender.server == second.source.sender.server
                && first.source.sender.integrator == second.source.sender.integrator
        } else {
            first.source.sender == second.source.sender
        }
}

#[inline]
fn same_entry(first: &RetainedDelivery, second: &PendingDelivery) -> bool {
    Arc::ptr_eq(&first.info, &second.info) && same_entry_details(first, second)
}

#[inline(never)]
fn same_entry_details(first: &RetainedDelivery, second: &PendingDelivery) -> bool {
    first.origin == second.origin
        && first.storage_sender == second.storage_sender
        && match (&first.carrier, &second.carrier) {
            (None, None) => true,
            (Some((first_index, first_bytes)), Some((second_index, second_bytes))) => {
                first_index == second_index
                    && (first_bytes.len() == second_bytes.len()
                        && first_bytes.as_ptr() == second_bytes.as_ptr()
                        || first_bytes == second_bytes)
            }
            _ => false,
        }
        && (first.message.as_ptr() == Arc::as_ptr(&second.message)
            || second.retention.as_ref().is_some_and(|charge| {
                Arc::ptr_eq(&first.retention, charge)
                    && first.projection.len()
                        == waproto::codec::message_encoded_len(&second.message)
                    && first.projection.as_ref() == waproto::codec::message_to_vec(&second.message)
            }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_lookup_uses_arrival_identity_and_skips_retired_matches() {
        let retention = LiveRetention::default();
        let info = Arc::new(MessageInfo::default());
        let different_arrival = Arc::new(MessageInfo::default());
        let first = retention.begin_receipts(&info).unwrap();
        let second = retention.begin_receipts(&info).unwrap();

        assert!(retention.receipt_for(&different_arrival).is_none());
        assert!(Arc::ptr_eq(
            &retention.receipt_for(&info).unwrap(),
            &first.0
        ));
        drop(first);
        assert!(Arc::ptr_eq(
            &retention.receipt_for(&info).unwrap(),
            &second.0
        ));
    }

    #[test]
    fn idle_reclamation_releases_completed_burst_metadata() {
        let retention = LiveRetention::default();
        let info = Arc::new(MessageInfo::default());
        let admissions: Vec<_> = (0..256)
            .map(|_| {
                retention
                    .reserve_with_info(StanzaOrigin::new(), 0, 0, &info)
                    .unwrap()
            })
            .collect();
        let receipt = retention.begin_receipts(&info).unwrap();
        drop(admissions);
        drop(receipt);
        assert!(lock(&retention.state).reservations.capacity() >= 256);
        retention.reclaim_idle_capacity();
        let state = lock(&retention.state);
        assert_eq!(state.reservations.capacity(), 0);
        assert_eq!(state.receipts.capacity(), 0);
        assert_eq!(lock(&retention.budget).bytes, 0);
    }

    #[test]
    fn idle_reclamation_preserves_active_and_replayable_deliveries() {
        let retention = LiveRetention::default();
        let info = Arc::new(MessageInfo::default());
        let producer = StanzaOrigin::new();
        let admission = retention
            .reserve_with_info(producer, 1024, 1, &info)
            .unwrap();
        let receipt = retention.begin_receipts(&info).unwrap();
        retention.reclaim_idle_capacity();
        assert_eq!(lock(&retention.state).reservations.len(), 1);
        assert_eq!(lock(&retention.state).receipts.len(), 1);
        retention.stage(&info, producer, (0, "msg", 3), b"pending");
        drop(admission);
        retention.reclaim_idle_capacity();
        let raw = retention.raw_for_message(&info);
        assert_eq!(raw.len(), 1);
        assert_eq!(raw[0].plaintext.as_ref(), b"pending");
        assert!(lock(&retention.budget).bytes > 0);
        drop(receipt);
    }

    #[test]
    fn raw_pending_projection_preserves_other_slots_backing_budget() {
        let retention = LiveRetention::default();
        let info = Arc::new(MessageInfo::default());
        let producer = StanzaOrigin::new();
        let admission = retention
            .reserve_with_info(producer, 1024, 2, &info)
            .unwrap();
        let plaintext = vec![0; 512];
        retention.stage(&info, producer, (0, "msg", 3), &plaintext);
        retention.stage(&info, producer, (1, "msg", 3), &plaintext);
        let origin = super::super::raw_pending::DeliveryOrigin {
            stanza: producer,
            position: 0,
        };
        let make_item = |length| {
            let mut message = waproto::whatsapp::Message::default();
            message.conversation = Some("a".repeat(length));
            let mut item = PendingDelivery::from(
                wacore::types::events::InboundMessage::builder()
                    .info(Arc::clone(&info))
                    .message(Arc::new(message))
                    .build(),
            );
            item.carrier = Some((Some(0), bytes::Bytes::copy_from_slice(&plaintext)));
            item.origin = Some(origin);
            item.retention = retention.charge_for_origin(Some(origin));
            item
        };
        let mut oversized = make_item(3072);
        assert!(retention.retain(&mut oversized).is_err());
        assert_eq!(retention.raw_for_message(&info).len(), 2);
        assert!(retention.for_message(&info).unwrap().is_empty());
        let mut exact = make_item(3069);
        assert_eq!(exact.retained_wire_bytes() + plaintext.len(), 4096);
        retention.retain(&mut exact).unwrap();
        assert_eq!(retention.raw_for_message(&info).len(), 1);
        assert_eq!(retention.for_message(&info).unwrap().len(), 1);
        drop(admission);
    }

    #[test]
    fn raw_pending_admission_counts_shared_envelope_metadata_once() {
        let retention = LiveRetention::default();
        let mut info = MessageInfo {
            bcl_participants: vec!["100@lid".parse().unwrap(); 1024],
            ..Default::default()
        };
        let bare = retention.reserve(StanzaOrigin::new(), 1024, 3).unwrap();
        let backing = lock(&retention.budget).bytes;
        drop(bare);
        let admission = retention
            .reserve_with_info(StanzaOrigin::new(), 1024, 3, &info)
            .unwrap();
        assert_eq!(lock(&retention.budget).bytes, backing + info_bytes(&info));
        drop(admission);
        info.bcl_participants = vec![
            "100@lid".parse().unwrap();
            MAX_PENDING_BYTES / size_of::<wacore_binary::Jid>() + 1
        ];
        assert!(
            retention
                .reserve_with_info(StanzaOrigin::new(), 1, 1, &info)
                .is_err()
        );
        assert!(lock(&retention.state).reservations.is_empty());
        assert_eq!(lock(&retention.budget).bytes, 0);
    }

    #[test]
    fn raw_pending_resident_projection_does_not_keep_decoded_graph_alive() {
        let retention = LiveRetention::default();
        let info = Arc::new(MessageInfo::default());
        let mut context = waproto::whatsapp::ContextInfo::default();
        context.mentioned_jid = vec![String::new(); 8192];
        let mut text = waproto::whatsapp::message::ExtendedTextMessage::default();
        text.context_info = waproto::protobuf::MessageField::some(context);
        let mut message = waproto::whatsapp::Message::default();
        message.extended_text_message = waproto::protobuf::MessageField::some(text);
        let mut target = waproto::whatsapp::MessageKey::default();
        target.id = Some("RETAINED_PARENT".into());
        let mut item = PendingDelivery::from(
            wacore::types::events::InboundMessage::builder()
                .info(Arc::clone(&info))
                .message(Arc::new(message))
                .ephemeral_expiration(3600)
                .comment_target(Box::new(target))
                .edit_origin(wacore::types::message::MessageEditOrigin::SecretValidated)
                .build(),
        );
        let weak = Arc::downgrade(&item.message);
        retention.retain(&mut item).unwrap();
        assert_eq!(
            Arc::strong_count(&item.message),
            1,
            "resident retention must not own the decoded graph"
        );
        drop(item);
        assert!(weak.upgrade().is_none());
        let recovered = retention.for_message(&info).unwrap();
        assert_eq!(recovered[0].ephemeral_expiration, Some(3600));
        assert_eq!(
            recovered[0].edit_origin,
            Some(wacore::types::message::MessageEditOrigin::SecretValidated)
        );
        assert_eq!(
            recovered[0].comment_target.as_ref().unwrap().id.as_deref(),
            Some("RETAINED_PARENT")
        );
        assert_eq!(
            recovered[0]
                .message
                .extended_text_message
                .as_option()
                .unwrap()
                .context_info
                .as_option()
                .unwrap()
                .mentioned_jid
                .len(),
            8192
        );
        retention.published(&recovered);
        drop(recovered);
        let recovered = retention.for_message(&info).unwrap();
        assert!(
            recovered[0].consumer_claimed,
            "rehydration must preserve completed publication"
        );
        retention.stored(&recovered);
        drop(recovered);
        assert!(lock(&retention.state).reservations.is_empty());
        assert_eq!(lock(&retention.budget).bytes, 0);
    }

    #[test]
    fn raw_pending_legacy_alias_retry_reuses_its_reservation() {
        let retention = LiveRetention::default();
        let mut item = PendingDelivery::from(
            wacore::types::events::InboundMessage::builder()
                .info(Arc::new(MessageInfo::default()))
                .message(Arc::new(waproto::whatsapp::Message::default()))
                .build(),
        );
        for _ in 0..500 {
            retention.retain(&mut item).unwrap();
        }
        assert_eq!(lock(&retention.state).reservations.len(), 1);
        assert_eq!(lock(&retention.budget).admissions, 1);
        retention.stored(std::slice::from_ref(&item));
        assert!(lock(&retention.state).reservations.is_empty());
    }

    #[test]
    fn raw_pending_legacy_shared_projection_keeps_distinct_carriers() {
        let retention = LiveRetention::default();
        let mut first = PendingDelivery::from(
            wacore::types::events::InboundMessage::builder()
                .info(Arc::new(MessageInfo::default()))
                .message(Arc::new(waproto::whatsapp::Message::default()))
                .build(),
        );
        first.carrier = Some((None, bytes::Bytes::from_static(b"first")));
        let mut second = first.clone();
        second.carrier = Some((None, bytes::Bytes::from_static(b"second")));
        retention.retain(&mut first).unwrap();
        retention.retain(&mut second).unwrap();
        retention.stored(std::slice::from_ref(&first));
        assert_eq!(retention.for_message(&second.info).unwrap().len(), 1);
        assert_eq!(
            retention.for_message(&second.info).unwrap()[0].carrier,
            second.carrier
        );
    }

    #[test]
    fn raw_pending_drain_cleanup_keeps_detached_worker_charge() {
        let retention = LiveRetention::default();
        let info = Arc::new(MessageInfo::default());
        let producer = StanzaOrigin::new();
        let admission = retention.reserve(producer, 1024, 1).unwrap();
        retention.stage(&info, producer, (0, "skmsg", 3), b"synthetic raw");
        drop(admission);
        let origin = super::super::raw_pending::DeliveryOrigin {
            stanza: producer,
            position: 0,
        };
        let mut message = waproto::whatsapp::Message::default();
        message.conversation = Some("synthetic projection".into());
        let item = PendingDelivery {
            item: wacore::types::events::InboundMessage::builder()
                .info(info.clone())
                .message(Arc::new(message))
                .build(),
            carrier: Some((Some(0), bytes::Bytes::from_static(b"synthetic raw"))),
            origin: Some(origin),
            retention: retention.charge_for_origin(Some(origin)),
            receipt: None,
            storage_sender: None,
            consumer_claimed: false,
            receipt_pending: false,
        };
        let worker = item.retention.clone().expect("existing live charge");
        assert_eq!(lock(&retention.budget).admissions, 1);
        assert!(!retention.raw_for_message(&info).is_empty());
        retention.stored(std::slice::from_ref(&item));
        assert!(retention.raw_for_message(&info).is_empty());
        assert!(lock(&retention.state).reservations.is_empty());
        drop(item);
        assert_eq!(lock(&retention.budget).admissions, 1);
        drop(worker);
        assert_eq!(lock(&retention.budget).admissions, 0);
        assert_eq!(lock(&retention.budget).bytes, 0);
    }

    #[test]
    fn raw_pending_charge_survives_detached_owner_until_final_drop() {
        let retention = LiveRetention::default();
        let charge = retention.charge(MAX_PENDING_BYTES).unwrap();
        let detached = Arc::clone(&charge);
        drop(charge);
        assert!(retention.charge(1).is_err());
        assert_eq!(lock(&retention.budget).admissions, 1);
        drop(detached);
        let next = retention.charge(MAX_PENDING_BYTES).unwrap();
        assert_eq!(lock(&retention.budget).bytes, MAX_PENDING_BYTES);
        drop(next);
        assert_eq!(lock(&retention.budget).bytes, 0);
        assert_eq!(lock(&retention.budget).admissions, 0);
    }

    #[test]
    fn raw_pending_direct_lookup_preserves_device_and_namespace_identity() {
        let mut info = MessageInfo {
            id: "DIRECT_RAW_IDENTITY".into(),
            ..Default::default()
        };
        info.source.chat = "100@s.whatsapp.net".parse().unwrap();
        info.source.sender = "100:7@s.whatsapp.net".parse().unwrap();
        assert!(same_message(&info, &info.clone()));
        let mut other = info.clone();
        other.source.sender = "100:8@s.whatsapp.net".parse().unwrap();
        assert!(!same_message(&info, &other));
        other.source.sender = "100@s.whatsapp.net".parse().unwrap();
        assert!(!same_message(&info, &other));
        other.source.chat = "100@lid".parse().unwrap();
        other.source.sender = "100:7@lid".parse().unwrap();
        assert!(!same_message(&info, &other));
    }

    #[test]
    fn raw_pending_oversized_admission_does_not_consume_capacity() {
        let retention = LiveRetention::default();
        assert!(
            retention
                .reserve(StanzaOrigin::new(), MAX_PENDING_BYTES, 1)
                .is_err()
        );
        assert!(lock(&retention.state).reservations.is_empty());
        assert_eq!(lock(&retention.budget).bytes, 0);
        assert_eq!(lock(&retention.budget).admissions, 0);
        assert!(retention.reserve(StanzaOrigin::new(), 1024, 1).is_ok());
    }

    #[test]
    fn raw_pending_cancelled_empty_admission_returns_capacity() {
        let retention = LiveRetention::default();
        let admission = retention.reserve(StanzaOrigin::new(), 1024, 1).unwrap();
        // A completed cleanup sweep cannot retire an empty receiving producer.
        retention.stored(&[]);
        assert_eq!(lock(&retention.state).reservations.len(), 1);
        assert_eq!(lock(&retention.budget).admissions, 1);
        drop(admission);
        assert!(lock(&retention.state).reservations.is_empty());
        assert_eq!(lock(&retention.budget).bytes, 0);
        assert_eq!(lock(&retention.budget).admissions, 0);
    }
    #[test]
    fn raw_pending_receipt_cancel_keeps_late_commit_closed() {
        let retention = LiveRetention::default();
        let info = Arc::new(MessageInfo::default());
        let producer = retention.begin_receipts(&info).unwrap();
        let detached_commit = retention.receipt_for(&info).unwrap();
        assert!(retention.defer_receipt(&info));
        drop(producer);
        assert!(retention.defer_receipt(&info));
        assert_eq!(lock(&detached_commit.state).phase, ReceiptPhase::Failed);
    }

    #[test]
    fn raw_pending_receipt_late_commit_emits_once_after_success() {
        let retention = LiveRetention::default();
        let info = Arc::new(MessageInfo::default());
        let producer = retention.begin_receipts(&info).unwrap();
        let detached_commit = retention.receipt_for(&info).unwrap();
        assert!(!producer.finish());
        drop(producer);
        assert!(!retention.defer_receipt(&info));
        assert!(retention.defer_receipt(&info));
        assert_eq!(lock(&detached_commit.state).phase, ReceiptPhase::Sent);
    }
    #[test]
    fn receipt_terminal_phases_absorb_late_events() {
        let retention = LiveRetention::default();
        let info = Arc::new(MessageInfo::default());

        // A failure recorded after the ack was claimed cannot un-send it:
        // the scope stays sent, never failed, and no second claim fires.
        let producer = retention.begin_receipts(&info).unwrap();
        let scope = retention.receipt_for(&info).unwrap();
        assert!(!producer.finish());
        assert!(!scope.defer());
        scope.delivery_started();
        scope.delivery_dropped();
        retention.fail_receipt(&info);
        assert!(!scope.is_failed());
        assert!(scope.defer());
        assert!(!scope.delivery_committed(true));
        drop(producer);
        assert!(!scope.is_failed());
        // Release the sent scope so the reused arrival registers afresh;
        // shadowing alone would keep the first registration live and
        // `receipt_for` would return it again below.
        drop(scope);

        // A failure before the producer finishes is equally terminal:
        // finishing, requesting and committing afterwards never send.
        let producer = retention.begin_receipts(&info).unwrap();
        let scope = retention.receipt_for(&info).unwrap();
        retention.fail_receipt(&info);
        assert!(scope.is_failed());
        assert!(scope.defer());
        assert!(!producer.finish());
        scope.delivery_started();
        assert!(!scope.delivery_committed(true));
        assert!(scope.defer());
        drop(producer);
        assert!(scope.is_failed());

        // A withheld scope starts failed and stays that way.
        let withheld = ReceiptScope::withheld(&info);
        assert!(withheld.is_failed());
        assert!(withheld.defer());
        assert!(!withheld.delivery_committed(true));
    }
    #[test]
    fn receipt_merged_sibling_releases_without_claiming() {
        let retention = LiveRetention::default();
        let info = Arc::new(MessageInfo::default());
        let producer = retention.begin_receipts(&info).unwrap();
        let scope = retention.receipt_for(&info).unwrap();
        scope.delivery_started();
        assert!(scope.defer());
        assert!(!producer.finish());
        // Merging releases the duplicate's count but claims nothing; the
        // already-recorded request is claimed by the next finish/defer.
        scope.delivery_merged();
        assert!(producer.finish());
        assert!(scope.defer());
        drop(producer);
        assert!(!scope.is_failed());
    }
    #[test]
    fn protocol_request_waits_for_uncommitted_sibling_delivery() {
        let retention = LiveRetention::default();
        let info = Arc::new(MessageInfo::default());
        let producer = retention.begin_receipts(&info).unwrap();
        let scope = retention.receipt_for(&info).unwrap();
        // A rejected sibling requests the stanza ack while a valid
        // delivery is still uncommitted: finishing the producer must not
        // send it, or a crash before the sibling's commit loses it.
        scope.delivery_started();
        assert!(scope.defer());
        assert!(!producer.finish());
        // The sibling's commit releases the ack exactly once, even though
        // that commit does not itself acknowledge (replay shape).
        assert!(scope.delivery_committed(false));
        assert!(scope.defer());
        drop(scope);
        drop(producer);

        // A lone protocol request still acks at producer finish.
        let producer = retention.begin_receipts(&info).unwrap();
        let scope = retention.receipt_for(&info).unwrap();
        assert!(scope.defer());
        assert!(producer.finish());
    }

    #[test]
    fn retain_fresh_message_arc_without_charge_matches_after_assignment() {
        let retention = LiveRetention::default();
        let info = Arc::new(MessageInfo::default());
        let producer = StanzaOrigin::new();
        let admission = retention
            .reserve_with_info(producer, 4096, 2, &info)
            .unwrap();
        let origin = super::super::raw_pending::DeliveryOrigin {
            stanza: producer,
            position: 0,
        };
        let mut retained_message = waproto::whatsapp::Message::default();
        retained_message.conversation = Some("alias".into());
        let mut retained = PendingDelivery::from(
            wacore::types::events::InboundMessage::builder()
                .info(Arc::clone(&info))
                .message(Arc::new(retained_message))
                .build(),
        );
        retained.origin = Some(origin);
        let mut alias = retained.clone();
        alias.item.message = Arc::new((*retained.message).clone());
        assert!(!Arc::ptr_eq(&retained.message, &alias.message));
        assert!(alias.retention.is_none());
        retention.retain(&mut retained).unwrap();
        // Rechecking entries after retain assigns the charge is what matches this fresh Arc.
        retention.retain(&mut alias).unwrap();
        assert!(
            alias.retention.as_ref().is_some_and(|charge| {
                Arc::ptr_eq(charge, retained.retention.as_ref().unwrap())
            })
        );
        assert_eq!(lock(&retention.state).reservations.len(), 1);
        assert_eq!(lock(&retention.state).reservations[0].entries.len(), 1);
        retention.stored(std::slice::from_ref(&alias));
        drop(admission);
        drop(retained);
        drop(alias);
        assert!(lock(&retention.state).reservations.is_empty());
        assert_eq!(lock(&retention.budget).bytes, 0);
        assert_eq!(lock(&retention.budget).admissions, 0);
    }
}
