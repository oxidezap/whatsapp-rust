use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use wacore::store::traits::{Backend, LidPnMappingEntry};
use wacore::types::events::{Event, EventKind, LidPnMappingsStored, StoredLidPnMapping};
use wacore_binary::Jid;

use crate::client::{Client, OptInLease};

/// Keeps [Event::LidPnMappingsStored] enabled for one consumer.
///
/// Dropping the final lease disables these events. The lease does not keep
/// the client alive. Like the forwarding leases it gates, it does not
/// fence: a batch already being stored when the last lease drops can
/// still deliver its event.
#[must_use = "dropping the lease immediately disables LID-PN mapping events"]
pub struct LidPnMappingEventsLease {
    client: std::sync::Weak<Client>,
}

impl Drop for LidPnMappingEventsLease {
    fn drop(&mut self) {
        if let Some(client) = self.client.upgrade() {
            client.release_opt_in_lease(OptInLease::LidPnMappingEvents);
        }
    }
}

/// Above this many writes, one full-table read per phase beats two indexed
/// lookups per write; below it the scan would dwarf the batch on an
/// established account.
const BULK_READ_THRESHOLD: usize = 512;

/// Stored owners for the phones and LIDs a batch can affect. A probe that
/// failed to read is absent from its map, which suppresses only the pairs
/// that probe would have decided.
#[derive(Default)]
struct Owners {
    by_phone: HashMap<String, Option<LidPnMappingEntry>>,
    by_lid: HashMap<String, Option<LidPnMappingEntry>>,
}

impl Owners {
    /// Owners from a full row set, plus the phones whose newest rows tie:
    /// only the backend's own lookup resolves those the way it will read.
    fn from_rows(
        rows: &[LidPnMappingEntry],
        phones: &HashSet<String>,
        lids: &HashSet<String>,
    ) -> (Self, Vec<String>) {
        let mut owners = Owners {
            by_phone: phones.iter().map(|phone| (phone.clone(), None)).collect(),
            by_lid: lids.iter().map(|lid| (lid.clone(), None)).collect(),
        };
        let mut tied: HashSet<String> = HashSet::new();
        for row in rows {
            if let Some(slot) = owners.by_lid.get_mut(&row.lid) {
                *slot = Some(row.clone());
            }
            if let Some(slot) = owners.by_phone.get_mut(&row.phone_number) {
                match slot.as_ref() {
                    None => *slot = Some(row.clone()),
                    Some(owner) if row.updated_at > owner.updated_at => {
                        *slot = Some(row.clone());
                        tied.remove(&row.phone_number);
                    }
                    Some(owner) if row.updated_at == owner.updated_at && row.lid != owner.lid => {
                        tied.insert(row.phone_number.clone());
                    }
                    _ => {}
                }
            }
        }
        (owners, tied.into_iter().collect())
    }
}

pub(super) struct MappingNotificationSnapshot {
    phones: HashSet<String>,
    lids: HashSet<String>,
    before: Owners,
    bulk: bool,
}

impl Client {
    /// Enable [Event::LidPnMappingsStored] until every acquired lease is dropped.
    ///
    /// Register an event handler before acquiring the lease, and before
    /// connecting to receive mappings learned during pairing. Disabled by
    /// default; while disabled, storing mappings does no extra reads.
    pub fn acquire_lid_pn_mapping_events(self: &Arc<Self>) -> LidPnMappingEventsLease {
        self.acquire_opt_in_lease(OptInLease::LidPnMappingEvents);
        LidPnMappingEventsLease {
            client: Arc::downgrade(self),
        }
    }

    fn mapping_notification_enabled(&self) -> bool {
        self.opt_in_lease_enabled(OptInLease::LidPnMappingEvents)
            && self
                .core
                .event_bus
                .has_handler_for(EventKind::LidPnMappingsStored)
    }
}

