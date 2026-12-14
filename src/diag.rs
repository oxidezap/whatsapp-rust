//! Opt-in diagnostic telemetry for the #2265 and #2312 investigations.
//!
//! The whole module is compiled only under `diagnostic-telemetry`, which
//! implies `metrics`. A plain `metrics` build carries none of this code,
//! state or instrumentation. Nothing here changes a protocol decision,
//! touches a session, or becomes a label. Every emitted value is a closed
//! enum label, a closed bucket label or a duration.

use portable_atomic::AtomicU64;
use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use wacore::protocol::retry::SenderRetryCountBucket;
use wacore::runtime::Runtime;
use wacore::telemetry::{
    DiagBadMacRetryOutcome, DiagEncKind, DiagPrepareOutcome, DiagRecoveryOutcome,
};
use wacore::time::Instant;
use wacore::types::message::MessageInfo;
use wacore_binary::Jid;

use crate::client::Client;

/// Correlation context for one final pairwise BadMac. Stored in the
/// recovery tracker at the failure site and read back by the retry receipt
/// path for the same message, so no context is threaded through callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BadMacContext {
    pub(crate) enc_kind: DiagEncKind,
    pub(crate) enc_count: SenderRetryCountBucket,
}

/// Emit one retry outcome for a BadMac context, if this failure carried one.
pub(crate) fn emit_badmac_retry(ctx: Option<BadMacContext>, outcome: DiagBadMacRetryOutcome) {
    if let Some(ctx) = ctx {
        wacore::telemetry::diag_badmac_retry(ctx.enc_kind, ctx.enc_count, outcome);
    }
}

/// Closed size bucket for one device-list preparation, aligned with the
/// account counts in the #2265 production report.
pub(crate) fn prepare_size_bucket(users: usize) -> &'static str {
    match users {
        0 => "0",
        1 => "1",
        2..=20 => "2-20",
        21..=100 => "21-100",
        101..=200 => "101-200",
        201..=400 => "201-400",
        _ => "401+",
    }
}

/// Closed duration bucket for the slow-preparation summary labels.
pub(crate) fn duration_bucket(duration: Duration) -> &'static str {
    if duration < Duration::from_millis(10) {
        "lt10ms"
    } else if duration < Duration::from_millis(100) {
        "10-100ms"
    } else if duration < Duration::from_secs(1) {
        "100ms-1s"
    } else if duration < Duration::from_secs(5) {
        "1-5s"
    } else {
        "gt5s"
    }
}

/// Wall time at or above which a preparation also emits the slow summary.
pub(crate) const PREPARE_SLOW_WALL: Duration = Duration::from_secs(1);

/// Per-refresh stage maxima for the slow summary. One instance lives for
/// one preparation and is dropped with it.
#[derive(Debug, Default)]
pub(crate) struct PrepareSummary {
    pub(crate) max_guard_session: Duration,
    pub(crate) max_guard_mapping: Duration,
    pub(crate) max_identity_read: Duration,
    pub(crate) max_bootstrap: Duration,
    pub(crate) max_buffered_queue: Duration,
}

/// Atomic sink for guard sub-stage durations. The guard helper only adds
/// nanoseconds here. Recorder emission happens later, in the preparation
/// caller, after the guards are released.
#[derive(Debug, Default)]
pub(crate) struct GuardStageSink {
    alias_ns: AtomicU64,
    session_ns: AtomicU64,
    mapping_ns: AtomicU64,
}

impl GuardStageSink {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn add(&self, alias: Duration, session: Duration, mapping: Duration) {
        self.alias_ns
            .fetch_add(alias.as_nanos() as u64, Ordering::Relaxed);
        self.session_ns
            .fetch_add(session.as_nanos() as u64, Ordering::Relaxed);
        self.mapping_ns
            .fetch_add(mapping.as_nanos() as u64, Ordering::Relaxed);
    }

