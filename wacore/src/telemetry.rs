//! Optional metrics emission via the [`metrics`](https://docs.rs/metrics) facade.
//!
//! Off by default: the `metrics` cargo feature pulls the dependency. With it off
//! every function here is an empty `#[inline]` no-op and [`Timer`] is a zero-sized
//! type that reads no clock, so there is no dependency and no runtime cost.
//!
//! The library only *emits*; the application installs a recorder (Prometheus,
//! OTLP, ...). See `examples/metrics.rs`.
//!
//! Labels are strictly low-cardinality categorical values (outcome, kind,
//! namespace, ...). Never put a JID, phone number or message id in a label: it
//! would explode the metrics backend and leak PII. Durations are unlabeled
//! histograms (the matching `_total` counter carries the categorical breakdown).

/// Histogram metric names, used with [`timer`].
pub const IQ_DURATION: &str = "wa_iq_duration_seconds";
pub const CONNECT_DURATION: &str = "wa_connect_duration_seconds";
pub const DECRYPT_DURATION: &str = "wa_decrypt_duration_seconds";
pub const SEND_DURATION: &str = "wa_send_duration_seconds";
pub const APPSTATE_SYNC_DURATION: &str = "wa_appstate_sync_duration_seconds";

/// Why a live ciphertext was left untouched before decrypt with durability enabled.
/// Counts refused processing attempts, including repeated server deliveries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LiveAdmissionRefusal {
    /// The live plaintext reservation budget is exhausted after any flush retry.
    Capacity,
    /// No receipt scope can be reserved for this arrival.
    Receipts,
    /// Recovery of retained plaintext or its durable predecessor did not complete.
    RetainedWrite,
}

/// Pairwise enc kind on a received stanza, for the diagnostic BadMac counters.
#[cfg(feature = "metrics")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiagEncKind {
    /// A `msg` enc node.
    Msg,
    /// A `pkmsg` enc node.
    Pkmsg,
}

#[cfg(feature = "metrics")]
impl DiagEncKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Msg => "msg",
            Self::Pkmsg => "pkmsg",
        }
    }
}

/// Outcome of the retry receipt for one final pairwise BadMac, counted from
/// the actual send result rather than from intent.
#[cfg(feature = "metrics")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiagBadMacRetryOutcome {
    /// The receipt went out and the sent stanza carried a keys bundle.
    SentKeys,
    /// The receipt went out without a keys bundle.
    SentNoKeys,
    /// No receipt went out by design (suppressed at build or by policy).
    Suppressed,
    /// The local retry budget for that message was already at the cap.
    LimitReached,
    /// A missing local device identity blocked a keys-carrying receipt.
    BlockedIdentity,
    /// Building or sending the receipt failed.
    SendError,
    /// No socket was connected when the receipt was attempted.
    NotConnected,
}

#[cfg(feature = "metrics")]
impl DiagBadMacRetryOutcome {
    pub fn label(self) -> &'static str {
        match self {
            Self::SentKeys => "sent_keys",
            Self::SentNoKeys => "sent_no_keys",
            Self::Suppressed => "suppressed",
            Self::LimitReached => "limit_reached",
            Self::BlockedIdentity => "blocked_identity",
            Self::SendError => "send_error",
            Self::NotConnected => "not_connected",
        }
    }
}

/// Outcome recorded by the bounded BadMac recovery tracker in the client.
#[cfg(feature = "metrics")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiagRecoveryOutcome {
    /// The same message that failed with BadMac later decrypted.
    OriginalRecovered,
    /// A different message from the same device decrypted while that device
    /// was still marked as recently failing.
    DistinctSuccess,
    /// A device mark expired with no later success observed.
    ExpiredDevice,
    /// A message mark expired with no later success observed.
    ExpiredMessage,
    /// A device mark was evicted at capacity before it could expire.
    EvictedDevice,
    /// A message mark was evicted at capacity before it could expire.
    EvictedMessage,
}

