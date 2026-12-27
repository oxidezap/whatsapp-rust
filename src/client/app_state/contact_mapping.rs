use super::AppStateClientPersistence;
use crate::lid_pn_cache::LearningSource;
use wacore::store::error::{Result, StoreError};

impl AppStateClientPersistence {
    pub(super) async fn persist_observed_lid_pn_mappings(
        &self,
        mappings: Vec<(String, String)>,
    ) -> Result<()> {
        let client = self.client.upgrade().ok_or_else(|| {
            StoreError::Io(std::io::Error::other(
                "app-state client dropped before mapping persistence",
            ))
        })?;
        client
            .add_lid_pn_mappings(mappings, LearningSource::Other)
            .await
            .map(|_| ())
            .map_err(|error| StoreError::Io(std::io::Error::other(error.to_string())))
    }
}