    pub(crate) fn snapshot(&self) -> (Duration, Duration, Duration) {
        (
            Duration::from_nanos(self.alias_ns.load(Ordering::Relaxed)),
            Duration::from_nanos(self.session_ns.load(Ordering::Relaxed)),
            Duration::from_nanos(self.mapping_ns.load(Ordering::Relaxed)),
        )
    }
}

/// Owns the emission of one preparation's total and, for slow ones, its
/// summary. `finish` emits on the normal and error paths. Dropping the
/// guard without finishing means the preparation future was cancelled, and
/// the drop emits the total with the `cancelled` outcome from whatever
/// partial maxima the summary holds. Emission is counter increments only.
pub(crate) struct PrepareDiagGuard {
    start: Instant,
    mode: &'static str,
    size_bucket: &'static str,
    runtime: Arc<dyn Runtime>,
    summary: Arc<Mutex<PrepareSummary>>,
    finished: AtomicBool,
}

impl PrepareDiagGuard {
    pub(crate) fn new(
        runtime: Arc<dyn Runtime>,
        mode: &'static str,
        size_bucket: &'static str,
        summary: Arc<Mutex<PrepareSummary>>,
    ) -> Self {
        Self {
            start: runtime.monotonic_time(),
            mode,
            size_bucket,
            runtime,
            summary,
            finished: AtomicBool::new(false),
        }
    }

    pub(crate) fn finish(&self, outcome: DiagPrepareOutcome) {
        if self.finished.swap(true, Ordering::SeqCst) {
            return;
        }
        self.emit(outcome);
    }

    fn emit(&self, outcome: DiagPrepareOutcome) {
        let wall = self
            .runtime
            .monotonic_time()
            .saturating_duration_since(self.start);
        wacore::telemetry::diag_prepare_total(self.mode, self.size_bucket, outcome, wall);
        if wall >= PREPARE_SLOW_WALL {
            let summary = self.summary.lock().unwrap_or_else(|p| p.into_inner());
            wacore::telemetry::diag_prepare_slow(
                self.mode,
                self.size_bucket,
                duration_bucket(summary.max_guard_session),
                duration_bucket(summary.max_guard_mapping),
                duration_bucket(summary.max_identity_read),
                duration_bucket(summary.max_bootstrap),
                duration_bucket(summary.max_buffered_queue),
            );
        }
    }
}

impl Drop for PrepareDiagGuard {
    fn drop(&mut self) {
        if !self.finished.swap(true, Ordering::SeqCst) {
            self.emit(DiagPrepareOutcome::Cancelled);
        }
    }
}

const RECOVERY_DEVICE_CAPACITY: usize = 256;
const RECOVERY_MESSAGE_CAPACITY: usize = 1024;
const RECOVERY_TTL: Duration = Duration::from_secs(30 * 60);
const RECOVERY_SWEEP_EVERY: u64 = 16;

const RECOVERY_OUTCOMES: [DiagRecoveryOutcome; 6] = [
    DiagRecoveryOutcome::OriginalRecovered,
    DiagRecoveryOutcome::DistinctSuccess,
    DiagRecoveryOutcome::ExpiredDevice,
    DiagRecoveryOutcome::ExpiredMessage,
    DiagRecoveryOutcome::EvictedDevice,
    DiagRecoveryOutcome::EvictedMessage,
];

/// Fixed-size outcome counts returned by the tracker. No allocation happens
/// on a success check, and expiry or eviction batches aggregate here before
/// the caller emits them after the tracker lock is released.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RecoveryCounts {
    counts: [u64; 6],
}

impl RecoveryCounts {
    fn add(&mut self, outcome: DiagRecoveryOutcome) {
        self.add_n(outcome, 1);
    }

    fn add_n(&mut self, outcome: DiagRecoveryOutcome, n: u64) {
        let index = RECOVERY_OUTCOMES
            .iter()
            .position(|candidate| *candidate == outcome)
            .expect("outcome is in the fixed table");
        self.counts[index] += n;
    }

    #[cfg(test)]
    fn count(&self, outcome: DiagRecoveryOutcome) -> u64 {
        let index = RECOVERY_OUTCOMES
            .iter()
            .position(|candidate| *candidate == outcome)
            .expect("outcome is in the fixed table");
        self.counts[index]
    }

