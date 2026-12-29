use crate::client::{Client, DurablePhoneMatch, NotificationScope};
use crate::lid_pn_cache::{PictureHashMatch, is_historical_mapping};
use std::time::Duration;
use wacore::crypto::{contact_notification_hash, parse_contact_notification_hash};
use wacore::store::error::Result as StoreResult;
use wacore_binary::{Jid, NodeRef};

pub(super) type ContactTarget<'a> = futures::future::Either<
    std::future::Ready<Result<Option<Jid>, ()>>,
    wacore::runtime::BoxFuture<'a, Result<Option<Jid>, ()>>,
>;

pub(super) fn resolve_contact_target<'a>(
    client: &'a Client,
    scope: NotificationScope<'a>,
    fallback: Option<&Jid>,
    child: &NodeRef<'_>,
) -> ContactTarget<'a> {
    use futures::future::Either::{Left, Right};
    use std::future::ready;
    let mut attrs = child.attrs();
    // WAWebHandleContactNotification checks attribute presence before parsing the JID.
    if child.get_attr("jid").is_some() {
        return Left(ready(Ok(attrs.optional_jid("jid"))));
    }
    let Some(hash) = attrs.optional_string("hash") else {
        return Left(ready(Ok(fallback.cloned())));
    };
    let Some(hash) = parse_contact_notification_hash(&hash) else {
        log::debug!(target: "Client/ContactHash", "Ignoring unusable contact hash");
        return Left(ready(Ok(None)));
    };
    Right(resolve_contact_hash(client, scope, hash))
}

#[inline(never)]
fn resolve_contact_hash<'a>(
    client: &'a Client,
    scope: NotificationScope<'a>,
    hash: [u8; 3],
) -> wacore::runtime::BoxFuture<'a, Result<Option<Jid>, ()>> {
    Box::pin(async move {
        let resolved = scope
            .run(client, async {
                match client.lid_pn_cache.picture_hash_match(hash).await {
                    PictureHashMatch::Verified(lid) => Ok(Some(Jid::lid(lid.as_ref()))),
                    PictureHashMatch::Missing
                    | PictureHashMatch::Candidate(_)
                    | PictureHashMatch::Ambiguous => {
                        resolve_durable_picture_target(client, hash).await
                    }
                }
            })
            .await
            .unwrap_or(Err(()));
        if scope.is_current(client) {
            resolved
        } else {
            Err(())
        }
    })
}

#[inline(never)]
async fn resolve_durable_picture_target(client: &Client, hash: [u8; 3]) -> Result<Option<Jid>, ()> {
    // The bounded index can miss before warm-up or after eviction. A failed
    // storage read cannot establish absence and must not acknowledge delivery.
    let lookup = wacore::runtime::timeout(
        &*client.runtime,
        Duration::from_secs(5),
        read_stable_picture_target(client, hash),
    );
    match lookup.await {
        Ok(Ok(ColdTarget::Stable(target))) => Ok(target),
        Ok(Err(_)) => {
            log::warn!(target: "Client/ContactHash", "Contact hash lookup failed in storage");
            Err(())
        }
        Err(_) => {
            log::warn!(target: "Client/ContactHash", "Contact hash lookup timed out");
            Err(())
        }
        Ok(Ok(ColdTarget::MappingChanged)) => Err(()),
    }
}

enum ColdTarget {
    Stable(Option<Jid>),
    MappingChanged,
}

