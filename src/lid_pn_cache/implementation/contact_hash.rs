use super::{CachedMapping, LidPnCache};
use portable_atomic::AtomicU64;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use wacore::store::cache::CacheResult;
use wacore::store::signal_cache::{IdentityContinuity, IdentityContinuityChange};

// Keep a bound per cache key as well as the configured bound on cache keys.
const MAX_BINDINGS_PER_HASH: usize = 4;

#[inline]
pub(super) fn pack_contact_hash(hash: [u8; 3]) -> u32 {
    u32::from_be_bytes([0, hash[0], hash[1], hash[2]])
}

#[inline]
pub(super) fn contact_hash_key(user: &str) -> u32 {
    pack_contact_hash(wacore::crypto::contact_notification_hash(user))
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ContactHashBinding {
    pub(crate) lid: Arc<str>,
    pub(crate) phone: Option<Arc<str>>,
    observed_at: u64,
}

impl ContactHashBinding {
    fn same_alias(&self, other: &Self) -> bool {
        self.phone == other.phone && (self.phone.is_some() || self.lid == other.lid)
    }

    fn identifier_bytes(&self) -> usize {
        self.lid.len() + self.phone.as_ref().map_or(0, |phone| phone.len())
    }
}

#[derive(Clone)]
pub(super) struct ContactHashEntry {
    // Device refresh already uses the last published owner. The picture
    // resolver checks the aliases separately before emitting a public event.
    device_lid: Option<Arc<str>>,
    first: Option<ContactHashBinding>,
    others: Option<Arc<Vec<ContactHashBinding>>>,
    overflow: bool,
    checked_generation: Option<u64>,
}

impl ContactHashEntry {
    fn add(&mut self, binding: ContactHashBinding) {
        self.device_lid = Some(Arc::clone(&binding.lid));
        if let Some(first) = &mut self.first {
            if first.same_alias(&binding) {
                if *first != binding {
                    *first = binding;
                    self.checked_generation = None;
                }
                return;
            }
        } else {
            self.first = Some(binding);
            self.checked_generation = None;
            return;
        }
        let others = Arc::make_mut(self.others.get_or_insert_with(Arc::default));
        if let Some(existing) = others.iter_mut().find(|entry| entry.same_alias(&binding)) {
            if *existing != binding {
                *existing = binding;
                self.checked_generation = None;
            }
        } else {
            self.checked_generation = None;
            if others.len() < MAX_BINDINGS_PER_HASH - 1 {
                others.push(binding);
            } else {
                self.overflow = true;
            }
        }
    }

    fn remove_phone(&mut self, lid: &str, phone: &str) {
        let retired = |binding: &ContactHashBinding| {
            binding.lid.as_ref() == lid && binding.phone.as_deref() == Some(phone)
        };
        if let Some(others) = &mut self.others {
            Arc::make_mut(others).retain(|binding| !retired(binding));
        }
        if self.first.as_ref().is_some_and(retired) {
            self.first = self
                .others
                .as_mut()
                .and_then(|others| Arc::make_mut(others).pop());
        }
        if self.others.as_ref().is_some_and(|others| others.is_empty()) {
            self.others = None;
        }
        self.checked_generation = None;
        if self.device_lid.as_deref() == Some(lid) {
            self.device_lid = self
                .unique_binding()
                .ok()
                .flatten()
                .map(|binding| Arc::clone(&binding.lid));
        }
    }

    fn unique_binding(&self) -> Result<Option<&ContactHashBinding>, ()> {
        if self.overflow {
            return Err(());
        }
        let Some(first) = &self.first else {
            return Ok(None);
        };
        let mut candidate = first;
        if let Some(others) = &self.others {
            for binding in others.iter() {
                if binding.lid != first.lid {
                    return Err(());
                }
                if binding.phone.is_some() {
                    candidate = binding;
                }
            }
        }
        Ok(Some(candidate))
    }

    fn picture_match(&self, generation: u64) -> PictureHashMatch {
        match self.unique_binding() {
            Ok(Some(binding)) if self.checked_generation == Some(generation) => {
                PictureHashMatch::Verified(Arc::clone(&binding.lid))
            }
            Ok(Some(binding)) => PictureHashMatch::Candidate(PictureHashCandidate {
                lid: Arc::clone(&binding.lid),
                phone: binding.phone.clone(),
                observed_at: binding.observed_at,
                has_lid: self
                    .first
                    .iter()
                    .chain(self.others.iter().flat_map(|others| others.iter()))
                    .any(|entry| entry.phone.is_none()),
            }),
            Ok(None) => PictureHashMatch::Missing,
            Err(()) => PictureHashMatch::Ambiguous,
        }
    }

    fn heap_bytes(&self, include_identifiers: bool) -> usize {
        let others = self.others.as_ref().map_or(0, |others| {
            size_of::<Vec<ContactHashBinding>>()
                + others.capacity() * size_of::<ContactHashBinding>()
        });
        if include_identifiers {
            let bindings = self
                .first
                .iter()
                .chain(self.others.iter().flat_map(|other| other.iter()));
            others
                + self.device_lid.as_ref().map_or(0, |lid| lid.len())
                + bindings
                    .map(ContactHashBinding::identifier_bytes)
                    .sum::<usize>()
        } else {
            others
        }
    }
}

pub(crate) enum PictureHashMatch {
    Missing,
    Candidate(PictureHashCandidate),
    Verified(Arc<str>),
    Ambiguous,
}

pub(crate) struct PictureHashCandidate {
    pub(crate) lid: Arc<str>,
    pub(crate) phone: Option<Arc<str>>,
    pub(crate) has_lid: bool,
    observed_at: u64,
}

#[derive(Default)]
pub(super) struct DurableMappingFence {
    generation: AtomicU64,
    settled: event_listener::Event,
}

pub(crate) struct DurableMappingWrite<'a>(&'a DurableMappingFence);

