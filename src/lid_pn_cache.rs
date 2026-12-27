//! LID/phone identity records and the client's internal cache.
//!
//! Identity records remain public. The cache implementation is exposed only with
//! `bench-harness` for repository benchmarks.

mod implementation;

pub(crate) use implementation::{
    LidPnMutationGuard, PictureHashCandidate, PictureHashMatch, PicturePhoneOwner, yield_once,
};

pub use wacore::types::{LearningSource, LidPnEntry};

#[cfg(feature = "bench-harness")]
#[doc(hidden)]
pub use implementation::{LidPnCache, LidPnMemory};

pub(crate) use implementation::{PersistedPairState, WarmPending};

#[cfg(not(feature = "bench-harness"))]
pub(crate) use implementation::LidPnCache;
