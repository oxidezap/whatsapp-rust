//! Owner-change diff for stored LID-PN mappings.
//!
//! Phone ownership is backend semantics (the newest row for a phone, with
//! backend-defined tie handling), so the diff is computed by the backend
//! that performed the write, from owner snapshots taken inside its own
//! transaction or lock. This module is the single decision point every
//! backend shares; backends only supply the snapshots.

use std::collections::{HashMap, HashSet};

use super::traits::ProtocolStore;
use crate::store::error::Result;
use serde::{Deserialize, Serialize};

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

/// Whether a reporting write should also return the owner changes it made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LidPnChangeReporting {
    /// Return the changes; the backend reads owners around the write.
    Enabled,
    /// Plain write, no owner reads.
    Disabled,
}

/// One stored pair whose association changed in a reporting write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LidPnStoredChange {
    /// The LID user part.
    pub lid: String,
    /// The phone number user part now associated with the LID.
    pub phone_number: String,
    /// How the pair changed.
    pub kind: LidPnStoredChangeKind,
}

/// How a stored LID-PN pair changed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum LidPnStoredChangeKind {
    /// The pair was written in this batch and its stored association is new
    /// or moved.
    Learned {
        /// Stored learning source of the written row.
        learning_source: String,
        /// Whether the pair owns its phone after the write.
        ownership: LidPnPhoneOwnership,
        /// Phone this LID named before the write, when it moved.
        previous_phone: Option<String>,
    },
    /// The pair was not (re)learned; it regained its phone when the
    /// previous owner moved to another number.
    Regained {
        /// LID that owned the phone before the write.
        previous_lid: String,
    },
}

/// Whether a learned pair owns its phone number.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum LidPnPhoneOwnership {
    /// The pair is the stored owner of its phone.
    Owner {
        /// LID that owned the phone before, when it changed hands.
        previous_lid: Option<String>,
    },
    /// A historical LID for an already-owned phone: it resolves by LID,
    /// but the phone still belongs to `current_owner_lid`.
    Historical {
        /// LID that owns the phone.
        current_owner_lid: String,
    },
}

/// Stored owners for the phones and LIDs a batch can affect. A key absent
/// from a map means that probe failed to read, which suppresses only the
/// changes that probe would have decided; a key mapped to `None` means no
/// row was stored.
#[derive(Debug, Default)]
pub struct LidPnOwnerSnapshot {
    /// Phone number -> row owning it.
    pub by_phone: HashMap<String, Option<LidPnMappingEntry>>,
    /// LID -> row stored for it.
    pub by_lid: HashMap<String, Option<LidPnMappingEntry>>,
}

impl LidPnOwnerSnapshot {
    /// Phones and LIDs a backend must probe before and after writing
    /// `writes`, deduplicated in write order. The previous phone of each
    /// written LID is only known after the before-probe; see
    /// [`Self::previous_phones`].
    pub fn probe_keys(writes: &[LidPnMappingEntry]) -> (Vec<String>, Vec<String>) {
        let mut phones = Vec::new();
        let mut lids = Vec::new();
        let mut seen_phones = HashSet::new();
        let mut seen_lids = HashSet::new();
        for write in writes {
            if seen_phones.insert(write.phone_number.as_str()) {
                phones.push(write.phone_number.clone());
            }
            if seen_lids.insert(write.lid.as_str()) {
                lids.push(write.lid.clone());
            }
        }
        (phones, lids)
    }

    /// Phones written LIDs named before the write, in write order: their
    /// owners can change by fallback when the LID moves away.
    pub fn previous_phones(&self, writes: &[LidPnMappingEntry]) -> Vec<String> {
        let mut phones = Vec::new();
        let mut seen = HashSet::new();
        for write in writes {
            if let Some(Some(before)) = self.by_lid.get(&write.lid)
                && before.phone_number != write.phone_number
                && seen.insert(before.phone_number.clone())
            {
                phones.push(before.phone_number.clone());
            }
        }
        phones
    }

    /// Append previous phones not already probed, indexed so large
    /// batches stay linear.
    pub fn merge_previous_phones(&self, phones: &mut Vec<String>, writes: &[LidPnMappingEntry]) {
        let mut seen: HashSet<String> = phones.iter().cloned().collect();
        for phone in self.previous_phones(writes) {
            if seen.insert(phone.clone()) {
                phones.push(phone);
            }
        }
    }

