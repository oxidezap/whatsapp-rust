use super::*;
use serde::{Deserialize, Serialize};

pub(super) fn pending_marker_key<'a>(
    prefix: &str,
    phone: &str,
    buf: &'a mut [u8; 40],
) -> Cow<'a, str> {
    let total = prefix.len() + phone.len();
    if total > buf.len() {
        return Cow::Owned(format!("{prefix}{phone}"));
    }
    buf[..prefix.len()].copy_from_slice(prefix.as_bytes());
    buf[prefix.len()..total].copy_from_slice(phone.as_bytes());
    Cow::Borrowed(std::str::from_utf8(&buf[..total]).expect("ASCII prefix and UTF-8 phone"))
}

pub(super) enum MappingWrite {
    Live,
    RestoreOwner,
    RestoreObservation,
    RestoreReverse,
    Replay,
    WarmUp {
        preserve_lid: bool,
        live_pn_created_at: Option<i64>,
        owner: bool,
    },
}

pub(super) struct MappingData {
    pub(super) lid: Arc<str>,
    pub(super) phone_number: Arc<str>,
    pub(super) created_at: i64,
    pub(super) learning_source: LearningSource,
    pub(super) flags: AtomicU8,
    #[cfg(target_pointer_width = "64")]
    pub(super) lid_hash: LidHash,
    #[cfg(target_pointer_width = "64")]
    pub(super) phone_hash: PhoneHash,
}

// A competing owner must beat the last active rank. A return of the old
// owner must beat the retirement itself. Only a retired row needs both.
pub(super) enum CachedMapping {
    Current(MappingData),
    Retired(Box<MappingData>, i64),
}

impl std::ops::Deref for CachedMapping {
    type Target = MappingData;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Current(data) => data,
            Self::Retired(data, _) => data,
        }
    }
}

pub(super) fn same_entry(left: &CachedMapping, right: &CachedMapping) -> bool {
    left.lid == right.lid
        && left.phone_number == right.phone_number
        && left.created_at == right.created_at
        && left.learning_source == right.learning_source
}

impl CachedMapping {
    pub(super) fn reverse_owner(&self) -> bool {
        self.flags.load(Ordering::Acquire) & FLAG_REVERSE_OWNER != 0
    }

    pub(super) fn last_active(&self) -> Option<i64> {
        match self {
            Self::Current(_) => None,
            Self::Retired(_, rank) => Some(*rank),
        }
    }

