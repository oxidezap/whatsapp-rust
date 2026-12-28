use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use wacore::types::LearningSource;

type WitnessMap = Mutex<WitnessEntries>;

#[derive(Default)]
struct WitnessEntries {
    by_lid: HashMap<Arc<str>, WitnessEntry>,
    by_phone: HashMap<Arc<str>, WitnessEntry>,
}

struct WitnessEntry {
    witness: Weak<PhoneWitness>,
    observation: Option<LivePhoneObservation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LivePhoneObservation {
    pub(super) at: i64,
    pub(super) source: LearningSource,
}

/// A LID's last observed phone, retained only while a hash binding uses it.
#[derive(Default)]
pub(in super::super) struct PhoneWitnesses(OnceLock<Arc<WitnessMap>>);

pub(super) struct PhoneWitness {
    lid: Arc<str>,
    pub(super) phone: Arc<str>,
    revoked: AtomicBool,
    index: Weak<WitnessMap>,
}

impl PhoneWitness {
    pub(super) fn is_current(&self) -> bool {
        !self.revoked.load(Ordering::Acquire)
    }
}

impl Drop for PhoneWitness {
    fn drop(&mut self) {
        if let Some(index) = self.index.upgrade() {
            let mut entries = index.lock().unwrap_or_else(|error| error.into_inner());
            if entries
                .by_lid
                .get(&self.lid)
                .is_some_and(|entry| std::ptr::eq(entry.witness.as_ptr(), self))
            {
                entries.by_lid.remove(&self.lid);
            }
            entries.retire_phone(self);
        }
    }
}

impl WitnessEntries {
    fn retire_phone(&mut self, witness: &PhoneWitness) {
        if self
            .by_phone
            .get(&witness.phone)
            .is_some_and(|row| std::ptr::eq(row.witness.as_ptr(), witness))
        {
            self.by_phone.remove(&witness.phone);
        }
    }
}

impl PhoneWitnesses {
    pub(super) fn append_phones_with_hash(&self, key: u32, phones: &mut Vec<String>) {
        if let Some(index) = self.0.get() {
            let entries = index.lock().unwrap_or_else(|error| error.into_inner());
            phones.extend(
                entries
                    .by_phone
                    .iter()
                    .filter(|(phone, row)| {
                        row.witness.strong_count() != 0 && super::contact_hash_key(phone) == key
                    })
                    .map(|(phone, _)| phone.to_string()),
            );
        }
    }

    pub(super) fn correction_time(&self, witness: &PhoneWitness) -> Option<i64> {
        self.0
            .get()?
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .by_lid
            .get(&witness.lid)
            .filter(|entry| std::ptr::eq(entry.witness.as_ptr(), witness))?
            .observation
            .map(|observation| observation.at)
    }

    fn current(&self, lid: &str, updated_at: Option<i64>) -> Option<Arc<PhoneWitness>> {
        self.0
            .get()
            .and_then(|index| {
                index
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .by_lid
                    .get(lid)
                    .filter(|entry| {
                        updated_at.is_none_or(|bound| {
                            entry
                                .observation
                                .is_some_and(|observation| observation.at >= bound)
                        })
                    })
                    .and_then(|entry| entry.witness.upgrade())
            })
            .filter(|entry| entry.is_current())
    }

    pub(super) fn supersedes(&self, lid: &str, phone: &str, updated_at: i64) -> bool {
        self.current(lid, Some(updated_at))
            .is_some_and(|entry| entry.phone.as_ref() != phone)
    }

    pub(super) fn phone(&self, lid: &str) -> Option<Arc<str>> {
        self.current(lid, None)
            .map(|entry| Arc::clone(&entry.phone))
    }

    pub(super) fn correction_time_for(&self, lid: &str, phone: &str) -> Option<i64> {
        let witness = self.current(lid, None)?;
        if witness.phone.as_ref() != phone {
            return None;
        }
        self.correction_time(&witness)
    }

    pub(super) fn confirm_forward(
        &self,
        witness: &Arc<PhoneWitness>,
        observation: LivePhoneObservation,
    ) {
        let Some(index) = self.0.get() else { return };
        let mut entries = index.lock().unwrap_or_else(|error| error.into_inner());
        if entries
            .by_phone
            .get(&witness.phone)
            .and_then(|row| row.observation)
            .is_none_or(|previous| previous.at <= observation.at)
        {
            entries.by_phone.insert(
                Arc::clone(&witness.phone),
                WitnessEntry {
                    witness: Arc::downgrade(witness),
                    observation: Some(observation),
                },
            );
        }
    }