async fn read_owners(
    backend: &dyn Backend,
    phones: &HashSet<String>,
    lids: &HashSet<String>,
    bulk: bool,
) -> Owners {
    if bulk {
        match backend.get_all_lid_mappings().await {
            Ok(rows) => {
                let (mut owners, tied) = Owners::from_rows(&rows, phones, lids);
                for phone in tied {
                    match backend.get_pn_mapping(&phone).await {
                        Ok(owner) => {
                            owners.by_phone.insert(phone, owner);
                        }
                        Err(error) => {
                            owners.by_phone.remove(&phone);
                            log::warn!(
                                "Could not read LID-PN phone owner for notification: {error}"
                            );
                        }
                    }
                }
                return owners;
            }
            Err(error) => {
                log::warn!("Bulk LID-PN mapping read failed, probing per pair: {error}");
            }
        }
    }
    let mut owners = Owners::default();
    for phone in phones {
        match backend.get_pn_mapping(phone).await {
            Ok(owner) => {
                owners.by_phone.insert(phone.clone(), owner);
            }
            Err(error) => {
                log::warn!("Could not read LID-PN phone owner for notification: {error}");
            }
        }
    }
    for lid in lids {
        match backend.get_lid_mapping(lid).await {
            Ok(row) => {
                owners.by_lid.insert(lid.clone(), row);
            }
            Err(error) => {
                log::warn!("Could not read LID-PN mapping for notification: {error}");
            }
        }
    }
    owners
}

/// Capture the owners a batch may change, or `None` while the event is
/// disabled. The probe set covers each written phone and LID plus the
/// phone each written LID named before, whose owner can fall back to a
/// surviving row when the written LID moves away.
pub(super) async fn capture(
    client: &Client,
    writes: &[LidPnMappingEntry],
) -> Option<MappingNotificationSnapshot> {
    if !client.mapping_notification_enabled() {
        return None;
    }
    let backend = client.persistence_manager.backend_ref();
    let bulk = writes.len() >= BULK_READ_THRESHOLD;
    let mut phones: HashSet<String> = writes.iter().map(|w| w.phone_number.clone()).collect();
    let lids: HashSet<String> = writes.iter().map(|w| w.lid.clone()).collect();
    if bulk {
        match backend.get_all_lid_mappings().await {
            Ok(rows) => {
                for row in &rows {
                    if lids.contains(&row.lid) {
                        phones.insert(row.phone_number.clone());
                    }
                }
                let (mut before, tied) = Owners::from_rows(&rows, &phones, &lids);
                for phone in tied {
                    match backend.get_pn_mapping(&phone).await {
                        Ok(owner) => {
                            before.by_phone.insert(phone, owner);
                        }
                        Err(error) => {
                            before.by_phone.remove(&phone);
                            log::warn!(
                                "Could not read LID-PN phone owner for notification: {error}"
                            );
                        }
                    }
                }
                return Some(MappingNotificationSnapshot {
                    phones,
                    lids,
                    before,
                    bulk,
                });
            }
            Err(error) => {
                log::warn!("Bulk LID-PN mapping read failed, probing per pair: {error}");
            }
        }
    }
    let mut before = read_owners(backend, &phones, &lids, false).await;
    let previous_phones: HashSet<String> = before
        .by_lid
        .values()
        .flatten()
        .map(|row| row.phone_number.clone())
        .filter(|phone| !phones.contains(phone))
        .collect();
    if !previous_phones.is_empty() {
        let extra = read_owners(backend, &previous_phones, &HashSet::new(), false).await;
        before.by_phone.extend(extra.by_phone);
        phones.extend(previous_phones);
    }
    Some(MappingNotificationSnapshot {
        phones,
        lids,
        before,
        bulk: false,
    })
}

