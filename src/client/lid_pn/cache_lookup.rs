use super::{Client, LidPnEntry, MigrationWork, RecordOutcome, mapping_to_entry};
use crate::lid_pn_cache::{LidPnMutationGuard, is_ranked_historical_alias};

impl Client {
    pub(super) async fn record_durable_adoption(
        &self,
        lid: &str,
        phone: &str,
        guard: &LidPnMutationGuard<'_>,
    ) -> RecordOutcome {
        let Ok(Some(mut row)) = self
            .persistence_manager
            .backend()
            .get_pn_mapping(phone)
            .await
        else {
            return RecordOutcome::Skipped;
        };
        if row.lid != lid {
            return RecordOutcome::Skipped;
        }
        row.created_at = row.updated_at;
        let entry = mapping_to_entry(row);
        self.lid_pn_cache.restore_guarded(&entry, guard).await;
        self.lid_pn_cache
            .set_migration_pending(phone, lid, true)
            .await;
        RecordOutcome::Written {
            entry,
            work: MigrationWork::MigrationOnly,
        }
    }

    pub(crate) async fn get_lid_pn_entry_by_user(
        &self,
        user: &str,
        is_lid: bool,
    ) -> wacore::store::error::Result<Option<LidPnEntry>> {
        if let Some(entry) = self.lid_pn_cache.get_entry(user, is_lid).await {
            return Ok(Some(entry));
        }

        let backend = self.persistence_manager.backend();
        let mapping = if is_lid {
            backend.get_lid_mapping(user).await?
        } else {
            backend.get_pn_mapping(user).await?
        };

        let Some(mapping) = mapping else {
            return Ok(None);
        };

        let guard = self.lid_pn_cache.lock_mutation().await;
        if let Some(entry) = self.lid_pn_cache.get_entry(user, is_lid).await {
            return Ok(Some(entry));
        }
        if self
            .lid_pn_cache
            .phone_alias_retired(&mapping)
            .await
            .unwrap_or(false)
        {
            return Ok(if is_lid {
                self.lid_pn_cache.reciprocal_retained_mapping(user).await
            } else {
                None
            });
        }
        let entry = mapping_to_entry(mapping);
        if is_lid && is_ranked_historical_alias(&entry) {
            self.lid_pn_cache
                .restore_reverse_guarded(&entry, &guard)
                .await;
        } else {
            self.lid_pn_cache.restore_guarded(&entry, &guard).await;
        }
        // Hydration leaves migration pending and preserves a newer PN winner.
        let current = self.lid_pn_cache.get_entry(user, is_lid).await;
        Ok(Some(current.unwrap_or(entry)))
    }
}