    fn emit(&self) {
        for (outcome, count) in RECOVERY_OUTCOMES.iter().zip(&self.counts) {
            wacore::telemetry::diag_badmac_recovery(*outcome, *count);
        }
    }
}

struct RecoveryInner {
    devices: HashMap<u64, Instant>,
    messages: HashMap<u64, (Instant, BadMacContext)>,
    failures: u64,
}

/// Bounded record of recently BadMac-failing sender devices and messages,
/// used only to attribute retry outcomes and later pairwise successes.
///
/// Keys are `hash_one` fingerprints under this tracker's own
/// [`RandomState`], over typed tuples of the sender device, the chat and
/// the message id. They never leave the tracker and are never labels. The
/// tracker is created lazily by the first recorded failure, so a client
/// that never sees a BadMac hashes and locks nothing on the success path.
///
/// Expiry is lazy. A success or retry check looks only at its own two keys
/// in constant time. Every 16th failure sweeps expired marks from both
/// maps, and inserting past capacity first drops expired marks and only
/// then evicts the oldest. An expired mark that is never encountered again
/// is never counted, so `expired_*` means no success was observed before
/// the mark was next examined, not a proof about the peer after that.
pub(crate) struct RecoveryTracker {
    hasher: RandomState,
    inner: Mutex<RecoveryInner>,
}

fn sweep_expired<T>(
    map: &mut HashMap<u64, T>,
    at: impl Fn(&T) -> Instant,
    expired: DiagRecoveryOutcome,
    now: Instant,
    counts: &mut RecoveryCounts,
) {
    let stale: Vec<u64> = map
        .iter()
        .filter(|(_, value)| now.saturating_duration_since(at(value)) > RECOVERY_TTL)
        .map(|(key, _)| *key)
        .collect();
    for key in stale {
        map.remove(&key);
        counts.add(expired);
    }
}

fn enforce_capacity<T>(
    map: &mut HashMap<u64, T>,
    capacity: usize,
    at: impl Fn(&T) -> Instant,
    expired: DiagRecoveryOutcome,
    evicted: DiagRecoveryOutcome,
    now: Instant,
    counts: &mut RecoveryCounts,
) {
    if map.len() <= capacity {
        return;
    }
    sweep_expired(map, &at, expired, now, counts);
    while map.len() > capacity {
        let oldest = map
            .iter()
            .min_by_key(|(_, value)| at(value))
            .map(|(key, _)| *key);
        let Some(oldest) = oldest else { break };
        map.remove(&oldest);
        counts.add(evicted);
    }
}

impl RecoveryTracker {
    pub(crate) fn new() -> Self {
        Self {
            hasher: RandomState::new(),
            inner: Mutex::new(RecoveryInner {
                devices: HashMap::new(),
                messages: HashMap::new(),
                failures: 0,
            }),
        }
    }

    /// Fingerprint one sender device, namespace and device id included. A
    /// sender whose account moves between the PN and LID namespaces keys
    /// differently on each side, so no attribution crosses that move.
    pub(crate) fn device_key(&self, sender: &Jid) -> u64 {
        self.hasher.hash_one((
            "wa-diag-device",
            sender.user.as_str(),
            sender.server as u64,
            u64::from(sender.device),
            u64::from(sender.agent),
        ))
    }

    /// Fingerprint one sender device, chat and message id triple.
    pub(crate) fn message_key(&self, sender: &Jid, chat: &Jid, msg_id: &str) -> u64 {
        self.hasher.hash_one((
            "wa-diag-message",
            sender.user.as_str(),
            sender.server as u64,
            u64::from(sender.device),
            u64::from(sender.agent),
            chat.user.as_str(),
            chat.server as u64,
            u64::from(chat.device),
            msg_id,
        ))
    }

