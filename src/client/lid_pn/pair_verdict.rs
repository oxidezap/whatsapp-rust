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
        let (cached, reverse, by_pn, by_lid) = futures::join!(
            self.lid_pn_cache.get_entry_by_phone(pn),
            self.lid_pn_cache.get_phone_number(lid),
            backend.get_pn_mapping(pn),
            backend.get_lid_mapping(lid),
        );
        let (by_pn, by_lid) = match (by_pn, by_lid) {
            (Ok(by_pn), Ok(by_lid)) => (by_pn, by_lid),
            _ => return PairVerdict::Unknown,
        };
        if let Some(row) = &by_pn
            && row.lid != lid
        {
            // A cached pair learned no earlier than the durable
            // row is not superseded by it, whichever LID it names:
            // the row only wins when strictly newer than the cache.
            let cache_not_older = cached
                .as_ref()
                .is_some_and(|entry| row.updated_at <= entry.created_at);
            if cache_not_older {
                // One-way forward evidence never proves ownership,
                // and a durable row naming another owner for this
                // LID vetoes the pair.
                let entry = cached.as_ref().expect("cache_not_older");
                let lid_owner_ok = by_lid
                    .as_ref()
                    .is_none_or(|owner| owner.lid == lid && owner.phone_number == pn);
                return if entry.lid.as_ref() == lid
                    && reverse.as_deref() == Some(pn)
                    && lid_owner_ok
                {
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
        if reverse.as_deref().is_some_and(|owner| owner != pn)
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
        // A durable row naming another owner for the cached LID
        // vetoes the pair even when it is older than the cache.
        backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: current.into(),
                phone_number: "15555550131".into(),
                created_at: 1,
                updated_at: 1,
                learning_source: "usync".into(),
            })
            .await
            .unwrap();
        assert_eq!(
            client.pair_verdict(pn, current).await,
            PairVerdict::Conflict
        );
    }
}
