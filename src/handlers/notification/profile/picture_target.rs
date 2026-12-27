use crate::client::{Client, NotificationScope};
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
    if let Some(lid) = client.lid_pn_cache.lid_for_contact_hash(hash).await {
        return Ok(Some(Jid::lid(lid.as_ref())));
    }
    resolve_durable_picture_target(client, scope, hash).await
}

#[inline(never)]
async fn resolve_durable_picture_target(
    client: &Client,
    scope: NotificationScope<'_>,
    hash: [u8; 3],
) -> Result<Option<Jid>, ()> {
    let generation = client.lid_pn_cache.mutation_generation();
    // The bounded index can miss before warm-up or after eviction. A failed
    // storage read cannot establish absence and must not acknowledge delivery.
    let lookup = wacore::runtime::timeout(
        &*client.runtime,
        Duration::from_secs(5),
        read_durable_picture_target(client, hash),
    );
    let result = match scope.run(client, lookup).await {
        Some(Ok(Ok(target))) => target,
        Some(Ok(Err(_))) => {
            log::warn!(target: "Client/Picture", "Contact hash lookup failed in storage");
            return Err(());
        }
        Some(Err(_)) => {
            log::warn!(target: "Client/Picture", "Contact hash lookup timed out");
            return Err(());
        }
        None => return Err(()),
    };
    if !scope.is_current(client) {
        return Err(());
    }
    if generation & 1 == 0 && generation == client.lid_pn_cache.mutation_generation() {
        return Ok(result);
    }
    // A newer live observation may have landed while storage was reading.
    scope
        .run(client, client.lid_pn_cache.lid_for_contact_hash(hash))
        .await
        .flatten()
        .map(|lid| Some(Jid::lid(lid.as_ref())))
        .ok_or(())
}

async fn read_durable_picture_target(client: &Client, hash: [u8; 3]) -> StoreResult<Option<Jid>> {
    let backend = client.persistence_manager.backend();
    let mut lid = None;
    let mut phone = None;
    for mapping in backend.get_all_lid_mappings().await? {
        for (candidate, matched) in [(mapping.lid, &mut lid), (mapping.phone_number, &mut phone)] {
            if contact_notification_hash(&candidate) == hash {
                if matched.as_ref().is_some_and(|known| known != &candidate) {
                    return Ok(None);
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
        (Some(lid), Some(other)) if lid != other => None,
        (lid, phone_lid) => lid.or(phone_lid).map(Jid::lid),
    })
}