    /// Record one final BadMac, refreshing both marks and the stored
    /// context. Returns the expiry and eviction counts displaced by it.
    pub(crate) fn record_failure(
        &self,
        device: u64,
        message: u64,
        ctx: BadMacContext,
        now: Instant,
    ) -> RecoveryCounts {
        let mut counts = RecoveryCounts::default();
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.failures += 1;
        inner.devices.insert(device, now);
        inner.messages.insert(message, (now, ctx));
        if inner.failures.is_multiple_of(RECOVERY_SWEEP_EVERY) {
            sweep_expired(
                &mut inner.devices,
                |at| *at,
                DiagRecoveryOutcome::ExpiredDevice,
                now,
                &mut counts,
            );
            sweep_expired(
                &mut inner.messages,
                |(at, _)| *at,
                DiagRecoveryOutcome::ExpiredMessage,
                now,
                &mut counts,
            );
        }
        enforce_capacity(
            &mut inner.devices,
            RECOVERY_DEVICE_CAPACITY,
            |at| *at,
            DiagRecoveryOutcome::ExpiredDevice,
            DiagRecoveryOutcome::EvictedDevice,
            now,
            &mut counts,
        );
        enforce_capacity(
            &mut inner.messages,
            RECOVERY_MESSAGE_CAPACITY,
            |(at, _)| *at,
            DiagRecoveryOutcome::ExpiredMessage,
            DiagRecoveryOutcome::EvictedMessage,
            now,
            &mut counts,
        );
        counts
    }

    /// Look up the context of one recently failed message without consuming
    /// its marks. An expired mark is removed and counted here.
    pub(crate) fn peek_message(
        &self,
        message: u64,
        now: Instant,
    ) -> (Option<BadMacContext>, RecoveryCounts) {
        let mut counts = RecoveryCounts::default();
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        match inner.messages.get(&message) {
            Some((at, _)) if now.saturating_duration_since(*at) > RECOVERY_TTL => {
                inner.messages.remove(&message);
                counts.add(DiagRecoveryOutcome::ExpiredMessage);
                (None, counts)
            }
            Some((_, ctx)) => (Some(*ctx), counts),
            None => (None, counts),
        }
    }

    /// Record one pairwise decrypt success in constant time over its own
    /// two keys. The same message recovering counts as the original, clears
    /// the device mark, and wins over a distinct attribution. Otherwise the
    /// first later success from a still-marked device counts as distinct
    /// and consumes the device mark once, while its other message marks
    /// survive for their own redeliveries.
    pub(crate) fn record_success(&self, device: u64, message: u64, now: Instant) -> RecoveryCounts {
        let mut counts = RecoveryCounts::default();
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let fresh = |at: Instant| now.saturating_duration_since(at) <= RECOVERY_TTL;
        match inner.messages.get(&message).map(|(at, _)| *at) {
            Some(at) if fresh(at) => {
                inner.messages.remove(&message);
                if let Some(device_at) = inner.devices.get(&device).copied() {
                    inner.devices.remove(&device);
                    if !fresh(device_at) {
                        counts.add(DiagRecoveryOutcome::ExpiredDevice);
                    }
                }
                counts.add(DiagRecoveryOutcome::OriginalRecovered);
                return counts;
            }
            Some(_) => {
                inner.messages.remove(&message);
                counts.add(DiagRecoveryOutcome::ExpiredMessage);
            }
            None => {}
        }
        match inner.devices.get(&device).copied() {
            Some(at) if fresh(at) => {
                inner.devices.remove(&device);
                counts.add(DiagRecoveryOutcome::DistinctSuccess);
            }
            Some(_) => {
                inner.devices.remove(&device);
                counts.add(DiagRecoveryOutcome::ExpiredDevice);
            }
            None => {}
        }
        counts
    }
}

