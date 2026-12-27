//! Scoped durable adoption and resume-only repair learns.

use super::*;

impl Client {
    /// Adopt a durable pair a precedence verdict selected. The
    /// worker revalidates the durable row and its precedence under
    /// the mutation guard, so a mapping learned after the verdict
    /// is never overwritten by the captured selection.
    pub(crate) async fn adopt_durable_lid_pn_mapping_scoped(
        &self,
        lid: &str,
        phone_number: &str,
        scope: crate::send::ColdLidScope,
    ) -> Result<(), ScopedLearnError> {
        let client =
            self.self_weak
                .get()
                .and_then(|weak| weak.upgrade())
                .ok_or(ScopedLearnError::Learn(
                    MappingLearningError::ClientUnavailable,
                ))?;
        client
            .spawn_owned_lid_pn_learning(
                vec![(lid.to_owned(), phone_number.to_owned())],
                LearningSource::Usync,
                MappingLearningMode::adopt_durable(),
                None,
                Some(scope),
            )
            .await
            .map_err(|_| ScopedLearnError::Learn(MappingLearningError::WorkerStopped))?
            .map(|_| ())
    }

    /// Resume-only repair for a cached pair whose migration is
    /// pending or whose mapping is not yet durable. Admission is
    /// nonblocking: if another learn holds the mutation lock or
    /// device ownership, the pair stays pending and the caller
    /// proceeds on the cached mapping. The worker revalidates that
    /// the captured pair is still current and reciprocal before
    /// recording anything, so it never replays a stale alias over
    /// a newer mapping.
    pub(crate) async fn resume_lid_pn_migration_scoped(
        &self,
        lid: &str,
        phone_number: &str,
        scope: crate::send::ColdLidScope,
    ) -> Result<(), ScopedLearnError> {
        let client =
            self.self_weak
                .get()
                .and_then(|weak| weak.upgrade())
                .ok_or(ScopedLearnError::Learn(
                    MappingLearningError::ClientUnavailable,
                ))?;
        client
            .spawn_owned_lid_pn_learning(
                vec![(lid.to_owned(), phone_number.to_owned())],
                LearningSource::Usync,
                MappingLearningMode::resume_only(),
                None,
                Some(scope),
            )
            .await
            .map_err(|_| ScopedLearnError::Learn(MappingLearningError::WorkerStopped))?
            .map(|_| ())
    }
}