    /// Changes between this (before) snapshot and `after`, in write order
    /// for learned pairs, then fallback order for regained pairs.
    pub fn diff(&self, after: &Self, writes: &[LidPnMappingEntry]) -> Vec<LidPnStoredChange> {
        let mut changes = Vec::new();
        let mut emitted: HashSet<&str> = HashSet::new();

        // Learned pairs, last write per LID wins.
        let mut last_write: HashMap<&str, usize> = HashMap::new();
        for (index, write) in writes.iter().enumerate() {
            last_write.insert(write.lid.as_str(), index);
        }
        for (index, write) in writes.iter().enumerate() {
            if last_write[write.lid.as_str()] != index {
                continue;
            }
            let (Some(Some(after_row)), Some(before_row)) =
                (after.by_lid.get(&write.lid), self.by_lid.get(&write.lid))
            else {
                continue;
            };
            if after_row.phone_number != write.phone_number {
                continue;
            }
            let unchanged = before_row
                .as_ref()
                .is_some_and(|old| old.phone_number == after_row.phone_number);
            let owned_before = self
                .by_phone
                .get(&after_row.phone_number)
                .and_then(|owner| owner.as_ref())
                .is_some_and(|owner| owner.lid == after_row.lid);
            let owns_after = after
                .by_phone
                .get(&after_row.phone_number)
                .and_then(|owner| owner.as_ref())
                .is_some_and(|owner| owner.lid == after_row.lid);
            if unchanged
                && (owned_before == owns_after
                    || !self.by_phone.contains_key(&after_row.phone_number))
            {
                continue;
            }
            // Without the phone probe the ownership state would be a guess.
            let Some(owner) = after.by_phone.get(&after_row.phone_number) else {
                continue;
            };
            let ownership = match owner {
                Some(owner) if owner.lid == after_row.lid => LidPnPhoneOwnership::Owner {
                    previous_lid: self
                        .by_phone
                        .get(&after_row.phone_number)
                        .and_then(|before| before.as_ref())
                        .filter(|old| old.lid != after_row.lid)
                        .map(|old| old.lid.clone()),
                },
                Some(owner) => LidPnPhoneOwnership::Historical {
                    current_owner_lid: owner.lid.clone(),
                },
                None => continue,
            };
            emitted.insert(write.lid.as_str());
            changes.push(LidPnStoredChange {
                lid: after_row.lid.clone(),
                phone_number: after_row.phone_number.clone(),
                kind: LidPnStoredChangeKind::Learned {
                    learning_source: after_row.learning_source.clone(),
                    ownership,
                    previous_phone: before_row
                        .as_ref()
                        .filter(|old| old.phone_number != after_row.phone_number)
                        .map(|old| old.phone_number.clone()),
                },
            });
        }

        // Regained pairs: a phone whose owner changed to a pair this batch
        // did not learn (a surviving historical row, or an unchanged
        // rewrite that owns the phone again).
        let written: HashSet<&str> = writes.iter().map(|write| write.lid.as_str()).collect();
        let mut phones = self.previous_phones(writes);
        let mut seen: HashSet<String> = phones.iter().cloned().collect();
        for write in writes {
            if seen.insert(write.phone_number.clone()) {
                phones.push(write.phone_number.clone());
            }
        }
        for phone in phones {
            let (Some(Some(after_row)), Some(before_owner)) =
                (after.by_phone.get(&phone), self.by_phone.get(&phone))
            else {
                continue;
            };
            if emitted.contains(after_row.lid.as_str())
                || written.contains(after_row.lid.as_str())
                || before_owner
                    .as_ref()
                    .is_none_or(|old| old.lid == after_row.lid)
            {
                continue;
            }
            let Some(previous) = before_owner else {
                continue;
            };
            changes.push(LidPnStoredChange {
                lid: after_row.lid.clone(),
                phone_number: phone,
                kind: LidPnStoredChangeKind::Regained {
                    previous_lid: previous.lid.clone(),
                },
            });
        }
        changes
    }
}

/// Default reporting write for backends without an atomic override:
/// probe owners around the plain write. A failed probe suppresses only
/// the changes it would have decided.
pub async fn put_lid_mappings_reporting_default<T: ProtocolStore + ?Sized>(
    store: &T,
    entries: &[LidPnMappingEntry],
    reporting: LidPnChangeReporting,
) -> Result<Vec<LidPnStoredChange>> {
    if reporting == LidPnChangeReporting::Disabled || entries.is_empty() {
        store.put_lid_mappings(entries).await?;
        return Ok(Vec::new());
    }
    let (phones, lids) = LidPnOwnerSnapshot::probe_keys(entries);
    let mut before = LidPnOwnerSnapshot::default();
    for lid in &lids {
        if let Ok(row) = store.get_lid_mapping(lid).await {
            before.by_lid.insert(lid.clone(), row);
        }
    }
    let mut all_phones = phones;
    before.merge_previous_phones(&mut all_phones, entries);
    for phone in &all_phones {
        if let Ok(row) = store.get_pn_mapping(phone).await {
            before.by_phone.insert(phone.clone(), row);
        }
    }
    store.put_lid_mappings(entries).await?;
    let mut after = LidPnOwnerSnapshot::default();
    for lid in &lids {
        if let Ok(row) = store.get_lid_mapping(lid).await {
            after.by_lid.insert(lid.clone(), row);
        }
    }
    for phone in &all_phones {
        if let Ok(row) = store.get_pn_mapping(phone).await {
            after.by_phone.insert(phone.clone(), row);
        }
    }
    Ok(before.diff(&after, entries))
}
