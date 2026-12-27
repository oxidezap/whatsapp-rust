use super::{CachedMapping, LidPnCache, pack_contact_hash};
use std::sync::Arc;

#[derive(Clone)]
pub(super) enum ContactHashEntry {
    Unique {
        lid: Arc<str>,
        phone: Option<Arc<str>>,
        checked: Option<u64>,
    },
    Ambiguous,
}

pub(crate) enum PictureHashMatch {
    Missing,
    Candidate(Arc<str>),
    Verified(Arc<str>),
    Ambiguous,
}

impl LidPnCache {
    pub(super) async fn contact_hash_stats(&self) -> wacore::stats::CollectionStats {
        if self.is_unbounded_local() {
            return self.contact_hash_to_lid.structural_stats().await;
        }
        // A bounded or custom mapping map can release its strings before the
        // index does. Charge the retained aliases even if another entry shares them.
        self.contact_hash_to_lid
            .memory_stats(|_, entry| match entry {
                ContactHashEntry::Unique { lid, phone, .. } => {
                    lid.len() + phone.as_ref().map_or(0, |pn| pn.len())
                }
                ContactHashEntry::Ambiguous => 0,
            })
            .await
    }

    pub(super) async fn remember_phone_hash(&self, entry: &CachedMapping) {
        self.remember_contact_hash(
            entry.phone_hash_key(),
            &entry.lid,
            Some(&entry.phone_number),
        )
        .await;
    }

    pub(super) async fn remember_contact_hash(
        &self,
        key: u32,
        lid: &Arc<str>,
        phone: Option<&Arc<str>>,
    ) {
        let next = match self.contact_hash_to_lid.get(&key).await {
            Some(ContactHashEntry::Unique {
                lid: previous,
                phone: old_phone,
                ..
            }) if old_phone.as_ref() == phone && previous == *lid => return,
            Some(ContactHashEntry::Unique {
                phone: old_phone, ..
            }) if phone.is_none() || old_phone.as_ref() != phone => ContactHashEntry::Ambiguous,
            Some(ContactHashEntry::Ambiguous) => return,
            _ => ContactHashEntry::Unique {
                lid: Arc::clone(lid),
                phone: phone.cloned(),
                checked: None,
            },
        };
        self.contact_hash_to_lid.insert(key, next).await;
    }

    /// Resolve a resident device-notification hash without selecting a known collision.
    pub(crate) async fn lid_for_contact_hash(&self, hash: [u8; 3]) -> Option<Arc<str>> {
        match self.contact_hash_to_lid.get(&pack_contact_hash(hash)).await {
            Some(ContactHashEntry::Unique { lid, .. }) => Some(lid),
            _ => None,
        }
    }

    pub(crate) async fn picture_hash_match(&self, hash: [u8; 3]) -> PictureHashMatch {
        match self.contact_hash_to_lid.get(&pack_contact_hash(hash)).await {
            Some(ContactHashEntry::Unique { lid, checked, .. }) => {
                if checked == Some(self.mutation_generation()) {
                    PictureHashMatch::Verified(lid)
                } else {
                    PictureHashMatch::Candidate(lid)
                }
            }
            Some(ContactHashEntry::Ambiguous) => PictureHashMatch::Ambiguous,
            None => PictureHashMatch::Missing,
        }
    }

    pub(crate) async fn mark_picture_hash_checked(
        &self,
        hash: [u8; 3],
        lid: &str,
        generation: u64,
    ) {
        let Some(_guard) = self.try_lock_mutation() else {
            return;
        };
        let key = pack_contact_hash(hash);
        if generation == self.mutation_generation()
            && let Some(ContactHashEntry::Unique {
                lid: cached_lid,
                phone,
                checked,
            }) = self.contact_hash_to_lid.get(&key).await
            && cached_lid.as_ref() == lid
            && checked != Some(generation)
        {
            self.contact_hash_to_lid
                .insert(
                    key,
                    ContactHashEntry::Unique {
                        lid: cached_lid,
                        phone,
                        checked: Some(generation),
                    },
                )
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn contact_hash_remembers_a_second_owner_instead_of_overwriting_it() {
        let cache = LidPnCache::new();
        let hash = [1, 2, 3];
        let key = pack_contact_hash(hash);
        let first: Arc<str> = "111111111111111".into();
        let second: Arc<str> = "222222222222222".into();
        cache.remember_contact_hash(key, &first, None).await;
        cache
            .mark_picture_hash_checked(hash, &first, cache.mutation_generation())
            .await;
        assert!(matches!(
            cache.picture_hash_match(hash).await,
            PictureHashMatch::Verified(_)
        ));
        cache.remember_contact_hash(key, &second, None).await;
        cache.remember_contact_hash(key, &first, None).await;
        assert!(matches!(
            cache.picture_hash_match(hash).await,
            PictureHashMatch::Ambiguous
        ));
        assert!(cache.lid_for_contact_hash(hash).await.is_none());
    }
}
