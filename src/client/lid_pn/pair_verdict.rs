//! Cache-versus-durable precedence verdict for PN/LID pairs.

use super::Client;

/// Cache-versus-durable precedence for one PN/LID pair; see
/// [`Client::pair_verdict`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PairVerdict {
    Current,
    Superseded { lid: String },
    RetiredPhone { current: String },
    Conflict,
    Absent,
    Unknown,
}

impl Client {
    pub(super) async fn cold_dm_wire_lid(
        &self,
        phone: &str,
    ) -> Option<wacore_binary::CompactString> {
        let stored = self
            .persistence_manager
            .backend()
            .get_pn_mapping(phone)
            .await
            .ok()?;
        if let Some(entry) = stored {
            // Keep the durable conflict check out of the warm DM send future.
            return Box::pin(self.lid_pn_cache.can_restore_phone_owner(&entry))
                .await
                .ok()?
                .then(|| entry.lid.into());
        }

        // A retired number can name a migrated chat only while storage and cache
        // still agree on the LID's current phone. It cannot restore a forward mapping.
        let lid = self.lid_pn_cache.retired_phone_owner(phone).await?;
        // Keep the retired-pair check out of every DM send future.
        matches!(
            Box::pin(self.pair_verdict(phone, &lid)).await,
            PairVerdict::RetiredPhone { .. }
        )
        .then(|| lid.as_ref().into())
    }

