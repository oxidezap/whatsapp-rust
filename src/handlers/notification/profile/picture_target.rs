use crate::client::{Client, NotificationScope};
use crate::lid_pn_cache::PictureHashMatch;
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
    match scope
        .run(client, client.lid_pn_cache.picture_hash_match(hash))
        .await
    {
        Some(PictureHashMatch::Verified(lid)) => Ok(Some(Jid::lid(lid.as_ref()))),
        Some(PictureHashMatch::Ambiguous) => Ok(None),
        Some(PictureHashMatch::Missing | PictureHashMatch::Candidate(_)) => {
            resolve_durable_picture_target(client, scope, hash).await
        }
        None => Err(()),
    }
}

#[inline(never)]
async fn resolve_durable_picture_target(
    client: &Client,
    scope: NotificationScope<'_>,
    hash: [u8; 3],
) -> Result<Option<Jid>, ()> {
    // The bounded index can miss before warm-up or after eviction. A failed
    // storage read cannot establish absence and must not acknowledge delivery.
    let lookup = wacore::runtime::timeout(
        &*client.runtime,
        Duration::from_secs(5),
        read_stable_picture_target(client, hash),
    );
    match scope.run(client, lookup).await {
        Some(Ok(Ok(ColdTarget::Stable(target)))) if scope.is_current(client) => Ok(target),
        Some(Ok(Err(_))) => {
            log::warn!(target: "Client/Picture", "Contact hash lookup failed in storage");
            Err(())
        }
        Some(Err(_)) => {
            log::warn!(target: "Client/Picture", "Contact hash lookup timed out");
            Err(())
        }
        _ => Err(()),
    }
}

enum ColdTarget {
    Stable(Option<Jid>),
    MappingChanged,
}

async fn read_stable_picture_target(client: &Client, hash: [u8; 3]) -> StoreResult<ColdTarget> {
    let cache = &client.lid_pn_cache;
    for _ in 0..2 {
        // Sample before the second cache read so a publish between the fast
        // miss and storage cannot turn a known, memory-only contact into absence.
        let generation = cache.mutation_generation();
        let mut candidate = match cache.picture_hash_match(hash).await {
            PictureHashMatch::Verified(lid) => {
                return Ok(ColdTarget::Stable(Some(Jid::lid(lid.as_ref()))));
            }
            PictureHashMatch::Ambiguous => return Ok(ColdTarget::Stable(None)),
            PictureHashMatch::Candidate(lid) => Some(lid),
            PictureHashMatch::Missing => None,
        };
        let result = read_durable_picture_target(client, hash).await;
        match cache.picture_hash_match(hash).await {
            PictureHashMatch::Verified(lid) => {
                return Ok(ColdTarget::Stable(Some(Jid::lid(lid.as_ref()))));
            }
            PictureHashMatch::Ambiguous => return Ok(ColdTarget::Stable(None)),
            PictureHashMatch::Candidate(lid) => candidate = Some(lid),
            PictureHashMatch::Missing => {}
        }
        if generation & 1 == 0 && cache.mutation_generation() == generation {
            let target = match result? {
                DurableHashMatch::Ambiguous => None,
                DurableHashMatch::Missing => candidate.as_deref().map(Jid::lid),
                DurableHashMatch::Unique(lid)
                    if candidate.as_deref().is_none_or(|hint| hint == lid) =>
                {
                    Some(Jid::lid(lid))
                }
                DurableHashMatch::Unique(_) => None,
            };
            if let Some(target) = &target {
                cache
                    .mark_picture_hash_checked(hash, &target.user, generation)
                    .await;
            }
            return Ok(ColdTarget::Stable(target));
        }
    }
    Ok(ColdTarget::MappingChanged)
}

enum DurableHashMatch {
    Missing,
    Unique(String),
    Ambiguous,
}

async fn read_durable_picture_target(
    client: &Client,
    hash: [u8; 3],
) -> StoreResult<DurableHashMatch> {
    let backend = client.persistence_manager.backend();
    let mut lid = None;
    let mut phone = None;
    for mapping in backend.get_all_lid_mappings().await? {
        for (candidate, matched) in [(mapping.lid, &mut lid), (mapping.phone_number, &mut phone)] {
            if contact_notification_hash(&candidate) == hash {
                if matched.as_ref().is_some_and(|known| known != &candidate) {
                    return Ok(DurableHashMatch::Ambiguous);
                }
                *matched = Some(candidate);
            }
        }
    }
    // Several durable LID rows can name one phone. Use the backend's current
    // reverse owner rather than the unspecified order of the warm-up rows.
    let phone_lid = if let Some(phone) = phone {
        backend
            .get_pn_mapping(&phone)
            .await?
            .map(|mapping| mapping.lid)
    } else {
        None
    };
    Ok(match (lid, phone_lid) {
        (Some(lid), Some(other)) if lid != other => DurableHashMatch::Ambiguous,
        (Some(lid), _) | (_, Some(lid)) => DurableHashMatch::Unique(lid),
        (None, None) => DurableHashMatch::Missing,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
            resolve_durable_picture_target(&client, scope, hash).await,
            Ok(Some(Jid::lid(lid)))
        );
    }
}