impl Client {
    /// Count one final pairwise BadMac and mark its device and message in
    /// the recovery tracker. The caller has already established that the
    /// failure is final: the migration decrypt did not recover it, and a
    /// multi-state trial reaches this point once.
    pub(crate) fn diag_badmac_final(&self, ctx: BadMacContext, info: &MessageInfo) {
        wacore::telemetry::diag_pairwise_badmac(ctx.enc_kind, ctx.enc_count);
        let tracker = self.diag_recovery.get_or_init(RecoveryTracker::new);
        let now = self.runtime.monotonic_time();
        let counts = tracker.record_failure(
            tracker.device_key(&info.source.sender),
            tracker.message_key(&info.source.sender, &info.source.chat, &info.id),
            ctx,
            now,
        );
        counts.emit();
    }

    /// Attribute one pairwise decrypt success against the recovery tracker.
    /// With no tracker yet, the client has recorded no failure and this
    /// hashes and locks nothing.
    pub(crate) fn diag_pairwise_success(&self, info: &MessageInfo) {
        let Some(tracker) = self.diag_recovery.get() else {
            return;
        };
        let now = self.runtime.monotonic_time();
        let counts = tracker.record_success(
            tracker.device_key(&info.source.sender),
            tracker.message_key(&info.source.sender, &info.source.chat, &info.id),
            now,
        );
        counts.emit();
    }