    pub(super) fn phone_owner(
        &self,
        phone: &str,
        bound: i64,
    ) -> Option<(Arc<str>, LivePhoneObservation)> {
        let (owner, observation) = {
            let entries = self
                .0
                .get()?
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let row = entries.by_phone.get(phone)?;
            let observation = row
                .observation
                .filter(|observation| observation.at >= bound)?;
            (row.witness.upgrade()?, observation)
        };
        owner
            .is_current()
            .then(|| (Arc::clone(&owner.lid), observation))
    }

    pub(super) fn observe(
        &self,
        lid: &Arc<str>,
        phone: &Arc<str>,
        observation: Option<LivePhoneObservation>,
    ) -> Option<Arc<PhoneWitness>> {
        let index = self.0.get_or_init(Arc::default);
        let mut entries = index.lock().unwrap_or_else(|error| error.into_inner());
        let previous = entries
            .by_lid
            .get(lid)
            .and_then(|entry| entry.witness.upgrade());
        let witness = match &previous {
            Some(entry) if entry.phone == *phone => {
                if let Some(indexed) = entries.by_lid.get_mut(lid)
                    && let Some(observation) = observation
                    && indexed
                        .observation
                        .is_none_or(|previous| previous.at <= observation.at)
                {
                    indexed.observation = Some(observation);
                }
                Some(Arc::clone(entry))
            }
            Some(_) => None,
            None => {
                let entry = Arc::new(PhoneWitness {
                    lid: Arc::clone(lid),
                    phone: Arc::clone(phone),
                    revoked: AtomicBool::new(false),
                    index: Arc::downgrade(index),
                });
                entries.by_lid.insert(
                    Arc::clone(lid),
                    WitnessEntry {
                        witness: Arc::downgrade(&entry),
                        observation,
                    },
                );
                Some(entry)
            }
        };
        // Dropping the last strong reference also takes the index lock.
        drop(entries);
        witness
    }

    pub(super) fn retire_different(&self, lid: &str, phone: &str, rank: i64) -> Option<Arc<str>> {
        let mut entries = self
            .0
            .get()?
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let row = entries.by_lid.get(lid)?;
        if row
            .observation
            .is_some_and(|observation| observation.at > rank)
        {
            return None;
        }
        let entry = row.witness.upgrade()?;
        let retired = (entry.phone.as_ref() != phone).then(|| {
            entry.revoked.store(true, Ordering::Release);
            entries.by_lid.remove(lid);
            entries.retire_phone(&entry);
            Arc::clone(&entry.phone)
        });
        drop(entries);
        retired
    }

    pub(in super::super) fn clear(&self) {
        if let Some(index) = self.0.get() {
            let entries =
                std::mem::take(&mut *index.lock().unwrap_or_else(|error| error.into_inner()));
            for entry in entries
                .by_lid
                .into_values()
                .filter_map(|entry| entry.witness.upgrade())
            {
                entry.revoked.store(true, Ordering::Release);
            }
        }
    }

    pub(super) fn heap_bytes(&self) -> usize {
        self.0.get().map_or(0, |index| {
            let entries = index.lock().unwrap_or_else(|error| error.into_inner());
            size_of::<WitnessMap>()
                + entries.by_lid.capacity() * size_of::<(Arc<str>, WitnessEntry)>()
                + entries.by_phone.capacity() * size_of::<(Arc<str>, WitnessEntry)>()
                + entries.by_lid.len() * size_of::<PhoneWitness>()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reverse_only_observations_do_not_displace_the_confirmed_phone_owner() {
        let index = PhoneWitnesses::default();
        let first = Arc::from("111111111111111");
        let alternate = Arc::from("111111111111112");
        let phone = Arc::from("12025550111");
        let observation = LivePhoneObservation {
            at: 1,
            source: LearningSource::Usync,
        };
        let confirmed = index.observe(&first, &phone, Some(observation)).unwrap();
        index.confirm_forward(&confirmed, observation);
        let alternate = index
            .observe(&alternate, &phone, Some(observation))
            .unwrap();
        assert_eq!(index.phone_owner(&phone, 1), Some((first, observation)));
        let observation = LivePhoneObservation {
            at: 1,
            source: LearningSource::BlocklistActive,
        };
        index.confirm_forward(&alternate, observation);
        assert_eq!(
            index.phone_owner(&phone, 1),
            Some((Arc::clone(&alternate.lid), observation))
        );
    }

    #[test]
    fn witness_index_releases_the_key_with_the_last_binding() {
        let index = PhoneWitnesses::default();
        let lid = Arc::from("111111111111111");
        let phone = Arc::from("12025550111");
        let witness = index.observe(&lid, &phone, None).unwrap();
        assert_eq!(index.0.get().unwrap().lock().unwrap().by_lid.len(), 1);
        drop(witness);
        assert!(index.0.get().unwrap().lock().unwrap().by_lid.is_empty());
    }
}
