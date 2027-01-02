/// Failure while recording or persisting LID and phone-number mappings.
#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum MappingLearningError {
    #[error("client ownership unavailable during mapping persistence")]
    ClientUnavailable,
    #[error("owned mapping learning worker stopped")]
    WorkerStopped,
    #[error("single mapping persistence received multiple rows")]
    InvalidSingleBatch,
    #[error("persisting LID-PN mapping: {0}")]
    StoreSingle(#[source] MappingStoreError),
    #[error("persisting LID-PN mapping batch: {0}")]
    StoreBatch(#[source] MappingStoreError),
    #[error("reading a durable LID-PN mapping: {0}")]
    StoreRead(#[source] MappingStoreError),
    #[error("LID-PN phone ownership timestamp cannot be advanced")]
    OrderingExhausted,
}

/// A scoped learn stopped at mutation admission because its scope moved
/// or retired before any side effect. Split from `Learn` so the scoped
/// caller (the cold DM lookup) can stop its send stale instead of
/// falling back on a verdict learned under a successor account.
#[derive(Debug)]
pub(crate) enum ScopedLearnError {
    Stale,
    Learn(MappingLearningError),
}

impl From<MappingLearningError> for ScopedLearnError {
    fn from(error: MappingLearningError) -> Self {
        ScopedLearnError::Learn(error)
    }
}

/// Storage failure while persisting a LID-to-phone-number mapping.
#[derive(Debug)]
pub struct MappingStoreError(Box<wacore::store::error::StoreError>);

impl MappingStoreError {
    pub(crate) fn new(error: wacore::store::error::StoreError) -> Self {
        Self(Box::new(error))
    }

    /// The backend error retained by the mapping operation.
    pub fn store_error(&self) -> &wacore::store::error::StoreError {
        self.0.as_ref()
    }
}

impl std::fmt::Display for MappingStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self.store_error(), f)
    }
}

impl std::error::Error for MappingStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.store_error())
    }
}

impl std::fmt::Debug for MappingLearningError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}