    pub(super) fn extra_bytes(&self) -> usize {
        match self {
            Self::Current(_) => 0,
            Self::Retired(data, _) => size_of_val(&**data),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct StoredMapping<S> {
    lid: S,
    phone_number: S,
    created_at: i64,
    learning_source: LearningSource,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    retired: bool,
    // A host can retain the old forward row if its read failed during a move.
    // Keep the authority to retire it separate from process-local live evidence.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    reverse_owner: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_active: Option<i64>,
}

impl Serialize for CachedMapping {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        StoredMapping {
            lid: self.lid.as_ref(),
            phone_number: self.phone_number.as_ref(),
            created_at: self.created_at,
            learning_source: self.learning_source,
            retired: self.is_retired_phone_observation(),
            reverse_owner: self.reverse_owner() && !self.is_retired_phone_observation(),
            last_active: self.last_active(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for CachedMapping {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let row = StoredMapping::<Arc<str>>::deserialize(deserializer)?;
        if row
            .last_active
            .is_some_and(|rank| !row.retired || rank > row.created_at)
        {
            return Err(serde::de::Error::custom("invalid retired phone rank"));
        }
        let data = MappingData {
            lid: row.lid,
            phone_number: row.phone_number,
            created_at: row.created_at,
            learning_source: row.learning_source,
            flags: AtomicU8::new(
                (u8::from(row.retired) * FLAG_RETIRED_PHONE_OBSERVATION)
                    | (u8::from(row.reverse_owner) * FLAG_REVERSE_OWNER),
            ),
            #[cfg(target_pointer_width = "64")]
            lid_hash: LidHash::from_bytes([0; 3]),
            #[cfg(target_pointer_width = "64")]
            phone_hash: PhoneHash::from_bytes([0; 3]),
        };
        Ok(if row.retired {
            Self::Retired(Box::new(data), row.last_active.unwrap_or(row.created_at))
        } else {
            Self::Current(data)
        })
    }
}

impl LidPnCache {
    /// Mark whether `phone -> lid`'s discovery migration is still
    /// pending. No-op when the cached pair has moved on.
    pub(crate) async fn set_migration_pending(&self, phone: &str, lid: &str, pending: bool) {
        self.set_pending_marker("pending:", FLAG_MIGRATION_PENDING, phone, lid, pending)
            .await;
    }

    /// Mark whether a legacy PN-row tcToken may still belong to
    /// `phone -> lid`. Presence reads this to keep the PN-row fallback
    /// after a storage hydration; unlike discovery-migration pending
    /// it schedules no migration work and a remap does not inherit it.
    pub(crate) async fn set_legacy_token_pending(&self, phone: &str, lid: &str, pending: bool) {
        self.set_pending_marker(
            "legacy-token:",
            FLAG_LEGACY_TOKEN_PENDING,
            phone,
            lid,
            pending,
        )
        .await;
    }

    pub(super) async fn set_pending_marker(
        &self,
        prefix: &str,
        flag: u8,
        phone: &str,
        lid: &str,
        pending: bool,
    ) {
        if let Some(entry) = self.pn_to_entry.get(phone).await
            && &*entry.lid == lid
        {
            entry.set_flag(flag, pending);
        }
        // Mirror into process-local state when a separate marker
        // cache exists: with a custom store each read decodes a
        // fresh entry whose flag is cleared, so the entry flag
        // alone would forget unfinished migration. The marker
        // rides the persisted-marker cache under a prefixed key
        // (phone numbers are digits, so it cannot collide).
        if let Some(cache) = &self.persisted {
            let mut buf = [0; 40];
            let key = pending_marker_key(prefix, phone, &mut buf);
            if pending {
                cache
                    .insert(
                        Arc::from(key.as_ref()),
                        PersistedValue {
                            lid: Arc::from(lid),
                            state: PersistedPairState::RegistryPending,
                        },
                    )
                    .await;
            } else if cache
                .get(&*key)
                .await
                .is_some_and(|stored| stored.lid.as_ref() == lid)
            {
                cache.invalidate(&*key).await;
            }
        }
    }

    pub(super) async fn pending_marker(&self, prefix: &str, phone: &str, lid: &str) -> bool {
        match &self.persisted {
            Some(cache) => {
                let mut buf = [0; 40];
                let key = pending_marker_key(prefix, phone, &mut buf);
                cache
                    .get(key.as_ref())
                    .await
                    .is_some_and(|stored| stored.lid.as_ref() == lid)
            }
            None => false,
        }
    }

    pub(super) async fn migration_pending_marker(&self, phone: &str, lid: &str) -> bool {
        self.pending_marker("pending:", phone, lid).await
    }

    pub(super) async fn legacy_token_pending_marker(&self, phone: &str, lid: &str) -> bool {
        self.pending_marker("legacy-token:", phone, lid).await
    }

    /// Owed registry/discovery work for this pair. Legacy-token-only
    /// pending is excluded: it schedules token repair for this pair,
    /// never device/session migration, and a remap must not inherit it.
    #[inline(never)]
    pub(crate) async fn has_pending_migration_work(&self, phone: &str, lid: &str) -> bool {
        self.has_pending_discovery_migration(phone, lid).await
            || self.persisted_pair_state(phone, lid).await == PersistedPairState::RegistryPending
    }

    pub(crate) async fn has_pending_discovery_migration(&self, phone: &str, lid: &str) -> bool {
        self.pn_to_entry
            .get(phone)
            .await
            .is_some_and(|entry| &*entry.lid == lid && entry.is_migration_pending())
            || self.migration_pending_marker(phone, lid).await
    }

    /// Whether a legacy PN-row tcToken may still belong to this
    /// pair: discovery migration pending implies it, and a storage
    /// hydration marks it without owing the full migration.
    pub(crate) async fn has_pending_legacy_token(&self, phone: &str, lid: &str) -> bool {
        self.pn_to_entry.get(phone).await.is_some_and(|entry| {
            &*entry.lid == lid && (entry.is_legacy_token_pending() || entry.is_migration_pending())
        }) || self.legacy_token_pending_marker(phone, lid).await
            || self.migration_pending_marker(phone, lid).await
    }
}
