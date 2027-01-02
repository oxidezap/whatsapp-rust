use std::sync::Arc;

use wacore::store::lid_pn_changes::{
    LidPnChangeReporting, LidPnPhoneOwnership as StoredOwnership,
    LidPnPreviousOwner as StoredPreviousOwner, LidPnStoredChange, LidPnStoredChangeKind,
};
use wacore::types::events::{
    Event, EventKind, LidPnMappingChange, LidPnMappingChangeKind, LidPnMappingsChanged,
    LidPnPhoneOwnership, LidPnPreviousOwner,
};
use wacore::types::lid_pn::LearningSource;
use wacore_binary::Jid;

use crate::client::{Client, OptInLease};

/// Keeps [Event::LidPnMappingsChanged] enabled for one consumer.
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

impl Client {
    /// Enable [Event::LidPnMappingsChanged] until every acquired lease is
    /// dropped.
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

    /// Reporting is on only with a lease (consent to pay the owner reads)
    /// and a handler for the kind (someone listening).
    pub(super) fn mapping_change_reporting(&self) -> LidPnChangeReporting {
        if self.opt_in_lease_enabled(OptInLease::LidPnMappingEvents)
            && self
                .core
                .event_bus
                .has_handler_for(EventKind::LidPnMappingsChanged)
        {
            LidPnChangeReporting::Enabled
        } else {
            LidPnChangeReporting::Disabled
        }
    }
}

/// Convert backend-reported changes into the event, or `None` when the
/// batch changed no stored association.
pub(super) fn changed_event(changes: Vec<LidPnStoredChange>) -> Option<Event> {
    if changes.is_empty() {
        return None;
    }
    let changes: Vec<LidPnMappingChange> = changes
        .into_iter()
        .filter_map(|change| {
            let kind = match change.kind {
                LidPnStoredChangeKind::Learned {
                    learning_source,
                    ownership,
                    previous_phone,
                } => LidPnMappingChangeKind::Learned {
                    source: LearningSource::parse(&learning_source),
                    ownership: match ownership {
                        StoredOwnership::Owner { previous_owner } => LidPnPhoneOwnership::Owner {
                            previous_owner: match previous_owner {
                                StoredPreviousOwner::Unclaimed => LidPnPreviousOwner::Unclaimed,
                                StoredPreviousOwner::Lid(lid) => {
                                    LidPnPreviousOwner::Lid(Jid::lid(lid.as_str()))
                                }
                                StoredPreviousOwner::Unknown => LidPnPreviousOwner::Unknown,
                                _ => return None,
                            },
                        },
                        StoredOwnership::Historical { current_owner_lid } => {
                            LidPnPhoneOwnership::Historical {
                                current_owner_lid: Jid::lid(current_owner_lid.as_str()),
                            }
                        }
                        _ => return None,
                    },
                    previous_phone: previous_phone.map(|phone| Jid::pn(phone.as_str())),
                },
                LidPnStoredChangeKind::Regained { previous_lid } => {
                    LidPnMappingChangeKind::Regained {
                        previous_lid: Jid::lid(previous_lid.as_str()),
                    }
                }
                _ => return None,
            };
            Some(
                LidPnMappingChange::builder()
                    .lid(Jid::lid(change.lid.as_str()))
                    .phone(Jid::pn(change.phone_number.as_str()))
                    .kind(kind)
                    .build(),
            )
        })
        .collect();
    if changes.is_empty() {
        return None;
    }
    Some(Event::LidPnMappingsChanged(
        LidPnMappingsChanged::builder().changes(changes).build(),
    ))
}

#[cfg(test)]
#[path = "events_tests.rs"]
mod tests;
