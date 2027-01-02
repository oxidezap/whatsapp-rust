//! LID-PN (Linked ID to Phone Number) Types
//!
//! This module provides types for mapping between WhatsApp's Linked IDs (LIDs)
//! and phone numbers. The cache is used for Signal address resolution - WhatsApp Web
//! uses LID-based addresses for Signal sessions when available.
//!
//! The cache maintains bidirectional mappings:
//! - LID -> Entry (for getting phone number from LID)
//! - Phone Number -> Entry (for getting LID from phone number)
//!
//! When multiple LIDs exist for the same phone number (rare), the most recent one
//! (by `created_at` timestamp) is considered "current".

use serde::Serialize;
use std::sync::Arc;
use wacore_binary::Jid;

/// The source from which a LID-PN mapping was learned.
///
/// The source is load-bearing, not just provenance: it selects the write
/// policy applied when the pair reaches the cache — see `lid_pn_write_policy`
/// in the `whatsapp-rust` client, which mirrors WhatsApp Web's
/// `createLidPnMappings` `switch (learningSource)`. Peer-message sources only
/// seed unseen LIDs, without re-querying conflicts. Latest-LID sources overwrite
/// on any change; observational bulk sources (`Other` and friends, WA Web
/// `"other"`) only seed new LIDs and re-resolve conflicts via a live query;
/// known-stale sources are stamped `created_at = 0` so they never outrank a
/// fresher mapping for the same phone (the PN→LID resolution direction; the
/// LID→PN reverse map always takes the latest write).
#[derive(Debug, Clone, Copy, PartialEq, Eq, crate::WireEnum)]
pub enum LearningSource {
    /// Mapping learned from usync (device sync) query response
    #[wire = "usync"]
    Usync,
    /// Mapping learned from incoming message with sender_lid attribute (sender is PN)
    #[wire = "peer_pn_message"]
    PeerPnMessage,
    /// Mapping learned from `sender_pn` on a LID message or
    /// `peer_recipient_pn` on a self-synced LID DM. Only seeds unseen LIDs.
    #[wire = "peer_lid_message"]
    PeerLidMessage,
    /// Mapping learned when looking up recipient's latest LID
    #[wire = "recipient_latest_lid"]
    RecipientLatestLid,
    /// Mapping learned from latest history sync migration
    #[wire = "migration_sync_latest"]
    MigrationSyncLatest,
    /// Mapping learned from old history sync records
    #[wire = "migration_sync_old"]
    MigrationSyncOld,
    /// Mapping learned from active blocklist entry
    #[wire = "blocklist_active"]
    BlocklistActive,
    /// Mapping learned from inactive blocklist entry
    #[wire = "blocklist_inactive"]
    BlocklistInactive,
    /// Mapping learned from device pairing (own JID <-> LID)
    #[wire = "pairing"]
    Pairing,
    /// Mapping learned from device notification (when `lid` attribute present)
    #[wire = "device_notification"]
    DeviceNotification,
    /// Mapping learned from other/unknown source
    #[wire_default]
    #[wire = "other"]
    Other,
}

impl LearningSource {
    /// Parse from database string (unknown values map to Other)
    pub fn parse(s: &str) -> Self {
        Self::try_from(s).unwrap_or(Self::Other)
    }
}

/// An entry in the LID-PN cache containing the full mapping information.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LidPnEntry {
    /// The LID user part (e.g., "100000012345678").
    /// `Arc<str>`: the cache stores each mapping under both directions, so the
    /// identifier strings are shared between the entry and the cache keys
    /// instead of re-allocated per copy (this cache is unbounded by design).
    pub lid: Arc<str>,
    /// The phone number user part (e.g., "559980000001")
    pub phone_number: Arc<str>,
    /// Unix timestamp when the mapping was first learned
    pub created_at: i64,
    /// The source from which this mapping was learned
    pub learning_source: LearningSource,
}

impl crate::stats::HeapSize for LidPnEntry {
    /// The identifier strings are shared with the cache keys (`Arc<str>`), so
    /// counting them here means the report must not count the keys again.
    fn heap_bytes(&self) -> usize {
        self.lid.len() + self.phone_number.len()
    }
}

