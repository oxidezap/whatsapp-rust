use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

type WitnessMap = Mutex<HashMap<Arc<str>, WitnessEntry>>;

struct WitnessEntry {
    witness: Weak<PhoneWitness>,
    correction_at: Option<i64>,
    phone: Arc<str>,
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
                .get(&self.lid)
                .is_some_and(|entry| std::ptr::eq(entry.witness.as_ptr(), self))
            {
                entries.remove(&self.lid);
            }
        }
    }
}

impl PhoneWitnesses {
    pub(super) fn correction_time(&self, witness: &PhoneWitness) -> Option<i64> {
        self.0
            .get()?
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&witness.lid)
            .filter(|entry| std::ptr::eq(entry.witness.as_ptr(), witness))?
            .correction_at
    }

    fn current(&self, lid: &str, updated_at: Option<i64>) -> Option<Arc<PhoneWitness>> {
        self.0
            .get()
            .and_then(|index| {
                index
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .get(lid)
                    .filter(|entry| {
                        updated_at
                            .is_none_or(|bound| entry.correction_at.is_some_and(|at| at >= bound))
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

    pub(super) fn phone_owner(
        &self,
        phone: &str,
        bound: i64,
    ) -> Result<Option<(Arc<str>, i64)>, ()> {
        let Some(index) = self.0.get() else {
            return Ok(None);
        };
        let selected = {
            let entries = index.lock().unwrap_or_else(|error| error.into_inner());
            let mut candidates = entries.values().filter_map(|entry| {
                let at = entry.correction_at?;
                (entry.phone.as_ref() == phone && at >= bound && entry.witness.strong_count() != 0)
                    .then_some((&entry.witness, at))
            });
            let Some(mut best) = candidates.next() else {
                return Ok(None);
            };
            let mut tied = false;
            for candidate in candidates {
                match candidate.1.cmp(&best.1) {
                    std::cmp::Ordering::Greater => {
                        best = candidate;
                        tied = false;
                    }
                    std::cmp::Ordering::Equal => tied = true,
                    std::cmp::Ordering::Less => {}
                }
            }
            if tied {
                return Err(());
            }
            best.0.upgrade().map(|witness| (witness, best.1))
        };
        Ok(selected
            .filter(|(witness, _)| witness.is_current())
            .map(|(witness, at)| (Arc::clone(&witness.lid), at)))
    }

    pub(super) fn observe(
        &self,
        lid: &Arc<str>,
        phone: &Arc<str>,
        correction_at: Option<i64>,
    ) -> Option<Arc<PhoneWitness>> {
        let index = self.0.get_or_init(Arc::default);
        let mut entries = index.lock().unwrap_or_else(|error| error.into_inner());
        let previous = entries.get(lid).and_then(|entry| entry.witness.upgrade());
        let witness = match &previous {
            Some(entry) if entry.phone == *phone => {
                if let Some(indexed) = entries.get_mut(lid) {
                    indexed.correction_at = indexed.correction_at.max(correction_at);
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
                entries.insert(
                    Arc::clone(lid),
                    WitnessEntry {
                        witness: Arc::downgrade(&entry),
                        correction_at,
                        phone: Arc::clone(phone),
                    },
                );
                Some(entry)
            }
        };
        // Dropping the last strong reference also takes the index lock.
        drop(entries);
        witness
    }

    pub(super) fn retire_different(&self, lid: &str, phone: &str) -> Option<Arc<str>> {
        let mut entries = self
            .0
            .get()?
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let entry = entries.get(lid)?.witness.upgrade()?;
        let retired = (entry.phone.as_ref() != phone).then(|| {
            entry.revoked.store(true, Ordering::Release);
            entries.remove(lid);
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
                + entries.capacity() * size_of::<(Arc<str>, WitnessEntry)>()
                + entries.len() * size_of::<PhoneWitness>()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn witness_index_releases_the_key_with_the_last_binding() {
        let index = PhoneWitnesses::default();
        let lid = Arc::from("111111111111111");
        let phone = Arc::from("12025550111");
        let witness = index.observe(&lid, &phone, None).unwrap();
        assert_eq!(index.0.get().unwrap().lock().unwrap().len(), 1);
        drop(witness);
        assert!(index.0.get().unwrap().lock().unwrap().is_empty());
    }
}