async fn read_stable_picture_target(client: &Client, hash: [u8; 3]) -> StoreResult<ColdTarget> {
    let cache = &client.lid_pn_cache;
    for _ in 0..2 {
        let (generation, durable_generation) = cache.await_picture_mapping_snapshot().await;
        let (mut candidate, mut ambiguous) = match cache.picture_hash_match(hash).await {
            PictureHashMatch::Verified(lid) => {
                return Ok(ColdTarget::Stable(Some(Jid::lid(lid.as_ref()))));
            }
            PictureHashMatch::Ambiguous => (None, true),
            PictureHashMatch::Candidate(lid) => (Some(lid), false),
            PictureHashMatch::Missing => (None, false),
        };
        // A matching LID or another valid phone does not reinstate a rejected
        // alias. Apply the exclusions before reconciling any cached hints.
        let mut rejected = Vec::new();
        let mut result = read_durable_picture_target(client, hash, &mut rejected).await;
        match cache.picture_match_excluding(hash, &rejected).await {
            PictureHashMatch::Verified(lid) => {
                return Ok(ColdTarget::Stable(Some(Jid::lid(lid.as_ref()))));
            }
            PictureHashMatch::Ambiguous => {
                candidate = None;
                ambiguous = true;
            }
            PictureHashMatch::Candidate(lid) => {
                candidate = Some(lid);
                ambiguous = false;
            }
            PictureHashMatch::Missing if !rejected.is_empty() => {
                candidate = None;
                ambiguous = false;
            }
            PictureHashMatch::Missing => {}
        }
        if matches!(result, Ok(DurableHashMatch::Missing))
            && let Some(hint) = &candidate
            && !hint.has_lid
            && let Some(phone) = hint.phone()
        {
            match revalidate_cached_phone(client, hint, phone).await {
                Ok(true) => {}
                Ok(false) => candidate = None,
                Err(error) => result = Err(error),
            }
        }
        let aliases_agree =
            if ambiguous && let Ok(DurableHashMatch::Unique { lid, phone }) = &result {
                cache
                    .picture_aliases_agree(hash, lid, phone.as_deref(), &rejected)
                    .await
            } else {
                !ambiguous
            };
        if cache.mutation_generation() == generation
            && cache.durable_mapping_generation() == durable_generation
        {
            let target = match result? {
                DurableHashMatch::Unsettled => continue,
                DurableHashMatch::Ambiguous => None,
                DurableHashMatch::Missing => {
                    candidate.map(|binding| Jid::lid(binding.lid.as_ref()))
                }
                DurableHashMatch::Unique { lid, phone }
                    if aliases_agree
                        && candidate.as_ref().is_none_or(|hint| {
                            hint.lid.as_ref() == lid
                                || (!hint.has_lid
                                    && phone.is_some()
                                    && hint.phone() == phone.as_deref())
                        }) =>
                {
                    Some(Jid::lid(lid))
                }
                DurableHashMatch::Unique { .. } => None,
            };
            if let Some(target) = &target {
                cache
                    .mark_picture_hash_checked(hash, &target.user, generation, durable_generation)
                    .await;
            }
            return Ok(ColdTarget::Stable(target));
        }
    }
    Ok(ColdTarget::MappingChanged)
}

enum DurableHashMatch {
    Missing,
    Unique { lid: String, phone: Option<String> },
    Ambiguous,
    Unsettled,
}

async fn revalidate_cached_phone(
    client: &Client,
    hint: &crate::lid_pn_cache::PictureHashCandidate,
    phone: &str,
) -> StoreResult<bool> {
    let cache = &client.lid_pn_cache;
    if !cache
        .revalidate_picture_phone_hint(hint, phone)
        .await
        .map_err(|_| {
            wacore::store::error::StoreError::Io(std::io::Error::other(
                "contact alias cache read failed",
            ))
        })?
    {
        return Ok(false);
    }
    let durable = client
        .persistence_manager
        .backend()
        .get_lid_mapping(&hint.lid)
        .await?;
    if let Some(durable) = durable.filter(|mapping| mapping.phone_number != phone) {
        return cache.phone_alias_retired(&durable).await;
    }
    Ok(true)
}

async fn read_durable_picture_target(
    client: &Client,
    hash: [u8; 3],
    rejected: &mut Vec<String>,
) -> StoreResult<DurableHashMatch> {
    let backend = client.persistence_manager.backend();
    let mut lid = None;
    let mut phones = Vec::new();
    for mapping in backend.get_all_lid_mappings().await? {
        if contact_notification_hash(&mapping.lid) == hash {
            if lid.as_ref().is_some_and(|known| known != &mapping.lid) {
                return Ok(DurableHashMatch::Ambiguous);
            }
            lid = Some(mapping.lid);
        }
        if contact_notification_hash(&mapping.phone_number) == hash {
            phones.push(mapping.phone_number);
        }
    }
    client
        .lid_pn_cache
        .append_retained_picture_phones(hash, &mut phones);
    match (
        lid,
        read_durable_phone_candidates(client, phones, rejected).await?,
    ) {
        (Some(lid), DurableHashMatch::Unique { lid: phone_lid, .. }) if lid != phone_lid => {
            Ok(DurableHashMatch::Ambiguous)
        }
        (Some(lid), DurableHashMatch::Missing) => Ok(DurableHashMatch::Unique { lid, phone: None }),
        (_, result) => Ok(result),
    }
}