impl MappingNotificationSnapshot {
    /// Diff the captured owners against the stored state after the write.
    /// An optional notification must not change the result of a storage
    /// write that already completed, so read failures only suppress the
    /// pairs they would have decided.
    pub(super) async fn changed_event(
        self,
        client: &Client,
        writes: &[LidPnMappingEntry],
    ) -> Option<Event> {
        if !client.opt_in_lease_enabled(OptInLease::LidPnMappingEvents) {
            return None;
        }
        let after = read_owners(
            client.persistence_manager.backend_ref(),
            &self.phones,
            &self.lids,
            self.bulk,
        )
        .await;
        if !client.opt_in_lease_enabled(OptInLease::LidPnMappingEvents) {
            return None;
        }
        let mappings = changed_mappings(&self.before, &after, writes);
        if mappings.is_empty() {
            None
        } else {
            Some(Event::LidPnMappingsStored(
                LidPnMappingsStored::builder().mappings(mappings).build(),
            ))
        }
    }
}

fn changed_mappings(
    before: &Owners,
    after: &Owners,
    writes: &[LidPnMappingEntry],
) -> Vec<StoredLidPnMapping> {
    let mut mappings: Vec<StoredLidPnMapping> = Vec::new();
    // One row per LID, so the LID alone indexes a pair already emitted.
    let mut emitted: HashMap<String, usize> = HashMap::new();
    let mut emit = |row: &LidPnMappingEntry,
                    previous_lid: Option<Jid>,
                    previous_phone: Option<Jid>,
                    is_phone_owner: bool| {
        if let Some(&index) = emitted.get(&row.lid) {
            let existing = &mut mappings[index];
            existing.previous_lid = existing.previous_lid.take().or(previous_lid);
            existing.previous_phone = existing.previous_phone.take().or(previous_phone);
            existing.is_phone_owner |= is_phone_owner;
            return;
        }
        emitted.insert(row.lid.clone(), mappings.len());
        mappings.push(
            StoredLidPnMapping::builder()
                .lid(Jid::lid(row.lid.as_str()))
                .phone(Jid::pn(row.phone_number.as_str()))
                .learning_source(row.learning_source.clone())
                .maybe_previous_lid(previous_lid)
                .maybe_previous_phone(previous_phone)
                .is_phone_owner(is_phone_owner)
                .build(),
        );
    };

    // A phone whose owner changed: a written pair taking over, or a
    // surviving pair regaining the phone when its owner moved away.
    for (phone, after_owner) in &after.by_phone {
        let (Some(after_row), Some(before_owner)) = (after_owner, before.by_phone.get(phone))
        else {
            continue;
        };
        if before_owner
            .as_ref()
            .is_some_and(|old| old.lid == after_row.lid)
        {
            continue;
        }
        let previous_lid = before_owner.as_ref().map(|old| Jid::lid(old.lid.as_str()));
        let previous_phone = before
            .by_lid
            .get(&after_row.lid)
            .and_then(|row| row.as_ref())
            .filter(|old| old.phone_number != *phone)
            .map(|old| Jid::pn(old.phone_number.as_str()));
        emit(after_row, previous_lid, previous_phone, true);
    }

    // A written LID that changed phone and owns its new phone, when the
    // phone-side diff did not already report it.
    for write in writes {
        let (Some(Some(after_row)), Some(before_row)) =
            (after.by_lid.get(&write.lid), before.by_lid.get(&write.lid))
        else {
            continue;
        };
        if after_row.phone_number != write.phone_number
            || before_row
                .as_ref()
                .is_some_and(|old| old.phone_number == after_row.phone_number)
        {
            continue;
        }
        // Without the phone probe the ownership flag would be a guess.
        let Some(owner) = after.by_phone.get(&after_row.phone_number) else {
            continue;
        };
        let owns_phone = owner.as_ref().is_some_and(|row| row.lid == after_row.lid);
        let previous_phone = before_row
            .as_ref()
            .map(|old| Jid::pn(old.phone_number.as_str()));
        let previous_lid = before
            .by_phone
            .get(&after_row.phone_number)
            .and_then(|owner| owner.as_ref())
            .filter(|old| old.lid != after_row.lid)
            .map(|old| Jid::lid(old.lid.as_str()));
        emit(after_row, previous_lid, previous_phone, owns_phone);
    }
    mappings
}

#[cfg(test)]
#[path = "events_tests.rs"]
mod tests;
