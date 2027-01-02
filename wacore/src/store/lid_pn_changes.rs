use std::collections::HashMap;
use std::collections::hash_map::Entry;

use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use wacore_binary::Jid;

use crate::types::lid_pn::{
    LearningSource, LidPnMappingChange, LidPnMappingChangeKind, LidPnPhoneOwnership,
    LidPnPreviousOwner,
};

/// Entry representing a LID to Phone Number mapping.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LidPnMappingEntry {
    /// The LID user part (e.g., "100000012345678")
    pub lid: String,
    /// The phone number user part (e.g., "559980000001")
    pub phone_number: String,
    /// Unix timestamp when the mapping was first learned
    pub created_at: i64,
    /// Unix timestamp when the mapping was last updated
    pub updated_at: i64,
    /// The source from which this mapping was learned (e.g., "usync", "peer_pn_message")
    pub learning_source: String,
}

/// Durable rows used to decide which direction of a mapping still owns a pair.
#[derive(Debug)]
pub struct LidPnMappingSnapshot {
    pub by_phone: Option<LidPnMappingEntry>,
    pub by_lid: Option<LidPnMappingEntry>,
}

/// The changes committed by one batch of LID-PN writes.
#[derive(Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct LidPnDelta {
    changes: Vec<LidPnMappingChange>,
}

impl LidPnDelta {
    pub fn changes(&self) -> &[LidPnMappingChange] {
        &self.changes
    }

    pub fn into_changes(self) -> Vec<LidPnMappingChange> {
        self.changes
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }
}

impl From<Vec<LidPnMappingChange>> for LidPnDelta {
    fn from(changes: Vec<LidPnMappingChange>) -> Self {
        Self { changes }
    }
}

#[doc(hidden)]
pub fn phone_owner_rank(updated_at: i64, lid: &str) -> (i64, &str) {
    (updated_at, lid)
}

#[doc(hidden)]
pub struct LidPnBatchEntry<'a> {
    pub row: &'a LidPnMappingEntry,
    pub created_at: i64,
}

/// Keep the last write for each LID and the first timestamp for new rows.
#[doc(hidden)]
pub fn lid_pn_batch(entries: &[LidPnMappingEntry]) -> SmallVec<[LidPnBatchEntry<'_>; 1]> {
    if entries.len() <= 1 {
        return entries
            .iter()
            .map(|row| LidPnBatchEntry {
                row,
                created_at: row.created_at,
            })
            .collect();
    }
    let mut last = HashMap::with_capacity(entries.len());
    for (index, row) in entries.iter().enumerate() {
        last.entry(row.lid.as_str())
            .or_insert((index, row.created_at))
            .0 = index;
    }
    entries
        .iter()
        .enumerate()
        .filter_map(|(index, row)| {
            let (latest, created_at) = last[row.lid.as_str()];
            (index == latest).then_some(LidPnBatchEntry { row, created_at })
        })
        .collect()
}

struct Owners {
    before: Option<String>,
    after: Option<String>,
    reported_owner: bool,
}

/// Fold individual mutations into a batch, keeping the first and last phone
/// owners so intermediate takeovers cannot leak into the result.
#[doc(hidden)]
#[derive(Default)]
pub struct LidPnDeltaBuilder<'a> {
    writes: SmallVec<[(&'a LidPnMappingEntry, Option<String>); 1]>,
    owners: HashMap<String, Owners>,
}

impl<'a> LidPnDeltaBuilder<'a> {
    pub fn write(&mut self, entry: &'a LidPnMappingEntry, previous_phone: Option<String>) {
        self.writes.push((entry, previous_phone));
    }

    pub fn owners(&mut self, phone: String, before: Option<String>, after: Option<String>) {
        match self.owners.entry(phone) {
            Entry::Occupied(mut slot) => slot.get_mut().after = after,
            Entry::Vacant(slot) => {
                slot.insert(Owners {
                    before,
                    after,
                    reported_owner: false,
                });
            }
        }
    }

    pub fn finish(mut self) -> LidPnDelta {
        let mut changes = Vec::new();
        for (entry, previous_phone) in self.writes {
            let Some(owners) = self.owners.get_mut(&entry.phone_number) else {
                continue;
            };
            let Some(owner) = owners.after.as_deref() else {
                continue;
            };
            let owned_before = owners.before.as_deref() == Some(entry.lid.as_str());
            let owns_after = owner == entry.lid;
            if previous_phone.as_deref() == Some(entry.phone_number.as_str())
                && owned_before == owns_after
            {
                continue;
            }
            let ownership = if owns_after {
                owners.reported_owner = true;
                LidPnPhoneOwnership::Owner {
                    previous_owner: match owners.before.as_deref() {
                        Some(old) if old != entry.lid => LidPnPreviousOwner::Lid(Jid::lid(old)),
                        _ => LidPnPreviousOwner::Unclaimed,
                    },
                }
            } else {
                LidPnPhoneOwnership::Historical {
                    current_owner_lid: Jid::lid(owner),
                }
            };
            changes.push(
                LidPnMappingChange::builder()
                    .lid(Jid::lid(entry.lid.as_str()))
                    .phone(Jid::pn(entry.phone_number.as_str()))
                    .kind(LidPnMappingChangeKind::Learned {
                        source: LearningSource::parse(&entry.learning_source),
                        ownership,
                        previous_phone: previous_phone
                            .filter(|phone| phone != &entry.phone_number)
                            .map(Jid::pn),
                    })
                    .build(),
            );
        }
        let learned = changes.len();
        for (phone, owners) in self.owners {
            if !owners.reported_owner
                && let (Some(before), Some(after)) = (owners.before, owners.after)
                && before != after
            {
                changes.push(
                    LidPnMappingChange::builder()
                        .lid(Jid::lid(after))
                        .phone(Jid::pn(phone))
                        .kind(LidPnMappingChangeKind::Regained {
                            previous_lid: Jid::lid(before),
                        })
                        .build(),
                );
            }
        }
        changes[learned..].sort_unstable_by(|a, b| a.phone.user.cmp(&b.phone.user));
        changes.into()
    }
}