#[cfg(feature = "metrics")]
impl DiagRecoveryOutcome {
    pub fn label(self) -> &'static str {
        match self {
            Self::OriginalRecovered => "original_recovered",
            Self::DistinctSuccess => "distinct_success",
            Self::ExpiredDevice => "expired_device",
            Self::ExpiredMessage => "expired_message",
            Self::EvictedDevice => "evicted_device",
            Self::EvictedMessage => "evicted_message",
        }
    }
}

/// One timed stage of a device-list identity preparation, for #2265.
#[cfg(feature = "metrics")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiagPrepareStage {
    /// Time from the buffered phase start until this account's preparation
    /// first ran. This covers waiting for one of the buffered slots while
    /// earlier accounts execute. It is not a lock wait. Sums overlap by
    /// construction.
    QueueDelay,
    /// Cached account identity read for one account, under its guards.
    IdentityRead,
    /// Cold bootstrap for one account that had no cached identity.
    Bootstrap,
    /// Batched cold identity prefetch for the whole refresh (wall time).
    Prefetch,
    /// Batched persist of parked cold identities (wall time).
    ParkedPersist,
    /// Alias resolution inside guard acquisition.
    GuardAlias,
    /// Session guard waits inside guard acquisition.
    GuardSession,
    /// Mapping guard wait inside guard acquisition.
    GuardMapping,
}

#[cfg(feature = "metrics")]
impl DiagPrepareStage {
    pub fn label(self) -> &'static str {
        match self {
            Self::QueueDelay => "buffered_queue",
            Self::IdentityRead => "identity_read",
            Self::Bootstrap => "bootstrap",
            Self::Prefetch => "prefetch",
            Self::ParkedPersist => "parked_persist",
            Self::GuardAlias => "guard_alias",
            Self::GuardSession => "guard_session",
            Self::GuardMapping => "guard_mapping",
        }
    }
}

/// Outcome of one device-list identity preparation, for #2265.
#[cfg(feature = "metrics")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiagPrepareOutcome {
    Ok,
    Error,
    /// The preparation future was dropped before it finished.
    Cancelled,
}

#[cfg(feature = "metrics")]
impl DiagPrepareOutcome {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Error => "error",
            Self::Cancelled => "cancelled",
        }
    }
}

#[cfg(feature = "metrics")]
mod imp {
    use metrics::{
        counter, describe_counter, describe_gauge, describe_histogram, gauge, histogram,
    };

