use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use wacore::store::traits::{Backend, LidPnMappingEntry, LidPnMappingSnapshot};
use wacore::types::events::{Event, EventKind, LidPnMappingsStored, StoredLidPnMapping};
use wacore_binary::Jid;

use crate::client::Client;

/// Keeps [Event::LidPnMappingsStored] enabled for one consumer.
///
/// Dropping the final lease disables these events. The lease does not keep
/// the client alive.
#[must_use = "dropping the lease immediately disables LID-PN mapping events"]
pub struct LidPnMappingEventsLease {
    client: std::sync::Weak<Client>,
}

impl Drop for LidPnMappingEventsLease {
    fn drop(&mut self) {
        if let Some(client) = self.client.upgrade() {
            let previous = client.lid_pn_mapping_events.fetch_sub(1, Ordering::Relaxed);
            debug_assert!(previous > 0, "LID-PN mapping events lease underflow");
        }
    }
}

const BULK_READ_THRESHOLD: usize = 16;

fn current(snapshot: &LidPnMappingSnapshot) -> Option<&LidPnMappingEntry> {
    let lid = snapshot.by_lid.as_ref()?;
    let phone = snapshot.by_phone.as_ref()?;
    (lid.lid == phone.lid && lid.phone_number == phone.phone_number).then_some(lid)
}

async fn read_snapshots(
    backend: &dyn Backend,
    writes: &[LidPnMappingEntry],
) -> wacore::store::error::Result<Vec<LidPnMappingSnapshot>> {
    if writes.len() < BULK_READ_THRESHOLD {
        let mut snapshots = Vec::with_capacity(writes.len());
        for write in writes {
            snapshots.push(
                backend
                    .get_lid_pn_mapping_snapshot(&write.phone_number, &write.lid)
                    .await?,
            );
        }
        return Ok(snapshots);
    }

    // Initial pairing can sync thousands of pairs; avoid a query per pair.
    let all = backend.get_all_lid_mappings().await?;
    let lids: HashMap<&str, &LidPnMappingEntry> =
        all.iter().map(|row| (row.lid.as_str(), row)).collect();
    let mut phones: HashMap<&str, (&LidPnMappingEntry, bool)> = HashMap::new();
    for row in &all {
        match phones.get_mut(row.phone_number.as_str()) {
            Some((owner, tied)) => {
                if row.updated_at > owner.updated_at {
                    *owner = row;
                    *tied = false;
                } else if row.updated_at == owner.updated_at && row.lid != owner.lid {
                    *tied = true;
                }
            }
            None => {
                phones.insert(row.phone_number.as_str(), (row, false));
            }
        }
    }

    let mut snapshots = Vec::with_capacity(writes.len());
    for write in writes {
        let phone = phones.get(write.phone_number.as_str());
        if phone.is_some_and(|(_, tied)| *tied) {
            // Let the backend resolve timestamp ties with its own lookup rules.
            snapshots.push(
                backend
                    .get_lid_pn_mapping_snapshot(&write.phone_number, &write.lid)
                    .await?,
            );
        } else {
            snapshots.push(LidPnMappingSnapshot {
                by_lid: lids.get(write.lid.as_str()).map(|row| (*row).clone()),
                by_phone: phone.map(|(row, _)| (*row).clone()),
            });
        }
    }
    Ok(snapshots)
}

pub(super) struct MappingNotificationSnapshot {
    before: Vec<LidPnMappingSnapshot>,
}

impl Client {
    /// Enable [Event::LidPnMappingsStored] until every acquired lease is dropped.
    ///
    /// Register an event handler before acquiring the lease, and before
    /// connecting to receive mappings learned during pairing. Disabled by
    /// default; while disabled, storing mappings does no extra reads.
    pub fn acquire_lid_pn_mapping_events(self: &Arc<Self>) -> LidPnMappingEventsLease {
        let incremented = self
            .lid_pn_mapping_events
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                count.checked_add(1)
            })
            .is_ok();
        assert!(incremented, "LID-PN mapping events lease counter overflow");
        LidPnMappingEventsLease {
            client: Arc::downgrade(self),
        }
    }

    pub(super) fn lid_pn_mapping_events_enabled(&self) -> bool {
        self.lid_pn_mapping_events.load(Ordering::Relaxed) != 0
    }

    pub(super) fn mapping_notification_enabled(&self) -> bool {
        self.lid_pn_mapping_events_enabled()
            && self
                .core
                .event_bus
                .has_handler_for(EventKind::LidPnMappingsStored)
    }
}

pub(super) async fn capture(
    client: &Client,
    writes: &[LidPnMappingEntry],
) -> Option<MappingNotificationSnapshot> {
    match read_snapshots(client.persistence_manager.backend_ref(), writes).await {
        Ok(before) => Some(MappingNotificationSnapshot { before }),
        Err(error) => {
            log::warn!("Could not read LID-PN mappings before storing them: {error}");
            None
        }
    }
}

impl MappingNotificationSnapshot {
    pub(super) async fn changed_event(
        self,
        client: &Client,
        writes: &[LidPnMappingEntry],
    ) -> Option<Event> {
        if !client.lid_pn_mapping_events_enabled() {
            return None;
        }
        let after = match read_snapshots(client.persistence_manager.backend_ref(), writes).await {
            Ok(after) => after,
            Err(error) => {
                // An optional notification must not change the result of a
                // storage write that already completed.
                log::warn!("Could not read stored LID-PN mappings for notification: {error}");
                return None;
            }
        };
        let mut seen = HashSet::new();
        let mut mappings = Vec::new();
        for ((write, before), after) in writes.iter().zip(&self.before).zip(&after) {
            let Some(now) = current(after) else {
                continue;
            };
            if now.lid != write.lid || now.phone_number != write.phone_number {
                continue;
            }
            if current(before)
                .is_some_and(|old| old.lid == now.lid && old.phone_number == now.phone_number)
            {
                continue;
            }
            if !seen.insert((now.lid.as_str(), now.phone_number.as_str())) {
                continue;
            }
            let previous_phone = before
                .by_lid
                .as_ref()
                .filter(|old| old.phone_number != now.phone_number)
                .map(|old| Jid::pn(old.phone_number.as_str()));
            let previous_lid = before
                .by_phone
                .as_ref()
                .filter(|old| old.lid != now.lid)
                .map(|old| Jid::lid(old.lid.as_str()));
            mappings.push(
                StoredLidPnMapping::builder()
                    .lid(Jid::lid(now.lid.as_str()))
                    .phone(Jid::pn(now.phone_number.as_str()))
                    .learning_source(now.learning_source.clone())
                    .maybe_previous_lid(previous_lid)
                    .maybe_previous_phone(previous_phone)
                    .build(),
            );
        }
        if mappings.is_empty() {
            None
        } else {
            Some(Event::LidPnMappingsStored(
                LidPnMappingsStored::builder().mappings(mappings).build(),
            ))
        }
    }
}
