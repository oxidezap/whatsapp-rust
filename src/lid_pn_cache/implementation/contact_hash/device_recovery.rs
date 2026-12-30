use super::*;
use crate::lid_pn_cache::DeviceHashTarget;

impl LidPnCache {
    #[cfg(test)]
    pub(crate) async fn hold_phone_read_for_test(&self) -> impl Drop + '_ {
        self.pn_to_entry
            .as_local()
            .unwrap()
            .hold_read_for_test()
            .await
    }

    #[inline(never)]
    pub(crate) async fn index_device_pair(
        &self,
        entry: &LidPnEntry,
        _guard: &LidPnMutationGuard<'_>,
    ) {
        let row = Arc::new(CachedMapping::new(entry.clone(), 0, None, None));
        self.index_recovered_pair(&row).await;
    }

    pub(super) async fn index_recovered_pair(&self, row: &Arc<CachedMapping>) {
        self.index_recovered_lid(row).await;
        self.remember_hydrated_phone(row).await;
    }

    #[cfg(test)]
    pub(crate) async fn recovered_device_phone(&self, lid: &str) -> Option<Arc<str>> {
        self.recovered_phone_at(lid, wacore::crypto::contact_notification_hash(lid))
            .await
    }

    #[cfg(test)]
    pub(crate) async fn recovered_phone_at(&self, lid: &str, hash: [u8; 3]) -> Option<Arc<str>> {
        match self.device_hit(pack_contact_hash(hash)).await? {
            DeviceHashTarget::Lid(found, phone) if found.as_ref() == lid => phone,
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) async fn lid_for_contact_hash(&self, hash: [u8; 3]) -> Option<Arc<str>> {
        match self.device_hit(pack_contact_hash(hash)).await? {
            DeviceHashTarget::Lid(lid, _) => Some(lid),
            DeviceHashTarget::PhoneHint(_) => None,
        }
    }

    #[inline(always)]
    async fn device_hit(&self, key: u32) -> Option<DeviceHashTarget> {
        // Capture the invalidation alias with the route. Either slot may
        // disappear while the host resolves its current alias.
        let select = |entry: &ContactHashEntry| {
            let route = entry.device()?;
            let phone = match route {
                DeviceRoute::Phone(row)
                    if self.has_custom_store() && !row.is_retired_phone_observation() =>
                {
                    Some(row.phone_number.clone())
                }
                _ => None,
            };
            Some(DeviceHashTarget::Lid(route.lid().clone(), phone))
        };
        match self.contact_hash_to_lid.get_projected(&key, select) {
            std::ops::ControlFlow::Break(value) => value.flatten(),
            std::ops::ControlFlow::Continue(read) => read.await.flatten(),
        }
    }

    pub(crate) async fn remember_unresolved_phone(
        &self,
        phone: Arc<str>,
        _guard: &LidPnMutationGuard<'_>,
    ) {
        let key = contact_hash_key(&phone);
        if self
            .contact_hash_to_lid
            .get(&key)
            .await
            .is_some_and(|entry| entry.device().is_some())
        {
            return;
        }
        self.store_phone_hint(key, phone).await;
    }

    pub(super) fn phone_hints(&self) -> Arc<super::super::Cache<u32, Arc<str>>> {
        Arc::clone(
            self.mapping_aux
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get_or_insert_default()
                .unresolved_device_phones
                .get_or_insert_with(|| Arc::new(self.contact_hash_to_lid.empty_sibling())),
        )
    }

    pub(super) async fn store_phone_hint(&self, key: u32, phone: Arc<str>) {
        self.phone_hints().insert(key, phone).await;
    }

    pub(in super::super) fn unresolved_device_phones(
        &self,
    ) -> Option<Arc<super::super::Cache<u32, Arc<str>>>> {
        self.mapping_aux
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()?
            .unresolved_device_phones
            .clone()
    }

    pub(crate) async fn remember_recovered_lid_hash(
        &self,
        lid: &Arc<str>,
        _guard: &LidPnMutationGuard<'_>,
    ) {
        self.remember_device_hash(contact_hash_key(lid), lid).await;
    }

    pub(crate) async fn device_hash_target(&self, hash: [u8; 3]) -> Option<DeviceHashTarget> {
        let key = pack_contact_hash(hash);
        if let Some(hit) = self.device_hit(key).await {
            return Some(hit);
        }
        let hints = self.unresolved_device_phones()?;
        // The writer publishes each replacement before removing its predecessor.
        // Pin a permanent hint miss until the route recheck so a second move
        // cannot remove that route in between. Evictable routes keep their hints.
        let (hint, _read) = hints.get_with_read_guard(&key).await;
        if let Some(phone) = hint {
            return Some(DeviceHashTarget::PhoneHint(phone));
        }
        self.device_hit(key).await
    }

    #[cfg(test)]
    pub(crate) async fn unresolved_phone_for_hash(&self, hash: [u8; 3]) -> Option<Arc<str>> {
        match self.device_hash_target(hash).await? {
            DeviceHashTarget::Lid(..) => None,
            DeviceHashTarget::PhoneHint(phone) => Some(phone),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wacore::crypto::contact_notification_hash;

    #[tokio::test]
    async fn device_hits_wait_for_a_writer_on_plain_and_bounded_tables() {
        use crate::cache_config::CacheEntryConfig;

        let phone = "12025550104";
        let hash = contact_notification_hash(phone);
        for capacity in [u64::MAX, 8] {
            let cache = LidPnCache::with_config(&CacheEntryConfig::new(None, capacity), None);
            for lid in ["100000000000104", "100000000000105"] {
                let entry = LidPnEntry::with_timestamp(
                    lid,
                    phone,
                    5,
                    crate::lid_pn_cache::LearningSource::Usync,
                );
                let guard = cache.lock_mutation().await;
                cache.index_device_pair(&entry, &guard).await;
                let writer = cache.contact_hash_to_lid.hold_write_for_test().await;
                let mut read = std::pin::pin!(cache.device_hash_target(hash));
                assert!(futures::poll!(read.as_mut()).is_pending());
                drop(writer);
                assert!(
                    matches!(read.await, Some(DeviceHashTarget::Lid(found, _)) if found.as_ref() == lid)
                );
            }
        }
    }

    #[tokio::test]
    async fn backfilling_an_unchanged_owner_preserves_a_colliding_lid() {
        use crate::lid_pn_cache::LearningSource;
        let cache = LidPnCache::with_config(
            &crate::cache_config::CacheConfig::default().lid_pn_cache,
            Some(Arc::new(crate::test_utils::FailingCacheStore::default())),
        );
        let pair =
            LidPnEntry::with_timestamp("100000000000101", "12025550101", 3, LearningSource::Usync);
        cache.add(&pair).await;
        let collision = LidPnEntry::with_timestamp(
            pair.phone_number.clone(),
            "12025550102",
            2,
            LearningSource::Usync,
        );
        cache.add(&collision).await;
        cache.evict_reverse_for_tests(&collision.lid).await;
        cache.add(&pair).await;
        let snapshot = LidPnEntry::with_timestamp(
            "100000000000102",
            collision.phone_number,
            1,
            LearningSource::Usync,
        );
        let lid_hash = contact_notification_hash(&pair.lid);
        let phone_hash = contact_notification_hash(&pair.phone_number);
        let other: Arc<str> = "100000000000103".into();
        cache
            .remember_contact_hash(pack_contact_hash(lid_hash), &other, None)
            .await;
        for _ in 0..2 {
            cache.warm_up([snapshot.clone()]).await;
            assert_eq!(
                cache.lid_for_contact_hash(lid_hash).await.as_ref(),
                Some(&other)
            );
            assert_eq!(
                cache.lid_for_contact_hash(phone_hash).await.as_ref(),
                Some(&pair.lid)
            );
        }
    }

    #[tokio::test]
    async fn a_recovered_lid_cannot_displace_another_phones_route() {
        let cache = LidPnCache::with_config(
            &crate::cache_config::CacheConfig::default().lid_pn_cache,
            Some(Arc::new(crate::test_utils::FailingCacheStore::default())),
        );
        let guard = cache.lock_mutation().await;
        let original = LidPnEntry::with_timestamp(
            "100000000000102",
            "12025550102",
            1,
            crate::lid_pn_cache::LearningSource::Usync,
        );
        cache.index_device_pair(&original, &guard).await;
        for rank in 2..4 {
            let recovered = LidPnEntry::with_timestamp(
                original.phone_number.clone(),
                "12025550103",
                rank,
                crate::lid_pn_cache::LearningSource::Usync,
            );
            cache.index_device_pair(&recovered, &guard).await;
            for row in [&original, &recovered] {
                let hash = contact_notification_hash(&row.phone_number);
                assert_eq!(
                    cache.lid_for_contact_hash(hash).await.as_ref(),
                    Some(&row.lid)
                );
                assert_eq!(
                    cache.recovered_phone_at(&row.lid, hash).await.as_ref(),
                    Some(&row.phone_number)
                );
            }
        }
    }

    #[cfg(feature = "instance-clock")]
    #[tokio::test]
    async fn removal_refreshes_the_hint_for_the_exact_phone() {
        use crate::cache_config::CacheEntryConfig;
        use std::time::Duration;
        use wacore::time::{Instant, VirtualClock};
        let idle = Duration::from_secs(30);
        let clock = Arc::new(VirtualClock::new(0, Instant::ZERO).unwrap());
        let mut cache = LidPnCache::with_config(&CacheEntryConfig::new(Some(idle), u64::MAX), None);
        cache.contact_hash_to_lid = cache.contact_hash_to_lid.with_clock(Some(clock.clone()));
        let guard = cache.lock_mutation().await;
        let phone = "12025550104";
        let hash = contact_notification_hash(phone);
        let key = pack_contact_hash(hash);
        for previous in [phone, "12025550105"] {
            cache.store_phone_hint(key, previous.into()).await;
            clock.advance(idle - Duration::from_millis(1)).unwrap();
            let entry = LidPnEntry::with_timestamp(
                "100000000000104",
                phone,
                5,
                crate::lid_pn_cache::LearningSource::Usync,
            );
            cache.index_device_pair(&entry, &guard).await;
            let old = cache.device_phone_entry(phone).await.unwrap();
            cache.invalidate_moved_phone(&old).await;
            if previous == phone {
                clock.advance(Duration::from_millis(2)).unwrap();
            }
            assert_eq!(
                cache.unresolved_phone_for_hash(hash).await.as_deref(),
                Some(phone)
            );
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[tokio::test]
    async fn a_replacement_keeps_its_fallback_after_competing_cleanup_and_eviction() {
        use crate::cache_config::CacheEntryConfig;
        let cache = LidPnCache::with_config(&CacheEntryConfig::new(None, 8), None);
        let guard = cache.lock_mutation().await;
        let old = LidPnEntry::with_timestamp(
            "100000000000104",
            "12025550104",
            5,
            crate::lid_pn_cache::LearningSource::Usync,
        );
        let other = LidPnEntry::with_timestamp(
            "100000000000105",
            "12025550105",
            6,
            crate::lid_pn_cache::LearningSource::Usync,
        );
        let hash = contact_notification_hash(&old.phone_number);
        let key = pack_contact_hash(hash);
        cache
            .store_phone_hint(key, other.phone_number.clone())
            .await;
        cache.index_device_pair(&old, &guard).await;
        let row = cache.device_phone_entry(&old.phone_number).await.unwrap();
        let hints = cache.unresolved_device_phones().unwrap();
        let held = hints.hold_read_for_test().await;
        let mut forget = std::pin::pin!(cache.invalidate_moved_phone(&row));
        assert!(futures::poll!(forget.as_mut()).is_pending());
        let mut replacement = CachedMapping::new(other.clone(), 0, None, None);
        let CachedMapping::Current(data) = &mut replacement else {
            unreachable!()
        };
        data.phone_hash = wacore::types::byte_roles::PhoneHash::from_bytes(hash);
        cache.remember_device_phone(&Arc::new(replacement)).await;
        drop(held);
        forget.await;
        assert_eq!(
            cache.lid_for_contact_hash(hash).await.as_ref(),
            Some(&other.lid)
        );
        cache.contact_hash_to_lid.invalidate(&key).await;
        assert_eq!(
            cache.unresolved_phone_for_hash(hash).await.as_ref(),
            Some(&other.phone_number)
        );
    }

    #[tokio::test]
    async fn a_pending_forget_cannot_erase_a_colliding_replacement() {
        let cache = LidPnCache::new();
        let old = LidPnEntry::with_timestamp(
            "100000000000104",
            "12025550104",
            5,
            crate::lid_pn_cache::LearningSource::Usync,
        );
        let guard = cache.lock_mutation().await;
        cache.index_device_pair(&old, &guard).await;
        cache
            .remember_unresolved_phone("12025550105".into(), &guard)
            .await;
        let hash = contact_notification_hash(&old.phone_number);
        let key = pack_contact_hash(hash);
        let existing = cache.contact_hash_to_lid.get(&key).await.unwrap();
        let Some(DeviceRoute::Phone(row)) = existing.device() else {
            panic!("expected phone")
        };
        let hints = cache.unresolved_device_phones().unwrap();
        let held = hints.hold_read_for_test().await;
        let mut forget = std::pin::pin!(cache.invalidate_moved_phone(row));
        assert!(futures::poll!(forget.as_mut()).is_pending());
        let replacement: Arc<str> = "100000000000105".into();
        cache.remember_contact_hash(key, &replacement, None).await;
        drop(held);
        forget.await;
        assert_eq!(
            cache.lid_for_contact_hash(hash).await.as_ref(),
            Some(&replacement)
        );
        assert!(
            matches!(cache.picture_hash_match(hash).await, PictureHashMatch::Candidate(binding) if binding.lid == replacement)
        );
        assert!(hints.get(&key).await.is_none());
    }

    #[tokio::test]
    async fn moving_a_phone_never_exposes_a_gap_before_its_hint() {
        let cache = LidPnCache::new();
        let phone = "12025550104";
        let hash = contact_notification_hash(phone);
        let entry = LidPnEntry::with_timestamp(
            "100000000000104",
            phone,
            5,
            crate::lid_pn_cache::LearningSource::Usync,
        );
        let guard = cache.lock_mutation().await;
        cache.index_device_pair(&entry, &guard).await;
        cache
            .remember_unresolved_phone("12025550105".into(), &guard)
            .await;
        let old = cache
            .contact_hash_to_lid
            .get(&pack_contact_hash(hash))
            .await
            .unwrap();
        let Some(DeviceRoute::Phone(row)) = old.device() else {
            panic!("expected phone route")
        };
        let hints = cache.unresolved_device_phones().unwrap();
        let hold = hints.hold_read_for_test().await;
        let mut replace = std::pin::pin!(cache.invalidate_moved_phone(row));
        let result = futures::poll!(replace.as_mut());
        assert!(
            cache.lid_for_contact_hash(hash).await.is_some()
                || cache.unresolved_phone_for_hash(hash).await.is_some()
        );
        drop(hold);
        if result.is_pending() {
            replace.await;
        }
        assert_eq!(
            cache.unresolved_phone_for_hash(hash).await.as_deref(),
            Some(phone)
        );
    }

    #[tokio::test]
    async fn a_second_move_cannot_cross_the_final_device_lookup() {
        let cache = LidPnCache::new();
        let phone = "12025550104";
        let hash = contact_notification_hash(phone);
        let key = pack_contact_hash(hash);
        let entry = LidPnEntry::with_timestamp(
            "100000000000104",
            phone,
            5,
            crate::lid_pn_cache::LearningSource::Usync,
        );
        let guard = cache.lock_mutation().await;
        cache.remember_unresolved_phone(phone.into(), &guard).await;
        let hints = cache.unresolved_device_phones().unwrap();
        let blocked = hints.hold_write_for_test().await;
        let mut reader = std::pin::pin!(cache.device_hash_target(hash));
        assert!(futures::poll!(reader.as_mut()).is_pending());
        drop(blocked);
        cache.index_device_pair(&entry, &guard).await;
        let existing = cache.contact_hash_to_lid.get(&key).await.unwrap();
        let Some(DeviceRoute::Phone(old)) = existing.device() else {
            panic!("expected a recovered route")
        };
        let blocked = cache.contact_hash_to_lid.hold_write_for_test().await;
        assert!(futures::poll!(reader.as_mut()).is_pending());
        drop(blocked);
        let mut moved = std::pin::pin!(cache.invalidate_moved_phone(old));
        let done = futures::poll!(moved.as_mut()).is_ready();
        let selected = reader.await;
        if !done {
            moved.await;
        }
        assert!(selected.is_some(), "lost both the route and its hint");
        assert!(hints.get(&key).await.is_some());
    }

    #[tokio::test]
    async fn finishing_startup_keeps_the_only_pending_phone_hint() {
        let cache = LidPnCache::new();
        let phone = "12025550111";
        let startup = cache.warm_up_guard();
        {
            let guard = cache.lock_mutation().await;
            cache.remember_unresolved_phone(phone.into(), &guard).await;
        }
        drop(startup);
        assert_eq!(
            cache
                .unresolved_phone_for_hash(contact_notification_hash(phone))
                .await
                .as_deref(),
            Some(phone)
        );
    }

    #[tokio::test]
    async fn verified_picture_entries_leave_device_retry_hints_available() {
        let cache = LidPnCache::new();
        let phone = "12025550111";
        let hash = contact_notification_hash(phone);
        {
            let guard = cache.lock_mutation().await;
            cache.remember_unresolved_phone(phone.into(), &guard).await;
        }
        cache
            .store_picture_details(pack_contact_hash(hash), ContactHashDetails::default())
            .await;
        cache
            .mark_picture_hash_checked(
                hash,
                "111111111111111",
                cache.mutation_generation(),
                cache.durable_mapping_generation(),
            )
            .await;
        assert!(matches!(
            cache.picture_hash_match(hash).await,
            PictureHashMatch::Verified(_)
        ));
        assert_eq!(
            cache.unresolved_phone_for_hash(hash).await.as_deref(),
            Some(phone)
        );
    }

    #[tokio::test]
    async fn device_retry_memory_includes_unshared_phone_strings() {
        let mut bytes = Vec::new();
        for phone in ["1202555011", "120255501123456"] {
            let cache = LidPnCache::new();
            let guard = cache.lock_mutation().await;
            cache.remember_unresolved_phone(phone.into(), &guard).await;
            let stats = cache.contact_hash_stats().await;
            assert_eq!(stats.entries, 1);
            bytes.push(stats.bytes);
        }
        assert_eq!(bytes[1] - bytes[0], 5);
    }

    #[cfg(feature = "instance-clock")]
    #[tokio::test]
    async fn device_hits_renew_idle_routes_and_reject_expired_entries() {
        use crate::cache_config::CacheEntryConfig;
        use std::time::Duration;
        use wacore::time::{Instant, VirtualClock};

        let idle = Duration::from_secs(30);
        let clock = Arc::new(VirtualClock::new(0, Instant::ZERO).unwrap());
        let mut cache = LidPnCache::with_config(&CacheEntryConfig::new(Some(idle), u64::MAX), None);
        cache.contact_hash_to_lid = cache.contact_hash_to_lid.with_clock(Some(clock.clone()));
        let lid: Arc<str> = "100000000000104".into();
        let hash = contact_notification_hash(&lid);
        cache
            .remember_device_hash(pack_contact_hash(hash), &lid)
            .await;
        for _ in 0..3 {
            clock.advance(idle / 2).unwrap();
            assert!(
                matches!(cache.device_hash_target(hash).await, Some(DeviceHashTarget::Lid(found, _)) if found == lid)
            );
        }
        clock.advance(idle).unwrap();
        assert!(cache.device_hash_target(hash).await.is_none());
    }

    #[cfg(feature = "instance-clock")]
    #[tokio::test]
    async fn maintenance_expires_unresolved_phones_on_the_contact_clock() {
        use crate::cache_config::CacheEntryConfig;
        use std::time::Duration;
        use wacore::time::{Instant, VirtualClock};

        let idle = Duration::from_secs(30);
        let clock = Arc::new(VirtualClock::new(0, Instant::ZERO).unwrap());
        let mut cache = LidPnCache::with_config(&CacheEntryConfig::new(Some(idle), u64::MAX), None);
        cache.contact_hash_to_lid = cache.contact_hash_to_lid.with_clock(Some(clock.clone()));
        for phone in ["12025550111", "12025550112"] {
            let guard = cache.lock_mutation().await;
            cache.remember_unresolved_phone(phone.into(), &guard).await;
            drop(guard);
            assert_eq!(cache.contact_hash_stats().await.entries, 1);
            clock.advance(idle).unwrap();
            cache.run_pending_tasks().await;
            assert_eq!(cache.contact_hash_stats().await.entries, 0);
        }
    }
}