impl Drop for DurableMappingWrite<'_> {
    fn drop(&mut self) {
        self.0.generation.fetch_add(1, Ordering::AcqRel);
        self.0.settled.notify(usize::MAX);
    }
}

impl LidPnCache {
    fn contact_hash_continuity(&self) -> &IdentityContinuity {
        self.hash_continuity
            .as_ref()
            .unwrap_or(&self.identity_continuity)
    }

    pub(super) fn contact_mapping_changes<'a>(
        &self,
        users: impl IntoIterator<Item = &'a str> + Clone,
    ) -> (
        IdentityContinuityChange<'_>,
        Option<IdentityContinuityChange<'_>>,
    ) {
        (
            self.identity_continuity.changing(users.clone()),
            self.hash_continuity
                .as_ref()
                .map(|history| history.changing(users)),
        )
    }

    /// A phone hint can outlive both direction rows. Retain its observation
    /// when the alias history still proves it has not been superseded.
    pub(crate) async fn revalidate_picture_phone_hint(
        &self,
        hint: &PictureHashCandidate,
        phone: &str,
    ) -> CacheResult<bool> {
        let lid = hint.lid.as_ref();
        let forward = self.pn_to_entry.get_checked(phone).await?;
        let reverse = self.lid_to_entry.get_checked(lid).await?;
        Ok(match (forward.as_deref(), reverse.as_deref()) {
            (Some(other), _) if other.lid.as_ref() != lid => false,
            (_, Some(other)) if other.phone_number.as_ref() != phone => false,
            (Some(_), Some(_)) => true,
            _ => {
                !self.has_custom_store()
                    && self
                        .contact_hash_continuity()
                        .unchanged_for(Some(hint.observed_at), [lid, phone])
            }
        })
    }

    pub(super) fn mutation_guard<'a>(
        &'a self,
        guard: async_lock::MutexGuard<'a, ()>,
    ) -> super::LidPnMutationGuard<'a> {
        super::LidPnMutationGuard::new(
            guard,
            &self.startup_and_generation,
            &self.durable_mapping_fence.settled,
        )
    }

    pub(crate) fn begin_durable_mapping_write<'a>(
        &'a self,
        _admission: &'a super::LidPnMutationGuard<'_>,
    ) -> DurableMappingWrite<'a> {
        let fence = &self.durable_mapping_fence;
        fence.generation.fetch_add(1, Ordering::AcqRel);
        DurableMappingWrite(fence)
    }

    pub(crate) fn durable_mapping_generation(&self) -> u64 {
        self.durable_mapping_fence
            .generation
            .load(Ordering::Acquire)
    }

    pub(crate) async fn await_picture_mapping_snapshot(&self) -> (u64, u64) {
        // The mapping lock also covers registry operations. Cold hash reads
        // only need to join publications that can change their durable view.
        loop {
            let durable = self.durable_mapping_generation();
            let resident = self.mutation_generation();
            if (durable | resident) & 1 == 0 {
                return (resident, durable);
            }
            let listener = self.durable_mapping_fence.settled.listen();
            if self.durable_mapping_generation() == durable
                && self.mutation_generation() == resident
            {
                listener.await;
            }
        }
    }

    pub(super) async fn contact_hash_stats(&self) -> wacore::stats::CollectionStats {
        let include_identifiers = !self.is_unbounded_local();
        let mut stats = self
            .contact_hash_to_lid
            .memory_stats(|_, entry| entry.heap_bytes(include_identifiers))
            .await;
        stats.bytes += self
            .hash_continuity
            .as_ref()
            .map_or(0, IdentityContinuity::estimated_heap_bytes) as u64;
        stats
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
        let binding = ContactHashBinding {
            lid: Arc::clone(lid),
            phone: phone.cloned(),
            observed_at: self.contact_hash_continuity().write_generation(),
        };
        let entry = match self.contact_hash_to_lid.get(&key).await {
            Some(mut entry) => {
                entry.add(binding);
                entry
            }
            None => ContactHashEntry {
                device_lid: Some(Arc::clone(lid)),
                first: Some(binding),
                others: None,
                overflow: false,
                checked_generation: None,
            },
        };
        self.contact_hash_to_lid.insert(key, entry).await;
    }

    pub(super) async fn retire_contact_phone_hash(&self, previous: &CachedMapping) {
        let key = previous.phone_hash_key();
        if let Some(mut entry) = self.contact_hash_to_lid.get(&key).await {
            entry.remove_phone(&previous.lid, &previous.phone_number);
            self.contact_hash_to_lid.insert(key, entry).await;
        }
    }

    pub(crate) async fn lid_for_contact_hash(&self, hash: [u8; 3]) -> Option<Arc<str>> {
        self.contact_hash_to_lid
            .get(&pack_contact_hash(hash))
            .await
            .and_then(|entry| entry.device_lid)
    }

    pub(crate) async fn picture_hash_match(&self, hash: [u8; 3]) -> PictureHashMatch {
        self.contact_hash_to_lid
            .get(&pack_contact_hash(hash))
            .await
            .map_or(PictureHashMatch::Missing, |entry| {
                entry.picture_match(self.mutation_generation())
            })
    }

    pub(crate) async fn mark_picture_hash_checked(
        &self,
        hash: [u8; 3],
        lid: &str,
        generation: u64,
        durable_generation: u64,
    ) {
        if self.has_custom_store() {
            return;
        }
        let Some(_admission) = self.try_lock_mutation() else {
            return;
        };
        if generation != self.mutation_generation()
            || durable_generation != self.durable_mapping_generation()
        {
            return;
        }
        let key = pack_contact_hash(hash);
        if let Some(mut entry) = self.contact_hash_to_lid.get(&key).await
            && matches!(entry.picture_match(generation), PictureHashMatch::Candidate(binding) if binding.lid.as_ref() == lid)
        {
            entry.checked_generation = Some(generation);
            self.contact_hash_to_lid.insert(key, entry).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn phone_hash_keeps_an_offline_observation_until_the_alias_changes() {
        use crate::cache_config::CacheEntryConfig;
        use crate::lid_pn_cache::{LearningSource, LidPnEntry};

        let cache = LidPnCache::with_config(&CacheEntryConfig::new(None, 1), None);
        let lid = "111111111111111";
        let phone = "12025550111";
        cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                phone,
                1,
                LearningSource::Other,
            ))
            .await;
        let hash = wacore::crypto::contact_notification_hash(phone);
        let PictureHashMatch::Candidate(hint) = cache.picture_hash_match(hash).await else {
            panic!("the phone hash survives its sibling in the one-entry index");
        };
        cache.lid_to_entry.clear().await;
        cache.pn_to_entry.clear().await;
        assert!(cache.reciprocal_lid(phone).await.is_none());
        assert!(
            cache
                .revalidate_picture_phone_hint(&hint, phone)
                .await
                .unwrap()
        );
        for _ in 0..1025 {
            drop(cache.contact_mapping_changes(["unrelated"].into_iter()));
        }
        assert!(
            !cache
                .revalidate_picture_phone_hint(&hint, phone)
                .await
                .unwrap()
        );

        cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                "12025550112",
                2,
                LearningSource::Usync,
            ))
            .await;
        assert!(
            !cache
                .revalidate_picture_phone_hint(&hint, phone)
                .await
                .unwrap()
        );
        cache
            .remember_contact_hash(pack_contact_hash(hash), &hint.lid, hint.phone.as_ref())
            .await;
        let PictureHashMatch::Candidate(stale_snapshot) = cache.picture_hash_match(hash).await
        else {
            panic!("the snapshot phone still has a hash candidate");
        };
        assert!(
            !cache
                .revalidate_picture_phone_hint(&stale_snapshot, phone)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn picture_hash_tracks_aliases_and_recovers_after_retirement() {
        let cache = LidPnCache::new();
        let hash = [1, 2, 3];
        let key = pack_contact_hash(hash);
        let first: Arc<str> = "111111111111111".into();
        let second: Arc<str> = "222222222222222".into();
        let phone: Arc<str> = "12025550111".into();
        cache.remember_contact_hash(key, &first, None).await;
        cache.remember_contact_hash(key, &first, Some(&phone)).await;
        cache
            .mark_picture_hash_checked(
                hash,
                &first,
                cache.mutation_generation(),
                cache.durable_mapping_generation(),
            )
            .await;
        assert!(matches!(
            cache.picture_hash_match(hash).await,
            PictureHashMatch::Verified(_)
        ));

        cache
            .remember_contact_hash(key, &second, Some(&phone))
            .await;
        assert!(matches!(
            cache.picture_hash_match(hash).await,
            PictureHashMatch::Ambiguous
        ));
        assert_eq!(
            cache.lid_for_contact_hash(hash).await.as_deref(),
            Some(second.as_ref())
        );

        let mut entry = cache.contact_hash_to_lid.get(&key).await.unwrap();
        entry.remove_phone(&second, &phone);
        cache.contact_hash_to_lid.insert(key, entry).await;
        assert!(matches!(cache.picture_hash_match(hash).await,
            PictureHashMatch::Candidate(binding) if binding.lid == first));
        assert_eq!(
            cache.lid_for_contact_hash(hash).await.as_deref(),
            Some(first.as_ref())
        );
    }
}
