//! LID/phone identity records and the client's internal cache.
//!
//! Identity records remain public. The cache implementation is exposed only with
//! `bench-harness` for repository benchmarks.

mod implementation;

pub(crate) use implementation::{
    LidPnMutationGuard, PictureHashCandidate, PictureHashMatch, PicturePhoneOwner, yield_once,
};

pub use wacore::types::{LearningSource, LidPnEntry};

pub(crate) enum ContactMapping {
    Conflict,
    Compatible,
    Owner { rank: i64, source: LearningSource },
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
