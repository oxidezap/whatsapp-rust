use super::{
    Client, LidPnEntry, LidPnMappingEntry, MigrationWork, RecordOutcome, mapping_to_entry,
};
use crate::lid_pn_cache::{LidPnMutationGuard, WarmPending};
use std::collections::HashSet;

impl Client {
    pub(super) async fn restore_warm_snapshot(
        &self,
        mut rows: Vec<LidPnMappingEntry>,
        pending: WarmPending<'_>,
    ) {
        let (aliases, unresolved) = self.snapshot_phone_aliases(&mut rows).await;
        let entries = rows.into_iter().map(|mut row| {
            let owner = !aliases.contains(&row.lid);
            if owner {
                row.created_at = row.updated_at;
            }
            (mapping_to_entry(row), owner)
        });
        self.lid_pn_cache.warm_up_impl(entries, pending).await;
        if !unresolved.is_empty() {
            let guard = self.lid_pn_cache.lock_mutation().await;
            for phone in unresolved {
                self.lid_pn_cache
                    .remember_unresolved_phone(phone.into(), &guard)
                    .await;
            }
        }
    }

    async fn snapshot_phone_aliases(
        &self,
        rows: &mut [LidPnMappingEntry],
    ) -> (HashSet<String>, Vec<String>) {
        // Both built-in stores order phone claims by updated_at. Ask the
        // backend itself for a winner only when the latest claims tie.
        rows.sort_unstable_by(|a, b| {
            a.phone_number
                .cmp(&b.phone_number)
                .then_with(|| b.updated_at.cmp(&a.updated_at))
        });
        let mut aliases = HashSet::new();
        let mut unresolved = Vec::new();
        for group in rows.chunk_by(|a, b| a.phone_number == b.phone_number) {
            let first = &group[0];
            let tied = group
                .get(1)
                .is_some_and(|next| next.updated_at == first.updated_at);
            let canonical = if tied {
                self.persistence_manager
                    .backend()
                    .get_pn_mapping(&first.phone_number)
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };
            let owner = if tied {
                canonical
                    .as_ref()
                    .filter(|row| row.updated_at == first.updated_at)
                    .map(|row| row.lid.as_str())
            } else {
                Some(first.lid.as_str())
            };
            if owner.is_none() {
                unresolved.push(first.phone_number.clone());
            }
            aliases.extend(
                group
                    .iter()
                    .filter(|row| Some(row.lid.as_str()) != owner)
                    .map(|row| row.lid.clone()),
            );
        }
        (aliases, unresolved)
    }

    pub(crate) async fn resolve_device_contact_hash(
        &self,
        hash: [u8; 3],
    ) -> Option<std::sync::Arc<str>> {
        if let Some(lid) = self.lid_pn_cache.lid_for_contact_hash(hash).await {
            return Some(lid);
        }
        let phone = self.lid_pn_cache.unresolved_phone_for_hash(hash).await?;
        self.get_lid_pn_entry_by_user(&phone, false)
            .await
            .ok()
            .flatten()
            .map(|entry| entry.lid)
    }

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

        let Some(mut mapping) = mapping else {
            return Ok(None);
        };

        let owner = if is_lid {
            backend
                .get_pn_mapping(&mapping.phone_number)
                .await
                .map(|row| {
                    row.is_some_and(|row| {
                        row.lid == mapping.lid && row.updated_at == mapping.updated_at
                    })
                })
                .ok()
        } else {
            Some(true)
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
        let Some(owner) = owner else {
            let entry = mapping_to_entry(mapping);
            self.lid_pn_cache
                .remember_unresolved_phone(entry.phone_number.clone(), &guard)
                .await;
            return Ok(Some(entry));
        };
        if owner {
            mapping.created_at = mapping.updated_at;
        }
        let entry = mapping_to_entry(mapping);
        if owner {
            self.lid_pn_cache.restore_guarded(&entry, &guard).await;
        } else {
            self.lid_pn_cache
                .restore_reverse_guarded(&entry, &guard)
                .await;
        }
        // Hydration leaves migration pending and preserves a newer PN winner.
        let current = self.lid_pn_cache.get_entry(user, is_lid).await;
        Ok(Some(current.unwrap_or(entry)))
    }
}
