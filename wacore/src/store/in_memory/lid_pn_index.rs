use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use super::InMemoryState;
use crate::store::lid_pn_changes::{
    LidPnBatchEntry, LidPnDelta, LidPnDeltaBuilder, lid_pn_batch, phone_owner_rank,
};
use crate::store::traits::LidPnMappingEntry;

fn rank(row: &LidPnMappingEntry) -> (i64, &str) {
    phone_owner_rank(row.updated_at, &row.lid)
}

impl InMemoryState {
    pub(super) fn pn_mapping(&self, phone: &str) -> Option<LidPnMappingEntry> {
        self.pn_to_lid
            .get(phone)
            .and_then(|lid| self.lid_mappings.get(lid))
            .cloned()
    }

    pub(super) fn all_lid_mappings(&self) -> Vec<LidPnMappingEntry> {
        self.lid_mappings.values().cloned().collect()
    }

    pub(super) fn put_lid_mappings(&mut self, entries: &[LidPnMappingEntry]) -> LidPnDelta {
        let mut delta = LidPnDeltaBuilder::default();
        let mut candidates = HashMap::<String, Option<(i64, &str)>>::new();
        let mut displaced = HashSet::new();
        for LidPnBatchEntry {
            row: entry,
            created_at,
        } in lid_pn_batch(entries)
        {
            let previous_phone = match self.lid_mappings.entry(entry.lid.clone()) {
                Entry::Occupied(mut slot) => {
                    let old = slot.get_mut();
                    if old.phone_number == entry.phone_number
                        && old.updated_at == entry.updated_at
                        && old.learning_source == entry.learning_source
                    {
                        continue;
                    }
                    if (old.phone_number != entry.phone_number || old.updated_at > entry.updated_at)
                        && self.pn_to_lid.get(&old.phone_number) == Some(&entry.lid)
                    {
                        displaced.insert(old.phone_number.clone());
                        candidates.entry(old.phone_number.clone()).or_default();
                    }
                    let phone = old.phone_number.clone();
                    old.phone_number.clone_from(&entry.phone_number);
                    old.learning_source.clone_from(&entry.learning_source);
                    old.updated_at = entry.updated_at;
                    Some(phone)
                }
                Entry::Vacant(slot) => {
                    slot.insert(LidPnMappingEntry {
                        created_at,
                        ..entry.clone()
                    });
                    None
                }
            };
            let candidate = candidates.entry(entry.phone_number.clone()).or_default();
            *candidate = (*candidate).max(Some(rank(entry)));
            delta.write(entry, previous_phone);
        }

        // Resolve every displaced owner in one pass over the surviving rows.
        if !displaced.is_empty() {
            for row in self.lid_mappings.values() {
                if displaced.contains(&row.phone_number)
                    && let Some(candidate) = candidates.get_mut(&row.phone_number)
                {
                    *candidate = (*candidate).max(Some(rank(row)));
                }
            }
        }
        for (phone, candidate) in candidates {
            let old = self.pn_to_lid.get(&phone);
            let owner = if displaced.contains(&phone) {
                candidate
            } else {
                let indexed = old.and_then(|lid| self.lid_mappings.get(lid));
                candidate.max(indexed.map(rank))
            };
            let before = old.cloned();
            let after = owner.map(|(_, lid)| lid.to_owned());
            if before != after {
                if let Some(lid) = &after {
                    self.pn_to_lid.insert(phone.clone(), lid.clone());
                } else {
                    self.pn_to_lid.remove(&phone);
                }
            }
            delta.owners(phone, before, after);
        }
        delta.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::in_memory::InMemoryBackend;
    use crate::store::traits::ProtocolStore;

    fn mapping(lid: &str, phone: &str, updated_at: i64) -> LidPnMappingEntry {
        LidPnMappingEntry {
            lid: lid.into(),
            phone_number: phone.into(),
            created_at: updated_at,
            updated_at,
            learning_source: "usync".into(),
        }
    }

    #[tokio::test]
    async fn historical_replay_keeps_the_newest_phone_owner() {
        let backend = InMemoryBackend::new();
        let phone = "12025550111";
        let older = mapping("100000001", phone, 0);
        let newer = mapping("100000002", phone, 10);
        backend.put_lid_mapping(&older).await.unwrap();
        backend.put_lid_mapping(&newer).await.unwrap();
        backend.put_lid_mapping(&older).await.unwrap();
        assert_eq!(
            backend.get_pn_mapping(phone).await.unwrap().unwrap().lid,
            newer.lid
        );

        let backend = InMemoryBackend::new();
        backend
            .put_lid_mappings(&[newer.clone(), older.clone()])
            .await
            .unwrap();
        assert_eq!(
            backend.get_pn_mapping(phone).await.unwrap().unwrap().lid,
            newer.lid
        );
        backend
            .put_lid_mapping(&mapping(&newer.lid, "12025550112", 11))
            .await
            .unwrap();
        assert_eq!(
            backend.get_pn_mapping(phone).await.unwrap().unwrap().lid,
            older.lid
        );
    }
}
