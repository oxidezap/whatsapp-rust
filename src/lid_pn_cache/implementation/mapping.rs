use super::*;
use serde::{Deserialize, Serialize};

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

impl CachedMapping {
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
            flags: AtomicU8::new(u8::from(row.retired) * FLAG_RETIRED_PHONE_OBSERVATION),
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
