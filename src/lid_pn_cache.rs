//! LID/phone identity records and the client's internal cache.
//!
//! Identity records remain public. The cache implementation is exposed only with
//! `bench-harness` for repository benchmarks.

mod implementation;

#[cfg(feature = "bench-harness")]
impl LidPnCache {
    #[doc(hidden)]
    pub async fn bench_device_hash(&self, hash: [u8; 3]) -> Option<std::sync::Arc<str>> {
        match self.device_hash_target(hash).await? {
            DeviceHashTarget::Lid(lid, _) | DeviceHashTarget::PhoneHint(lid) => Some(lid),
        }
    }
}

pub(crate) use implementation::{
    LidPnMutationGuard, PictureHashCandidate, PictureHashMatch, PicturePhoneOwner, yield_once,
};

pub use wacore::types::{LearningSource, LidPnEntry};

pub(crate) enum ContactMapping {
    Conflict,
    Compatible,
    Owner(LidPnEntry),
}

pub(crate) enum DeviceHashTarget {
    Lid(std::sync::Arc<str>, Option<std::sync::Arc<str>>),
    PhoneHint(std::sync::Arc<str>),
}

pub(crate) fn is_stale_source(source: LearningSource) -> bool {
    matches!(
        source,
        LearningSource::MigrationSyncOld | LearningSource::BlocklistInactive
    )
}

pub(crate) fn is_ranked_historical_alias(source: LearningSource, rank: i64) -> bool {
    rank < 0 && is_stale_source(source)
}

/// A reverse-only alias can win the phone index when the old owner moves.
/// Index order alone cannot confirm it for picture delivery or device migration.
pub(crate) fn is_historical_mapping(row: &wacore::store::traits::LidPnMappingEntry) -> bool {
    is_ranked_historical_alias(LearningSource::parse(&row.learning_source), row.updated_at)
}

pub(crate) fn is_live_phone_authority(source: LearningSource) -> bool {
    matches!(
        source,
        LearningSource::Usync
            | LearningSource::RecipientLatestLid
            | LearningSource::MigrationSyncLatest
            | LearningSource::BlocklistActive
    )
}

#[cfg(feature = "bench-harness")]
#[doc(hidden)]
pub use implementation::{LidPnCache, LidPnMemory};

pub(crate) use implementation::{PersistedPairState, WarmPending};

#[cfg(not(feature = "bench-harness"))]
pub(crate) use implementation::LidPnCache;
