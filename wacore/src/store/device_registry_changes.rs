use std::sync::Arc;

use serde::Serialize;
use waproto::whatsapp::ADVEncryptionType;

use super::error::StoreError;
use super::traits::{DeviceAccountTypeUpdate, DeviceListRecord};

/// One committed change in the local device registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
#[serde(rename_all = "snake_case")]
pub enum DeviceRegistryChange {
    /// A new or changed registry record.
    Stored {
        /// The final roster and its freshness metadata.
        record: DeviceListRecord,
        /// The verified account type, if known.
        #[serde(skip_serializing_if = "Option::is_none")]
        account_type: Option<ADVEncryptionType>,
    },
    /// The local record was removed and will be fetched again when needed.
    Invalidated {
        /// The registry key used for the removed record.
        user: Arc<str>,
    },
}

/// Changes committed by one registry write, in write order.
#[derive(Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct DeviceRegistryDelta {
    changes: Vec<DeviceRegistryChange>,
}

impl std::fmt::Debug for DeviceRegistryDelta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceRegistryDelta")
            .field("change_count", &self.changes.len())
            .finish()
    }
}

impl DeviceRegistryDelta {
    pub fn into_changes(self) -> Vec<DeviceRegistryChange> {
        self.changes
    }

    pub fn changes(&self) -> &[DeviceRegistryChange] {
        &self.changes
    }

    /// Preserve acknowledged changes when a subsequent write in a non-atomic batch fails.
    pub fn with_failure(self, source: StoreError) -> StoreError {
        if self.changes.is_empty() {
            source
        } else {
            StoreError::PartialDeviceRegistryWrite {
                committed: self,
                source: Box::new(source),
            }
        }
    }
}

impl From<Vec<DeviceRegistryChange>> for DeviceRegistryDelta {
    fn from(changes: Vec<DeviceRegistryChange>) -> Self {
        Self { changes }
    }
}

#[doc(hidden)]
pub fn device_registry_batch(
    records: Vec<DeviceListRecord>,
    updates: impl DoubleEndedIterator<Item = DeviceAccountTypeUpdate> + ExactSizeIterator,
) -> Vec<(DeviceListRecord, DeviceAccountTypeUpdate)> {
    if records.len() <= 1 {
        return records.into_iter().zip(updates).collect();
    }
    let mut position = std::collections::HashMap::with_capacity(records.len());
    let mut batch: Vec<(DeviceListRecord, DeviceAccountTypeUpdate)> =
        Vec::with_capacity(records.len());
    // Preserve carries the last explicit account-type operation even when
    // a later input replaced the roster for the same user.
    for (record, update) in records.into_iter().zip(updates).rev() {
        match position.entry(Arc::clone(&record.user)) {
            std::collections::hash_map::Entry::Occupied(slot) => {
                let (_, current) = &mut batch[*slot.get()];
                if *current == DeviceAccountTypeUpdate::Preserve {
                    *current = update;
                }
            }
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(batch.len());
                batch.push((record, update));
            }
        }
    }
    batch.reverse();
    batch
}