    /// Inbound message by decrypt outcome (`decrypted`/`duplicate`/`undecryptable`/`skmsg`).
    pub fn recv(outcome: &'static str) {
        counter!("wa_recv_total", "outcome" => outcome).increment(1);
    }
    /// Live pre-decrypt refusals by a closed reason set. Successful flush retries
    /// are not refusals; each arrival that stops here increments exactly once.
    pub fn live_admission_refused(reason: super::LiveAdmissionRefusal) {
        // Literal labels let the metrics facade cache static keys without
        // constructing an owned label vector on each refusal.
        let counter = match reason {
            super::LiveAdmissionRefusal::Capacity => {
                counter!("wa_live_admission_refused_total", "reason" => "capacity")
            }
            super::LiveAdmissionRefusal::Receipts => {
                counter!("wa_live_admission_refused_total", "reason" => "receipts")
            }
            super::LiveAdmissionRefusal::RetainedWrite => {
                counter!("wa_live_admission_refused_total", "reason" => "retained_write")
            }
        };
        counter.increment(1);
    }
    /// Final pairwise BadMac by enc kind and declared enc count bucket.
    /// Counted once per enc delivery at the point the failure is final, so a
    /// message recovered by the PN to LID migration decrypt never reaches
    /// this and a multi-state decrypt trial counts once, not per state tried.
    pub fn diag_pairwise_badmac(
        enc_kind: super::DiagEncKind,
        enc_count: crate::protocol::retry::SenderRetryCountBucket,
    ) {
        counter!(
            "wa_diag_pairwise_badmac_total",
            "enc_kind" => enc_kind.label(),
            "enc_count_bucket" => enc_count.label()
        )
        .increment(1);
    }
    /// Actual retry receipt outcome for one final pairwise BadMac, with the
    /// same enc kind and enc count bucket labels as the failure itself.
    pub fn diag_badmac_retry(
        enc_kind: super::DiagEncKind,
        enc_count: crate::protocol::retry::SenderRetryCountBucket,
        outcome: super::DiagBadMacRetryOutcome,
    ) {
        counter!(
            "wa_diag_badmac_retry_total",
            "enc_kind" => enc_kind.label(),
            "enc_count_bucket" => enc_count.label(),
            "outcome" => outcome.label()
        )
        .increment(1);
    }
    /// Bounded recovery tracker outcomes for a pairwise BadMac, as one
    /// fixed-size count batch. Callers aggregate expiry and eviction counts
    /// in a fixed array and emit them after the tracker lock is released.
    pub fn diag_badmac_recovery(outcome: super::DiagRecoveryOutcome, count: u64) {
        if count > 0 {
            counter!("wa_diag_badmac_recovery_total", "outcome" => outcome.label())
                .increment(count);
        }
    }
    /// One timed device-list preparation stage duration in seconds.
    /// Per-account stages are summed by the recorder, so their sums are not
    /// wall time. Active-work stages overlap only up to the preparation
    /// concurrency, while `QueueDelay` measures each account from the shared
    /// phase start, including accounts outside the active slots, so its sum
    /// is cumulative queue delay and is not bounded by that concurrency.
    pub fn diag_prepare_stage(stage: super::DiagPrepareStage, duration: std::time::Duration) {
        histogram!("wa_diag_prepare_stage_seconds", "stage" => stage.label())
            .record(duration.as_secs_f64());
    }
    /// Guard acquisition sub-stages, split by whether the acquisition covered
    /// one account (`one`, the per-account preparation path) or several.
    pub fn diag_guard_stage(
        stage: super::DiagPrepareStage,
        users: &'static str,
        duration: std::time::Duration,
    ) {
        histogram!(
            "wa_diag_device_guard_stage_seconds",
            "stage" => stage.label(),
            "users" => users
        )
        .record(duration.as_secs_f64());
    }
    /// One whole device-list identity preparation: a count by mode, closed
    /// size bucket and outcome, plus its wall duration in a histogram with
    /// the same mode and size labels. Emitted for fast refreshes too.
    pub fn diag_prepare_total(
        mode: &'static str,
        size_bucket: &'static str,
        outcome: super::DiagPrepareOutcome,
        duration: std::time::Duration,
    ) {
        counter!(
            "wa_diag_prepare_total",
            "mode" => mode,
            "size_bucket" => size_bucket,
            "outcome" => outcome.label()
        )
        .increment(1);
        histogram!(
            "wa_diag_prepare_seconds",
            "mode" => mode,
            "size_bucket" => size_bucket
        )
        .record(duration.as_secs_f64());
    }
    /// One slow device-list preparation summary. Every label is a closed
    /// duration bucket holding the per-refresh maximum of one stage, so the
    /// maxima in one series all come from the same refresh. Only an `ok`
    /// outcome holds maxima over every account. On `error` a failing member
    /// stops the refresh and interrupts accounts still in flight, and on
    /// `cancelled` the preparation future was dropped mid-work, so those
    /// summaries hold partial maxima. Stages that never finished contribute
    /// nothing to them.
    #[allow(clippy::too_many_arguments)]
    pub fn diag_prepare_slow(
        mode: &'static str,
        size_bucket: &'static str,
        outcome: super::DiagPrepareOutcome,
        guard_session_bucket: &'static str,
        guard_mapping_bucket: &'static str,
        identity_read_bucket: &'static str,
        bootstrap_bucket: &'static str,
        buffered_queue_bucket: &'static str,
    ) {
        counter!(
            "wa_diag_prepare_slow_total",
            "mode" => mode,
            "size_bucket" => size_bucket,
            "outcome" => outcome.label(),
            "guard_session_bucket" => guard_session_bucket,
            "guard_mapping_bucket" => guard_mapping_bucket,
            "identity_read_bucket" => identity_read_bucket,
            "bootstrap_bucket" => bootstrap_bucket,
            "buffered_queue_bucket" => buffered_queue_bucket
        )
        .increment(1);
    }
    /// Outgoing send attempt by kind (`dm`/`group`/`status`).
    pub fn send(kind: &'static str) {
        counter!("wa_send_total", "kind" => kind).increment(1);
    }
    /// Retry receipt sent, by reason.
    pub fn retry_receipt(reason: &'static str) {
        counter!("wa_retry_receipt_total", "reason" => reason).increment(1);
    }
    /// Retry receipt sent at the high-retry watermark (count >= MAX), by reason.
    /// Mirrors WA Web's MessageHighRetryCount WAM event (id 3132).
    pub fn high_retry(reason: &'static str) {
        counter!("wa_high_retry_total", "reason" => reason).increment(1);
    }
    /// Retry receipt from a device not in our registry, by sender type
    /// (`primary`/`companion`). Mirrors WA Web's MdRetryFromUnknownDevice WAM (id 2178).
    pub fn retry_unknown_device(sender_type: &'static str) {
        counter!("wa_retry_unknown_device_total", "sender_type" => sender_type).increment(1);
    }
    /// Retry receipt refused before repair, for a declared count at the
    /// MAX_RETRY loop guard or with no parseable integer. Aggregate health
    /// signal for a chronically thrashing peer (WA Web logs the refusal via
    /// WALogger.LOG, no WAM).
    pub fn retry_refused() {
        counter!("wa_retry_refused_total").increment(1);
    }
    /// Failed attempts to obtain key material for one device, by reason
    /// (`no_bundle`/`session_setup`/`session_lookup`/`rejected_406`/
    /// `refused_batch`/`fetch_failed`/`encrypt`/...). Each one is a recipient
    /// that gets nothing — usually while the send carries on to everyone else,
    /// and also when the failure aborts the send outright. This is the rate to
    /// watch after a session-repair change.
    pub fn unkeyable_device(reason: &'static str, count: u64) {
        counter!("wa_unkeyable_device_total", "reason" => reason).increment(count);
    }
    /// Base-key collision that forced a fresh session (same base key after a
    /// re-key, so the session was deleted and recreated).
    pub fn base_key_collision() {
        counter!("wa_base_key_collision_total").increment(1);
    }
    /// A stored Signal session blob could not be decoded and was reported as
    /// absent so the no-session recovery can replace it. Steady state is zero:
    /// a non-zero rate means rows are being written in a shape this build
    /// cannot read back.
    pub fn session_record_quarantined() {
        counter!("wa_session_record_quarantined_total").increment(1);
    }
    /// IQ request completed, by result (`ok`/`timeout`/`error`). Emitted at the
    /// single request chokepoint, so it covers both raw and spec-based IQs.
    pub fn iq(result: &'static str) {
        counter!("wa_iq_total", "result" => result).increment(1);
    }
    pub fn reconnect() {
        counter!("wa_reconnect_total").increment(1);
    }
    pub fn stream_error() {
        counter!("wa_stream_error_total").increment(1);
    }
    /// Connection attempt completed, by outcome (`ok`/`fail`).
    pub fn connect(outcome: &'static str) {
        counter!("wa_connect_total", "outcome" => outcome).increment(1);
    }
    /// App-state collection sync completed, by outcome (`ok`/`fail`).
    pub fn appstate_sync(outcome: &'static str) {
        counter!("wa_appstate_sync_total", "outcome" => outcome).increment(1);
    }
    pub fn appstate_mutations(n: u64) {
        counter!("wa_appstate_mutations_total").increment(n);
    }
    /// Peer identity change that triggered a session reset (past the
    /// companion/self/no-prior-identity gates).
    pub fn identity_change() {
        counter!("wa_identity_change_total").increment(1);
    }
    /// Pre-key upload completed, by outcome (`ok`/`fail`).
    pub fn prekey_upload(outcome: &'static str) {
        counter!("wa_prekey_upload_total", "outcome" => outcome).increment(1);
    }
    /// Connected state (1 while connected, 0 otherwise).
    pub fn set_connected(on: bool) {
        gauge!("wa_connected").set(if on { 1.0 } else { 0.0 });
    }

