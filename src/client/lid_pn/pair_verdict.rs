//! Cache-versus-durable precedence verdict for PN/LID pairs.

use super::Client;

/// Cache-versus-durable precedence for one PN/LID pair; see
/// [`Client::pair_verdict`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PairVerdict {
    Current,
    Superseded { lid: String },
    Conflict,
    Absent,
    Unknown,
}

impl Client {
    /// The single cache-versus-durable precedence verdict for a
    /// PN/LID pair. Both cache directions and both durable rows are
    /// read overlapped; consumers act on the verdict instead of
    /// re-deriving precedence from one direction. A durable PN row
    /// naming another LID supersedes only when strictly newer than
    /// the cached pair; any conflicting owner vetoes; a read error
    /// is `Unknown`, never absence.
    pub(crate) async fn pair_verdict(&self, pn: &str, lid: &str) -> PairVerdict {
        let backend = self.persistence_manager.backend();
        let ((cached, retired), reverse, by_pn, by_lid) = futures::join!(
            self.lid_pn_cache.phone_routing_evidence(pn),
            self.lid_pn_cache.get_phone_number(lid),
            backend.get_pn_mapping(pn),
            backend.get_lid_mapping(lid),
        );
        let (by_pn, by_lid) = match (by_pn, by_lid) {
            (Ok(by_pn), Ok(by_lid)) => (
                by_pn.filter(|row| {
                    retired.as_ref().is_none_or(|(owner, rank)| {
                        owner.as_ref() != row.lid || row.updated_at > *rank
                    })
                }),
                by_lid,
            ),
            _ => return PairVerdict::Unknown,
        };
        if let Some(row) = &by_pn
            && row.lid != lid
        {
            let cache_outranks = cached.as_ref().is_some_and(|entry| {
                entry.lid.as_ref() == lid && row.updated_at <= entry.created_at
            });
            if cache_outranks {
                // One-way forward evidence never proves ownership.
                return if reverse.as_deref() == Some(pn) {
                    PairVerdict::Current
                } else {
                    PairVerdict::Conflict
                };
            }
            // The replacement must not overwrite another phone's
            // pair, in either tier, before it can supersede. This
            // also covers the old LID having been reassigned: a
            // strictly newer durable replacement still wins.
            let (replacement_reverse, replacement_row) = futures::join!(
                self.lid_pn_cache.get_phone_number(&row.lid),
                backend.get_lid_mapping(&row.lid),
            );
            let Ok(replacement_row) = replacement_row else {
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
            return PairVerdict::Superseded {
                lid: row.lid.clone(),
            };
        }
        let returned = by_pn
            .as_ref()
            .zip(by_lid.as_ref())
            .is_some_and(|(forward, reverse)| {
                forward.lid == lid
                    && reverse.lid == lid
                    && reverse.phone_number == pn
                    && forward.updated_at == reverse.updated_at
            });
        if (retired
            .as_ref()
            .is_some_and(|(owner, _)| owner.as_ref() == lid)
            && !returned)
            || reverse.as_deref().is_some_and(|owner| owner != pn)
            || by_lid
                .as_ref()
                .is_some_and(|row| row.lid != lid || row.phone_number != pn)
        {
            return PairVerdict::Conflict;
        }
        // A cached pair learned no earlier than the durable row
        // owns the phone number; the row does not supersede it.
        if let (Some(entry), Some(row)) = (&cached, &by_pn)
            && entry.lid.as_ref() != lid
            && entry.created_at >= row.updated_at
        {
            return PairVerdict::Conflict;
        }
        // Cache disagreement vetoes only when no strictly newer
        // durable row names this LID; that row is the adoption
        // case, where the stale cached pair must not block it.
        if let Some(entry) = &cached
            && entry.lid.as_ref() != lid
            && by_pn
                .as_ref()
                .is_none_or(|row| row.lid != lid || row.updated_at <= entry.created_at)
        {
            return PairVerdict::Conflict;
        }
        let cache_current = cached
            .as_ref()
            .is_some_and(|entry| entry.lid.as_ref() == lid)
            && reverse.as_deref() == Some(pn);
        let durable_current = by_pn
            .as_ref()
            .is_some_and(|row| row.lid == lid && row.phone_number == pn)
            || by_lid.is_some();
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
    use crate::test_utils::create_test_client;
    use wacore::store::traits::LidPnMappingEntry;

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
}