impl LidPnEntry {
    /// Create a new entry with the current timestamp
    pub fn new(
        lid: impl Into<Arc<str>>,
        phone_number: impl Into<Arc<str>>,
        learning_source: LearningSource,
    ) -> Self {
        let now = crate::time::now_secs();

        Self {
            lid: lid.into(),
            phone_number: phone_number.into(),
            created_at: now,
            learning_source,
        }
    }

    /// Create an entry with a specific timestamp
    pub fn with_timestamp(
        lid: impl Into<Arc<str>>,
        phone_number: impl Into<Arc<str>>,
        created_at: i64,
        learning_source: LearningSource,
    ) -> Self {
        Self {
            lid: lid.into(),
            phone_number: phone_number.into(),
            created_at,
            learning_source,
        }
    }
}

/// Payload for `Event::LidPnMappingsStored`.
///
/// Contains only pairs that became the stored owner of their phone or LID
/// in this batch, including a surviving pair that regained a phone when
/// its previous owner moved to another number. Rewriting an unchanged
/// pair does not emit an event.
///
/// Delivery is best-effort, like every bus event: a handler that refuses
/// or a storage read that fails while constructing the batch can drop it,
/// so a consumer that cannot tolerate a gap reconciles from the stored
/// mappings instead of treating this as a durable log.
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct LidPnMappingsStored {
    /// Changed pairs, read after the storage write acknowledged the batch.
    pub mappings: Vec<StoredLidPnMapping>,
}

/// One durable LID and phone number pair reported by [`LidPnMappingsStored`].
#[derive(Debug, Clone, Serialize, bon::Builder)]
#[non_exhaustive]
pub struct StoredLidPnMapping {
    /// The LID.
    pub lid: Jid,
    /// The phone number now associated with the LID.
    pub phone: Jid,
    /// Source that taught the client this mapping, as stored (for example
    /// `usync`, `migration_sync_latest` or `other`).
    pub learning_source: String,
    /// Previous LID stored for this phone number, when it was different.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_lid: Option<Jid>,
    /// Previous phone number stored for this LID, when it was different.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_phone: Option<Jid>,
    /// Whether this pair owns the phone number. A historical LID learned
    /// for an already-owned phone is reported with this unset: it resolves
    /// by LID, but the phone still belongs to `previous_lid`.
    pub is_phone_owner: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_learning_source_serialization() {
        let sources = [
            (LearningSource::Usync, "usync"),
            (LearningSource::PeerPnMessage, "peer_pn_message"),
            (LearningSource::PeerLidMessage, "peer_lid_message"),
            (LearningSource::RecipientLatestLid, "recipient_latest_lid"),
            (LearningSource::MigrationSyncLatest, "migration_sync_latest"),
            (LearningSource::MigrationSyncOld, "migration_sync_old"),
            (LearningSource::BlocklistActive, "blocklist_active"),
            (LearningSource::BlocklistInactive, "blocklist_inactive"),
            (LearningSource::Pairing, "pairing"),
            (LearningSource::DeviceNotification, "device_notification"),
            (LearningSource::Other, "other"),
        ];

        for (source, expected_str) in sources {
            assert_eq!(source.as_str(), expected_str);
            assert_eq!(LearningSource::parse(expected_str), source);
        }

        // Unknown string should map to Other
        assert_eq!(LearningSource::parse("unknown"), LearningSource::Other);
    }

    #[test]
    fn test_lid_pn_entry_new() {
        let entry = LidPnEntry::new(
            "100000012345678".to_string(),
            "559980000001".to_string(),
            LearningSource::Usync,
        );

        assert_eq!(&*entry.lid, "100000012345678");
        assert_eq!(&*entry.phone_number, "559980000001");
        assert_eq!(entry.learning_source, LearningSource::Usync);
        assert!(entry.created_at > 0);
    }

    #[test]
    fn test_lid_pn_entry_with_timestamp() {
        let entry = LidPnEntry::with_timestamp(
            "100000012345678".to_string(),
            "559980000001".to_string(),
            1234567890,
            LearningSource::Pairing,
        );

        assert_eq!(&*entry.lid, "100000012345678");
        assert_eq!(&*entry.phone_number, "559980000001");
        assert_eq!(entry.created_at, 1234567890);
        assert_eq!(entry.learning_source, LearningSource::Pairing);
    }
}
