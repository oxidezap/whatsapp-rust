use std::sync::{Arc, Mutex};

use crate::HistorySyncMetadata;
use wacore::types::byte_roles::OnDemandHistoryDigest;

/// Identity of one self-sent history notification, scoped to the Client account.
/// Stanza IDs alone are not unique: deduplicate on all three fields, and keep
/// each account's records separate. Device components are preserved verbatim.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistorySyncKey {
    pub chat: String,
    pub sender: String,
    pub id: String,
}

impl HistorySyncKey {
    pub fn new(chat: impl Into<String>, sender: impl Into<String>, id: impl Into<String>) -> Self {
        Self {
            chat: chat.into(),
            sender: sender.into(),
            id: id.into(),
        }
    }
}

/// Opt-in durable notification recovery, independent of [`crate::HistorySyncCaptureHook`].
///
/// The SDK first stores the decrypted protocol-message carrier in its bounded
/// pending-inbound journal, then awaits `on_notification` and admission to the
/// bounded history work queue before acknowledging the message carrier. Queue
/// saturation or capture failure keeps the journal for server redelivery without
/// repeating Signal decryption. Downloads run on the history worker, sharing its
/// two-task limit with explicit replay; the `hist_sync` receipt additionally
/// waits for `on_compressed_chunk` and successful parsing.
///
/// After the carrier ACK, the host owns recovery if the worker fails or the
/// process stops. Keep the notification and schedule retries through
/// [`crate::Client::replay_history_sync_notification`] until the chunk is durable;
/// do not depend on server redelivery or the SDK journal surviving its cleanup.
///
/// Implementations must commit before returning `Ok`, be idempotent, and reject
/// an existing key with different bytes. Callbacks can repeat after failure,
/// cancellation, reconnect or a lost receipt. Store metadata together with the
/// bytes; fields are untrusted sender claims, not validated file properties.
///
/// Live redelivery after a completed chunk is not a new chunk. Admission and
/// `on_notification` still run for each accepted delivery, and the completion
/// receipt is attempted again, but an exact completed live `ON_DEMAND` copy
/// does not repeat `on_compressed_chunk`, the independent capture callback, or
/// the history event. A copy whose chunk callback, capture callback, or
/// ancillary secret or tc-token write failed is not completed in this sense
/// and processes in full on redelivery.
/// Notifications contain media keys and possibly inline history: protect them
/// as account data, and do not log their contents.
///
/// Only self-sent notifications are captured. Skip/admission rejection still
/// intentionally acknowledges without calling either hook. Registration enables
/// the same bounded inbound journal/admission used by [`crate::InboundDurabilityHook`]
/// for encrypted messages, even without that hook; unsupported backends fail
/// construction. No live-message consumer hook is installed implicitly.
///
/// `on_notification` backpressures the receive commit pipeline; chunk callbacks
/// run on the history worker or a host replay. Do not call blocking client
/// operations from a hook. Failed pending writes remain in
/// bounded resident retention for this Client; surviving process termination
/// requires either the journal or the host notification write to have committed.
/// Durability strength depends on the selected backend/storage configuration.
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
pub trait HistorySyncDurabilityHook: wacore::sync_marker::MaybeSendSync {
    /// Retain the complete encoded `HistorySyncNotification`, including inline
    /// payload, before attempting download, processing, or a positive receipt.
    async fn on_notification(
        &self,
        key: &HistorySyncKey,
        metadata: &HistorySyncMetadata<'_>,
        notification: &[u8],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;

    /// Retain the decrypted, zlib-compressed chunk before its receipt. Parsing
    /// follows this callback; malformed chunks remain unacknowledged.
    async fn on_compressed_chunk(
        &self,
        key: &HistorySyncKey,
        metadata: &HistorySyncMetadata<'_>,
        compressed: &[u8],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;
}

/// Fixed-size record of completed live `ON_DEMAND` digests for one
/// registration. Eviction past capacity loses a coalescing chance, never data.
struct CompletedOnDemandRing {
    digests: [OnDemandHistoryDigest; 16],
    next: usize,
    len: usize,
}

impl Default for CompletedOnDemandRing {
    fn default() -> Self {
        Self {
            digests: [OnDemandHistoryDigest::from_bytes([0; 32]); 16],
            next: 0,
            len: 0,
        }
    }
}

impl CompletedOnDemandRing {
    fn contains(&self, digest: &OnDemandHistoryDigest) -> bool {
        self.digests[..self.len]
            .iter()
            .any(|completed| completed == digest)
    }

    fn record(&mut self, digest: OnDemandHistoryDigest) {
        if self.contains(&digest) {
            return;
        }
        self.digests[self.next] = digest;
        self.next = (self.next + 1) % self.digests.len();
        self.len = (self.len + 1).min(self.digests.len());
    }
}

/// One installed durability hook plus its completed-copy record. The Client
/// holds this behind a box inside a `OnceLock`, so the ring allocation exists
/// only while a hook is registered.
pub(crate) struct HistoryDurabilityRegistration {
    hook: Arc<dyn HistorySyncDurabilityHook>,
    completed_on_demand: Mutex<CompletedOnDemandRing>,
}

impl HistoryDurabilityRegistration {
    pub(crate) fn new(hook: Arc<dyn HistorySyncDurabilityHook>) -> Self {
        Self {
            hook,
            completed_on_demand: Mutex::new(CompletedOnDemandRing::default()),
        }
    }

    pub(crate) fn hook(&self) -> &Arc<dyn HistorySyncDurabilityHook> {
        &self.hook
    }

    pub(crate) fn completed_on_demand_contains(&self, digest: &OnDemandHistoryDigest) -> bool {
        self.completed_on_demand
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(digest)
    }

    pub(crate) fn record_completed_on_demand(&self, digest: OnDemandHistoryDigest) {
        self.completed_on_demand
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record(digest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct StubHook;

    #[async_trait::async_trait]
    impl HistorySyncDurabilityHook for StubHook {
        async fn on_notification(
            &self,
            _key: &HistorySyncKey,
            _metadata: &HistorySyncMetadata<'_>,
            _notification: &[u8],
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            Ok(())
        }

        async fn on_compressed_chunk(
            &self,
            _key: &HistorySyncKey,
            _metadata: &HistorySyncMetadata<'_>,
            _compressed: &[u8],
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            Ok(())
        }
    }

    #[test]
    fn completed_ring_stays_bounded_and_deduplicates() {
        let registration = HistoryDurabilityRegistration::new(Arc::new(StubHook));
        let digest = |byte: u8| OnDemandHistoryDigest::from_bytes([byte; 32]);
        assert!(!registration.completed_on_demand_contains(&digest(0)));
        for byte in 1..=40u8 {
            registration.record_completed_on_demand(digest(byte));
        }
        registration.record_completed_on_demand(digest(40));
        assert!(!registration.completed_on_demand_contains(&digest(1)));
        assert!(registration.completed_on_demand_contains(&digest(40)));
    }
}