    /// Count one actual retry receipt outcome for the message in `info`,
    /// under the context stored when that message failed with BadMac. A
    /// message with a fresh mark counts, a message without one does not.
    pub(crate) fn diag_retry_outcome(&self, info: &MessageInfo, outcome: DiagBadMacRetryOutcome) {
        let Some(tracker) = self.diag_recovery.get() else {
            return;
        };
        let now = self.runtime.monotonic_time();
        let (ctx, counts) = tracker.peek_message(
            tracker.message_key(&info.source.sender, &info.source.chat, &info.id),
            now,
        );
        counts.emit();
        emit_badmac_retry(ctx, outcome);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> Instant {
        Instant::ZERO + Duration::from_secs(secs)
    }

    fn ctx(bucket: SenderRetryCountBucket) -> BadMacContext {
        BadMacContext {
            enc_kind: DiagEncKind::Msg,
            enc_count: bucket,
        }
    }

    fn jid(raw: &str) -> Jid {
        raw.parse().unwrap()
    }

    #[test]
    fn prepare_size_buckets_match_the_report_table() {
        for (users, expected) in [
            (0, "0"),
            (1, "1"),
            (2, "2-20"),
            (20, "2-20"),
            (21, "21-100"),
            (100, "21-100"),
            (101, "101-200"),
            (200, "101-200"),
            (201, "201-400"),
            (400, "201-400"),
            (401, "401+"),
            (10_000, "401+"),
        ] {
            assert_eq!(prepare_size_bucket(users), expected, "{users}");
        }
    }

    #[test]
    fn duration_buckets_cover_the_slow_summary_ranges() {
        for (millis, expected) in [
            (0, "lt10ms"),
            (9, "lt10ms"),
            (10, "10-100ms"),
            (99, "10-100ms"),
            (100, "100ms-1s"),
            (999, "100ms-1s"),
            (1_000, "1-5s"),
            (4_999, "1-5s"),
            (5_000, "gt5s"),
            (62_029, "gt5s"),
        ] {
            assert_eq!(
                duration_bucket(Duration::from_millis(millis)),
                expected,
                "{millis}ms"
            );
        }
    }

    #[test]
    fn guard_sink_aggregates_without_emitting() {
        let sink = GuardStageSink::new();
        sink.add(
            Duration::from_millis(1),
            Duration::from_millis(2),
            Duration::from_millis(3),
        );
        sink.add(
            Duration::from_millis(4),
            Duration::from_millis(5),
            Duration::from_millis(6),
        );
        assert_eq!(
            sink.snapshot(),
            (
                Duration::from_millis(5),
                Duration::from_millis(7),
                Duration::from_millis(9)
            )
        );
    }

    #[test]
    fn tracker_attributes_original_then_distinct_success() {
        let tracker = RecoveryTracker::new();
        let sender = jid("15550000001:2@s.whatsapp.net");
        let chat = jid("15550000001@s.whatsapp.net");
        let device = tracker.device_key(&sender);
        let m1 = tracker.message_key(&sender, &chat, "M1");
        let m2 = tracker.message_key(&sender, &chat, "M2");
        let m3 = tracker.message_key(&sender, &chat, "M3");

        assert_eq!(
            tracker.record_failure(device, m1, ctx(SenderRetryCountBucket::Zero), at(0)),
            RecoveryCounts::default()
        );
        // The same message recovering counts as the original and clears the
        // device mark, so a following distinct message attributes nothing.
        let counts = tracker.record_success(device, m1, at(60));
        assert_eq!(counts.count(DiagRecoveryOutcome::OriginalRecovered), 1);
        assert_eq!(
            tracker.record_success(device, m2, at(61)),
            RecoveryCounts::default()
        );

        // Multiple failing messages from one device: a distinct success
        // consumes the device mark once, and the original marks survive it.
        tracker.record_failure(device, m1, ctx(SenderRetryCountBucket::One), at(120));
        tracker.record_failure(device, m2, ctx(SenderRetryCountBucket::Two), at(121));
        let counts = tracker.record_success(device, m3, at(180));
        assert_eq!(counts.count(DiagRecoveryOutcome::DistinctSuccess), 1);
        assert_eq!(
            tracker.record_success(device, m3, at(181)),
            RecoveryCounts::default()
        );
        let counts = tracker.record_success(device, m2, at(182));
        assert_eq!(counts.count(DiagRecoveryOutcome::OriginalRecovered), 1);
    }

    #[test]
    fn tracker_refreshes_ttl_and_context_on_a_repeat_failure() {
        let tracker = RecoveryTracker::new();
        let sender = jid("15550000002:2@s.whatsapp.net");
        let chat = jid("15550000002@s.whatsapp.net");
        let device = tracker.device_key(&sender);
        let message = tracker.message_key(&sender, &chat, "M1");
        tracker.record_failure(device, message, ctx(SenderRetryCountBucket::Zero), at(0));
        tracker.record_failure(
            device,
            message,
            ctx(SenderRetryCountBucket::Three),
            at(20 * 60),
        );
        // Past the first mark's TTL but inside the refreshed one. The retry
        // peek sees the newest context.
        let (seen, _) = tracker.peek_message(message, at(31 * 60));
        assert_eq!(seen, Some(ctx(SenderRetryCountBucket::Three)));
        let counts = tracker.record_success(device, message, at(49 * 60));
        assert_eq!(counts.count(DiagRecoveryOutcome::OriginalRecovered), 1);
    }

    #[test]
    fn tracker_counts_expiry_instead_of_a_late_success() {
        let tracker = RecoveryTracker::new();
        let sender = jid("15550000003:2@s.whatsapp.net");
        let chat = jid("15550000003@s.whatsapp.net");
        let device = tracker.device_key(&sender);
        let message = tracker.message_key(&sender, &chat, "M1");
        tracker.record_failure(device, message, ctx(SenderRetryCountBucket::Zero), at(0));
        // Past the TTL both marks expired before the check, so the success
        // attributes nothing and the expired outcomes are the no-success
        // signal. A retry peek on the removed message finds nothing.
        let counts = tracker.record_success(device, message, at(30 * 60 + 1));
        assert_eq!(counts.count(DiagRecoveryOutcome::ExpiredMessage), 1);
        assert_eq!(counts.count(DiagRecoveryOutcome::ExpiredDevice), 1);
        assert_eq!(counts.count(DiagRecoveryOutcome::OriginalRecovered), 0);
        let (seen, counts) = tracker.peek_message(message, at(30 * 60 + 2));
        assert_eq!(seen, None);
        assert_eq!(counts, RecoveryCounts::default());
    }

    #[test]
    fn tracker_keeps_original_attribution_when_the_device_mark_is_evicted() {
        let tracker = RecoveryTracker::new();
        let chat = jid("15550000004@s.whatsapp.net");
        let first_sender = jid("15550000004:2@s.whatsapp.net");
        let first_device = tracker.device_key(&first_sender);
        let first_message = tracker.message_key(&first_sender, &chat, "M1");
        tracker.record_failure(
            first_device,
            first_message,
            ctx(SenderRetryCountBucket::Zero),
            at(0),
        );
        for index in 1..RECOVERY_DEVICE_CAPACITY as u64 {
            let sender = jid(&format!("15{:08}:2@s.whatsapp.net", 5_500_000 + index));
            tracker.record_failure(
                tracker.device_key(&sender),
                tracker.message_key(&sender, &chat, "MX"),
                ctx(SenderRetryCountBucket::Zero),
                at(index),
            );
        }
        // One more distinct device pushes the device map past capacity. The
        // oldest mark evicts. Its message mark sits in the wider message
        // map and survives.
        let counts = tracker.record_failure(
            9_999_999,
            8_888_888,
            ctx(SenderRetryCountBucket::Zero),
            at(300),
        );
        assert_eq!(counts.count(DiagRecoveryOutcome::EvictedDevice), 1);
        assert_eq!(counts.count(DiagRecoveryOutcome::EvictedMessage), 0);
        // A distinct success from the evicted device attributes nothing.
        let distinct = tracker.message_key(&first_sender, &chat, "M2");
        assert_eq!(
            tracker.record_success(first_device, distinct, at(301)),
            RecoveryCounts::default()
        );
        // The evicted device's original message still recovers as original.
        let counts = tracker.record_success(first_device, first_message, at(302));
        assert_eq!(counts.count(DiagRecoveryOutcome::OriginalRecovered), 1);
    }

    #[test]
    fn tracker_keys_do_not_cross_a_namespace_move() {
        let tracker = RecoveryTracker::new();
        let pn_sender = jid("15550000005:2@s.whatsapp.net");
        let lid_sender = jid("100000000000005:2@lid");
        let chat = jid("15550000005@s.whatsapp.net");
        let pn_device = tracker.device_key(&pn_sender);
        let lid_device = tracker.device_key(&lid_sender);
        assert_ne!(pn_device, lid_device);
        assert_ne!(
            tracker.message_key(&pn_sender, &chat, "M1"),
            tracker.message_key(&lid_sender, &chat, "M1")
        );
        tracker.record_failure(
            pn_device,
            tracker.message_key(&pn_sender, &chat, "M1"),
            ctx(SenderRetryCountBucket::Zero),
            at(0),
        );
        // The same physical sender under its other namespace is a different
        // key, so neither the original nor a distinct success attributes.
        assert_eq!(
            tracker.record_success(
                lid_device,
                tracker.message_key(&lid_sender, &chat, "M1"),
                at(60),
            ),
            RecoveryCounts::default()
        );
    }

    #[test]
    fn tracker_keys_are_stable_within_one_tracker() {
        let tracker = RecoveryTracker::new();
        let sender = jid("15550000006:2@s.whatsapp.net");
        let other_device = jid("15550000006:3@s.whatsapp.net");
        let chat = jid("15550000006@s.whatsapp.net");
        assert_eq!(tracker.device_key(&sender), tracker.device_key(&sender));
        assert_ne!(
            tracker.device_key(&sender),
            tracker.device_key(&other_device)
        );
        assert_eq!(
            tracker.message_key(&sender, &chat, "M1"),
            tracker.message_key(&sender, &chat, "M1")
        );
        assert_ne!(
            tracker.message_key(&sender, &chat, "M1"),
            tracker.message_key(&sender, &chat, "M2")
        );
    }

    #[test]
    fn enc_payload_carries_the_per_enc_count_bucket() {
        use wacore_binary::builder::NodeBuilder;

        let payload = |count: Option<&str>| {
            let mut builder = NodeBuilder::new("enc")
                .attr("type", "msg")
                .bytes(vec![1, 2, 3]);
            if let Some(count) = count {
                builder = builder.attr("count", count);
            }
            let node = builder.build();
            crate::message::EncPayload::from_node_ref(&node.as_node_ref(), 0).unwrap()
        };
        assert_eq!(payload(None).diag_enc_count, SenderRetryCountBucket::Absent);
        assert_eq!(
            payload(Some("0")).diag_enc_count,
            SenderRetryCountBucket::Zero
        );
        assert_eq!(
            payload(Some("abc")).diag_enc_count,
            SenderRetryCountBucket::Malformed
        );
        assert_eq!(
            payload(Some("3")).diag_enc_count,
            SenderRetryCountBucket::Three
        );
        assert_eq!(
            payload(Some("9")).diag_enc_count,
            SenderRetryCountBucket::AtOrAboveCap
        );
    }

    #[test]
    fn diag_metrics_render_in_a_local_recorder() {
        const CHILD_ENV: &str = "WA_DIAG_METRICS_CHILD";
        if std::env::var_os(CHILD_ENV).is_none() {
            let module = module_path!().split_once("::").unwrap().1;
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    &format!("{module}::diag_metrics_render_in_a_local_recorder"),
                    "--test-threads=1",
                    "--nocapture",
                ])
                .env(CHILD_ENV, "1")
                .status()
                .unwrap();
            assert!(status.success(), "isolated diag metrics fixture must pass");
            return;
        }
        let handle = metrics_exporter_prometheus::PrometheusBuilder::new()
            .install_recorder()
            .unwrap();
        wacore::telemetry::diag_pairwise_badmac(
            DiagEncKind::Msg,
            SenderRetryCountBucket::AtOrAboveCap,
        );
        wacore::telemetry::diag_badmac_retry(
            DiagEncKind::Pkmsg,
            SenderRetryCountBucket::Absent,
            DiagBadMacRetryOutcome::SentKeys,
        );
        wacore::telemetry::diag_badmac_recovery(DiagRecoveryOutcome::OriginalRecovered, 2);
        wacore::telemetry::diag_prepare_total(
            "group",
            prepare_size_bucket(441),
            DiagPrepareOutcome::Ok,
            Duration::from_millis(62_029),
        );
        wacore::telemetry::diag_prepare_slow(
            "group",
            prepare_size_bucket(441),
            duration_bucket(Duration::from_secs(9)),
            duration_bucket(Duration::from_millis(4)),
            duration_bucket(Duration::from_millis(200)),
            duration_bucket(Duration::ZERO),
            duration_bucket(Duration::from_secs(50)),
        );
        wacore::telemetry::diag_prepare_stage(
            wacore::telemetry::DiagPrepareStage::QueueDelay,
            Duration::from_millis(3),
        );
        wacore::telemetry::diag_guard_stage(
            wacore::telemetry::DiagPrepareStage::GuardSession,
            "one",
            Duration::from_millis(4),
        );
        let rendered = handle.render();
        for expected in [
            "wa_diag_pairwise_badmac_total",
            "enc_kind=\"msg\"",
            "enc_count_bucket=\"ge5\"",
            "wa_diag_badmac_retry_total",
            "enc_kind=\"pkmsg\"",
            "enc_count_bucket=\"absent\"",
            "outcome=\"sent_keys\"",
            "wa_diag_badmac_recovery_total",
            "outcome=\"original_recovered\"",
            "wa_diag_prepare_total",
            "mode=\"group\"",
            "size_bucket=\"401+\"",
            "wa_diag_prepare_slow_total",
            "guard_session_bucket=\"gt5s\"",
            "guard_mapping_bucket=\"lt10ms\"",
            "identity_read_bucket=\"100ms-1s\"",
            "bootstrap_bucket=\"lt10ms\"",
            "buffered_queue_bucket=\"gt5s\"",
            "wa_diag_prepare_seconds_sum",
            "wa_diag_prepare_stage_seconds_sum",
            "stage=\"buffered_queue\"",
            "wa_diag_device_guard_stage_seconds_sum",
            "stage=\"guard_session\"",
            "users=\"one\"",
        ] {
            assert!(
                rendered.contains(expected),
                "missing {expected} in:\n{rendered}"
            );
        }
    }
}
