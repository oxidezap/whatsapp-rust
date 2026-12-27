//! Scoped durable adoption and resume-only repair learns.

use super::*;

impl Client {
    /// Adopt a durable pair selected by a precedence verdict.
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

    /// Resume pending publication or migration for a cached pair.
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