    /// Records elapsed seconds into its histogram on drop.
    pub struct Timer {
        start: crate::time::Instant,
        name: &'static str,
    }
    impl Drop for Timer {
        fn drop(&mut self) {
            histogram!(self.name).record(self.start.elapsed().as_secs_f64());
        }
    }
    /// Start a duration timer for one of the `*_DURATION` histograms; it records
    /// on drop. Hold the returned guard for the scope of the operation.
    pub fn timer(name: &'static str) -> Timer {
        Timer {
            start: crate::time::Instant::now(),
            name,
        }
    }

    /// Register descriptions/units for all metrics. Optional; call once at startup.
    pub fn describe() {
        use metrics::Unit;
        describe_counter!(
            "wa_recv_total",
            Unit::Count,
            "Inbound messages by decrypt outcome"
        );
        describe_counter!(
            "wa_live_admission_refused_total",
            Unit::Count,
            "Live processing attempts refused before decrypt, by reason"
        );
        {
            describe_counter!(
                "wa_diag_pairwise_badmac_total",
                Unit::Count,
                "Final pairwise BadMac failures by enc kind and declared enc count bucket"
            );
            describe_counter!(
                "wa_diag_badmac_retry_total",
                Unit::Count,
                "Retry receipt outcomes for final pairwise BadMac failures"
            );
            describe_counter!(
                "wa_diag_badmac_recovery_total",
                Unit::Count,
                "Bounded BadMac recovery tracker outcomes"
            );
            describe_counter!(
                "wa_diag_prepare_total",
                Unit::Count,
                "Device-list identity preparations by mode, size bucket and outcome"
            );
            describe_counter!(
                "wa_diag_prepare_slow_total",
                Unit::Count,
                "Slow device-list preparations by per-refresh maximum stage duration buckets"
            );
            describe_histogram!(
                "wa_diag_prepare_seconds",
                Unit::Seconds,
                "Device-list identity preparation wall time by mode and size bucket"
            );
            describe_histogram!(
                "wa_diag_prepare_stage_seconds",
                Unit::Seconds,
                "Device-list preparation stage durations by stage"
            );
            describe_histogram!(
                "wa_diag_device_guard_stage_seconds",
                Unit::Seconds,
                "Device-list guard acquisition stage durations by stage and account count"
            );
        }
        describe_counter!(
            "wa_send_total",
            Unit::Count,
            "Outgoing send attempts by kind"
        );
        describe_counter!(
            "wa_retry_receipt_total",
            Unit::Count,
            "Retry receipts sent, by reason"
        );
        describe_counter!(
            "wa_high_retry_total",
            Unit::Count,
            "Retry receipts sent at the high-retry watermark (count >= MAX), by reason"
        );
        describe_counter!(
            "wa_retry_unknown_device_total",
            Unit::Count,
            "Retries from devices not in our registry, by sender type"
        );
        describe_counter!(
            "wa_retry_refused_total",
            Unit::Count,
            "Retry receipts refused for a count at the MAX_RETRY loop guard or with no parseable integer"
        );
        describe_counter!(
            "wa_unkeyable_device_total",
            Unit::Count,
            "Failed device keying attempts, by reason"
        );
        describe_counter!(
            "wa_base_key_collision_total",
            Unit::Count,
            "Base-key collisions that forced a fresh session"
        );
        describe_counter!(
            "wa_session_record_quarantined_total",
            Unit::Count,
            "Undecodable session rows reported as absent for recovery"
        );
        describe_counter!(
            "wa_iq_total",
            Unit::Count,
            "IQ requests by result (ok/timeout/error)"
        );
        describe_counter!("wa_reconnect_total", Unit::Count, "Reconnect attempts");
        describe_counter!(
            "wa_stream_error_total",
            Unit::Count,
            "Stream errors received"
        );
        describe_counter!(
            "wa_connect_total",
            Unit::Count,
            "Connection attempts by outcome"
        );
        describe_counter!(
            "wa_appstate_sync_total",
            Unit::Count,
            "App-state syncs by outcome"
        );
        describe_counter!(
            "wa_appstate_mutations_total",
            Unit::Count,
            "App-state mutations applied"
        );
        describe_counter!(
            "wa_identity_change_total",
            Unit::Count,
            "Peer identity changes that triggered a session reset"
        );
        describe_counter!(
            "wa_prekey_upload_total",
            Unit::Count,
            "Pre-key uploads by outcome"
        );
        describe_histogram!(IQ_DURATION, Unit::Seconds, "IQ request round-trip time");
        describe_histogram!(
            CONNECT_DURATION,
            Unit::Seconds,
            "Connection establishment time"
        );
        describe_histogram!(
            DECRYPT_DURATION,
            Unit::Seconds,
            "Inbound session-decrypt batch time"
        );
        describe_histogram!(SEND_DURATION, Unit::Seconds, "Outgoing send time");
        describe_histogram!(APPSTATE_SYNC_DURATION, Unit::Seconds, "App-state sync time");
        describe_gauge!(
            "wa_connected",
            Unit::Count,
            "1 while the client is connected"
        );
    }

