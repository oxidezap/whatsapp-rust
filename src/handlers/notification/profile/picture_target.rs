use crate::client::{Client, NotificationScope};
use crate::lid_pn_cache::{PictureHashMatch, PicturePhoneOwner};
use std::time::Duration;
use wacore::crypto::{contact_notification_hash, parse_contact_notification_hash};
use wacore::store::error::Result as StoreResult;
use wacore_binary::{Jid, NodeRef};

pub(super) async fn resolve_picture_target(
    client: &Client,
    scope: NotificationScope<'_>,
    from: &Jid,
    child: &NodeRef<'_>,
) -> Result<Option<Jid>, ()> {
    let mut attrs = child.attrs();
    if let Some(jid) = attrs.optional_jid("jid") {
        return Ok(Some(jid));
    }
    let Some(hash) = attrs.optional_string("hash") else {
        return Ok(Some(from.clone()));
    };
    let Some(hash) = parse_contact_notification_hash(&hash) else {
        log::debug!(target: "Client/Picture", "Ignoring unusable contact hash");
        return Ok(None);
    };
    resolve_picture_hash(client, scope, hash).await
}

#[inline(never)]
fn resolve_picture_hash<'a>(
    client: &'a Client,
    scope: NotificationScope<'a>,
    hash: [u8; 3],
) -> wacore::runtime::BoxFuture<'a, Result<Option<Jid>, ()>> {
    Box::pin(async move {
        scope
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
            .unwrap_or(Err(()))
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
            log::warn!(target: "Client/Picture", "Contact hash lookup failed in storage");
            Err(())
        }
        Err(_) => {
            log::warn!(target: "Client/Picture", "Contact hash lookup timed out");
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
        let mut result = read_durable_picture_target(client, hash, candidate.as_ref()).await;
        match cache.picture_hash_match(hash).await {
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
                    .picture_aliases_agree(hash, lid, phone.as_deref())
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

fn picture_alias_cache_error(
    _: crate::cache_store::CacheError,
) -> wacore::store::error::StoreError {
    wacore::store::error::StoreError::Io(std::io::Error::other("contact alias cache read failed"))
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
        .map_err(picture_alias_cache_error)?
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
    hint: Option<&crate::lid_pn_cache::PictureHashCandidate>,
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
    match (
        lid,
        read_durable_phone_candidates(client, phones, hint).await?,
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
    hint: Option<&crate::lid_pn_cache::PictureHashCandidate>,
) -> StoreResult<DurableHashMatch> {
    phones.sort_unstable();
    phones.dedup();
    let mut selected = DurableHashMatch::Missing;
    for phone in phones {
        // A retired alias left on disk must not turn an otherwise unique
        // live alias into a collision.
        match read_durable_picture_phone(client, &phone, hint).await? {
            DurablePhoneMatch::Unsettled => return Ok(DurableHashMatch::Unsettled),
            DurablePhoneMatch::Stable(None) => {}
            DurablePhoneMatch::Stable(Some(lid))
                if matches!(selected, DurableHashMatch::Missing) =>
            {
                selected = DurableHashMatch::Unique {
                    lid,
                    phone: Some(phone),
                };
            }
            DurablePhoneMatch::Stable(Some(_)) => return Ok(DurableHashMatch::Ambiguous),
        }
    }
    Ok(selected)
}

enum DurablePhoneMatch {
    Stable(Option<String>),
    Unsettled,
}

async fn read_durable_picture_phone(
    client: &Client,
    phone: &str,
    hint: Option<&crate::lid_pn_cache::PictureHashCandidate>,
) -> StoreResult<DurablePhoneMatch> {
    let backend = client.persistence_manager.backend();
    if let Some(mapping) = backend.get_pn_mapping(phone).await? {
        let cache = &client.lid_pn_cache;
        let owner = cache
            .picture_phone_owner(&mapping, hint)
            .await
            .map_err(picture_alias_cache_error)?;
        let (cached, prefer_durable) = match owner {
            PicturePhoneOwner::Cached { lid, observed_at } => {
                let reverse = backend.get_lid_mapping(lid.as_ref()).await?;
                match reverse.as_ref() {
                    Some(row) if row.phone_number != phone && row.updated_at > observed_at => {
                        (None, true)
                    }
                    Some(row)
                        if row.phone_number == phone
                            && row.updated_at == mapping.updated_at
                            && observed_at == mapping.updated_at =>
                    {
                        (Some(lid), true)
                    }
                    _ => (Some(lid), false),
                }
            }
            PicturePhoneOwner::Contradicted(lid) => {
                if backend
                    .get_lid_mapping(lid.as_ref())
                    .await?
                    .is_none_or(|row| row.phone_number == phone)
                {
                    return Ok(DurablePhoneMatch::Unsettled);
                }
                (None, true)
            }
            PicturePhoneOwner::Unsettled => return Ok(DurablePhoneMatch::Unsettled),
            PicturePhoneOwner::Durable => (None, true),
        };
        let selected = if prefer_durable && !cache.phone_alias_retired(&mapping).await? {
            Some(mapping.lid)
        } else {
            cached.map(|lid| lid.to_string())
        };
        return Ok(DurablePhoneMatch::Stable(selected));
    }
    Ok(DurablePhoneMatch::Stable(None))
}

#[cfg(test)]
mod tests {
    use super::*;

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
            read_durable_phone_candidates(&client, vec![retired.into(), surviving.into()], None).await.unwrap(),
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
            assert_eq!(resolve_picture_hash(&client, scope, hash).await, Ok(None));
            cache.evict_reverse_for_tests(lid).await;
            assert_eq!(resolve_picture_hash(&client, scope, hash).await, Ok(None));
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
                resolve_picture_hash(&client, scope, contact_notification_hash(current)).await,
                Ok(Some(Jid::lid(lid)))
            );
            assert_eq!(
                resolve_picture_hash(&client, scope, contact_notification_hash(old)).await,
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
            resolve_picture_hash(&client, scope, contact_notification_hash(phone)).await,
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
            resolve_picture_hash(&client, scope, contact_notification_hash(phone)).await,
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
            resolve_picture_hash(&client, scope, contact_notification_hash(phone)).await,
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
        let mut target = std::pin::pin!(resolve_picture_hash(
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
        let mut target = std::pin::pin!(resolve_picture_hash(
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
            resolve_picture_hash(&client, scope, hash).await,
            Ok(Some(Jid::lid(lid)))
        );
    }
}
