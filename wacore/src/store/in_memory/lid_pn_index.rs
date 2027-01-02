use super::InMemoryState;
use crate::store::lid_pn_changes::{LidPnChangeReporting, LidPnOwnerSnapshot, LidPnStoredChange};
use crate::store::traits::LidPnMappingEntry;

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

    pub(super) fn lid_pn_owner_snapshot(
        &self,
        phones: &[String],
        lids: &[String],
    ) -> LidPnOwnerSnapshot {
        LidPnOwnerSnapshot {
            by_phone: phones
                .iter()
                .map(|phone| {
                    let row = self
                        .pn_to_lid
                        .get(phone)
                        .and_then(|lid| self.lid_mappings.get(lid))
                        .cloned();
                    (phone.clone(), row)
                })
                .collect(),
            by_lid: lids
                .iter()
                .map(|lid| (lid.clone(), self.lid_mappings.get(lid).cloned()))
                .collect(),
        }
    }

    pub(super) fn put_lid_mappings_reporting(
        &mut self,
        entries: &[LidPnMappingEntry],
        reporting: LidPnChangeReporting,
    ) -> Vec<LidPnStoredChange> {
        if reporting == LidPnChangeReporting::Disabled || entries.is_empty() {
            for entry in entries {
                self.store_lid_mapping(entry);
            }
            return Vec::new();
        }
        let (mut phones, lids) = LidPnOwnerSnapshot::probe_keys(entries);
        let mut before = self.lid_pn_owner_snapshot(&[], &lids);
        for phone in before.previous_phones(entries) {
            if !phones.contains(&phone) {
                phones.push(phone);
            }
        }
        before.by_phone = self.lid_pn_owner_snapshot(&phones, &[]).by_phone;
        for entry in entries {
            self.store_lid_mapping(entry);
        }
        let after = self.lid_pn_owner_snapshot(&phones, &lids);
        before.diff(&after, entries)
    }

    pub(super) fn store_lid_mapping(&mut self, entry: &LidPnMappingEntry) {
        let previous = self.lid_mappings.insert(entry.lid.clone(), entry.clone());
        if let Some(previous) = previous
            && (previous.phone_number != entry.phone_number
                || previous.updated_at > entry.updated_at)
            && self.pn_to_lid.get(&previous.phone_number) == Some(&previous.lid)
        {
            let phone = previous.phone_number;
            // A phone can have historical LID rows. If the indexed owner
            // moves or falls behind, restore the newest surviving row.
            if let Some(owner) = self
                .lid_mappings
                .values()
                .filter(|row| row.phone_number == phone)
                .max_by(|a, b| (a.updated_at, &a.lid).cmp(&(b.updated_at, &b.lid)))
            {
                self.pn_to_lid.insert(phone, owner.lid.clone());
            } else {
                self.pn_to_lid.remove(&phone);
            }
        }
        let owner = self
            .pn_to_lid
            .get(&entry.phone_number)
            .and_then(|lid| self.lid_mappings.get(lid));
        if owner.is_none_or(|row| (entry.updated_at, &entry.lid) >= (row.updated_at, &row.lid)) {
            self.pn_to_lid
                .insert(entry.phone_number.clone(), entry.lid.clone());
        }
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