    use super::{
        APPSTATE_SYNC_DURATION, CONNECT_DURATION, DECRYPT_DURATION, IQ_DURATION, SEND_DURATION,
    };
}

#[cfg(not(feature = "metrics"))]
mod imp {
    #[inline]
    pub fn recv(_outcome: &'static str) {}
    #[inline]
    pub fn live_admission_refused(_reason: super::LiveAdmissionRefusal) {}
    #[inline]
    pub fn send(_kind: &'static str) {}
    #[inline]
    pub fn retry_receipt(_reason: &'static str) {}
    #[inline]
    pub fn high_retry(_reason: &'static str) {}
    #[inline]
    pub fn retry_unknown_device(_sender_type: &'static str) {}
    #[inline]
    pub fn retry_refused() {}
    #[inline]
    pub fn unkeyable_device(_reason: &'static str, _count: u64) {}
    #[inline]
    pub fn base_key_collision() {}
    #[inline]
    pub fn session_record_quarantined() {}
    #[inline]
    pub fn iq(_result: &'static str) {}
    #[inline]
    pub fn reconnect() {}
    #[inline]
    pub fn stream_error() {}
    #[inline]
    pub fn connect(_outcome: &'static str) {}
    #[inline]
    pub fn appstate_sync(_outcome: &'static str) {}
    #[inline]
    pub fn appstate_mutations(_n: u64) {}
    #[inline]
    pub fn identity_change() {}
    #[inline]
    pub fn prekey_upload(_outcome: &'static str) {}
    #[inline]
    pub fn set_connected(_on: bool) {}
    /// Zero-sized no-op timer (reads no clock, records nothing).
    pub struct Timer;
    #[inline]
    pub fn timer(_name: &'static str) -> Timer {
        Timer
    }
    #[inline]
    pub fn describe() {}
}

pub use imp::*;
