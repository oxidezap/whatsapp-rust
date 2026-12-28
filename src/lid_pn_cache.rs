//! LID/phone identity records and the client's internal cache.
//!
//! Identity records remain public. The cache implementation is exposed only with
//! `bench-harness` for repository benchmarks.

mod implementation;

pub(crate) use implementation::{
    LidPnMutationGuard, PictureHashCandidate, PictureHashMatch, PicturePhoneOwner, yield_once,
};

pub use wacore::types::{LearningSource, LidPnEntry};

pub(crate) fn is_stale_source(source: LearningSource) -> bool {
    matches!(
        source,
        LearningSource::MigrationSyncOld | LearningSource::BlocklistInactive
    )
}

pub(crate) fn is_ranked_historical_alias(entry: &LidPnEntry) -> bool {
    entry.created_at < 0 && is_stale_source(entry.learning_source)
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
