use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

type WitnessMap = Mutex<HashMap<Arc<str>, Weak<PhoneWitness>>>;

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
                .is_some_and(|entry| std::ptr::eq(entry.as_ptr(), self))
            {
                entries.remove(&self.lid);
            }
        }
    }
}

impl PhoneWitnesses {
    pub(super) fn names_different_phone(&self, lid: &str, phone: &str) -> bool {
        let current = self.0.get().and_then(|index| {
            index
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(lid)
                .and_then(Weak::upgrade)
        });
        current.is_some_and(|entry| entry.is_current() && entry.phone.as_ref() != phone)
    }

    pub(super) fn observe(&self, lid: &Arc<str>, phone: &Arc<str>) -> Option<Arc<PhoneWitness>> {
        let index = self.0.get_or_init(Arc::default);
        let mut entries = index.lock().unwrap_or_else(|error| error.into_inner());
        let previous = entries.get(lid).and_then(Weak::upgrade);
        let witness = match &previous {
            Some(entry) if entry.phone == *phone => Some(Arc::clone(entry)),
            Some(_) => None,
            None => {
                let entry = Arc::new(PhoneWitness {
                    lid: Arc::clone(lid),
                    phone: Arc::clone(phone),
                    revoked: AtomicBool::new(false),
                    index: Arc::downgrade(index),
                });
                entries.insert(Arc::clone(lid), Arc::downgrade(&entry));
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
        let entry = entries.get(lid)?.upgrade()?;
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
            for entry in entries.into_values().filter_map(|entry| entry.upgrade()) {
                entry.revoked.store(true, Ordering::Release);
            }
        }
    }

    pub(super) fn heap_bytes(&self) -> usize {
        self.0.get().map_or(0, |index| {
            let entries = index.lock().unwrap_or_else(|error| error.into_inner());
            size_of::<WitnessMap>()
                + entries.capacity() * size_of::<(Arc<str>, Weak<PhoneWitness>)>()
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
        let witness = index.observe(&lid, &phone).unwrap();
        assert_eq!(index.0.get().unwrap().lock().unwrap().len(), 1);
        drop(witness);
        assert!(index.0.get().unwrap().lock().unwrap().is_empty());
    }
}