async fn read_durable_phone_candidates(
    client: &Client,
    mut phones: Vec<String>,
    rejected: &mut Vec<String>,
) -> StoreResult<DurableHashMatch> {
    phones.sort_unstable();
    phones.dedup();
    let mut selected = DurableHashMatch::Missing;
    for phone in phones {
        // A retired alias left on disk must not turn an otherwise unique
        // live alias into a collision.
        let lid = match client.read_durable_phone_hash_owner(&phone).await? {
            DurablePhoneMatch::Unsettled => return Ok(DurableHashMatch::Unsettled),
            DurablePhoneMatch::Missing => continue,
            DurablePhoneMatch::Stored(row) => {
                if is_historical_mapping(&row)
                    && client
                        .confirmed_phone_entry(&row.lid, &phone)
                        .await?
                        .is_none_or(|entry| entry.created_at < row.updated_at)
                {
                    // A surviving reverse alias can answer routing lookups but
                    // cannot identify a picture's subject without confirmation.
                    rejected.push(phone);
                    continue;
                }
                row.lid
            }
            DurablePhoneMatch::Live(lid) => lid.to_string(),
        };
        if !matches!(selected, DurableHashMatch::Missing) {
            return Ok(DurableHashMatch::Ambiguous);
        }
        selected = DurableHashMatch::Unique {
            lid,
            phone: Some(phone),
        };
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lid_pn_cache::LearningSource;

    #[tokio::test]
    async fn a_promoted_historical_alias_needs_live_confirmation_for_a_phone_picture() {
        use crate::lid_pn_cache::LidPnEntry;
        use crate::test_utils::{
            create_iq_test_client_with_runtime_and_config, wait_for_lid_pn_startup,
        };
        use wacore::store::InMemoryBackend;
        use wacore::store::traits::LidPnMappingEntry;

        let config = crate::cache_config::CacheConfig::default()
            .with_lid_pn_cache(crate::cache_config::CacheEntryConfig::new(None, 4));
        let (client, _) = create_iq_test_client_with_runtime_and_config(
            std::sync::Arc::new(InMemoryBackend::new()),
            std::sync::Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        wait_for_lid_pn_startup(&client).await;
        let owner = "111111111111111";
        let alias = "111111111111112";
        let phone = "12025550111";
        let backend = client.persistence_manager.backend();
        for (lid, number, rank, source) in [
            (owner, phone, 0, LearningSource::MigrationSyncOld),
            (alias, phone, -1, LearningSource::MigrationSyncOld),
            (owner, "12025550112", 2, LearningSource::Usync),
        ] {
            backend
                .put_lid_mapping(&LidPnMappingEntry {
                    lid: lid.into(),
                    phone_number: number.into(),
                    created_at: rank,
                    updated_at: rank,
                    learning_source: source.as_str().into(),
                })
                .await
                .unwrap();
        }
        assert_eq!(
            backend.get_pn_mapping(phone).await.unwrap().unwrap().lid,
            alias
        );
        let mut rejected = Vec::new();
        assert!(matches!(
            read_durable_picture_target(&client, contact_notification_hash(phone), &mut rejected)
                .await
                .unwrap(),
            DurableHashMatch::Missing
        ));
        assert_eq!(rejected, [phone]);
        assert!(
            matches!(read_durable_picture_target(&client, contact_notification_hash(alias), &mut Vec::new()).await.unwrap(), DurableHashMatch::Unique { lid, phone: None } if lid == alias)
        );

        client.get_lid_pn_entry_by_user(phone, false).await.unwrap();
        client
            .learn_lid_pn_mapping_fast(alias, phone, LearningSource::PeerLidMessage, true)
            .await;
        let hash = contact_notification_hash(phone);
        assert!(matches!(
            client.lid_pn_cache.picture_hash_match(hash).await,
            PictureHashMatch::Candidate(_)
        ));
        assert!(matches!(
            read_stable_picture_target(&client, hash).await.unwrap(),
            ColdTarget::Stable(None)
        ));

        client
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                alias,
                phone,
                3,
                LearningSource::Usync,
            ))
            .await;
        assert!(
            matches!(read_durable_picture_target(&client, contact_notification_hash(phone), &mut Vec::new()).await.unwrap(), DurableHashMatch::Unique { lid, .. } if lid == alias)
        );
    }

    #[tokio::test]
    async fn a_durable_phone_winner_preserves_the_other_phones_exclusions() {
        use crate::test_utils::{create_test_client, wait_for_lid_pn_startup};
        use wacore::store::traits::LidPnMappingEntry;
        let client = create_test_client().await;
        wait_for_lid_pn_startup(&client).await;
        let backend = client.persistence_manager.backend();
        let winner = "12025550102";
        let historical = ["12025550101", "12025550103"];
        for (lid, phone, rank, source) in [
            (
                "100000000000101",
                historical[0],
                -1,
                LearningSource::MigrationSyncOld,
            ),
            ("100000000000102", winner, 2, LearningSource::Usync),
            (
                "100000000000103",
                historical[1],
                -1,
                LearningSource::BlocklistInactive,
            ),
        ] {
            backend
                .put_lid_mapping(&LidPnMappingEntry {
                    lid: lid.into(),
                    phone_number: phone.into(),
                    created_at: rank,
                    updated_at: rank,
                    learning_source: source.as_str().into(),
                })
                .await
                .unwrap();
        }
        let mut rejected = Vec::new();
        let result = read_durable_phone_candidates(
            &client,
            vec![
                historical[1].into(),
                winner.into(),
                historical[0].into(),
                historical[1].into(),
            ],
            &mut rejected,
        )
        .await
        .unwrap();
        assert!(
            matches!(result, DurableHashMatch::Unique{lid,phone:Some(number)} if lid == "100000000000102" && number == winner)
        );
        assert_eq!(rejected, historical);
    }

    #[tokio::test]
    async fn a_retired_durable_phone_does_not_make_the_other_alias_ambiguous() {
        use crate::lid_pn_cache::{LearningSource, LidPnEntry};
        use crate::test_utils::{create_test_client, wait_for_lid_pn_startup};
        use wacore::store::traits::LidPnMappingEntry;

        let client = create_test_client().await;
        wait_for_lid_pn_startup(&client).await;
        let retired = "12025550111";
        let surviving = "12025550112";
        let previous = "111111111111111";
        let owner = "111111111111112";
        let backend = client.persistence_manager.backend();
        for (lid, phone) in [(previous, retired), (owner, surviving)] {
            backend
                .put_lid_mapping(&LidPnMappingEntry {
                    lid: lid.into(),
                    phone_number: phone.into(),
                    created_at: 1,
                    updated_at: 1,
                    learning_source: "usync".into(),
                })
                .await
                .unwrap();
        }
        client
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                previous,
                "12025550113",
                2,
                LearningSource::Usync,
            ))
            .await;
        assert!(matches!(
            read_durable_phone_candidates(&client, vec![retired.into(), surviving.into()], &mut Vec::new()).await.unwrap(),
            DurableHashMatch::Unique { lid, phone: Some(phone) } if lid == owner && phone == surviving
        ));
    }

    #[tokio::test]
    async fn cold_picture_lookup_rejects_an_old_phone_hash_after_reverse_eviction() {
        use crate::lid_pn_cache::{LearningSource, LidPnEntry};
        use crate::test_utils::{create_test_client, wait_for_lid_pn_startup};
        use std::sync::atomic::Ordering;
        use wacore::store::traits::LidPnMappingEntry;

        let client = create_test_client().await;
        wait_for_lid_pn_startup(&client).await;
        let lid = "111111111111111";
        let old = "12025550111";
        let new = "12025550112";
        let hash = contact_notification_hash(old);
        let cache = &client.lid_pn_cache;
        cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                old,
                1,
                LearningSource::Usync,
            ))
            .await;
        cache.evict_reverse_for_tests(lid).await;
        assert!(matches!(
            cache.picture_hash_match(hash).await,
            PictureHashMatch::Candidate(_)
        ));
        cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                new,
                2,
                LearningSource::Usync,
            ))
            .await;
        let shutdown = client.connection_shutdown_signal();
        let scope = NotificationScope::new(
            client.connection_generation.load(Ordering::Acquire),
            &shutdown,
        );
        assert!(matches!(
            cache.picture_hash_match(hash).await,
            PictureHashMatch::Missing
        ));
        for (phone, timestamp) in [(old, 1), (new, 2)] {
            client
                .persistence_manager
                .backend()
                .put_lid_mapping(&LidPnMappingEntry {
                    lid: lid.into(),
                    phone_number: phone.into(),
                    created_at: timestamp,
                    updated_at: timestamp,
                    learning_source: "usync".into(),
                })
                .await
                .unwrap();
            assert_eq!(resolve_contact_hash(&client, scope, hash).await, Ok(None));
            cache.evict_reverse_for_tests(lid).await;
            assert_eq!(resolve_contact_hash(&client, scope, hash).await, Ok(None));
        }
    }

    #[tokio::test]
    async fn offline_picture_alias_does_not_override_the_durable_phone() {
        use crate::lid_pn_cache::LearningSource;
        use crate::test_utils::{create_test_client, wait_for_lid_pn_startup};
        use std::sync::atomic::Ordering;
        use wacore::store::traits::LidPnMappingEntry;

        let client = create_test_client().await;
        wait_for_lid_pn_startup(&client).await;
        let lid = "111111111111111";
        let old = "12025550111";
        let current = "12025550112";
        client
            .persistence_manager
            .backend()
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.into(),
                phone_number: current.into(),
                created_at: 1,
                updated_at: 1,
                learning_source: "usync".into(),
            })
            .await
            .unwrap();
        client
            .learn_lid_pn_mapping_fast(lid, old, LearningSource::PeerLidMessage, true)
            .await;
        assert_eq!(
            client.lid_pn_cache.get_phone_number(lid).await.as_deref(),
            Some(old)
        );
        let shutdown = client.connection_shutdown_signal();
        let scope = NotificationScope::new(
            client.connection_generation.load(Ordering::Acquire),
            &shutdown,
        );
        for _ in 0..2 {
            assert_eq!(
                resolve_contact_hash(&client, scope, contact_notification_hash(current)).await,
                Ok(Some(Jid::lid(lid)))
            );
            assert_eq!(
                resolve_contact_hash(&client, scope, contact_notification_hash(old)).await,
                Ok(None)
            );
            client.lid_pn_cache.evict_reverse_for_tests(lid).await;
        }
    }

    #[tokio::test]
    async fn picture_hash_prefers_a_newer_reciprocal_phone_owner() {
        use crate::lid_pn_cache::{LearningSource, LidPnEntry};
        use crate::test_utils::{create_test_client, wait_for_lid_pn_startup};
        use std::sync::atomic::Ordering;
        use wacore::store::traits::LidPnMappingEntry;

        let client = create_test_client().await;
        wait_for_lid_pn_startup(&client).await;
        let old_lid = "111111111111111";
        let new_lid = "111111111111112";
        let phone = "12025550111";
        let backend = client.persistence_manager.backend();
        backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: old_lid.into(),
                phone_number: phone.into(),
                created_at: 1,
                updated_at: 1,
                learning_source: "usync".into(),
            })
            .await
            .unwrap();
        for (lid, at) in [(old_lid, 1), (new_lid, 2)] {
            client
                .lid_pn_cache
                .add(&LidPnEntry::with_timestamp(
                    lid,
                    phone,
                    at,
                    LearningSource::Usync,
                ))
                .await;
        }
        let shutdown = client.connection_shutdown_signal();
        let scope = NotificationScope::new(
            client.connection_generation.load(Ordering::Acquire),
            &shutdown,
        );
        assert_eq!(
            resolve_contact_hash(&client, scope, contact_notification_hash(phone)).await,
            Ok(Some(Jid::lid(new_lid)))
        );
        let cache = &client.lid_pn_cache;
        cache.evict_forward_for_tests(phone).await;
        cache.evict_reverse_for_tests(new_lid).await;
        client.get_lid_pn_entry_by_user(phone, false).await.unwrap();
        cache
            .add(&LidPnEntry::with_timestamp(
                "111111111111113",
                "12025550113",
                3,
                LearningSource::Usync,
            ))
            .await;
        assert_eq!(
            resolve_contact_hash(&client, scope, contact_notification_hash(phone)).await,
            Ok(Some(Jid::lid(new_lid)))
        );
    }

    #[tokio::test]
    async fn picture_hash_uses_durable_owner_when_the_same_phone_has_a_cached_owner() {
        use crate::lid_pn_cache::{LearningSource, LidPnEntry};
        use crate::test_utils::{create_test_client, wait_for_lid_pn_startup};
        use std::sync::atomic::Ordering;
        use wacore::store::traits::LidPnMappingEntry;

        let client = create_test_client().await;
        wait_for_lid_pn_startup(&client).await;
        let phone = "12025550111";
        let cached_lid = "111111111111111";
        let durable_lid = "111111111111112";
        let backend = client.persistence_manager.backend();
        backend
            .put_lid_mappings(&[(cached_lid, 10, 10), (durable_lid, 5, 20)].map(
                |(lid, created_at, updated_at)| LidPnMappingEntry {
                    lid: lid.into(),
                    phone_number: phone.into(),
                    created_at,
                    updated_at,
                    learning_source: "usync".into(),
                },
            ))
            .await
            .unwrap();
        client
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                cached_lid,
                phone,
                10,
                LearningSource::Usync,
            ))
            .await;
        let shutdown = client.connection_shutdown_signal();
        let scope = NotificationScope::new(
            client.connection_generation.load(Ordering::Acquire),
            &shutdown,
        );
        assert_eq!(
            resolve_contact_hash(&client, scope, contact_notification_hash(phone)).await,
            Ok(Some(Jid::lid(durable_lid))),
        );
    }

    #[tokio::test]
    async fn cold_picture_lookup_waits_for_published_mapping_to_become_durable() {
        use crate::cache_config::{CacheConfig, CacheEntryConfig};
        use crate::lid_pn_cache::{LearningSource, LidPnEntry};
        use crate::store::release::tests::ProbeBackend;
        use crate::test_utils::{
            create_iq_test_client_with_runtime_and_config, wait_for_lid_pn_startup,
        };
        use std::sync::Arc;
        use std::sync::atomic::Ordering;
        use wacore::store::traits::LidPnMappingEntry;

        let (probe, _) = ProbeBackend::new();
        let backend = Arc::clone(&probe.backend);
        let (client, _transport) = create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::runtime_impl::TokioRuntime),
            CacheConfig::default().with_lid_pn_cache(CacheEntryConfig::new(None, 0)),
        )
        .await;
        wait_for_lid_pn_startup(&client).await;
        let phone = "12025550111";
        let lid = "111111111111111";
        let guard = client.lid_pn_cache.lock_mutation().await;
        let publication = client.lid_pn_cache.begin_durable_mapping_write(&guard);
        client
            .lid_pn_cache
            .add_guarded(&LidPnEntry::new(lid, phone, LearningSource::Usync), &guard)
            .await;
        let shutdown = client.connection_shutdown_signal();
        let scope = NotificationScope::new(
            client.connection_generation.load(Ordering::Acquire),
            &shutdown,
        );
        let mut target = std::pin::pin!(resolve_contact_hash(
            &client,
            scope,
            contact_notification_hash(phone),
        ));
        assert!(futures::poll!(&mut target).is_pending());
        backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.into(),
                phone_number: phone.into(),
                created_at: 1,
                updated_at: 1,
                learning_source: "usync".into(),
            })
            .await
            .unwrap();
        drop(publication);
        assert_eq!(target.await, Ok(Some(Jid::lid(lid))));

        guard.mark_write();
        let mut target = std::pin::pin!(resolve_contact_hash(
            &client,
            scope,
            contact_notification_hash(phone),
        ));
        assert!(futures::poll!(&mut target).is_pending());
        guard.mark_visible();
        assert_eq!(target.await, Ok(Some(Jid::lid(lid))));
        drop(guard);
    }

    #[tokio::test]
    async fn picture_hash_cold_lookup_rechecks_a_late_memory_only_mapping() {
        use crate::lid_pn_cache::{LearningSource, LidPnEntry};
        use crate::test_utils::{create_test_client, wait_for_lid_pn_startup};
        use std::sync::atomic::Ordering;

        let client = create_test_client().await;
        wait_for_lid_pn_startup(&client).await;
        let lid = "111111111111111";
        let phone = "12025550111";
        let hash = contact_notification_hash(phone);
        assert!(
            client
                .lid_pn_cache
                .lid_for_contact_hash(hash)
                .await
                .is_none()
        );

        client
            .lid_pn_cache
            .add(&LidPnEntry::new(lid, phone, LearningSource::Usync))
            .await;
        assert!(
            client
                .persistence_manager
                .backend()
                .get_pn_mapping(phone)
                .await
                .unwrap()
                .is_none()
        );

        let shutdown = client.connection_shutdown_signal();
        let scope = NotificationScope::new(
            client.connection_generation.load(Ordering::Acquire),
            &shutdown,
        );
        assert_eq!(
            resolve_contact_hash(&client, scope, hash).await,
            Ok(Some(Jid::lid(lid)))
        );
    }
}