    /// The single cache-versus-durable precedence verdict for a
    /// PN/LID pair. Read the cached pair after storage so a remap during
    /// a pending durable read cannot reuse the previously cached pair.
    /// A durable PN row
    /// naming another LID supersedes only when strictly newer than
    /// the cached pair; any conflicting owner vetoes; a read error
    /// is `Unknown`, never absence.
    pub(crate) async fn pair_verdict(&self, pn: &str, lid: &str) -> PairVerdict {
        {
            let published = self.persistence_manager.lock_published_snapshot();
            let device = published.device();
            if let Some((own_phone, own_lid)) = device.pn.as_ref().zip(device.lid.as_ref()) {
                match (own_phone.user.as_str() == pn, own_lid.user.as_str() == lid) {
                    (true, true) => return PairVerdict::Current,
                    (true, false) | (false, true) => return PairVerdict::Conflict,
                    (false, false) => {}
                }
            }
        }
        let backend = self.persistence_manager.backend();
        let Ok(snapshot) = backend.get_lid_pn_mapping_snapshot(pn, lid).await else {
            return PairVerdict::Unknown;
        };
        let by_lid = snapshot.by_lid;
        let generation = self.lid_pn_cache.mutation_generation();
        let epoch = self.lid_pn_cache.mapping_write_snapshot();
        let cache_unchanged = |users: &[&str]| {
            (generation.is_multiple_of(2) && self.lid_pn_cache.mutation_generation() == generation)
                || self
                    .lid_pn_cache
                    .mapping_writes_unchanged_for(epoch, users.iter().copied())
        };
        let Ok((cached, reverse, retired_at)) =
            self.lid_pn_cache.get_pair_entries_checked(pn, lid).await
        else {
            return PairVerdict::Unknown;
        };
        let by_pn = snapshot.by_phone.filter(|row| {
            retired_at
                .zip(cached.as_ref())
                .is_none_or(|(at, old)| old.lid.as_ref() != row.lid || row.updated_at > at)
        });
        let retired = retired_at
            .zip(cached.as_ref())
            .filter(|(_, entry)| entry.lid.as_ref() == lid);
        let cached_precedence = if let Some(entry) = &cached
            && (retired_at.is_none() || by_lid.as_ref().is_some_and(|row| row.phone_number != pn))
            && let Some(candidate) = &by_pn
            && candidate.lid != entry.lid.as_ref()
        {
            let other;
            let stored = if entry.lid.as_ref() == lid {
                by_lid.as_ref()
            } else {
                let Ok(found) = backend.get_lid_mapping(&entry.lid).await else {
                    return PairVerdict::Unknown;
                };
                other = found;
                other.as_ref()
            };
            Some(
                stored
                    .filter(|row| row.phone_number == pn)
                    .map_or(entry.created_at, |row| row.updated_at.max(entry.created_at)),
            )
        } else {
            None
        };
        if !cache_unchanged(&[pn, lid, cached.as_ref().map_or(lid, |entry| &entry.lid)]) {
            return PairVerdict::Unknown;
        }
        let other_durable_lid = by_pn.as_ref().filter(|row| row.lid != lid);
        let requested_durable_precedence = by_lid
            .as_ref()
            .filter(|row| row.phone_number == pn)
            .map(|row| row.updated_at);
        let replacement_precedence = cached_precedence.max(requested_durable_precedence);
        if let Some(row) = other_durable_lid
            .filter(|row| replacement_precedence.is_none_or(|at| row.updated_at > at))
        {
            // The replacement must not overwrite another phone's
            // pair, in either tier, before it can supersede. This
            // also covers the old LID having been reassigned: a
            // strictly newer durable replacement still wins.
            let (replacement_reverse, replacement_row) = futures::future::join(
                self.lid_pn_cache.get_phone_number_checked(&row.lid),
                backend.get_lid_mapping(&row.lid),
            )
            .await;
            let (Ok(replacement_reverse), Ok(replacement_row)) =
                (replacement_reverse, replacement_row)
            else {
                return PairVerdict::Unknown;
            };
            if replacement_reverse
                .as_deref()
                .is_some_and(|owner| owner != pn)
                || replacement_row
                    .as_ref()
                    .is_some_and(|owner| owner.phone_number != pn)
            {
                return PairVerdict::Conflict;
            }
            if !cache_unchanged(&[pn, lid, row.lid.as_str()]) {
                return PairVerdict::Unknown;
            }
            return PairVerdict::Superseded {
                lid: row.lid.clone(),
            };
        }
        if let Some(owner) = by_lid.as_ref()
            && owner.lid == lid
            && owner.phone_number != pn
            && (cached
                .as_ref()
                .is_some_and(|entry| entry.lid.as_ref() == lid)
                || by_pn.as_ref().is_some_and(|entry| entry.lid == lid))
            && reverse.as_deref() == Some(owner.phone_number.as_str())
            && other_durable_lid
                .is_none_or(|row| cached_precedence.is_some_and(|at| row.updated_at < at))
        {
            let Ok(owner_forward) = backend.get_pn_mapping(&owner.phone_number).await else {
                return PairVerdict::Unknown;
            };
            let Ok((current, reverse, retirement)) = self
                .lid_pn_cache
                .get_pair_entries_checked(&owner.phone_number, lid)
                .await
            else {
                return PairVerdict::Unknown;
            };
            if !cache_unchanged(&[pn, lid, owner.phone_number.as_str()]) {
                return PairVerdict::Unknown;
            }
            let Some(current) =
                current.filter(|entry| retirement.is_none() && entry.lid.as_ref() == lid)
            else {
                return PairVerdict::Conflict;
            };
            if reverse.as_deref() != Some(owner.phone_number.as_str())
                || owner_forward.as_ref().is_some_and(|forward| {
                    forward.lid != lid
                        && forward.updated_at > owner.updated_at.max(current.created_at)
                })
            {
                return PairVerdict::Conflict;
            }
            return PairVerdict::RetiredPhone {
                current: owner.phone_number.clone(),
            };
        }
        if let Some((at, _)) = retired
            && !by_pn
                .as_ref()
                .zip(by_lid.as_ref())
                .is_some_and(|(forward, reverse)| {
                    forward.lid == lid
                        && reverse.lid == lid
                        && reverse.phone_number == pn
                        && forward.updated_at == reverse.updated_at
                        && forward.updated_at > at
                })
        {
            return PairVerdict::Conflict;
        }
        if reverse.as_deref().is_some_and(|owner| owner != pn)
            || by_lid
                .as_ref()
                .is_some_and(|row| row.lid != lid || row.phone_number != pn)
        {
            return PairVerdict::Conflict;
        }
        if cached
            .as_ref()
            .is_some_and(|entry| entry.lid.as_ref() != lid)
            && by_pn.as_ref().is_none_or(|row| {
                cached_precedence.is_some_and(|updated_at| row.updated_at <= updated_at)
            })
        {
            return PairVerdict::Conflict;
        }
        let cache_current = retired_at.is_none()
            && cached
                .as_ref()
                .is_some_and(|entry| entry.lid.as_ref() == lid)
            && reverse.as_deref() == Some(pn);
        // An outranked PN row cannot supply ownership proof for this LID.
        let durable_current = other_durable_lid.is_none()
            && (by_pn.as_ref().is_some_and(|row| row.phone_number == pn) || by_lid.is_some());
        if cache_current || durable_current {
            PairVerdict::Current
        } else if cached.is_none() && reverse.is_none() && by_pn.is_none() {
            PairVerdict::Absent
        } else {
            PairVerdict::Conflict
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lid_pn_cache::LearningSource;
    use wacore::store::traits::LidPnMappingEntry;

    /// The startup warm-up runs in the background. Rows a test stores before it
    /// reads them count as a mapping change, and a verdict that spans one is
    /// `Unknown`.
    async fn create_test_client() -> std::sync::Arc<Client> {
        let client = crate::test_utils::create_test_client().await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !client.lid_pn_cache.startup_finished_for_tests() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("mapping warm-up should finish");
        client
    }

    #[tokio::test]
    async fn a_retired_forward_row_cannot_route_a_dm_or_outweigh_a_new_stored_owner() {
        use crate::lid_pn_cache::LidPnEntry;
        use crate::test_utils::wait_for_lid_pn_startup;
        use wacore::store::commands::DeviceCommand;
        use wacore_binary::Jid;

        let client = create_test_client().await;
        wait_for_lid_pn_startup(&client).await;
        let old = "111111111111111";
        let new = "111111111111112";
        let phone = "12025550111";
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLidMigrated(true))
            .await;
        let backend = client.persistence_manager.backend();
        backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: old.into(),
                phone_number: phone.into(),
                created_at: 1,
                updated_at: 1,
                learning_source: LearningSource::Usync.as_str().into(),
            })
            .await
            .unwrap();
        let cache = &client.lid_pn_cache;
        for (number, at) in [(phone, 10), ("12025550112", 11)] {
            cache
                .add(&LidPnEntry::with_timestamp(
                    old,
                    number,
                    at,
                    LearningSource::Usync,
                ))
                .await;
        }
        let pn = Jid::pn(phone);
        assert_eq!(cache.retired_phone_owner(phone).await.as_deref(), Some(old));
        assert!(cache.get_current_lid_and_persisted(phone).await.is_none());
        assert_eq!(client.pair_verdict(phone, old).await, PairVerdict::Conflict);
        assert!(!matches!(
            client.pair_verdict(phone, new).await,
            PairVerdict::Superseded { .. }
        ));
        assert_eq!(client.resolve_dm_wire_jid(&pn).await, pn);

        backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: new.into(),
                phone_number: phone.into(),
                created_at: 2,
                updated_at: 2,
                learning_source: LearningSource::Usync.as_str().into(),
            })
            .await
            .unwrap();
        assert_eq!(
            client.pair_verdict(phone, old).await,
            PairVerdict::Superseded { lid: new.into() }
        );
        assert_eq!(client.resolve_dm_wire_jid(&pn).await, Jid::lid(new));
    }

    #[tokio::test]
    async fn a_newer_durable_return_can_replace_retired_phone_history() {
        let client = create_test_client().await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        let cache = &client.lid_pn_cache;
        let lid = "111111111111111";
        let phone = "12025550111";
        for (number, at) in [(phone, 1), ("12025550112", 3)] {
            cache
                .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                    lid,
                    number,
                    at,
                    LearningSource::Usync,
                ))
                .await;
        }
        cache.evict_reverse_for_tests(lid).await;
        let backend = client.persistence_manager.backend();
        for (rank, verdict) in [
            (2, PairVerdict::Conflict),
            (3, PairVerdict::Conflict),
            (4, PairVerdict::Current),
        ] {
            let row = LidPnMappingEntry {
                lid: lid.into(),
                phone_number: phone.into(),
                created_at: 1,
                updated_at: rank,
                learning_source: "usync".into(),
            };
            backend.put_lid_mapping(&row).await.unwrap();
            assert_eq!(cache.phone_alias_retired(&row).await.unwrap(), rank <= 3);
            assert_eq!(client.pair_verdict(phone, lid).await, verdict);
        }
        assert!(
            matches!(client.read_durable_phone_hash_owner(phone).await.unwrap(), super::super::DurablePhoneMatch::Stored(row) if row.lid == lid)
        );
        let stored = client
            .get_lid_pn_entry_by_user(phone, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.lid.as_ref(), lid);
        assert_eq!(cache.get_current_lid(phone).await.as_deref(), Some(lid));
    }

    #[tokio::test]
    async fn cache_read_failures_cannot_supply_pair_absence_or_ownership() {
        use crate::cache_config::{CacheConfig, CacheStores};
        use std::sync::Arc;

        let store = Arc::new(crate::test_utils::MappingReadFault::default());
        let config = CacheConfig::default()
            .with_cache_stores(CacheStores::default().with_lid_pn_cache(store.clone()));
        let (client, _) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            crate::test_utils::create_test_backend().await,
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;

        let phone = "15555550189";
        let lid = "100000000000189";
        assert_eq!(client.pair_verdict(phone, lid).await, PairVerdict::Absent);
        for namespace in ["lid_pn_by_pn", "lid_pn_by_lid"] {
            store.fail_reads(namespace, None);
            assert_eq!(client.pair_verdict(phone, lid).await, PairVerdict::Unknown);
        }
        client
            .persistence_manager
            .backend()
            .put_lid_mapping(&durable_row(lid, phone, 100))
            .await
            .unwrap();
        assert_eq!(client.pair_verdict(phone, lid).await, PairVerdict::Unknown);
        store.resume_reads();
        assert_eq!(client.pair_verdict(phone, lid).await, PairVerdict::Current);
    }

    /// Precedence verdict cycle, repeated: absent, current after a
    /// learn, superseded by a strictly newer durable row, current
    /// again after adopting it. An older durable row never
    /// supersedes, and a conflicting reverse owner vetoes.
    #[tokio::test]
    async fn pair_verdict_cycle_repeats() {
        let client = create_test_client().await;
        let backend = client.persistence_manager.backend();
        let pn = "15555550130";
        let mut current = "100000000000130";
        assert_eq!(client.pair_verdict(pn, current).await, PairVerdict::Absent);
        for (next, updated_at) in [
            ("100000000000131", i64::MAX - 1),
            ("100000000000132", i64::MAX),
        ] {
            client
                .add_lid_pn_mapping(current, pn, LearningSource::Usync)
                .await
                .unwrap();
            assert_eq!(client.pair_verdict(pn, current).await, PairVerdict::Current);
            backend
                .put_lid_mapping(&LidPnMappingEntry {
                    lid: next.into(),
                    phone_number: pn.into(),
                    created_at: updated_at,
                    updated_at,
                    learning_source: "usync".into(),
                })
                .await
                .unwrap();
            assert_eq!(
                client.pair_verdict(pn, current).await,
                PairVerdict::Superseded { lid: next.into() }
            );
            client
                .add_lid_pn_mapping(next, pn, LearningSource::Usync)
                .await
                .unwrap();
            assert_eq!(client.pair_verdict(pn, next).await, PairVerdict::Current);
            current = next;
        }
    }

    fn durable_row(lid: &str, pn: &str, updated_at: i64) -> LidPnMappingEntry {
        LidPnMappingEntry {
            lid: lid.into(),
            phone_number: pn.into(),
            created_at: updated_at,
            updated_at,
            learning_source: "usync".into(),
        }
    }

    /// An older durable row never supersedes a newer cached pair,
    /// even when the caller asks about a third, captured-earlier
    /// LID; and a durable owner naming another phone for the
    /// cached LID vetoes `Current`.
    #[tokio::test]
    async fn older_durable_row_never_outranks_newer_cache() {
        let client = create_test_client().await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        let backend = client.persistence_manager.backend();
        let pn = "15555550131";
        let cached = "100000000000141";
        let durable = "100000000000142";
        let captured = "100000000000143";
        client
            .lid_pn_cache
            .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                cached,
                pn,
                100,
                LearningSource::Usync,
            ))
            .await;
        backend
            .put_lid_mapping(&durable_row(durable, pn, 50))
            .await
            .unwrap();
        // Asked about the cached pair: current. Asked about a
        // stale capture: conflict, never superseded by the older
        // durable row.
        assert_eq!(client.pair_verdict(pn, cached).await, PairVerdict::Current);
        assert_eq!(
            client.pair_verdict(pn, captured).await,
            PairVerdict::Conflict
        );
        // The cached LID durably belongs to another phone: veto.
        backend
            .put_lid_mapping(&durable_row(cached, "15555550132", 60))
            .await
            .unwrap();
        assert_eq!(client.pair_verdict(pn, cached).await, PairVerdict::Conflict);
    }
    #[tokio::test]
    async fn retired_phone_requires_the_current_owner_in_both_tiers() {
        let client = create_test_client().await;
        let backend = client.persistence_manager.backend();
        let retired = "15555550151";
        let current = "15555550152";
        let lid = "100000000000151";

        client
            .add_lid_pn_mapping(lid, retired, LearningSource::Usync)
            .await
            .unwrap();
        backend
            .put_lid_mapping(&durable_row(lid, current, 200))
            .await
            .unwrap();
        assert_eq!(
            client.pair_verdict(retired, lid).await,
            PairVerdict::Conflict
        );

        client
            .add_lid_pn_mapping(lid, current, LearningSource::Usync)
            .await
            .unwrap();
        assert_eq!(
            client.pair_verdict(retired, lid).await,
            PairVerdict::RetiredPhone {
                current: current.into()
            }
        );
        backend
            .put_lid_mapping(&durable_row(lid, current, 200))
            .await
            .unwrap();
        backend
            .put_lid_mapping(&durable_row("100000000000152", current, 250))
            .await
            .unwrap();
        assert_eq!(
            client.pair_verdict(retired, lid).await,
            PairVerdict::RetiredPhone {
                current: current.into()
            }
        );

        backend
            .put_lid_mapping(&durable_row("100000000000152", current, i64::MAX))
            .await
            .unwrap();
        assert_eq!(
            client.pair_verdict(retired, lid).await,
            PairVerdict::Conflict
        );
    }
    #[tokio::test]
    async fn older_durable_phone_row_does_not_veto_a_proven_retired_alias() {
        let client = create_test_client().await;
        let backend = client.persistence_manager.backend();
        let retired = "15555550181";
        let current = "15555550182";
        let lid = "100000000000181";
        let alternative = "100000000000182";

        for (phone, learned_at) in [(retired, 100), (current, 200)] {
            client
                .lid_pn_cache
                .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                    lid,
                    phone,
                    learned_at,
                    LearningSource::Usync,
                ))
                .await;
        }
        backend
            .put_lid_mapping(&durable_row(lid, current, 200))
            .await
            .unwrap();
        backend
            .put_lid_mapping(&durable_row(alternative, retired, 50))
            .await
            .unwrap();
        assert_eq!(
            client.pair_verdict(retired, lid).await,
            PairVerdict::RetiredPhone {
                current: current.into()
            }
        );

        backend
            .put_lid_mapping(&durable_row(alternative, retired, 100))
            .await
            .unwrap();
        assert_eq!(
            client.pair_verdict(retired, lid).await,
            PairVerdict::Conflict
        );

        backend
            .put_lid_mapping(&durable_row(alternative, retired, 150))
            .await
            .unwrap();
        client
            .lid_pn_cache
            .evict_contact_hash_for_tests(retired)
            .await;
        assert_eq!(
            client.pair_verdict(retired, lid).await,
            PairVerdict::Superseded {
                lid: alternative.into()
            }
        );
    }

    #[tokio::test]
    async fn a_tied_durable_row_cannot_displace_the_cached_pair() {
        let client = create_test_client().await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        let backend = client.persistence_manager.backend();
        let pn = "15555550161";
        let current = "100000000000161";
        let historical = "100000000000162";
        client
            .lid_pn_cache
            .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                current,
                pn,
                100,
                LearningSource::Usync,
            ))
            .await;
        backend
            .put_lid_mapping(&durable_row(current, pn, 200))
            .await
            .unwrap();
        backend
            .put_lid_mapping(&durable_row(historical, pn, 200))
            .await
            .unwrap();
        assert_eq!(client.pair_verdict(pn, current).await, PairVerdict::Current);
        assert_eq!(
            client.pair_verdict(pn, historical).await,
            PairVerdict::Conflict
        );
    }
}
